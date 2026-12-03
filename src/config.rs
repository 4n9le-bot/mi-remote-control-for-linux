use crate::transcription::AliyunConfig;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub aliyun: AliyunConfig,
    #[serde(default)]
    pub buttons: BTreeMap<String, String>,
}

pub fn default_path() -> Result<PathBuf, Box<dyn Error>> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("HOME must be an absolute path")?;
    Ok(home.join(".config/remote-input/config.toml"))
}

pub fn load(path: &Path) -> Result<Config, Box<dyn Error>> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    // TOML diagnostics can quote the line containing an access key.
    let config = toml::from_str(&text).map_err(|_: toml::de::Error| {
        format!(
            "Invalid configuration in {}. See the example config.toml.",
            path.display()
        )
    })?;
    Ok(config)
}
