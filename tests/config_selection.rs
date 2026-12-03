use std::{env, fs, path::PathBuf};

use remote_input::config;

const ALIYUN: &str = r#"
[aliyun]
app_key = "example-app"
access_key_id = "example-id"
access_key_secret = "example-secret"
"#;

#[test]
fn default_configuration_is_in_the_users_home() {
    let home = PathBuf::from(env::var_os("HOME").expect("HOME is set for tests"));
    assert_eq!(
        config::default_path().unwrap(),
        home.join(".config/remote-input/config.toml")
    );
}

#[test]
fn configuration_loads_credentials_and_requested_button_mappings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, format!("{ALIYUN}\n[buttons]\nmenu = 'KEY_HOME'\n")).unwrap();

    let config = config::load(&path).expect("valid configuration should load");
    assert_eq!(config.aliyun.app_key, "example-app");
    assert_eq!(config.aliyun.access_key_id, "example-id");
    assert_eq!(config.aliyun.access_key_secret, "example-secret");
    assert_eq!(config.buttons["menu"], "KEY_HOME");
}

#[test]
fn configuration_defaults_to_no_custom_button_mappings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, ALIYUN).unwrap();

    let config = config::load(&path).expect("valid configuration should load");
    assert!(config.buttons.is_empty());
}

#[test]
fn missing_configuration_reports_the_path() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing.toml");

    let error = config::load(&path)
        .err()
        .expect("missing configuration should fail");
    assert!(error.to_string().contains(&*path.to_string_lossy()));
}

#[test]
fn invalid_configuration_does_not_quote_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        ALIYUN.replace("\"example-secret\"", "'example-secret"),
    )
    .unwrap();

    let error = config::load(&path)
        .err()
        .expect("invalid configuration should fail");
    let message = error.to_string();
    assert!(message.contains(&*path.to_string_lossy()));
    assert!(!message.contains("example-secret"));
}
