use std::{
    collections::VecDeque,
    io,
    time::{Duration, SystemTime},
};

use remote_input::{
    Application, AtvvEvent, AtvvTransport, AudioNotificationIssue, Clock, ControlNotification,
    ControlNotificationIssue, IntegrationStage, OperationalEvent, OperationalEvents,
    TranscriptOutput, TranscriptionOutcome,
};

#[derive(Default)]
struct ControlledBoundaries {
    atvv_events: VecDeque<AtvvEvent>,
    events: Vec<OperationalEvent>,
    now: Duration,
    observed_deadlines: Vec<Option<SystemTime>>,
    timeout_after_events: Option<usize>,
    transport_failures: VecDeque<io::Error>,
    recovery_waits: Vec<SystemTime>,
    scripted_transport: VecDeque<io::Result<AtvvEvent>>,
    transcriptions: Vec<Vec<u8>>,
    transcripts: VecDeque<Result<String, String>>,
    transcription_duration: Duration,
    commits: Vec<String>,
    commit_error: Option<io::Error>,
    commit_duration: Duration,
    cancel_after_transcription: bool,
    cancelled: bool,
}

impl AtvvTransport for ControlledBoundaries {
    fn next_event(&mut self, deadline: Option<SystemTime>) -> io::Result<Option<AtvvEvent>> {
        self.observed_deadlines.push(deadline);
        if let Some(step) = self.scripted_transport.pop_front() {
            return step.map(Some);
        }
        if let Some(error) = self.transport_failures.pop_front() {
            return Err(error);
        }
        if let Some(deadline) = deadline {
            match self.timeout_after_events {
                Some(0) => {
                    self.timeout_after_events = None;
                    self.now = deadline
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .expect("controlled deadlines follow the Unix epoch");
                    return Ok(None);
                }
                Some(remaining) => self.timeout_after_events = Some(remaining - 1),
                None => {}
            }
        }
        let event = self
            .atvv_events
            .pop_front()
            .expect("transport script exhausted");
        if let AtvvEvent::ControlNotification(notification) = &event {
            self.now = self.now.max(
                notification
                    .received_at
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .expect("controlled notifications follow the Unix epoch"),
            );
        }
        Ok(Some(event))
    }
}

impl TranscriptOutput for ControlledBoundaries {
    fn transcribe(&mut self, wav: &[u8]) -> Result<String, String> {
        self.transcriptions.push(wav.to_vec());
        self.now += std::mem::take(&mut self.transcription_duration);
        self.cancelled = self.cancel_after_transcription;
        self.transcripts.pop_front().unwrap_or(Ok(String::new()))
    }

    fn commit_text(&mut self, text: &str) -> io::Result<()> {
        self.commits.push(text.into());
        self.now += std::mem::take(&mut self.commit_duration);
        self.commit_error.take().map_or(Ok(()), Err)
    }

    fn cancellation_requested(&self) -> bool {
        self.cancelled
    }
}

impl Clock for ControlledBoundaries {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.now
    }

    fn wait_until(&mut self, deadline: SystemTime) -> io::Result<()> {
        self.recovery_waits.push(deadline);
        self.now = deadline
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("controlled waits follow the Unix epoch");
        Ok(())
    }
}

impl OperationalEvents for ControlledBoundaries {
    fn emit(&mut self, event: OperationalEvent) {
        self.events.push(event);
    }
}

#[test]
fn scripted_atvv_transport_drives_observable_daemon_behavior() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::WaitingForRemote,
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("scripted transport should stop cleanly");

    assert_eq!(
        &boundaries.events[1..],
        &[
            OperationalEvent::WaitingForRemote {
                at: SystemTime::UNIX_EPOCH,
            },
            OperationalEvent::RemoteReady {
                at: SystemTime::UNIX_EPOCH,
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            OperationalEvent::DaemonStopped {
                at: SystemTime::UNIX_EPOCH,
            },
        ]
    );
}

#[test]
fn retryable_transport_failures_follow_the_recovery_schedule() {
    let mut boundaries = ControlledBoundaries {
        transport_failures: (0..8)
            .map(|attempt| {
                io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    format!("controlled transport failure {attempt}"),
                )
            })
            .collect(),
        atvv_events: VecDeque::from([AtvvEvent::Stopped]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("retryable failures should recover automatically");

    let scheduled: Vec<_> = boundaries
        .events
        .iter()
        .filter_map(|event| match event {
            OperationalEvent::AtvvRemoteRetryScheduled {
                at,
                next_attempt_at,
                failure,
            } => Some((*at, *next_attempt_at, failure.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(scheduled.len(), 8);
    let base_delays = [1, 2, 4, 8, 15, 30, 60, 60].map(Duration::from_secs);
    let actual_delays: Vec<_> = scheduled
        .iter()
        .map(|(at, next, _)| next.duration_since(*at).unwrap())
        .collect();
    for (actual, base) in actual_delays.iter().zip(base_delays) {
        assert!(*actual >= base);
        assert!(*actual <= base + base / 10);
    }
    assert!(
        actual_delays
            .iter()
            .zip(base_delays)
            .any(|(actual, base)| *actual > base),
        "the production schedule must apply jitter"
    );
    assert_eq!(
        scheduled
            .iter()
            .map(|(_, _, failure)| *failure)
            .collect::<Vec<_>>(),
        (0..8)
            .map(|attempt| format!("controlled transport failure {attempt}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(boundaries.recovery_waits.len(), 8);
}

#[test]
fn repeated_attachment_failures_back_off_until_the_profile_is_ready() {
    let failure = || {
        Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "controlled connection failure",
        ))
    };
    let mut boundaries = ControlledBoundaries {
        scripted_transport: VecDeque::from([
            failure(),
            Ok(AtvvEvent::RemoteConnected {
                address: "AA:BB:CC:DD:EE:FF".into(),
            }),
            failure(),
            Ok(AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            }),
            failure(),
            Ok(AtvvEvent::Stopped),
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("a later failure should remain retryable");

    let delays: Vec<_> = boundaries
        .events
        .iter()
        .filter_map(|event| match event {
            OperationalEvent::AtvvRemoteRetryScheduled {
                at,
                next_attempt_at,
                ..
            } => Some(next_attempt_at.duration_since(*at).unwrap()),
            _ => None,
        })
        .collect();
    assert_eq!(delays.len(), 3);
    assert!(delays[0] >= Duration::from_secs(1));
    assert!(delays[0] <= Duration::from_millis(1_100));
    assert!(delays[1] >= Duration::from_secs(1));
    assert!(delays[1] <= Duration::from_millis(1_100));
    assert!(delays[2] >= Duration::from_secs(1));
    assert!(delays[2] <= Duration::from_millis(1_100));
}

#[test]
fn proven_unsupported_profile_stops_recovery() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteConnected {
                address: "AA:BB:CC:DD:EE:FF".into(),
            },
            AtvvEvent::UnsupportedProfile {
                address: "AA:BB:CC:DD:EE:FF".into(),
                reason: remote_input::ProfileError::UnsupportedCodec,
            },
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("unsupported profile status should remain observable");

    assert!(boundaries.recovery_waits.is_empty());
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::AtvvProfileUnsupported {
                at: SystemTime::UNIX_EPOCH,
                address: "AA:BB:CC:DD:EE:FF".into(),
                reason: remote_input::ProfileError::UnsupportedCodec,
            })
    );
}

#[test]
fn disconnect_discards_capture_before_reattachment() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            AtvvEvent::WaitingForRemote,
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(1, vec![0x04, 0x03, 0x02, 2]),
            AtvvEvent::AudioNotification(vec![0x22; 120]),
            control_at(2, vec![0x00, 0x02]),
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("reattachment should leave the daemon usable");

    assert_eq!(boundaries.transcriptions.len(), 1);
    assert_eq!(wav_samples(&boundaries).len(), 240);
    assert_eq!(
        boundaries
            .events
            .iter()
            .filter_map(|event| match event {
                OperationalEvent::CaptureCompleted { stream_id, .. } => Some(*stream_id),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [2]
    );
}

#[test]
fn shutdown_discards_an_unfinished_capture() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("shutdown should stop cleanly");

    assert!(boundaries.transcriptions.is_empty());
    assert!(boundaries.commits.is_empty());
    assert!(
        !boundaries
            .events
            .iter()
            .any(|event| matches!(event, OperationalEvent::CaptureCompleted { .. }))
    );
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::DaemonStopped {
                at: SystemTime::UNIX_EPOCH,
            })
    );
}

#[test]
fn maximum_duration_transcribes_collected_audio_without_a_stop_notification() {
    let deadline = SystemTime::UNIX_EPOCH + Duration::from_secs(60);
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 0x65]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            AtvvEvent::Stopped,
        ]),
        timeout_after_events: Some(1),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("an expired Capture should complete and remain usable");

    assert_eq!(boundaries.transcriptions.len(), 1);
    assert!(boundaries.observed_deadlines.contains(&Some(deadline)));
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::CaptureCompleted {
                at: deadline,
                stream_id: 0x65,
                samples: 240,
            })
    );
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::TranscriptionSucceeded {
                at: deadline,
                address: "AA:BB:CC:DD:EE:FF".into(),
                duration: Duration::from_secs(60),
                audio_bytes: 120,
                outcome: TranscriptionOutcome::NoSpeech,
            })
    );
}

#[test]
fn queued_notifications_cannot_extend_capture_beyond_the_duration_limit() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            control_at(60, vec![0x99]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            control_at(61, vec![0x04, 0x03, 0x02, 2]),
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("queued notifications should not defeat the duration limit");

    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::CaptureCompleted {
                at: SystemTime::UNIX_EPOCH + Duration::from_secs(60),
                stream_id: 1,
                samples: 240,
            })
    );
    assert_eq!(boundaries.transcriptions[0].len(), 44 + 240 * 2);
}

#[test]
fn start_received_during_transcription_is_rejected_without_queueing_or_overlap() {
    let frame = vec![0x11; 120];
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
            AtvvEvent::AudioNotification(frame.clone()),
            control_at(1, vec![0x00, 0x02]),
            control_at_millis(1_500, vec![0x04, 0x03, 0x02, 2]),
            control_at_millis(2_500, vec![0x04, 0x03, 0x02, 3]),
            control_at_millis(3_500, vec![0x04, 0x03, 0x02, 4]),
            control_at(5, vec![0x04, 0x03, 0x02, 5]),
            AtvvEvent::AudioNotification(frame),
            control_at(6, vec![0x00, 0x02]),
            AtvvEvent::Stopped,
        ]),
        transcripts: VecDeque::from([Ok("first".into()), Ok("second".into())]),
        transcription_duration: Duration::from_secs(2),
        commit_duration: Duration::from_secs(1),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("busy starts should not disrupt the daemon");

    let completed_streams = boundaries
        .events
        .iter()
        .filter_map(|event| match event {
            OperationalEvent::CaptureCompleted { stream_id, .. } => Some(*stream_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(completed_streams, [1, 5]);
    assert_eq!(
        boundaries
            .events
            .iter()
            .filter(|event| matches!(
                event,
                OperationalEvent::ControlNotificationIgnored {
                    issue: ControlNotificationIssue::TranscriptionBusy,
                    ..
                }
            ))
            .count(),
        3
    );
}

#[test]
fn invalid_control_notifications_are_warned_and_do_not_corrupt_capture_state() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x00, 0x02]),
            control_at(1, vec![0x99, 0x01]),
            control_at(2, vec![0x04, 0x01]),
            control_at(3, vec![0x04, 0x03, 0x02, 7]),
            control_at(4, vec![0x04, 0x03, 0x02, 8]),
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            control_at(5, vec![0x00, 0x02]),
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("invalid controls should not terminate the daemon");

    let issues = boundaries
        .events
        .iter()
        .filter_map(|event| match event {
            OperationalEvent::ControlNotificationIgnored { issue, .. } => Some(*issue),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        issues,
        [
            ControlNotificationIssue::OutOfOrder,
            ControlNotificationIssue::Unknown,
            ControlNotificationIssue::Malformed,
            ControlNotificationIssue::DuplicateStart,
        ]
    );
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::CaptureCompleted {
                at: SystemTime::UNIX_EPOCH + Duration::from_secs(5),
                stream_id: 7,
                samples: 240,
            })
    );
}

#[test]
fn malformed_audio_is_warned_and_does_not_change_decoder_state() {
    let mut boundaries = capture_boundaries([
        AtvvEvent::AudioNotification(vec![0x77; 120]),
        AtvvEvent::AudioNotification(vec![0x00; 119]),
        AtvvEvent::AudioNotification(vec![0x00; 120]),
    ]);

    run_capture(&mut boundaries);

    assert_eq!(wav_samples(&boundaries).len(), 480);
    assert_eq!(wav_samples(&boundaries)[240], i16::MAX);
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::AudioNotificationIgnored {
                at: SystemTime::UNIX_EPOCH,
                issue: AudioNotificationIssue::Malformed {
                    expected_bytes: 120,
                    actual_bytes: 119,
                },
            })
    );
}

#[test]
fn malformed_audio_outside_a_capture_is_warned_without_stopping_the_daemon() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            AtvvEvent::AudioNotification(vec![0; 119]),
            AtvvEvent::Stopped,
        ]),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("malformed audio should not stop the daemon");

    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::AudioNotificationIgnored {
                at: SystemTime::UNIX_EPOCH,
                issue: AudioNotificationIssue::Malformed {
                    expected_bytes: 120,
                    actual_bytes: 119,
                },
            })
    );
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::DaemonStopped {
                at: SystemTime::UNIX_EPOCH,
            })
    );
}

#[test]
fn omitted_audio_notification_does_not_discard_capture_or_invent_loss_detection() {
    let mut boundaries = capture_boundaries([
        AtvvEvent::AudioNotification(vec![0x11; 120]),
        AtvvEvent::AudioNotification(vec![0x11; 120]),
    ]);

    run_capture(&mut boundaries);

    assert_eq!(wav_samples(&boundaries).len(), 480);
    assert!(!boundaries.events.iter().any(|event| matches!(
        event,
        OperationalEvent::AudioNotificationIgnored { .. }
            | OperationalEvent::ControlNotificationIgnored { .. }
    )));
}

#[test]
fn valid_audio_sync_resets_decoder_state_for_later_headerless_audio() {
    let mut boundaries = capture_boundaries([
        AtvvEvent::AudioNotification(vec![0x77; 120]),
        control_at(0, vec![0x0A, 0x02, 0x12, 0x34, 0x03, 0xE8, 20]),
        AtvvEvent::AudioNotification({
            let mut frame = vec![0; 120];
            frame[0] = 0x35;
            frame
        }),
    ]);

    run_capture(&mut boundaries);

    assert_eq!(&wav_samples(&boundaries)[240..242], [1_043, 1_104]);
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::DecoderSynchronized {
                at: SystemTime::UNIX_EPOCH,
            })
    );
}

#[test]
fn invalid_audio_sync_is_warned_and_leaves_decoder_state_safe() {
    let mut boundaries = capture_boundaries([
        AtvvEvent::AudioNotification(vec![0x77; 120]),
        control_at(0, vec![0x0A, 0x01, 0x00, 0x01, 0xFC, 0x18, 0]),
        AtvvEvent::AudioNotification(vec![0x00; 120]),
    ]);

    run_capture(&mut boundaries);

    assert_eq!(wav_samples(&boundaries)[240], i16::MAX);
    assert!(
        boundaries
            .events
            .contains(&OperationalEvent::ControlNotificationIgnored {
                at: SystemTime::UNIX_EPOCH,
                issue: ControlNotificationIssue::InvalidSynchronization,
            })
    );
}

#[test]
fn empty_expired_and_normally_stopped_captures_skip_transcription() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: VecDeque::from([
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
            control_at(61, vec![0x04, 0x03, 0x02, 2]),
            control_at(62, vec![0x00, 0x02]),
            AtvvEvent::Stopped,
        ]),
        timeout_after_events: Some(0),
        ..Default::default()
    };

    Application::new(&mut boundaries)
        .run()
        .expect("empty Captures should leave the daemon usable");

    assert!(boundaries.commits.is_empty());
    assert!(boundaries.transcriptions.is_empty());
    assert!(
        !boundaries
            .events
            .iter()
            .any(|event| matches!(event, OperationalEvent::CaptureCompleted { .. }))
    );
}

#[test]
fn completed_capture_transcribes_mono_16khz_wave_and_commits_once() {
    let mut boundaries = capture_boundaries([AtvvEvent::AudioNotification(vec![0x11; 120])]);
    boundaries
        .transcripts
        .push_back(Ok("  你好\n\n第二段  ".into()));

    run_capture(&mut boundaries);

    assert_eq!(boundaries.transcriptions.len(), 1);
    let wav = &boundaries.transcriptions[0];
    assert_eq!(&wav[..12], b"RIFF\x04\x02\0\0WAVE");
    assert_eq!(&wav[12..24], b"fmt \x10\0\0\0\x01\0\x01\0");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
    assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
    assert_eq!(&wav[36..44], b"data\xe0\x01\0\0");
    assert_eq!(wav_samples(&boundaries).len(), 240);
    assert_eq!(boundaries.commits, ["你好\n\n第二段"]);
    assert!(boundaries.events.iter().any(|event| matches!(
        event,
        OperationalEvent::TranscriptionSucceeded {
            outcome: TranscriptionOutcome::TextCommitted,
            ..
        }
    )));
}

#[test]
fn transcription_failure_skips_text_commit_and_leaves_the_daemon_usable() {
    let mut boundaries = capture_boundaries([AtvvEvent::AudioNotification(vec![0x11; 120])]);
    assert_eq!(boundaries.atvv_events.pop_back(), Some(AtvvEvent::Stopped));
    boundaries.atvv_events.extend([
        control_at(2, vec![0x04, 0x03, 0x02, 2]),
        AtvvEvent::AudioNotification(vec![0x11; 120]),
        control_at(3, vec![0x00, 0x02]),
        AtvvEvent::Stopped,
    ]);
    boundaries
        .transcripts
        .extend([Err("network timeout".into()), Ok("next".into())]);

    run_capture(&mut boundaries);

    assert_eq!(boundaries.transcriptions.len(), 2);
    assert_eq!(boundaries.commits, ["next"]);
    assert!(boundaries.events.iter().any(|event| matches!(
        event,
        OperationalEvent::TranscriptionFailed {
            stage: IntegrationStage::Transcription,
            error,
            ..
        } if error == "network timeout"
    )));
}

#[test]
fn blank_transcript_skips_text_commit() {
    let mut boundaries = capture_boundaries([AtvvEvent::AudioNotification(vec![0x11; 120])]);
    boundaries.transcripts.push_back(Ok(" \n ".into()));

    run_capture(&mut boundaries);

    assert!(boundaries.commits.is_empty());
    assert!(boundaries.events.iter().any(|event| matches!(
        event,
        OperationalEvent::TranscriptionSucceeded {
            outcome: TranscriptionOutcome::NoSpeech,
            ..
        }
    )));
}

#[test]
fn commit_failure_is_reported_without_retrying_or_logging_the_transcript() {
    let mut boundaries = capture_boundaries([AtvvEvent::AudioNotification(vec![0x11; 120])]);
    boundaries.transcripts.push_back(Ok("private".into()));
    boundaries.commit_error = Some(io::Error::other("fcitx service unavailable"));

    run_capture(&mut boundaries);

    assert_eq!(boundaries.commits, ["private"]);
    assert!(boundaries.events.iter().any(|event| matches!(
        event,
        OperationalEvent::TranscriptionFailed {
            stage: IntegrationStage::TextCommit,
            error,
            ..
        } if error == "fcitx service unavailable"
    )));
}

#[test]
fn shutdown_cancels_late_transcription_without_committing_text() {
    let mut boundaries = capture_boundaries([AtvvEvent::AudioNotification(vec![0x11; 120])]);
    boundaries.transcripts.push_back(Ok("late".into()));
    boundaries.cancel_after_transcription = true;

    run_capture(&mut boundaries);

    assert!(boundaries.commits.is_empty());
    assert!(matches!(
        boundaries.events.last(),
        Some(OperationalEvent::DaemonStopped { .. })
    ));
}

#[test]
fn a_burst_of_queued_audio_is_bounded_by_the_sixty_second_sample_limit() {
    let mut boundaries = ControlledBoundaries {
        atvv_events: [
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
        ]
        .into_iter()
        .chain(std::iter::repeat_n(
            AtvvEvent::AudioNotification(vec![0x11; 120]),
            4_002,
        ))
        .chain([control_at(0, vec![0x00, 0x02]), AtvvEvent::Stopped])
        .collect(),
        ..Default::default()
    };

    run_capture(&mut boundaries);

    assert_eq!(boundaries.transcriptions.len(), 1);
    assert_eq!(boundaries.transcriptions[0].len(), 44 + 2 * 16_000 * 60);
}

fn control_at(seconds: u64, payload: Vec<u8>) -> AtvvEvent {
    control_at_millis(seconds * 1_000, payload)
}

fn control_at_millis(milliseconds: u64, payload: Vec<u8>) -> AtvvEvent {
    AtvvEvent::ControlNotification(ControlNotification {
        received_at: SystemTime::UNIX_EPOCH + Duration::from_millis(milliseconds),
        payload,
    })
}

fn capture_boundaries<const N: usize>(audio_events: [AtvvEvent; N]) -> ControlledBoundaries {
    ControlledBoundaries {
        atvv_events: [
            AtvvEvent::RemoteReady {
                address: "AA:BB:CC:DD:EE:FF".into(),
                profile: remote_input::AtvvProfile::XIAOMI_V1_HTT_16KHZ_120,
            },
            control_at(0, vec![0x04, 0x03, 0x02, 1]),
        ]
        .into_iter()
        .chain(audio_events)
        .chain([control_at(1, vec![0x00, 0x02]), AtvvEvent::Stopped])
        .collect(),
        ..Default::default()
    }
}

fn run_capture(boundaries: &mut ControlledBoundaries) {
    Application::new(boundaries)
        .run()
        .expect("scripted capture should complete");
}

fn wav_samples(boundaries: &ControlledBoundaries) -> Vec<i16> {
    boundaries.transcriptions[0][44..]
        .chunks_exact(2)
        .map(|sample| i16::from_le_bytes([sample[0], sample[1]]))
        .collect()
}
