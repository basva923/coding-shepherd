//! All SQL lives here, so the rest of the server deals in plain structs.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use shepherd_protocol::{Event, SessionKind, SessionSpec, WorkerInfo, kind};

type Sql<T> = rusqlite::Result<T>;

// ---------------------------------------------------------------------------
// meta
// ---------------------------------------------------------------------------

pub fn meta_get(conn: &Connection, key: &str) -> Sql<Option<Vec<u8>>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).optional()
}

pub fn meta_set(conn: &Connection, key: &str, value: &[u8]) -> Sql<()> {
    conn.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, value]).map(drop)
}

pub fn meta_delete(conn: &Connection, key: &str) -> Sql<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key]).map(drop)
}

/// How many entries the security log keeps.
pub const AUDIT_KEEP: u32 = 10_000;

/// Record a security-relevant action. What is recorded can come from
/// outside (a host name, a worker id), so every field is plain text of
/// bounded length, and the log prunes itself.
pub fn audit(conn: &Connection, actor: &str, action: &str, detail: &str) -> Sql<()> {
    let plain = |text: &str, max: usize| -> String { text.chars().filter(|c| !c.is_control()).take(max).collect() };
    conn.prepare_cached("INSERT INTO audit (ts, actor, action, detail) VALUES (?1, ?2, ?3, ?4)")?.execute(params![
        shepherd_protocol::now_ms(),
        plain(actor, 80),
        plain(action, 60),
        plain(detail, 300)
    ])?;
    if conn.last_insert_rowid() % 500 == 0 {
        audit_prune(conn, AUDIT_KEEP)?;
    }
    Ok(())
}

/// Keep the audit log bounded: drop everything but the newest `keep` rows.
pub fn audit_prune(conn: &Connection, keep: u32) -> Sql<()> {
    conn.execute("DELETE FROM audit WHERE id <= (SELECT max(id) FROM audit) - ?1", [keep]).map(drop)
}

#[derive(Debug, Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub ts: i64,
    pub actor: String,
    pub action: String,
    pub detail: String,
}

pub fn audit_recent(conn: &Connection, limit: u32) -> Sql<Vec<AuditRow>> {
    conn.prepare_cached("SELECT id, ts, actor, action, detail FROM audit ORDER BY id DESC LIMIT ?1")?
        .query_map([limit], |row| Ok(AuditRow { id: row.get(0)?, ts: row.get(1)?, actor: row.get(2)?, action: row.get(3)?, detail: row.get(4)? }))?
        .collect()
}

// ---------------------------------------------------------------------------
// users, passkeys, logins
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct User {
    pub id: String,
    pub name: String,
}

pub fn owner(conn: &Connection) -> Sql<Option<User>> {
    conn.query_row("SELECT id, name FROM users ORDER BY created_at LIMIT 1", [], |row| Ok(User { id: row.get(0)?, name: row.get(1)? })).optional()
}

pub fn user_insert(conn: &Connection, user: &User) -> Sql<()> {
    conn.execute("INSERT INTO users (id, name, created_at) VALUES (?1, ?2, ?3)", params![user.id, user.name, shepherd_protocol::now_ms()]).map(drop)
}

#[derive(Debug, Clone)]
pub struct Passkey {
    pub credential_id: Vec<u8>,
    pub user_id: String,
    pub algorithm: i64,
    pub public_key: Vec<u8>,
    pub sign_count: u32,
}

#[derive(Debug, Serialize)]
pub struct PasskeyView {
    /// base64url credential id.
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

pub fn passkey_insert(conn: &Connection, key: &Passkey, name: &str) -> Sql<()> {
    conn.execute(
        "INSERT INTO passkeys (credential_id, user_id, algorithm, public_key, sign_count, name, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![key.credential_id, key.user_id, key.algorithm, key.public_key, key.sign_count, name, shepherd_protocol::now_ms()],
    )
    .map(drop)
}

pub fn passkey_get(conn: &Connection, credential_id: &[u8]) -> Sql<Option<Passkey>> {
    conn.query_row("SELECT credential_id, user_id, algorithm, public_key, sign_count FROM passkeys WHERE credential_id = ?1", [credential_id], |row| {
        Ok(Passkey { credential_id: row.get(0)?, user_id: row.get(1)?, algorithm: row.get(2)?, public_key: row.get(3)?, sign_count: row.get(4)? })
    })
    .optional()
}

pub fn passkey_used(conn: &Connection, credential_id: &[u8], sign_count: u32) -> Sql<()> {
    conn.execute(
        "UPDATE passkeys SET sign_count = ?2, last_used_at = ?3 WHERE credential_id = ?1",
        params![credential_id, sign_count, shepherd_protocol::now_ms()],
    )
    .map(drop)
}

pub fn passkey_list(conn: &Connection, user_id: &str) -> Sql<Vec<PasskeyView>> {
    conn.prepare_cached("SELECT credential_id, name, created_at, last_used_at FROM passkeys WHERE user_id = ?1 ORDER BY created_at")?
        .query_map([user_id], |row| {
            Ok(PasskeyView {
                id: shepherd_protocol::enc::b64(&row.get::<_, Vec<u8>>(0)?),
                name: row.get(1)?,
                created_at: row.get(2)?,
                last_used_at: row.get(3)?,
            })
        })?
        .collect()
}

pub fn passkey_ids(conn: &Connection, user_id: &str) -> Sql<Vec<Vec<u8>>> {
    conn.prepare_cached("SELECT credential_id FROM passkeys WHERE user_id = ?1")?.query_map([user_id], |row| row.get(0))?.collect()
}

/// Delete a passkey unless it is the user's last one. Returns whether a row
/// was removed.
pub fn passkey_delete(conn: &Connection, user_id: &str, credential_id: &[u8]) -> Sql<bool> {
    let removed = conn.execute(
        "DELETE FROM passkeys WHERE credential_id = ?1 AND user_id = ?2 AND (SELECT count(*) FROM passkeys WHERE user_id = ?2) > 1",
        params![credential_id, user_id],
    )?;
    Ok(removed > 0)
}

#[derive(Debug, Clone)]
pub struct Login {
    pub token_hash: [u8; 32],
    pub user_id: String,
    pub expires_at: i64,
    /// The passkey that signed in; removing the passkey ends its logins.
    pub credential_id: Option<Vec<u8>>,
}

pub fn login_insert(conn: &Connection, login: &Login, user_agent: &str) -> Sql<()> {
    let now = shepherd_protocol::now_ms();
    conn.execute(
        "INSERT INTO logins (token_hash, user_id, created_at, expires_at, last_seen_at, user_agent, credential_id) VALUES (?1, ?2, ?3, ?4, ?3, ?5, ?6)",
        params![login.token_hash, login.user_id, now, login.expires_at, user_agent, login.credential_id],
    )
    .map(drop)
}

/// The logins that are still good. None lasts longer than `ttl_ms` from
/// when it was made, whatever was promised to it then: a server that starts
/// with a shorter lifetime applies it to the logins it already had.
pub fn login_all(conn: &Connection, ttl_ms: i64) -> Sql<Vec<Login>> {
    conn.execute("UPDATE logins SET expires_at = created_at + ?1 WHERE expires_at > created_at + ?1", [ttl_ms])?;
    login_delete_expired(conn, shepherd_protocol::now_ms())?;
    conn.prepare("SELECT token_hash, user_id, expires_at, credential_id FROM logins")?
        .query_map([], |row| Ok(Login { token_hash: row.get(0)?, user_id: row.get(1)?, expires_at: row.get(2)?, credential_id: row.get(3)? }))?
        .collect()
}

/// End every login made with one passkey.
pub fn login_delete_by_credential(conn: &Connection, credential_id: &[u8]) -> Sql<()> {
    conn.execute("DELETE FROM logins WHERE credential_id = ?1", [credential_id]).map(drop)
}

/// End every login but one ("sign out everywhere else").
pub fn login_delete_others(conn: &Connection, keep: &[u8; 32]) -> Sql<usize> {
    conn.execute("DELETE FROM logins WHERE token_hash <> ?1", [keep])
}

pub fn login_delete_expired(conn: &Connection, now: i64) -> Sql<()> {
    conn.execute("DELETE FROM logins WHERE expires_at < ?1", [now]).map(drop)
}

pub fn login_delete(conn: &Connection, token_hash: &[u8; 32]) -> Sql<()> {
    conn.execute("DELETE FROM logins WHERE token_hash = ?1", [token_hash]).map(drop)
}

// ---------------------------------------------------------------------------
// the vault (see `vault.rs`)
// ---------------------------------------------------------------------------

/// The vault key, sealed for one way to open the vault.
#[derive(Debug, Clone)]
pub struct VaultKeyRow {
    /// The passkey it is sealed for; `None`: the recovery code.
    pub credential_id: Option<Vec<u8>>,
    pub salt: Vec<u8>,
    pub sealed: Vec<u8>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct SecretRow {
    pub id: String,
    pub name: String,
    pub note: String,
    /// The value, sealed with the vault key.
    pub sealed: Vec<u8>,
    /// Ids of the projects it is shared with.
    pub projects: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
}

pub fn vault_keys(conn: &Connection) -> Sql<Vec<VaultKeyRow>> {
    conn.prepare("SELECT credential_id, salt, sealed, created_at FROM vault_keys ORDER BY created_at")?
        .query_map([], |row| Ok(VaultKeyRow { credential_id: row.get(0)?, salt: row.get(1)?, sealed: row.get(2)?, created_at: row.get(3)? }))?
        .collect()
}

/// Store a way to open the vault, in place of the one of the same passkey
/// (or of the recovery code before it).
pub fn vault_key_insert(conn: &Connection, key: &VaultKeyRow) -> Sql<()> {
    conn.execute("DELETE FROM vault_keys WHERE credential_id IS ?1", [&key.credential_id])?;
    conn.execute(
        "INSERT INTO vault_keys (credential_id, salt, sealed, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![key.credential_id, key.salt, key.sealed, key.created_at],
    )
    .map(drop)
}

/// Remove every secret and every way to open the vault.
pub fn vault_delete(conn: &Connection) -> Sql<()> {
    conn.execute("DELETE FROM secrets", [])?;
    conn.execute("DELETE FROM vault_keys", []).map(drop)
}

pub fn secret_all(conn: &Connection) -> Sql<Vec<SecretRow>> {
    let mut shared: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut statement = conn.prepare("SELECT secret_id, project_id FROM secret_projects ORDER BY project_id")?;
    for row in statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
        let (secret, project) = row?;
        shared.entry(secret).or_default().push(project);
    }
    conn.prepare("SELECT id, name, note, sealed, created_at, updated_at, last_used_at FROM secrets ORDER BY name COLLATE NOCASE, created_at")?
        .query_map([], |row| {
            let id: String = row.get(0)?;
            Ok(SecretRow {
                projects: shared.remove(&id).unwrap_or_default(),
                id,
                name: row.get(1)?,
                note: row.get(2)?,
                sealed: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
                last_used_at: row.get(6)?,
            })
        })?
        .collect()
}

pub fn secret_upsert(conn: &Connection, secret: &SecretRow) -> Sql<()> {
    conn.execute(
        "INSERT INTO secrets (id, name, note, sealed, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, note = excluded.note, sealed = excluded.sealed, updated_at = excluded.updated_at",
        params![secret.id, secret.name, secret.note, secret.sealed, secret.created_at, secret.updated_at],
    )?;
    conn.execute("DELETE FROM secret_projects WHERE secret_id = ?1", [&secret.id])?;
    secret
        .projects
        .iter()
        .try_for_each(|project| conn.execute("INSERT INTO secret_projects (secret_id, project_id) VALUES (?1, ?2)", params![secret.id, project]).map(drop))
}

pub fn secret_used(conn: &Connection, id: &str, at: i64) -> Sql<()> {
    conn.execute("UPDATE secrets SET last_used_at = ?2 WHERE id = ?1", params![id, at]).map(drop)
}

pub fn secret_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM secrets WHERE id = ?1", [id]).map(drop)
}

// ---------------------------------------------------------------------------
// workers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct WorkerRow {
    pub id: String,
    pub name: String,
    /// `remote` or `embedded`.
    pub kind: String,
    pub public_key: Vec<u8>,
    pub info: WorkerInfo,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    /// The join key this worker registered with, if it used one.
    pub join_key_id: Option<String>,
}

pub fn worker_all(conn: &Connection) -> Sql<Vec<WorkerRow>> {
    conn.prepare("SELECT id, name, kind, public_key, info, created_at, last_seen_at, join_key_id FROM workers WHERE revoked_at IS NULL ORDER BY created_at")?
        .query_map([], |row| {
            Ok(WorkerRow {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                public_key: row.get(3)?,
                info: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                created_at: row.get(5)?,
                last_seen_at: row.get(6)?,
                join_key_id: row.get(7)?,
            })
        })?
        .collect()
}

pub fn worker_upsert(conn: &Connection, worker: &WorkerRow) -> Sql<()> {
    conn.execute(
        "INSERT INTO workers (id, name, kind, public_key, info, created_at, last_seen_at, join_key_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, info = excluded.info, last_seen_at = excluded.last_seen_at,
            public_key = excluded.public_key, join_key_id = excluded.join_key_id",
        params![
            worker.id,
            worker.name,
            worker.kind,
            worker.public_key,
            serde_json::to_string(&worker.info).unwrap_or_default(),
            worker.created_at,
            worker.last_seen_at,
            worker.join_key_id
        ],
    )
    .map(drop)
}

/// Remove a worker and its projects. The row stays, marked: it is how a
/// worker that was offline is recognised when it comes back, and told to
/// uninstall itself (see [`worker_removed_key`]).
pub fn worker_remove(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM projects WHERE worker_id = ?1", [id])?;
    conn.execute("UPDATE workers SET revoked_at = ?2 WHERE id = ?1", params![id, shepherd_protocol::now_ms()]).map(drop)
}

/// The public key of a worker that was removed.
pub fn worker_removed_key(conn: &Connection, id: &str) -> Sql<Option<Vec<u8>>> {
    conn.query_row("SELECT public_key FROM workers WHERE id = ?1 AND revoked_at IS NOT NULL", [id], |row| row.get(0)).optional()
}

// ---------------------------------------------------------------------------
// projects
// ---------------------------------------------------------------------------

/// A folder on a worker that coding sessions run in.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub worker_id: String,
    /// The folder on the worker: absolute, as the worker resolved it.
    pub dir: String,
    pub created_at: i64,
}

pub fn project_all(conn: &Connection) -> Sql<Vec<ProjectRow>> {
    conn.prepare("SELECT id, name, worker_id, dir, created_at FROM projects")?
        .query_map([], |row| Ok(ProjectRow { id: row.get(0)?, name: row.get(1)?, worker_id: row.get(2)?, dir: row.get(3)?, created_at: row.get(4)? }))?
        .collect()
}

/// Store a project; one that exists only takes the new name.
pub fn project_upsert(conn: &Connection, project: &ProjectRow) -> Sql<()> {
    conn.execute(
        "INSERT INTO projects (id, name, worker_id, dir, created_at) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(id) DO UPDATE SET name = excluded.name",
        params![project.id, project.name, project.worker_id, project.dir, project.created_at],
    )
    .map(drop)
}

pub fn project_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM projects WHERE id = ?1", [id]).map(drop)
}

pub fn enrollment_insert(conn: &Connection, code_hash: &[u8; 32], name: &str, expires_at: i64) -> Sql<()> {
    let now = shepherd_protocol::now_ms();
    conn.execute("DELETE FROM enrollments WHERE expires_at < ?1 AND used_at IS NULL", [now])?;
    conn.execute("INSERT INTO enrollments (code_hash, name, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)", params![code_hash, name, now, expires_at])
        .map(drop)
}

/// Atomically consume a code. Returns the name it was created with.
pub fn enrollment_consume(conn: &Connection, code_hash: &[u8; 32], worker_id: &str) -> Sql<Option<String>> {
    let now = shepherd_protocol::now_ms();
    conn.query_row(
        "UPDATE enrollments SET used_at = ?2, worker_id = ?3 WHERE code_hash = ?1 AND used_at IS NULL AND expires_at > ?2 RETURNING name",
        params![code_hash, now, worker_id],
        |row| row.get(0),
    )
    .optional()
}

// ---------------------------------------------------------------------------
// join keys
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct JoinKey {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub uses: u32,
}

pub fn join_key_insert(conn: &Connection, id: &str, key_hash: &[u8; 32], name: &str) -> Sql<()> {
    conn.execute("INSERT INTO join_keys (id, key_hash, name, created_at) VALUES (?1, ?2, ?3, ?4)", params![id, key_hash, name, now()]).map(drop)
}

pub fn join_key_list(conn: &Connection) -> Sql<Vec<JoinKey>> {
    conn.prepare_cached("SELECT id, name, created_at, last_used_at, uses FROM join_keys WHERE revoked_at IS NULL ORDER BY created_at")?
        .query_map([], |row| Ok(JoinKey { id: row.get(0)?, name: row.get(1)?, created_at: row.get(2)?, last_used_at: row.get(3)?, uses: row.get(4)? }))?
        .collect()
}

/// Count a use of a live key. Returns the key's id.
pub fn join_key_use(conn: &Connection, key_hash: &[u8; 32]) -> Sql<Option<String>> {
    conn.query_row(
        "UPDATE join_keys SET uses = uses + 1, last_used_at = ?2 WHERE key_hash = ?1 AND revoked_at IS NULL RETURNING id",
        params![key_hash, now()],
        |row| row.get(0),
    )
    .optional()
}

/// Returns whether a live key was revoked.
pub fn join_key_revoke(conn: &Connection, id: &str) -> Sql<bool> {
    Ok(conn.execute("UPDATE join_keys SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL", params![id, now()])? > 0)
}

fn now() -> i64 {
    shepherd_protocol::now_ms()
}

// ---------------------------------------------------------------------------
// port forwarding
// ---------------------------------------------------------------------------

/// A port of a worker's machine that is `localhost:<local_port>` on another
/// machine (see `forward.rs`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ForwardRow {
    pub id: String,
    /// The worker whose port it is.
    pub worker_id: String,
    pub port: u16,
    /// Where it is listened for: `worker` or `forwarder`, and which.
    pub to_kind: String,
    pub to_id: String,
    pub local_port: u16,
    pub created_at: i64,
}

pub fn forward_all(conn: &Connection) -> Sql<Vec<ForwardRow>> {
    conn.prepare("SELECT id, worker_id, port, to_kind, to_id, local_port, created_at FROM forwards ORDER BY created_at")?
        .query_map([], |row| {
            Ok(ForwardRow {
                id: row.get(0)?,
                worker_id: row.get(1)?,
                port: row.get(2)?,
                to_kind: row.get(3)?,
                to_id: row.get(4)?,
                local_port: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?
        .collect()
}

pub fn forward_insert(conn: &Connection, f: &ForwardRow) -> Sql<()> {
    conn.execute(
        "INSERT INTO forwards (id, worker_id, port, to_kind, to_id, local_port, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![f.id, f.worker_id, f.port, f.to_kind, f.to_id, f.local_port, f.created_at],
    )
    .map(drop)
}

pub fn forward_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM forwards WHERE id = ?1", [id]).map(drop)
}

/// A machine that only forwards ports: the forwarding script, somewhere a
/// worker cannot be installed. It proves who it is with a token, of which
/// only the hash is kept; until the script traded its one-time code for
/// one, there is none.
#[derive(Debug, Clone)]
pub struct ForwarderRow {
    pub id: String,
    pub name: String,
    pub token_hash: Option<Vec<u8>>,
    /// Until when the one-time code can be used; `None` once it was.
    pub code_expires_at: Option<i64>,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
}

pub fn forwarder_all(conn: &Connection) -> Sql<Vec<ForwarderRow>> {
    conn.prepare("SELECT id, name, token_hash, code_expires_at, created_at, last_seen_at FROM forwarders ORDER BY created_at")?
        .query_map([], |row| {
            Ok(ForwarderRow {
                id: row.get(0)?,
                name: row.get(1)?,
                token_hash: row.get(2)?,
                code_expires_at: row.get(3)?,
                created_at: row.get(4)?,
                last_seen_at: row.get(5)?,
            })
        })?
        .collect()
}

/// A new forwarder, which the script becomes by presenting the code.
pub fn forwarder_insert(conn: &Connection, id: &str, name: &str, code_hash: &[u8; 32], code_expires_at: i64) -> Sql<()> {
    conn.execute(
        "INSERT INTO forwarders (id, name, code_hash, code_expires_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, name, code_hash, code_expires_at, now()],
    )
    .map(drop)
}

/// Atomically trade a one-time code for a token: the code is gone, the
/// token's hash is kept. Returns the forwarder it was for.
pub fn forwarder_enroll(conn: &Connection, code_hash: &[u8; 32], token_hash: &[u8; 32]) -> Sql<Option<String>> {
    conn.query_row(
        "UPDATE forwarders SET token_hash = ?2, code_hash = NULL, code_expires_at = NULL
         WHERE code_hash = ?1 AND token_hash IS NULL AND code_expires_at > ?3 RETURNING id",
        params![code_hash, token_hash, now()],
        |row| row.get(0),
    )
    .optional()
}

pub fn forwarder_seen(conn: &Connection, id: &str, at: i64) -> Sql<()> {
    conn.execute("UPDATE forwarders SET last_seen_at = ?2 WHERE id = ?1", params![id, at]).map(drop)
}

/// Remove a forwarder and the forwards that end at it.
pub fn forwarder_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM forwards WHERE to_kind = 'forwarder' AND to_id = ?1", [id])?;
    conn.execute("DELETE FROM forwarders WHERE id = ?1", [id]).map(drop)
}

// ---------------------------------------------------------------------------
// skills
// ---------------------------------------------------------------------------

/// A stored skill, or the stored changes to a shipped one (`None` = as shipped).
#[derive(Debug, Clone)]
pub struct SkillRow {
    pub name: String,
    pub description: Option<String>,
    pub body: Option<String>,
    pub enabled: bool,
}

pub fn skill_all(conn: &Connection) -> Sql<Vec<SkillRow>> {
    conn.prepare("SELECT name, description, body, enabled FROM skills ORDER BY name")?
        .query_map([], |row| Ok(SkillRow { name: row.get(0)?, description: row.get(1)?, body: row.get(2)?, enabled: row.get(3)? }))?
        .collect()
}

pub fn skill_upsert(conn: &Connection, skill: &SkillRow) -> Sql<()> {
    conn.execute(
        "INSERT INTO skills (name, description, body, enabled, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(name) DO UPDATE SET description = excluded.description, body = excluded.body, enabled = excluded.enabled, updated_at = excluded.updated_at",
        params![skill.name, skill.description, skill.body, skill.enabled, now()],
    )
    .map(drop)
}

pub fn skill_delete(conn: &Connection, name: &str) -> Sql<bool> {
    Ok(conn.execute("DELETE FROM skills WHERE name = ?1", [name])? > 0)
}

// ---------------------------------------------------------------------------
// routines
// ---------------------------------------------------------------------------

/// A prompt the owner keeps: to use by hand, or to start sessions in
/// projects on a schedule.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RoutineRow {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// A cron schedule (see `cron.rs`), in the owner's time zone. Empty: it
    /// does not run by itself.
    pub schedule: String,
    /// The projects it runs in: a run is a session in each of them. Empty:
    /// none, which a routine without a schedule may have.
    pub project_ids: Vec<String>,
    /// What its runs work with. Each of them empty: the owner's default, as
    /// it is when the routine runs. Only one with projects has any.
    pub agent: String,
    pub model: String,
    pub effort: String,
    pub context_tier: String,
    /// Each run works in a git worktree of its own.
    pub worktree: bool,
    pub enabled: bool,
    pub created_at: i64,
    /// From when its schedule counts: when it was made, last changed or
    /// switched on. Runs that were due before are not made up for.
    pub since: i64,
    /// When it last came up, what came of that, and the (last) session it
    /// started. All of them are the sessions that name it.
    pub last_run_at: Option<i64>,
    pub last_result: Option<String>,
    pub last_session_id: Option<String>,
}

pub fn routine_all(conn: &Connection) -> Sql<Vec<RoutineRow>> {
    conn.prepare(
        "SELECT id, name, prompt, schedule, project_ids, worktree, enabled, created_at, since, last_run_at, last_result, last_session_id,
                agent, model, effort, context_tier FROM routines",
    )?
    .query_map([], |row| {
        Ok(RoutineRow {
            id: row.get(0)?,
            name: row.get(1)?,
            prompt: row.get(2)?,
            schedule: row.get(3)?,
            project_ids: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
            worktree: row.get(5)?,
            enabled: row.get(6)?,
            created_at: row.get(7)?,
            since: row.get(8)?,
            last_run_at: row.get(9)?,
            last_result: row.get(10)?,
            last_session_id: row.get(11)?,
            agent: row.get(12)?,
            model: row.get(13)?,
            effort: row.get(14)?,
            context_tier: row.get(15)?,
        })
    })?
    .collect()
}

pub fn routine_upsert(conn: &Connection, r: &RoutineRow) -> Sql<()> {
    conn.prepare_cached(
        "INSERT INTO routines (id, name, prompt, schedule, project_ids, worktree, enabled, created_at, since, last_run_at, last_result, last_session_id,
                               agent, model, effort, context_tier)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name, prompt = excluded.prompt, schedule = excluded.schedule, project_ids = excluded.project_ids,
            worktree = excluded.worktree, enabled = excluded.enabled, since = excluded.since, last_run_at = excluded.last_run_at,
            last_result = excluded.last_result, last_session_id = excluded.last_session_id,
            agent = excluded.agent, model = excluded.model, effort = excluded.effort, context_tier = excluded.context_tier",
    )?
    .execute(params![
        r.id,
        r.name,
        r.prompt,
        r.schedule,
        serde_json::to_string(&r.project_ids).unwrap_or_default(),
        r.worktree,
        r.enabled,
        r.created_at,
        r.since,
        r.last_run_at,
        r.last_result,
        r.last_session_id,
        r.agent,
        r.model,
        r.effort,
        r.context_tier
    ])
    .map(drop)
}

pub fn routine_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM routines WHERE id = ?1", [id]).map(drop)
}

// ---------------------------------------------------------------------------
// spending
// ---------------------------------------------------------------------------

/// No count in the ledger grows beyond this, whatever a worker reports.
const SPEND_MAX: i64 = 4_000_000_000_000_000_000;

/// Add what a batch of events spent to the ledger (see `crate::spend`).
pub fn spend_add(conn: &Connection, entries: &[(crate::spend::Key, crate::spend::Amount)]) -> Sql<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut add = conn.prepare_cached(&format!(
        "INSERT INTO spend (bucket, project_id, backend, model, calls, input, output, cache_read, cache_write, reasoning, premium, credits_nano, usd)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (bucket, project_id, backend, model) DO UPDATE SET
            calls = min(calls + excluded.calls, {SPEND_MAX}), input = min(input + excluded.input, {SPEND_MAX}),
            output = min(output + excluded.output, {SPEND_MAX}), cache_read = min(cache_read + excluded.cache_read, {SPEND_MAX}),
            cache_write = min(cache_write + excluded.cache_write, {SPEND_MAX}), reasoning = min(reasoning + excluded.reasoning, {SPEND_MAX}),
            premium = premium + excluded.premium, credits_nano = min(credits_nano + excluded.credits_nano, {SPEND_MAX}), usd = usd + excluded.usd"
    ))?;
    let count = |n: u64| n.min(SPEND_MAX as u64) as i64;
    for (key, amount) in entries {
        add.execute(params![
            key.bucket,
            key.project_id,
            key.backend,
            key.model,
            count(amount.calls),
            count(amount.input),
            count(amount.output),
            count(amount.cache_read),
            count(amount.cache_write),
            count(amount.reasoning),
            amount.premium,
            count(amount.credits_nano),
            amount.usd
        ])?;
    }
    Ok(())
}

fn spend_from_row(row: &rusqlite::Row<'_>, first: usize) -> Sql<crate::spend::Amount> {
    let count = |index: usize| -> Sql<u64> { Ok(row.get::<_, i64>(first + index)?.max(0) as u64) };
    Ok(crate::spend::Amount {
        calls: count(0)?,
        input: count(1)?,
        output: count(2)?,
        cache_read: count(3)?,
        cache_write: count(4)?,
        reasoning: count(5)?,
        premium: row.get(first + 6)?,
        credits_nano: count(7)?,
        usd: row.get(first + 8)?,
    })
}

/// The ledger from `bucket` on, as it is kept.
pub fn spend_since(conn: &Connection, bucket: i64) -> Sql<Vec<(crate::spend::Key, crate::spend::Amount)>> {
    conn.prepare_cached(
        "SELECT bucket, project_id, backend, model, calls, input, output, cache_read, cache_write, reasoning, premium, credits_nano, usd
         FROM spend WHERE bucket >= ?1",
    )?
    .query_map([bucket], |row| {
        Ok((crate::spend::Key { bucket: row.get(0)?, project_id: row.get(1)?, backend: row.get(2)?, model: row.get(3)? }, spend_from_row(row, 4)?))
    })?
    .collect()
}

/// Everything ever spent, per project, agent and model. (`total` and not
/// `sum`: a sum that does not fit is an error, and then there is no answer.)
pub fn spend_totals(conn: &Connection) -> Sql<Vec<(crate::spend::Key, crate::spend::Amount)>> {
    conn.prepare_cached(
        "SELECT project_id, backend, model, CAST(total(calls) AS INTEGER), CAST(total(input) AS INTEGER), CAST(total(output) AS INTEGER),
                CAST(total(cache_read) AS INTEGER), CAST(total(cache_write) AS INTEGER), CAST(total(reasoning) AS INTEGER),
                total(premium), CAST(total(credits_nano) AS INTEGER), total(usd)
         FROM spend GROUP BY project_id, backend, model",
    )?
    .query_map([], |row| Ok((crate::spend::Key { bucket: 0, project_id: row.get(0)?, backend: row.get(1)?, model: row.get(2)? }, spend_from_row(row, 3)?)))?
    .collect()
}

// ---------------------------------------------------------------------------
// sessions and events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SessionRow {
    pub id: String,
    pub worker_id: String,
    /// The project a coding session works in. `None` for Shepherd's own
    /// conversations; a project that was removed since leaves its id behind.
    pub project_id: Option<String>,
    pub kind: SessionKind,
    /// The orchestrator session that started or follows this one.
    pub parent_id: Option<String>,
    pub title: String,
    pub title_locked: bool,
    pub spec: SessionSpec,
    pub state: String,
    pub state_reason: Option<String>,
    /// Model actually serving the session (may differ from `spec.model`).
    pub model: Option<String>,
    pub preview: String,
    pub last_seq: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub model_calls: u64,
    /// Billed requests so far, when the backend reports them (premium requests for Copilot).
    pub cost: f64,
    /// Session total in nano AI credits, when the backend reports it.
    pub credits_nano: u64,
    /// Session total in US dollars, when the backend reports it.
    pub cost_usd: f64,
    pub context_tokens: u64,
    pub context_limit: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
    /// The routine that started it, if one did; the id stays when the
    /// routine is removed.
    pub routine_id: Option<String>,
    /// How far the owner has read: the sequence number of the last event
    /// there was when they last had the conversation in front of them.
    pub read_seq: u64,
    /// The last event that is news to the owner: the end of a turn in
    /// which the agent said something, a question, a request for approval,
    /// a failure. Beyond `read_seq`, the session is unread.
    pub news_seq: u64,
    /// The agent said something since the last news: what makes the end of
    /// its turn worth reading (a turn that only compacted is not).
    #[serde(skip_serializing)]
    pub spoke: bool,
}

/// Why a session needs its owner, most pressing first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Needs {
    /// It asked something and waits for the answer.
    Answer,
    /// It waits for a tool request to be approved or denied.
    Approval,
    /// Its turn failed.
    Look,
    /// Its turn ended and the owner has not read how.
    Read,
}

impl SessionRow {
    /// Something happened here that the owner has not read.
    pub fn unread(&self) -> bool {
        self.news_seq > self.read_seq
    }

    /// What the session needs from its owner, if anything. A session that
    /// is at work needs nobody, and neither does one that was put away.
    /// (`web/src/attention.ts` says the same to the page.)
    pub fn needs(&self) -> Option<Needs> {
        if self.archived_at.is_some() {
            return None;
        }
        match self.state.as_str() {
            "waiting" if self.state_reason.as_deref() == Some("permission") => Some(Needs::Approval),
            "waiting" => Some(Needs::Answer),
            "error" => Some(Needs::Look),
            "idle" | "closed" if self.unread() => Some(Needs::Read),
            _ => None,
        }
    }
}

const SESSION_COLUMNS: &str = "id, worker_id, kind, parent_id, title, title_locked, spec, state, state_reason, model, preview, last_seq, \
    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, model_calls, cost, credits_nano, \
    context_tokens, context_limit, created_at, updated_at, archived_at, cost_usd, project_id, routine_id, read_seq, news_seq, spoke";

fn session_from_row(row: &rusqlite::Row<'_>) -> Sql<SessionRow> {
    let kind: String = row.get(2)?;
    Ok(SessionRow {
        id: row.get(0)?,
        worker_id: row.get(1)?,
        kind: if kind == "orchestrator" { SessionKind::Orchestrator } else { SessionKind::Coding },
        parent_id: row.get(3)?,
        title: row.get(4)?,
        title_locked: row.get(5)?,
        spec: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
        state: row.get(7)?,
        state_reason: row.get(8)?,
        model: row.get(9)?,
        preview: row.get(10)?,
        last_seq: row.get(11)?,
        input_tokens: row.get(12)?,
        output_tokens: row.get(13)?,
        cache_read_tokens: row.get(14)?,
        cache_write_tokens: row.get(15)?,
        reasoning_tokens: row.get(16)?,
        model_calls: row.get(17)?,
        cost: row.get(18)?,
        credits_nano: row.get(19)?,
        context_tokens: row.get(20)?,
        context_limit: row.get(21)?,
        created_at: row.get(22)?,
        updated_at: row.get(23)?,
        archived_at: row.get(24)?,
        cost_usd: row.get(25)?,
        project_id: row.get(26)?,
        routine_id: row.get(27)?,
        read_seq: row.get(28)?,
        news_seq: row.get(29)?,
        spoke: row.get(30)?,
    })
}

pub fn session_all(conn: &Connection) -> Sql<Vec<SessionRow>> {
    conn.prepare(&format!("SELECT {SESSION_COLUMNS} FROM sessions"))?.query_map([], session_from_row)?.collect()
}

pub fn session_upsert(conn: &Connection, s: &SessionRow) -> Sql<()> {
    let kind = match s.kind {
        SessionKind::Coding => "coding",
        SessionKind::Orchestrator => "orchestrator",
    };
    conn.prepare_cached(&format!(
        "INSERT INTO sessions ({SESSION_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31)
         ON CONFLICT(id) DO UPDATE SET
            parent_id = excluded.parent_id, title = excluded.title, title_locked = excluded.title_locked, spec = excluded.spec,
            state = excluded.state, state_reason = excluded.state_reason, model = excluded.model, preview = excluded.preview,
            last_seq = excluded.last_seq, input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens,
            cache_read_tokens = excluded.cache_read_tokens, cache_write_tokens = excluded.cache_write_tokens,
            reasoning_tokens = excluded.reasoning_tokens, model_calls = excluded.model_calls, cost = excluded.cost,
            credits_nano = excluded.credits_nano, context_tokens = excluded.context_tokens, context_limit = excluded.context_limit,
            updated_at = excluded.updated_at, archived_at = excluded.archived_at, cost_usd = excluded.cost_usd,
            project_id = excluded.project_id, read_seq = excluded.read_seq, news_seq = excluded.news_seq, spoke = excluded.spoke"
    ))?
    .execute(params![
        s.id, s.worker_id, kind, s.parent_id, s.title, s.title_locked, serde_json::to_string(&s.spec).unwrap_or_default(),
        s.state, s.state_reason, s.model, s.preview, s.last_seq, s.input_tokens, s.output_tokens, s.cache_read_tokens,
        s.cache_write_tokens, s.reasoning_tokens, s.model_calls, s.cost, s.credits_nano, s.context_tokens, s.context_limit,
        s.created_at, s.updated_at, s.archived_at, s.cost_usd, s.project_id, s.routine_id, s.read_seq, s.news_seq, s.spoke
    ])
    .map(drop)
}

pub fn session_delete(conn: &Connection, id: &str) -> Sql<()> {
    conn.execute("DELETE FROM images WHERE session_id = ?1", [id])?;
    conn.execute("DELETE FROM events_fts WHERE session_id = ?1", [id])?;
    conn.execute("DELETE FROM events WHERE session_id = ?1", [id])?;
    conn.execute("DELETE FROM sessions WHERE id = ?1", [id]).map(drop)
}

/// The searchable text of an event, if it has any.
pub fn searchable_text(event: &Event) -> Option<String> {
    let text = |key: &str| event.data.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty());
    match event.kind.as_str() {
        kind::USER | kind::ASSISTANT | kind::REASONING => text("text").map(str::to_owned),
        kind::ERROR => text("message").map(str::to_owned),
        kind::QUESTION => text("question").map(str::to_owned),
        kind::TITLE => text("title").map(str::to_owned),
        kind::TOOL_START => {
            // What was run and why; outputs are deliberately not indexed.
            let args = event.data.get("args").filter(|a| !a.is_null()).map(Value::to_string).unwrap_or_default();
            let mut out = format!("{} {} {}", text("name").unwrap_or_default(), text("intent").unwrap_or_default(), args);
            truncate_chars(&mut out, 4000);
            Some(out)
        }
        _ => None,
    }
}

pub fn truncate_chars(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let mut cut = max_bytes;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
}

/// Store events idempotently: a `(session, seq)` that exists is skipped.
pub fn events_insert(conn: &Connection, session_id: &str, events: &[Event]) -> Sql<()> {
    let mut insert = conn.prepare_cached("INSERT OR IGNORE INTO events (session_id, seq, ts, kind, data) VALUES (?1, ?2, ?3, ?4, ?5)")?;
    let mut index = conn.prepare_cached("INSERT INTO events_fts (text, session_id, seq, kind) VALUES (?1, ?2, ?3, ?4)")?;
    for event in events {
        let added = insert.execute(params![session_id, event.seq, event.ts, event.kind, event.data.to_string()])?;
        if added > 0
            && let Some(text) = searchable_text(event)
        {
            index.execute(params![text, session_id, event.seq, event.kind])?;
        }
    }
    Ok(())
}

/// Store parts of pictures of a trace (see `crate::images`). A part that is
/// there already is skipped, as an event is.
pub fn image_parts_insert(conn: &Connection, session_id: &str, parts: &[crate::images::Part]) -> Sql<()> {
    let mut insert = conn.prepare_cached("INSERT OR IGNORE INTO images (session_id, id, offset, size, data) VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for part in parts {
        insert.execute(params![session_id, part.id, part.offset, part.size, part.data])?;
    }
    Ok(())
}

/// A picture of a trace, when all of it is there: its parts follow one
/// another from the start to the size they say.
pub fn image(conn: &Connection, session_id: &str, id: &str) -> Sql<Option<Vec<u8>>> {
    let mut parts = conn.prepare_cached("SELECT offset, size, data FROM images WHERE session_id = ?1 AND id = ?2 ORDER BY offset")?;
    let mut rows = parts.query(params![session_id, id])?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut whole = None;
    while let Some(row) = rows.next()? {
        let (offset, size): (u64, u64) = (row.get(0)?, row.get(1)?);
        if offset != bytes.len() as u64 || *whole.get_or_insert(size) != size {
            return Ok(None);
        }
        bytes.extend_from_slice(row.get_ref(2)?.as_blob().unwrap_or_default());
    }
    Ok(whole.filter(|size| *size == bytes.len() as u64).map(|_| bytes))
}

/// Give the session `target` the start of its trace: what `source` held
/// above its event `seq`, the message a fork is made above. Answers with
/// the name of that message ([`kind::USER`]'s `id`), or with why the
/// conversation cannot be forked there. `each` is told every event the copy
/// holds, in order.
///
/// A copy, not a reference: a fork is a session of its own from the first
/// event, read, searched and deleted like any other, whatever becomes of
/// the session it came from. It is not everything, though:
/// - What was spent stays with the session that spent it (`usage`, `cost`).
/// - The events are numbered anew, so the trace has no holes.
/// - What was still going on next to the conversation — a command of the
///   user's, a side question — never ends in the copy, so the copy ends it.
/// - A conversation in which nothing was said yet is not copied at all.
/// - The pictures the copied events name come along.
pub fn fork_copy(conn: &Connection, source: &str, seq: u64, target: &str, each: &mut dyn FnMut(&Event)) -> Sql<Result<String, String>> {
    let refused = || {
        Ok(Err("the conversation cannot be forked above this: it is not a message that began a turn, or it was sent before conversations could be forked"
            .to_owned()))
    };
    let message: Option<(String, String)> = conn
        .query_row("SELECT kind, data FROM events WHERE session_id = ?1 AND seq = ?2", params![source, seq], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((kind, data)) = message else { return refused() };
    let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let name = data.get("id").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 64);
    let (Some(at), kind::USER, None) = (name, kind.as_str(), data.get("command")) else { return refused() };
    let said: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE session_id = ?1 AND seq < ?2 AND kind IN ('user', 'assistant'))",
        params![source, seq],
        |row| row.get(0),
    )?;
    if !said {
        return Ok(Ok(at.to_owned()));
    }

    const BATCH: usize = 200;
    let mut batch: Vec<Event> = Vec::with_capacity(BATCH);
    let mut next = 1;
    // What runs next to the conversation and has not ended, in order.
    let (mut steps, mut asides): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut pictures: Vec<String> = Vec::new();
    let mut last_ts = 0;
    {
        let mut read = conn.prepare_cached("SELECT seq, ts, kind, data FROM events WHERE session_id = ?1 AND seq < ?2 ORDER BY seq")?;
        let mut rows = read.query(params![source, seq])?;
        while let Some(row) = rows.next()? {
            let mut event = event_from_row(row)?;
            let id = || event.data.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            match event.kind.as_str() {
                kind::USAGE | kind::COST => continue,
                kind::TOOL_START
                    if event.data.get("by").and_then(Value::as_str) == Some("user") || event.data.get("name").and_then(Value::as_str) == Some("worktree") =>
                {
                    steps.push(id())
                }
                kind::TOOL_END => {
                    let ended = id();
                    steps.retain(|open| *open != ended);
                }
                kind::ASIDE => asides.push(id()),
                kind::ASIDE_DONE => {
                    let answered = id();
                    asides.retain(|open| *open != answered);
                }
                kind::IMAGE => {
                    let picture = id();
                    if !pictures.contains(&picture) {
                        pictures.push(picture);
                    }
                }
                _ => {}
            }
            event.seq = next;
            next += 1;
            last_ts = event.ts;
            each(&event);
            batch.push(event);
            if batch.len() == BATCH {
                events_insert(conn, target, &batch)?;
                batch.clear();
            }
        }
    }
    let unfinished =
        steps.into_iter().map(|id| (kind::TOOL_END, serde_json::json!({"id": id, "ok": false, "output": "[still running when the conversation was forked]"})));
    let unanswered =
        asides.into_iter().map(|id| (kind::ASIDE_DONE, serde_json::json!({"id": id, "error": "not answered yet when the conversation was forked"})));
    for (kind, data) in unfinished.chain(unanswered).collect::<Vec<_>>() {
        let event = Event { seq: next, ts: last_ts, kind: kind.to_owned(), data };
        next += 1;
        each(&event);
        batch.push(event);
    }
    events_insert(conn, target, &batch)?;
    let mut copy = conn.prepare_cached(
        "INSERT OR IGNORE INTO images (session_id, id, offset, size, data) SELECT ?1, id, offset, size, data FROM images WHERE session_id = ?2 AND id = ?3",
    )?;
    for picture in pictures {
        copy.execute(params![target, source, picture])?;
    }
    Ok(Ok(at.to_owned()))
}

fn event_from_row(row: &rusqlite::Row<'_>) -> Sql<Event> {
    Ok(Event { seq: row.get(0)?, ts: row.get(1)?, kind: row.get(2)?, data: serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or(Value::Null) })
}

/// Events with `seq > after`, oldest first.
pub fn events_after(conn: &Connection, session_id: &str, after: u64, limit: u32) -> Sql<Vec<Event>> {
    conn.prepare_cached("SELECT seq, ts, kind, data FROM events WHERE session_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")?
        .query_map(params![session_id, after, limit], event_from_row)?
        .collect()
}

/// The `limit` events before `before` (exclusive), returned oldest first.
pub fn events_before(conn: &Connection, session_id: &str, before: u64, limit: u32) -> Sql<Vec<Event>> {
    let mut events: Vec<Event> = conn
        .prepare_cached("SELECT seq, ts, kind, data FROM events WHERE session_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3")?
        .query_map(params![session_id, before, limit], event_from_row)?
        .collect::<Sql<_>>()?;
    events.reverse();
    Ok(events)
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub session_id: String,
    pub seq: u64,
    pub kind: String,
    /// Matching text with the hits wrapped in `[` `]`.
    pub snippet: String,
    pub ts: i64,
}

pub fn search(conn: &Connection, fts_query: &str, session_id: Option<&str>, limit: u32) -> Sql<Vec<SearchHit>> {
    conn.prepare_cached(
        "SELECT f.session_id, f.seq, f.kind, snippet(events_fts, 0, '[', ']', ' … ', 24), e.ts
         FROM events_fts f JOIN events e ON e.session_id = f.session_id AND e.seq = f.seq
         WHERE events_fts MATCH ?1 AND (?2 IS NULL OR f.session_id = ?2)
         ORDER BY rank LIMIT ?3",
    )?
    .query_map(params![fts_query, session_id, limit], |row| {
        Ok(SearchHit { session_id: row.get(0)?, seq: row.get(1)?, kind: row.get(2)?, snippet: row.get(3)?, ts: row.get(4)? })
    })?
    .collect()
}
