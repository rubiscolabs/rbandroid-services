//! A small, forgiving XML reader: just enough for Android's `permissions`/`sysconfig` files.
//!
//! Supports the XML declaration, comments, processing instructions, `<!DOCTYPE ...>` (skipped), CDATA, the five
//! predefined entities and numeric character references, single/double quoted attributes. Namespaces are not
//! resolved: an attribute keeps its prefix (`android:name`). Text is kept only when it is not whitespace.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    pub text: String,
    /// Byte offset of the `<` that opened the element (for diagnostics).
    pub pos: usize,
}

impl Element {
    /// Attribute by exact name, falling back to the same local name with any prefix (`android:name` matches `name`
    /// only when no unprefixed attribute exists), mirroring `getAttributeValue(null, name)` leniency.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn attr_prefixed(&self, name: &str) -> Option<&str> {
        self.attr(name).or_else(|| {
            self.attrs
                .iter()
                .find(|(k, _)| k.rsplit(':').next() == Some(name))
                .map(|(_, v)| v.as_str())
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct XmlError {
    pub msg: String,
    pub pos: usize,
}
impl fmt::Display for XmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "xml error at byte {}: {}", self.pos, self.msg)
    }
}
impl std::error::Error for XmlError {}

/// Parse a document and return its root element.
pub fn parse(src: &str) -> Result<Element, XmlError> {
    let mut p = Parser {
        s: src.as_bytes(),
        src,
        i: 0,
    };
    p.skip_misc()?;
    if p.i >= p.s.len() {
        return Err(XmlError {
            msg: "no start tag found".into(),
            pos: p.i,
        });
    }
    let root = p.element()?;
    p.skip_misc()?;
    Ok(root)
}

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

impl<'a> Parser<'a> {
    fn err<T>(&self, msg: &str) -> Result<T, XmlError> {
        Err(XmlError {
            msg: msg.into(),
            pos: self.i,
        })
    }
    fn starts(&self, pat: &str) -> bool {
        self.s[self.i..].starts_with(pat.as_bytes())
    }
    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn skip_until(&mut self, pat: &str) -> Result<(), XmlError> {
        match self.src[self.i..].find(pat) {
            Some(n) => {
                self.i += n + pat.len();
                Ok(())
            }
            None => self.err(&format!("unterminated construct, expected {pat:?}")),
        }
    }
    /// Skip whitespace, comments, PIs, doctype and a BOM.
    fn skip_misc(&mut self) -> Result<(), XmlError> {
        if self.starts("\u{feff}") {
            self.i += 3;
        }
        loop {
            self.skip_ws();
            if self.starts("<!--") {
                self.skip_until("-->")?;
            } else if self.starts("<?") {
                self.skip_until("?>")?;
            } else if self.starts("<!DOCTYPE") || self.starts("<!doctype") {
                // internal subsets with brackets are skipped by bracket matching
                let mut depth = 0i32;
                while self.i < self.s.len() {
                    match self.s[self.i] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        b'>' if depth <= 0 => {
                            self.i += 1;
                            break;
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
            } else {
                return Ok(());
            }
        }
    }
    fn name(&mut self) -> Result<String, XmlError> {
        let st = self.i;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':') || c >= 0x80 {
                self.i += 1;
            } else {
                break;
            }
        }
        if st == self.i {
            return self.err("expected a name");
        }
        Ok(self.src[st..self.i].to_string())
    }
    fn element(&mut self) -> Result<Element, XmlError> {
        let pos = self.i;
        if self.s.get(self.i) != Some(&b'<') {
            return self.err("expected '<'");
        }
        self.i += 1;
        let name = self.name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            match self.s.get(self.i) {
                Some(b'/') => {
                    self.i += 1;
                    if self.s.get(self.i) != Some(&b'>') {
                        return self.err("expected '>' after '/'");
                    }
                    self.i += 1;
                    return Ok(Element {
                        name,
                        attrs,
                        children: vec![],
                        text: String::new(),
                        pos,
                    });
                }
                Some(b'>') => {
                    self.i += 1;
                    break;
                }
                Some(_) => {
                    let k = self.name()?;
                    self.skip_ws();
                    if self.s.get(self.i) != Some(&b'=') {
                        return self.err("expected '=' in attribute");
                    }
                    self.i += 1;
                    self.skip_ws();
                    let q = match self.s.get(self.i) {
                        Some(&q @ (b'"' | b'\'')) => q,
                        _ => return self.err("expected quoted attribute value"),
                    };
                    self.i += 1;
                    let st = self.i;
                    while self.i < self.s.len() && self.s[self.i] != q {
                        self.i += 1;
                    }
                    if self.i >= self.s.len() {
                        return self.err("unterminated attribute value");
                    }
                    let v = decode(&self.src[st..self.i]);
                    self.i += 1;
                    attrs.push((k, v));
                }
                None => return self.err("unexpected end of input in start tag"),
            }
        }
        let mut children = Vec::new();
        let mut text = String::new();
        loop {
            if self.i >= self.s.len() {
                return self.err(&format!("unexpected end of input inside <{name}>"));
            }
            if self.starts("<!--") {
                self.skip_until("-->")?;
            } else if self.starts("<![CDATA[") {
                let st = self.i + 9;
                self.skip_until("]]>")?;
                text.push_str(&self.src[st..self.i - 3]);
            } else if self.starts("<?") {
                self.skip_until("?>")?;
            } else if self.starts("</") {
                self.i += 2;
                let end = self.name()?;
                self.skip_ws();
                if self.s.get(self.i) != Some(&b'>') {
                    return self.err("expected '>' in end tag");
                }
                self.i += 1;
                if end != name {
                    return self.err(&format!("mismatched end tag </{end}> for <{name}>"));
                }
                return Ok(Element {
                    name,
                    attrs,
                    children,
                    text: text.trim().to_string(),
                    pos,
                });
            } else if self.s[self.i] == b'<' {
                children.push(self.element()?);
            } else {
                let st = self.i;
                while self.i < self.s.len() && self.s[self.i] != b'<' {
                    self.i += 1;
                }
                text.push_str(&decode(&self.src[st..self.i]));
            }
        }
    }
}

fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(a) = rest.find('&') {
        out.push_str(&rest[..a]);
        rest = &rest[a..];
        match rest.find(';') {
            Some(e) if e <= 10 => {
                let ent = &rest[1..e];
                let rep = match ent {
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "amp" => Some('&'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => ent
                        .strip_prefix("#x")
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                        .and_then(char::from_u32),
                };
                match rep {
                    Some(c) => {
                        out.push(c);
                        rest = &rest[e + 1..];
                    }
                    None => {
                        out.push('&');
                        rest = &rest[1..];
                    }
                }
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_document() {
        let e = parse("<?xml version=\"1.0\"?><!-- c --><a x='1' y=\"&amp;&#65;&#x42;\"><b/><c>t<![CDATA[<z>]]></c></a>")
            .unwrap();
        assert_eq!(e.name, "a");
        assert_eq!(e.attr("x"), Some("1"));
        assert_eq!(e.attr("y"), Some("&AB"));
        assert_eq!(e.children.len(), 2);
        assert_eq!(e.children[1].text, "t<z>");
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse("").is_err());
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("<a x=1/>").is_err());
        assert!(parse("<a>").is_err());
        assert!(parse("<a x=\"1></a>").is_err());
    }

    #[test]
    fn prefixed_attribute_lookup() {
        let e = parse("<a android:featureFlag=\"f\" name=\"n\"/>").unwrap();
        assert_eq!(e.attr("featureFlag"), None);
        assert_eq!(e.attr_prefixed("featureFlag"), Some("f"));
        assert_eq!(e.attr_prefixed("name"), Some("n"));
    }

    #[test]
    fn doctype_and_nested_comments_skipped() {
        let e = parse("<!DOCTYPE x [<!ENTITY a 'b'>]><!-- <x> --><r><!-- <y/> --></r>").unwrap();
        assert_eq!(e.name, "r");
        assert!(e.children.is_empty());
    }

    #[test]
    fn never_panics_on_garbage() {
        // deterministic pseudo-random byte soup built from XML-ish tokens
        let toks = [
            "<",
            ">",
            "/",
            "a",
            "=",
            "\"",
            "'",
            "&",
            ";",
            "<!--",
            "-->",
            "<![CDATA[",
            "]]>",
            " ",
            "é",
            "#x",
            "\n",
        ];
        let mut seed = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut s = String::new();
            for _ in 0..(seed % 24) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                s.push_str(toks[(seed >> 16) as usize % toks.len()]);
            }
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let _ = parse(&s);
        }
    }
}
