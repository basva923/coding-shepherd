//! The secrets of a project, in the environment of what runs in it.
//!
//! An agent that is attached to a session gets its project's secrets as
//! environment variables, like code in production does: every command it
//! runs inherits them, and neither the repository nor a dev container has to
//! know about Shepherd. The same goes for the owner's `!` commands and
//! terminals.
//!
//! - They are only ever in memory: of the server while its vault is open, of
//!   this worker for the moment it passes them on, and of the processes that
//!   run with them. Nothing is written on this machine.
//! - An agent that has them is a process of its own session. (Claude Code
//!   always is; the Copilot CLI serves all sessions from one process, which
//!   never gets any project's secrets — see `CopilotHub::open`.)
//! - A process cannot be made to forget what is in its environment, so
//!   locking the vault does not touch work that is under way. Instead an
//!   agent that has secrets is let go of soon after its work is done
//!   ([`let_go`]), with everything it started. The next message attaches it
//!   again, with the secrets when the vault is open then.

use crate::Shared;
use crate::external::{running, start_ticks};
use crate::session::Cmd;
use shepherd_protocol::secrets::{Named, OfProject, Refusal, Values, reserved_name, valid_name};
use shepherd_protocol::{SessionKind, ToServer};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::oneshot;

/// Set for an agent that has secrets, and so for everything it starts: the
/// session and a number of its own, by which those processes are found again.
pub const MARK: &str = "SHEPHERD_SESSION";
/// How long the server gets to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);
/// How often sessions that hold secrets are looked at.
const LOOK_EVERY: Duration = Duration::from_secs(10);
/// How long an agent that has secrets may rest before it is let go of: while
/// the vault is open, and once it is locked. Not at once: Shepherd often
/// gives a session its next step a moment after the one before.
const REST_OPEN: Duration = Duration::from_secs(15 * 60);
const REST_LOCKED: Duration = Duration::from_secs(5 * 60);
/// Something an agent left running (a test run, a server) keeps it for as
/// long as this. A forgotten server is not to keep secrets for ever.
const RUNS_AT_MOST: Duration = Duration::from_secs(12 * 3600);

/// How long an agent that was let go of may take to end by itself (its own
/// limit is five seconds, see `claude::Proc::shutdown`).
const AGENT_ENDS_WITHIN: Duration = Duration::from_secs(6);

type Answer = Result<Values, Refusal>;

/// What something that is started gets.
#[derive(Debug, PartialEq)]
pub enum Grant {
    /// The project has no secrets.
    Nothing,
    Values(Vec<(String, String)>),
    /// It has, and they cannot be had now.
    Refused(Refusal),
}

/// What the worker knows about secrets: names, and who waits for values.
#[derive(Default)]
pub struct Secrets {
    /// Per project folder, for the projects that have any.
    names: Mutex<HashMap<PathBuf, OfProject>>,
    open: AtomicBool,
    asked: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    next: AtomicU64,
    /// The sessions whose agent has secrets now.
    holders: Mutex<HashSet<String>>,
}

/// What a session in a project has to know of the news about secrets.
#[derive(Debug, Clone)]
pub struct News {
    /// Projects whose secrets are others now.
    pub changed: Arc<HashSet<PathBuf>>,
    /// The vault was opened: who had to do without can have them.
    pub opened: bool,
}

impl Secrets {
    /// Take what the server says there is. Answers what of it is news.
    fn learn(&self, projects: Vec<OfProject>, open: bool) -> News {
        let new: HashMap<PathBuf, OfProject> = projects.into_iter().map(|p| (PathBuf::from(&p.dir), p)).collect();
        let mut names = self.names.lock().unwrap();
        let changed = new.keys().chain(names.keys()).filter(|dir| new.get(*dir) != names.get(*dir)).cloned().collect();
        *names = new;
        News { changed: Arc::new(changed), opened: !self.open.swap(open, Ordering::SeqCst) && open }
    }

    fn names_of(&self, project: &Path) -> Vec<Named> {
        self.names.lock().unwrap().get(project).map(|p| p.secrets.clone()).unwrap_or_default()
    }

    /// The server answered.
    pub fn answered(&self, id: u64, values: Values, refusal: Option<Refusal>) {
        if let Some(waiting) = self.asked.lock().unwrap().remove(&id) {
            let _ = waiting.send(refusal.map_or(Ok(values), Err));
        }
    }

    /// The link dropped: nobody is going to answer.
    pub fn disconnected(&self) {
        self.asked.lock().unwrap().clear();
    }

    pub fn holds(&self, session_id: &str, holds: bool) {
        let mut holders = self.holders.lock().unwrap();
        if holds {
            holders.insert(session_id.to_owned());
        } else {
            holders.remove(session_id);
        }
    }

    /// How long an agent that has secrets may rest.
    pub fn may_rest(&self) -> Duration {
        let locked = std::env::var("SHEPHERD_SECRETS_REST_SECONDS").ok().and_then(|text| text.parse().ok()).map_or(REST_LOCKED, Duration::from_secs);
        if self.open.load(Ordering::SeqCst) { REST_OPEN } else { locked }
    }
}

/// What an agent is told about the secrets of its project, once it is known
/// whether it has them.
fn instructions(names: &[Named], refusal: Option<&Refusal>) -> String {
    let list = |s: &Named| if s.note.is_empty() { format!("- {}", s.name) } else { format!("- {}: {}", s.name, s.note) };
    let list = names.iter().map(list).collect::<Vec<_>>().join("\n");
    match refusal {
        None => format!(
            "Credentials of this project are set as environment variables, for you and every command you run:\n{list}\n\
             Let the code and the tools read them from there, as they would in production. Never print their values, write them to a file, commit them or put them on a command line."
        ),
        Some(refusal) => format!(
            "This project has credentials that are normally set as environment variables, and are not set now ({}):\n{list}\n\
             Do what can be done without them. When something needs them, say so to the user; do not look for another way to get them.",
            refusal.message
        ),
    }
}

impl Shared {
    /// The nearest project around `dir`, a resolved path.
    pub(crate) fn project_of(&self, dir: &Path) -> Option<PathBuf> {
        let projects = self.projects.lock().unwrap();
        projects.iter().filter(|project| dir.starts_with(project)).max_by_key(|project| project.components().count()).cloned()
    }

    /// The secrets for something that is started for a session whose project
    /// is around `cwd` (the folder in its spec, not its worktree).
    pub(crate) async fn grant(&self, kind: SessionKind, cwd: &str) -> Grant {
        if kind != SessionKind::Coding {
            return Grant::Nothing;
        }
        let Some(project) = self.project_of(Path::new(cwd)).filter(|project| !self.secrets.names_of(project).is_empty()) else { return Grant::Nothing };
        match self.ask(&project).await {
            Ok(values) => {
                // Checked again here: the names decide what this machine runs.
                let sound = values.into_iter().filter(|(name, _)| valid_name(name) && !reserved_name(name));
                Grant::Values(sound.map(|(name, value)| (name, value.0)).collect())
            }
            Err(refusal) => Grant::Refused(refusal),
        }
    }

    async fn ask(&self, project: &Path) -> Answer {
        let unreachable = || Refusal::new("the Shepherd server, which holds them, cannot be reached");
        if !self.connected.load(Ordering::SeqCst) {
            return Err(unreachable());
        }
        let id = self.secrets.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.secrets.asked.lock().unwrap().insert(id, reply);
        self.send(ToServer::Secrets { id, dir: project.to_string_lossy().into_owned() });
        let answer = tokio::time::timeout(ANSWER_WITHIN, answer).await;
        self.secrets.asked.lock().unwrap().remove(&id);
        match answer {
            Ok(Ok(answer)) => answer,
            _ => Err(unreachable()),
        }
    }

    /// What the agent of a session is told, given what it got.
    pub(crate) fn secret_instructions(&self, cwd: &str, grant: &Grant) -> Option<String> {
        let refusal = match grant {
            Grant::Nothing => return None,
            Grant::Values(_) => None,
            Grant::Refused(refusal) => Some(refusal),
        };
        let names = self.secrets.names_of(&self.project_of(Path::new(cwd))?);
        (!names.is_empty()).then(|| instructions(&names, refusal))
    }

    /// The server said which secrets there are, and whether they can be had.
    pub(crate) fn secret_news(&self, projects: Vec<OfProject>, open: bool) {
        let news = self.secrets.learn(projects, open);
        if news.opened || !news.changed.is_empty() {
            for mailbox in self.sessions.lock().unwrap().values() {
                let _ = mailbox.send(Cmd::Secrets(news.clone()));
            }
        }
    }
}

/// Have every session that holds secrets see, now and then, whether it still
/// needs them.
pub(crate) async fn watch(shared: Weak<Shared>) {
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        let Some(shared) = shared.upgrade() else { return };
        let holders: Vec<String> = shared.secrets.holders.lock().unwrap().iter().cloned().collect();
        let sessions = shared.sessions.lock().unwrap();
        for mailbox in holders.iter().filter_map(|id| sessions.get(id)) {
            let _ = mailbox.send(Cmd::LetGo);
        }
    }
}

/// Whether an agent that rests is to be let go of. `rested`: since the
/// session, or something it left running, last did something. `idle`: since
/// the session itself did.
pub fn let_go(rested: Duration, idle: Duration, may_rest: Duration, running: bool) -> bool {
    if running { idle >= RUNS_AT_MOST } else { rested >= may_rest }
}

// ---- the processes of a session ----------------------------------------------------

#[derive(Debug)]
struct Process {
    pid: u32,
    parent: u32,
    /// What its standard input is.
    input: String,
    shell: bool,
}

/// The processes that were started, however indirectly, by an agent: they
/// have its mark. Also those that detached themselves from it.
fn marked(mark: &str) -> Vec<Process> {
    let mark = format!("{MARK}={mark}");
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    let pids = entries.flatten().filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok());
    pids.filter_map(|pid| {
        // Other users' processes cannot be read, and are not ours.
        let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        env.split(|b| *b == 0).any(|entry| entry == mark.as_bytes()).then_some(())?;
        let input = std::fs::read_link(format!("/proc/{pid}/fd/0")).map(|link| link.to_string_lossy().into_owned()).unwrap_or_default();
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        Some(Process { pid, parent: crate::external::parent(pid)?, input, shell: matches!(name.trim(), "sh" | "bash" | "zsh" | "fish" | "dash") })
    })
    .collect()
}

/// The processes that are work: not the agent itself, nor what it keeps at
/// hand (MCP and language servers, which it talks to over their standard
/// input, and what those started; a shell waiting for its next command).
fn working(processes: &[Process], agent: u32) -> Vec<u32> {
    let find = |pid: u32| processes.iter().find(|p| p.pid == pid);
    let piped = |p: &Process| p.input.starts_with("pipe:") || p.input.starts_with("socket:");
    let own_input = find(agent).map(|p| p.input.clone()).unwrap_or_default();
    // An agent's program can be a launcher around the real one, which then
    // has the very input the launcher was given.
    let is_agent = |p: &Process| p.pid == agent || (piped(p) && p.input == own_input);
    let at_hand = |p: &Process| {
        let mut at = Some(p);
        // Bounded, whatever was read of a tree that changes meanwhile.
        for _ in 0..64 {
            // Come as far as the agent: nothing in between was at its hand.
            let Some(process) = at.filter(|p| !is_agent(p)) else { return false };
            let parent = find(process.parent);
            if piped(process) && parent.is_some_and(is_agent) {
                return true;
            }
            at = parent;
        }
        false
    };
    let waits = |p: &Process| p.shell && p.input.starts_with("/dev/pt") && !processes.iter().any(|child| child.parent == p.pid);
    processes.iter().filter(|p| !is_agent(p) && !at_hand(p) && !waits(p)).map(|p| p.pid).collect()
}

/// Whether something an agent started is still running.
pub async fn something_runs(mark: &str) -> bool {
    let mark = mark.to_owned();
    tokio::task::spawn_blocking(move || {
        let processes = marked(&mark);
        let agent = processes.iter().find(|p| p.parent == std::process::id()).map_or(0, |p| p.pid);
        !working(&processes, agent).is_empty()
    })
    .await
    .unwrap_or(false)
}

/// End what is left of an agent's processes: they have its secrets. The
/// agent itself was asked to end, and first gets the time it has for that:
/// it writes down the last of the conversation.
pub fn end_all(mark: &str) {
    let mark = mark.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(AGENT_ENDS_WITHIN).await;
        let find = move || marked(&mark).into_iter().filter_map(|p| Some((p.pid, start_ticks(p.pid)?))).collect::<Vec<_>>();
        let left = tokio::task::spawn_blocking(find).await.unwrap_or_default();
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            for (pid, started) in &left {
                // Still the same process, not another one under its number.
                if running(*pid) && start_ticks(*pid) == Some(*started) {
                    // SAFETY: takes two integers and touches no memory of ours.
                    unsafe { libc::kill(*pid as i32, signal) };
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use shepherd_protocol::secrets::Value;

    fn shop(revision: i64) -> Vec<OfProject> {
        let named = |name: &str, note: &str| Named { name: name.into(), note: note.into() };
        vec![OfProject { dir: "/code/shop".into(), secrets: vec![named("STRIPE_KEY", "test account"), named("DB", "")], revision }]
    }

    #[test]
    fn news_is_what_changed() {
        let secrets = Secrets::default();
        let news = secrets.learn(shop(1), false);
        assert_eq!((news.changed.len(), news.opened), (1, false));
        let news = secrets.learn(shop(1), true);
        assert_eq!((news.changed.len(), news.opened), (0, true), "opened, and nothing else");
        assert!(!secrets.learn(shop(1), true).opened, "open already");
        assert_eq!(secrets.learn(shop(2), true).changed.len(), 1, "a value changed");
        assert_eq!(secrets.learn(Vec::new(), false).changed.len(), 1, "gone");
    }

    #[test]
    fn an_agent_is_told_the_names_and_whether_it_has_them() {
        let names = shop(1).remove(0).secrets;
        let text = instructions(&names, None);
        assert!(text.contains("- STRIPE_KEY: test account\n- DB\n") && text.contains("are set as environment variables"), "{text}");
        let text = instructions(&names, Some(&Refusal::new("the vault is locked")));
        assert!(text.contains("not set now (the vault is locked)") && text.contains("- DB\n"), "{text}");
    }

    #[test]
    fn an_agent_is_let_go_of_once_its_work_is_done() {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        assert!(!let_go(minutes(4), minutes(4), REST_LOCKED, false) && let_go(minutes(5), minutes(5), REST_LOCKED, false));
        assert!(!let_go(minutes(14), minutes(14), REST_OPEN, false));
        assert!(!let_go(minutes(0), minutes(600), REST_LOCKED, true), "its test run goes on");
        assert!(let_go(minutes(0), minutes(721), REST_LOCKED, true), "a forgotten server does not");
    }

    #[test]
    fn work_is_told_from_what_an_agent_keeps_at_hand() {
        let p = |pid, parent, input: &str, shell| Process { pid, parent, input: input.into(), shell };
        let at_rest = vec![
            p(10, 1, "pipe:[1]", false),    // the agent: a launcher …
            p(11, 10, "pipe:[1]", false),   // … and the real program
            p(12, 11, "socket:[2]", false), // an MCP server
            p(13, 12, "/dev/null", false),  // the browser it started
            p(14, 11, "/dev/pts/3", true),  // a shell without a command
        ];
        assert!(working(&at_rest, 10).is_empty());
        let mut busy = at_rest;
        busy.push(p(15, 14, "/dev/pts/3", false)); // a command in that shell
        busy.push(p(16, 11, "/dev/null", true)); // a command in the background
        busy.push(p(17, 1, "/dev/null", false)); // a server that detached itself
        assert_eq!(working(&busy, 10), [14, 15, 16, 17]);
    }

    #[tokio::test]
    async fn the_processes_of_a_session_are_found_and_ended() {
        let id = format!("ses_{}", shepherd_protocol::enc::random_b32(8));
        assert!(!something_runs(&id).await);
        // An agent on a pipe that left a server behind, detached from it.
        let mut agent = std::process::Command::new("sh")
            .args(["-c", "setsid sleep 60 </dev/null >/dev/null 2>&1 & read line"])
            .env(MARK, &id)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut seen = false;
        for _ in 0..50 {
            seen = something_runs(&id).await;
            if seen {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(seen);
        drop(agent.stdin.take());
        agent.wait().unwrap();
        assert!(something_runs(&id).await, "it outlives the agent");
        end_all(&id);
        for _ in 0..200 {
            if !something_runs(&id).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("it was not ended");
    }

    #[tokio::test]
    async fn a_worker_that_lost_its_server_does_not_leave_anyone_waiting() {
        let secrets = Secrets::default();
        let (reply, answer) = oneshot::channel();
        secrets.asked.lock().unwrap().insert(1, reply);
        secrets.disconnected();
        assert!(answer.await.is_err());
        // An answer nobody asked for is nothing.
        secrets.answered(7, Values::from([("A".into(), Value("b".into()))]), None);
    }
}
