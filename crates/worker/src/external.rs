//! Conversations the agents' own CLIs keep, and work done in them outside
//! Shepherd.
//!
//! Claude Code and the Copilot CLI write every conversation to a transcript
//! file of their own (`claude.rs` and `copilot.rs` know the formats). A
//! person may use those CLIs in a terminal next to the worker: start
//! conversations there before or after the worker joined, or continue a
//! conversation Shepherd started. This module finds those transcripts and
//! reads what was added to them:
//!
//! - **Discovery.** A worker reports the conversations in the folders of its
//!   projects that it does not have yet ([`shepherd_protocol::ToServer::Found`]);
//!   the server makes them sessions and the session actor imports them.
//! - **Sync.** Every session remembers how much of its transcript is in its
//!   trace. What the agent writes during a turn here is its own work and
//!   only moves the mark; anything else the file gains was done elsewhere
//!   and is imported when the watcher sees the file grow.
//! - **One writer.** Two processes in one conversation would fork it, so
//!   Shepherd does not continue a conversation that another live process has
//!   open ([`foreign_holder`]).

use crate::{claude, copilot};
use serde_json::Value;
use shepherd_protocol::FoundConversation;
use std::io::{BufRead, Read, Seek};
use std::path::{Path, PathBuf};

/// How often transcripts are checked for changes.
pub const TICK: std::time::Duration = std::time::Duration::from_secs(10);
/// Conversations reported to the server per message, and per look.
pub const FOUND_BATCH: usize = 50;
pub const FOUND_PER_TICK: usize = 2 * FOUND_BATCH;
/// Transcript bytes read and imported in one step: bounds the memory an
/// import takes, however long the conversation.
const CHUNK: u64 = 4 * 1024 * 1024;
/// A transcript line longer than this is skipped (a pasted file, an image).
const MAX_LINE: usize = 16 * 1024 * 1024;
/// What is read of a transcript to describe it: this much, and on to the
/// second bound while nothing was said yet (a conversation can open with
/// megabytes of tool output, when its beginning was compacted away).
const HEAD: u64 = 512 * 1024;
const HEAD_MAX: u64 = 8 * 1024 * 1024;

/// One trace event made from a transcript entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    /// When it happened (Unix ms), from the transcript.
    pub ts: i64,
    pub kind: &'static str,
    pub data: Value,
}

/// Turns transcript entries into trace events. Keeps the little state the
/// formats need between lines (and between reads of a growing file).
pub enum Importer {
    Claude(Box<claude::Importer>),
    Copilot(copilot::Importer),
}

impl Importer {
    pub fn new(backend: &str) -> Option<Importer> {
        match backend {
            "claude" => Some(Importer::Claude(Box::default())),
            "copilot" => Some(Importer::Copilot(Default::default())),
            _ => None,
        }
    }

    fn entry(&mut self, entry: &Value, out: &mut Vec<Imported>) {
        match self {
            Importer::Claude(importer) => importer.entry(entry, out),
            Importer::Copilot(importer) => importer.entry(entry, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<Imported>) {
        if let Importer::Claude(importer) = self {
            importer.finish(out);
        }
    }
}

/// The agent's transcript of a conversation, if it keeps one. Claude Code
/// files it under the directory the conversation runs in; with `search` it
/// is also looked for elsewhere (a long path gets another name).
pub fn transcript(backend: &str, native_id: &str, cwd: &str, search: bool) -> Option<PathBuf> {
    match backend {
        "claude" => claude::transcript_in(native_id, Path::new(cwd), search),
        "copilot" => copilot::events_file(native_id),
        _ => None,
    }
}

/// The length of the file up to the end of its last complete line.
pub fn complete_len(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    // Look back over the end for the last newline; a line longer than that
    // is still being written only for an instant.
    let back = len.min(256 * 1024);
    file.seek(std::io::SeekFrom::Start(len - back)).ok()?;
    let mut tail = Vec::with_capacity(back as usize);
    file.take(back).read_to_end(&mut tail).ok()?;
    match tail.iter().rposition(|&b| b == b'\n') {
        Some(at) => Some(len - back + at as u64 + 1),
        None if back == len => Some(0),
        None => Some(len),
    }
}

/// Size and modification time (Unix ms) of a file.
pub fn stamp(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    Some((meta.len(), modified))
}

/// Read complete lines of `path` from `offset`, at most about [`CHUNK`]
/// bytes of them, and import them. Returns the events, the offset after the
/// last complete line, and whether more complete lines may follow. A line
/// still being written is left for the next read.
pub fn read(path: &Path, offset: u64, importer: &mut Importer) -> std::io::Result<(Vec<Imported>, u64, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if offset >= len {
        return Ok((Vec::new(), offset.min(len), false));
    }
    file.seek(std::io::SeekFrom::Start(offset))?;
    let mut reader = std::io::BufReader::new(file);
    let mut out = Vec::new();
    let mut at = offset;
    let mut line = Vec::new();
    loop {
        if at - offset >= CHUNK {
            importer.finish(&mut out);
            return Ok((out, at, true));
        }
        line.clear();
        let read = (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line)?;
        if read == 0 || line.last() != Some(&b'\n') {
            if read > MAX_LINE {
                // A runaway line: skip to its end and go on after it.
                let mut skipped = read as u64;
                let mut rest = Vec::new();
                loop {
                    rest.clear();
                    let n = (&mut reader).take(MAX_LINE as u64).read_until(b'\n', &mut rest)?;
                    skipped += n as u64;
                    if n == 0 {
                        // Not finished yet: come back when it is.
                        importer.finish(&mut out);
                        return Ok((out, at, false));
                    }
                    if rest.last() == Some(&b'\n') {
                        break;
                    }
                }
                at += skipped;
                continue;
            }
            // The end, or a line still being written.
            importer.finish(&mut out);
            return Ok((out, at, false));
        }
        at += read as u64;
        if let Ok(entry) = serde_json::from_slice::<Value>(&line) {
            importer.entry(&entry, &mut out);
        }
    }
}

/// Go through the entries of a transcript whose line contains `needle`,
/// until `entry` says it has what it looked for. For finding one entry in
/// a transcript of any size: lines are read one at a time, and only those
/// that can be the one are parsed. A line still being written, or one too
/// long to be an entry ([`MAX_LINE`]), is passed over.
pub fn scan(path: &Path, needle: &str, mut entry: impl FnMut(&Value) -> bool) -> std::io::Result<()> {
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let needle = needle.as_bytes();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') {
            // The end, or a line too long to be an entry: skip what is left of it.
            if read > MAX_LINE {
                let mut rest = Vec::new();
                loop {
                    rest.clear();
                    let more = (&mut reader).take(MAX_LINE as u64).read_until(b'\n', &mut rest)?;
                    if more == 0 || rest.last() == Some(&b'\n') {
                        break;
                    }
                }
            }
            continue;
        }
        let holds = !needle.is_empty() && line.windows(needle.len()).any(|part| part == needle);
        if holds
            && let Ok(value) = serde_json::from_slice::<Value>(&line)
            && entry(&value)
        {
            return Ok(());
        }
    }
}

/// Go through the first entries of a transcript. `entry` says whether what
/// it looks for has been found, which decides how far to read ([`HEAD`]).
pub fn head(path: &Path, mut entry: impl FnMut(&Value) -> bool) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut reader = std::io::BufReader::new(file.take(HEAD_MAX));
    let (mut at, mut found, mut line) = (0, false, Vec::new());
    while at < if found { HEAD } else { HEAD_MAX } {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(read) => at += read as u64,
        }
        if let Ok(value) = serde_json::from_slice(&line) {
            found = entry(&value);
        }
    }
}

/// The time of the last entry that has one, from the end of a transcript.
fn last_time(path: &Path) -> Option<i64> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let back = len.min(256 * 1024);
    file.seek(std::io::SeekFrom::Start(len - back)).ok()?;
    let mut tail = Vec::with_capacity(back as usize);
    file.take(back).read_to_end(&mut tail).ok()?;
    tail.split(|&b| b == b'\n')
        .rev()
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|entry| entry.get("timestamp").and_then(Value::as_str).and_then(parse_time))
}

/// Describe a conversation for the server, when it is one worth importing:
/// in one of `roots` (in a folder that still exists) and with something said.
pub fn describe(backend: &str, native_id: &str, path: &Path, roots: &[PathBuf]) -> Option<FoundConversation> {
    let (_, modified) = stamp(path)?;
    let mut found = match backend {
        "claude" => claude::describe(native_id, path)?,
        "copilot" => copilot::describe(native_id, path)?,
        _ => return None,
    };
    let cwd = std::fs::canonicalize(&found.cwd).ok().filter(|dir| dir.is_dir())?;
    if !roots.iter().any(|root| cwd.starts_with(root)) {
        return None;
    }
    found.cwd = cwd.to_string_lossy().into_owned();
    found.title = one_line(&found.title, 200);
    // When it was last used, by its own account: a copied or restored file
    // has a new modification time.
    found.updated_at = last_time(path).unwrap_or(modified);
    if found.created_at == 0 {
        found.created_at = found.updated_at;
    }
    Some(found)
}

/// The conversations of every agent under `roots`: `(backend, native id, transcript)`.
pub fn candidates(roots: &[PathBuf], cache: &mut copilot::DirCache) -> Vec<(&'static str, String, PathBuf)> {
    let mut found: Vec<(&'static str, String, PathBuf)> = claude::conversations(roots).into_iter().map(|(id, path)| ("claude", id, path)).collect();
    found.extend(copilot::conversations(roots, cache).into_iter().map(|(id, path)| ("copilot", id, path)));
    found
}

/// A process other than this worker's own agents that has the conversation
/// open right now, if any.
pub fn foreign_holder(backend: &str, native_id: &str) -> Option<u32> {
    let holders = match backend {
        "claude" => claude::holders(native_id),
        "copilot" => copilot::holders(native_id),
        _ => Vec::new(),
    };
    holders.into_iter().find(|&pid| foreign(pid))
}

/// Whether a process is there and not this worker's own agent. One that ended
/// since it was listed has no parent any more, and holds nothing.
fn foreign(pid: u32) -> bool {
    let me = std::process::id();
    pid != me && parent(pid).is_some_and(|parent| parent != me)
}

// ---- processes (Linux /proc; elsewhere nothing is known to be running) ---------

pub fn running(pid: u32) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).is_dir()
}

/// Fields of `/proc/<pid>/stat` after the command name, which may itself
/// contain spaces and parentheses.
fn stat_fields(pid: u32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    Some(rest.split_whitespace().map(str::to_owned).collect())
}

pub(crate) fn parent(pid: u32) -> Option<u32> {
    stat_fields(pid)?.get(1)?.parse().ok()
}

/// When the process started, in clock ticks after boot (the field the CLIs
/// record next to a pid, so a reused pid is not mistaken for theirs).
pub fn start_ticks(pid: u32) -> Option<u64> {
    stat_fields(pid)?.get(19)?.parse().ok()
}

/// When the process started, in Unix ms.
pub fn started_ms(pid: u32) -> Option<i64> {
    let boot: i64 = std::fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())?;
    // Clock ticks are 1/100 s on every Linux this runs on.
    Some(boot * 1000 + start_ticks(pid)? as i64 * 10)
}

// ---- small helpers ---------------------------------------------------------------

/// RFC 3339 time (`2026-11-27T14:25:59.536Z`, or with an offset) in Unix ms.
pub fn parse_time(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let padded = format!("{:0<3}", &fraction[..digits.min(3)]);
        millis = padded.parse::<i64>().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" | "" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let hours: i64 = rest.get(1..3)?.parse().ok()?;
            let minutes: i64 = rest.get(4..6)?.parse().ok()?;
            sign * (hours * 60 + minutes) * 60_000
        }
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis - offset)
}

/// The first line of `text` that says something, at most `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let flat: String = line.chars().filter(|c| !c.is_control()).take(max).collect();
    flat.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use shepherd_protocol::kind;

    #[test]
    fn an_agent_that_just_ended_holds_no_conversation() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        assert!(!foreign(child.id()), "our own agent");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!foreign(child.id()), "gone since it was listed");
        assert!(!foreign(std::process::id()));
        assert!(foreign(1), "someone else's");
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-11-27T14:25:59.536Z"), Some(1_795_789_559_536));
        assert_eq!(parse_time("2026-11-27T15:25:59.5+01:00"), Some(1_795_789_559_500));
        assert_eq!(parse_time("2000-02-29T12:00:00.123456Z"), Some(951_825_600_123));
        for bad in ["", "yesterday", "2026-13-01T00:00:00Z", "2026-11-27 14:25", "2026-11-27T14:25:59Q"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn titles_are_one_plain_line() {
        assert_eq!(one_line("\n\n  Fix the build\u{7}\nand more", 200), "Fix the build");
        assert_eq!(one_line("abcdef", 3), "abc");
    }

    #[test]
    fn only_complete_lines_are_read_and_a_runaway_line_is_skipped() {
        let dir = std::env::temp_dir().join(format!("shepherd-external-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let line = |text: &str| format!("{}\n", json!({"type": "user.message", "timestamp": "2026-11-27T10:00:00Z", "data": {"content": text}}));
        let huge = format!("{}\n", "x".repeat(MAX_LINE + 10));
        std::fs::write(&path, format!("{}{huge}{}{{\"type\":\"user.mess", line("one"), line("two"))).unwrap();
        let mut importer = Importer::new("copilot").unwrap();
        // In bounded steps, as the session actor reads.
        let (mut events, mut offset) = (Vec::new(), 0);
        loop {
            let (more_events, end, more) = read(&path, offset, &mut importer).unwrap();
            events.extend(more_events);
            offset = end;
            if !more {
                break;
            }
        }
        let texts: Vec<&str> = events.iter().map(|e| e.data["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["one", "two"]);
        assert!(events.iter().all(|e| e.kind == kind::USER && e.data["source"] == "terminal"));
        // The half-written line is read once it is complete.
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"age\",\"timestamp\":\"2026-11-27T10:00:01Z\",\"data\":{\"content\":\"three\"}}\n").unwrap();
        let (events, end, _) = read(&path, offset, &mut importer).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data["text"], "three");
        assert_eq!(end, std::fs::metadata(&path).unwrap().len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn this_process_and_its_children_are_not_foreign() {
        assert!(running(std::process::id()));
        assert_eq!(parent(std::process::id()), Some(std::os::unix::process::parent_id()));
        assert!(started_ms(std::process::id()).is_some_and(|t| t <= shepherd_protocol::now_ms() && t > 1_600_000_000_000));
    }
}
