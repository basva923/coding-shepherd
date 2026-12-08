//! The seam between the worker's session machinery and a concrete coding
//! agent. Adding an agent means adding a variant
//! to [`BackendSession`] and a module that turns its native stream into
//! [`BackendEvent`]s — nothing else in the worker or the server changes.

pub use crate::pictures::Picture;
use serde_json::Value;
use shepherd_protocol::{CommandInfo, Delivery, SessionKind, SessionState};
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;

/// A tool the host process exposes to an agent session.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Value,
    /// The tool only looks things up. Such tools are also offered where
    /// nothing may change, as in a side question.
    pub read_only: bool,
}

#[derive(Debug, Clone)]
pub struct ToolResult {
    pub ok: bool,
    pub text: String,
}

impl ToolResult {
    pub fn ok(text: impl Into<String>) -> Self {
        Self { ok: true, text: text.into() }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self { ok: false, text: text.into() }
    }
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Implemented by whoever embeds the worker and wants to give sessions extra
/// tools. The orchestrator server uses this for its session-management tools.
pub trait ToolHost: Send + Sync + 'static {
    /// Tools offered to a session of this kind (may be empty).
    fn tools(&self, kind: SessionKind) -> Vec<ToolDef>;
    /// The instructions (system prompt) for sessions of this kind, when the
    /// host defines them. Asked every time an agent attaches, so they are
    /// never stale and never stored with the session.
    fn instructions(&self, _kind: SessionKind) -> Option<String> {
        None
    }
    /// Run a tool on behalf of `session_id`.
    fn call(&self, session_id: String, name: String, args: Value) -> BoxFuture<ToolResult>;
}

/// How long an agent gets to answer that it stops a turn.
pub const STOP_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);
/// How long it gets to show that it answers at all, when it did not.
pub const ANSWERS_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// What a backend reports to the session actor.
#[derive(Debug)]
pub enum BackendEvent {
    /// Becomes a stored trace event.
    Persist {
        kind: &'static str,
        data: Value,
    },
    /// Streamed to viewers only.
    Live {
        kind: &'static str,
        data: Value,
    },
    State(SessionState, Option<String>),
    /// The backend connection died; the session re-attaches on next use.
    Detached(String),
}

pub type EventSink = mpsc::UnboundedSender<BackendEvent>;

/// A copy of a conversation that its agent still has to make: of the
/// conversation `native_id`, up to and including its entry `upto`. (Claude
/// Code copies when a process starts; GitHub Copilot at once, so a session
/// of its never waits for one.)
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CopyOf {
    pub native_id: String,
    pub upto: String,
}

/// A live agent session on some backend.
pub enum BackendSession {
    Copilot(crate::copilot::CopilotSession),
    Claude(crate::claude::ClaudeSession),
    Mock(crate::mock::MockSession),
}

impl BackendSession {
    /// The backend's own id for the session, needed to resume it later.
    pub fn native_id(&self) -> String {
        match self {
            Self::Copilot(s) => s.native_id().to_owned(),
            Self::Claude(s) => s.native_id().to_owned(),
            Self::Mock(s) => s.native_id().to_owned(),
        }
    }

    /// Give the agent a message, with the pictures that came with it. `id`
    /// names a message that begins a turn: the agent keeps the name with
    /// the message in its own record of the conversation, which is how the
    /// message is found there to fork the conversation above it.
    pub async fn send(&self, id: Option<&str>, text: &str, mode: Delivery, pictures: Vec<Picture>) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.send(id, text, mode, pictures).await,
            Self::Claude(s) => s.send(id, text, mode, pictures).await,
            Self::Mock(s) => s.send(id, text, mode, pictures).await,
        }
    }

    /// Stop the running turn. `Ok`: the agent is stopping it, or did not
    /// answer and was let go of (the session is told, and attaches an agent
    /// again with the next message). `Err`: the agent said it could not.
    /// Either way it returns within [`STOP_WITHIN`], give or take: a stop
    /// that waits for an agent that hangs is no stop.
    pub async fn abort(&self) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.abort().await,
            Self::Claude(s) => s.abort().await,
            Self::Mock(s) => s.abort().await,
        }
    }

    /// The agent's own slash commands.
    pub async fn commands(&self) -> Result<Vec<CommandInfo>, String> {
        match self {
            Self::Copilot(s) => s.commands().await,
            Self::Claude(s) => Ok(s.commands()),
            Self::Mock(s) => Ok(s.commands()),
        }
    }

    /// Run one of them. Its effect arrives as events.
    pub fn command(&self, name: &str, input: &str) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.command(name, input),
            Self::Claude(s) => s.command(name, input),
            Self::Mock(s) => s.command(name, input),
        }
    }

    /// Answer a side question from a copy of the conversation. Returns at
    /// once; the answer arrives as [`shepherd_protocol::kind::ASIDE_DONE`].
    pub fn aside(&self, id: &str, question: &str) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.aside(id, question),
            Self::Claude(s) => s.aside(id, question),
            Self::Mock(s) => s.aside(id, question),
        }
    }

    pub async fn set_model(&self, model: &str, effort: Option<&str>, tier: Option<&str>) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.set_model(model, effort, tier).await,
            // Claude Code has no tiers: a larger window is a model of its own.
            Self::Claude(s) => s.set_model(model, effort).await,
            Self::Mock(s) => s.set_model(model, effort, tier).await,
        }
    }

    pub fn set_auto_approve(&self, auto: bool) {
        match self {
            Self::Copilot(s) => s.set_auto_approve(auto),
            Self::Claude(s) => s.set_auto_approve(auto),
            Self::Mock(s) => s.set_auto_approve(auto),
        }
    }

    /// True while the agent is blocked on a permission decision or an answer.
    pub fn is_waiting(&self) -> bool {
        match self {
            Self::Copilot(s) => s.is_waiting(),
            Self::Claude(s) => s.is_waiting(),
            Self::Mock(s) => s.is_waiting(),
        }
    }

    pub async fn permission(&self, request_id: &str, allow: bool, by: &str) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.permission(request_id, allow, by).await,
            Self::Claude(s) => s.permission(request_id, allow, by).await,
            Self::Mock(s) => s.permission(request_id, allow, by).await,
        }
    }

    pub async fn answer(&self, request_id: &str, answer: &str) -> Result<(), String> {
        match self {
            Self::Copilot(s) => s.answer(request_id, answer).await,
            Self::Claude(s) => s.answer(request_id, answer).await,
            Self::Mock(s) => s.answer(request_id, answer).await,
        }
    }

    /// Release the session on the backend (history stays resumable there).
    pub async fn close(&self) {
        match self {
            Self::Copilot(s) => s.close().await,
            Self::Claude(s) => s.close().await,
            Self::Mock(s) => s.close().await,
        }
    }
}
