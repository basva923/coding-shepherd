//! Git helpers: running git, the worktrees of a repository and the folder
//! picker. (Diffs are in [`crate::diff`], making a session's own worktree in
//! [`crate::worktree`].) Everything shells out to the `git` binary and never
//! mutates the repository except for explicit worktree add/remove.

use shepherd_protocol::{DirEntry, DirListing, WorktreeInfo};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// A git command in `cwd`, set up so that it neither waits for anything nor
/// runs anything.
pub(crate) fn command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        // The repository's own configuration is not trusted to run programs
        // for us: no file-system monitor hook, no pager.
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never", "-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .args(args)
        .current_dir(cwd)
        // Never block on, or steal, the index lock an agent may be holding.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    command
}

/// Run git in `cwd`; `Ok(stdout)` when it exits with one of `ok_codes`.
pub(crate) async fn git(cwd: &Path, args: &[&str], ok_codes: &[i32]) -> Result<String, String> {
    let output = command(cwd, args).output().await.map_err(|e| format!("cannot run git: {e}"))?;
    if ok_codes.contains(&output.status.code().unwrap_or(-1)) {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

pub(crate) async fn git_line(cwd: &Path, args: &[&str]) -> Option<String> {
    git(cwd, args, &[0]).await.ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub async fn repo_root(cwd: &Path) -> Option<PathBuf> {
    git_line(cwd, &["rev-parse", "--show-toplevel"]).await.map(PathBuf::from)
}

pub async fn head_commit(cwd: &Path) -> Option<String> {
    git_line(cwd, &["rev-parse", "HEAD"]).await
}

/// Where the current branch forked from the repository's default branch, or
/// last took it in. The default branch is there twice, as the remote had it
/// last and as it is here, and either can have what the other does not: then
/// there are two such commits.
pub(crate) async fn branch_base(cwd: &Path) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(remote_head) = git_line(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await {
        candidates.push(remote_head);
    }
    for name in ["origin/main", "origin/master", "main", "master"] {
        candidates.push(name.to_owned());
    }
    let head = head_commit(cwd).await;
    for candidate in candidates {
        let Some(base) = git_line(cwd, &["merge-base", "HEAD", &candidate]).await else { continue };
        if let Some(local) = candidate.strip_prefix("origin/")
            && let Some(other) = git_line(cwd, &["merge-base", "HEAD", &format!("refs/heads/{local}")]).await
            // With all of HEAD in it, it is this branch itself or has it merged.
            && Some(&other) != head.as_ref()
            && let Some(both) = git_line(cwd, &["merge-base", "--independent", &base, &other]).await
        {
            return both.lines().map(str::to_owned).collect();
        }
        return vec![base];
    }
    Vec::new()
}

/// Remove a worktree created by [`crate::worktree`], with whatever is in it.
/// The branch is kept so no committed work is lost.
pub async fn remove_worktree(repo: &Path, target: &Path) -> Result<(), String> {
    let target_text = target.to_string_lossy().into_owned();
    git(repo, &["worktree", "remove", "--force", &target_text], &[0]).await.map(drop)
}

/// Most worktrees listed for one repository.
const MAX_WORKTREES: usize = 500;

/// What `git worktree list --porcelain` says: a block of lines per worktree.
/// A bare repository has no files to show, and neither has a worktree whose
/// folder is gone.
fn parse_worktrees(listed: &str) -> Vec<WorktreeInfo> {
    let mut found = Vec::new();
    for block in listed.split("\n\n") {
        let mut tree = WorktreeInfo::default();
        let mut usable = true;
        for line in block.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "worktree" => tree.path = value.to_owned(),
                "HEAD" => tree.head = value.chars().take(7).collect(),
                "branch" => tree.branch = value.strip_prefix("refs/heads/").unwrap_or(value).to_owned(),
                "bare" | "prunable" => usable = false,
                _ => {}
            }
        }
        if usable && Path::new(&tree.path).is_absolute() && found.len() < MAX_WORKTREES {
            found.push(tree);
        }
    }
    found
}

async fn listed_worktrees(cwd: &Path) -> Vec<WorktreeInfo> {
    git(cwd, &["worktree", "list", "--porcelain"], &[0]).await.map(|listed| parse_worktrees(&listed)).unwrap_or_default()
}

/// The working copies of the repository `cwd` is in — its main checkout and
/// its linked worktrees — with the one `cwd` is in first. Empty outside a
/// repository.
pub async fn worktrees(cwd: &Path) -> Vec<WorktreeInfo> {
    let mut found = listed_worktrees(cwd).await;
    let own = match repo_root(cwd).await {
        Some(root) => tokio::fs::canonicalize(root).await.ok(),
        None => None,
    };
    for tree in &mut found {
        tree.current = own.is_some() && tokio::fs::canonicalize(&tree.path).await.ok() == own;
    }
    found.sort_by_key(|tree| !tree.current);
    found
}

/// Where the repository itself is, which all its worktrees share.
async fn common_dir(cwd: &Path) -> Option<PathBuf> {
    let dir = git_line(cwd, &["rev-parse", "--git-common-dir"]).await?;
    tokio::fs::canonicalize(cwd.join(dir)).await.ok()
}

/// The folder of `wanted`, a worktree of the repository `cwd` is in.
///
/// `wanted` comes from a request and is trusted with nothing: it has to be,
/// to the letter, a worktree git lists for this repository. And as that list
/// is itself only what files under `.git` claim, the folder has to be of
/// this repository by its own account too — a repository cannot name a home
/// directory its worktree.
pub async fn worktree_dir(cwd: &Path, wanted: &str) -> Result<PathBuf, String> {
    const REFUSED: &str = "that is not a worktree of this session's repository";
    if !listed_worktrees(cwd).await.iter().any(|tree| tree.path == wanted) {
        return Err(REFUSED.into());
    }
    let dir = PathBuf::from(wanted);
    let (ours, theirs) = tokio::join!(common_dir(cwd), common_dir(&dir));
    if ours.is_none() || ours != theirs {
        return Err(REFUSED.into());
    }
    Ok(dir)
}

/// Sub-directories of `path` for the folder picker. Hidden directories are
/// skipped. An empty path means the home directory.
pub async fn list_dir(path: &str, home: &str) -> Result<DirListing, String> {
    let path = if path.trim().is_empty() { home } else { path };
    let dir = tokio::fs::canonicalize(expand_home(path, home)).await.map_err(|e| format!("{path}: {e}"))?;
    let mut reader = tokio::fs::read_dir(&dir).await.map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut dirs = Vec::new();
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        // Follow symlinks: a linked project directory is still a directory.
        let is_dir = tokio::fs::metadata(entry.path()).await.map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            let is_git = tokio::fs::try_exists(entry.path().join(".git")).await.unwrap_or(false);
            dirs.push(DirEntry { name, is_git });
        }
    }
    dirs.sort_by_key(|d| d.name.to_lowercase());
    Ok(DirListing {
        is_git: tokio::fs::try_exists(dir.join(".git")).await.unwrap_or(false),
        parent: dir.parent().map(|p| p.to_string_lossy().into_owned()),
        path: dir.to_string_lossy().into_owned(),
        dirs,
    })
}

/// Expand a leading `~` to the home directory.
pub fn expand_home(path: &str, home: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Path::new(home).join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_expansion() {
        assert_eq!(expand_home("~", "/home/u"), PathBuf::from("/home/u"));
        assert_eq!(expand_home("~/code", "/home/u"), PathBuf::from("/home/u/code"));
        assert_eq!(expand_home("~other", "/home/u"), PathBuf::from("~other"));
        assert_eq!(expand_home("/abs", "/home/u"), PathBuf::from("/abs"));
    }

    #[test]
    fn the_list_of_worktrees_is_read() {
        let listed = "worktree /code/shop\nHEAD 0123456789abcdef0123456789abcdef01234567\nbranch refs/heads/main\n\n\
            worktree /state/worktrees/shop-1\nHEAD 89abcdef0123456789abcdef0123456789abcdef\ndetached\nlocked\n\n\
            worktree /gone\nHEAD 89abcdef0123456789abcdef0123456789abcdef\nbranch refs/heads/old\nprunable gitdir file points to non-existent location\n\n\
            worktree relative\nHEAD 89abcdef0123456789abcdef0123456789abcdef\n\n";
        let tree = |path: &str, branch: &str, head: &str| WorktreeInfo { path: path.into(), branch: branch.into(), head: head.into(), current: false };
        assert_eq!(parse_worktrees(listed), vec![tree("/code/shop", "main", "0123456"), tree("/state/worktrees/shop-1", "", "89abcde")]);
        assert_eq!(parse_worktrees("worktree /srv/shop.git\nbare\n\n"), vec![]);
    }

    #[tokio::test]
    async fn only_a_worktree_of_the_repository_can_be_looked_in() {
        let dir = tokio::fs::canonicalize(std::env::temp_dir()).await.unwrap().join(format!("shepherd-git-trees-{}", shepherd_protocol::enc::random_b32(8)));
        let (repo, other, tree) = (dir.join("repo"), dir.join("other"), dir.join("tree"));
        let run = |cwd: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
                .args(args)
                .current_dir(cwd)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        for root in [&repo, &other] {
            std::fs::create_dir_all(root.join("src")).unwrap();
            run(root, &["init", "-q", "-b", "main"]);
            std::fs::write(root.join("a.txt"), "one\n").unwrap();
            run(root, &["add", "-A"]);
            run(root, &["commit", "-qm", "init"]);
        }
        run(&repo, &["worktree", "add", "-q", "-b", "feature", &tree.to_string_lossy()]);
        let (repo_text, tree_text) = (repo.to_string_lossy().into_owned(), tree.to_string_lossy().into_owned());

        // Seen from a folder inside the main checkout, and from the worktree.
        let seen: Vec<(String, String, bool)> = worktrees(&repo.join("src")).await.into_iter().map(|t| (t.path, t.branch, t.current)).collect();
        assert_eq!(seen, vec![(repo_text.clone(), "main".into(), true), (tree_text.clone(), "feature".into(), false)]);
        let seen: Vec<(String, bool)> = worktrees(&tree).await.into_iter().map(|t| (t.path, t.current)).collect();
        assert_eq!(seen, vec![(tree_text.clone(), true), (repo_text.clone(), false)]);
        assert!(worktrees(&dir).await.is_empty(), "not a repository");

        assert_eq!(worktree_dir(&repo, &tree_text).await, Ok(tree.clone()));
        assert_eq!(worktree_dir(&tree, &repo_text).await, Ok(repo.clone()));
        // Not listed: another repository, a folder inside a worktree, another spelling, anything else.
        for wanted in [other.to_string_lossy().as_ref(), &format!("{tree_text}/"), &format!("{repo_text}/src"), &format!("{repo_text}/../tree"), "/", "", ".."]
        {
            assert!(worktree_dir(&repo, wanted).await.is_err(), "{wanted}");
        }
        // Listed, but only because the repository says so: the folder is of another one.
        let claim = std::fs::read_dir(repo.join(".git/worktrees")).unwrap().next().unwrap().unwrap().path().join("gitdir");
        std::fs::write(&claim, format!("{}\n", other.join(".git").display())).unwrap();
        let other_text = other.to_string_lossy().into_owned();
        assert!(listed_worktrees(&repo).await.iter().any(|t| t.path == other_text), "git lists what the file claims");
        assert!(worktree_dir(&repo, &other_text).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn folders() {
        let dir = std::env::temp_dir().join(format!("shepherd-git-test-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success();
            assert!(ok, "git {args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&["add", "-A"]);
        run(&["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "init"]);
        let listing = list_dir(&dir.to_string_lossy(), "/").await.unwrap();
        assert!(listing.is_git && listing.dirs.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
