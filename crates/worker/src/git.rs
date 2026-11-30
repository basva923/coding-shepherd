//! Git helpers: diffs for the UI, per-session worktrees and the folder
//! picker. Everything shells out to the `git` binary and never mutates the
//! repository except for explicit worktree add/remove.

use shepherd_protocol::{DiffFile, DiffMode, DiffResult, DirEntry, DirListing};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Patch text beyond this is cut off (the file list stays complete).
const MAX_PATCH: usize = 1024 * 1024;
/// Untracked files larger than this are listed but not inlined.
const MAX_UNTRACKED_FILE: u64 = 256 * 1024;
const MAX_UNTRACKED_FILES: usize = 200;

/// Run git in `cwd`; `Ok(stdout)` when it exits with one of `ok_codes`.
async fn git(cwd: &Path, args: &[&str], ok_codes: &[i32]) -> Result<String, String> {
    let output = Command::new("git")
        // The repository's own configuration is not trusted to run programs
        // for us: no file-system monitor hook, no pager.
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never", "-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .args(args)
        .current_dir(cwd)
        // Never block on, or steal, the index lock an agent may be holding.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run git: {e}"))?;
    if ok_codes.contains(&output.status.code().unwrap_or(-1)) {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

async fn git_line(cwd: &Path, args: &[&str]) -> Option<String> {
    git(cwd, args, &[0]).await.ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub async fn repo_root(cwd: &Path) -> Option<PathBuf> {
    git_line(cwd, &["rev-parse", "--show-toplevel"]).await.map(PathBuf::from)
}

pub async fn head_commit(cwd: &Path) -> Option<String> {
    git_line(cwd, &["rev-parse", "HEAD"]).await
}

/// The commit the current branch forked from the repository's default branch.
async fn branch_base(cwd: &Path) -> Option<String> {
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

/// Produce the diff of a working copy against the base selected by `mode`.
/// `start_head` is the commit the session started from.
pub async fn diff(cwd: &Path, mode: DiffMode, start_head: Option<&str>) -> DiffResult {
    let Some(root) = repo_root(cwd).await else {
        return DiffResult::default();
    };
    let mut result = DiffResult {
        is_git: true,
        root: root.to_string_lossy().into_owned(),
        branch: git_line(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap_or_default(),
        head: git_line(cwd, &["rev-parse", "--short", "HEAD"]).await.unwrap_or_default(),
        ..Default::default()
    };
    let base = match mode {
        DiffMode::Worktree => Some("HEAD".to_owned()),
        DiffMode::Session => start_head.map(str::to_owned),
        DiffMode::Branch => branch_base(cwd).await,
    };
    // A repository without commits has no HEAD to diff against.
    let base = match base {
        Some(base) if git_line(cwd, &["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")]).await.is_some() => base,
        _ => {
            result.base = "(no base commit)".into();
            String::new()
        }
    };

    let mut patch = String::new();
    if !base.is_empty() {
        result.base = git_line(cwd, &["rev-parse", "--short", &base]).await.unwrap_or_else(|| base.clone());
        match git(&root, &["diff", "--no-ext-diff", "--no-textconv", "--find-renames", &base, "--"], &[0]).await {
            Ok(text) => patch = text,
            Err(e) => patch = format!("git diff failed: {e}\n"),
        }
    }

    // Untracked files are part of "what changed" but invisible to `git diff`.
    if let Ok(list) = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"], &[0]).await {
        for (index, name) in list.split('\0').filter(|n| !n.is_empty()).enumerate() {
            if index >= MAX_UNTRACKED_FILES || patch.len() > MAX_PATCH {
                result.truncated = true;
                break;
            }
            let size = tokio::fs::metadata(root.join(name)).await.map(|m| m.len()).unwrap_or(0);
            if size > MAX_UNTRACKED_FILE {
                patch.push_str(&format!(
                    "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1 @@\n+[untracked file of {size} bytes not shown]\n"
                ));
                continue;
            }
            // `--no-index` exits with 1 when the files differ, which is the point.
            if let Ok(text) = git(&root, &["diff", "--no-ext-diff", "--no-textconv", "--no-index", "--", "/dev/null", name], &[0, 1]).await {
                patch.push_str(&text);
            }
        }
    }

    result.files = summarize(&patch);
    if patch.len() > MAX_PATCH {
        let mut cut = MAX_PATCH;
        while !patch.is_char_boundary(cut) {
            cut -= 1;
        }
        patch.truncate(cut);
        result.truncated = true;
    }
    result.patch = patch;
    result
}

/// Per-file status and line counts from unified diff text.
pub fn summarize(patch: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    let mut in_hunk = false;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // "a/old b/new": take the b/ side; fixed up by +++/rename lines.
            let path = rest.rsplit_once(" b/").map(|(_, b)| b).unwrap_or(rest).to_owned();
            files.push(DiffFile { path, status: "M".into(), added: 0, removed: 0 });
            in_hunk = false;
            continue;
        }
        let Some(file) = files.last_mut() else { continue };
        if line.starts_with("@@") {
            in_hunk = true;
        } else if !in_hunk {
            if line.starts_with("new file mode") {
                file.status = "A".into();
            } else if line.starts_with("deleted file mode") {
                file.status = "D".into();
            } else if let Some(to) = line.strip_prefix("rename to ") {
                file.status = "R".into();
                file.path = to.to_owned();
            } else if let Some(path) = line.strip_prefix("+++ b/") {
                file.path = path.to_owned();
            }
        } else if line.starts_with('+') {
            file.added += 1;
        } else if line.starts_with('-') {
            file.removed += 1;
        }
    }
    files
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
    fn summarizes_a_patch() {
        let patch = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,4 @@\n ctx\n-old\n+new\n+more\n--- not a header\ndiff --git a/new file.txt b/new file.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new file.txt\n@@ -0,0 +1 @@\n+hi\ndiff --git a/x b/y\nsimilarity index 90%\nrename from x\nrename to y\ndiff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        let files = summarize(patch);
        let view: Vec<(&str, &str, u32, u32)> = files.iter().map(|f| (f.path.as_str(), f.status.as_str(), f.added, f.removed)).collect();
        assert_eq!(view, vec![("src/a.rs", "M", 2, 2), ("new file.txt", "A", 1, 0), ("y", "R", 0, 0), ("gone", "D", 0, 1)]);
    }

    #[test]
    fn home_expansion() {
        assert_eq!(expand_home("~", "/home/u"), PathBuf::from("/home/u"));
        assert_eq!(expand_home("~/code", "/home/u"), PathBuf::from("/home/u/code"));
        assert_eq!(expand_home("~other", "/home/u"), PathBuf::from("~other"));
        assert_eq!(expand_home("/abs", "/home/u"), PathBuf::from("/abs"));
    }

    #[tokio::test]
    async fn diffs_a_real_repository() {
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
        let start = head_commit(&dir).await.unwrap();

        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        let d = diff(&dir, DiffMode::Worktree, None).await;
        assert!(d.is_git && d.branch == "main" && !d.truncated);
        let names: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, vec!["a.txt", "new.txt"]);
        assert_eq!(d.files[1].status, "A");
        assert!(d.patch.contains("+two") && d.patch.contains("+fresh"));

        // Commit: the worktree is clean again but the session diff still shows it.
        run(&["add", "-A"]);
        run(&["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "work"]);
        assert!(diff(&dir, DiffMode::Worktree, None).await.files.is_empty());
        assert_eq!(diff(&dir, DiffMode::Session, Some(&start)).await.files.len(), 2);

        // Worktree isolation.
        let target = dir.join("wt-out");
        let wt = add_worktree(&dir, &target, "shepherd/test", None).await.unwrap();
        assert!(wt.path.join("a.txt").exists());
        remove_worktree(&dir, &target).await.unwrap();
        assert!(!target.exists());

        assert!(!diff(std::path::Path::new("/"), DiffMode::Worktree, None).await.is_git);
        let listing = list_dir(&dir.to_string_lossy(), "/").await.unwrap();
        assert!(listing.is_git && listing.dirs.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
