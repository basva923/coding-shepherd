//! Self-update: a worker keeps itself at the build its server hands out, so
//! updating the server is all it takes to update a fleet.
//!
//! The server hands out worker builds (`/dl/worker/<target>`) and vouches for
//! each with a manifest signed by its identity key — the key this worker
//! pinned when it joined. A build is therefore only installed when the pinned
//! server says so, whatever the network in between does.
//!
//! An offer is taken when it is a different build than the running one and
//! newer: a higher version, or the same version published later than the
//! build installed last. That second rule lets a server roll out a rebuilt
//! worker without a version bump, while an old offer replayed by someone on
//! the network is never newer.
//!
//! The update is applied by replacing the executable and re-executing it, which
//! works the same under systemd, in a container and in the foreground.

use crate::config::Config;
use shepherd_protocol::{enc, sign};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Worker builds are tens of megabytes; anything far beyond is not one.
const MAX_BINARY: usize = 256 * 1024 * 1024;
const MAX_MANIFEST: usize = 64 * 1024;

pub fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// `1.2.10` > `1.2.9`; anything unparsable is never newer.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn parse(v: &str) -> Option<Vec<u64>> {
        v.trim().trim_start_matches('v').split('.').map(|part| part.parse().ok()).collect()
    }
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

pub(crate) struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub(crate) fn parse_url(url: &str) -> Result<Url, String> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!("{url:?} is not an http(s) URL"));
    };
    let (authority, path) = rest.split_once('/').map(|(a, p)| (a, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, port.parse().map_err(|_| format!("bad port in {url:?}"))?),
        _ => (authority, if tls { 443 } else { 80 }),
    };
    Ok(Url { tls, host: host.trim_matches(['[', ']']).to_owned(), port, path })
}

/// Undo `Transfer-Encoding: chunked`.
fn dechunk(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(body.len());
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&body[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(..size)?);
        body = body.get(size + 2..)?;
    }
}

/// A plain `GET`, enough to fetch a file from the worker's own server: one
/// request per connection, no redirects, the body limited to `max` bytes.
async fn get(url: &str, max: usize) -> Result<Vec<u8>, String> {
    // A server that stops answering must not hold the updater forever.
    tokio::time::timeout(Duration::from_secs(600), fetch(url, max)).await.map_err(|_| format!("{url}: the download took too long"))?
}

async fn fetch(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let target = parse_url(url)?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: shepherd-worker/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        target.path,
        target.host,
        env!("CARGO_PKG_VERSION")
    );
    let tcp = crate::net::connect(target.tls, &target.host, target.port).await?;
    let mut raw = Vec::new();
    let limit = (max + 16 * 1024) as u64;
    if target.tls {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let name = rustls::pki_types::ServerName::try_from(target.host.clone()).map_err(|_| format!("invalid host name {:?}", target.host))?;
        let mut stream = tokio_rustls::TlsConnector::from(crate::tls::client_config()).connect(name, tcp).await.map_err(|e| format!("TLS: {e}"))?;
        stream.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
        // Servers that close without a TLS goodbye still delivered the body.
        let _ = (&mut stream).take(limit).read_to_end(&mut raw).await;
    } else {
        let mut stream = tcp;
        stream.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
        (&mut stream).take(limit).read_to_end(&mut raw).await.map_err(|e| e.to_string())?;
    }
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("malformed HTTP response")?;
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let status = lines.next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or_default().to_owned();
    if status != "200" {
        return Err(format!("{url} answered HTTP {status}"));
    }
    let header = |name: &str| lines.clone().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_owned());
    let body = &raw[head_end + 4..];
    let body = if header("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        dechunk(body).ok_or("malformed chunked response")?
    } else {
        if let Some(length) = header("content-length").and_then(|v| v.parse::<usize>().ok())
            && body.len() != length
        {
            return Err(format!("{url}: the download was cut short"));
        }
        body.to_vec()
    };
    if body.len() > max {
        return Err(format!("{url}: larger than expected"));
    }
    Ok(body)
}

/// The running executable. After the file was replaced on disk the kernel
/// reports the old path with a marker; the path itself is still the one.
fn executable() -> Result<std::path::PathBuf, String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    let text = path.to_string_lossy();
    Ok(text.strip_suffix(" (deleted)").map(std::path::PathBuf::from).unwrap_or(path))
}

/// SHA-256 of the program that is running (not of whatever is on disk now).
fn running_build() -> Option<String> {
    static HASH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HASH.get_or_init(|| std::fs::read("/proc/self/exe").ok().map(|bytes| enc::hex(&enc::sha256(&bytes)))).clone()
}

/// A build the server offers.
struct Offer {
    version: String,
    sha256: String,
    published: i64,
}

/// Whether an offer should replace the running build.
fn wanted(offer: &Offer, running: Option<&str>, installed_build: i64) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    running != Some(offer.sha256.as_str()) && (is_newer(&offer.version, current) || (offer.version == current && offer.published > installed_build))
}

/// Install the server's worker build if it is newer than the running one.
/// Returns its version and where it was put when the executable was replaced.
pub async fn fetch_and_install(config: &mut Config) -> Result<Option<(String, std::path::PathBuf)>, String> {
    let base = config.url.trim_end_matches('/').to_owned();
    let target = target();
    let manifest = get(&format!("{base}/dl/worker/{target}/manifest"), MAX_MANIFEST).await?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).map_err(|e| format!("unreadable update manifest: {e}"))?;
    let field = |name: &str| manifest.get(name).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let offer = Offer { version: field("version"), sha256: field("sha256"), published: manifest.get("published").and_then(|v| v.as_i64()).unwrap_or(0) };
    let key = enc::unb64(&config.server_key).ok_or("the pinned server key is malformed")?;
    let signature = enc::unb64(&field("signature")).ok_or("malformed signature in the update manifest")?;
    if !sign::verify_release(&key, &target, &offer.version, offer.published, &offer.sha256, &signature) {
        return Err("the update manifest is not signed by this worker's server".into());
    }
    if !wanted(&offer, running_build().as_deref(), config.installed_build) {
        return Ok(None);
    }
    let binary = get(&format!("{base}/dl/worker/{target}"), MAX_BINARY).await?;
    if enc::hex(&enc::sha256(&binary)) != offer.sha256 {
        return Err("the downloaded worker does not match the signed checksum".into());
    }
    let exe = executable()?;
    // Write next to the executable and rename: the running program keeps its
    // old file, and a crash never leaves a half-written binary behind.
    let staged = exe.with_extension("update");
    std::fs::write(&staged, &binary).map_err(|e| format!("{}: {e}", staged.display()))?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    std::fs::rename(&staged, &exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    // Remember what was installed, so the same or an older offer is not taken again.
    config.installed_build = offer.published;
    if let Err(e) = config.save() {
        shepherd_protocol::warn!("could not record the installed build: {e}");
    }
    Ok(Some((offer.version, exe)))
}

/// Replace this process with the (updated) executable, same arguments.
pub fn restart(exe: &std::path::Path) -> String {
    // `exec` only returns on failure.
    std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec().to_string()
}

/// Look for a newer build and install it; then restart as soon as no session
/// is in the middle of a turn. Failures are retried at a relaxed pace.
pub async fn run(mut config: Config, busy: impl Fn() -> bool) {
    loop {
        match fetch_and_install(&mut config).await {
            Ok(Some((version, exe))) => {
                shepherd_protocol::info!("installed worker {version}; restarting when idle");
                while busy() {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                shepherd_protocol::error!("could not restart into the new build: {}", restart(&exe));
                return;
            }
            Ok(None) => return,
            Err(e) => shepherd_protocol::warn!("update: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.3.0", "0.2.9"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("v1.0.0", "0.9.0"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("0.2.0", "0.3.0"));
        assert!(!is_newer("garbage", "0.3.0") && !is_newer("", "0.3.0"));
    }

    #[test]
    fn offers_are_taken_only_when_different_and_newer() {
        let current = env!("CARGO_PKG_VERSION");
        let offer = |version: &str, published: i64| Offer { version: version.into(), sha256: "new".into(), published };
        // The build that is already running is never installed again.
        assert!(!wanted(&Offer { version: "99.0.0".into(), sha256: "same".into(), published: 9 }, Some("same"), 0));
        // A higher version always is.
        assert!(wanted(&offer("99.0.0", 0), Some("old"), 50));
        // The same version only when published after the build installed last.
        assert!(wanted(&offer(current, 100), Some("old"), 50));
        assert!(!wanted(&offer(current, 50), Some("old"), 50), "a replayed offer");
        assert!(!wanted(&offer(current, 10), Some("old"), 50), "an older offer");
        // An older version never is.
        assert!(!wanted(&offer("0.0.1", 999), Some("old"), 0));
    }

    #[test]
    fn urls_and_chunks() {
        let url = parse_url("https://shepherd.example.com/dl/worker/linux-x86_64").unwrap();
        assert_eq!((url.tls, url.host.as_str(), url.port, url.path.as_str()), (true, "shepherd.example.com", 443, "/dl/worker/linux-x86_64"));
        let url = parse_url("http://localhost:7700").unwrap();
        assert_eq!((url.tls, url.host.as_str(), url.port, url.path.as_str()), (false, "localhost", 7700, "/"));
        assert!(parse_url("ftp://x").is_err());
        assert_eq!(dechunk(b"5\r\nhello\r\n6;x=1\r\n world\r\n0\r\n\r\n").unwrap(), b"hello world");
        assert!(dechunk(b"5\r\nhel").is_none());
    }
}
