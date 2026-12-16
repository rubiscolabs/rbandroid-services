//! Android binary XML ("AXML": `RES_XML_*` chunks of ResourceTypes.h).
//!
//! [`XmlDocument::parse`] builds an element tree with full attribute information
//! (namespace, name, resource id of the attribute name, raw string value and typed
//! value). [`XmlDocument::to_xml`] and [`XmlDocument::dump_tree`] give textual
//! renderings for debugging (the latter mimics `aapt2 dump xmltree`), and
//! [`XmlDocument::to_binary`] writes the tree back to AXML.

use crate::error::{Error, Rd, Result};
use crate::pool::{StringPool, build_pool};
use crate::value::{ResValue, Value};
use std::collections::HashMap;
use std::fmt::Write as _;

pub const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

pub const RES_XML_TYPE: u16 = 0x0003;
pub const RES_XML_START_NAMESPACE_TYPE: u16 = 0x0100;
pub const RES_XML_END_NAMESPACE_TYPE: u16 = 0x0101;
pub const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
pub const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;
pub const RES_XML_CDATA_TYPE: u16 = 0x0104;
pub const RES_XML_RESOURCE_MAP_TYPE: u16 = 0x0180;

/// Nesting limit (protects the recursive printers and `Drop`).
pub const MAX_DEPTH: usize = 256;

fn aerr(m: String) -> Error {
    Error::Axml(m)
}

#[derive(Debug, Clone, PartialEq)]
pub struct NsDecl {
    pub prefix: Option<String>,
    pub uri: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub namespace: Option<String>,
    pub name: String,
    /// Resource id of the attribute name (e.g. 0x01010003 for `android:name`), 0 if none.
    pub resource_id: u32,
    /// The raw string value, when the compiler kept one.
    pub raw: Option<String>,
    pub value: Value,
}

impl Attribute {
    pub fn is_android(&self) -> bool {
        self.namespace.as_deref() == Some(ANDROID_NS)
    }
    /// The string content: typed string, else the raw string.
    pub fn string(&self) -> Option<&str> {
        match &self.value {
            Value::String(s) => Some(s),
            _ => self.raw.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub text: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(Text),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    pub namespace: Option<String>,
    pub name: String,
    pub line: u32,
    /// Namespace declarations that start on this element.
    pub ns_decls: Vec<NsDecl>,
    pub attributes: Vec<Attribute>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn new(name: &str) -> Element {
        Element {
            name: name.to_string(),
            ..Default::default()
        }
    }
    /// Attribute in the given namespace URI (`None` = no namespace).
    pub fn attr(&self, ns: Option<&str>, name: &str) -> Option<&Attribute> {
        self.attributes
            .iter()
            .find(|a| a.name == name && a.namespace.as_deref() == ns)
    }
    /// `android:`-namespaced attribute.
    pub fn android(&self, name: &str) -> Option<&Attribute> {
        self.attr(Some(ANDROID_NS), name)
    }
    /// Attribute with no namespace.
    pub fn plain(&self, name: &str) -> Option<&Attribute> {
        self.attr(None, name)
    }
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> {
        self.elements().filter(move |e| e.name == name)
    }
    pub fn first_child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|e| e.name == name)
    }
    /// Concatenated text children.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for c in &self.children {
            if let Node::Text(t) = c {
                s.push_str(&t.text);
            }
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct XmlDocument {
    pub root: Element,
    /// Whether the original string pool was UTF-8 (informational).
    pub utf8: bool,
}

impl XmlDocument {
    /// Parse a binary XML file. Never panics; malformed input returns `Err`.
    pub fn parse(data: &[u8]) -> Result<XmlDocument> {
        let r = Rd::new(data, aerr);
        let ty = r.u16(0)?;
        if ty != RES_XML_TYPE {
            return r.err(format!("not binary XML (chunk type 0x{ty:04x})"));
        }
        let hsize = r.u16(2)? as usize;
        let total = r.u32(4)? as usize;
        if hsize < 8 || hsize > data.len() {
            return r.err("bad XML header size");
        }
        // Be lenient about a size larger than the file (truncation shows later), but
        // never read past the data we have.
        let end = total.min(data.len());
        if end < hsize {
            return r.err("XML chunk size smaller than header");
        }
        let mut pool = StringPool::default();
        let mut have_pool = false;
        let mut res_map: Vec<u32> = Vec::new();
        let mut pos = hsize;

        let mut stack: Vec<Element> = Vec::new();
        let mut root: Option<Element> = None;
        let mut pending_ns: Vec<NsDecl> = Vec::new();

        while pos + 8 <= end {
            let ctype = r.u16(pos)?;
            let chead = r.u16(pos + 2)? as usize;
            let csize = r.u32(pos + 4)? as usize;
            if chead < 8 || csize < chead || pos.checked_add(csize).is_none_or(|e| e > end) {
                return r.err(format!(
                    "bad chunk at {pos}: type 0x{ctype:04x} header {chead} size {csize}"
                ));
            }
            let chunk = r.sub(pos, csize)?;
            match ctype {
                crate::pool::RES_STRING_POOL_TYPE => {
                    let (p, _) = StringPool::parse(chunk.d, aerr)?;
                    pool = p;
                    have_pool = true;
                }
                RES_XML_RESOURCE_MAP_TYPE => {
                    let n = (csize - chead) / 4;
                    res_map.clear();
                    for i in 0..n {
                        res_map.push(chunk.u32(chead + i * 4)?);
                    }
                }
                RES_XML_START_NAMESPACE_TYPE => {
                    if chead < 16 || csize < 24 {
                        return chunk.err("short namespace chunk");
                    }
                    let line = chunk.u32(8)?;
                    let prefix = str_ref(&pool, chunk.u32(16)?);
                    let uri = str_ref(&pool, chunk.u32(20)?).unwrap_or_default();
                    pending_ns.push(NsDecl { prefix, uri, line });
                }
                RES_XML_END_NAMESPACE_TYPE => {}
                RES_XML_START_ELEMENT_TYPE => {
                    if !have_pool {
                        return chunk.err("element before string pool");
                    }
                    if chead < 16 || csize < chead + 20 {
                        return chunk.err("short element chunk");
                    }
                    if stack.len() >= MAX_DEPTH {
                        return chunk.err("XML nested too deeply");
                    }
                    let ext = chead;
                    let line = chunk.u32(8)?;
                    let ns = str_ref(&pool, chunk.u32(ext)?);
                    let name = str_ref(&pool, chunk.u32(ext + 4)?).unwrap_or_default();
                    let astart = chunk.u16(ext + 8)? as usize;
                    let asize = chunk.u16(ext + 10)? as usize;
                    let acount = chunk.u16(ext + 12)? as usize;
                    if acount > 0 && asize < 20 {
                        return chunk.err("attribute size too small");
                    }
                    let mut attrs = Vec::with_capacity(acount.min(256));
                    for i in 0..acount {
                        let ap = ext
                            .checked_add(astart)
                            .and_then(|x| x.checked_add(i * asize))
                            .ok_or_else(|| aerr("attribute offset overflow".into()))?;
                        let ans = chunk.u32(ap)?;
                        let aname_idx = chunk.u32(ap + 4)?;
                        let araw = chunk.u32(ap + 8)?;
                        let rv = ResValue {
                            data_type: chunk.u8(ap + 15)?,
                            data: chunk.u32(ap + 16)?,
                        };
                        let value = Value::from_raw(rv, |i| pool.get(i).map(|s| s.to_string()));
                        attrs.push(Attribute {
                            namespace: str_ref(&pool, ans),
                            name: pool.get(aname_idx).unwrap_or("").to_string(),
                            resource_id: res_map.get(aname_idx as usize).copied().unwrap_or(0),
                            raw: str_ref(&pool, araw),
                            value,
                        });
                    }
                    stack.push(Element {
                        namespace: ns,
                        name,
                        line,
                        ns_decls: std::mem::take(&mut pending_ns),
                        attributes: attrs,
                        children: Vec::new(),
                    });
                }
                RES_XML_END_ELEMENT_TYPE => {
                    let Some(e) = stack.pop() else {
                        return chunk.err("end element without start");
                    };
                    match stack.last_mut() {
                        Some(p) => p.children.push(Node::Element(e)),
                        None => {
                            if root.is_some() {
                                return chunk.err("multiple root elements");
                            }
                            root = Some(e);
                        }
                    }
                }
                RES_XML_CDATA_TYPE => {
                    if chead < 16 || csize < chead + 4 {
                        return chunk.err("short cdata chunk");
                    }
                    let line = chunk.u32(8)?;
                    let text = str_ref(&pool, chunk.u32(chead)?).unwrap_or_default();
                    if let Some(p) = stack.last_mut() {
                        p.children.push(Node::Text(Text { text, line }));
                    }
                }
                _ => {} // unknown chunks are skipped, as Android does
            }
            pos += csize;
        }
        if !stack.is_empty() {
            return r.err("unterminated element (truncated file?)");
        }
        match root {
            Some(root) => Ok(XmlDocument {
                root,
                utf8: pool.utf8,
            }),
            None => r.err("document has no root element"),
        }
    }

    /// Textual XML with `prefix:name="value"` attributes.
    pub fn to_xml(&self) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        let mut scope: Vec<(String, Option<String>)> = Vec::new();
        xml_elem(&self.root, 0, &mut scope, &mut out);
        out
    }

    /// Debug dump in the style of `aapt2 dump xmltree`.
    pub fn dump_tree(&self) -> String {
        let mut out = String::new();
        dump_elem(&self.root, 0, 0, &mut out);
        out
    }

    /// Serialise to binary XML (strings are UTF-8 if `utf8`, else UTF-16).
    pub fn to_binary(&self, utf8: bool) -> Vec<u8> {
        let mut w = Writer {
            names: Vec::new(),
            name_idx: HashMap::new(),
            others: Vec::new(),
            other_idx: HashMap::new(),
        };
        // Pass 1: attribute names that have resource ids come first (the resource
        // map is indexed by string index).
        w.collect_ids(&self.root);
        w.collect(&self.root);
        let n_ids = w.names.len();
        let mut all: Vec<String> = w.names.iter().map(|(n, _)| n.clone()).collect();
        all.extend(w.others.iter().cloned());
        let pool = build_pool(&all.iter().map(|s| s.as_str()).collect::<Vec<_>>(), utf8);
        let mut body = Vec::new();
        // resource map
        if n_ids > 0 {
            body.extend_from_slice(&RES_XML_RESOURCE_MAP_TYPE.to_le_bytes());
            body.extend_from_slice(&8u16.to_le_bytes());
            body.extend_from_slice(&((8 + 4 * n_ids) as u32).to_le_bytes());
            for (_, id) in &w.names {
                body.extend_from_slice(&id.to_le_bytes());
            }
        }
        w.emit(&self.root, n_ids, &mut body);
        let total = 8 + pool.len() + body.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&RES_XML_TYPE.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&pool);
        out.extend_from_slice(&body);
        out
    }
}

fn str_ref(pool: &StringPool, idx: u32) -> Option<String> {
    if idx == u32::MAX {
        None
    } else {
        pool.get(idx).map(|s| s.to_string())
    }
}

fn esc(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

fn prefix_for(uri: &str, scope: &[(String, Option<String>)]) -> String {
    for (u, p) in scope.iter().rev() {
        if u == uri {
            if let Some(p) = p {
                return p.clone();
            }
        }
    }
    if uri == ANDROID_NS {
        "android".to_string()
    } else {
        "ns".to_string()
    }
}

fn xml_elem(
    e: &Element,
    depth: usize,
    scope: &mut Vec<(String, Option<String>)>,
    out: &mut String,
) {
    let ind = "  ".repeat(depth);
    let mark = scope.len();
    for d in &e.ns_decls {
        scope.push((d.uri.clone(), d.prefix.clone()));
    }
    let qname = |ns: &Option<String>, n: &str, scope: &[(String, Option<String>)]| match ns {
        Some(u) => format!("{}:{n}", prefix_for(u, scope)),
        None => n.to_string(),
    };
    let _ = write!(out, "{ind}<{}", qname(&e.namespace, &e.name, scope));
    for d in &e.ns_decls {
        match &d.prefix {
            Some(p) => {
                let _ = write!(out, "\n{ind}    xmlns:{p}=\"");
            }
            None => {
                let _ = write!(out, "\n{ind}    xmlns=\"");
            }
        }
        esc(&d.uri, out);
        out.push('"');
    }
    for a in &e.attributes {
        let _ = write!(out, "\n{ind}    {}=\"", qname(&a.namespace, &a.name, scope));
        match &a.value {
            Value::String(s) => esc(s, out),
            v => match (&a.raw, v) {
                (Some(r), _) => esc(r, out),
                _ => esc(&v.to_string(), out),
            },
        }
        out.push('"');
    }
    if e.children.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        for c in &e.children {
            match c {
                Node::Element(ch) => xml_elem(ch, depth + 1, scope, out),
                Node::Text(t) => {
                    out.push_str(&ind);
                    out.push_str("  ");
                    esc(&t.text, out);
                    out.push('\n');
                }
            }
        }
        let _ = writeln!(out, "{ind}</{}>", qname(&e.namespace, &e.name, scope));
    }
    scope.truncate(mark);
}

fn dump_elem(e: &Element, depth: usize, ns_count: usize, out: &mut String) {
    let mut ns_count = ns_count;
    for d in &e.ns_decls {
        let _ = writeln!(
            out,
            "{}N: {}={} (line={})",
            " ".repeat(ns_count * 2),
            d.prefix.as_deref().unwrap_or(""),
            d.uri,
            d.line
        );
        ns_count += 1;
    }
    let ind = " ".repeat(ns_count * 2 + depth * 4);
    let ename = match &e.namespace {
        Some(u) => format!("{u}:{}", e.name),
        None => e.name.clone(),
    };
    let _ = writeln!(out, "{ind}E: {ename} (line={})", e.line);
    for a in &e.attributes {
        let mut name = String::new();
        if let Some(u) = &a.namespace {
            name.push_str(u);
            name.push(':');
        }
        name.push_str(&a.name);
        if a.resource_id != 0 {
            let _ = write!(name, "(0x{:08x})", a.resource_id);
        }
        let _ = write!(out, "{ind}  A: {name}=");
        match &a.value {
            Value::String(s) => {
                let _ = write!(out, "\"{s}\"");
                if let Some(r) = a.raw.as_ref().filter(|r| !r.is_empty()) {
                    let _ = write!(out, " (Raw: \"{r}\")");
                }
            }
            v => {
                let _ = write!(out, "{v}");
                if let Some(r) = a.raw.as_ref().filter(|r| !r.is_empty()) {
                    let _ = write!(out, " (Raw: \"{r}\")");
                }
            }
        }
        out.push('\n');
    }
    for c in &e.children {
        match c {
            Node::Element(ch) => dump_elem(ch, depth + 1, ns_count, out),
            Node::Text(t) => {
                let _ = writeln!(out, "{ind}    T: '{}'", t.text);
            }
        }
    }
}

struct Writer {
    /// attribute names with resource ids, in string-index order
    names: Vec<(String, u32)>,
    name_idx: HashMap<(String, u32), u32>,
    others: Vec<String>,
    other_idx: HashMap<String, u32>,
}

impl Writer {
    fn collect_ids(&mut self, e: &Element) {
        for a in &e.attributes {
            if a.resource_id != 0 {
                let key = (a.name.clone(), a.resource_id);
                if !self.name_idx.contains_key(&key) {
                    self.name_idx.insert(key.clone(), self.names.len() as u32);
                    self.names.push(key);
                }
            }
        }
        for c in e.elements() {
            self.collect_ids(c);
        }
    }
    fn other(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.other_idx.get(s) {
            return i;
        }
        let i = self.others.len() as u32;
        self.other_idx.insert(s.to_string(), i);
        self.others.push(s.to_string());
        i
    }
    fn collect(&mut self, e: &Element) {
        for d in &e.ns_decls {
            if let Some(p) = &d.prefix {
                self.other(p);
            }
            self.other(&d.uri);
        }
        if let Some(n) = &e.namespace {
            self.other(n);
        }
        self.other(&e.name);
        for a in &e.attributes {
            if let Some(n) = &a.namespace {
                self.other(n);
            }
            if a.resource_id == 0 {
                self.other(&a.name);
            }
            if let Some(r) = &a.raw {
                self.other(r);
            }
            if let Value::String(s) = &a.value {
                self.other(s);
            }
        }
        for c in &e.children {
            match c {
                Node::Element(ch) => self.collect(ch),
                Node::Text(t) => {
                    self.other(&t.text);
                }
            }
        }
    }
    fn s(&self, s: &str, n_ids: usize) -> u32 {
        n_ids as u32 + self.other_idx[s]
    }
    fn emit(&self, e: &Element, n_ids: usize, out: &mut Vec<u8>) {
        let p32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        let p16 = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
        for d in &e.ns_decls {
            p16(out, RES_XML_START_NAMESPACE_TYPE);
            p16(out, 16);
            p32(out, 24);
            p32(out, d.line);
            p32(out, u32::MAX);
            p32(
                out,
                d.prefix
                    .as_ref()
                    .map(|p| self.s(p, n_ids))
                    .unwrap_or(u32::MAX),
            );
            p32(out, self.s(&d.uri, n_ids));
        }
        let ns = e
            .namespace
            .as_ref()
            .map(|n| self.s(n, n_ids))
            .unwrap_or(u32::MAX);
        p16(out, RES_XML_START_ELEMENT_TYPE);
        p16(out, 16);
        p32(out, (16 + 20 + 20 * e.attributes.len()) as u32);
        p32(out, e.line);
        p32(out, u32::MAX);
        p32(out, ns);
        p32(out, self.s(&e.name, n_ids));
        p16(out, 20);
        p16(out, 20);
        p16(out, e.attributes.len() as u16);
        p16(out, 0);
        p16(out, 0);
        p16(out, 0);
        for a in &e.attributes {
            p32(
                out,
                a.namespace
                    .as_ref()
                    .map(|n| self.s(n, n_ids))
                    .unwrap_or(u32::MAX),
            );
            let name_idx = if a.resource_id != 0 {
                self.name_idx[&(a.name.clone(), a.resource_id)]
            } else {
                self.s(&a.name, n_ids)
            };
            p32(out, name_idx);
            let raw = match (&a.raw, &a.value) {
                (Some(r), _) => self.s(r, n_ids),
                (None, Value::String(s)) => self.s(s, n_ids),
                _ => u32::MAX,
            };
            p32(out, raw);
            p16(out, 8);
            out.push(0);
            out.push(a.value.data_type());
            let data = match &a.value {
                Value::String(s) => self.s(s, n_ids),
                v => v.data(),
            };
            p32(out, data);
        }
        for c in &e.children {
            match c {
                Node::Element(ch) => self.emit(ch, n_ids, out),
                Node::Text(t) => {
                    p16(out, RES_XML_CDATA_TYPE);
                    p16(out, 16);
                    p32(out, 28);
                    p32(out, t.line);
                    p32(out, u32::MAX);
                    p32(out, self.s(&t.text, n_ids));
                    p16(out, 8);
                    out.push(0);
                    out.push(0);
                    p32(out, 0);
                }
            }
        }
        p16(out, RES_XML_END_ELEMENT_TYPE);
        p16(out, 16);
        p32(out, 24);
        p32(out, e.line);
        p32(out, u32::MAX);
        p32(out, ns);
        p32(out, self.s(&e.name, n_ids));
        for d in e.ns_decls.iter().rev() {
            p16(out, RES_XML_END_NAMESPACE_TYPE);
            p16(out, 16);
            p32(out, 24);
            p32(out, d.line);
            p32(out, u32::MAX);
            p32(
                out,
                d.prefix
                    .as_ref()
                    .map(|p| self.s(p, n_ids))
                    .unwrap_or(u32::MAX),
            );
            p32(out, self.s(&d.uri, n_ids));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> XmlDocument {
        let mut root = Element::new("manifest");
        root.line = 2;
        root.ns_decls.push(NsDecl {
            prefix: Some("android".into()),
            uri: ANDROID_NS.into(),
            line: 2,
        });
        root.attributes.push(Attribute {
            namespace: Some(ANDROID_NS.into()),
            name: "versionCode".into(),
            resource_id: 0x0101021b,
            raw: None,
            value: Value::Int(7),
        });
        root.attributes.push(Attribute {
            namespace: None,
            name: "package".into(),
            resource_id: 0,
            raw: Some("com.example".into()),
            value: Value::String("com.example".into()),
        });
        let mut app = Element::new("application");
        app.line = 3;
        app.attributes.push(Attribute {
            namespace: Some(ANDROID_NS.into()),
            name: "label".into(),
            resource_id: 0x01010001,
            raw: None,
            value: Value::Reference(0x7f010000),
        });
        app.attributes.push(Attribute {
            namespace: Some(ANDROID_NS.into()),
            name: "debuggable".into(),
            resource_id: 0x0101000f,
            raw: None,
            value: Value::Bool(true),
        });
        app.children.push(Node::Text(Text {
            text: "hi <&>".into(),
            line: 4,
        }));
        root.children.push(Node::Element(app));
        XmlDocument { root, utf8: false }
    }

    #[test]
    fn roundtrip_both_encodings() {
        let d = sample();
        for utf8 in [false, true] {
            let b = d.to_binary(utf8);
            let p = XmlDocument::parse(&b).unwrap();
            assert_eq!(p.utf8, utf8);
            assert_eq!(p.root, d.root);
        }
    }

    #[test]
    fn printers() {
        let d = sample();
        let x = d.to_xml();
        assert!(x.contains("android:versionCode=\"7\""), "{x}");
        assert!(x.contains("android:label=\"@0x7f010000\""));
        assert!(x.contains("hi &lt;&amp;&gt;"));
        let t = d.dump_tree();
        assert!(t.starts_with("N: android=http://schemas.android.com/apk/res/android (line=2)\n  E: manifest (line=2)\n"), "{t}");
        assert!(
            t.contains("A: http://schemas.android.com/apk/res/android:versionCode(0x0101021b)=7")
        );
        assert!(t.contains("A: package=\"com.example\" (Raw: \"com.example\")"));
    }

    #[test]
    fn truncation_never_panics() {
        let b = sample().to_binary(true);
        // (a cut right after the root's end tag only loses the end-namespace chunk: 24 bytes)
        for n in 0..b.len() - 24 {
            assert!(XmlDocument::parse(&b[..n]).is_err(), "prefix {n} parsed");
        }
        for n in b.len() - 24..b.len() {
            let _ = XmlDocument::parse(&b[..n]);
        }
        // single-byte mutations must not panic
        for i in 0..b.len() {
            for v in [0u8, 0xff, 0x7f] {
                let mut m = b.clone();
                m[i] = v;
                let _ = XmlDocument::parse(&m);
            }
        }
    }

    #[test]
    fn deep_nesting_rejected() {
        let mut e = Element::new("a");
        for _ in 0..(MAX_DEPTH + 5) {
            let mut p = Element::new("a");
            p.children.push(Node::Element(e));
            e = p;
        }
        let b = XmlDocument {
            root: e,
            utf8: true,
        }
        .to_binary(true);
        assert!(XmlDocument::parse(&b).is_err());
    }
}
