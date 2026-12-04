use crate::transcription::AliyunConfig;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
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

pub fn load_default() -> Result<Config, Box<dyn Error>> {
    let path = default_path()?;
    ensure_default_exists(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let config = load(&path)?;
    config
        .aliyun
        .validate()
        .map_err(|error| format!("{error}，请编辑 {}", path.display()))?;
    Ok(config)
}

fn ensure_default_exists(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        return Ok(());
    }
    let directory = path.parent().expect("the default config has a directory");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(include_bytes!("../packaging/config.toml"))?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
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
