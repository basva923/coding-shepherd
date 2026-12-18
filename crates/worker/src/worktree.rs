//! A session's own git worktree: making it, clearing it away while the
//! session is archived, and bringing it back when the session is taken up.
//!
//! Making one can take minutes: a big checkout, and then whatever the
//! repository's `post-checkout` hook does (installing packages, typically).
//! So git runs in a task of its own that reports every line as it is
//! printed, can be stopped, and never holds up the session's actor.

use crate::git;
use crate::proc::{self, Output};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
    /// A worktree that was cleared away has to be made again, on this
    /// branch. (One that is still there ends with `Done` at once.)
    Begin(String),
    /// A finished line of output, with its line end.
    Line(String),
    /// What a line that rewrites itself says now (`Updating files: 42%`).
    Status(String),
    Done(Result<(), String>),
}

/// The worktrees this worker made, and the sessions that work in each. A
/// fork works where the session it came from does, so a worktree can have
/// several: it is removed with the last of them, and cleared away while all
/// of them are put away.
pub struct Sharing {
    /// Where the worktrees are made; nothing outside it is ever cleared.
    dir: PathBuf,
    /// Where it is noted on which branch a cleared worktree was.
    notes: PathBuf,
    shares: Mutex<HashMap<String, Shares>>,
    /// Clearing is disk work, and after an update there can be hundreds to
    /// clear: one at a time.
    queue: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Shares {
    /// The sessions that work in it.
    sessions: usize,
    /// Those of them that are not put away.
    open: usize,
    /// Held while it is cleared away or made again.
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Sharing {
    pub fn new(state_dir: &Path) -> Sharing {
        Sharing { dir: state_dir.join("worktrees"), notes: state_dir.join("worktrees-cleared"), shares: Mutex::default(), queue: Default::default() }
    }

    /// One more session works in the worktree at `path`; `open` unless it is
    /// put away.
    pub fn join(&self, path: &str, open: bool) {
        let mut shares = self.shares.lock().unwrap();
        let shares = shares.entry(path.to_owned()).or_default();
        shares.sessions += 1;
        shares.open += usize::from(open);
    }

    /// A session that worked in the worktree at `path` is gone. True when
    /// it was the last one: the worktree can go too.
    pub fn leave(&self, path: &str, open: bool) -> bool {
        let mut all = self.shares.lock().unwrap();
        // One nobody was counted in (a session from before) is its only session's.
        let Some(shares) = all.get_mut(path) else { return true };
        shares.sessions = shares.sessions.saturating_sub(1);
        shares.open = shares.open.saturating_sub(usize::from(open));
        let last = shares.sessions == 0;
        if last {
            all.remove(path);
        }
        last
    }

    /// A session that works in the worktree at `path` was put away.
    pub fn rest(&self, path: &str) {
        if let Some(shares) = self.shares.lock().unwrap().get_mut(path) {
            shares.open = shares.open.saturating_sub(1);
        }
    }

    /// A session that was put away works in the worktree at `path` again.
    pub fn wake(&self, path: &str) {
        self.shares.lock().unwrap().entry(path.to_owned()).or_default().open += 1;
    }

    /// Whether every session of the worktree at `path` is put away.
    fn unused(&self, path: &str) -> bool {
        self.shares.lock().unwrap().get(path).is_none_or(|shares| shares.open == 0)
    }

    /// What whoever clears the worktree at `path` away, makes it again or
    /// removes it holds meanwhile. `None`: no session is counted in it.
    fn lock(&self, path: &str) -> Option<Arc<tokio::sync::Mutex<()>>> {
        self.shares.lock().unwrap().get(path).map(|shares| shares.lock.clone())
    }

    /// Where the branch of the cleared worktree `target` is noted, when
    /// `target` is a worktree this worker makes.
    fn note(&self, target: &Path) -> Option<PathBuf> {
        (target.parent() == Some(self.dir.as_path())).then(|| target.file_name().map(|name| self.notes.join(name)))?
    }

    /// A session that worked in the worktree `target` of the repository
    /// `root` is deleted (`open`: it was not put away). With the last of
    /// them the worktree goes, whatever is in it; its branch stays.
    pub async fn left(&self, root: &Path, target: &Path, open: bool) {
        let path = target.to_string_lossy();
        let lock = self.lock(&path);
        if !self.leave(&path, open) {
            return;
        }
        // It may be being cleared away right now.
        let _held = match &lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        if tokio::fs::try_exists(target).await.unwrap_or(true)
            && let Err(e) = git::remove_worktree(root, target).await
        {
            shepherd_protocol::warn!("could not remove worktree {path}: {e}");
        }
        if let Some(note) = self.note(target) {
            let _ = tokio::fs::remove_file(note).await;
        }
    }
}

/// How clearing a worktree away ended.
#[derive(Debug, PartialEq)]
pub enum Cleared {
    /// It is gone, with everything in it that git ignores. Its branch keeps
    /// what was committed.
    Removed { branch: String },
    /// It stays, and why.
    Kept(String),
    /// There was nothing to do: a session works in it, or it is not there.
    Nothing,
}

/// Whether `target` is a worktree, as git sees it from inside.
async fn is_worktree(target: &Path) -> bool {
    let Ok(target) = tokio::fs::canonicalize(target).await else { return false };
    match git::repo_root(&target).await {
        Some(root) => tokio::fs::canonicalize(root).await.is_ok_and(|root| root == target),
        None => false,
    }
}

/// Clear away the worktree `target` of the repository `root`, whose
/// sessions are all put away, to free the room it takes: when nothing is
/// lost by it. Its branch stays, and [`again`] makes it from that.
pub fn clear(sharing: Arc<Sharing>, root: PathBuf, target: PathBuf) -> oneshot::Receiver<Cleared> {
    let (done, result) = oneshot::channel();
    tokio::spawn(async move {
        let _ = done.send(clear_now(&sharing, &root, &target).await);
    });
    result
}

async fn clear_now(sharing: &Sharing, root: &Path, target: &Path) -> Cleared {
    let path = target.to_string_lossy();
    let Some(note) = sharing.note(target) else { return Cleared::Nothing };
    let _turn = sharing.queue.lock().await;
    let Some(lock) = sharing.lock(&path) else { return Cleared::Nothing };
    let _held = lock.lock().await;
    // Asked now that it is its turn: a session may have been taken up meanwhile.
    if !sharing.unused(&path) || !is_worktree(target).await {
        return Cleared::Nothing;
    }
    // Commits that no branch names would be lost with the folder.
    let Some(branch) = git::git_line(target, &["symbolic-ref", "--short", "-q", "HEAD"]).await else {
        return Cleared::Kept("it is not on a branch".into());
    };
    match git::git(target, &["status", "--porcelain"], &[0]).await {
        Ok(changes) if changes.trim().is_empty() => {}
        Ok(_) => return Cleared::Kept("it holds changes that are not committed".into()),
        Err(e) => return Cleared::Kept(e),
    }
    let Some(commit) = git::head_commit(target).await else { return Cleared::Kept("its branch has no commit yet".into()) };
    let noted = async {
        tokio::fs::create_dir_all(&sharing.notes).await?;
        tokio::fs::write(&note, format!("{branch}\n{commit}\n")).await
    };
    if let Err(e) = noted.await {
        return Cleared::Kept(format!("its branch could not be noted ({e})"));
    }
    // Without `--force`: git itself refuses to remove a worktree that holds
    // a change or a file it does not have, whatever happened since the look
    // above. What it ignores (build output, installed packages) goes.
    match git::git(root, &["worktree", "remove", &path], &[0]).await {
        Ok(_) => Cleared::Removed { branch },
        Err(e) => {
            let _ = tokio::fs::remove_file(&note).await;
            Cleared::Kept(e)
        }
    }
}

/// What is noted of a cleared worktree: its branch, and the commit that was at.
async fn noted(note: &Path) -> Option<(String, String)> {
    let text = tokio::fs::read_to_string(note).await.ok()?;
    let mut lines = text.lines();
    let (branch, commit) = (lines.next()?.to_owned(), lines.next()?.to_owned());
    // Both become arguments of git.
    let named = !branch.is_empty() && branch.len() <= 255 && !branch.starts_with('-') && !branch.chars().any(char::is_control);
    let hex = (40..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    (named && hex).then_some((branch, commit))
}

/// Have the worktree `target` of the repository `root` there again for a
/// session that is taken up: nothing to do when it was not cleared away,
/// and otherwise made from its branch, which begins with [`Step::Begin`].
/// The last step is `Done`. Dropping `stop`, or using it, ends it.
pub fn again(sharing: Arc<Sharing>, root: PathBuf, target: PathBuf) -> (mpsc::Receiver<Step>, oneshot::Sender<()>) {
    let (steps, receiver) = mpsc::channel(64);
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        let result = make_again(&sharing, &root, &target, &steps, stopped).await;
        let _ = steps.send(Step::Done(result)).await;
    });
    (receiver, stop)
}

async fn make_again(sharing: &Sharing, root: &Path, target: &Path, steps: &mpsc::Sender<Step>, mut stop: oneshot::Receiver<()>) -> Result<(), String> {
    let path = target.to_string_lossy();
    let lock = sharing.lock(&path).unwrap_or_default();
    // It may be being cleared away right now, or made for a fork of the session.
    let _held = tokio::select! {
        held = lock.lock() => held,
        _ = &mut stop => return Err("stopped".into()),
    };
    if is_worktree(target).await {
        return Ok(());
    }
    let note = sharing.note(target).ok_or("its worktree is gone")?;
    // One that other hands removed has no note: then it is made on the
    // branch a session gets when none is asked for, which is in its name.
    let (branch, commit) = match noted(&note).await {
        Some(noted) => noted,
        None => (format!("shepherd/{}", path.rsplit(['-', '/']).next().unwrap_or_default()), String::new()),
    };
    if branch.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("its worktree is gone".into());
    }
    // The branch as it is now. One that was deleted meanwhile (merged,
    // usually) is made again where it was; and when that commit is gone
    // too, from where the repository is now.
    let known = |name: String| async move { git::git(root, &["rev-parse", "-q", "--verify", &name], &[0]).await.is_ok() };
    let mut args = vec!["worktree", "add"];
    if known(format!("refs/heads/{branch}")).await {
        args.extend([&*path, &*branch]);
    } else if !commit.is_empty() && known(format!("{commit}^{{commit}}")).await {
        args.extend(["-b", &*branch, &*path, &*commit]);
    } else {
        args.extend(["-b", &*branch, &*path]);
    }
    let _ = steps.send(Step::Begin(branch.clone())).await;
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
    }
    if tokio::fs::try_exists(target).await.unwrap_or(true) {
        return Err(format!("{} exists already", target.display()));
    }
    let result = run(root, &args, steps, stop).await;
    match result {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&note).await;
        }
        // The branch stays whatever happened: it holds the session's work.
        Err(_) if tokio::fs::try_exists(target).await.unwrap_or(false) => {
            if let Err(e) = git::remove_worktree(root, target).await {
                shepherd_protocol::warn!("could not remove worktree {}: {e}", target.display());
            }
        }
        Err(_) => {}
    }
    result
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
    let target = order.target.to_string_lossy();
    let mut args = vec!["worktree", "add", "-b", &order.branch, &target];
    args.extend(order.base.as_deref().filter(|base| !base.is_empty()));
    let result = run(&order.root, &args, steps, stop).await;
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
async fn run(root: &Path, args: &[&str], steps: &mpsc::Sender<Step>, stop: oneshot::Receiver<()>) -> Result<(), String> {
    let step = |output| {
        Some(match output {
            Output::Line(line) => Step::Line(line),
            Output::Status(status) => Step::Status(status),
        })
    };
    let exit = proc::run(git::command(root, args), steps, step, stop, None).await;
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

    /// A worktree as a session has it, where this worker makes them, with
    /// one commit of its own and a build that git ignores. Its session is
    /// put away.
    async fn put_away() -> (PathBuf, Arc<Sharing>, Order) {
        let (dir, mut order) = repo("true");
        let sharing = Arc::new(Sharing::new(&dir.join("state")));
        order.target = dir.join("state/worktrees/wt");
        let (mut steps, _stop) = start(order.clone());
        assert_eq!(result(&mut steps).await, Ok(()));
        std::fs::write(order.target.join(".gitignore"), "build/\n").unwrap();
        std::fs::write(order.target.join("b.txt"), "two\n").unwrap();
        git_in(&order.target, &["add", "-A"]);
        git_in(&order.target, &["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "work"]);
        std::fs::create_dir_all(order.target.join("build")).unwrap();
        std::fs::write(order.target.join("build/out.bin"), "built\n").unwrap();
        let path = order.target.to_string_lossy().into_owned();
        sharing.join(&path, true);
        sharing.rest(&path);
        (dir, sharing, order)
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    async fn cleared(sharing: &Arc<Sharing>, order: &Order) -> Cleared {
        clear(sharing.clone(), order.root.clone(), order.target.clone()).await.unwrap()
    }

    /// The steps of making it again, without the lines git prints.
    async fn made_again(sharing: &Arc<Sharing>, order: &Order) -> Vec<Step> {
        let (mut steps, _stop) = again(sharing.clone(), order.root.clone(), order.target.clone());
        let mut seen = Vec::new();
        loop {
            match next(&mut steps).await {
                Step::Line(_) | Step::Status(_) => {}
                step @ Step::Done(_) => {
                    seen.push(step);
                    return seen;
                }
                step => seen.push(step),
            }
        }
    }

    #[tokio::test]
    async fn a_worktree_with_nothing_git_does_not_have_is_cleared_away_and_made_again_from_its_branch() {
        let (dir, sharing, order) = put_away().await;
        assert_eq!(cleared(&sharing, &order).await, Cleared::Removed { branch: "shepherd/test".into() });
        assert!(!order.target.exists() && has_branch(&order.root));
        assert_eq!(git_in(&order.root, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
        // Nothing to clear a second time.
        assert_eq!(cleared(&sharing, &order).await, Cleared::Nothing);

        sharing.wake(&order.target.to_string_lossy());
        assert_eq!(made_again(&sharing, &order).await, [Step::Begin("shepherd/test".into()), Step::Done(Ok(()))]);
        assert_eq!(std::fs::read_to_string(order.target.join("b.txt")).unwrap(), "two\n");
        assert_eq!(git_in(&order.target, &["symbolic-ref", "--short", "HEAD"]), "shepherd/test");
        // What git ignores went with it.
        assert!(!order.target.join("build").exists());
        // There again: nothing to make, and nothing is said.
        assert_eq!(made_again(&sharing, &order).await, [Step::Done(Ok(()))]);
        // A session works in it: it stays.
        assert_eq!(cleared(&sharing, &order).await, Cleared::Nothing);
        assert!(order.target.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_worktree_that_holds_what_git_does_not_have_stays() {
        let (dir, sharing, order) = put_away().await;
        let kept = |why: &str| Cleared::Kept(why.into());
        // A file git does not know.
        std::fs::write(order.target.join("notes.txt"), "not added\n").unwrap();
        assert_eq!(cleared(&sharing, &order).await, kept("it holds changes that are not committed"));
        std::fs::remove_file(order.target.join("notes.txt")).unwrap();
        // A change that is not committed, also when it is staged.
        std::fs::write(order.target.join("b.txt"), "three\n").unwrap();
        assert_eq!(cleared(&sharing, &order).await, kept("it holds changes that are not committed"));
        git_in(&order.target, &["add", "-A"]);
        assert_eq!(cleared(&sharing, &order).await, kept("it holds changes that are not committed"));
        git_in(&order.target, &["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "more"]);
        // Commits that no branch names.
        git_in(&order.target, &["checkout", "-q", "--detach"]);
        assert_eq!(cleared(&sharing, &order).await, kept("it is not on a branch"));
        assert!(order.target.join("build/out.bin").exists());
        // Committed, on its branch: now it goes.
        git_in(&order.target, &["checkout", "-q", "shepherd/test"]);
        assert_eq!(cleared(&sharing, &order).await, Cleared::Removed { branch: "shepherd/test".into() });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_worktree_is_cleared_only_where_this_worker_makes_them_and_while_no_session_works_in_it() {
        let (dir, sharing, order) = put_away().await;
        let path = order.target.to_string_lossy().into_owned();
        // A fork of the session still works there.
        sharing.join(&path, true);
        assert_eq!(cleared(&sharing, &order).await, Cleared::Nothing);
        assert!(!sharing.leave(&path, true));
        // Another worktree of the repository is not ours to clear, whoever says so.
        let other = dir.join("elsewhere");
        git_in(&order.root, &["worktree", "add", "-q", "-b", "other", &other.to_string_lossy()]);
        sharing.join(&other.to_string_lossy(), false);
        assert_eq!(clear(sharing.clone(), order.root.clone(), other.clone()).await.unwrap(), Cleared::Nothing);
        assert!(other.exists());
        // With its last session the worktree goes, and what was noted of it.
        assert_eq!(cleared(&sharing, &order).await, Cleared::Removed { branch: "shepherd/test".into() });
        assert!(dir.join("state/worktrees-cleared/wt").exists());
        sharing.left(&order.root, &order.target, false).await;
        assert!(!dir.join("state/worktrees-cleared/wt").exists() && has_branch(&order.root));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_cleared_worktree_whose_branch_was_deleted_is_made_where_the_branch_was() {
        let (dir, sharing, order) = put_away().await;
        let commit = git_in(&order.target, &["rev-parse", "HEAD"]);
        assert_eq!(cleared(&sharing, &order).await, Cleared::Removed { branch: "shepherd/test".into() });
        git_in(&order.root, &["branch", "-q", "-D", "shepherd/test"]);
        sharing.wake(&order.target.to_string_lossy());
        assert_eq!(made_again(&sharing, &order).await, [Step::Begin("shepherd/test".into()), Step::Done(Ok(()))]);
        assert_eq!(git_in(&order.target, &["rev-parse", "HEAD"]), commit);
        assert_eq!(git_in(&order.target, &["symbolic-ref", "--short", "HEAD"]), "shepherd/test");

        // What is noted is trusted with nothing: it becomes arguments of
        // git. Without a note that can be used (other hands removed the
        // worktree, too) it is made on the branch that is in its name.
        sharing.rest(&order.target.to_string_lossy());
        assert_eq!(cleared(&sharing, &order).await, Cleared::Removed { branch: "shepherd/test".into() });
        std::fs::write(dir.join("state/worktrees-cleared/wt"), format!("--detach\n{commit}\n")).unwrap();
        assert_eq!(made_again(&sharing, &order).await, [Step::Begin("shepherd/wt".into()), Step::Done(Ok(()))]);
        assert_eq!(git_in(&order.target, &["symbolic-ref", "--short", "HEAD"]), "shepherd/wt");
        assert_eq!(git_in(&order.target, &["rev-parse", "HEAD"]), git_in(&order.root, &["rev-parse", "main"]));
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
