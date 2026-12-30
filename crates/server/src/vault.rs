//! The vault: the secrets of the projects (keys and passwords of services
//! their code talks to), encrypted, and readable only while the owner has
//! opened it.
//!
//! - Every value is sealed with one **vault key** (AES-256-GCM). That key is
//!   stored nowhere as it is, only sealed once for each way to open the
//!   vault: a passkey, or the recovery code. So a copy of the disk, a backup
//!   or an agent that reads the database finds nothing to use.
//! - What a passkey opens the vault with is the output of its **PRF**
//!   extension: a secret that only the authenticator (a security key, the
//!   machine's TPM, a password manager) can compute, and only when its
//!   person touches it. The browser passes it on when it signs in or
//!   unlocks. The recovery code does the same for a device that is lost and
//!   for authenticators without the extension.
//! - While the vault is open its key is in this process's memory, for a
//!   number of hours the owner chose, or until they lock it or sign out
//!   everywhere. Then it is wiped, and nothing here can read a value until
//!   the owner is back.
//! - **Work that is under way goes on.** An agent has its project's secrets
//!   in its environment, where locking does not reach. Its worker lets go of
//!   it soon after its work is done (`shepherd_worker::secrets`), and then
//!   they are nowhere any more.
//! - A worker gets values only for a project of its own, when it starts
//!   something there. It always knows the names.
//!
//! What this does not do: while the vault is open, whoever can read this
//! process's memory, or run a command in a project, has that project's
//! secrets; and an agent has them until its work is done. See
//! docs/SECURITY-MODEL.md.

use crate::app::app;
use crate::auth;
use crate::http::{Api, ApiError, body, param};
use crate::store::{self, SecretRow, VaultKeyRow};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf;
use salvo::Request;
use salvo::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shepherd_protocol::secrets::{Named, OfProject, Refusal, Value as Secret, Values, reserved_name, valid_name};
use shepherd_protocol::{ToWorker, enc, now_ms};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

const HOURS_KEY: &str = "vault_hours";
/// How long the vault stays open, unless the owner chose otherwise.
const HOURS: i64 = 8;
const MAX_HOURS: i64 = 24;
/// Bounds that keep what a program gets well under what a system takes as
/// an environment, and one message to a worker small.
const MAX_VALUE: usize = 16 * 1024;
const MAX_PER_PROJECT: usize = 100;
const MAX_PROJECT_BYTES: usize = 256 * 1024;
const MAX_SECRETS: usize = 1000;
const MAX_NOTE: usize = 200;
/// Characters of a recovery code: 140 random bits.
const RECOVERY_CHARS: usize = 28;
/// How often one secret's "last used" is written down, at most.
const USED_EVERY_MS: i64 = 60 * 1000;
/// What sealing adds to a value: the nonce and the tag.
const SEAL_OVERHEAD: usize = NONCE_LEN + 16;

// ---------------------------------------------------------------------------
// keys
// ---------------------------------------------------------------------------

/// Key material, wiped when it is let go of. (Best effort: a copy the
/// compiler or a library made on the stack is out of reach.)
struct Key([u8; 32]);

impl Drop for Key {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: a valid, exclusive reference; volatile so that writing to
        // memory about to be freed is not optimised away.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn seal_with(key: UnboundKey, context: &str, plain: &[u8]) -> Vec<u8> {
    let nonce = enc::random::<NONCE_LEN>();
    let mut data = Vec::with_capacity(plain.len() + SEAL_OVERHEAD);
    data.extend_from_slice(plain);
    let tag = LessSafeKey::new(key)
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context.as_bytes()), &mut data)
        .expect("the message is far below the cipher's limit");
    [&nonce[..], &data, tag.as_ref()].concat()
}

/// `None` when it was sealed with another key, for something else, or changed.
fn open_with(key: UnboundKey, context: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, rest) = sealed.split_first_chunk::<NONCE_LEN>()?;
    let mut data = rest.to_vec();
    let len = LessSafeKey::new(key).open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(context.as_bytes()), &mut data).ok()?.len();
    data.truncate(len);
    Some(data)
}

impl Key {
    fn cipher(&self) -> UnboundKey {
        UnboundKey::new(&AES_256_GCM, &self.0).expect("32 bytes")
    }

    /// The context names the secret, so that what is stored for one cannot
    /// be passed off as another's.
    fn seal(&self, secret_id: &str, value: &str) -> Vec<u8> {
        seal_with(self.cipher(), &format!("secret {secret_id}"), value.as_bytes())
    }

    fn open(&self, secret_id: &str, sealed: &[u8]) -> Option<String> {
        String::from_utf8(open_with(self.cipher(), &format!("secret {secret_id}"), sealed)?).ok()
    }
}

/// The key made of what opens the vault: high-entropy already, so there is
/// no slow hash; the salt keeps two uses of one passkey apart.
fn opener(material: &[u8], salt: &[u8]) -> UnboundKey {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(material);
    prk.expand(&[b"coding-shepherd vault"], &AES_256_GCM).expect("one key").into()
}

/// Seal the vault key for one way to open it.
fn slot(vault: &Key, credential: Option<Vec<u8>>, material: &[u8]) -> VaultKeyRow {
    let salt = enc::random::<32>().to_vec();
    let sealed = seal_with(opener(material, &salt), "vault key", &vault.0);
    VaultKeyRow { credential_id: credential, salt, sealed, created_at: now_ms() }
}

fn unseal(row: &VaultKeyRow, material: &[u8]) -> Option<Key> {
    let mut plain = open_with(opener(material, &row.salt), "vault key", &row.sealed)?;
    let key = <[u8; 32]>::try_from(plain.as_slice()).ok().map(Key);
    wipe(&mut plain);
    key
}

fn new_recovery_code() -> String {
    let raw = enc::random_b32(RECOVERY_CHARS);
    raw.as_bytes().chunks(4).map(|part| std::str::from_utf8(part).expect("ascii")).collect::<Vec<_>>().join("-")
}

// ---------------------------------------------------------------------------
// state
// ---------------------------------------------------------------------------

struct Open {
    key: Key,
    since: i64,
    /// Projects whose use of secrets is in the security log since it opened.
    logged: HashSet<String>,
}

/// Something wanted secrets while the vault was locked.
#[derive(Clone, Serialize)]
struct Wanted {
    project_id: String,
    at: i64,
}

#[derive(Default)]
struct State {
    open: Option<Open>,
    hours: i64,
    keys: Vec<VaultKeyRow>,
    secrets: Vec<SecretRow>,
    wanted: Option<Wanted>,
}

/// Everything stored, as read at start-up and after each change.
pub struct Stored {
    keys: Vec<VaultKeyRow>,
    secrets: Vec<SecretRow>,
    hours: i64,
}

pub fn load(conn: &rusqlite::Connection) -> rusqlite::Result<Stored> {
    let hours = store::meta_get(conn, HOURS_KEY)?.and_then(|text| std::str::from_utf8(&text).ok()?.parse().ok());
    Ok(Stored { keys: store::vault_keys(conn)?, secrets: store::secret_all(conn)?, hours: hours.filter(|h| (1..=MAX_HOURS).contains(h)).unwrap_or(HOURS) })
}

pub struct Vault {
    state: Mutex<State>,
    /// One change at a time: each is checked against what is there.
    changing: tokio::sync::Mutex<()>,
    /// One reading of what is stored at a time: an older one that arrives
    /// late would bring back a secret, a share or a passkey that is gone.
    reading: tokio::sync::Mutex<()>,
}

fn locked() -> ApiError {
    ApiError { status: StatusCode::LOCKED, message: "The secrets are locked. Unlock them first.".into() }
}

impl State {
    /// When the open vault locks by itself.
    fn until(&self) -> Option<i64> {
        self.open.as_ref().map(|open| open.since + self.hours * 3_600_000)
    }

    /// The key, while the vault is open. One whose time is up is locked here
    /// and now, whether or not the timer got to it.
    fn key(&mut self) -> Option<&mut Open> {
        if self.until().is_some_and(|until| now_ms() >= until) {
            self.open = None;
        }
        self.open.as_mut()
    }

    fn view(&self) -> Value {
        let secrets: Vec<Value> = self
            .secrets
            .iter()
            .map(|s| json!({"id": s.id, "name": s.name, "note": s.note, "projects": s.projects, "updated_at": s.updated_at, "last_used_at": s.last_used_at}))
            .collect();
        json!({
            "exists": !self.keys.is_empty(),
            "open": self.open.is_some(),
            "until": self.until(),
            "hours": self.hours,
            // The passkeys that open it, by their id.
            "passkeys": self.keys.iter().filter_map(|k| k.credential_id.as_deref()).map(enc::b64).collect::<Vec<_>>(),
            "secrets": secrets,
            "wanted": self.wanted,
        })
    }
}

/// The project a worker asks for, which has to be one of its own: what a
/// worker names is never looked up among another's.
fn own_project(projects: Vec<store::ProjectRow>, worker_id: &str, dir: &str) -> Option<store::ProjectRow> {
    projects.into_iter().find(|p| p.worker_id == worker_id && p.dir == dir)
}

impl Vault {
    pub fn new(stored: Stored) -> Vault {
        let state = State { keys: stored.keys, secrets: stored.secrets, hours: stored.hours, ..Default::default() };
        Vault { state: Mutex::new(state), changing: Default::default(), reading: Default::default() }
    }

    pub fn view(&self) -> Value {
        self.state.lock().unwrap().view()
    }

    /// Lock the vault when its time is up. (Nobody gets a value after that
    /// moment anyway; this is what wipes the key and tells everyone.)
    pub fn watch(&'static self) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let over = self.state.lock().unwrap().until().is_some_and(|until| now_ms() >= until);
                if over {
                    self.lock("its time was up");
                }
            }
        });
    }

    fn announce(&self) {
        app().hub.announce(json!({"t": "vault", "vault": self.view()}));
    }

    /// Wipe the key. `why` goes into the security log.
    pub fn lock(&self, why: &str) {
        if self.state.lock().unwrap().open.take().is_none() {
            return;
        }
        let why = why.to_owned();
        app().hub.db.write_behind(move |c| store::audit(c, "owner", "vault.locked", &why), |_| {});
        self.tell_workers();
        self.announce();
    }

    fn opened(&self, key: Key) {
        let mut state = self.state.lock().unwrap();
        state.open = Some(Open { key, since: now_ms(), logged: HashSet::new() });
        state.wanted = None;
    }

    /// Read again what is stored, and tell the pages and the workers.
    pub async fn reload(&self) -> Result<(), ApiError> {
        let _turn = self.reading.lock().await;
        let stored = app().hub.db.read(load).await.map_err(ApiError::internal)?;
        {
            let mut state = self.state.lock().unwrap();
            (state.keys, state.secrets, state.hours) = (stored.keys, stored.secrets, stored.hours);
            if state.keys.is_empty() {
                state.open = None;
                state.wanted = None;
            }
        }
        self.tell_workers();
        self.announce();
        Ok(())
    }

    fn tell_workers(&self) {
        for worker in app().hub.workers() {
            self.tell_names(&worker.id);
        }
    }

    /// Tell a worker which secrets its projects have, by name, and whether
    /// it can have them.
    pub fn tell_names(&self, worker_id: &str) {
        let mut by_project: HashMap<String, (Vec<Named>, i64)> = HashMap::new();
        let open = {
            let mut state = self.state.lock().unwrap();
            for secret in &state.secrets {
                for project in &secret.projects {
                    let (names, revision) = by_project.entry(project.clone()).or_default();
                    names.push(Named { name: secret.name.clone(), note: secret.note.clone() });
                    *revision = (*revision).max(secret.updated_at);
                }
            }
            state.key().is_some()
        };
        let projects = app().hub.projects().into_iter().filter(|p| p.worker_id == worker_id);
        let projects = projects.filter_map(|p| by_project.remove(&p.id).map(|(secrets, revision)| OfProject { dir: p.dir, secrets, revision })).collect();
        // One that is offline is told when it connects.
        let _ = app().hub.secrets_to_worker(worker_id, ToWorker::SecretNames { projects, open });
    }

    /// Something a worker starts wants the secrets of the project in `dir`.
    pub fn on_request(&self, worker_id: &str, id: u64, dir: &str) {
        let project = own_project(app().hub.projects(), worker_id, dir);
        let (values, refusal) = match project {
            None => (Values::new(), Some(Refusal::new("this folder is not a project of Shepherd's on this worker"))),
            Some(project) => match self.values_for(&project.id, &project.name) {
                Ok(values) => (values, None),
                Err(refusal) => (Values::new(), Some(refusal)),
            },
        };
        let _ = app().hub.secrets_to_worker(worker_id, ToWorker::Secrets { id, values, refusal });
    }

    fn values_for(&self, project_id: &str, project: &str) -> Result<Values, Refusal> {
        let now = now_ms();
        let mut guard = self.state.lock().unwrap();
        let state = &mut *guard;
        if state.key().is_none() {
            // Tell the pages, not once per try of an impatient script.
            let news = state.wanted.as_ref().is_none_or(|w| w.project_id != project_id || now - w.at > USED_EVERY_MS);
            if news {
                state.wanted = Some(Wanted { project_id: project_id.to_owned(), at: now });
            }
            drop(guard);
            if news {
                self.announce();
            }
            return Err(Refusal { message: "they are locked: the user can unlock them in Shepherd, under Settings > Secrets".into(), locked: true });
        }
        let open = state.open.as_mut().expect("just looked");
        let mut values = Values::new();
        let mut used = Vec::new();
        for secret in state.secrets.iter_mut().filter(|s| s.projects.iter().any(|p| p == project_id)) {
            let value = open.key.open(&secret.id, &secret.sealed).ok_or_else(|| {
                Refusal::new(format!("the secret {} cannot be read: what is stored of it is damaged. Save it again in Shepherd.", secret.name))
            })?;
            values.insert(secret.name.clone(), Secret(value));
            if secret.last_used_at.is_none_or(|at| now - at > USED_EVERY_MS) {
                secret.last_used_at = Some(now);
                used.push(secret.id.clone());
            }
        }
        // Tests run in a loop: the log says once per opening that a project
        // used its secrets, and `last_used_at` when it last did.
        let first = open.logged.insert(project_id.to_owned());
        drop(guard);
        let detail = format!("{project}: {}", values.keys().cloned().collect::<Vec<_>>().join(", "));
        if first || !used.is_empty() {
            app().hub.db.write_behind(
                move |c| {
                    if first {
                        store::audit(c, "worker", "secrets.used", &detail)?;
                    }
                    used.iter().try_for_each(|id| store::secret_used(c, id, now))
                },
                |_| {},
            );
        }
        Ok(values)
    }
}

// ---------------------------------------------------------------------------
// the owner's API
// ---------------------------------------------------------------------------

/// What opens the vault: a passkey's PRF output, or the recovery code.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Opener {
    /// base64url credential id.
    credential_id: String,
    /// base64url PRF output.
    prf: String,
    recovery: String,
}

/// A passkey, by its id, and the secret it gave.
type Touched = (Vec<u8>, Vec<u8>);

impl Opener {
    fn passkey(&self) -> Result<Option<Touched>, ApiError> {
        if self.credential_id.is_empty() {
            return Ok(None);
        }
        let id = enc::unb64(&self.credential_id).ok_or("malformed passkey id")?;
        // An HMAC-SHA-256; anything shorter is not one.
        let secret = enc::unb64(&self.prf).filter(|s| (32..=64).contains(&s.len())).ok_or("this passkey gave nothing to open the secrets with")?;
        Ok(Some((id, secret)))
    }
}

/// Fails unless the passkey is one of the account's.
async fn known_passkey(credential_id: &[u8]) -> Result<(), ApiError> {
    let id = credential_id.to_vec();
    match app().hub.db.read(move |c| store::passkey_get(c, &id)).await.map_err(ApiError::internal)? {
        Some(_) => Ok(()),
        None => Err(ApiError::bad("this passkey is not registered here")),
    }
}

fn answer() -> Api {
    Ok(app().vault.view())
}

/// `POST /api/vault` — make the vault, open. Answers with the recovery code,
/// which is shown this once.
async fn create(req: &mut Request) -> Api {
    let input: Opener = body(req).await?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    if !vault.state.lock().unwrap().keys.is_empty() {
        return Err(ApiError::bad("there is a vault already"));
    }
    let key = Key(enc::random());
    let recovery = new_recovery_code();
    let mut rows = vec![slot(&key, None, auth::normalize_token(&recovery).as_bytes())];
    if let Some((id, secret)) = input.passkey()? {
        known_passkey(&id).await?;
        rows.push(slot(&key, Some(id), &secret));
    }
    write(move |c| {
        rows.iter().try_for_each(|row| store::vault_key_insert(c, row))?;
        store::audit(c, "owner", "vault.created", "")
    })
    .await?;
    vault.opened(key);
    vault.reload().await?;
    Ok(json!({"recovery": recovery, "vault": vault.view()}))
}
crate::endpoint!(create_handler => create);

async fn write(work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<()> + Send + 'static) -> Result<(), ApiError> {
    app().hub.db.write(work).await.map_err(ApiError::internal)
}

/// `POST /api/vault/unlock`
async fn unlock(req: &mut Request) -> Api {
    let input: Opener = body(req).await?;
    let vault = &app().vault;
    // Not while the vault is being removed: its key would stay, for nothing.
    let _turn = vault.changing.lock().await;
    let passkey = input.passkey()?;
    let (id, material, how) = match passkey {
        Some((id, secret)) => (Some(id), secret, "with a passkey"),
        None => (None, auth::normalize_token(&input.recovery).into_bytes(), "with the recovery code"),
    };
    let key = {
        let state = vault.state.lock().unwrap();
        if state.keys.is_empty() {
            return Err(ApiError::not_found("there is no vault yet"));
        }
        let row = state.keys.iter().find(|row| row.credential_id == id);
        // The recovery code is always there, a passkey only when it was let in.
        let row = row.ok_or("This passkey does not open the secrets yet. Unlock them another way, then let it.")?;
        unseal(row, &material)
    };
    let Some(key) = key else {
        app().hub.db.write_behind(move |c| store::audit(c, "owner", "vault.unlock_rejected", how), |_| {});
        return Err(ApiError::forbidden(if id.is_some() { "This passkey did not open the secrets." } else { "That is not the recovery code." }));
    };
    vault.opened(key);
    app().hub.db.write_behind(move |c| store::audit(c, "owner", "vault.unlocked", how), |_| {});
    vault.tell_workers();
    vault.announce();
    answer()
}
crate::endpoint!(unlock_handler => unlock);

/// `POST /api/vault/lock`
async fn lock(_req: &mut Request) -> Api {
    app().vault.lock("by hand");
    answer()
}
crate::endpoint!(lock_handler => lock);

/// `POST /api/vault/passkeys` — let one more passkey open the vault.
async fn add_passkey(req: &mut Request) -> Api {
    let input: Opener = body(req).await?;
    let (id, secret) = input.passkey()?.ok_or("no passkey was given")?;
    known_passkey(&id).await?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let row = slot(&vault.state.lock().unwrap().key().ok_or_else(locked)?.key, Some(id), &secret);
    write(move |c| {
        store::vault_key_insert(c, &row)?;
        store::audit(c, "owner", "vault.passkey_added", "")
    })
    .await?;
    vault.reload().await?;
    answer()
}
crate::endpoint!(add_passkey_handler => add_passkey);

/// `POST /api/vault/recovery` — a new recovery code; the old one is void.
async fn renew_recovery(_req: &mut Request) -> Api {
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let recovery = new_recovery_code();
    let row = slot(&vault.state.lock().unwrap().key().ok_or_else(locked)?.key, None, auth::normalize_token(&recovery).as_bytes());
    write(move |c| {
        store::vault_key_insert(c, &row)?;
        store::audit(c, "owner", "vault.recovery_renewed", "")
    })
    .await?;
    vault.reload().await?;
    Ok(json!({"recovery": recovery}))
}
crate::endpoint!(renew_recovery_handler => renew_recovery);

#[derive(Deserialize)]
struct Change {
    hours: i64,
}

/// `PATCH /api/vault` — how long it stays open.
async fn change(req: &mut Request) -> Api {
    let input: Change = body(req).await?;
    if !(1..=MAX_HOURS).contains(&input.hours) {
        return Err(ApiError::bad(format!("the secrets can stay unlocked for 1 to {MAX_HOURS} hours")));
    }
    write(move |c| store::meta_set(c, HOURS_KEY, input.hours.to_string().as_bytes())).await?;
    app().vault.reload().await?;
    answer()
}
crate::endpoint!(change_handler => change);

/// `DELETE /api/vault` — remove every secret and every way to open them.
/// Also what is left when passkeys and recovery code are lost, so it does
/// not need the vault to be open.
async fn destroy(_req: &mut Request) -> Api {
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    write(|c| {
        store::vault_delete(c)?;
        store::audit(c, "owner", "vault.removed", "")
    })
    .await?;
    vault.reload().await?;
    answer()
}
crate::endpoint!(destroy_handler => destroy);

/// A secret as it is made, or what of it changes.
#[derive(Deserialize)]
struct Input {
    name: Option<String>,
    note: Option<String>,
    value: Option<String>,
    projects: Option<Vec<String>>,
}

fn check_value(name: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Err(ApiError::bad(format!("{name} has no value")));
    }
    if value.len() > MAX_VALUE {
        return Err(ApiError::bad(format!("the value of {name} is longer than {} kB", MAX_VALUE / 1024)));
    }
    // An environment variable ends at a NUL.
    if value.contains('\0') {
        return Err(ApiError::bad(format!("the value of {name} holds a NUL character")));
    }
    Ok(())
}

/// Whether the secrets can be as they are in `all`: in each project every
/// name once, and no more than a program can be started with.
fn check_all(all: &[SecretRow], project_name: impl Fn(&str) -> String) -> Result<(), String> {
    if all.len() > MAX_SECRETS {
        return Err("there are too many secrets; remove some first".into());
    }
    let mut projects: HashMap<&str, (HashSet<&str>, usize)> = HashMap::new();
    for secret in all {
        for project in &secret.projects {
            let (names, bytes) = projects.entry(project).or_default();
            if !names.insert(&secret.name) {
                return Err(format!("“{}” already has a secret called {}", project_name(project), secret.name));
            }
            *bytes += secret.sealed.len() + secret.name.len();
            if names.len() > MAX_PER_PROJECT || *bytes > MAX_PROJECT_BYTES {
                return Err(format!("“{}” has more secrets than a program can be started with", project_name(project)));
            }
        }
    }
    Ok(())
}

fn project_name(id: &str) -> String {
    app().hub.project(id).map(|p| p.name).unwrap_or_else(|| id.to_owned())
}

/// The projects named, each once, all of them there.
fn check_projects(ids: Vec<String>) -> Result<Vec<String>, ApiError> {
    let ids: std::collections::BTreeSet<String> = ids.into_iter().collect();
    match ids.iter().find(|id| app().hub.project(id).is_none()) {
        Some(_) => Err(ApiError::bad("one of these projects is no longer there")),
        None => Ok(ids.into_iter().collect()),
    }
}

/// Store secrets, new or changed, with the vault's turn taken.
async fn save(rows: Vec<SecretRow>, action: &'static str) -> Result<(), ApiError> {
    let vault = &app().vault;
    let mut all = vault.state.lock().unwrap().secrets.clone();
    for row in &rows {
        match all.iter_mut().find(|s| s.id == row.id) {
            Some(known) => *known = row.clone(),
            None => all.push(row.clone()),
        }
    }
    check_all(&all, project_name)?;
    write(move |c| {
        for row in &rows {
            store::secret_upsert(c, row)?;
            store::audit(c, "owner", action, &row.name)?;
        }
        Ok(())
    })
    .await?;
    vault.reload().await
}

fn clean_note(note: &str) -> Result<String, ApiError> {
    let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
    if note.chars().count() > MAX_NOTE {
        return Err(ApiError::bad(format!("a note is at most {MAX_NOTE} characters")));
    }
    Ok(note)
}

fn clean_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if !valid_name(name) {
        return Err(ApiError::bad("a secret is called as its environment variable: letters, digits and underscores, such as STRIPE_KEY"));
    }
    if reserved_name(name) {
        return Err(ApiError::bad(format!(
            "{name} means something to the agents or the system itself, and would change how they work. Give the project's own a name such as APP_{name}, and let the code read that."
        )));
    }
    Ok(name.to_owned())
}

fn new_row(open: &Open, name: String, note: String, value: &str, projects: Vec<String>) -> Result<SecretRow, ApiError> {
    check_value(&name, value)?;
    let id = enc::new_id("sec");
    let now = now_ms();
    Ok(SecretRow { sealed: open.key.seal(&id, value), id, name, note, projects, created_at: now, updated_at: now, last_used_at: None })
}

/// `POST /api/vault/secrets`
async fn add(req: &mut Request) -> Api {
    let input: Input = body(req).await?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let (name, note) = (clean_name(&input.name.unwrap_or_default())?, clean_note(&input.note.unwrap_or_default())?);
    let projects = check_projects(input.projects.unwrap_or_default())?;
    let row = new_row(vault.state.lock().unwrap().key().ok_or_else(locked)?, name, note, &input.value.unwrap_or_default(), projects)?;
    save(vec![row], "secret.added").await?;
    answer()
}
crate::endpoint!(add_handler => add);

#[derive(Deserialize)]
struct Import {
    /// The lines of a `.env` file.
    text: String,
    #[serde(default)]
    projects: Vec<String>,
}

/// `POST /api/vault/import` — every line of a `.env` file as a secret: all
/// of them, or none and the reason.
async fn import(req: &mut Request) -> Api {
    let input: Import = body(req).await?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let projects = check_projects(input.projects)?;
    // As a shell reads such a file: of a name that is there twice, the last.
    let mut lines: Vec<(String, String)> = Vec::new();
    for (name, value) in shepherd_protocol::parse_env_file(&input.text) {
        if !valid_name(&name) {
            return Err(ApiError::bad(format!("“{}” is not the name of an environment variable", name.chars().take(60).collect::<String>())));
        }
        clean_name(&name)?;
        lines.retain(|(known, _)| *known != name);
        lines.push((name, value));
    }
    // A template's empty lines (`KEY=`) hold no secret.
    lines.retain(|(_, value)| !value.is_empty());
    if lines.is_empty() {
        return Err(ApiError::bad("there are no NAME=value lines in this"));
    }
    let count = lines.len();
    let rows: Result<Vec<SecretRow>, ApiError> = {
        let mut state = vault.state.lock().unwrap();
        let open = state.key().ok_or_else(locked)?;
        lines.into_iter().map(|(name, value)| new_row(open, name, String::new(), &value, projects.clone())).collect()
    };
    save(rows?, "secret.added").await?;
    Ok(json!({"added": count, "vault": vault.view()}))
}
crate::endpoint!(import_handler => import);

fn find(state: &State, id: &str) -> Result<SecretRow, ApiError> {
    state.secrets.iter().find(|s| s.id == id).cloned().ok_or_else(|| ApiError::not_found("this secret is no longer there"))
}

/// `PATCH /api/vault/secrets/{id}` — only while the vault is open, also for
/// what is not encrypted: whom a secret is shared with decides who gets it.
async fn edit(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    let input: Input = body(req).await?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let row = {
        let mut state = vault.state.lock().unwrap();
        let mut row = find(&state, &id)?;
        let open = state.key().ok_or_else(locked)?;
        if let Some(name) = input.name {
            row.name = clean_name(&name)?;
        }
        if let Some(note) = input.note {
            row.note = clean_note(&note)?;
        }
        if let Some(projects) = input.projects {
            row.projects = check_projects(projects)?;
        }
        if let Some(value) = input.value {
            check_value(&row.name, &value)?;
            row.sealed = open.key.seal(&row.id, &value);
        }
        row.updated_at = now_ms();
        row
    };
    save(vec![row], "secret.changed").await?;
    answer()
}
crate::endpoint!(edit_handler => edit);

/// `DELETE /api/vault/secrets/{id}`
async fn remove(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    let vault = &app().vault;
    let _turn = vault.changing.lock().await;
    let name = {
        let mut state = vault.state.lock().unwrap();
        state.key().ok_or_else(locked)?;
        find(&state, &id)?.name
    };
    write(move |c| {
        store::secret_delete(c, &id)?;
        store::audit(c, "owner", "secret.removed", &name)
    })
    .await?;
    vault.reload().await?;
    answer()
}
crate::endpoint!(remove_handler => remove);

/// `POST /api/vault/secrets/{id}/value` — show a value. A POST, because it
/// is written down that it was read.
async fn read(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    let (name, value) = {
        let mut state = app().vault.state.lock().unwrap();
        let row = find(&state, &id)?;
        let open = state.key().ok_or_else(locked)?;
        let value = open.key.open(&row.id, &row.sealed).ok_or_else(|| ApiError::internal("what is stored of this secret is damaged; save it again"))?;
        (row.name, value)
    };
    app().hub.db.write_behind(move |c| store::audit(c, "owner", "secret.read", &name), |_| {});
    Ok(json!({"value": value}))
}
crate::endpoint!(read_handler => read);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_opens_only_with_its_key_and_as_itself() {
        let key = Key(enc::random());
        let sealed = key.seal("sec_1", "hunter2 é");
        assert!(!sealed.windows(7).any(|w| w == b"hunter2"));
        assert_eq!(sealed.len(), "hunter2 é".len() + SEAL_OVERHEAD);
        assert_eq!(key.open("sec_1", &sealed).as_deref(), Some("hunter2 é"));
        assert_ne!(sealed, key.seal("sec_1", "hunter2 é"), "never the same twice");
        assert_eq!(key.open("sec_2", &sealed), None, "it is not another secret's value");
        assert_eq!(Key(enc::random()).open("sec_1", &sealed), None);
        let mut changed = sealed.clone();
        changed[14] ^= 1;
        assert_eq!(key.open("sec_1", &changed), None);
        for short in [&[][..], &sealed[..5], &sealed[..NONCE_LEN + 3]] {
            assert_eq!(key.open("sec_1", short), None);
        }
    }

    #[test]
    fn each_way_in_opens_the_same_vault_and_nothing_else_does() {
        let key = Key(enc::random());
        let (one, two) = (enc::random::<32>(), enc::random::<32>());
        let (first, second) = (slot(&key, Some(vec![1]), &one), slot(&key, Some(vec![2]), &two));
        assert_eq!(unseal(&first, &one).unwrap().0, key.0);
        assert_eq!(unseal(&second, &two).unwrap().0, key.0);
        assert!(unseal(&first, &two).is_none() && unseal(&second, &one).is_none());
        assert!(!first.sealed.windows(32).any(|w| w == key.0));
        // The recovery code forgives how it is typed.
        let code = new_recovery_code();
        assert_eq!(code.len(), RECOVERY_CHARS + RECOVERY_CHARS / 4 - 1);
        let row = slot(&key, None, auth::normalize_token(&code).as_bytes());
        assert_eq!(unseal(&row, auth::normalize_token(&code.to_lowercase().replace('-', " ")).as_bytes()).unwrap().0, key.0);
    }

    #[test]
    fn a_vault_locks_when_its_time_is_up() {
        let mut state = State { hours: 8, ..Default::default() };
        assert!(state.key().is_none());
        state.open = Some(Open { key: Key([1; 32]), since: now_ms() - 7 * 3_600_000, logged: HashSet::new() });
        assert!(state.key().is_some());
        state.hours = 6;
        assert!(state.key().is_none() && state.open.is_none(), "whether or not the timer came by");
    }

    #[test]
    fn a_worker_only_gets_to_its_own_projects() {
        let project =
            |id: &str, worker: &str| store::ProjectRow { id: id.into(), name: id.into(), worker_id: worker.into(), dir: "/code/shop".into(), created_at: 0 };
        let all = || vec![project("p1", "w1"), project("p2", "w2")];
        assert_eq!(own_project(all(), "w2", "/code/shop").unwrap().id, "p2", "the same folder on another machine is another project");
        assert!(own_project(all(), "w3", "/code/shop").is_none() && own_project(all(), "w1", "/code").is_none());
    }

    #[test]
    fn a_name_is_there_once_in_a_project() {
        let row = |id: &str, name: &str, projects: &[&str], size: usize| SecretRow {
            id: id.into(),
            name: name.into(),
            note: String::new(),
            sealed: vec![0; size],
            projects: projects.iter().map(|p| p.to_string()).collect(),
            created_at: 0,
            updated_at: 0,
            last_used_at: None,
        };
        let name = |id: &str| id.to_uppercase();
        // One secret for several projects, and one name with a value per project.
        assert_eq!(check_all(&[row("1", "KEY", &["a", "b"], 9), row("2", "DB", &["a"], 9), row("3", "DB", &["b"], 9), row("4", "DB", &[], 9)], name), Ok(()));
        let twice = check_all(&[row("1", "DB", &["a", "b"], 9), row("2", "DB", &["b"], 9)], name).unwrap_err();
        assert!(twice.contains("“B” already has a secret called DB"), "{twice}");
        assert!(check_all(&[row("1", "A", &["a"], MAX_PROJECT_BYTES), row("2", "B", &["b"], 9)], name).is_err());
    }
}
