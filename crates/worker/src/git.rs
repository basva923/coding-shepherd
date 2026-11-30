//! Git helpers: running git, per-session worktrees and the folder
//! picker. (Diffs are in [`crate::diff`].) Everything shells out to the `git` binary and never mutates the
//! repository except for explicit worktree add/remove.

use shepherd_protocol::{DirEntry, DirListing};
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
async fn git(cwd: &Path, args: &[&str], ok_codes: &[i32]) -> Result<String, String> {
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

/// The commit the current branch forked from the repository's default branch.
pub(crate) async fn branch_base(cwd: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(remote_head) = git_line(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await {
        candidates.push(remote_head);
    }
    for name in ["origin/main", "origin/master", "main", "master"] {
        candidates.push(name.to_owned());
    }
    for candidate in candidates {
        if let Some(base) = git_line(cwd, &["merge-base", "HEAD", &candidate]).await {
            return Some(base);
        }
    }
    None
}

/// Where a session's isolated checkout lives.
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

/// Create a worktree of the repository containing `cwd` on a new branch.
pub async fn add_worktree(cwd: &Path, target: &Path, branch: &str, base: Option<&str>) -> Result<Worktree, String> {
    let root = repo_root(cwd).await.ok_or_else(|| format!("{} is not inside a git repository", cwd.display()))?;
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| e.to_string())?;
    }
    let target_text = target.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "add", "-b", branch, target_text.as_str()];
    if let Some(base) = base.filter(|b| !b.is_empty()) {
        args.push(base);
    }
    git(&root, &args, &[0]).await.map_err(|e| format!("git worktree add failed: {e}"))?;
    Ok(Worktree { path: target.to_owned(), branch: branch.to_owned() })
}

/// Remove a worktree created by [`add_worktree`]. The branch is kept so no
/// committed work is lost.
pub async fn remove_worktree(repo: &Path, target: &Path) -> Result<(), String> {
    let target_text = target.to_string_lossy().into_owned();
    git(repo, &["worktree", "remove", "--force", &target_text], &[0]).await.map(drop)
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

    #[tokio::test]
    async fn worktrees_and_folders() {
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
        // Worktree isolation.
        let target = dir.join("wt-out");
        let wt = add_worktree(&dir, &target, "shepherd/test", None).await.unwrap();
        assert!(wt.path.join("a.txt").exists());
        remove_worktree(&dir, &target).await.unwrap();
        assert!(!target.exists());

        let listing = list_dir(&dir.to_string_lossy(), "/").await.unwrap();
        assert!(listing.is_git && listing.dirs.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
