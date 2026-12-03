mod codex_settings;
pub mod hooks;
mod model_registry;
#[cfg(windows)]
mod process;
#[cfg(windows)]
pub use process::process_start;
#[cfg(windows)]
pub mod scheduler;
pub mod t3_session;
mod transcript;
#[cfg(windows)]
pub mod watchdog;
pub mod workers;
pub mod workerset;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub struct Layout {
    pub home: PathBuf,
    pub harness: PathBuf,
    pub bridge: PathBuf,
}
impl Layout {
    pub fn discover() -> io::Result<Self> {
        let home = match env::var_os("WF_HOME").filter(|p| !p.is_empty()) {
            Some(root) => std::path::absolute(root)?,
            None => env::home_dir()
                .ok_or_else(|| io::Error::other("home directory unavailable"))?
                .join(".wf"),
        };
        Ok(Self::new(home))
    }
    pub fn new(home: PathBuf) -> Self {
        Self {
            harness: home.join("state/harness"),
            bridge: home.join("state/bridge"),
            home,
        }
    }
    pub fn config(&self) -> io::Result<Config> {
        #[derive(Deserialize, Default)]
        struct Settings {
            #[serde(default)]
            harness: Config,
        }
        let path = self.home.join("config.toml");
        match fs::read_to_string(&path) {
            Ok(text) => {
                let settings: Settings = toml::from_str(text.trim_start_matches('\u{feff}'))
                    .map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("{}: {e}", path.display()),
                        )
                    })?;
                Ok(settings.harness)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchdogConfig {
    pub act: bool,
    pub observe_until: Option<chrono::DateTime<chrono::Utc>>,
}
impl WatchdogConfig {
    pub fn acting(&self) -> bool {
        self.act && self.observe_until.is_none_or(|t| t <= chrono::Utc::now())
    }
}
#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    #[serde(deserialize_with = "idle_seconds")]
    pub idle_seconds: u64,
    pub min_context_tokens: u64,
    pub worker_suffix: bool,
    pub watchdog: WatchdogConfig,
}
fn idle_seconds<'de, D: serde::Deserializer<'de>>(value: D) -> Result<u64, D::Error> {
    let requested = i64::deserialize(value)?;
    let seconds = requested.clamp(60, 7200);
    if requested != seconds {
        eprintln!("wf-harness: idle_seconds {requested} clamped to {seconds}");
    }
    Ok(seconds as u64)
}
impl Default for Config {
    fn default() -> Self {
        Self {
            idle_seconds: 55 * 60,
            min_context_tokens: 40_000,
            worker_suffix: false,
            watchdog: WatchdogConfig::default(),
        }
    }
}

fn read_default<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(serde_json::from_str(s.trim_start_matches('\u{feff}'))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}
fn read_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    read_default(path).unwrap_or_default()
}
fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

/// Keep the lock file in place. The OS releases its lock if the owner exits.
fn lock(path: &Path) -> io::Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn valid_component(id: &str) -> bool {
    let stem = id.split('.').next().unwrap_or("").to_ascii_uppercase();
    !stem.is_empty()
        && id.len() <= 128
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && (stem.starts_with("COM") || stem.starts_with("LPT")))
}
