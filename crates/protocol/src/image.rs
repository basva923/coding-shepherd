//! Pictures in a trace: what an agent was shown when it read an image file
//! or a tool answered with one.
//!
//! A picture is megabytes where the rest of a trace is text, so it is not
//! part of the event that shows it. That event (a `tool_end`, a `user`
//! message) only names it: `images: [{id, mime, size}]`. The bytes travel in
//! events of their own, [`crate::kind::IMAGE`], in parts of at most [`PART`]
//! bytes that come before the event that names them. They are events so
//! that everything a trace already has holds for them too: the worker's
//! spool, the order, the acknowledgement, the replay after a disconnect.
//! The server takes the bytes out as the events arrive and keeps them beside
//! the trace; what stays in the trace is that a part arrived.
//!
//! The id is a hash of the bytes: a picture that is read twice in a session
//! is sent and stored once.

use crate::enc;

/// The largest picture kept. Agents scale what they read down to what a
/// model accepts, which is less than this.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// A picture travels in parts of at most this many bytes.
pub const PART: usize = 512 * 1024;
/// Pictures one event may show.
pub const MAX_PER_EVENT: usize = 16;
/// Pictures a person may send with one message.
pub const MAX_PER_MESSAGE: usize = 8;

/// The kind of picture these bytes are, by how they start: one of the
/// formats a browser draws without running anything. What an agent or a
/// worker says the type is does not count.
pub fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Whether `mime` is one of the types [`mime`] gives.
pub fn known_mime(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

/// The name of a picture: 32 hexadecimal digits of the hash of its bytes.
pub fn id(bytes: &[u8]) -> String {
    enc::hex(&enc::sha256(bytes)[..16])
}

/// Whether `id` can be one: it ends up in addresses and in queries.
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_known_by_its_first_bytes() {
        assert_eq!(mime(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("image/png"));
        assert_eq!(mime(&[0xff, 0xd8, 0xff, 0xe0, 0, 16]), Some("image/jpeg"));
        assert_eq!(mime(b"GIF89a\x01\0"), Some("image/gif"));
        assert_eq!(mime(b"RIFF\x24\0\0\0WEBPVP8 "), Some("image/webp"));
        // Nothing a browser would run, whatever it is called.
        for other in [&b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..], b"<!doctype html>", b"RIFF\x24\0\0\0WAVEfmt ", b"", b"\x89PN"] {
            assert_eq!(mime(other), None);
        }
        assert!(known_mime("image/webp") && !known_mime("image/svg+xml") && !known_mime("text/html"));
    }

    #[test]
    fn ids() {
        let name = id(b"picture");
        assert!(valid_id(&name) && name == id(b"picture") && name != id(b"another"));
        for bad in ["", "abc", &name.to_uppercase(), &format!("{name}0"), &format!("../{}", &name[3..])] {
            assert!(!valid_id(bad), "{bad}");
        }
    }
}
