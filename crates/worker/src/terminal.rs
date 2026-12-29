//! The owner's terminals on this machine (see `shepherd_protocol::terminal`):
//! their own shell on a pseudo-terminal, in the folder of a session.
//!
//! What keeps this from being more than that:
//!
//! - it is opened by the server this worker pinned, over the link that
//!   proved it, and by nothing else; when that link drops, the terminals end;
//! - the side of the pseudo-terminal that types and reads along is closed in
//!   every program started here, so an agent started later does not inherit
//!   somebody's keyboard;
//! - what is typed and printed is passed on and forgotten: it is not in a
//!   trace, not in a log, and no agent is told;
//! - a program that prints without end waits for its reader, and one that
//!   does not read what is typed loses it: neither takes memory.

use shepherd_protocol::terminal::{MAX_CHUNK, MAX_INPUT, Said, Size, Told, WINDOW};
use shepherd_protocol::{ToServer, enc};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Terminals open on one machine at a time.
const MAX_OPEN: usize = 16;
/// Typed and not read by the program yet; what is typed beyond it is lost,
/// as in any terminal, only later.
const MAX_WAITING: usize = 1024 * 1024;
/// How long what was printed last is still passed on after the shell ended.
const DRAIN: Duration = Duration::from_secs(2);
/// Between telling a shell that its terminal is gone and ending it.
const HANGUP_GRACE: Duration = Duration::from_secs(2);

enum Input {
    Typed(Vec<u8>),
    Credit(u64),
    Resize(Size),
}

pub struct Terminals {
    out: mpsc::UnboundedSender<ToServer>,
    online: AtomicBool,
    /// Dropping the sender ends the terminal.
    open: Mutex<HashMap<String, mpsc::UnboundedSender<Input>>>,
}

impl Terminals {
    pub fn new(out: mpsc::UnboundedSender<ToServer>) -> Arc<Terminals> {
        Arc::new(Terminals { out, online: AtomicBool::new(false), open: Mutex::default() })
    }

    pub fn connected(&self) {
        self.online.store(true, Ordering::SeqCst);
    }

    /// The link to the server dropped: nobody can reach these any more.
    pub fn disconnected(&self) {
        self.online.store(false, Ordering::SeqCst);
        self.open.lock().unwrap().clear();
    }

    pub fn any(&self) -> bool {
        !self.open.lock().unwrap().is_empty()
    }

    fn send(&self, frame: Said) {
        if self.online.load(Ordering::SeqCst) {
            let _ = self.out.send(ToServer::Terminal { frame });
        }
    }

    pub fn open(self: &Arc<Self>, id: String, dir: &Path, env: Vec<(String, String)>, size: Size) -> Result<(), String> {
        if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err("that is not a terminal".into());
        }
        let mut open = self.open.lock().unwrap();
        // Under the lock, so that a link that drops meanwhile takes this one along.
        if !self.online.load(Ordering::SeqCst) {
            return Err("the link to the server is down".into());
        }
        if open.contains_key(&id) {
            return Err("that terminal is open already".into());
        }
        if open.len() >= MAX_OPEN {
            return Err(format!("{MAX_OPEN} terminals are open on this machine; close one first"));
        }
        let (master, child) = start(dir, env, size).map_err(|e| format!("the terminal could not be opened: {e}"))?;
        let (tx, rx) = mpsc::unbounded_channel();
        open.insert(id.clone(), tx);
        drop(open);
        let terminals = self.clone();
        tokio::spawn(async move {
            let reason = carry(&id, master, child, rx, |frame| terminals.send(frame)).await;
            terminals.open.lock().unwrap().remove(&id);
            terminals.send(Said::Ended { terminal: id, reason });
        });
        Ok(())
    }

    /// Handle what the server says of a terminal.
    pub fn handle(&self, frame: Told) {
        let mut open = self.open.lock().unwrap();
        let (id, input) = match frame {
            Told::Close { terminal } => {
                open.remove(&terminal);
                return;
            }
            Told::Input { terminal, data } => match enc::unb64(&data).filter(|bytes| bytes.len() <= MAX_INPUT) {
                Some(bytes) => (terminal, Input::Typed(bytes)),
                None => return,
            },
            Told::Credit { terminal, bytes } => (terminal, Input::Credit(bytes)),
            Told::Resize { terminal, size } => (terminal, Input::Resize(size)),
        };
        if let Some(sender) = open.get(&id) {
            let _ = sender.send(input);
        }
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// A new pseudo-terminal: our side of it, and the side programs see.
fn pair(size: Size) -> io::Result<(File, File)> {
    // SAFETY: a new descriptor or -1; owned from here on, by nobody else.
    let master = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let fd = master.as_raw_fd();
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: `fd` is open for the whole block, and `name` is written to
    // within its length and ends with a NUL when the call succeeded.
    let path = unsafe {
        // Not every system takes O_CLOEXEC above.
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        check(libc::grantpt(fd))?;
        check(libc::unlockpt(fd))?;
        match libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) {
            0 => std::ffi::CStr::from_ptr(name.as_ptr()).to_str().map_err(io::Error::other)?.to_owned(),
            code => return Err(io::Error::from_raw_os_error(code)),
        }
    };
    let master = File::from(master);
    let slave = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path)?;
    resize(&master, size)?;
    Ok((master, slave))
}

fn resize(master: &File, size: Size) -> io::Result<()> {
    let Size { cols, rows } = size.sane();
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: the descriptor is open, and the call reads one `winsize`.
    check(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) })
}

/// The person's shell in `dir`, on a terminal of its own.
fn start(dir: &Path, env: Vec<(String, String)>, size: Size) -> io::Result<(File, Child)> {
    let (master, slave) = pair(size)?;
    let mut shell = Command::new(crate::shell::shell());
    shell.current_dir(dir).envs(env).envs(shepherd_protocol::proxy::current().env_vars()).env_remove(crate::JOIN_KEY_VAR);
    // What this terminal understands (`web/src/screen.ts`), and nothing of
    // the terminal this worker may have been started in.
    shell.env("TERM", "xterm-256color").env("COLORTERM", "truecolor");
    for stale in ["COLUMNS", "LINES", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TMUX", "TMUX_PANE", "STY"] {
        shell.env_remove(stale);
    }
    shell.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave).kill_on_drop(true);
    // SAFETY: runs between fork and exec, and only makes system calls that
    // are allowed there: a session of its own, with standard input (the
    // pseudo-terminal by now) as its terminal.
    unsafe {
        shell.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((master, shell.spawn()?))
}

/// Pass on what is typed and printed until the shell ends or `input` is
/// dropped. Answers why it is over.
async fn carry(id: &str, master: File, mut child: Child, mut input: mpsc::UnboundedReceiver<Input>, say: impl Fn(Said)) -> String {
    // SAFETY: a `File` keeps its one descriptor open for as long as it is
    // there, and nothing here takes it out or closes it.
    let master = match unsafe { AsyncFd::register(master) } {
        Ok(master) => master,
        Err(e) => return format!("the terminal could not be opened: {e}"),
    };
    let shell = child.id();
    let mut waiting: VecDeque<u8> = VecDeque::new();
    let mut credit = WINDOW;
    let mut chunk = vec![0u8; MAX_CHUNK];
    // Set when the shell ended: why, and until when its last words are read.
    let mut ended: Option<(String, Instant)> = None;
    let mut printing = true;
    loop {
        if ended.is_some() && !printing {
            break;
        }
        let until = ended.as_ref().map(|(_, until)| *until);
        tokio::select! {
            what = input.recv() => match what {
                Some(Input::Typed(bytes)) => {
                    if waiting.len() + bytes.len() <= MAX_WAITING {
                        waiting.extend(bytes);
                    }
                }
                Some(Input::Credit(bytes)) => credit = credit.saturating_add(bytes).min(WINDOW),
                Some(Input::Resize(size)) => drop(resize(master.get_ref(), size)),
                None => {
                    hang_up(&master, shell, &mut child).await;
                    return "closed".into();
                }
            },
            ready = master.readable(), if printing && credit > 0 => {
                let Ok(mut ready) = ready else { printing = false; continue };
                let most = chunk.len().min(credit as usize);
                match ready.try_io(|master| master.get_ref().read(&mut chunk[..most])) {
                    Ok(Ok(0)) => printing = false,
                    Ok(Ok(n)) => {
                        // A NUL means nothing on a screen, and is not sent (see `Said::Output`).
                        let printed: Vec<u8> = chunk[..n].iter().copied().filter(|byte| *byte != 0).collect();
                        if !printed.is_empty() {
                            credit -= printed.len() as u64;
                            say(Said::Output { terminal: id.to_owned(), data: enc::b64(&printed) });
                        }
                    }
                    Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                    // Nothing has this terminal open any more.
                    Ok(Err(_)) => printing = false,
                    // All that was printed is read; what still runs in the
                    // background does not keep an ended shell's terminal.
                    Err(_) if ended.is_some() => printing = false,
                    Err(_) => {}
                }
            }
            ready = master.writable(), if !waiting.is_empty() => {
                let Ok(mut ready) = ready else { waiting.clear(); continue };
                match ready.try_io(|master| master.get_ref().write(waiting.as_slices().0)) {
                    Ok(Ok(n)) => drop(waiting.drain(..n)),
                    Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                    Ok(Err(_)) => waiting.clear(),
                    Err(_) => {}
                }
            }
            status = child.wait(), if ended.is_none() => {
                let reason = match status.map(|status| status.code()) {
                    Ok(Some(0)) => "the shell ended".to_owned(),
                    Ok(Some(code)) => format!("the shell ended with exit code {code}"),
                    Ok(None) => "the shell was ended by a signal".to_owned(),
                    Err(e) => format!("the shell was lost: {e}"),
                };
                ended = Some((reason, Instant::now() + DRAIN));
            }
            _ = async { tokio::time::sleep_until(until.unwrap()).await }, if until.is_some() => break,
        }
    }
    ended.map(|(reason, _)| reason).unwrap_or_default()
}

/// End a shell and what runs in front in it, as closing a terminal's window
/// does; what does not listen is ended the hard way.
async fn hang_up(master: &AsyncFd<File>, shell: Option<u32>, child: &mut Child) {
    use crate::proc::{SIGHUP, SIGKILL, signal};
    // SAFETY: the descriptor is open; the call answers a number.
    let front = u32::try_from(unsafe { libc::tcgetpgrp(master.get_ref().as_raw_fd()) }).ok().filter(|front| Some(*front) != shell);
    signal(front, SIGHUP);
    signal(shell, SIGHUP);
    let _ = tokio::time::timeout(HANGUP_GRACE, child.wait()).await;
    signal(front, SIGKILL);
    if child.try_wait().is_ok_and(|status| status.is_none()) {
        signal(shell, SIGKILL);
        let _ = child.wait().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size { cols: 80, rows: 24 };

    struct Opened {
        terminals: Arc<Terminals>,
        said: mpsc::UnboundedReceiver<ToServer>,
        printed: String,
    }

    impl Opened {
        fn new() -> Opened {
            let (out, said) = mpsc::unbounded_channel();
            let terminals = Terminals::new(out);
            terminals.connected();
            terminals.open("t1".into(), &std::env::temp_dir(), vec![("PS1".into(), "> ".into())], SIZE).unwrap();
            Opened { terminals, said, printed: String::new() }
        }

        fn type_in(&self, text: &str) {
            self.terminals.handle(Told::Input { terminal: "t1".into(), data: enc::b64(text.as_bytes()) });
        }

        /// The next thing said; what is printed is confirmed when `credit`.
        async fn next(&mut self, credit: bool) -> Option<Said> {
            let ToServer::Terminal { frame } = tokio::time::timeout(Duration::from_secs(20), self.said.recv()).await.expect("timed out")? else { panic!() };
            if let Said::Output { data, .. } = &frame {
                let bytes = enc::unb64(data).unwrap();
                self.printed.push_str(&String::from_utf8_lossy(&bytes));
                if credit {
                    self.terminals.handle(Told::Credit { terminal: "t1".into(), bytes: bytes.len() as u64 });
                }
            }
            Some(frame)
        }

        async fn until(&mut self, text: &str) {
            while !self.printed.contains(text) {
                assert!(matches!(self.next(true).await, Some(Said::Output { .. })), "it ended: {}", self.printed);
            }
        }

        async fn ended(&mut self) -> String {
            loop {
                if let Some(Said::Ended { reason, .. }) = self.next(true).await {
                    return reason;
                }
            }
        }
    }

    #[tokio::test]
    async fn a_shell_runs_on_a_terminal_of_the_size_it_is_given() {
        let mut opened = Opened::new();
        assert!(opened.terminals.any());
        assert!(opened.terminals.open("t1".into(), Path::new("/"), Vec::new(), SIZE).is_err(), "names are used once");
        assert!(opened.terminals.open("../x".into(), Path::new("/"), Vec::new(), SIZE).is_err());
        opened.type_in("test -t 0 && test -t 1 && echo a-tty-$TERM-${SHEPHERD_JOIN_KEY:-nokey}; stty size\n");
        opened.until("a-tty-xterm-256color-nokey").await;
        opened.until("24 80").await;
        opened.terminals.handle(Told::Resize { terminal: "t1".into(), size: Size { cols: 132, rows: 40 } });
        opened.type_in("stty size\n");
        opened.until("40 132").await;
        // It is the controlling terminal: ^C reaches what runs in it.
        opened.type_in("sleep 100; echo in$((1+1))terrupted\n");
        tokio::time::sleep(Duration::from_millis(500)).await;
        opened.type_in("\u{3}");
        opened.type_in("\necho next-$((40+2))\n");
        opened.until("next-42").await;
        opened.type_in("exit 3\n");
        assert_eq!(opened.ended().await, "the shell ended with exit code 3");
        assert!(!opened.terminals.any());
    }

    #[tokio::test]
    async fn a_program_that_prints_without_end_waits_for_its_reader() {
        let mut opened = Opened::new();
        opened.type_in("yes\n");
        // Nothing is confirmed: a window's worth comes, and no more.
        while tokio::time::timeout(Duration::from_millis(700), opened.next(false)).await.is_ok() {}
        assert!(opened.printed.len() as u64 <= WINDOW, "{}", opened.printed.len());
        assert!(opened.printed.len() as u64 > WINDOW / 2);
        // And it can still be interrupted.
        opened.type_in("\u{3}");
        opened.terminals.handle(Told::Credit { terminal: "t1".into(), bytes: WINDOW });
        opened.type_in("echo over-$((1+1))\n");
        opened.until("over-2").await;
    }

    #[tokio::test]
    async fn closing_it_or_losing_the_server_ends_what_runs_in_it() {
        for lose in [false, true] {
            let mut opened = Opened::new();
            opened.type_in("sh -c 'trap \"\" HUP; echo pid-$$-; sleep 60'\n");
            // The echo of what was typed has no number in it.
            let pid = loop {
                assert!(opened.next(true).await.is_some());
                let found = opened.printed.split("pid-").skip(1).filter_map(|rest| rest.split_once('-')).find_map(|(pid, _)| pid.parse::<i32>().ok());
                if let Some(pid) = found {
                    break pid;
                }
            };
            // SAFETY: signal 0 only asks whether the process is there.
            let runs = || unsafe { libc::kill(pid, 0) } == 0;
            assert!(runs());
            if lose {
                opened.terminals.disconnected();
                assert!(opened.terminals.open("t2".into(), Path::new("/"), Vec::new(), SIZE).is_err(), "nothing opens without a server");
            } else {
                opened.terminals.handle(Told::Close { terminal: "t1".into() });
                assert_eq!(opened.ended().await, "closed");
            }
            for _ in 0..80 {
                if !runs() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(!runs(), "it was ended although it ignores the hang-up");
        }
    }

    #[tokio::test]
    async fn programs_started_later_do_not_hold_the_terminal() {
        let opened = Opened::new();
        let listing = std::process::Command::new("sh").args(["-c", "ls -l /proc/self/fd 2>/dev/null || true"]).output().unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(!listing.contains("ptmx"), "{listing}");
        drop(opened);
    }
}
