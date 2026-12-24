//! This machine's end of forwarded ports (see `shepherd_protocol::forward`).
//!
//! A worker can be either end of a forward, and both at once for different
//! ones:
//!
//! - **listener**: it accepts connections on `127.0.0.1:<port>` for the
//!   forwards the server names, and nothing else decides where they lead;
//! - **dialer**: it connects to a port of this machine when the server asks.
//!   Only ever to this machine itself (`127.0.0.1`, or `::1` for a program
//!   that listens there only): a forward is a way to look at what runs
//!   here, not a way into the network this machine is on.
//!
//! Both only happen on the say-so of the server this worker pinned, over
//! the link that proved it: nothing on the network can make a worker listen
//! or connect.
//!
//! Every connection is a stream with two directions that do not wait for
//! each other, as with TCP itself: a program that sends without reading is
//! held up by its own window, not by ours.

use shepherd_protocol::forward::{CREDIT_EVERY, Frame, Listen, MAX_CHUNK, MIN_LOCAL_PORT, WINDOW, new_stream_id, stream_id_ok};
use shepherd_protocol::{ToServer, enc};
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

/// Connections forwarded through one worker at a time. A page opens a
/// handful; hundreds means something is wrong.
const MAX_STREAMS: usize = 512;
/// Forwards one worker listens for.
const MAX_LISTENERS: usize = 64;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// What arrives for a stream, in order.
enum Incoming {
    Data(Vec<u8>),
    /// The other side has nothing more to send.
    Eof,
    /// The other side is done with the stream. In the queue like the bytes
    /// before it, which were sent first and are written first.
    Close,
}

struct Stream {
    incoming: mpsc::UnboundedSender<Incoming>,
    /// Bytes this side may still send.
    credit: AtomicU64,
    /// Woken when there is credit again.
    credited: Notify,
    /// Bytes that arrived and are not written to the socket yet.
    pending: AtomicU64,
    task: Mutex<Option<JoinHandle<()>>>,
}

struct Listener {
    port: u16,
    /// Why it does not listen; `None` when it does.
    error: Option<String>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

pub struct Forwarding {
    out: mpsc::UnboundedSender<ToServer>,
    /// Whether the link to the server is up: without it a connection leads nowhere.
    online: AtomicBool,
    listeners: Mutex<HashMap<String, Listener>>,
    streams: Mutex<HashMap<String, Arc<Stream>>>,
}

impl Forwarding {
    pub fn new(out: mpsc::UnboundedSender<ToServer>) -> Arc<Forwarding> {
        Arc::new(Forwarding { out, online: AtomicBool::new(false), listeners: Mutex::default(), streams: Mutex::default() })
    }

    fn send(&self, frame: Frame) {
        if self.online.load(Ordering::SeqCst) {
            let _ = self.out.send(ToServer::Forward { frame });
        }
    }

    /// The link to the server is up.
    pub fn connected(&self) {
        self.online.store(true, Ordering::SeqCst);
    }

    /// The link to the server dropped: every connection that went over it
    /// is over. What is listened for stays, and is confirmed or changed by
    /// the server when the link is back.
    pub fn disconnected(&self) {
        self.online.store(false, Ordering::SeqCst);
        let streams = std::mem::take(&mut *self.streams.lock().unwrap());
        for stream in streams.values() {
            stream.stop();
        }
    }

    /// How many connections are being forwarded right now.
    pub fn streams(&self) -> usize {
        self.streams.lock().unwrap().len()
    }

    /// Handle a frame from the server.
    pub async fn handle(self: &Arc<Self>, frame: Frame) {
        match frame {
            Frame::Listen { forwards } => self.listen(forwards).await,
            Frame::Dial { stream, port } => self.dial(stream, port),
            Frame::Data { stream, data } => {
                let Some(state) = self.stream(&stream) else { return };
                let accepted = enc::unb64(&data).filter(|bytes| bytes.len() <= MAX_CHUNK).filter(|bytes| {
                    // More than the window allows: the other end does not
                    // keep to the rules, and memory is not its to fill.
                    state.pending.fetch_add(bytes.len() as u64, Ordering::SeqCst) + bytes.len() as u64 <= WINDOW
                });
                match accepted {
                    Some(bytes) => drop(state.incoming.send(Incoming::Data(bytes))),
                    None => self.close(&stream, Some("the connection sent more than it may")),
                }
            }
            Frame::Credit { stream, bytes } => {
                if let Some(state) = self.stream(&stream) {
                    let _ = state.credit.try_update(Ordering::SeqCst, Ordering::SeqCst, |credit| Some(credit.saturating_add(bytes).min(WINDOW)));
                    state.credited.notify_one();
                }
            }
            Frame::Eof { stream } => {
                if let Some(state) = self.stream(&stream) {
                    let _ = state.incoming.send(Incoming::Eof);
                }
            }
            // Ended in good order: after what is still to be written.
            Frame::Close { stream, error: None } => {
                if let Some(state) = self.stream(&stream) {
                    let _ = state.incoming.send(Incoming::Close);
                }
            }
            Frame::Close { stream, error: Some(_) } => {
                if let Some(state) = self.streams.lock().unwrap().remove(&stream) {
                    state.stop();
                }
            }
            // What a listener says; a worker is never told.
            Frame::Listening { .. } | Frame::Open { .. } => {}
        }
    }

    fn stream(&self, id: &str) -> Option<Arc<Stream>> {
        self.streams.lock().unwrap().get(id).cloned()
    }

    /// End a stream from this side, and say so.
    fn close(&self, id: &str, error: Option<&str>) {
        if let Some(state) = self.streams.lock().unwrap().remove(id) {
            state.stop();
            self.send(Frame::Close { stream: id.to_owned(), error: error.map(str::to_owned) });
        }
    }

    /// Give a new stream its place, unless there are too many.
    fn register(&self, id: &str) -> Option<(Arc<Stream>, mpsc::UnboundedReceiver<Incoming>)> {
        let (incoming, rx) = mpsc::unbounded_channel();
        let state = Arc::new(Stream { incoming, credit: AtomicU64::new(WINDOW), credited: Notify::new(), pending: AtomicU64::new(0), task: Mutex::new(None) });
        let mut streams = self.streams.lock().unwrap();
        if streams.len() >= MAX_STREAMS || streams.contains_key(id) {
            return None;
        }
        streams.insert(id.to_owned(), state.clone());
        Some((state, rx))
    }

    // ---- listening ----------------------------------------------------------

    /// Listen for exactly these forwards, and say for each how that went.
    async fn listen(self: &Arc<Self>, wanted: Vec<Listen>) {
        let wanted: Vec<Listen> = wanted.into_iter().take(MAX_LISTENERS).collect();
        // Stop first: a port that moved from one forward to another is free
        // by the time it is bound again.
        self.listeners.lock().unwrap().retain(|id, listener| wanted.iter().any(|w| &w.id == id && w.port == listener.port));
        for forward in wanted {
            let known = self.listeners.lock().unwrap().get(&forward.id).map(|listener| listener.error.clone());
            let error = match known {
                // A failed one is tried again: the port may be free now.
                Some(None) => None,
                _ => {
                    let listener = self.bind(&forward).await;
                    let error = listener.error.clone();
                    self.listeners.lock().unwrap().insert(forward.id.clone(), listener);
                    error
                }
            };
            self.send(Frame::Listening { id: forward.id, error });
        }
    }

    async fn bind(self: &Arc<Self>, forward: &Listen) -> Listener {
        let failed = |error: String| Listener { port: forward.port, error: Some(error), tasks: Vec::new() };
        if forward.port < MIN_LOCAL_PORT {
            return failed(format!("port {} is below {MIN_LOCAL_PORT}: those belong to the system", forward.port));
        }
        // On this machine only: never on an address others can reach.
        let v4 = match TcpListener::bind((Ipv4Addr::LOCALHOST, forward.port)).await {
            Ok(listener) => listener,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return failed(format!("port {} is in use on this machine", forward.port)),
            Err(e) => return failed(format!("cannot listen on port {}: {e}", forward.port)),
        };
        // `localhost` is also `::1`, and some programs try only that.
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, forward.port)).await.ok();
        let tasks = [Some(v4), v6].into_iter().flatten().map(|listener| tokio::spawn(self.clone().accept(listener, forward.id.clone()))).collect();
        shepherd_protocol::info!("forwarding localhost:{} ({})", forward.port, forward.label);
        Listener { port: forward.port, error: None, tasks }
    }

    async fn accept(self: Arc<Self>, listener: TcpListener, forward: String) {
        loop {
            let socket = match listener.accept().await {
                Ok((socket, _)) => socket,
                Err(_) => {
                    // Out of descriptors, most likely: not a reason to spin.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !self.online.load(Ordering::SeqCst) {
                continue;
            }
            let id = new_stream_id();
            // Too many at once: this one is closed again.
            let Some((state, rx)) = self.register(&id) else { continue };
            self.send(Frame::Open { stream: id.clone(), forward: forward.clone() });
            let task = tokio::spawn(self.clone().run(id, state.clone(), rx, async move { Ok(socket) }));
            state.started(task);
        }
    }

    // ---- dialing ------------------------------------------------------------

    fn dial(self: &Arc<Self>, id: String, port: u16) {
        let refuse = |error: &str| self.send(Frame::Close { stream: id.clone(), error: Some(error.to_owned()) });
        if !stream_id_ok(&id) || port == 0 {
            return refuse("not a connection that can be made");
        }
        let Some((state, rx)) = self.register(&id) else {
            return refuse("too many connections are being forwarded through this worker");
        };
        let task = tokio::spawn(self.clone().run(id, state.clone(), rx, connect(port)));
        state.started(task);
    }

    // ---- a stream -----------------------------------------------------------

    /// Carry one stream until both its directions are done, or one fails.
    async fn run(
        self: Arc<Self>,
        id: String,
        state: Arc<Stream>,
        mut incoming: mpsc::UnboundedReceiver<Incoming>,
        socket: impl Future<Output = Result<TcpStream, String>>,
    ) {
        let outcome = async {
            let socket = socket.await.map_err(Some)?;
            let _ = socket.set_nodelay(true);
            let (mut reader, mut writer) = socket.into_split();
            let up = async {
                let mut buffer = vec![0u8; MAX_CHUNK];
                loop {
                    let allowed = state.credit().await.min(MAX_CHUNK as u64) as usize;
                    let n = reader.read(&mut buffer[..allowed]).await.map_err(|e| Some(e.to_string()))?;
                    if n == 0 {
                        self.send(Frame::Eof { stream: id.clone() });
                        return Ok::<(), Option<String>>(());
                    }
                    state.credit.fetch_sub(n as u64, Ordering::SeqCst);
                    self.send(Frame::Data { stream: id.clone(), data: enc::b64(&buffer[..n]) });
                }
            };
            let down = async {
                let mut written = 0u64;
                while let Some(part) = incoming.recv().await {
                    let bytes = match part {
                        Incoming::Data(bytes) => bytes,
                        Incoming::Eof => {
                            let _ = writer.shutdown().await;
                            break;
                        }
                        // Over, whatever this side still had to send.
                        Incoming::Close => return Err(None),
                    };
                    writer.write_all(&bytes).await.map_err(|e| Some(e.to_string()))?;
                    state.pending.fetch_sub(bytes.len() as u64, Ordering::SeqCst);
                    written += bytes.len() as u64;
                    if written >= CREDIT_EVERY {
                        self.send(Frame::Credit { stream: id.clone(), bytes: written });
                        written = 0;
                    }
                }
                Ok(())
            };
            tokio::try_join!(up, down).map(drop)
        }
        .await;
        // Unless it was ended from the other side meanwhile.
        if self.streams.lock().unwrap().remove(&id).is_some() {
            self.send(Frame::Close { stream: id, error: outcome.err().flatten() });
        }
    }
}

impl Stream {
    fn started(&self, task: JoinHandle<()>) {
        *self.task.lock().unwrap() = Some(task);
    }

    /// End the stream's task, and with it the connection.
    fn stop(&self) {
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
    }

    /// Wait until this side may send, and say how much.
    async fn credit(&self) -> u64 {
        loop {
            let waiting = self.credited.notified();
            let credit = self.credit.load(Ordering::SeqCst);
            if credit > 0 {
                return credit;
            }
            waiting.await;
        }
    }
}

/// Connect to a port of this machine.
async fn connect(port: u16) -> Result<TcpStream, String> {
    let attempt = async {
        match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
            Ok(socket) => Ok(socket),
            // A program that listens on `localhost` may only be on `::1`.
            Err(first) => TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.map_err(|_| first),
        }
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
        Ok(Ok(socket)) => Ok(socket),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => Err(format!("nothing listens on port {port}")),
        Ok(Err(e)) => Err(format!("cannot connect to port {port}: {e}")),
        Err(_) => Err(format!("port {port} did not answer in time")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A port nobody listens on (it was free a moment ago).
    async fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap().local_addr().unwrap().port()
    }

    /// Two workers and the least a server does between them: a connection
    /// the listener opens is one the dialer is told to make, and everything
    /// else is passed on. Returns the frames each said, for looking at.
    fn pair(target: u16) -> (Arc<Forwarding>, Arc<Forwarding>, Arc<Mutex<Vec<Frame>>>) {
        let (to_server_a, mut from_a) = mpsc::unbounded_channel();
        let (to_server_b, mut from_b) = mpsc::unbounded_channel();
        let (listener, dialer) = (Forwarding::new(to_server_a), Forwarding::new(to_server_b));
        listener.connected();
        dialer.connected();
        let said = Arc::new(Mutex::new(Vec::new()));
        let (to_dialer, log) = (dialer.clone(), said.clone());
        tokio::spawn(async move {
            while let Some(ToServer::Forward { frame }) = from_a.recv().await {
                log.lock().unwrap().push(frame.clone());
                match frame {
                    Frame::Open { stream, .. } => to_dialer.handle(Frame::Dial { stream, port: target }).await,
                    Frame::Listening { .. } => {}
                    other => to_dialer.handle(other).await,
                }
            }
        });
        let to_listener = listener.clone();
        tokio::spawn(async move {
            while let Some(ToServer::Forward { frame }) = from_b.recv().await {
                to_listener.handle(frame).await;
            }
        });
        (listener, dialer, said)
    }

    /// What the listener said of its forwards so far, once it said it of
    /// `count` of them: `(forward, why not)`.
    async fn listening(said: &Mutex<Vec<Frame>>, count: usize) -> Vec<(String, String)> {
        for _ in 0..200 {
            let all: Vec<(String, String)> = said
                .lock()
                .unwrap()
                .iter()
                .filter_map(|f| if let Frame::Listening { id, error } = f { Some((id.clone(), error.clone().unwrap_or_default())) } else { None })
                .collect();
            if all.len() >= count {
                return all;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the listener did not say how listening went");
    }

    /// Have it listen on ports that were let go of just now, the first of
    /// them at least. Not always at once: a process that another test starts
    /// has a copy of every socket until it runs its program.
    async fn listens(listener: &Arc<Forwarding>, said: &Mutex<Vec<Frame>>, forwards: Vec<Listen>) -> Vec<(String, String)> {
        for _ in 0..100 {
            said.lock().unwrap().clear();
            listener.handle(Frame::Listen { forwards: forwards.clone() }).await;
            let went = listening(said, forwards.len()).await;
            if went[0].1.is_empty() {
                return went;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the port stays in use");
    }

    async fn settled(forwarding: &Forwarding) {
        for _ in 0..200 {
            if forwarding.streams() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} streams are still open", forwarding.streams());
    }

    #[tokio::test]
    async fn a_port_of_one_worker_is_localhost_on_another() {
        // The program being looked at: answers each connection with what it
        // was sent, twice over, once the sender is done.
        let program = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let target = program.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = program.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut sent = Vec::new();
                    socket.read_to_end(&mut sent).await.unwrap();
                    socket.write_all(&sent).await.unwrap();
                    socket.write_all(&sent).await.unwrap();
                });
            }
        });

        let (listener, dialer, said) = pair(target);
        let local = free_port().await;
        let forwards = vec![Listen { id: "fwd_1".into(), port: local, label: "the program".into() }];
        assert_eq!(listens(&listener, &said, forwards).await, [("fwd_1".to_owned(), String::new())]);

        // Several megabytes each way: many windows' worth, so the credits
        // have to keep it going, and nothing may arrive changed.
        let payload: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let mut clients = Vec::new();
        for _ in 0..3 {
            let payload = payload.clone();
            clients.push(tokio::spawn(async move {
                let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local)).await.unwrap();
                socket.write_all(&payload).await.unwrap();
                // Done sending; the answer still has to come.
                socket.shutdown().await.unwrap();
                let mut answer = Vec::new();
                socket.read_to_end(&mut answer).await.unwrap();
                assert_eq!(answer.len(), payload.len() * 2);
                assert!(answer[..payload.len()] == payload[..] && answer[payload.len()..] == payload[..]);
            }));
        }
        for client in clients {
            tokio::time::timeout(Duration::from_secs(30), client).await.expect("in time").unwrap();
        }
        // Nothing is left behind on either side.
        settled(&listener).await;
        settled(&dialer).await;

        // The same list again changes nothing; an empty one stops listening.
        listener.handle(Frame::Listen { forwards: vec![Listen { id: "fwd_1".into(), port: local, label: String::new() }] }).await;
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, local)).await.is_ok());
        listener.handle(Frame::Listen { forwards: Vec::new() }).await;
        let stopped = async {
            while TcpStream::connect((Ipv4Addr::LOCALHOST, local)).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), stopped).await.expect("it stops listening");
    }

    #[tokio::test]
    async fn a_port_nothing_listens_on_ends_the_connection() {
        let (listener, dialer, said) = pair(free_port().await);
        let local = free_port().await;
        listens(&listener, &said, vec![Listen { id: "fwd_1".into(), port: local, label: String::new() }]).await;
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, local)).await.unwrap();
        let mut answer = Vec::new();
        // Closed, with or without a reset: nothing ever arrives.
        let _ = tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut answer)).await.expect("in time");
        assert!(answer.is_empty());
        settled(&listener).await;
        settled(&dialer).await;
    }

    #[tokio::test]
    async fn a_listener_says_why_it_cannot_listen() {
        let (listener, _dialer, said) = pair(1);
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let forwards = vec![Listen { id: "fwd_taken".into(), port, label: String::new() }, Listen { id: "fwd_low".into(), port: 80, label: String::new() }];
        listener.handle(Frame::Listen { forwards: forwards.clone() }).await;
        let first = listening(&said, 2).await;
        assert!(first[0].1.contains("in use"), "{first:?}");
        assert!(first[1].1.contains("below 1024"), "{first:?}");
        // Asked again once the port is free, it listens.
        drop(taken);
        let again = listens(&listener, &said, forwards).await;
        assert_eq!(again[0], ("fwd_taken".to_owned(), String::new()));
    }

    #[tokio::test]
    async fn a_sender_that_ignores_its_window_is_cut_off() {
        let program = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = program.local_addr().unwrap().port();
        let (out, mut said) = mpsc::unbounded_channel();
        let dialer = Forwarding::new(out);
        dialer.connected();
        let stream = new_stream_id();
        dialer.handle(Frame::Dial { stream: stream.clone(), port }).await;
        // The program never reads, so nothing sent is ever written.
        let (_held, _) = program.accept().await.unwrap();
        let part = enc::b64(&vec![7u8; MAX_CHUNK]);
        for _ in 0..(WINDOW as usize / MAX_CHUNK) * 40 {
            dialer.handle(Frame::Data { stream: stream.clone(), data: part.clone() }).await;
        }
        let closed = async {
            loop {
                if let Some(ToServer::Forward { frame: Frame::Close { error, .. } }) = said.recv().await {
                    return error;
                }
            }
        };
        let error = tokio::time::timeout(Duration::from_secs(5), closed).await.expect("in time");
        assert!(error.unwrap_or_default().contains("more than it may"));
        assert_eq!(dialer.streams(), 0);
    }

    #[tokio::test]
    async fn only_names_that_are_names_and_ports_that_are_ports() {
        let (out, mut said) = mpsc::unbounded_channel();
        let dialer = Forwarding::new(out);
        dialer.connected();
        dialer.handle(Frame::Dial { stream: "../x".into(), port: 80 }).await;
        dialer.handle(Frame::Dial { stream: new_stream_id(), port: 0 }).await;
        for _ in 0..2 {
            assert!(matches!(said.recv().await, Some(ToServer::Forward { frame: Frame::Close { error: Some(_), .. } })));
        }
        assert_eq!(dialer.streams(), 0);
    }
}
