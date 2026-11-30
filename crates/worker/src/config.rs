//! Where a standalone worker keeps its identity, configuration and state.
//!
//! A machine has one worker per user: `$XDG_CONFIG_HOME/shepherd-worker`
//! (default `~/.config/...`) holds `config.json` and the private key
//! `identity.key` (mode 0600); `$XDG_STATE_HOME/shepherd-worker` (default
//! `~/.local/state/...`) holds session spools and worktrees.
//!
//! `--dir <path>` (or `SHEPHERD_WORKER_DIR`) keeps a worker somewhere else
//! instead, as `<path>/config` and `<path>/state`: for a second worker next
//! to the first (another server, tests).

use serde::{Deserialize, Serialize};
use shepherd_protocol::proxy::ProxyConfig;
use shepherd_protocol::sign::Identity;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    /// Base URL of the orchestrator, e.g. `https://shepherd.example.com`.
    pub url: String,
    pub worker_id: String,
    /// Pinned server identity key (Ed25519, base64url).
    pub server_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot_path: Option<String>,
    /// The folders projects must be in (empty = anywhere a project may be).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_roots: Vec<PathBuf>,
    #[serde(default)]
    pub enable_mock: bool,
    /// Follow the server's version (see [`crate::update`]).
    #[serde(default = "yes")]
    pub auto_update: bool,
    /// Publication time of the build last installed by self-update; an offer
    /// must be newer, so an old one cannot be replayed.
    #[serde(default)]
    pub installed_build: i64,
    /// The proxy this worker was told to use when it joined. The service
    /// that runs the worker does not have the joining shell's environment,
    /// so the settings are kept here. (The file is private: a proxy address
    /// may hold a password.)
    #[serde(default, skip_serializing_if = "ProxyConfig::is_unset")]
    pub proxy: ProxyConfig,
    /// Where this configuration is stored.
    #[serde(skip)]
    pub file: PathBuf,
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Config {
            url: String::new(),
            worker_id: String::new(),
            server_key: String::new(),
            copilot_path: None,
            allowed_roots: Vec::new(),
            enable_mock: false,
            auto_update: true,
            installed_build: 0,
            proxy: ProxyConfig::default(),
            file: PathBuf::new(),
        }
    }
}

pub struct Paths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

/// Where the installer puts the worker program.
pub fn data_dir() -> PathBuf {
    std::env::var("XDG_DATA_HOME").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".local/share")).join("shepherd-worker")
}

impl Paths {
    /// The worker kept in `dir`, or this user's worker when there is none.
    pub fn resolve(dir: Option<&str>) -> Paths {
        if let Some(dir) = dir.filter(|d| !d.is_empty()) {
            let base = PathBuf::from(dir);
            return Paths { config_dir: base.join("config"), state_dir: base.join("state") };
        }
        let home = home();
        let xdg = |var: &str, fallback: &str| std::env::var(var).ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(fallback));
        Paths {
            config_dir: xdg("XDG_CONFIG_HOME", ".config").join("shepherd-worker"),
            state_dir: xdg("XDG_STATE_HOME", ".local/state").join("shepherd-worker"),
        }
    }

    fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    fn key_file(&self) -> PathBuf {
        self.config_dir.join("identity.key")
    }

    pub fn load_config(&self) -> Result<Config, String> {
        let path = self.config_file();
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e} — has this worker joined a server?", path.display()))?;
        let mut config: Config = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        config.file = path;
        Ok(config)
    }

    pub fn save_config(&self, config: &Config) -> Result<(), String> {
        std::fs::create_dir_all(&self.config_dir).map_err(|e| e.to_string())?;
        write_config(&self.config_file(), config)
    }

    pub fn load_identity(&self) -> Result<Identity, String> {
        let path = self.key_file();
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Identity::from_pkcs8(&bytes).ok_or_else(|| format!("{} is not a valid key", path.display()))
    }

    pub fn save_identity(&self, identity: &Identity) -> Result<(), String> {
        std::fs::create_dir_all(&self.config_dir).map_err(|e| e.to_string())?;
        write_private(&self.key_file(), identity.pkcs8())
    }
}

impl Config {
    /// Store the configuration where it was loaded from.
    pub fn save(&self) -> Result<(), String> {
        if self.file.as_os_str().is_empty() { Err("this configuration has no file".into()) } else { write_config(&self.file, self) }
    }
}

fn write_config(path: &Path, config: &Config) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    write_private(path, &bytes)
}

/// Create (or replace) a file readable by its owner only. The permissions are
/// set at creation so the content is never world-readable, even briefly.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn identity_and_config_round_trip_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!("shepherd-config-test-{}", shepherd_protocol::enc::random_b32(8)));
        let paths = Paths::resolve(Some(&dir.to_string_lossy()));
        let identity = Identity::generate();
        paths.save_identity(&identity).unwrap();
        paths.save_config(&Config { url: "http://x".into(), worker_id: "wrk_1".into(), server_key: "k".into(), ..Default::default() }).unwrap();
        assert_eq!(paths.load_identity().unwrap().public_key(), identity.public_key());
        assert_eq!(paths.load_config().unwrap().worker_id, "wrk_1");
        let mode = std::fs::metadata(paths.key_file()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
