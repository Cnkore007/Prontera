//! Depth-limited MessagePack helpers.
//!
//! Client-supplied MessagePack (micro arguments and login tokens) is untrusted. Before
//! decoding, a byte-level scan rejects payloads nested deeper than [`MAX_DEPTH`], which
//! keeps a crafted document from exhausting the stack inside the decoder.

use rmpv::Value;

pub const MAX_DEPTH: usize = 32;

/// Returns `true` when the document is well formed enough to scan and not too deep.
pub fn depth_ok(bytes: &[u8]) -> bool {
    let mut pos = 0;
    scan(bytes, &mut pos, 0).is_some() && pos == bytes.len()
}

/// Like [`depth_ok`], for a stream of concatenated documents (the game gate's
/// `EZAdaptorCS` arguments are written one after another, without an array header).
pub fn depth_ok_many(bytes: &[u8]) -> bool {
    let mut pos = 0;
    while pos < bytes.len() {
        if scan(bytes, &mut pos, 0).is_none() {
            return false;
        }
    }
    true
}

fn take(bytes: &[u8], pos: &mut usize, len: usize) -> Option<()> {
    let end = pos.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    *pos = end;
    Some(())
}

fn scan(bytes: &[u8], pos: &mut usize, depth: usize) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    let marker = *bytes.get(*pos)?;
    *pos += 1;
    match marker {
        0x00..=0x7f | 0xc0 | 0xc2 | 0xc3 | 0xe0..=0xff => Some(()),
        0x80..=0x8f => scan_items(bytes, pos, (marker & 0x0f) as usize * 2, depth + 1),
        0x90..=0x9f => scan_items(bytes, pos, (marker & 0x0f) as usize, depth + 1),
        0xa0..=0xbf => take(bytes, pos, (marker & 0x1f) as usize),
        0xc4 | 0xd9 => {
            let len = *bytes.get(*pos)? as usize;
            *pos += 1;
            take(bytes, pos, len)
        }
        0xc5 | 0xda => {
            let len = u16::from_be_bytes(bytes.get(*pos..*pos + 2)?.try_into().ok()?) as usize;
            *pos += 2;
            take(bytes, pos, len)
        }
        0xc6 | 0xdb => {
            let len = u32::from_be_bytes(bytes.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            take(bytes, pos, len)
        }
        0xc7 => {
            let len = *bytes.get(*pos)? as usize;
            *pos += 1;
            take(bytes, pos, 1 + len)
        }
        0xc8 => {
            let len = u16::from_be_bytes(bytes.get(*pos..*pos + 2)?.try_into().ok()?) as usize;
            *pos += 2;
            take(bytes, pos, 1 + len)
        }
        0xc9 => {
            let len = u32::from_be_bytes(bytes.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            take(bytes, pos, 1 + len)
        }
        0xca => take(bytes, pos, 4),
        0xcb => take(bytes, pos, 8),
        0xcc | 0xd0 => take(bytes, pos, 1),
        0xcd | 0xd1 => take(bytes, pos, 2),
        0xce | 0xd2 => take(bytes, pos, 4),
        0xcf | 0xd3 => take(bytes, pos, 8),
        0xd4 => take(bytes, pos, 2),
        0xd5 => take(bytes, pos, 3),
        0xd6 => take(bytes, pos, 5),
        0xd7 => take(bytes, pos, 9),
        0xd8 => take(bytes, pos, 17),
        0xdc => {
            let len = u16::from_be_bytes(bytes.get(*pos..*pos + 2)?.try_into().ok()?) as usize;
            *pos += 2;
            scan_items(bytes, pos, len, depth + 1)
        }
        0xdd => {
            let len = u32::from_be_bytes(bytes.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            scan_items(bytes, pos, len, depth + 1)
        }
        0xde => {
            let len = u16::from_be_bytes(bytes.get(*pos..*pos + 2)?.try_into().ok()?) as usize;
            *pos += 2;
            scan_items(bytes, pos, len * 2, depth + 1)
        }
        0xdf => {
            let len = u32::from_be_bytes(bytes.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            scan_items(bytes, pos, len * 2, depth + 1)
        }
        _ => None,
    }
}

fn scan_items(bytes: &[u8], pos: &mut usize, count: usize, depth: usize) -> Option<()> {
    for _ in 0..count {
        scan(bytes, pos, depth)?;
    }
    Some(())
}

pub fn decode(bytes: &[u8]) -> Option<Value> {
    if !depth_ok(bytes) {
        return None;
    }
    rmpv::decode::read_value(&mut &bytes[..]).ok()
}

pub fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, value).expect("MessagePack encoding cannot fail");
    out
}

pub fn map_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Map(entries) = value else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match k {
        Value::String(s) if s.as_str() == Some(key) => Some(v),
        _ => None,
    })
}

pub fn as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

pub fn ok() -> Value {
    ret(true, "")
}

pub fn fail(message: impl Into<String>) -> Value {
    let message: String = message.into();
    Value::Map(vec![(
        Value::String("Ret".into()),
        Value::Array(vec![Value::Boolean(false), Value::String(message.into())]),
    )])
}

pub fn ret(ok: bool, message: &str) -> Value {
    Value::Array(vec![Value::Boolean(ok), Value::String(message.into())])
}

pub fn with_ret(mut entries: Vec<(Value, Value)>, ok_flag: bool, message: &str) -> Value {
    entries.insert(0, (Value::String("Ret".into()), ret(ok_flag, message)));
    Value::Map(entries)
}

pub fn key(name: &str) -> Value {
    Value::String(name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_documents() {
        let value = Value::Map(vec![(key("Ticket"), Value::String("abc".into()))]);
        let bytes = encode(&value);
        assert!(depth_ok(&bytes));
        assert!(decode(&bytes).is_some());
    }

    #[test]
    fn accepts_concatenated_documents() {
        let first = encode(&Value::Integer(1006.into()));
        let mut bytes = first.clone();
        bytes.extend_from_slice(&encode(&Value::Binary(vec![1, 2, 3])));
        assert!(depth_ok_many(&bytes));
        assert!(!depth_ok(&bytes));
        // A truncated second document is refused.
        bytes.pop();
        assert!(!depth_ok_many(&bytes));
    }

    #[test]
    fn rejects_deep_nesting() {
        let mut bytes = vec![0x91u8; MAX_DEPTH + 5];
        bytes.push(0x00);
        assert!(!depth_ok(&bytes));
        assert!(decode(&bytes).is_none());
    }

    #[test]
    fn rejects_truncated_documents() {
        let bytes = [0xc4, 0x05, 0x01];
        assert!(!depth_ok(&bytes));
    }
}
