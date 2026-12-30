//! Wire protocol shared by the orchestrator server and its workers, plus the
//! handful of small helpers (encoding, ids, signing, logging) both sides need.
//!
//! Design notes
//! - Everything on the wire is JSON text frames. Enums are internally tagged
//!   with `t` and unknown fields are ignored, so either side can be upgraded
//!   first.
//! - A session's history is an append-only list of [`Event`]s with a per
//!   session sequence number assigned by the worker. Replays are idempotent
//!   (the server ignores a `(session, seq)` it already has), which is what
//!   makes reconnect-and-resume trivial.
//! - Events are backend neutral. A backend (Copilot today, Claude later) maps
//!   whatever its SDK emits onto the kinds in [`kind`]; anything it cannot map
//!   is kept verbatim as [`kind::RAW`] so the trace stays complete.

pub mod enc;
pub mod forward;
pub mod image;
pub mod log;
pub mod proxy;
pub mod secrets;
pub mod sign;
pub mod terminal;
pub mod voice;

/// Process start-up that depends on how the binary was linked. Call first
/// thing in `main`.
///
/// A fully static glibc build still loads the host's NSS modules for host
/// name lookups (`myhostname`, `resolve`, `mdns`, ... from
/// `/etc/nsswitch.conf`). Those are built against the host's glibc, and
/// loading them into a static binary crashes it on distributions such as
/// Fedora. Since glibc 2.34 the `files` and `dns` sources are part of libc
/// itself, so use only those.
pub fn init_process() {
    #[cfg(all(target_os = "linux", target_env = "gnu", target_feature = "crt-static"))]
    {
        unsafe extern "C" {
            fn __nss_configure_lookup(db: *const std::ffi::c_char, service_line: *const std::ffi::c_char) -> std::ffi::c_int;
        }
        // SAFETY: both arguments are NUL-terminated static strings, and this
        // runs before any thread or name lookup exists.
        unsafe {
            __nss_configure_lookup(c"hosts".as_ptr(), c"files dns".as_ptr());
        }
    }
}

/// The exit status of a process that ended because something in it
/// panicked (the one Rust gives a program whose main thread did).
pub const PANIC_EXIT: i32 = 101;

/// End the whole process when anything in it panics. Call once, first
/// thing in `main`.
///
/// A panic is a bug that left something half done. By default only the task
/// it happened in ends: the process lives on without that task, and with
/// whatever lock the task held poisoned for everybody else. It looks alive
/// to whatever keeps it running, so nothing starts it again, and it answers
/// some things and never others. A process that ends is started again whole
/// (by systemd, or by the worker's own keeper), with what it stored.
pub fn exit_on_panic() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        report(panic);
        eprintln!("error: this is a bug; the process ends here so that it is started again whole");
        std::process::exit(PANIC_EXIT);
    }));
}

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// The `KEY=VALUE` lines of an env file, in order. Blank lines and `#`
/// comments are skipped, a leading `export` is ignored, and a value may be
/// wrapped in single or double quotes.
pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let value = value.trim();
            let unquoted =
                [('"', '"'), ('\'', '\'')].iter().find_map(|(open, close)| value.strip_prefix(*open).and_then(|v| v.strip_suffix(*close))).unwrap_or(value);
            (key.trim().trim_start_matches("export ").trim().to_owned(), unquoted.to_owned())
        })
        .filter(|(key, _)| !key.is_empty())
        .collect()
}

/// Bumped only for incompatible wire changes.
pub const PROTOCOL_VERSION: u32 = 2;

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Session events
// ---------------------------------------------------------------------------

/// One entry in a session's trace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    /// Per-session sequence number, starting at 1, assigned by the worker.
    pub seq: u64,
    /// Unix milliseconds.
    pub ts: i64,
    /// One of the constants in [`kind`].
    pub kind: String,
    pub data: Value,
}

/// Event kinds. Persisted kinds form the stored trace; live kinds are only
/// streamed to connected clients and never stored.
pub mod kind {
    // ---- persisted -------------------------------------------------------
    /// `{text, source: "user"|"voice"|"orchestrator"|"system"|"terminal"|"routine", mode: "enqueue"|"steer", id?, command?: true, interrupted?: true, images?}`.
    /// `terminal`: typed into the agent's own CLI, outside Shepherd, and
    /// imported from its transcript. `routine`: the prompt of a routine.
    /// `interrupted`: spoken while the agent's reply was still being read aloud.
    /// `images`: pictures that came with it, as on [`TOOL_END`].
    /// `id`: the name by which the agent's own record of the conversation
    /// knows the message. A message has one when it began a turn: everything
    /// before it in the trace is then what the agent knew when it got it, so
    /// the conversation can be forked there (see [`super::Request::Fork`]).
    pub const USER: &str = "user";
    /// `{id, text, model?}` a complete assistant message.
    pub const ASSISTANT: &str = "assistant";
    /// `{id, text}` a complete reasoning block.
    pub const REASONING: &str = "reasoning";
    /// `{id, name, title?, intent?, args, by?: "user"}`. `by: "user"`: not the
    /// agent's doing but the user's, who ran a command in the session's
    /// folder themselves (see [`super::ToWorker::Shell`]).
    pub const TOOL_START: &str = "tool_start";
    /// `{id, ok, output, error?, exit_code?, images?: [{id, mime, size}]}`.
    /// `images`: the pictures the result held (see [`super::image`]).
    pub const TOOL_END: &str = "tool_end";
    /// `{id, kind, title, detail, tool_id?}` the agent wants approval.
    pub const PERMISSION: &str = "permission";
    /// `{id, allow, by, expired?}`: decided by `by` (`user`, `orchestrator`,
    /// or `agent` for the agent's own rules); `expired` when the agent
    /// withdrew the request before anyone decided.
    pub const PERMISSION_DONE: &str = "permission_done";
    /// `{id, question, choices?, freeform}` the agent asks the human.
    pub const QUESTION: &str = "question";
    /// `{id, answer}`
    pub const QUESTION_DONE: &str = "question_done";
    /// `{model, input, output, cache_read, cache_write, reasoning, cost?, duration_ms?}` one model call.
    pub const USAGE: &str = "usage";
    /// `{credits_nano?, premium_requests?, usd?}` running totals of the
    /// session. An agent's own total starts over when its process does; the
    /// worker carries it on, so these only ever grow.
    pub const COST: &str = "cost";
    /// `{state, reason?}` see [`super::SessionState`].
    pub const STATE: &str = "state";
    /// `{title}`
    pub const TITLE: &str = "title";
    /// `{model, reason?}` the model actually serving the session changed.
    pub const MODEL: &str = "model";
    /// `{message, code?}`
    pub const ERROR: &str = "error";
    /// `{text, sub?}` anything worth a line in the trace (compaction, abort, …).
    /// `sub: "command"` carries the output of a slash command (`{command, text}`).
    pub const INFO: &str = "info";
    /// `{type, data}` an unmapped backend event, kept verbatim.
    pub const RAW: &str = "raw";
    /// `{id, question}` a side question: answered from a copy of the
    /// conversation, so neither it nor its answer enters the agent's context.
    pub const ASIDE: &str = "aside";
    /// `{id, text}` or `{id, error}` the answer to a side question.
    pub const ASIDE_DONE: &str = "aside_done";
    /// `{id, mime, size, offset, data}` a part of a picture that an event
    /// after it shows: `size` bytes in all, these (base64) from `offset` on.
    /// The server keeps the bytes beside the trace and stores the event
    /// without them, as `{id, mime, size, offset, bytes}` (see [`super::image`]).
    pub const IMAGE: &str = "image";

    // ---- live only ---------------------------------------------------------
    /// `{id, text}` streamed assistant text.
    pub const ASSISTANT_DELTA: &str = "assistant_delta";
    /// `{id, text}` streamed reasoning text.
    pub const REASONING_DELTA: &str = "reasoning_delta";
    /// `{id, text, recap?: true}` streamed tool output. `recap`: the end of
    /// what was streamed before, for a viewer that missed it.
    pub const TOOL_DELTA: &str = "tool_delta";
    /// `{id, text}` streamed answer to a side question.
    pub const ASIDE_DELTA: &str = "aside_delta";
    /// `{tokens, limit}` context window usage.
    pub const CONTEXT: &str = "context";
    /// `{text}` what the agent says it is doing right now.
    pub const INTENT: &str = "intent";
}

/// Lifecycle of a session as seen by the worker.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Being created / resumed on the worker.
    Starting,
    /// The agent is working on a turn.
    Running,
    /// Blocked on a permission request or a question to the human.
    Waiting,
    /// Turn finished; ready for the next message.
    Idle,
    /// The last turn failed; a new message retries.
    Error,
    /// Closed on the worker; history remains readable.
    Closed,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Error => "error",
            Self::Closed => "closed",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "starting" => Self::Starting,
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            "idle" => Self::Idle,
            "error" => Self::Error,
            "closed" => Self::Closed,
            _ => return None,
        })
    }
    /// True while the agent may still produce output without new input.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Waiting)
    }
}

// ---------------------------------------------------------------------------
// Session configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// A coding agent working in a directory.
    #[default]
    Coding,
    /// The orchestrator agent: no file access, only session-management tools.
    Orchestrator,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Approve every tool request automatically (unattended work).
    #[default]
    Auto,
    /// Surface each request and wait for a decision.
    Ask,
}

/// How a message is delivered to a session that is busy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Processed after the current turn finishes.
    #[default]
    Enqueue,
    /// Injected into the running turn ("steering").
    Steer,
}

/// Ask the worker to isolate the session in its own git worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct WorktreeSpec {
    /// Branch to create; derived from the session id when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commit-ish to branch from; `HEAD` when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

fn is_zero(number: &u64) -> bool {
    *number == 0
}

/// Everything a worker needs to create (or later re-attach) a session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SessionSpec {
    #[serde(default)]
    pub kind: SessionKind,
    /// `"copilot"`, `"claude"` or `"mock"`.
    pub backend: String,
    /// Directory the agent works in: the folder of the session's project.
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The context window the model runs with, one of its
    /// [`ModelInfo::tiers`]; absent = the model's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tier: Option<String>,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeSpec>,
    /// Extra instructions for a coding agent. (The orchestrator's own are
    /// not stored with the session: they are assembled when it attaches.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Continue a conversation the agent already has (its own id), started
    /// outside Shepherd. What it holds is imported into the trace first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
}

/// A conversation an agent's own CLI holds on a worker's machine, started
/// outside Shepherd (see [`ToServer::Found`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FoundConversation {
    /// The agent: `"claude"` or `"copilot"`.
    pub backend: String,
    /// The agent's own id for the conversation.
    pub native_id: String,
    /// The directory it works in.
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    /// Unix milliseconds.
    #[serde(default)]
    pub created_at: i64,
    /// Unix milliseconds of its last entry.
    #[serde(default)]
    pub updated_at: i64,
}

// ---------------------------------------------------------------------------
// Worker description
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    /// Reasoning effort levels the model accepts, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// Free-form cost hint for the picker ("1x", "low", …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    /// Context windows to choose from, the model's default first; empty
    /// when the model has just the one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<ContextTier>,
}

/// One context window a model can run with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ContextTier {
    /// What the agent calls it (`"default"`, `"long_context"`).
    pub id: String,
    /// Its size in tokens, when the agent says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BackendInfo {
    pub name: String,
    /// False when the backend is installed but unusable (e.g. not signed in).
    pub ready: bool,
    /// The backend can be signed in from the UI ([`Request::Login`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_login: bool,
    /// The agent can be updated from the UI ([`Request::UpdateAgent`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_update: bool,
    /// It is being updated right now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub updating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct WorkerInfo {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub version: String,
    pub user: String,
    pub home: String,
    /// The folders projects on this worker must be in, when the machine's
    /// owner limited it (`--root`); empty = anywhere but `/` and a home
    /// directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<String>,
    #[serde(default)]
    pub backends: Vec<BackendInfo>,
}

/// A folder a worker accepted as a project (see [`Request::CheckFolder`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Folder {
    /// The folder as the worker knows it: absolute, links resolved.
    pub path: String,
    #[serde(default)]
    pub is_git: bool,
}

// ---------------------------------------------------------------------------
// Messages: worker -> server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToServer {
    /// First message of a new worker: trade a one-time code for an identity.
    Enroll {
        /// A one-time enrollment code or a reusable join key.
        code: String,
        /// Name to show for the worker; the host name when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Ed25519 public key, base64url.
        public_key: String,
        /// Worker-chosen challenge the server must sign.
        nonce: String,
        info: WorkerInfo,
        /// Folders the machine wants as projects from the start (`join
        /// --project`): absolute paths the worker checked itself.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        projects: Vec<String>,
    },
    /// First message of a known worker.
    Auth {
        worker_id: String,
        /// Worker-chosen challenge the server must sign.
        nonce: String,
        /// Signature over the server challenge, see [`sign`].
        signature: String,
        info: WorkerInfo,
    },
    /// Refreshed description (models changed, backend signed in, …).
    Info {
        info: WorkerInfo,
    },
    /// Persisted events, in order. Acknowledged with [`ToWorker::Ack`].
    Events {
        session_id: String,
        events: Vec<Event>,
    },
    /// A live-only event.
    Live {
        session_id: String,
        kind: String,
        data: Value,
    },
    /// Answer to [`ToWorker::Request`].
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Conversations found in the agents' own stores that Shepherd does not
    /// have yet. The server creates a session for each one it wants and
    /// starts it with [`SessionSpec::resume`]; the worker then imports it.
    Found {
        conversations: Vec<FoundConversation>,
    },
    /// Something the owner should see that is not tied to a session.
    Notice {
        /// `info`, `warn` or `error`.
        level: String,
        message: String,
    },
    /// The worker was uninstalled on its machine: forget it. (The other
    /// direction is [`ToWorker::Uninstall`].)
    Leave,
    /// About a forwarded connection this worker is an end of (see [`forward`]).
    Forward {
        frame: forward::Frame,
    },
    /// What a terminal printed, or that it is over (see [`terminal`]).
    Terminal {
        frame: terminal::Said,
    },
    /// Something is started that is to have the secrets of the project in
    /// `dir`, one of this worker's, in its environment. Answer: [`ToWorker::Secrets`] with the same `id`.
    Secrets {
        id: u64,
        dir: String,
    },
    Pong,
}

// ---------------------------------------------------------------------------
// Messages: server -> worker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToWorker {
    /// Sent as soon as the socket opens.
    Challenge {
        nonce: String,
        protocol: u32,
        /// The server's version; a worker of another version updates itself
        /// from the server (see `shepherd_worker::update`).
        #[serde(default)]
        version: String,
    },
    /// Handshake accepted.
    Ready {
        worker_id: String,
        /// Server identity key (Ed25519, base64url); pinned by the worker.
        server_key: String,
        /// Signature over the worker challenge, see [`sign`].
        signature: String,
        /// Highest sequence number the server holds per session, so the
        /// worker can replay whatever was produced while disconnected.
        #[serde(default)]
        resume: HashMap<String, u64>,
    },
    Rejected {
        reason: String,
    },
    /// Create a session and optionally send its first prompt.
    Start {
        session_id: String,
        spec: SessionSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        /// Who wrote the prompt, recorded on the `user` event.
        #[serde(default)]
        source: String,
        /// The server has events of this session already, up to this one:
        /// the worker lost the session and begins it again, numbering on.
        #[serde(default, skip_serializing_if = "is_zero")]
        after: u64,
    },
    /// Send again what the server does not have: per session, the last
    /// event it stored. (The server could not store for a while.)
    Replay {
        resume: HashMap<String, u64>,
    },
    Send {
        session_id: String,
        text: String,
        #[serde(default)]
        mode: Delivery,
        #[serde(default)]
        source: String,
        /// A spoken message that cut the agent's reply short: the last
        /// words of that reply the person heard (see [`voice::wire_text`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heard: Option<String>,
        /// Pictures that go with the message, by id: sent to the worker
        /// before it, with [`Request::Picture`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
    },
    /// Run one of the agent's own slash commands (see [`Request::Commands`]).
    Command {
        session_id: String,
        /// Without the leading slash.
        name: String,
        #[serde(default)]
        input: String,
        #[serde(default)]
        source: String,
    },
    /// Run a command of the user's in the session's folder, in their shell:
    /// what a line starting with `!` does. It is not a turn and not the
    /// agent's: the trace shows it as a step `by: "user"` under `id`, and the
    /// agent is told what it printed with the next message.
    Shell {
        session_id: String,
        id: String,
        command: String,
    },
    /// Stop a command started with [`ToWorker::Shell`], and what it started.
    ShellStop {
        session_id: String,
        id: String,
    },
    /// Ask a side question (see [`kind::ASIDE`]). `id` names it in the trace.
    Aside {
        session_id: String,
        id: String,
        question: String,
    },
    /// The session's instructions or tools changed: attach the agent anew
    /// the next time it is used, so it gets the current ones.
    Refresh {
        session_id: String,
    },
    /// Stop the current turn.
    Abort {
        session_id: String,
    },
    /// Change settings of a live session; absent fields stay as they are.
    Configure {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tier: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<PermissionMode>,
    },
    /// Decide a pending [`kind::PERMISSION`].
    Permission {
        session_id: String,
        request_id: String,
        allow: bool,
        #[serde(default)]
        by: String,
    },
    /// Answer a pending [`kind::QUESTION`]. Nothing else answers one: a
    /// [`ToWorker::Send`] that arrives while a question is open is a
    /// message, whoever sent it. `by`: who answered (`user`, `voice`,
    /// `orchestrator`).
    Answer {
        session_id: String,
        request_id: String,
        answer: String,
        #[serde(default)]
        by: String,
    },
    /// Release the session on the worker; `delete` also removes its files
    /// (spool, worktree). Without it the session was archived: it is put
    /// away, and a worktree of its own that holds nothing git does not have
    /// is removed until the session is taken up again (see [`ToWorker::Restore`]).
    Close {
        session_id: String,
        #[serde(default)]
        delete: bool,
    },
    /// These sessions are archived, said when the worker connects: one that
    /// was archived while the worker could not be told is put away now.
    Archived {
        sessions: Vec<String>,
    },
    /// The session was restored from the archive: what was cleared away when
    /// it was put away (its worktree) is brought back.
    Restore {
        session_id: String,
    },
    /// Everything up to `seq` is stored durably.
    Ack {
        session_id: String,
        seq: u64,
    },
    /// The folders of this worker's projects, sent after [`ToWorker::Ready`]
    /// and whenever they change. The worker looks in them for conversations
    /// held outside Shepherd (see [`ToServer::Found`]).
    Projects {
        dirs: Vec<String>,
    },
    /// The owner removed this worker: uninstall it from its machine (service,
    /// identity, session records and program) and stop. Only ever acted on
    /// after the signed handshake.
    Uninstall,
    /// Request/response call, answered with [`ToServer::Reply`].
    Request {
        id: u64,
        req: Request,
    },
    /// About port forwarding: the forwards this worker listens for, a port
    /// of its machine to connect to, the bytes of a connection (see
    /// [`forward`]).
    Forward {
        frame: forward::Frame,
    },
    /// What is typed into a terminal, and the rest there is to tell one
    /// (see [`terminal`]).
    Terminal {
        frame: terminal::Told,
    },
    /// Which secrets the projects of this worker have, without their values:
    /// always the whole list, of the projects that have any. Sent when the
    /// worker connects and whenever it changes.
    SecretNames {
        projects: Vec<secrets::OfProject>,
        /// Whether their values can be had now: the vault is open.
        #[serde(default)]
        open: bool,
    },
    /// Answer to [`ToServer::Secrets`]: the values, or why there are none.
    Secrets {
        id: u64,
        #[serde(default)]
        values: secrets::Values,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<secrets::Refusal>,
    },
    Ping,
}

/// Calls the server can make on a worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// What changed in a session's working copy: the list of files, without
    /// their changes. Answer: [`DiffResult`]. See [`DiffMode`].
    Diff {
        session_id: String,
        mode: DiffMode,
        /// Only what this commit changed (one of [`DiffResult::commits`]),
        /// instead of all of it. The commits listed are those of `mode`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// The changes in some of those files. Answer: `Vec<`[`FilePatch`]`>`, in
    /// the order asked for and only as many as fit one answer (at least one).
    DiffPatches {
        session_id: String,
        /// [`DiffResult::base_id`].
        base: String,
        /// [`DiffResult::commit`]: compared with that commit instead of with
        /// the working copy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        files: Vec<PatchRequest>,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Directory listing for the "choose a folder" picker.
    ListDir {
        path: String,
    },
    /// Whether a folder can be a project here. Answer: [`Folder`], or the
    /// reason it cannot (not a directory, outside the worker's `--root`s, a
    /// home directory).
    CheckFolder {
        path: String,
    },
    /// Re-query backends and models.
    Refresh,
    /// Slash commands the session's agent offers. Answer: `Vec<`[`CommandInfo`]`>`.
    Commands {
        session_id: String,
    },
    /// Begin signing a backend in. Answer: [`LoginPrompt`]. The worker sends a
    /// fresh [`ToServer::Info`] when the sign-in completes.
    Login {
        backend: String,
    },
    LoginCancel {
        backend: String,
    },
    /// Have an agent's CLI update itself to the latest version. Answered as
    /// soon as the update has begun; fresh [`ToServer::Info`]s follow when it
    /// is under way and when it is over, and a [`ToServer::Notice`] says how
    /// it ended.
    UpdateAgent {
        backend: String,
    },
    /// One directory of the session's working copy. Answer: [`FsListing`].
    FsList {
        session_id: String,
        path: String,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Part of a file. Answer: [`FsChunk`].
    FsRead {
        session_id: String,
        path: String,
        offset: u64,
        len: u32,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Part of a file being written; the last part (`done`) moves it into
    /// place. Answer: [`FsWritten`].
    FsWrite {
        session_id: String,
        path: String,
        /// Groups the parts of one upload.
        upload_id: String,
        offset: u64,
        /// base64url.
        data: String,
        done: bool,
        /// Refuse to replace a file that changed since it was read (Unix ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_mtime: Option<i64>,
        /// Refuse when there is something of that name already: a new file.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        create: bool,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    FsDelete {
        session_id: String,
        path: String,
        /// A directory too, with everything in it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recursive: bool,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Make a directory, and the ones it is in.
    FsMkdir {
        session_id: String,
        path: String,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Rename or move a file or directory; never over something that is there.
    FsMove {
        session_id: String,
        path: String,
        to: String,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Copy one file; never over something that is there.
    FsCopy {
        session_id: String,
        path: String,
        to: String,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Open a terminal in the session's folder (see [`terminal`]).
    TerminalOpen {
        session_id: String,
        /// What the server calls it from now on.
        terminal: String,
        size: terminal::Size,
    },
    /// Part of a picture that goes with the next message to a session (see
    /// [`ToWorker::Send`]): `size` bytes in all, these (base64url) from
    /// `offset` on, in order. `id` is [`image::id`] of the whole, which the
    /// worker checks once it has all of it. Held in memory, briefly.
    Picture {
        session_id: String,
        id: String,
        size: u64,
        offset: u64,
        data: String,
    },
    /// Make a session that continues another one's conversation from above
    /// one of its messages: the agent of the new session remembers what was
    /// said before that message and nothing after it. It works in the same
    /// folder as the session it was forked from; no file is touched. The
    /// server has given the new session the trace up to there already.
    /// Answered once the new session exists, or with the reason it cannot.
    Fork {
        /// The new session.
        session_id: String,
        spec: Box<SessionSpec>,
        /// The session it is forked from.
        from: String,
        /// The message to fork above: its `id` in the trace ([`kind::USER`]).
        at: String,
        /// How many events the new session's trace starts with: the worker
        /// numbers what happens next from there.
        seq: u64,
    },
    /// The worktrees of the repository a session works in, its own first.
    /// Answer: `Vec<`[`WorktreeInfo`]`>`; empty outside a git repository.
    Worktrees {
        session_id: String,
    },
    /// Part of a file as it is on one side of a diff, for showing a picture
    /// that changed: in the commit compared with ([`DiffResult::base_id`]),
    /// or in the working copy (or `commit`, when the diff is of one). `path` is as [`DiffFile`] names it, relative
    /// to the repository. Answer: [`FsChunk`].
    DiffBlob {
        session_id: String,
        /// The commit of the old side; not looked at for the new one.
        base: String,
        /// [`DiffResult::commit`], for the new side.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        path: String,
        old: bool,
        offset: u64,
        len: u32,
        /// Another worktree of the session's repository to look in, as
        /// [`WorktreeInfo::path`] names it; the session's own folder when
        /// left out. A worker only takes one git lists for that repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
}

/// A slash command of a session's agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CommandInfo {
    /// Without the leading slash.
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// What to type after the name, if anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// May run while the agent is working.
    #[serde(default)]
    pub while_busy: bool,
}

/// What the owner needs to finish a device sign-in.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LoginPrompt {
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FsListing {
    /// Relative to the session's working copy; empty for its root.
    pub path: String,
    pub entries: Vec<FsEntry>,
    /// More entries exist than are listed.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FsEntry {
    pub name: String,
    pub dir: bool,
    #[serde(default)]
    pub size: u64,
    /// Unix milliseconds.
    #[serde(default)]
    pub mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FsChunk {
    /// base64url.
    pub data: String,
    /// Size of the whole file.
    pub size: u64,
    pub mtime: i64,
    pub eof: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FsWritten {
    pub size: u64,
    /// Set once the file is in place.
    #[serde(default)]
    pub mtime: i64,
}

/// A working copy of a repository: its main checkout or a linked worktree.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WorktreeInfo {
    /// Its folder on the worker, as git names it.
    pub path: String,
    /// The branch checked out there; empty when it is on no branch.
    #[serde(default)]
    pub branch: String,
    /// The commit it is at, abbreviated.
    #[serde(default)]
    pub head: String,
    /// The one the session works in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub current: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiffMode {
    /// Uncommitted changes in the session's working copy (incl. untracked).
    Worktree,
    /// Everything the session changed since it started (commits + uncommitted),
    /// without what came in from elsewhere meanwhile: pulled, merged, or
    /// rebased onto.
    /// In another worktree than the session's own this is [`DiffMode::Branch`]:
    /// the session did not start there.
    Session,
    /// The branch against where it forked from the repository's default branch.
    Branch,
}

/// Result of [`Request::Diff`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiffResult {
    pub is_git: bool,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub head: String,
    /// What the diff is relative to (a commit id or description).
    #[serde(default)]
    pub base: String,
    /// The commit (or tree) it is relative to, for [`Request::DiffPatches`];
    /// empty when there is none. Absent from a worker that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_id: Option<String>,
    /// The commit this is the change of, when one was asked for. A worker
    /// that predates this leaves it out, and answers with all changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The commits the changes are in, the newest first; none for
    /// [`DiffMode::Worktree`]. Those of the session are all there before any
    /// that came in from elsewhere is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<DiffCommit>,
    /// How many commits there are, also when not all are in `commits`.
    #[serde(default)]
    pub total_commits: u64,
    /// How many of them came in from elsewhere.
    #[serde(default)]
    pub pulled_commits: u64,
    /// How many files changed, also when not all are in `files`.
    #[serde(default)]
    pub total_files: u64,
    /// Lines added and removed in all of them.
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub removed: u64,
    #[serde(default)]
    pub files: Vec<DiffFile>,
    /// Why git could not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A commit made since the point a diff starts from.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct DiffCommit {
    pub id: String,
    pub subject: String,
    pub author: String,
    /// When it was written, in Unix milliseconds.
    pub time: i64,
    /// Not made in this working copy: it was pulled, merged or rebased onto,
    /// and is not part of [`DiffMode::Session`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub pulled: bool,
    /// Its changes are only what the merge itself changed (how conflicts
    /// were resolved), not what it brought in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub merge: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiffFile {
    pub path: String,
    /// Where a renamed file came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `M`, `A`, `D`, `R`, `T` (type changed), `U` (merge conflict).
    pub status: String,
    pub added: u32,
    pub removed: u32,
    /// Not known to git yet (and not ignored).
    #[serde(default, skip_serializing_if = "is_false")]
    pub untracked: bool,
    /// Binary, or too large to count: there are no line counts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub uncounted: bool,
    /// Changes whenever the file in the working copy does.
    #[serde(default)]
    pub version: String,
}

/// A file whose changes are asked for, as [`DiffFile`] named it.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PatchRequest {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    #[serde(default)]
    pub untracked: bool,
    /// Where to go on, from [`FilePatch::next`]; 0 for the start.
    #[serde(default)]
    pub offset: u64,
}

/// The changes in one file, or a part of them.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FilePatch {
    pub path: String,
    /// The version these are of: parts of different versions do not fit together.
    pub version: String,
    /// Unified diff text: whole lines, very long ones cut short.
    pub patch: String,
    /// There is more, from here on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of [`Request::ListDir`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DirListing {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub dirs: Vec<DirEntry>,
    #[serde(default)]
    pub is_git: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DirEntry {
    pub name: String,
    #[serde(default)]
    pub is_git: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_lines() {
        let parsed = parse_env_file(
            "# settings\n\nSHEPHERD_LISTEN=127.0.0.1:7701\nexport SHEPHERD_PUBLIC_URL=\"https://shepherd.example.com\"\nSHEPHERD_DATA_DIR='/srv/a b'\nEMPTY=\nnonsense\n=x\n",
        );
        let expected =
            [("SHEPHERD_LISTEN", "127.0.0.1:7701"), ("SHEPHERD_PUBLIC_URL", "https://shepherd.example.com"), ("SHEPHERD_DATA_DIR", "/srv/a b"), ("EMPTY", "")];
        assert_eq!(parsed, expected.map(|(k, v)| (k.to_owned(), v.to_owned())));
    }
}
