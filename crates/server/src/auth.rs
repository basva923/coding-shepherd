//! Authentication for the web UI.
//!
//! - The very first sign-up needs the registration token the server prints
//!   at boot. It proves the person at the browser also controls the server.
//!   `shepherd token` issues a short-lived one later (new device, lost passkey).
//! - After that, sign-in is passkey-only (WebAuthn, user verification
//!   required). There are no passwords to phish, leak or brute-force.
//! - A sign-in yields a random session token in an HttpOnly, SameSite=Strict
//!   cookie; only its SHA-256 is stored.
//! - A sign-in lasts [`LOGIN_TTL_MS`] from the moment the passkey was used,
//!   however busy it is: nothing extends it. Carrying on takes the passkey
//!   again, which makes a new sign-in in place of the old one. What a stolen
//!   cookie is worth is therefore bounded by time, not by how long its owner
//!   keeps working.
//! - State-changing requests must carry this site's `Origin`, which blocks
//!   cross-site request forgery independently of the cookie policy.
//! - A ceremony in progress is kept by the browser, not by the server
//!   ([`Flows`]): anyone may start a sign-in, so nothing is remembered for
//!   one until it has succeeded. There is nothing a stranger can fill up or
//!   use up to keep the owner out.

use crate::app::app;
use crate::guard::PerMinute;
use crate::http::{Api, ApiError, body, finish, param};
use crate::store::{self, Login, Passkey, User};
use crate::webauthn::{self, RelyingParty};
use ring::hmac;
use salvo::http::Method;
use salvo::http::cookie::{Cookie, SameSite};
use salvo::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shepherd_protocol::{enc, now_ms};
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

/// How long a sign-in lasts, from the passkey to its end.
pub const LOGIN_TTL_MS: i64 = 4 * 3600 * 1000;
const FLOW_TTL_MS: i64 = 5 * 60 * 1000;
const TOKEN_KEY: &str = "registration_token";
/// Wrong registration tokens written to the security log per minute. The
/// token itself needs no limit on guesses: it has 80 random bits.
const LOGGED_REJECTIONS_PER_MINUTE: u32 = 10;

/// What a ceremony is for. Each endpoint that finishes one accepts exactly
/// its own kind.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "for", rename_all = "snake_case")]
enum Purpose {
    /// Signing in with a passkey.
    Login,
    /// Creating a passkey for `user` with a registration token; `new_user`
    /// when the account itself is new.
    Register { user: User, new_user: bool },
    /// Adding a passkey to the account of `user`, asked for by the sign-in
    /// named `login` and only to be finished by it: when that sign-in ends,
    /// so does what it started.
    AddPasskey { user: User, login: String },
}

/// A ceremony in progress: what the server would have to remember between
/// its start and its finish.
#[derive(Serialize, Deserialize)]
struct Flow {
    /// base64url, 32 bytes.
    challenge: String,
    expires_at: i64,
    purpose: Purpose,
}

/// A flow that was opened: it is ours, in time and not used yet.
#[derive(Debug)]
struct OpenFlow {
    challenge: [u8; 32],
    expires_at: i64,
    purpose: Purpose,
}

/// The ceremonies in progress — which the server does not keep. The flow
/// handed to the browser *is* the state, sealed with a key only this
/// process has, and comes back with the answer.
///
/// Anyone can ask to start a sign-in, any number of times. A table of
/// started ceremonies therefore has to be bounded, and whatever bounds it
/// (dropping the oldest, refusing the newest) is something a stranger can
/// trigger to end the owner's sign-in. Remembering nothing leaves nothing
/// to trigger. What *is* remembered is each flow that succeeded, until it
/// would have expired, so that none can be used twice; only someone with a
/// valid passkey or registration token can add to that.
struct Flows {
    /// Made at start-up: a restart ends the ceremonies in progress, as it
    /// always did.
    key: hmac::Key,
    /// Challenges of the flows that were used, with when they expire.
    spent: Mutex<HashMap<[u8; 32], i64>>,
}

impl Flows {
    fn new() -> Flows {
        Flows { key: hmac::Key::new(hmac::HMAC_SHA256, &enc::random::<32>()), spent: Mutex::new(HashMap::new()) }
    }

    /// Begin a ceremony: the flow to hand out and its challenge.
    fn start(&self, purpose: Purpose) -> (String, [u8; 32]) {
        self.start_until(purpose, now_ms() + FLOW_TTL_MS)
    }

    fn start_until(&self, purpose: Purpose, expires_at: i64) -> (String, [u8; 32]) {
        let challenge = enc::random::<32>();
        let flow = serde_json::to_vec(&Flow { challenge: enc::b64(&challenge), expires_at, purpose }).expect("a flow is plain data");
        let seal = hmac::sign(&self.key, &flow);
        (format!("{}.{}", enc::b64(&flow), enc::b64(seal.as_ref())), challenge)
    }

    /// Whatever is wrong with a flow, the answer is to start again.
    fn expired() -> ApiError {
        ApiError::bad("this sign-in attempt expired; please try again")
    }

    /// Read a flow that came back. Nothing in it is trusted before its seal
    /// has been checked.
    fn open(&self, sealed: &str) -> Result<OpenFlow, ApiError> {
        let (flow, seal) = sealed.split_once('.').ok_or_else(Self::expired)?;
        let (flow, seal) = (enc::unb64(flow).ok_or_else(Self::expired)?, enc::unb64(seal).ok_or_else(Self::expired)?);
        hmac::verify(&self.key, &flow, &seal).map_err(|_| Self::expired())?;
        let flow: Flow = serde_json::from_slice(&flow).map_err(|_| Self::expired())?;
        let challenge: [u8; 32] = enc::unb64(&flow.challenge).and_then(|c| c.try_into().ok()).ok_or_else(Self::expired)?;
        if flow.expires_at < now_ms() || self.spent.lock().unwrap().contains_key(&challenge) {
            return Err(Self::expired());
        }
        Ok(OpenFlow { challenge, expires_at: flow.expires_at, purpose: flow.purpose })
    }

    /// Use a flow up, once what it was for has been verified and before
    /// that takes effect. Fails when it was used already — also by a
    /// request that is being handled at this very moment.
    fn spend(&self, flow: &OpenFlow) -> Result<(), ApiError> {
        let now = now_ms();
        let mut spent = self.spent.lock().unwrap();
        spent.retain(|_, expires_at| *expires_at >= now);
        match spent.insert(flow.challenge, flow.expires_at) {
            None => Ok(()),
            Some(_) => Err(Self::expired()),
        }
    }
}

pub struct Auth {
    rp: RelyingParty,
    secure: bool,
    logins: RwLock<HashMap<[u8; 32], Login>>,
    /// Signals that logins were ended, to the long-lived responses that
    /// were opened with one (see [`Auth::ended`]).
    revoked: tokio::sync::watch::Sender<()>,
    flows: Flows,
    /// Budget for writing down wrong registration tokens.
    rejections: PerMinute,
}

impl Auth {
    pub fn new(rp: RelyingParty, secure: bool, logins: Vec<Login>) -> Auth {
        Auth {
            rp,
            secure,
            logins: RwLock::new(logins.into_iter().map(|l| (l.token_hash, l)).collect()),
            revoked: tokio::sync::watch::channel(()).0,
            flows: Flows::new(),
            rejections: PerMinute::new(LOGGED_REJECTIONS_PER_MINUTE),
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

    /// The login a request is made with, if it is a valid one. This is the
    /// one place that decides so, for requests of every kind.
    fn login(&self, req: &Request) -> Option<Login> {
        self.valid(&self.login_id(req)?, now_ms())
    }

    /// The login of that name, if it exists and has not run out at `now`.
    fn valid(&self, id: &[u8; 32], now: i64) -> Option<Login> {
        self.logins.read().unwrap().get(id).filter(|login| login.expires_at >= now).cloned()
    }

    /// Whether a request is made with a valid login.
    pub fn signed_in(&self, req: &Request) -> bool {
        self.login(req).is_some()
    }

    /// End every login `keep` does not want, here and now: requests with
    /// them are refused from the next one on, and the responses that are
    /// still being written for them (live updates, a voice conversation)
    /// stop. The caller removes them from the database.
    fn end_logins(&self, keep: impl Fn(&Login) -> bool) {
        self.logins.write().unwrap().retain(|_, login| keep(login));
        self.revoked.send_replace(());
    }

    /// Whether any browser is signed in.
    fn anyone(&self) -> bool {
        let now = now_ms();
        self.logins.read().unwrap().values().any(|login| login.expires_at >= now)
    }

    /// What a long-lived response is opened with: the login to hand to
    /// [`Auth::ended`].
    pub fn stream_login(&self, req: &Request) -> Option<[u8; 32]> {
        self.login(req).map(|login| login.token_hash)
    }

    /// Returns once `login` is over: ended (signed out, here or from another
    /// browser, its passkey removed, replaced by a new sign-in) or run out.
    /// A response that outlives its request waits for this next to its
    /// work, so that the end of a login is also the end of what was already
    /// flowing to it — a stream is checked once, when it is opened, and
    /// would otherwise outlive the sign-in by as long as it stays open.
    pub async fn ended(&self, login: [u8; 32]) {
        let mut revoked = self.revoked.subscribe();
        loop {
            let now = now_ms();
            let Some(expires_at) = self.valid(&login, now).map(|login| login.expires_at) else { return };
            // The clock that decides is the wall clock (`valid`); the sleep
            // only says when to look at it again.
            let left = std::time::Duration::from_millis((expires_at - now) as u64 + 1);
            tokio::select! {
                changed = revoked.changed() => if changed.is_err() { return },
                _ = tokio::time::sleep(left) => {}
            }
        }
    }

    /// The signed-in user for a request, if any.
    pub fn user_id(&self, req: &Request) -> Option<String> {
        self.login(req).map(|login| login.user_id)
    }

    /// How much longer the login of a request lasts, for the page to know
    /// when to ask for the passkey again. A duration, not a time: the
    /// browser's clock need not agree with ours.
    fn time_left(&self, req: &Request) -> Option<i64> {
        self.login(req).map(|login| login.expires_at - now_ms())
    }

    /// Make the sign-in of a browser that just showed its passkey. It takes
    /// the place of the one the browser had, if any: a browser has one
    /// sign-in, and the cookie that was just replaced is worth nothing.
    async fn sign_in(&self, req: &Request, res: &mut Response, user_id: &str, credential_id: &[u8]) -> Result<(), ApiError> {
        let raw = enc::random::<32>();
        let now = now_ms();
        let login =
            Login { token_hash: enc::sha256(&raw), user_id: user_id.to_owned(), expires_at: now + LOGIN_TTL_MS, credential_id: Some(credential_id.to_vec()) };
        let previous = self.login_id(req);
        let agent: String = req.header::<String>("user-agent").unwrap_or_default().chars().take(200).collect();
        let stored = login.clone();
        app()
            .hub
            .db
            .write(move |c| {
                // Also where the logins that ran out leave the table: only a
                // passkey gets here, so no stranger decides when.
                store::login_delete_expired(c, now)?;
                if let Some(previous) = previous {
                    store::login_delete(c, &previous)?;
                }
                store::login_insert(c, &stored, &agent)
            })
            .await
            .map_err(ApiError::internal)?;
        self.logins.write().unwrap().insert(login.token_hash, login);
        self.end_logins(|other| other.expires_at >= now && Some(other.token_hash) != previous);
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
    let time_left = app.auth.time_left(req);
    Ok(json!({
        "setup_needed": owner.is_none(),
        "authenticated": time_left.is_some(),
        "user": owner.filter(|_| time_left.is_some()),
        "origin": app.auth.rp.origin,
        // How long this sign-in still lasts, when there is one.
        "expires_in_ms": time_left,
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
        // Some authenticators only have the extension that opens the vault
        // for passkeys that asked for it when they were made (`vault.rs`).
        "extensions": {"prf": {}},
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
    // Every token is checked, however many wrong ones came before: a limit
    // on attempts would be one that a stranger can use up for the owner.
    let token = input.token.clone();
    let (valid, owner) = app.hub.db.read(move |c| Ok((token_matches(c, &token)?, store::owner(c)?))).await.map_err(ApiError::internal)?;
    if !valid {
        if app.auth.rejections.allow() {
            app.hub.db.write_behind(|c| store::audit(c, "anonymous", "registration.rejected", "wrong or expired token"), |_| {});
        }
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
    let (flow, challenge) = app.auth.flows.start(Purpose::Register { user, new_user });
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

/// Finish creating a passkey. Without `adding` this is a registration with
/// a token, which also signs the new passkey's browser in; with it, the
/// sign-in named by `adding` is adding a passkey to its account.
async fn finish_registration(req: &mut Request, res: &mut Response, adding: Option<[u8; 32]>) -> Result<Value, ApiError> {
    let app = app();
    let input: RegisterFinish = body(req).await?;
    let flow = app.auth.flows.open(&input.flow)?;
    let (user, new_user) = match (&flow.purpose, adding) {
        (Purpose::Register { user, new_user }, None) => (user.clone(), *new_user),
        // Only the sign-in that asked may finish, and it does so signed in.
        (Purpose::AddPasskey { user, login }, Some(current)) if *login == enc::b64(&current) => (user.clone(), false),
        _ => return Err(ApiError::bad("wrong kind of request")),
    };
    let needs_token = adding.is_none();
    let client_data = enc::unb64(&input.client_data).ok_or("malformed client data")?;
    let attestation = enc::unb64(&input.attestation).ok_or("malformed attestation")?;
    let credential = webauthn::verify_registration(&app.auth.rp, &flow.challenge, &client_data, &attestation).map_err(ApiError::bad)?;
    app.auth.flows.spend(&flow)?;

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
    if adding.is_none() {
        app.auth.sign_in(req, res, &user.id, &credential_id).await?;
    }
    Ok(json!({"ok": true, "user": user}))
}

#[handler]
pub async fn register_finish_handler(req: &mut Request, res: &mut Response) {
    let result = finish_registration(req, res, None).await;
    finish(res, result);
}

/// Begin signing in. Uses discoverable credentials, so no username is
/// needed. Open to anyone, and so it stores nothing (see [`Flows`]).
async fn login_start(_req: &mut Request) -> Api {
    let app = app();
    let (flow, challenge) = app.auth.flows.start(Purpose::Login);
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
    let flow = app.auth.flows.open(&input.flow)?;
    if !matches!(flow.purpose, Purpose::Login) {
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
    // The assertion is good; it signs in once.
    app.auth.flows.spend(&flow)?;
    let (user_id, used) = (passkey.user_id.clone(), credential_id.clone());
    app.hub
        .db
        .write(move |c| {
            store::passkey_used(c, &used, count)?;
            store::audit(c, &user_id, "login", "")
        })
        .await
        .map_err(ApiError::internal)?;
    app.auth.sign_in(req, res, &passkey.user_id, &credential_id).await?;
    Ok(json!({"ok": true}))
}

#[handler]
pub async fn logout_handler(req: &mut Request, res: &mut Response) {
    let auth = &app().auth;
    if let Some(hash) = auth.login_id(req) {
        auth.end_logins(|login| login.token_hash != hash);
        // Nobody is signed in any more: nobody is there to need the secrets.
        // (A sign-in that merely ran out does not lock them: agents go on.)
        if !auth.anyone() {
            app().vault.lock("signed out");
        }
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
    let login = app.auth.login_id(req).ok_or_else(|| ApiError::unauthorized("sign in required"))?;
    let (owner, exclude) = app.hub.db.read(move |c| Ok((store::owner(c)?, store::passkey_ids(c, &user_id)?))).await.map_err(ApiError::internal)?;
    let user = owner.ok_or_else(|| ApiError::internal("no account"))?;
    let options_user = user.clone();
    let (flow, challenge) = app.auth.flows.start(Purpose::AddPasskey { user, login: enc::b64(&login) });
    Ok(json!({"flow": flow, "options": creation_options(&app.auth.rp, &options_user, &challenge, &exclude)}))
}
crate::endpoint!(passkey_add_start_handler => passkey_add_start);

#[handler]
pub async fn passkey_add_finish_handler(req: &mut Request, res: &mut Response) {
    // The sign-in this request is made with, which has to be a valid one.
    let login = app().auth.login(req).map(|login| login.token_hash);
    let result = match login {
        Some(login) => finish_registration(req, res, Some(login)).await,
        None => Err(ApiError::unauthorized("sign in required")),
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
    // It no longer opens the vault either.
    app().vault.reload().await?;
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

    fn owner() -> User {
        User { id: "usr_1".into(), name: "owner".into() }
    }

    #[test]
    fn a_flow_is_kept_by_the_browser_and_only_ours_opens() {
        let flows = Flows::new();
        let (sealed, challenge) = flows.start(Purpose::AddPasskey { user: owner(), login: "abc".into() });
        let flow = flows.open(&sealed).unwrap();
        assert_eq!(flow.challenge, challenge);
        assert!(matches!(&flow.purpose, Purpose::AddPasskey { user, login } if *user == owner() && login == "abc"));

        // Another server's flow (or ours from before a restart) is not ours.
        assert!(Flows::new().open(&sealed).is_err());
        // Neither is one that was changed: here a sign-in is made into a registration.
        let (login, _) = flows.start(Purpose::Login);
        let (body, seal) = login.split_once('.').unwrap();
        let forged = String::from_utf8(enc::unb64(body).unwrap())
            .unwrap()
            .replace(r#"{"for":"login"}"#, r#"{"for":"register","user":{"id":"usr_1","name":"x"},"new_user":true}"#);
        assert!(forged.contains("register"), "{forged}");
        assert!(flows.open(&format!("{}.{seal}", enc::b64(forged.as_bytes()))).is_err());
        assert!(flows.open(&format!("{body}.{}", enc::b64(&[0; 32]))).is_err());
        for garbage in ["", ".", "abc", "a.b.c", "!!.!!", &format!("{body}.")] {
            assert!(flows.open(garbage).is_err(), "{garbage:?}");
        }
        // And one that is too old.
        let (old, _) = flows.start_until(Purpose::Login, now_ms() - 1);
        assert!(flows.open(&old).is_err());
    }

    #[test]
    fn a_flow_is_used_once_and_starting_them_stores_nothing() {
        let flows = Flows::new();
        let (mine, _) = flows.start(Purpose::Login);
        // Someone hammers the start of a sign-in while a real one is under way.
        for _ in 0..5_000 {
            flows.start(Purpose::Login);
        }
        assert!(flows.spent.lock().unwrap().is_empty(), "nothing is remembered for a ceremony that only started");
        let flow = flows.open(&mine).expect("the real sign-in is still good");

        // Opened twice before either is finished (two requests at once): one wins.
        let again = flows.open(&mine).unwrap();
        assert!(flows.spend(&flow).is_ok());
        assert!(flows.spend(&again).is_err());
        assert!(flows.open(&mine).is_err(), "and afterwards it does not even open");

        // What is remembered goes when it would have expired anyway.
        let (short, _) = flows.start_until(Purpose::Login, now_ms());
        let short = flows.open(&short).unwrap();
        flows.spend(&short).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let (next, _) = flows.start(Purpose::Login);
        flows.spend(&flows.open(&next).unwrap()).unwrap();
        let spent = flows.spent.lock().unwrap();
        assert!(!spent.contains_key(&short.challenge) && spent.len() == 2, "{}", spent.len());
    }

    fn login(id: u8, expires_at: i64) -> Login {
        Login { token_hash: [id; 32], user_id: "usr_1".into(), expires_at, credential_id: None }
    }

    fn auth(logins: Vec<Login>) -> Auth {
        Auth::new(RelyingParty { id: "localhost".into(), origin: "http://localhost".into() }, false, logins)
    }

    #[test]
    fn a_login_is_good_until_it_runs_out() {
        let now = now_ms();
        let auth = auth(vec![login(1, now + 60_000), login(2, now - 1)]);
        assert!(auth.valid(&[1; 32], now).is_some());
        assert!(auth.valid(&[1; 32], now + 60_000).is_some() && auth.valid(&[1; 32], now + 60_001).is_none(), "nothing extends it");
        assert!(auth.valid(&[2; 32], now).is_none() && auth.valid(&[3; 32], now).is_none());
    }

    #[tokio::test]
    async fn what_was_opened_with_a_login_ends_when_it_runs_out_or_is_ended() {
        use std::time::Duration;
        let now = now_ms();
        let auth = auth(vec![login(1, now + 150), login(2, now + 3_600_000), login(3, now + 3_600_000)]);
        // One that is over already, or never was, is over at once.
        tokio::time::timeout(Duration::from_millis(50), auth.ended([9; 32])).await.expect("unknown");
        // One that runs out ends then, not before and without anyone asking.
        assert!(tokio::time::timeout(Duration::from_millis(40), auth.ended([1; 32])).await.is_err(), "still good");
        tokio::time::timeout(Duration::from_secs(5), auth.ended([1; 32])).await.expect("ran out");
        // Ending another login does not end this one; ending this one does.
        let waiting = auth.ended([2; 32]);
        tokio::pin!(waiting);
        auth.end_logins(|login| login.token_hash != [3; 32]);
        assert!(tokio::time::timeout(Duration::from_millis(40), &mut waiting).await.is_err());
        auth.end_logins(|login| login.token_hash != [2; 32]);
        tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("ended");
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
