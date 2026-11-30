//! The worker link: a WebSocket a worker opens to the server and keeps open.
//! (Browsers get their live updates as an event stream, see [`crate::live`].)

use crate::app::app;
use crate::store::{self, WorkerRow};
use futures_util::{SinkExt, StreamExt};
use salvo::prelude::*;
use salvo::websocket::{Message, WebSocket, WebSocketUpgrade};
use shepherd_protocol::{PROTOCOL_VERSION, ToServer, ToWorker, enc, now_ms, sign};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// A worker must complete the handshake within this time, whatever it sends.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const PING_EVERY: Duration = Duration::from_secs(25);
/// The largest message a worker may send: a batch of events, a megabyte of
/// a file, a part of a diff. Workers keep their own messages well under it.
const WORKER_MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// The first message only describes the machine; anything bigger is not a worker.
const MAX_HANDSHAKE_MESSAGE: usize = 256 * 1024;
/// Sockets that may be in the handshake at once. The endpoint is open to
/// anyone who can reach the server, so what a stranger can hold is bounded.
const MAX_HANDSHAKES: usize = 32;
/// Rejected handshakes written to the security log per minute; a flood of
/// them must not become a flood of log entries.
const LOGGED_REJECTIONS_PER_MINUTE: u32 = 20;

static HANDSHAKES: AtomicUsize = AtomicUsize::new(0);
static REJECTIONS: Mutex<(i64, u32)> = Mutex::new((0, 0));

/// Releases a place among the handshakes when it is over, however it ends.
struct HandshakeSlot;

impl HandshakeSlot {
    fn take() -> Option<HandshakeSlot> {
        // Take a place, and give it back at once when there was none.
        if HANDSHAKES.fetch_add(1, Ordering::SeqCst) < MAX_HANDSHAKES {
            Some(HandshakeSlot)
        } else {
            HANDSHAKES.fetch_sub(1, Ordering::SeqCst);
            None
        }
    }
}

impl Drop for HandshakeSlot {
    fn drop(&mut self) {
        HANDSHAKES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether one more rejection may be written to the security log.
fn log_rejection() -> bool {
    let mut window = REJECTIONS.lock().unwrap();
    let minute = now_ms() / 60_000;
    if window.0 != minute {
        *window = (minute, 0);
    }
    window.1 += 1;
    window.1 <= LOGGED_REJECTIONS_PER_MINUTE
}

// ---------------------------------------------------------------------------
// workers
// ---------------------------------------------------------------------------

/// `GET /api/worker/ws` — the worker link. Unauthenticated at the HTTP level;
/// the socket only becomes useful after the signed handshake below.
#[handler]
pub async fn worker_handler(req: &mut Request, res: &mut Response) {
    // Workers are programs, not pages. A browser always names the page that
    // opens a socket, so this keeps any web page — also one open on this
    // very machine — from talking to the worker link.
    if req.headers().contains_key("origin") {
        res.status_code(salvo::http::StatusCode::FORBIDDEN);
        res.render(Text::Plain("the worker link is not for browsers\n"));
        return;
    }
    let peer = req.remote_addr().to_string();
    let upgrade = WebSocketUpgrade::new().max_message_size(WORKER_MAX_MESSAGE).max_frame_size(WORKER_MAX_MESSAGE);
    if let Err(e) = upgrade.upgrade(req, res, move |socket| worker_socket(socket, peer)).await {
        res.render(e);
    }
}

async fn send(socket: &mut WebSocket, message: &ToWorker) -> bool {
    match serde_json::to_string(message) {
        Ok(text) => socket.send(Message::text(text)).await.is_ok(),
        Err(_) => false,
    }
}

async fn reject(socket: &mut WebSocket, reason: &str) {
    let _ = send(socket, &ToWorker::Rejected { reason: reason.to_owned() }).await;
}

/// Read the worker's first protocol message.
async fn first_message(socket: &mut WebSocket) -> Option<ToServer> {
    loop {
        let frame = socket.recv().await?.ok()?;
        if frame.is_text() {
            let text = frame.as_str().ok()?;
            return (text.len() <= MAX_HANDSHAKE_MESSAGE).then(|| serde_json::from_str(text).ok()).flatten();
        }
        if frame.is_close() {
            return None;
        }
    }
}

/// What a presented enrollment secret turned out to be.
enum Accepted {
    /// A one-time code, with the name it was created for.
    Code(String),
    /// A join key, by id.
    Key(String),
}

/// Who turned out to be on the other end.
enum Peer {
    /// A worker, new or known, with the challenge it wants signed.
    Worker {
        row: Box<WorkerRow>,
        nonce: Vec<u8>,
        /// Folders a machine that just joined wants as projects.
        projects: Vec<String>,
    },
    /// A worker the owner removed while it was away. It proved who it is,
    /// so it is told to uninstall itself.
    Removed { worker_id: String, nonce: Vec<u8> },
}

/// Authenticate (or enroll) the worker.
async fn handshake(socket: &mut WebSocket, peer: &str) -> Option<Peer> {
    let hub = &app().hub;
    let server_nonce = enc::random::<32>();
    let challenge = ToWorker::Challenge { nonce: enc::b64(&server_nonce), protocol: PROTOCOL_VERSION, version: env!("CARGO_PKG_VERSION").into() };
    if !send(socket, &challenge).await {
        return None;
    }
    match first_message(socket).await? {
        ToServer::Enroll { code, name, public_key, nonce, info, projects } => {
            let (Some(key), Some(nonce)) = (enc::unb64(&public_key).filter(|k| k.len() == 32), enc::unb64(&nonce)) else {
                reject(socket, "malformed enrollment").await;
                return None;
            };
            let wanted: String = name.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&info.hostname).chars().take(80).collect();
            let new_id = enc::new_id("wrk");
            let (hash, id, detail) = (enc::sha256(code.trim().as_bytes()), new_id.clone(), format!("{wanted} ({}) from {peer}", info.hostname));
            // A one-time code names the worker itself; a join key lets the
            // machine choose its name.
            let accepted = hub
                .db
                .write(move |c| {
                    let accepted = match store::enrollment_consume(c, &hash, &id)? {
                        Some(code_name) => Some(Accepted::Code(code_name)),
                        None => store::join_key_use(c, &hash)?.map(Accepted::Key),
                    };
                    if accepted.is_some() {
                        store::audit(c, &id, "worker.enrolled", &detail)?;
                    } else if log_rejection() {
                        store::audit(c, "anonymous", "worker.enrollment_rejected", &detail)?;
                    }
                    Ok(accepted)
                })
                .await
                .ok()
                .flatten();
            let (worker_id, name, join_key_id) = match accepted {
                Some(Accepted::Code(code_name)) => (new_id, if code_name.is_empty() { wanted } else { code_name }, None),
                Some(Accepted::Key(key_id)) => match hub.rejoin_candidate(&wanted, &key_id) {
                    // The same machine coming back (a rebuilt container).
                    Some(existing) => (existing, wanted, Some(key_id)),
                    None => (new_id, hub.free_worker_name(&wanted), Some(key_id)),
                },
                None => {
                    reject(socket, "this code is invalid, expired or already used").await;
                    return None;
                }
            };
            let row = WorkerRow { id: worker_id, name, kind: "remote".into(), public_key: key, info, created_at: now_ms(), last_seen_at: None, join_key_id };
            Some(Peer::Worker { row: Box::new(row), nonce, projects })
        }
        ToServer::Auth { worker_id, nonce, signature, info } => {
            let mut stored_key = hub.worker_key(&worker_id).filter(|k| !k.is_empty());
            // Not a worker any more? Then perhaps one that was removed.
            let removed = stored_key.is_none();
            if removed {
                stored_key = hub.removed_worker_key(&worker_id).await;
            }
            let verified = match (stored_key.as_ref(), enc::unb64(&signature)) {
                (Some(key), Some(signature)) => sign::verify_worker(key, &server_nonce, &worker_id, &signature),
                _ => false,
            };
            let Some(nonce) = enc::unb64(&nonce).filter(|_| verified) else {
                if log_rejection() {
                    let id: String = worker_id.chars().filter(|c| !c.is_control()).take(40).collect();
                    shepherd_protocol::warn!("worker authentication failed for {id:?} from {peer}");
                    let detail = format!("{id} from {peer}");
                    hub.db.write_behind(move |c| store::audit(c, "anonymous", "worker.auth_rejected", &detail), |_| {});
                }
                // Same answer whether the id is unknown or the signature is wrong.
                reject(socket, "authentication failed (was this worker removed?)").await;
                return None;
            };
            if removed {
                return Some(Peer::Removed { worker_id, nonce });
            }
            let row = WorkerRow {
                id: worker_id,
                name: info.hostname.clone(),
                kind: "remote".into(),
                public_key: stored_key?,
                info,
                created_at: now_ms(),
                last_seen_at: None,
                join_key_id: None,
            };
            Some(Peer::Worker { row: Box::new(row), nonce, projects: Vec::new() })
        }
        _ => {
            reject(socket, "expected enroll or auth").await;
            None
        }
    }
}

async fn worker_socket(mut socket: WebSocket, peer: String) {
    let hub = &app().hub;
    // One deadline for the whole handshake, and a bounded number of them.
    let authenticated = {
        let Some(_slot) = HandshakeSlot::take() else {
            reject(&mut socket, "the server is busy; try again in a moment").await;
            return;
        };
        tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut socket, &peer)).await.ok().flatten()
    };
    let ready = |worker_id: &str, nonce: &[u8], resume| ToWorker::Ready {
        worker_id: worker_id.to_owned(),
        server_key: enc::b64(&hub.identity.public_key()),
        signature: enc::b64(&hub.identity.sign_as_server(nonce, worker_id)),
        resume,
    };
    let (row, worker_nonce, projects) = match authenticated {
        Some(Peer::Worker { row, nonce, projects }) => (*row, nonce, projects),
        Some(Peer::Removed { worker_id, nonce }) => {
            // It was removed while it was away: the order to uninstall has
            // waited for it. Signed like any other answer, so the worker
            // knows it comes from its server.
            if send(&mut socket, &ready(&worker_id, &nonce, Default::default())).await && send(&mut socket, &ToWorker::Uninstall).await {
                shepherd_protocol::info!("worker {worker_id}, removed earlier, was told to uninstall itself");
                let detail = format!("{worker_id} from {peer}");
                hub.db.write_behind(move |c| store::audit(c, "owner", "worker.uninstalled", &detail), |_| {});
            }
            let _ = socket.close().await;
            return;
        }
        None => return,
    };
    let worker_id = row.id.clone();

    let (tx, mut outgoing) = mpsc::unbounded_channel::<ToWorker>();
    let (generation, resume) = hub.attach_worker(row, tx);
    if !send(&mut socket, &ready(&worker_id, &worker_nonce, resume)).await {
        hub.detach_worker(&worker_id, generation);
        return;
    }
    shepherd_protocol::info!("worker {worker_id} connected from {peer}");
    hub.join_projects(&worker_id, projects);

    let (mut sink, mut stream) = socket.split();
    let mut ping = tokio::time::interval(PING_EVERY);
    loop {
        tokio::select! {
            frame = stream.next() => {
                let Some(Ok(frame)) = frame else { break };
                if frame.is_close() {
                    break;
                }
                if !frame.is_text() {
                    continue;
                }
                match frame.as_str().ok().and_then(|text| serde_json::from_str::<ToServer>(text).ok()) {
                    Some(ToServer::Leave) => {
                        // Uninstalled on its machine: nothing left to tell it.
                        if hub.remove_worker(&worker_id, false).await.is_ok() {
                            shepherd_protocol::info!("worker {worker_id} was uninstalled on its machine");
                            let detail = worker_id.clone();
                            hub.db.write_behind(move |c| store::audit(c, &detail, "worker.left", ""), |_| {});
                        }
                        break;
                    }
                    Some(message) => hub.on_worker_message(&worker_id, message),
                    None => shepherd_protocol::debug!("unreadable message from worker {worker_id}"),
                }
            }
            message = outgoing.recv() => {
                // The sender is dropped when this worker is replaced or revoked.
                let Some(message) = message else { break };
                let Ok(text) = serde_json::to_string(&message) else { continue };
                if sink.send(Message::text(text)).await.is_err() {
                    break;
                }
            }
            _ = ping.tick() => {
                if sink.send(Message::ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    hub.detach_worker(&worker_id, generation);
    shepherd_protocol::info!("worker {worker_id} disconnected");
}
