use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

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
fn first_start_creates_a_private_config_with_power_disabled_and_preserves_edits() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".config/remote-input/config.toml");
    let mut start = Command::new(env!("CARGO_BIN_EXE_remote-input"));
    start.env("HOME", home.path());

    let first = start.output().unwrap();
    assert!(!first.status.success());
    let config = config::load(&path).unwrap();
    assert_eq!(config.buttons["power"], "disabled");
    assert!(config.aliyun.app_key.is_empty());
    assert!(config.aliyun.access_key_id.is_empty());
    assert!(config.aliyun.access_key_secret.is_empty());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let message = String::from_utf8(first.stderr).unwrap();
    assert!(message.contains("AppKey"));
    assert!(message.contains(path.to_str().unwrap()));

    let edited = "\
[aliyun]
app_key = 'my-app'
access_key_id = ''
access_key_secret = ''

[buttons]
power = 'original'
";
    fs::write(&path, edited).unwrap();
    let second = start.output().unwrap();
    assert!(!second.status.success());
    assert!(
        String::from_utf8(second.stderr)
            .unwrap()
            .contains("AccessKey ID")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
}

#[test]
fn apply_buttons_requires_an_existing_config() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".config/remote-input/config.toml");
    let result = Command::new(env!("CARGO_BIN_EXE_remote-input"))
        .env("HOME", home.path())
        .arg("apply-buttons")
        .arg(&path)
        .output()
        .unwrap();

    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains(path.to_str().unwrap())
    );
    assert!(!path.exists());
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
