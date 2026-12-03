use std::{
    collections::HashMap,
    error::Error,
    io, process,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_lite::{StreamExt, future};
use signal_hook::{
    consts::signal::{SIGINT, SIGTERM},
    iterator::Signals,
};

use crate::{
    Application, AttachmentMonitor, AtvvChange, AtvvEvent, AtvvGatt, AtvvTransport, BluezSnapshot,
    Clock, ControlNotification, Device, GattCharacteristic, GattService, OperationalEvent,
    OperationalEvents, TranscriptOutput, config::Config, get_caps_request,
    transcription::AliyunTranscriber,
};

const MAX_PENDING_CHANGES: usize = 512;

pub fn run(config: Config) -> Result<(), Box<dyn Error>> {
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, shutdown_signal) = async_channel::bounded(1);
    let mut signals = Signals::new([SIGINT, SIGTERM])?;
    let signal_handle = signals.handle();
    let signal_thread = thread::Builder::new()
        .name("shutdown-signals".into())
        .spawn({
            let shutdown_requested = shutdown_requested.clone();
            move || {
                if signals.forever().next().is_some() {
                    shutdown_requested.store(true, Ordering::Relaxed);
                    let _ = shutdown_tx.try_send(());
                }
            }
        })?;
    let transcriber =
        AliyunTranscriber::new(config.aliyun).with_cancellation(shutdown_requested.clone());
    let mut boundaries = SystemBoundaries {
        attachment: AttachmentMonitor::default(),
        bluez: None,
        event_watch: None,
        watched_remote: None,
        shutdown_requested,
        shutdown_signal,
        transcriber,
    };
    let result = Application::new(&mut boundaries).run();
    signal_handle.close();
    let _ = signal_thread.join();
    result.map_err(Into::into)
}

struct SystemBoundaries {
    attachment: AttachmentMonitor,
    bluez: Option<zbus::blocking::Connection>,
    event_watch: Option<EventWatch>,
    watched_remote: Option<WatchedRemote>,
    shutdown_requested: Arc<AtomicBool>,
    shutdown_signal: async_channel::Receiver<()>,
    transcriber: AliyunTranscriber,
}

struct WatchedRemote {
    device: String,
    control: String,
    audio: String,
}

struct EventWatch {
    changes: async_channel::Receiver<BluezChange>,
    overflowed: Arc<AtomicBool>,
    cancel: async_channel::Sender<()>,
}

impl Drop for EventWatch {
    fn drop(&mut self) {
        let _ = self.cancel.try_send(());
    }
}

enum BluezChange {
    Topology,
    Disconnected(String),
    GattValue {
        path: String,
        notification: ControlNotification,
    },
}

impl AtvvTransport for SystemBoundaries {
    fn next_event(&mut self, deadline: Option<SystemTime>) -> io::Result<Option<AtvvEvent>> {
        if self.cancellation_requested() {
            return Ok(Some(AtvvEvent::Stopped));
        }
        let mut attachment = std::mem::take(&mut self.attachment);
        let result = attachment
            .next_event(self, deadline)
            .map_err(io::Error::other);
        if self.cancellation_requested() {
            return Ok(Some(AtvvEvent::Stopped));
        }
        match &result {
            Err(_) => {
                self.event_watch = None;
                self.watched_remote = None;
                self.bluez = None;
            }
            Ok(event) => {
                if matches!(event, Some(AtvvEvent::WaitingForRemote))
                    && self.watched_remote.take().is_some()
                {
                    self.event_watch = None;
                    self.bluez = None;
                }
                self.attachment = attachment;
            }
        }
        result
    }
}

impl AtvvGatt for SystemBoundaries {
    fn snapshot(&mut self) -> io::Result<BluezSnapshot> {
        self.ensure_event_watch()?;
        self.managed_objects()
    }

    fn watch_connection(
        &mut self,
        device_path: &str,
        control_path: &str,
        audio_path: &str,
    ) -> io::Result<()> {
        self.watched_remote = Some(WatchedRemote {
            device: device_path.into(),
            control: control_path.into(),
            audio: audio_path.into(),
        });
        Ok(())
    }

    fn subscribe(&mut self, characteristic_path: &str) -> io::Result<()> {
        let connection = self.bluez_connection()?;
        let proxy = characteristic_proxy(&connection, characteristic_path)?;
        proxy
            .call::<_, _, ()>("StartNotify", &())
            .map_err(io::Error::other)
    }

    fn get_capabilities(&mut self, tx_path: &str, control_path: &str) -> io::Result<Vec<u8>> {
        let connection = self.bluez_connection()?.inner().clone();
        let tx_path = tx_path.to_owned();
        let control_path = control_path.to_owned();
        async_io::block_on(future::race(
            async move {
                let tx = async_characteristic_proxy(&connection, &tx_path).await?;
                let control = async_characteristic_proxy(&connection, &control_path).await?;
                let mut value_changes = control.receive_property_changed::<Vec<u8>>("Value").await;
                let options: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
                tx.call::<_, _, ()>("WriteValue", &(get_caps_request().to_vec(), options))
                    .await
                    .map_err(io::Error::other)?;

                future::race(
                    async {
                        while let Some(change) = value_changes.next().await {
                            let value = change.get().await.map_err(io::Error::other)?;
                            if value.first() == Some(&0x0B) {
                                return Ok(value);
                            }
                        }
                        Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "ATVV control notifications ended",
                        ))
                    },
                    async {
                        async_io::Timer::after(Duration::from_secs(5)).await;
                        Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "ATVV capability response timed out",
                        ))
                    },
                )
                .await
            },
            async {
                let _ = self.shutdown_signal.recv().await;
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "ATVV capability exchange cancelled",
                ))
            },
        ))
    }

    fn wait_for_change_until(
        &mut self,
        deadline: Option<SystemTime>,
    ) -> io::Result<Option<AtvvChange>> {
        self.ensure_event_watch()?;
        let watch = self
            .event_watch
            .as_ref()
            .expect("BlueZ monitor initialized");
        async_io::block_on(async {
            loop {
                if self.cancellation_requested() {
                    return Ok(Some(AtvvChange::Stopped));
                }
                let change = future::race(async { Some(watch.changes.recv().await) }, async {
                    self.wait_for_deadline_or_shutdown(deadline).await;
                    None
                })
                .await;
                if self.cancellation_requested() {
                    return Ok(Some(AtvvChange::Stopped));
                }
                if watch.overflowed.load(Ordering::Acquire) {
                    return Err(io::Error::other("BlueZ event queue overflowed"));
                }
                let Some(change) = change else {
                    return Ok(None);
                };
                let change = change.map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "BlueZ event monitor stopped")
                })?;
                match change {
                    BluezChange::Topology => return Ok(Some(AtvvChange::TopologyChanged)),
                    BluezChange::Disconnected(device) => {
                        return if self
                            .watched_remote
                            .as_ref()
                            .is_some_and(|remote| remote.device == device)
                        {
                            Ok(Some(AtvvChange::ConnectionChanged))
                        } else {
                            Ok(Some(AtvvChange::TopologyChanged))
                        };
                    }
                    BluezChange::GattValue { path, notification } => {
                        if let Some(remote) = &self.watched_remote {
                            if path == remote.control {
                                return Ok(Some(AtvvChange::ControlNotification(notification)));
                            }
                            if path == remote.audio {
                                return Ok(Some(AtvvChange::AudioNotification(
                                    notification.payload,
                                )));
                            }
                        }
                    }
                }
            }
        })
    }
}

impl SystemBoundaries {
    fn ensure_event_watch(&mut self) -> io::Result<()> {
        if self.event_watch.is_some() {
            return Ok(());
        }
        let connection = self.bluez_connection()?.inner().clone();
        let (changes_tx, changes_rx) = async_channel::bounded(MAX_PENDING_CHANGES);
        let overflowed = Arc::new(AtomicBool::new(false));
        let monitor_overflowed = overflowed.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (cancel_tx, cancel_rx) = async_channel::bounded(1);
        thread::Builder::new()
            .name("bluez-events".into())
            .spawn(move || {
                let result = async_io::block_on(watch_bluez(
                    connection,
                    changes_tx,
                    &monitor_overflowed,
                    &ready_tx,
                    cancel_rx,
                ));
                if let Err(error) = result {
                    let _ = ready_tx.send(Err(error));
                }
            })?;
        ready_rx
            .recv()
            .map_err(|_| io::Error::other("BlueZ monitor stopped during setup"))??;
        self.event_watch = Some(EventWatch {
            changes: changes_rx,
            overflowed,
            cancel: cancel_tx,
        });
        Ok(())
    }

    async fn wait_for_deadline_or_shutdown(&self, deadline: Option<SystemTime>) {
        future::race(
            async {
                if let Some(deadline) = deadline {
                    let delay = deadline
                        .duration_since(SystemTime::now())
                        .unwrap_or_default();
                    async_io::Timer::after(delay).await;
                } else {
                    future::pending::<()>().await;
                }
            },
            async {
                let _ = self.shutdown_signal.recv().await;
            },
        )
        .await;
    }

    fn bluez_connection(&mut self) -> io::Result<zbus::blocking::Connection> {
        if self.bluez.is_none() {
            self.bluez = Some(zbus::blocking::Connection::system().map_err(io::Error::other)?);
        }
        Ok(self.bluez.as_ref().expect("connection initialized").clone())
    }

    fn bluez_managed_objects(&mut self) -> io::Result<zbus::fdo::ManagedObjects> {
        let connection = self.bluez_connection()?;
        let proxy = zbus::blocking::fdo::ObjectManagerProxy::builder(&connection)
            .destination("org.bluez")
            .map_err(io::Error::other)?
            .path("/")
            .map_err(io::Error::other)?
            .build()
            .map_err(io::Error::other)?;
        proxy.get_managed_objects().map_err(io::Error::other)
    }
}

async fn watch_bluez(
    connection: zbus::Connection,
    changes: async_channel::Sender<BluezChange>,
    overflowed: &AtomicBool,
    ready: &mpsc::SyncSender<io::Result<()>>,
    cancel: async_channel::Receiver<()>,
) -> io::Result<()> {
    let signals = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.bluez")
        .map_err(io::Error::other)?
        .build();
    let owner = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|rule| rule.interface("org.freedesktop.DBus"))
        .and_then(|rule| rule.member("NameOwnerChanged"))
        .and_then(|rule| rule.arg(0, "org.bluez"))
        .map_err(io::Error::other)?
        .build();
    let mut signals = zbus::MessageStream::for_match_rule(signals, &connection, Some(256))
        .await
        .map_err(io::Error::other)?;
    let mut owner = zbus::MessageStream::for_match_rule(owner, &connection, None)
        .await
        .map_err(io::Error::other)?;
    ready.send(Ok(())).map_err(io::Error::other)?;
    loop {
        let next = future::race(signals.next(), async {
            future::race(
                async {
                    owner.next().await;
                },
                async {
                    cancel.recv().await.ok();
                },
            )
            .await;
            None
        })
        .await;
        let Some(Ok(message)) = next else {
            return Ok(());
        };
        if let Some(event) = signal_change(&message) {
            match changes.try_send(event) {
                Ok(()) => {}
                Err(async_channel::TrySendError::Closed(_)) => return Ok(()),
                Err(async_channel::TrySendError::Full(_)) => {
                    overflowed.store(true, Ordering::Release);
                    return Ok(());
                }
            }
        }
    }
}

fn signal_change(message: &zbus::Message) -> Option<BluezChange> {
    let header = message.header();
    let path = header.path()?.to_string();
    let member = header.member()?.as_str();
    match (header.interface()?.as_str(), member) {
        ("org.freedesktop.DBus.ObjectManager", "InterfacesAdded" | "InterfacesRemoved") => {
            Some(BluezChange::Topology)
        }
        ("org.freedesktop.DBus.Properties", "PropertiesChanged") => {
            let (interface, properties, invalidated) = message
                .body()
                .deserialize::<(
                    String,
                    HashMap<String, zbus::zvariant::OwnedValue>,
                    Vec<String>,
                )>()
                .ok()?;
            match interface.as_str() {
                "org.bluez.Device1" => {
                    let affects_connection = |property: &str| {
                        properties.contains_key(property)
                            || invalidated.iter().any(|name| name == property)
                    };
                    if !affects_connection("Connected") && !affects_connection("ServicesResolved") {
                        return None;
                    }
                    let disconnected = ["Connected", "ServicesResolved"].into_iter().any(|name| {
                        bool_property(&properties, name) == Some(false)
                            || invalidated.iter().any(|invalid| invalid == name)
                    });
                    Some(if disconnected {
                        BluezChange::Disconnected(path)
                    } else {
                        BluezChange::Topology
                    })
                }
                "org.bluez.GattCharacteristic1" => {
                    let payload = properties
                        .get("Value")?
                        .try_clone()
                        .and_then(Vec::<u8>::try_from)
                        .ok()?;
                    Some(BluezChange::GattValue {
                        path,
                        notification: ControlNotification {
                            received_at: SystemTime::now(),
                            payload,
                        },
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn characteristic_proxy<'a>(
    connection: &zbus::blocking::Connection,
    path: &'a str,
) -> io::Result<zbus::blocking::Proxy<'a>> {
    zbus::blocking::Proxy::new(
        connection,
        "org.bluez",
        path,
        "org.bluez.GattCharacteristic1",
    )
    .map_err(io::Error::other)
}

async fn async_characteristic_proxy<'a>(
    connection: &zbus::Connection,
    path: &'a str,
) -> io::Result<zbus::Proxy<'a>> {
    zbus::Proxy::new(
        connection,
        "org.bluez",
        path,
        "org.bluez.GattCharacteristic1",
    )
    .await
    .map_err(io::Error::other)
}

impl SystemBoundaries {
    fn managed_objects(&mut self) -> io::Result<BluezSnapshot> {
        let objects = self.bluez_managed_objects()?;
        let mut snapshot = BluezSnapshot::default();

        for (path, interfaces) in objects {
            let path = path.to_string();
            for (interface, properties) in interfaces {
                match interface.as_str() {
                    "org.bluez.Device1" => {
                        let (Some(address), Some(connected), Some(services_resolved)) = (
                            string_property(&properties, "Address"),
                            bool_property(&properties, "Connected"),
                            bool_property(&properties, "ServicesResolved"),
                        ) else {
                            continue;
                        };
                        snapshot.devices.push(Device {
                            path: path.clone(),
                            address,
                            connected,
                            services_resolved,
                        });
                    }
                    "org.bluez.GattService1" => {
                        let (Some(uuid), Some(device_path)) = (
                            string_property(&properties, "UUID"),
                            path_property(&properties, "Device"),
                        ) else {
                            continue;
                        };
                        snapshot.services.push(GattService {
                            path: path.clone(),
                            device_path,
                            uuid,
                        });
                    }
                    "org.bluez.GattCharacteristic1" => {
                        let (Some(uuid), Some(service_path)) = (
                            string_property(&properties, "UUID"),
                            path_property(&properties, "Service"),
                        ) else {
                            continue;
                        };
                        snapshot.characteristics.push(GattCharacteristic {
                            path: path.clone(),
                            service_path,
                            uuid,
                        });
                    }
                    _ => {}
                }
            }
        }
        Ok(snapshot)
    }
}

fn string_property(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    name: &str,
) -> Option<String> {
    <&str>::try_from(properties.get(name)?)
        .ok()
        .map(str::to_owned)
}

fn bool_property(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    name: &str,
) -> Option<bool> {
    bool::try_from(properties.get(name)?).ok()
}

fn path_property(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    name: &str,
) -> Option<String> {
    <&zbus::zvariant::ObjectPath<'_>>::try_from(properties.get(name)?)
        .ok()
        .map(ToString::to_string)
}

impl TranscriptOutput for SystemBoundaries {
    fn transcribe(&mut self, wav: &[u8]) -> Result<String, String> {
        if self
            .event_watch
            .as_ref()
            .is_some_and(|watch| watch.overflowed.load(Ordering::Acquire))
        {
            return Err("BlueZ event queue overflowed during capture".into());
        }
        self.transcriber.transcribe(wav)
    }

    fn commit_text(&mut self, text: &str) -> io::Result<()> {
        if self.cancellation_requested() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Text commit cancelled",
            ));
        }
        let output = process::Command::new("fcitx5-commit")
            .arg("--text")
            .arg(text)
            .output()
            .map_err(|error| io::Error::other(format!("could not run fcitx5-commit: {error}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "fcitx5-commit exited with {}",
                output.status
            )));
        }
        Ok(())
    }

    fn cancellation_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Relaxed)
    }
}

impl Clock for SystemBoundaries {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn wait_until(&mut self, deadline: SystemTime) -> io::Result<()> {
        if !self.cancellation_requested() {
            async_io::block_on(self.wait_for_deadline_or_shutdown(Some(deadline)));
        }
        Ok(())
    }
}

impl OperationalEvents for SystemBoundaries {
    fn emit(&mut self, event: OperationalEvent) {
        match event {
            OperationalEvent::DaemonStarted {
                at,
                max_duration_secs,
            } => eprintln!(
                "event=daemon_started at_unix_ms={} max_duration_secs={}",
                unix_millis(at),
                max_duration_secs
            ),
            OperationalEvent::WaitingForRemote { at } => {
                eprintln!("event=waiting_for_remote at_unix_ms={}", unix_millis(at))
            }
            OperationalEvent::RemoteConnected { at, address } => eprintln!(
                "event=remote_connected at_unix_ms={} address={:?}",
                unix_millis(at),
                address
            ),
            OperationalEvent::RemoteReady {
                at,
                address,
                profile: _,
            } => eprintln!(
                "event=remote_ready at_unix_ms={} address={:?}",
                unix_millis(at),
                address
            ),
            OperationalEvent::AtvvRemoteRetryScheduled {
                at,
                next_attempt_at,
                failure,
            } => eprintln!(
                "event=remote_retry_scheduled at_unix_ms={} next_attempt_unix_ms={} failure={:?}",
                unix_millis(at),
                unix_millis(next_attempt_at),
                failure
            ),
            OperationalEvent::AtvvProfileUnsupported {
                at,
                address,
                reason,
            } => eprintln!(
                "event=atvv_profile_unsupported at_unix_ms={} address={:?} reason={:?}",
                unix_millis(at),
                address,
                reason
            ),
            OperationalEvent::CaptureStarted { at, stream_id } => eprintln!(
                "event=capture_started at_unix_ms={} stream_id={}",
                unix_millis(at),
                stream_id
            ),
            OperationalEvent::CaptureStopped { at } => {
                eprintln!("event=capture_stopped at_unix_ms={}", unix_millis(at))
            }
            OperationalEvent::TranscriptionStarted { at } => eprintln!(
                "event=transcription_started at_unix_ms={} state=active",
                unix_millis(at)
            ),
            OperationalEvent::CaptureCompleted {
                at,
                stream_id,
                samples,
            } => eprintln!(
                "event=capture_completed at_unix_ms={} stream_id={} samples={}",
                unix_millis(at),
                stream_id,
                samples
            ),
            OperationalEvent::ControlNotificationIgnored { at, issue } => eprintln!(
                "event=control_notification_ignored at_unix_ms={} issue={:?}",
                unix_millis(at),
                issue
            ),
            OperationalEvent::AudioNotificationIgnored { at, issue } => eprintln!(
                "event=audio_notification_ignored at_unix_ms={} issue={:?}",
                unix_millis(at),
                issue
            ),
            OperationalEvent::DecoderSynchronized { at } => {
                eprintln!("event=decoder_synchronized at_unix_ms={}", unix_millis(at))
            }
            OperationalEvent::TranscriptionFailed {
                at,
                address,
                duration,
                audio_bytes,
                stage,
                error,
            } => eprintln!(
                "event=transcription_failed at_unix_ms={} state=idle address={:?} duration_ms={} audio_bytes={} stage={:?} error={:?}",
                unix_millis(at),
                address,
                duration.as_millis(),
                audio_bytes,
                stage,
                error
            ),
            OperationalEvent::TranscriptionSucceeded {
                at,
                address,
                duration,
                audio_bytes,
                outcome,
            } => eprintln!(
                "event=transcription_succeeded at_unix_ms={} state=idle address={:?} duration_ms={} audio_bytes={} outcome={:?}",
                unix_millis(at),
                address,
                duration.as_millis(),
                audio_bytes,
                outcome
            ),
            OperationalEvent::DaemonStopped { at } => {
                eprintln!("event=daemon_stopped at_unix_ms={}", unix_millis(at))
            }
        }
    }
}

fn unix_millis(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcription::AliyunConfig;

    fn watched_system(
        overflowed: bool,
    ) -> (
        SystemBoundaries,
        async_channel::Sender<BluezChange>,
        async_channel::Sender<()>,
    ) {
        let (changes_tx, changes) = async_channel::bounded(1);
        let (cancel, _) = async_channel::bounded(1);
        let (shutdown_tx, shutdown_signal) = async_channel::bounded(1);
        let boundaries = SystemBoundaries {
            attachment: AttachmentMonitor::default(),
            bluez: None,
            event_watch: Some(EventWatch {
                changes,
                overflowed: Arc::new(AtomicBool::new(overflowed)),
                cancel,
            }),
            watched_remote: None,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            shutdown_signal,
            transcriber: AliyunTranscriber::new(AliyunConfig {
                app_key: "app".into(),
                access_key_id: "id".into(),
                access_key_secret: "secret".into(),
            }),
        };
        (boundaries, changes_tx, shutdown_tx)
    }

    #[test]
    fn overflow_aborts_pending_capture_events() {
        let (mut boundaries, changes, _shutdown) = watched_system(true);
        assert!(changes.try_send(BluezChange::Topology).is_ok());
        let error = boundaries.wait_for_change_until(None).unwrap_err();
        assert_eq!(error.to_string(), "BlueZ event queue overflowed");
    }

    #[test]
    fn shutdown_signal_wakes_an_idle_bluetooth_wait() {
        let (mut boundaries, _changes, shutdown) = watched_system(false);
        let shutdown_requested = boundaries.shutdown_requested.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            shutdown_requested.store(true, Ordering::Relaxed);
            shutdown.try_send(()).unwrap();
        });

        let deadline = SystemTime::now() + Duration::from_secs(1);
        assert_eq!(
            boundaries.wait_for_change_until(Some(deadline)).unwrap(),
            Some(AtvvChange::Stopped)
        );
        trigger.join().unwrap();
    }
}
