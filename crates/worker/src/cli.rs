//! Short runs of an agent's CLI — asking its version, its sign-in state,
//! having it update itself — as opposed to the long-lived processes that
//! hold conversations.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Asking a CLI something takes a second or two.
pub const QUICK: Duration = Duration::from_secs(30);
/// Output kept of one run; the rest is read and dropped.
const MAX_OUTPUT: usize = 64 * 1024;

pub struct Output {
    /// It exited with success.
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// The end of what it said, as one line for a person.
    pub fn last_words(&self) -> String {
        const MAX: usize = 240;
        let text = crate::copilot::strip_ansi(&format!("{}\n{}", self.stdout, self.stderr));
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        let end = lines[lines.len().saturating_sub(3)..].join(" ");
        let skip = end.chars().count().saturating_sub(MAX);
        end.chars().skip(skip).collect()
    }
}

/// Keep the first [`MAX_OUTPUT`] bytes and drain the rest, so a chatty
/// program neither fills memory nor blocks on a full pipe.
async fn read_capped(stream: Option<impl AsyncRead + Unpin>) -> String {
    let Some(mut stream) = stream else { return String::new() };
    let mut kept = Vec::new();
    let _ = (&mut stream).take(MAX_OUTPUT as u64).read_to_end(&mut kept).await;
    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    String::from_utf8_lossy(&kept).trim().to_owned()
}

/// Run `program args…` to its end. It runs in the home directory: whatever
/// project this process was started in has no say in what the CLI does.
pub async fn run(program: &str, args: &[&str], limit: Duration) -> Result<Output, String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dir = if Path::new(&home).is_dir() { home } else { "/".into() };
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .envs(shepherd_protocol::proxy::current().env_vars())
        .env_remove(crate::JOIN_KEY_VAR)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let finished = async {
        let (stdout, stderr, status) = tokio::join!(read_capped(stdout), read_capped(stderr), child.wait());
        status.map(|status| Output { ok: status.success(), stdout, stderr })
    };
    match tokio::time::timeout(limit, finished).await {
        Ok(done) => done.map_err(|e| e.to_string()),
        Err(_) => Err(format!("it did not finish within {} seconds", limit.as_secs())),
    }
}

/// The version a CLI says it is.
pub async fn version(program: &str) -> Option<String> {
    let out = run(program, &["--version"], QUICK).await.ok().filter(|out| out.ok)?;
    parse_version(&out.stdout)
}

/// The version number in `2.1.332 (Claude Code)` or `GitHub Copilot CLI
/// 1.0.117.`. It may become an argument of the CLI, so it is nothing else.
fn parse_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|word| word.trim_start_matches('v').trim_end_matches(['.', ',']))
        .find(|word| {
            word.len() <= 60
                && word.starts_with(|c: char| c.is_ascii_digit())
                && word.contains('.')
                && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_found_in_what_the_clis_print() {
        assert_eq!(parse_version("2.1.332 (Claude Code)").as_deref(), Some("2.1.332"));
        assert_eq!(parse_version("GitHub Copilot CLI 1.0.117.\nRun 'copilot update' to check for updates.").as_deref(), Some("1.0.117"));
        assert_eq!(parse_version("v1.0.118-2").as_deref(), Some("1.0.118-2"));
        for bad in ["", "no version", "7", "1.0;rm", "--1.0"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_run_is_bounded_in_time_and_output() {
        let out = run("sh", &["-c", "yes | head -c 1000000; echo oops >&2; exit 3"], QUICK).await.unwrap();
        assert!(!out.ok && out.stdout.len() <= MAX_OUTPUT);
        assert_eq!(out.stderr, "oops");
        assert!(out.last_words().ends_with("oops"));
        assert!(run("sleep", &["20"], Duration::from_millis(100)).await.is_err());
        assert!(run("/nonexistent/cli", &[], QUICK).await.is_err());
    }

    #[test]
    fn last_words_are_one_plain_line() {
        let out = Output { ok: true, stdout: "a\nb\n\n\u{1b}[32mc\u{1b}[0m\n".into(), stderr: "d".into() };
        assert_eq!(out.last_words(), "b c d");
        assert_eq!(Output { ok: true, stdout: "é".repeat(1000), stderr: String::new() }.last_words().chars().count(), 240);
    }
}
