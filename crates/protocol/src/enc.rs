//! Tiny encoders/decoders and id helpers (no external crates).

use ring::rand::{SecureRandom, SystemRandom};

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const HEX: &[u8; 16] = b"0123456789abcdef";
/// Crockford base32 without the look-alikes I, L, O, U.
const B32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// base64url without padding.
pub fn b64(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(B64URL[(n >> 18) as usize & 63]);
        out.push(B64URL[(n >> 12) as usize & 63]);
        if chunk.len() > 1 {
            out.push(B64URL[(n >> 6) as usize & 63]);
        }
        if chunk.len() > 2 {
            out.push(B64URL[n as usize & 63]);
        }
    }
    String::from_utf8(out).expect("base64 alphabet is ascii")
}

/// Standard base64 with padding (what HTTP `Basic` credentials use).
pub fn b64_std(data: &[u8]) -> String {
    let mut out: String = b64(data)
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    while !out.len().is_multiple_of(4) {
        out.push('=');
    }
    out
}

/// Decodes base64url or standard base64, with or without padding.
pub fn unb64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // Leftover bits must be zero padding; 6 leftover bits means a dangling char.
    if bits >= 6 || acc != 0 {
        return None;
    }
    Some(out)
}

pub fn hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    bytes.chunks(2).map(|p| Some(nib(p[0])? << 4 | nib(p[1])?)).collect()
}

/// Cryptographically secure random bytes.
pub fn random<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    SystemRandom::new().fill(&mut buf).expect("system randomness unavailable");
    buf
}

/// Random base32 string of `chars` characters (5 bits of entropy each).
pub fn random_b32(chars: usize) -> String {
    let mut out = String::with_capacity(chars);
    while out.len() < chars {
        for b in random::<32>() {
            if out.len() < chars {
                out.push(B32[(b & 31) as usize] as char);
            }
        }
    }
    out
}

/// Sortable unique id: 9 chars of millisecond time + 11 random chars, with a
/// short type prefix (`ses_`, `wrk_`, …). Sorting ids sorts by creation time.
pub fn new_id(prefix: &str) -> String {
    let mut ms = crate::now_ms().max(0) as u64;
    let mut time = [b'0'; 9];
    for slot in time.iter_mut().rev() {
        *slot = B32[(ms & 31) as usize];
        ms >>= 5;
    }
    format!("{prefix}_{}{}", std::str::from_utf8(&time).expect("ascii"), random_b32(11)).to_ascii_lowercase()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Constant-time equality for secrets.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_round_trip() {
        for len in 0..40usize {
            let data: Vec<u8> = (0..len as u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
            assert_eq!(unb64(&b64(&data)).unwrap(), data, "len {len}");
        }
        assert_eq!(b64(b"hello"), "aGVsbG8");
        assert_eq!(unb64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(unb64("+/8=").unwrap(), vec![0xfb, 0xff]);
        assert!(unb64("a").is_none());
        assert!(unb64("a!b").is_none());
        assert_eq!(b64_std(b"user:p\xffss"), "dXNlcjpw/3Nz");
        assert_eq!(b64_std(b"a"), "YQ==");
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex(&[0, 255, 16]), "00ff10");
        assert_eq!(unhex("00FF10").unwrap(), vec![0, 255, 16]);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }

    #[test]
    fn ids_are_sortable_and_unique() {
        let a = new_id("ses");
        std::thread::sleep(std::time::Duration::from_millis(3));
        let b = new_id("ses");
        assert!(a < b, "{a} < {b}");
        assert_eq!(a.len(), 4 + 20);
        assert_ne!(new_id("x"), new_id("x"));
    }

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
