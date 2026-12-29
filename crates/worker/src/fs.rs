//! File access for the UI's file browser and editor, confined to one
//! directory: a session's working copy.
//!
//! Every path arrives relative to that directory. It is rejected when it is
//! absolute, climbs with `..` or enters `.git`, and whatever it resolves to
//! (symbolic links included) must still be inside the directory. That keeps a
//! crafted request from reaching the rest of the machine; it is not meant to
//! contain the agent, which runs with the worker's own permissions anyway.

use shepherd_protocol::{FsChunk, FsEntry, FsListing, FsWritten, enc};
use std::path::{Component, Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Entries returned for one directory; more are reported as truncated.
const MAX_ENTRIES: usize = 2000;
/// Largest part of a file sent or accepted in one message.
pub const MAX_CHUNK: usize = 1024 * 1024;
/// Largest file that can be written through the API.
const MAX_UPLOAD: u64 = 256 * 1024 * 1024;

pub struct Root {
    /// Canonical path of the confining directory.
    root: PathBuf,
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Normalise a request path into safe relative components.
fn clean(relative: &str) -> Result<PathBuf, String> {
    if relative.contains('\0') {
        return Err("invalid path".into());
    }
    let mut out = PathBuf::new();
    for part in Path::new(relative).components() {
        match part {
            Component::Normal(name) if name == ".git" => return Err("the .git directory is not available here".into()),
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            _ => return Err("the path must be relative and stay inside the session's directory".into()),
        }
    }
    Ok(out)
}

impl Root {
    pub async fn open(dir: &Path) -> Result<Root, String> {
        let root = tokio::fs::canonicalize(dir).await.map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Root { root })
    }

    /// `path` (already resolved) is inside the root, and not inside its
    /// `.git` — also when a link was followed to get there.
    fn inside(&self, path: &Path) -> Result<(), String> {
        let Ok(rest) = path.strip_prefix(&self.root) else {
            return Err("that path leads outside the session's directory".into());
        };
        if rest.components().any(|part| part.as_os_str() == ".git") {
            return Err("the .git directory is not available here".into());
        }
        Ok(())
    }

    /// An existing file or directory, with links resolved.
    async fn existing(&self, relative: &str) -> Result<PathBuf, String> {
        let path = tokio::fs::canonicalize(self.root.join(clean(relative)?)).await.map_err(|e| format!("{relative}: {e}"))?;
        self.inside(&path)?;
        Ok(path)
    }

    /// Where a file that may not exist yet is written. Missing directories
    /// are created, but only below a directory that is really inside the root.
    async fn target(&self, relative: &str) -> Result<PathBuf, String> {
        let cleaned = clean(relative)?;
        let name = cleaned.file_name().ok_or("a file name is required")?.to_owned();
        let parent = self.root.join(cleaned.parent().unwrap_or(Path::new("")));
        let mut probe = parent.clone();
        while tokio::fs::symlink_metadata(&probe).await.is_err() {
            if !probe.pop() {
                return Err("invalid path".into());
            }
        }
        self.inside(&tokio::fs::canonicalize(&probe).await.map_err(|e| e.to_string())?)?;
        tokio::fs::create_dir_all(&parent).await.map_err(|e| format!("{}: {e}", parent.display()))?;
        let parent = tokio::fs::canonicalize(&parent).await.map_err(|e| e.to_string())?;
        self.inside(&parent)?;
        let path = parent.join(name);
        // Writing through a link changes what it points at, which must be inside too.
        match tokio::fs::canonicalize(&path).await {
            Ok(resolved) => {
                self.inside(&resolved)?;
                Ok(resolved)
            }
            Err(_) => Ok(path),
        }
    }

    pub async fn list(&self, relative: &str) -> Result<FsListing, String> {
        let dir = self.existing(relative).await?;
        let mut reader = tokio::fs::read_dir(&dir).await.map_err(|e| format!("{relative}: {e}"))?;
        let mut entries = Vec::new();
        let mut truncated = false;
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                truncated = true;
                break;
            }
            // Follow links so a linked directory can be opened; a dangling
            // link is listed as an empty file.
            let meta = tokio::fs::metadata(entry.path()).await.ok();
            entries.push(FsEntry {
                name,
                dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()).unwrap_or(0),
                mtime: meta.as_ref().map(mtime_ms).unwrap_or(0),
            });
        }
        entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
        let path = dir.strip_prefix(&self.root).unwrap_or(Path::new("")).to_string_lossy().into_owned();
        Ok(FsListing { path, entries, truncated })
    }

    pub async fn read(&self, relative: &str, offset: u64, len: u32) -> Result<FsChunk, String> {
        let path = self.existing(relative).await?;
        let mut file = tokio::fs::File::open(&path).await.map_err(|e| format!("{relative}: {e}"))?;
        let meta = file.metadata().await.map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err(format!("{relative} is not a file"));
        }
        let size = meta.len();
        let want = (len as usize).min(MAX_CHUNK).min(size.saturating_sub(offset) as usize);
        let mut data = vec![0u8; want];
        if want > 0 {
            file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| e.to_string())?;
            file.read_exact(&mut data).await.map_err(|e| format!("{relative}: {e}"))?;
        }
        Ok(FsChunk { data: enc::b64(&data), size, mtime: mtime_ms(&meta), eof: offset + want as u64 >= size })
    }

    /// Append one part of an upload to its staging file in `staging`; the
    /// last part moves the complete file into place in one step, so readers
    /// (and the agent) never see a half-written file.
    #[allow(clippy::too_many_arguments)]
    pub async fn write(
        &self,
        staging: &Path,
        relative: &str,
        upload_id: &str,
        offset: u64,
        data: &str,
        done: bool,
        expect_mtime: Option<i64>,
        create: bool,
    ) -> Result<FsWritten, String> {
        if upload_id.is_empty() || upload_id.len() > 64 || !upload_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("invalid upload id".into());
        }
        let bytes = enc::unb64(data).ok_or("malformed data")?;
        if bytes.len() > MAX_CHUNK * 2 || offset + bytes.len() as u64 > MAX_UPLOAD {
            return Err("the file is too large".into());
        }
        // Validate the destination before accepting any data.
        let dest = self.target(relative).await?;
        if tokio::fs::metadata(&dest).await.is_ok_and(|m| m.is_dir()) {
            return Err(format!("{relative} is a directory"));
        }
        if create {
            vacant(&dest, relative).await?;
        }

        tokio::fs::create_dir_all(staging).await.map_err(|e| e.to_string())?;
        let part = staging.join(upload_id);
        let mut file = if offset == 0 { tokio::fs::File::create(&part).await } else { tokio::fs::OpenOptions::new().append(true).open(&part).await }
            .map_err(|e| format!("upload: {e}"))?;
        let have = file.metadata().await.map_err(|e| e.to_string())?.len();
        if have != offset {
            return Err(format!("upload out of order (have {have} bytes, got offset {offset})"));
        }
        file.write_all(&bytes).await.map_err(|e| e.to_string())?;
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        let size = offset + bytes.len() as u64;
        if !done {
            return Ok(FsWritten { size, mtime: 0 });
        }

        let result = self.finish(&part, &dest, relative, expect_mtime).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result.map(|mtime| FsWritten { size, mtime })
    }

    async fn finish(&self, part: &Path, dest: &Path, relative: &str, expect_mtime: Option<i64>) -> Result<i64, String> {
        let existing = tokio::fs::metadata(dest).await.ok();
        // A file that is gone changed too: saving an edit must not bring it back.
        if expect_mtime.is_some() && expect_mtime != existing.as_ref().map(mtime_ms) {
            return Err(format!("{relative} changed on disk since it was opened"));
        }
        // An edited file keeps its permissions (think executable scripts).
        if let Some(meta) = existing.as_ref() {
            let _ = tokio::fs::set_permissions(part, meta.permissions()).await;
        }
        if tokio::fs::rename(part, dest).await.is_err() {
            // The staging area is on another filesystem (the usual case in a
            // dev container): copy next to the destination first, then
            // rename. The copy gets a name nobody can predict and must not
            // exist yet, so a link planted in the repository under a known
            // name can never make this write land somewhere else.
            copy_into_place(part, dest, existing.as_ref().map(|meta| meta.permissions())).await.map_err(|e| format!("{relative}: {e}"))?;
            let _ = tokio::fs::remove_file(part).await;
        }
        Ok(tokio::fs::metadata(dest).await.map(|m| mtime_ms(&m)).unwrap_or(0))
    }

    /// Something in the directory itself — a link, not what it points at —
    /// after checking that the directory it is in is inside the root.
    async fn entry(&self, relative: &str) -> Result<(PathBuf, std::fs::Metadata), String> {
        let cleaned = clean(relative)?;
        let name = cleaned.file_name().ok_or("a file name is required")?;
        let parent = tokio::fs::canonicalize(self.root.join(cleaned.parent().unwrap_or(Path::new("")))).await.map_err(|e| format!("{relative}: {e}"))?;
        self.inside(&parent)?;
        let path = parent.join(name);
        let meta = tokio::fs::symlink_metadata(&path).await.map_err(|e| format!("{relative}: {e}"))?;
        Ok((path, meta))
    }

    /// Delete a file, or with `recursive` a directory and everything in it.
    /// Links are removed, never followed. `recursive` is asked for apart, so
    /// that what was a file when it was looked at does not take a directory
    /// with it that has its name by now.
    pub async fn delete(&self, relative: &str, recursive: bool) -> Result<(), String> {
        let (path, meta) = self.entry(relative).await?;
        let done = match (meta.is_dir(), recursive) {
            (true, true) => tokio::fs::remove_dir_all(&path).await,
            (true, false) => return Err(format!("{relative} is a directory")),
            (false, _) => tokio::fs::remove_file(&path).await,
        };
        done.map_err(|e| format!("{relative}: {e}"))
    }

    /// Make a directory, and the ones it is in.
    pub async fn mkdir(&self, relative: &str) -> Result<(), String> {
        let path = self.target(relative).await?;
        vacant(&path, relative).await?;
        tokio::fs::create_dir(&path).await.map_err(|e| format!("{relative}: {e}"))
    }

    /// Rename or move a file or directory. What is there already stays.
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let (source, meta) = self.entry(from).await?;
        if meta.is_dir() && clean(to)?.starts_with(clean(from)?) {
            return Err("a directory cannot be moved into itself".into());
        }
        let dest = self.target(to).await?;
        // Where names differ by case only (macOS), `readme` is there already
        // when `README` gets that name: it is the same file.
        use std::os::unix::fs::MetadataExt;
        let same = |there: std::fs::Metadata| (there.dev(), there.ino()) == (meta.dev(), meta.ino());
        let recased = source != dest && source.to_string_lossy().to_lowercase() == dest.to_string_lossy().to_lowercase();
        if !(recased && tokio::fs::symlink_metadata(&dest).await.is_ok_and(same)) {
            vacant(&dest, to).await?;
        }
        tokio::fs::rename(&source, &dest).await.map_err(|e| format!("{to}: {e}"))
    }

    /// Copy one file, with its permissions.
    pub async fn copy(&self, from: &str, to: &str) -> Result<(), String> {
        // What a link points at is what is copied, so that has to be inside.
        let source = self.existing(from).await?;
        let meta = tokio::fs::metadata(&source).await.map_err(|e| format!("{from}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{from} is not a file"));
        }
        let dest = self.target(to).await?;
        vacant(&dest, to).await?;
        copy_into_place(&source, &dest, Some(meta.permissions())).await.map_err(|e| format!("{to}: {e}"))
    }
}

/// Nothing has this name yet, not even a link that leads nowhere.
async fn vacant(path: &Path, relative: &str) -> Result<(), String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Err(format!("{relative} already exists")),
        Err(_) => Ok(()),
    }
}

/// Put a copy of `part` at `dest` in one step: written to a new file next to
/// `dest` first, then renamed over it. The new file gets a name nobody can
/// predict and must not exist yet, so nothing in the directory — a link
/// under a guessable name, say — can redirect the write.
async fn copy_into_place(part: &Path, dest: &Path, permissions: Option<std::fs::Permissions>) -> std::io::Result<()> {
    let beside = dest.with_file_name(format!(".shepherd-{}.tmp", enc::random_b32(16).to_ascii_lowercase()));
    let copied = async {
        let mut from = tokio::fs::File::open(part).await?;
        let mut to = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&beside).await?;
        tokio::io::copy(&mut from, &mut to).await?;
        to.flush().await?;
        if let Some(permissions) = permissions {
            let _ = to.set_permissions(permissions).await;
        }
        Ok(())
    }
    .await;
    let moved = match copied {
        Ok(()) => tokio::fs::rename(&beside, dest).await,
        Err(e) => Err(e),
    };
    if moved.is_err() {
        let _ = tokio::fs::remove_file(&beside).await;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("shepherd-fs-test-{name}-{}", enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn a_link_in_the_folder_cannot_redirect_a_save_or_open_dot_git() {
        let dir = temp("links");
        let outside = temp("victim");
        std::fs::write(outside.join("bashrc"), "untouched").unwrap();
        std::fs::write(dir.join("setup.sh"), "old").unwrap();
        // What a hostile repository could ship: a link under the name a
        // temporary copy used to get, and a link into .git.
        std::os::unix::fs::symlink(outside.join("bashrc"), dir.join(".setup.sh.shepherd-tmp")).unwrap();
        std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        std::fs::write(dir.join(".git/config"), "[core]").unwrap();
        std::os::unix::fs::symlink(dir.join(".git"), dir.join("meta")).unwrap();

        // The path taken when the staging area is on another filesystem.
        let part = temp("staging").join("upload");
        std::fs::write(&part, "new content").unwrap();
        copy_into_place(&part, &dir.join("setup.sh"), None).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("setup.sh")).unwrap(), "new content");
        assert_eq!(std::fs::read_to_string(outside.join("bashrc")).unwrap(), "untouched");
        let leftovers: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(".shepherd-")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let root = Root::open(&dir).await.unwrap();
        for path in ["meta/config", "meta/hooks/pre-commit"] {
            assert!(root.read(path, 0, 10).await.is_err(), "read {path}");
            assert!(root.write(&temp("staging"), path, "u1", 0, &enc::b64(b"x"), true, None, false).await.is_err(), "write {path}");
        }
        assert!(root.list("meta").await.is_err());
        assert_eq!(std::fs::read_to_string(dir.join(".git/config")).unwrap(), "[core]");
        assert!(!dir.join(".git/hooks/pre-commit").exists());
    }

    #[test]
    fn paths_are_cleaned() {
        assert_eq!(clean("src/./main.rs").unwrap(), PathBuf::from("src/main.rs"));
        assert_eq!(clean("").unwrap(), PathBuf::new());
        for bad in ["/etc/passwd", "../x", "a/../../x", ".git/config", "a/.git/hooks/pre-commit", "a\0b"] {
            assert!(clean(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn lists_reads_writes_and_deletes_inside_the_root_only() {
        let dir = temp("root");
        let outside = temp("outside");
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("link.txt")).unwrap();
        let root = Root::open(&dir).await.unwrap();
        let staging = temp("staging");

        let listing = root.list("").await.unwrap();
        let names: Vec<(&str, bool)> = listing.entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        assert_eq!(names, vec![("escape", true), ("src", true), ("b.txt", false), ("link.txt", false)], "directories first, .git hidden");
        assert_eq!(root.list("src").await.unwrap().path, "src");

        // Reading in parts.
        let chunk = root.read("src/main.rs", 0, 5).await.unwrap();
        assert_eq!((enc::unb64(&chunk.data).unwrap(), chunk.size, chunk.eof), (b"fn ma".to_vec(), 13, false));
        let chunk = root.read("src/main.rs", 5, 100).await.unwrap();
        assert_eq!((enc::unb64(&chunk.data).unwrap(), chunk.eof), (b"in() {}\n".to_vec(), true));

        // Nothing reaches outside: not by .., not through links.
        for path in ["../x", "escape/secret.txt", "link.txt", "/etc/hostname"] {
            assert!(root.read(path, 0, 10).await.is_err(), "read {path}");
        }
        assert!(root.list("escape").await.is_err());
        assert!(root.write(&staging, "escape/new.txt", "u1", 0, &enc::b64(b"x"), true, None, false).await.is_err());
        assert!(root.write(&staging, "link.txt", "u2", 0, &enc::b64(b"x"), true, None, false).await.is_err());
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "secret");
        assert!(!outside.join("new.txt").exists());

        // A new file in a new directory, sent in two parts.
        let first = root.write(&staging, "docs/notes/a.md", "up1", 0, &enc::b64(b"hello "), false, None, false).await.unwrap();
        assert_eq!((first.size, dir.join("docs/notes/a.md").exists()), (6, false));
        assert!(root.write(&staging, "docs/notes/a.md", "up1", 99, &enc::b64(b"x"), true, None, false).await.is_err(), "parts must be in order");
        root.write(&staging, "docs/notes/a.md", "up2", 0, &enc::b64(b"hello "), false, None, false).await.unwrap();
        let written = root.write(&staging, "docs/notes/a.md", "up2", 6, &enc::b64(b"world"), true, None, false).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("docs/notes/a.md")).unwrap(), "hello world");
        assert!(written.mtime > 0 && !staging.join("up2").exists());

        // Saving over a file that changed since it was read is refused.
        assert!(
            root.write(&staging, "docs/notes/a.md", "up3", 0, &enc::b64(b"mine"), true, Some(written.mtime + 5), false)
                .await
                .unwrap_err()
                .contains("changed on disk")
        );
        root.write(&staging, "docs/notes/a.md", "up4", 0, &enc::b64(b"mine"), true, Some(written.mtime), false).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("docs/notes/a.md")).unwrap(), "mine");

        // So is saving over one that was deleted since: it does not come back.
        let gone = root.write(&staging, "docs/notes/gone.md", "up5", 0, &enc::b64(b"mine"), true, Some(written.mtime), false).await;
        assert!(gone.unwrap_err().contains("changed on disk") && !dir.join("docs/notes/gone.md").exists());

        // Deleting: files only, and a link is removed, not its target.
        assert!(root.delete("src", false).await.is_err());
        assert!(root.delete("", true).await.is_err());
        root.delete("b.txt", false).await.unwrap();
        root.delete("link.txt", false).await.unwrap();
        assert!(!dir.join("b.txt").exists() && outside.join("secret.txt").exists());

        for d in [dir, outside, staging] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[tokio::test]
    async fn directories_are_made_moved_and_removed_and_nothing_is_overwritten() {
        let dir = temp("manage");
        let outside = temp("manage-outside");
        std::fs::write(outside.join("keep.txt"), "keep").unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("escape")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", dir.join("dangling")).unwrap();
        let root = Root::open(&dir).await.unwrap();

        root.mkdir("one/two").await.unwrap();
        assert!(dir.join("one/two").is_dir());
        for bad in ["one/two", "a.txt", "", "..", "../x", ".git/hooks2", "one/.git", "escape/new", "/tmp/x"] {
            assert!(root.mkdir(bad).await.is_err(), "mkdir {bad}");
        }

        // A new file does not empty one that is there.
        let staging = temp("manage-staging");
        assert!(root.write(&staging, "a.txt", "n1", 0, "", true, None, true).await.unwrap_err().contains("already exists"));
        root.write(&staging, "one/new.txt", "n2", 0, "", true, None, true).await.unwrap();

        root.rename("a.txt", "one/two/moved.txt").await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("one/two/moved.txt")).unwrap(), "a");
        for (from, to) in [
            ("b.txt", "one/two/moved.txt"),
            ("b.txt", "b.txt"),
            ("b.txt", "dangling"),
            ("b.txt", ".git/config"),
            ("b.txt", "escape/b.txt"),
            ("b.txt", "../b.txt"),
            ("escape/keep.txt", "mine.txt"),
            ("one", "one/two/one"),
            ("", "all"),
            (".git", "git"),
            ("nope", "yes"),
        ] {
            assert!(root.rename(from, to).await.is_err(), "rename {from} to {to}");
        }
        root.rename("one", "uno").await.unwrap();
        assert!(dir.join("uno/two/moved.txt").exists() && dir.join("b.txt").exists());

        root.copy("b.txt", "uno/b.txt").await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("uno/b.txt")).unwrap(), "b");
        for (from, to) in [("b.txt", "uno/b.txt"), ("uno", "due"), ("escape/keep.txt", "mine.txt"), ("b.txt", "escape/b.txt")] {
            assert!(root.copy(from, to).await.is_err(), "copy {from} to {to}");
        }

        // A link in a removed directory is removed, not followed.
        std::os::unix::fs::symlink(&outside, dir.join("uno/out")).unwrap();
        root.delete("uno", true).await.unwrap();
        assert!(!dir.join("uno").exists());
        root.delete("escape", true).await.unwrap();
        for bad in ["", ".", ".git", ".."] {
            assert!(root.delete(bad, true).await.is_err(), "delete {bad:?}");
        }
        assert!(outside.join("keep.txt").exists() && dir.join(".git").exists());
        for d in [dir, outside, staging] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }
}
