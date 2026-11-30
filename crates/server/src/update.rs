//! Updates: which version runs, which one is available and what changed, and
//! installing it.
//!
//! Releases are read from a *release feed*: a URL under which `release.json`
//! (version and release notes), `install.sh`, `SHA256SUMS` and the archives
//! are found. By default that is the latest GitHub release;
//! `SHEPHERD_UPDATE_URL` points it at a mirror, or turns checks `off`.
//!
//! Installing means running that release's installer, which verifies the
//! checksums, swaps the binaries and restarts the service. Workers then
//! update themselves from the server (see `shepherd_worker::update`), so one
//! action updates everything.

use crate::app::app;
use crate::http::{Api, ApiError};
use salvo::prelude::*;
use serde_json::{Value, json};
use shepherd_protocol::now_ms;
use shepherd_worker::update::is_newer;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The history of changes, shown in the UI as "what's new".
pub const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");
const DEFAULT_FEED: &str = "https://github.com/basva923/coding-shepherd/releases/latest/download";
const SERVICE: &str = "coding-shepherd.service";
const CHECK_EVERY: Duration = Duration::from_secs(12 * 3600);
const FAILED_MARK: &str = "UPDATE FAILED";

/// Where releases come from; `None` when checks are turned off.
pub fn feed() -> Option<String> {
    match crate::setting("SHEPHERD_UPDATE_URL").as_deref().map(str::trim) {
        Some("off") => None,
        Some(url) if !url.is_empty() => Some(url.trim_end_matches('/').to_owned()),
        _ => Some(DEFAULT_FEED.to_owned()),
    }
}

#[derive(Clone)]
pub struct Release {
    pub version: String,
    /// Markdown.
    pub notes: String,
}

async fn curl(url: &str) -> Result<Vec<u8>, String> {
    let output = tokio::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "30", "--proto", "=https,http", url])
        .envs(shepherd_protocol::proxy::current().env_vars())
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run curl ({e}); curl is needed to check for updates"))?;
    if output.status.success() { Ok(output.stdout) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) }
}

/// The newest release in the feed.
pub async fn latest(feed: &str) -> Result<Release, String> {
    let body = curl(&format!("{feed}/release.json")).await.map_err(|e| format!("could not reach the release feed: {e}"))?;
    let release: Value = serde_json::from_slice(&body).map_err(|_| "the release feed did not return a release description".to_owned())?;
    let text = |key: &str| release.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let version = text("version").trim_start_matches('v').to_owned();
    // The version ends up in messages and comparisons: digits and dots only.
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Err("the release feed did not name a version".into());
    }
    Ok(Release { version, notes: text("notes") })
}

/// How this copy was installed, which decides how it can be updated.
#[derive(Debug, PartialEq)]
pub enum Install {
    /// By the installer for one account, as a systemd user service.
    Personal,
    /// By the installer with `--system`.
    System,
    /// By the installer with `--no-service`, under this prefix.
    BinariesOnly(PathBuf),
    /// Some other way (built from source, copied by hand).
    Unmanaged,
}

fn classify(exe: &Path, home: &Path, user_unit: bool, system_unit: bool) -> Install {
    // The installer puts the server in <prefix>/lib/coding-shepherd/.
    let lib = exe.parent();
    let prefix = lib.filter(|dir| dir.ends_with("lib/coding-shepherd")).and_then(|dir| dir.parent()).and_then(Path::parent);
    match prefix {
        Some(prefix) if prefix == home.join(".local") && user_unit => Install::Personal,
        Some(prefix) if prefix == Path::new("/usr/local") && system_unit => Install::System,
        Some(prefix) => Install::BinariesOnly(prefix.to_owned()),
        None => Install::Unmanaged,
    }
}

pub fn install_kind() -> Install {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let config = std::env::var("XDG_CONFIG_HOME").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize()).unwrap_or_default();
    classify(&exe, &home, config.join("systemd/user").join(SERVICE).exists(), Path::new("/etc/systemd/system").join(SERVICE).exists())
}

/// The installer invocation that updates this copy from `feed` (a URL, or a
/// directory with release files when `local`).
fn installer_script(feed: &str, local: bool, kind: &Install) -> Result<String, String> {
    let quoted = format!("'{}'", feed.replace('\'', "'\\''"));
    let mode = match kind {
        Install::Personal => String::new(),
        Install::System => " --system".into(),
        Install::BinariesOnly(prefix) => format!(" --no-service --prefix '{}'", prefix.to_string_lossy().replace('\'', "'\\''")),
        Install::Unmanaged => {
            return Err("this copy was not installed by the installer, so it cannot update itself; update it the way you installed it".into());
        }
    };
    Ok(if local {
        format!("sh {quoted}/install.sh --from {quoted}{mode}")
    } else {
        format!("curl -fsSL {quoted}/install.sh | sh -s -- --base-url {quoted}{mode}")
    })
}

#[derive(Default)]
struct State {
    latest: Option<Release>,
    checked_at: Option<i64>,
    error: Option<String>,
    installing_since: Option<i64>,
}

#[derive(Default)]
pub struct Updates {
    state: Mutex<State>,
}

impl Updates {
    fn log_path() -> PathBuf {
        app().config.data_dir.join("update.log")
    }

    /// Look at the feed now.
    pub async fn check(&self) {
        let Some(feed) = feed() else { return };
        let result = latest(&feed).await;
        let mut state = self.state.lock().unwrap();
        state.checked_at = Some(now_ms());
        match result {
            Ok(release) => {
                state.error = None;
                state.latest = Some(release);
            }
            Err(e) => state.error = Some(e),
        }
    }

    /// Check shortly after start-up and then twice a day.
    pub fn watch(&'static self) {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            loop {
                self.check().await;
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }

    pub fn status(&self) -> Value {
        let current = env!("CARGO_PKG_VERSION");
        let kind = install_kind();
        let mut state = self.state.lock().unwrap();
        // An installer that did not restart us within a few minutes failed;
        // its log says why.
        let log = state.installing_since.and_then(|_| std::fs::read_to_string(Self::log_path()).ok()).unwrap_or_default();
        let failed = log.contains(FAILED_MARK) || state.installing_since.is_some_and(|since| now_ms() - since > 5 * 60 * 1000);
        if failed {
            state.installing_since = None;
            let tail: Vec<&str> = log.lines().rev().filter(|l| !l.contains(FAILED_MARK) && !l.trim().is_empty()).take(4).collect();
            state.error = Some(format!("the update did not complete: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" / ")));
        }
        let available = state.latest.as_ref().filter(|release| is_newer(&release.version, current));
        json!({
            "current": current,
            "enabled": feed().is_some(),
            "latest": state.latest.as_ref().map(|r| r.version.clone()),
            "available": available.map(|r| json!({"version": r.version, "notes": r.notes})),
            "checked_at": state.checked_at,
            "error": state.error,
            "installing": state.installing_since.is_some(),
            // Only a personal install can replace itself from the UI.
            "can_install": kind == Install::Personal,
            "command": match kind { Install::System => "sudo shepherd update", Install::Unmanaged => "", _ => "shepherd update" },
            "changelog": CHANGELOG,
        })
    }

    /// Install the available release. The installer runs as its own systemd
    /// unit, because it restarts this service halfway through.
    pub async fn install(&self) -> Result<(), String> {
        let feed = feed().ok_or("update checks are turned off (SHEPHERD_UPDATE_URL=off)")?;
        let kind = install_kind();
        if kind != Install::Personal {
            return Err("this server cannot update itself from here; run `shepherd update` on the machine".into());
        }
        let release = latest(&feed).await?;
        if !is_newer(&release.version, env!("CARGO_PKG_VERSION")) {
            return Err(format!("{} is already the newest version", env!("CARGO_PKG_VERSION")));
        }
        let log = Self::log_path();
        let log_text = log.to_string_lossy().replace('\'', "'\\''");
        let script = format!("{{ {}; }} > '{log_text}' 2>&1 || echo '{FAILED_MARK}' >> '{log_text}'", installer_script(&feed, false, &kind)?);
        // The installer downloads the release: it needs the proxy too.
        let proxy: Vec<String> = shepherd_protocol::proxy::current().env_vars().into_iter().map(|(name, value)| format!("--setenv={name}={value}")).collect();
        let started = tokio::process::Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet", "--unit", "coding-shepherd-update"])
            .args(&proxy)
            .args(["sh", "-c", &script])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("cannot start the updater: {e}"))?;
        if !started.status.success() {
            return Err(format!("cannot start the updater: {}", String::from_utf8_lossy(&started.stderr).trim()));
        }
        let mut state = self.state.lock().unwrap();
        state.installing_since = Some(now_ms());
        state.error = None;
        Ok(())
    }
}

// ---- HTTP -------------------------------------------------------------------------

async fn status(_req: &mut Request) -> Api {
    Ok(app().updates.status())
}
crate::endpoint!(status_handler => status);

async fn check(_req: &mut Request) -> Api {
    app().updates.check().await;
    Ok(app().updates.status())
}
crate::endpoint!(check_handler => check);

async fn install(_req: &mut Request) -> Api {
    app().updates.install().await.map_err(ApiError::bad)?;
    app().hub.db.write_behind(|c| crate::store::audit(c, "owner", "update.started", ""), |_| {});
    Ok(app().updates.status())
}
crate::endpoint!(install_handler => install);

// ---- command line -------------------------------------------------------------------

/// `shepherd update [--check] [--from <dir>]`
pub async fn command(options: &std::collections::HashMap<String, String>) -> Result<(), String> {
    let current = env!("CARGO_PKG_VERSION");
    let kind = install_kind();
    let run = |script: String| {
        let status =
            std::process::Command::new("sh").args(["-c", &script]).envs(shepherd_protocol::proxy::current().env_vars()).status().map_err(|e| e.to_string())?;
        if status.success() { Ok(()) } else { Err("the installer failed".to_owned()) }
    };
    if let Some(dir) = options.get("from") {
        return run(installer_script(dir.trim_end_matches('/'), true, &kind)?);
    }
    let feed = feed().ok_or("update checks are turned off (SHEPHERD_UPDATE_URL=off)")?;
    let release = latest(&feed).await?;
    if !is_newer(&release.version, current) {
        println!("Coding Shepherd {current} is up to date.");
        return Ok(());
    }
    println!("Coding Shepherd {} is available (this is {current}).\n", release.version);
    if !release.notes.is_empty() {
        println!("{}\n", release.notes);
    }
    if options.contains_key("check") {
        println!("Install it with: shepherd update");
        return Ok(());
    }
    run(installer_script(&feed, false, &kind)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_kinds_and_their_installer_commands() {
        let home = Path::new("/home/u");
        let personal = classify(Path::new("/home/u/.local/lib/coding-shepherd/shepherd"), home, true, false);
        assert_eq!(personal, Install::Personal);
        assert_eq!(classify(Path::new("/usr/local/lib/coding-shepherd/shepherd"), home, false, true), Install::System);
        assert_eq!(classify(Path::new("/opt/x/lib/coding-shepherd/shepherd"), home, false, false), Install::BinariesOnly("/opt/x".into()));
        assert_eq!(classify(Path::new("/home/u/.local/lib/coding-shepherd/shepherd"), home, false, false), Install::BinariesOnly("/home/u/.local".into()));
        assert_eq!(classify(Path::new("/home/u/src/target/debug/shepherd"), home, true, true), Install::Unmanaged);

        assert_eq!(
            installer_script("https://example.com/releases", false, &personal).unwrap(),
            "curl -fsSL 'https://example.com/releases'/install.sh | sh -s -- --base-url 'https://example.com/releases'"
        );
        assert!(installer_script("/tmp/rel", true, &Install::System).unwrap().ends_with("--from '/tmp/rel' --system"));
        assert!(installer_script("/tmp/it's", true, &Install::BinariesOnly("/opt/x".into())).unwrap().contains("'/tmp/it'\\''s'/install.sh"));
        assert!(installer_script("x", false, &Install::Unmanaged).is_err());
    }

    #[test]
    fn the_changelog_is_embedded() {
        assert!(CHANGELOG.contains("## ["));
    }
}
