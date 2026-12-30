//! The worker: runs coding-agent sessions on one machine and mirrors
//! everything they do to the orchestrator. A machine has one worker; where
//! its sessions run is decided by the server's projects, each a folder on
//! this machine (see [`check_project_folder`]).
//!
//! The same [`Worker`] is used in two ways:
//! - standalone (`shepherd-worker`), connected to the server over a WebSocket
//!   ([`link`]), and
//! - embedded in the server process, connected by in-memory channels. The
//!   embedded worker additionally gets a [`ToolHost`] which is how the
//!   orchestrator agent receives its session-management tools.

pub mod backend;
pub mod claude;
pub mod cli;
pub mod config;
pub mod copilot;
pub mod diff;
pub mod external;
pub mod forward;
pub mod fs;
pub mod git;
pub mod history;
pub mod install;
pub mod link;
pub mod mock;
pub mod net;
pub mod pictures;
pub mod proc;
pub mod rpc;
pub mod secrets;
pub mod session;
pub mod shell;
pub mod terminal;
pub mod tls;
pub mod update;
mod workspace;
pub mod worktree;

pub use backend::{BoxFuture, ToolDef, ToolHost, ToolResult};

use copilot::CopilotHub;
use serde_json::{Value, json};
use session::{Cmd, Meta};
use shepherd_protocol::{BackendInfo, DiffMode, Folder, FoundConversation, LoginPrompt, ModelInfo, Request, SessionSpec, ToServer, ToWorker, WorkerInfo, kind};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// The environment variable a machine's join key is read from. It is taken
/// out of the environment of everything the worker starts: the agents run
/// other people's code, and the key would let that code add workers.
pub const JOIN_KEY_VAR: &str = "SHEPHERD_JOIN_KEY";

/// Why a session did not begin.
enum Refused {
    /// What was asked for cannot be.
    Wrong(String),
    /// It could not be stored here, so nothing of it is.
    Unstored(String),
}

impl From<String> for Refused {
    fn from(message: String) -> Self {
        Refused::Wrong(message)
    }
}

impl From<&str> for Refused {
    fn from(message: &str) -> Self {
        Refused::Wrong(message.to_owned())
    }
}

/// Said of a session this worker holds nothing of.
const GONE: &str = "This worker no longer has the session: it was never stored there, or its state was removed.";

pub struct WorkerOptions {
    /// Where session metadata, spools and worktrees are kept.
    pub state_dir: PathBuf,
    /// Extra tools for sessions (the orchestrator's tools); `None` on remote workers.
    pub tool_host: Option<Arc<dyn ToolHost>>,
    /// Offer the scripted `mock` agent.
    pub enable_mock: bool,
    /// Path of the Copilot CLI; discovered when `None`.
    pub copilot_path: Option<String>,
    /// If non-empty, projects (and so sessions) must be inside these folders.
    pub allowed_roots: Vec<PathBuf>,
}

/// An agent's CLI is hundreds of megabytes, and lines can be slow.
const UPDATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(20 * 60);

/// Folders of projects a server may name to one worker; more is not a list
/// of projects any more.
const MAX_PROJECTS: usize = 2000;
/// How often worktrees that something else still used are looked at again.
const TIDY: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Whether sessions may run in `dir`, a resolved path: it has to be inside
/// the folders the machine's owner limited the worker to (`roots`, when
/// there are any), and it has to be a project — not `/`, a home directory or
/// anything above one. An agent that starts in a home directory has the
/// user's keys and every other project in front of it.
pub fn check_project_folder(dir: &Path, roots: &[PathBuf], home: &Path) -> Result<(), String> {
    if !roots.is_empty() && !roots.iter().any(|root| dir.starts_with(root)) {
        return Err(format!("{} is outside the folders this worker is limited to", dir.display()));
    }
    if dir.parent().is_none() || home.starts_with(dir) {
        return Err(format!("{} is not a project folder: it holds a whole home directory. Choose the folder of one project.", dir.display()));
    }
    Ok(())
}

/// State shared between the dispatcher and the session actors.
pub struct Shared {
    pub(crate) state_dir: PathBuf,
    pub(crate) home: String,
    pub(crate) tool_host: Option<Arc<dyn ToolHost>>,
    pub(crate) enable_mock: bool,
    pub(crate) copilot: CopilotHub,
    pub(crate) claude: claude::ClaudeHub,
    /// The home directory with links resolved, for [`check_project_folder`].
    home_dir: PathBuf,
    allowed_roots: Vec<PathBuf>,
    /// The folders of this worker's projects, as the server last named them
    /// ([`ToWorker::Projects`]). Conversations held outside Shepherd are
    /// looked for in these.
    projects: Mutex<Vec<PathBuf>>,
    out: mpsc::UnboundedSender<ToServer>,
    /// This machine's end of forwarded ports.
    pub(crate) forwarding: Arc<forward::Forwarding>,
    /// The secrets of the projects here (see [`secrets`]).
    pub(crate) secrets: secrets::Secrets,
    /// The owner's terminals on this machine.
    terminals: Arc<terminal::Terminals>,
    connected: AtomicBool,
    sessions: Mutex<HashMap<String, mpsc::UnboundedSender<Cmd>>>,
    /// Highest seq the server reported per session at the last handshake.
    known_seq: Mutex<HashMap<String, u64>>,
    /// When the owner was last told that state cannot be written (ms).
    told_unsaved: std::sync::atomic::AtomicI64,
    /// Sessions loaded from disk for the first time in this process get an
    /// "interrupted" note if they were mid-turn.
    seen: Mutex<std::collections::HashSet<String>>,
    /// Sessions in the middle of a turn.
    active: Mutex<std::collections::HashSet<String>>,
    /// The scripted agent pretends to need a sign-in (for testing that flow).
    mock_signed_out: AtomicBool,
    /// The agents' own conversations this worker has sessions for, by their
    /// id (see [`external`]).
    natives: Mutex<HashMap<String, Known>>,
    /// Conversations whose session was deleted here: never imported again.
    forgotten: Mutex<HashSet<String>>,
    /// The worktrees this worker made, and the sessions that work in each.
    pub(crate) worktrees: Arc<worktree::Sharing>,
    /// Held while the server's archived sessions are put away (see
    /// [`Worker::put_away`]): one list at a time.
    putting_away: tokio::sync::Mutex<()>,
    /// Conversations reported to the server on this connection.
    announced: Mutex<HashSet<String>>,
    /// Transcripts imported at the same time.
    pub(crate) imports: Arc<tokio::sync::Semaphore>,
    /// Have the watcher look now (see [`watch`]).
    look: Arc<tokio::sync::Notify>,
    /// Agents whose CLI is being updated.
    updating: Mutex<HashSet<String>>,
    watching: AtomicBool,
    /// Pictures that wait for the message they go with.
    pub(crate) staged: Mutex<pictures::Staged>,
    /// Commands of the user that are running, on the whole worker.
    pub(crate) shells: AtomicUsize,
    /// What a terminal on this machine has in its environment that this
    /// process lacks, asked once (see [`cli::shell_env`]).
    terminal_env: tokio::sync::OnceCell<Vec<(String, String)>>,
}

/// A conversation of an agent that a session of this worker continues.
#[derive(Clone)]
pub(crate) struct Known {
    session_id: String,
    backend: String,
    cwd: String,
    /// How much of its transcript was in the trace when this was recorded.
    offset: u64,
}

impl Shared {
    /// Queue a message for the server. Dropped while disconnected: stored
    /// events are replayed from the spool on reconnect, and live events are
    /// only meaningful in the moment.
    pub(crate) fn send(&self, message: ToServer) {
        if self.connected.load(Ordering::SeqCst) {
            let _ = self.out.send(message);
        }
    }

    pub(crate) fn forget(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
        self.staged.lock().unwrap().forget(session_id);
    }

    /// Tell whoever is watching a session about something that could not be
    /// done for it. It is said in the moment and not kept in the trace.
    pub(crate) fn report(&self, session_id: &str, message: impl Into<String>) {
        self.send(ToServer::Live { session_id: session_id.to_owned(), kind: kind::ERROR.into(), data: json!({"message": message.into()}) });
    }

    /// What was asked cannot be done because this worker holds nothing of
    /// the session: it was never stored here, or its state was removed. The
    /// server stops waiting for it, and may begin it again.
    pub(crate) fn report_gone(&self, session_id: &str, message: impl Into<String>) {
        self.send(ToServer::Live { session_id: session_id.to_owned(), kind: kind::ERROR.into(), data: json!({"message": message.into(), "gone": true}) });
    }

    /// A session's state could not be written. It goes on from memory, and
    /// that is lost when the worker restarts: the owner is told, now and
    /// then, for as long as it lasts.
    pub(crate) fn unsaved(&self, dir: &Path, error: &std::io::Error) {
        const EVERY_MS: i64 = 5 * 60 * 1000;
        shepherd_protocol::warn!("could not save session metadata in {}: {error}", dir.display());
        let now = shepherd_protocol::now_ms();
        let told = self.told_unsaved.swap(now, Ordering::SeqCst);
        if now - told < EVERY_MS {
            self.told_unsaved.store(told, Ordering::SeqCst);
            return;
        }
        let message = format!(
            "this worker cannot write to {} ({error}). Is its disk full? Its sessions go on, but what they do now is lost if the worker restarts.",
            self.state_dir.display()
        );
        self.send(ToServer::Notice { level: "error".into(), message });
    }

    /// The environment a command of the user's runs with, on top of this
    /// process's own: what their terminal would give it.
    pub(crate) async fn terminal_env(&self) -> Vec<(String, String)> {
        // The tests run what they run with what they have.
        let ask = async { if cfg!(test) { Vec::new() } else { cli::shell_env().await } };
        self.terminal_env.get_or_init(|| ask).await.clone()
    }

    /// Whether sessions may run in `dir` (a resolved path).
    pub(crate) fn check_project(&self, dir: &Path) -> Result<(), String> {
        check_project_folder(dir, &self.allowed_roots, &self.home_dir)
    }

    /// Whether the folder picker may show `dir`: anything, unless the worker
    /// is limited to folders.
    fn check_visible(&self, dir: &Path) -> Result<(), String> {
        if self.allowed_roots.is_empty() || self.allowed_roots.iter().any(|root| dir.starts_with(root)) {
            Ok(())
        } else {
            Err(format!("{} is outside the folders this worker is limited to", dir.display()))
        }
    }

    pub(crate) fn mark_active(&self, session_id: &str, active: bool) {
        let mut set = self.active.lock().unwrap();
        if active {
            set.insert(session_id.to_owned());
        } else {
            set.remove(session_id);
        }
    }

    fn session_dir(&self, session_id: &str) -> PathBuf {
        self.state_dir.join("sessions").join(session_id)
    }

    /// Where uploads are assembled before they are moved into place.
    fn staging_dir(&self) -> PathBuf {
        self.state_dir.join("uploads")
    }

    fn forgotten_file(&self) -> PathBuf {
        self.state_dir.join("forgotten")
    }

    /// A session continues this conversation of its agent.
    pub(crate) fn remember_native(&self, native_id: &str, session_id: &str, backend: &str, cwd: &str, offset: u64) {
        let known = Known { session_id: session_id.to_owned(), backend: backend.to_owned(), cwd: cwd.to_owned(), offset };
        self.natives.lock().unwrap().insert(native_id.to_owned(), known);
    }

    /// The session of this conversation was deleted.
    pub(crate) fn forget_native(&self, native_id: &str) {
        self.natives.lock().unwrap().remove(native_id);
        if self.forgotten.lock().unwrap().insert(native_id.to_owned()) {
            use std::io::Write;
            let file = std::fs::OpenOptions::new().create(true).append(true).open(self.forgotten_file());
            if let Err(e) = file.and_then(|mut f| writeln!(f, "{native_id}")) {
                shepherd_protocol::warn!("could not record a deleted conversation: {e}");
            }
        }
    }

    /// Read what the state directory says about the agents' conversations
    /// and the worktrees of the sessions.
    fn load_natives(&self) {
        let mut natives = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(self.state_dir.join("sessions")) {
            for entry in entries.flatten() {
                let session_id = entry.file_name().to_string_lossy().into_owned();
                let Some(meta) = Meta::load(&entry.path()) else { continue };
                if let Some(worktree) = &meta.worktree {
                    self.worktrees.join(worktree, !meta.put_away);
                    self.worktrees.worked(worktree, meta.worked_at.unwrap_or(0));
                }
                let Some(native_id) = meta.native_id.or(meta.spec.resume) else { continue };
                natives.insert(native_id, Known { session_id, backend: meta.spec.backend, cwd: meta.cwd, offset: meta.transcript_offset });
            }
        }
        *self.natives.lock().unwrap() = natives;
        let forgotten = std::fs::read_to_string(self.forgotten_file()).unwrap_or_default();
        *self.forgotten.lock().unwrap() = forgotten.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
    }
}

/// What the watcher remembers between looks.
#[derive(Default)]
struct Watch {
    /// Size and time of each transcript of a session, by conversation.
    stamps: HashMap<String, (u64, i64)>,
    /// Conversations with nothing to import yet, as they were then.
    empty: HashMap<String, (u64, i64)>,
    copilot_dirs: copilot::DirCache,
}

impl Watch {
    /// Look at the agents' conversations once: the sessions whose
    /// transcript changed, and conversations this worker has no session for.
    fn look(&mut self, shared: &Shared) -> (Vec<String>, Vec<FoundConversation>) {
        let natives = shared.natives.lock().unwrap().clone();
        let projects = shared.projects.lock().unwrap().clone();
        let discover = !projects.is_empty() && shared.connected.load(Ordering::SeqCst);
        let candidates = if discover { external::candidates(&projects, &mut self.copilot_dirs) } else { Vec::new() };
        let mut paths: HashMap<&str, &Path> = candidates.iter().map(|(_, id, path)| (id.as_str(), path.as_path())).collect();

        let mut changed = Vec::new();
        for (native_id, known) in &natives {
            let path = paths.remove(native_id.as_str()).map(Path::to_path_buf).or_else(|| external::transcript(&known.backend, native_id, &known.cwd, false));
            let Some(now) = path.as_deref().and_then(external::stamp) else { continue };
            let differs = match self.stamps.insert(native_id.clone(), now) {
                Some(before) => before != now,
                None => now.0 != known.offset,
            };
            if differs {
                changed.push(known.session_id.clone());
            }
        }

        let mut found = Vec::new();
        if discover {
            let forgotten = shared.forgotten.lock().unwrap().clone();
            let mut announced = shared.announced.lock().unwrap();
            let mut fresh: Vec<(&str, &String, &PathBuf, (u64, i64))> = candidates
                .iter()
                .filter(|(_, id, _)| !natives.contains_key(id) && !forgotten.contains(id) && !announced.contains(id))
                .filter_map(|(backend, id, path)| Some((*backend, id, path, external::stamp(path)?)))
                .filter(|(_, id, _, now)| self.empty.get(*id) != Some(now))
                .collect();
            // The newest first, and a bounded number per look: a project
            // with years of conversations arrives over a few minutes.
            fresh.sort_by_key(|(.., now)| std::cmp::Reverse(now.1));
            for (backend, native_id, path, now) in fresh {
                if found.len() >= external::FOUND_PER_TICK {
                    break;
                }
                match external::describe(backend, native_id, path, &projects) {
                    Some(conversation) => {
                        self.empty.remove(native_id);
                        announced.insert(native_id.clone());
                        found.push(conversation);
                    }
                    None => {
                        self.empty.insert(native_id.clone(), now);
                    }
                }
            }
        }
        found.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        (changed, found)
    }
}

pub struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    /// Create a worker. Messages for the server arrive on the returned receiver.
    pub fn new(options: WorkerOptions) -> (Arc<Worker>, mpsc::UnboundedReceiver<ToServer>) {
        let (out, rx) = mpsc::unbounded_channel();
        // Spools hold session transcripts: keep them private to this user.
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::create_dir_all(&options.state_dir);
            let _ = std::fs::set_permissions(&options.state_dir, std::fs::Permissions::from_mode(0o700));
        }
        // A root that cannot be resolved right now (a mount that is not there
        // yet) stays in the list as it was given: it then matches nothing,
        // which is safe. Dropping it could leave the list empty, and an
        // empty list means "anywhere".
        let allowed_roots = options
            .allowed_roots
            .iter()
            .map(|root| {
                std::fs::canonicalize(root).unwrap_or_else(|e| {
                    shepherd_protocol::warn!("the folder {} is not available ({e}); no project can be in it", root.display());
                    root.clone()
                })
            })
            .collect();
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        let shared = Arc::new(Shared {
            worktrees: Arc::new(worktree::Sharing::new(&options.state_dir)),
            putting_away: Default::default(),
            secrets: Default::default(),
            state_dir: options.state_dir,
            home_dir: std::fs::canonicalize(&home).unwrap_or_else(|_| PathBuf::from(&home)),
            home,
            tool_host: options.tool_host,
            enable_mock: options.enable_mock,
            copilot: CopilotHub::new(options.copilot_path),
            claude: claude::ClaudeHub::new(),
            allowed_roots,
            projects: Mutex::new(Vec::new()),
            forwarding: forward::Forwarding::new(out.clone()),
            terminals: terminal::Terminals::new(out.clone()),
            out,
            connected: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
            known_seq: Mutex::new(HashMap::new()),
            told_unsaved: std::sync::atomic::AtomicI64::new(0),
            seen: Mutex::new(Default::default()),
            active: Mutex::new(Default::default()),
            mock_signed_out: AtomicBool::new(std::env::var("SHEPHERD_MOCK_SIGNED_OUT").is_ok_and(|v| v == "1")),
            natives: Mutex::new(HashMap::new()),
            forgotten: Mutex::new(HashSet::new()),
            announced: Mutex::new(HashSet::new()),
            imports: Arc::new(tokio::sync::Semaphore::new(2)),
            updating: Mutex::new(HashSet::new()),
            watching: AtomicBool::new(false),
            look: Arc::default(),
            staged: Mutex::default(),
            shells: AtomicUsize::new(0),
            terminal_env: tokio::sync::OnceCell::new(),
        });
        // Uploads that were cut off by a restart are of no use to anyone.
        let _ = std::fs::remove_dir_all(shared.staging_dir());
        shared.load_natives();
        (Arc::new(Worker { shared }), rx)
    }

    /// True while restarting would interrupt something: a session in the
    /// middle of a turn, a command or a terminal of the user's, or an agent
    /// being updated.
    pub fn busy(&self) -> bool {
        !self.shared.active.lock().unwrap().is_empty()
            || !self.shared.updating.lock().unwrap().is_empty()
            || self.shared.shells.load(Ordering::SeqCst) > 0
            || self.shared.terminals.any()
    }

    /// The proxy settings changed (see `shepherd_protocol::proxy`): let the
    /// agent process pick them up as soon as no session is using it.
    pub async fn proxy_changed(&self) {
        self.shared.copilot.restart_if_unused().await;
    }

    /// Tell the owner something that is not about one session.
    pub fn notice(&self, level: &str, message: impl Into<String>) {
        self.shared.send(ToServer::Notice { level: level.to_owned(), message: message.into() });
    }

    /// Describe this machine and the agents it can run.
    pub async fn info(&self) -> WorkerInfo {
        let mut backends = vec![self.shared.copilot.describe().await];
        // Claude Code is offered where it is installed.
        if self.shared.claude.installed() {
            backends.push(self.shared.claude.describe().await);
        }
        if self.shared.enable_mock {
            let signed_out = self.shared.mock_signed_out.load(Ordering::SeqCst);
            backends.push(BackendInfo {
                name: "mock".into(),
                ready: !signed_out,
                can_login: signed_out,
                version: Some("scripted".into()),
                detail: Some(if signed_out { "not signed in" } else { "built-in test agent, spends no credits" }.into()),
                models: ["mock-1", "mock-2"]
                    .iter()
                    .map(|id| ModelInfo {
                        id: id.to_string(),
                        name: id.to_string(),
                        efforts: vec!["low".into(), "high".into()],
                        context: Some(128_000),
                        cost: Some("free".into()),
                        // One model with a choice of window, one without.
                        tiers: if *id == "mock-2" { crate::mock::tiers() } else { Vec::new() },
                    })
                    .collect(),
                ..Default::default()
            });
        }
        for backend in &mut backends {
            backend.updating = self.shared.updating.lock().unwrap().contains(&backend.name);
        }
        WorkerInfo {
            hostname: hostname(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            user: std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default(),
            home: self.shared.home.clone(),
            roots: self.shared.allowed_roots.iter().map(|root| root.to_string_lossy().into_owned()).collect(),
            backends,
        }
    }

    /// Call when the link to the server is up. `resume` is what the server
    /// already holds; everything newer is replayed from the spools.
    pub fn connected(self: &Arc<Self>, resume: HashMap<String, u64>) {
        *self.shared.known_seq.lock().unwrap() = resume.clone();
        self.shared.connected.store(true, Ordering::SeqCst);
        self.shared.forwarding.connected();
        self.shared.terminals.connected();
        // Conversations the server did not take on the last connection are
        // offered again.
        self.shared.announced.lock().unwrap().clear();
        if !self.shared.watching.swap(true, Ordering::SeqCst) {
            tokio::spawn(watch(Arc::downgrade(self)));
            tokio::spawn(tidy(Arc::downgrade(self)));
            tokio::spawn(secrets::watch(Arc::downgrade(&self.shared)));
        }
        // One that has had no event yet may be on its way here.
        self.report_missing(resume.iter().filter(|(_, seq)| **seq > 0).map(|(id, _)| id.clone()).collect());
        self.replay(resume);
    }

    /// Say which of the server's sessions this worker holds nothing of, so
    /// that none of them looks busy for ever.
    fn report_missing(self: &Arc<Self>, sessions: Vec<String>) {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            for session_id in sessions {
                let live = shared.sessions.lock().unwrap().contains_key(&session_id);
                if !live && is_safe_id(&session_id) && !shared.session_dir(&session_id).join("meta.json").exists() {
                    shared.report_gone(&session_id, GONE);
                }
            }
        });
    }

    /// Send again what the server does not hold: per session, everything
    /// after the last event it has.
    pub fn replay(&self, resume: HashMap<String, u64>) {
        for (session_id, seq) in resume {
            // Only wake sessions that have something to say.
            let live = self.shared.sessions.lock().unwrap().get(&session_id).cloned();
            let mailbox = live.or_else(|| {
                let dir = self.shared.session_dir(&session_id);
                let spool_pending = std::fs::metadata(dir.join("spool.jsonl")).map(|m| m.len() > 0).unwrap_or(false);
                let first_time = !self.shared.seen.lock().unwrap().contains(&session_id);
                let was_active = first_time && Meta::load(&dir).and_then(|m| m.state).is_some_and(|s| s.is_active());
                (spool_pending || was_active).then(|| self.mailbox(&session_id)).flatten()
            });
            if let Some(mailbox) = mailbox {
                let _ = mailbox.send(Cmd::Resync(seq));
            }
        }
    }

    /// Call when the link drops.
    pub fn disconnected(&self) {
        self.shared.connected.store(false, Ordering::SeqCst);
        self.shared.forwarding.disconnected();
        self.shared.terminals.disconnected();
        self.shared.secrets.disconnected();
    }

    /// The mailbox of a session, loading it from disk if necessary.
    fn mailbox(&self, session_id: &str) -> Option<mpsc::UnboundedSender<Cmd>> {
        let mut sessions = self.shared.sessions.lock().unwrap();
        if let Some(mailbox) = sessions.get(session_id) {
            return Some(mailbox.clone());
        }
        // Ids become directory names; never follow one that could leave the state directory.
        if !is_safe_id(session_id) {
            return None;
        }
        let dir = self.shared.session_dir(session_id);
        let meta = Meta::load(&dir)?;
        let known = self.shared.known_seq.lock().unwrap().get(session_id).copied().unwrap_or(0);
        let first_time = self.shared.seen.lock().unwrap().insert(session_id.to_owned());
        let mailbox = session::spawn(self.shared.clone(), session_id.to_owned(), dir, meta, known, first_time);
        sessions.insert(session_id.to_owned(), mailbox.clone());
        Some(mailbox)
    }

    /// `after`: the server holds events of this session up to that one. The
    /// session was here before and is gone; it begins again, numbering on.
    fn create(&self, session_id: &str, spec: SessionSpec, has_prompt: bool, after: u64) -> Result<mpsc::UnboundedSender<Cmd>, Refused> {
        if !is_safe_id(session_id) {
            return Err("invalid session id".into());
        }
        let dir = self.shared.session_dir(session_id);
        if dir.join("meta.json").exists() {
            return Err("a session with this id already exists on the worker".into());
        }
        let unstored = |e: std::io::Error| {
            Refused::Unstored(format!("this worker cannot store the session in {} ({e}). Is its disk full?", self.shared.state_dir.display()))
        };
        std::fs::create_dir_all(&dir).map_err(unstored)?;
        // A conversation started elsewhere is continued, not begun.
        if let Some(native_id) = spec.resume.clone() {
            if external::Importer::new(&spec.backend).is_none() {
                return Err(format!("conversations of the \"{}\" agent cannot be continued", spec.backend).into());
            }
            if self.shared.natives.lock().unwrap().contains_key(&native_id) {
                return Err("this conversation already has a session on the worker".into());
            }
            self.shared.remember_native(&native_id, session_id, &spec.backend, &spec.cwd, 0);
        }
        let meta = Meta { native_id: spec.resume.clone(), spec, next_seq: after + 1, again: after > 0, ..Default::default() };
        // A session that cannot be stored would be gone, without a word,
        // the next time the worker starts: it does not begin.
        if let Err(e) = meta.try_save(&dir) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(unstored(e));
        }
        self.shared.seen.lock().unwrap().insert(session_id.to_owned());
        let mailbox = session::spawn(self.shared.clone(), session_id.to_owned(), dir, meta, after, false);
        self.shared.sessions.lock().unwrap().insert(session_id.to_owned(), mailbox.clone());
        if after > 0 {
            let _ = mailbox.send(Cmd::Again);
        }
        let _ = mailbox.send(Cmd::Init { idle: !has_prompt });
        Ok(mailbox)
    }

    /// Make a session that continues the conversation of `from` from above
    /// its message `at` (see [`Request::Fork`]). The new session works where
    /// the other does; what its agent remembers is a copy that the agent
    /// makes of its own record of the conversation, cut off above that
    /// message. The server holds the first `seq` events of its trace.
    async fn fork(&self, session_id: &str, mut spec: SessionSpec, from: &str, at: &str, seq: u64) -> Result<(), String> {
        if !is_safe_id(session_id) || at.is_empty() || at.len() > 64 {
            return Err("invalid session id".into());
        }
        let dir = self.shared.session_dir(session_id);
        if dir.join("meta.json").exists() {
            return Err("a session with this id already exists on the worker".into());
        }
        let source = self.mailbox(from).ok_or("the session to fork is not known on the worker (was its state directory removed?)")?;
        let (reply, origin) = oneshot::channel();
        source.send(Cmd::Origin { reply }).map_err(|_| "the session to fork has ended")?;
        let origin = origin.await.map_err(|_| "the session to fork has ended")??;
        if origin.backend != spec.backend {
            return Err("a conversation keeps the agent it started with".into());
        }
        spec.resume = None;
        let mut meta = Meta {
            cwd: origin.cwd.clone(),
            start_head: origin.start_head,
            start_at: origin.start_at,
            worktree: origin.worktree,
            repo_root: origin.repo_root,
            // A fork of a session that is put away has no folder to work in
            // either, until it is given something to do.
            put_away: origin.put_away,
            initialized: true,
            next_seq: seq + 1,
            ..Default::default()
        };
        // What the agent remembers. A conversation its agent never took up
        // has nothing to remember.
        if let Some(native_id) = origin.native_id {
            let copied = match spec.backend.as_str() {
                "copilot" => Some(self.shared.copilot.fork(&native_id, at).await?),
                "mock" if self.shared.enable_mock => Some(mock::fork(&native_id, at)?),
                "claude" => {
                    // Claude Code copies when a process starts: find where
                    // the copy has to end, and leave the copying to then.
                    let (source, cwd, name) = (native_id.clone(), PathBuf::from(&origin.cwd), at.to_owned());
                    let upto = tokio::task::spawn_blocking(move || claude::fork_point(&source, &cwd, &name)).await.map_err(|e| e.to_string())??;
                    meta.fork = upto.map(|upto| backend::CopyOf { native_id, upto });
                    None
                }
                other => return Err(format!("conversations of the \"{other}\" agent cannot be forked")),
            };
            if let Some((copy, counted)) = copied {
                // Everything the copy holds is in the trace already.
                let transcript = external::transcript(&spec.backend, &copy, &origin.cwd, false);
                meta.transcript_offset = transcript.and_then(|path| external::complete_len(&path)).unwrap_or(0);
                meta.costs.inherit(&counted);
                self.shared.remember_native(&copy, session_id, &spec.backend, &origin.cwd, meta.transcript_offset);
                meta.native_id = Some(copy);
            }
        }
        meta.spec = spec;
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        meta.save(&dir);
        if let Some(worktree) = &meta.worktree {
            self.shared.worktrees.join(worktree, !meta.put_away);
        }
        self.shared.seen.lock().unwrap().insert(session_id.to_owned());
        let mailbox = session::spawn(self.shared.clone(), session_id.to_owned(), dir, meta, seq, false);
        self.shared.sessions.lock().unwrap().insert(session_id.to_owned(), mailbox.clone());
        let _ = mailbox.send(Cmd::Forked { from: from.to_owned() });
        Ok(())
    }

    /// The server's archived sessions, said when the link came up: put away
    /// those that still have a worktree to clear, as archiving does. That is
    /// one archived while this worker could not be told, or before workers
    /// cleared worktrees; and one whose worktree had to stay is looked at
    /// again. The others are not woken for it. After an update there can be
    /// hundreds, and a session that is awake holds its files open: they are
    /// woken one after another, each when the one before it is done.
    ///
    /// `command` is what each is told: that it is closed, or
    /// ([`Cmd::LookAgain`]) to look again if it is still put away.
    fn put_away(self: &Arc<Self>, sessions: Vec<String>, command: fn() -> Cmd) {
        /// A session that was taken up meanwhile does not end: go on.
        const WAIT: std::time::Duration = std::time::Duration::from_secs(300);
        let worker = self.clone();
        tokio::spawn(async move {
            let _turn = worker.shared.putting_away.lock().await;
            for session_id in sessions.iter().filter(|id| is_safe_id(id)) {
                let live = worker.shared.sessions.lock().unwrap().contains_key(session_id);
                if !live {
                    let dir = worker.shared.session_dir(session_id);
                    let to_clear = move || Meta::load(&dir).and_then(|meta| meta.worktree).is_some_and(|worktree| Path::new(&worktree).exists());
                    if !tokio::task::spawn_blocking(to_clear).await.unwrap_or(false) {
                        continue;
                    }
                }
                let Some(mailbox) = worker.mailbox(session_id) else { continue };
                if mailbox.send(command()).is_ok() && !live {
                    let _ = tokio::time::timeout(WAIT, mailbox.closed()).await;
                }
            }
        });
    }

    /// Tell the server about a command that could not reach a session.
    fn to_session(&self, session_id: &str, command: Cmd) {
        match self.mailbox(session_id) {
            Some(mailbox) => {
                let _ = mailbox.send(command);
            }
            None => self.shared.report_gone(session_id, GONE),
        }
    }

    /// Handle one message from the server.
    pub async fn handle(self: &Arc<Self>, message: ToWorker) {
        match message {
            ToWorker::Start { session_id, spec, prompt, source, after } => {
                let prompt = prompt.filter(|p| !p.trim().is_empty());
                match self.create(&session_id, spec, prompt.is_some(), after) {
                    Ok(mailbox) => {
                        if let Some(text) = prompt {
                            let _ = mailbox.send(Cmd::Send { text, mode: Default::default(), source, heard: None, images: Vec::new() });
                        }
                    }
                    Err(Refused::Wrong(message)) => self.shared.report(&session_id, message),
                    // Nothing of it is here: the server does not wait for
                    // it, and may begin it again.
                    Err(Refused::Unstored(message)) => self.shared.report_gone(&session_id, message),
                }
            }
            ToWorker::Replay { resume } => self.replay(resume),
            ToWorker::Send { session_id, text, mode, source, heard, images } => self.to_session(&session_id, Cmd::Send { text, mode, source, heard, images }),
            ToWorker::Shell { session_id, id, command } => self.to_session(&session_id, Cmd::Shell { id, command }),
            ToWorker::ShellStop { session_id, id } => {
                // A command only runs in a session that is loaded.
                let mailbox = self.shared.sessions.lock().unwrap().get(&session_id).cloned();
                if let Some(mailbox) = mailbox {
                    let _ = mailbox.send(Cmd::ShellStop { id });
                }
            }
            ToWorker::Command { session_id, name, input, source } => self.to_session(&session_id, Cmd::Command { name, input, source }),
            ToWorker::Aside { session_id, id, question } => self.to_session(&session_id, Cmd::Aside { id, question }),
            ToWorker::Refresh { session_id } => {
                // A session that is not loaded attaches afresh anyway.
                let mailbox = self.shared.sessions.lock().unwrap().get(&session_id).cloned();
                if let Some(mailbox) = mailbox {
                    let _ = mailbox.send(Cmd::Refresh);
                }
            }
            ToWorker::Abort { session_id } => self.to_session(&session_id, Cmd::Abort),
            ToWorker::Configure { session_id, model, effort, context_tier, permission_mode } => {
                self.to_session(&session_id, Cmd::Configure { model, effort, context_tier, permission_mode })
            }
            ToWorker::Permission { session_id, request_id, allow, by } => self.to_session(&session_id, Cmd::Permission { request_id, allow, by }),
            ToWorker::Answer { session_id, request_id, answer, by } => self.to_session(&session_id, Cmd::Answer { request_id, answer, by }),
            ToWorker::Close { session_id, delete } => {
                // Closing something that is already gone is a success.
                if let Some(mailbox) = self.mailbox(&session_id) {
                    let _ = mailbox.send(Cmd::Close { delete });
                }
            }
            ToWorker::Archived { sessions } => self.put_away(sessions, || Cmd::Close { delete: false }),
            // Only for a session there is: one this worker lost begins again
            // with its next message.
            ToWorker::Restore { session_id } => {
                if let Some(mailbox) = self.mailbox(&session_id) {
                    let _ = mailbox.send(Cmd::Restore);
                }
            }
            ToWorker::Ack { session_id, seq } => {
                let mailbox = self.shared.sessions.lock().unwrap().get(&session_id).cloned();
                if let Some(mailbox) = mailbox {
                    let _ = mailbox.send(Cmd::Ack(seq));
                }
            }
            ToWorker::Request { id, req } => {
                let worker = self.clone();
                tokio::spawn(async move {
                    let (ok, error) = match worker.request(req).await {
                        Ok(value) => (Some(value), None),
                        Err(message) => (None, Some(message)),
                    };
                    worker.shared.send(ToServer::Reply { id, ok, error });
                });
            }
            ToWorker::Projects { dirs } => {
                // Named by the server, and held to what a session is held
                // to: a folder that could not be a project here is not
                // searched for conversations either.
                let dirs = dirs
                    .into_iter()
                    .filter(|dir| dir.starts_with('/') && dir.len() <= 4096)
                    .take(MAX_PROJECTS)
                    .map(PathBuf::from)
                    .filter(|dir| self.shared.check_project(dir).is_ok())
                    .collect();
                let before = std::mem::replace(&mut *self.shared.projects.lock().unwrap(), dirs);
                if before != *self.shared.projects.lock().unwrap() {
                    // What the server had no project for then, it may have
                    // one for now; and whoever added one is waiting for it.
                    self.shared.announced.lock().unwrap().clear();
                    self.shared.look.notify_one();
                }
            }
            ToWorker::Forward { frame } => self.shared.forwarding.handle(frame).await,
            ToWorker::Terminal { frame } => self.shared.terminals.handle(frame),
            ToWorker::Secrets { id, values, refusal } => self.shared.secrets.answered(id, values, refusal),
            ToWorker::SecretNames { projects, open } => self.shared.secret_news(projects, open),
            ToWorker::Ping => self.shared.send(ToServer::Pong),
            // Handshake messages and the order to uninstall are for the link:
            // it knows the server is who it says, and what to remove.
            ToWorker::Challenge { .. } | ToWorker::Ready { .. } | ToWorker::Rejected { .. } | ToWorker::Uninstall => {}
        }
    }

    /// The directory a session works in, as the root for file access.
    async fn session_dir(&self, session_id: &str) -> Result<PathBuf, String> {
        let mailbox = self.mailbox(session_id).ok_or("this session is not known on the worker")?;
        let (reply, result) = oneshot::channel();
        mailbox.send(Cmd::Cwd { reply }).map_err(|_| "the session has ended")?;
        result.await.map_err(|_| "the session has ended")?
    }

    /// The folder a request about a session's files is about: the session's
    /// own, or another worktree of its repository (see [`git::worktree_dir`]).
    async fn tree_dir(&self, session_id: &str, worktree: Option<&str>) -> Result<PathBuf, String> {
        let dir = self.session_dir(session_id).await?;
        match worktree {
            Some(wanted) => git::worktree_dir(&dir, wanted).await,
            None => Ok(dir),
        }
    }

    async fn session_root(&self, session_id: &str, worktree: Option<&str>) -> Result<fs::Root, String> {
        fs::Root::open(&self.tree_dir(session_id, worktree).await?).await
    }

    /// Start signing a backend in; a fresh description follows when done.
    async fn login(self: &Arc<Self>, backend: &str) -> Result<LoginPrompt, String> {
        let worker = self.clone();
        let finished = move |outcome: Result<String, String>| {
            tokio::spawn(async move {
                match outcome {
                    Ok(account) => worker.notice("info", format!("Signed in as {account}.")),
                    Err(reason) => worker.notice("error", format!("The sign-in did not complete: {reason}")),
                }
                worker.send_info().await;
            });
        };
        match backend {
            "copilot" => self.shared.copilot.login(finished).await,
            "mock" if self.shared.enable_mock => {
                let shared = self.shared.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    shared.mock_signed_out.store(false, Ordering::SeqCst);
                    finished(Ok("mock-user".into()));
                });
                Ok(LoginPrompt { user_code: "MOCK-CODE".into(), verification_uri: "https://example.com/device".into(), expires_in: 900 })
            }
            other => Err(format!("the \"{other}\" agent cannot be signed in from here")),
        }
    }

    /// Begin updating an agent: its own CLI does it, the way it was
    /// installed. The server names the agent and nothing else — not the
    /// program, a version or where it comes from.
    fn update_agent(self: &Arc<Self>, backend: &str) -> Result<(), String> {
        let program = match backend {
            "copilot" => self.shared.copilot.program(),
            "claude" => self.shared.claude.program(),
            other => return Err(format!("the \"{other}\" agent cannot be updated from here")),
        };
        let name = session::agent_name(backend);
        let program = program.ok_or_else(|| format!("{name} is not installed on this worker"))?.to_owned();
        // npm replaces the program's files in place, under the processes
        // that run from them. Other installs put the new version next to
        // the old one, which running processes keep.
        if in_node_modules(Path::new(&program)) && self.agent_at_work(backend) {
            return Err(format!("{name} was installed with npm here, which replaces it while it runs: update it when none of its sessions is working"));
        }
        if !self.shared.updating.lock().unwrap().insert(backend.to_owned()) {
            return Err(format!("{name} is already being updated"));
        }
        let (worker, backend, name) = (self.clone(), backend.to_owned(), name.to_owned());
        tokio::spawn(async move {
            let before = cli::version(&program).await;
            worker.send_info().await;
            let outcome = cli::run(&program, &["update"], UPDATE_LIMIT).await;
            let after = cli::version(&program).await;
            worker.shared.updating.lock().unwrap().remove(&backend);
            let outdated = match (&backend[..], &after) {
                ("copilot", Some(version)) => worker.shared.copilot.renew(version).await,
                _ => false,
            };
            if outdated || before != after {
                worker.refresh_sessions(&backend);
            }
            let (level, message) = update_report(&name, before.as_deref(), after.as_deref(), outcome);
            worker.notice(level, message);
            worker.send_info().await;
        });
        Ok(())
    }

    /// Whether a session of this agent is in the middle of a turn. One that
    /// is only starting is not known by its agent yet, and counts.
    fn agent_at_work(&self, backend: &str) -> bool {
        let active = self.shared.active.lock().unwrap().clone();
        let natives = self.shared.natives.lock().unwrap();
        active.iter().any(|id| natives.values().find(|known| &known.session_id == id).is_none_or(|known| known.backend == backend))
    }

    /// Have an agent's sessions attach anew, each once its turn is over.
    fn refresh_sessions(&self, backend: &str) {
        let ids: Vec<String> = self.shared.natives.lock().unwrap().values().filter(|k| k.backend == backend).map(|k| k.session_id.clone()).collect();
        let sessions = self.shared.sessions.lock().unwrap();
        // A session that is not loaded attaches afresh anyway.
        for mailbox in ids.iter().filter_map(|id| sessions.get(id)) {
            let _ = mailbox.send(Cmd::Refresh);
        }
    }

    async fn send_info(&self) {
        let info = self.info().await;
        self.shared.send(ToServer::Info { info });
    }

    async fn request(self: &Arc<Self>, request: Request) -> Result<Value, String> {
        fn value<T: serde::Serialize>(result: T) -> Result<Value, String> {
            serde_json::to_value(result).map_err(|e| e.to_string())
        }
        match request {
            Request::Commands { session_id } => {
                let mailbox = self.mailbox(&session_id).ok_or("this session is not known on the worker")?;
                let (reply, result) = oneshot::channel();
                mailbox.send(Cmd::Commands { reply }).map_err(|_| "the session has ended")?;
                value(result.await.map_err(|_| "the session has ended")??)
            }
            Request::Fork { session_id, spec, from, at, seq } => {
                self.fork(&session_id, *spec, &from, &at, seq).await?;
                Ok(Value::Null)
            }
            Request::Login { backend } => value(self.login(&backend).await?),
            Request::LoginCancel { backend } => {
                if backend == "copilot" {
                    self.shared.copilot.cancel_login().await;
                }
                Ok(Value::Null)
            }
            Request::UpdateAgent { backend } => {
                self.update_agent(&backend)?;
                Ok(Value::Null)
            }
            Request::FsList { session_id, path, worktree } => value(self.session_root(&session_id, worktree.as_deref()).await?.list(&path).await?),
            Request::FsRead { session_id, path, offset, len, worktree } => {
                value(self.session_root(&session_id, worktree.as_deref()).await?.read(&path, offset, len).await?)
            }
            Request::FsWrite { session_id, path, upload_id, offset, data, done, expect_mtime, create, worktree } => {
                let root = self.session_root(&session_id, worktree.as_deref()).await?;
                value(root.write(&self.shared.staging_dir(), &path, &upload_id, offset, &data, done, expect_mtime, create).await?)
            }
            Request::Picture { session_id, id, size, offset, data } => {
                // Only for a session there is: nothing waits for one that is not.
                self.mailbox(&session_id).ok_or("this session is not known on the worker")?;
                let bytes = shepherd_protocol::enc::unb64(&data).ok_or("malformed picture data")?;
                self.shared.staged.lock().unwrap().add(&session_id, &id, size, offset, &bytes)?;
                Ok(Value::Null)
            }
            Request::FsDelete { session_id, path, recursive, worktree } => {
                self.session_root(&session_id, worktree.as_deref()).await?.delete(&path, recursive).await?;
                Ok(Value::Null)
            }
            Request::FsMkdir { session_id, path, worktree } => {
                self.session_root(&session_id, worktree.as_deref()).await?.mkdir(&path).await?;
                Ok(Value::Null)
            }
            Request::FsMove { session_id, path, to, worktree } => {
                self.session_root(&session_id, worktree.as_deref()).await?.rename(&path, &to).await?;
                Ok(Value::Null)
            }
            Request::FsCopy { session_id, path, to, worktree } => {
                self.session_root(&session_id, worktree.as_deref()).await?.copy(&path, &to).await?;
                Ok(Value::Null)
            }
            Request::TerminalOpen { session_id, terminal, size } => {
                let dir = self.session_dir(&session_id).await?;
                let mut env = self.shared.terminal_env().await;
                // Whose secrets: those of the project the session is in,
                // also when it works in a worktree of its own.
                let project = Meta::load(&self.shared.session_dir(&session_id)).map(|meta| meta.spec.cwd).unwrap_or_default();
                if let secrets::Grant::Values(secrets) = self.shared.grant(shepherd_protocol::SessionKind::Coding, &project).await {
                    env.extend(secrets);
                }
                self.shared.terminals.open(terminal, &dir, env, size)?;
                Ok(Value::Null)
            }
            Request::Worktrees { session_id } => value(git::worktrees(&self.session_dir(&session_id).await?).await),
            Request::Diff { session_id, mode, commit, worktree: Some(wanted) } => {
                let dir = self.tree_dir(&session_id, Some(&wanted)).await?;
                // The session did not start there: what its branch changed is the nearest thing.
                let mode = if mode == DiffMode::Session { DiffMode::Branch } else { mode };
                value(diff::list(&dir, mode, &history::Start::default(), commit.as_deref()).await)
            }
            Request::Diff { session_id, mode, commit, worktree: None } => {
                let mailbox = self.mailbox(&session_id).ok_or("this session is not known on the worker")?;
                let (reply, result) = oneshot::channel();
                mailbox.send(Cmd::Diff { mode, commit, reply }).map_err(|_| "the session has ended")?;
                let diff = result.await.map_err(|_| "the session has ended")??;
                serde_json::to_value(diff).map_err(|e| e.to_string())
            }
            Request::DiffPatches { session_id, base, commit, files, worktree } => {
                value(diff::patches(&self.tree_dir(&session_id, worktree.as_deref()).await?, &base, commit.as_deref(), files).await?)
            }
            Request::DiffBlob { session_id, base, commit, path, old, offset, len, worktree } => {
                let commit = if old { Some(base) } else { commit };
                value(diff::blob(&self.tree_dir(&session_id, worktree.as_deref()).await?, commit.as_deref(), &path, offset, len).await?)
            }
            Request::ListDir { path } => {
                // A worker limited to folders opens its picker in the first.
                let start = match self.shared.allowed_roots.first() {
                    Some(root) if path.trim().is_empty() => root.to_string_lossy().into_owned(),
                    _ => path,
                };
                let mut listing = git::list_dir(&start, &self.shared.home).await?;
                // And shows nothing outside them.
                self.shared.check_visible(Path::new(&listing.path))?;
                if listing.parent.as_deref().is_some_and(|parent| self.shared.check_visible(Path::new(parent)).is_err()) {
                    listing.parent = None;
                }
                serde_json::to_value(listing).map_err(|e| e.to_string())
            }
            Request::CheckFolder { path } => {
                let given = git::expand_home(path.trim(), &self.shared.home);
                let dir = tokio::fs::canonicalize(&given).await.map_err(|e| format!("{}: {e}", given.display()))?;
                if !tokio::fs::metadata(&dir).await.is_ok_and(|meta| meta.is_dir()) {
                    return Err(format!("{} is not a folder", dir.display()));
                }
                self.shared.check_project(&dir)?;
                let is_git = tokio::fs::try_exists(dir.join(".git")).await.unwrap_or(false);
                value(Folder { path: dir.to_string_lossy().into_owned(), is_git })
            }
            Request::Refresh => {
                let info = self.info().await;
                self.shared.send(ToServer::Info { info: info.clone() });
                serde_json::to_value(info).map_err(|e| e.to_string())
            }
        }
    }
}

/// Look at the agents' conversations every [`external::TICK`], and when the
/// projects change, for as long as the worker exists: sync the sessions whose transcript changed, and
/// report the conversations it has no session for.
async fn watch(worker: std::sync::Weak<Worker>) {
    let mut state = Watch::default();
    loop {
        // Only the signal is held while waiting, not the worker.
        let Some(look) = worker.upgrade().map(|w| w.shared.look.clone()) else { return };
        let _ = tokio::time::timeout(external::TICK, look.notified()).await;
        let Some(worker) = worker.upgrade() else { return };
        let shared = worker.shared.clone();
        let Ok((back, (changed, found))) = tokio::task::spawn_blocking(move || {
            let result = state.look(&shared);
            (state, result)
        })
        .await
        else {
            return;
        };
        state = back;
        for session_id in changed {
            if let Some(mailbox) = worker.mailbox(&session_id) {
                let _ = mailbox.send(Cmd::Sync);
            }
        }
        for batch in found.chunks(external::FOUND_BATCH) {
            worker.shared.send(ToServer::Found { conversations: batch.to_vec() });
        }
    }
}

/// Look again, every [`TIDY`], at the worktrees that had to stay because
/// something else than their sessions used them.
async fn tidy(worker: std::sync::Weak<Worker>) {
    loop {
        let Some(worktrees) = worker.upgrade().map(|w| w.shared.worktrees.clone()) else { return };
        worktrees.clear_left().await;
        tokio::time::sleep(TIDY).await;
        let Some(worker) = worker.upgrade() else { return };
        worker.put_away(worktrees.take_later(), || Cmd::LookAgain);
    }
}

/// Whether a program belongs to an npm install.
fn in_node_modules(program: &Path) -> bool {
    std::fs::canonicalize(program).is_ok_and(|path| path.components().any(|part| part.as_os_str() == "node_modules"))
}

/// How an update ended, for the owner: the level and the text of a notice.
/// What counts is the version that is there afterwards; what the CLI said
/// explains why it did not change (already the latest, or installed by a
/// package manager that has to update it).
fn update_report(name: &str, before: Option<&str>, after: Option<&str>, outcome: Result<cli::Output, String>) -> (&'static str, String) {
    let was = before.map(|v| format!(" from {v}")).unwrap_or_default();
    match (after, outcome) {
        (Some(after), _) if before != Some(after) => ("info", format!("{name} is updated{was} to {after}. Open sessions use it from their next turn.")),
        (_, Err(e)) => ("error", format!("{name} could not be updated: {e}")),
        (_, Ok(out)) if !out.ok => ("error", format!("{name} could not be updated: {}", non_empty(out.last_words()))),
        (None, Ok(_)) => ("error", format!("{name} was updated{was}, but does not say its version any more")),
        (Some(after), Ok(out)) => ("info", format!("{name} stays at {after}. It said: {}", non_empty(out.last_words()))),
    }
}

fn non_empty(text: String) -> String {
    if text.is_empty() { "nothing".into() } else { text }
}

/// Session ids become directory names; accept only what we generate.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown-host".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shepherd_protocol::{Delivery, Event, SessionState};

    fn test_worker(dir: &Path) -> (Arc<Worker>, mpsc::UnboundedReceiver<ToServer>) {
        Worker::new(WorkerOptions {
            state_dir: dir.to_owned(),
            tool_host: None,
            enable_mock: true,
            copilot_path: Some("/nonexistent/copilot".into()),
            allowed_roots: vec![],
        })
    }

    fn spec(cwd: &Path) -> SessionSpec {
        SessionSpec { backend: "mock".into(), cwd: cwd.to_string_lossy().into_owned(), ..Default::default() }
    }

    /// A message typed to a session.
    fn say(session_id: &str, text: &str) -> ToWorker {
        ToWorker::Send { session_id: session_id.into(), text: text.into(), mode: Delivery::Enqueue, source: "user".into(), heard: None, images: Vec::new() }
    }

    /// Collect stored events until the session reaches `until`.
    async fn drain(rx: &mut mpsc::UnboundedReceiver<ToServer>, until: SessionState) -> Vec<Event> {
        let mut all = Vec::new();
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.expect("timed out").expect("closed");
            if let ToServer::Events { events, .. } = message {
                for event in events {
                    let done = event.kind == kind::STATE && event.data["state"] == until.as_str();
                    all.push(event);
                    if done {
                        return all;
                    }
                }
            }
        }
    }

    #[test]
    fn a_project_is_a_folder_never_a_whole_machine() {
        let home = Path::new("/home/ann");
        for broad in ["/", "/home", "/home/ann"] {
            assert!(check_project_folder(Path::new(broad), &[], home).unwrap_err().contains("not a project folder"), "{broad}");
        }
        for project in ["/home/ann/code/shop", "/srv/app", "/home/bob", "/home/ann2"] {
            assert!(check_project_folder(Path::new(project), &[], home).is_ok(), "{project}");
        }
        // The machine's owner may limit the worker to folders.
        let roots = [PathBuf::from("/home/ann/code"), PathBuf::from("/srv/app")];
        assert!(check_project_folder(Path::new("/home/ann/code/shop"), &roots, home).is_ok());
        assert!(check_project_folder(Path::new("/srv/app"), &roots, home).is_ok());
        assert!(check_project_folder(Path::new("/home/ann/codex"), &roots, home).unwrap_err().contains("limited to"));
        assert!(check_project_folder(Path::new("/srv"), &roots, home).is_err());
    }

    #[tokio::test]
    async fn only_folders_that_can_be_projects_are_searched_for_conversations() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        let (worker, _rx) = test_worker(&dir);
        let home = worker.shared.home.clone();
        let named = vec!["/srv/shop".to_owned(), "/".to_owned(), home, "relative/path".to_owned(), "/srv/blog".to_owned()];
        worker.handle(ToWorker::Projects { dirs: named }).await;
        assert_eq!(*worker.shared.projects.lock().unwrap(), [PathBuf::from("/srv/shop"), PathBuf::from("/srv/blog")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_folder_is_checked_before_it_becomes_a_project() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(dir.join("shop/.git")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let (worker, _rx) = test_worker(&dir);
        let check = |path: PathBuf| worker.request(Request::CheckFolder { path: path.to_string_lossy().into_owned() });
        let folder: Folder = serde_json::from_value(check(dir.join("shop/../shop")).await.unwrap()).unwrap();
        assert_eq!((folder.path, folder.is_git), (std::fs::canonicalize(dir.join("shop")).unwrap().to_string_lossy().into_owned(), true));
        assert!(check(dir.join("notes.txt")).await.unwrap_err().contains("not a folder"));
        assert!(check(dir.join("missing")).await.is_err());
        assert!(check(PathBuf::from("/")).await.unwrap_err().contains("not a project folder"));
        assert!(check(PathBuf::from("~")).await.unwrap_err().contains("not a project folder"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_update_is_judged_by_the_version_it_left() {
        let said = |ok: bool, text: &str| Ok(cli::Output { ok, stdout: text.into(), stderr: String::new() });
        assert_eq!(
            update_report("Claude Code", Some("1.0.0"), Some("1.1.0"), said(true, "ok")),
            ("info", "Claude Code is updated from 1.0.0 to 1.1.0. Open sessions use it from their next turn.".into())
        );
        // A package manager's install: nothing happened, and the CLI says what to do.
        let (level, text) = update_report("Claude Code", Some("1.0.0"), Some("1.0.0"), said(true, "To update, run:\nbrew upgrade claude-code"));
        assert_eq!((level, text.as_str()), ("info", "Claude Code stays at 1.0.0. It said: To update, run: brew upgrade claude-code"));
        assert_eq!(update_report("X", Some("1.0.0"), Some("1.0.0"), said(false, "no permission")), ("error", "X could not be updated: no permission".into()));
        assert_eq!(update_report("X", Some("1.0.0"), None, Err("gone".into())).0, "error");
        assert_eq!(update_report("X", Some("1.0.0"), None, said(true, "done")).0, "error");
    }

    #[tokio::test]
    async fn only_an_installed_agent_is_updated() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        let (worker, _rx) = test_worker(&dir);
        assert!(worker.update_agent("copilot").unwrap_err().contains("not installed"));
        for other in ["mock", "", "../copilot", "/bin/sh"] {
            assert!(worker.update_agent(other).unwrap_err().contains("cannot be updated"), "{other}");
        }
        assert!(!worker.busy(), "a refused update leaves nothing behind");
        // A program of an npm install is known by where it really is.
        let package = dir.join("lib/node_modules/@github/copilot");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("copilot"), "").unwrap();
        std::os::unix::fs::symlink(package.join("copilot"), dir.join("copilot")).unwrap();
        assert!(in_node_modules(&dir.join("copilot")) && !in_node_modules(&dir.join("lib")));
        // A session that is starting, whose agent is not known yet, counts as at work.
        assert!(!worker.agent_at_work("claude"));
        worker.shared.mark_active("ses_new", true);
        assert!(worker.agent_at_work("claude") && worker.busy());
        worker.shared.remember_native("n1", "ses_new", "copilot", "/srv", 0);
        assert!(!worker.agent_at_work("claude") && worker.agent_at_work("copilot"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn id_validation() {
        assert!(is_safe_id("ses_01abc"));
        assert!(!is_safe_id("../etc"));
        assert!(!is_safe_id(""));
    }

    /// What the worker says of a session it holds nothing of.
    async fn gone(rx: &mut mpsc::UnboundedReceiver<ToServer>) -> (String, String) {
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.expect("the worker says so").expect("open");
            if let ToServer::Live { session_id, kind, data } = message
                && kind == kind::ERROR
                && data["gone"] == true
            {
                return (session_id, data["message"].as_str().unwrap_or_default().to_owned());
            }
        }
    }

    #[tokio::test]
    async fn a_session_whose_state_is_gone_is_said_to_be_and_begins_again() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        worker.handle(ToWorker::Start { session_id: "ses_l".into(), spec: spec(&dir), prompt: Some("hello".into()), source: "user".into(), after: 0 }).await;
        let before = drain(&mut rx, SessionState::Idle).await;
        let last = before.last().unwrap().seq;

        // The worker starts again and finds nothing of the session.
        drop(worker);
        std::fs::remove_dir_all(dir.join("sessions/ses_l")).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        // Told at once of every session the server has and it has not; one
        // that has had no event yet may still be on its way.
        worker.connected(HashMap::from([("ses_l".to_owned(), last), ("ses_new".to_owned(), 0)]));
        assert_eq!(gone(&mut rx).await.0, "ses_l");
        // And whenever something is asked of it.
        worker.handle(ToWorker::Abort { session_id: "ses_l".into() }).await;
        assert_eq!(gone(&mut rx).await.0, "ses_l");
        worker.handle(say("ses_new", "anyone?")).await;
        assert_eq!(gone(&mut rx).await.0, "ses_new");

        // The server begins it again with the next message: its trace goes on where it was.
        worker
            .handle(ToWorker::Start { session_id: "ses_l".into(), spec: spec(&dir), prompt: Some("and again".into()), source: "user".into(), after: last })
            .await;
        let events = drain(&mut rx, SessionState::Idle).await;
        assert_eq!(events.first().map(|e| e.seq), Some(last + 1));
        assert!(events[0].kind == kind::INFO && events[0].data["sub"] == "again", "{:?}", events[0]);
        assert!(events.iter().any(|e| e.kind == kind::USER && e.data["text"] == "and again"));
        assert!(events.iter().any(|e| e.kind == kind::ASSISTANT));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_session_that_cannot_be_stored_does_not_begin() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        // A disk that takes nothing: the folder of the session is there and cannot be written.
        let held = dir.join("sessions/ses_full");
        std::fs::create_dir_all(&held).unwrap();
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(held.join("probe"), "x").is_ok() {
            // Whoever runs this may write anywhere (root): nothing to see.
            std::fs::remove_dir_all(&dir).unwrap();
            return;
        }
        worker.handle(ToWorker::Start { session_id: "ses_full".into(), spec: spec(&dir), prompt: Some("hello".into()), source: "user".into(), after: 0 }).await;
        let (session, message) = gone(&mut rx).await;
        assert_eq!(session, "ses_full");
        assert!(message.contains("cannot store the session") && message.contains("disk full"), "{message}");
        assert!(worker.shared.sessions.lock().unwrap().is_empty(), "nothing runs from memory alone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_turn_produces_an_ordered_trace_and_survives_reconnect() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());

        worker
            .handle(ToWorker::Start { session_id: "ses_a".into(), spec: spec(&dir), prompt: Some("hello there".into()), source: "user".into(), after: 0 })
            .await;
        let events = drain(&mut rx, SessionState::Idle).await;
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=events.len() as u64).collect::<Vec<_>>(), "gapless, ordered");
        let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds[0], kind::USER);
        for expected in [kind::REASONING, kind::TOOL_START, kind::TOOL_END, kind::ASSISTANT, kind::USAGE] {
            assert!(kinds.contains(&expected), "missing {expected} in {kinds:?}");
        }
        assert_eq!(events[0].data["source"], "user");

        // The server only stored the first three events, then the link dropped.
        worker.handle(ToWorker::Ack { session_id: "ses_a".into(), seq: 3 }).await;
        worker.disconnected();
        worker.handle(say("ses_a", "again")).await;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(rx.try_recv().is_err(), "nothing is sent while disconnected");

        // Reconnect: everything after seq 3 arrives, including the offline turn.
        worker.connected(HashMap::from([("ses_a".to_string(), 3)]));
        let mut replayed = Vec::new();
        while let Ok(Some(message)) = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await {
            if let ToServer::Events { events, .. } = message {
                replayed.extend(events);
            }
        }
        assert_eq!(replayed.first().map(|e| e.seq), Some(4));
        let seqs: Vec<u64> = replayed.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (4..4 + replayed.len() as u64).collect::<Vec<_>>());
        assert!(replayed.iter().any(|e| e.kind == kind::USER && e.data["text"] == "again"));
        assert!(replayed.len() as u64 + 3 > events.len() as u64, "offline turn was replayed");

        // Unknown sessions and bad backends are reported, not ignored.
        worker.handle(ToWorker::Abort { session_id: "ses_missing".into() }).await;
        assert!(matches!(rx.recv().await, Some(ToServer::Live { kind, .. }) if kind == "error"));
        let mut bad = spec(&dir);
        bad.backend = "nope".into();
        worker.handle(ToWorker::Start { session_id: "ses_b".into(), spec: bad, prompt: Some("x".into()), source: "user".into(), after: 0 }).await;
        let events = drain(&mut rx, SessionState::Error).await;
        assert!(events.iter().any(|e| e.kind == kind::ERROR));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_side_question_is_answered_without_becoming_a_turn() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        worker.handle(ToWorker::Start { session_id: "ses_s".into(), spec: spec(&dir), prompt: Some("hello".into()), source: "user".into(), after: 0 }).await;
        drain(&mut rx, SessionState::Idle).await;

        worker.handle(ToWorker::Aside { session_id: "ses_s".into(), id: "as_1".into(), question: "why that way?".into() }).await;
        let mut stored = Vec::new();
        let mut streamed = String::new();
        while !stored.iter().any(|e: &Event| e.kind == kind::ASIDE_DONE) {
            match tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.expect("timed out").expect("closed") {
                ToServer::Events { events, .. } => stored.extend(events),
                ToServer::Live { kind: live, data, .. } if live == kind::ASIDE_DELTA => streamed.push_str(data["text"].as_str().unwrap()),
                _ => {}
            }
        }
        let kinds: Vec<&str> = stored.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, [kind::ASIDE, kind::ASIDE_DONE], "no user message, no state change, no turn");
        assert_eq!(stored[0].data, json!({"id": "as_1", "question": "why that way?"}));
        assert_eq!(stored[1].data["text"], "Side answer to “why that way?”, after 1 turn(s) of the conversation.");
        assert_eq!(streamed, stored[1].data["text"].as_str().unwrap(), "the answer is streamed while it is written");
        // The agent is attached anew when its instructions change, and keeps working.
        worker.handle(ToWorker::Refresh { session_id: "ses_s".into() }).await;
        worker.handle(say("ses_s", "and now?")).await;
        let events = drain(&mut rx, SessionState::Idle).await;
        assert!(!events.iter().any(|e| e.kind == kind::ASIDE), "{events:?}");
        assert!(events.iter().any(|e| e.kind == kind::ASSISTANT && e.data["text"] == "Done. You said: and now?"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A session that is ready and has had no turn; the events so far are read.
    async fn idle_session(worker: &Arc<Worker>, rx: &mut mpsc::UnboundedReceiver<ToServer>, id: &str, dir: &Path) {
        worker.handle(ToWorker::Start { session_id: id.into(), spec: spec(dir), prompt: None, source: String::new(), after: 0 }).await;
        drain(rx, SessionState::Idle).await;
    }

    #[tokio::test]
    async fn a_command_of_the_user_is_a_step_of_the_trace_and_the_agent_hears_of_it() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("notes.txt"), "x").unwrap();
        idle_session(&worker, &mut rx, "ses_sh", &project).await;

        let command = "echo counted: $(ls | wc -l); exit 3";
        worker.handle(ToWorker::Shell { session_id: "ses_sh".into(), id: "sh_1".into(), command: command.into() }).await;
        let (mut stored, mut streamed) = (Vec::new(), String::new());
        while !stored.iter().any(|e: &Event| e.kind == kind::TOOL_END) {
            match tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv()).await.expect("timed out").expect("closed") {
                ToServer::Events { events, .. } => stored.extend(events),
                ToServer::Live { kind: live, data, .. } if live == kind::TOOL_DELTA => streamed.push_str(data["text"].as_str().unwrap()),
                _ => {}
            }
        }
        let kinds: Vec<&str> = stored.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, [kind::TOOL_START, kind::TOOL_END], "no message, no state change, no turn");
        assert_eq!(stored[0].data, json!({"id": "sh_1", "name": "shell", "by": "user", "args": {"command": command}}));
        assert_eq!(stored[1].data, json!({"id": "sh_1", "ok": false, "output": "counted: 1\n", "exit_code": 3}));
        assert!(streamed.contains("counted: 1"), "{streamed}");
        assert!(!worker.busy(), "a command that ended holds nothing up");

        // The agent is told with the next message, once; the trace keeps what was typed.
        worker.handle(say("ses_sh", "parrot this")).await;
        let events = drain(&mut rx, SessionState::Idle).await;
        let said = |events: &[Event], wanted: &str| events.iter().find(|e| e.kind == wanted).map(|e| e.data["text"].as_str().unwrap().to_owned()).unwrap();
        assert_eq!(said(&events, kind::USER), "parrot this");
        let heard = said(&events, kind::ASSISTANT);
        assert!(heard.contains(&format!("$ {command}\ncounted: 1\n[exit code 3]")) && heard.ends_with("[The user's message:]\nparrot this"), "{heard}");
        worker.handle(say("ses_sh", "parrot that")).await;
        assert_eq!(said(&drain(&mut rx, SessionState::Idle).await, kind::ASSISTANT), "parrot that");

        // What cannot be run is said to whoever is watching, and leaves no step.
        worker.handle(ToWorker::Shell { session_id: "ses_sh".into(), id: "sh_2".into(), command: "  ".into() }).await;
        assert!(
            matches!(rx.recv().await, Some(ToServer::Live { kind, data, .. }) if kind == "error" && data["message"].as_str().unwrap().contains("no command"))
        );

        // A command that is stopped ends, with what it started; so does one whose session closes.
        for (id, stop) in [
            ("sh_3", ToWorker::ShellStop { session_id: "ses_sh".into(), id: "sh_3".into() }),
            ("sh_4", ToWorker::Close { session_id: "ses_sh".into(), delete: false }),
        ] {
            worker.handle(ToWorker::Shell { session_id: "ses_sh".into(), id: id.into(), command: "echo started; sleep 60".into() }).await;
            let mut ended = None;
            while ended.is_none() {
                match tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv()).await.expect("timed out").expect("closed") {
                    ToServer::Live { kind: live, data, .. } if live == kind::TOOL_DELTA && data["recap"].is_null() => {
                        assert!(worker.busy(), "a worker does not restart under a running command");
                        worker.handle(stop.clone()).await;
                    }
                    ToServer::Events { events, .. } => ended = events.into_iter().find(|e| e.kind == kind::TOOL_END),
                    _ => {}
                }
            }
            let ended = ended.unwrap().data;
            assert_eq!((ended["id"].as_str(), ended["ok"].as_bool(), ended["exit_code"].is_null()), (Some(id), Some(false), true));
            assert!(ended["output"].as_str().unwrap().starts_with("started\n[stopped"), "{ended}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn pictures_come_with_a_message() {
        use shepherd_protocol::image;
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        idle_session(&worker, &mut rx, "ses_p", &dir).await;

        let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
        picture.extend((0..image::PART + 500).map(|n| (n % 251) as u8));
        let id = image::id(&picture);
        let stage = async |session: &str| {
            for (n, part) in picture.chunks(image::PART).enumerate() {
                let (offset, data) = ((n * image::PART) as u64, shepherd_protocol::enc::b64(part));
                worker.request(Request::Picture { session_id: session.into(), id: id.clone(), size: picture.len() as u64, offset, data }).await?;
            }
            Ok::<(), String>(())
        };
        assert!(stage("ses_unknown").await.is_err());
        stage("ses_p").await.unwrap();
        let with = |text: &str| ToWorker::Send {
            session_id: "ses_p".into(),
            text: text.into(),
            mode: Delivery::Enqueue,
            source: "user".into(),
            heard: None,
            images: vec![id.clone()],
        };
        worker.handle(with("what is this")).await;
        let events = drain(&mut rx, SessionState::Idle).await;
        // The bytes go first, in parts; the message names the picture.
        let kinds: Vec<&str> = events.iter().take(3).map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, [kind::IMAGE, kind::IMAGE, kind::USER]);
        let sent: Vec<u8> = events[..2].iter().flat_map(|e| shepherd_protocol::enc::unb64(e.data["data"].as_str().unwrap()).unwrap()).collect();
        assert_eq!(sent, picture);
        // (It begins a turn, so it has a name: see `a_fork_remembers_…`.)
        let mut said = events[2].data.clone();
        assert!(said.as_object_mut().unwrap().remove("id").is_some_and(|name| name.is_string()));
        assert_eq!(
            said,
            json!({"text": "what is this", "source": "user", "mode": "enqueue", "images": [{"id": id, "mime": "image/png", "size": picture.len()}]})
        );
        // And the agent got it.
        let reply = events.iter().find(|e| e.kind == kind::ASSISTANT).unwrap().data["text"].as_str().unwrap().to_owned();
        assert_eq!(reply, format!("Done. You said: what is this [with 1 image: image/png, {} bytes]", picture.len()));

        // A picture goes with one message. One that names a picture that is not there is not sent.
        worker.handle(with("and again")).await;
        assert!(
            matches!(rx.recv().await, Some(ToServer::Live { kind, data, .. }) if kind == "error" && data["message"].as_str().unwrap().contains("was not sent"))
        );
        // The same picture sent again is named again, and its bytes are not sent twice.
        stage("ses_p").await.unwrap();
        worker.handle(with("")).await;
        let events = drain(&mut rx, SessionState::Idle).await;
        assert_eq!(events[0].kind, kind::USER, "{:?}", events[0]);
        assert_eq!((events[0].data["text"].as_str(), events[0].data["images"][0]["id"].as_str()), (Some(""), Some(id.as_str())));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A question is answered by an answer that names it, and by nothing
    /// else: a message that arrives while it is open — from Shepherd, which
    /// may not have seen the question — is a message, and waits its turn.
    #[tokio::test]
    async fn only_an_answer_answers_a_question() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        worker
            .handle(ToWorker::Start { session_id: "ses_q".into(), spec: spec(&dir), prompt: Some("ask me a question".into()), source: "user".into(), after: 0 })
            .await;
        let events = drain(&mut rx, SessionState::Waiting).await;
        let question = events.iter().find(|e| e.kind == kind::QUESTION).expect("a question").data["id"].as_str().unwrap().to_owned();

        let message = ToWorker::Send {
            session_id: "ses_q".into(),
            text: "also add tests".into(),
            mode: Delivery::Enqueue,
            source: "orchestrator".into(),
            heard: None,
            images: Vec::new(),
        };
        worker.handle(message).await;
        // An answer to a question that is not open is refused, and leaves no trace.
        worker
            .handle(ToWorker::Answer { session_id: "ses_q".into(), request_id: "q-none".into(), answer: "Quick fix".into(), by: "orchestrator".into() })
            .await;
        let mut refused = false;
        let mut seen = Vec::new();
        while let Ok(Some(message)) = tokio::time::timeout(std::time::Duration::from_millis(400), rx.recv()).await {
            match message {
                ToServer::Events { events, .. } => seen.extend(events),
                ToServer::Live { kind: live, data, .. } if live == kind::ERROR => refused |= data["message"].as_str().unwrap().contains("no longer pending"),
                _ => {}
            }
        }
        assert!(refused, "the wrong answer was not refused");
        assert!(
            seen.iter().any(|e| e.kind == kind::USER && e.data["text"] == "also add tests" && e.data["source"] == "orchestrator"),
            "the message is in the trace"
        );
        assert!(!seen.iter().any(|e| matches!(e.kind.as_str(), kind::QUESTION_DONE | kind::ERROR | kind::STATE)), "the question is still open: {seen:?}");

        worker.handle(ToWorker::Answer { session_id: "ses_q".into(), request_id: question.clone(), answer: "Proper refactor".into(), by: "user".into() }).await;
        let mut events = drain(&mut rx, SessionState::Idle).await;
        assert!(events.iter().any(|e| e.kind == kind::QUESTION_DONE && e.data == json!({"id": question, "answer": "Proper refactor", "by": "user"})));
        assert!(events.iter().any(|e| e.kind == kind::ASSISTANT && e.data["text"].as_str().unwrap().contains("Going with: Proper refactor")));
        // The message that waited is the next turn.
        let said = |events: &[Event]| events.iter().any(|e| e.kind == kind::ASSISTANT && e.data["text"].as_str().unwrap().contains("You said: also add tests"));
        if !said(&events) {
            events = drain(&mut rx, SessionState::Idle).await;
        }
        assert!(said(&events), "the message was lost: {events:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn the_mark_of_a_spoken_message_never_comes_back() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        // The scripted agent repeats what it was sent: the mark in front and all.
        worker
            .handle(ToWorker::Start {
                session_id: "ses_v".into(),
                spec: spec(&dir),
                prompt: Some("parrot the [voice] mark".into()),
                source: "voice".into(),
                after: 0,
            })
            .await;
        let (mut stored, mut streamed) = (Vec::new(), String::new());
        while !stored.iter().any(|e: &Event| e.kind == kind::STATE && e.data["state"] == "idle") {
            match tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.expect("timed out").expect("closed") {
                ToServer::Events { events, .. } => stored.extend(events),
                ToServer::Live { kind: live, data, .. } if live == kind::ASSISTANT_DELTA => streamed.push_str(data["text"].as_str().unwrap()),
                _ => {}
            }
        }
        let said = |wanted: &str| stored.iter().find(|e| e.kind == wanted).map(|e| e.data["text"].as_str().unwrap().to_owned()).unwrap();
        assert_eq!(said(kind::USER), "parrot the [voice] mark", "the trace keeps what was said");
        // In front it is the mark and goes; further on it is what was talked about.
        assert_eq!(said(kind::ASSISTANT), "parrot the [voice] mark");
        assert_eq!(streamed, "parrot the [voice] mark", "nor is it shown while the reply is written");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_fork_remembers_what_was_said_above_it_and_counts_what_it_spends() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, mut rx) = test_worker(&dir);
        worker.connected(HashMap::new());
        let start = ToWorker::Start {
            session_id: "ses_f".into(),
            spec: spec(&dir),
            prompt: Some("remember alpha and invoice it".into()),
            source: "user".into(),
            after: 0,
        };
        worker.handle(start).await;
        let first = drain(&mut rx, SessionState::Idle).await;
        worker.handle(say("ses_f", "remember beta, with an invoice")).await;
        let second = drain(&mut rx, SessionState::Idle).await;
        // A message that begins a turn has a name of its own.
        let named = |events: &[Event]| events.iter().find(|e| e.kind == kind::USER).and_then(|e| e.data["id"].as_str()).map(str::to_owned);
        let (one, two) = (named(&first).expect("a name"), named(&second).expect("a name"));
        assert_ne!(one, two);
        let said = |events: &[Event], kind: &str| events.iter().rev().find(|e| e.kind == kind).map(|e| e.data.clone()).unwrap_or_default();
        assert_eq!(said(&second, kind::COST)["usd"], 0.5);

        // Forked above the second message: the server holds 40 events of it.
        let fork = |id: &str, at: &str, seq: u64| Request::Fork { session_id: id.into(), spec: Box::new(spec(&dir)), from: "ses_f".into(), at: at.into(), seq };
        worker.request(fork("ses_g", &two, 40)).await.expect("forked");
        let begun = drain(&mut rx, SessionState::Idle).await;
        assert_eq!(
            (begun[0].seq, begun[0].kind.as_str(), begun[0].data["sub"].as_str(), begun[0].data["session"].as_str()),
            (41, kind::INFO, Some("fork"), Some("ses_f"))
        );
        worker.handle(say("ses_g", "recall, then invoice")).await;
        let turn = drain(&mut rx, SessionState::Idle).await;
        assert_eq!(said(&turn, kind::ASSISTANT)["text"], "Before this you said: “remember alpha and invoice it”.");
        // Its agent goes on counting where the copy stood (one invoice):
        // what the fork spent is what was added.
        assert_eq!((said(&turn, kind::COST)["usd"].clone(), said(&turn, kind::COST)["premium_requests"].clone()), (json!(0.25), json!(1.0)));

        // Above the first message there is nothing to remember.
        worker.request(fork("ses_h", &one, 0)).await.expect("forked");
        assert_eq!(drain(&mut rx, SessionState::Idle).await[0].seq, 1);
        worker.handle(say("ses_h", "recall")).await;
        assert_eq!(said(&drain(&mut rx, SessionState::Idle).await, kind::ASSISTANT)["text"], "Nothing was said before this.");
        // The session it came from is as it was.
        worker.handle(say("ses_f", "recall")).await;
        let source = said(&drain(&mut rx, SessionState::Idle).await, kind::ASSISTANT)["text"].as_str().unwrap().to_owned();
        assert!(source.contains("alpha") && source.contains("beta") && !source.contains("recall"), "{source}");

        // A message the agent does not know, a session that is not there, an id in use: refused, and nothing is made.
        assert!(worker.request(fork("ses_i", "no-such-message", 0)).await.unwrap_err().contains("cannot be forked"));
        assert!(worker.request(fork("ses_g", &two, 0)).await.unwrap_err().contains("already exists"));
        let unknown = Request::Fork { session_id: "ses_j".into(), spec: Box::new(spec(&dir)), from: "ses_none".into(), at: two, seq: 0 };
        assert!(worker.request(unknown).await.unwrap_err().contains("not known"));
        assert!(!dir.join("sessions/ses_i").exists() && !dir.join("sessions/ses_j").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Stored events until one of the kind `info` says `text`.
    async fn until_told(rx: &mut mpsc::UnboundedReceiver<ToServer>, text: &str) {
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.expect("timed out").expect("closed");
            if let ToServer::Events { events, .. } = message
                && events.iter().any(|event| event.kind == kind::INFO && event.data["text"].as_str().is_some_and(|said| said.contains(text)))
            {
                return;
            }
        }
    }

    #[tokio::test]
    async fn a_session_archived_while_the_worker_was_away_is_put_away_when_the_server_says_so() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        let (root, state) = (dir.join("repo"), dir.join("state"));
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&root).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&["add", "-A"]);
        git(&["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "init"]);
        let tree = state.join("worktrees/repo-w");
        let archived = || ToWorker::Archived { sessions: vec!["ses_w".into(), "ses_unknown".into(), "../ses_w".into()] };
        {
            let (worker, mut rx) = test_worker(&state);
            worker.connected(HashMap::new());
            let spec = SessionSpec { worktree: Some(Default::default()), ..spec(&root) };
            worker.handle(ToWorker::Start { session_id: "ses_w".into(), spec, prompt: None, source: String::new(), after: 0 }).await;
            drain(&mut rx, SessionState::Idle).await;
            assert!(tree.join("a.txt").exists());
            // Archived, as far as the server knows: the worker never heard.
            worker.handle(archived()).await;
            until_told(&mut rx, "Its worktree was removed").await;
            assert!(!tree.exists());
        }
        // Said again at every connection: a session with nothing left to clear is not woken for it.
        let (worker, mut rx) = test_worker(&state);
        worker.connected(HashMap::new());
        worker.handle(archived()).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(worker.shared.sessions.lock().unwrap().is_empty());
        assert!(worker.session_dir("ses_w").await.unwrap_err().contains("removed when the session was archived"));
        // Restored: the worktree is back, and the session is one that works again.
        worker.handle(ToWorker::Restore { session_id: "ses_w".into() }).await;
        until_told(&mut rx, "Its worktree is there again").await;
        assert!(tree.join("a.txt").exists());
        assert!(!Meta::load(&worker.shared.session_dir("ses_w")).unwrap().put_away);
        assert_eq!(worker.session_dir("ses_w").await.unwrap(), tree);
        worker.handle(ToWorker::Close { session_id: "ses_w".into(), delete: true }).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while tree.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the worktree goes with its session");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_worktree_that_had_to_stay_is_looked_at_again_unless_its_session_was_taken_up() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        let (root, state) = (dir.join("repo"), dir.join("state"));
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&root).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "build/\n").unwrap();
        git(&["add", "-A"]);
        git(&["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "init"]);
        let tree = state.join("worktrees/repo-u");
        let (worker, mut rx) = test_worker(&state);
        worker.connected(HashMap::new());
        let spec = SessionSpec { worktree: Some(Default::default()), ..spec(&root) };
        worker.handle(ToWorker::Start { session_id: "ses_u".into(), spec, prompt: None, source: String::new(), after: 0 }).await;
        drain(&mut rx, SessionState::Idle).await;
        // Something else builds in it, later than the session worked there.
        tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
        std::fs::create_dir(tree.join("build")).unwrap();
        worker.handle(ToWorker::Close { session_id: "ses_u".into(), delete: false }).await;
        until_told(&mut rx, "Its worktree stays for now").await;
        assert!(tree.join("build").exists());
        let later = worker.shared.worktrees.take_later();
        assert_eq!(later, ["ses_u"]);

        // Taken up before it is looked at again: the session goes on.
        worker.handle(ToWorker::Restore { session_id: "ses_u".into() }).await;
        worker.put_away(later.clone(), || Cmd::LookAgain);
        worker.handle(say("ses_u", "still here")).await;
        drain(&mut rx, SessionState::Idle).await;
        assert!(tree.join("build").exists() && !Meta::load(&worker.shared.session_dir("ses_u")).unwrap().put_away);

        // Archived again. That turn is newer than the build: nothing else uses it.
        worker.handle(ToWorker::Close { session_id: "ses_u".into(), delete: false }).await;
        until_told(&mut rx, "Its worktree was removed").await;
        assert!(!tree.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_worktree_goes_with_the_last_session_that_works_in_it() {
        let dir = std::env::temp_dir().join(format!("shepherd-worker-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let (worker, _rx) = test_worker(&dir);
        let shared = &worker.shared;
        let worktrees = &shared.worktrees;
        worktrees.join("/w/a", true);
        // A fork of the session works there too.
        worktrees.join("/w/a", true);
        assert!(!worktrees.leave("/w/a", true), "the other session still works in it");
        assert!(worktrees.leave("/w/a", true));
        // One nobody was counted in (a session from before) is its only session's.
        assert!(worktrees.leave("/w/b", true));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
