//! Android document URIs <-> host paths.
//!
//! `content://com.rubisco.files.documents/document/<Uri.encode(docId)>` where the document id is `<root>:<relative path>`
//! (`DocumentsContract.buildDocumentUri`). `Uri.encode` leaves `A-Za-z0-9 _ - ! . ~ ' ( ) *` and encodes everything else (`:` -> `%3A`, `/` -> `%2F`).

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::fs::parse_doc;

pub const AUTHORITY: &str = "com.rubisco.files.documents";
pub const CLIP_AUTHORITY: &str = "com.rubisco.files.clip";

/// `android.net.Uri.encode(s)`.
pub fn android_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'!' | b'.' | b'~' | b'\'' | b'(' | b')' | b'*' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() {
                return None;
            }
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn document_uri(doc_id: &str) -> String {
    format!("content://{AUTHORITY}/document/{}", android_encode(doc_id))
}

/// The document id in a `content://com.rubisco.files.documents/...` URI (document or tree-document form).
pub fn doc_id_of_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("content://")?.strip_prefix(AUTHORITY)?;
    let seg = rest.rsplit_once("/document/").map(|(_, d)| d).or_else(|| rest.strip_prefix("/document/"))?;
    decode(seg.split(['?', '#']).next()?)
}

/// A host path as a document id (`None` when it is outside every root).
pub fn path_to_doc(cfg: &Config, path: &Path) -> Option<String> {
    cfg.roots.iter().filter(|r| !r.hidden).find_map(|r| {
        let rel = path.strip_prefix(&r.path).ok()?;
        let rel = rel.to_str()?;
        if rel.split('/').any(|c| c.starts_with('.')) {
            return None;
        }
        Some(format!("{}:{}", r.id, rel))
    })
}

/// A document id as the host path (the daemon resolves for real, this is for display / logging / the Linux side of a URI list).
pub fn doc_to_path(cfg: &Config, doc: &str) -> Option<PathBuf> {
    let (root, rel) = parse_doc(doc).ok()?;
    let r = cfg.root(&root).filter(|r| !r.hidden)?;
    Some(if rel.is_empty() { r.path.clone() } else { r.path.join(rel) })
}

/// `rbdesk::clip::UriMap` over the configured roots (the implementation lives in rbserver; these are the two halves).
pub fn android_to_linux_uri(cfg: &Config, uri: &str) -> Option<String> {
    if let Some(p) = uri.strip_prefix("file://") {
        let path = crate_path(p)?;
        return path_to_doc(cfg, &path).map(|_| uri.to_string());
    }
    let doc = doc_id_of_uri(uri)?;
    let p = doc_to_path(cfg, &doc)?;
    Some(format!("file://{}", pct_path(&p.to_string_lossy())))
}

fn crate_path(p: &str) -> Option<PathBuf> {
    p.starts_with('/').then(|| decode(p)).flatten().map(PathBuf::from)
}

fn pct_path(p: &str) -> String {
    let mut o = String::new();
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn linux_path_to_android_uri(cfg: &Config, path: &str) -> Option<String> {
    path_to_doc(cfg, Path::new(path)).map(|d| document_uri(&d))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Root;

    fn cfg() -> Config {
        Config { roots: vec![Root { id: "documents".into(), title: "Documents".into(), path: "/home/u/Documents".into(), writable: true, hidden: false }, Root { id: "clip".into(), title: "c".into(), path: "/data/clip".into(), writable: true, hidden: true }] }
    }

    #[test]
    fn encode_matches_android_uri_encode() {
        assert_eq!(android_encode("documents:a b/ç.txt"), "documents%3Aa%20b%2F%C3%A7.txt");
        assert_eq!(decode("documents%3Aa%20b%2F%C3%A7.txt").as_deref(), Some("documents:a b/ç.txt"));
        assert_eq!(decode("%zz"), None);
        assert_eq!(decode("100%"), None);
    }

    #[test]
    fn uris_and_paths() {
        let c = cfg();
        let u = linux_path_to_android_uri(&c, "/home/u/Documents/a b/ç.txt").unwrap();
        assert_eq!(u, "content://com.rubisco.files.documents/document/documents%3Aa%20b%2F%C3%A7.txt");
        assert_eq!(doc_id_of_uri(&u).as_deref(), Some("documents:a b/ç.txt"));
        assert_eq!(android_to_linux_uri(&c, &u).as_deref(), Some("file:///home/u/Documents/a%20b/%C3%A7.txt"));
        // the tree form
        let t = "content://com.rubisco.files.documents/tree/documents%3A/document/documents%3Asub%2Fx.txt";
        assert_eq!(doc_id_of_uri(t).as_deref(), Some("documents:sub/x.txt"));
        // outside the roots, hidden names, the hidden root, other authorities
        assert_eq!(linux_path_to_android_uri(&c, "/etc/passwd"), None);
        assert_eq!(linux_path_to_android_uri(&c, "/home/u/Documents/.ssh/id"), None);
        assert_eq!(android_to_linux_uri(&c, "content://com.rubisco.files.documents/document/clip%3Ax"), None);
        assert_eq!(android_to_linux_uri(&c, "content://other/document/documents%3Aa"), None);
        assert_eq!(android_to_linux_uri(&c, "content://com.rubisco.files.documents/document/documents%3A..%2Fx"), None);
        assert_eq!(android_to_linux_uri(&c, "file:///home/u/Documents/a.txt").as_deref(), Some("file:///home/u/Documents/a.txt"));
        assert_eq!(android_to_linux_uri(&c, "file:///etc/passwd"), None);
    }
}
