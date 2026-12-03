use std::sync::{Arc, atomic::AtomicBool};

use remote_input::transcription::{AliyunConfig, AliyunTranscriber};

fn config() -> AliyunConfig {
    toml::from_str(
        r#"
        app_key = "test-app"
        access_key_id = "test-id"
        access_key_secret = "secret-marker"
        "#,
    )
    .unwrap()
}

#[test]
fn missing_or_invalid_credentials_are_rejected_without_exposing_values() {
    let mut config = config();
    assert!(config.validate().is_ok());
    assert!(!format!("{config:?}").contains("secret-marker"));
    config.access_key_id.clear();
    let error = config.validate().unwrap_err();
    assert!(error.contains("AccessKey ID"));
    assert!(!error.contains("secret-marker"));
}

#[test]
fn overlong_wav_is_rejected_before_network_access() {
    let mut wav = vec![0; 44 + 60 * 16_000 * 2 + 2];
    wav[..4].copy_from_slice(b"RIFF");
    wav[8..12].copy_from_slice(b"WAVE");
    let mut transcriber = AliyunTranscriber::new(config());
    assert!(transcriber.transcribe(&wav).unwrap_err().contains("60 秒"));
}

#[test]
fn cancellation_is_observed_before_starting_network_access() {
    let mut transcriber =
        AliyunTranscriber::new(config()).with_cancellation(Arc::new(AtomicBool::new(true)));
    assert!(transcriber.transcribe(b"").unwrap_err().contains("取消"));
}
