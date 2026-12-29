//! Terminals: the owner's own shell in a session's folder, on the machine
//! of its worker (see `shepherd_protocol::terminal`), in the page.
//!
//! A terminal gives a signed-in owner nothing they did not have — an agent
//! or a `!` command runs anything too — so what matters is that it gives
//! nobody else anything:
//!
//! - **It belongs to the sign-in that opened it.** No other sign-in can see
//!   that it exists, and it ends with that sign-in, however that ends: what
//!   runs in it as well, not only the view of it.
//! - **Only a page of this site can type.** Typing is an ordinary request,
//!   with the checks every request that changes something has (`Origin`, a
//!   `SameSite=Strict` cookie). There is no socket for another site to open.
//! - **Nothing opens by itself.** Opening is a request of its own; no link,
//!   no tool of Shepherd's, no routine and no spoken word leads to it.
//! - **It is recorded that there was one, and nothing of what was in it.**
//!   Opening and ending are in the security log, and one that cannot be
//!   recorded is not opened. What was typed and printed is in no trace, no
//!   log and no database: it is kept in memory for the page, up to
//!   [`KEPT`], and goes with the terminal.
//! - **A worker speaks for its own terminals only**, and is held to its
//!   window: it cannot fill this server's memory.
//! - **One nobody looks at ends** after [`UNWATCHED`].
//!
//! What is printed goes to the page as it is, in an answer that does not end
//! ([`output_handler`]): plain bytes, counted, so that a page that lost its
//! connection goes on at the byte where it was. The page draws them as text
//! (`web/src/screen.ts`); nothing of them is markup or a script to it.

use crate::app::app;
use crate::http::{Api, ApiError, body, finish, param};
use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use salvo::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use shepherd_protocol::terminal::{CREDIT_EVERY, MAX_CHUNK, MAX_INPUT, Said, Size, Told, WINDOW};
use shepherd_protocol::{Request as WorkerRequest, SessionKind, enc};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// The first worker version that has terminals.
const SINCE: &str = "0.21.0";
/// Terminals open at once, of everyone together.
const MAX_OPEN: usize = 16;
/// What was printed last is kept up to here, for a page that comes (back).
/// Two windows: a reader that starts one window behind the end is never
/// overtaken, because the worker waits for it.
const KEPT: usize = 2 * WINDOW as usize;
/// How long a terminal goes on with no page showing it: as long as a `!`
/// command may run.
const UNWATCHED: Duration = Duration::from_secs(30 * 60);
/// How long it is remembered why one ended.
const REMEMBERED: Duration = Duration::from_secs(5 * 60);
/// How often is looked whether one is still to be there.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// A NUL this often tells the page (and whatever is in between) that the
/// connection lives. What is printed never has one, and it does not count.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Pages following one terminal: another tab, one that is just reloading.
const MAX_WATCHERS: usize = 8;

#[derive(Debug)]
struct Screen {
    /// The end of what was printed. `end` is how much was printed in all.
    kept: VecDeque<u8>,
    end: u64,
    /// Confirmed to the worker.
    confirmed: u64,
    /// How far the furthest page has read.
    read: u64,
    watchers: usize,
    /// Since when no page shows it.
    unwatched: Option<Instant>,
    /// Why it is over.
    over: Option<String>,
}

impl Screen {
    fn new() -> Screen {
        Screen { kept: VecDeque::new(), end: 0, confirmed: 0, read: 0, watchers: 0, unwatched: Some(Instant::now()), over: None }
    }

    /// Something was printed. An error when the worker breaks the rules.
    fn print(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        if bytes.len() > MAX_CHUNK || self.end + bytes.len() as u64 - self.confirmed > WINDOW {
            return Err("the worker sent more than it may");
        }
        if bytes.contains(&0) {
            return Err("the worker sent what is not output");
        }
        self.kept.extend(bytes);
        self.end += bytes.len() as u64;
        let excess = self.kept.len().saturating_sub(KEPT);
        self.kept.drain(..excess);
        Ok(())
    }

    /// What the worker may be told was taken: what a page has read, or all
    /// of it when there is none — a build goes on when nobody looks. In
    /// steps, except when the last page left.
    fn confirm(&mut self) -> Option<u64> {
        let taken = if self.watchers == 0 { self.end } else { self.read };
        let bytes = taken.saturating_sub(self.confirmed);
        if bytes == 0 || (self.watchers > 0 && bytes < CREDIT_EVERY) {
            return None;
        }
        self.confirmed = taken;
        Some(bytes)
    }

    /// Where a page that has read up to `from` goes on.
    fn resume(&self, from: Option<u64>) -> u64 {
        let first = self.end - (self.kept.len() as u64).min(WINDOW);
        from.filter(|from| (first..=self.end).contains(from)).unwrap_or(first)
    }

    /// What was printed after `from`, a part at a time; `None` when that is
    /// not kept any more.
    fn after(&self, from: u64) -> Option<Vec<u8>> {
        let behind = usize::try_from(self.end.checked_sub(from)?).ok()?;
        let at = self.kept.len().checked_sub(behind)?;
        Some(self.kept.range(at..).take(64 * 1024).copied().collect())
    }
}

struct Terminal {
    id: String,
    session_id: String,
    worker_id: String,
    /// The sign-in it belongs to.
    login: [u8; 32],
    screen: Mutex<Screen>,
    /// Changes when there is more to read, or when it is over.
    news: watch::Sender<()>,
}

impl Terminal {
    fn over(&self) -> Option<String> {
        self.screen.lock().unwrap().over.clone()
    }

    /// It is over. Answers whether it was not before.
    fn finish(&self, reason: &str) -> bool {
        let mut screen = self.screen.lock().unwrap();
        if screen.over.is_some() {
            return false;
        }
        screen.over = Some(reason.chars().filter(|c| !c.is_control()).take(200).collect());
        drop(screen);
        self.news.send_replace(());
        true
    }

    fn tell(&self, frame: Told) -> Result<(), String> {
        app().hub.terminal_to_worker(&self.worker_id, frame)
    }

    /// End it, with what runs in it.
    fn close(&self, reason: &str) {
        if self.finish(reason) {
            let _ = self.tell(Told::Close { terminal: self.id.clone() });
        }
    }

    fn confirm(&self, screen: &mut Screen) {
        if screen.over.is_none()
            && let Some(bytes) = screen.confirm()
        {
            let _ = self.tell(Told::Credit { terminal: self.id.clone(), bytes });
        }
    }

    fn view(&self) -> Value {
        json!({"id": self.id, "ended": self.over()})
    }
}

#[derive(Default)]
pub struct Terminals {
    open: Mutex<HashMap<String, Arc<Terminal>>>,
}

impl Terminals {
    /// A terminal as the sign-in it belongs to may have it. One of somebody
    /// else is not there, like one that never was.
    fn find(&self, id: &str, login: [u8; 32]) -> Option<Arc<Terminal>> {
        self.open.lock().unwrap().get(id).filter(|terminal| terminal.login == login).cloned()
    }

    fn of_session(&self, session_id: &str, login: [u8; 32]) -> Option<Arc<Terminal>> {
        let open = self.open.lock().unwrap();
        let mut found = open.values().filter(|terminal| terminal.session_id == session_id && terminal.login == login);
        found.next().cloned()
    }

    /// Give a terminal its place, or answer the one this session has.
    fn claim(&self, session_id: &str, worker_id: &str, login: [u8; 32]) -> Result<(Arc<Terminal>, bool), ApiError> {
        let mut open = self.open.lock().unwrap();
        // One that is over makes room for the next.
        open.retain(|_, terminal| !(terminal.session_id == session_id && terminal.login == login && terminal.over().is_some()));
        if let Some(terminal) = open.values().find(|terminal| terminal.session_id == session_id && terminal.login == login) {
            return Ok((terminal.clone(), false));
        }
        if open.values().filter(|terminal| terminal.over().is_none()).count() >= MAX_OPEN {
            return Err(ApiError::too_many(format!("{MAX_OPEN} terminals are open; close one first")));
        }
        let terminal = Arc::new(Terminal {
            id: enc::random_b32(26),
            session_id: session_id.to_owned(),
            worker_id: worker_id.to_owned(),
            login,
            screen: Mutex::new(Screen::new()),
            news: watch::Sender::new(()),
        });
        open.insert(terminal.id.clone(), terminal.clone());
        Ok((terminal, true))
    }

    /// What a worker says of one of its terminals.
    pub fn on_frame(&self, worker_id: &str, frame: Said) {
        let (Said::Output { terminal: id, .. } | Said::Ended { terminal: id, .. }) = &frame;
        let Some(terminal) = self.open.lock().unwrap().get(id).filter(|terminal| terminal.worker_id == worker_id).cloned() else { return };
        match frame {
            Said::Output { data, .. } => {
                let mut screen = terminal.screen.lock().unwrap();
                if screen.over.is_some() {
                    return;
                }
                let printed = enc::unb64(&data).ok_or("the worker sent what is not output").and_then(|bytes| screen.print(&bytes));
                match printed {
                    Ok(()) => {
                        terminal.confirm(&mut screen);
                        drop(screen);
                        terminal.news.send_replace(());
                    }
                    Err(reason) => {
                        drop(screen);
                        terminal.close(reason);
                    }
                }
            }
            Said::Ended { reason, .. } => drop(terminal.finish(&reason)),
        }
    }

    /// The link to a worker is gone, and its terminals with it.
    pub fn worker_gone(&self, worker_id: &str) {
        let gone: Vec<Arc<Terminal>> = self.open.lock().unwrap().values().filter(|terminal| terminal.worker_id == worker_id).cloned().collect();
        for terminal in gone {
            terminal.finish("the connection to the worker was lost");
        }
    }
}

/// Stays with a terminal as long as it is there: ends it when its sign-in
/// ends, its session is put away or nobody looks at it, and writes down
/// that it ended.
async fn look_after(terminal: Arc<Terminal>) {
    let mut news = terminal.news.subscribe();
    let signed_out = app().auth.ended(terminal.login);
    tokio::pin!(signed_out);
    let mut look = tokio::time::interval(LOOK_EVERY);
    let reason = loop {
        if let Some(reason) = terminal.over() {
            break reason;
        }
        tokio::select! {
            _ = &mut signed_out => terminal.close("the sign-in it was opened with ended"),
            _ = news.changed() => {}
            _ = look.tick() => {
                if app().hub.session(&terminal.session_id).is_none_or(|session| session.archived_at.is_some()) {
                    terminal.close("the session was put away");
                } else if terminal.screen.lock().unwrap().unwatched.is_some_and(|since| since.elapsed() > UNWATCHED) {
                    terminal.close("nobody looked at it for half an hour");
                }
            }
        }
    };
    let detail = format!("{}: {reason}", terminal.session_id);
    app().hub.db.write_behind(move |c| crate::store::audit(c, "owner", "terminal.ended", &detail), |_| {});
    tokio::time::sleep(REMEMBERED).await;
    app().terminals.open.lock().unwrap().remove(&terminal.id);
}

// ---------------------------------------------------------------------------
// the owner's API
// ---------------------------------------------------------------------------

fn login(req: &Request) -> Result<[u8; 32], ApiError> {
    app().auth.stream_login(req).ok_or_else(|| ApiError::unauthorized("sign in required"))
}

/// The terminal a request names, if it is this sign-in's.
fn named(req: &Request) -> Result<Arc<Terminal>, ApiError> {
    app().terminals.find(&param(req, "terminal")?, login(req)?).ok_or_else(|| ApiError::not_found("that terminal is not there any more"))
}

/// The same, still open.
fn live(req: &Request) -> Result<Arc<Terminal>, ApiError> {
    let terminal = named(req)?;
    match terminal.over() {
        Some(_) => Err(ApiError::not_found("that terminal is not there any more")),
        None => Ok(terminal),
    }
}

/// `GET /api/sessions/{id}/terminal` — the terminal this sign-in has there.
async fn find(req: &mut Request) -> Api {
    let terminal = app().terminals.of_session(&param(req, "id")?, login(req)?);
    Ok(json!({"terminal": terminal.map(|terminal| terminal.view())}))
}
crate::endpoint!(find_handler => find);

/// `POST /api/sessions/{id}/terminal` — open one, or answer the one there is.
async fn open(req: &mut Request) -> Api {
    let login = login(req)?;
    let session_id = param(req, "id")?;
    let size: Size = body(req).await?;
    let hub = &app().hub;
    let session = hub.session(&session_id).ok_or_else(|| ApiError::not_found("unknown session"))?;
    if session.kind != SessionKind::Coding {
        return Err("a terminal opens in the folder of a coding session; Shepherd has none".into());
    }
    if session.archived_at.is_some() {
        return Err("this session is archived; restore it to open a terminal in its folder".into());
    }
    hub.worker_can(&session.worker_id, SINCE, "open a terminal").map_err(ApiError::unavailable)?;
    let (terminal, new) = app().terminals.claim(&session_id, &session.worker_id, login)?;
    if !new {
        return Ok(json!({"terminal": terminal.view()}));
    }
    // From here on it is looked after, also when this request is given up.
    tokio::spawn(look_after(terminal.clone()));
    let detail = format!("{session_id} on {}", session.worker_id);
    let opened = match hub.db.write(move |c| crate::store::audit(c, "owner", "terminal.opened", &detail)).await {
        Ok(_) => {
            let request = WorkerRequest::TerminalOpen { session_id, terminal: terminal.id.clone(), size: size.sane() };
            hub.request(&session.worker_id, request, Duration::from_secs(20)).await
        }
        Err(e) => Err(format!("it could not be written to the security log: {e}")),
    };
    if let Err(message) = opened {
        // Also when no answer came: it may have opened all the same.
        terminal.close("it did not open");
        app().terminals.open.lock().unwrap().remove(&terminal.id);
        return Err(crate::files::worker_error(message));
    }
    Ok(json!({"terminal": terminal.view()}))
}
crate::endpoint!(open_handler => open);

#[derive(Deserialize)]
struct Typed {
    data: String,
}

/// `POST /api/terminals/{terminal}/input` — type into it.
async fn input(req: &mut Request) -> Api {
    let terminal = live(req)?;
    let Typed { data } = body(req).await?;
    if data.len() > MAX_INPUT {
        return Err(ApiError::bad("that is too much to type at once"));
    }
    terminal.tell(Told::Input { terminal: terminal.id.clone(), data: enc::b64(data.as_bytes()) }).map_err(ApiError::unavailable)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(input_handler => input);

/// `POST /api/terminals/{terminal}/size`
async fn size(req: &mut Request) -> Api {
    let terminal = live(req)?;
    let size: Size = body(req).await?;
    terminal.tell(Told::Resize { terminal: terminal.id.clone(), size: size.sane() }).map_err(ApiError::unavailable)?;
    Ok(json!({"ok": true}))
}
crate::endpoint!(size_handler => size);

/// `DELETE /api/terminals/{terminal}` — end it, with what runs in it.
async fn close(req: &mut Request) -> Api {
    named(req)?.close("closed");
    Ok(json!({"ok": true}))
}
crate::endpoint!(close_handler => close);

/// A page that shows a terminal, for as long as it does.
struct Watcher(Arc<Terminal>);

impl Watcher {
    /// Also answers from where on it is told what was printed.
    fn new(terminal: Arc<Terminal>, from: Option<u64>) -> Result<(Watcher, u64), ApiError> {
        let mut screen = terminal.screen.lock().unwrap();
        if screen.watchers >= MAX_WATCHERS {
            return Err(ApiError::too_many("this terminal is open in too many tabs"));
        }
        screen.watchers += 1;
        screen.unwatched = None;
        // What was confirmed without a reader does not wait for this one.
        screen.read = screen.read.max(screen.confirmed);
        let from = screen.resume(from);
        drop(screen);
        Ok((Watcher(terminal), from))
    }

    fn read(&self, upto: u64) {
        let mut screen = self.0.screen.lock().unwrap();
        screen.read = screen.read.max(upto);
        self.0.confirm(&mut screen);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let mut screen = self.0.screen.lock().unwrap();
        screen.watchers -= 1;
        if screen.watchers == 0 {
            screen.unwatched = Some(Instant::now());
            self.0.confirm(&mut screen);
        }
    }
}

/// `GET /api/terminals/{terminal}/output?from=` — what is printed, as bytes,
/// from the byte `from` on; the answer goes on until the terminal ends.
/// `x-terminal-from` says where it really starts: the page asked for the
/// first time, or for something that is not kept any more. `x-terminal-end`
/// is how much was printed by now: what a program asked of the terminal
/// before that is not to be answered again.
#[handler]
pub async fn output_handler(req: &mut Request, res: &mut Response) {
    let opened = named(req).and_then(|terminal| Watcher::new(terminal, req.query::<u64>("from")));
    let (watcher, mut at) = match opened {
        Ok(opened) => opened,
        Err(error) => return finish(res, Err(error)),
    };
    let _ = res.add_header(CONTENT_TYPE, "application/octet-stream", true);
    let _ = res.add_header(CACHE_CONTROL, "no-store", true);
    let _ = res.add_header("content-security-policy", "sandbox; default-src 'none'", true);
    let _ = res.add_header("content-disposition", "attachment", true);
    let _ = res.add_header("x-accel-buffering", "no", true);
    let _ = res.add_header("x-terminal-from", at.to_string(), true);
    let _ = res.add_header("x-terminal-end", watcher.0.screen.lock().unwrap().end.to_string(), true);
    let mut out = res.channel();
    tokio::spawn(async move {
        let terminal = watcher.0.clone();
        let mut news = terminal.news.subscribe();
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        let follow = async {
            loop {
                news.borrow_and_update();
                let (part, over) = {
                    let screen = terminal.screen.lock().unwrap();
                    (screen.after(at), screen.over.is_some())
                };
                // Not kept any more: the page asks again, and starts over.
                let Some(part) = part else { return };
                if !part.is_empty() {
                    let upto = at + part.len() as u64;
                    if out.send_data(part).await.is_err() {
                        return;
                    }
                    at = upto;
                    watcher.read(at);
                    continue;
                }
                if over {
                    return;
                }
                tokio::select! {
                    _ = news.changed() => {}
                    _ = keepalive.tick() => if out.send_data(vec![0u8]).await.is_err() { return },
                }
            }
        };
        // The end of the sign-in ends this at once, also when it is stuck
        // on a page that does not read.
        tokio::select! {
            _ = follow => {}
            _ = app().auth.ended(terminal.login) => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_is_held_to_its_window() {
        let mut screen = Screen::new();
        screen.watchers = 1;
        let part = vec![b'x'; MAX_CHUNK];
        for _ in 0..WINDOW as usize / MAX_CHUNK {
            screen.print(&part).unwrap();
            assert_eq!(screen.confirm(), None, "nobody read it yet");
        }
        assert!(screen.print(b"x").is_err());
        // The page read a little, and then enough to say so.
        screen.read = 100;
        assert_eq!(screen.confirm(), None);
        screen.read = CREDIT_EVERY;
        assert_eq!(screen.confirm(), Some(CREDIT_EVERY));
        screen.print(&part).unwrap();
        // The page left: a program goes on without one.
        screen.watchers = 0;
        assert_eq!(screen.confirm(), Some(screen.end - CREDIT_EVERY));
        assert!(Screen::new().print(&vec![b'x'; MAX_CHUNK + 1]).is_err());
        assert!(Screen::new().print(b"a\0b").is_err());
    }

    #[test]
    fn a_page_goes_on_where_it_was_and_memory_is_bounded() {
        let mut screen = Screen::new();
        screen.print(b"hello ").unwrap();
        assert_eq!((screen.resume(None), screen.resume(Some(4)), screen.resume(Some(7))), (0, 4, 0));
        screen.print(b"world").unwrap();
        assert_eq!(screen.after(4).unwrap(), b"o world");
        assert_eq!(screen.after(11).unwrap(), b"");
        assert_eq!(screen.after(12), None);
        for n in 0..100u8 {
            screen.print(&vec![b'a' + n % 26; MAX_CHUNK]).unwrap();
            screen.confirm();
        }
        assert_eq!(screen.kept.len(), KEPT);
        assert_eq!(screen.after(4), None, "it is not kept any more");
        // Whoever starts now is a window behind at most, so that what comes
        // while it reads that does not overtake it.
        assert_eq!(screen.resume(Some(4)), screen.end - WINDOW);
        let from = screen.resume(None);
        screen.watchers = 1;
        screen.read = screen.confirmed;
        while screen.print(&vec![b'z'; MAX_CHUNK]).is_ok() {}
        assert!(screen.after(from).is_some());
    }

    #[test]
    fn a_terminal_is_only_there_for_its_own_sign_in() {
        let terminals = Terminals::default();
        let (mine, new) = terminals.claim("s1", "w1", [1; 32]).unwrap_or_else(|_| panic!());
        assert!(new);
        assert!(terminals.find(&mine.id, [1; 32]).is_some() && terminals.find(&mine.id, [2; 32]).is_none());
        assert!(terminals.of_session("s1", [2; 32]).is_none());
        // Asking twice answers the same one; another sign-in gets its own.
        assert!(!terminals.claim("s1", "w1", [1; 32]).unwrap_or_else(|_| panic!()).1);
        let (other, _) = terminals.claim("s1", "w1", [2; 32]).unwrap_or_else(|_| panic!());
        assert_ne!(other.id, mine.id);
        // Another worker cannot speak for it.
        terminals.on_frame("w2", Said::Ended { terminal: mine.id.clone(), reason: "gone".into() });
        assert_eq!(mine.over(), None);
        terminals.on_frame("w1", Said::Ended { terminal: mine.id.clone(), reason: "the shell\x1b ended".into() });
        assert_eq!(mine.over().unwrap(), "the shell ended");
        assert!(terminals.claim("s1", "w1", [1; 32]).unwrap_or_else(|_| panic!()).1, "one that is over makes room");
        for n in 0..MAX_OPEN {
            let _ = terminals.claim(&format!("more{n}"), "w1", [1; 32]);
        }
        assert!(terminals.claim("too many", "w1", [1; 32]).is_err());
        terminals.worker_gone("w1");
        assert!(other.over().is_some());
    }
}
