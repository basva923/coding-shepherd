//! The small subset of CBOR that WebAuthn uses (RFC 8949 definite-length
//! items): integers, byte/text strings, arrays, maps, booleans and null.

#[derive(Debug, Clone, PartialEq)]
pub enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Bool(bool),
    Null,
}

impl Cbor {
    pub fn as_int(&self) -> Option<i64> {
        if let Cbor::Int(n) = self { Some(*n) } else { None }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Cbor::Bytes(b) = self { Some(b) } else { None }
    }
    pub fn as_text(&self) -> Option<&str> {
        if let Cbor::Text(s) = self { Some(s) } else { None }
    }
    /// Look up a map entry by integer key (COSE keys).
    pub fn get_int(&self, key: i64) -> Option<&Cbor> {
        let Cbor::Map(entries) = self else { return None };
        entries.iter().find(|(k, _)| k.as_int() == Some(key)).map(|(_, v)| v)
    }
    /// Look up a map entry by text key (attestation objects).
    pub fn get_text(&self, key: &str) -> Option<&Cbor> {
        let Cbor::Map(entries) = self else { return None };
        entries.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
    }
}

/// Nesting deeper than this is rejected (authenticator data is flat).
const MAX_DEPTH: usize = 8;

/// Decode one item from the front of `input`; returns it and the bytes used.
pub fn decode(input: &[u8]) -> Option<(Cbor, usize)> {
    let mut pos = 0;
    let value = item(input, &mut pos, 0)?;
    Some((value, pos))
}

fn take<'a>(input: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(len)?;
    let slice = input.get(*pos..end)?;
    *pos = end;
    Some(slice)
}

fn item(input: &[u8], pos: &mut usize, depth: usize) -> Option<Cbor> {
    if depth > MAX_DEPTH {
        return None;
    }
    let head = *take(input, pos, 1)?.first()?;
    let (major, info) = (head >> 5, head & 0x1f);
    let argument = match info {
        0..=23 => info as u64,
        24 => take(input, pos, 1)?[0] as u64,
        25 => u16::from_be_bytes(take(input, pos, 2)?.try_into().ok()?) as u64,
        26 => u32::from_be_bytes(take(input, pos, 4)?.try_into().ok()?) as u64,
        27 => u64::from_be_bytes(take(input, pos, 8)?.try_into().ok()?),
        _ => return None, // indefinite lengths are not allowed in CTAP2
    };
    // Lengths are bounded by the remaining input, so a hostile length cannot
    // make us allocate more than was actually sent.
    let length = || usize::try_from(argument).ok().filter(|len| *len <= input.len());
    Some(match major {
        0 => Cbor::Int(i64::try_from(argument).ok()?),
        1 => Cbor::Int(-1 - i64::try_from(argument).ok()?),
        2 => Cbor::Bytes(take(input, pos, length()?)?.to_vec()),
        3 => Cbor::Text(String::from_utf8(take(input, pos, length()?)?.to_vec()).ok()?),
        4 => {
            let mut items = Vec::new();
            for _ in 0..length()? {
                items.push(item(input, pos, depth + 1)?);
            }
            Cbor::Array(items)
        }
        5 => {
            let mut entries = Vec::new();
            for _ in 0..length()? {
                let key = item(input, pos, depth + 1)?;
                entries.push((key, item(input, pos, depth + 1)?));
            }
            Cbor::Map(entries)
        }
        7 => match info {
            20 => Cbor::Bool(false),
            21 => Cbor::Bool(true),
            22 | 23 => Cbor::Null,
            _ => return None, // floats and other simple values never appear here
        },
        _ => return None, // tags are not used by WebAuthn
    })
}

#[cfg(test)]
pub mod encode {
    //! A matching encoder, only needed to build test vectors.
    use super::Cbor;

    fn head(major: u8, n: u64, out: &mut Vec<u8>) {
        match n {
            0..=23 => out.push(major << 5 | n as u8),
            24..=0xff => out.extend([major << 5 | 24, n as u8]),
            0x100..=0xffff => {
                out.push(major << 5 | 25);
                out.extend((n as u16).to_be_bytes());
            }
            _ => {
                out.push(major << 5 | 26);
                out.extend((n as u32).to_be_bytes());
            }
        }
    }

    pub fn to_vec(value: &Cbor) -> Vec<u8> {
        let mut out = Vec::new();
        write(value, &mut out);
        out
    }

    fn write(value: &Cbor, out: &mut Vec<u8>) {
        match value {
            Cbor::Int(n) if *n >= 0 => head(0, *n as u64, out),
            Cbor::Int(n) => head(1, (-1 - *n) as u64, out),
            Cbor::Bytes(b) => {
                head(2, b.len() as u64, out);
                out.extend(b);
            }
            Cbor::Text(s) => {
                head(3, s.len() as u64, out);
                out.extend(s.as_bytes());
            }
            Cbor::Array(items) => {
                head(4, items.len() as u64, out);
                items.iter().for_each(|i| write(i, out));
            }
            Cbor::Map(entries) => {
                head(5, entries.len() as u64, out);
                for (k, v) in entries {
                    write(k, out);
                    write(v, out);
                }
            }
            Cbor::Bool(b) => out.push(0xf4 + *b as u8),
            Cbor::Null => out.push(0xf6),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rfc_examples() {
        assert_eq!(decode(&[0x00]), Some((Cbor::Int(0), 1)));
        assert_eq!(decode(&[0x18, 0x64]), Some((Cbor::Int(100), 2)));
        assert_eq!(decode(&[0x19, 0x03, 0xe8]), Some((Cbor::Int(1000), 3)));
        assert_eq!(decode(&[0x26]), Some((Cbor::Int(-7), 1)));
        assert_eq!(decode(&[0x39, 0x01, 0x00]), Some((Cbor::Int(-257), 3)));
        assert_eq!(decode(&[0x44, 1, 2, 3, 4]), Some((Cbor::Bytes(vec![1, 2, 3, 4]), 5)));
        assert_eq!(decode(&[0x64, b'I', b'E', b'T', b'F']), Some((Cbor::Text("IETF".into()), 5)));
        assert_eq!(decode(&[0x83, 1, 2, 3]), Some((Cbor::Array(vec![Cbor::Int(1), Cbor::Int(2), Cbor::Int(3)]), 4)));
        // {"a": 1, "b": [2, 3]}
        let (map, used) = decode(&[0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x82, 0x02, 0x03]).unwrap();
        assert_eq!(used, 9);
        assert_eq!(map.get_text("a"), Some(&Cbor::Int(1)));
        assert_eq!(decode(&[0xf5]), Some((Cbor::Bool(true), 1)));
    }

    #[test]
    fn reports_bytes_used_and_rejects_malformed_input() {
        // Trailing data after the item is left alone.
        assert_eq!(decode(&[0x01, 0xff, 0xff]), Some((Cbor::Int(1), 1)));
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&[0x44, 1, 2]), None, "truncated byte string");
        assert_eq!(decode(&[0x5f]), None, "indefinite length");
        assert_eq!(decode(&[0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), None, "absurd array length");
        assert_eq!(decode(&[0xfb, 0, 0, 0, 0, 0, 0, 0, 0]), None, "floats unsupported");
        let deep = vec![0x81u8; 64];
        assert_eq!(decode(&deep), None, "nesting limit");
    }

    #[test]
    fn round_trips_through_the_test_encoder() {
        let value = Cbor::Map(vec![
            (Cbor::Int(1), Cbor::Int(2)),
            (Cbor::Int(-1), Cbor::Bytes(vec![7; 300])),
            (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
            (Cbor::Int(3), Cbor::Array(vec![Cbor::Bool(false), Cbor::Null])),
        ]);
        let bytes = encode::to_vec(&value);
        assert_eq!(decode(&bytes), Some((value, bytes.len())));
    }
}
