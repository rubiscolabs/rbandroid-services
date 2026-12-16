//! `ResStringPool` (UTF-8 and UTF-16), shared by AXML and resources.arsc.
//! Style spans are skipped (only the plain text is exposed).

use crate::error::{Error, Rd, Result};

pub const RES_STRING_POOL_TYPE: u16 = 0x0001;
const UTF8_FLAG: u32 = 1 << 8;

#[derive(Debug, Clone, Default)]
pub struct StringPool {
    strings: Vec<String>,
    pub utf8: bool,
    pub sorted: bool,
    /// Number of styled strings (their spans are not decoded).
    pub style_count: usize,
}

impl StringPool {
    /// Parse a string pool chunk. `d` starts at the chunk header; `mk` builds the
    /// error kind of the caller. Returns the pool and the chunk size.
    pub fn parse(d: &[u8], mk: fn(String) -> Error) -> Result<(StringPool, usize)> {
        let r = Rd::new(d, mk);
        let ty = r.u16(0)?;
        if ty != RES_STRING_POOL_TYPE {
            return r.err(format!("expected string pool chunk, got type 0x{ty:04x}"));
        }
        let header = r.u16(2)? as usize;
        let size = r.u32(4)? as usize;
        if header < 28 || size < header || size > d.len() {
            return r.err(format!(
                "bad string pool sizes (header {header}, size {size}, have {})",
                d.len()
            ));
        }
        let chunk = r.sub(0, size)?;
        let count = chunk.u32(8)? as usize;
        let style_count = chunk.u32(12)? as usize;
        let flags = chunk.u32(16)?;
        let strings_start = chunk.u32(20)? as usize;
        let utf8 = flags & UTF8_FLAG != 0;
        // The offset tables must fit in the chunk: this bounds `count`.
        let tab_bytes = count
            .checked_mul(4)
            .and_then(|a| style_count.checked_mul(4).and_then(|b| a.checked_add(b)))
            .ok_or_else(|| mk("string pool count overflow".into()))?;
        if header.checked_add(tab_bytes).is_none_or(|e| e > size) {
            return chunk.err(format!(
                "string pool offset tables ({count}+{style_count}) exceed chunk"
            ));
        }
        if count > 0 && strings_start > size {
            return chunk.err("string pool strings start beyond chunk");
        }
        let mut strings = Vec::with_capacity(count);
        let mut total = 0usize;
        for i in 0..count {
            let off = chunk.u32(header + i * 4)? as usize;
            let pos = strings_start
                .checked_add(off)
                .ok_or_else(|| mk("string offset overflow".into()))?;
            let s = if utf8 {
                read_utf8(&chunk, pos)?
            } else {
                read_utf16(&chunk, pos)?
            };
            total += s.len();
            if total > size.saturating_mul(4).saturating_add(1 << 20) {
                return chunk.err("string pool expands implausibly (shared offsets)");
            }
            strings.push(s);
        }
        Ok((
            StringPool {
                strings,
                utf8,
                sorted: flags & 1 != 0,
                style_count,
            },
            size,
        ))
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
    pub fn get(&self, idx: u32) -> Option<&str> {
        self.strings.get(idx as usize).map(|s| s.as_str())
    }
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.strings.iter().map(|s| s.as_str())
    }
}

fn read_utf16(r: &Rd, pos: usize) -> Result<String> {
    let mut n = r.u16(pos)? as usize;
    let mut p = pos + 2;
    if n & 0x8000 != 0 {
        n = ((n & 0x7fff) << 16) | r.u16(p)? as usize;
        p += 2;
    }
    let bytes = r.slice(p, n * 2)?;
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Ok(String::from_utf16_lossy(&units))
}

fn read_utf8_len(r: &Rd, p: &mut usize) -> Result<usize> {
    let mut n = r.u8(*p)? as usize;
    *p += 1;
    if n & 0x80 != 0 {
        n = ((n & 0x7f) << 8) | r.u8(*p)? as usize;
        *p += 1;
    }
    Ok(n)
}

fn read_utf8(r: &Rd, pos: usize) -> Result<String> {
    let mut p = pos;
    let _u16len = read_utf8_len(r, &mut p)?;
    let n = read_utf8_len(r, &mut p)?;
    let bytes = r.slice(p, n)?;
    Ok(decode_modified_utf8(bytes))
}

/// Decode (modified) UTF-8: plain UTF-8, plus the CESU-8 surrogate pairs and the
/// two-byte NUL that Java style encoders (aapt2 for pooled strings) can produce.
pub fn decode_modified_utf8(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.to_string();
    }
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let (cp, len) = if c < 0x80 {
            (c as u32, 1)
        } else if c & 0xe0 == 0xc0 && i + 1 < b.len() && b[i + 1] & 0xc0 == 0x80 {
            ((((c & 0x1f) as u32) << 6) | (b[i + 1] & 0x3f) as u32, 2)
        } else if c & 0xf0 == 0xe0
            && i + 2 < b.len()
            && b[i + 1] & 0xc0 == 0x80
            && b[i + 2] & 0xc0 == 0x80
        {
            (
                (((c & 0x0f) as u32) << 12)
                    | (((b[i + 1] & 0x3f) as u32) << 6)
                    | (b[i + 2] & 0x3f) as u32,
                3,
            )
        } else if c & 0xf8 == 0xf0
            && i + 3 < b.len()
            && b[i + 1] & 0xc0 == 0x80
            && b[i + 2] & 0xc0 == 0x80
            && b[i + 3] & 0xc0 == 0x80
        {
            (
                (((c & 0x07) as u32) << 18)
                    | (((b[i + 1] & 0x3f) as u32) << 12)
                    | (((b[i + 2] & 0x3f) as u32) << 6)
                    | (b[i + 3] & 0x3f) as u32,
                4,
            )
        } else {
            (0xfffd, 1)
        };
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            units.push(0xd800 | (v >> 10) as u16);
            units.push(0xdc00 | (v & 0x3ff) as u16);
        } else {
            units.push(cp as u16);
        }
        i += len;
    }
    String::from_utf16_lossy(&units)
}

/// Serialise a string pool chunk (used by the AXML writer and the tests).
pub(crate) fn build_pool(strings: &[&str], utf8: bool) -> Vec<u8> {
    let mut offs = Vec::new();
    let mut data = Vec::new();
    for s in strings {
        offs.push(data.len() as u32);
        if utf8 {
            let u16len = s.encode_utf16().count();
            let push_len = |data: &mut Vec<u8>, n: usize| {
                if n > 0x7f {
                    data.push(0x80 | (n >> 8) as u8);
                    data.push(n as u8);
                } else {
                    data.push(n as u8);
                }
            };
            push_len(&mut data, u16len);
            push_len(&mut data, s.len());
            data.extend_from_slice(s.as_bytes());
            data.push(0);
        } else {
            let u: Vec<u16> = s.encode_utf16().collect();
            if u.len() > 0x7fff {
                data.extend_from_slice(&(0x8000 | (u.len() >> 16) as u16).to_le_bytes());
            }
            data.extend_from_slice(&(u.len() as u16).to_le_bytes());
            for c in u {
                data.extend_from_slice(&c.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
        }
    }
    while data.len() % 4 != 0 {
        data.push(0);
    }
    let header = 28usize;
    let strings_start = header + strings.len() * 4;
    let size = strings_start + data.len();
    let mut out = Vec::new();
    out.extend_from_slice(&RES_STRING_POOL_TYPE.to_le_bytes());
    out.extend_from_slice(&(header as u16).to_le_bytes());
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(if utf8 { UTF8_FLAG } else { 0 }).to_le_bytes());
    out.extend_from_slice(&(strings_start as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for o in offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_and_utf16() {
        let long = "x".repeat(300);
        for utf8 in [true, false] {
            let b = build_pool(&["", "héllo", "日本語", &long], utf8);
            let (p, sz) = StringPool::parse(&b, Error::Axml).unwrap();
            assert_eq!(sz, b.len());
            assert_eq!(p.utf8, utf8);
            assert_eq!(p.get(1), Some("héllo"));
            assert_eq!(p.get(2), Some("日本語"));
            assert_eq!(p.get(3), Some(long.as_str()));
            assert_eq!(p.get(4), None);
        }
    }

    #[test]
    fn cesu8_surrogates() {
        // U+1F525 as a CESU-8 surrogate pair (D83D DD25) and a modified-UTF-8 NUL
        let b = [b'a', 0xed, 0xa0, 0xbd, 0xed, 0xb4, 0xa5, 0xc0, 0x80, b'z'];
        assert_eq!(decode_modified_utf8(&b), "a\u{1F525}\0z");
        assert_eq!(decode_modified_utf8("héllo 🔥".as_bytes()), "héllo 🔥");
        assert_eq!(decode_modified_utf8(&[0xff, b'x']), "\u{fffd}x");
    }

    #[test]
    fn truncated_is_error() {
        let b = build_pool(&["abc", "defgh"], true);
        for n in 0..b.len() {
            let _ = StringPool::parse(&b[..n], Error::Axml);
        }
        assert!(StringPool::parse(&b[..b.len() - 6], Error::Axml).is_err());
    }
}
