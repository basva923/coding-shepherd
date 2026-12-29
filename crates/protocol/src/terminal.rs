//! A terminal in a session's folder: a shell of the owner's own on a
//! worker's machine, typed into from the page.
//!
//! It is opened with [`crate::Request::TerminalOpen`], under a name the
//! server makes up, and lives as long as the link between the two: a worker
//! that loses its server ends its terminals, because nobody can reach them
//! any more.
//!
//! **Flow control** is as for forwarded ports ([`crate::forward`]): a worker
//! may have sent [`WINDOW`] bytes that the server has not confirmed
//! ([`Told::Credit`]). A program that prints faster than anyone reads waits,
//! as it does in any terminal, and nothing piles up on the way.

use serde::{Deserialize, Serialize};

pub use crate::forward::{CREDIT_EVERY, MAX_CHUNK, WINDOW};

/// The most that is typed (or pasted) in one go.
pub const MAX_INPUT: usize = 64 * 1024;

/// The size of a terminal, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    /// The nearest size a terminal can have.
    pub fn sane(self) -> Size {
        Size { cols: self.cols.clamp(2, 500), rows: self.rows.clamp(2, 300) }
    }
}

/// Server → worker.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "f", rename_all = "snake_case")]
pub enum Told {
    /// Typed into it (base64).
    Input {
        terminal: String,
        data: String,
    },
    /// This much of what it printed was taken: it may print as much more.
    Credit {
        terminal: String,
        bytes: u64,
    },
    Resize {
        terminal: String,
        size: Size,
    },
    /// End it, with what runs in it.
    Close {
        terminal: String,
    },
}

/// Worker → server.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "f", rename_all = "snake_case")]
pub enum Said {
    /// Printed in it (base64), at most [`MAX_CHUNK`]. Without NUL bytes:
    /// they mean nothing to a terminal, and the server uses them.
    Output { terminal: String, data: String },
    /// Its shell ended; `reason` in words.
    Ended { terminal: String, reason: String },
}

// What is typed into a terminal may be a password, and what it prints may be
// a key: neither ends up in a log because a message was printed for debugging.
impl std::fmt::Debug for Told {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Told(..)")
    }
}
impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Said(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_is_not_printed_by_accident() {
        let told = Told::Input { terminal: "t".into(), data: "c2VjcmV0".into() };
        assert!(!format!("{:?}", crate::ToWorker::Terminal { frame: told.clone() }).contains("c2VjcmV0"));
        assert_eq!(serde_json::to_string(&told).unwrap(), r#"{"f":"input","terminal":"t","data":"c2VjcmV0"}"#);
        assert_eq!(Size { cols: 0, rows: 9999 }.sane(), Size { cols: 2, rows: 300 });
    }
}
