//! GitHub Copilot backend: drives the Copilot CLI through the Copilot SDK
//! wire protocol (JSON-RPC, see [`crate::rpc`]) and normalizes its event
//! stream.
//!
//! One CLI process serves all sessions of a worker. It is started lazily and
//! restarted transparently if it dies; sessions re-attach with
//! `session.resume` the next time they are used.

use crate::backend::{BackendEvent, EventSink, Picture, ToolDef, ToolHost};
use crate::rpc::{Incoming, RpcClient, RpcError};
use serde_json::{Value, json};
use shepherd_protocol::{
    BackendInfo, CommandInfo, ContextTier, Delivery, LoginPrompt, ModelInfo, PermissionMode, SessionKind, SessionSpec, SessionState, kind,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const CLIENT_NAME: &str = "coding-shepherd";
/// Tool output kept per `tool_end` event; the agent itself still sees it all.
const MAX_TOOL_OUTPUT: usize = 48 * 1024;
/// Unmapped agent events larger than this are recorded by type only.
const MAX_RAW_EVENT: usize = 4 * 1024;
const GITHUB: &str = "https://github.com";
/// Slash commands that would move a session out of its project folder.
const ROAMING_COMMANDS: [&str; 2] = ["cwd", "add-dir"];
/// The only agent commands that make sense for the orchestrator, which has
/// no files, shell or permissions to manage.
const ORCHESTRATOR_COMMANDS: [&str; 3] = ["compact", "context", "usage"];
/// A side question that takes longer than this is given up.
const ASIDE_LIMIT: Duration = Duration::from_secs(300);
const ASIDE_NOTE: &str = "The next message is a side question from the user. Answer it directly and briefly from what you already know of this \
conversation. You may look something up to check a fact, but change nothing: do not edit files, run commands that modify anything, or continue \
the task you were working on. The question and your answer are not part of the main conversation.";
/// Why a side question was refused something. A refusal without a reason
/// is taken by the CLI as the user stopping the turn (seen with 1.0.121):
/// the copy would end without having answered. With one it goes on.
const ASIDE_REFUSAL: &str = "Refused: a side question may look things up but not change anything. Only commands that are read-only as a whole \
are allowed (for example git log, git status, git show, ls, cat, grep), without output redirection or network access. Try a read-only way, or \
answer with what you know.";

type Routes = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Incoming>>>>;

#[derive(Clone)]
struct Conn {
    client: Arc<RpcClient>,
    routes: Routes,
    version: String,
}

/// Owns the shared Copilot CLI process.
pub struct CopilotHub {
    program: String,
    conn: tokio::sync::Mutex<Option<Conn>>,
    /// The device sign-in in progress, if any.
    login: Mutex<Option<String>>,
    /// Folders the person chose not to trust: not asked about again while
    /// this worker runs.
    declined: Arc<Mutex<HashSet<String>>>,
    /// Trouble with MCP servers that is in a trace already.
    noted: Arc<Mutex<HashSet<String>>>,
}

fn is_authenticated(status: &Value) -> bool {
    status.get("isAuthenticated").and_then(Value::as_bool) == Some(true)
}

impl CopilotHub {
    pub fn new(program: Option<String>) -> Self {
        Self {
            program: program.unwrap_or_else(find_program),
            conn: tokio::sync::Mutex::new(None),
            login: Mutex::new(None),
            declined: Arc::default(),
            noted: Arc::default(),
        }
    }

    /// Forget the CLI process if no session uses it, so the next call starts
    /// a fresh one. A running CLI does not notice a sign-in done elsewhere
    /// (`copilot login` in a terminal, a new token in the environment) or a
    /// change of the proxy settings.
    pub async fn restart_if_unused(&self) -> bool {
        let mut guard = self.conn.lock().await;
        let unused = guard.as_ref().is_some_and(|conn| conn.routes.lock().unwrap().is_empty());
        if unused {
            *guard = None;
        }
        unused
    }

    /// The CLI, when it is installed.
    pub fn program(&self) -> Option<&str> {
        std::path::Path::new(&self.program).is_file().then_some(self.program.as_str())
    }

    /// `version` is installed now: if the running process is another one,
    /// the next session to attach starts a new process. Sessions attached to
    /// the old one keep it until they are done with it. Returns whether the
    /// running process was let go.
    pub async fn renew(&self, version: &str) -> bool {
        let mut guard = self.conn.lock().await;
        let outdated = guard.as_ref().is_some_and(|conn| conn.version != version);
        if outdated {
            *guard = None;
        }
        outdated
    }

    /// Start a process and ask it what it is.
    async fn start(&self, extra: &[&str], secrets: &[(String, String)]) -> Result<(Arc<RpcClient>, mpsc::UnboundedReceiver<Incoming>, Value), String> {
        // The agent reaches its model through the same proxy as this process.
        // Everything else is as it is in a terminal, for the MCP servers it starts.
        let mut env = if cfg!(test) { Vec::new() } else { crate::cli::shell_env().await };
        env.extend(shepherd_protocol::proxy::current().env_vars());
        env.extend_from_slice(secrets);
        let args = [&["--server", "--stdio", "--no-auto-update"], extra].concat();
        let (client, incoming) = RpcClient::spawn(&self.program, &args, &env)
            .map_err(|e| format!("cannot start `{}`: {e}. Install the GitHub Copilot CLI and sign in with `copilot login`.", self.program))?;
        let status = client.call_timeout("status.get", json!({}), Duration::from_secs(30)).await.map_err(|e| format!("Copilot CLI did not answer: {e}"))?;
        Ok((client, incoming, status))
    }

    async fn conn(&self) -> Result<Conn, String> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref()
            && conn.client.is_alive()
        {
            return Ok(conn.clone());
        }
        let conn = self.launch(&[]).await?;
        *guard = Some(conn.clone());
        Ok(conn)
    }

    /// Start a CLI process, with these variables in its environment.
    async fn launch(&self, secrets: &[(String, String)]) -> Result<Conn, String> {
        // The CLI's package cache can hold a newer version than the program
        // does, which `--no-auto-update` ignores. So ask for the version this
        // machine's `copilot` runs. The flag is not a documented one: a CLI
        // that rejects it is started without.
        let installed = crate::cli::version(&self.program).await;
        let started = match installed.as_deref() {
            Some(version) => match self.start(&["--prefer-version", version], secrets).await {
                Ok(started) => Ok(started),
                Err(e) => {
                    shepherd_protocol::warn!("copilot cli {version}: {e}; starting the version its program holds");
                    self.start(&[], secrets).await
                }
            },
            None => self.start(&[], secrets).await,
        };
        let (client, mut incoming, status) = started?;
        let version = status.get("version").and_then(Value::as_str).unwrap_or("unknown").to_owned();
        shepherd_protocol::info!("copilot cli {version} ready (protocol {})", status.get("protocolVersion").and_then(Value::as_u64).unwrap_or(0));

        let routes: Routes = Arc::new(Mutex::new(HashMap::new()));
        // The router does not keep the process alive: one that was replaced
        // (see `renew`) ends with the last session that uses it.
        let (router_routes, router_client) = (routes.clone(), Arc::downgrade(&client));
        tokio::spawn(async move {
            while let Some(item) = incoming.recv().await {
                let params = match &item {
                    Incoming::Notification { method, params } if method == "session.event" => params,
                    Incoming::Request { params, .. } => params,
                    Incoming::Notification { .. } => continue,
                };
                let session = params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned();
                let target = router_routes.lock().unwrap().get(&session).cloned();
                match (target, item) {
                    (Some(tx), item) => {
                        let _ = tx.send(item);
                    }
                    (None, Incoming::Request { id, method, .. }) => {
                        if let Some(client) = router_client.upgrade() {
                            client.respond(id, Err(RpcError { code: -32601, message: format!("{method} is not handled") }));
                        }
                    }
                    _ => {}
                }
            }
            // Process exited: closing the routes tells every session.
            router_routes.lock().unwrap().clear();
        });

        Ok(Conn { client, routes, version })
    }

    /// Version, sign-in state and models, for the worker description.
    pub async fn describe(&self) -> BackendInfo {
        let mut info = BackendInfo { name: "copilot".into(), can_update: self.program().is_some(), ..Default::default() };
        let mut conn = match self.conn().await {
            Ok(conn) => conn,
            Err(e) => {
                info.detail = Some(e);
                return info;
            }
        };
        let status = |conn: Conn| async move { conn.client.call_timeout("auth.getStatus", json!({}), Duration::from_secs(30)).await };
        let mut auth = status(conn.clone()).await;
        if auth.as_ref().is_ok_and(|a| !is_authenticated(a))
            && self.restart_if_unused().await
            && let Ok(fresh) = self.conn().await
        {
            conn = fresh;
            auth = status(conn.clone()).await;
        }
        info.version = Some(conn.version.clone());
        match auth {
            Ok(auth) if is_authenticated(&auth) => {
                info.ready = true;
                info.detail = auth.get("login").and_then(Value::as_str).map(|login| format!("signed in as {login}"));
            }
            Ok(_) => {
                info.can_login = true;
                info.detail = Some("not signed in".into());
            }
            Err(e) => info.detail = Some(format!("auth check failed: {e}")),
        }
        if info.ready {
            match conn.client.call_timeout("models.list", json!({}), Duration::from_secs(30)).await {
                Ok(list) => info.models = parse_models(&list),
                Err(e) => shepherd_protocol::warn!("copilot models.list failed: {e}"),
            }
        }
        info
    }

    /// Start a device sign-in: the owner enters the returned code on GitHub.
    /// `done` is called once, with the account that signed in or the reason
    /// it did not happen. The credentials stay with the CLI on this machine
    /// (its keychain or, where there is none, its own configuration file).
    pub async fn login(&self, done: impl FnOnce(Result<String, String>) + Send + 'static) -> Result<LoginPrompt, String> {
        self.cancel_login().await;
        let conn = self.conn().await?;
        let begun = conn
            .client
            .call_timeout("account.deviceCodeLogin.begin", json!({"host": GITHUB}), Duration::from_secs(30))
            .await
            .map_err(|e| format!("could not start the sign-in: {e}"))?;
        let flow = begun.get("flowId").and_then(Value::as_str).ok_or("the agent did not start a sign-in")?.to_owned();
        let step = begun.get("step").cloned().unwrap_or(Value::Null);
        if step.get("kind").and_then(Value::as_str) != Some("device-code") {
            return Err(format!("this agent version does not offer a device sign-in (got {})", step.get("kind").unwrap_or(&Value::Null)));
        }
        let text = |key: &str| step.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let prompt = LoginPrompt {
            user_code: text("userCode"),
            verification_uri: text("verificationUri"),
            expires_in: step.get("expiresIn").and_then(Value::as_u64).unwrap_or(900),
        };
        *self.login.lock().unwrap() = Some(flow.clone());
        let limit = Duration::from_secs(prompt.expires_in + 30);
        tokio::spawn(async move {
            let mut params = json!({"flowId": flow});
            let outcome = loop {
                let step = match conn.client.call_timeout("account.deviceCodeLogin.advance", params.clone(), limit).await {
                    Ok(step) => step,
                    Err(e) => break Err(e.to_string()),
                };
                let result = step.get("result").cloned().unwrap_or(Value::Null);
                match (step.get("kind").and_then(Value::as_str), result.get("status").and_then(Value::as_str)) {
                    (Some("completed"), Some("completed")) => break Ok(result.get("login").and_then(Value::as_str).unwrap_or("your account").to_owned()),
                    // No keychain on this machine (the usual case for servers
                    // and containers): let the CLI keep the sign-in in its
                    // own configuration file, as `copilot login` offers.
                    (Some("completed"), Some("needs-plaintext-consent")) => params["allowPlaintext"] = json!(true),
                    (Some("completed"), Some(other)) => break Err(format!("the sign-in ended as \"{other}\"")),
                    (Some("error"), _) => break Err(step.get("message").and_then(Value::as_str).unwrap_or("the sign-in failed").to_owned()),
                    (Some("awaiting"), _) => {}
                    (other, _) => break Err(format!("the sign-in needs a step this worker cannot do ({})", other.unwrap_or("unknown"))),
                }
            };
            done(outcome);
        });
        Ok(prompt)
    }

    pub async fn cancel_login(&self) {
        let flow = self.login.lock().unwrap().take();
        if let (Some(flow), Ok(conn)) = (flow, self.conn().await) {
            let _ = conn.client.call_timeout("account.deviceCodeLogin.cancel", json!({"flowId": flow}), Duration::from_secs(10)).await;
        }
    }

    /// Delete a session's persisted conversation state (best effort).
    pub async fn forget(&self, native_id: &str) {
        if let Ok(conn) = self.conn().await {
            let _ = conn.client.call_timeout("session.delete", json!({"sessionId": native_id}), Duration::from_secs(15)).await;
        }
    }

    /// Copy a conversation up to one of its messages: what was said before
    /// `at` (the message's name, see [`fork_point`]), and nothing after it.
    /// Answers with the copy's id and what the CLI counts it to have cost
    /// already: a copy goes on counting where its original stood.
    pub async fn fork(&self, native_id: &str, at: &str) -> Result<(String, Value), String> {
        let log = events_file(native_id).filter(|path| path.is_file()).ok_or("GitHub Copilot no longer has this conversation on this machine")?;
        let name = at.to_owned();
        let event = tokio::task::spawn_blocking(move || fork_point(&log, &name)).await.map_err(|e| e.to_string())??;
        let conn = self.conn().await?;
        let forked = conn
            .client
            .call_timeout("sessions.fork", json!({"sessionId": native_id, "toEventId": event}), Duration::from_secs(60))
            .await
            .map_err(|e| format!("GitHub Copilot could not copy the conversation: {e}"))?;
        let copy =
            forked.get("sessionId").and_then(Value::as_str).filter(|id| is_session_id(id)).ok_or("GitHub Copilot did not copy the conversation")?.to_owned();
        let counted = match events_file(&copy) {
            Some(log) => tokio::task::spawn_blocking(move || counted(&log)).await.unwrap_or(Value::Null),
            None => Value::Null,
        };
        Ok((copy, counted))
    }

    /// Create a session, or re-attach to `resume` (a native session id).
    pub async fn open(
        &self,
        session: SessionContext<'_>,
        resume: Option<&str>,
        host: Option<Arc<dyn ToolHost>>,
        sink: EventSink,
    ) -> Result<CopilotSession, String> {
        let SessionContext { session_id, spec, cwd, secrets } = session;
        // The process all sessions share never gets the secrets of a
        // project: every other project's agent would have them too. A
        // session with secrets has a process of its own, which ends with it.
        let private = !secrets.is_empty();
        let conn = if private { self.launch(&secrets).await? } else { self.conn().await? };
        let tools = host.as_ref().map(|h| h.tools(spec.kind)).unwrap_or_default();
        // The host's instructions are asked for at every attach, so they are current.
        let instructions = host.as_ref().and_then(|h| h.instructions(spec.kind)).or_else(|| spec.system_prompt.clone());
        let native_id = resume.map(str::to_owned).unwrap_or_else(uuid_v4);

        // Route before the call so no early event is lost.
        let (tx, rx) = mpsc::unbounded_channel();
        conn.routes.lock().unwrap().insert(native_id.clone(), tx);

        let mut params = session_params(&native_id, spec, cwd, &tools, instructions.as_deref());
        // Coding sessions have what the CLI has in a terminal: the MCP
        // servers (its own, the person's and the repository's), skills and
        // hooks. The CLI keeps to folders that are trusted.
        params["enableConfigDiscovery"] = json!(spec.kind == SessionKind::Coding);
        let method = if resume.is_some() { "session.resume" } else { "session.create" };
        if let Err(e) = conn.client.call_timeout(method, params.clone(), Duration::from_secs(90)).await {
            conn.routes.lock().unwrap().remove(&native_id);
            return Err(format!("{method} failed: {e}"));
        }

        let shared = Arc::new(Shared {
            client: conn.client.clone(),
            native_id: native_id.clone(),
            session_id: session_id.to_owned(),
            auto_approve: AtomicBool::new(spec.permission_mode == PermissionMode::Auto),
            custom_tools: tools.iter().map(|t| t.name.clone()).collect(),
            pending: Mutex::new(Pending::default()),
            kind: spec.kind,
            sink: sink.clone(),
            closed: AtomicBool::new(false),
            turn: AtomicU64::new(0),
            spec: spec.clone(),
            cwd: cwd.to_owned(),
            host: host.clone(),
            noted: self.noted.clone(),
            names_turns: names_turns(&conn.version),
        });
        tokio::spawn(pump(shared.clone(), rx, sink.clone(), host));
        let gate = self.trust_gate(&shared, method, params).await;
        if let Some(gate) = &gate {
            let _ = sink.send(BackendEvent::Persist {
                kind: kind::PERMISSION,
                data: json!({"id": gate.request_id, "kind": "trust", "title": format!("Trust {}?", gate.folder), "detail": gate.detail}),
            });
            let _ = sink.send(BackendEvent::State(SessionState::Waiting, Some("permission".into())));
        }
        Ok(CopilotSession { shared, private, routes: conn.routes, gate: Mutex::new(gate), declined: self.declined.clone() })
    }

    /// The question the CLI asks in its terminal before it works in a folder,
    /// when the answer makes a difference: the repository brings along what
    /// starts programs, and the person did not decide about it yet.
    async fn trust_gate(&self, shared: &Shared, method: &'static str, params: Value) -> Option<TrustGate> {
        if shared.kind != SessionKind::Coding {
            return None;
        }
        let cwd = std::path::PathBuf::from(&shared.cwd);
        let found = tokio::task::spawn_blocking(move || crate::workspace::find(&cwd)).await.ok()??;
        // A worktree has the trust of the folder it was made from.
        let folder = match &shared.spec.worktree {
            Some(_) => std::path::Path::new(&shared.spec.cwd).ancestors().nth(found.up)?.to_owned(),
            None => found.folder.clone(),
        };
        let folder = folder.to_string_lossy().into_owned();
        if self.declined.lock().unwrap().contains(&folder) {
            return None;
        }
        let asked = json!({"sessionId": shared.native_id, "path": found.folder.to_string_lossy()});
        let answer = shared.client.call_timeout("session.permissions.folderTrust.isTrusted", asked, Duration::from_secs(30)).await.ok()?;
        if answer.get("trusted").and_then(Value::as_bool) != Some(false) {
            return None;
        }
        let detail = format!(
            "This folder has configuration that can start programs on this machine when Copilot works here:\n\n{}\n\nApprove to use it; the Copilot CLI then \
             remembers this folder as trusted. Deny to work without it.",
            found.what.join("\n")
        );
        Some(TrustGate { request_id: shepherd_protocol::enc::new_id("trust"), folder, detail, method, params, held: Vec::new() })
    }
}

/// The worker session an agent session is opened for.
pub struct SessionContext<'a> {
    pub session_id: &'a str,
    pub spec: &'a SessionSpec,
    /// Directory the agent runs in.
    pub cwd: &'a str,
    /// Its project's secrets, for the environment of its process.
    pub secrets: Vec<(String, String)>,
}

/// Requests the agent is blocked on.
#[derive(Default)]
struct Pending {
    /// Permission request ids awaiting a human decision.
    permissions: Vec<String>,
    /// Question id -> JSON-RPC request id to answer, and the choices offered.
    questions: HashMap<String, (Value, Vec<String>)>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.permissions.is_empty() && self.questions.is_empty()
    }

    /// Stop waiting for a decision on `request_id`. False when nobody was.
    fn settle(&mut self, request_id: &str) -> bool {
        let waiting = self.permissions.iter().position(|id| id == request_id);
        waiting.map(|index| self.permissions.swap_remove(index)).is_some()
    }
}

struct Shared {
    client: Arc<RpcClient>,
    native_id: String,
    session_id: String,
    auto_approve: AtomicBool,
    custom_tools: Vec<String>,
    pending: Mutex<Pending>,
    kind: SessionKind,
    /// The worker limits sessions to certain directories.
    sink: EventSink,
    /// Released on purpose: the end of its event stream is not a failure.
    closed: AtomicBool,
    /// How many turns have ended: tells a turn from the one after it.
    turn: AtomicU64,
    /// What a copy of this session (for a side question) is opened with.
    spec: SessionSpec,
    cwd: String,
    host: Option<Arc<dyn ToolHost>>,
    noted: Arc<Mutex<HashSet<String>>>,
    /// This CLI takes our name for a message (see [`names_turns`]).
    names_turns: bool,
}

impl Shared {
    /// An MCP server that is not there for the agent, said once until it is.
    fn mcp_note(&self, data: &Value) -> Option<BackendEvent> {
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
        let (server, status) = (text("serverName"), text("status"));
        let key = |status: &str| format!("{} {status} {server}", self.native_id);
        let mut noted = self.noted.lock().unwrap();
        let said = match status {
            "failed" => format!("The MCP server \"{server}\" is not available: {}", non_empty(truncate(text("error"), 400), "it failed to start")),
            "needs-auth" => format!("The MCP server \"{server}\" needs a sign-in: run `copilot` in a terminal on this machine and enter /mcp auth {server}"),
            "connected" => {
                noted.remove(&key("failed"));
                noted.remove(&key("needs-auth"));
                return None;
            }
            _ => return None,
        };
        (self.kind == SessionKind::Coding && noted.insert(key(status)))
            .then(|| BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "mcp", "text": said}) })
    }

    /// The turn is over, however it ended: finished, failed or stopped. It
    /// took its requests with it, so nothing is waited for any more. (The
    /// CLI tells about a request it dropped before or after it says it is
    /// idle, and about an unanswered question not at all.)
    ///
    /// Called where the CLI's events are read, in their order: a request of
    /// the next turn can then never be taken for one of this turn.
    fn turn_over(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        *self.pending.lock().unwrap() = Pending::default();
    }

    fn command_allowed(&self, name: &str) -> bool {
        match self.kind {
            SessionKind::Orchestrator => ORCHESTRATOR_COMMANDS.contains(&name),
            SessionKind::Coding => !ROAMING_COMMANDS.contains(&name),
        }
    }
}

/// The first CLI that was seen to take `clientTurnId` with a message and
/// to write it to its event log. An older one refuses a message with a
/// field it does not know, so it is not sent one: its conversations cannot
/// be forked, and work as ever.
const NAMES_TURNS_SINCE: &str = "1.0.116";

fn names_turns(version: &str) -> bool {
    version == NAMES_TURNS_SINCE || crate::update::is_newer(version, NAMES_TURNS_SINCE)
}

/// The parameters of `session.send` for a message and its pictures. A
/// picture travels as a blob attachment, as the CLI's own clients paste one.
/// `id`: our name for the message, which the CLI writes down with it
/// (`clientTurnId`): how the message is found again in its event log, to
/// fork the conversation above it.
fn send_params(id: Option<&str>, text: &str, mode: Delivery, pictures: &[Picture]) -> Value {
    let mode = match mode {
        Delivery::Enqueue => "enqueue",
        Delivery::Steer => "immediate",
    };
    let mut params = json!({"prompt": text, "mode": mode});
    if let Some(id) = id {
        params["clientTurnId"] = json!(id);
    }
    if !pictures.is_empty() {
        let blob = |(n, picture): (usize, &Picture)| json!({"type": "blob", "data": picture.base64(), "mimeType": picture.mime, "displayName": format!("picture-{}.{}", n + 1, picture.extension())});
        params["attachments"] = pictures.iter().enumerate().map(blob).collect();
    }
    params
}

/// A session that waits to be told whether its folder is trusted.
struct TrustGate {
    request_id: String,
    /// The folder the question is about.
    folder: String,
    detail: String,
    /// How the session was opened; it is opened anew once the folder is
    /// trusted, as configuration is read when a session starts.
    method: &'static str,
    params: Value,
    /// What was said in the meantime.
    held: Vec<(Option<String>, String, Delivery, Vec<Picture>)>,
}

pub struct CopilotSession {
    shared: Arc<Shared>,
    /// The process is this session's alone, and ends with it.
    private: bool,
    routes: Routes,
    gate: Mutex<Option<TrustGate>>,
    declined: Arc<Mutex<HashSet<String>>>,
}

impl CopilotSession {
    pub fn native_id(&self) -> &str {
        &self.shared.native_id
    }

    async fn call(&self, method: &str, mut params: Value) -> Result<Value, String> {
        params["sessionId"] = json!(self.shared.native_id);
        self.shared.client.call(method, params).await.map_err(|e| e.to_string())
    }

    pub async fn send(&self, id: Option<&str>, text: &str, mode: Delivery, pictures: Vec<Picture>) -> Result<(), String> {
        if let Some(gate) = self.gate.lock().unwrap().as_mut() {
            gate.held.push((id.map(str::to_owned), text.to_owned(), mode, pictures));
            return Ok(());
        }
        let id = id.filter(|_| self.shared.names_turns);
        self.call("session.send", send_params(id, text, mode, &pictures)).await.map(drop)
    }

    pub async fn abort(&self) -> Result<(), String> {
        if self.gate.lock().unwrap().take().is_some() {
            let _ = self.shared.sink.send(BackendEvent::State(SessionState::Idle, None));
            return Ok(());
        }
        let client = &self.shared.client;
        let stopped = client.call_timeout("session.abort", json!({"sessionId": self.shared.native_id}), crate::backend::STOP_WITHIN).await;
        match stopped {
            Ok(answer) => succeeded(answer, "the agent could not stop the turn"),
            // No answer. The turn is taken from the agent instead: the CLI
            // is ended when it answers nothing at all (it serves nobody
            // then), and otherwise only lets go of this session.
            Err(_) => {
                let answers = client.call_timeout("status.get", json!({}), crate::backend::ANSWERS_WITHIN).await.is_ok();
                if answers {
                    let (client, native_id) = (client.clone(), self.shared.native_id.clone());
                    tokio::spawn(async move { client.call_timeout("session.detach", json!({"sessionId": native_id}), Duration::from_secs(10)).await });
                    self.let_go("the agent did not stop the turn, so the session let go of it");
                } else {
                    client.kill();
                    self.let_go("the Copilot CLI did not answer and was ended");
                }
                Ok(())
            }
        }
    }

    /// The session stops listening to an agent that does not answer, and
    /// says so. The next message attaches an agent again, which resumes
    /// the conversation from what the CLI stored of it.
    fn let_go(&self, how: &str) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.routes.lock().unwrap().remove(&self.shared.native_id);
        self.shared.turn_over();
        let sink = &self.shared.sink;
        let _ = sink.send(BackendEvent::Persist {
            kind: kind::INFO,
            data: json!({"sub": "abort", "text": format!("Stopped: {how}. The next message attaches it again.")}),
        });
        let _ = sink.send(BackendEvent::State(SessionState::Idle, None));
        let _ = sink.send(BackendEvent::Detached(how.to_owned()));
    }

    /// The agent's own slash commands, as far as they work without its
    /// terminal UI and within this session's limits.
    pub async fn commands(&self) -> Result<Vec<CommandInfo>, String> {
        let list = self.call("session.commands.list", json!({"includeBuiltins": true, "includeSkills": true, "includeClientCommands": false})).await?;
        let commands = list.get("commands").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(commands
            .iter()
            .filter_map(|c| {
                let name = c.get("name")?.as_str()?.to_owned();
                self.shared.command_allowed(&name).then(|| CommandInfo {
                    description: c.get("description").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    hint: c.pointer("/input/hint").and_then(Value::as_str).map(str::to_owned),
                    while_busy: c.get("allowDuringAgentExecution").and_then(Value::as_bool).unwrap_or(false),
                    name,
                })
            })
            .collect())
    }

    /// Run a slash command. Returns at once; what the command produces (a
    /// note for the trace, or a prompt that starts a turn) arrives as events.
    pub fn command(&self, name: &str, input: &str) -> Result<(), String> {
        let name = name.trim_start_matches('/').to_lowercase();
        if !self.shared.command_allowed(&name) {
            return Err(format!("/{name} is not available in this session"));
        }
        if self.gate.lock().unwrap().is_some() {
            return Err("answer first whether this folder is trusted".into());
        }
        let (shared, input) = (self.shared.clone(), input.to_owned());
        tokio::spawn(async move {
            let note = |text: String| {
                let _ = shared.sink.send(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "command", "command": name, "text": text}) });
            };
            let params = json!({"sessionId": shared.native_id, "name": name, "input": input});
            // Some commands (compaction, reviews) run for a long time.
            let result = match shared.client.call_timeout("session.commands.invoke", params, Duration::from_secs(900)).await {
                Ok(result) => result,
                Err(e) => return note(format!("/{name} failed: {}", e.message)),
            };
            let text = |key: &str| result.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            match result.get("kind").and_then(Value::as_str).unwrap_or_default() {
                "text" => note(strip_ansi(&text("text"))),
                "agent-prompt" => {
                    if !text("notice").is_empty() {
                        note(text("notice"));
                    }
                    let _ = shared.sink.send(BackendEvent::State(SessionState::Running, None));
                    let send = json!({"sessionId": shared.native_id, "prompt": text("prompt"), "mode": "enqueue"});
                    if let Err(e) = shared.client.call("session.send", send).await {
                        note(format!("/{name} could not start: {}", e.message));
                        let _ = shared.sink.send(BackendEvent::State(SessionState::Idle, None));
                    }
                }
                "completed" => note(non_empty(text("message"), &format!("/{name} done"))),
                "select-subcommand" => {
                    let options: Vec<String> = result
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(|o| o.get("name").or_else(|| o.get("value")).or(Some(o)).and_then(Value::as_str))
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    note(format!("/{name} needs one of: {}", if options.is_empty() { "(see the agent's documentation)".into() } else { options.join(", ") }));
                }
                other => note(format!("/{name} needs the agent's own terminal interface ({other})")),
            }
        });
        Ok(())
    }

    pub async fn set_model(&self, model: &str, effort: Option<&str>, tier: Option<&str>) -> Result<(), String> {
        let mut params = json!({"modelId": model});
        if let Some(effort) = effort.filter(|e| !e.is_empty()) {
            params["reasoningEffort"] = json!(effort);
        }
        // Left out, the switch would drop a tier the session runs with.
        if let Some(tier) = tier.filter(|t| !t.is_empty()) {
            params["contextTier"] = json!(tier);
        }
        self.call("session.model.switchTo", params).await.map(drop)
    }

    pub fn set_auto_approve(&self, auto: bool) {
        self.shared.auto_approve.store(auto, Ordering::SeqCst);
    }

    /// True while the agent is blocked on a permission decision or an answer.
    pub fn is_waiting(&self) -> bool {
        !self.shared.pending.lock().unwrap().is_empty() || self.gate.lock().unwrap().is_some()
    }

    /// The person decided about the folder.
    async fn decide_trust(&self, gate: TrustGate, allow: bool) -> Result<(), String> {
        let call =
            async |method: &str, params: Value| self.shared.client.call_timeout(method, params, Duration::from_secs(90)).await.map_err(|e| e.to_string());
        let mut outcome = Ok(());
        if allow {
            let id = json!({"sessionId": self.shared.native_id});
            let trust = json!({"sessionId": self.shared.native_id, "path": gate.folder});
            outcome = async {
                call("session.permissions.folderTrust.addTrusted", trust).await?;
                call("session.destroy", id).await?;
                call(gate.method, gate.params).await.map(drop)
            }
            .await;
        } else {
            self.declined.lock().unwrap().insert(gate.folder);
        }
        let after = match &outcome {
            Err(e) => Some(BackendEvent::State(SessionState::Error, Some(format!("the folder could not be trusted: {e}")))),
            Ok(()) if gate.held.is_empty() => Some(BackendEvent::State(SessionState::Idle, None)),
            Ok(()) => None,
        };
        if let Some(after) = after {
            let _ = self.shared.sink.send(after);
        }
        outcome?;
        for (id, text, mode, pictures) in gate.held {
            self.send(id.as_deref(), &text, mode, pictures).await?;
        }
        Ok(())
    }

    pub async fn permission(&self, request_id: &str, allow: bool, by: &str) -> Result<(), String> {
        let gate = {
            let mut gate = self.gate.lock().unwrap();
            let asked = gate.as_ref().is_some_and(|gate| gate.request_id == request_id);
            // It lets a repository run programs from now on: more than any
            // one request, and no agent's to decide.
            if asked && allow && by == "orchestrator" {
                return Err("whether a folder is trusted is the user's own decision".into());
            }
            if asked { gate.take() } else { None }
        };
        if let Some(gate) = gate {
            return self.decide_trust(gate, allow).await;
        }
        // Taken before the CLI is told: it reports the request as settled
        // before it answers, and that report is then not news (see
        // `on_permission_settled`).
        if !self.shared.pending.lock().unwrap().settle(request_id) {
            return Err(NOT_PENDING.into());
        }
        let turn = self.shared.turn.load(Ordering::SeqCst);
        let decided = decide_permission(&self.shared, request_id, allow).await;
        // A decision that never reached the CLI can be made again, as long
        // as the turn that asked for it is still the one running.
        if matches!(&decided, Err(reason) if reason != NOT_PENDING) && self.shared.turn.load(Ordering::SeqCst) == turn {
            self.shared.pending.lock().unwrap().permissions.push(request_id.to_owned());
        }
        decided
    }

    pub async fn answer(&self, request_id: &str, answer: &str) -> Result<(), String> {
        let question = self.shared.pending.lock().unwrap().questions.remove(request_id);
        let Some((rpc_id, choices)) = question else {
            return Err("that question is no longer pending".into());
        };
        let chosen = choices.iter().any(|choice| choice == answer);
        self.shared.client.respond(rpc_id, Ok(json!({"answer": answer, "wasFreeform": !chosen})));
        Ok(())
    }

    /// Answer a side question: fork the conversation, ask the copy, report
    /// its answer, delete the copy. The session itself never sees any of it.
    pub fn aside(&self, id: &str, question: &str) -> Result<(), String> {
        let (shared, routes, id, question) = (self.shared.clone(), self.routes.clone(), id.to_owned(), question.to_owned());
        tokio::spawn(async move {
            let data = match run_aside(&shared, &routes, &id, &question).await {
                Ok(text) => json!({"id": id, "text": text}),
                Err(error) => json!({"id": id, "error": error}),
            };
            let _ = shared.sink.send(BackendEvent::Persist { kind: kind::ASIDE_DONE, data });
        });
        Ok(())
    }

    /// Release the session in the CLI. Its conversation state stays on disk
    /// (under `~/.copilot`), so it can be resumed later.
    pub async fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.routes.lock().unwrap().remove(&self.shared.native_id);
        let _ = self.shared.client.call_timeout("session.detach", json!({"sessionId": self.shared.native_id}), Duration::from_secs(10)).await;
        self.end_private();
    }

    /// End the process, when it is this session's alone.
    fn end_private(&self) {
        if self.private {
            self.shared.client.kill();
        }
    }
}

impl Drop for CopilotSession {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.routes.lock().unwrap().remove(&self.shared.native_id);
        self.end_private();
    }
}

const NOT_PENDING: &str = "that permission request is no longer pending";

/// The CLI answers some calls with whether it did what was asked. One that
/// says it did not has failed: with the CLI's reason, or else `fallback`.
fn succeeded(result: Value, fallback: &str) -> Result<(), String> {
    if result.get("success").and_then(Value::as_bool) == Some(false) {
        let reason = result.get("error").and_then(Value::as_str).filter(|reason| !reason.trim().is_empty());
        return Err(reason.unwrap_or(fallback).to_owned());
    }
    Ok(())
}

async fn decide_permission(shared: &Shared, request_id: &str, allow: bool) -> Result<(), String> {
    let result = if allow { json!({"kind": "approve-once"}) } else { json!({"kind": "reject"}) };
    let params = json!({"sessionId": shared.native_id, "requestId": request_id, "result": result});
    let applied = shared.client.call("session.permissions.handlePendingPermissionRequest", params).await.map_err(|e| e.to_string())?;
    // Not applied: the CLI had settled the request already.
    succeeded(applied, NOT_PENDING)
}

/// The copy of a conversation that answers a side question may read, never change.
fn aside_allows(read_only_tools: &[ToolDef], request: &Value) -> bool {
    let flag = |key: &str| request.get(key).and_then(Value::as_bool);
    match request.get("kind").and_then(Value::as_str).unwrap_or_default() {
        "read" => true,
        "custom-tool" => request.get("toolName").and_then(Value::as_str).is_some_and(|name| read_only_tools.iter().any(|t| t.name == name)),
        // A command the CLI itself would run without asking, because it only
        // reads. Its verdict for the whole request may lean on approvals the
        // session was given earlier, so every command in it must be
        // read-only on its own as well; and nothing goes to a file, the
        // network or outside the sandbox.
        "shell" => {
            let commands = request.get("commands").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            flag("readOnly") == Some(true)
                && !commands.is_empty()
                && commands.iter().all(|c| c.get("readOnly").and_then(Value::as_bool) == Some(true))
                && flag("hasWriteFileRedirection") != Some(true)
                && flag("requestSandboxBypass") != Some(true)
                && request.get("possibleUrls").and_then(Value::as_array).is_none_or(Vec::is_empty)
        }
        _ => false,
    }
}

async fn run_aside(shared: &Arc<Shared>, routes: &Routes, id: &str, question: &str) -> Result<String, String> {
    let client = &shared.client;
    let forked = client
        .call_timeout("sessions.fork", json!({"sessionId": shared.native_id}), Duration::from_secs(60))
        .await
        .map_err(|e| format!("this agent cannot answer side questions here: {}", e.message))?;
    let fork = forked.get("sessionId").and_then(Value::as_str).ok_or("the agent did not create a copy of the conversation")?.to_owned();
    let (tx, mut rx) = mpsc::unbounded_channel();
    routes.lock().unwrap().insert(fork.clone(), tx);

    // Only tools that look things up; everything that would change something
    // is refused when the agent asks for permission.
    let tools: Vec<ToolDef> = shared.host.as_ref().map(|h| h.tools(shared.kind)).unwrap_or_default().into_iter().filter(|t| t.read_only).collect();
    let instructions = shared.host.as_ref().and_then(|h| h.instructions(shared.kind)).or_else(|| shared.spec.system_prompt.clone());
    let note = match instructions.filter(|_| shared.kind == SessionKind::Orchestrator) {
        Some(own) => format!("{own}\n\n{ASIDE_NOTE}"),
        None => ASIDE_NOTE.to_owned(),
    };
    let mut spec = shared.spec.clone();
    spec.permission_mode = PermissionMode::Ask;
    let mut params = session_params(&fork, &spec, &shared.cwd, &tools, Some(&note));
    params["requestUserInput"] = json!(false);

    let answer = async {
        client.call_timeout("session.resume", params, Duration::from_secs(90)).await.map_err(|e| e.message)?;
        client.call("session.send", json!({"sessionId": fork, "prompt": question, "mode": "enqueue"})).await.map_err(|e| e.message)?;
        let mut parts: Vec<String> = Vec::new();
        let mut streaming = String::new();
        let mut stopped = false;
        while let Some(item) = rx.recv().await {
            let Incoming::Notification { params, .. } = item else {
                if let Incoming::Request { id, method, .. } = item {
                    client.respond(id, Err(RpcError { code: -32601, message: format!("{method} is not available in a side question") }));
                }
                continue;
            };
            let Some(event) = params.get("event") else { continue };
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
            match event.get("type").and_then(Value::as_str).unwrap_or_default() {
                "assistant.message_delta" => {
                    // A second message of the same answer starts a new paragraph.
                    let delta = if !streaming.is_empty() && streaming != text("messageId") {
                        format!("\n\n{}", text("deltaContent"))
                    } else {
                        text("deltaContent").to_owned()
                    };
                    streaming = text("messageId").to_owned();
                    let _ = shared.sink.send(BackendEvent::Live { kind: kind::ASIDE_DELTA, data: json!({"id": id, "text": delta}) });
                }
                "assistant.message" if !text("content").trim().is_empty() => parts.push(text("content").trim().to_owned()),
                "assistant.usage" => {
                    // The answer was paid for by this session.
                    for mapped in map_event("assistant.usage", &data, false) {
                        let _ = shared.sink.send(mapped);
                    }
                }
                "permission.requested" => {
                    let request = data.get("permissionRequest").cloned().unwrap_or(Value::Null);
                    if let Some(request_id) = data.get("requestId").and_then(Value::as_str) {
                        let result =
                            if aside_allows(&tools, &request) { json!({"kind": "approve-once"}) } else { json!({"kind": "reject", "feedback": ASIDE_REFUSAL}) };
                        let decision = json!({"sessionId": fork, "requestId": request_id, "result": result});
                        let _ = client.call("session.permissions.handlePendingPermissionRequest", decision).await;
                    }
                }
                "external_tool.requested" => {
                    let Some(request_id) = data.get("requestId").and_then(Value::as_str) else { continue };
                    let name = text("toolName").to_owned();
                    let result = match shared.host.as_ref().filter(|_| tools.iter().any(|t| t.name == name)) {
                        Some(host) => host.call(shared.session_id.clone(), name, data.get("arguments").cloned().unwrap_or_else(|| json!({}))).await,
                        None => crate::backend::ToolResult::err("that tool is not available in a side question"),
                    };
                    let reply = json!({
                        "sessionId": fork,
                        "requestId": request_id,
                        "result": {"textResultForLlm": result.text, "resultType": if result.ok { "success" } else { "failure" }},
                    });
                    let _ = client.call("session.tools.handlePendingToolCall", reply).await;
                }
                "session.error" => return Err(non_empty(text("message").to_owned(), "the agent could not answer")),
                "session.idle" => {
                    stopped = data.get("aborted").and_then(Value::as_bool) == Some(true);
                    break;
                }
                _ => {}
            }
        }
        match parts.is_empty() {
            false => Ok(parts.join("\n\n")),
            true if stopped => Err("the agent stopped before it answered".to_owned()),
            true => Err("the agent gave no answer".to_owned()),
        }
    };
    let outcome = match tokio::time::timeout(ASIDE_LIMIT, answer).await {
        Ok(outcome) => outcome,
        Err(_) => {
            let _ = client.call_timeout("session.abort", json!({"sessionId": fork}), Duration::from_secs(10)).await;
            Err("the answer took too long".into())
        }
    };
    // The copy has served its purpose: it must not pile up on disk.
    routes.lock().unwrap().remove(&fork);
    let _ = client.call_timeout("session.delete", json!({"sessionId": fork}), Duration::from_secs(15)).await;
    outcome
}

fn session_params(native_id: &str, spec: &SessionSpec, cwd: &str, tools: &[ToolDef], instructions: Option<&str>) -> Value {
    let mut params = json!({
        "sessionId": native_id,
        "clientName": CLIENT_NAME,
        "streaming": true,
        "workingDirectory": cwd,
        "envValueMode": "direct",
        "requestUserInput": true,
        "requestPermission": true,
        "requestExitPlanMode": false,
        "requestAutoModeSwitch": false,
        "requestElicitation": false,
        "requestMcpApps": false,
        "hooks": false,
    });
    if let Some(model) = spec.model.as_deref().filter(|m| !m.is_empty()) {
        params["model"] = json!(model);
    }
    if let Some(effort) = spec.effort.as_deref().filter(|e| !e.is_empty()) {
        params["reasoningEffort"] = json!(effort);
    }
    if let Some(tier) = spec.context_tier.as_deref().filter(|t| !t.is_empty()) {
        params["contextTier"] = json!(tier);
    }
    if !tools.is_empty() {
        params["tools"] =
            tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parameters": t.parameters, "skipPermission": true})).collect();
    }
    let instructions = instructions.filter(|text| !text.trim().is_empty());
    match spec.kind {
        SessionKind::Coding => {
            // The agent keeps its own prompt; ours is added to it.
            let content = match instructions {
                Some(text) => format!("{text}\n\n{}", shepherd_protocol::voice::RULE),
                None => shepherd_protocol::voice::RULE.to_owned(),
            };
            params["systemMessage"] = json!({"mode": "append", "content": content});
        }
        SessionKind::Orchestrator => {
            // The orchestrator only manages sessions: it gets its own prompt
            // and no file or shell tools.
            if let Some(text) = instructions {
                params["systemMessage"] = json!({"mode": "replace", "content": text});
            }
            params["availableTools"] = tools.iter().map(|t| json!(t.name)).collect();
        }
    }
    params
}

/// Translate the CLI's stream for one session until it closes.
async fn pump(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Incoming>, sink: EventSink, host: Option<Arc<dyn ToolHost>>) {
    let mut turn_failed = false;
    // Some models report the same reasoning twice (on the message and as its
    // own event); remember the last one so it is stored once.
    let mut last_reasoning = String::new();
    while let Some(item) = rx.recv().await {
        match item {
            Incoming::Notification { params, .. } => {
                let Some(event) = params.get("event") else { continue };
                let name = event.get("type").and_then(Value::as_str).unwrap_or_default();
                let data = event.get("data").cloned().unwrap_or(Value::Null);
                let ephemeral = event.get("ephemeral").and_then(Value::as_bool).unwrap_or(false);
                match name {
                    "permission.requested" => on_permission(&shared, &sink, &data),
                    "permission.completed" => on_permission_settled(&shared, &sink, &data),
                    "external_tool.requested" => on_tool_call(&shared, &host, &data),
                    "session.mcp_server_status_changed" => {
                        if let Some(note) = shared.mcp_note(&data) {
                            let _ = sink.send(note);
                        }
                    }
                    "assistant.turn_start" => {
                        turn_failed = false;
                        let _ = sink.send(BackendEvent::State(SessionState::Running, None));
                    }
                    "session.idle" => {
                        shared.turn_over();
                        // An idle that ends a failed turn keeps the error visible.
                        if !std::mem::take(&mut turn_failed) {
                            let _ = sink.send(BackendEvent::State(SessionState::Idle, None));
                        }
                    }
                    "session.error" => {
                        turn_failed = true;
                        shared.turn_over();
                        let message = data.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned();
                        let _ = sink.send(BackendEvent::Persist { kind: kind::ERROR, data: json!({"message": message, "code": data.get("errorType")}) });
                        let _ = sink.send(BackendEvent::State(SessionState::Error, Some(message)));
                    }
                    _ => {
                        for mapped in map_event(name, &data, ephemeral) {
                            if let BackendEvent::Persist { kind: kind::REASONING, data } = &mapped {
                                let text = data.get("text").and_then(Value::as_str).unwrap_or_default().trim();
                                if text == last_reasoning {
                                    continue;
                                }
                                last_reasoning = text.to_owned();
                            }
                            let _ = sink.send(mapped);
                        }
                    }
                }
            }
            Incoming::Request { id, method, params } => match method.as_str() {
                "userInput.request" => {
                    let question_id = shepherd_protocol::enc::new_id("q");
                    let choices: Vec<String> = params
                        .get("choices")
                        .and_then(Value::as_array)
                        .map(|list| list.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default();
                    shared.pending.lock().unwrap().questions.insert(question_id.clone(), (id, choices));
                    let _ = sink.send(BackendEvent::Persist {
                        kind: kind::QUESTION,
                        data: json!({
                            "id": question_id,
                            "question": params.get("question"),
                            "choices": params.get("choices"),
                            "freeform": params.get("allowFreeform").and_then(Value::as_bool).unwrap_or(true),
                        }),
                    });
                    let _ = sink.send(BackendEvent::State(SessionState::Waiting, Some("question".into())));
                }
                other => shared.client.respond(id, Err(RpcError { code: -32601, message: format!("{other} is not handled") })),
            },
        }
    }
    // A session that was released on purpose just ends; anything else means
    // the agent process is gone.
    if !shared.closed.load(Ordering::SeqCst) {
        let _ = sink.send(BackendEvent::Detached("the Copilot CLI process exited".into()));
    }
}

/// The CLI settled a permission request. When that was our decision, the
/// request is not waited for any more and the trace has the decision. Any
/// other request was settled without us: decided by a rule of the CLI's or
/// from its terminal, or withdrawn undecided (its turn was stopped, its tool
/// call dropped). The agent no longer waits for it, so the session does not
/// either, and the trace says how it ended.
fn on_permission_settled(shared: &Shared, sink: &EventSink, data: &Value) {
    let Some(request_id) = data.get("requestId").and_then(Value::as_str) else { return };
    if !shared.pending.lock().unwrap().settle(request_id) {
        return;
    }
    let outcome = data.pointer("/result/kind").and_then(Value::as_str).unwrap_or_default();
    let mut done = json!({"id": request_id, "allow": outcome.starts_with("approved"), "by": "agent"});
    if outcome == "cancelled" {
        done["expired"] = json!(true);
    }
    let _ = sink.send(BackendEvent::Persist { kind: kind::PERMISSION_DONE, data: done });
}

fn on_permission(shared: &Arc<Shared>, sink: &EventSink, data: &Value) {
    let Some(request_id) = data.get("requestId").and_then(Value::as_str).map(str::to_owned) else { return };
    let request = data.get("permissionRequest").cloned().unwrap_or(Value::Null);
    let request_kind = request.get("kind").and_then(Value::as_str).unwrap_or("unknown");
    let is_own_tool =
        request_kind == "custom-tool" && request.get("toolName").and_then(Value::as_str).is_some_and(|n| shared.custom_tools.iter().any(|t| t == n));

    if is_own_tool || shared.auto_approve.load(Ordering::SeqCst) {
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = decide_permission(&shared, &request_id, true).await {
                shepherd_protocol::warn!("auto-approve failed for {}: {e}", shared.session_id);
            }
        });
        return;
    }

    let (title, detail) = describe_permission(request_kind, &request);
    shared.pending.lock().unwrap().permissions.push(request_id.clone());
    let _ = sink.send(BackendEvent::Persist {
        kind: kind::PERMISSION,
        data: json!({
            "id": request_id,
            "kind": request_kind,
            "title": title,
            "detail": detail,
            "tool_id": request.get("toolCallId"),
        }),
    });
    let _ = sink.send(BackendEvent::State(SessionState::Waiting, Some("permission".into())));
}

/// A one-line title and the text a human needs to judge the request.
fn describe_permission(request_kind: &str, request: &Value) -> (String, String) {
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    match request_kind {
        "shell" => (non_empty(text("intention"), "Run a shell command"), text("fullCommandText")),
        "write" => (format!("Edit {}", text("fileName")), non_empty(text("diff"), &text("intention"))),
        "read" => (format!("Read {}", text("path")), text("intention")),
        "url" => ("Fetch a URL".into(), text("url")),
        "mcp" => (format!("Call {} / {}", text("serverName"), text("toolName")), request.get("args").map(Value::to_string).unwrap_or_default()),
        _ => (format!("Allow {request_kind}"), request.get("args").map(Value::to_string).unwrap_or_else(|| request.to_string())),
    }
}

fn non_empty(text: String, fallback: &str) -> String {
    if text.trim().is_empty() { fallback.to_owned() } else { text }
}

fn on_tool_call(shared: &Arc<Shared>, host: &Option<Arc<dyn ToolHost>>, data: &Value) {
    let Some(request_id) = data.get("requestId").and_then(Value::as_str).map(str::to_owned) else { return };
    let name = data.get("toolName").and_then(Value::as_str).unwrap_or_default().to_owned();
    let args = data.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let (shared, host) = (shared.clone(), host.clone());
    tokio::spawn(async move {
        let result = match host {
            Some(host) => host.call(shared.session_id.clone(), name, args).await,
            None => crate::backend::ToolResult::err("this worker does not provide that tool"),
        };
        let reply = json!({
            "sessionId": shared.native_id,
            "requestId": request_id,
            "result": {
                "textResultForLlm": result.text,
                "resultType": if result.ok { "success" } else { "failure" },
            },
        });
        if let Err(e) = shared.client.call("session.tools.handlePendingToolCall", reply).await {
            shepherd_protocol::warn!("could not return tool result for {}: {e}", shared.session_id);
        }
    });
}

/// Map one Copilot session event onto backend-neutral events. Pure, so it is
/// easy to test against captured traffic.
pub fn map_event(name: &str, data: &Value, ephemeral: bool) -> Vec<BackendEvent> {
    let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
    let persist = |kind: &'static str, data: Value| vec![BackendEvent::Persist { kind, data }];
    let live = |kind: &'static str, data: Value| vec![BackendEvent::Live { kind, data }];
    match name {
        "assistant.message_delta" => live(kind::ASSISTANT_DELTA, json!({"id": text("messageId"), "text": text("deltaContent")})),
        "assistant.message" => {
            let mut out = Vec::new();
            // Some models attach their reasoning to the message instead of
            // sending separate reasoning events.
            let reasoning = text("reasoningText");
            if !reasoning.trim().is_empty() {
                out.push(BackendEvent::Persist { kind: kind::REASONING, data: json!({"id": format!("r-{}", text("messageId")), "text": reasoning}) });
            }
            if !text("content").trim().is_empty() {
                out.push(BackendEvent::Persist {
                    kind: kind::ASSISTANT,
                    data: json!({"id": text("messageId"), "text": text("content"), "model": data.get("model")}),
                });
            }
            out
        }
        "assistant.reasoning_delta" => live(kind::REASONING_DELTA, json!({"id": text("reasoningId"), "text": text("deltaContent")})),
        "assistant.reasoning" => {
            if text("content").trim().is_empty() {
                Vec::new()
            } else {
                persist(kind::REASONING, json!({"id": text("reasoningId"), "text": text("content")}))
            }
        }
        "assistant.intent" => live(kind::INTENT, json!({"text": text("intent")})),
        "tool.execution_start" => {
            let args = data.get("arguments").cloned().unwrap_or(Value::Null);
            let intent = args.get("description").or_else(|| args.get("intent")).and_then(Value::as_str);
            persist(
                kind::TOOL_START,
                json!({
                    "id": text("toolCallId"),
                    "name": text("toolName"),
                    "title": data.get("toolTitle"),
                    "intent": intent,
                    "args": args,
                }),
            )
        }
        "tool.shell_output" => live(kind::TOOL_DELTA, json!({"id": text("toolCallId"), "text": text("text")})),
        "tool.execution_partial_result" => {
            if text("partialOutput").is_empty() {
                Vec::new()
            } else {
                live(kind::TOOL_DELTA, json!({"id": text("toolCallId"), "text": text("partialOutput")}))
            }
        }
        "tool.execution_complete" => {
            let result = data.get("result");
            let output = result.and_then(|r| r.get("detailedContent").or_else(|| r.get("content"))).and_then(Value::as_str).unwrap_or_default();
            let error = data.get("error").and_then(|e| e.get("message").or(Some(e))).and_then(Value::as_str);
            let mut end = json!({
                "id": text("toolCallId"),
                "ok": data.get("success").and_then(Value::as_bool).unwrap_or(error.is_none()),
                "output": truncate(output, MAX_TOOL_OUTPUT),
                "error": error,
                "exit_code": data.get("shellExecution").and_then(|s| s.get("exitCode")),
            });
            // What the agent was shown: a picture it viewed, a screenshot a tool took.
            let images = result.map(pictures).unwrap_or_default();
            if !images.is_empty() {
                end["images"] = images.into();
            }
            persist(kind::TOOL_END, end)
        }
        // Handled where the stream is read: it settles what the session waits for.
        "permission.completed" => Vec::new(),
        "assistant.usage" => {
            let n = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or(0);
            persist(
                kind::USAGE,
                json!({
                    "model": data.get("model"),
                    "input": n("inputTokens"),
                    "output": n("outputTokens"),
                    "cache_read": n("cacheReadTokens"),
                    "cache_write": n("cacheWriteTokens"),
                    "reasoning": n("reasoningTokens"),
                    "cost": data.get("cost"),
                    "duration_ms": data.get("duration"),
                }),
            )
        }
        "session.usage_checkpoint" => persist(
            kind::COST,
            json!({
                "credits_nano": data.get("totalNanoAiu"),
                "premium_requests": data.get("totalPremiumRequests"),
            }),
        ),
        "session.usage_info" => live(kind::CONTEXT, json!({"tokens": data.get("currentTokens"), "limit": data.get("tokenLimit")})),
        "session.title_changed" => persist(kind::TITLE, json!({"title": text("title")})),
        "session.auto_mode_resolved" => persist(kind::MODEL, json!({"model": text("chosenModel"), "reason": data.get("selectionReason")})),
        "session.model_change" => persist(kind::MODEL, json!({"model": text("newModel"), "reason": data.get("reason")})),
        "abort" => persist(kind::INFO, json!({"sub": "abort", "text": "Stopped"})),
        "session.compaction_start" => persist(kind::INFO, json!({"sub": "compaction", "text": "Compacting the conversation…"})),
        "session.compaction_complete" => persist(kind::INFO, json!({"sub": "compaction", "text": "Conversation compacted"})),
        // A fork is how a side question is answered. The trace has the
        // question and its answer; the copy itself is our own housekeeping.
        "session.info" if text("infoType") == "fork" => Vec::new(),
        "session.warning" | "session.info" => persist(kind::INFO, json!({"sub": name.trim_start_matches("session."), "text": text("message")})),
        "subagent.started" | "subagent.completed" | "subagent.failed" => persist(
            kind::INFO,
            json!({
                "sub": "subagent",
                "text": format!("Sub-agent {} {}", non_empty(text("agentDisplayName").to_owned(), text("agentName")), name.trim_start_matches("subagent.")),
            }),
        ),
        // Our own `user` event is recorded when the message is accepted.
        "user.message" => Vec::new(),
        // Bookkeeping and duplicates of what is mapped above.
        "session.start"
        | "session.shutdown"
        | "session.skills_loaded"
        | "session.custom_agents_updated"
        | "system.message"
        | "instruction.update"
        | "commands.changed"
        | "assistant.turn_end"
        | "assistant.message_start"
        | "assistant.idle"
        | "assistant.streaming_delta"
        | "assistant.tool_call_delta"
        | "pending_messages.modified"
        | "external_tool.completed"
        | "session.background_tasks_changed"
        | "session.managed_settings_resolved"
        | "session.tools_updated"
        | "session.mcp_server_status_changed"
        | "session.mcp_servers_loaded"
        | "session.mcp_server_tools_loaded"
        | "session.resume"
        | "session.tool_baseline"
        // The bytes of a picture, which the result that shows it has itself.
        | "session.binary_asset"
        // The durable copy of `assistant.usage`, which is mapped above.
        | "session.usage_record" => Vec::new(),
        // Per-call transport telemetry; large and redundant with `usage`.
        _ if name.starts_with("model.") => Vec::new(),
        // Unknown streaming noise is dropped, everything else is kept raw
        // (by type only when it is big: traces are stored for good).
        _ if ephemeral => Vec::new(),
        _ => {
            let size = data.to_string().len();
            if size > MAX_RAW_EVENT {
                persist(kind::RAW, json!({"type": name, "bytes": size}))
            } else {
                persist(kind::RAW, json!({"type": name, "data": data}))
            }
        }
    }
}

// ---- conversations kept by the CLI (see `crate::external`) ------------------------

/// Where the CLI keeps its state (`COPILOT_HOME`, else `~/.copilot`).
fn copilot_home() -> std::path::PathBuf {
    match std::env::var_os("COPILOT_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => dir.into(),
        None => std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".copilot"),
    }
}

/// Session ids become directory names: accept only what the CLI makes.
fn is_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// The event log of a conversation: `<home>/session-state/<id>/events.jsonl`.
pub(crate) fn events_file(native_id: &str) -> Option<std::path::PathBuf> {
    is_session_id(native_id).then(|| copilot_home().join("session-state").join(native_id).join("events.jsonl"))
}

/// The event of a conversation's log that is the message named `name`: by
/// the name we gave it when we sent it, or — typed in a terminal — by the
/// CLI's own id for it. A copy made up to that event ends just above it.
pub(crate) fn fork_point(log: &std::path::Path, name: &str) -> Result<String, String> {
    let mut found = None;
    crate::external::scan(log, name, |entry| {
        let is = |pointer: &str| entry.pointer(pointer).and_then(Value::as_str) == Some(name);
        if entry.get("type").and_then(Value::as_str) == Some("user.message") && (is("/data/clientTurnId") || is("/id")) {
            found = entry.get("id").and_then(Value::as_str).map(str::to_owned);
        }
        found.is_some()
    })
    .map_err(|e| format!("GitHub Copilot's record of the conversation cannot be read: {e}"))?;
    found.ok_or_else(|| crate::session::NOT_REMEMBERED.to_owned())
}

/// What the CLI counts a conversation to have cost, by the last checkpoint
/// in its log, as a `cost` event says it.
fn counted(log: &std::path::Path) -> Value {
    let mut last = Value::Null;
    let _ = crate::external::scan(log, "session.usage_checkpoint", |entry| {
        if entry.get("type").and_then(Value::as_str) == Some("session.usage_checkpoint") {
            last = json!({"credits_nano": entry.pointer("/data/totalNanoAiu"), "premium_requests": entry.pointer("/data/totalPremiumRequests")});
        }
        false
    });
    last
}

/// The few fields of a conversation's `workspace.yaml` that matter here.
#[derive(Clone, Default)]
pub struct Workspace {
    cwd: String,
    /// The program that created it: Shepherd's own conversations (and the
    /// copies it makes for side questions) are not imported.
    ours: bool,
    name: String,
    created_at: i64,
}

/// What is known of each conversation directory, so a directory is read once.
pub type DirCache = HashMap<String, Workspace>;

/// `key: value` lines of a flat YAML file (all `workspace.yaml` holds).
fn workspace(dir: &std::path::Path) -> Option<Workspace> {
    let file = std::fs::File::open(dir.join("workspace.yaml")).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(file, 64 * 1024), &mut text).ok()?;
    let mut found = Workspace::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        match key {
            "cwd" => found.cwd = value.to_owned(),
            "client_name" => found.ours = value == CLIENT_NAME,
            "name" => found.name = value.to_owned(),
            "created_at" => found.created_at = crate::external::parse_time(value).unwrap_or(0),
            _ => {}
        }
    }
    Some(found)
}

/// Conversations of folders at or below `roots`: `(id, event log)`.
pub(crate) fn conversations(roots: &[std::path::PathBuf], cache: &mut DirCache) -> Vec<(String, std::path::PathBuf)> {
    let base = copilot_home().join("session-state");
    let Ok(entries) = std::fs::read_dir(&base) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !is_session_id(&id) {
            continue;
        }
        // Kept once it says where the conversation runs: a directory may be
        // seen before the CLI has written that down.
        if !cache.contains_key(&id) {
            match workspace(&entry.path()).filter(|w| !w.cwd.is_empty()) {
                Some(space) => cache.insert(id.clone(), space),
                None => continue,
            };
        }
        let Some(known) = cache.get(&id).filter(|w| !w.ours) else { continue };
        if roots.iter().any(|root| std::path::Path::new(&known.cwd).starts_with(root)) {
            let events = entry.path().join("events.jsonl");
            if events.is_file() {
                found.push((id, events));
            }
        }
    }
    found
}

/// Where a conversation runs, what it is about and when it began. `None`
/// when nothing was said in it yet.
pub(crate) fn describe(native_id: &str, events: &std::path::Path) -> Option<shepherd_protocol::FoundConversation> {
    let space = workspace(events.parent()?)?;
    let mut first = String::new();
    crate::external::head(events, |entry| {
        if first.is_empty() && entry.get("type").and_then(Value::as_str) == Some("user.message") {
            let text = entry.pointer("/data/content").and_then(Value::as_str).unwrap_or_default();
            first = text.trim().to_owned();
        }
        !first.is_empty()
    });
    if first.is_empty() {
        return None;
    }
    Some(shepherd_protocol::FoundConversation {
        backend: "copilot".into(),
        native_id: native_id.to_owned(),
        title: if space.name.trim().is_empty() { first } else { space.name },
        cwd: space.cwd,
        created_at: space.created_at,
        updated_at: 0,
    })
}

/// Processes that have the conversation open: the CLI leaves an
/// `inuse.<pid>.lock` in its directory. A lock older than the process with
/// that pid was left by an earlier process.
pub(crate) fn holders(native_id: &str) -> Vec<u32> {
    let Some(dir) = events_file(native_id).and_then(|p| p.parent().map(std::path::Path::to_path_buf)) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let pid: u32 = name.strip_prefix("inuse.")?.strip_suffix(".lock")?.parse().ok()?;
            let (_, locked) = crate::external::stamp(&entry.path())?;
            let started = crate::external::started_ms(pid)?;
            (crate::external::running(pid) && started <= locked + 2000).then_some(pid)
        })
        .collect()
}

/// The pictures in a tool's result, as the session actor takes them
/// (`{mime, data}`, see `session::take_pictures`): what the model was given
/// (`binaryResultsForLlm`), else the pictures among the result's own blocks.
fn pictures(result: &Value) -> Vec<Value> {
    let of = |key: &str| {
        let blocks = result.get(key).and_then(Value::as_array).into_iter().flatten();
        blocks
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("image") && block.get("data").is_some_and(Value::is_string))
            .map(|block| json!({"mime": block.get("mimeType"), "data": block.get("data")}))
            .collect::<Vec<_>>()
    };
    let shown = of("binaryResultsForLlm");
    if shown.is_empty() { of("contents") } else { shown }
}

/// What an importer keeps of the pictures in a log, in base64 characters.
const KEPT_ASSETS: usize = 24 * 1024 * 1024;

/// Imports an event log: the same events the CLI streams, one per line.
#[derive(Default)]
pub struct Importer {
    last_reasoning: String,
    last_ts: i64,
    /// The pictures the log held so far, `(asset id, bytes in base64)`. The
    /// CLI streams a result with its pictures in it, but writes the bytes
    /// to the log once (`session.binary_asset`) and has results name them.
    /// The latest are kept, up to [`KEPT_ASSETS`].
    assets: std::collections::VecDeque<(String, String)>,
}

impl Importer {
    pub(crate) fn entry(&mut self, entry: &Value, out: &mut Vec<crate::external::Imported>) {
        use crate::external::Imported;
        if entry.get("ephemeral").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let ts = entry.get("timestamp").and_then(Value::as_str).and_then(crate::external::parse_time).unwrap_or(self.last_ts);
        self.last_ts = ts;
        let name = entry.get("type").and_then(Value::as_str).unwrap_or_default();
        let mut data = entry.get("data").cloned().unwrap_or(Value::Null);
        if name == "tool.execution_complete" {
            self.with_pictures(&mut data);
        }
        let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        match name {
            "session.binary_asset" => {
                let id = text("assetId");
                if let Some(Value::String(bytes)) = data.get_mut("data").map(Value::take).filter(|_| !id.is_empty()) {
                    self.assets.retain(|(known, _)| *known != id);
                    self.assets.push_back((id, bytes));
                    while self.assets.len() > 1 && self.assets.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() > KEPT_ASSETS {
                        self.assets.pop_front();
                    }
                }
            }
            "user.message" if !text("content").trim().is_empty() => {
                let mut said = json!({"text": text("content"), "source": "terminal", "mode": Delivery::Enqueue});
                // The log is in the order things happened: what precedes a
                // message there is what the agent knew — unless the message
                // was put into a turn that was running.
                if let Some(id) = entry.get("id").and_then(Value::as_str).filter(|_| text("delivery") != "steering") {
                    said["id"] = json!(id);
                }
                out.push(Imported { ts, kind: kind::USER, data: said })
            }
            "session.error" => out.push(Imported { ts, kind: kind::ERROR, data: json!({"message": text("message"), "code": data.get("errorType")}) }),
            "session.usage_record" => {
                if let Some(usage) = data.get("usage") {
                    out.extend(map_event("assistant.usage", usage, false).into_iter().filter_map(|e| match e {
                        BackendEvent::Persist { kind, data } => Some(Imported { ts, kind, data }),
                        _ => None,
                    }));
                }
            }
            // What the live session handles itself: decisions, turns and the
            // host's tools, none of which are Shepherd's to take here.
            "user.message" | "permission.requested" | "external_tool.requested" | "assistant.turn_start" | "session.idle" => {}
            _ => {
                for event in map_event(name, &data, false) {
                    let BackendEvent::Persist { kind, data } = event else { continue };
                    if kind == kind::REASONING {
                        let said = data.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
                        if said == self.last_reasoning {
                            continue;
                        }
                        self.last_reasoning = said;
                    }
                    out.push(Imported { ts, kind, data });
                }
            }
        }
    }
}

impl Importer {
    /// Give a result the bytes of the pictures it names, as a streamed one has them.
    fn with_pictures(&self, data: &mut Value) {
        let Some(shown) = data.pointer_mut("/result/binaryResultsForLlm").and_then(Value::as_array_mut) else { return };
        for picture in shown.iter_mut().filter(|picture| picture.get("data").is_none()) {
            let named = picture.get("assetId").and_then(Value::as_str);
            if let Some((_, bytes)) = named.and_then(|id| self.assets.iter().find(|(known, _)| known == id)) {
                picture["data"] = json!(bytes);
            }
        }
    }
}

/// Terminal colour and cursor sequences mean nothing in the trace.
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.peek() == Some(&'[') {
            chars.next();
            // Parameters, then one final byte in `@`..=`~`.
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        }
    }
    out
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    // Keep the head and the tail: errors usually sit at the end.
    let head_end = floor_char_boundary(text, max * 2 / 3);
    let tail_start = ceil_char_boundary(text, text.len() - max / 3);
    format!("{}\n… [{} bytes omitted] …\n{}", &text[..head_end], tail_start - head_end, &text[tail_start..])
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn parse_models(list: &Value) -> Vec<ModelInfo> {
    let Some(models) = list.get("models").and_then(Value::as_array) else { return Vec::new() };
    models
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_owned();
            let efforts = m
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|e| e.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let context = m.pointer("/capabilities/limits/max_context_window_tokens").and_then(Value::as_u64);
            let cost = m.pointer("/billing/multiplier").and_then(Value::as_f64).map(|x| format!("{x}x"));
            let tiers = parse_tiers(m, context);
            Some(ModelInfo { name: m.get("name").and_then(Value::as_str).unwrap_or(&id).to_owned(), id, efforts, context, cost, tiers })
        })
        .collect()
}

/// The context windows a model offers. Copilot's own models publish a
/// long-context tier with its prices (`billing.tokenPrices.longContext`,
/// a prompt budget to which the output budget adds up); other providers
/// only name their tiers (`supportedContextTiers`).
fn parse_tiers(model: &Value, context: Option<u64>) -> Vec<ContextTier> {
    let output = model.pointer("/capabilities/limits/max_output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let window = |prices: &Value| prices.get("maxPromptTokens").and_then(Value::as_u64).map(|prompt| prompt + output);
    if let Some(prices) = model.pointer("/billing/tokenPrices")
        && let Some(long) = prices.get("longContext")
    {
        return vec![
            ContextTier { id: "default".into(), context: window(prices).or(context) },
            ContextTier { id: "long_context".into(), context: window(long) },
        ];
    }
    let named: Vec<ContextTier> = model
        .get("supportedContextTiers")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(|id| ContextTier { id: id.to_owned(), context: None }).collect())
        .unwrap_or_default();
    // One tier is no choice.
    if named.len() > 1 { named } else { Vec::new() }
}

/// Locate the Copilot CLI: `COPILOT_CLI_PATH`, then `PATH`, then the usual
/// per-user install locations (services often run with a minimal `PATH`).
fn find_program() -> String {
    if let Ok(path) = std::env::var("COPILOT_CLI_PATH")
        && !path.is_empty()
    {
        return path;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for extra in [".local/bin", ".npm-global/bin", "bin", ".bun/bin"] {
        dirs.push(std::path::Path::new(&home).join(extra));
    }
    dirs.push("/usr/local/bin".into());
    dirs.push("/opt/homebrew/bin".into());
    dirs.into_iter()
        .map(|dir| dir.join("copilot"))
        .find(|candidate| candidate.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "copilot".into())
}

pub(crate) fn uuid_v4() -> String {
    let mut b = shepherd_protocol::enc::random::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = shepherd_protocol::enc::hex(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(name: &str, data: Value) -> (bool, &'static str, Value) {
        let mut events = map_event(name, &data, false);
        assert_eq!(events.len(), 1, "{name} should map to one event");
        match events.remove(0) {
            BackendEvent::Persist { kind, data } => (true, kind, data),
            BackendEvent::Live { kind, data } => (false, kind, data),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_call_that_says_it_failed_has_failed() {
        assert_eq!(succeeded(json!({"success": true}), "no"), Ok(()));
        // An older CLI answered with nothing.
        assert_eq!(succeeded(json!({}), "no"), Ok(()));
        assert_eq!(succeeded(Value::Null, "no"), Ok(()));
        assert_eq!(succeeded(json!({"success": false}), "could not"), Err("could not".into()));
        assert_eq!(succeeded(json!({"success": false, "error": " "}), "could not"), Err("could not".into()));
        assert_eq!(succeeded(json!({"success": false, "error": "busy"}), "could not"), Err("busy".into()));
    }

    #[test]
    fn a_request_is_waited_for_until_it_is_settled_once() {
        let mut pending = Pending::default();
        pending.permissions.extend(["p1".to_owned(), "p2".to_owned()]);
        assert!(pending.settle("p1"));
        assert!(!pending.settle("p1"), "settled already");
        assert!(!pending.settle("p9"), "never asked");
        assert!(!pending.is_empty());
        assert!(pending.settle("p2"));
        assert!(pending.is_empty());
    }

    #[test]
    fn reads_the_context_windows_a_model_offers() {
        let list = json!({"models": [
            {"id": "big", "name": "Big", "capabilities": {"limits": {"max_context_window_tokens": 264000, "max_output_tokens": 64000}},
             "billing": {"multiplier": 3, "tokenPrices": {"maxPromptTokens": 200000, "longContext": {"maxPromptTokens": 936000}}}},
            {"id": "byok", "name": "Byok", "supportedContextTiers": ["default", "long_context"]},
            {"id": "one", "name": "One", "supportedContextTiers": ["default"]},
            {"id": "plain", "name": "Plain", "capabilities": {"limits": {"max_context_window_tokens": 128000}}, "billing": {"tokenPrices": {"maxPromptTokens": 100000}}}
        ]});
        let models = parse_models(&list);
        let tiers = |i: usize| models[i].tiers.iter().map(|t| (t.id.as_str(), t.context)).collect::<Vec<_>>();
        assert_eq!(tiers(0), [("default", Some(264_000)), ("long_context", Some(1_000_000))]);
        assert_eq!(tiers(1), [("default", None), ("long_context", None)]);
        assert!(models[2].tiers.is_empty() && models[3].tiers.is_empty());
        // The tier goes along when the session starts.
        let spec = SessionSpec { context_tier: Some("long_context".into()), ..Default::default() };
        assert_eq!(session_params("n", &spec, "/w", &[], None)["contextTier"], json!("long_context"));
        assert!(session_params("n", &SessionSpec::default(), "/w", &[], None).get("contextTier").is_none());
    }

    #[test]
    fn maps_the_events_of_a_real_turn() {
        // Shapes below are taken from traffic captured against Copilot CLI 1.0.103.
        let (stored, k, d) = one("assistant.message_delta", json!({"messageId": "m1", "deltaContent": "The"}));
        assert_eq!((stored, k, d), (false, kind::ASSISTANT_DELTA, json!({"id": "m1", "text": "The"})));

        let (stored, k, d) = one(
            "tool.execution_start",
            json!({"toolCallId": "c1", "toolName": "bash", "toolTitle": "Running command",
                   "arguments": {"command": "cat answer.txt", "description": "Verify answer.txt content"}}),
        );
        assert!(stored);
        assert_eq!(k, kind::TOOL_START);
        assert_eq!(d["intent"], "Verify answer.txt content");
        assert_eq!(d["args"]["command"], "cat answer.txt");

        let (_, k, d) = one(
            "tool.execution_complete",
            json!({"toolCallId": "c1", "success": true, "shellExecution": {"exitCode": 0},
                   "result": {"content": "42", "detailedContent": "42\n<exit 0>"}}),
        );
        assert_eq!(k, kind::TOOL_END);
        assert_eq!((d["ok"].clone(), d["output"].clone(), d["exit_code"].clone()), (json!(true), json!("42\n<exit 0>"), json!(0)));

        let (_, k, d) =
            one("assistant.usage", json!({"model": "m", "inputTokens": 13037, "outputTokens": 15, "cacheReadTokens": 5, "cost": 1.0, "duration": 1519}));
        assert_eq!(k, kind::USAGE);
        assert_eq!((d["input"].clone(), d["output"].clone(), d["cache_read"].clone()), (json!(13037), json!(15), json!(5)));

        let (stored, k, d) = one("session.usage_info", json!({"tokenLimit": 922000, "currentTokens": 14363}));
        assert_eq!((stored, k, d), (false, kind::CONTEXT, json!({"tokens": 14363, "limit": 922000})));

        let (_, k, d) = one("session.usage_checkpoint", json!({"totalNanoAiu": 186590000u64, "totalPremiumRequests": 1}));
        assert_eq!((k, d["credits_nano"].clone()), (kind::COST, json!(186590000u64)));
    }

    #[test]
    fn tool_only_messages_and_noise_are_dropped_but_unknown_events_are_kept() {
        assert!(map_event("assistant.message", &json!({"messageId": "m", "content": "", "toolRequests": [{}]}), false).is_empty());
        assert!(map_event("model.messages_snapshot", &json!({"big": true}), false).is_empty());
        assert!(map_event("something.new_delta", &json!({}), true).is_empty());
        // The copy made for a side question is not news; other notices are.
        assert!(map_event("session.info", &json!({"infoType": "fork", "message": "Forked this session into x."}), false).is_empty());
        assert_eq!(map_event("session.info", &json!({"infoType": "model", "message": "m"}), false).len(), 1);
        let (stored, k, d) = one("session.plan_changed", json!({"operation": "update"}));
        assert_eq!((stored, k), (true, kind::RAW));
        assert_eq!(d, json!({"type": "session.plan_changed", "data": {"operation": "update"}}));
        // Start-up bookkeeping of newer CLIs (the system prompt alone is kilobytes).
        for noise in ["session.start", "system.message", "instruction.update", "commands.changed", "session.skills_loaded"] {
            assert!(map_event(noise, &json!({"content": "x"}), false).is_empty(), "{noise}");
        }
        let (_, k, d) = one("something.big", json!({"blob": "x".repeat(MAX_RAW_EVENT)}));
        assert_eq!((k, d["type"].clone(), d.get("data")), (kind::RAW, json!("something.big"), None));
    }

    #[test]
    fn ansi_sequences_are_removed() {
        assert_eq!(strip_ansi("\u{1b}[1mSession\u{1b}[0m Usage\n\u{1b}[38;5;42mok"), "Session Usage\nok");
    }

    #[test]
    fn long_output_keeps_head_and_tail() {
        let text = format!("{}é{}", "a".repeat(40_000), "z".repeat(40_000));
        let cut = truncate(&text, 30_000);
        assert!(cut.len() < 31_000);
        assert!(cut.starts_with("aaaa") && cut.ends_with("zzzz") && cut.contains("bytes omitted"));
    }

    #[test]
    fn orchestrator_sessions_get_only_their_own_tools() {
        let tools = vec![ToolDef { name: "list_sessions".into(), description: "d".into(), parameters: json!({"type": "object"}), read_only: true }];
        let spec = SessionSpec { kind: SessionKind::Orchestrator, ..Default::default() };
        let params = session_params("id", &spec, "/tmp", &tools, Some("be brief"));
        assert_eq!(params["systemMessage"]["content"], "be brief");
        assert_eq!(params["availableTools"], json!(["list_sessions"]));
        assert_eq!(params["systemMessage"]["mode"], "replace");
        assert_eq!(params["tools"][0]["skipPermission"], true);

        let spec = SessionSpec { model: Some("auto".into()), ..Default::default() };
        let params = session_params("id", &spec, "/tmp", &[], None);
        assert!(params.get("availableTools").is_none() && params.get("tools").is_none());
        assert_eq!(params["model"], "auto");
        // A coding agent keeps its own prompt and learns what a spoken message is.
        assert_eq!(params["systemMessage"], json!({"mode": "append", "content": shepherd_protocol::voice::RULE}));
    }

    #[test]
    fn a_side_question_may_read_but_not_change() {
        let tools = vec![ToolDef { name: "get_session".into(), description: String::new(), parameters: json!({}), read_only: true }];
        assert!(aside_allows(&tools, &json!({"kind": "read", "path": "src/main.rs"})));
        assert!(aside_allows(&tools, &json!({"kind": "custom-tool", "toolName": "get_session"})));
        // Shaped as the CLI 1.0.121 asks for `git log | head`.
        let lookup = json!({"kind": "shell", "readOnly": true, "hasWriteFileRedirection": false, "possibleUrls": [],
            "commands": [{"identifier": "git log", "readOnly": true}, {"identifier": "head", "readOnly": true}]});
        assert!(aside_allows(&tools, &lookup));
        let with = |key: &str, value: Value| {
            let mut request = lookup.clone();
            request[key] = value;
            request
        };
        for refused in [
            json!({"kind": "shell", "fullCommandText": "rm -rf /"}),
            // The CLI's verdict alone is not enough: one command of it may
            // only be allowed by an approval given to the session earlier.
            with("commands", json!([{"identifier": "git log", "readOnly": true}, {"identifier": "npm test", "readOnly": false}])),
            with("commands", json!([])),
            with("readOnly", json!(false)),
            with("hasWriteFileRedirection", json!(true)),
            with("possibleUrls", json!([{"url": "https://example.com"}])),
            with("requestSandboxBypass", json!(true)),
            json!({"kind": "write", "fileName": "a"}),
            json!({"kind": "url", "url": "https://example.com"}),
            json!({"kind": "mcp", "toolName": "x"}),
            json!({"kind": "custom-tool", "toolName": "start_session"}),
            json!({}),
        ] {
            assert!(!aside_allows(&tools, &refused), "{refused}");
        }
    }

    #[test]
    fn an_event_log_is_imported_as_the_trace_it_would_have_made() {
        // Lines as the Copilot CLI 1.0.117 writes them to events.jsonl.
        let at = |s: u32| format!("2026-11-27T10:00:{s:02}.000Z");
        let lines = vec![
            json!({"type": "session.start", "timestamp": at(0), "data": {"context": {"cwd": "/work/app"}}}),
            json!({"type": "user.message", "timestamp": at(1), "data": {"content": "add a test", "transformedContent": "<current_datetime>…</current_datetime> add a test"}}),
            json!({"type": "assistant.turn_start", "timestamp": at(2), "data": {}}),
            json!({"type": "assistant.message", "timestamp": at(3), "data": {"messageId": "m1", "content": "", "reasoningText": "Look first."}}),
            json!({"type": "assistant.reasoning", "timestamp": at(3), "data": {"reasoningId": "r1", "content": "Look first."}}),
            json!({"type": "tool.execution_start", "timestamp": at(4), "data": {"toolCallId": "t1", "toolName": "bash", "arguments": {"command": "ls"}}}),
            json!({"type": "permission.requested", "timestamp": at(4), "data": {"requestId": "p1"}}),
            json!({"type": "tool.execution_complete", "timestamp": at(5), "data": {"toolCallId": "t1", "success": true, "result": {"content": "a.rs"}}}),
            json!({"type": "assistant.message", "timestamp": at(6), "data": {"messageId": "m2", "content": "Added.", "model": "gpt-6"}}),
            json!({"type": "session.usage_record", "timestamp": at(6), "data": {"usage": {"model": "gpt-6", "inputTokens": 10, "outputTokens": 2}}}),
            json!({"type": "assistant.message_delta", "ephemeral": true, "timestamp": at(6), "data": {"messageId": "m2", "deltaContent": "Ad"}}),
            json!({"type": "assistant.turn_end", "timestamp": at(7), "data": {}}),
            json!({"type": "session.error", "timestamp": at(8), "data": {"message": "rate limited", "errorType": "rate_limit"}}),
        ];
        let mut importer = Importer::default();
        let mut out = Vec::new();
        for line in &lines {
            importer.entry(line, &mut out);
        }
        let kinds: Vec<&str> = out.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [kind::USER, kind::REASONING, kind::TOOL_START, kind::TOOL_END, kind::ASSISTANT, kind::USAGE, kind::ERROR]);
        assert_eq!((out[0].data["text"].clone(), out[0].data["source"].clone()), (json!("add a test"), json!("terminal")));
        assert_eq!(out[5].data["input"], 10);
        assert_eq!(out[6].ts, crate::external::parse_time(&at(8)).unwrap());
        // Live, the durable usage receipt repeats `assistant.usage`.
        assert!(map_event("session.usage_record", &lines[9]["data"], false).is_empty());
    }

    #[test]
    fn a_picture_the_agent_viewed_comes_with_the_result() {
        // As the CLI 1.0.118 streams a `view` of a picture…
        let streamed = json!({"toolCallId": "t1", "success": true, "result": {"content": "Viewed image file successfully.",
            "binaryResultsForLlm": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png", "description": "Image file at path /w/shot.png"}]}});
        let BackendEvent::Persist { data: end, .. } = &map_event("tool.execution_complete", &streamed, false)[0] else { panic!() };
        assert_eq!(end["images"], json!([{"mime": "image/png", "data": "iVBORw0KGgo="}]));
        // …and what a tool of an MCP server answers with.
        let blocks = json!({"toolCallId": "t2", "result": {"content": "", "contents": [
            {"type": "text", "text": "done"}, {"type": "image", "data": "/9j/4AAQ", "mimeType": "image/jpeg"}, {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"}]}});
        let BackendEvent::Persist { data: end, .. } = &map_event("tool.execution_complete", &blocks, false)[0] else { panic!() };
        assert_eq!(end["images"], json!([{"mime": "image/jpeg", "data": "/9j/4AAQ"}]));
        let BackendEvent::Persist { data: plain, .. } =
            &map_event("tool.execution_complete", &json!({"toolCallId": "t3", "result": {"content": "ok"}}), false)[0]
        else {
            panic!()
        };
        assert!(plain.get("images").is_none());
        // The bytes themselves are no event of the trace.
        assert!(map_event("session.binary_asset", &json!({"assetId": "sha256:aa", "type": "image", "data": "iVBORw0KGgo="}), false).is_empty());

        // In its log the CLI writes the bytes once, and results name them.
        let asset =
            |id: &str, data: &str| json!({"type": "session.binary_asset", "data": {"assetId": id, "type": "image", "mimeType": "image/png", "data": data}});
        let named = |call: &str, id: &str| {
            json!({"type": "tool.execution_complete", "data": {"toolCallId": call, "success": true, "result": {"content": "Viewed image file successfully.",
                "binaryResultsForLlm": [{"type": "image", "assetId": id, "mimeType": "image/png", "byteLength": 8}]}}})
        };
        let mut importer = Importer::default();
        let mut out = Vec::new();
        for line in [
            asset("sha256:aa", "iVBORw0KGgo="),
            named("t1", "sha256:aa"),
            asset("sha256:bb", "iVBORw0KGgp4"),
            named("t2", "sha256:aa"),
            named("t3", "sha256:cc"),
        ] {
            importer.entry(&line, &mut out);
        }
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].data["images"], json!([{"mime": "image/png", "data": "iVBORw0KGgo="}]));
        assert_eq!(out[1].data["images"], out[0].data["images"], "a picture viewed again is the one written before");
        assert!(out[2].data.get("images").is_none(), "a picture the log does not hold is left out");
        // What is kept of them is bounded.
        for n in 0..8 {
            importer.entry(&asset(&format!("sha256:big{n}"), &"A".repeat(KEPT_ASSETS / 4)), &mut out);
        }
        assert!(importer.assets.len() <= 4 && importer.assets.back().unwrap().0 == "sha256:big7");
    }

    #[test]
    fn a_workspace_file_says_where_a_conversation_runs() {
        let dir = std::env::temp_dir().join(format!("shepherd-copilot-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("workspace.yaml"),
            "id: 0b760a22-5b4f-40b0-809e-7ea15fef5edf\ncwd: /work/app\nclient_name: github/cli\nname: Add a test\ncreated_at: 2026-11-27T10:00:00.000Z\n",
        )
        .unwrap();
        let events = dir.join("events.jsonl");
        // The first message may be an attachment without words.
        let said = |text: &str| json!({"type": "user.message", "data": {"content": text}});
        std::fs::write(&events, format!("{}\n{}\n", said(""), said("add a test"))).unwrap();
        let found = describe("0b760a22-5b4f-40b0-809e-7ea15fef5edf", &events).unwrap();
        assert_eq!((found.cwd.as_str(), found.title.as_str()), ("/work/app", "Add a test"));
        assert_eq!(found.created_at, crate::external::parse_time("2026-11-27T10:00:00Z").unwrap());
        let space = workspace(&dir).unwrap();
        assert!(!space.ours);
        std::fs::write(dir.join("workspace.yaml"), "cwd: /work/app\nclient_name: coding-shepherd\n").unwrap();
        assert!(workspace(&dir).unwrap().ours, "Shepherd's own conversations are not imported");
        assert!(events_file("../../etc").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stand-in for the CLI: says the version in `<dir>/version`, writes
    /// down how it was started, and answers `status.get` with the version it
    /// was asked to run (else the one "in the program", 1.0.0). It then
    /// reads until it is ended, with its output still open: closing that is
    /// how a process is seen to have stopped. (`dd` makes its own output the
    /// file it writes to, so the output is handed to it a second time, as
    /// descriptor 3: without that the process looked ended a moment after it
    /// answered, whenever the test was slow enough to notice.)
    fn fake_cli(dir: &std::path::Path, rejects_flag: bool) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("copilot");
        let script = format!(
            "#!/bin/sh\ncd '{}'\n\
             [ \"$1\" = --version ] && {{ echo \"GitHub Copilot CLI $(cat version).\"; exit 0; }}\n\
             echo \"$$ $*\" >> started\n\
             v=1.0.0; [ \"$4\" = --prefer-version ] && v=$5\n\
             [ \"$4\" = --prefer-version ] && {rejects_flag} && {{ echo unknown option >&2; exit 1; }}\n\
             read -r name length; length=$(printf %s \"$length\" | tr -d '\\r'); read -r blank\n\
             dd bs=1 count=\"$length\" of=/dev/null 2>/dev/null\n\
             body='{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"version\":\"'$v'\"}}}}'\n\
             printf 'Content-Length: %d\\r\\n\\r\\n%s' ${{#body}} \"$body\"\n\
             exec dd of=/dev/null 2>/dev/null 3>&1\n",
            dir.display()
        );
        // Written by another process: a file this one has open for writing
        // may be inherited by a child another test is just starting, and
        // then cannot be executed.
        let mut tee = std::process::Command::new("tee").arg(&path).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
        std::io::Write::write_all(&mut tee.stdin.take().unwrap(), script.as_bytes()).unwrap();
        assert!(tee.wait().unwrap().success());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn test_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("shepherd-copilot-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pictures_go_with_a_message_as_attachments() {
        assert_eq!(send_params(None, "hello", Delivery::Enqueue, &[]), json!({"prompt": "hello", "mode": "enqueue"}));
        let pictures = [Picture { mime: "image/png", bytes: b"\x89PNG".to_vec() }, Picture { mime: "image/jpeg", bytes: vec![0xff, 0xd8, 0xff] }];
        let params = send_params(None, "what is this", Delivery::Steer, &pictures);
        assert_eq!((params["prompt"].as_str(), params["mode"].as_str()), (Some("what is this"), Some("immediate")));
        assert_eq!(
            params["attachments"],
            json!([
                {"type": "blob", "data": "iVBORw==", "mimeType": "image/png", "displayName": "picture-1.png"},
                {"type": "blob", "data": "/9j/", "mimeType": "image/jpeg", "displayName": "picture-2.jpeg"},
            ])
        );
    }

    #[tokio::test]
    async fn an_updated_cli_is_the_one_that_runs() {
        let dir = test_dir();
        let hub = CopilotHub::new(Some(fake_cli(&dir, false)));
        std::fs::write(dir.join("version"), "1.0.116").unwrap();
        let old = hub.conn().await.unwrap();
        assert_eq!(old.version, "1.0.116", "the installed version, not the one the program was shipped with");
        assert!(!hub.renew("1.0.116").await, "the same version keeps its process");

        std::fs::write(dir.join("version"), "1.0.117").unwrap();
        assert!(hub.renew("1.0.117").await);
        assert!(old.client.is_alive(), "sessions that still use the old process keep it");
        assert_eq!(hub.conn().await.unwrap().version, "1.0.117");
        let started = std::fs::read_to_string(dir.join("started")).unwrap();
        let (pid, args) = started.lines().next().unwrap().split_once(' ').unwrap();
        assert_eq!(args, "--server --stdio --no-auto-update --prefer-version 1.0.116");
        // The last one to use it ends it.
        drop(old);
        for _ in 0..100 {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            if stat.is_empty() || stat.contains(") Z ") {
                std::fs::remove_dir_all(&dir).unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the old process is still running");
    }

    #[tokio::test]
    async fn a_cli_without_the_version_flag_still_starts() {
        let dir = test_dir();
        std::fs::write(dir.join("version"), "1.0.5").unwrap();
        let hub = CopilotHub::new(Some(fake_cli(&dir, true)));
        assert_eq!(hub.conn().await.unwrap().version, "1.0.0");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// As the CLI 1.0.121 was seen to do it: a message is written to the
    /// log with the name it was sent under, and a copy is made up to an
    /// event, which goes on counting from the last checkpoint it holds.
    #[test]
    fn a_message_is_found_in_the_log_by_its_name() {
        assert_eq!(send_params(Some("turn-1"), "hello", Delivery::Enqueue, &[]), json!({"prompt": "hello", "mode": "enqueue", "clientTurnId": "turn-1"}));
        assert!(names_turns("1.0.116") && names_turns("1.0.121") && names_turns("1.1.0"));
        assert!(!names_turns("1.0.103") && !names_turns("unknown"), "an older CLI is not sent a field it would refuse");

        let dir = test_dir();
        let log = dir.join("events.jsonl");
        let lines = [
            json!({"type": "session.start", "id": "e0", "data": {}}),
            json!({"type": "user.message", "id": "e1", "data": {"content": "first", "clientTurnId": "turn-1"}}),
            json!({"type": "assistant.message", "id": "e2", "data": {"content": "you called it turn-2"}}),
            json!({"type": "session.usage_checkpoint", "id": "e3", "data": {"totalNanoAiu": 150, "totalPremiumRequests": 1}}),
            json!({"type": "user.message", "id": "e4", "data": {"content": "typed in a terminal"}}),
            json!({"type": "user.message", "id": "e5", "data": {"content": "second", "clientTurnId": "turn-2"}}),
            json!({"type": "session.usage_checkpoint", "id": "e6", "data": {"totalNanoAiu": 400, "totalPremiumRequests": 3}}),
        ];
        std::fs::write(&log, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
        // By the name we gave it, or by the CLI's own for one typed elsewhere.
        assert_eq!(fork_point(&log, "turn-2"), Ok("e5".to_owned()));
        assert_eq!(fork_point(&log, "e4"), Ok("e4".to_owned()));
        // Not an event that mentions the name, not one that is no message, not one that is not there.
        for name in ["e2", "e3", "turn-9"] {
            assert!(fork_point(&log, name).unwrap_err().contains("cannot be forked"), "{name}");
        }
        assert_eq!(counted(&log), json!({"credits_nano": 400, "premium_requests": 3}));

        // What was typed in a terminal is known by its event; what was put into a running turn has no place of its own.
        let mut out = Vec::new();
        let mut importer = Importer::default();
        importer.entry(&json!({"type": "user.message", "id": "e4", "data": {"content": "typed in a terminal", "delivery": "idle"}}), &mut out);
        importer.entry(&json!({"type": "user.message", "id": "e7", "data": {"content": "no, the other one", "delivery": "steering"}}), &mut out);
        assert_eq!((out[0].data["id"].as_str(), out[1].data.get("id")), (Some("e4"), None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uuid_shape() {
        let id = uuid_v4();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }
}
