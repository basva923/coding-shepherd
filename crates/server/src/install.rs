//! Worker distribution: the install scripts behind the one-line `curl`
//! commands, the worker binaries they download, and the signed manifests
//! running workers update themselves from.
//!
//! Binaries are looked up next to the server executable (and in
//! `<data>/workers`) as `shepherd-worker-<os>-<arch>`; a plain
//! `shepherd-worker` next to the server counts as a build for the server's
//! own platform. They are assumed to be of the server's version, which is
//! how the installer and the build script lay them out.
//!
//! Two ways to add a machine:
//! - a **one-time code**, valid for 15 minutes, for a machine you add by
//!   hand;
//! - a **join key**, reusable until revoked, for machines that come and go
//!   such as dev containers.
//!
//! Neither is ever part of a URL, where proxies and access logs would see
//! it. There is one install script, `/join.sh`, the same for everyone: a
//! code is given to it as an argument, a key comes from the environment or
//! from an env file. The secret then only travels inside the worker's
//! (encrypted) connection to this server.

use crate::app::app;
use crate::store;
use salvo::http::StatusCode;
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::hyper::body::Bytes;
use salvo::prelude::*;
use serde_json::json;
use shepherd_protocol::enc;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const KNOWN_TARGETS: [&str; 2] = ["linux-x86_64", "linux-aarch64"];

/// How long an install command stays valid.
const ENROLL_TTL_MS: i64 = 15 * 60 * 1000;
const JOIN_KEY_PREFIX: &str = "shk_";

/// Create a single-use enrollment code for a worker called `name`.
/// Returns the code and when it expires.
pub fn create_enrollment(conn: &rusqlite::Connection, name: &str, actor: &str) -> rusqlite::Result<(String, i64)> {
    // 160 bits; the code is the only thing protecting enrollment.
    let code = enc::random_b32(32).to_ascii_lowercase();
    let expires_at = shepherd_protocol::now_ms() + ENROLL_TTL_MS;
    let name: String = name.trim().chars().take(80).collect();
    store::enrollment_insert(conn, &enc::sha256(code.as_bytes()), &name, expires_at)?;
    store::audit(conn, actor, "worker.enrollment_created", &name)?;
    Ok((code, expires_at))
}

/// Create a reusable join key. Returns its id and the key, which is shown
/// once: only its hash is stored.
pub fn create_join_key(conn: &rusqlite::Connection, name: &str, actor: &str) -> rusqlite::Result<(String, String)> {
    let key = format!("{JOIN_KEY_PREFIX}{}", enc::random_b32(32).to_ascii_lowercase());
    let id = enc::new_id("jk");
    let name: String = name.trim().chars().take(80).collect();
    store::join_key_insert(conn, &id, &enc::sha256(key.as_bytes()), &name)?;
    store::audit(conn, actor, "join_key.created", &name)?;
    Ok((id, key))
}

/// The one-line install command for an enrollment code. The code is an
/// argument of the script, not part of the address that is fetched.
pub fn command(public_url: &str, code: &str) -> String {
    format!("{} -s -- --code {code}", join_command(public_url))
}

/// The command a machine runs to join with a join key from its environment.
pub fn join_command(public_url: &str) -> String {
    format!("curl -fsSL {public_url}/join.sh | sh")
}

fn host_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn find_binary(target: &str) -> Option<PathBuf> {
    if !KNOWN_TARGETS.contains(&target) {
        return None;
    }
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_owned();
    let name = format!("shepherd-worker-{target}");
    let mut candidates = vec![exe_dir.join(&name), app().config.data_dir.join("workers").join(&name)];
    if target == host_target() {
        candidates.push(exe_dir.join("shepherd-worker"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn available_targets() -> Vec<&'static str> {
    KNOWN_TARGETS.iter().copied().filter(|t| find_binary(t).is_some()).collect()
}

/// A worker binary and its SHA-256, read once and shared by every download.
/// The endpoint is public: reading tens of megabytes from disk into a fresh
/// buffer per request would let anyone exhaust the server's memory.
#[derive(Clone)]
struct Binary {
    bytes: Bytes,
    sha256: String,
    /// What the file looked like when it was read; a change means a new build.
    stamp: String,
}

fn binary(path: &PathBuf) -> Option<Binary> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Binary>>> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let stamp = format!("{}:{:?}", meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(known) = cache.lock().unwrap().get(path).filter(|b| b.stamp == stamp) {
        return Some(known.clone());
    }
    let bytes = std::fs::read(path).ok()?;
    let loaded = Binary { sha256: enc::hex(&enc::sha256(&bytes)), bytes: Bytes::from(bytes), stamp };
    cache.lock().unwrap().insert(path.clone(), loaded.clone());
    Some(loaded)
}

fn checksum(path: &PathBuf) -> Option<String> {
    binary(path).map(|b| b.sha256)
}

/// The installer: download the worker for this machine, check it against
/// the checksum baked into the script, and hand over to `shepherd-worker
/// join`, which gets the code or key from its arguments, its environment or
/// an env file.
fn script(url: &str) -> String {
    let sums: String = KNOWN_TARGETS.iter().filter_map(|target| Some(format!("    {target}) want={} ;;\n", checksum(&find_binary(target)?)?))).collect();
    format!(
        r#"#!/bin/sh
# Coding Shepherd worker installer. Safe to run at every start of a machine.
# A machine has one worker; the folders its agents work in are its projects,
# added in the server's UI or here with --project.
# Everything after `sh -s --` is passed to `shepherd-worker join`:
#   curl -fsSL {url}/join.sh | sh -s -- --code <one-time code>
#   curl -fsSL {url}/join.sh | sh -s -- --name shop --project ~/code/shop --env-file ~/code/shop/.env
# A join key is read from SHEPHERD_JOIN_KEY, in the environment or in the env file.
set -eu

url='{url}'

[ "$(uname -s)" = Linux ] || {{ echo "error: the worker currently supports Linux only" >&2; exit 1; }}
case "$(uname -m)" in
    x86_64|amd64) target=linux-x86_64 ;;
    aarch64|arm64) target=linux-aarch64 ;;
    *) echo "error: unsupported CPU architecture $(uname -m)" >&2; exit 1 ;;
esac
case "$target" in
{sums}    *) want= ;;
esac
[ -n "$want" ] || {{ echo "error: this server has no worker build for $target" >&2; exit 1; }}

dir="${{XDG_DATA_HOME:-$HOME/.local/share}}/shepherd-worker"
bin="$dir/shepherd-worker"
mkdir -p "$dir"
have=
[ -x "$bin" ] && have=$(sha256sum "$bin" | cut -d' ' -f1)
if [ "$have" != "$want" ]; then
    echo "Downloading the worker for $target ..."
    curl -fsSL "$url/dl/worker/$target" -o "$bin.download"
    got=$(sha256sum "$bin.download" | cut -d' ' -f1)
    if [ "$got" != "$want" ]; then
        rm -f "$bin.download"
        echo "error: checksum mismatch (expected $want, got $got)" >&2
        exit 1
    fi
    chmod 755 "$bin.download"
    mv -f "$bin.download" "$bin"
fi

exec "$bin" join --url "$url" "$@"
"#
    )
}

/// `GET /join.sh` — the install script. Public: it holds no secret.
#[handler]
pub async fn join_script_handler(res: &mut Response) {
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    res.render(Text::Plain(script(&app().config.public_url)));
}

/// `GET /dl/worker/{{target}}` — a worker binary. Public: it holds no secrets.
#[handler]
pub async fn download_handler(req: &mut Request, res: &mut Response) {
    let target = req.param::<String>("target").unwrap_or_default();
    let bytes = find_binary(&target).and_then(|path| tokio::task::block_in_place(|| binary(&path))).map(|b| b.bytes);
    match bytes {
        Some(bytes) => {
            let _ = res.add_header(CONTENT_TYPE, "application/octet-stream", true);
            let _ = res.add_header(CACHE_CONTROL, "no-store", true);
            let _ = res.write_body(bytes);
        }
        None => {
            res.status_code(StatusCode::NOT_FOUND);
            res.render(Text::Plain("no worker build for this platform\n"));
        }
    }
}

/// `GET /dl/worker/{{target}}/manifest` — version, checksum and publication
/// time of that build, signed with the server's identity key so a worker can
/// trust it whatever the network in between does. The publication time is
/// when the file was put on this server; it orders builds of one version.
#[handler]
pub async fn manifest_handler(req: &mut Request, res: &mut Response) {
    let target = req.param::<String>("target").unwrap_or_default();
    let described = find_binary(&target).and_then(|path| {
        tokio::task::block_in_place(|| {
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            let published = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
            Some((checksum(&path)?, published))
        })
    });
    let Some((sha256, published)) = described else {
        res.status_code(StatusCode::NOT_FOUND);
        res.render(Text::Plain("no worker build for this platform\n"));
        return;
    };
    let version = env!("CARGO_PKG_VERSION");
    let signature = enc::b64(&app().hub.identity.sign_release(&target, version, published, &sha256));
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    res.render(Json(json!({"version": version, "sha256": sha256, "published": published, "signature": signature})));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_keys_are_stored_as_hashes_and_can_be_revoked() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE join_keys (id TEXT PRIMARY KEY, key_hash BLOB NOT NULL UNIQUE, name TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
                last_used_at INTEGER, uses INTEGER NOT NULL DEFAULT 0, revoked_at INTEGER);
             CREATE TABLE audit (id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '');",
        )
        .unwrap();
        let (id, key) = create_join_key(&conn, " dev containers ", "owner").unwrap();
        assert!(key.starts_with("shk_") && key.len() == 36);
        let stored: Vec<u8> = conn.query_row("SELECT key_hash FROM join_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, enc::sha256(key.as_bytes()), "only the hash is stored");

        let hash = enc::sha256(key.as_bytes());
        assert_eq!(store::join_key_use(&conn, &hash).unwrap().as_deref(), Some(id.as_str()));
        assert_eq!(store::join_key_use(&conn, &hash).unwrap().as_deref(), Some(id.as_str()), "reusable");
        assert_eq!(store::join_key_use(&conn, &enc::sha256(b"shk_wrong")).unwrap(), None);
        let listed = store::join_key_list(&conn).unwrap();
        assert_eq!((listed.len(), listed[0].name.as_str(), listed[0].uses), (1, "dev containers", 2));

        assert!(store::join_key_revoke(&conn, &id).unwrap());
        assert!(!store::join_key_revoke(&conn, &id).unwrap());
        assert_eq!(store::join_key_use(&conn, &hash).unwrap(), None, "a revoked key no longer works");
        assert!(store::join_key_list(&conn).unwrap().is_empty());
    }

    #[test]
    fn no_secret_is_ever_part_of_an_address() {
        let once = command("https://shepherd.example.com", "abc123");
        assert_eq!(once, "curl -fsSL https://shepherd.example.com/join.sh | sh -s -- --code abc123");
        // What curl fetches is the same for everyone.
        let fetched = once.split(" | ").next().unwrap();
        assert!(!fetched.contains("abc123"));
        assert_eq!(fetched, join_command("https://shepherd.example.com").split(" | ").next().unwrap());
    }
}
