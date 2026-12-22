//! What changed in a working copy, or in one commit, in two steps: a list of files that is
//! cheap however much changed, and the changes in the files somebody looks
//! at. Nothing here holds more than a part of a patch in memory, so the size
//! of a diff only shows in the list.

use crate::git::{branch_base, command, git_line, repo_root};
use crate::history::{self, History, Start};
use futures_util::{StreamExt, stream};
use shepherd_protocol::{DiffFile, DiffMode, DiffResult, FilePatch, FsChunk, PatchRequest, enc};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::Semaphore;

/// Files listed. The totals cover all of them.
const MAX_FILES: usize = 20_000;
/// The paths listed, together: what they weigh in a message is bounded too.
const MAX_LISTED_BYTES: usize = 2 * 1024 * 1024;
/// What git may print for a list.
const MAX_LIST_OUTPUT: u64 = 128 * 1024 * 1024;
/// Untracked files are read to count their lines: up to this much each, and
/// up to this much in all.
const MAX_COUNTED_FILE: u64 = 64 * 1024 * 1024;
const MAX_COUNTED: u64 = 512 * 1024 * 1024;
/// Patch text in one answer. JSON can make it six times as big, which still
/// fits the largest message the server takes.
const MAX_PATCHES: usize = 1024 * 1024;
/// A longer line is cut short.
const MAX_LINE: usize = 4096;
/// Files whose changes can be asked for at once.
const MAX_REQUEST: usize = 100;
const MAX_PATH: usize = 4096;
const TIME_LIMIT: Duration = Duration::from_secs(40);
/// A file larger than this is not handed out whole (see [`blob`]): it is no
/// picture anybody looks at in a diff.
const MAX_BLOB: u64 = 32 * 1024 * 1024;
/// Git processes that make diffs at the same time on this worker.
static RUNNING: Semaphore = Semaphore::const_new(8);

/// `git diff` whose output does not depend on anybody's configuration.
const DIFF: [&str; 14] = [
    "-c",
    "diff.suppressBlankEmpty=false",
    "--literal-pathspecs",
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--find-renames",
    // Beyond this many files, only exact renames are found.
    "-l1000",
    "-U3",
    "--inter-hunk-context=0",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--submodule=short",
    "--no-relative",
];

fn diff_args<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    DIFF.iter().copied().chain(rest.iter().copied()).collect()
}

/// Run git and read at most `max` bytes of what it prints; `None` in place of
/// the output when there was more.
pub(crate) async fn output(cwd: &Path, args: &[&str], max: u64) -> Result<Option<Vec<u8>>, String> {
    let _permit = RUNNING.acquire().await.map_err(|e| e.to_string())?;
    let mut child = command(cwd, args).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| format!("cannot run git: {e}"))?;
    let (stdout, stderr) = (child.stdout.take().ok_or("no output")?, child.stderr.take().ok_or("no output")?);
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    // Both are read to their end, so that git never waits for us.
    let said = tokio::spawn(async move {
        let _ = stderr.take(4096).read_to_end(&mut errors).await;
        errors
    });
    stdout.take(max + 1).read_to_end(&mut out).await.map_err(|e| e.to_string())?;
    if out.len() as u64 > max {
        return Ok(None); // git is killed as `child` is dropped
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(Some(out));
    }
    Err(String::from_utf8_lossy(&said.await.unwrap_or_default()).trim().to_owned())
}

/// One entry of `git diff --raw -z`.
struct Raw {
    status: u8,
    old_path: Option<String>,
    path: String,
}

/// The `--raw` entries at the start of `output` and what follows them. Paths
/// are as they are, not quoted, because of `-z`.
fn raw_entries(output: &[u8]) -> (Vec<Raw>, &[u8]) {
    let mut entries = Vec::new();
    let mut rest = output;
    let field = |rest: &mut &[u8]| -> Option<String> {
        let end = rest.iter().position(|b| *b == 0)?;
        let text = String::from_utf8_lossy(&rest[..end]).into_owned();
        *rest = &rest[end + 1..];
        Some(text)
    };
    while rest.first() == Some(&b':') {
        let Some(meta) = field(&mut rest) else { break };
        let status = meta.rsplit(' ').next().and_then(|s| s.bytes().next()).unwrap_or(b'M');
        let Some(first) = field(&mut rest) else { break };
        // Renames (and copies) name where they came from first.
        let (old_path, path) = if matches!(status, b'R' | b'C') {
            let Some(path) = field(&mut rest) else { break };
            (Some(first), path)
        } else {
            (None, first)
        };
        entries.push(Raw { status, old_path, path });
    }
    (entries, rest)
}

/// Lines added and removed per path, from `git diff --numstat -z`; `None` for
/// binary files.
fn numstat(output: &[u8]) -> HashMap<String, Option<(u32, u32)>> {
    let mut counts = HashMap::new();
    let mut fields = output.split(|b| *b == 0).map(String::from_utf8_lossy);
    while let Some(entry) = fields.next() {
        let mut columns = entry.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (columns.next(), columns.next(), columns.next()) else { continue };
        let count = added.parse().ok().zip(removed.parse().ok());
        let path = if path.is_empty() {
            // A rename: the old path and the new one follow.
            fields.next();
            fields.next().unwrap_or_default().into_owned()
        } else {
            path.to_owned()
        };
        counts.insert(path, count);
    }
    counts
}

/// Names the state a file is in: in `commit`, where it never changes, or in
/// the working copy.
fn version(root: &Path, commit: Option<&str>, path: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    if let Some(commit) = commit {
        return commit.to_owned();
    }
    match std::fs::symlink_metadata(root.join(path)) {
        Ok(meta) => format!("{:x}-{:x}-{:x}-{:x}", meta.size(), meta.mtime(), meta.mtime_nsec(), meta.mode()),
        Err(_) => "-".into(),
    }
}

/// The lines of an untracked file; `None` when it is binary, or too large to
/// read. `budget` is what may still be read in all.
fn count_lines(path: &Path, budget: &mut u64) -> Option<u32> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return Some(1); // git shows where it points to
    }
    if !meta.is_file() || meta.len() > MAX_COUNTED_FILE || meta.len() > *budget {
        return None;
    }
    *budget -= meta.len();
    // It may be growing: never read more than was there.
    let mut file = std::fs::File::open(path).ok()?.take(meta.len());
    let mut buffer = [0u8; 64 * 1024];
    let (mut lines, mut first, mut last) = (0u32, true, b'\n');
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        let part = &buffer[..read];
        // What git goes by to call a file binary.
        if std::mem::take(&mut first) && part[..read.min(8000)].contains(&0) {
            return None;
        }
        lines += part.iter().filter(|b| **b == b'\n').count() as u32;
        last = part[read - 1];
    }
    Some(lines + u32::from(last != b'\n'))
}

/// The files that differ between a working copy and the base selected by
/// `mode`, or those that `only` changed: one of the commits in between.
pub async fn list(cwd: &Path, mode: DiffMode, start: &Start, only: Option<&str>) -> DiffResult {
    let Some(root) = repo_root(cwd).await else {
        return DiffResult::default();
    };
    let mut result = DiffResult {
        is_git: true,
        root: root.to_string_lossy().into_owned(),
        branch: git_line(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap_or_default(),
        head: git_line(cwd, &["rev-parse", "--short", "HEAD"]).await.unwrap_or_default(),
        base: "(no base commit)".into(),
        ..Default::default()
    };
    // A repository without commits has nothing to compare with. The base is
    // pinned to a commit: what is fetched later fits what is listed now.
    let since = async {
        match mode {
            DiffMode::Worktree => {
                Ok(git_line(cwd, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).await.map(|base| History { base, ..Default::default() }))
            }
            DiffMode::Session => history::since_start(&root, start).await,
            DiffMode::Branch => history::since_fork(&root, &branch_base(cwd).await).await,
        }
    };
    let mut since = match since.await {
        Ok(since) => since.unwrap_or_default(),
        Err(error) => return DiffResult { base_id: Some(String::new()), error: Some(error), ..result },
    };
    (result.commits, result.total_commits, result.pulled_commits) = (std::mem::take(&mut since.commits), since.total, since.pulled);
    if let Some(only) = only {
        result.commit = Some(only.to_owned());
        since = match before(&root, only).await {
            Ok(base) => History { base, ..Default::default() },
            Err(error) => return DiffResult { base_id: Some(String::new()), error: Some(error), ..result },
        };
    }
    if !since.base.is_empty() {
        result.base = name(&root, &since).await;
    }
    result.base_id = Some(since.base.clone());
    let tracked = async {
        if since.base.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let sides = [Some(since.base.as_str()), only, Some("--")];
        let args: Vec<&str> = ["--raw", "--numstat", "-z"].into_iter().chain(sides.into_iter().flatten()).collect();
        output(&root, &diff_args(&args), MAX_LIST_OUTPUT).await
    };
    // Untracked files are part of "what changed" but invisible to `git diff`.
    let untracked = async {
        match only {
            Some(_) => Ok(Some(Vec::new())),
            None => output(&root, &["ls-files", "--others", "--exclude-standard", "-z"], MAX_LIST_OUTPUT).await,
        }
    };
    let outputs = tokio::time::timeout(TIME_LIMIT, async { tokio::join!(tracked, untracked) }).await;
    let found = match outputs {
        Err(_) => Err("git took too long to list the changes".to_owned()),
        Ok((Err(e), _) | (_, Err(e))) => Err(format!("git could not list the changes: {e}")),
        Ok((Ok(None), _) | (_, Ok(None))) => Err("there are too many changed files to list".to_owned()),
        Ok((Ok(Some(tracked)), Ok(Some(untracked)))) => {
            let only = only.map(str::to_owned);
            tokio::task::spawn_blocking(move || collect(&root, only.as_deref(), &tracked, &untracked)).await.map_err(|e| e.to_string())
        }
    };
    match found {
        Ok(found) => DiffResult { total_files: found.total_files, added: found.added, removed: found.removed, files: found.files, ..result },
        Err(error) => DiffResult { error: Some(error), ..result },
    }
}

/// What the commit `only` is compared with, when it is a commit.
async fn before(root: &Path, only: &str) -> Result<String, String> {
    if !is_commit(only) {
        return Err("that is not a commit id".into());
    }
    if git_line(root, &["rev-parse", "--verify", "--quiet", &format!("{only}^{{commit}}")]).await.is_none() {
        return Err("this commit is no longer in the repository".into());
    }
    history::before(root, only).await
}

/// How to call what is compared with.
async fn name(root: &Path, since: &History) -> String {
    let short = async |id: &str| git_line(root, &["rev-parse", "--short", id]).await.unwrap_or_else(|| id.to_owned());
    match &since.composed {
        Some(from) => format!("{} and what was pulled in", short(from).await),
        None if since.mixed => format!("{}, which leaves what was pulled in among the changes", short(&since.base).await),
        None => short(&since.base).await,
    }
}

/// Put together what git listed: `--raw --numstat` and the untracked files.
fn collect(root: &Path, only: Option<&str>, tracked: &[u8], untracked: &[u8]) -> DiffResult {
    let mut result = DiffResult::default();
    let mut bytes = 0;
    let (entries, rest) = raw_entries(tracked);
    let counts = numstat(rest);
    let mut seen = HashSet::new();
    let mut add = |result: &mut DiffResult, mut file: DiffFile, count: &mut dyn FnMut() -> Option<(u32, u32)>| {
        result.total_files += 1;
        bytes += file.path.len() + file.old_path.as_ref().map_or(0, String::len);
        if result.files.len() >= MAX_FILES || bytes > MAX_LISTED_BYTES {
            return false;
        }
        let counted = count();
        (file.added, file.removed) = counted.unwrap_or_default();
        file.uncounted = counted.is_none();
        result.added += u64::from(file.added);
        result.removed += u64::from(file.removed);
        file.version = version(root, only, &file.path);
        result.files.push(file);
        true
    };
    for entry in entries {
        // A file in conflict is listed once more as unmerged.
        if !seen.insert(entry.path.clone()) {
            continue;
        }
        let counted = counts.get(&entry.path).copied().flatten();
        let file = DiffFile { status: char::from(entry.status).to_string(), path: entry.path, old_path: entry.old_path, ..Default::default() };
        if !add(&mut result, file, &mut || counted) {
            let (added, removed) = counted.unwrap_or_default();
            result.added += u64::from(added);
            result.removed += u64::from(removed);
        }
    }
    let mut budget = MAX_COUNTED;
    // A name that ends in a slash is another repository inside this one.
    for name in untracked.split(|b| *b == 0).filter(|name| !name.is_empty() && !name.ends_with(b"/")) {
        let path = String::from_utf8_lossy(name).into_owned();
        // Removed from the index but still there: listed already.
        if !seen.contains(&path) {
            let on_disk = root.join(&path);
            let file = DiffFile { path, status: "A".into(), untracked: true, ..Default::default() };
            add(&mut result, file, &mut || count_lines(&on_disk, &mut budget).map(|lines| (lines, 0)));
        }
    }
    result
}

/// Collects patch text line by line, cutting long lines short, up to
/// [`MAX_PATCHES`] bytes.
#[derive(Default)]
struct Page {
    text: Vec<u8>,
    /// How much of the output the whole lines in `text` took.
    consumed: u64,
    line: Vec<u8>,
    line_length: u64,
}

impl Page {
    /// Take as many whole lines as fit from `part`; `false` once the page is full.
    fn take(&mut self, mut part: &[u8]) -> bool {
        while !part.is_empty() {
            let newline = part.iter().position(|b| *b == b'\n');
            let end = newline.unwrap_or(part.len());
            let room = MAX_LINE - self.line.len();
            self.line.extend_from_slice(&part[..end.min(room)]);
            self.line_length += end as u64;
            if newline.is_none() {
                return true;
            }
            self.finish_line();
            self.consumed += 1;
            part = &part[end + 1..];
            if self.text.len() >= MAX_PATCHES {
                return false;
            }
        }
        true
    }

    fn finish_line(&mut self) {
        let cut = self.line_length - self.line.len() as u64;
        if cut > 0 {
            // Not in the middle of a character.
            while self.line.last().is_some_and(|b| b & 0xC0 == 0x80) {
                self.line.pop();
            }
            if self.line.last().is_some_and(|b| *b >= 0xC0) {
                self.line.pop();
            }
        }
        self.text.append(&mut self.line);
        if cut > 0 {
            self.text.extend_from_slice(format!(" … [{cut} more bytes in this line]").as_bytes());
        }
        self.text.push(b'\n');
        self.consumed += std::mem::take(&mut self.line_length);
    }

    fn into_text(mut self) -> String {
        if self.line_length > 0 {
            self.finish_line();
        }
        String::from_utf8_lossy(&self.text).into_owned()
    }
}

/// A page of patch text from `offset` on, and where the next one starts.
async fn read_page(mut reader: impl AsyncBufRead + Unpin, offset: u64) -> std::io::Result<(String, Option<u64>)> {
    let mut skip = offset;
    let mut page = Page::default();
    loop {
        let part = reader.fill_buf().await?;
        if part.is_empty() {
            return Ok((page.into_text(), None));
        }
        let skipped = skip.min(part.len() as u64) as usize;
        skip -= skipped as u64;
        let length = part.len();
        if !page.take(&part[skipped..]) {
            let next = offset + page.consumed;
            return Ok((page.into_text(), Some(next)));
        }
        reader.consume(length);
    }
}

/// What a patch is between: the commit `base`, and the commit `only` or the
/// working copy.
#[derive(Clone, Copy)]
struct Sides<'a> {
    base: &'a str,
    only: Option<&'a str>,
}

impl<'a> Sides<'a> {
    /// As arguments of `git diff`, up to where the paths begin.
    fn args(self) -> impl Iterator<Item = &'a str> {
        [self.base].into_iter().chain(self.only).chain(["--"])
    }
}

/// The changes in one file, from `offset` on.
async fn one(root: &Path, sides: Sides<'_>, file: &PatchRequest) -> FilePatch {
    let mut patch = FilePatch { path: file.path.clone(), version: version(root, sides.only, &file.path), ..Default::default() };
    // Asked to compare a link to a folder, `--no-index` looks inside the folder.
    if let Some(target) = file.untracked.then(|| std::fs::read_link(root.join(&file.path)).ok()).flatten() {
        let mut page = Page::default();
        page.take(target.to_string_lossy().replace('\n', "\\n").as_bytes());
        let path = &file.path;
        patch.patch = format!(
            "diff --git a/{path} b/{path}\nnew file mode 120000\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1 @@\n+{}\\ No newline at end of file\n",
            page.into_text()
        );
        return patch;
    }
    let args = if file.untracked {
        diff_args(&["--no-index", "--", "/dev/null", &file.path])
    } else {
        let old = file.old_path.as_deref().into_iter();
        diff_args(&[]).into_iter().chain(sides.args()).chain(old).chain([file.path.as_str()]).collect()
    };
    let work = async {
        let _permit = RUNNING.acquire().await.map_err(|e| e.to_string())?;
        let mut child = command(root, &args).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true).spawn().map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().ok_or("no output")?;
        let (text, next) = read_page(BufReader::with_capacity(64 * 1024, stdout), file.offset).await.map_err(|e| e.to_string())?;
        if next.is_none() {
            let status = child.wait().await.map_err(|e| e.to_string())?;
            // `--no-index` exits with 1 when the files differ, which is the point.
            if !status.success() && !(file.untracked && status.code() == Some(1)) {
                return Err("git could not show the changes in this file".to_owned());
            }
        }
        Ok((text, next))
    };
    match work.await {
        Ok((text, next)) => (patch.patch, patch.next) = (text, next),
        Err(e) => patch.error = Some(e),
    }
    patch
}

/// The changes in several tracked files with a single run of git, which
/// reads the index of a big repository only once. `None` when that does not
/// work out (they are too large together, say): then it takes one run each.
async fn together(root: &Path, sides: Sides<'_>, files: &[&PatchRequest]) -> Option<HashMap<String, FilePatch>> {
    let mut args = diff_args(&["--raw", "-p", "-z"]);
    args.extend(sides.args());
    for file in files {
        args.extend(file.old_path.as_deref());
        args.push(&file.path);
    }
    let versions: Vec<String> = files.iter().map(|file| version(root, sides.only, &file.path)).collect();
    let out = output(root, &args, MAX_PATCHES as u64).await.ok()??;
    let (entries, rest) = raw_entries(&out);
    // Patches come in the order of the entries, each starting with a line no
    // patch can have inside. They are matched by that order rather than by
    // the paths in them, which are ambiguous.
    let mut sections: Vec<Vec<u8>> = Vec::new();
    for line in rest.strip_prefix(b"\0").unwrap_or(rest).split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            sections.push(Vec::new());
        } else if line.starts_with(b"* Unmerged path ") {
            continue;
        }
        sections.last_mut()?.extend_from_slice(line);
    }
    let parts = |entry: &Raw| match entry.status {
        b'T' => 2, // the old type is removed, the new one added
        b'U' => 0,
        _ => 1,
    };
    if entries.iter().map(parts).sum::<usize>() != sections.len() {
        return None;
    }
    let mut sections = sections.into_iter();
    let mut texts: HashMap<String, Vec<u8>> = HashMap::new();
    for entry in &entries {
        for section in sections.by_ref().take(parts(entry)) {
            texts.entry(entry.path.clone()).or_default().extend(section);
        }
    }
    let patches = files.iter().zip(versions).map(|(file, version)| {
        let mut page = Page::default();
        page.take(texts.get(&file.path).map_or(&[][..], Vec::as_slice));
        (file.path.clone(), FilePatch { path: file.path.clone(), version, patch: page.into_text(), ..Default::default() })
    });
    Some(patches.collect())
}

/// A path as git lists it: something, of a length, without a NUL.
fn sound(path: &str) -> bool {
    !path.is_empty() && path.len() <= MAX_PATH && !path.contains('\0')
}

/// Only ever a commit id, never anything git could take for an option.
fn is_commit(base: &str) -> bool {
    matches!(base.len(), 40 | 64) && base.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Part of a file as it is on one side of a diff: in a commit, or in the
/// working copy. This is for the pictures in a diff,
/// which have no lines to show. A commit is read from git's objects as
/// they are — no filter of the repository runs — and the working copy is held
/// to the repository as the file browser is held to its folder.
pub async fn blob(cwd: &Path, commit: Option<&str>, path: &str, offset: u64, len: u32) -> Result<FsChunk, String> {
    if !sound(path) {
        return Err("invalid path".into());
    }
    let root = repo_root(cwd).await.ok_or("this is not a git repository")?;
    let too_large = |size: u64| format!("this file is too large to show here ({size} bytes)");
    let Some(commit) = commit else {
        let chunk = crate::fs::Root::open(&root).await?.read(path, offset, len).await?;
        return if chunk.size > MAX_BLOB { Err(too_large(chunk.size)) } else { Ok(chunk) };
    };
    if !is_commit(commit) {
        return Err("the commit to compare with is not a commit id".into());
    }
    // `<commit>:<path>` names the file in that commit: the path is taken as
    // it is, and can lead nowhere but into the commit's tree.
    let object = format!("{commit}:{path}");
    let work = async {
        let _permit = RUNNING.acquire().await.map_err(|e| e.to_string())?;
        let size: u64 =
            git_line(&root, &["cat-file", "-s", &object]).await.and_then(|size| size.parse().ok()).ok_or("this file is not in the commit compared with")?;
        if size > MAX_BLOB {
            return Err(too_large(size));
        }
        let want = u64::from(len).min(crate::fs::MAX_CHUNK as u64).min(size.saturating_sub(offset));
        let mut data = Vec::with_capacity(want as usize);
        if want > 0 {
            let mut child = command(&root, &["cat-file", "blob", &object])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| e.to_string())?;
            let mut stdout = child.stdout.take().ok_or("no output")?;
            tokio::io::copy(&mut (&mut stdout).take(offset), &mut tokio::io::sink()).await.map_err(|e| e.to_string())?;
            stdout.take(want).read_to_end(&mut data).await.map_err(|e| e.to_string())?;
            if data.len() as u64 != want {
                return Err("git could not read this file".into());
            }
        }
        Ok(FsChunk { data: enc::b64(&data), size, mtime: 0, eof: offset + want >= size })
    };
    tokio::time::timeout(TIME_LIMIT, work).await.map_err(|_| "git took too long to read this file")?
}

/// The changes in some files of a diff against the commit `base`, as many as
/// fit one answer: those in the working copy, or in the commit `only`.
pub async fn patches(cwd: &Path, base: &str, only: Option<&str>, files: Vec<PatchRequest>) -> Result<Vec<FilePatch>, String> {
    if files.is_empty() || files.len() > MAX_REQUEST || !files.iter().all(|f| sound(&f.path) && f.old_path.as_deref().is_none_or(sound)) {
        return Err(format!("name between 1 and {MAX_REQUEST} files"));
    }
    if !is_commit(base) && (!base.is_empty() || files.iter().any(|f| !f.untracked)) {
        return Err("the commit to compare with is not a commit id".into());
    }
    if only.is_some_and(|only| !is_commit(only) || files.iter().any(|f| f.untracked)) {
        return Err("that is not a file of a commit".into());
    }
    let sides = Sides { base, only };
    let root = repo_root(cwd).await.ok_or("this is not a git repository")?;
    let work = async {
        // Files git does not track are compared as plain files, so what may
        // be read that way is what git lists as such inside the repository.
        let untracked: Vec<&str> = files.iter().filter(|f| f.untracked).map(|f| f.path.as_str()).collect();
        let mut known = HashSet::new();
        if !untracked.is_empty() {
            let mut args = vec!["--literal-pathspecs", "ls-files", "--others", "--exclude-standard", "-z", "--"];
            args.extend(&untracked);
            let listed = output(&root, &args, MAX_LIST_OUTPUT).await?.unwrap_or_default();
            known = listed.split(|b| *b == 0).map(|name| String::from_utf8_lossy(name).into_owned()).collect();
        }
        let tracked: Vec<&PatchRequest> = files.iter().filter(|f| !f.untracked && f.offset == 0).collect();
        let ready = if tracked.len() > 1 { together(&root, sides, &tracked).await } else { None };
        let (root, ready, known) = (&root, &ready, &known);
        let mut runs: Vec<Pin<Box<dyn Future<Output = FilePatch> + Send + '_>>> = Vec::new();
        for file in &files {
            runs.push(Box::pin(async move {
                if file.untracked && !known.contains(&file.path) {
                    let gone = Some("this file is gone, or no longer untracked".to_owned());
                    return FilePatch { path: file.path.clone(), error: gone, ..Default::default() };
                }
                match ready.as_ref().and_then(|ready| ready.get(&file.path)).filter(|_| !file.untracked && file.offset == 0) {
                    Some(patch) => patch.clone(),
                    None => one(root, sides, file).await,
                }
            }));
        }
        let mut each = stream::iter(runs).buffered(4);
        let mut answer: Vec<FilePatch> = Vec::new();
        let mut size = 0;
        while let Some(patch) = each.next().await {
            size += patch.patch.len();
            if size > MAX_PATCHES && !answer.is_empty() {
                break;
            }
            answer.push(patch);
        }
        Ok(answer)
    };
    tokio::time::timeout(TIME_LIMIT, work).await.map_err(|_| "git took too long to show the changes")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::head_commit;
    use std::path::PathBuf;

    struct Repo(PathBuf);

    impl Repo {
        fn new() -> Repo {
            let dir = std::env::temp_dir().join(format!("shepherd-diff-test-{}", shepherd_protocol::enc::random_b32(8)));
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Repo(dir);
            repo.git(&["init", "-q", "-b", "main"]);
            repo
        }
        fn git(&self, args: &[&str]) {
            let identity = ["-c", "user.email=t@example.com", "-c", "user.name=t"];
            assert!(std::process::Command::new("git").args(identity).args(args).current_dir(&self.0).output().unwrap().status.success(), "git {args:?}");
        }
        fn write(&self, path: &str, content: impl AsRef<[u8]>) {
            std::fs::create_dir_all(self.0.join(path).parent().unwrap()).unwrap();
            std::fs::write(self.0.join(path), content).unwrap();
        }
        fn commit(&self) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-qm", "work"]);
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wanted(files: &[DiffFile]) -> Vec<PatchRequest> {
        files.iter().map(|f| PatchRequest { path: f.path.clone(), old_path: f.old_path.clone(), untracked: f.untracked, offset: 0 }).collect()
    }

    fn file<'a>(diff: &'a DiffResult, path: &str) -> &'a DiffFile {
        diff.files.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} is not listed"))
    }

    #[tokio::test]
    async fn lists_and_shows_what_changed() {
        let repo = Repo::new();
        repo.write("a.txt", "one\n");
        repo.commit();
        let start = head_commit(&repo.0).await.unwrap();
        repo.write("a.txt", "one\ntwo\n");
        repo.write("new.txt", "fresh\nlines");
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert!(d.is_git && d.branch == "main" && d.error.is_none());
        assert_eq!((d.total_files, d.added, d.removed), (2, 3, 0));
        assert_eq!((file(&d, "new.txt").status.as_str(), file(&d, "new.txt").added, file(&d, "new.txt").untracked), ("A", 2, true));
        let patches = patches(&repo.0, d.base_id.as_deref().unwrap(), None, wanted(&d.files)).await.unwrap();
        assert!(patches[0].patch.contains("\n+two\n") && patches[1].patch.contains("\n+fresh\n"), "{patches:?}");
        assert_eq!(patches[0].version, d.files[0].version);

        // Commit: the worktree is clean again but the session diff still shows it.
        repo.commit();
        assert!(list(&repo.0, DiffMode::Worktree, &Start::default(), None).await.files.is_empty());
        assert_eq!(list(&repo.0, DiffMode::Session, &Start { head: Some(start), at: None }, None).await.files.len(), 2);
        assert!(!list(Path::new("/"), DiffMode::Worktree, &Start::default(), None).await.is_git);
    }

    #[tokio::test]
    async fn every_kind_of_change_is_matched_to_its_file() {
        let repo = Repo::new();
        let odd = "we\"ird\tna me.txt";
        for (path, content) in [("typ", "t\n"), ("sp ace.txt", "a\n"), (odd, "q\n"), ("gone.txt", "bye\n"), ("mode.sh", "x\n"), ("-dash", "d\n")] {
            repo.write(path, content);
        }
        repo.write("old name.txt", (0..40).map(|n| format!("{n}\n")).collect::<String>());
        repo.write("bin", b"\0one");
        repo.commit();
        std::fs::remove_file(repo.0.join("typ")).unwrap();
        std::os::unix::fs::symlink("sp ace.txt", repo.0.join("typ")).unwrap();
        repo.write("sp ace.txt", "a\nb\n");
        repo.write(odd, "q\ndiff --git a/x b/x\n");
        repo.write("-dash", "d\ne\n");
        repo.write("bin", b"\0two");
        std::fs::remove_file(repo.0.join("gone.txt")).unwrap();
        repo.git(&["update-index", "--chmod=+x", "mode.sh"]);
        repo.git(&["mv", "old name.txt", "new name.txt"]);
        // No configuration changes what comes out.
        repo.git(&["config", "diff.noprefix", "true"]);
        repo.git(&["config", "diff.context", "0"]);
        repo.git(&["config", "diff.external", "false"]);
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert_eq!(file(&d, "new name.txt").old_path.as_deref(), Some("old name.txt"));
        assert_eq!(file(&d, "typ").status, "T");
        assert!(file(&d, "bin").uncounted && file(&d, "gone.txt").status == "D");
        assert_eq!(file(&d, odd).added, 1);
        let base = d.base_id.clone().unwrap();
        let all = patches(&repo.0, &base, None, wanted(&d.files)).await.unwrap();
        assert_eq!(all.len(), d.files.len());
        let mut singly = Vec::new();
        for request in wanted(&d.files) {
            singly.push(patches(&repo.0, &base, None, vec![request]).await.unwrap().remove(0));
        }
        for (one, batched) in singly.iter().zip(&all) {
            assert_eq!((&one.path, &one.patch, &one.error), (&batched.path, &batched.patch, &None));
        }
        assert!(together(&repo.0, Sides { base: &base, only: None }, &wanted(&d.files).iter().collect::<Vec<_>>()).await.is_some());
        assert!(all.iter().find(|p| p.path == odd).unwrap().patch.ends_with("\n+diff --git a/x b/x\n"));
        assert!(all.iter().find(|p| p.path == "new name.txt").unwrap().patch.contains("rename from old name.txt"));
    }

    #[tokio::test]
    async fn large_files_come_in_parts_and_long_lines_are_cut() {
        let repo = Repo::new();
        repo.write("big.txt", "start\n");
        repo.commit();
        let lines: Vec<String> = (0..300_000).map(|n| format!("line {n}")).collect();
        repo.write("big.txt", lines.join("\n") + "\n");
        repo.write("long.txt", format!("{}\nend\n", "é".repeat(100_000)));
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert_eq!(file(&d, "big.txt").added, 300_000);
        let base = d.base_id.clone().unwrap();
        let mut request = PatchRequest { path: "big.txt".into(), ..Default::default() };
        let (mut seen, mut parts) = (Vec::new(), 0);
        loop {
            let part = patches(&repo.0, &base, None, vec![request.clone()]).await.unwrap().remove(0);
            assert!(part.patch.len() <= MAX_PATCHES + MAX_LINE && part.error.is_none());
            seen.extend(part.patch.lines().filter_map(|l| l.strip_prefix("+line")).map(|l| format!("line{l}")));
            parts += 1;
            match part.next {
                Some(next) => request.offset = next,
                None => break,
            }
        }
        assert!(parts > 2 && seen == lines, "{parts} parts, {} lines", seen.len());

        let long = patches(&repo.0, &base, None, vec![PatchRequest { path: "long.txt".into(), untracked: true, ..Default::default() }]).await.unwrap();
        let text = &long[0].patch;
        assert!(text.len() < MAX_LINE * 2 && text.contains("é … [") && text.ends_with("\n+end\n") && !text.contains('\u{fffd}'));

        // What does not fit one answer is left out, and asked for again.
        let both = patches(&repo.0, &base, None, vec![request_for("big.txt", false), request_for("long.txt", true)]).await.unwrap();
        assert_eq!(both.len(), 1);
    }

    fn request_for(path: &str, untracked: bool) -> PatchRequest {
        PatchRequest { path: path.into(), untracked, ..Default::default() }
    }

    #[tokio::test]
    async fn only_the_repository_is_read() {
        let repo = Repo::new();
        repo.write(".gitignore", "secret\n");
        repo.write("a.txt", "a\n");
        repo.commit();
        repo.write("secret", "hidden\n");
        std::os::unix::fs::symlink("/etc", repo.0.join("etc")).unwrap();
        let base = head_commit(&repo.0).await.unwrap();
        for path in ["../../../../../../etc/passwd", "/etc/passwd", "etc/passwd", "secret", ".git/config", "missing"] {
            let answer = patches(&repo.0, &base, None, vec![request_for(path, true)]).await;
            assert!(answer.is_err() || answer.as_ref().is_ok_and(|a| a[0].error.is_some() && a[0].patch.is_empty()), "{path}: {answer:?}");
            let answer = patches(&repo.0, &base, None, vec![request_for(path, false)]).await;
            assert!(answer.is_err() || answer.as_ref().is_ok_and(|a| a[0].patch.is_empty()), "{path}: {answer:?}");
        }
        // A link is shown as what it points to, not followed.
        let link = patches(&repo.0, &base, None, vec![request_for("etc", true)]).await.unwrap();
        assert!(link[0].patch.contains("\n+/etc\n"), "{link:?}");
        for base in ["", "HEAD", "--output=/tmp/x", "main"] {
            assert!(patches(&repo.0, base, None, vec![request_for("a.txt", false)]).await.is_err(), "{base}");
        }
        assert!(patches(&repo.0, &base, None, Vec::new()).await.is_err());
        assert!(patches(&repo.0, &base, None, vec![request_for("a\0b", false)]).await.is_err());
    }

    #[tokio::test]
    async fn both_sides_of_a_changed_file_can_be_read_whole() {
        let repo = Repo::new();
        let before: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        let after: Vec<u8> = before.iter().rev().copied().collect();
        repo.write("art/logo.png", &before);
        repo.write(".gitignore", "secret.png\n");
        repo.commit();
        let base = head_commit(&repo.0).await.unwrap();
        repo.write("art/logo.png", &after);
        repo.write("secret.png", "x");
        std::os::unix::fs::symlink("/etc/hostname", repo.0.join("link.png")).unwrap();
        // From a folder inside the repository as well: paths are the repository's.
        let cwd = repo.0.join("art");
        for (commit, expected) in [(Some(base.as_str()), &before), (None, &after)] {
            let (mut bytes, mut offset) = (Vec::new(), 0);
            loop {
                let chunk = blob(&cwd, commit, "art/logo.png", offset, 100_000).await.unwrap();
                assert_eq!(chunk.size, expected.len() as u64);
                bytes.extend(enc::unb64(&chunk.data).unwrap());
                offset = bytes.len() as u64;
                if chunk.eof {
                    break;
                }
            }
            assert!(&bytes == expected, "{commit:?}");
        }
        // Beyond the end there is nothing, and that is the end.
        let end = blob(&repo.0, Some(&base), "art/logo.png", 400_000, 10).await.unwrap();
        assert!(end.eof && end.data.is_empty());
        // Nothing but files of the commit and of the repository.
        for path in ["missing.png", "../x", "/etc/hostname", "art", ".git/config", "a\0b", ""] {
            assert!(blob(&repo.0, Some(&base), path, 0, 10).await.is_err(), "old {path:?}");
            assert!(blob(&repo.0, None, path, 0, 10).await.is_err(), "new {path:?}");
        }
        assert!(blob(&repo.0, None, "link.png", 0, 10).await.is_err(), "a link that leads outside");
        for base in ["", "HEAD", "--batch", "main"] {
            assert!(blob(&repo.0, Some(base), "art/logo.png", 0, 10).await.is_err(), "{base}");
        }
    }

    #[tokio::test]
    async fn a_merge_conflict_and_a_repository_without_commits() {
        let repo = Repo::new();
        repo.write("first.txt", "1\n");
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert_eq!((d.base_id.as_deref(), d.files.len()), (Some(""), 1));
        assert!(patches(&repo.0, "", None, wanted(&d.files)).await.unwrap()[0].patch.contains("\n+1\n"));
        repo.commit();
        repo.git(&["checkout", "-qb", "other"]);
        repo.write("first.txt", "2\n");
        repo.commit();
        repo.git(&["checkout", "-q", "main"]);
        repo.write("first.txt", "3\n");
        repo.write("second.txt", "s\n");
        repo.commit();
        // Ends in a conflict, so it does not succeed. A merge needs an identity, too.
        let merge = ["-c", "user.email=t@example.com", "-c", "user.name=t", "merge", "-q", "other"];
        let merged = std::process::Command::new("git").args(merge).current_dir(&repo.0).output().unwrap();
        assert_eq!(merged.status.code(), Some(1), "{merged:?}");
        repo.write("second.txt", "t\n");
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert_eq!(d.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["first.txt", "second.txt"]);
        let shown = patches(&repo.0, d.base_id.as_deref().unwrap(), None, wanted(&d.files)).await.unwrap();
        assert!(shown[0].patch.contains("+<<<<<<<") && shown[1].patch.contains("+t"), "{shown:?}");
    }

    #[tokio::test]
    async fn very_many_files_are_listed() {
        let repo = Repo::new();
        repo.write("a.txt", "a\n");
        repo.commit();
        for n in 0..MAX_FILES + 50 {
            std::fs::write(repo.0.join(format!("f{n}")), "x\n").unwrap();
        }
        let started = std::time::Instant::now();
        let d = list(&repo.0, DiffMode::Worktree, &Start::default(), None).await;
        assert_eq!((d.files.len(), d.total_files), (MAX_FILES, MAX_FILES as u64 + 50));
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
        eprintln!("listed in {:?}", started.elapsed());
        assert!(serde_json::to_string(&d).unwrap().len() < 6 * 1024 * 1024);
    }
}
