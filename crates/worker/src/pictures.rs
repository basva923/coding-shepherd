//! Pictures that go with a message: a screenshot pasted into the message
//! box. They arrive before the message that names them, in parts (a message
//! on the worker link is small), and wait here, in memory, for the moment it
//! takes that message to follow. From there on they are pictures like any
//! other in a trace (see `shepherd_protocol::image`).
//!
//! What waits is bounded in size and in time: a message that never comes
//! must not leave megabytes behind for good.

use shepherd_protocol::{enc, image};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A picture a person sent with a message.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// What it is, by its bytes (see [`image::mime`]).
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

impl Picture {
    /// What a file of it would end in.
    pub fn extension(&self) -> &'static str {
        self.mime.strip_prefix("image/").unwrap_or("png")
    }

    /// Its bytes in standard base64, as agents take them.
    pub fn base64(&self) -> String {
        enc::b64_std(&self.bytes)
    }
}

/// All pictures that wait, on the whole worker.
const MAX_WAITING: usize = 96 * 1024 * 1024;
/// A picture waits this long for its message.
const KEPT_FOR: Duration = Duration::from_secs(15 * 60);

struct Waiting {
    bytes: Vec<u8>,
    /// What it will be when all of it is here.
    size: usize,
    since: Instant,
}

/// The pictures that wait for their message, by session and id.
#[derive(Default)]
pub struct Staged {
    pictures: HashMap<(String, String), Waiting>,
}

impl Staged {
    /// What waits, counted as what each picture will be when it is whole.
    fn held(&self) -> usize {
        self.pictures.values().map(|waiting| waiting.size).sum()
    }

    /// Take a part of a picture: the bytes from `offset` on, of `size` in
    /// all. Parts come in order; one at offset 0 starts the picture over.
    /// With the last part the picture has to be what its id says.
    pub fn add(&mut self, session_id: &str, id: &str, size: u64, offset: u64, bytes: &[u8]) -> Result<(), String> {
        self.add_at(Instant::now(), session_id, id, size, offset, bytes)
    }

    fn add_at(&mut self, now: Instant, session_id: &str, id: &str, size: u64, offset: u64, bytes: &[u8]) -> Result<(), String> {
        let size = usize::try_from(size).ok().filter(|size| (1..=image::MAX_BYTES).contains(size)).ok_or("a picture is at most 8 MB")?;
        if !image::valid_id(id) || bytes.is_empty() || bytes.len() > image::PART {
            return Err("that is not a part of a picture".into());
        }
        self.pictures.retain(|_, waiting| now.saturating_duration_since(waiting.since) < KEPT_FOR);
        let key = (session_id.to_owned(), id.to_owned());
        if offset == 0 {
            self.pictures.remove(&key);
            if self.held() + size > MAX_WAITING {
                return Err("too many pictures are waiting to be sent; try again in a moment".into());
            }
            self.pictures.insert(key.clone(), Waiting { bytes: Vec::with_capacity(size), size, since: now });
        }
        let waiting = self.pictures.get_mut(&key).ok_or("the start of this picture did not arrive")?;
        let fits = waiting.size == size && offset == waiting.bytes.len() as u64 && waiting.bytes.len() + bytes.len() <= size;
        if !fits {
            self.pictures.remove(&key);
            return Err("the parts of this picture do not fit together".into());
        }
        waiting.bytes.extend_from_slice(bytes);
        if waiting.bytes.len() == size && (image::id(&waiting.bytes) != id || image::mime(&waiting.bytes).is_none()) {
            self.pictures.remove(&key);
            return Err("this is not a picture that can be sent: PNG, JPEG, GIF and WebP are".into());
        }
        Ok(())
    }

    /// The pictures a message names, in its order; they wait no longer.
    /// All of them, or an error and none.
    pub fn take(&mut self, session_id: &str, ids: &[String]) -> Result<Vec<Picture>, String> {
        let key = |id: &String| (session_id.to_owned(), id.clone());
        let whole = |id: &String| self.pictures.get(&key(id)).is_some_and(|waiting| waiting.bytes.len() == waiting.size);
        if ids.len() > image::MAX_PER_MESSAGE {
            return Err(format!("a message takes at most {} pictures", image::MAX_PER_MESSAGE));
        }
        if !ids.iter().all(whole) {
            return Err("the pictures of this message are no longer here; add them again".into());
        }
        let mut pictures = Vec::with_capacity(ids.len());
        for id in ids {
            // One named twice is sent once.
            let Some(waiting) = self.pictures.remove(&key(id)) else { continue };
            let Some(mime) = image::mime(&waiting.bytes) else { continue };
            pictures.push(Picture { mime, bytes: waiting.bytes });
        }
        Ok(pictures)
    }

    /// A session ended: what waited for it waits for nothing.
    pub fn forget(&mut self, session_id: &str) {
        self.pictures.retain(|(session, _), _| session != session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(len: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend((0..len).map(|n| (n % 251) as u8));
        bytes
    }

    fn add(staged: &mut Staged, session: &str, picture: &[u8]) -> Result<(), String> {
        let id = image::id(picture);
        for (n, part) in picture.chunks(image::PART).enumerate() {
            staged.add(session, &id, picture.len() as u64, (n * image::PART) as u64, part)?;
        }
        Ok(())
    }

    #[test]
    fn a_picture_arrives_in_parts_and_leaves_with_its_message() {
        let mut staged = Staged::default();
        let (large, small) = (png(image::PART * 2 + 100), png(64));
        add(&mut staged, "ses_a", &large).unwrap();
        add(&mut staged, "ses_a", &small).unwrap();
        let ids = [image::id(&small), image::id(&large), image::id(&small)];
        // Another session's message cannot take them.
        assert!(staged.take("ses_b", &ids).is_err());
        let taken = staged.take("ses_a", &ids).unwrap();
        assert_eq!(
            taken,
            [Picture { mime: "image/png", bytes: small.clone() }, Picture { mime: "image/png", bytes: large }],
            "in the message's order, each once"
        );
        assert_eq!((taken[0].extension(), taken[0].base64()), ("png", enc::b64_std(&small)));
        assert!(staged.take("ses_a", &ids).is_err(), "taken once");
        assert_eq!(staged.held(), 0);
        assert_eq!(staged.take("ses_a", &[]).unwrap(), []);
    }

    #[test]
    fn what_is_not_a_whole_picture_is_refused() {
        let mut staged = Staged::default();
        let picture = png(image::PART + 10);
        let id = image::id(&picture);
        let size = picture.len() as u64;
        // Half a picture is none.
        staged.add("s", &id, size, 0, &picture[..image::PART]).unwrap();
        assert!(staged.take("s", std::slice::from_ref(&id)).is_err());
        // Parts out of order, beyond the end, or of another size.
        assert!(staged.add("s", &id, size, 7, &picture[image::PART..]).is_err());
        assert!(staged.add("s", &id, size, image::PART as u64, &picture[image::PART..]).is_err(), "a refused picture starts over");
        staged.add("s", &id, size, 0, &picture[..image::PART]).unwrap();
        assert!(staged.add("s", &id, size, image::PART as u64, &picture[..image::PART]).is_err());
        assert!(staged.add("s", &id, size, image::PART as u64, &picture[image::PART..]).is_err());
        // Bytes that are not what the id says, or not a picture at all.
        let other = png(20);
        assert!(staged.add("s", &image::id(&other), picture.len() as u64, 0, &picture[..image::PART]).is_ok());
        assert!(staged.add("s", &image::id(&other), picture.len() as u64, image::PART as u64, &picture[image::PART..]).unwrap_err().contains("not a picture"));
        let page = b"<svg onload=alert(1)>".to_vec();
        assert!(staged.add("s", &image::id(&page), page.len() as u64, 0, &page).unwrap_err().contains("not a picture"));
        for (id, size, bytes) in
            [("../x", 4u64, &b"abcd"[..]), (id.as_str(), 0, b"abcd"), (id.as_str(), image::MAX_BYTES as u64 + 1, b"abcd"), (id.as_str(), 4, b"")]
        {
            assert!(staged.add("s", id, size, 0, bytes).is_err(), "{id} {size}");
        }
        assert_eq!(staged.held(), 0, "nothing of what was refused is kept");
        let many: Vec<String> = (0..image::MAX_PER_MESSAGE + 1).map(|n| image::id(&[n as u8])).collect();
        assert!(staged.take("s", &many).unwrap_err().contains("at most"));
    }

    #[test]
    fn what_waits_is_bounded_and_goes_with_its_session() {
        let mut staged = Staged::default();
        let mut refused = None;
        for n in 0..MAX_WAITING / image::MAX_BYTES + 2 {
            // Only the first part of each: what a picture will be counts.
            let mut picture = png(image::PART);
            picture.extend(n.to_le_bytes());
            if let Err(e) = staged.add("ses_a", &image::id(&picture), image::MAX_BYTES as u64, 0, &picture[..image::PART]) {
                refused = Some((n, e));
                break;
            }
        }
        let (count, error) = refused.expect("there is a limit");
        assert!(count >= 2 && error.contains("too many"), "{count} {error}");
        staged.forget("ses_b");
        assert!(staged.held() > 0);
        staged.forget("ses_a");
        assert_eq!(staged.held(), 0);
        // What waited too long makes room.
        let picture = png(10);
        add(&mut staged, "s", &picture).unwrap();
        let other = png(11);
        let later = Instant::now() + KEPT_FOR + Duration::from_secs(1);
        staged.add_at(later, "s", &image::id(&other), other.len() as u64, 0, &other).unwrap();
        assert!(staged.take("s", &[image::id(&picture)]).is_err());
        assert!(staged.take("s", &[image::id(&other)]).is_ok());
    }
}
