//! One actor per session. The actor is the only writer of the session's
//! event sequence, which gives a total order without locks and makes resume
//! after a dropped connection a matter of "send everything after seq N".
//!
//! Durability: every stored event is appended to a small spool file before it
//! is sent. The server acknowledges what it has committed; acknowledged
//! events are dropped from the spool. After a reconnect (or a worker
//! restart) whatever is still in the spool is sent again — the server
//! ignores duplicates by `(session, seq)`.

use crate::backend::{BackendEvent, BackendSession, CopyOf, Picture};
use crate::secrets::Grant;
use crate::{Shared, external, git, proc, shell, worktree};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shepherd_protocol::{CommandInfo, Delivery, DiffMode, DiffResult, Event, PermissionMode, SessionSpec, SessionState, ToServer, enc, image, kind, now_ms};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// Streamed text is batched for this long before it is forwarded.
const DELTA_WINDOW: Duration = Duration::from_millis(40);
const RESEND_BATCH: usize = 200;
/// Events are sent in messages of about this size at most, and a single
/// event is cut down to [`MAX_EVENT`]: the server refuses messages beyond a
/// few megabytes, and a trace is no place for megabytes of one tool call.
/// (A part of a picture stays under it: see [`image::PART`].)
const RESEND_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVENT: usize = 1024 * 1024;
/// What is kept of each long text in an event that was too large.
const KEPT_TEXT: usize = 16 * 1024;
/// Pictures a session holds for a server that cannot be reached, in base64
/// characters. Beyond it, the pictures of further events are left out until
/// the server is back: an agent may work for hours while its worker is cut
/// off, and everything it does waits in memory.
const MAX_WAITING_PICTURES: usize = 48 * 1024 * 1024;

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

/// The pictures an event came with (`images: [{data}]`, which is how a
/// backend reports them) are taken out of it: the event only names them, and
/// their bytes are returned as the parts they travel in (see [`image`]) —
/// unless the session sent that picture before (`known`). Whatever the
/// agent, and whether its work is followed live or read from its transcript,
/// pictures pass here. What is too large, or is not a picture a browser
/// draws without running anything, is left out: what an agent calls a
/// picture does not count.
fn take_pictures(data: &mut Value, known: &mut HashSet<String>) -> Vec<Value> {
    let Some(found) = data.get_mut("images").map(Value::take) else { return Vec::new() };
    let (mut parts, mut named) = (Vec::new(), Vec::new());
    for entry in found.as_array().into_iter().flatten().take(image::MAX_PER_EVENT) {
        let encoded = entry.get("data").and_then(Value::as_str).filter(|text| text.len() <= image::MAX_BYTES / 3 * 4 + 4);
        let Some(bytes) = encoded.and_then(enc::unb64).filter(|bytes| bytes.len() <= image::MAX_BYTES) else { continue };
        let Some(mime) = image::mime(&bytes) else { continue };
        let id = image::id(&bytes);
        if known.insert(id.clone()) {
            for (n, part) in bytes.chunks(image::PART).enumerate() {
                parts.push(json!({"id": id, "mime": mime, "size": bytes.len(), "offset": n * image::PART, "data": enc::b64(part)}));
            }
        }
        named.push(json!({"id": id, "mime": mime, "size": bytes.len()}));
    }
    if let Some(fields) = data.as_object_mut() {
        if named.is_empty() {
            fields.remove("images");
        } else {
            fields.insert("images".into(), named.into());
        }
    }
    parts
}

/// Why a conversation cannot be forked above a message that the trace has.
pub(crate) const NOT_REMEMBERED: &str =
    "the agent's own record of the conversation does not hold this message (any more), so the conversation cannot be forked there";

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
        /// The pictures that go with it, by id (see [`crate::pictures`]).
        images: Vec<String>,
    },
    /// A message that is in the trace already, because it came while the
    /// worktree was made: only the agent still has to get it.
    Deliver {
        /// Its name in the trace, when it begins a turn (see [`Actor::send`]).
        id: Option<String>,
        text: String,
        mode: Delivery,
        source: String,
        heard: Option<String>,
        pictures: Vec<Picture>,
    },
    /// Run a command of the user's in the session's folder (see [`shell`]).
    Shell {
        id: String,
        command: String,
    },
    ShellStop {
        id: String,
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
    /// Secrets changed, or can be had now (see [`crate::secrets`]).
    Secrets(crate::secrets::News),
    /// See whether the agent still needs the secrets it has.
    LetGo,
    Abort,
    Configure {
        model: Option<String>,
        effort: Option<String>,
        context_tier: Option<String>,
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
        by: String,
    },
    Close {
        delete: bool,
    },
    Ack(u64),
    /// The server holds everything up to this seq; send the rest.
    Resync(u64),
    Diff {
        mode: DiffMode,
        commit: Option<String>,
        reply: oneshot::Sender<Result<DiffResult, String>>,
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
    /// What a fork of this session starts from.
    Origin {
        reply: oneshot::Sender<Result<Origin, String>>,
    },
    /// First command of a session that was forked from `from`: say so.
    Forked {
        from: String,
    },
    /// First command of a session that begins again after this worker lost
    /// it: say so.
    Again,
    /// The session was restored from the archive (see [`Actor::take_up`]).
    Restore,
    /// The worktree of a session that is put away had to stay because
    /// something else used it: look again (see [`Actor::put_away`]).
    LookAgain,
}

impl Cmd {
    /// Whether it gives the session something to do in its folder: a
    /// session that was put away is taken up for it.
    fn is_work(&self) -> bool {
        matches!(self, Cmd::Send { .. } | Cmd::Deliver { .. } | Cmd::Shell { .. } | Cmd::Command { .. } | Cmd::Aside { .. })
    }
}

/// What a session that is forked from another takes from it: where it
/// works, and the conversation its agent has to remember the start of.
pub struct Origin {
    pub backend: String,
    /// The directory the session works in (its worktree when isolated).
    pub cwd: String,
    /// The agent's own id of the conversation, once it has one.
    pub native_id: Option<String>,
    pub start_head: Option<String>,
    pub start_at: Option<i64>,
    pub worktree: Option<String>,
    pub repo_root: Option<String>,
    pub put_away: bool,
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
    /// When that was, in Unix milliseconds. Sessions from before this was
    /// noted do not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at: Option<i64>,
    /// Set when the worker created a worktree for the session.
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub initialized: bool,
    /// The session was archived and has not been taken up since. Its
    /// worktree may have been cleared away meanwhile (see
    /// [`worktree::clear`]): it gets no agent until that is there again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub put_away: bool,
    /// When the session last worked: the end of its last turn, or of the
    /// last command the user ran in it, in Unix milliseconds. What changes
    /// in its worktree after that is not its doing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_at: Option<i64>,
    /// The session was here before and its state was lost: it begins again
    /// (see [`Cmd::Again`]), in the worktree it had when that is still there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// Side questions that were asked and not answered yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asides: Vec<String>,
    /// How much of the agent's own transcript (bytes) is in the trace:
    /// what lies beyond it was done outside Shepherd, unless the agent is
    /// attached here (see `crate::external`).
    #[serde(default)]
    pub transcript_offset: u64,
    /// Commands of the user that were started and have not ended yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shells: Vec<String>,
    /// What the session cost, as the agent counted it (see [`Costs`]).
    #[serde(default)]
    pub costs: Costs,
    /// The session was forked, and its agent still has to make its copy of
    /// the conversation: it does when it next starts (see [`CopyOf`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<CopyOf>,
}

/// A total an agent keeps of what a session cost. It counts per process:
/// when the agent is started again for the conversation, it counts from
/// zero again. So what it reports is carried on here, and the session's
/// total only ever grows.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq)]
pub struct Total {
    /// What earlier processes of the agent came to.
    before: f64,
    /// What the agent reported last.
    last: f64,
}

impl Total {
    /// The session's total, now that the agent reports `reported`.
    fn running(&mut self, reported: f64) -> f64 {
        if reported < self.last {
            self.before += self.last;
        }
        self.last = reported;
        self.before + reported
    }
}

/// The totals of a session, in the units agents count in.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq)]
pub struct Costs {
    #[serde(default)]
    usd: Total,
    #[serde(default)]
    credits_nano: Total,
    #[serde(default)]
    premium_requests: Total,
}

impl Costs {
    /// Make the totals of a `cost` event those of the session. What is not
    /// a sane amount is left out of the event.
    fn carry_on(&mut self, data: &mut Value) {
        let Some(fields) = data.as_object_mut() else { return };
        for (name, total, whole) in
            [("usd", &mut self.usd, false), ("credits_nano", &mut self.credits_nano, true), ("premium_requests", &mut self.premium_requests, false)]
        {
            let Some(reported) = fields.remove(name) else { continue };
            let Some(reported) = reported.as_f64().filter(|amount| amount.is_finite() && (0.0..1e15).contains(amount)) else { continue };
            // (Never below nothing: see `inherit`.)
            let running = total.running(reported).max(0.0);
            fields.insert(name.into(), if whole { json!(running as u64) } else { json!(running) });
        }
    }

    /// The agent's conversation is a copy of another, and the agent goes on
    /// counting where that one stood (`counted`, as a `cost` event says
    /// it). None of that was spent here: this session's totals are what is
    /// added to it.
    pub(crate) fn inherit(&mut self, counted: &Value) {
        for (name, total) in [("usd", &mut self.usd), ("credits_nano", &mut self.credits_nano), ("premium_requests", &mut self.premium_requests)] {
            let amount = counted.get(name).and_then(Value::as_f64).filter(|amount| amount.is_finite() && (0.0..1e15).contains(amount)).unwrap_or(0.0);
            *total = Total { before: -amount, last: amount };
        }
    }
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
        // From before this was noted: its record was last written about then.
        if meta.worked_at.is_none() {
            let written = std::fs::metadata(dir.join("meta.json")).and_then(|file| file.modified()).ok();
            meta.worked_at = written.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).map(|at| at.as_millis() as i64);
        }
        Some(meta)
    }

    /// Written before transcripts were followed: everything the agent's
    /// transcript holds was done here and is in the trace already.
    fn mark_transcript_as_traced(&mut self, transcript: impl Fn(&Meta) -> Option<PathBuf>) {
        self.transcript_offset = transcript(self).and_then(|path| external::complete_len(&path)).unwrap_or(0);
    }

    pub(crate) fn save(&self, dir: &Path) {
        if let Err(e) = self.try_save(dir) {
            shepherd_protocol::warn!("could not save session metadata in {}: {e}", dir.display());
        }
    }

    pub(crate) fn try_save(&self, dir: &Path) -> std::io::Result<()> {
        // Write-then-rename so a crash never leaves a half-written file.
        let tmp = dir.join("meta.json.tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, dir.join("meta.json"))
    }
}

/// Unacknowledged events, mirrored in `spool.jsonl`.
struct Spool {
    path: PathBuf,
    file: Option<std::fs::File>,
    unacked: VecDeque<Event>,
    /// How much of it is pictures (see [`MAX_WAITING_PICTURES`]).
    pictures: usize,
}

/// What an event weighs as a picture: the bytes of a part of one.
fn picture_weight(event: &Event) -> usize {
    if event.kind != kind::IMAGE {
        return 0;
    }
    event.data.get("data").and_then(Value::as_str).map_or(0, str::len)
}

impl Spool {
    fn open(dir: &Path) -> Spool {
        let path = dir.join("spool.jsonl");
        let unacked: VecDeque<Event> =
            std::fs::read_to_string(&path).map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()).unwrap_or_default();
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
        let pictures = unacked.iter().map(picture_weight).sum();
        Spool { path, file, unacked, pictures }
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
        self.pictures += picture_weight(&event);
        self.unacked.push_back(event);
    }

    fn ack(&mut self, seq: u64) {
        let before = self.unacked.len();
        while self.unacked.front().is_some_and(|e| e.seq <= seq) {
            let acknowledged = self.unacked.pop_front();
            self.pictures -= acknowledged.as_ref().map_or(0, picture_weight);
        }
        // Once fully acknowledged the file can simply be emptied; that keeps
        // it from growing without ever rewriting it mid-stream.
        if before > 0 && self.unacked.is_empty() {
            self.file = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&self.path).ok();
        }
    }
}

/// The session's worktree being made (see [`worktree`]).
struct Setup {
    steps: mpsc::Receiver<worktree::Step>,
    /// Taken to stop it.
    stop: Option<oneshot::Sender<()>>,
    /// The id of its step in the trace.
    id: String,
    /// The worktree's folder, and its branch once that is known.
    path: String,
    branch: String,
    made: Made,
    /// What was printed so far.
    output: proc::Printed,
    /// The line that rewrites itself.
    status: String,
}

/// Why a worktree is being made.
enum Made {
    /// For a session that begins.
    First {
        /// The directory to work in, inside the worktree.
        cwd: PathBuf,
        /// No first message follows (see [`Cmd::Init`]).
        idle: bool,
    },
    /// For a session that is taken up after it was put away. `begun`: it
    /// was cleared away and is really being made; until that is known,
    /// nothing is said.
    Again { begun: bool },
}

impl Setup {
    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

/// A command of the user's that is running (see [`shell`]).
struct Running {
    command: String,
    /// Taken to stop it.
    stop: Option<oneshot::Sender<()>>,
    /// What it printed so far.
    output: proc::Printed,
}

/// The id of the trace's step that makes the worktree. (Making it again,
/// after it was cleared away, is a step of its own.)
const WORKTREE_STEP: &str = "worktree";
/// Said of the folder of a session whose worktree was cleared away.
const CLEARED: &str = "this session's worktree was removed when the session was archived, to free the room it took; its branch has what was committed. \
                       It is made again when the session is restored or written to";
/// Streamed output is not stored: whoever opens the session while the
/// worktree is made, or a command of the user's runs, is told this often
/// what was printed. (An install can print one line and then nothing for
/// minutes.)
const RECAP_EVERY: Duration = Duration::from_secs(2);

struct Delta {
    kind: &'static str,
    id: String,
    text: String,
    deadline: Instant,
}

/// What the attached agent has of its project's secrets.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Holds {
    Nothing,
    Values,
    /// There are secrets, and it had to do without.
    Missing,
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
    /// Detach the agent as soon as its turn is over (see [`Cmd::Refresh`]).
    refresh: bool,
    /// Whether the attached agent has its project's secrets, and since when
    /// nothing of the session has been running.
    secrets: Holds,
    rests_since: Instant,
    /// How the processes that have them are known (see [`crate::secrets::MARK`]).
    mark: String,
    /// Reads the agent's transcript; kept between reads of a growing file.
    importer: Option<external::Importer>,
    /// Where the agent keeps its transcript, once known.
    transcript: Option<PathBuf>,
    /// Time of the newest event imported from it.
    imported_ts: i64,
    /// A turn here ended; until then, what the transcript gains is its own.
    settle: Option<Instant>,
    /// The questions of the agent that have no answer yet.
    questions: Vec<String>,
    /// Messages that arrived while a question was open. They are in the
    /// trace, and are handed to the agent once it has its answer: an agent
    /// that waits for one takes nothing else, and what each agent would do
    /// with a message in between is not something to find out.
    behind_question: VecDeque<Cmd>,
    /// While the worktree is made; commands that need it wait in `deferred`.
    setup: Option<Setup>,
    deferred: VecDeque<Cmd>,
    /// While the worktree is cleared away, or is looked at for that (see
    /// [`Actor::put_away`]); and whether to say so when it has to stay.
    clearing: Option<(oneshot::Receiver<worktree::Cleared>, bool)>,
    /// Closed, and nothing asked since: the actor only waits to say how
    /// the clearing went.
    resting: bool,
    /// The pictures of this session that were sent since the actor started:
    /// one that is shown again is only named again.
    pictures: HashSet<String>,
    /// The commands of the user that are running, by the id of their step.
    shells: HashMap<String, Running>,
    /// Where they report to.
    shell_steps: mpsc::Sender<(String, shell::Step)>,
    /// What the user ran since the agent was last told.
    told: shell::Told,
    /// When viewers are next told what the running steps printed.
    recap_at: Instant,
}

/// Start the actor for a session directory and return its mailbox.
/// `known_seq` is the highest seq the server is known to hold.
pub fn spawn(shared: Arc<Shared>, id: String, dir: PathBuf, meta: Meta, known_seq: u64, fresh_process: bool) -> mpsc::UnboundedSender<Cmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    let (sink, events) = mpsc::unbounded_channel();
    let (shell_steps, shell_output) = mpsc::channel(256);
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
        refresh: false,
        secrets: Holds::Nothing,
        rests_since: Instant::now(),
        mark: String::new(),
        importer: None,
        transcript: None,
        imported_ts: 0,
        settle: None,
        setup: None,
        clearing: None,
        resting: false,
        questions: Vec::new(),
        behind_question: VecDeque::new(),
        deferred: VecDeque::new(),
        pictures: HashSet::new(),
        shells: HashMap::new(),
        shell_steps,
        told: shell::Told::default(),
        recap_at: Instant::now() + RECAP_EVERY,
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
            for id in std::mem::take(&mut actor.meta.shells) {
                actor.persist(kind::TOOL_END, json!({"id": id, "ok": false, "output": "[the worker restarted while this ran]"}));
            }
            actor.save_meta();
        }
        actor.run(rx, events, shell_output).await;
    });
    tx
}

impl Actor {
    async fn run(
        &mut self,
        mut commands: mpsc::UnboundedReceiver<Cmd>,
        mut events: mpsc::UnboundedReceiver<BackendEvent>,
        mut shell_output: mpsc::Receiver<(String, shell::Step)>,
    ) {
        'run: loop {
            // What waited for the worktree, in order.
            while self.setup.is_none()
                && let Some(command) = self.deferred.pop_front()
            {
                if !self.on_command(command).await {
                    break 'run;
                }
            }
            let deadline = self.delta.as_ref().map(|d| d.deadline);
            let settle = self.settle;
            let recap = (self.setup.is_some() || !self.shells.is_empty()).then_some(self.recap_at);
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    if !self.on_command(command).await {
                        break;
                    }
                }
                step = async { self.setup.as_mut().unwrap().steps.recv().await }, if self.setup.is_some() => self.on_setup(step).await,
                cleared = async { (&mut self.clearing.as_mut().unwrap().0).await }, if self.clearing.is_some() => {
                    let say = self.clearing.take().is_some_and(|(_, say)| say);
                    self.on_cleared(cleared.unwrap_or(worktree::Cleared::Nothing), say);
                    if self.resting {
                        break;
                    }
                }
                Some((id, step)) = shell_output.recv() => self.on_shell(id, step),
                _ = async { tokio::time::sleep_until(recap.unwrap()).await }, if recap.is_some() => self.recap(),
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
        self.end_shells("the session ended");
        self.detach().await;
        self.shared.mark_active(&self.id, false);
        self.shared.forget(&self.id);
    }

    // ---- event plumbing ----------------------------------------------------

    fn persist(&mut self, kind: &str, data: Value) {
        self.persist_at(kind, data, now_ms());
    }

    fn persist_at(&mut self, kind: &str, mut data: Value, ts: i64) {
        self.flush_delta();
        let mut events = self.pictures(&mut data, ts);
        let event = self.stored(kind, data, ts);
        if events.is_empty() {
            self.shared.send(ToServer::Events { session_id: self.id.clone(), events: vec![event] });
        } else {
            events.push(event);
            self.send_batched(&events);
        }
    }

    /// The bytes of an event's pictures as events of their own, to go first.
    fn pictures(&mut self, data: &mut Value, ts: i64) -> Vec<Event> {
        // Events wait in memory until the server has them. While it cannot
        // be reached, text may pile up; megabytes of pictures may not.
        if self.spool.pictures > MAX_WAITING_PICTURES
            && !self.shared.connected.load(std::sync::atomic::Ordering::SeqCst)
            && let Some(fields) = data.as_object_mut()
        {
            fields.remove("images");
        }
        take_pictures(data, &mut self.pictures).into_iter().map(|part| self.stored(kind::IMAGE, part, ts)).collect()
    }

    /// Number an event and spool it.
    fn stored(&mut self, kind: &str, mut data: Value, ts: i64) -> Event {
        // Whatever the agent, and whether it is followed live or read from
        // its transcript, what it says a session cost passes here.
        if kind == kind::COST {
            self.meta.costs.carry_on(&mut data);
        }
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
        let mut events = Vec::with_capacity(imported.len());
        for mut item in imported {
            self.imported_ts = self.imported_ts.max(item.ts);
            events.append(&mut self.pictures(&mut item.data, item.ts));
            events.push(self.stored(item.kind, item.data, item.ts));
        }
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
        // Closing a session that was at rest is not work.
        if state != SessionState::Closed || self.state.is_some_and(SessionState::is_active) {
            self.worked();
        }
        self.state = Some(state);
        self.rests_since = Instant::now();
        self.shared.mark_active(&self.id, state.is_active());
        self.persist_at(kind::STATE, json!({"state": state, "reason": reason}), ts);
        self.save_meta();
    }

    /// The session worked until now (see [`Meta::worked_at`]). Saved by
    /// whoever says so.
    fn worked(&mut self) {
        let now = now_ms();
        self.meta.worked_at = Some(now);
        if let Some(worktree) = &self.meta.worktree {
            self.shared.worktrees.worked(worktree, now);
        }
    }

    fn save_meta(&mut self) {
        self.meta.state = self.state;
        self.meta.next_seq = self.next_seq;
        if let Err(e) = self.meta.try_save(&self.dir) {
            self.shared.unsaved(&self.dir, &e);
        }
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
                // A request that was settled on the agent's side (by a rule
                // of its own, or from its terminal) is not waited for here.
                if kind == kind::PERMISSION_DONE {
                    self.unblock();
                }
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
                    // A turn that ended took its questions with it.
                    self.questions.clear();
                    self.release();
                    // The turn is in the agent's transcript too: it is not news.
                    self.absorb();
                    self.settle = Some(Instant::now() + SETTLE);
                    self.copied();
                }
                self.set_state(state, reason);
            }
            BackendEvent::Detached(reason) => {
                self.backend = None;
                self.without_secrets();
                self.questions.clear();
                self.release();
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
        if self.meta.put_away && (command.is_work() || matches!(command, Cmd::Restore)) {
            self.take_up();
        }
        let command = match self.setup.as_mut() {
            None => command,
            Some(setup) => match command {
                // What does not need the working directory goes on.
                Cmd::Ack(_)
                | Cmd::Resync(_)
                | Cmd::Cwd { .. }
                | Cmd::Diff { .. }
                | Cmd::Sync
                | Cmd::Refresh
                | Cmd::Secrets(_)
                | Cmd::LetGo
                | Cmd::Origin { .. }
                | Cmd::Restore => command,
                Cmd::Abort => {
                    setup.stop();
                    return true;
                }
                Cmd::Send { text, mode, source, heard, images } => {
                    let Some(pictures) = self.pictures_of(&images) else { return true };
                    // The first thing said begins the first turn, once the
                    // worktree is there.
                    let first = !self.deferred.iter().any(|waiting| matches!(waiting, Cmd::Deliver { .. }));
                    let id = (first && self.meta.native_id.is_none()).then(crate::copilot::uuid_v4);
                    self.record(id.as_deref(), &text, mode, &source, heard.is_some(), &pictures);
                    self.deferred.push_back(Cmd::Deliver { id, text, mode, source, heard, pictures });
                    return true;
                }
                Cmd::Close { .. } => {
                    // Whatever waited is pointless now.
                    setup.stop();
                    self.deferred.clear();
                    self.deferred.push_back(command);
                    return true;
                }
                _ => {
                    self.deferred.push_back(command);
                    return true;
                }
            },
        };
        match command {
            Cmd::Init { idle } => {
                if let Err(message) = self.init(idle).await {
                    self.fail(message);
                }
            }
            Cmd::Sync => self.sync().await,
            Cmd::Send { text, mode, source, heard, images } => self.send(text, mode, source, heard, images).await,
            Cmd::Deliver { id, text, mode, source, heard, pictures } => self.deliver(id, text, mode, source, heard, pictures).await,
            Cmd::Shell { id, command } => self.shell(id, command),
            Cmd::ShellStop { id } => {
                if let Some(stop) = self.shells.get_mut(&id).and_then(|running| running.stop.take()) {
                    let _ = stop.send(());
                }
            }
            Cmd::Command { name, input, source } => self.command(name, input, source).await,
            Cmd::Aside { id, question } => self.aside(id, question).await,
            Cmd::Refresh => {
                self.refresh = self.backend.is_some();
                self.refresh_when_idle().await;
            }
            Cmd::Secrets(news) => {
                let own = self.shared.project_of(Path::new(&self.meta.spec.cwd));
                let changed = self.meta.spec.kind == shepherd_protocol::SessionKind::Coding && own.is_some_and(|project| news.changed.contains(&project));
                if changed || (news.opened && self.secrets == Holds::Missing) {
                    self.refresh = self.backend.is_some();
                    self.refresh_when_idle().await;
                }
            }
            Cmd::LetGo => self.let_go().await,
            Cmd::Abort => match &self.backend {
                Some(backend) => {
                    if let Err(e) = backend.abort().await {
                        self.persist(kind::ERROR, json!({"message": format!("could not stop: {e}")}));
                    }
                }
                None => self.set_state(SessionState::Idle, None),
            },
            Cmd::Configure { model, effort, context_tier, permission_mode } => self.configure(model, effort, context_tier, permission_mode).await,
            Cmd::Permission { request_id, allow, by } => {
                let result = match &self.backend {
                    Some(backend) => backend.permission(&request_id, allow, &by).await,
                    None => Err("the session is not attached to an agent".into()),
                };
                match result {
                    Ok(()) => self.persist(kind::PERMISSION_DONE, json!({"id": request_id, "allow": allow, "by": by})),
                    Err(e) => self.persist(kind::ERROR, json!({"message": format!("permission decision failed: {e}")})),
                }
                // Also after a decision that came too late: what the agent
                // waits for is the backend's to say, not this request's.
                self.unblock();
            }
            Cmd::Answer { request_id, answer, by } => self.answer(request_id, answer, by).await,
            Cmd::Close { delete } => {
                self.flush_delta();
                self.end_shells("the session was closed");
                self.detach().await;
                self.set_state(SessionState::Closed, None);
                if delete {
                    self.delete_files().await;
                    return false;
                }
                return self.put_away();
            }
            // Taken up above, when it was put away.
            Cmd::Restore => {}
            // One that was taken up meanwhile keeps its worktree.
            Cmd::LookAgain => return !self.meta.put_away || self.put_away(),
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
            Cmd::Origin { reply } => {
                let origin = if self.meta.initialized {
                    let meta = &self.meta;
                    Ok(Origin {
                        backend: meta.spec.backend.clone(),
                        cwd: meta.cwd.clone(),
                        native_id: meta.native_id.clone(),
                        start_head: meta.start_head.clone(),
                        start_at: meta.start_at,
                        worktree: meta.worktree.clone(),
                        repo_root: meta.repo_root.clone(),
                        put_away: meta.put_away,
                    })
                } else {
                    Err("the session's working directory is not ready".to_owned())
                };
                let _ = reply.send(origin);
            }
            Cmd::Again => self.persist(
                kind::INFO,
                json!({"sub": "again", "text": "This worker no longer had the session, so it begins again here: the agent starts a new conversation and does not remember the one above"}),
            ),
            Cmd::Forked { from } => {
                // Where the copied part of the trace ends and this session's own begins.
                self.persist(
                    kind::INFO,
                    json!({"sub": "fork", "text": "Forked from another session: the conversation up to here is a copy of it", "session": from}),
                );
                self.set_state(SessionState::Idle, None);
            }
            Cmd::Cwd { reply } => {
                let _ = reply.send(self.folder());
            }
            Cmd::Diff { mode, commit, reply } => {
                let cwd = match self.folder() {
                    Ok(cwd) => cwd,
                    Err(message) => {
                        let _ = reply.send(Err(message));
                        return true;
                    }
                };
                // Diffs can be slow on big repositories; never block the actor.
                let start = crate::history::Start { head: self.meta.start_head.clone(), at: self.meta.start_at };
                tokio::spawn(async move {
                    let _ = reply.send(Ok(crate::diff::list(&cwd, mode, &start, commit.as_deref()).await));
                });
            }
        }
        true
    }

    /// Resolve the working directory, and start making the worktree if there
    /// is to be one: [`Actor::on_setup`] goes on when it is there.
    async fn init(&mut self, idle: bool) -> Result<(), String> {
        let requested = git::expand_home(&self.meta.spec.cwd, &self.shared.home);
        let requested = tokio::fs::canonicalize(&requested).await.map_err(|e| format!("working directory {} is not usable: {e}", requested.display()))?;
        if !requested.is_dir() {
            return Err(format!("{} is not a directory", requested.display()));
        }
        self.shared.check_project(&requested)?;

        if let Some(wanted) = self.meta.spec.worktree.clone() {
            let root = git::repo_root(&requested)
                .await
                .ok_or_else(|| format!("{} is not a git repository, so it cannot get its own worktree", requested.display()))?;
            let short = self.id.rsplit('_').next().unwrap_or(&self.id);
            let short = &short[short.len().saturating_sub(8)..];
            let repo_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
            let branch = wanted.branch.filter(|b| !b.trim().is_empty()).unwrap_or_else(|| format!("shepherd/{short}"));
            let target = self.shared.state_dir.join("worktrees").join(format!("{repo_name}-{short}"));
            // Keep the same sub-directory inside the new checkout.
            let cwd = requested.strip_prefix(&root).map(|relative| target.join(relative)).unwrap_or_else(|_| target.clone());
            let order = worktree::Order { root, target, branch, base: wanted.base };
            // Recorded first, so that deleting the session removes it also
            // when the worker does not live to see it finished.
            let target = order.target.to_string_lossy().into_owned();
            self.shared.worktrees.join(&target, true);
            self.meta.worktree = Some(target.clone());
            self.meta.repo_root = Some(order.root.to_string_lossy().into_owned());
            // A session that begins again goes on in the worktree it had:
            // the folder this worker made for it, when it still is that.
            if self.meta.again && git::repo_root(&order.target).await.as_deref() == Some(order.target.as_path()) {
                self.save_meta();
                self.ready(cwd, idle).await;
                return Ok(());
            }
            // At work: the worker does not update itself now, and after a
            // restart the session says that it was interrupted.
            self.set_state(SessionState::Starting, None);
            self.save_meta();
            self.persist(
                kind::TOOL_START,
                json!({"id": WORKTREE_STEP, "name": "worktree", "title": format!("Set up the worktree on branch {}", order.branch), "args": {"branch": order.branch}}),
            );
            let (steps, stop) = worktree::start(order.clone());
            self.setup = Some(Setup {
                steps,
                stop: Some(stop),
                id: WORKTREE_STEP.to_owned(),
                path: target,
                branch: order.branch,
                made: Made::First { cwd, idle },
                output: proc::Printed::new(worktree::MAX_OUTPUT),
                status: String::new(),
            });
            self.recap_at = Instant::now() + RECAP_EVERY;
            return Ok(());
        }
        self.ready(requested, idle).await;
        Ok(())
    }

    /// The folder the session works in, for whoever wants to look at it.
    fn folder(&self) -> Result<PathBuf, String> {
        if !self.meta.initialized || self.setup.is_some() {
            return Err("the session's working directory is not ready".into());
        }
        if self.meta.put_away && self.meta.worktree.as_deref().is_some_and(|worktree| !Path::new(worktree).exists()) {
            return Err(CLEARED.into());
        }
        Ok(PathBuf::from(&self.meta.cwd))
    }

    /// The session was archived. It is put away: it stays as it is and gets
    /// no agent, and the worktree that was made for it is cleared away when
    /// nothing is lost by that — its branch keeps what was committed, and
    /// [`Actor::take_up`] makes it again. A worktree with a build and its
    /// packages in it is most of what a finished session keeps of the disk.
    /// Returns whether the actor stays, to say how that went.
    fn put_away(&mut self) -> bool {
        self.resting = true;
        let first = !self.meta.put_away;
        if first {
            self.meta.put_away = true;
            self.save_meta();
        }
        let (Some(worktree), Some(root)) = (self.meta.worktree.clone(), self.meta.repo_root.clone()) else { return false };
        if first {
            self.shared.worktrees.rest(&worktree);
        }
        if self.clearing.is_none() {
            // Looked at again each time: what had to stay may be committed by now.
            self.clearing = Some((worktree::clear(self.shared.worktrees.clone(), PathBuf::from(root), PathBuf::from(worktree)), first));
        }
        true
    }

    /// The worktree was cleared away, or was not; `say` also when it stays.
    fn on_cleared(&mut self, cleared: worktree::Cleared, say: bool) {
        let text = match cleared {
            worktree::Cleared::Removed { branch } => format!(
                "Its worktree was removed to free the room it took. Branch {branch} keeps what was committed, and the worktree is made again when the session is restored."
            ),
            worktree::Cleared::Kept(why) if say => format!("Its worktree stays where it is: {why}. Deleting the session removes it."),
            worktree::Cleared::InUse => {
                self.shared.worktrees.look_later(&self.id);
                if !say {
                    return;
                }
                "Its worktree stays for now: something else than this session changed it lately, and may still be using it. It is removed once nothing has changed in it for a day.".to_owned()
            }
            _ => return,
        };
        self.persist(kind::INFO, json!({"sub": "worktree", "text": text}));
    }

    /// A session that was put away is given something to do, or was
    /// restored: it works again. Its worktree is counted as in use from
    /// here on, and made again when it was cleared away: what needs the
    /// folder waits for that, as it does when a session begins
    /// ([`Actor::on_setup`] goes on).
    fn take_up(&mut self) {
        self.resting = false;
        if self.setup.is_some() {
            return;
        }
        let (Some(worktree), Some(root)) = (self.meta.worktree.clone(), self.meta.repo_root.clone()) else {
            self.meta.put_away = false;
            self.save_meta();
            return;
        };
        self.shared.worktrees.wake(&worktree);
        let (steps, stop) = worktree::again(self.shared.worktrees.clone(), PathBuf::from(root), PathBuf::from(&worktree));
        self.setup = Some(Setup {
            steps,
            stop: Some(stop),
            id: format!("{WORKTREE_STEP}-{}", self.next_seq),
            path: worktree,
            branch: String::new(),
            made: Made::Again { begun: false },
            output: proc::Printed::new(worktree::MAX_OUTPUT),
            status: String::new(),
        });
    }

    /// The worktree being made got somewhere.
    async fn on_setup(&mut self, step: Option<worktree::Step>) {
        let Some(setup) = self.setup.as_mut() else { return };
        let id = setup.id.clone();
        let result = match step {
            Some(worktree::Step::Begin(branch)) => {
                setup.branch = branch.clone();
                setup.made = Made::Again { begun: true };
                // At work, as when it was first made.
                self.set_state(SessionState::Starting, None);
                let title = format!("Set up the worktree on branch {branch} again");
                self.persist(kind::TOOL_START, json!({"id": id, "name": "worktree", "title": title, "args": {"branch": branch}}));
                self.recap_at = Instant::now() + RECAP_EVERY;
                return;
            }
            Some(worktree::Step::Line(line)) => {
                setup.output.push(&line);
                let over = !std::mem::take(&mut setup.status).is_empty();
                self.live(kind::TOOL_DELTA, json!({"id": id, "text": line}));
                if over {
                    self.live(kind::INTENT, json!({"text": ""}));
                }
                return;
            }
            Some(worktree::Step::Status(status)) => {
                setup.status = status.clone();
                self.live(kind::INTENT, json!({"text": status}));
                return;
            }
            Some(worktree::Step::Done(result)) => result,
            None => Err("the worktree could not be made".into()),
        };
        let Some(setup) = self.setup.take() else { return };
        let (path, branch) = (setup.path, setup.branch);
        // One that was still there was not made: there is no step to end.
        if !matches!(setup.made, Made::Again { begun: false }) {
            self.live(kind::INTENT, json!({"text": ""}));
            self.persist(kind::TOOL_END, json!({"id": id, "ok": result.is_ok(), "output": setup.output.into_text()}));
        }
        let stopped = setup.stop.is_none();
        match (result, setup.made) {
            (Ok(()), Made::First { cwd, idle }) => {
                self.persist(
                    kind::INFO,
                    json!({"sub": "worktree", "text": format!("Working in its own worktree on branch {branch}"), "path": path, "branch": branch}),
                );
                self.ready(cwd, idle).await;
            }
            (Ok(()), Made::Again { begun }) => {
                self.meta.put_away = false;
                self.save_meta();
                if begun {
                    self.persist(
                        kind::INFO,
                        json!({"sub": "worktree", "text": format!("Its worktree is there again, on branch {branch}"), "path": path, "branch": branch}),
                    );
                    // Ready for what comes; a message that waited begins its
                    // turn, as the first one of a session does.
                    if !self.deferred.iter().any(|command| matches!(command, Cmd::Deliver { .. })) {
                        self.set_state(SessionState::Idle, None);
                    }
                }
            }
            (Err(message), Made::First { .. }) => {
                // Nothing of it is left to remove.
                if let Some(target) = self.meta.worktree.take() {
                    self.shared.worktrees.leave(&target, true);
                }
                // The error answers the messages that waited.
                self.deferred.retain(|command| !matches!(command, Cmd::Deliver { .. }));
                self.fail(if stopped { "stopped while its worktree was being set up".into() } else { message });
            }
            (Err(message), Made::Again { .. }) => {
                // Still put away: the next thing it is asked tries again.
                self.shared.worktrees.rest(&path);
                // The error answers what waited for the folder.
                self.deferred.retain(|command| !command.is_work());
                self.fail(if stopped {
                    "stopped while its worktree was being set up".into()
                } else {
                    format!("its worktree could not be made again: {message}")
                });
            }
        }
    }

    /// Tell whoever started watching what the running steps printed so far.
    fn recap(&mut self) {
        self.recap_at = Instant::now() + RECAP_EVERY;
        let mut printed: Vec<(String, String)> = self.shells.iter().map(|(id, running)| (id.clone(), running.output.recent().to_owned())).collect();
        let status = self.setup.as_ref().map(|setup| setup.status.clone()).unwrap_or_default();
        printed.extend(self.setup.as_ref().map(|setup| (setup.id.clone(), setup.output.recent().to_owned())));
        self.flush_delta();
        for (id, text) in printed.into_iter().filter(|(_, text)| !text.is_empty()) {
            self.shared.send(ToServer::Live {
                session_id: self.id.clone(),
                kind: kind::TOOL_DELTA.into(),
                data: json!({"id": id, "text": text, "recap": true}),
            });
        }
        if !status.is_empty() {
            self.live(kind::INTENT, json!({"text": status}));
        }
    }

    // ---- commands of the user (see `crate::shell`) -------------------------------

    /// Tell whoever is watching why something they asked for is not done.
    fn refuse(&self, message: impl Into<String>) {
        self.shared.report(&self.id, message);
    }

    /// Run a command of the user's in the session's folder. It is a step of
    /// the trace like a tool call — it streams, is stored and is shown the
    /// same way — that says it was the user's. No turn is involved: the
    /// state of the session stays what it is.
    fn shell(&mut self, id: String, command: String) {
        let folder = if self.meta.spec.kind != shepherd_protocol::SessionKind::Coding {
            Err("commands run in the folder of a coding session; this conversation has none".to_owned())
        } else if !self.meta.initialized {
            Err("the session's working directory is not ready".to_owned())
        } else if self.shells.len() >= shell::MAX_RUNNING {
            Err(format!("{} commands are still running here; wait for one to end, or stop one", shell::MAX_RUNNING))
        } else if self.shells.contains_key(&id) || id.is_empty() || id.len() > 64 {
            Err("that command was started already".to_owned())
        } else {
            shell::check(&command).and_then(|()| shell::folder(&self.meta.cwd))
        };
        let folder = match folder {
            Ok(folder) => folder,
            Err(message) => return self.refuse(message),
        };
        self.persist(kind::TOOL_START, json!({"id": id, "name": "shell", "by": "user", "args": {"command": command}}));
        self.meta.shells.push(id.clone());
        self.save_meta();
        let (stop, stopped) = oneshot::channel();
        let (shared, steps) = (self.shared.clone(), self.shell_steps.clone());
        let (step, line, project) = (id.clone(), command.clone(), self.meta.spec.cwd.clone());
        shared.shells.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            let mut env = shared.terminal_env().await;
            if let Grant::Values(secrets) = shared.grant(shepherd_protocol::SessionKind::Coding, &project).await {
                env.extend(secrets);
            }
            shell::run(step, folder, line, env, steps, stopped).await;
            shared.shells.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
        if self.shells.is_empty() && self.setup.is_none() {
            self.recap_at = Instant::now() + RECAP_EVERY;
        }
        self.shells.insert(id, Running { command, stop: Some(stop), output: proc::Printed::new(shell::MAX_OUTPUT) });
    }

    /// A command of the user's printed something, or ended.
    fn on_shell(&mut self, id: String, step: shell::Step) {
        match step {
            shell::Step::Line(line) => {
                // One that was ended with its session still reports for a moment.
                let Some(running) = self.shells.get_mut(&id) else { return };
                running.output.push(&line);
                self.live(kind::TOOL_DELTA, json!({"id": id, "text": line}));
            }
            shell::Step::Done(ended) => {
                let Some(mut running) = self.shells.remove(&id) else { return };
                if let Some(note) = &ended.note {
                    running.output.push(&format!("[{note}]\n"));
                }
                // The agent hears of it with the next message.
                self.told.add(&running.command, &ended, &running.output);
                self.shell_ended(&id, ended.ok, ended.exit_code, running.output.into_text());
            }
        }
    }

    fn shell_ended(&mut self, id: &str, ok: bool, exit_code: Option<i32>, output: String) {
        self.meta.shells.retain(|open| open != id);
        self.worked();
        self.persist(kind::TOOL_END, json!({"id": id, "ok": ok, "output": output, "exit_code": exit_code}));
        self.save_meta();
    }

    /// End the commands that still run: their session does.
    fn end_shells(&mut self, why: &str) {
        let running: Vec<(String, Running)> = self.shells.drain().collect();
        for (id, mut running) in running {
            // Dropping `stop` ends the command and what it started.
            drop(running.stop.take());
            running.output.push(&format!("[stopped: {why}]\n"));
            self.shell_ended(&id, false, None, running.output.into_text());
        }
    }

    /// The working directory is there: remember where the session starts.
    async fn ready(&mut self, cwd: PathBuf, idle: bool) {
        self.meta.start_head = git::head_commit(&cwd).await;
        self.meta.start_at = Some(now_ms());
        self.meta.cwd = cwd.to_string_lossy().into_owned();
        self.meta.initialized = true;
        self.save_meta();
        // A conversation started elsewhere: bring in what it holds.
        if self.meta.spec.resume.is_some() {
            self.import().await;
        }
        if idle {
            let ts = if self.imported_ts > 0 { self.imported_ts } else { now_ms() };
            self.set_state_at(SessionState::Idle, None, ts);
        }
    }

    async fn attach(&mut self) -> Result<(), String> {
        if self.backend.is_some() {
            return Ok(());
        }
        if !self.meta.initialized {
            return Err("the session's working directory could not be prepared".into());
        }
        // No agent in a worktree that may be cleared away under it.
        if self.meta.put_away && self.meta.worktree.is_some() {
            return Err("the session is archived: restore it to go on".into());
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
        // A session that was forked: its agent makes its copy of the
        // conversation when it gets its first message. Until that copy is
        // there, the agent starts as one.
        let copy = match self.transcript_path() {
            None => self.meta.fork.clone(),
            Some(_) => {
                self.meta.fork = None;
                None
            }
        };
        let resume = self.meta.native_id.clone().filter(|_| copy.is_none());
        let backend = match self.open_backend(resume.as_deref(), copy.as_ref()).await {
            Ok(backend) => backend,
            Err(first) if resume.is_some() || copy.is_some() => {
                // The agent's own state can be gone (cleaned up, other
                // machine). Keep the trace and continue with a fresh agent.
                let backend = self.open_backend(None, None).await.map_err(|second| format!("{first}; starting fresh also failed: {second}"))?;
                self.meta.fork = None;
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
        if let Some(copy) = self.meta.fork.clone() {
            // Its agent goes on counting where the conversation it copies stood.
            let cwd = PathBuf::from(&self.meta.cwd);
            let counted = tokio::task::spawn_blocking(move || crate::claude::counted(&copy.native_id, &cwd)).await.unwrap_or(Value::Null);
            self.meta.costs.inherit(&counted);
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
        self.without_secrets();
    }

    /// The agent is gone: so is what it started, when that has secrets.
    fn without_secrets(&mut self) {
        if std::mem::replace(&mut self.secrets, Holds::Nothing) == Holds::Values {
            self.shared.secrets.holds(&self.id, false);
            crate::secrets::end_all(&self.mark);
        }
    }

    /// Nothing asks the session for anything, and it has secrets: once it
    /// and everything it started has rested for a while, its agent goes.
    async fn let_go(&mut self) {
        let at_work = self.state.is_some_and(SessionState::is_active) || !self.meta.asides.is_empty();
        if self.secrets != Holds::Values || self.backend.is_none() || at_work {
            return;
        }
        let idle = Duration::from_millis((now_ms() - self.meta.worked_at.unwrap_or(0)).max(0) as u64);
        let runs = crate::secrets::something_runs(&self.mark).await;
        if runs {
            self.rests_since = Instant::now();
        }
        // An agent that is to be attached anew waits for what it left running too.
        let wanted = self.refresh && !runs;
        if wanted || crate::secrets::let_go(self.rests_since.elapsed(), idle, self.shared.secrets.may_rest(), runs) {
            shepherd_protocol::debug!("{}: its work is done; the agent goes, and the secrets with it", self.id);
            self.refresh = false;
            self.detach().await;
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
        // What a transcript gains while the agent makes its copy of the
        // conversation is that copy: the trace has it already.
        let working = self.state.is_some_and(SessionState::is_active) || self.settle.is_some();
        if self.meta.fork.is_some() || (self.backend.is_some() && working) {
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

    /// A turn ended: the agent of a session that was forked has made its
    /// copy of the conversation once its transcript is there.
    fn copied(&mut self) {
        if self.meta.fork.is_some() && self.transcript_path().is_some() {
            self.meta.fork = None;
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

    /// `copy`: start as a copy of another conversation, where the agent
    /// makes one when it starts.
    async fn open_backend(&mut self, resume: Option<&str>, copy: Option<&CopyOf>) -> Result<BackendSession, String> {
        // Asked for at every attach and never stored, like the host's instructions.
        let mut spec = self.meta.spec.clone();
        let grant = self.shared.grant(spec.kind, &spec.cwd).await;
        if let Some(told) = self.shared.secret_instructions(&spec.cwd, &grant) {
            spec.system_prompt = Some(spec.system_prompt.take().map_or(told.clone(), |own| format!("{own}\n\n{told}")));
        }
        let (holds, secrets) = match grant {
            Grant::Nothing => (Holds::Nothing, Vec::new()),
            Grant::Refused(_) => (Holds::Missing, Vec::new()),
            Grant::Values(mut values) => {
                // Another one each time: what the agent before this one left
                // is told from what this one starts.
                self.mark = format!("{}.{}", self.id, enc::random_b32(8));
                values.push((crate::secrets::MARK.to_owned(), self.mark.clone()));
                (Holds::Values, values)
            }
        };
        let opened = self.start_backend(&spec, secrets, resume, copy).await;
        if opened.is_ok() {
            self.secrets = holds;
            self.rests_since = Instant::now();
            self.shared.secrets.holds(&self.id, holds == Holds::Values);
        } else if holds == Holds::Values {
            // It may have started something (an MCP server) before it failed.
            crate::secrets::end_all(&self.mark);
        }
        opened
    }

    /// `secrets`: variables for the agent's own process.
    async fn start_backend(
        &self,
        spec: &SessionSpec,
        secrets: Vec<(String, String)>,
        resume: Option<&str>,
        copy: Option<&CopyOf>,
    ) -> Result<BackendSession, String> {
        match spec.backend.as_str() {
            "copilot" => {
                let context = crate::copilot::SessionContext { session_id: &self.id, spec, cwd: &self.meta.cwd, secrets };
                self.shared.copilot.open(context, resume, self.shared.tool_host.clone(), self.sink.clone()).await.map(BackendSession::Copilot)
            }
            "claude" => {
                let context = crate::copilot::SessionContext { session_id: &self.id, spec, cwd: &self.meta.cwd, secrets };
                self.shared.claude.open(context, resume, copy, self.shared.tool_host.clone(), self.sink.clone()).await.map(BackendSession::Claude)
            }
            "mock" if self.shared.enable_mock => {
                let options = crate::mock::MockOptions {
                    session_id: self.id.clone(),
                    kind: spec.kind,
                    cwd: self.meta.cwd.clone(),
                    auto_approve: spec.permission_mode == PermissionMode::Auto,
                    long_context: spec.context_tier.as_deref() == Some(crate::mock::LONG_CONTEXT),
                    tool_host: self.shared.tool_host.clone(),
                    system_prompt: spec.system_prompt.clone(),
                    secrets,
                };
                Ok(BackendSession::Mock(crate::mock::MockSession::open(resume, options, self.sink.clone())))
            }
            other => Err(format!("the \"{other}\" agent is not available on this worker")),
        }
    }

    /// The pictures a message names, which arrived before it. `None` when
    /// one is missing: the message is not sent then, and its sender is told.
    fn pictures_of(&mut self, images: &[String]) -> Option<Vec<Picture>> {
        if images.is_empty() {
            return Some(Vec::new());
        }
        match self.shared.staged.lock().unwrap().take(&self.id, images) {
            Ok(pictures) => Some(pictures),
            Err(message) => {
                self.refuse(format!("the message was not sent: {message}"));
                None
            }
        }
    }

    async fn send(&mut self, text: String, mode: Delivery, source: String, heard: Option<String>, images: Vec<String>) {
        let Some(pictures) = self.pictures_of(&images) else { return };
        // A message is never taken as the answer to a question that is
        // open: whoever sent it may not have seen the question (Shepherd
        // passing something on, an update, a line typed a moment too soon).
        // Only an answer answers (`Cmd::Answer`, which names the question);
        // a message is a message, and waits behind the question.
        //
        // A message that finds the session at rest begins a turn: what the
        // trace holds before it is what the agent knows when it gets it.
        // Such a message is given a name, which the agent keeps with it in
        // its own record of the conversation, so that the conversation can
        // be forked above it. One that joins a turn (steered, queued, held
        // behind a question) has no such place and no name.
        let begins = !self.state.is_some_and(SessionState::is_active) && self.questions.is_empty() && self.behind_question.is_empty();
        let id = begins.then(crate::copilot::uuid_v4);
        self.record(id.as_deref(), &text, mode, &source, heard.is_some(), &pictures);
        if !self.questions.is_empty() {
            self.behind_question.push_back(Cmd::Deliver { id, text, mode, source, heard, pictures });
            return;
        }
        self.deliver(id, text, mode, source, heard, pictures).await;
    }

    /// Put what was said in the trace, with the pictures that came along:
    /// they leave the event there as any picture does (see [`take_pictures`]).
    fn record(&mut self, id: Option<&str>, text: &str, mode: Delivery, source: &str, interrupted: bool, pictures: &[Picture]) {
        let mut said = json!({"text": text, "source": source, "mode": mode});
        if let Some(id) = id {
            said["id"] = json!(id);
        }
        if interrupted {
            said["interrupted"] = json!(true);
        }
        if !pictures.is_empty() {
            said["images"] = pictures.iter().map(|picture| json!({"mime": picture.mime, "data": picture.base64()})).collect();
        }
        self.persist(kind::USER, said);
    }

    /// Give it to the agent.
    async fn deliver(&mut self, id: Option<String>, text: String, mode: Delivery, source: String, heard: Option<String>, pictures: Vec<Picture>) {
        if let Err(message) = self.attach().await {
            self.fail(message);
            return;
        }
        if !self.state.is_some_and(SessionState::is_active) {
            self.set_state(SessionState::Running, None);
        }
        // The trace keeps what was said. The agent is also told what the
        // user ran themselves since its last turn; that a message was
        // spoken, so it can answer in a way that works when read aloud; and
        // how much of its last reply was heard, when this cut it short.
        let wire_text = shepherd_protocol::voice::wire_text(&self.told.before(&text), &source, heard.as_deref());
        let result = match &self.backend {
            Some(backend) => backend.send(id.as_deref(), &wire_text, mode, pictures).await,
            None => Err("no agent attached".into()),
        };
        if let Err(message) = result {
            // A dead agent process surfaces here first; drop it so the next
            // message re-attaches instead of failing the same way.
            self.backend = None;
            self.without_secrets();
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
        // What it left running has the secrets too, and would end with it:
        // `let_go` comes back to this.
        if self.secrets == Holds::Values && crate::secrets::something_runs(&self.mark).await {
            return;
        }
        self.refresh = false;
        self.detach().await;
    }

    /// The answer to the question `request_id`, from whoever saw it (`by`).
    /// An answer to a question that is not open — answered already, or the
    /// turn is over — is refused: it is no part of what happened here.
    async fn answer(&mut self, request_id: String, answer: String, by: String) {
        let result = match &self.backend {
            Some(backend) => backend.answer(&request_id, &answer).await,
            None => Err("the session is not attached to an agent".into()),
        };
        match result {
            Ok(()) => {
                let mut done = json!({"id": request_id, "answer": answer});
                if !by.is_empty() {
                    done["by"] = json!(by);
                }
                self.persist(kind::QUESTION_DONE, done);
                self.questions.retain(|id| id != &request_id);
                self.unblock();
                self.release();
            }
            Err(e) => self.refuse(format!("the answer was not delivered: {e}")),
        }
    }

    /// No question is open any more: what waited behind one goes to the
    /// agent, in the order it came (the loop hands it over, as it does with
    /// what waited for the worktree).
    fn release(&mut self) {
        if self.questions.is_empty() {
            self.deferred.append(&mut self.behind_question);
        }
    }

    /// After a decision: back to running unless something else is pending.
    fn unblock(&mut self) {
        let blocked = self.backend.as_ref().is_some_and(BackendSession::is_waiting);
        if self.state == Some(SessionState::Waiting) && !blocked {
            self.set_state(SessionState::Running, None);
        }
    }

    async fn configure(&mut self, model: Option<String>, effort: Option<String>, context_tier: Option<String>, permission_mode: Option<PermissionMode>) {
        if model.is_some() || effort.is_some() || context_tier.is_some() {
            if let Some(model) = model {
                self.meta.spec.model = Some(model);
            }
            if let Some(effort) = effort {
                self.meta.spec.effort = Some(effort).filter(|e| !e.is_empty());
            }
            if let Some(tier) = context_tier {
                self.meta.spec.context_tier = Some(tier).filter(|t| !t.is_empty());
            }
            let spec = &self.meta.spec;
            let (model, effort, tier) = (spec.model.clone().unwrap_or_default(), spec.effort.clone(), spec.context_tier.clone());
            if let Some(backend) = &self.backend
                && !model.is_empty()
                && let Err(e) = backend.set_model(&model, effort.as_deref(), tier.as_deref()).await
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
        // A worktree goes with the last session that works in it: a fork
        // works where the session it was forked from does.
        if let (Some(worktree), Some(root)) = (self.meta.worktree.as_deref(), self.meta.repo_root.as_deref()) {
            self.shared.worktrees.left(Path::new(root), Path::new(worktree), !self.meta.put_away).await;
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
    fn what_a_session_cost_goes_on_when_its_agent_counts_from_zero_again() {
        let carried = |costs: &mut Costs, mut event: Value| {
            costs.carry_on(&mut event);
            event
        };
        let mut costs = Costs::default();
        assert_eq!(carried(&mut costs, json!({"usd": 0.25})), json!({"usd": 0.25}));
        assert_eq!(carried(&mut costs, json!({"usd": 0.5})), json!({"usd": 0.5}));
        // The agent was started again for the conversation: its total starts over.
        assert_eq!(carried(&mut costs, json!({"usd": 0.125})), json!({"usd": 0.625}));
        assert_eq!(carried(&mut costs, json!({"usd": 0.25})), json!({"usd": 0.75}));
        // Each unit on its own; one that is not reported stays where it is.
        assert_eq!(carried(&mut costs, json!({"credits_nano": 500, "premium_requests": 2})), json!({"credits_nano": 500, "premium_requests": 2.0}));
        assert_eq!(carried(&mut costs, json!({"credits_nano": 200, "premium_requests": null})), json!({"credits_nano": 700}));
        assert_eq!(carried(&mut costs, json!({"premium_requests": 1})), json!({"premium_requests": 3.0}));
        // What is not an amount is not passed on, and changes nothing.
        for nonsense in [json!("a lot"), json!(-1), json!(f64::MAX), json!([1])] {
            assert_eq!(carried(&mut costs, json!({"usd": nonsense, "other": 1})), json!({"other": 1}));
        }
        assert_eq!(carried(&mut costs, json!({"usd": 0.5})), json!({"usd": 1.0}));
        // It survives a restart of the worker, and a session from before has none.
        let meta = Meta { costs, ..Default::default() };
        let stored: Meta = serde_json::from_slice(&serde_json::to_vec(&meta).unwrap()).unwrap();
        assert_eq!(stored.costs, costs);
        let old: Meta = serde_json::from_str(r#"{"spec":{"backend":"claude","cwd":"/w"}}"#).unwrap();
        assert_eq!(old.costs, Costs::default());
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

    #[test]
    fn pictures_leave_an_event_as_parts_and_are_sent_once() {
        let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
        picture.extend((0..image::PART + 1000).map(|n| (n % 251) as u8));
        let event = || {
            json!({"id": "c1", "ok": true, "output": "[image]", "images": [
                {"mime": "text/html", "data": enc::b64_std(&picture)},
                {"mime": "image/png", "data": enc::b64_std(b"<svg onload=alert(1)>")},
                {"mime": "image/png", "data": "not base64!"},
                {"mime": "image/png"},
            ]})
        };
        let (mut data, mut known) = (event(), HashSet::new());
        let parts = take_pictures(&mut data, &mut known);
        // Only what is a picture by its bytes is kept, under the type the bytes say.
        let id = image::id(&picture);
        assert_eq!(data, json!({"id": "c1", "ok": true, "output": "[image]", "images": [{"id": id, "mime": "image/png", "size": picture.len()}]}));
        assert_eq!(parts.len(), 2);
        let mut bytes = Vec::new();
        for part in &parts {
            assert_eq!((part["id"].as_str(), part["offset"].as_u64()), (Some(id.as_str()), Some(bytes.len() as u64)));
            assert!(part.to_string().len() < MAX_EVENT, "a part is never cut short");
            bytes.extend(enc::unb64(part["data"].as_str().unwrap()).unwrap());
        }
        assert_eq!(bytes, picture);
        // Shown again, it is named again and not sent again.
        let mut again = event();
        assert!(take_pictures(&mut again, &mut known).is_empty());
        assert_eq!(again, data);
        // Nothing that is a picture: the event says nothing of pictures.
        let mut none = json!({"id": "c2", "images": [{"data": enc::b64_std(b"plain text")}]});
        assert!(take_pictures(&mut none, &mut known).is_empty());
        assert_eq!(none, json!({"id": "c2"}));
        let mut huge = json!({"images": [{"data": "A".repeat(image::MAX_BYTES * 2)}]});
        assert!(take_pictures(&mut huge, &mut known).is_empty() && huge.get("images").is_none());
    }

    #[test]
    fn the_spool_knows_how_much_of_it_is_pictures() {
        let dir = std::env::temp_dir().join(format!("shepherd-spool-{}", enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let event = |seq: u64, kind: &str, data: Value| Event { seq, ts: 1, kind: kind.into(), data };
        let mut spool = Spool::open(&dir);
        spool.push(event(1, kind::IMAGE, json!({"id": "a", "data": "A".repeat(1000)})));
        spool.push(event(2, kind::TOOL_END, json!({"id": "c1", "output": "B".repeat(5000), "data": "not a picture"})));
        spool.push(event(3, kind::IMAGE, json!({"id": "b", "data": "C".repeat(300)})));
        assert_eq!(spool.pictures, 1300);
        // After a restart it is what the file says.
        assert_eq!(Spool::open(&dir).pictures, 1300);
        spool.ack(2);
        assert_eq!(spool.pictures, 300);
        spool.ack(3);
        assert_eq!((spool.pictures, spool.unacked.len()), (0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
