//! JSON-RPC 2.0 client for the Copilot SDK wire protocol: `Content-Length`
//! framed messages over the stdio of `copilot --server --stdio`.
//!
//! This is deliberately a thin, version-tolerant transport. It knows nothing
//! about Copilot's message shapes; [`crate::copilot`] builds on it.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// Largest frame we accept from the peer (a guard against a corrupt header).
const MAX_FRAME: usize = 256 * 1024 * 1024;

/// Something the peer sent that is not a response to one of our calls.
#[derive(Debug)]
pub enum Incoming {
    /// A notification (`method` without `id`).
    Notification { method: String, params: Value },
    /// A request the peer expects an answer to; answer with [`RpcClient::respond`].
    Request { id: Value, method: String, params: Value },
}

#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

impl RpcError {
    fn transport(message: impl Into<String>) -> Self {
        RpcError { code: -1, message: message.into() }
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

pub struct RpcClient {
    writer: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    /// Kept so the child is killed when the client is dropped.
    _child: Mutex<Option<Child>>,
}

impl RpcClient {
    /// Spawn `program args…` and speak JSON-RPC over its stdio. Everything
    /// that is not a response is delivered on the returned receiver, which
    /// closes when the process exits.
    pub fn spawn(program: &str, args: &[&str], envs: &[(String, String)]) -> std::io::Result<(Arc<RpcClient>, mpsc::UnboundedReceiver<Incoming>)> {
        let mut child = Command::new(program)
            .args(args)
            .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env_remove(crate::JOIN_KEY_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Vec<u8>>();

        // Writer: a single task owns stdin so frames never interleave.
        tokio::spawn(async move {
            while let Some(frame) = writer_rx.recv().await {
                if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        // The agent logs to stderr; surface it at debug level only.
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                shepherd_protocol::debug!("copilot: {line}");
            }
        });

        // Reader: demultiplex responses, notifications and peer requests.
        let (reader_pending, reader_alive) = (pending.clone(), alive.clone());
        tokio::spawn(async move {
            let mut reader = BufReader::with_capacity(64 * 1024, stdout);
            loop {
                let message = match read_frame(&mut reader).await {
                    Ok(Some(message)) => message,
                    Ok(None) => break,
                    Err(e) => {
                        shepherd_protocol::warn!("copilot rpc: unreadable frame: {e}");
                        break;
                    }
                };
                let id = message.get("id").cloned().filter(|v| !v.is_null());
                let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
                match (id, method) {
                    (Some(id), None) => {
                        let Some(waiter) = id.as_u64().and_then(|id| reader_pending.lock().unwrap().remove(&id)) else {
                            continue;
                        };
                        let result = match message.get("error") {
                            Some(err) if !err.is_null() => Err(RpcError {
                                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                                message: err.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned(),
                            }),
                            _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = waiter.send(result);
                    }
                    (id, Some(method)) => {
                        let params = message.get("params").cloned().unwrap_or(Value::Null);
                        let item = match id {
                            Some(id) => Incoming::Request { id, method, params },
                            None => Incoming::Notification { method, params },
                        };
                        if incoming_tx.send(item).is_err() {
                            break;
                        }
                    }
                    (None, None) => {}
                }
            }
            reader_alive.store(false, Ordering::SeqCst);
            // Fail everything still waiting; dropping the senders does that.
            reader_pending.lock().unwrap().clear();
        });

        let client = Arc::new(RpcClient { writer: writer_tx, pending, next_id: AtomicU64::new(1), alive, _child: Mutex::new(Some(child)) });
        Ok((client, incoming_rx))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// End the process: it no longer answers. Everyone waiting for it is
    /// told it is gone, as when it ends by itself.
    pub fn kill(&self) {
        if let Some(mut child) = self._child.lock().unwrap().take() {
            let _ = child.start_kill();
        }
    }

    fn write(&self, message: &Value) -> Result<(), RpcError> {
        let body = serde_json::to_vec(message).map_err(|e| RpcError::transport(e.to_string()))?;
        let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        frame.extend_from_slice(&body);
        self.writer.send(frame).map_err(|_| RpcError::transport("agent process is not running"))
    }

    /// Call a method and wait for its result (default timeout 60 s).
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.call_timeout(method, params, Duration::from_secs(60)).await
    }

    pub async fn call_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        if !self.is_alive() {
            return Err(RpcError::transport("agent process is not running"));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcError::transport("agent process exited")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(RpcError::transport(format!("{method} timed out after {}s", timeout.as_secs())))
            }
        }
    }

    /// Answer a request the peer made.
    pub fn respond(&self, id: Value, result: Result<Value, RpcError>) {
        let message = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": e.code, "message": e.message}}),
        };
        let _ = self.write(&message);
    }
}

/// Read one `Content-Length` framed JSON message. `Ok(None)` on clean EOF.
async fn read_frame<R>(reader: &mut BufReader<R>) -> std::io::Result<Option<Value>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            if length.is_some() {
                break;
            }
            continue; // stray blank line between frames
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok();
        }
    }
    let length = length.unwrap_or(0);
    if length > MAX_FRAME {
        return Err(std::io::Error::other(format!("frame of {length} bytes exceeds limit")));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map(Some).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_are_parsed() {
        let data = b"Content-Length: 13\r\n\r\n{\"a\":\"h\xc3\xa9\"}  \r\ncontent-length: 2\r\nX-Other: 1\r\n\r\n{}";
        // 13 bytes: {"a":"hé"} is 11 bytes plus two spaces of padding.
        let mut reader = BufReader::new(&data[..]);
        assert_eq!(read_frame(&mut reader).await.unwrap().unwrap(), json!({"a": "hé"}));
        assert_eq!(read_frame(&mut reader).await.unwrap().unwrap(), json!({}));
        assert!(read_frame(&mut reader).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn round_trip_with_a_fake_agent() {
        // `cat` echoes our request back; the reader then sees a message with
        // both `id` and `method`, i.e. a peer request.
        let (client, mut incoming) = RpcClient::spawn("cat", &[], &[]).unwrap();
        let call = tokio::spawn({
            let client = client.clone();
            async move { client.call_timeout("ping", json!({"x": 1}), Duration::from_millis(300)).await }
        });
        match incoming.recv().await.unwrap() {
            Incoming::Request { method, params, .. } => {
                assert_eq!(method, "ping");
                assert_eq!(params, json!({"x": 1}));
            }
            other => panic!("unexpected {other:?}"),
        }
        // Nobody answers, so the call times out cleanly.
        assert!(call.await.unwrap().is_err());
    }
}
