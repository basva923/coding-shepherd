//! The WebSocket link between a standalone worker and the orchestrator.
//!
//! Handshake (both directions are authenticated before any command flows):
//! 1. server → `challenge {nonce}`
//! 2. worker → `auth {worker_id, signature(server nonce), nonce}` (or `enroll`)
//! 3. server → `ready {signature(worker nonce), resume}`
//!
//! The worker verifies the server's signature against the key it pinned at
//! enrollment, so it never starts talking to a server that merely answers
//! at the right address. The handshake does not protect what follows,
//! though: confidentiality and integrity of the conversation come from TLS.
//! That is why `shepherd-worker join` only accepts a plain `http://` server
//! on the same machine, unless told otherwise with `--insecure`.

use crate::Worker;
use crate::config::Config;
use futures_util::{SinkExt, StreamExt};
use shepherd_protocol::sign::{self, Identity};
use shepherd_protocol::{PROTOCOL_VERSION, ToServer, ToWorker, WorkerInfo, enc};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const PING_EVERY: Duration = Duration::from_secs(20);
/// No traffic at all for this long means the connection is dead.
const SILENCE_LIMIT: Duration = Duration::from_secs(70);

/// `https://host/base` → `wss://host/base/api/worker/ws`.
pub fn socket_url(base: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    let rest = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return Err(format!("{base:?} is not an http(s) URL"));
    };
    Ok(format!("{rest}/api/worker/ws"))
}

fn install_crypto() {
    // Idempotent; an error only means a provider is already installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

async fn connect(base: &str) -> Result<Socket, String> {
    install_crypto();
    let url = socket_url(base)?;
    let target = crate::update::parse_url(base.trim())?;
    let work = async {
        // Our own TCP connection (direct or through the proxy); TLS and the
        // WebSocket handshake then run over it.
        let stream = crate::net::connect(target.tls, &target.host, target.port).await?;
        let connector = tokio_tungstenite::Connector::Rustls(crate::tls::client_config());
        tokio_tungstenite::client_async_tls_with_config(url.as_str(), stream, None, Some(connector))
            .await
            .map(|(socket, _)| socket)
            .map_err(|e| format!("cannot connect to {url}: {e}"))
    };
    tokio::time::timeout(Duration::from_secs(30), work).await.map_err(|_| format!("connecting to {url} timed out"))?
}

async fn send(socket: &mut Socket, message: &ToServer) -> Result<(), String> {
    let text = serde_json::to_string(message).map_err(|e| e.to_string())?;
    socket.send(Message::text(text)).await.map_err(|e| e.to_string())
}

/// Next protocol message, skipping control frames.
async fn receive(socket: &mut Socket) -> Result<ToWorker, String> {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), socket.next())
            .await
            .map_err(|_| "the server did not answer in time".to_owned())?
            .ok_or_else(|| "the server closed the connection".to_owned())?
            .map_err(|e| e.to_string())?;
        match frame {
            Message::Text(text) => return serde_json::from_str(&text).map_err(|e| format!("unreadable message from server: {e}")),
            Message::Close(_) => return Err("the server closed the connection".into()),
            _ => continue,
        }
    }
}

/// The server's opening message: its nonce to sign and its version.
async fn expect_challenge(socket: &mut Socket, on_version: &mut dyn FnMut(&str)) -> Result<Vec<u8>, String> {
    match receive(socket).await? {
        ToWorker::Challenge { nonce, protocol, version } => {
            // Before anything else: a newer server is the cue to update,
            // which is also the way out of a protocol mismatch.
            on_version(&version);
            if protocol != PROTOCOL_VERSION {
                return Err(format!("protocol mismatch: the server speaks v{protocol}, this worker v{PROTOCOL_VERSION}; the worker must be updated"));
            }
            enc::unb64(&nonce).ok_or_else(|| "malformed challenge".to_owned())
        }
        other => Err(format!("expected a challenge, got {other:?}")),
    }
}

/// Trade a one-time enrollment code or a join key for a worker id. Returns
/// the id and the server's identity key to pin.
/// `projects` are folders the machine wants as projects from the start.
pub async fn enroll(
    base: &str,
    code: &str,
    name: Option<String>,
    identity: &Identity,
    info: WorkerInfo,
    projects: Vec<String>,
) -> Result<(String, String), String> {
    let mut socket = connect(base).await?;
    expect_challenge(&mut socket, &mut |_| {}).await?;
    let nonce = enc::random::<32>();
    let enroll = ToServer::Enroll { code: code.to_owned(), name, public_key: enc::b64(&identity.public_key()), nonce: enc::b64(&nonce), info, projects };
    send(&mut socket, &enroll).await?;
    match receive(&mut socket).await? {
        ToWorker::Ready { worker_id, server_key, signature, .. } => {
            let key = enc::unb64(&server_key).ok_or("malformed server key")?;
            let signature = enc::unb64(&signature).ok_or("malformed signature")?;
            if !sign::verify_server(&key, &nonce, &worker_id, &signature) {
                return Err("the server could not prove its identity".into());
            }
            let _ = socket.close(None).await;
            Ok((worker_id, server_key))
        }
        ToWorker::Rejected { reason } => Err(format!("enrollment rejected: {reason}")),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

/// Connect as the worker `config` describes and prove both ends to each
/// other. Returns the socket and what the server holds of each session.
async fn authenticate(
    config: &Config,
    identity: &Identity,
    info: WorkerInfo,
    on_version: &mut dyn FnMut(&str),
) -> Result<(Socket, std::collections::HashMap<String, u64>), String> {
    let mut socket = connect(&config.url).await?;
    let server_nonce = expect_challenge(&mut socket, on_version).await?;
    let nonce = enc::random::<32>();
    let auth = ToServer::Auth {
        worker_id: config.worker_id.clone(),
        nonce: enc::b64(&nonce),
        signature: enc::b64(&identity.sign_as_worker(&server_nonce, &config.worker_id)),
        info,
    };
    send(&mut socket, &auth).await?;
    match receive(&mut socket).await? {
        ToWorker::Ready { signature, resume, .. } => {
            let pinned = enc::unb64(&config.server_key).ok_or("the pinned server key is malformed; enroll again")?;
            let signature = enc::unb64(&signature).ok_or("malformed signature")?;
            if !sign::verify_server(&pinned, &nonce, &config.worker_id, &signature) {
                return Err("the server could not prove its identity (wrong server, or it was reset — enroll again)".into());
            }
            Ok((socket, resume))
        }
        ToWorker::Rejected { reason } => Err(format!("rejected: {reason}")),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

/// Tell the server this worker is being uninstalled on its machine, so it
/// is removed there as well.
pub async fn leave(config: &Config, identity: &Identity) -> Result<(), String> {
    let work = async {
        let (mut socket, _) = authenticate(config, identity, WorkerInfo::default(), &mut |_| {}).await?;
        send(&mut socket, &ToServer::Leave).await?;
        // The server closes the connection once the worker is removed.
        while let Some(Ok(frame)) = socket.next().await {
            if matches!(frame, Message::Close(_)) {
                break;
            }
        }
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(15), work).await.map_err(|_| "the server did not answer in time".to_owned())?
}

/// How a connection ended.
enum Ended {
    /// It dropped: connect again.
    Lost(String),
    /// The owner removed this worker on the server.
    Uninstall,
}

/// One authenticated connection; returns when it ends.
async fn session(
    config: &Config,
    identity: &Identity,
    worker: &Arc<Worker>,
    out: &mut mpsc::UnboundedReceiver<ToServer>,
    on_version: &mut dyn FnMut(&str),
) -> Ended {
    let (socket, resume) = match authenticate(config, identity, worker.info().await, on_version).await {
        Ok(connected) => connected,
        Err(e) => return Ended::Lost(e),
    };

    // Anything queued for a previous connection is stale: stored events are
    // replayed from the spools by `connected`.
    while out.try_recv().is_ok() {}
    shepherd_protocol::info!("connected to {} as {}", config.url, config.worker_id);
    worker.connected(resume);

    let (mut sink, mut stream) = socket.split();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_heard = tokio::time::Instant::now();
    let lost = |reason: &str| Ended::Lost(reason.to_owned());
    let result = loop {
        tokio::select! {
            frame = stream.next() => {
                last_heard = tokio::time::Instant::now();
                match frame {
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<ToWorker>(&text) {
                        // Said by the server this worker pinned, after it
                        // proved itself: nothing else gets this far.
                        Ok(ToWorker::Uninstall) => break Ended::Uninstall,
                        Ok(message) => worker.handle(message).await,
                        Err(e) => shepherd_protocol::warn!("ignoring unreadable message: {e}"),
                    },
                    Some(Ok(Message::Close(_))) | None => break lost("the server closed the connection"),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break Ended::Lost(e.to_string()),
                }
            }
            Some(message) = out.recv() => {
                let text = match serde_json::to_string(&message) {
                    Ok(text) => text,
                    Err(e) => { shepherd_protocol::warn!("unserializable message: {e}"); continue }
                };
                if let Err(e) = sink.send(Message::text(text)).await {
                    break Ended::Lost(e.to_string());
                }
            }
            _ = ping.tick() => {
                if last_heard.elapsed() > SILENCE_LIMIT {
                    break lost("connection went silent");
                }
                if let Err(e) = sink.send(Message::Ping(Default::default())).await {
                    break Ended::Lost(e.to_string());
                }
            }
        }
    };
    worker.disconnected();
    result
}

/// Keep the worker connected, reconnecting with capped backoff. Returns only
/// when the server tells this worker to uninstall itself.
pub async fn run(config: Config, identity: Identity, worker: Arc<Worker>, mut out: mpsc::UnboundedReceiver<ToServer>) {
    let mut delay = Duration::from_secs(1);
    let updating = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Every time the server is reached: see whether it hands out a newer
    // worker build, fetch it in the background and restart into it once no
    // session is mid-turn.
    let mut on_version = |server: &str| {
        use std::sync::atomic::Ordering;
        if !config.auto_update || updating.swap(true, Ordering::SeqCst) {
            return;
        }
        shepherd_protocol::debug!("the server runs {server}, this worker {}", env!("CARGO_PKG_VERSION"));
        let (config, worker, updating) = (config.clone(), worker.clone(), updating.clone());
        tokio::spawn(async move {
            crate::update::run(config, move || worker.busy()).await;
            updating.store(false, Ordering::SeqCst);
        });
    };
    loop {
        let started = tokio::time::Instant::now();
        match session(&config, &identity, &worker, &mut out, &mut on_version).await {
            Ended::Lost(reason) => shepherd_protocol::warn!("link: {reason}"),
            Ended::Uninstall => return,
        }
        // A connection that lasted a while resets the backoff.
        if started.elapsed() > Duration::from_secs(30) {
            delay = Duration::from_secs(1);
        }
        // Jitter keeps a fleet of workers from reconnecting in lockstep.
        let jitter = Duration::from_millis(u64::from(enc::random::<2>()[0]) * 4);
        tokio::time::sleep(delay + jitter).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_urls() {
        assert_eq!(socket_url("https://shepherd.example.com/").unwrap(), "wss://shepherd.example.com/api/worker/ws");
        assert_eq!(socket_url("http://localhost:7700").unwrap(), "ws://localhost:7700/api/worker/ws");
        assert_eq!(socket_url("https://h/base").unwrap(), "wss://h/base/api/worker/ws");
        assert!(socket_url("localhost:7700").is_err());
    }
}
