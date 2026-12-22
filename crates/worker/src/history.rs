//! Which commits were made in a working copy, and which came into it from
//! elsewhere: pulled, merged, rebased onto. The changes of a session are what
//! is there now compared with the history *without* what was committed here,
//! which is not the commit the session started from once anything came in.
//!
//! Git keeps no such thing in its commits — an author is no answer, as one
//! person's sessions all commit under one name — but every working copy has a
//! log of how its HEAD moved (the reflog), and that tells a commit made here
//! from one that arrived.

use crate::diff::output;
use crate::git::{command, git_line};
use shepherd_protocol::DiffCommit;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

/// Commits looked at, the newest ones. What lies beyond is taken to have been there.
const MAX_COMMITS: usize = 50_000;
/// Moves of HEAD looked at.
const MAX_MOVES: usize = 20_000;
/// Commits named in an answer.
const MAX_LISTED: usize = 500;
const MAX_SUBJECT: usize = 200;
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
/// Merges made to find what to compare with. A session that needs more is
/// compared with where it started.
const MAX_MERGES: usize = 50;
const TIME_LIMIT: Duration = Duration::from_secs(10);

/// Where a session started.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// The commit the working copy was at; `None` when there was none.
    pub head: Option<String>,
    /// Unix milliseconds; `None` for a session from before this was noted.
    pub at: Option<i64>,
}

/// What happened since a point in the history.
#[derive(Debug, Default)]
pub struct History {
    /// What to compare with to see what was changed here.
    pub base: String,
    /// The commit it started from, when `base` is no commit of this
    /// repository's history but made up of that one and what came in.
    pub composed: Option<String>,
    /// What came in could not be told apart, and shows as changes.
    pub mixed: bool,
    pub commits: Vec<DiffCommit>,
    pub total: u64,
    pub pulled: u64,
}

struct Commit {
    id: String,
    parents: Vec<String>,
    /// Who wrote it and when. This stays the same when a commit is rebased
    /// or picked, unlike its id.
    written: String,
    time: i64,
    committed: i64,
    author: String,
    subject: String,
}

/// The commits in `range` (arguments of `git log`), children before parents.
async fn commits(root: &Path, range: &[&str]) -> Result<Vec<Commit>, String> {
    let max = format!("--max-count={MAX_COMMITS}");
    let mut args =
        vec!["log", "-z", "--no-show-signature", "--encoding=UTF-8", "--date-order", &max, "--format=%H%x00%P%x00%an <%ae> %at%x00%at%x00%ct%x00%an%x00%s"];
    args.extend(range);
    args.push("--");
    let out = output(root, &args, MAX_OUTPUT).await?.ok_or("there are too many commits to list")?;
    let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let text = |field: &[u8]| String::from_utf8_lossy(field).into_owned();
    let number = |field: &[u8]| text(field).parse().unwrap_or(0);
    Ok(fields
        .as_chunks::<7>()
        .0
        .iter()
        .map(|f| Commit {
            id: text(f[0]),
            parents: text(f[1]).split_whitespace().map(str::to_owned).collect(),
            written: text(f[2]),
            time: number(f[3]),
            committed: number(f[4]),
            author: text(f[5]),
            subject: text(f[6]),
        })
        .collect())
}

/// What the reflog tells was committed in this working copy.
#[derive(Default)]
struct Made {
    /// [`Commit::written`] of the commits made here.
    written: HashSet<String>,
    /// Commits changed here (`--amend`) that were made elsewhere, and what
    /// they were before.
    amended: HashMap<String, String>,
    /// How far back it tells, in Unix seconds, when that is not to the start
    /// of the session. The end of time when there is no reflog.
    since: Option<i64>,
}

/// Whether a move of HEAD, by its message, was a commit made here. A commit
/// that is picked, rebased or applied from a patch is recognised by who wrote
/// it and when instead: it may be one of ours or not.
fn is_commit(message: &str) -> bool {
    let merged = (message.starts_with("merge") || message.starts_with("pull")) && message.contains("Merge made by");
    merged || message.starts_with("revert") || (message.starts_with("commit") && !message.starts_with("commit (cherry-pick)"))
}

impl Made {
    /// `start` is when the session started, and `existed` whether the
    /// repository had commits then: if so, its log should reach that far.
    async fn read(root: &Path, start: Option<i64>, existed: bool) -> Made {
        let mut made = Made::default();
        let mut oldest = i64::MAX;
        // The branch has a log too. A worktree that was cleared away and made
        // again lost its own, but not that of its branch.
        let branch = git_line(root, &["symbolic-ref", "--quiet", "HEAD"]).await;
        for name in ["HEAD"].into_iter().chain(branch.as_deref()) {
            let max = format!("--max-count={MAX_MOVES}");
            let args =
                ["log", "-g", "-z", "--no-show-signature", "--encoding=UTF-8", "--date=unix", &max, "--format=%H%x00%gd%x00%an <%ae> %at%x00%gs", name, "--"];
            // Without a log there is nothing to read; that is not an error.
            let Ok(Some(out)) = output(root, &args, MAX_OUTPUT).await else { continue };
            let fields: Vec<_> = out.split(|b| *b == 0).map(String::from_utf8_lossy).collect();
            // What HEAD was at before the move: the commit, and who wrote it when.
            let mut before: Option<(&str, &str)> = None;
            for entry in fields.as_chunks::<4>().0.iter().rev() {
                let [id, moved, written, message] = [&*entry[0], &*entry[1], &*entry[2], &*entry[3]];
                let time = moved.rsplit_once('{').and_then(|(_, time)| time.trim_end_matches('}').parse().ok()).unwrap_or(0);
                oldest = oldest.min(time);
                let old = before.replace((id, written));
                if start.is_some_and(|start| time < start) || !is_commit(message) {
                    continue;
                }
                match old.filter(|(_, by)| message.starts_with("commit (amend)") && !made.written.contains(*by)) {
                    Some((old, _)) => {
                        let first = made.amended.get(old).map_or(old, String::as_str).to_owned();
                        made.amended.insert(id.to_owned(), first);
                    }
                    None => drop(made.written.insert(written.to_owned())),
                }
            }
        }
        made.since = (existed && (oldest == i64::MAX || start.is_some_and(|start| oldest > start))).then_some(oldest);
        made
    }

    /// Whether `commit` was made here. What the log does not reach back to
    /// is taken to be: nothing says otherwise.
    fn has(&self, commit: &Commit) -> bool {
        self.written.contains(&commit.written) || self.amended.contains_key(&commit.id) || self.since.is_some_and(|since| commit.committed < since)
    }
}

/// Makes the merges that no commit is: what the history would be without
/// some of its commits. They are written to the repository as objects nothing
/// refers to, which git clears away in time; no branch, index or file changes.
struct Merger<'a> {
    root: &'a Path,
    /// The tree without files, which is what the first commit is compared with.
    empty: String,
    /// Settings that keep the repository's own merge drivers from being run.
    settings: Vec<(String, String)>,
    left: usize,
    /// The commits that were made for this.
    composed: HashSet<String>,
}

impl<'a> Merger<'a> {
    async fn new(root: &'a Path) -> Result<Merger<'a>, String> {
        let empty = empty_tree(root).await?;
        // A repository can name programs that merge its files. `false` fails,
        // which makes that file a conflict.
        let drivers =
            output(root, &["config", "--name-only", "-z", "--get-regexp", r"^merge\..*\.driver$"], 1024 * 1024).await.ok().flatten().unwrap_or_default();
        let mut settings: Vec<(String, String)> =
            drivers.split(|b| *b == 0).filter(|name| !name.is_empty()).map(|name| (String::from_utf8_lossy(name).into_owned(), "false".to_owned())).collect();
        settings.push(("merge.renormalize".into(), "false".into()));
        Ok(Merger { root, empty, settings, left: MAX_MERGES, composed: HashSet::new() })
    }

    async fn run(&self, args: &[&str], codes: &[i32]) -> Result<String, String> {
        let mut git = command(self.root, args);
        git.env("GIT_CONFIG_COUNT", self.settings.len().to_string());
        for (n, (key, value)) in self.settings.iter().enumerate() {
            git.env(format!("GIT_CONFIG_KEY_{n}"), key).env(format!("GIT_CONFIG_VALUE_{n}"), value);
        }
        // The same merge is the same object, however often it is made.
        for who in ["AUTHOR", "COMMITTER"] {
            git.env(format!("GIT_{who}_NAME"), "shepherd").env(format!("GIT_{who}_EMAIL"), "shepherd@localhost").env(format!("GIT_{who}_DATE"), "@0 +0000");
        }
        let done = git.kill_on_drop(true).output().await.map_err(|e| format!("cannot run git: {e}"))?;
        if !done.status.code().is_some_and(|code| codes.contains(&code)) {
            return Err(String::from_utf8_lossy(&done.stderr).trim().to_owned());
        }
        Ok(String::from_utf8_lossy(&done.stdout).lines().next().unwrap_or_default().trim().to_owned())
    }

    async fn commit(&mut self, tree: &str, parents: &[&str]) -> Result<String, String> {
        let tree = format!("{tree}^{{tree}}");
        let mut args = vec!["commit-tree", &tree, "-m", "shepherd: for comparison only"];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        let id = self.run(&args, &[0]).await?;
        self.composed.insert(id.clone());
        Ok(id)
    }

    /// The tree of `ours` and `theirs` merged. Where they conflict it has both,
    /// marked, so that how a conflict was resolved shows as a change.
    async fn tree(&mut self, ours: &str, theirs: &str) -> Result<String, String> {
        self.left = self.left.checked_sub(1).ok_or("too much was merged")?;
        self.run(&["merge-tree", "--write-tree", "--name-only", "--no-messages", "--allow-unrelated-histories", ours, theirs], &[0, 1]).await
    }

    /// Two histories together: one of the two when it has the other in it.
    async fn join(&mut self, ours: String, theirs: String) -> Result<String, String> {
        if ours == theirs || theirs == self.empty {
            return Ok(ours);
        }
        if ours == self.empty {
            return Ok(theirs);
        }
        for (old, new) in [(&ours, &theirs), (&theirs, &ours)] {
            if self.run(&["merge-base", "--is-ancestor", old, new], &[0]).await.is_ok() {
                return Ok(new.clone());
            }
        }
        let tree = self.tree(&ours, &theirs).await?;
        self.commit(&tree, &[&ours, &theirs]).await
    }

    /// `commit` with everything between `without` and `with` undone.
    async fn undo(&mut self, commit: &str, with: &str, without: &str) -> Result<String, String> {
        // A merge whose one side goes back, with `with` as what both come from.
        let from = self.commit(with, &[]).await?;
        let (back, on) = (self.commit(without, &[&from]).await?, self.commit(commit, &[&from]).await?);
        let tree = self.tree(&back, &on).await?;
        self.commit(&tree, &[commit]).await
    }
}

/// The id of the tree without files, in the repository's kind of hash.
async fn empty_tree(root: &Path) -> Result<String, String> {
    git_line(root, &["hash-object", "-t", "tree", "--stdin"]).await.ok_or_else(|| "git could not be asked".into())
}

/// The commits made here that `from` has in its history, without those that
/// others of them have.
fn latest_made(graph: &[Commit], index: &HashMap<&str, usize>, made: &[bool], from: usize) -> Vec<usize> {
    let parents = |at: usize| graph[at].parents.iter().filter_map(|parent| index.get(parent.as_str()).copied());
    let (mut found, mut seen, mut todo) = (Vec::new(), HashSet::new(), vec![from]);
    while let Some(at) = todo.pop() {
        if !seen.insert(at) {
            continue;
        }
        if made[at] { found.push(at) } else { todo.extend(parents(at)) }
    }
    let (mut below, mut todo): (HashSet<usize>, Vec<usize>) = (HashSet::new(), found.iter().flat_map(|at| parents(*at)).collect());
    while let Some(at) = todo.pop() {
        if below.insert(at) {
            todo.extend(parents(at));
        }
    }
    found.retain(|at| !below.contains(at));
    found.sort_unstable();
    found
}

/// The history that ends in `tips` without the commits made here.
///
/// For a commit with nothing of ours before it, that is the commit itself. For
/// one of ours it is that of its parent; for a merge, that of its sides
/// together. What came in on top of ours (after it was pushed, say) has ours
/// taken out of it again.
///
/// Also tells whether that is a commit made up for this.
async fn without_made(root: &Path, graph: &[Commit], made: &[bool], amended: &HashMap<String, String>, tips: &[String]) -> Result<(String, bool), String> {
    let index: HashMap<&str, usize> = graph.iter().enumerate().map(|(n, commit)| (commit.id.as_str(), n)).collect();
    let mut merger = Merger::new(root).await?;
    // Parents come after their children.
    let mut mixed = made.to_vec();
    for at in (0..graph.len()).rev() {
        mixed[at] |= graph[at].parents.iter().any(|parent| index.get(parent.as_str()).is_some_and(|parent| mixed[*parent]));
    }
    let is_mixed = |id: &str| index.get(id).is_some_and(|at| mixed[*at]);
    // What has to be known of each: first what for, then what it is.
    let mut needs: HashMap<usize, Vec<String>> = HashMap::new();
    let mut wanted: HashSet<&str> = tips.iter().map(String::as_str).collect();
    for (at, commit) in graph.iter().enumerate() {
        if !mixed[at] || !wanted.contains(commit.id.as_str()) {
            continue;
        }
        let of = if !made[at] {
            latest_made(graph, &index, made, at).into_iter().map(|at| &graph[at].id).collect()
        } else {
            match amended.get(&commit.id) {
                Some(before) if !commit.parents.iter().any(|parent| is_mixed(parent)) => vec![before],
                _ => commit.parents.iter().collect::<Vec<_>>(),
            }
        };
        wanted.extend(of.iter().map(|id| id.as_str()));
        needs.insert(at, of.into_iter().cloned().collect());
    }
    let mut known: HashMap<String, String> = HashMap::new();
    let find = |known: &HashMap<String, String>, id: &str| known.get(id).cloned().unwrap_or_else(|| id.to_owned());
    for at in (0..graph.len()).rev() {
        let Some(of) = needs.get(&at) else { continue };
        let mut result = if made[at] { merger.empty.clone() } else { graph[at].id.clone() };
        for id in of {
            let without = find(&known, id);
            result = if made[at] { merger.join(result, without).await? } else { merger.undo(&result, id, &without).await? };
        }
        known.insert(graph[at].id.clone(), result);
    }
    let mut result = merger.empty.clone();
    for tip in tips {
        result = merger.join(result, find(&known, tip)).await?;
    }
    let composed = merger.composed.contains(&result);
    Ok((result, composed))
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The commits to name in an answer: those made here before any other, and
/// each kind with the newest first.
fn listed(graph: &[Commit], made: &[bool]) -> Vec<DiffCommit> {
    let of = |ours: bool| graph.iter().zip(made).filter(move |(_, made)| **made == ours);
    of(true)
        .chain(of(false))
        .take(MAX_LISTED)
        .map(|(commit, made)| DiffCommit {
            id: commit.id.clone(),
            subject: cut(&commit.subject, MAX_SUBJECT),
            author: cut(&commit.author, MAX_SUBJECT),
            time: commit.time.saturating_mul(1000),
            pulled: !made,
            merge: commit.parents.len() > 1,
        })
        .collect()
}

/// What happened in a working copy since `start`. `None` when it has no commits.
pub async fn since_start(root: &Path, start: &Start) -> Result<Option<History>, String> {
    let commit = async |name: &str| git_line(root, &["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]).await;
    let Some(head) = commit("HEAD").await else { return Ok(None) };
    let from = match &start.head {
        Some(from) => commit(from).await,
        None => None,
    };
    // A merge that is not finished: what it brings in is in the files already.
    let tips: Vec<String> = [head].into_iter().chain(commit("MERGE_HEAD").await).collect();
    let mut history = History::default();
    let work = async {
        let not = from.as_ref().map(|from| format!("^{from}"));
        let range: Vec<&str> = tips.iter().map(String::as_str).chain(not.as_deref()).collect();
        let graph = commits(root, &range).await?;
        let log = Made::read(root, start.at.map(|at| at.div_euclid(1000)), from.is_some()).await;
        let made: Vec<bool> = graph.iter().map(|commit| log.has(commit)).collect();
        history.commits = listed(&graph, &made);
        history.total = graph.len() as u64;
        history.pulled = made.iter().filter(|made| !**made).count() as u64;
        without_made(root, &graph, &made, &log.amended, &tips).await
    };
    match tokio::time::timeout(TIME_LIMIT, work).await.unwrap_or_else(|_| Err("git took too long to list the commits".into())) {
        Ok((base, composed)) => (history.base, history.composed) = (base, from.filter(|_| composed)),
        // A git before 2.38 cannot merge without a working copy, for one.
        Err(e) => {
            (history.base, history.mixed, history.pulled) = (from.ok_or(e)?, true, 0);
            history.commits.iter_mut().for_each(|commit| commit.pulled = false);
        }
    }
    Ok(Some(history))
}

/// What HEAD has that `bases` (see [`crate::git::branch_base`]) do not, all
/// of it the branch's. `None` without a base.
pub async fn since_fork(root: &Path, bases: &[String]) -> Result<Option<History>, String> {
    let Some(first) = bases.first() else { return Ok(None) };
    let not: Vec<String> = bases.iter().map(|base| format!("^{base}")).collect();
    let graph = commits(root, &["HEAD"].into_iter().chain(not.iter().map(String::as_str)).collect::<Vec<_>>()).await?;
    let mut history = History { base: first.clone(), commits: listed(&graph, &vec![true; graph.len()]), total: graph.len() as u64, ..Default::default() };
    if bases.len() > 1 {
        match join_all(root, bases).await {
            Ok(base) => (history.base, history.composed) = (base, Some(first.clone())),
            Err(_) => history.mixed = true,
        }
    }
    Ok(Some(history))
}

/// The histories of some commits together.
async fn join_all(root: &Path, commits: &[String]) -> Result<String, String> {
    let mut merger = Merger::new(root).await?;
    let work = async {
        let mut result = merger.empty.clone();
        for commit in commits {
            result = merger.join(result, commit.clone()).await?;
        }
        Ok(result)
    };
    tokio::time::timeout(TIME_LIMIT, work).await.map_err(|_| "git took too long to merge")?
}

/// What a commit is compared with to see what it changed: the one before it.
/// For a merge it is its sides merged once more, so that only what the merge
/// itself changed shows, and not everything it brought in.
pub async fn before(root: &Path, commit: &str) -> Result<String, String> {
    let parents = git_line(root, &["log", "-1", "--no-show-signature", "--format=%P", commit, "--"]).await.unwrap_or_default();
    let parents: Vec<String> = parents.split_whitespace().map(str::to_owned).collect();
    match &parents[..] {
        [] => empty_tree(root).await,
        [only] => Ok(only.clone()),
        [first, ..] => Ok(join_all(root, &parents).await.unwrap_or_else(|_| first.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff;
    use shepherd_protocol::{DiffMode, DiffResult, PatchRequest};
    use std::path::PathBuf;

    /// A repository on a server, a colleague's clone, and the one the session works in.
    struct Team(PathBuf);

    impl Drop for Team {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

    impl Team {
        fn new() -> Team {
            let team = Team(std::env::temp_dir().join(format!("shepherd-history-test-{}", shepherd_protocol::enc::random_b32(8))));
            std::fs::create_dir_all(&team.0).unwrap();
            team.run("", &["init", "-q", "--bare", "-b", "main", "server"]);
            team.run("", &["clone", "-q", "server", "there"]);
            team.run("there", &["checkout", "-q", "-B", "main"]);
            team.commit("there", "both.txt", LINES);
            team.run("there", &["push", "-q", "origin", "main"]);
            team.run("", &["clone", "-q", "server", "here"]);
            team
        }

        fn at(&self, place: &str) -> PathBuf {
            self.0.join(place)
        }

        fn try_run(&self, place: &str, args: &[&str]) -> (bool, String) {
            let done = std::process::Command::new("git")
                .args(["-c", &format!("user.name={place}"), "-c", &format!("user.email={place}@example.com"), "-c", "advice.detachedHead=false"])
                .args(args)
                .env("GIT_EDITOR", "true")
                .current_dir(self.at(place))
                .output()
                .unwrap();
            (done.status.success(), String::from_utf8_lossy(&done.stdout).trim().to_owned() + &String::from_utf8_lossy(&done.stderr))
        }

        fn run(&self, place: &str, args: &[&str]) -> String {
            let (ok, said) = self.try_run(place, args);
            assert!(ok, "git {args:?} in {place}: {said}");
            said
        }

        fn write(&self, place: &str, file: &str, content: &str) {
            std::fs::write(self.at(place).join(file), content).unwrap();
        }

        fn commit(&self, place: &str, file: &str, content: &str) {
            self.write(place, file, content);
            self.run(place, &["add", "-A"]);
            self.run(place, &["commit", "-qm", &format!("{file} by {place}")]);
        }

        /// The colleague commits and pushes to main.
        fn upstream(&self, file: &str, content: &str) {
            self.run("there", &["pull", "-q", "--no-rebase", "origin", "main"]);
            self.commit("there", file, content);
            self.run("there", &["push", "-q", "origin", "HEAD:main"]);
        }

        async fn start(&self) -> Start {
            Start { head: crate::git::head_commit(&self.at("here")).await, at: Some(shepherd_protocol::now_ms()) }
        }

        async fn session(&self, start: &Start) -> DiffResult {
            let found = diff::list(&self.at("here"), DiffMode::Session, start, None).await;
            assert_eq!(found.error, None);
            found
        }

        /// All changed lines of the session: `file +line`, `file -line`.
        async fn lines(&self, found: &DiffResult) -> Vec<String> {
            if found.files.is_empty() {
                return Vec::new();
            }
            let wanted = found.files.iter().map(|f| PatchRequest { path: f.path.clone(), old_path: f.old_path.clone(), untracked: f.untracked, offset: 0 });
            let patches = diff::patches(&self.at("here"), found.base_id.as_deref().unwrap(), found.commit.as_deref(), wanted.collect()).await.unwrap();
            let mut lines = Vec::new();
            for patch in patches {
                assert_eq!(patch.error, None);
                let changed = patch.patch.lines().filter(|l| (l.starts_with('+') && !l.starts_with("+++")) || (l.starts_with('-') && !l.starts_with("---")));
                lines.extend(changed.map(|line| format!("{} {line}", patch.path)));
            }
            lines
        }

        async fn changed(&self, start: &Start) -> Vec<String> {
            self.lines(&self.session(start).await).await
        }
    }

    fn names(found: &DiffResult, pulled: bool) -> Vec<&str> {
        found.commits.iter().filter(|c| c.pulled == pulled).map(|c| c.subject.as_str()).collect()
    }

    #[tokio::test]
    async fn what_is_pulled_is_not_a_change_of_the_session() {
        let team = Team::new();
        let start = team.start().await;
        team.upstream("theirs.txt", "a\nb\n");
        team.run("here", &["pull", "-q", "--ff-only"]);
        let found = team.session(&start).await;
        assert_eq!((found.total_files, found.total_commits, found.pulled_commits), (0, 1, 1));

        // Before and after, committed or not, and merged with what came later.
        team.commit("here", "mine.txt", "x\n");
        team.upstream("both.txt", &LINES.replace("1\n", "one\n"));
        team.run("here", &["pull", "-q", "--no-rebase"]);
        team.commit("here", "both.txt", &LINES.replace("1\n", "one\n").replace("9\n", "nine\n"));
        team.write("here", "new.txt", "n\n");
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["both.txt -9", "both.txt +nine", "mine.txt +x", "new.txt +n"]);
        assert_eq!(names(&found, true), ["both.txt by there", "theirs.txt by there"]);
        assert_eq!(names(&found, false).len(), 3, "two commits and the merge: {:?}", found.commits);
        assert_eq!(found.commits.iter().map(|c| c.merge).collect::<Vec<_>>(), [false, true, false, false, false]);
        // It is compared with a commit there is, and is called by its name.
        assert!(!found.base.contains(' '), "{}", found.base);
    }

    #[tokio::test]
    async fn work_that_is_rebased_stays_the_sessions() {
        let team = Team::new();
        let start = team.start().await;
        team.commit("here", "mine.txt", "x\n");
        team.commit("here", "more.txt", "y\n");
        team.upstream("theirs.txt", "a\n");
        team.run("here", &["pull", "-q", "--rebase"]);
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["mine.txt +x", "more.txt +y"]);
        assert_eq!((names(&found, false).len(), names(&found, true).len()), (2, 1));
        // Made into one, and changed afterwards.
        team.run("here", &["reset", "-q", "--soft", "origin/main"]);
        team.run("here", &["commit", "-qm", "squashed"]);
        team.write("here", "mine.txt", "z\n");
        team.run("here", &["commit", "-qa", "--amend", "--reset-author", "-m", "again"]);
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["mine.txt +z", "more.txt +y"]);
        assert_eq!(names(&found, false), ["again"]);
        // Thrown away: nothing is left.
        team.run("here", &["reset", "-q", "--hard", "origin/main"]);
        assert!(team.changed(&start).await.is_empty());
    }

    #[tokio::test]
    async fn a_branch_with_earlier_work_takes_in_the_main_branch() {
        let team = Team::new();
        team.run("here", &["checkout", "-qb", "feature"]);
        team.commit("here", "earlier.txt", "e\n");
        // The next second: what was committed before is not the session's.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let start = team.start().await;
        team.commit("here", "mine.txt", "x\n");
        team.upstream("both.txt", &LINES.replace("1\n", "one\n"));
        team.run("here", &["fetch", "-q"]);
        team.run("here", &["merge", "-q", "origin/main", "-m", "take in main"]);
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["mine.txt +x"], "neither what was there nor what came in");
        assert!(found.base.ends_with(" and what was pulled in"), "{}", found.base);
        assert_eq!(team.session(&start).await.base_id, found.base_id, "the same comparison, the same id");

        // Rebased instead: the earlier commit is a new one, but not of the session.
        team.run("here", &["reset", "-q", "--hard", "HEAD^1"]);
        team.run("here", &["rebase", "-q", "origin/main"]);
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["mine.txt +x"]);
        assert_eq!(names(&found, true), ["earlier.txt by here", "both.txt by there"]);
        // An earlier commit that is amended: only what was added to it.
        team.run("here", &["checkout", "-qB", "feature", start.head.as_deref().unwrap()]);
        team.write("here", "earlier.txt", "e\nf\n");
        team.run("here", &["commit", "-qa", "--amend", "--no-edit"]);
        team.write("here", "earlier.txt", "e\nf\ng\n");
        team.run("here", &["commit", "-qa", "--amend", "--no-edit"]);
        assert_eq!(team.changed(&start).await, ["earlier.txt +f", "earlier.txt +g"]);
    }

    #[tokio::test]
    async fn what_came_in_on_top_of_pushed_work_is_left_out() {
        let team = Team::new();
        let start = team.start().await;
        team.commit("here", "both.txt", &LINES.replace("5\n", "five\n"));
        team.run("here", &["push", "-q", "origin", "main"]);
        team.upstream("theirs.txt", "a\n");
        team.upstream("both.txt", &LINES.replace("5\n", "five\n").replace("1\n", "one\n"));
        team.run("here", &["pull", "-q", "--ff-only"]);
        team.commit("here", "mine.txt", "x\n");
        assert_eq!(team.changed(&start).await, ["both.txt -5", "both.txt +five", "mine.txt +x"]);
        // Merged through a pull request: the merge commit is the server's.
        team.run("here", &["checkout", "-qb", "topic"]);
        team.commit("here", "topic.txt", "t\n");
        team.run("here", &["push", "-q", "origin", "topic"]);
        team.run("there", &["pull", "-q", "--no-rebase", "origin", "main"]);
        team.run("there", &["fetch", "-q"]);
        team.run("there", &["merge", "-q", "--no-ff", "origin/topic", "-m", "Merge pull request"]);
        team.run("there", &["push", "-q", "origin", "main"]);
        team.run("here", &["checkout", "-q", "main"]);
        team.run("here", &["pull", "-q", "--ff-only"]);
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["both.txt -5", "both.txt +five", "mine.txt +x", "topic.txt +t"]);
        assert_eq!(names(&found, true)[0], "Merge pull request");
    }

    #[tokio::test]
    async fn how_a_conflict_is_resolved_is_a_change() {
        let team = Team::new();
        let start = team.start().await;
        team.commit("here", "both.txt", &LINES.replace("5\n", "mine\n"));
        team.upstream("both.txt", &LINES.replace("5\n", "theirs\n"));
        team.upstream("theirs.txt", "a\n");
        assert!(!team.try_run("here", &["pull", "-q", "--no-rebase"]).0, "it conflicts");
        // While the merge is not finished, what it brings in is not a change either.
        let found = team.session(&start).await;
        assert_eq!(found.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["both.txt"]);
        team.commit("here", "both.txt", &LINES.replace("5\n", "agreed\n"));
        let found = team.session(&start).await;
        assert_eq!(team.lines(&found).await, ["both.txt -theirs", "both.txt +agreed"]);
        // And the merge itself is that resolution, not all it brought in.
        let merge = found.commits.iter().find(|c| c.merge).unwrap();
        let shown = diff::list(&team.at("here"), DiffMode::Session, &start, Some(&merge.id)).await;
        let lines = team.lines(&shown).await;
        assert!(
            lines.contains(&"both.txt +agreed".into()) && lines.contains(&"both.txt -theirs".into()) && lines.contains(&"both.txt -mine".into()),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| line.starts_with("both.txt")), "{lines:?}");
    }

    #[tokio::test]
    async fn every_commit_can_be_looked_at_alone() {
        let team = Team::new();
        let start = team.start().await;
        team.commit("here", "a.txt", "a\n");
        team.run("here", &["mv", "a.txt", "b.txt"]);
        team.commit("here", "c.txt", "c\n");
        team.write("here", "c.txt", "uncommitted\n");
        let found = team.session(&start).await;
        assert_eq!(
            found.commits.iter().map(|c| (c.subject.as_str(), c.author.as_str(), c.pulled)).collect::<Vec<_>>(),
            [("c.txt by here", "here", false), ("a.txt by here", "here", false)]
        );
        let here = team.at("here");
        let last = diff::list(&here, DiffMode::Session, &start, Some(&found.commits[0].id)).await;
        assert_eq!((last.commit.as_ref(), &last.commits), (Some(&found.commits[0].id), &found.commits));
        assert_eq!(last.files.iter().map(|f| (f.status.as_str(), f.path.as_str())).collect::<Vec<_>>(), [("R", "b.txt"), ("A", "c.txt")]);
        assert_eq!(team.lines(&last).await, ["c.txt +c"], "as it was committed, not as it is now");
        // Its files as they were in it, on both sides.
        let read =
            async |commit: &str, path: &str| diff::blob(&here, Some(commit), path, 0, 100).await.map(|c| shepherd_protocol::enc::unb64(&c.data).unwrap());
        assert_eq!(read(&last.files[1].version, "c.txt").await.unwrap(), b"c\n");
        assert_eq!(read(last.base_id.as_deref().unwrap(), "a.txt").await.unwrap(), b"a\n");
        // The branch lists its commits as well; uncommitted work has none.
        assert_eq!(diff::list(&here, DiffMode::Branch, &start, None).await.commits.len(), 2);
        assert!(diff::list(&here, DiffMode::Worktree, &start, None).await.commits.is_empty());
        // The very first commit has none before it.
        let first = team.run("here", &["rev-list", "--max-parents=0", "HEAD"]);
        assert_eq!(diff::list(&here, DiffMode::Session, &start, Some(&first)).await.added, 9);
        // Only a commit, by its id.
        let tree = team.run("here", &["rev-parse", "HEAD^{tree}"]);
        for wrong in ["HEAD", "", "--output=/tmp/x", &tree, &"0".repeat(40)] {
            assert!(diff::list(&here, DiffMode::Session, &start, Some(wrong)).await.error.is_some(), "{wrong}");
        }
        let wanted = |untracked| vec![PatchRequest { path: "c.txt".into(), untracked, ..Default::default() }];
        let base = last.base_id.as_deref().unwrap();
        assert!(diff::patches(&here, base, Some("HEAD"), wanted(false)).await.is_err());
        assert!(diff::patches(&here, base, last.commit.as_deref(), wanted(true)).await.is_err());
    }

    #[tokio::test]
    async fn a_repository_that_was_empty_or_not_there_at_the_start() {
        let team = Team::new();
        team.run("", &["init", "-q", "-b", "main", "fresh"]);
        std::fs::rename(team.at("here"), team.at("cloned")).unwrap();
        std::fs::rename(team.at("fresh"), team.at("here")).unwrap();
        let start = team.start().await;
        assert_eq!(start.head, None);
        assert_eq!(team.session(&start).await.base_id.as_deref(), Some(""));
        team.commit("here", "first.txt", "1\n");
        assert_eq!(team.changed(&start).await, ["first.txt +1"]);
        // Cloned by the session: what was in it is not its work.
        std::fs::remove_dir_all(team.at("here")).unwrap();
        std::fs::rename(team.at("cloned"), team.at("here")).unwrap();
        team.commit("here", "mine.txt", "x\n");
        assert_eq!(team.changed(&start).await, ["mine.txt +x"]);
    }

    #[tokio::test]
    async fn without_a_log_everything_since_the_start_is_the_sessions() {
        let team = Team::new();
        let start = team.start().await;
        team.commit("here", "mine.txt", "x\n");
        std::fs::remove_dir_all(team.at("here").join(".git/logs")).unwrap();
        let found = team.session(&start).await;
        assert_eq!((team.lines(&found).await, found.pulled_commits), (vec!["mine.txt +x".to_owned()], 0));
        // A start that is no longer there: what the log tells still holds.
        team.commit("here", "more.txt", "y\n");
        let gone = Start { head: Some("1".repeat(40)), at: start.at };
        assert!(team.session(&gone).await.total_files > 0);
    }

    #[tokio::test]
    async fn comparing_changes_no_branch_and_runs_nothing_of_the_repository() {
        let team = Team::new();
        team.run("here", &["checkout", "-qb", "feature"]);
        team.commit("here", ".gitattributes", "both.txt merge=evil\n");
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let start = team.start().await;
        team.commit("here", "both.txt", &LINES.replace("9\n", "nine\n"));
        team.upstream("both.txt", &LINES.replace("1\n", "one\n"));
        team.run("here", &["fetch", "-q"]);
        team.run("here", &["merge", "-q", "origin/main", "-m", "take in main"]);
        let ran = team.0.join("ran");
        team.run("here", &["config", "merge.evil.driver", &format!("touch '{}'", ran.display())]);
        let state = |team: &Team| (team.run("here", &["for-each-ref"]), team.run("here", &["status", "--porcelain"]), team.run("here", &["reflog"]));
        let before = state(&team);
        let found = team.session(&start).await;
        assert!(found.base.contains("pulled in"), "it took a merge: {}", found.base);
        let merge = found.commits.iter().find(|c| c.merge).unwrap();
        assert_eq!(diff::list(&team.at("here"), DiffMode::Session, &start, Some(&merge.id)).await.error, None);
        assert!(!ran.exists(), "the repository's merge driver was run");
        assert_eq!(state(&team), before);
    }

    #[tokio::test]
    async fn the_branch_starts_where_it_last_met_the_main_branch() {
        let team = Team::new();
        let here = team.at("here");
        let branch = async || {
            let found = diff::list(&here, DiffMode::Branch, &Start::default(), None).await;
            (team.lines(&found).await, found.commits.len())
        };
        // Main moved on here and was not pushed: it is not the branch's work.
        team.commit("here", "main.txt", "m\n");
        assert_eq!(branch().await, (vec!["main.txt +m".to_owned()], 1), "main itself is compared with the remote's");
        team.run("here", &["checkout", "-qb", "feature"]);
        team.commit("here", "mine.txt", "x\n");
        assert_eq!(branch().await, (vec!["mine.txt +x".to_owned()], 1));
        // The remote's main is ahead, and is merged.
        team.upstream("theirs.txt", "a\n");
        team.run("here", &["fetch", "-q"]);
        team.run("here", &["merge", "-q", "origin/main", "-m", "take in main"]);
        assert_eq!(branch().await, (vec!["mine.txt +x".to_owned()], 2), "neither what was not pushed nor what was not merged here");
    }

    #[tokio::test]
    async fn a_long_history_is_listed_in_part() {
        let team = Team::new();
        let start = team.start().await;
        let mut stream = String::from("reset refs/heads/main\nfrom refs/remotes/origin/main\n\n");
        for n in 0..3000 {
            stream += &format!("commit refs/heads/main\ncommitter there <there@example.com> {} +0000\ndata 3\nc{:02}\n\n", 1_600_000_000 + n, n % 100);
        }
        std::fs::write(team.at("there").join("stream"), stream).unwrap();
        let input = std::fs::File::open(team.at("there").join("stream")).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["fast-import", "--quiet", "--force"])
                .stdin(input)
                .current_dir(team.at("there"))
                .status()
                .unwrap()
                .success()
        );
        team.run("there", &["push", "-q", "origin", "main"]);
        team.commit("here", "mine.txt", "x\n");
        team.run("here", &["pull", "-q", "--no-rebase"]);
        let started = std::time::Instant::now();
        let found = team.session(&start).await;
        assert_eq!((found.commits.len(), found.total_commits, found.pulled_commits), (MAX_LISTED, 3002, 3000));
        assert_eq!(found.commits.iter().filter(|c| !c.pulled).count(), 2, "ours are all there");
        assert_eq!(team.lines(&found).await, ["mine.txt +x"]);
        assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    }
}
