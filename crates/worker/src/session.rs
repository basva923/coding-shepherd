//! One actor per session. The actor is the only writer of the session's
//! event sequence, which gives a total order without locks and makes resume
//! after a dropped connection a matter of "send everything after seq N".
//!
//! Durability: every stored event is appended to a small spool file before it
//! is sent. The server acknowledges what it has committed; acknowledged
//! events are dropped from the spool. After a reconnect (or a worker
//! restart) whatever is still in the spool is sent again — the server
//! ignores duplicates by `(session, seq)`.

use crate::backend::{BackendEvent, BackendSession};
use crate::{Shared, external, git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shepherd_protocol::{CommandInfo, Delivery, DiffMode, DiffResult, Event, PermissionMode, SessionSpec, SessionState, ToServer, kind, now_ms};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// Streamed text is batched for this long before it is forwarded.
const DELTA_WINDOW: Duration = Duration::from_millis(40);
const RESEND_BATCH: usize = 200;
/// Events are resent in messages of about this size at most, and a single
/// event is cut down to [`MAX_EVENT`]: the server refuses messages beyond a
/// few megabytes, and a trace is no place for megabytes of one tool call.
const RESEND_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENT: usize = 1024 * 1024;
/// What is kept of each long text in an event that was too large.
const KEPT_TEXT: usize = 16 * 1024;

/// Shorten every long text in `value` (head and tail are kept).
fn shrink(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > KEPT_TEXT * 2 => {
            let mut head = KEPT_TEXT;
            while !text.is_char_boundary(head) {
                head -= 1;
            }
            let mut tail = text.len() - KEPT_TEXT;
            while !text.is_char_boundary(tail) {
                tail += 1;
            }
            *text = format!("{}\n… [{} bytes left out] …\n{}", &text[..head], tail - head, &text[tail..]);
        }
        Value::Array(items) => items.iter_mut().for_each(shrink),
        Value::Object(fields) => fields.values_mut().for_each(shrink),
        _ => {}
    }
}
/// Side questions one session answers at a time.
const MAX_ASIDES: usize = 3;
/// What the agent writes to its transcript this soon after its turn here
/// ended is still that turn's (a CLI may write its last lines late).
const SETTLE: Duration = Duration::from_secs(3);

pub enum Cmd {
    /// First command of a new session: prepare the working copy. `idle`
    /// when no first message follows, so the session shows as ready.
    Init {
        idle: bool,
    },
    Send {
        text: String,
        mode: Delivery,
        source: String,
        /// For a spoken message that cut the reply short: how far it was heard.
        heard: Option<String>,
    },
    /// Run one of the agent's own slash commands.
    Command {
        name: String,
        input: String,
        source: String,
    },
    /// A side question, answered from a copy of the conversation.
    Aside {
        id: String,
        question: String,
    },
    /// Instructions or tools changed: attach the agent anew before its next turn.
    Refresh,
    Abort,
    Configure {
        model: Option<String>,
        effort: Option<String>,
        permission_mode: Option<PermissionMode>,
    },
    Permission {
        request_id: String,
        allow: bool,
        by: String,
    },
    Answer {
        request_id: String,
        answer: String,
    },
    Close {
        delete: bool,
    },
    Ack(u64),
    /// The server holds everything up to this seq; send the rest.
    Resync(u64),
    Diff {
        mode: DiffMode,
        reply: oneshot::Sender<DiffResult>,
    },
    /// The agent's slash commands.
    Commands {
        reply: oneshot::Sender<Result<Vec<CommandInfo>, String>>,
    },
    /// The directory the session works in (its worktree when isolated).
    Cwd {
        reply: oneshot::Sender<Result<PathBuf, String>>,
    },
    /// The agent's own transcript of the conversation changed.
    Sync,
}

/// What survives a worker restart.
#[derive(Serialize, Deserialize, Default)]
pub struct Meta {
    pub spec: SessionSpec,
    /// Directory the agent actually runs in (the worktree when isolated).
    #[serde(default)]
    pub cwd: String,
    /// The backend's own session id, for resuming.
    #[serde(default)]
    pub native_id: Option<String>,
    #[serde(default)]
    pub next_seq: u64,
    #[serde(default)]
    pub state: Option<SessionState>,
    /// Commit the working copy was at when the session started.
    #[serde(default)]
    pub start_head: Option<String>,
    /// Set when the worker created a worktree for the session.
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub initialized: bool,
    /// Side questions that were asked and not answered yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asides: Vec<String>,
    /// How much of the agent's own transcript (bytes) is in the trace:
    /// what lies beyond it was done outside Shepherd, unless the agent is
    /// attached here (see `crate::external`).
    #[serde(default)]
    pub transcript_offset: u64,
}

impl Meta {
    pub fn load(dir: &Path) -> Option<Meta> {
        let bytes = std::fs::read(dir.join("meta.json")).ok()?;
        let mut meta: Meta = serde_json::from_slice(&bytes).ok()?;
        let recorded = serde_json::from_slice::<Value>(&bytes).ok()?.get("transcript_offset").is_some();
        if !recorded {
            meta.mark_transcript_as_traced(|meta| {
                let native_id = meta.native_id.as_deref()?;
                external::transcript(&meta.spec.backend, native_id, &meta.cwd, true)
            });
        }
        Some(meta)
    }

    /// Written before transcripts were followed: everything the agent's
    /// transcript holds was done here and is in the trace already.
    fn mark_transcript_as_traced(&mut self, transcript: impl Fn(&Meta) -> Option<PathBuf>) {
        self.transcript_offset = transcript(self).and_then(|path| external::complete_len(&path)).unwrap_or(0);
    }

    fn save(&self, dir: &Path) {
        // Write-then-rename so a crash never leaves a half-written file.
        let tmp = dir.join("meta.json.tmp");
        let ok = serde_json::to_vec_pretty(self)
            .ok()
            .and_then(|bytes| std::fs::write(&tmp, bytes).ok())
            .and_then(|_| std::fs::rename(&tmp, dir.join("meta.json")).ok());
        if ok.is_none() {
            shepherd_protocol::warn!("could not save session metadata in {}", dir.display());
        }
    }
}

/// Unacknowledged events, mirrored in `spool.jsonl`.
struct Spool {
    path: PathBuf,
    file: Option<std::fs::File>,
    unacked: VecDeque<Event>,
}

impl Spool {
    fn open(dir: &Path) -> Spool {
        let path = dir.join("spool.jsonl");
        let unacked = std::fs::read_to_string(&path).map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()).unwrap_or_default();
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
        Spool { path, file, unacked }
    }

    fn last_seq(&self) -> u64 {
        self.unacked.back().map(|e| e.seq).unwrap_or(0)
    }

    fn push(&mut self, event: Event) {
        if let Some(file) = self.file.as_mut()
            && let Ok(mut line) = serde_json::to_vec(&event)
        {
            line.push(b'\n');
            let _ = file.write_all(&line);
        }
        self.unacked.push_back(event);
    }

    fn ack(&mut self, seq: u64) {
        let before = self.unacked.len();
        while self.unacked.front().is_some_and(|e| e.seq <= seq) {
            self.unacked.pop_front();
        }
        // Once fully acknowledged the file can simply be emptied; that keeps
        // it from growing without ever rewriting it mid-stream.
        if before > 0 && self.unacked.is_empty() {
            self.file = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&self.path).ok();
        }
    }
}

struct Delta {
    kind: &'static str,
    id: String,
    text: String,
    deadline: Instant,
}

pub struct Actor {
    id: String,
    dir: PathBuf,
    meta: Meta,
    shared: Arc<Shared>,
    backend: Option<BackendSession>,
    sink: mpsc::UnboundedSender<BackendEvent>,
    spool: Spool,
    next_seq: u64,
    state: Option<SessionState>,
    delta: Option<Delta>,
    /// The reply being streamed, by message id: its start is held back
    /// until it is clear that it is not the mark of a spoken message.
    unmark: Option<(String, shepherd_protocol::voice::Unmark)>,
    /// Open questions, oldest first, so a plain reply can answer one.
    questions: Vec<String>,
    /// Detach the agent as soon as its turn is over (see [`Cmd::Refresh`]).
    refresh: bool,
    /// Reads the agent's transcript; kept between reads of a growing file.
    importer: Option<external::Importer>,
    /// Where the agent keeps its transcript, once known.
    transcript: Option<PathBuf>,
    /// Time of the newest event imported from it.
    imported_ts: i64,
    /// A turn here ended; until then, what the transcript gains is its own.
    settle: Option<Instant>,
}

/// Start the actor for a session directory and return its mailbox.
/// `known_seq` is the highest seq the server is known to hold.
pub fn spawn(shared: Arc<Shared>, id: String, dir: PathBuf, meta: Meta, known_seq: u64, fresh_process: bool) -> mpsc::UnboundedSender<Cmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    let (sink, events) = mpsc::unbounded_channel();
    let spool = Spool::open(&dir);
    let next_seq = meta.next_seq.max(known_seq + 1).max(spool.last_seq() + 1).max(1);
    let mut actor = Actor {
        state: meta.state,
        id,
        dir,
        meta,
        shared,
        backend: None,
        sink,
        spool,
        next_seq,
        delta: None,
        unmark: None,
        questions: Vec::new(),
        refresh: false,
        importer: None,
        transcript: None,
        imported_ts: 0,
        settle: None,
    };
    tokio::spawn(async move {
        // A turn cannot survive a worker restart: say so instead of leaving
        // the session looking busy forever. The same goes for side questions.
        if fresh_process && actor.state.is_some_and(SessionState::is_active) {
            actor.set_state(SessionState::Idle, Some("the worker restarted; the turn was interrupted".into()));
        }
        if fresh_process {
            for id in std::mem::take(&mut actor.meta.asides) {
                actor.persist(kind::ASIDE_DONE, json!({"id": id, "error": "the worker restarted before this was answered"}));
            }
            actor.save_meta();
        }
        actor.run(rx, events).await;
    });
    tx
}

impl Actor {
    async fn run(&mut self, mut commands: mpsc::UnboundedReceiver<Cmd>, mut events: mpsc::UnboundedReceiver<BackendEvent>) {
        loop {
            let deadline = self.delta.as_ref().map(|d| d.deadline);
            let settle = self.settle;
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    if !self.on_command(command).await {
                        break;
                    }
                }
                Some(event) = events.recv() => {
                    self.on_backend(event);
                    self.refresh_when_idle().await;
                }
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => self.flush_delta(),
                _ = async { tokio::time::sleep_until(settle.unwrap()).await }, if settle.is_some() => {
                    self.settle = None;
                    self.absorb();
                }
            }
        }
        self.flush_delta();
        self.detach().await;
        self.shared.mark_active(&self.id, false);
        self.shared.forget(&self.id);
    }

    // ---- event plumbing ----------------------------------------------------

    fn persist(&mut self, kind: &str, data: Value) {
        self.persist_at(kind, data, now_ms());
    }

    fn persist_at(&mut self, kind: &str, data: Value, ts: i64) {
        self.flush_delta();
        let event = self.stored(kind, data, ts);
        self.shared.send(ToServer::Events { session_id: self.id.clone(), events: vec![event] });
    }

    /// Number an event and spool it.
    fn stored(&mut self, kind: &str, mut data: Value, ts: i64) -> Event {
        if data.to_string().len() > MAX_EVENT {
            shrink(&mut data);
        }
        let event = Event { seq: self.next_seq, ts, kind: kind.to_owned(), data };
        self.next_seq += 1;
        self.spool.push(event.clone());
        event
    }

    /// Store events taken from the agent's transcript, keeping their times.
    fn persist_imported(&mut self, mut imported: Vec<external::Imported>) {
        if imported.is_empty() {
            return;
        }
        // Some entries carry no time (a title): they get the time of what
        // follows them, else of what came before.
        let mut next = 0;
        for item in imported.iter_mut().rev() {
            if item.ts > 0 {
                next = item.ts;
            } else {
                item.ts = if next > 0 {
                    next
                } else if self.imported_ts > 0 {
                    self.imported_ts
                } else {
                    now_ms()
                };
            }
        }
        self.flush_delta();
        let events: Vec<Event> = imported
            .into_iter()
            .map(|item| {
                self.imported_ts = self.imported_ts.max(item.ts);
                self.stored(item.kind, item.data, item.ts)
            })
            .collect();
        self.send_batched(&events);
        self.save_meta();
    }

    /// Send events in messages bounded by count and by size.
    fn send_batched(&self, events: &[Event]) {
        let mut batch: Vec<Event> = Vec::new();
        let mut bytes = 0;
        for event in events {
            let size = event.data.to_string().len() + 64;
            if !batch.is_empty() && (batch.len() >= RESEND_BATCH || bytes + size > RESEND_BYTES) {
                self.shared.send(ToServer::Events { session_id: self.id.clone(), events: std::mem::take(&mut batch) });
                bytes = 0;
            }
            bytes += size;
            batch.push(event.clone());
        }
        if !batch.is_empty() {
            self.shared.send(ToServer::Events { session_id: self.id.clone(), events: batch });
        }
    }

    fn live(&mut self, kind: &'static str, data: Value) {
        let is_text = matches!(kind, kind::ASSISTANT_DELTA | kind::REASONING_DELTA | kind::TOOL_DELTA);
        if !is_text {
            self.shared.send(ToServer::Live { session_id: self.id.clone(), kind: kind.to_owned(), data });
            return;
        }
        let id = data.get("id").and_then(Value::as_str).unwrap_or_default();
        let text = data.get("text").and_then(Value::as_str).unwrap_or_default();
        match self.delta.as_mut() {
            Some(delta) if delta.kind == kind && delta.id == id => delta.text.push_str(text),
            _ => {
                self.flush_delta();
                self.delta = Some(Delta { kind, id: id.to_owned(), text: text.to_owned(), deadline: Instant::now() + DELTA_WINDOW });
            }
        }
    }

    fn flush_delta(&mut self) {
        if let Some(delta) = self.delta.take() {
            self.shared.send(ToServer::Live { session_id: self.id.clone(), kind: delta.kind.to_owned(), data: json!({"id": delta.id, "text": delta.text}) });
        }
    }

    fn set_state(&mut self, state: SessionState, reason: Option<String>) {
        self.set_state_at(state, reason, now_ms());
    }

    fn set_state_at(&mut self, state: SessionState, reason: Option<String>, ts: i64) {
        if self.state == Some(state) {
            return;
        }
        self.state = Some(state);
        self.shared.mark_active(&self.id, state.is_active());
        self.persist_at(kind::STATE, json!({"state": state, "reason": reason}), ts);
        self.save_meta();
    }

    fn save_meta(&mut self) {
        self.meta.state = self.state;
        self.meta.next_seq = self.next_seq;
        self.meta.save(&self.dir);
    }

    fn fail(&mut self, message: String) {
        self.persist(kind::ERROR, json!({"message": message}));
        self.set_state(SessionState::Error, Some(message));
    }

    /// A complete reply of the agent, as it is stored and shown: without
    /// the mark of a spoken message, which a model that is sent it tends to
    /// repeat. Whatever the agent, its replies pass here.
    fn said(&mut self, mut data: Value) -> Value {
        self.unmark = None;
        if let Some(text) = data.get("text").and_then(Value::as_str) {
            let shown = shepherd_protocol::voice::unmarked(text);
            if shown.len() != text.len() {
                data["text"] = json!(shown);
            }
        }
        data
    }

    /// A piece of a reply that is being streamed, likewise; `None` while
    /// there is nothing to show yet.
    fn saying(&mut self, mut data: Value) -> Option<Value> {
        let id = data.get("id").and_then(Value::as_str).unwrap_or_default();
        if self.unmark.as_ref().is_none_or(|(current, _)| current != id) {
            self.unmark = Some((id.to_owned(), Default::default()));
        }
        let (_, unmark) = self.unmark.as_mut()?;
        let shown = unmark.push(data.get("text").and_then(Value::as_str).unwrap_or_default());
        if shown.is_empty() {
            return None;
        }
        data["text"] = json!(shown);
        Some(data)
    }

    fn on_backend(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::Persist { kind, data } => {
                let id = data.get("id").and_then(Value::as_str);
                if kind == kind::QUESTION
                    && let Some(id) = id
                {
                    self.questions.push(id.to_owned());
                }
                if kind == kind::ASIDE_DONE {
                    // An answer nobody is waiting for (asked twice, or already given up) is dropped.
                    let Some(index) = id.and_then(|id| self.meta.asides.iter().position(|open| open == id)) else { return };
                    self.meta.asides.swap_remove(index);
                    self.persist(kind, data);
                    self.save_meta();
                    return;
                }
                let data = if kind == kind::ASSISTANT { self.said(data) } else { data };
                self.persist(kind, data);
            }
            BackendEvent::Live { kind: kind::ASSISTANT_DELTA, data } => {
                if let Some(data) = self.saying(data) {
                    self.live(kind::ASSISTANT_DELTA, data);
                }
            }
            BackendEvent::Live { kind, data } => self.live(kind, data),
            BackendEvent::State(state, reason) => {
                // "Running" reports must not hide that the agent is blocked.
                let blocked = self.backend.as_ref().is_some_and(BackendSession::is_waiting);
                let state = if state == SessionState::Running && blocked { SessionState::Waiting } else { state };
                if !state.is_active() {
                    self.questions.clear();
                    // The turn is in the agent's transcript too: it is not news.
                    self.absorb();
                    self.settle = Some(Instant::now() + SETTLE);
                }
                self.set_state(state, reason);
            }
            BackendEvent::Detached(reason) => {
                self.backend = None;
                self.questions.clear();
                self.absorb();
                if self.state.is_some_and(SessionState::is_active) {
                    self.fail(reason);
                }
            }
        }
    }

    // ---- commands ------------------------------------------------------------

    /// Returns false when the actor should stop.
    async fn on_command(&mut self, command: Cmd) -> bool {
        match command {
            Cmd::Init { idle } => match self.init().await {
                Ok(()) => {
                    // A conversation started elsewhere: bring in what it holds.
                    if self.meta.spec.resume.is_some() {
                        self.import().await;
                    }
                    if idle {
                        let ts = if self.imported_ts > 0 { self.imported_ts } else { now_ms() };
                        self.set_state_at(SessionState::Idle, None, ts);
                    }
                }
                Err(message) => self.fail(message),
            },
            Cmd::Sync => self.sync().await,
            Cmd::Send { text, mode, source, heard } => self.send(text, mode, source, heard).await,
            Cmd::Command { name, input, source } => self.command(name, input, source).await,
            Cmd::Aside { id, question } => self.aside(id, question).await,
            Cmd::Refresh => {
                self.refresh = self.backend.is_some();
                self.refresh_when_idle().await;
            }
            Cmd::Abort => match &self.backend {
                Some(backend) => {
                    if let Err(e) = backend.abort().await {
                        self.persist(kind::ERROR, json!({"message": format!("could not stop: {e}")}));
                    }
                }
                None => self.set_state(SessionState::Idle, None),
            },
            Cmd::Configure { model, effort, permission_mode } => self.configure(model, effort, permission_mode).await,
            Cmd::Permission { request_id, allow, by } => {
                let result = match &self.backend {
                    Some(backend) => backend.permission(&request_id, allow, &by).await,
                    None => Err("the session is not attached to an agent".into()),
                };
                match result {
                    Ok(()) => {
                        self.persist(kind::PERMISSION_DONE, json!({"id": request_id, "allow": allow, "by": by}));
                        self.unblock();
                    }
                    Err(e) => self.persist(kind::ERROR, json!({"message": format!("permission decision failed: {e}")})),
                }
            }
            Cmd::Answer { request_id, answer } => self.answer(request_id, answer).await,
            Cmd::Close { delete } => {
                self.flush_delta();
                self.detach().await;
                self.set_state(SessionState::Closed, None);
                if delete {
                    self.delete_files().await;
                }
                return false;
            }
            Cmd::Ack(seq) => self.spool.ack(seq),
            Cmd::Resync(seq) => {
                self.spool.ack(seq);
                self.next_seq = self.next_seq.max(seq + 1);
                let unacked: Vec<Event> = self.spool.unacked.iter().cloned().collect();
                self.send_batched(&unacked);
            }
            Cmd::Commands { reply } => {
                let commands = match self.attach().await {
                    Ok(()) => match &self.backend {
                        Some(backend) => backend.commands().await,
                        None => Err("no agent attached".into()),
                    },
                    Err(e) => Err(e),
                };
                let _ = reply.send(commands);
            }
            Cmd::Cwd { reply } => {
                let cwd =
                    if self.meta.initialized { Ok(PathBuf::from(&self.meta.cwd)) } else { Err("the session's working directory is not ready".to_owned()) };
                let _ = reply.send(cwd);
            }
            Cmd::Diff { mode, reply } => {
                // Diffs can be slow on big repositories; never block the actor.
                let (cwd, start) = (PathBuf::from(&self.meta.cwd), self.meta.start_head.clone());
                tokio::spawn(async move {
                    let _ = reply.send(crate::diff::list(&cwd, mode, start.as_deref()).await);
                });
            }
        }
        true
    }

    /// Resolve the working directory, create the worktree if asked to, and
    /// remember where the session started.
    async fn init(&mut self) -> Result<(), String> {
        let requested = git::expand_home(&self.meta.spec.cwd, &self.shared.home);
        let requested = tokio::fs::canonicalize(&requested).await.map_err(|e| format!("working directory {} is not usable: {e}", requested.display()))?;
        if !requested.is_dir() {
            return Err(format!("{} is not a directory", requested.display()));
        }
        self.shared.check_project(&requested)?;

        let mut cwd = requested.clone();
        if let Some(wanted) = self.meta.spec.worktree.clone() {
            let root = git::repo_root(&requested)
                .await
                .ok_or_else(|| format!("{} is not a git repository, so it cannot get its own worktree", requested.display()))?;
            let short = self.id.rsplit('_').next().unwrap_or(&self.id);
            let short = &short[short.len().saturating_sub(8)..];
            let repo_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
            let branch = wanted.branch.filter(|b| !b.trim().is_empty()).unwrap_or_else(|| format!("shepherd/{short}"));
            let target = self.shared.state_dir.join("worktrees").join(format!("{repo_name}-{short}"));
            let worktree = git::add_worktree(&root, &target, &branch, wanted.base.as_deref()).await?;
            // Keep the same sub-directory inside the new checkout.
            cwd = match requested.strip_prefix(&root) {
                Ok(relative) => worktree.path.join(relative),
                Err(_) => worktree.path.clone(),
            };
            self.meta.worktree = Some(worktree.path.to_string_lossy().into_owned());
            self.meta.repo_root = Some(root.to_string_lossy().into_owned());
            self.persist(
                kind::INFO,
                json!({"sub": "worktree", "text": format!("Working in its own worktree on branch {}", worktree.branch), "path": worktree.path, "branch": worktree.branch}),
            );
        }
        self.meta.start_head = git::head_commit(&cwd).await;
        self.meta.cwd = cwd.to_string_lossy().into_owned();
        self.meta.initialized = true;
        self.save_meta();
        Ok(())
    }

    async fn attach(&mut self) -> Result<(), String> {
        if self.backend.is_some() {
            return Ok(());
        }
        if !self.meta.initialized {
            return Err("the session's working directory could not be prepared".into());
        }
        // Continuing a conversation: never while another process has it
        // open (two writers would fork it), and only with what was done in
        // it elsewhere in the trace first.
        if let Some(native_id) = self.meta.native_id.clone()
            && external::Importer::new(&self.meta.spec.backend).is_some()
        {
            if let Some(pid) = external::foreign_holder(&self.meta.spec.backend, &native_id) {
                return Err(format!(
                    "this conversation is open in another {} process on this machine (pid {pid}); close it there, then send again",
                    agent_name(&self.meta.spec.backend)
                ));
            }
            self.import().await;
        }
        let resume = self.meta.native_id.clone();
        let backend = match self.open_backend(resume.as_deref()).await {
            Ok(backend) => backend,
            Err(first) if resume.is_some() => {
                // The agent's own state can be gone (cleaned up, other
                // machine). Keep the trace and continue with a fresh agent.
                let backend = self.open_backend(None).await.map_err(|second| format!("{first}; starting fresh also failed: {second}"))?;
                self.persist(
                    kind::INFO,
                    json!({"sub": "resume", "text": "The agent's earlier conversation state was not available; continuing with a fresh agent session."}),
                );
                backend
            }
            Err(e) => return Err(e),
        };
        let native_id = backend.native_id();
        if self.meta.native_id.as_deref() != Some(native_id.as_str()) {
            // A new conversation: its transcript starts empty.
            self.meta.transcript_offset = 0;
            self.transcript = None;
            self.importer = None;
        }
        self.shared.remember_native(&native_id, &self.id, &self.meta.spec.backend, &self.meta.cwd, self.meta.transcript_offset);
        self.meta.native_id = Some(native_id);
        self.backend = Some(backend);
        self.save_meta();
        Ok(())
    }

    /// Release the agent. What it wrote to its transcript is in the trace.
    async fn detach(&mut self) {
        if let Some(backend) = self.backend.take() {
            backend.close().await;
            self.absorb();
        }
    }

    // ---- the agent's own transcript (see `crate::external`) --------------------

    fn transcript_path(&mut self) -> Option<PathBuf> {
        if self.transcript.is_none() {
            let native_id = self.meta.native_id.as_deref()?;
            self.transcript = external::transcript(&self.meta.spec.backend, native_id, &self.meta.cwd, true);
        }
        self.transcript.clone()
    }

    /// The transcript changed. During a turn here that is the agent's own
    /// work. Otherwise it was done elsewhere (the agent here only writes
    /// during its turns), and is imported.
    async fn sync(&mut self) {
        if !self.meta.initialized || self.meta.native_id.is_none() {
            return;
        }
        if self.backend.is_some() && (self.state.is_some_and(SessionState::is_active) || self.settle.is_some()) {
            self.absorb();
            return;
        }
        // Someone continued the conversation elsewhere: the agent attached
        // here does not know that part, so it is attached anew (resuming
        // with all of it) as soon as nothing is in flight.
        if self.import().await && self.backend.is_some() {
            self.refresh = true;
            self.refresh_when_idle().await;
        }
    }

    /// Mark everything the transcript holds as being in the trace: what the
    /// agent wrote while it worked here. A line still being written is left.
    fn absorb(&mut self) {
        let Some(path) = self.transcript_path() else { return };
        let Some(end) = external::complete_len(&path) else { return };
        if end != self.meta.transcript_offset {
            self.meta.transcript_offset = end;
            self.save_meta();
        }
    }

    /// Import what the transcript holds beyond the trace, a part at a time.
    /// True when that includes something a person said.
    async fn import(&mut self) -> bool {
        let Some(path) = self.transcript_path() else { return false };
        // Imports read whole files: a few at a time on the whole worker.
        let Ok(_permit) = self.shared.imports.clone().acquire_owned().await else { return false };
        let mut spoke = false;
        loop {
            let Some(mut importer) = self.importer.take().or_else(|| external::Importer::new(&self.meta.spec.backend)) else { return spoke };
            let (file, offset) = (path.clone(), self.meta.transcript_offset);
            let Ok((importer, result)) = tokio::task::spawn_blocking(move || {
                let result = external::read(&file, offset, &mut importer);
                (importer, result)
            })
            .await
            else {
                return spoke;
            };
            self.importer = Some(importer);
            let (events, end, more) = match result {
                Ok(read) => read,
                Err(e) => {
                    shepherd_protocol::debug!("cannot read {}: {e}", path.display());
                    return spoke;
                }
            };
            self.meta.transcript_offset = end;
            spoke |= events.iter().any(|e| e.kind == kind::USER);
            if events.is_empty() {
                self.save_meta();
            } else {
                self.persist_imported(events);
            }
            if !more {
                return spoke;
            }
        }
    }

    async fn open_backend(&self, resume: Option<&str>) -> Result<BackendSession, String> {
        let spec = &self.meta.spec;
        match spec.backend.as_str() {
            "copilot" => {
                let context = crate::copilot::SessionContext { session_id: &self.id, spec, cwd: &self.meta.cwd };
                self.shared.copilot.open(context, resume, self.shared.tool_host.clone(), self.sink.clone()).await.map(BackendSession::Copilot)
            }
            "claude" => {
                let context = crate::copilot::SessionContext { session_id: &self.id, spec, cwd: &self.meta.cwd };
                self.shared.claude.open(context, resume, self.shared.tool_host.clone(), self.sink.clone()).await.map(BackendSession::Claude)
            }
            "mock" if self.shared.enable_mock => {
                let options = crate::mock::MockOptions {
                    session_id: self.id.clone(),
                    kind: spec.kind,
                    cwd: self.meta.cwd.clone(),
                    auto_approve: spec.permission_mode == PermissionMode::Auto,
                    tool_host: self.shared.tool_host.clone(),
                };
                Ok(BackendSession::Mock(crate::mock::MockSession::open(resume, options, self.sink.clone())))
            }
            other => Err(format!("the \"{other}\" agent is not available on this worker")),
        }
    }

    async fn send(&mut self, text: String, mode: Delivery, source: String, heard: Option<String>) {
        // A reply to a session that is waiting on a question answers it.
        if let Some(question) = self.questions.first().cloned() {
            self.answer(question, text).await;
            return;
        }
        let mut said = json!({"text": text, "source": source, "mode": mode});
        if heard.is_some() {
            said["interrupted"] = json!(true);
        }
        self.persist(kind::USER, said);
        if let Err(message) = self.attach().await {
            self.fail(message);
            return;
        }
        if !self.state.is_some_and(SessionState::is_active) {
            self.set_state(SessionState::Running, None);
        }
        // The trace keeps what was said; the agent is also told it was spoken,
        // so it can answer in a way that works when read aloud — and how
        // much of its last reply was heard, when this cut it short.
        let wire_text = shepherd_protocol::voice::wire_text(&text, &source, heard.as_deref());
        let result = match &self.backend {
            Some(backend) => backend.send(&wire_text, mode).await,
            None => Err("no agent attached".into()),
        };
        if let Err(message) = result {
            // A dead agent process surfaces here first; drop it so the next
            // message re-attaches instead of failing the same way.
            self.backend = None;
            self.absorb();
            self.fail(format!("could not deliver the message: {message}"));
        }
    }

    /// A slash command of the agent itself. The trace records what was
    /// typed; what the command does arrives from the backend as events.
    async fn command(&mut self, name: String, input: String, source: String) {
        let typed = if input.trim().is_empty() { format!("/{name}") } else { format!("/{name} {}", input.trim()) };
        self.persist(kind::USER, json!({"text": typed, "source": source, "mode": Delivery::Enqueue, "command": true}));
        if let Err(message) = self.attach().await {
            self.fail(message);
            return;
        }
        let result = match &self.backend {
            Some(backend) => backend.command(&name, &input),
            None => Err("no agent attached".into()),
        };
        if let Err(message) = result {
            self.persist(kind::INFO, json!({"sub": "command", "command": name, "text": message}));
        }
    }

    /// A side question: recorded in the trace, answered by the backend from
    /// a copy of the conversation. The session's own turn is not involved.
    async fn aside(&mut self, id: String, question: String) {
        if self.meta.asides.contains(&id) {
            return;
        }
        self.persist(kind::ASIDE, json!({"id": id, "question": question}));
        let started = if self.meta.asides.len() >= MAX_ASIDES {
            Err("wait for the earlier side questions to be answered".to_owned())
        } else {
            match self.attach().await {
                Ok(()) => match &self.backend {
                    Some(backend) => backend.aside(&id, &question),
                    None => Err("no agent attached".into()),
                },
                Err(e) => Err(e),
            }
        };
        match started {
            Ok(()) => {
                self.meta.asides.push(id);
                self.save_meta();
            }
            Err(error) => self.persist(kind::ASIDE_DONE, json!({"id": id, "error": error})),
        }
    }

    /// Detach the agent once nothing is in flight, so the next message
    /// attaches it again with the current instructions and tools.
    async fn refresh_when_idle(&mut self) {
        if !self.refresh || self.state.is_some_and(SessionState::is_active) || !self.meta.asides.is_empty() {
            return;
        }
        self.refresh = false;
        self.detach().await;
    }

    async fn answer(&mut self, request_id: String, answer: String) {
        let result = match &self.backend {
            Some(backend) => backend.answer(&request_id, &answer).await,
            None => Err("the session is not attached to an agent".into()),
        };
        self.questions.retain(|id| id != &request_id);
        match result {
            Ok(()) => {
                self.persist(kind::QUESTION_DONE, json!({"id": request_id, "answer": answer}));
                self.unblock();
            }
            Err(e) => self.persist(kind::ERROR, json!({"message": format!("could not deliver the answer: {e}")})),
        }
    }

    /// After a decision: back to running unless something else is pending.
    fn unblock(&mut self) {
        let blocked = self.backend.as_ref().is_some_and(BackendSession::is_waiting);
        if self.state == Some(SessionState::Waiting) && !blocked {
            self.set_state(SessionState::Running, None);
        }
    }

    async fn configure(&mut self, model: Option<String>, effort: Option<String>, permission_mode: Option<PermissionMode>) {
        if model.is_some() || effort.is_some() {
            if let Some(model) = model {
                self.meta.spec.model = Some(model);
            }
            if let Some(effort) = effort {
                self.meta.spec.effort = Some(effort).filter(|e| !e.is_empty());
            }
            let (model, effort) = (self.meta.spec.model.clone().unwrap_or_default(), self.meta.spec.effort.clone());
            if let Some(backend) = &self.backend
                && !model.is_empty()
                && let Err(e) = backend.set_model(&model, effort.as_deref()).await
            {
                self.persist(kind::ERROR, json!({"message": format!("could not switch model: {e}")}));
            }
        }
        if let Some(mode) = permission_mode
            && mode != self.meta.spec.permission_mode
        {
            self.meta.spec.permission_mode = mode;
            if let Some(backend) = &self.backend {
                backend.set_auto_approve(mode == PermissionMode::Auto);
            }
            let text = match mode {
                PermissionMode::Auto => "Tool requests are now approved automatically",
                PermissionMode::Ask => "Tool requests now wait for approval",
            };
            self.persist(kind::INFO, json!({"sub": "permission_mode", "text": text}));
        }
        self.save_meta();
    }

    async fn delete_files(&mut self) {
        // The agent keeps its own copy of the conversation; remove that too.
        if let Some(native_id) = self.meta.native_id.as_deref() {
            // Deleted here means deleted: never imported again.
            self.shared.forget_native(native_id);
            match self.meta.spec.backend.as_str() {
                "copilot" => self.shared.copilot.forget(native_id).await,
                "claude" => self.shared.claude.forget(native_id).await,
                _ => {}
            }
        }
        if let (Some(worktree), Some(root)) = (self.meta.worktree.as_deref(), self.meta.repo_root.as_deref())
            && let Err(e) = git::remove_worktree(Path::new(root), Path::new(worktree)).await
        {
            shepherd_protocol::warn!("could not remove worktree {worktree}: {e}");
        }
        if let Err(e) = tokio::fs::remove_dir_all(&self.dir).await {
            shepherd_protocol::warn!("could not remove {}: {e}", self.dir.display());
        }
    }
}

/// The agent's name for a person.
pub(crate) fn agent_name(backend: &str) -> &str {
    match backend {
        "claude" => "Claude Code",
        "copilot" => "GitHub Copilot",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_from_before_transcripts_were_followed_has_all_of_its_transcript() {
        let dir = std::env::temp_dir().join(format!("shepherd-meta-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("t.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n{\"half").unwrap();
        // What an earlier version wrote: no offset.
        std::fs::write(dir.join("meta.json"), r#"{"spec":{"backend":"claude","cwd":"/w"},"native_id":"x","next_seq":9}"#).unwrap();
        let mut meta = Meta::load(&dir).unwrap();
        meta.mark_transcript_as_traced(|_| Some(transcript.clone()));
        assert_eq!(meta.transcript_offset, 37, "up to the last complete line");
        // Written by this version: the offset is what it says.
        meta.transcript_offset = 18;
        meta.save(&dir);
        assert_eq!(Meta::load(&dir).unwrap().transcript_offset, 18);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_oversized_event_keeps_the_ends_of_its_long_texts() {
        let long = format!("START{}é{}END", "a".repeat(200_000), "z".repeat(200_000));
        let mut data = json!({"id": "c1", "args": {"content": long, "path": "notes.txt"}, "list": ["short", "b".repeat(100_000)]});
        shrink(&mut data);
        let content = data["args"]["content"].as_str().unwrap();
        assert!(content.starts_with("START") && content.ends_with("END") && content.contains("bytes left out"));
        assert!(content.len() < KEPT_TEXT * 2 + 100);
        assert_eq!(data["args"]["path"], "notes.txt");
        assert_eq!(data["list"][0], "short");
        assert!(data["list"][1].as_str().unwrap().len() < 40_000);
        assert!(data.to_string().len() < MAX_EVENT);
    }
}
