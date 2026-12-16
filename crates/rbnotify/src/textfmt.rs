//! Tiny line-oriented `key=value` text format used for persistence (no serde, no dependencies).
//!
//! One record per line: `tag key=value key=value ...`. Values are percent-escaped so they can
//! contain spaces, newlines, `=` and `%`. A missing key means `None`; an empty value is `Some("")`.

use std::collections::HashMap;

/// Percent-escape `%`, space, `=`, `\n`, `\r`.
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => o.push_str("%25"),
            ' ' => o.push_str("%20"),
            '=' => o.push_str("%3D"),
            '\n' => o.push_str("%0A"),
            '\r' => o.push_str("%0D"),
            c => o.push(c),
        }
    }
    o
}

/// Inverse of [`escape`]. Unknown escapes are kept verbatim.
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = h {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Builder for one line.
#[derive(Debug)]
pub struct LineWriter {
    buf: String,
}

impl LineWriter {
    pub fn new(tag: &str) -> Self {
        Self { buf: tag.to_string() }
    }
    pub fn s(mut self, key: &str, v: &str) -> Self {
        self.buf.push(' ');
        self.buf.push_str(key);
        self.buf.push('=');
        self.buf.push_str(&escape(v));
        self
    }
    pub fn opt(self, key: &str, v: &Option<String>) -> Self {
        match v {
            Some(v) => self.s(key, v),
            None => self,
        }
    }
    pub fn i(self, key: &str, v: i64) -> Self {
        self.s(key, &v.to_string())
    }
    pub fn b(self, key: &str, v: bool) -> Self {
        self.s(key, if v { "1" } else { "0" })
    }
    pub fn finish(self, out: &mut String) {
        out.push_str(&self.buf);
        out.push('\n');
    }
}

/// A parsed line.
#[derive(Debug, Default)]
pub struct Line {
    pub tag: String,
    pub kv: HashMap<String, String>,
}

impl Line {
    pub fn parse(line: &str) -> Option<Line> {
        let mut it = line.split(' ');
        let tag = it.next()?.to_string();
        if tag.is_empty() {
            return None;
        }
        let mut kv = HashMap::new();
        for tok in it {
            if tok.is_empty() {
                continue;
            }
            let (k, v) = tok.split_once('=')?;
            kv.insert(k.to_string(), unescape(v));
        }
        Some(Line { tag, kv })
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.kv.get(k).map(String::as_str)
    }
    pub fn s(&self, k: &str) -> String {
        self.get(k).unwrap_or("").to_string()
    }
    pub fn opt(&self, k: &str) -> Option<String> {
        self.get(k).map(str::to_string)
    }
    pub fn i(&self, k: &str, default: i64) -> i64 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    pub fn i32(&self, k: &str, default: i32) -> i32 {
        self.i(k, default as i64) as i32
    }
    pub fn b(&self, k: &str, default: bool) -> bool {
        match self.get(k) {
            Some("1") => true,
            Some("0") => false,
            _ => default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_escape() {
        for s in ["", "plain", "a b=c%d\ne\r", "%%", "100%", "%2", "é ü 日本"] {
            assert_eq!(unescape(&escape(s)), s, "{s:?}");
        }
    }

    #[test]
    fn line_roundtrip() {
        let mut out = String::new();
        LineWriter::new("channel").s("id", "a b").opt("desc", &None).opt("n", &Some(String::new())).i("x", -5).b("f", true).finish(&mut out);
        let l = Line::parse(out.trim_end()).unwrap();
        assert_eq!(l.tag, "channel");
        assert_eq!(l.s("id"), "a b");
        assert_eq!(l.opt("desc"), None);
        assert_eq!(l.opt("n"), Some(String::new()));
        assert_eq!(l.i("x", 0), -5);
        assert!(l.b("f", false));
    }
}
