use std::{
    io,
    time::{Duration, SystemTime},
};

use thiserror::Error;

pub mod button_mapping;
pub mod config;
pub mod system;
pub mod transcription;

pub(crate) const ATVV_SERVICE_UUID: &str = "ab5e0001-5a21-4f05-bc7d-af01f617b664";
pub(crate) const ATVV_CHARACTERISTIC_UUIDS: [&str; 3] = [
    "ab5e0002-5a21-4f05-bc7d-af01f617b664",
    "ab5e0003-5a21-4f05-bc7d-af01f617b664",
    "ab5e0004-5a21-4f05-bc7d-af01f617b664",
];

pub const fn get_caps_request() -> [u8; 6] {
    [0x0A, 0x01, 0x00, 0x00, 0x03, 0x03]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtvvVersion {
    V1_0,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtvvInteractionModel {
    HoldToTalk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtvvCodec {
    ImaDviAdpcm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtvvProfile {
    version: AtvvVersion,
    interaction_model: AtvvInteractionModel,
    codec: AtvvCodec,
    sample_rate_hz: u32,
    frame_bytes: usize,
    headerless_frames: bool,
}

impl AtvvProfile {
    pub const XIAOMI_V1_HTT_16KHZ_120: Self = Self {
        version: AtvvVersion::V1_0,
        interaction_model: AtvvInteractionModel::HoldToTalk,
        codec: AtvvCodec::ImaDviAdpcm,
        sample_rate_hz: 16_000,
        frame_bytes: 120,
        headerless_frames: true,
    };

    pub fn version(self) -> AtvvVersion {
        self.version
    }

    pub fn interaction_model(self) -> AtvvInteractionModel {
        self.interaction_model
    }

    pub fn codec(self) -> AtvvCodec {
        self.codec
    }

    pub fn sample_rate_hz(self) -> u32 {
        self.sample_rate_hz
    }

    pub fn frame_bytes(self) -> usize {
        self.frame_bytes
    }

    pub fn frames_are_headerless(self) -> bool {
        self.headerless_frames
    }
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    #[error("malformed ATVV capability response")]
    MalformedCapabilities,
    #[error("unsupported ATVV protocol version")]
    UnsupportedVersion,
    #[error("unsupported ATVV codec")]
    UnsupportedCodec,
    #[error("unsupported ATVV interaction model")]
    UnsupportedInteractionModel,
    #[error("unsupported ATVV audio frame shape")]
    UnsupportedFrameShape,
}

pub fn select_profile(capabilities: &[u8]) -> Result<AtvvProfile, ProfileError> {
    if capabilities.len() != 9 || capabilities.first() != Some(&0x0B) {
        return Err(ProfileError::MalformedCapabilities);
    }
    if capabilities[7..9] != [0x00, 0x00] {
        return Err(ProfileError::MalformedCapabilities);
    }
    if capabilities[1..3] != [0x01, 0x00] {
        return Err(ProfileError::UnsupportedVersion);
    }
    if capabilities[3] != 0x02 {
        return Err(ProfileError::UnsupportedCodec);
    }
    if capabilities[4] != 0x03 {
        return Err(ProfileError::UnsupportedInteractionModel);
    }
    if capabilities[5..7] != [0x00, 0x78] {
        return Err(ProfileError::UnsupportedFrameShape);
    }
    Ok(AtvvProfile::XIAOMI_V1_HTT_16KHZ_120)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluezSnapshot {
    pub devices: Vec<Device>,
    pub services: Vec<GattService>,
    pub characteristics: Vec<GattCharacteristic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub path: String,
    pub address: String,
    pub connected: bool,
    pub services_resolved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GattService {
    pub path: String,
    pub device_path: String,
    pub uuid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GattCharacteristic {
    pub path: String,
    pub service_path: String,
    pub uuid: String,
}

pub trait AtvvGatt {
    fn snapshot(&mut self) -> io::Result<BluezSnapshot>;
    fn watch_connection(
        &mut self,
        device_path: &str,
        control_path: &str,
        audio_path: &str,
    ) -> io::Result<()>;
    fn subscribe(&mut self, characteristic_path: &str) -> io::Result<()>;
    fn get_capabilities(&mut self, tx_path: &str, control_path: &str) -> io::Result<Vec<u8>>;
    fn wait_for_change_until(
        &mut self,
        deadline: Option<SystemTime>,
    ) -> io::Result<Option<AtvvChange>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtvvChange {
    TopologyChanged,
    ConnectionChanged,
    ControlNotification(ControlNotification),
    AudioNotification(Vec<u8>),
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlNotification {
    pub received_at: SystemTime,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedRemote {
    pub address: String,
    pub profile: AtvvProfile,
    endpoints: AtvvEndpoints,
}

#[derive(Debug, Error)]
pub enum AttachmentError {
    #[error("could not inspect BlueZ objects: {0}")]
    Inspect(#[source] io::Error),
    #[error("could not subscribe to ATVV control notifications: {0}")]
    SubscribeControl(#[source] io::Error),
    #[error("could not monitor ATVV Remote connection state: {0}")]
    WatchConnection(#[source] io::Error),
    #[error("could not subscribe to ATVV audio notifications: {0}")]
    SubscribeAudio(#[source] io::Error),
    #[error("ATVV capability exchange failed: {0}")]
    CapabilityExchange(#[source] io::Error),
    #[error("ATVV capability negotiation failed: {0}")]
    Profile(#[from] ProfileError),
    #[error("could not wait for an online ATVV Remote: {0}")]
    Wait(#[source] io::Error),
}

pub fn attach_online_remote(
    gatt: &mut impl AtvvGatt,
) -> Result<Option<AttachedRemote>, AttachmentError> {
    let snapshot = gatt.snapshot().map_err(AttachmentError::Inspect)?;
    attach_remote_from_snapshot(gatt, snapshot)
}

fn attach_remote_from_snapshot(
    gatt: &mut impl AtvvGatt,
    snapshot: BluezSnapshot,
) -> Result<Option<AttachedRemote>, AttachmentError> {
    let Some(remote) = snapshot.online_remote() else {
        return Ok(None);
    };
    gatt.watch_connection(
        &remote.device_path,
        &remote.endpoints.control_path,
        &remote.endpoints.audio_path,
    )
    .map_err(AttachmentError::WatchConnection)?;
    gatt.subscribe(&remote.endpoints.control_path)
        .map_err(AttachmentError::SubscribeControl)?;
    gatt.subscribe(&remote.endpoints.audio_path)
        .map_err(AttachmentError::SubscribeAudio)?;
    let capabilities = gatt
        .get_capabilities(&remote.endpoints.tx_path, &remote.endpoints.control_path)
        .map_err(AttachmentError::CapabilityExchange)?;
    let profile = select_profile(&capabilities)?;
    Ok(Some(AttachedRemote {
        address: remote.address,
        profile,
        endpoints: remote.endpoints,
    }))
}

#[derive(Debug, Default)]
pub struct AttachmentMonitor {
    ready_remote: Option<AttachedIdentity>,
    unsupported_atvv_remote: Option<AttachedIdentity>,
    pending_attachment: Option<BluezSnapshot>,
    waiting_reported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttachedIdentity {
    address: String,
    endpoints: AtvvEndpoints,
}

impl From<OnlineRemote> for AttachedIdentity {
    fn from(remote: OnlineRemote) -> Self {
        Self {
            address: remote.address,
            endpoints: remote.endpoints,
        }
    }
}

impl AttachmentMonitor {
    pub fn next_event(
        &mut self,
        gatt: &mut impl AtvvGatt,
        deadline: Option<SystemTime>,
    ) -> Result<Option<AtvvEvent>, AttachmentError> {
        loop {
            if let Some(ready) = self.ready_remote.as_ref() {
                let Some(change) = gatt
                    .wait_for_change_until(deadline)
                    .map_err(AttachmentError::Wait)?
                else {
                    return Ok(None);
                };
                match change {
                    AtvvChange::ConnectionChanged => {}
                    AtvvChange::ControlNotification(payload) => {
                        return Ok(Some(AtvvEvent::ControlNotification(payload)));
                    }
                    AtvvChange::AudioNotification(payload) => {
                        return Ok(Some(AtvvEvent::AudioNotification(payload)));
                    }
                    AtvvChange::Stopped => return Ok(Some(AtvvEvent::Stopped)),
                    AtvvChange::TopologyChanged => {
                        let snapshot = gatt.snapshot().map_err(AttachmentError::Inspect)?;
                        if snapshot.online_remote().is_some_and(|remote| {
                            remote.address == ready.address && remote.endpoints == ready.endpoints
                        }) {
                            continue;
                        }
                    }
                }
                self.ready_remote = None;
                self.waiting_reported = true;
                return Ok(Some(AtvvEvent::WaitingForRemote));
            }

            let (snapshot, is_pending) = match self.pending_attachment.take() {
                Some(snapshot) => (snapshot, true),
                None => (gatt.snapshot().map_err(AttachmentError::Inspect)?, false),
            };
            let attempted_identity = snapshot.online_remote().map(AttachedIdentity::from);
            if self.unsupported_atvv_remote.is_some()
                && self.unsupported_atvv_remote.as_ref() == attempted_identity.as_ref()
            {
                let Some(change) = gatt
                    .wait_for_change_until(deadline)
                    .map_err(AttachmentError::Wait)?
                else {
                    return Ok(None);
                };
                match change {
                    AtvvChange::ConnectionChanged => {
                        self.unsupported_atvv_remote = None;
                        self.waiting_reported = true;
                        return Ok(Some(AtvvEvent::WaitingForRemote));
                    }
                    AtvvChange::Stopped => return Ok(Some(AtvvEvent::Stopped)),
                    _ => continue,
                }
            }
            if let (false, Some(remote)) = (is_pending, attempted_identity.as_ref()) {
                let address = remote.address.clone();
                self.pending_attachment = Some(snapshot);
                return Ok(Some(AtvvEvent::RemoteConnected { address }));
            }
            match attach_remote_from_snapshot(gatt, snapshot) {
                Err(error) => {
                    if let (Some(identity), AttachmentError::Profile(reason)) =
                        (attempted_identity.clone(), &error)
                    {
                        if *reason != ProfileError::MalformedCapabilities {
                            let address = identity.address.clone();
                            self.unsupported_atvv_remote = Some(identity);
                            return Ok(Some(AtvvEvent::UnsupportedProfile {
                                address,
                                reason: *reason,
                            }));
                        }
                    }
                    let Ok(current_snapshot) = gatt.snapshot() else {
                        return Err(error);
                    };
                    let current_identity =
                        current_snapshot.online_remote().map(AttachedIdentity::from);
                    if current_identity == attempted_identity {
                        return Err(error);
                    }
                    self.waiting_reported = true;
                    return Ok(Some(AtvvEvent::WaitingForRemote));
                }
                Ok(Some(attached)) => {
                    self.ready_remote = Some(AttachedIdentity {
                        address: attached.address.clone(),
                        endpoints: attached.endpoints,
                    });
                    self.waiting_reported = false;
                    return Ok(Some(AtvvEvent::RemoteReady {
                        address: attached.address,
                        profile: attached.profile,
                    }));
                }
                Ok(None) if !self.waiting_reported => {
                    self.waiting_reported = true;
                    return Ok(Some(AtvvEvent::WaitingForRemote));
                }
                Ok(None) => {
                    let Some(change) = gatt
                        .wait_for_change_until(deadline)
                        .map_err(AttachmentError::Wait)?
                    else {
                        return Ok(None);
                    };
                    if change == AtvvChange::Stopped {
                        return Ok(Some(AtvvEvent::Stopped));
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AtvvEndpoints {
    tx_path: String,
    audio_path: String,
    control_path: String,
}

struct OnlineRemote {
    address: String,
    device_path: String,
    endpoints: AtvvEndpoints,
}

impl BluezSnapshot {
    fn atvv_endpoints(&self, device: &Device) -> Option<AtvvEndpoints> {
        self.services
            .iter()
            .filter(|service| {
                service.device_path == device.path
                    && service.uuid.eq_ignore_ascii_case(ATVV_SERVICE_UUID)
            })
            .find_map(|service| {
                let path_for = |uuid: &str| {
                    self.characteristics
                        .iter()
                        .find(|characteristic| {
                            characteristic.service_path == service.path
                                && characteristic.uuid.eq_ignore_ascii_case(uuid)
                        })
                        .map(|characteristic| characteristic.path.clone())
                };
                Some(AtvvEndpoints {
                    tx_path: path_for(ATVV_CHARACTERISTIC_UUIDS[0])?,
                    audio_path: path_for(ATVV_CHARACTERISTIC_UUIDS[1])?,
                    control_path: path_for(ATVV_CHARACTERISTIC_UUIDS[2])?,
                })
            })
    }

    fn online_remote(&self) -> Option<OnlineRemote> {
        let mut devices: Vec<_> = self
            .devices
            .iter()
            .filter(|device| device.connected && device.services_resolved)
            .collect();
        devices.sort_by(|left, right| left.address.cmp(&right.address));

        devices.into_iter().find_map(|device| {
            Some(OnlineRemote {
                address: device.address.clone(),
                device_path: device.path.clone(),
                endpoints: self.atvv_endpoints(device)?,
            })
        })
    }
}

const MAX_DURATION_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtvvEvent {
    WaitingForRemote,
    RemoteConnected {
        address: String,
    },
    RemoteReady {
        address: String,
        profile: AtvvProfile,
    },
    UnsupportedProfile {
        address: String,
        reason: ProfileError,
    },
    ControlNotification(ControlNotification),
    AudioNotification(Vec<u8>),
    Stopped,
}

pub trait AtvvTransport {
    fn next_event(&mut self, deadline: Option<SystemTime>) -> io::Result<Option<AtvvEvent>>;
}

pub trait TranscriptOutput {
    fn transcribe(&mut self, wav: &[u8]) -> Result<String, String>;
    fn commit_text(&mut self, text: &str) -> io::Result<()>;
    fn cancellation_requested(&self) -> bool;
}

pub trait Clock {
    fn now(&self) -> SystemTime;
    fn wait_until(&mut self, deadline: SystemTime) -> io::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationalEvent {
    DaemonStarted {
        at: SystemTime,
        max_duration_secs: u64,
    },
    WaitingForRemote {
        at: SystemTime,
    },
    RemoteConnected {
        at: SystemTime,
        address: String,
    },
    RemoteReady {
        at: SystemTime,
        address: String,
        profile: AtvvProfile,
    },
    AtvvRemoteRetryScheduled {
        at: SystemTime,
        next_attempt_at: SystemTime,
        failure: String,
    },
    AtvvProfileUnsupported {
        at: SystemTime,
        address: String,
        reason: ProfileError,
    },
    CaptureStarted {
        at: SystemTime,
        stream_id: u8,
    },
    CaptureStopped {
        at: SystemTime,
    },
    TranscriptionStarted {
        at: SystemTime,
    },
    CaptureCompleted {
        at: SystemTime,
        stream_id: u8,
        samples: usize,
    },
    ControlNotificationIgnored {
        at: SystemTime,
        issue: ControlNotificationIssue,
    },
    AudioNotificationIgnored {
        at: SystemTime,
        issue: AudioNotificationIssue,
    },
    DecoderSynchronized {
        at: SystemTime,
    },
    TranscriptionFailed {
        at: SystemTime,
        address: String,
        duration: Duration,
        audio_bytes: usize,
        stage: IntegrationStage,
        error: String,
    },
    TranscriptionSucceeded {
        at: SystemTime,
        address: String,
        duration: Duration,
        audio_bytes: usize,
        outcome: TranscriptionOutcome,
    },
    DaemonStopped {
        at: SystemTime,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationStage {
    Transcription,
    TextCommit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptionOutcome {
    NoSpeech,
    TextCommitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlNotificationIssue {
    TranscriptionBusy,
    DuplicateStart,
    OutOfOrder,
    Unknown,
    Malformed,
    InvalidSynchronization,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioNotificationIssue {
    Malformed {
        expected_bytes: usize,
        actual_bytes: usize,
    },
}

enum ControlMessage {
    Start { stream_id: u8 },
    Stop,
    Synchronize { predictor: i16, step_index: u8 },
    InvalidSynchronization,
    Malformed,
    Unknown,
}

impl ControlMessage {
    fn parse(payload: &[u8]) -> Self {
        match payload {
            [0x04, 0x03, 0x02, stream_id] => Self::Start {
                stream_id: *stream_id,
            },
            [0x00, 0x02] => Self::Stop,
            [0x0A, 0x02, _, _, predictor_high, predictor_low, step_index] => Self::Synchronize {
                predictor: i16::from_be_bytes([*predictor_high, *predictor_low]),
                step_index: *step_index,
            },
            [0x0A, ..] => Self::InvalidSynchronization,
            [0x04, ..] | [0x00, ..] | [] => Self::Malformed,
            _ => Self::Unknown,
        }
    }
}

pub trait OperationalEvents {
    fn emit(&mut self, event: OperationalEvent);
}

#[derive(Debug, Error)]
#[error("ATVV transport failed: {0}")]
pub struct RunError(#[source] io::Error);

pub struct Application<'a, B> {
    boundaries: &'a mut B,
}

#[derive(Debug, Default)]
pub struct ImaAdpcmDecoder {
    predictor: i32,
    step_index: i32,
}

impl ImaAdpcmDecoder {
    pub fn reset(&mut self, predictor: i16, step_index: u8) {
        self.predictor = i32::from(predictor);
        self.step_index = i32::from(step_index.min(88));
    }

    pub fn decode(&mut self, encoded: &[u8]) -> Vec<i16> {
        let mut samples = Vec::with_capacity(encoded.len() * 2);
        for byte in encoded {
            samples.push(self.decode_nibble(byte >> 4));
            samples.push(self.decode_nibble(byte & 0x0f));
        }
        samples
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        const STEP_TABLE: [i32; 89] = [
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55,
            60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
            337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411,
            1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
            5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500,
            20350, 22385, 24623, 27086, 29794, 32767,
        ];
        const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

        let step = STEP_TABLE[self.step_index as usize];
        let mut difference = step >> 3;
        if nibble & 1 != 0 {
            difference += step >> 2;
        }
        if nibble & 2 != 0 {
            difference += step >> 1;
        }
        if nibble & 4 != 0 {
            difference += step;
        }
        if nibble & 8 != 0 {
            self.predictor -= difference;
        } else {
            self.predictor += difference;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);
        self.step_index = (self.step_index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

struct Capture {
    stream_id: u8,
    address: String,
    profile: AtvvProfile,
    decoder: ImaAdpcmDecoder,
    samples: Vec<i16>,
    audio_bytes: usize,
    started_at: SystemTime,
}

impl Capture {
    fn deadline(&self) -> SystemTime {
        self.started_at + Duration::from_secs(MAX_DURATION_SECS)
    }

    fn sample_limit(&self) -> usize {
        self.profile.sample_rate_hz() as usize * MAX_DURATION_SECS as usize
    }
}

impl<'a, B> Application<'a, B>
where
    B: AtvvTransport + TranscriptOutput + Clock + OperationalEvents,
{
    pub fn new(boundaries: &'a mut B) -> Self {
        Self { boundaries }
    }

    pub fn run(mut self) -> Result<(), RunError> {
        self.boundaries.emit(OperationalEvent::DaemonStarted {
            at: self.boundaries.now(),
            max_duration_secs: MAX_DURATION_SECS,
        });
        let mut capture: Option<Capture> = None;
        let mut profile: Option<AtvvProfile> = None;
        let mut remote_address: Option<String> = None;
        let mut reject_starts_received_through: Option<SystemTime> = None;
        let mut recovery_attempt = 0;
        loop {
            let now = self.boundaries.now();
            if self.boundaries.cancellation_requested() {
                self.boundaries
                    .emit(OperationalEvent::DaemonStopped { at: now });
                return Ok(());
            }
            let deadline = capture.as_ref().map(Capture::deadline);
            if let Some(deadline) = deadline.filter(|deadline| now >= *deadline) {
                reject_starts_received_through = Some(self.process_completed_capture(
                    capture.take().expect("capture has a deadline"),
                    deadline,
                ));
                continue;
            }
            let event = match self.boundaries.next_event(deadline) {
                Ok(Some(event)) => event,
                Ok(None) => continue,
                Err(error) => {
                    capture = None;
                    profile = None;
                    let at = self.boundaries.now();
                    let next_attempt_at = at + recovery_delay(recovery_attempt, at);
                    recovery_attempt = recovery_attempt.saturating_add(1);
                    self.boundaries
                        .emit(OperationalEvent::AtvvRemoteRetryScheduled {
                            at,
                            next_attempt_at,
                            failure: error.to_string(),
                        });
                    self.boundaries
                        .wait_until(next_attempt_at)
                        .map_err(RunError)?;
                    continue;
                }
            };
            let at = self.boundaries.now();
            let operational_event = match event {
                AtvvEvent::WaitingForRemote => {
                    capture = None;
                    profile = None;
                    remote_address = None;
                    OperationalEvent::WaitingForRemote { at }
                }
                AtvvEvent::RemoteConnected { address } => {
                    if remote_address.is_none() {
                        recovery_attempt = 0;
                    }
                    capture = None;
                    profile = None;
                    remote_address = Some(address.clone());
                    OperationalEvent::RemoteConnected { at, address }
                }
                AtvvEvent::RemoteReady {
                    address,
                    profile: negotiated_profile,
                } => {
                    recovery_attempt = 0;
                    profile = Some(negotiated_profile);
                    remote_address = Some(address.clone());
                    OperationalEvent::RemoteReady {
                        at,
                        address,
                        profile: negotiated_profile,
                    }
                }
                AtvvEvent::UnsupportedProfile { address, reason } => {
                    capture = None;
                    profile = None;
                    remote_address = Some(address.clone());
                    OperationalEvent::AtvvProfileUnsupported {
                        at,
                        address,
                        reason,
                    }
                }
                AtvvEvent::ControlNotification(notification) => {
                    let issue = match ControlMessage::parse(&notification.payload) {
                        ControlMessage::Start { .. } if capture.is_some() => {
                            Some(ControlNotificationIssue::DuplicateStart)
                        }
                        ControlMessage::Start { .. }
                            if reject_starts_received_through
                                .is_some_and(|cutoff| notification.received_at <= cutoff) =>
                        {
                            Some(ControlNotificationIssue::TranscriptionBusy)
                        }
                        ControlMessage::Start { stream_id } if profile.is_some() => {
                            capture = Some(Capture {
                                stream_id,
                                address: remote_address
                                    .clone()
                                    .expect("ready profile has an ATVV Remote address"),
                                profile: profile.expect("profile checked before Capture"),
                                decoder: ImaAdpcmDecoder::default(),
                                samples: Vec::new(),
                                audio_bytes: 0,
                                started_at: notification.received_at,
                            });
                            self.boundaries
                                .emit(OperationalEvent::CaptureStarted { at, stream_id });
                            None
                        }
                        ControlMessage::Stop => {
                            if let Some(completed) = capture.take() {
                                reject_starts_received_through =
                                    Some(self.process_completed_capture(completed, at));
                                None
                            } else {
                                Some(ControlNotificationIssue::OutOfOrder)
                            }
                        }
                        ControlMessage::Synchronize {
                            predictor,
                            step_index,
                        } => {
                            if let Some(active) = capture.as_mut() {
                                active.decoder.reset(predictor, step_index);
                                self.boundaries
                                    .emit(OperationalEvent::DecoderSynchronized { at });
                                None
                            } else {
                                Some(ControlNotificationIssue::OutOfOrder)
                            }
                        }
                        ControlMessage::Start { .. } => Some(ControlNotificationIssue::OutOfOrder),
                        ControlMessage::InvalidSynchronization => {
                            Some(ControlNotificationIssue::InvalidSynchronization)
                        }
                        ControlMessage::Malformed => Some(ControlNotificationIssue::Malformed),
                        ControlMessage::Unknown => Some(ControlNotificationIssue::Unknown),
                    };
                    if let Some(issue) = issue {
                        self.boundaries
                            .emit(OperationalEvent::ControlNotificationIgnored { at, issue });
                    }
                    continue;
                }
                AtvvEvent::AudioNotification(frame) => {
                    if let Some(expected_bytes) = profile.map(AtvvProfile::frame_bytes) {
                        if frame.len() != expected_bytes {
                            self.boundaries
                                .emit(OperationalEvent::AudioNotificationIgnored {
                                    at,
                                    issue: AudioNotificationIssue::Malformed {
                                        expected_bytes,
                                        actual_bytes: frame.len(),
                                    },
                                });
                        } else if let Some(active) = capture.as_mut() {
                            active.audio_bytes += frame.len();
                            active.samples.extend(active.decoder.decode(&frame));
                            if active.samples.len() >= active.sample_limit() {
                                active.samples.truncate(active.sample_limit());
                                let completed = capture.take().expect("capture is active");
                                reject_starts_received_through =
                                    Some(self.process_completed_capture(completed, at));
                            }
                        }
                    }
                    continue;
                }
                AtvvEvent::Stopped => {
                    self.boundaries.emit(OperationalEvent::DaemonStopped { at });
                    return Ok(());
                }
            };
            self.boundaries.emit(operational_event);
        }
    }

    fn process_completed_capture(&mut self, completed: Capture, at: SystemTime) -> SystemTime {
        self.boundaries
            .emit(OperationalEvent::CaptureStopped { at });
        let samples = completed.samples.len();
        if samples == 0 {
            return self.boundaries.now();
        }
        self.boundaries
            .emit(OperationalEvent::TranscriptionStarted { at });
        let wav = pcm16_wav(completed.profile.sample_rate_hz(), &completed.samples);
        let result = self.transcribe_and_commit(&wav);
        let finished_at = self.boundaries.now();
        let duration = at.duration_since(completed.started_at).unwrap_or_default();
        let event = match result {
            Ok(outcome) => OperationalEvent::TranscriptionSucceeded {
                at: finished_at,
                address: completed.address,
                duration,
                audio_bytes: completed.audio_bytes,
                outcome,
            },
            Err((stage, error)) => OperationalEvent::TranscriptionFailed {
                at: finished_at,
                address: completed.address,
                duration,
                audio_bytes: completed.audio_bytes,
                stage,
                error,
            },
        };
        self.boundaries.emit(event);
        self.boundaries.emit(OperationalEvent::CaptureCompleted {
            at,
            stream_id: completed.stream_id,
            samples,
        });
        finished_at
    }

    fn transcribe_and_commit(
        &mut self,
        wav: &[u8],
    ) -> Result<TranscriptionOutcome, (IntegrationStage, String)> {
        let transcript = self
            .boundaries
            .transcribe(wav)
            .map_err(|error| (IntegrationStage::Transcription, error))?;
        if self.boundaries.cancellation_requested() {
            return Err((
                IntegrationStage::Transcription,
                "Transcription cancelled".into(),
            ));
        }
        let transcript = transcript.trim();
        if transcript.is_empty() {
            return Ok(TranscriptionOutcome::NoSpeech);
        }
        self.boundaries
            .commit_text(transcript)
            .map_err(|error| (IntegrationStage::TextCommit, error.to_string()))?;
        Ok(TranscriptionOutcome::TextCommitted)
    }
}

fn recovery_delay(attempt: usize, at: SystemTime) -> Duration {
    const SCHEDULE_SECONDS: [u64; 7] = [1, 2, 4, 8, 15, 30, 60];
    let base = Duration::from_secs(SCHEDULE_SECONDS.get(attempt).copied().unwrap_or(60));
    let maximum_jitter_millis = (base.as_millis() / 10) as u64;
    let timestamp_seed = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let seed = timestamp_seed ^ (attempt as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let jitter_millis = seed % (maximum_jitter_millis + 1);
    base + Duration::from_millis(jitter_millis)
}

fn pcm16_wav(sample_rate_hz: u32, samples: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36_u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate_hz.to_le_bytes());
    wav.extend_from_slice(&sample_rate_hz.saturating_mul(2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}
