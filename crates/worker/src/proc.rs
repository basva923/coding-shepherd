//! Running a program for a session and saying how that goes: every line as
//! it is printed, a way to stop it with everything it started, and a limit
//! on how long it may take.
//!
//! Two things are run this way, and neither may hold up a session's actor:
//! git making a worktree (with the repository's `post-checkout` hook, see
//! [`crate::worktree`]) and a command the user runs themselves in a
//! session's folder ([`crate::shell`]).

use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// A longer line is reported in pieces.
const MAX_LINE: usize = 4096;
/// A line that rewrites itself is reported this often at most.
const STATUS_EVERY: Duration = Duration::from_millis(250);
/// How long output is still read once the program ended: something it left
/// running holds its output open.
const DRAIN: Duration = Duration::from_millis(500);
/// Between asking the program (and what it started) to end and making it.
const TERM_GRACE: Duration = Duration::from_secs(3);
/// What [`Exit::tail`] keeps: the end of the output, where errors are.
const TAIL: usize = 2000;

/// What a running program printed.
#[derive(Debug, PartialEq)]
pub enum Output {
    /// A finished line, with its line end.
    Line(String),
    /// What a line that rewrites itself says now (`Updating files: 42%`).
    Status(String),
}

/// How a program ended.
#[derive(Debug, Default)]
pub struct Exit {
    /// `None` when it was ended by a signal, or never started.
    pub status: Option<ExitStatus>,
    /// It was told to stop.
    pub stopped: bool,
    /// It ran into its time limit.
    pub timed_out: bool,
    /// Why it could not be run at all.
    pub error: Option<String>,
    /// The end of what it printed.
    pub tail: String,
}

impl Exit {
    pub fn success(&self) -> bool {
        self.status.is_some_and(|status| status.success()) && !self.stopped && !self.timed_out
    }
}

/// Run `command` to its end, reporting what it prints to `steps` as it
/// prints it, as `wrap` puts it (`None`: not worth a step). The program gets
/// a process group of its own, so that `stop` (using it, or dropping it) and
/// the time `limit` also end what it started.
pub async fn run<S>(
    mut command: Command,
    steps: &mpsc::Sender<S>,
    wrap: impl Fn(Output) -> Option<S>,
    mut stop: oneshot::Receiver<()>,
    limit: Option<Duration>,
) -> Exit {
    let spawned = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).kill_on_drop(true).spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return Exit { error: Some(e.to_string()), ..Default::default() },
    };
    let group = child.id();
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (mut out_lines, mut err_lines) = (Lines::default(), Lines::default());
    let mut exit = Exit::default();
    let mut ending = false;
    let limit = limit.map(|limit| Instant::now() + limit);
    // When waiting ends: for the rest of the output, or for the program to obey.
    let mut deadline: Option<Instant> = None;

    while exit.status.is_none() && exit.error.is_none() || out.is_some() || err.is_some() {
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
            ended = child.wait(), if exit.status.is_none() && exit.error.is_none() => {
                match ended {
                    Ok(status) => exit.status = Some(status),
                    Err(e) => exit.error = Some(e.to_string()),
                }
                deadline = Some(Instant::now() + DRAIN);
            }
            _ = &mut stop, if !ending => {
                (ending, exit.stopped) = (true, true);
                if exit.status.is_none() {
                    signal(group, SIGTERM);
                    deadline = Some(Instant::now() + TERM_GRACE);
                }
            }
            _ = async { tokio::time::sleep_until(limit.unwrap()).await }, if limit.is_some() && !ending && exit.status.is_none() => {
                (ending, exit.timed_out) = (true, true);
                signal(group, SIGTERM);
                deadline = Some(Instant::now() + TERM_GRACE);
            }
            _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                if exit.status.is_some() || exit.error.is_some() {
                    break;
                }
                signal(group, SIGKILL);
                deadline = None;
            }
        }
        report(found, steps, &wrap, &mut exit.tail).await;
    }
    if ending {
        // What ignored the request to end goes with the program.
        signal(group, SIGKILL);
    }
    let mut rest = Vec::new();
    out_lines.finish(&mut rest);
    err_lines.finish(&mut rest);
    report(rest, steps, &wrap, &mut exit.tail).await;
    exit
}

async fn report<S>(found: Vec<Output>, steps: &mpsc::Sender<S>, wrap: &impl Fn(Output) -> Option<S>, tail: &mut String) {
    for output in found {
        if let Output::Line(line) = &output {
            tail.push_str(line);
            keep_end(tail, TAIL);
        }
        if let Some(step) = wrap(output) {
            // Nobody listening means it is being stopped.
            let _ = steps.send(step).await;
        }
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

/// What a step of a trace printed so far, as far as it is kept: the end,
/// where errors are, up to a size. Streamed output is not stored, so this is
/// what the step is stored with when it ends, and where a viewer that comes
/// later is told from what was printed (see [`Printed::recent`]).
pub struct Printed {
    text: String,
    max: usize,
    /// Bytes that came before what is kept.
    dropped: usize,
}

impl Printed {
    pub fn new(max: usize) -> Printed {
        Printed { text: String::new(), max, dropped: 0 }
    }

    pub fn push(&mut self, line: &str) {
        self.text.push_str(line);
        self.dropped += keep_end(&mut self.text, self.max);
    }

    /// The end of it, for whoever starts watching.
    pub fn recent(&self) -> &str {
        let mut from = self.text.len().saturating_sub(4096);
        while !self.text.is_char_boundary(from) {
            from += 1;
        }
        &self.text[from..]
    }

    /// The last `max` bytes of it, from the start of a line where there is one.
    pub fn end(&self, max: usize) -> &str {
        if self.text.len() <= max {
            return &self.text;
        }
        let mut from = self.text.len() - max;
        while !self.text.is_char_boundary(from) {
            from += 1;
        }
        let rest = &self.text[from..];
        rest.find('\n').filter(|at| at + 1 < rest.len()).map_or(rest, |at| &rest[at + 1..])
    }

    /// Whether more was printed than [`Printed::end`] of `max` bytes gives.
    pub fn longer_than(&self, max: usize) -> bool {
        self.dropped > 0 || self.text.len() > max
    }

    /// All that is kept, saying so when the start is missing.
    pub fn into_text(self) -> String {
        if self.dropped == 0 {
            return self.text;
        }
        format!("… [{} bytes before this left out] …\n{}", self.dropped, self.text)
    }
}

/// Cut `text` down to its last `max` bytes; answers how many went.
fn keep_end(text: &mut String, max: usize) -> usize {
    if text.len() <= max {
        return 0;
    }
    let mut from = text.len() - max;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    text.drain(..from);
    from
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
    fn push(&mut self, bytes: &[u8], found: &mut Vec<Output>) {
        for &byte in bytes {
            match byte {
                b'\n' => {
                    self.returned = false;
                    self.end(found);
                }
                b'\r' => self.returned = true,
                _ => {
                    if std::mem::take(&mut self.returned) {
                        self.status(found);
                        self.line.clear();
                    }
                    self.line.push(byte);
                    if self.line.len() >= MAX_LINE {
                        self.end(found);
                    }
                }
            }
        }
        if self.returned {
            self.status(found);
        }
    }

    fn finish(&mut self, found: &mut Vec<Output>) {
        if !self.line.is_empty() {
            self.end(found);
        }
    }

    fn end(&mut self, found: &mut Vec<Output>) {
        let line = clean(&std::mem::take(&mut self.line));
        found.push(Output::Line(format!("{line}\n")));
    }

    fn status(&mut self, found: &mut Vec<Output>) {
        if self.last_status.is_some_and(|at| at.elapsed() < STATUS_EVERY) {
            return;
        }
        let text = clean(&self.line);
        if !text.trim().is_empty() {
            self.last_status = Some(Instant::now());
            found.push(Output::Status(text.trim().chars().take(200).collect()));
        }
    }
}

/// Text without colours and control characters.
fn clean(line: &[u8]) -> String {
    let mut text = crate::copilot::strip_ansi(&String::from_utf8_lossy(line));
    text.retain(|c| c == '\t' || !c.is_control());
    text
}

pub(crate) const SIGHUP: i32 = 1;
const SIGTERM: i32 = 15;
pub(crate) const SIGKILL: i32 = 9;

/// Signal a process group that was started here.
pub(crate) fn signal(group: Option<u32>, signal: i32) {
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

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// Run a script to its end; what it printed, line by line.
    async fn finish(script: &str, limit: Option<Duration>) -> (Exit, Vec<String>) {
        let (steps, mut receiver) = mpsc::channel::<Output>(1024);
        let (_stop, stopped) = oneshot::channel();
        let exit = run(sh(script), &steps, Some, stopped, limit).await;
        drop(steps);
        let mut lines = Vec::new();
        while let Some(step) = receiver.recv().await {
            if let Output::Line(line) = step {
                lines.push(line);
            }
        }
        (exit, lines)
    }

    #[test]
    fn output_is_read_as_a_terminal_shows_it() {
        let mut lines = Lines::default();
        let mut found = Vec::new();
        lines.push(b"Updating: 1%\rUpdating: 2%\r", &mut found);
        assert_eq!(found, [Output::Status("Updating: 1%".into())], "what follows at once is not reported");
        found.clear();
        lines.push(b"Updating: done\n\x1b[32mgreen\x1b[0m\x07\r\nhalf", &mut found);
        assert_eq!(found, [Output::Line("Updating: done\n".into()), Output::Line("green\n".into())]);
        found.clear();
        lines.finish(&mut found);
        assert_eq!(found, [Output::Line("half\n".into())]);
        found.clear();
        lines.push(&vec![b'x'; MAX_LINE * 2], &mut found);
        assert_eq!(found.len(), 2, "a line without an end is not collected forever");
        let mut text = "é".repeat(10);
        assert_eq!(keep_end(&mut text, 5), 16);
        assert_eq!(text, "éé");
    }

    #[test]
    fn what_was_printed_is_kept_from_its_end() {
        let mut printed = Printed::new(40);
        for n in 1..=3 {
            printed.push(&format!("line {n} of the output\n"));
        }
        assert_eq!(printed.recent(), "ne 2 of the output\nline 3 of the output\n");
        // A part of it starts at a line.
        assert_eq!(printed.end(30), "line 3 of the output\n");
        assert!(printed.longer_than(30) && printed.longer_than(40));
        let text = printed.into_text();
        assert!(text.starts_with("… [23 bytes before this left out] …\n") && text.ends_with("line 3 of the output\n"), "{text}");
        let mut short = Printed::new(40);
        short.push("all of it\n");
        assert!(!short.longer_than(40));
        assert_eq!((short.end(40), short.recent()), ("all of it\n", "all of it\n"));
        assert_eq!(short.into_text(), "all of it\n");
    }

    #[tokio::test]
    async fn a_program_is_run_to_its_end_and_says_how_it_went() {
        let (exit, lines) = finish("echo one; echo two >&2; exit 3", None).await;
        assert_eq!(exit.status.and_then(|status| status.code()), Some(3));
        assert!(!exit.success() && !exit.stopped && !exit.timed_out && exit.error.is_none());
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(sorted, ["one\n", "two\n"]);
        assert!(exit.tail.contains("one") && exit.tail.contains("two"));
        assert!(finish("true", None).await.0.success());
        // Nothing reads from a terminal that is not there.
        assert!(finish("cat", None).await.0.success());
    }

    #[tokio::test]
    async fn a_program_that_cannot_be_started_says_why() {
        let (steps, _receiver) = mpsc::channel::<Output>(8);
        let (_stop, stopped) = oneshot::channel();
        let exit = run(Command::new("/nonexistent/program"), &steps, Some, stopped, None).await;
        assert!(exit.error.is_some() && exit.status.is_none() && !exit.success());
    }

    #[tokio::test]
    async fn the_time_limit_ends_a_program_and_what_it_started() {
        let dir = std::env::temp_dir().join(format!("shepherd-proc-{}", shepherd_protocol::enc::random_b32(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("survived");
        let script = format!("trap '' TERM; (sleep 4; touch '{}') & echo waiting; wait; sleep 60", mark.display());
        let started = std::time::Instant::now();
        let (exit, lines) = finish(&script, Some(Duration::from_millis(300))).await;
        assert!(exit.timed_out && !exit.stopped && !exit.success());
        assert_eq!(lines, ["waiting\n"]);
        assert!(started.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!mark.exists(), "what ignored the request to end was ended");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_program_left_running_in_the_background_is_not_waited_for() {
        let started = std::time::Instant::now();
        let (exit, lines) = finish("sleep 30 & echo $!", None).await;
        assert!(exit.success());
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::process::Command::new("kill").arg(lines[0].trim()).status();
    }
}
