//! What someone who has not signed in can make the server hold.
//!
//! The port is open to everyone who can reach it, and everything that
//! arrives is a stranger until it proves otherwise. A stranger can always
//! send requests; what it must not be able to do is *keep* something of the
//! server's with no further effort — a connection, a place in a queue, a
//! line in a log — until there is none left for the owner and the workers.
//! The rules, in one place:
//!
//! - **Nothing waits for a stranger without a deadline.** A request's head,
//!   its body and a stalled answer each have one ([`connection_timeouts`],
//!   [`BODY_DEADLINE`]).
//! - **Connections are counted**, and the count stays well below what the
//!   process may open, so a flood can never take the descriptors the
//!   database, the workers and the agents need ([`max_connections`]).
//! - **A place a stranger only waits in goes to the next one in need**
//!   ([`Places`]): being first is not a way to keep others out. There are
//!   two kinds of waiting a stranger can make the server do — for the body
//!   of a request and for the first word on the worker link — and together
//!   they have fewer places than there are connections, so holding places
//!   can never fill the server up.
//! - **What is written down about strangers has a budget** ([`PerMinute`]).
//!
//! What is deliberately *not* here is a limit per client address. Behind
//! the TLS proxy this server needs for passkeys, every connection comes
//! from the proxy; telling clients apart is the proxy's job. And a limit
//! shared by all strangers is a lock any one of them can hold — which is
//! why sign-in keeps no state per attempt at all (see `auth.rs`).

use salvo::fuse::FuseConfig;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// A JSON request must have arrived in full within this time. These bodies
/// are small (see `http.rs`), so this never concerns an honest client; it
/// is what ends a request whose body is announced and then trickles in.
pub const BODY_DEADLINE: Duration = Duration::from_secs(15);
/// Longest pause in a request body of any size (an upload on a bad link
/// still makes progress; one that stopped is over).
const BODY_GAP: Duration = Duration::from_secs(30);
/// Longest an answer may wait for a client that does not read it.
const WRITE_STALL: Duration = Duration::from_secs(60);

/// Requests of strangers whose body the server may be waiting for at once.
/// An honest request brings its body along and waits for nothing.
pub const STRANGER_BODIES: usize = 64;
/// Sockets on the worker link that may be open without having said who
/// they are. A worker answers the challenge within a round trip, so
/// keeping workers out takes filling every place again faster than that,
/// over and over; sockets that are merely held open achieve nothing.
pub const SILENT_WORKER_SOCKETS: usize = 256;

/// Connections served at once, when the process may open enough files.
const MAX_CONNECTIONS: usize = 4096;
/// And at least: what strangers can hold by waiting, and then room for the
/// owner's browsers and the workers.
const MIN_CONNECTIONS: usize = STRANGER_BODIES + SILENT_WORKER_SOCKETS + 128;
/// What a process may open when the system does not say.
const USUAL_DESCRIPTORS: usize = 1024;

/// The deadlines every connection lives by. The framework's own defaults
/// bound the request head (30 s, which is also how long a connection may
/// sit idle between requests); added here are the body and the answer.
/// There is no limit on a connection being quiet while a request is being
/// answered: asking a worker something takes as long as it takes. The
/// worker link is exempt once it is a WebSocket; it has its own rules
/// (`ws.rs`).
pub fn connection_timeouts() -> FuseConfig {
    FuseConfig::default().with_request_body_timeout(BODY_GAP).with_write_stall_timeout(WRITE_STALL)
}

/// How many connections to serve at once: half of what the process may
/// open, so the other half is always there for the database, the files
/// being served and the agents the built-in worker runs. Further
/// connections wait in the system's queue until one ends.
pub fn max_connections() -> usize {
    let descriptors = std::fs::read_to_string("/proc/self/limits").ok().and_then(|limits| descriptor_limit(&limits)).unwrap_or(USUAL_DESCRIPTORS);
    connections_for(descriptors)
}

fn connections_for(descriptors: usize) -> usize {
    // A process allowed so few files that half of them is not enough gets
    // the minimum anyway: running short under a flood is the lesser evil.
    (descriptors / 2).clamp(MIN_CONNECTIONS, MAX_CONNECTIONS)
}

/// The soft limit on open files from the text of `/proc/<pid>/limits`.
fn descriptor_limit(limits: &str) -> Option<usize> {
    let soft = limits.lines().find_map(|line| line.strip_prefix("Max open files"))?.split_whitespace().next()?;
    if soft == "unlimited" { Some(usize::MAX) } else { soft.parse().ok() }
}

/// A budget per minute for what is recorded about strangers: a flood of
/// rejected attempts must not become a flood of log entries.
pub struct PerMinute {
    max: u32,
    /// `(minute, used in it)`.
    used: Mutex<(i64, u32)>,
}

impl PerMinute {
    pub const fn new(max: u32) -> PerMinute {
        PerMinute { max, used: Mutex::new((0, 0)) }
    }

    /// Whether there is budget left for one more, which is then used.
    pub fn allow(&self) -> bool {
        self.allow_at(shepherd_protocol::now_ms())
    }

    fn allow_at(&self, now_ms: i64) -> bool {
        let mut used = self.used.lock().unwrap();
        let minute = now_ms.div_euclid(60_000);
        if used.0 != minute {
            *used = (minute, 0);
        }
        used.1 = used.1.saturating_add(1);
        used.1 <= self.max
    }
}

/// A bounded number of places to wait in, for strangers the server is
/// waiting for. When every place is taken, a newcomer gets the place of
/// whoever has waited longest.
///
/// Turning the newcomer away instead would let anyone keep everyone out by
/// taking all places and doing nothing. This way a place is only good for
/// as long as nobody else needs one: whoever uses its place right away (an
/// honest client answers within a round trip) is long gone before its turn
/// to lose it comes, and whoever just sits there is the first to go.
pub struct Places {
    max: usize,
    next: AtomicU64,
    /// Oldest first.
    held: Mutex<VecDeque<(u64, Arc<Notify>)>>,
}

/// A place in [`Places`], given back when dropped.
pub struct Place<'a> {
    places: &'a Places,
    id: u64,
    lost: Arc<Notify>,
}

impl Places {
    pub const fn new(max: usize) -> Places {
        Places { max, next: AtomicU64::new(0), held: Mutex::new(VecDeque::new()) }
    }

    pub fn take(&self) -> Place<'_> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let lost = Arc::new(Notify::new());
        let mut held = self.held.lock().unwrap();
        while held.len() >= self.max.max(1) {
            // Remembered by the `Notify` even when nobody listens yet.
            if let Some((_, displaced)) = held.pop_front() {
                displaced.notify_one();
            }
        }
        held.push_back((id, lost.clone()));
        Place { places: self, id, lost }
    }
}

impl Place<'_> {
    /// Returns once this place has been given to someone else.
    pub async fn lost(&self) {
        self.lost.notified().await;
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut held = self.places.held.lock().unwrap();
        if let Some(at) = held.iter().position(|(id, _)| *id == self.id) {
            held.remove(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_leave_room_for_everything_else() {
        let limits = "Limit                     Soft Limit           Hard Limit           Units     \n\
                      Max cpu time              unlimited            unlimited            seconds   \n\
                      Max open files            1024                 524288               files     \n\
                      Max locked memory         8388608              8388608              bytes     \n";
        assert_eq!(descriptor_limit(limits), Some(1024));
        assert_eq!(descriptor_limit(&limits.replace("1024  ", "65536 ")), Some(65536));
        assert_eq!(descriptor_limit("Max open files            unlimited            unlimited            files"), Some(usize::MAX));
        assert_eq!(descriptor_limit("nothing of the kind"), None);
        // Never more than half, never more than the ceiling, never unusably few.
        assert_eq!(connections_for(1024), 512);
        assert_eq!(connections_for(65536), MAX_CONNECTIONS);
        assert_eq!(connections_for(usize::MAX), MAX_CONNECTIONS);
        assert_eq!(connections_for(16), MIN_CONNECTIONS);
        // Whatever strangers hold by waiting, there are connections left.
        for descriptors in [0, 16, USUAL_DESCRIPTORS, 65536] {
            assert!(connections_for(descriptors) >= STRANGER_BODIES + SILENT_WORKER_SOCKETS + 100);
        }
        assert!(connections_for(USUAL_DESCRIPTORS) <= USUAL_DESCRIPTORS / 2, "with the usual limit, half stays free");
        assert!(max_connections() >= MIN_CONNECTIONS);
    }

    #[test]
    fn the_request_head_body_and_answer_all_have_a_deadline() {
        let timeouts = connection_timeouts();
        assert!(timeouts.http1_header_timeout.is_some() && timeouts.request_body_timeout.is_some() && timeouts.write_stall_timeout.is_some());
        // Quiet while a request is being answered is not a fault.
        assert!(timeouts.connection_idle_timeout.is_none());
    }

    #[test]
    fn a_budget_per_minute() {
        let budget = PerMinute::new(3);
        let minute = 60_000;
        assert_eq!((0..5).map(|_| budget.allow_at(7 * minute)).collect::<Vec<_>>(), [true, true, true, false, false]);
        assert!(!budget.allow_at(7 * minute + 59_999));
        assert!(budget.allow_at(8 * minute), "a new minute, a new budget");
    }

    #[tokio::test]
    async fn the_one_who_waited_longest_makes_room() {
        let places = Places::new(2);
        let lost = |place: &Place<'_>| {
            let lost = place.lost.clone();
            async move { tokio::time::timeout(Duration::from_millis(20), lost.notified()).await.is_ok() }
        };
        let (first, second) = (places.take(), places.take());
        assert!(!lost(&first).await && !lost(&second).await, "room for both");
        let third = places.take();
        assert!(lost(&first).await, "the oldest was displaced, also when it only looks later");
        assert!(!lost(&second).await && !lost(&third).await);
        // A place given back is free again: nobody is displaced for it.
        drop(first);
        drop(second);
        let fourth = places.take();
        assert!(!lost(&third).await && !lost(&fourth).await);
        assert_eq!(places.held.lock().unwrap().len(), 2);
        drop((third, fourth));
        assert!(places.held.lock().unwrap().is_empty());
    }
}
