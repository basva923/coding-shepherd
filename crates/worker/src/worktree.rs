//! Creating a session's own git worktree, and saying how that goes.
//!
//! It can take minutes: a big checkout, and then whatever the repository's
//! `post-checkout` hook does (installing packages, typically). So git runs in
//! a task of its own that reports every line as it is printed, can be
//! stopped, and never holds up the session's actor.

use crate::git;
use crate::proc::{self, Output};
use std::path::PathBuf;
use tokio::sync::{mpsc, oneshot};

/// What is kept of the output for the trace: its end, where errors are.
pub const MAX_OUTPUT: usize = 64 * 1024;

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

/// Have git make it. Git gets a process group of its own (see [`proc::run`]),
/// so that stopping it also stops what the hook runs.
async fn run(order: &Order, steps: &mpsc::Sender<Step>, stop: oneshot::Receiver<()>) -> Result<(), String> {
    let target = order.target.to_string_lossy();
    let mut args = vec!["worktree", "add", "-b", &order.branch, &target];
    args.extend(order.base.as_deref().filter(|base| !base.is_empty()));
    let step = |output| {
        Some(match output {
            Output::Line(line) => Step::Line(line),
            Output::Status(status) => Step::Status(status),
        })
    };
    let exit = proc::run(git::command(&order.root, &args), steps, step, stop, None).await;
    match exit {
        proc::Exit { error: Some(e), .. } => Err(format!("cannot run git: {e}")),
        proc::Exit { stopped: true, .. } => Err("stopped".into()),
        exit if exit.success() => Ok(()),
        exit => Err(format!("git worktree add failed: {}", exit.tail.trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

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
