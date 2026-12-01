//! Creating a session's own git worktree, and saying how that goes.
//!
//! It can take minutes: a big checkout, and then whatever the repository's
//! `post-checkout` hook does (installing packages, typically). So git runs in
//! a task of its own that reports every line as it is printed, can be
//! stopped, and never holds up the session's actor.

use crate::git;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// A longer line is reported in pieces.
const MAX_LINE: usize = 4096;
/// A line that rewrites itself is reported this often at most.
const STATUS_EVERY: Duration = Duration::from_millis(250);
/// What is kept of the output for the trace: its end, where errors are.
const MAX_OUTPUT: usize = 64 * 1024;
/// How long output is still read once git ended: a program that the hook
/// left running holds it open.
const DRAIN: Duration = Duration::from_millis(500);
/// Between asking git (and what it started) to end and making it.
const TERM_GRACE: Duration = Duration::from_secs(3);

/// The worktree to make.
#[derive(Debug, Clone)]
pub struct Order {
    /// The repository it is made from.
    pub root: PathBuf,
    pub target: PathBuf,
    /// Created for it.
    pub branch: String,
    pub base: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// A finished line of output, with its line end.
    Line(String),
    /// What a line that rewrites itself says now (`Updating files: 42%`).
    Status(String),
    Done(Result<(), String>),
}

/// Start making the worktree. The last step is `Done`; when that is an error
/// nothing is left of the worktree. Dropping `stop`, or using it, ends it.
pub fn start(order: Order) -> (mpsc::Receiver<Step>, oneshot::Sender<()>) {
    let (steps, receiver) = mpsc::channel(64);
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        let result = add(&order, &steps, stopped).await;
        let _ = steps.send(Step::Done(result)).await;
    });
    (receiver, stop)
}

async fn add(order: &Order, steps: &mpsc::Sender<Step>, stop: oneshot::Receiver<()>) -> Result<(), String> {
    if let Some(parent) = order.target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
    }
    // Only what is made here is ever removed again.
    if tokio::fs::try_exists(&order.target).await.unwrap_or(true) {
        return Err(format!("{} exists already", order.target.display()));
    }
    let result = run(order, steps, stop).await;
    // Git makes the branch before the folder, and refuses one that exists:
    // when there is a folder, the branch is ours too. A branch with commits
    // of its own (`-d` refuses those) stays.
    if result.is_err() && tokio::fs::try_exists(&order.target).await.unwrap_or(false) {
        if let Err(e) = git::remove_worktree(&order.root, &order.target).await {
            shepherd_protocol::warn!("could not remove worktree {}: {e}", order.target.display());
        }
        let _ = git::command(&order.root, &["branch", "-d", "--", &order.branch]).output().await;
    }
    result
}

async fn run(order: &Order, steps: &mpsc::Sender<Step>, mut stop: oneshot::Receiver<()>) -> Result<(), String> {
    let target = order.target.to_string_lossy();
    let mut args = vec!["worktree", "add", "-b", &order.branch, &target];
    args.extend(order.base.as_deref().filter(|base| !base.is_empty()));
    let mut child = git::command(&order.root, &args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own group, so that stopping it also stops what the hook runs.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let group = child.id();
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut out_lines, mut err_lines) = (Lines::default(), Lines::default());
    let mut printed = String::new();
    let mut status = None;
    let mut stopping = false;
    // When waiting ends: for the rest of the output, or for git to obey.
    let mut deadline: Option<Instant> = None;

    while status.is_none() || out.is_some() || err.is_some() {
        let mut found = Vec::new();
        tokio::select! {
            chunk = read(&mut out), if out.is_some() => match chunk {
                Some(bytes) => out_lines.push(&bytes, &mut found),
                None => out = None,
            },
            chunk = read(&mut err), if err.is_some() => match chunk {
                Some(bytes) => err_lines.push(&bytes, &mut found),
                None => err = None,
            },
            ended = child.wait(), if status.is_none() => {
                status = Some(ended.map_err(|e| e.to_string())?);
                deadline = Some(Instant::now() + DRAIN);
            }
            _ = &mut stop, if !stopping => {
                stopping = true;
                if status.is_none() {
                    signal(group, SIGTERM);
                    deadline = Some(Instant::now() + TERM_GRACE);
                }
            }
            _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                if status.is_some() {
                    break;
                }
                signal(group, SIGKILL);
                deadline = None;
            }
        }
        report(found, steps, &mut printed).await;
    }
    if stopping {
        // What ignored the request to end goes with git.
        signal(group, SIGKILL);
        return Err("stopped".into());
    }
    let mut rest = Vec::new();
    out_lines.finish(&mut rest);
    err_lines.finish(&mut rest);
    report(rest, steps, &mut printed).await;
    match status {
        Some(status) if status.success() => Ok(()),
        _ => {
            keep_end(&mut printed, 2000);
            Err(format!("git worktree add failed: {}", printed.trim()))
        }
    }
}

async fn report(found: Vec<Step>, steps: &mpsc::Sender<Step>, printed: &mut String) {
    for step in found {
        if let Step::Line(line) = &step {
            printed.push_str(line);
            keep_end(printed, MAX_OUTPUT);
        }
        // Nobody listening means it is being stopped.
        let _ = steps.send(step).await;
    }
}

async fn read(from: &mut Option<impl AsyncRead + Unpin>) -> Option<Vec<u8>> {
    let mut chunk = vec![0; 8192];
    match from.as_mut()?.read(&mut chunk).await {
        Ok(n) if n > 0 => {
            chunk.truncate(n);
            Some(chunk)
        }
        _ => None,
    }
}

/// Add to the output kept for the trace.
pub fn keep(output: &mut String, line: &str) {
    output.push_str(line);
    keep_end(output, MAX_OUTPUT);
}

/// The end of the output, for whoever starts watching.
pub fn recent(output: &str) -> &str {
    let mut from = output.len().saturating_sub(4096);
    while !output.is_char_boundary(from) {
        from += 1;
    }
    &output[from..]
}

/// Cut `text` down to its last `max` bytes.
fn keep_end(text: &mut String, max: usize) {
    if text.len() > max {
        let mut from = text.len() - max;
        while !text.is_char_boundary(from) {
            from += 1;
        }
        text.drain(..from);
    }
}

/// What a terminal would show, line by line: a carriage return starts the
/// line over.
#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    returned: bool,
    last_status: Option<Instant>,
}

impl Lines {
    fn push(&mut self, bytes: &[u8], steps: &mut Vec<Step>) {
        for &byte in bytes {
            match byte {
                b'\n' => {
                    self.returned = false;
                    self.end(steps);
                }
                b'\r' => self.returned = true,
                _ => {
                    if std::mem::take(&mut self.returned) {
                        self.status(steps);
                        self.line.clear();
                    }
                    self.line.push(byte);
                    if self.line.len() >= MAX_LINE {
                        self.end(steps);
                    }
                }
            }
        }
        if self.returned {
            self.status(steps);
        }
    }

    fn finish(&mut self, steps: &mut Vec<Step>) {
        if !self.line.is_empty() {
            self.end(steps);
        }
    }

    fn end(&mut self, steps: &mut Vec<Step>) {
        let line = clean(&std::mem::take(&mut self.line));
        steps.push(Step::Line(format!("{line}\n")));
    }

    fn status(&mut self, steps: &mut Vec<Step>) {
        if self.last_status.is_some_and(|at| at.elapsed() < STATUS_EVERY) {
            return;
        }
        let text = clean(&self.line);
        if !text.trim().is_empty() {
            self.last_status = Some(Instant::now());
            steps.push(Step::Status(text.trim().chars().take(200).collect()));
        }
    }
}

/// Text without colours and control characters.
fn clean(line: &[u8]) -> String {
    let mut text = crate::copilot::strip_ansi(&String::from_utf8_lossy(line));
    text.retain(|c| c == '\t' || !c.is_control());
    text
}

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

/// Signal a process group that was started here.
fn signal(group: Option<u32>, signal: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    if let Some(group) = group.and_then(|id| i32::try_from(id).ok()).filter(|id| *id > 1) {
        // SAFETY: `kill` takes two integers and touches no memory of ours.
        unsafe { kill(-group, signal) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A repository whose `post-checkout` hook is `hook`.
    fn repo(hook: &str) -> (PathBuf, Order) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("shepherd-worktree-{}", shepherd_protocol::enc::random_b32(8)));
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let run = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&root).output().unwrap().status.success(), "git {args:?}");
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        run(&["add", "-A"]);
        run(&["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "init"]);
        let file = root.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("#!/bin/sh\n{hook}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let order = Order { target: dir.join("out/wt"), root, branch: "shepherd/test".into(), base: None };
        (dir, order)
    }

    async fn next(steps: &mut mpsc::Receiver<Step>) -> Step {
        tokio::time::timeout(Duration::from_secs(10), steps.recv()).await.expect("timed out").expect("ended without a result")
    }

    async fn until_line(steps: &mut mpsc::Receiver<Step>, text: &str) {
        loop {
            match next(steps).await {
                Step::Line(line) if line.contains(text) => return,
                Step::Done(result) => panic!("ended first: {result:?}"),
                _ => {}
            }
        }
    }

    async fn result(steps: &mut mpsc::Receiver<Step>) -> Result<(), String> {
        loop {
            if let Step::Done(result) = next(steps).await {
                return result;
            }
        }
    }

    fn has_branch(root: &Path) -> bool {
        std::process::Command::new("git").args(["rev-parse", "-q", "--verify", "refs/heads/shepherd/test"]).current_dir(root).output().unwrap().status.success()
    }

    #[test]
    fn output_is_read_as_a_terminal_shows_it() {
        let mut lines = Lines::default();
        let mut steps = Vec::new();
        lines.push(b"Updating: 1%\rUpdating: 2%\r", &mut steps);
        assert_eq!(steps, [Step::Status("Updating: 1%".into())], "what follows at once is not reported");
        steps.clear();
        lines.push(b"Updating: done\n\x1b[32mgreen\x1b[0m\x07\r\nhalf", &mut steps);
        assert_eq!(steps, [Step::Line("Updating: done\n".into()), Step::Line("green\n".into())]);
        steps.clear();
        lines.finish(&mut steps);
        assert_eq!(steps, [Step::Line("half\n".into())]);
        steps.clear();
        lines.push(&vec![b'x'; MAX_LINE * 2], &mut steps);
        assert_eq!(steps.len(), 2, "a line without an end is not collected forever");
        let mut text = "é".repeat(10);
        keep_end(&mut text, 5);
        assert_eq!(text, "éé");
    }

    #[tokio::test]
    async fn the_output_of_the_hook_is_reported_while_it_runs() {
        let (dir, order) = repo("echo installing; while [ ! -e \"$0.go\" ]; do sleep 0.05; done; echo installed >&2");
        let (mut steps, _stop) = start(order.clone());
        until_line(&mut steps, "installing").await;
        std::fs::write(order.root.join(".git/hooks/post-checkout.go"), "").unwrap();
        until_line(&mut steps, "installed").await;
        assert_eq!(result(&mut steps).await, Ok(()));
        assert!(order.target.join("a.txt").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_failing_hook_leaves_nothing_behind() {
        let (dir, order) = repo("echo no such package; exit 3");
        let (mut steps, _stop) = start(order.clone());
        let error = result(&mut steps).await.unwrap_err();
        assert!(error.contains("git worktree add failed") && error.contains("no such package"), "{error}");
        assert!(!order.target.exists() && !has_branch(&order.root));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_branch_that_exists_is_not_touched() {
        let (dir, order) = repo("true");
        assert!(std::process::Command::new("git").args(["branch", &order.branch]).current_dir(&order.root).status().unwrap().success());
        let (mut steps, _stop) = start(order.clone());
        assert!(result(&mut steps).await.is_err());
        assert!(has_branch(&order.root) && !order.target.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn stopping_ends_what_the_hook_started() {
        let (dir, order) = repo("trap '' TERM; (sleep 4; touch \"$0.survived\") & echo waiting; wait; sleep 60");
        let (mut steps, stop) = start(order.clone());
        until_line(&mut steps, "waiting").await;
        stop.send(()).unwrap();
        assert_eq!(result(&mut steps).await, Err("stopped".into()));
        assert!(!order.target.exists() && !has_branch(&order.root));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!order.root.join(".git/hooks/post-checkout.survived").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_program_the_hook_leaves_running_is_not_waited_for() {
        let (dir, order) = repo("sleep 30 & echo $! > \"$0.pid\"");
        let (mut steps, _stop) = start(order.clone());
        assert_eq!(result(&mut steps).await, Ok(()));
        let pid = std::fs::read_to_string(order.root.join(".git/hooks/post-checkout.pid")).unwrap();
        let _ = std::process::Command::new("kill").arg(pid.trim()).status();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
