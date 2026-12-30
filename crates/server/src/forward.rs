//! Port forwarding: a port of a worker's machine as `localhost` on another
//! machine. An agent on a server somewhere starts the application it built;
//! the owner wants to click through it in the browser on their laptop.
//!
//! A **forward** is a row: this port of this worker, listened for on that
//! port of that machine. The machine that listens is another worker, or a
//! **forwarder**: the forwarding script (`/forward.py`), for a laptop on
//! which a worker cannot be installed. The script can do one thing: listen
//! for the forwards the owner gave it.
//!
//! The bytes travel over links that exist already and are authenticated
//! already — each worker's link to this server, and the script's — so
//! nothing is exposed anywhere: no port is opened on a server, no address
//! is handed out, and both ends only ever touch their own `localhost`.
//! This server sits in the middle and decides (see
//! `shepherd_protocol::forward` for what is said on the wire):
//!
//! - **Only the owner makes a forward**, signed in, or through Shepherd
//!   when they ask for it. No worker, session or script can.
//! - **A listener opens connections for its own forwards only**, and names
//!   a forward, never a destination: where a connection leads is read from
//!   the row. A stolen script token is worth the ports the owner forwarded
//!   to that script, for as long as they did, and nothing else.
//! - **The far end is always a worker's own machine.** A forward is a
//!   port number; there is no host in it, so a worker cannot be used to
//!   reach into the network it is on.
//! - **What a stranger can hold stays bounded.** The script's link proves
//!   who it is in the request that opens it, so there is no socket that
//!   waits for a first word. Streams are counted per listener, and every
//!   stream is held to its window here, whatever its ends do.

use crate::app::app;
use crate::guard::PerMinute;
use crate::http::{Api, ApiError, body, param};
use crate::store::{self, ForwardRow, ForwarderRow};
use futures_util::{SinkExt, StreamExt};
use salvo::http::StatusCode;
use salvo::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use salvo::prelude::*;
use salvo::websocket::{Message, WebSocket, WebSocketUpgrade};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shepherd_protocol::forward::{Frame, Listen, MAX_CHUNK, MIN_LOCAL_PORT, WINDOW, stream_id_ok};
use shepherd_protocol::{ToServer, enc, now_ms};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;

/// The first worker version that forwards ports.
const FORWARD_SINCE: &str = "0.15.0";
/// One person's forwards and forwarding machines; beyond this something is
/// generating them.
const MAX_FORWARDS: usize = 200;
const MAX_FORWARDERS: usize = 50;
/// Connections one listener may have open at once. A page opens a handful.
const MAX_STREAMS_PER_LISTENER: usize = 256;
/// How long the command that sets the script up stays valid.
const CODE_TTL_MS: i64 = 15 * 60 * 1000;
/// The largest message the script may send: a part of a stream, as base64.
const SCRIPT_MAX_MESSAGE: usize = 128 * 1024;
const PING_EVERY: Duration = Duration::from_secs(25);
/// The script answers every ping; one that is silent this long is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(90);
/// Rejected scripts written to the security log per minute.
static REJECTIONS: PerMinute = PerMinute::new(20);

/// The script itself. It holds no secret and is the same for everyone.
const SCRIPT: &str = include_str!("../forward/shepherd-forward.py");

/// One end of a forward, as this server knows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Peer {
    Worker(String),
    Forwarder(String),
}

impl Peer {
    fn new(kind: &str, id: &str) -> Option<Peer> {
        match kind {
            "worker" => Some(Peer::Worker(id.to_owned())),
            "forwarder" => Some(Peer::Forwarder(id.to_owned())),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Peer::Worker(_) => "worker",
            Peer::Forwarder(_) => "forwarder",
        }
    }

    fn id(&self) -> &str {
        match self {
            Peer::Worker(id) | Peer::Forwarder(id) => id,
        }
    }
}

/// Where a forward is listened for.
fn listener(row: &ForwardRow) -> Peer {
    if row.to_kind == "worker" { Peer::Worker(row.to_id.clone()) } else { Peer::Forwarder(row.to_id.clone()) }
}

struct Conn {
    tx: mpsc::UnboundedSender<Frame>,
    generation: u64,
}

struct Forwarder {
    row: ForwarderRow,
    conn: Option<Conn>,
}

impl Forwarder {
    /// Made, and its code ran out before the script was ever started with it.
    fn lapsed(&self, now: i64) -> bool {
        self.row.token_hash.is_none() && self.row.code_expires_at.is_none_or(|until| until <= now)
    }
}

/// A connection being forwarded.
struct Stream {
    forward: String,
    listener: Peer,
    /// The worker that connected to the port.
    dialer: String,
    /// Bytes each end may still be sent before it confirms some.
    to_dialer: u64,
    to_listener: u64,
}

impl Stream {
    /// Whether a frame one end sent is passed on to the other; an error
    /// when it breaks the rules, which ends the stream. Each end may have
    /// sent a window's worth that the other has not confirmed, and no more:
    /// that is what keeps a stream from piling up in this server, whatever
    /// its ends do.
    fn admit(&mut self, from_listener: bool, frame: &Frame) -> Result<bool, &'static str> {
        // `sending`: what the sender may still send; `receiving`: what it
        // may still be sent.
        let (sending, receiving) = if from_listener { (&mut self.to_dialer, &mut self.to_listener) } else { (&mut self.to_listener, &mut self.to_dialer) };
        match frame {
            Frame::Data { data, .. } => {
                let bytes = raw_len(data);
                if bytes > MAX_CHUNK as u64 || bytes > *sending {
                    return Err("the connection sent more than it may");
                }
                *sending -= bytes;
            }
            Frame::Credit { bytes, .. } => {
                // A confirmation of nothing is passed on to nobody: frames
                // that cost their sender nothing must not pile up for the
                // other end.
                if *bytes == 0 || *receiving >= WINDOW {
                    return Ok(false);
                }
                *receiving = receiving.saturating_add(*bytes).min(WINDOW);
            }
            _ => {}
        }
        Ok(true)
    }
}

/// A forward as the UI sees it.
#[derive(Serialize)]
pub struct ForwardView {
    #[serde(flatten)]
    pub row: ForwardRow,
    /// `listening`, `starting`, `offline` (its listener is not connected) or
    /// `error` (the listener says why in `error`).
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct ForwarderView {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// Whether the script ever ran with its code. Until then it is a name
    /// that waits, until `code_expires_at`.
    pub enrolled: bool,
    pub code_expires_at: Option<i64>,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
}

pub struct Forwards {
    rows: RwLock<HashMap<String, ForwardRow>>,
    forwarders: RwLock<HashMap<String, Forwarder>>,
    /// What each forward's listener said of it on its current connection:
    /// `None` when it listens, else why it does not.
    listening: Mutex<HashMap<String, Option<String>>>,
    streams: Mutex<HashMap<String, Stream>>,
    next_generation: AtomicU64,
}

/// How many bytes a base64 text holds, without decoding it.
fn raw_len(base64: &str) -> u64 {
    (base64.trim_end_matches('=').len() as u64 * 3) / 4
}

/// Plain text of bounded length: what a listener says is shown to the owner.
fn plain(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

impl Forwards {
    pub fn new(rows: Vec<ForwardRow>, forwarders: Vec<ForwarderRow>) -> Forwards {
        Forwards {
            rows: RwLock::new(rows.into_iter().map(|row| (row.id.clone(), row)).collect()),
            forwarders: RwLock::new(forwarders.into_iter().map(|row| (row.id.clone(), Forwarder { row, conn: None })).collect()),
            listening: Mutex::default(),
            streams: Mutex::default(),
            next_generation: AtomicU64::new(1),
        }
    }

    // ---- what there is ---------------------------------------------------------

    fn online(&self, peer: &Peer) -> bool {
        match peer {
            Peer::Worker(id) => app().hub.worker(id).is_some_and(|w| w.online),
            Peer::Forwarder(id) => self.forwarders.read().unwrap().get(id).is_some_and(|f| f.conn.is_some()),
        }
    }

    /// What the owner calls a machine.
    fn name(&self, peer: &Peer) -> String {
        match peer {
            Peer::Worker(id) => app().hub.worker(id).map(|w| w.name),
            Peer::Forwarder(id) => self.forwarders.read().unwrap().get(id).map(|f| f.row.name.clone()),
        }
        .unwrap_or_else(|| "a machine that is gone".into())
    }

    fn view(&self, row: ForwardRow) -> ForwardView {
        let said = self.listening.lock().unwrap().get(&row.id).cloned();
        let (state, error) = match said {
            _ if !self.online(&listener(&row)) => ("offline", None),
            Some(None) => ("listening", None),
            Some(Some(error)) => ("error", Some(error)),
            None => ("starting", None),
        };
        ForwardView { row, state, error }
    }

    pub fn forwards(&self) -> Vec<ForwardView> {
        let mut rows: Vec<ForwardRow> = self.rows.read().unwrap().values().cloned().collect();
        rows.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        rows.into_iter().map(|row| self.view(row)).collect()
    }

    pub fn forwarders(&self) -> Vec<ForwarderView> {
        let now = now_ms();
        let mut list: Vec<ForwarderView> = self
            .forwarders
            .read()
            .unwrap()
            .values()
            .filter(|f| !f.lapsed(now))
            .map(|f| ForwarderView {
                id: f.row.id.clone(),
                name: f.row.name.clone(),
                online: f.conn.is_some(),
                enrolled: f.row.token_hash.is_some(),
                code_expires_at: f.row.code_expires_at,
                created_at: f.row.created_at,
                last_seen_at: f.row.last_seen_at,
            })
            .collect();
        list.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        list
    }

    /// Everything, as the UI gets it: at first, and whenever any of it changes.
    pub fn snapshot(&self) -> Value {
        json!({"forwards": self.forwards(), "forwarders": self.forwarders()})
    }

    fn announce(&self) {
        let mut message = self.snapshot();
        message["t"] = json!("forwards");
        app().hub.announce(message);
    }

    // ---- saying things to the ends --------------------------------------------

    fn send(&self, peer: &Peer, frame: Frame) -> Result<(), String> {
        match peer {
            Peer::Worker(id) => app().hub.forward_to_worker(id, frame),
            Peer::Forwarder(id) => {
                let forwarders = self.forwarders.read().unwrap();
                let conn = forwarders.get(id).and_then(|f| f.conn.as_ref()).ok_or("the forwarding script is not running")?;
                conn.tx.send(frame).map_err(|_| "the forwarding script is not running".to_owned())
            }
        }
    }

    /// Tell a listener what it is to listen for: all of it, every time.
    fn tell(&self, peer: &Peer) {
        if let Peer::Worker(id) = peer
            && app().hub.worker_can(id, FORWARD_SINCE, "forward ports").is_err()
        {
            return;
        }
        let forwards: Vec<Listen> = self
            .rows
            .read()
            .unwrap()
            .values()
            .filter(|row| &listener(row) == peer)
            .map(|row| Listen {
                id: row.id.clone(),
                port: row.local_port,
                label: format!("port {} on {}", row.port, self.name(&Peer::Worker(row.worker_id.clone()))),
            })
            .collect();
        let _ = self.send(peer, Frame::Listen { forwards });
    }

    /// End every stream `gone` picks, and tell both its ends why — except
    /// `skip`, the end that is the reason and is no longer there to hear it.
    fn end_streams(&self, error: &str, gone: impl Fn(&Stream) -> bool, skip: Option<&Peer>) {
        let ended: Vec<(String, Stream)> = {
            let mut streams = self.streams.lock().unwrap();
            let ids: Vec<String> = streams.iter().filter(|(_, stream)| gone(stream)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| streams.remove(&id).map(|stream| (id, stream))).collect()
        };
        for (id, stream) in ended {
            for end in [stream.listener.clone(), Peer::Worker(stream.dialer.clone())] {
                if skip != Some(&end) {
                    let _ = self.send(&end, Frame::Close { stream: id.clone(), error: Some(error.to_owned()) });
                }
            }
        }
    }

    /// A machine's connection is new, or over: the streams that went over
    /// the old one are over, and what it said it listens for no longer holds.
    fn reset(&self, peer: &Peer) {
        self.end_streams("the other machine went away", |stream| &stream.listener == peer || &Peer::Worker(stream.dialer.clone()) == peer, Some(peer));
        let rows = self.rows.read().unwrap();
        self.listening.lock().unwrap().retain(|id, _| rows.get(id).is_none_or(|row| &listener(row) != peer));
    }

    // ---- workers come and go -----------------------------------------------------

    pub fn worker_attached(&self, worker_id: &str) {
        let peer = Peer::Worker(worker_id.to_owned());
        self.reset(&peer);
        self.tell(&peer);
        self.announce();
    }

    pub fn worker_detached(&self, worker_id: &str) {
        self.reset(&Peer::Worker(worker_id.to_owned()));
        self.announce();
    }

    /// A worker was removed: so are the forwards from it and to it.
    pub async fn worker_removed(&self, worker_id: &str) {
        let ids: Vec<String> = {
            let rows = self.rows.read().unwrap();
            rows.values().filter(|row| row.worker_id == worker_id || (row.to_kind == "worker" && row.to_id == worker_id)).map(|row| row.id.clone()).collect()
        };
        for id in ids {
            let _ = self.remove(&id, "owner").await;
        }
    }

    // ---- forwards ------------------------------------------------------------

    /// Make a forward: `port` of `worker_id`'s machine, as `localhost:local_port` on `to`.
    pub async fn create(&self, worker_id: &str, port: u16, to: Peer, local_port: Option<u16>, actor: &str) -> Result<ForwardView, String> {
        let hub = &app().hub;
        let source = hub.worker(worker_id).ok_or("unknown worker")?;
        if port == 0 {
            return Err("a port is a number from 1 to 65535".into());
        }
        let local_port = local_port.unwrap_or(port);
        if local_port < MIN_LOCAL_PORT {
            return Err(format!("the port to listen on must be {MIN_LOCAL_PORT} or higher: the ones below belong to the system"));
        }
        hub.worker_can(worker_id, FORWARD_SINCE, "forward ports")?;
        match &to {
            Peer::Worker(id) if id == worker_id => return Err(format!("{} already has that port: it is its own", source.name)),
            Peer::Worker(id) => {
                hub.worker(id).ok_or("unknown worker to forward to")?;
                hub.worker_can(id, FORWARD_SINCE, "forward ports")?;
            }
            Peer::Forwarder(id) => {
                let now = now_ms();
                if !self.forwarders.read().unwrap().get(id).is_some_and(|f| !f.lapsed(now)) {
                    return Err("unknown machine to forward to".into());
                }
            }
        }
        let row = ForwardRow {
            id: enc::new_id("fwd"),
            worker_id: worker_id.to_owned(),
            port,
            to_kind: to.kind().to_owned(),
            to_id: to.id().to_owned(),
            local_port,
            created_at: now_ms(),
        };
        {
            let mut rows = self.rows.write().unwrap();
            if rows.len() >= MAX_FORWARDS {
                return Err(format!("there are {MAX_FORWARDS} forwards already; remove one first"));
            }
            if rows.values().any(|other| listener(other) == to && other.local_port == local_port) {
                return Err(format!("localhost:{local_port} on {} is forwarded already; choose another port to listen on", self.name(&to)));
            }
            rows.insert(row.id.clone(), row.clone());
        }
        let (stored, detail) = (row.clone(), format!("{} port {port} of {} as localhost:{local_port} on {}", row.id, source.name, self.name(&to)));
        let (actor, id) = (actor.to_owned(), row.id.clone());
        let saved = hub
            .db
            .write(move |c| {
                store::forward_insert(c, &stored)?;
                store::audit(c, &actor, "forward.created", &detail)
            })
            .await;
        if let Err(e) = saved {
            self.rows.write().unwrap().remove(&id);
            return Err(e);
        }
        self.tell(&to);
        self.announce();
        Ok(self.view(row))
    }

    pub fn get(&self, id: &str) -> Option<ForwardRow> {
        self.rows.read().unwrap().get(id).cloned()
    }

    /// Remove a forward: its listener stops, and connections through it end.
    pub async fn remove(&self, id: &str, actor: &str) -> Result<(), String> {
        let row = self.rows.write().unwrap().remove(id).ok_or("unknown forward")?;
        self.listening.lock().unwrap().remove(id);
        self.end_streams("this port is no longer forwarded", |stream| stream.forward == id, None);
        self.tell(&listener(&row));
        let (id, actor) = (id.to_owned(), actor.to_owned());
        app()
            .hub
            .db
            .write(move |c| {
                store::forward_delete(c, &id)?;
                store::audit(c, &actor, "forward.removed", &id)
            })
            .await?;
        self.announce();
        Ok(())
    }

    // ---- forwarders ------------------------------------------------------------

    /// Forget the forwarders that were made and never used: their code ran
    /// out, so nothing can become them any more.
    async fn forget_lapsed(&self) {
        let now = now_ms();
        let lapsed: Vec<String> = self.forwarders.read().unwrap().values().filter(|f| f.lapsed(now)).map(|f| f.row.id.clone()).collect();
        for id in lapsed {
            let _ = self.remove_forwarder(&id, "expired").await;
        }
    }

    /// Make a forwarder, for a machine that will run the script. Returns it
    /// with the one-time code the script trades for its token.
    pub async fn add_forwarder(&self, name: &str) -> Result<(ForwarderView, String), String> {
        self.forget_lapsed().await;
        let name = plain(name.trim(), 80);
        if name.is_empty() {
            return Err("give the machine a name".into());
        }
        // 160 bits; the code is the only thing protecting enrollment.
        let code = enc::random_b32(32).to_ascii_lowercase();
        let row = ForwarderRow {
            id: enc::new_id("fwr"),
            name,
            token_hash: None,
            code_expires_at: Some(now_ms() + CODE_TTL_MS),
            created_at: now_ms(),
            last_seen_at: None,
        };
        {
            let mut forwarders = self.forwarders.write().unwrap();
            if forwarders.len() >= MAX_FORWARDERS {
                return Err(format!("there are {MAX_FORWARDERS} forwarding machines already; remove one first"));
            }
            if forwarders.values().any(|f| f.row.name.eq_ignore_ascii_case(&row.name))
                || app().hub.workers().iter().any(|w| w.name.eq_ignore_ascii_case(&row.name))
            {
                return Err(format!("there is a machine called \"{}\" already", row.name));
            }
            forwarders.insert(row.id.clone(), Forwarder { row: row.clone(), conn: None });
        }
        let (stored, hash) = (row.clone(), enc::sha256(code.as_bytes()));
        let saved = app()
            .hub
            .db
            .write(move |c| {
                store::forwarder_insert(c, &stored.id, &stored.name, &hash, stored.code_expires_at.unwrap_or_default())?;
                store::audit(c, "owner", "forwarder.created", &stored.name)
            })
            .await;
        if let Err(e) = saved {
            self.forwarders.write().unwrap().remove(&row.id);
            return Err(e);
        }
        self.announce();
        let view = self.forwarders().into_iter().find(|f| f.id == row.id).ok_or("the machine was removed again")?;
        Ok((view, code))
    }

    /// The script presents its one-time code: from now on it is that
    /// forwarder, and proves it with the token this answers with. Only the
    /// token's hash is kept.
    async fn enroll(&self, code: &str, from: &str) -> Result<(String, String), String> {
        let secret = enc::random_b32(40).to_ascii_lowercase();
        let (code_hash, token_hash) = (enc::sha256(code.trim().as_bytes()), enc::sha256(secret.as_bytes()));
        let from = from.to_owned();
        let id = app()
            .hub
            .db
            .write(move |c| {
                let id = store::forwarder_enroll(c, &code_hash, &token_hash)?;
                match &id {
                    Some(id) => store::audit(c, id, "forwarder.enrolled", &from)?,
                    None if REJECTIONS.allow() => store::audit(c, "anonymous", "forwarder.enrollment_rejected", &from)?,
                    None => {}
                }
                Ok(id)
            })
            .await?
            .ok_or("this code is invalid, expired or already used")?;
        match self.forwarders.write().unwrap().get_mut(&id) {
            Some(forwarder) => {
                forwarder.row.token_hash = Some(token_hash.to_vec());
                forwarder.row.code_expires_at = None;
            }
            None => return Err("this code is invalid, expired or already used".into()),
        }
        self.announce();
        Ok((id.clone(), format!("{id}.{secret}")))
    }

    /// Remove a forwarder: its token is worth nothing from now on, its link
    /// is cut, and the forwards to it are gone.
    pub async fn remove_forwarder(&self, id: &str, actor: &str) -> Result<(), String> {
        // Dropping the entry drops the link's sender, which ends the link.
        let gone = self.forwarders.write().unwrap().remove(id).ok_or("unknown machine")?;
        let peer = Peer::Forwarder(id.to_owned());
        self.reset(&peer);
        let ids: Vec<String> = {
            let mut rows = self.rows.write().unwrap();
            let ids: Vec<String> = rows.values().filter(|row| listener(row) == peer).map(|row| row.id.clone()).collect();
            ids.iter().for_each(|id| drop(rows.remove(id)));
            ids
        };
        self.listening.lock().unwrap().retain(|id, _| !ids.contains(id));
        let (id, actor, name) = (id.to_owned(), actor.to_owned(), gone.row.name);
        app()
            .hub
            .db
            .write(move |c| {
                store::forwarder_delete(c, &id)?;
                store::audit(c, &actor, "forwarder.removed", &name)
            })
            .await?;
        self.announce();
        Ok(())
    }

    /// Who a script is, by the token it presents: `Bearer <id>.<secret>`.
    fn authenticate(&self, authorization: &str) -> Option<String> {
        let (id, secret) = authorization.strip_prefix("Bearer ")?.trim().split_once('.')?;
        let forwarders = self.forwarders.read().unwrap();
        let expected = forwarders.get(id)?.row.token_hash.as_ref()?;
        enc::ct_eq(&enc::sha256(secret.as_bytes()), expected).then(|| id.to_owned())
    }

    /// The script's link is up. `None` when the forwarder was removed meanwhile.
    fn attach(&self, id: &str, tx: mpsc::UnboundedSender<Frame>) -> Option<u64> {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let now = now_ms();
        {
            let mut forwarders = self.forwarders.write().unwrap();
            let forwarder = forwarders.get_mut(id)?;
            // Replacing the sender ends the link there was.
            forwarder.conn = Some(Conn { tx, generation });
            forwarder.row.last_seen_at = Some(now);
        }
        let stored = id.to_owned();
        app().hub.db.write_behind(move |c| store::forwarder_seen(c, &stored, now), |_| {});
        let peer = Peer::Forwarder(id.to_owned());
        self.reset(&peer);
        self.tell(&peer);
        self.announce();
        Some(generation)
    }

    fn detach(&self, id: &str, generation: u64) {
        let now = now_ms();
        {
            let mut forwarders = self.forwarders.write().unwrap();
            let Some(forwarder) = forwarders.get_mut(id) else { return };
            // A newer link may have replaced this one already.
            if forwarder.conn.as_ref().is_none_or(|conn| conn.generation != generation) {
                return;
            }
            forwarder.conn = None;
            forwarder.row.last_seen_at = Some(now);
        }
        let stored = id.to_owned();
        app().hub.db.write_behind(move |c| store::forwarder_seen(c, &stored, now), |_| {});
        self.reset(&Peer::Forwarder(id.to_owned()));
        self.announce();
    }

    // ---- the connections themselves --------------------------------------------

    /// One frame from an end that proved who it is. What it may say depends
    /// on who it is: nothing here trusts what a frame claims.
    pub fn on_frame(&self, from: &Peer, frame: Frame) {
        match frame {
            Frame::Listening { id, error } => {
                // Only of a forward that is its own to listen for.
                if !self.rows.read().unwrap().get(&id).is_some_and(|row| &listener(row) == from) {
                    return;
                }
                let error = error.map(|e| plain(&e, 200));
                let changed = self.listening.lock().unwrap().insert(id, error.clone()) != Some(error);
                if changed {
                    self.announce();
                }
            }
            Frame::Open { stream, forward } => {
                if !stream_id_ok(&stream) {
                    return;
                }
                if let Err(error) = self.open(from, &stream, &forward) {
                    let _ = self.send(from, Frame::Close { stream, error: Some(error) });
                }
            }
            Frame::Data { .. } | Frame::Credit { .. } | Frame::Eof { .. } | Frame::Close { .. } => self.relay(from, frame),
            // Said by this server only.
            Frame::Listen { .. } | Frame::Dial { .. } => {}
        }
    }

    fn open(&self, from: &Peer, id: &str, forward: &str) -> Result<(), String> {
        // Where it leads is the row's to say, and only its own listener may ask.
        let row = self.get(forward).filter(|row| &listener(row) == from).ok_or("this port is not forwarded (any more)")?;
        app().hub.worker_can(&row.worker_id, FORWARD_SINCE, "forward ports")?;
        let mut streams = self.streams.lock().unwrap();
        if streams.contains_key(id) {
            return Err("that connection exists already".into());
        }
        if streams.values().filter(|stream| &stream.listener == from).count() >= MAX_STREAMS_PER_LISTENER {
            return Err("too many connections at once".into());
        }
        // Sent under the lock: nothing about this stream overtakes it.
        app().hub.forward_to_worker(&row.worker_id, Frame::Dial { stream: id.to_owned(), port: row.port })?;
        streams.insert(id.to_owned(), Stream { forward: row.id, listener: from.clone(), dialer: row.worker_id, to_dialer: WINDOW, to_listener: WINDOW });
        Ok(())
    }

    /// Pass a frame of a stream on to its other end — if `from` is an end
    /// of it, and keeps to its window.
    fn relay(&self, from: &Peer, frame: Frame) {
        let Some(id) = frame.stream().map(str::to_owned) else { return };
        let mut streams = self.streams.lock().unwrap();
        let Some(stream) = streams.get_mut(&id) else { return };
        let dialer = Peer::Worker(stream.dialer.clone());
        let from_listener = from == &stream.listener;
        if !from_listener && from != &dialer {
            // Somebody else's stream: not a word about it.
            return;
        }
        let other = if from_listener { dialer } else { stream.listener.clone() };
        match stream.admit(from_listener, &frame) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                let stream = streams.remove(&id).expect("looked up above");
                for end in [stream.listener, Peer::Worker(stream.dialer)] {
                    let _ = self.send(&end, Frame::Close { stream: id.clone(), error: Some(error.to_owned()) });
                }
                return;
            }
        }
        let frame = match frame {
            Frame::Close { stream, error } => {
                streams.remove(&id);
                Frame::Close { stream, error: error.map(|e| plain(&e, 200)) }
            }
            other => other,
        };
        // Under the lock, so frames of a stream stay in the order they came.
        let _ = self.send(&other, frame);
    }

    // ---- for Shepherd ----------------------------------------------------------

    /// A machine that can listen, by what the owner calls it.
    pub fn resolve_target(&self, reference: &str) -> Result<Peer, String> {
        let now = now_ms();
        let wanted = reference.trim();
        let forwarders = self.forwarders.read().unwrap();
        let found: Vec<&Forwarder> =
            forwarders.values().filter(|f| !f.lapsed(now) && (f.row.id == wanted || f.row.name.eq_ignore_ascii_case(wanted))).collect();
        if let [one] = found.as_slice() {
            return Ok(Peer::Forwarder(one.row.id.clone()));
        }
        app().hub.resolve_worker(wanted).map(|worker| Peer::Worker(worker.id))
    }

    /// The forwards, a line each, and the machines that only forward.
    pub fn describe(&self) -> String {
        let hub = &app().hub;
        let mut lines: Vec<String> = self
            .forwards()
            .iter()
            .map(|f| {
                let state = match (&f.error, f.state) {
                    (Some(error), _) => format!("not listening: {error}"),
                    (None, state) => state.to_owned(),
                };
                let source = hub.worker(&f.row.worker_id);
                let offline = if source.as_ref().is_some_and(|w| !w.online) { " (offline)" } else { "" };
                format!(
                    "- port {} on {}{offline} is localhost:{} on {} — {state}",
                    f.row.port,
                    source.map(|w| w.name).unwrap_or_default(),
                    f.row.local_port,
                    self.name(&listener(&f.row))
                )
            })
            .collect();
        if lines.is_empty() {
            lines.push("No port is forwarded.".into());
        }
        let scripts: Vec<String> = self.forwarders().iter().map(|f| format!("{} ({})", f.name, if f.online { "running" } else { "not running" })).collect();
        if !scripts.is_empty() {
            lines.push(format!("Machines with the forwarding script: {}. Workers can be forwarded to as well.", scripts.join(", ")));
        }
        lines.join("\n")
    }

    /// The forward of `port` on a worker, to `to` when that is said.
    pub fn find(&self, worker_id: &str, port: u16, to: Option<&Peer>) -> Result<ForwardRow, String> {
        let rows = self.rows.read().unwrap();
        let found: Vec<&ForwardRow> =
            rows.values().filter(|row| row.worker_id == worker_id && row.port == port && to.is_none_or(|to| &listener(row) == to)).collect();
        match found.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err("that port is not forwarded; list_forwards shows what is".into()),
            _ => Err("that port is forwarded to several machines; say which with `to`".into()),
        }
    }
}

/// What a worker says goes to the hub — except what it says about forwarded
/// connections, which is said to the other end of them, and what its
/// terminals print, which is for the page that opened them.
pub fn from_worker(worker_id: &str, message: ToServer) {
    match message {
        ToServer::Forward { frame } => app().forwards.on_frame(&Peer::Worker(worker_id.to_owned()), frame),
        ToServer::Terminal { frame } => app().terminals.on_frame(worker_id, frame),
        ToServer::Secrets { id, dir } => app().vault.on_request(worker_id, id, &dir),
        other => app().hub.on_worker_message(worker_id, other),
    }
}

// ---------------------------------------------------------------------------
// the owner's API
// ---------------------------------------------------------------------------

async fn list(_req: &mut Request) -> Api {
    Ok(app().forwards.snapshot())
}
crate::endpoint!(list_handler => list);

#[derive(Deserialize)]
struct Create {
    worker_id: String,
    port: u16,
    to_kind: String,
    to_id: String,
    #[serde(default)]
    local_port: Option<u16>,
}

async fn create(req: &mut Request) -> Api {
    let input: Create = body(req).await?;
    let to = Peer::new(&input.to_kind, &input.to_id).ok_or_else(|| ApiError::bad("a port is forwarded to a worker or to a forwarder"))?;
    let view = app().forwards.create(&input.worker_id, input.port, to, input.local_port, "owner").await?;
    crate::http::to_json(&view)
}
crate::endpoint!(create_handler => create);

async fn remove(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    if app().forwards.get(&id).is_none() {
        return Err(ApiError::not_found("unknown forward"));
    }
    app().forwards.remove(&id, "owner").await?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(remove_handler => remove);

#[derive(Deserialize)]
struct AddForwarder {
    name: String,
}

/// The command that starts the script the first time. The code is an
/// argument, not part of an address.
fn command(public_url: &str, code: &str) -> String {
    format!("python3 shepherd-forward.py {public_url} --code {code}")
}

async fn add_forwarder(req: &mut Request) -> Api {
    let input: AddForwarder = body(req).await?;
    let (forwarder, code) = app().forwards.add_forwarder(&input.name).await?;
    let url = &app().config.public_url;
    Ok(json!({
        "forwarder": forwarder,
        "download": format!("{url}/forward.py"),
        "fetch": format!("curl -fsS {url}/forward.py -o shepherd-forward.py"),
        "command": command(url, &code),
    }))
}
crate::endpoint!(add_forwarder_handler => add_forwarder);

async fn remove_forwarder(req: &mut Request) -> Api {
    let id = param(req, "id")?;
    app().forwards.remove_forwarder(&id, "owner").await.map_err(ApiError::not_found)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(remove_forwarder_handler => remove_forwarder);

// ---------------------------------------------------------------------------
// the script's side: public, and proving itself
// ---------------------------------------------------------------------------

/// A page has no business here: the script is a program, and a browser
/// always names the page that asks.
fn from_a_page(req: &Request, res: &mut Response) -> bool {
    let page = req.headers().contains_key("origin");
    if page {
        res.status_code(StatusCode::FORBIDDEN);
        res.render(Text::Plain("this is for the forwarding script, not for browsers\n"));
    }
    page
}

/// `GET /forward.py` — the script. Public: it holds no secret.
#[handler]
pub async fn script_handler(res: &mut Response) {
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    let _ = res.add_header(CONTENT_TYPE, "text/x-python; charset=utf-8", true);
    let _ = res.add_header(CONTENT_DISPOSITION, "attachment; filename=\"shepherd-forward.py\"", true);
    let _ = res.write_body(SCRIPT);
}

#[derive(Deserialize)]
struct Enroll {
    code: String,
}

async fn enroll(req: &mut Request) -> Api {
    let from = req.remote_addr().to_string();
    let input: Enroll = body(req).await?;
    if input.code.len() > 200 {
        return Err(ApiError::bad("this code is invalid, expired or already used"));
    }
    let (id, token) = app().forwards.enroll(&input.code, &from).await.map_err(ApiError::forbidden)?;
    Ok(json!({"id": id, "token": token}))
}

/// `POST /forward/enroll` — the script trades its one-time code for a token.
#[handler]
pub async fn enroll_handler(req: &mut Request, res: &mut Response) {
    if !from_a_page(req, res) {
        crate::http::finish(res, enroll(req).await);
    }
}

/// `GET /forward/ws` — the script's link. Who it is, is settled before
/// there is a socket: the request carries the token.
#[handler]
pub async fn socket_handler(req: &mut Request, res: &mut Response) {
    if from_a_page(req, res) {
        return;
    }
    let peer = req.remote_addr().to_string();
    let presented = req.header::<String>("authorization").unwrap_or_default();
    let Some(id) = app().forwards.authenticate(&presented) else {
        if REJECTIONS.allow() {
            shepherd_protocol::warn!("a forwarding script from {peer} was turned away");
            app().hub.db.write_behind(move |c| store::audit(c, "anonymous", "forwarder.auth_rejected", &peer), |_| {});
        }
        res.status_code(StatusCode::UNAUTHORIZED);
        res.render(Text::Plain("unknown forwarding script (was it removed?)\n"));
        return;
    };
    let upgrade = WebSocketUpgrade::new().max_message_size(SCRIPT_MAX_MESSAGE).max_frame_size(SCRIPT_MAX_MESSAGE);
    if let Err(e) = upgrade.upgrade(req, res, move |socket| script_socket(socket, id, peer)).await {
        res.render(e);
    }
}

async fn script_socket(socket: WebSocket, id: String, peer: String) {
    let forwards = &app().forwards;
    let (tx, mut outgoing) = mpsc::unbounded_channel::<Frame>();
    let Some(generation) = forwards.attach(&id, tx) else { return };
    shepherd_protocol::info!("forwarding script {id} connected from {peer}");
    let me = Peer::Forwarder(id.clone());
    let (mut sink, mut stream) = socket.split();
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut last_heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            frame = stream.next() => {
                let Some(Ok(frame)) = frame else { break };
                last_heard = tokio::time::Instant::now();
                if frame.is_close() {
                    break;
                }
                if !frame.is_text() {
                    continue;
                }
                match frame.as_str().ok().and_then(|text| serde_json::from_str::<Frame>(text).ok()) {
                    Some(frame) => forwards.on_frame(&me, frame),
                    None => shepherd_protocol::debug!("unreadable message from forwarding script {id}"),
                }
            }
            frame = outgoing.recv() => {
                // The sender is dropped when this script is replaced or removed.
                let Some(frame) = frame else { break };
                let Ok(text) = serde_json::to_string(&frame) else { continue };
                if sink.send(Message::text(text)).await.is_err() {
                    break;
                }
            }
            _ = ping.tick() => {
                if last_heard.elapsed() > SILENCE_LIMIT || sink.send(Message::ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = sink.close().await;
    forwards.detach(&id, generation);
    shepherd_protocol::info!("forwarding script {id} disconnected");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_secret_is_ever_part_of_an_address() {
        let run = command("https://shepherd.example.com", "abc123");
        assert_eq!(run, "python3 shepherd-forward.py https://shepherd.example.com --code abc123");
        assert!(!SCRIPT.contains("abc123"));
    }

    #[test]
    fn a_peer_is_a_worker_or_a_forwarder() {
        assert_eq!(Peer::new("worker", "wrk_1"), Some(Peer::Worker("wrk_1".into())));
        assert_eq!(Peer::new("forwarder", "fwr_1"), Some(Peer::Forwarder("fwr_1".into())));
        assert_eq!(Peer::new("session", "ses_1"), None);
        let row = ForwardRow {
            id: "fwd_1".into(),
            worker_id: "wrk_1".into(),
            port: 3000,
            to_kind: "forwarder".into(),
            to_id: "fwr_1".into(),
            local_port: 3000,
            created_at: 0,
        };
        assert_eq!(listener(&row), Peer::Forwarder("fwr_1".into()));
    }

    #[test]
    fn the_window_is_counted_in_bytes_not_in_base64() {
        for len in 0..50usize {
            let bytes = vec![0xa5u8; len];
            assert_eq!(raw_len(&enc::b64(&bytes)), len as u64, "unpadded, {len}");
            assert_eq!(raw_len(&enc::b64_std(&bytes)), len as u64, "padded, {len}");
        }
    }

    #[test]
    fn a_stream_is_held_to_its_window_whatever_its_ends_do() {
        let mut stream =
            Stream { forward: "fwd_1".into(), listener: Peer::Forwarder("fwr_1".into()), dialer: "wrk_1".into(), to_dialer: WINDOW, to_listener: WINDOW };
        let data = |bytes: usize| Frame::Data { stream: "s".into(), data: enc::b64(&vec![0u8; bytes]) };
        let credit = |bytes: u64| Frame::Credit { stream: "s".into(), bytes };
        // A window's worth goes through; the next byte does not.
        for _ in 0..WINDOW as usize / MAX_CHUNK {
            assert_eq!(stream.admit(true, &data(MAX_CHUNK)), Ok(true));
        }
        assert_eq!(stream.to_dialer, 0);
        assert!(stream.admit(true, &data(1)).is_err());
        // The other direction is counted apart.
        assert_eq!(stream.admit(false, &data(100)), Ok(true));
        // What the dialer confirms, the listener may send again; never more
        // than a window, whatever is claimed.
        assert_eq!(stream.admit(false, &credit(1000)), Ok(true));
        assert_eq!(stream.admit(true, &data(1000)), Ok(true));
        assert!(stream.admit(true, &data(1)).is_err());
        assert_eq!(stream.admit(false, &credit(u64::MAX)), Ok(true));
        assert_eq!(stream.to_dialer, WINDOW);
        // Confirmations of nothing go nowhere.
        assert_eq!(stream.admit(false, &credit(5)), Ok(false));
        assert_eq!(stream.admit(false, &credit(0)), Ok(false));
        // No part is larger than a part may be.
        assert!(stream.admit(true, &data(MAX_CHUNK + 1)).is_err());
        // The end of a direction, and of the stream, always pass.
        assert_eq!(stream.admit(true, &Frame::Eof { stream: "s".into() }), Ok(true));
        assert_eq!(stream.admit(false, &Frame::Close { stream: "s".into(), error: None }), Ok(true));
    }

    #[test]
    fn what_a_listener_says_is_made_plain() {
        assert_eq!(plain("port 3000\n\u{1b}[31m is in use", 18), "port 3000[31m is i");
    }
}
