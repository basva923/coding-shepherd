//! Port forwarding: a port of one machine, reachable as `localhost` on
//! another.
//!
//! Two ends, and the server between them:
//!
//! - the **listener** is told which forwards are its own ([`Frame::Listen`])
//!   and accepts connections for each on `127.0.0.1`;
//! - the **dialer** is a worker, told to connect to a port of its own
//!   machine ([`Frame::Dial`]);
//! - the server passes what one says on to the other, and decides whether a
//!   connection may exist at all: a listener can only open a connection for
//!   a forward the owner gave *it*, and never says where it leads.
//!
//! A connection is a *stream*, named by the listener that accepted it. Its
//! bytes travel as [`Frame::Data`] over the link each end already has with
//! the server (a worker's link, or the link of the forwarding script), in
//! small parts, so that nothing else on that link is held up.
//!
//! **Flow control is end to end.** Each end may send [`WINDOW`] bytes of a
//! stream that the other has not said it wrote to its socket
//! ([`Frame::Credit`]). So a download that is faster than whoever reads it
//! waits at its source, and nothing in between — the links, the server —
//! ever holds more than a window per stream. The server counts along, and
//! ends a stream whose sender goes beyond its window.

use serde::{Deserialize, Serialize};

/// What one end may have sent of a stream without the other having
/// confirmed it.
pub const WINDOW: u64 = 256 * 1024;
/// The most bytes in one [`Frame::Data`].
pub const MAX_CHUNK: usize = 32 * 1024;
/// A receiver confirms what it wrote once it comes to this much.
pub const CREDIT_EVERY: u64 = WINDOW / 4;
/// The lowest port a listener binds: the ones below belong to the system.
pub const MIN_LOCAL_PORT: u16 = 1024;

/// A forward as its listener is told of it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Listen {
    pub id: String,
    /// The port to accept connections on, on `127.0.0.1`.
    pub port: u16,
    /// Where it leads, in words, for whoever looks at the listener
    /// ("port 3000 on build box").
    #[serde(default)]
    pub label: String,
}

/// One message about forwarded connections.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "f", rename_all = "snake_case")]
pub enum Frame {
    /// Server → listener: every forward it is to listen for. Whatever it
    /// listened for that is not in the list, it stops.
    Listen { forwards: Vec<Listen> },
    /// Listener → server: it listens for this forward now, or why it cannot
    /// (the port is taken).
    Listening {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Listener → server: a connection was accepted for this forward.
    /// `stream` is a name the listener made up for it (see [`stream_id_ok`]).
    Open { stream: String, forward: String },
    /// Server → dialer: connect to this port of your own machine, for this
    /// stream.
    Dial { stream: String, port: u16 },
    /// Bytes of a stream (base64), at most [`MAX_CHUNK`].
    Data { stream: String, data: String },
    /// This many bytes of the stream were written to the socket: the sender
    /// may send as many more.
    Credit { stream: String, bytes: u64 },
    /// The sender's side has nothing more to send; the other direction goes on.
    Eof { stream: String },
    /// The stream is over, in both directions.
    Close {
        stream: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

impl Frame {
    /// The stream a frame is about, if it is about one.
    pub fn stream(&self) -> Option<&str> {
        match self {
            Frame::Open { stream, .. }
            | Frame::Dial { stream, .. }
            | Frame::Data { stream, .. }
            | Frame::Credit { stream, .. }
            | Frame::Eof { stream }
            | Frame::Close { stream, .. } => Some(stream),
            Frame::Listen { .. } | Frame::Listening { .. } => None,
        }
    }
}

/// Whether a listener's name for a stream is one: 16 to 40 letters, digits,
/// `-` and `_`. Long enough to be random, so that two listeners never pick
/// the same.
pub fn stream_id_ok(id: &str) -> bool {
    (16..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A new name for a stream.
pub fn new_stream_id() -> String {
    crate::enc::b64(&crate::enc::random::<15>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_plain_json() {
        let frame = Frame::Open { stream: "abc".into(), forward: "fwd_1".into() };
        assert_eq!(serde_json::to_string(&frame).unwrap(), r#"{"f":"open","stream":"abc","forward":"fwd_1"}"#);
        let close: Frame = serde_json::from_str(r#"{"f":"close","stream":"abc"}"#).unwrap();
        assert_eq!(close, Frame::Close { stream: "abc".into(), error: None });
        assert_eq!(close.stream(), Some("abc"));
        // What a newer side adds is ignored.
        let listen: Frame = serde_json::from_str(r#"{"f":"listen","forwards":[{"id":"fwd_1","port":3000,"later":1}],"later":2}"#).unwrap();
        assert_eq!(listen, Frame::Listen { forwards: vec![Listen { id: "fwd_1".into(), port: 3000, label: String::new() }] });
    }

    #[test]
    fn stream_names() {
        let id = new_stream_id();
        assert!(stream_id_ok(&id), "{id}");
        assert_ne!(id, new_stream_id());
        for bad in ["", "short", "has space in it 123456", "../../../../etc/passwd", &"x".repeat(41)] {
            assert!(!stream_id_ok(bad), "{bad}");
        }
    }
}
