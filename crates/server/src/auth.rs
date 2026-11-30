//! Authentication for the web UI.
//!
//! - The very first sign-up needs the registration token the server prints
//!   at boot. It proves the person at the browser also controls the server.
//!   `shepherd token` issues a short-lived one later (new device, lost passkey).
//! - After that, sign-in is passkey-only (WebAuthn, user verification
//!   required). There are no passwords to phish, leak or brute-force.
//! - A sign-in yields a random session token in an HttpOnly, SameSite=Strict
//!   cookie; only its SHA-256 is stored.
//! - State-changing requests must carry this site's `Origin`, which blocks
//!   cross-site request forgery independently of the cookie policy.

use crate::app::app;
use crate::http::{Api, ApiError, body, finish, param};
use crate::store::{self, Login, Passkey, User};
use crate::webauthn::{self, RelyingParty};
use salvo::http::Method;
use salvo::http::cookie::{Cookie, SameSite};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::{enc, now_ms};
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

const LOGIN_TTL_MS: i64 = 30 * 24 * 3600 * 1000;
const FLOW_TTL_MS: i64 = 5 * 60 * 1000;
const TOKEN_KEY: &str = "registration_token";
/// Registration attempts allowed per minute, across all clients.
const TOKEN_ATTEMPTS_PER_MINUTE: u32 = 10;

enum FlowKind {
    /// Creating a passkey for `user`; `new_user` when the account itself is new.
    Register {
        user: User,
        new_user: bool,
        needs_token: bool,
    },
    Login,
}

struct Flow {
    challenge: [u8; 32],
    kind: FlowKind,
    expires_at: i64,
}

pub struct Auth {
    rp: RelyingParty,
    secure: bool,
    logins: RwLock<HashMap<[u8; 32], Login>>,
    /// Signals that logins were ended, to the long-lived responses that
    /// were opened with one (see [`Auth::ended`]).
    revoked: tokio::sync::watch::Sender<()>,
    flows: Mutex<HashMap<String, Flow>>,
    /// `(window start, attempts)` for the registration token.
    attempts: Mutex<(i64, u32)>,
}

impl Auth {
    pub fn new(rp: RelyingParty, secure: bool, logins: Vec<Login>) -> Auth {
        Auth {
            rp,
            secure,
            logins: RwLock::new(logins.into_iter().map(|l| (l.token_hash, l)).collect()),
            revoked: tokio::sync::watch::channel(()).0,
            flows: Mutex::new(HashMap::new()),
            attempts: Mutex::new((0, 0)),
        }
    }

    fn cookie_name(&self) -> &'static str {
        // The __Host- prefix makes browsers refuse the cookie unless it is
        // Secure, host-only and Path=/, so a sibling subdomain cannot set it.
        if self.secure { "__Host-shepherd_session" } else { "shepherd_session" }
    }

    /// The name of the login a request carries (the hash of its cookie),
    /// whether or not such a login exists.
    fn login_id(&self, req: &Request) -> Option<[u8; 32]> {
        Some(enc::sha256(&enc::unb64(req.cookie(self.cookie_name())?.value())?))
    }

    /// The login a request is made with, if it is a valid one.
    fn login(&self, req: &Request) -> Option<Login> {
        let login = self.logins.read().unwrap().get(&self.login_id(req)?).cloned()?;
        (login.expires_at >= now_ms()).then_some(login)
    }

    /// End every login `keep` does not want, here and now: requests with
    /// them are refused from the next one on, and the responses that are
    /// still being written for them (live updates, a voice conversation)
    /// stop. The caller removes them from the database.
    fn end_logins(&self, keep: impl Fn(&Login) -> bool) {
        self.logins.write().unwrap().retain(|_, login| keep(login));
        self.revoked.send_replace(());
    }

    /// What a long-lived response is opened with: the login to hand to
    /// [`Auth::ended`].
    pub fn stream_login(&self, req: &Request) -> Option<[u8; 32]> {
        self.login(req).map(|login| login.token_hash)
    }

    /// Returns once `login` has been ended (signed out, here or from another
    /// browser, or its passkey removed). A response that outlives its
    /// request waits for this next to its work, so that ending a login also
    /// ends what was already flowing to it.
    pub async fn ended(&self, login: [u8; 32]) {
        let mut revoked = self.revoked.subscribe();
        while self.logins.read().unwrap().contains_key(&login) {
            if revoked.changed().await.is_err() {
                return;
            }
        }
    }

    /// The signed-in user for a request, if any.
    pub fn user_id(&self, req: &Request) -> Option<String> {
        let hash = self.login_id(req)?;
        let now = now_ms();
        let login = self.logins.read().unwrap().get(&hash).cloned()?;
        if login.expires_at < now {
            self.end_logins(|other| other.token_hash != hash);
            return None;
        }
        // Sliding expiry, written at most once a day per login.
        if login.expires_at - now < LOGIN_TTL_MS - 24 * 3600 * 1000 {
            let expires_at = now + LOGIN_TTL_MS;
            if let Some(entry) = self.logins.write().unwrap().get_mut(&hash) {
                entry.expires_at = expires_at;
            }
            app().hub.db.write_behind(move |c| store::login_touch(c, &hash, expires_at), |_| {});
        }
        Some(login.user_id)
    }

    fn start_flow(&self, kind: FlowKind) -> (String, [u8; 32]) {
        let (id, challenge) = (enc::b64(&enc::random::<16>()), enc::random::<32>());
        let now = now_ms();
        let mut flows = self.flows.lock().unwrap();
        flows.retain(|_, flow| flow.expires_at > now);
        // Bound memory even if someone hammers the start endpoints — by
        // dropping the oldest attempts, so that hammering cannot wipe out
        // the sign-in a real person started a moment ago.
        while flows.len() >= 1000 {
            let Some(oldest) = flows.iter().min_by_key(|(_, flow)| flow.expires_at).map(|(id, _)| id.clone()) else { break };
            flows.remove(&oldest);
        }
        flows.insert(id.clone(), Flow { challenge, kind, expires_at: now + FLOW_TTL_MS });
        (id, challenge)
    }

    /// Flows are single use: taking one removes it.
    fn take_flow(&self, id: &str) -> Result<Flow, ApiError> {
        let flow = self.flows.lock().unwrap().remove(id).ok_or_else(|| ApiError::bad("this sign-in attempt expired; please try again"))?;
        if flow.expires_at < now_ms() {
            return Err(ApiError::bad("this sign-in attempt expired; please try again"));
        }
        Ok(flow)
    }

    fn allow_token_attempt(&self) -> bool {
        let now = now_ms();
        let mut attempts = self.attempts.lock().unwrap();
        if now - attempts.0 > 60_000 {
            *attempts = (now, 0);
        }
        attempts.1 += 1;
        attempts.1 <= TOKEN_ATTEMPTS_PER_MINUTE
    }

    async fn sign_in(&self, res: &mut Response, user_id: &str, credential_id: &[u8], user_agent: &str) -> Result<(), ApiError> {
        let raw = enc::random::<32>();
        let login = Login {
            token_hash: enc::sha256(&raw),
            user_id: user_id.to_owned(),
            expires_at: now_ms() + LOGIN_TTL_MS,
            credential_id: Some(credential_id.to_vec()),
        };
        let (stored, agent) = (login.clone(), user_agent.chars().take(200).collect::<String>());
        app().hub.db.write(move |c| store::login_insert(c, &stored, &agent)).await.map_err(ApiError::internal)?;
        self.logins.write().unwrap().insert(login.token_hash, login);
        let cookie = Cookie::build((self.cookie_name(), enc::b64(&raw)))
            .http_only(true)
            .same_site(SameSite::Strict)
            .secure(self.secure)
            .path("/")
            .max_age(salvo::http::cookie::time::Duration::milliseconds(LOGIN_TTL_MS))
            .build();
        res.add_cookie(cookie);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// registration token
// ---------------------------------------------------------------------------

/// Tokens are shown as `XXXX-XXXX-XXXX-XXXX`; accept sloppy typing.
pub fn normalize_token(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            'U' => 'V',
            other => other,
        })
        .collect()
}

/// Create a registration token, replacing any previous one. `ttl_ms` of
/// `None` means it stays valid until used.
pub fn issue_token(conn: &rusqlite::Connection, ttl_ms: Option<i64>) -> rusqlite::Result<String> {
    let raw = enc::random_b32(16); // 80 bits
    let record = json!({"hash": enc::hex(&enc::sha256(raw.as_bytes())), "expires_at": ttl_ms.map(|ttl| now_ms() + ttl)});
    store::meta_set(conn, TOKEN_KEY, record.to_string().as_bytes())?;
    let groups: Vec<&str> = (0..4).map(|i| &raw[i * 4..i * 4 + 4]).collect();
    Ok(groups.join("-"))
}

fn token_matches(conn: &rusqlite::Connection, token: &str) -> rusqlite::Result<bool> {
    let Some(stored) = store::meta_get(conn, TOKEN_KEY)? else { return Ok(false) };
    let Ok(record) = serde_json::from_slice::<Value>(&stored) else { return Ok(false) };
    if record.get("expires_at").and_then(Value::as_i64).is_some_and(|at| at < now_ms()) {
        return Ok(false);
    }
    let expected = record.get("hash").and_then(Value::as_str).and_then(enc::unhex).unwrap_or_default();
    Ok(enc::ct_eq(&enc::sha256(normalize_token(token).as_bytes()), &expected))
}

// ---------------------------------------------------------------------------
// middleware
// ---------------------------------------------------------------------------

/// Reject state-changing requests that do not come from our own pages.
#[handler]
pub async fn same_origin(req: &mut Request, res: &mut Response, ctrl: &mut FlowCtrl) {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        let origin = req.header::<String>("origin").unwrap_or_default();
        if !origin.eq_ignore_ascii_case(&app().auth.rp.origin) {
            finish(res, Err(ApiError::forbidden("cross-site request refused")));
            ctrl.skip_rest();
        }
    }
}

/// Require a signed-in user; stores the user id in the depot.
#[handler]
pub async fn require_login(req: &mut Request, depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
    match app().auth.user_id(req) {
        Some(user_id) => {
            depot.insert("user_id", user_id);
        }
        None => {
            finish(res, Err(ApiError::unauthorized("sign in required")));
            ctrl.skip_rest();
        }
    }
}

// ---------------------------------------------------------------------------
// handlers
// ---------------------------------------------------------------------------

async fn state(req: &mut Request) -> Api {
    let app = app();
    let owner = app.hub.db.read(store::owner).await.map_err(ApiError::internal)?;
    let user_id = app.auth.user_id(req);
    Ok(json!({
        "setup_needed": owner.is_none(),
        "authenticated": user_id.is_some(),
        "user": owner.filter(|_| user_id.is_some()),
        "origin": app.auth.rp.origin,
    }))
}
crate::endpoint!(state_handler => state);

fn creation_options(rp: &RelyingParty, user: &User, challenge: &[u8], exclude: &[Vec<u8>]) -> Value {
    json!({
        "rp": {"id": rp.id, "name": "Coding Shepherd"},
        "user": {"id": enc::b64(user.id.as_bytes()), "name": user.name, "displayName": user.name},
        "challenge": enc::b64(challenge),
        "pubKeyCredParams": [
            {"type": "public-key", "alg": webauthn::ALG_ES256},
            {"type": "public-key", "alg": webauthn::ALG_EDDSA},
            {"type": "public-key", "alg": webauthn::ALG_RS256},
        ],
        "authenticatorSelection": {"residentKey": "required", "requireResidentKey": true, "userVerification": "required"},
        "attestation": "none",
        "timeout": FLOW_TTL_MS,
        "excludeCredentials": exclude.iter().map(|id| json!({"type": "public-key", "id": enc::b64(id)})).collect::<Vec<_>>(),
    })
}

#[derive(Deserialize)]
struct RegisterStart {
    token: String,
    #[serde(default)]
    name: String,
}

/// Begin creating a passkey with a registration token.
async fn register_start(req: &mut Request) -> Api {
    let app = app();
    let input: RegisterStart = body(req).await?;
    if !app.auth.allow_token_attempt() {
        return Err(ApiError::too_many("too many attempts; wait a minute and try again"));
    }
    let token = input.token.clone();
    let (valid, owner) = app.hub.db.read(move |c| Ok((token_matches(c, &token)?, store::owner(c)?))).await.map_err(ApiError::internal)?;
    if !valid {
        app.hub.db.write_behind(|c| store::audit(c, "anonymous", "registration.rejected", "wrong or expired token"), |_| {});
        return Err(ApiError::forbidden(
            "that registration token is not valid. It is printed in the server's terminal at start-up; `shepherd token` creates a new one.",
        ));
    }
    // This is a single-owner system: later tokens add a passkey to the owner.
    let (user, new_user) = match owner {
        Some(user) => (user, false),
        None => {
            let name: String = input.name.trim().chars().take(64).collect();
            (User { id: enc::new_id("usr"), name: if name.is_empty() { "owner".into() } else { name } }, true)
        }
    };
    let user_id = user.id.clone();
    let exclude = app.hub.db.read(move |c| store::passkey_ids(c, &user_id)).await.map_err(ApiError::internal)?;
    let options_user = user.clone();
    let (flow, challenge) = app.auth.start_flow(FlowKind::Register { user, new_user, needs_token: true });
    Ok(json!({"flow": flow, "options": creation_options(&app.auth.rp, &options_user, &challenge, &exclude)}))
}
crate::endpoint!(register_start_handler => register_start);

#[derive(Deserialize)]
struct RegisterFinish {
    flow: String,
    #[serde(default)]
    token: String,
    client_data: String,
    attestation: String,
    #[serde(default)]
    label: String,
}

async fn finish_registration(req: &mut Request, res: &mut Response, sign_in: bool) -> Result<Value, ApiError> {
    let app = app();
    let input: RegisterFinish = body(req).await?;
    let flow = app.auth.take_flow(&input.flow)?;
    let FlowKind::Register { user, new_user, needs_token } = flow.kind else {
        return Err(ApiError::bad("wrong kind of request"));
    };
    let client_data = enc::unb64(&input.client_data).ok_or("malformed client data")?;
    let attestation = enc::unb64(&input.attestation).ok_or("malformed attestation")?;
    let credential = webauthn::verify_registration(&app.auth.rp, &flow.challenge, &client_data, &attestation).map_err(ApiError::bad)?;

    let credential_id = credential.credential_id.clone();
    let passkey = Passkey {
        credential_id: credential.credential_id,
        user_id: user.id.clone(),
        algorithm: credential.algorithm,
        public_key: credential.public_key,
        sign_count: credential.sign_count,
    };
    let label: String = input.label.trim().chars().take(64).collect();
    let (token, stored_user) = (input.token.clone(), user.clone());
    // One transaction: the token is checked again and burned together with
    // the insert, so it can never be used twice, even concurrently.
    let stored = app
        .hub
        .db
        .write(move |c| {
            if needs_token {
                if !token_matches(c, &token)? {
                    return Ok(false);
                }
                store::meta_delete(c, TOKEN_KEY)?;
            }
            if new_user {
                if store::owner(c)?.is_some() {
                    return Ok(false);
                }
                store::user_insert(c, &stored_user)?;
            }
            store::passkey_insert(c, &passkey, &label)?;
            store::audit(c, &stored_user.name, "passkey.created", &label)?;
            Ok(true)
        })
        .await
        .map_err(|e| if e.contains("UNIQUE") { ApiError::bad("this passkey is already registered") } else { ApiError::internal(e) })?;
    if !stored {
        return Err(ApiError::forbidden("the registration token was already used or expired"));
    }
    if sign_in {
        let agent = req.header::<String>("user-agent").unwrap_or_default();
        app.auth.sign_in(res, &user.id, &credential_id, &agent).await?;
    }
    Ok(json!({"ok": true, "user": user}))
}

#[handler]
pub async fn register_finish_handler(req: &mut Request, res: &mut Response) {
    let result = finish_registration(req, res, true).await;
    finish(res, result);
}

/// Begin signing in. Uses discoverable credentials, so no username is needed.
async fn login_start(_req: &mut Request) -> Api {
    let app = app();
    let (flow, challenge) = app.auth.start_flow(FlowKind::Login);
    Ok(json!({
        "flow": flow,
        "options": {
            "challenge": enc::b64(&challenge),
            "rpId": app.auth.rp.id,
            "userVerification": "required",
            "timeout": FLOW_TTL_MS,
            "allowCredentials": [],
        },
    }))
}
crate::endpoint!(login_start_handler => login_start);

#[derive(Deserialize)]
struct LoginFinish {
    flow: String,
    /// base64url credential id (`rawId`).
    id: String,
    client_data: String,
    authenticator_data: String,
    signature: String,
}

#[handler]
pub async fn login_finish_handler(req: &mut Request, res: &mut Response) {
    let result = login_finish(req, res).await;
    finish(res, result);
}

async fn login_finish(req: &mut Request, res: &mut Response) -> Api {
    let app = app();
    let input: LoginFinish = body(req).await?;
    let flow = app.auth.take_flow(&input.flow)?;
    if !matches!(flow.kind, FlowKind::Login) {
        return Err(ApiError::bad("wrong kind of request"));
    }
    let decode = |text: &str, what: &str| enc::unb64(text).ok_or_else(|| ApiError::bad(format!("malformed {what}")));
    let credential_id = decode(&input.id, "credential id")?;
    let client_data = decode(&input.client_data, "client data")?;
    let authenticator_data = decode(&input.authenticator_data, "authenticator data")?;
    let signature = decode(&input.signature, "signature")?;

    let lookup = credential_id.clone();
    let passkey = app.hub.db.read(move |c| store::passkey_get(c, &lookup)).await.map_err(ApiError::internal)?;
    // Same answer for "unknown passkey" and "bad signature".
    let denied = || ApiError::unauthorized("this passkey is not registered here");
    let passkey = passkey.ok_or_else(denied)?;
    let assertion = webauthn::Assertion { client_data_json: &client_data, authenticator_data: &authenticator_data, signature: &signature };
    let stored = webauthn::StoredKey { algorithm: passkey.algorithm, public_key: &passkey.public_key, sign_count: passkey.sign_count };
    let count = webauthn::verify_assertion(&app.auth.rp, &flow.challenge, &assertion, &stored).map_err(|reason| {
        let detail = reason.clone();
        app.hub.db.write_behind(move |c| store::audit(c, "anonymous", "login.rejected", &detail), |_| {});
        // Configuration problems are worth showing; forgeries get no detail.
        if reason.contains("configured for") { ApiError::bad(reason) } else { denied() }
    })?;
    let (user_id, used) = (passkey.user_id.clone(), credential_id.clone());
    app.hub
        .db
        .write(move |c| {
            store::passkey_used(c, &used, count)?;
            store::audit(c, &user_id, "login", "")
        })
        .await
        .map_err(ApiError::internal)?;
    let agent = req.header::<String>("user-agent").unwrap_or_default();
    app.auth.sign_in(res, &passkey.user_id, &credential_id, &agent).await?;
    Ok(json!({"ok": true}))
}

#[handler]
pub async fn logout_handler(req: &mut Request, res: &mut Response) {
    let auth = &app().auth;
    if let Some(hash) = auth.login_id(req) {
        auth.end_logins(|login| login.token_hash != hash);
        app().hub.db.write_behind(move |c| store::login_delete(c, &hash), |_| {});
    }
    res.add_cookie(Cookie::build((auth.cookie_name(), "")).path("/").secure(auth.secure).max_age(salvo::http::cookie::time::Duration::ZERO).build());
    finish(res, Ok(json!({"ok": true})));
}

// ---- passkey management (signed in) ----------------------------------------

fn current_user(req: &Request) -> Result<String, ApiError> {
    app().auth.user_id(req).ok_or_else(|| ApiError::unauthorized("sign in required"))
}

async fn passkeys(req: &mut Request) -> Api {
    let user_id = current_user(req)?;
    // Which one this browser signed in with: removing that one signs it out.
    let current = app().auth.login(req).and_then(|login| login.credential_id).map(|id| enc::b64(&id));
    let list = app().hub.db.read(move |c| store::passkey_list(c, &user_id)).await.map_err(ApiError::internal)?;
    Ok(json!({"passkeys": list, "current": current}))
}
crate::endpoint!(passkeys_handler => passkeys);

/// Begin adding another passkey to the signed-in account (no token needed).
async fn passkey_add_start(req: &mut Request) -> Api {
    let app = app();
    let user_id = current_user(req)?;
    let (owner, exclude) = app.hub.db.read(move |c| Ok((store::owner(c)?, store::passkey_ids(c, &user_id)?))).await.map_err(ApiError::internal)?;
    let user = owner.ok_or_else(|| ApiError::internal("no account"))?;
    let options_user = user.clone();
    let (flow, challenge) = app.auth.start_flow(FlowKind::Register { user, new_user: false, needs_token: false });
    Ok(json!({"flow": flow, "options": creation_options(&app.auth.rp, &options_user, &challenge, &exclude)}))
}
crate::endpoint!(passkey_add_start_handler => passkey_add_start);

#[handler]
pub async fn passkey_add_finish_handler(req: &mut Request, res: &mut Response) {
    let result = match current_user(req) {
        Ok(_) => finish_registration(req, res, false).await,
        Err(e) => Err(e),
    };
    finish(res, result);
}

async fn passkey_delete(req: &mut Request) -> Api {
    let user_id = current_user(req)?;
    let id = enc::unb64(&param(req, "id")?).ok_or("malformed passkey id")?;
    let (actor, credential) = (user_id.clone(), id.clone());
    let removed = app()
        .hub
        .db
        .write(move |c| {
            let removed = store::passkey_delete(c, &user_id, &id)?;
            if removed {
                // The device that held it is signed out as well.
                store::login_delete_by_credential(c, &id)?;
                store::audit(c, &actor, "passkey.deleted", "")?;
            }
            Ok(removed)
        })
        .await
        .map_err(ApiError::internal)?;
    if !removed {
        return Err(ApiError::bad("the last passkey cannot be removed (you would be locked out)"));
    }
    app().auth.end_logins(|login| login.credential_id.as_deref() != Some(credential.as_slice()));
    Ok(json!({"ok": true}))
}
crate::endpoint!(passkey_delete_handler => passkey_delete);

/// Sign every other browser out: the answer to "I lost a device" and to
/// "someone may have my session".
async fn logout_others(req: &mut Request) -> Api {
    let auth = &app().auth;
    let user_id = current_user(req)?;
    let current = auth.login_id(req).ok_or_else(|| ApiError::unauthorized("sign in required"))?;
    let ended = app()
        .hub
        .db
        .write(move |c| {
            let ended = store::login_delete_others(c, &current)?;
            store::audit(c, &user_id, "logins.ended", &format!("{ended} other sign-in(s)"))?;
            Ok(ended)
        })
        .await
        .map_err(ApiError::internal)?;
    auth.end_logins(|login| login.token_hash == current);
    Ok(json!({"ended": ended}))
}
crate::endpoint!(logout_others_handler => logout_others);

async fn audit_log(_req: &mut Request) -> Api {
    let rows = app().hub.db.read(|c| store::audit_recent(c, 200)).await.map_err(ApiError::internal)?;
    Ok(json!({"entries": rows}))
}
crate::endpoint!(audit_handler => audit_log);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_normalisation_forgives_typing() {
        assert_eq!(normalize_token(" ab1o-il0u  9zzz-0000 "), "AB10110V9ZZZ0000");
    }

    #[test]
    fn tokens_are_single_purpose_and_can_expire() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL)").unwrap();
        assert!(!token_matches(&conn, "anything").unwrap());
        let token = issue_token(&conn, None).unwrap();
        assert_eq!(token.len(), 19);
        assert!(token_matches(&conn, &token).unwrap());
        assert!(token_matches(&conn, &token.to_lowercase().replace('-', " ")).unwrap());
        assert!(!token_matches(&conn, "AAAA-AAAA-AAAA-AAAA").unwrap());
        // Issuing a new one invalidates the old one.
        let newer = issue_token(&conn, Some(60_000)).unwrap();
        assert!(!token_matches(&conn, &token).unwrap() && token_matches(&conn, &newer).unwrap());
        let expired = issue_token(&conn, Some(-1)).unwrap();
        assert!(!token_matches(&conn, &expired).unwrap());
    }
}
