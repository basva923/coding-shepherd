//! Claude Code backend: drives the `claude` CLI in its stream-JSON mode —
//! the protocol the Claude Agent SDK speaks — and normalizes what it says.
//!
//! One CLI process serves one session (`claude -p --input-format
//! stream-json --output-format stream-json`). Messages go in as JSON lines
//! on stdin; the conversation comes out as JSON lines on stdout. Both sides
//! also send *control requests* to each other:
//!
//! - we ask it to `initialize` (which also hands it the instructions, so
//!   they never appear on a command line), `interrupt`, `set_model`,
//!   `apply_flag_settings` (reasoning effort) and `side_question`;
//! - it asks us `can_use_tool` for every tool that needs a decision (also
//!   for `AskUserQuestion`, which is how the agent asks the user something)
//!   and `mcp_message` for the tools the host offers: Shepherd's tools are
//!   an MCP server that lives in this process, reached over the same pipe.
//!
//! A process costs memory for as long as it runs, so one that has been idle
//! for a while is ended; the next message starts a new one with `--resume`,
//! which continues the same conversation from the CLI's own transcript.

use crate::backend::{BackendEvent, EventSink, Picture, ToolDef, ToolHost, ToolResult};
use crate::cli;
use crate::copilot::SessionContext;
use serde_json::{Map, Value, json};
use shepherd_protocol::{BackendInfo, CommandInfo, Delivery, ModelInfo, PermissionMode, SessionKind, SessionState, kind};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// The name of the in-process MCP server that carries the host's tools.
const MCP_SERVER: &str = "shepherd";
const HOST_TOOL_PREFIX: &str = "mcp__shepherd__";
/// Tool output kept per `tool_end` event; the agent itself still sees it all.
const MAX_TOOL_OUTPUT: usize = 48 * 1024;
/// A line on stdout longer than this is dropped (a guard, not a limit any
/// real message comes near).
const MAX_LINE: usize = 64 * 1024 * 1024;
/// An idle process is ended after this long; the next message resumes it.
const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// A side question that takes longer than this is given up.
const ASIDE_LIMIT: Duration = Duration::from_secs(300);
/// Slash commands that would move a session out of its project folder.
const ROAMING_COMMANDS: [&str; 1] = ["add-dir"];
/// Commands that only make sense in the CLI's own terminal interface.
const TERMINAL_COMMANDS: [&str; 14] =
    ["config", "theme", "color", "exit", "login", "logout", "ide", "terminal-setup", "vim", "resume", "keybindings", "statusline", "desktop", "chrome"];
/// The only commands that make sense for the orchestrator, which has no
/// files, shell or permissions to manage.
const ORCHESTRATOR_COMMANDS: [&str; 3] = ["compact", "context", "usage"];

/// Finds the CLI and describes it.
pub struct ClaudeHub {
    program: Option<String>,
}

impl ClaudeHub {
    pub fn new() -> Self {
        Self { program: find_program() }
    }

    /// The CLI, when it is installed.
    pub fn program(&self) -> Option<&str> {
        self.program.as_deref()
    }

    /// Whether the CLI is installed at all; a worker without it does not
    /// offer the agent.
    pub fn installed(&self) -> bool {
        self.program.is_some()
    }

    /// Version, sign-in state and models, for the worker description.
    pub async fn describe(&self) -> BackendInfo {
        let mut info = BackendInfo { name: "claude".into(), ..Default::default() };
        let Some(program) = self.program.as_deref() else {
            info.detail = Some("not installed".into());
            return info;
        };
        info.can_update = true;
        info.version = cli::version(program).await;
        let status = match cli::run(program, &["auth", "status", "--json"], cli::QUICK).await {
            Ok(out) => serde_json::from_str::<Value>(&out.stdout).unwrap_or(Value::Null),
            Err(e) => {
                info.detail = Some(format!("cannot run `{program}`: {e}"));
                return info;
            }
        };
        if status.get("loggedIn").and_then(Value::as_bool) != Some(true) {
            info.detail = Some(
                "not signed in: run `claude auth login` on this machine, or give it CLAUDE_CODE_OAUTH_TOKEN (from `claude setup-token`) or ANTHROPIC_API_KEY"
                    .into(),
            );
            return info;
        }
        info.ready = true;
        let plan = status.get("subscriptionType").and_then(Value::as_str).filter(|s| !s.is_empty());
        let who = status.get("email").and_then(Value::as_str).filter(|s| !s.is_empty());
        info.detail = match (who, plan) {
            (Some(who), Some(plan)) => Some(format!("signed in as {who} ({plan})")),
            (Some(who), None) => Some(format!("signed in as {who}")),
            _ => Some("signed in".into()),
        };
        // The models come from the CLI itself: an `initialize` handshake asks
        // nothing of the model, so it costs nothing.
        match handshake(program).await {
            Ok(init) => info.models = parse_models(&init),
            Err(e) => shepherd_protocol::warn!("claude: could not list models: {e}"),
        }
        info
    }

    /// Delete a session's transcript (best effort): the CLI keeps one per
    /// conversation under its projects directory.
    pub async fn forget(&self, native_id: &str) {
        if let Some(path) = transcript(native_id) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    /// Start a process for a session: a new conversation, `resume` (the
    /// CLI's own session id) continued, or a copy of another conversation
    /// up to one of its entries (`copy`). The CLI makes such a copy itself,
    /// when the process gets its first message.
    pub async fn open(
        &self,
        session: SessionContext<'_>,
        resume: Option<&str>,
        copy: Option<&crate::backend::CopyOf>,
        host: Option<Arc<dyn ToolHost>>,
        sink: EventSink,
    ) -> Result<ClaudeSession, String> {
        let SessionContext { session_id, spec, cwd, secrets } = session;
        let program = self.program.as_deref().ok_or("the Claude Code CLI is not installed on this worker")?;
        if let Some(id) = resume.or(copy.map(|copy| copy.native_id.as_str()))
            && transcript(id).is_none()
        {
            return Err("the earlier Claude Code conversation is not on this machine".into());
        }
        let tools = host.as_ref().map(|h| h.tools(spec.kind)).unwrap_or_default();
        let instructions = host.as_ref().and_then(|h| h.instructions(spec.kind)).or_else(|| spec.system_prompt.clone());
        let native_id = resume.map(str::to_owned).unwrap_or_else(crate::copilot::uuid_v4);
        let origin = match (resume, copy) {
            (Some(_), _) => Origin::Resumed,
            (None, Some(copy)) => Origin::CopyOf(copy),
            (None, None) => Origin::New,
        };

        let args = launch_args(spec.kind, &native_id, origin, spec.model.as_deref(), spec.effort.as_deref(), !tools.is_empty());
        let mut env = shepherd_protocol::proxy::current().env_vars();
        // One that has secrets goes when its work is done, which its session
        // decides (`Actor::let_go`): what it left running counts there.
        let retires = secrets.is_empty();
        env.extend(secrets);
        if spec.kind == SessionKind::Orchestrator {
            // Its few tools are its whole job: declare them in full instead
            // of behind a search.
            env.push(("ENABLE_TOOL_SEARCH".into(), "false".into()));
        }
        let (proc, rx) = Proc::spawn(program, &args, &env, Path::new(cwd)).map_err(|e| format!("cannot start `{program}`: {e}"))?;
        let init = proc.request(initialize(spec.kind, &tools, instructions.as_deref()), Duration::from_secs(90)).await.map_err(|e| {
            proc.kill();
            format!("Claude Code did not start: {e}")
        })?;
        let commands = parse_commands(&init);

        let shared = Arc::new(Shared {
            proc,
            native_id,
            session_id: session_id.to_owned(),
            kind: spec.kind,
            sink,
            host,
            tools,
            commands,
            auto_approve: AtomicBool::new(spec.permission_mode == PermissionMode::Auto),
            pending: Mutex::new(Pending::default()),
            queue: Mutex::new(VecDeque::new()),
            busy: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            last_activity: Mutex::new(Instant::now()),
        });
        tokio::spawn(pump(shared.clone(), rx));
        if retires {
            tokio::spawn(retire_when_idle(Arc::downgrade(&shared)));
        }
        Ok(ClaudeSession { shared })
    }
}

impl Default for ClaudeHub {
    fn default() -> Self {
        Self::new()
    }
}

/// Where the conversation of a process comes from.
#[derive(Clone, Copy)]
enum Origin<'a> {
    New,
    /// Its own, continued.
    Resumed,
    /// Another one's, up to one of its entries, under an id of its own.
    CopyOf(&'a crate::backend::CopyOf),
}

/// The command line of a session's process. The instructions are not on
/// it: they travel in the `initialize` request.
fn launch_args(kind: SessionKind, native_id: &str, origin: Origin<'_>, model: Option<&str>, effort: Option<&str>, host_tools: bool) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let named = |flag: &str, value: &str| [flag.to_owned(), value.to_owned()];
    match origin {
        Origin::New => args.extend(named("--session-id", native_id)),
        Origin::Resumed => args.extend(named("--resume", native_id)),
        Origin::CopyOf(copy) => {
            args.extend(named("--resume", &copy.native_id));
            args.push("--fork-session".to_owned());
            args.extend(named("--session-id", native_id));
            args.extend(named("--resume-session-at", &copy.upto));
        }
    }
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    if let Some(effort) = effort.filter(|e| !e.is_empty()) {
        args.extend(["--effort".to_owned(), effort.to_owned()]);
    }
    if host_tools {
        args.extend([
            "--mcp-config".to_owned(),
            json!({"mcpServers": {MCP_SERVER: {"type": "sdk", "name": MCP_SERVER}}}).to_string(),
            "--allowedTools".to_owned(),
            format!("mcp__{MCP_SERVER}"),
        ]);
    }
    if kind == SessionKind::Orchestrator {
        // Only session-management tools: no files, no shell, and none of the
        // MCP servers the user configured for their own work.
        args.extend(["--tools".to_owned(), String::new(), "--strict-mcp-config".to_owned()]);
    }
    args
}

/// The `initialize` request: the host's MCP server and the instructions.
fn initialize(kind: SessionKind, tools: &[ToolDef], instructions: Option<&str>) -> Value {
    let mut request = json!({"subtype": "initialize", "systemPromptSnapshot": false});
    if !tools.is_empty() {
        request["sdkMcpServers"] = json!([MCP_SERVER]);
    }
    let own = instructions.map(str::trim).filter(|text| !text.is_empty());
    match kind {
        // The orchestrator gets its own prompt; its instructions already
        // carry the rule about spoken messages.
        SessionKind::Orchestrator => {
            if let Some(text) = own {
                request["systemPrompt"] = json!([text]);
            }
        }
        // A coding agent keeps Claude Code's prompt; ours is added to it.
        SessionKind::Coding => {
            let text = match own {
                Some(text) => format!("{text}\n\n{}", shepherd_protocol::voice::RULE),
                None => shepherd_protocol::voice::RULE.to_owned(),
            };
            request["appendSystemPrompt"] = json!(text);
        }
    }
    request
}

// ---- the process ---------------------------------------------------------------

type Replies = Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>;

/// One CLI process: lines in, lines out, and the control requests we wait on.
struct Proc {
    writer: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    replies: Arc<Replies>,
    next: AtomicU64,
    child: Mutex<Option<Child>>,
    /// The end of what it wrote on stderr, to explain an exit.
    stderr: Arc<Mutex<String>>,
}

impl Proc {
    /// Start the CLI. Every stdout message that is not an answer to one of
    /// our control requests arrives on the receiver, which closes when the
    /// process exits.
    fn spawn(program: &str, args: &[String], env: &[(String, String)], cwd: &Path) -> std::io::Result<(Arc<Proc>, mpsc::UnboundedReceiver<Value>)> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env_remove(crate::JOIN_KEY_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");

        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            // Dropping stdin is how the CLI learns there is nothing more.
        });

        let tail = Arc::new(Mutex::new(String::new()));
        let stderr_tail = tail.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut tail = stderr_tail.lock().unwrap();
                tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                if tail.len() > 4096 {
                    let cut = tail.len() - 2048;
                    let cut = (cut..tail.len()).find(|&i| tail.is_char_boundary(i)).unwrap_or(tail.len());
                    tail.drain(..cut);
                }
            }
        });

        let replies: Arc<Replies> = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::unbounded_channel();
        let (reader_replies, reader_tail) = (replies.clone(), tail.clone());
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_line(&mut reader).await {
                let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
                if message.get("type").and_then(Value::as_str) == Some("control_response") {
                    let response = message.get("response").cloned().unwrap_or(Value::Null);
                    let id = response.get("request_id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    if let Some(reply) = reader_replies.lock().unwrap().remove(&id) {
                        let outcome = if response.get("subtype").and_then(Value::as_str) == Some("success") {
                            Ok(response.get("response").cloned().unwrap_or(Value::Null))
                        } else {
                            Err(response.get("error").and_then(Value::as_str).unwrap_or("the request failed").to_owned())
                        };
                        let _ = reply.send(outcome);
                    }
                    continue;
                }
                if tx.send(message).is_err() {
                    break;
                }
            }
            // The process is gone: nobody will answer what is still asked.
            let why = exit_reason(&reader_tail.lock().unwrap());
            for (_, reply) in reader_replies.lock().unwrap().drain() {
                let _ = reply.send(Err(why.clone()));
            }
        });

        let proc = Proc { writer: Mutex::new(Some(writer_tx)), replies, next: AtomicU64::new(1), child: Mutex::new(Some(child)), stderr: tail };
        Ok((Arc::new(proc), rx))
    }

    fn write(&self, message: &Value) {
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        if let Some(writer) = self.writer.lock().unwrap().as_ref() {
            let _ = writer.send(line);
        }
    }

    /// Send a control request and wait for its answer.
    async fn request(&self, request: Value, limit: Duration) -> Result<Value, String> {
        let id = format!("req_{}", self.next.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.replies.lock().unwrap().insert(id.clone(), tx);
        self.write(&json!({"type": "control_request", "request_id": id, "request": request}));
        let outcome = tokio::time::timeout(limit, rx).await;
        self.replies.lock().unwrap().remove(&id);
        match outcome {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(exit_reason(&self.stderr.lock().unwrap())),
            Err(_) => Err("Claude Code did not answer in time".into()),
        }
    }

    /// Answer a control request of the CLI.
    fn respond(&self, request_id: &str, response: Value) {
        self.write(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": response}}));
    }

    fn refuse(&self, request_id: &str, error: &str) {
        self.write(&json!({"type": "control_response", "response": {"subtype": "error", "request_id": request_id, "error": error}}));
    }

    /// Close stdin, so the CLI finishes writing its transcript and exits;
    /// kill it if it has not after a few seconds.
    fn shutdown(&self) {
        self.writer.lock().unwrap().take();
        let child = self.child.lock().unwrap().take();
        if let Some(mut child) = child {
            tokio::spawn(async move {
                if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            });
        }
    }

    fn kill(&self) {
        self.writer.lock().unwrap().take();
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.start_kill();
        }
    }
}

/// Read one line, without letting a runaway line take all memory.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let (done, used) = {
            let available = match reader.fill_buf().await {
                Ok(available) => available,
                Err(_) => return None,
            };
            if available.is_empty() {
                return if line.is_empty() { None } else { Some(line) };
            }
            match available.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    if line.len() + at <= MAX_LINE {
                        line.extend_from_slice(&available[..at]);
                    }
                    (true, at + 1)
                }
                None => {
                    if line.len() + available.len() <= MAX_LINE {
                        line.extend_from_slice(available);
                    }
                    (false, available.len())
                }
            }
        };
        reader.consume(used);
        if done {
            if line.len() >= MAX_LINE {
                line.clear();
                continue;
            }
            return Some(line);
        }
    }
}

fn exit_reason(stderr: &str) -> String {
    let last = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if last.is_empty() { "the Claude Code process exited".into() } else { format!("the Claude Code process exited: {last}") }
}

/// Start the CLI only to read what `initialize` reports (models, commands).
async fn handshake(program: &str) -> Result<Value, String> {
    let args: Vec<String> = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--no-session-persistence"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let env = shepherd_protocol::proxy::current().env_vars();
    let cwd = std::env::temp_dir();
    let (proc, _rx) = Proc::spawn(program, &args, &env, &cwd).map_err(|e| e.to_string())?;
    let init = proc.request(json!({"subtype": "initialize"}), Duration::from_secs(60)).await;
    proc.kill();
    init
}

// ---- a session ----------------------------------------------------------------

/// A question of the agent (`AskUserQuestion`), asked one question at a time.
struct Question {
    request_id: String,
    input: Value,
    index: usize,
    answers: Map<String, Value>,
}

#[derive(Default)]
struct Pending {
    /// Permission request id -> the tool's input, to allow it unchanged.
    permissions: HashMap<String, Value>,
    /// Our question id -> the question.
    questions: HashMap<String, Question>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.permissions.is_empty() && self.questions.is_empty()
    }
}

struct Shared {
    proc: Arc<Proc>,
    native_id: String,
    session_id: String,
    kind: SessionKind,
    sink: EventSink,
    host: Option<Arc<dyn ToolHost>>,
    tools: Vec<ToolDef>,
    commands: Vec<CommandInfo>,
    auto_approve: AtomicBool,
    pending: Mutex<Pending>,
    /// Messages to send once the running turn is over, with their pictures.
    queue: Mutex<VecDeque<(String, Vec<Picture>)>>,
    /// A turn is running.
    busy: AtomicBool,
    /// The running turn was stopped on purpose: its end is not a failure.
    interrupted: AtomicBool,
    /// Released on purpose: the end of its output is not a failure.
    closed: AtomicBool,
    last_activity: Mutex<Instant>,
}

/// The content of a user message: its text, or — with pictures — the
/// pictures and then the text, as blocks.
fn user_content(text: &str, pictures: &[Picture]) -> Value {
    if pictures.is_empty() {
        return json!(text);
    }
    let mut blocks: Vec<Value> =
        pictures.iter().map(|picture| json!({"type": "image", "source": {"type": "base64", "media_type": picture.mime, "data": picture.base64()}})).collect();
    if !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    blocks.into()
}

/// A message as the CLI reads it from its input.
fn user_line(id: Option<&str>, text: &str, pictures: &[Picture]) -> Value {
    let mut line = json!({"type": "user", "message": {"role": "user", "content": user_content(text, pictures)}, "parent_tool_use_id": null, "session_id": ""});
    if let Some(id) = id.filter(|id| is_uuid(id)) {
        line["uuid"] = json!(id);
    }
    line
}

impl Shared {
    fn emit(&self, event: BackendEvent) {
        let _ = self.sink.send(event);
    }

    fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    /// `id`: the name the CLI files the message under in its transcript
    /// (its `uuid`), which is how it is found there again.
    fn user_message(&self, id: Option<&str>, text: &str, pictures: &[Picture]) {
        self.touch();
        self.busy.store(true, Ordering::SeqCst);
        self.proc.write(&user_line(id, text, pictures));
    }

    fn command_allowed(&self, name: &str) -> bool {
        match self.kind {
            SessionKind::Orchestrator => ORCHESTRATOR_COMMANDS.contains(&name),
            SessionKind::Coding => !TERMINAL_COMMANDS.contains(&name) && !ROAMING_COMMANDS.contains(&name),
        }
    }

    /// A turn ended: start the next queued message, or report the session idle.
    /// Called where the CLI's output is read, in its order: a request of the
    /// next turn can then never be taken for one of this turn.
    fn turn_ended(&self, failure: Option<String>) {
        self.touch();
        // However it ended (finished, failed, stopped), the turn took its
        // requests with it: nothing of it is waited for any more.
        *self.pending.lock().unwrap() = Pending::default();
        if let Some(message) = failure {
            self.queue.lock().unwrap().clear();
            self.busy.store(false, Ordering::SeqCst);
            self.emit(BackendEvent::Persist { kind: kind::ERROR, data: json!({"message": message}) });
            self.emit(BackendEvent::State(SessionState::Error, Some(message)));
            return;
        }
        let next = self.queue.lock().unwrap().pop_front();
        match next {
            Some((text, pictures)) => self.user_message(None, &text, &pictures),
            None => {
                self.busy.store(false, Ordering::SeqCst);
                self.emit(BackendEvent::State(SessionState::Idle, None));
            }
        }
    }
}

pub struct ClaudeSession {
    shared: Arc<Shared>,
}

impl ClaudeSession {
    pub fn native_id(&self) -> &str {
        &self.shared.native_id
    }

    pub async fn send(&self, id: Option<&str>, text: &str, mode: Delivery, pictures: Vec<Picture>) -> Result<(), String> {
        let shared = &self.shared;
        if shared.busy.load(Ordering::SeqCst) && mode == Delivery::Enqueue {
            // The CLI would fold a message into the running turn; a queued
            // one waits for that turn to end.
            shared.queue.lock().unwrap().push_back((text.to_owned(), pictures));
            return Ok(());
        }
        shared.user_message(id, text, &pictures);
        Ok(())
    }

    pub async fn abort(&self) -> Result<(), String> {
        self.shared.queue.lock().unwrap().clear();
        if !self.shared.busy.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.shared.interrupted.store(true, Ordering::SeqCst);
        if self.shared.proc.request(json!({"subtype": "interrupt"}), crate::backend::STOP_WITHIN).await.is_ok() {
            return Ok(());
        }
        // No answer: the process is ended. The conversation is in the CLI's
        // transcript, so the next message resumes it in a new process.
        let how = "Claude Code did not answer and was ended";
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.proc.kill();
        self.shared.interrupted.store(false, Ordering::SeqCst);
        self.shared.busy.store(false, Ordering::SeqCst);
        *self.shared.pending.lock().unwrap() = Pending::default();
        self.shared.emit(BackendEvent::Persist {
            kind: kind::INFO,
            data: json!({"sub": "abort", "text": format!("Stopped: {how}. The next message starts it again.")}),
        });
        self.shared.emit(BackendEvent::State(SessionState::Idle, None));
        self.shared.emit(BackendEvent::Detached(how.to_owned()));
        Ok(())
    }

    pub fn commands(&self) -> Vec<CommandInfo> {
        self.shared.commands.iter().filter(|c| self.shared.command_allowed(&c.name)).cloned().collect()
    }

    /// Run a slash command: it is a message that starts with the command.
    /// What it produces arrives as events.
    pub fn command(&self, name: &str, input: &str) -> Result<(), String> {
        let name = name.trim_start_matches('/').to_lowercase();
        if !self.shared.command_allowed(&name) {
            return Err(format!("/{name} is not available in this session"));
        }
        let text = if input.trim().is_empty() { format!("/{name}") } else { format!("/{name} {}", input.trim()) };
        if self.shared.busy.load(Ordering::SeqCst) {
            self.shared.queue.lock().unwrap().push_back((text, Vec::new()));
        } else {
            self.shared.emit(BackendEvent::State(SessionState::Running, None));
            self.shared.user_message(None, &text, &[]);
        }
        Ok(())
    }

    /// Answer a side question: the CLI answers it from the conversation as
    /// it stands, without tools and without adding it to the conversation.
    pub fn aside(&self, id: &str, question: &str) -> Result<(), String> {
        let (shared, id, question) = (self.shared.clone(), id.to_owned(), question.to_owned());
        tokio::spawn(async move {
            let answer = shared.proc.request(json!({"subtype": "side_question", "question": question}), ASIDE_LIMIT).await;
            let data = match answer {
                Ok(reply) => match reply.get("response").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
                    Some(text) => json!({"id": id, "text": text}),
                    None => json!({"id": id, "error": "the agent gave no answer"}),
                },
                Err(error) => json!({"id": id, "error": error}),
            };
            shared.emit(BackendEvent::Persist { kind: kind::ASIDE_DONE, data });
        });
        Ok(())
    }

    pub async fn set_model(&self, model: &str, effort: Option<&str>) -> Result<(), String> {
        let proc = &self.shared.proc;
        proc.request(json!({"subtype": "set_model", "model": model}), Duration::from_secs(30)).await?;
        if let Some(effort) = effort.filter(|e| !e.is_empty()) {
            proc.request(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}}), Duration::from_secs(30)).await?;
        }
        Ok(())
    }

    pub fn set_auto_approve(&self, auto: bool) {
        self.shared.auto_approve.store(auto, Ordering::SeqCst);
    }

    pub fn is_waiting(&self) -> bool {
        !self.shared.pending.lock().unwrap().is_empty()
    }

    pub async fn permission(&self, request_id: &str, allow: bool, _by: &str) -> Result<(), String> {
        let input = self.shared.pending.lock().unwrap().permissions.remove(request_id).ok_or("that permission request is no longer pending")?;
        self.shared.touch();
        self.shared.proc.respond(request_id, decision(allow, input));
        Ok(())
    }

    pub async fn answer(&self, question_id: &str, answer: &str) -> Result<(), String> {
        let mut question = self.shared.pending.lock().unwrap().questions.remove(question_id).ok_or("that question is no longer pending")?;
        self.shared.touch();
        let asked = question_text(&question.input, question.index).unwrap_or_default();
        question.answers.insert(asked, json!(answer));
        question.index += 1;
        // The next part, or — all answered — the tool runs with the answers.
        let _ = ask(&self.shared, question);
        Ok(())
    }

    /// End the process. The conversation stays in the CLI's transcript, so
    /// it can be resumed later.
    pub async fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.proc.shutdown();
    }
}

impl Drop for ClaudeSession {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.proc.shutdown();
    }
}

fn decision(allow: bool, input: Value) -> Value {
    if allow { json!({"behavior": "allow", "updatedInput": input}) } else { json!({"behavior": "deny", "message": "The user denied this."}) }
}

/// End a process that has had nothing to do for a while; the next message
/// resumes the conversation in a new one.
async fn retire_when_idle(shared: std::sync::Weak<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Some(shared) = shared.upgrade() else { return };
        if shared.closed.load(Ordering::SeqCst) {
            return;
        }
        let quiet = shared.last_activity.lock().unwrap().elapsed() >= IDLE_LIMIT;
        if quiet && !shared.busy.load(Ordering::SeqCst) && shared.pending.lock().unwrap().is_empty() {
            shepherd_protocol::debug!("claude: ending the idle process of {}", shared.session_id);
            shared.proc.shutdown();
            return;
        }
    }
}

/// Translate the CLI's output for one session until it ends.
async fn pump(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Value>) {
    let mut mapper = Mapper::default();
    while let Some(message) = rx.recv().await {
        match message.get("type").and_then(Value::as_str).unwrap_or_default() {
            "control_request" => on_request(&shared, &message),
            "control_cancel_request" => on_cancelled(&shared, &message),
            "result" => {
                for event in mapper.map(&message) {
                    shared.emit(event);
                }
                let failure = result_failure(&message);
                if shared.interrupted.swap(false, Ordering::SeqCst) {
                    shared.emit(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "abort", "text": "Stopped"}) });
                    shared.turn_ended(None);
                } else {
                    shared.turn_ended(failure);
                }
            }
            _ => {
                for event in mapper.map(&message) {
                    shared.emit(event);
                }
            }
        }
    }
    // Answers that will never come are not waited for.
    shared.pending.lock().unwrap().permissions.clear();
    shared.pending.lock().unwrap().questions.clear();
    if !shared.closed.load(Ordering::SeqCst) {
        shared.emit(BackendEvent::Detached(exit_reason(&shared.proc.stderr.lock().unwrap())));
    }
}

/// How a turn failed, if it did.
fn result_failure(message: &Value) -> Option<String> {
    let failed =
        message.get("is_error").and_then(Value::as_bool).unwrap_or(false) || message.get("subtype").and_then(Value::as_str).is_some_and(|s| s != "success");
    if !failed {
        return None;
    }
    let text = message
        .get("result")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| message.get("errors").and_then(Value::as_array).and_then(|e| e.first()).and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| message.get("subtype").and_then(Value::as_str).unwrap_or("the turn failed").replace('_', " "));
    Some(text)
}

fn on_request(shared: &Arc<Shared>, message: &Value) {
    let Some(request_id) = message.get("request_id").and_then(Value::as_str).map(str::to_owned) else { return };
    let request = message.get("request").cloned().unwrap_or(Value::Null);
    match request.get("subtype").and_then(Value::as_str).unwrap_or_default() {
        "can_use_tool" => on_permission(shared, &request_id, &request),
        "mcp_message" => {
            let shared = shared.clone();
            tokio::spawn(async move {
                let reply = mcp(&shared, request.get("server_name").and_then(Value::as_str), request.get("message").unwrap_or(&Value::Null)).await;
                shared.proc.respond(&request_id, json!({"mcp_response": reply}));
            });
        }
        other => shared.proc.refuse(&request_id, &format!("{other} is not supported by this host")),
    }
}

/// The host's tools, as an MCP server over the control channel.
async fn mcp(shared: &Shared, server: Option<&str>, message: &Value) -> Value {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    let error = |code: i64, text: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": text}});
    if server != Some(MCP_SERVER) {
        return error(-32601, "unknown server");
    }
    if id.is_none() {
        // A notification: nothing to answer, but the request wants a reply.
        return json!({"jsonrpc": "2.0", "result": {}});
    }
    match method {
        "initialize" => {
            let version = message.pointer("/params/protocolVersion").cloned().unwrap_or_else(|| json!("2025-06-18"));
            reply(json!({"protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": {"name": MCP_SERVER, "version": env!("CARGO_PKG_VERSION")}}))
        }
        "tools/list" => reply(json!({
            "tools": shared.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.parameters})).collect::<Vec<_>>(),
        })),
        "tools/call" => {
            let name = message.pointer("/params/name").and_then(Value::as_str).unwrap_or_default().to_owned();
            let args = message.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
            shared.touch();
            let result = match shared.host.as_ref().filter(|_| shared.tools.iter().any(|t| t.name == name)) {
                Some(host) => host.call(shared.session_id.clone(), name, args).await,
                None => ToolResult::err("this worker does not provide that tool"),
            };
            reply(json!({"content": [{"type": "text", "text": result.text}], "isError": !result.ok}))
        }
        "ping" => reply(json!({})),
        _ => error(-32601, "method not found"),
    }
}

/// The CLI withdrew a request before it was answered: its turn was stopped,
/// or its tool call dropped. The agent no longer waits for it, so the
/// session does not either; an approval nobody gave has expired.
fn on_cancelled(shared: &Shared, message: &Value) {
    let Some(request_id) = message.get("request_id").and_then(Value::as_str) else { return };
    let mut pending = shared.pending.lock().unwrap();
    pending.questions.retain(|_, question| question.request_id != request_id);
    if pending.permissions.remove(request_id).is_some() {
        drop(pending);
        shared.emit(BackendEvent::Persist { kind: kind::PERMISSION_DONE, data: json!({"id": request_id, "allow": false, "by": "agent", "expired": true}) });
    }
}

fn on_permission(shared: &Arc<Shared>, request_id: &str, request: &Value) {
    let tool = request.get("tool_name").and_then(Value::as_str).unwrap_or_default();
    let input = request.get("input").cloned().unwrap_or_else(|| json!({}));
    shared.touch();
    if tool == "AskUserQuestion" {
        let question = Question { request_id: request_id.to_owned(), input, index: 0, answers: Map::new() };
        if let Some(question) = ask(shared, question) {
            // Nothing could be asked: let the tool run without answers.
            shared.proc.respond(&question.request_id, decision(true, question.input));
        }
        return;
    }
    if tool.starts_with(HOST_TOOL_PREFIX) || shared.auto_approve.load(Ordering::SeqCst) {
        shared.proc.respond(request_id, decision(true, input));
        return;
    }
    let (category, title, detail) = describe_permission(tool, &input, request.get("description").and_then(Value::as_str));
    shared.pending.lock().unwrap().permissions.insert(request_id.to_owned(), input);
    shared.emit(BackendEvent::Persist {
        kind: kind::PERMISSION,
        data: json!({"id": request_id, "kind": category, "title": title, "detail": detail, "tool_id": request.get("tool_use_id")}),
    });
    shared.emit(BackendEvent::State(SessionState::Waiting, Some("permission".into())));
}

fn question_text(input: &Value, index: usize) -> Option<String> {
    input.get("questions")?.as_array()?.get(index)?.get("question")?.as_str().map(str::to_owned)
}

/// Put the question's next part to the user. When every part is answered
/// the tool is allowed with the answers; returns the question when it has
/// nothing (more) to ask and was not answered here.
fn ask(shared: &Shared, question: Question) -> Option<Question> {
    let entry = question.input.get("questions").and_then(Value::as_array).and_then(|list| list.get(question.index)).cloned();
    let Some(entry) = entry else {
        if question.answers.is_empty() {
            return Some(question);
        }
        let mut input = question.input;
        input["answers"] = Value::Object(question.answers);
        shared.proc.respond(&question.request_id, json!({"behavior": "allow", "updatedInput": input}));
        return None;
    };
    let id = shepherd_protocol::enc::new_id("q");
    let choices: Vec<String> = entry
        .get("options")
        .and_then(Value::as_array)
        .map(|options| options.iter().filter_map(|o| o.get("label").or(Some(o)).and_then(Value::as_str).map(str::to_owned)).collect())
        .unwrap_or_default();
    let text = entry.get("question").and_then(Value::as_str).unwrap_or("The agent has a question.").to_owned();
    shared.pending.lock().unwrap().questions.insert(id.clone(), question);
    shared.emit(BackendEvent::Persist { kind: kind::QUESTION, data: json!({"id": id, "question": text, "choices": choices, "freeform": true}) });
    shared.emit(BackendEvent::State(SessionState::Waiting, Some("question".into())));
    None
}

/// The kind of a request, a one-line title and the text a person needs to
/// judge it.
fn describe_permission(tool: &str, input: &Value, description: Option<&str>) -> (&'static str, String, String) {
    let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let said = description.map(str::to_owned).filter(|d| !d.trim().is_empty());
    match tool {
        "Bash" => ("shell", said.unwrap_or_else(|| non_empty(text("description"), "Run a shell command")), text("command")),
        "Edit" | "MultiEdit" => {
            let detail = match tool {
                "Edit" => format!("- {}\n+ {}", text("old_string"), text("new_string")),
                _ => input.get("edits").map(|e| serde_json::to_string_pretty(e).unwrap_or_default()).unwrap_or_default(),
            };
            ("write", format!("Edit {}", text("file_path")), truncate(&detail, 16 * 1024))
        }
        "Write" => ("write", format!("Write {}", text("file_path")), truncate(&text("content"), 16 * 1024)),
        "NotebookEdit" => ("write", format!("Edit {}", text("notebook_path")), truncate(&text("new_source"), 16 * 1024)),
        "Read" | "Grep" | "Glob" | "LS" => {
            ("read", format!("{tool} {}", non_empty(text("file_path"), &non_empty(text("path"), &text("pattern")))), said.unwrap_or_default())
        }
        "WebFetch" => ("url", "Fetch a URL".into(), text("url")),
        "WebSearch" => ("url", "Search the web".into(), text("query")),
        _ if tool.starts_with("mcp__") => {
            let mut parts = tool.splitn(3, "__").skip(1);
            let (server, name) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
            ("mcp", format!("Call {server} / {name}"), input.to_string())
        }
        _ => ("tool", said.unwrap_or_else(|| format!("Allow {tool}")), truncate(&input.to_string(), 16 * 1024)),
    }
}

fn non_empty(text: String, fallback: &str) -> String {
    if text.trim().is_empty() { fallback.to_owned() } else { text }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    // Keep the head and the tail: errors usually sit at the end.
    let mut head = max * 2 / 3;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - max / 3;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n… [{} bytes omitted] …\n{}", &text[..head], tail - head, &text[tail..])
}

// ---- mapping the conversation ----------------------------------------------------

/// Turns the CLI's messages into backend-neutral events. Keeps the little
/// state that needs: which block of which model message comes next, the
/// model behind each message, and the context window.
#[derive(Default)]
pub struct Mapper {
    /// Blocks of each model message seen so far, to give every block its
    /// own id (the streamed text and the stored message must match).
    blocks: HashMap<String, usize>,
    /// The model message being streamed and its model.
    streaming: Option<(String, String)>,
    context_window: Option<u64>,
}

impl Mapper {
    pub fn map(&mut self, message: &Value) -> Vec<BackendEvent> {
        let mut out = Vec::new();
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        match message.get("type").and_then(Value::as_str).unwrap_or_default() {
            "stream_event" => self.stream_event(message, &mut out),
            "assistant" => {
                // What a sub-agent says stays with the sub-agent.
                if !message.get("parent_tool_use_id").is_none_or(Value::is_null) {
                    return out;
                }
                let msg = message.get("message").cloned().unwrap_or(Value::Null);
                let id = text(&msg, "id");
                let model = msg.get("model").cloned();
                for block in msg.get("content").and_then(Value::as_array).into_iter().flatten() {
                    let index = self.blocks.entry(id.clone()).or_insert(0);
                    let block_id = format!("{id}:{index}");
                    *index += 1;
                    match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                        "text" if !text(block, "text").trim().is_empty() => out
                            .push(BackendEvent::Persist { kind: kind::ASSISTANT, data: json!({"id": block_id, "text": text(block, "text"), "model": model}) }),
                        "thinking" if !text(block, "thinking").trim().is_empty() => {
                            out.push(BackendEvent::Persist { kind: kind::REASONING, data: json!({"id": block_id, "text": text(block, "thinking")}) })
                        }
                        "tool_use" => {
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            let name = text(block, "name");
                            let intent = input.get("description").and_then(Value::as_str).map(str::to_owned);
                            out.push(BackendEvent::Persist {
                                kind: kind::TOOL_START,
                                data: json!({"id": text(block, "id"), "name": short_tool_name(&name), "title": Value::Null, "intent": intent, "args": input}),
                            });
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                let content = message.pointer("/message/content").cloned().unwrap_or(Value::Null);
                match content {
                    Value::String(said) => {
                        if let Some(output) = local_command_output(&said) {
                            out.push(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "command", "text": output}) });
                        }
                    }
                    Value::Array(blocks) => {
                        let own = message.get("parent_tool_use_id").is_none_or(Value::is_null);
                        for block in blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
                            let content = block.get("content").unwrap_or(&Value::Null);
                            let output = result_text(content);
                            let failed = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let mut data = json!({
                                "id": text(block, "tool_use_id"),
                                "ok": !failed,
                                "output": truncate(&output, MAX_TOOL_OUTPUT),
                                "error": if failed { Some(truncate(&output, 4096)) } else { None },
                            });
                            // What the agent was shown: a picture it read, a screenshot a tool
                            // took. What a sub-agent was shown stays with it, as what it says does.
                            let images = if own { pictures(content) } else { Vec::new() };
                            if !images.is_empty() {
                                data["images"] = images.into();
                            }
                            out.push(BackendEvent::Persist { kind: kind::TOOL_END, data });
                        }
                    }
                    _ => {}
                }
            }
            "system" => match message.get("subtype").and_then(Value::as_str).unwrap_or_default() {
                "compact_boundary" => {
                    out.push(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "compaction", "text": "Conversation compacted"}) })
                }
                "status" if text(message, "status") == "compacting" => {
                    out.push(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "compaction", "text": "Compacting the conversation…"}) })
                }
                "thinking_tokens" => out.push(BackendEvent::Live { kind: kind::INTENT, data: json!({"text": "Thinking"}) }),
                "api_retry" => out.push(BackendEvent::Persist {
                    kind: kind::INFO,
                    data: json!({"sub": "warning", "text": non_empty(text(message, "error"), "The model service did not answer; trying again")}),
                }),
                "local_command" => {
                    let output = local_command_output(&text(message, "content")).unwrap_or_else(|| text(message, "content"));
                    if !output.trim().is_empty() {
                        out.push(BackendEvent::Persist { kind: kind::INFO, data: json!({"sub": "command", "text": output}) });
                    }
                }
                "model_fallback" | "model_refusal_fallback" => out.push(BackendEvent::Persist {
                    kind: kind::MODEL,
                    data: json!({"model": message.get("fallback_model").or_else(|| message.get("model")), "reason": message.get("subtype")}),
                }),
                _ => {}
            },
            "result" => {
                if let Some(usage) = message.get("modelUsage").and_then(Value::as_object) {
                    let window = usage.values().filter_map(|m| m.get("contextWindow").and_then(Value::as_u64)).max();
                    if window.is_some() {
                        self.context_window = window;
                    }
                }
                if let Some(usd) = message.get("total_cost_usd").and_then(Value::as_f64) {
                    out.push(BackendEvent::Persist { kind: kind::COST, data: json!({"usd": usd}) });
                }
            }
            _ => {}
        }
        out
    }

    fn stream_event(&mut self, message: &Value, out: &mut Vec<BackendEvent>) {
        if !message.get("parent_tool_use_id").is_none_or(Value::is_null) {
            return;
        }
        let Some(event) = message.get("event") else { return };
        let id = message.get("api_message_id").and_then(Value::as_str).unwrap_or_default();
        let n = |v: Option<&Value>, key: &str| v.and_then(|u| u.get(key)).and_then(Value::as_u64).unwrap_or(0);
        match event.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message_start" => {
                let msg = event.get("message");
                let model = msg.and_then(|m| m.get("model")).and_then(Value::as_str).unwrap_or_default().to_owned();
                self.streaming = Some((msg.and_then(|m| m.get("id")).and_then(Value::as_str).unwrap_or(id).to_owned(), model));
                let usage = msg.and_then(|m| m.get("usage"));
                let tokens = n(usage, "input_tokens") + n(usage, "cache_read_input_tokens") + n(usage, "cache_creation_input_tokens");
                out.push(BackendEvent::Live { kind: kind::CONTEXT, data: json!({"tokens": tokens, "limit": self.context_window}) });
            }
            "content_block_delta" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let delta = event.get("delta");
                let piece = |key: &str| delta.and_then(|d| d.get(key)).and_then(Value::as_str).unwrap_or_default().to_owned();
                match delta.and_then(|d| d.get("type")).and_then(Value::as_str).unwrap_or_default() {
                    "text_delta" => {
                        out.push(BackendEvent::Live { kind: kind::ASSISTANT_DELTA, data: json!({"id": format!("{id}:{index}"), "text": piece("text")}) })
                    }
                    "thinking_delta" if !piece("thinking").is_empty() => {
                        out.push(BackendEvent::Live { kind: kind::REASONING_DELTA, data: json!({"id": format!("{id}:{index}"), "text": piece("thinking")}) })
                    }
                    _ => {}
                }
            }
            // The usage of a model call is complete when its message ends.
            "message_delta" => {
                let usage = event.get("usage");
                let model = self.streaming.as_ref().map(|(_, model)| model.clone()).unwrap_or_default();
                out.push(BackendEvent::Persist {
                    kind: kind::USAGE,
                    data: json!({
                        "model": model,
                        "input": n(usage, "input_tokens"),
                        "output": n(usage, "output_tokens"),
                        "cache_read": n(usage, "cache_read_input_tokens"),
                        "cache_write": n(usage, "cache_creation_input_tokens"),
                        "reasoning": n(usage.and_then(|u| u.get("output_tokens_details")), "thinking_tokens"),
                    }),
                });
            }
            _ => {}
        }
    }
}

/// `mcp__shepherd__list_sessions` is `list_sessions` to a reader.
fn short_tool_name(name: &str) -> &str {
    name.strip_prefix(HOST_TOOL_PREFIX).unwrap_or(name)
}

/// The text of a tool result: a string, or a list of blocks.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image") => Some("[image]".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The pictures among the blocks of a message or of a tool's result, as the
/// session actor takes them (`{mime, data}`, see `session::take_pictures`).
fn pictures(content: &Value) -> Vec<Value> {
    let blocks = content.as_array().into_iter().flatten();
    blocks
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
        .filter_map(|block| block.get("source").filter(|source| source.get("type").and_then(Value::as_str) == Some("base64")))
        .map(|source| json!({"mime": source.get("media_type"), "data": source.get("data")}))
        .collect()
}

/// What a local slash command printed, from the tags the CLI wraps it in.
fn local_command_output(text: &str) -> Option<String> {
    for tag in ["local-command-stdout", "local-command-stderr"] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        if let Some(start) = text.find(&open) {
            let rest = &text[start + open.len()..];
            let inner = rest.find(&close).map(|end| &rest[..end]).unwrap_or(rest);
            return Some(strip_ansi(inner).trim().to_owned()).filter(|t| !t.is_empty());
        }
    }
    None
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.peek() == Some(&'[') {
            chars.next();
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        }
    }
    out
}

fn parse_models(init: &Value) -> Vec<ModelInfo> {
    let Some(models) = init.get("models").and_then(Value::as_array) else { return Vec::new() };
    models
        .iter()
        .filter_map(|m| {
            let id = m.get("value")?.as_str()?.to_owned();
            let efforts = m
                .get("supportedEffortLevels")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|e| e.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let name = m.get("displayName").and_then(Value::as_str).unwrap_or(&id).to_owned();
            Some(ModelInfo { id, name, efforts, ..Default::default() })
        })
        .take(64)
        .collect()
}

fn parse_commands(init: &Value) -> Vec<CommandInfo> {
    let Some(commands) = init.get("commands").and_then(Value::as_array) else { return Vec::new() };
    commands
        .iter()
        .filter_map(|c| {
            let name = c.get("name")?.as_str()?.to_owned();
            // Our own runtime's internals are not commands for people.
            if name.starts_with("__") {
                return None;
            }
            Some(CommandInfo {
                description: c.get("description").and_then(Value::as_str).unwrap_or_default().chars().take(300).collect(),
                hint: c.get("argumentHint").and_then(Value::as_str).filter(|h| !h.is_empty()).map(str::to_owned),
                while_busy: false,
                name,
            })
        })
        .take(500)
        .collect()
}

/// Where the CLI keeps its configuration (`CLAUDE_CONFIG_DIR`, else `~/.claude`).
fn config_dir() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"),
    }
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36 && id.chars().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// The transcript of a conversation: `<config>/projects/<project>/<id>.jsonl`.
fn transcript(native_id: &str) -> Option<PathBuf> {
    // The id becomes part of a path: it must be exactly an id.
    if !is_uuid(native_id) {
        return None;
    }
    let file = format!("{native_id}.jsonl");
    std::fs::read_dir(config_dir().join("projects")).ok()?.flatten().map(|project| project.path().join(&file)).find(|path| path.is_file())
}

// ---- conversations kept by the CLI (see `crate::external`) ------------------------

/// The CLI names a project's directory after its path, with every character
/// but letters and digits made a `-`.
fn project_dir_name(path: &Path) -> String {
    path.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The transcript of a conversation that runs in `cwd`; found by search when
/// it is not where that directory's name says (a very long path).
pub(crate) fn transcript_in(native_id: &str, cwd: &Path, search: bool) -> Option<PathBuf> {
    if !is_uuid(native_id) {
        return None;
    }
    let path = config_dir().join("projects").join(project_dir_name(cwd)).join(format!("{native_id}.jsonl"));
    if path.is_file() {
        Some(path)
    } else if search {
        transcript(native_id)
    } else {
        None
    }
}

/// The entry a copy of a conversation has to end with, so that it ends just
/// above the message named `name` (the `uuid` of its entry): the entry that
/// message follows. `None`: nothing came before it.
pub(crate) fn fork_point(native_id: &str, cwd: &Path, name: &str) -> Result<Option<String>, String> {
    let path = transcript_in(native_id, cwd, true).ok_or("Claude Code no longer has this conversation on this machine")?;
    fork_point_in(&path, name)
}

fn fork_point_in(path: &Path, name: &str) -> Result<Option<String>, String> {
    let mut found = None;
    crate::external::scan(path, name, |entry| {
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        if text("type") == Some("user") && text("uuid") == Some(name) {
            found = Some(text("parentUuid").filter(|id| is_uuid(id)).map(str::to_owned));
        }
        found.is_some()
    })
    .map_err(|e| format!("Claude Code's record of the conversation cannot be read: {e}"))?;
    found.ok_or_else(|| crate::session::NOT_REMEMBERED.to_owned())
}

/// What the CLI counts a conversation to have cost, as a `cost` event says
/// it: it writes that down when a process ends (`cost-state`), and a
/// process that continues the conversation — or a copy of it — goes on
/// counting from there.
pub(crate) fn counted(native_id: &str, cwd: &Path) -> Value {
    transcript_in(native_id, cwd, true).map_or(Value::Null, |path| counted_in(&path))
}

fn counted_in(path: &Path) -> Value {
    let mut last = Value::Null;
    let _ = crate::external::scan(path, "cost-state", |entry| {
        if entry.get("type").and_then(Value::as_str) == Some("cost-state") {
            last = json!({"usd": entry.get("totalCostUSD")});
        }
        false
    });
    last
}

/// Conversations of projects at or below `roots`: `(id, transcript)`. A
/// directory name only says where a project may be; [`describe`] reads
/// where it is.
pub(crate) fn conversations(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let prefixes: Vec<String> = roots.iter().map(|root| project_dir_name(root)).collect();
    let Ok(projects) = std::fs::read_dir(config_dir().join("projects")) else { return Vec::new() };
    let mut found = Vec::new();
    for project in projects.flatten() {
        let name = project.file_name().to_string_lossy().into_owned();
        if !prefixes.iter().any(|prefix| name.starts_with(prefix.as_str())) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(project.path()) else { continue };
        for file in files.flatten() {
            let file_name = file.file_name().to_string_lossy().into_owned();
            if let Some(id) = file_name.strip_suffix(".jsonl").filter(|id| is_uuid(id)) {
                found.push((id.to_owned(), file.path()));
            }
        }
    }
    found
}

/// Where a conversation runs, what it is about and when it began, from the
/// start of its transcript. `None` when nothing was said in it yet.
pub(crate) fn describe(native_id: &str, path: &Path) -> Option<shepherd_protocol::FoundConversation> {
    let mut found = shepherd_protocol::FoundConversation { backend: "claude".into(), native_id: native_id.to_owned(), ..Default::default() };
    let mut said = false;
    let mut answered = String::new();
    let mut named = String::new();
    crate::external::head(path, |entry| {
        let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        if found.cwd.is_empty() && !text("cwd").is_empty() {
            found.cwd = text("cwd");
        }
        if found.created_at == 0 {
            found.created_at = crate::external::parse_time(&text("timestamp")).unwrap_or(0);
        }
        match text("type").as_str() {
            "custom-title" if !text("customTitle").trim().is_empty() => named = text("customTitle"),
            "ai-title" if named.is_empty() => named = text("aiTitle"),
            "user" | "attachment" | "assistant" if !said => {
                let mut events = Vec::new();
                Importer::default().entry(entry, &mut events);
                for event in events {
                    let text = event.data["text"].as_str().unwrap_or_default();
                    if event.kind == kind::USER {
                        said = true;
                        found.title = text.to_owned();
                        break;
                    } else if event.kind == kind::ASSISTANT && answered.is_empty() {
                        answered = text.to_owned();
                    }
                }
            }
            _ => {}
        }
        said
    });
    // Its beginning may be gone (compacted): then the agent's first words
    // say what it is about.
    if !said {
        found.title = answered.clone();
    }
    if !named.trim().is_empty() {
        found.title = named;
    }
    ((said || !answered.is_empty()) && !found.cwd.is_empty()).then_some(found)
}

/// Processes that have the conversation open: the CLI records each running
/// process in `<config>/sessions/<pid>.json`, with its conversation and the
/// time it started (so a reused pid does not count).
pub(crate) fn holders(native_id: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(config_dir().join("sessions")) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|e| {
            // These files are small; anything else is not one of them.
            if e.metadata().ok()?.len() > 64 * 1024 {
                return None;
            }
            let record: Value = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            let pid = u32::try_from(record.get("pid")?.as_u64()?).ok()?;
            if record.get("sessionId").and_then(Value::as_str) != Some(native_id) || !crate::external::running(pid) {
                return None;
            }
            match record.get("procStart").and_then(Value::as_str) {
                Some(start) if crate::external::start_ticks(pid).is_some_and(|ticks| ticks.to_string() != start) => None,
                _ => Some(pid),
            }
        })
        .collect()
}

/// The text inside `<tag>…</tag>`.
fn tag_text(text: &str, tag: &str) -> Option<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim().to_owned())
}

/// What a person typed, from the tags the CLI wraps commands and shell
/// escapes in: `/name args` or `!command`.
fn typed_command(text: &str) -> Option<String> {
    if let Some(name) = tag_text(text, "command-name") {
        let args = tag_text(text, "command-args").unwrap_or_default();
        let name = format!("/{}", name.trim_start_matches('/'));
        return Some(if args.is_empty() { name } else { format!("{name} {args}") });
    }
    tag_text(text, "bash-input").map(|command| format!("!{command}"))
}

/// The text of a message's content: a string, or the text among its blocks.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text")?.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Something a person typed in the terminal.
fn typed(text: String, command: bool, ts: i64) -> crate::external::Imported {
    let mut data = json!({"text": text, "source": "terminal", "mode": Delivery::Enqueue});
    if command {
        data["command"] = json!(true);
    }
    crate::external::Imported { ts, kind: kind::USER, data }
}

/// What a message in the person's place says: their words, or what the CLI
/// put there itself.
fn spoken(said: &str, ts: i64) -> Option<crate::external::Imported> {
    let note = |sub: &str, text: String| crate::external::Imported { ts, kind: kind::INFO, data: json!({"sub": sub, "text": text}) };
    let trimmed = said.trim();
    if trimmed.is_empty() || trimmed.starts_with("<local-command-caveat>") {
        None
    } else if let Some(command) = typed_command(said) {
        Some(typed(command, true, ts))
    } else if trimmed.starts_with("<task-notification>") {
        // The CLI telling its agent that a background task ended.
        Some(note("notification", tag_text(said, "summary").unwrap_or_else(|| "A background task ended".into())))
    } else if trimmed.starts_with("[Request interrupted by user") {
        Some(note("abort", "Stopped".into()))
    } else if let Some(output) = local_command_output(said).or_else(|| shell_output(said)) {
        Some(note("command", output))
    } else {
        Some(typed(said.to_owned(), false, ts))
    }
}

/// Imports a transcript: `<config>/projects/<project>/<id>.jsonl`, one entry
/// per line. Model messages are split into one entry per block, each with
/// the usage of the whole message, so usage is counted once per message.
#[derive(Default)]
pub struct Importer {
    mapper: Mapper,
    /// The model message being read: its id, time, model and usage.
    message: Option<(String, i64, Value, Value)>,
    /// The id of the model message counted last.
    counted: String,
    last_ts: i64,
    /// The CLI repeats its title entry; a title is recorded when it changes.
    title: String,
}

impl Importer {
    pub(crate) fn entry(&mut self, entry: &Value, out: &mut Vec<crate::external::Imported>) {
        use crate::external::Imported;
        // A sub-agent's own conversation stays with it.
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) || entry.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let ts = entry.get("timestamp").and_then(Value::as_str).and_then(crate::external::parse_time).unwrap_or(self.last_ts);
        self.last_ts = ts;
        let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let kind_of = text("type");
        let mapped = |out: &mut Vec<Imported>, mapper: &mut Mapper| {
            for event in mapper.map(entry) {
                if let BackendEvent::Persist { kind, data } = event {
                    out.push(Imported { ts, kind, data });
                }
            }
        };
        match kind_of.as_str() {
            "user" => {
                if entry.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                let Some(content) = entry.pointer("/message/content") else { return };
                if content.is_array() {
                    mapped(out, &mut self.mapper);
                }
                let mut said = spoken(&text_of(content), ts);
                // Pictures pasted into the terminal are part of what was said.
                let pasted = pictures(content);
                if !pasted.is_empty() {
                    let message = said.get_or_insert_with(|| typed(String::new(), false, ts));
                    if message.kind == kind::USER {
                        message.data["images"] = pasted.into();
                    }
                }
                // The transcript is in the order things happened: what
                // precedes a message there is what the agent knew.
                if let Some(message) = said.as_mut().filter(|message| message.kind == kind::USER && message.data.get("command").is_none())
                    && let Some(id) = entry.get("uuid").and_then(Value::as_str).filter(|id| is_uuid(id))
                {
                    message.data["id"] = json!(id);
                }
                // A tool's result may come between the blocks of the model
                // message that asked for it; something said ends the message.
                if said.is_some() {
                    self.finish(out);
                }
                out.extend(said);
            }
            // Said while the agent was working: the CLI hands it to the agent
            // along with a tool's result, and keeps it as an attachment only.
            "attachment" => {
                let Some(queued) = entry.get("attachment").filter(|a| a.get("type").and_then(Value::as_str) == Some("queued_command")) else { return };
                if queued.get("isMeta").and_then(Value::as_bool) != Some(true) {
                    out.extend(queued.get("prompt").and_then(|prompt| spoken(&text_of(prompt), ts)));
                }
            }
            "assistant" => {
                let id = entry.pointer("/message/id").and_then(Value::as_str).unwrap_or_default().to_owned();
                if self.message.as_ref().is_some_and(|(open, ..)| *open != id) {
                    self.finish(out);
                }
                let model = entry.pointer("/message/model").cloned().unwrap_or(Value::Null);
                // Words the CLI puts in the model's mouth (a limit reached)
                // are no model call, and a message is counted once.
                if let Some(usage) = entry.pointer("/message/usage").filter(|_| model != "<synthetic>" && (id.is_empty() || id != self.counted)) {
                    self.message = Some((id, ts, model, usage.clone()));
                }
                mapped(out, &mut self.mapper);
            }
            "system" => match text("subtype").as_str() {
                "local_command" => match typed_command(&text("content")) {
                    Some(command) => out.push(typed(command, true, ts)),
                    None => mapped(out, &mut self.mapper),
                },
                "compact_boundary" | "api_retry" | "model_fallback" | "model_refusal_fallback" => mapped(out, &mut self.mapper),
                _ => {}
            },
            "custom-title" | "ai-title" => {
                let title = text(if kind_of == "custom-title" { "customTitle" } else { "aiTitle" });
                if !title.trim().is_empty() && title != self.title {
                    self.title = title.clone();
                    out.push(Imported { ts, kind: kind::TITLE, data: json!({"title": title}) });
                }
            }
            _ => {}
        }
    }

    /// Count the usage of the model message read last.
    pub(crate) fn finish(&mut self, out: &mut Vec<crate::external::Imported>) {
        let Some((id, ts, model, usage)) = self.message.take() else { return };
        self.counted = id;
        let n = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        out.push(crate::external::Imported {
            ts,
            kind: kind::USAGE,
            data: json!({
                "model": model,
                "input": n("input_tokens"),
                "output": n("output_tokens"),
                "cache_read": n("cache_read_input_tokens"),
                "cache_write": n("cache_creation_input_tokens"),
                "reasoning": 0,
            }),
        });
    }
}

/// The output of a shell escape (`!command`), from the tags the CLI wraps it in.
fn shell_output(text: &str) -> Option<String> {
    if !text.contains("<bash-stdout>") && !text.contains("<bash-stderr>") {
        return None;
    }
    let mut parts = Vec::new();
    for tag in ["bash-stdout", "bash-stderr"] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        if let Some(start) = text.find(&open) {
            let rest = &text[start + open.len()..];
            let inner = rest.find(&close).map(|end| &rest[..end]).unwrap_or(rest);
            let inner = strip_ansi(inner);
            if !inner.trim().is_empty() {
                parts.push(inner.trim().to_owned());
            }
        }
    }
    Some(parts.join("\n")).filter(|t| !t.is_empty())
}

/// Locate the CLI: `CLAUDE_CLI_PATH`, then `PATH`, then the usual per-user
/// install locations (services often run with a minimal `PATH`).
fn find_program() -> Option<String> {
    if let Ok(path) = std::env::var("CLAUDE_CLI_PATH")
        && !path.is_empty()
    {
        return Path::new(&path).is_file().then_some(path);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for extra in [".local/bin", ".claude/local", ".npm-global/bin", "bin", ".bun/bin"] {
        dirs.push(Path::new(&home).join(extra));
    }
    dirs.push("/usr/local/bin".into());
    dirs.push("/opt/homebrew/bin".into());
    dirs.into_iter().map(|dir| dir.join("claude")).find(|candidate| candidate.is_file()).map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_with_pictures_is_blocks_and_one_without_is_text() {
        assert_eq!(user_content("hello", &[]), json!("hello"));
        let picture = Picture { mime: "image/png", bytes: b"\x89PNG".to_vec() };
        assert_eq!(
            user_content("what is this", std::slice::from_ref(&picture)),
            json!([{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw=="}}, {"type": "text", "text": "what is this"}])
        );
        // A picture needs no words; an empty text block would be refused.
        assert_eq!(user_content("", &[picture]).as_array().map(Vec::len), Some(1));
    }

    fn persisted(events: &[BackendEvent]) -> Vec<(&'static str, Value)> {
        events
            .iter()
            .filter_map(|e| match e {
                BackendEvent::Persist { kind, data } => Some((*kind, data.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn maps_the_messages_of_a_real_turn() {
        // Shapes taken from traffic captured against Claude Code 2.1.332.
        let mut mapper = Mapper::default();
        let start = json!({"type": "stream_event", "api_message_id": "msg_1", "parent_tool_use_id": null,
            "event": {"type": "message_start", "message": {"id": "msg_1", "model": "claude-haiku-5-5",
                "usage": {"input_tokens": 2, "cache_creation_input_tokens": 1030, "cache_read_input_tokens": 28751}}}});
        let events = mapper.map(&start);
        assert!(matches!(&events[0], BackendEvent::Live { kind: kind::CONTEXT, data } if data["tokens"] == 29783));

        let delta = json!({"type": "stream_event", "api_message_id": "msg_1", "parent_tool_use_id": null,
            "event": {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "I wrote"}}});
        assert!(matches!(&mapper.map(&delta)[0], BackendEvent::Live { kind: kind::ASSISTANT_DELTA, data } if data["id"] == "msg_1:1"));

        // The thinking block (redacted) and then the text block of one message.
        let thinking = json!({"type": "assistant", "parent_tool_use_id": null,
            "message": {"id": "msg_1", "model": "claude-haiku-5-5", "content": [{"type": "thinking", "thinking": "", "signature": "x"}]}});
        assert!(mapper.map(&thinking).is_empty());
        let said = json!({"type": "assistant", "parent_tool_use_id": null,
            "message": {"id": "msg_1", "model": "claude-haiku-5-5", "content": [{"type": "text", "text": "I wrote \"hi\" into out.txt."}]}});
        let stored = persisted(&mapper.map(&said));
        assert_eq!(stored[0].0, kind::ASSISTANT);
        assert_eq!(stored[0].1["id"], "msg_1:1", "the stored message matches what was streamed");

        let end = json!({"type": "stream_event", "api_message_id": "msg_1", "parent_tool_use_id": null,
            "event": {"type": "message_delta", "usage": {"input_tokens": 2, "cache_creation_input_tokens": 1030, "cache_read_input_tokens": 28751,
                "output_tokens": 70, "output_tokens_details": {"thinking_tokens": 47}}}});
        let usage = persisted(&mapper.map(&end));
        assert_eq!(usage[0].0, kind::USAGE);
        assert_eq!(
            (usage[0].1["output"].clone(), usage[0].1["reasoning"].clone(), usage[0].1["model"].clone()),
            (json!(70), json!(47), json!("claude-haiku-5-5"))
        );

        let result = json!({"type": "result", "subtype": "success", "is_error": false, "total_cost_usd": 0.00465944,
            "modelUsage": {"claude-haiku-5-5": {"contextWindow": 1000000}}});
        let cost = persisted(&mapper.map(&result));
        assert_eq!(cost[0], (kind::COST, json!({"usd": 0.00465944})));
        assert_eq!(mapper.context_window, Some(1_000_000));
        assert_eq!(result_failure(&result), None);
    }

    #[test]
    fn tool_calls_and_their_results() {
        let mut mapper = Mapper::default();
        let call = json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "m2", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "echo hi > out.txt", "description": "Write hi"}}]}});
        let stored = persisted(&mapper.map(&call));
        assert_eq!(stored[0].0, kind::TOOL_START);
        assert_eq!((stored[0].1["name"].clone(), stored[0].1["intent"].clone()), (json!("Bash"), json!("Write hi")));

        let mcp = json!({"type": "assistant", "parent_tool_use_id": null, "message": {"id": "m3", "content": [
            {"type": "tool_use", "id": "toolu_2", "name": "mcp__shepherd__list_sessions", "input": {}}]}});
        assert_eq!(persisted(&mapper.map(&mcp))[0].1["name"], "list_sessions");

        let done = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_2", "content": [{"type": "text", "text": "No sessions yet."}]},
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "boom", "is_error": true}]}});
        let ends = persisted(&mapper.map(&done));
        assert_eq!((ends[0].1["ok"].clone(), ends[0].1["output"].clone()), (json!(true), json!("No sessions yet.")));
        assert_eq!((ends[1].1["ok"].clone(), ends[1].1["error"].clone()), (json!(false), json!("boom")));

        // A sub-agent's own messages stay with it.
        let inner = json!({"type": "assistant", "parent_tool_use_id": "toolu_9", "message": {"id": "m4", "content": [{"type": "text", "text": "x"}]}});
        assert!(mapper.map(&inner).is_empty());
    }

    #[test]
    fn a_picture_the_agent_read_comes_with_the_result() {
        let mut mapper = Mapper::default();
        let read = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_3", "content": [
                {"type": "text", "text": "The screenshot:"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
                {"type": "image", "source": {"type": "url", "url": "https://example.com/x.png"}}]}]}});
        let end = &persisted(&mapper.map(&read))[0].1;
        assert_eq!(end["output"], "The screenshot:\n[image]\n[image]");
        assert_eq!(end["images"], json!([{"mime": "image/png", "data": "iVBORw0KGgo="}]));
        // What a sub-agent looked at is not shown: its steps are not in the trace.
        let mut inner = read.clone();
        inner["parent_tool_use_id"] = json!("toolu_9");
        assert!(persisted(&mapper.map(&inner))[0].1.get("images").is_none());
        // A result without one says nothing of pictures.
        let plain = json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_4", "content": "ok"}]}});
        assert!(persisted(&mapper.map(&plain))[0].1.get("images").is_none());

        // In a transcript, a picture pasted into the terminal is part of what was typed.
        let mut importer = Importer::default();
        let mut out = Vec::new();
        let source = json!({"type": "base64", "media_type": "image/jpeg", "data": "/9j/4AAQ"});
        for content in [json!([{"type": "text", "text": "what is this?"}, {"type": "image", "source": source}]), json!([{"type": "image", "source": source}])] {
            importer.entry(&json!({"type": "user", "timestamp": "2026-11-27T10:00:01Z", "message": {"role": "user", "content": content}}), &mut out);
        }
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].kind, out[0].data["text"].clone(), out[0].data["images"][0]["data"].clone()),
            (kind::USER, json!("what is this?"), json!("/9j/4AAQ"))
        );
        assert_eq!((out[1].kind, out[1].data["text"].clone(), out[1].data["images"][0]["mime"].clone()), (kind::USER, json!(""), json!("image/jpeg")));
    }

    #[test]
    fn a_failed_turn_says_why() {
        let failed = json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": ""});
        assert_eq!(result_failure(&failed).as_deref(), Some("error during execution"));
        let limited = json!({"type": "result", "subtype": "success", "is_error": true, "result": "You've hit your limit"});
        assert_eq!(result_failure(&limited).as_deref(), Some("You've hit your limit"));
    }

    #[test]
    fn permissions_are_described_for_a_person() {
        let (k, title, detail) = describe_permission("Bash", &json!({"command": "rm -rf build", "description": "Clean the build"}), None);
        assert_eq!((k, title.as_str(), detail.as_str()), ("shell", "Clean the build", "rm -rf build"));
        let (k, title, _) = describe_permission("Write", &json!({"file_path": "/repo/a.txt", "content": "x"}), None);
        assert_eq!((k, title.as_str()), ("write", "Write /repo/a.txt"));
        let (k, title, _) = describe_permission("mcp__github__create_issue", &json!({"title": "t"}), None);
        assert_eq!((k, title.as_str()), ("mcp", "Call github / create_issue"));
    }

    #[test]
    fn the_command_line_and_the_handshake() {
        let args = launch_args(SessionKind::Coding, "11111111-2222-4333-8444-555555555555", Origin::New, Some("sonnet"), Some("high"), false);
        let joined = args.join(" ");
        assert!(joined.contains("--session-id 11111111-2222-4333-8444-555555555555") && joined.contains("--model sonnet --effort high"));
        assert!(!joined.contains("--tools") && !joined.contains("--mcp-config"));
        let args = launch_args(SessionKind::Orchestrator, "11111111-2222-4333-8444-555555555555", Origin::Resumed, None, None, true);
        let at = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[at + 1], "", "no built-in tools for the orchestrator");
        assert!(args.contains(&"--resume".to_owned()) && args.contains(&"--strict-mcp-config".to_owned()) && args.contains(&"mcp__shepherd".to_owned()));

        // Instructions travel in the handshake, never on the command line.
        let tools = vec![ToolDef { name: "list_sessions".into(), description: "d".into(), parameters: json!({"type": "object"}), read_only: true }];
        let init = initialize(SessionKind::Orchestrator, &tools, Some("be brief"));
        assert_eq!((init["systemPrompt"].clone(), init["sdkMcpServers"].clone()), (json!(["be brief"]), json!(["shepherd"])));
        let init = initialize(SessionKind::Coding, &[], None);
        assert_eq!(init["appendSystemPrompt"], shepherd_protocol::voice::RULE);
        assert_eq!(init["systemPromptSnapshot"], false, "changed instructions reach a resumed conversation");
    }

    /// As Claude Code 2.1.336 was seen to do it: a message is filed under
    /// the uuid it was sent with, a copy is made with `--fork-session` up
    /// to an entry, and a process goes on counting from the `cost-state`
    /// its conversation holds.
    #[test]
    fn a_conversation_is_copied_up_to_the_message_above_which_it_is_forked() {
        let (one, two, between) = ("aaaaaaaa-1111-4111-8111-111111111111", "bbbbbbbb-2222-4222-8222-222222222222", "cccccccc-3333-4333-8333-333333333333");
        // A message carries its name, and only a name that can be one.
        assert_eq!(user_line(Some(two), "hello", &[])["uuid"], two);
        assert!(user_line(None, "hello", &[]).get("uuid").is_none() && user_line(Some("../x"), "hello", &[]).get("uuid").is_none());

        let dir = std::env::temp_dir().join(format!("shepherd-claude-fork-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let lines = [
            json!({"type": "queue-operation"}),
            json!({"type": "user", "uuid": one, "parentUuid": null, "message": {"role": "user", "content": "first"}}),
            json!({"type": "assistant", "uuid": between, "parentUuid": one, "message": {"content": [{"type": "text", "text": format!("you named it {two}")}]}}),
            json!({"type": "cost-state", "totalCostUSD": 0.5}),
            json!({"type": "user", "uuid": two, "parentUuid": between, "message": {"role": "user", "content": "second"}}),
            json!({"type": "cost-state", "totalCostUSD": 1.25}),
        ];
        std::fs::write(&path, lines.iter().map(|line| format!("{line}\n")).collect::<String>() + "{\"type\":\"user\",\"uuid\":\"half").unwrap();
        // The copy ends with the entry the message follows; nothing precedes the first.
        assert_eq!(fork_point_in(&path, two), Ok(Some(between.to_owned())));
        assert_eq!(fork_point_in(&path, one), Ok(None));
        // An entry that only mentions the name is not the message; nor is one that is not a message.
        assert!(fork_point_in(&path, between).unwrap_err().contains("cannot be forked"));
        assert!(fork_point_in(&path, "dddddddd-4444-4444-8444-444444444444").is_err());
        assert_eq!(counted_in(&path), json!({"usd": 1.25}));
        std::fs::remove_dir_all(&dir).unwrap();

        let copy = crate::backend::CopyOf { native_id: one.to_owned(), upto: between.to_owned() };
        let args = launch_args(SessionKind::Coding, two, Origin::CopyOf(&copy), None, None, false).join(" ");
        assert!(args.contains(&format!("--resume {one} --fork-session --session-id {two} --resume-session-at {between}")), "{args}");
    }

    #[test]
    fn models_and_commands_from_the_handshake() {
        let init = json!({
            "models": [{"value": "sonnet", "displayName": "Sonnet 5.5", "supportedEffortLevels": ["low", "high"]}, {"value": "claude-haiku-4-5"}],
            "commands": [{"name": "compact", "description": "Compact", "argumentHint": "<instructions>"}, {"name": "__internal"}],
        });
        let models = parse_models(&init);
        assert_eq!((models[0].id.as_str(), models[0].name.as_str(), models[0].efforts.len()), ("sonnet", "Sonnet 5.5", 2));
        assert_eq!(models[1].name, "claude-haiku-4-5");
        let commands = parse_commands(&init);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].hint.as_deref(), Some("<instructions>"));
    }

    #[test]
    fn local_command_output_is_unwrapped() {
        assert_eq!(local_command_output("<local-command-stdout>\u{1b}[1mContext\u{1b}[0m 12k</local-command-stdout>").as_deref(), Some("Context 12k"));
        assert_eq!(local_command_output("plain text"), None);
    }

    #[test]
    fn only_a_real_id_becomes_a_path() {
        assert!(is_uuid("11111111-2222-4333-8444-555555555555"));
        for bad in ["../../etc/passwd", "11111111-2222-4333-8444-55555555555/", "", "11111111x2222-4333-8444-555555555555"] {
            assert!(!is_uuid(bad) && transcript(bad).is_none(), "{bad}");
        }
    }

    /// Entries as Claude Code 2.1.332 writes them to its transcript.
    fn transcript_lines() -> Vec<Value> {
        let at = |s: u32| format!("2026-11-27T10:00:{s:02}.000Z");
        vec![
            json!({"type": "session-owner", "sessionId": "s"}),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "fix the build", "timestamp": at(0)}),
            json!({"type": "user", "isSidechain": false, "cwd": "/work/app", "timestamp": at(1), "message": {"role": "user", "content": "fix the build"}}),
            json!({"type": "attachment", "timestamp": at(1)}),
            json!({"type": "assistant", "isSidechain": false, "timestamp": at(2), "message": {"id": "msg_1", "model": "claude-sonnet-5-5", "role": "assistant",
                "content": [{"type": "thinking", "thinking": "", "signature": "x"}], "usage": {"input_tokens": 3, "output_tokens": 1}}}),
            json!({"type": "assistant", "isSidechain": false, "timestamp": at(3), "message": {"id": "msg_1", "model": "claude-sonnet-5-5", "role": "assistant",
                "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "make", "description": "Build"}}],
                "usage": {"input_tokens": 3, "output_tokens": 40, "cache_read_input_tokens": 100}}}),
            json!({"type": "user", "isSidechain": false, "timestamp": at(4), "message": {"role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]}, "toolUseResult": {}}),
            // Two tools in one model message, the first one's result in between;
            // and what reached the agent while it worked.
            json!({"type": "assistant", "isSidechain": false, "timestamp": at(4), "message": {"id": "msg_1", "model": "claude-sonnet-5-5", "role": "assistant",
                "content": [{"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {"file_path": "a"}}],
                "usage": {"input_tokens": 3, "output_tokens": 40, "cache_read_input_tokens": 100}}}),
            json!({"type": "attachment", "timestamp": at(4), "attachment": {"type": "queued_command", "prompt": "and the tests", "commandMode": "prompt", "origin": {"kind": "human"}}}),
            json!({"type": "attachment", "timestamp": at(4), "attachment": {"type": "queued_command", "commandMode": "task-notification",
                "prompt": "<task-notification>\n<summary>Lint finished</summary>\n</task-notification>"}}),
            json!({"type": "attachment", "timestamp": at(4), "attachment": {"type": "queued_command", "isMeta": true, "prompt": "from another agent", "origin": {"kind": "peer"}}}),
            json!({"type": "assistant", "isSidechain": true, "timestamp": at(5), "message": {"id": "msg_sub", "content": [{"type": "text", "text": "sub-agent"}]}}),
            json!({"type": "assistant", "isSidechain": false, "timestamp": at(6), "message": {"id": "msg_2", "model": "claude-sonnet-5-5",
                "content": [{"type": "text", "text": "The build works again."}], "usage": {"input_tokens": 5, "output_tokens": 7}}}),
            json!({"type": "assistant", "isSidechain": false, "timestamp": at(6), "message": {"id": "msg_3", "model": "<synthetic>",
                "content": [{"type": "text", "text": "Limit reached"}], "usage": {"input_tokens": 0, "output_tokens": 0}}}),
            json!({"type": "user", "isMeta": true, "timestamp": at(7), "message": {"role": "user", "content": "<local-command-caveat>Caveat</local-command-caveat>"}}),
            json!({"type": "user", "timestamp": at(8), "message": {"role": "user",
                "content": "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>"}}),
            json!({"type": "user", "timestamp": at(9), "message": {"role": "user", "content": "<local-command-stdout>Set model to Opus</local-command-stdout>"}}),
            json!({"type": "user", "timestamp": at(10), "message": {"role": "user", "content": "<bash-input>git status</bash-input>"}}),
            json!({"type": "user", "timestamp": at(11), "message": {"role": "user", "content": "<bash-stdout>clean</bash-stdout><bash-stderr></bash-stderr>"}}),
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 207, "timestamp": at(12)}),
            json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation compacted", "timestamp": at(13)}),
            json!({"type": "user", "isCompactSummary": true, "timestamp": at(13), "message": {"role": "user", "content": "This session is being continued…"}}),
            json!({"type": "ai-title", "aiTitle": "Fix the build"}),
            json!({"type": "custom-title", "customTitle": "Build fix"}),
            json!({"type": "custom-title", "customTitle": "Build fix"}),
            json!({"type": "user", "timestamp": at(14), "message": {"role": "user",
                "content": "<task-notification>\n<task-id>b1</task-id>\n<summary>Tests finished</summary>\n</task-notification>"}}),
            json!({"type": "user", "timestamp": at(15), "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}}),
        ]
    }

    #[test]
    fn a_transcript_is_imported_as_the_trace_it_would_have_made() {
        let mut importer = Importer::default();
        let mut out = Vec::new();
        for entry in transcript_lines() {
            importer.entry(&entry, &mut out);
        }
        importer.finish(&mut out);
        let summary: Vec<(&str, String)> = out
            .iter()
            .map(|e| (e.kind, e.data.get("text").or_else(|| e.data.get("name")).or_else(|| e.data.get("title")).map(|v| v.to_string()).unwrap_or_default()))
            .collect();
        let expected: Vec<(&str, &str)> = vec![
            (kind::USER, "\"fix the build\""),
            (kind::TOOL_START, "\"Bash\""),
            (kind::TOOL_END, ""),
            (kind::TOOL_START, "\"Read\""),
            (kind::USER, "\"and the tests\""),
            (kind::INFO, "\"Lint finished\""),
            (kind::USAGE, ""),
            (kind::ASSISTANT, "\"The build works again.\""),
            (kind::USAGE, ""),
            (kind::ASSISTANT, "\"Limit reached\""),
            (kind::USER, "\"/model opus\""),
            (kind::INFO, "\"Set model to Opus\""),
            (kind::USER, "\"!git status\""),
            (kind::INFO, "\"clean\""),
            (kind::INFO, "\"Conversation compacted\""),
            (kind::TITLE, "\"Fix the build\""),
            (kind::TITLE, "\"Build fix\""),
            (kind::INFO, "\"Tests finished\""),
            (kind::INFO, "\"Stopped\""),
        ];
        assert_eq!(summary, expected.iter().map(|(k, t)| (*k, t.to_string())).collect::<Vec<_>>());
        // What a person typed in the terminal says so, at the time it was typed.
        assert_eq!(out[0].data["source"], "terminal");
        assert_eq!(out[0].ts, crate::external::parse_time("2026-11-27T10:00:01Z").unwrap());
        assert!(out.iter().any(|e| e.data["text"] == "/model opus" && e.data["command"] == true));
        assert!(out.iter().any(|e| e.data["text"] == "and the tests" && e.data["source"] == "terminal"));
        // Usage counts each model message once, with its final numbers, and
        // nothing the model did not say.
        assert_eq!((out[6].data["output"].clone(), out[6].data["cache_read"].clone()), (json!(40), json!(100)));
        assert_eq!(out[2].data["output"], "ok");
    }

    #[test]
    fn a_conversation_is_described_from_the_start_of_its_transcript() {
        let dir = std::env::temp_dir().join(format!("shepherd-claude-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("11111111-2222-4333-8444-555555555555.jsonl");
        let lines: Vec<String> = transcript_lines().iter().map(Value::to_string).collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let found = describe("11111111-2222-4333-8444-555555555555", &path).unwrap();
        assert_eq!((found.cwd.as_str(), found.title.as_str(), found.backend.as_str()), ("/work/app", "Build fix", "claude"));
        assert_eq!(found.created_at, crate::external::parse_time("2026-11-27T10:00:00Z").unwrap());
        // Its beginning was compacted away: tool output for longer than what
        // is read at first, and then someone speaks.
        let noise = json!({"type": "user", "isSidechain": false, "cwd": "/work/app", "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t", "content": "x".repeat(700 * 1024)}]}});
        std::fs::write(&path, format!("{noise}\n{}\n", lines[2])).unwrap();
        assert_eq!(describe("11111111-2222-4333-8444-555555555555", &path).unwrap().title, "fix the build");
        // Or only the agent does.
        let answer = json!({"type": "assistant", "cwd": "/work/app", "message": {"id": "m", "model": "x", "content": [{"type": "text", "text": "Going on."}]}});
        std::fs::write(&path, format!("{noise}\n{answer}\n")).unwrap();
        assert_eq!(describe("11111111-2222-4333-8444-555555555555", &path).unwrap().title, "Going on.");
        // Nothing said yet: nothing to import.
        std::fs::write(&path, format!("{}\n", lines[0])).unwrap();
        assert!(describe("11111111-2222-4333-8444-555555555555", &path).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(project_dir_name(Path::new("/home/me/my_app.v2")), "-home-me-my-app-v2");
    }

    #[tokio::test]
    async fn a_runaway_line_is_dropped() {
        let mut data = vec![b'x'; 10];
        data.push(b'\n');
        data.extend_from_slice(b"{\"a\":1}\n");
        let mut reader = BufReader::new(&data[..]);
        assert_eq!(read_line(&mut reader).await.unwrap(), b"xxxxxxxxxx");
        assert_eq!(read_line(&mut reader).await.unwrap(), b"{\"a\":1}");
        assert!(read_line(&mut reader).await.is_none());
    }
}
