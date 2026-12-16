//! `android.net.Uri`.
//!
//! Spec: frameworks/base/core/java/android/net/Uri.java (Android 16 QPR2)
//!
//! Wire (`Uri.CREATOR`, Uri.java:1820; `Uri.writeToParcel(Parcel, Uri)` :1846):
//!
//! ```text
//!   null:          int32 0                                  NULL_TYPE_ID  (:1815)
//!   StringUri:     int32 1, String8(uri string)             (:498, :519-522)
//!   OpaqueUri:     int32 2, String8(toString())             (:873, :898-901)
//!   HierarchicalUri: int32 3, String8(toString())           (:1187, :1224-1227)
//! ```
//!
//! In this release every flavour is sent as its string (`toString()`), and the
//! reader re-parses it (`OpaqueUri.readFrom` :887, `HierarchicalUri.readFrom`
//! :1206). When a Uri is sent as a Parcelable *value* the class name is
//! `android.net.Uri$StringUri` / `$OpaqueUri` / `$HierarchicalUri`
//! ([`Uri::class_name`]).
//!
//! The component model (`Part`, `PathPart`, encoded vs decoded, `Part.NULL` vs
//! `Part.EMPTY`) follows Uri.java:2046-2339.

use std::fmt;

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;
use crate::value::NamedParcelable;

pub const NULL_TYPE_ID: i32 = 0;
pub const STRING_URI_TYPE_ID: i32 = 1;
pub const OPAQUE_URI_TYPE_ID: i32 = 2;
pub const HIERARCHICAL_URI_TYPE_ID: i32 = 3;

/// `Uri.Part`: one component, held encoded or decoded (the other form is derived).
/// `Null` is `Part.NULL` (both forms null), `Empty` is `Part.EMPTY` ("" and ""); both are "empty".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Null,
    Empty,
    Encoded(String),
    Decoded(String),
}

impl Part {
    /// `Part.fromEncoded`.
    pub fn from_encoded(s: Option<&str>) -> Part {
        match s {
            None => Part::Null,
            Some("") => Part::Empty,
            Some(s) => Part::Encoded(s.to_string()),
        }
    }
    /// `Part.fromDecoded`.
    pub fn from_decoded(s: Option<&str>) -> Part {
        match s {
            None => Part::Null,
            Some("") => Part::Empty,
            Some(s) => Part::Decoded(s.to_string()),
        }
    }
    /// `Part.isEmpty` (true for both `NULL` and `EMPTY`).
    pub fn is_empty(&self) -> bool {
        matches!(self, Part::Null | Part::Empty)
    }
    pub fn encoded(&self) -> Option<String> {
        match self {
            Part::Null => None,
            Part::Empty => Some(String::new()),
            Part::Encoded(s) => Some(s.clone()),
            Part::Decoded(s) => Some(Uri::encode(s, None)),
        }
    }
    pub fn decoded(&self) -> Option<String> {
        match self {
            Part::Null => None,
            Part::Empty => Some(String::new()),
            Part::Encoded(s) => Some(Uri::decode(s)),
            Part::Decoded(s) => Some(s.clone()),
        }
    }
}

/// `Uri.PathPart`: like [`Part`] but the encoded form of a decoded path keeps `/` (`encode(decoded, "/")`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathPart {
    Null,
    Encoded(String),
    Decoded(String),
}

impl PathPart {
    pub fn from_encoded(s: Option<&str>) -> PathPart {
        match s {
            None => PathPart::Null,
            Some(s) => PathPart::Encoded(s.to_string()),
        }
    }
    pub fn from_decoded(s: Option<&str>) -> PathPart {
        match s {
            None => PathPart::Null,
            Some(s) => PathPart::Decoded(s.to_string()),
        }
    }
    pub fn encoded(&self) -> Option<String> {
        match self {
            PathPart::Null => None,
            PathPart::Encoded(s) => Some(s.clone()),
            PathPart::Decoded(s) => Some(Uri::encode(s, Some("/"))),
        }
    }
    pub fn decoded(&self) -> Option<String> {
        match self {
            PathPart::Null => None,
            PathPart::Encoded(s) => Some(Uri::decode(s)),
            PathPart::Decoded(s) => Some(s.clone()),
        }
    }
    /// `PathPart.getPathSegments` (Uri.java:2203): decoded, skipping empty segments.
    pub fn segments(&self) -> Vec<String> {
        let Some(path) = self.encoded() else { return Vec::new() };
        path.split('/').filter(|s| !s.is_empty()).map(Uri::decode).collect()
    }
    fn raw(&self) -> Option<&str> {
        match self {
            PathPart::Null => None,
            PathPart::Encoded(s) | PathPart::Decoded(s) => Some(s),
        }
    }
    /// `PathPart.makeAbsolute` (Uri.java:2313).
    pub fn make_absolute(self) -> PathPart {
        match self.raw() {
            None => self,
            Some(s) if s.is_empty() || s.starts_with('/') => self,
            Some(_) => match self {
                PathPart::Encoded(s) => PathPart::Encoded(format!("/{s}")),
                PathPart::Decoded(s) => PathPart::Decoded(format!("/{s}")),
                PathPart::Null => PathPart::Null,
            },
        }
    }
    /// `PathPart.appendEncodedSegment` (Uri.java:2236).
    pub fn append_encoded_segment(old: Option<&PathPart>, seg: &str) -> PathPart {
        let Some(old) = old else { return PathPart::Encoded(format!("/{seg}")) };
        let old_path = old.encoded().unwrap_or_default();
        let new = if old_path.is_empty() {
            format!("/{seg}")
        } else if old_path.ends_with('/') {
            format!("{old_path}{seg}")
        } else {
            format!("{old_path}/{seg}")
        };
        PathPart::Encoded(new)
    }
}

#[derive(Debug, Clone)]
enum Kind {
    /// `Uri.parse(...)`: `StringUri`, which keeps the string as given.
    String(String),
    /// `OpaqueUri`. `scheme` is only null for a malformed parcel (Java prints "null").
    Opaque { scheme: Option<String>, ssp: Part, fragment: Part },
    /// `HierarchicalUri`.
    Hierarchical { scheme: Option<String>, authority: Part, path: PathPart, query: Part, fragment: Part },
}

/// `android.net.Uri`.
#[derive(Debug, Clone)]
pub struct Uri {
    kind: Kind,
}

impl PartialEq for Uri {
    /// `Uri.equals`: same `toString()` (Uri.java:`equals`).
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}
impl Eq for Uri {}
impl std::hash::Hash for Uri {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.to_string().hash(h)
    }
}
impl PartialOrd for Uri {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Uri {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // String.compareTo compares UTF-16 units; for the BMP this equals comparing code points, which is
        // what str::cmp does on UTF-8. (Differs only between BMP-high and supplementary characters.)
        self.to_string().cmp(&other.to_string())
    }
}

impl fmt::Display for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::String(s) => f.write_str(s),
            Kind::Opaque { scheme, ssp, fragment } => {
                // OpaqueUri.toString (Uri.java:981)
                write!(f, "{}:{}", scheme.as_deref().unwrap_or("null"), ssp.encoded().unwrap_or_default())?;
                if !fragment.is_empty() {
                    write!(f, "#{}", fragment.encoded().unwrap_or_default())?;
                }
                Ok(())
            }
            Kind::Hierarchical { scheme, authority, path, query, fragment } => {
                // HierarchicalUri.makeUriString (Uri.java:1328)
                if let Some(s) = scheme {
                    write!(f, "{s}:")?;
                }
                if let Some(a) = authority.encoded() {
                    write!(f, "//{a}")?;
                }
                if let Some(p) = path.encoded() {
                    f.write_str(&p)?;
                }
                if !query.is_empty() {
                    write!(f, "?{}", query.encoded().unwrap_or_default())?;
                }
                if !fragment.is_empty() {
                    write!(f, "#{}", fragment.encoded().unwrap_or_default())?;
                }
                Ok(())
            }
        }
    }
}

/// Index of the first `c` at or after `from` (`String.indexOf(char, from)`; a negative `from` is 0).
fn index_of(s: &str, c: u8, from: isize) -> isize {
    let from = from.max(0) as usize;
    if from >= s.len() {
        return -1;
    }
    s.as_bytes()[from..].iter().position(|b| *b == c).map_or(-1, |i| (i + from) as isize)
}

fn byte_at(s: &str, i: isize) -> Option<u8> {
    if i < 0 { None } else { s.as_bytes().get(i as usize).copied() }
}

/// `StringUri.parseAuthority` (Uri.java:737).
fn parse_authority(s: &str, ssi: isize) -> Option<String> {
    let len = s.len() as isize;
    if len > ssi + 2 && byte_at(s, ssi + 1) == Some(b'/') && byte_at(s, ssi + 2) == Some(b'/') {
        let mut end = ssi + 3;
        while end < len {
            if matches!(byte_at(s, end), Some(b'/' | b'\\' | b'?' | b'#')) {
                break;
            }
            end += 1;
        }
        Some(s[(ssi + 3) as usize..end as usize].to_string())
    } else {
        None
    }
}

/// `StringUri.parsePath(uriString, ssi)` (Uri.java:778).
fn parse_path_str(s: &str, ssi: isize) -> String {
    let len = s.len() as isize;
    let mut path_start;
    if len > ssi + 2 && byte_at(s, ssi + 1) == Some(b'/') && byte_at(s, ssi + 2) == Some(b'/') {
        path_start = ssi + 3;
        while path_start < len {
            match byte_at(s, path_start) {
                Some(b'?' | b'#') => return String::new(),
                Some(b'/' | b'\\') => break,
                _ => {}
            }
            path_start += 1;
        }
    } else {
        path_start = ssi + 1;
    }
    let mut path_end = path_start;
    while path_end < len {
        if matches!(byte_at(s, path_end), Some(b'?' | b'#')) {
            break;
        }
        path_end += 1;
    }
    s[path_start as usize..path_end as usize].to_string()
}

/// The decomposition of a `StringUri` (and, by re-parsing `toString()`, of the other two when read).
struct Parsed {
    ssi: isize,
    fsi: isize,
}

impl Parsed {
    fn of(s: &str) -> Parsed {
        let ssi = index_of(s, b':', 0);
        Parsed { ssi, fsi: index_of(s, b'#', ssi) }
    }
}

impl Uri {
    // ---- construction ---------------------------------------------------------------------

    /// `Uri.parse`.
    pub fn parse(s: &str) -> Uri {
        Uri { kind: Kind::String(s.to_string()) }
    }

    /// `Uri.fromParts(scheme, ssp, fragment)`: an opaque Uri; `ssp` and `fragment` are decoded forms.
    pub fn from_parts(scheme: &str, ssp: &str, fragment: Option<&str>) -> Uri {
        Uri {
            kind: Kind::Opaque {
                scheme: Some(scheme.to_string()),
                ssp: Part::from_decoded(Some(ssp)),
                fragment: Part::from_decoded(fragment),
            },
        }
    }

    /// `Uri.fromFile(path)` (`path` already absolute).
    pub fn from_file(abs_path: &str) -> Uri {
        Uri::hierarchical(
            Some("file".into()),
            Part::Empty,
            PathPart::from_decoded(Some(abs_path)),
            Part::Null,
            Part::Null,
        )
    }

    /// `new HierarchicalUri(...)` (Uri.java:1193): null parts become `Part.NULL`; the path is made
    /// absolute if there is a (non-empty) scheme or a non-empty authority.
    fn hierarchical(scheme: Option<String>, authority: Part, path: PathPart, query: Part, fragment: Part) -> Uri {
        let has_scheme_or_authority = scheme.as_deref().is_some_and(|s| !s.is_empty()) || !authority.is_empty();
        let path = if has_scheme_or_authority { path.make_absolute() } else { path };
        Uri { kind: Kind::Hierarchical { scheme, authority, path, query, fragment } }
    }

    /// `Uri.EMPTY`.
    pub fn empty() -> Uri {
        Uri::hierarchical(None, Part::Null, PathPart::Encoded(String::new()), Part::Null, Part::Null)
    }

    /// `Class.getName()` of the Java object `Parcel.writeParcelable` would name.
    pub fn class_name(&self) -> &'static str {
        match self.kind {
            Kind::String(_) => "android.net.Uri$StringUri",
            Kind::Opaque { .. } => "android.net.Uri$OpaqueUri",
            Kind::Hierarchical { .. } => "android.net.Uri$HierarchicalUri",
        }
    }

    /// `Uri.encode(s, allow)` (Uri.java:1883): everything except `A-Za-z0-9_-!.~'()*` and `allow` as `%XX` UTF-8.
    pub fn encode(s: &str, allow: Option<&str>) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            let allowed = ch.is_ascii_alphanumeric()
                || "_-!.~'()*".contains(ch)
                || allow.is_some_and(|a| a.contains(ch));
            if allowed {
                out.push(ch);
            } else {
                let mut buf = [0u8; 4];
                for b in ch.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
        }
        out
    }

    /// `Uri.decode(s)`: `%XX` octets as UTF-8, malformed octets and escapes become U+FFFD
    /// (libcore `UriCodec.decode(s, false, UTF_8, false)`; the exact treatment of a malformed `%`
    /// is from memory: UNVERIFIED, libcore is not in the source checkout).
    pub fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::<u8>::with_capacity(b.len());
        let mut i = 0;
        let hex = |c: u8| (c as char).to_digit(16);
        while i < b.len() {
            if b[i] == b'%' {
                match (b.get(i + 1).and_then(|c| hex(*c)), b.get(i + 2).and_then(|c| hex(*c))) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.extend_from_slice("\u{fffd}".as_bytes());
                        i += 1;
                    }
                }
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    // ---- accessors ------------------------------------------------------------------------

    pub fn is_hierarchical(&self) -> bool {
        match &self.kind {
            Kind::String(s) => {
                let ssi = index_of(s, b':', 0);
                if ssi == -1 {
                    return true; // all relative URIs are hierarchical
                }
                if s.len() as isize == ssi + 1 {
                    return false; // no ssp
                }
                byte_at(s, ssi + 1) == Some(b'/')
            }
            Kind::Opaque { .. } => false,
            Kind::Hierarchical { .. } => true,
        }
    }
    pub fn is_opaque(&self) -> bool {
        !self.is_hierarchical()
    }
    pub fn is_relative(&self) -> bool {
        match &self.kind {
            Kind::String(s) => index_of(s, b':', 0) == -1,
            Kind::Opaque { scheme, .. } | Kind::Hierarchical { scheme, .. } => scheme.is_none(),
        }
    }
    pub fn is_absolute(&self) -> bool {
        !self.is_relative()
    }

    pub fn scheme(&self) -> Option<String> {
        match &self.kind {
            Kind::String(s) => {
                let ssi = index_of(s, b':', 0);
                (ssi != -1).then(|| s[..ssi as usize].to_string())
            }
            Kind::Opaque { scheme, .. } | Kind::Hierarchical { scheme, .. } => scheme.clone(),
        }
    }

    fn ssp_part(&self) -> Part {
        match &self.kind {
            Kind::String(s) => {
                // StringUri.parseSsp (Uri.java:593): between ssi and fsi
                let pr = Parsed::of(s);
                let from = (pr.ssi + 1) as usize;
                let part = if pr.fsi == -1 { &s[from..] } else { &s[from..pr.fsi as usize] };
                Part::from_encoded(Some(part))
            }
            Kind::Opaque { ssp, .. } => ssp.clone(),
            Kind::Hierarchical { authority, path, query, .. } => {
                // makeSchemeSpecificPart / appendSspTo
                let mut b = String::new();
                if let Some(a) = authority.encoded() {
                    b.push_str("//");
                    b.push_str(&a);
                }
                if let Some(p) = path.encoded() {
                    b.push_str(&p);
                }
                if !query.is_empty() {
                    b.push('?');
                    b.push_str(&query.encoded().unwrap_or_default());
                }
                Part::from_encoded(Some(&b))
            }
        }
    }
    pub fn encoded_scheme_specific_part(&self) -> Option<String> {
        self.ssp_part().encoded()
    }
    pub fn scheme_specific_part(&self) -> Option<String> {
        self.ssp_part().decoded()
    }

    fn authority_part(&self) -> Part {
        match &self.kind {
            Kind::String(s) => Part::from_encoded(parse_authority(s, index_of(s, b':', 0)).as_deref()),
            Kind::Opaque { .. } => Part::Null,
            Kind::Hierarchical { authority, .. } => authority.clone(),
        }
    }
    pub fn encoded_authority(&self) -> Option<String> {
        self.authority_part().encoded()
    }
    pub fn authority(&self) -> Option<String> {
        self.authority_part().decoded()
    }

    fn path_part(&self) -> PathPart {
        match &self.kind {
            Kind::String(s) => {
                // StringUri.parsePath() (Uri.java:643): opaque -> null
                let ssi = index_of(s, b':', 0);
                if ssi > -1 {
                    if ssi as usize + 1 == s.len() || byte_at(s, ssi + 1) != Some(b'/') {
                        return PathPart::Null;
                    }
                }
                PathPart::from_encoded(Some(&parse_path_str(s, ssi)))
            }
            Kind::Opaque { .. } => PathPart::Null,
            Kind::Hierarchical { path, .. } => path.clone(),
        }
    }
    pub fn encoded_path(&self) -> Option<String> {
        self.path_part().encoded()
    }
    pub fn path(&self) -> Option<String> {
        self.path_part().decoded()
    }
    pub fn path_segments(&self) -> Vec<String> {
        self.path_part().segments()
    }
    pub fn last_path_segment(&self) -> Option<String> {
        self.path_segments().pop()
    }

    fn query_part(&self) -> Part {
        match &self.kind {
            Kind::String(s) => {
                // StringUri.parseQuery (Uri.java:679)
                let ssi = index_of(s, b':', 0);
                let qsi = index_of(s, b'?', ssi);
                if qsi == -1 {
                    return Part::Null;
                }
                let fsi = index_of(s, b'#', ssi);
                if fsi == -1 {
                    return Part::from_encoded(Some(&s[qsi as usize + 1..]));
                }
                if fsi < qsi {
                    return Part::Null;
                }
                Part::from_encoded(Some(&s[qsi as usize + 1..fsi as usize]))
            }
            Kind::Opaque { .. } => Part::Null,
            Kind::Hierarchical { query, .. } => query.clone(),
        }
    }
    pub fn encoded_query(&self) -> Option<String> {
        self.query_part().encoded()
    }
    pub fn query(&self) -> Option<String> {
        self.query_part().decoded()
    }

    fn fragment_part(&self) -> Part {
        match &self.kind {
            Kind::String(s) => {
                let fsi = Parsed::of(s).fsi;
                Part::from_encoded((fsi != -1).then(|| &s[fsi as usize + 1..]))
            }
            Kind::Opaque { fragment, .. } | Kind::Hierarchical { fragment, .. } => fragment.clone(),
        }
    }
    pub fn encoded_fragment(&self) -> Option<String> {
        self.fragment_part().encoded()
    }
    pub fn fragment(&self) -> Option<String> {
        self.fragment_part().decoded()
    }

    pub fn encoded_user_info(&self) -> Option<String> {
        if self.is_opaque() {
            return None;
        }
        let a = self.encoded_authority()?;
        a.rfind('@').map(|i| a[..i].to_string())
    }
    pub fn user_info(&self) -> Option<String> {
        self.encoded_user_info().map(|s| Uri::decode(&s))
    }

    /// Reverse search for the ':' that precedes only ASCII digits (AbstractHierarchicalUri.findPortSeparator).
    fn find_port_separator(authority: &str) -> Option<usize> {
        for (i, c) in authority.char_indices().rev() {
            if c == ':' {
                return Some(i);
            }
            if !c.is_ascii_digit() {
                return None;
            }
        }
        None
    }

    pub fn host(&self) -> Option<String> {
        if self.is_opaque() {
            return None;
        }
        let authority = self.encoded_authority()?;
        let user = authority.rfind('@').map_or(0, |i| i + 1);
        let host = match Self::find_port_separator(&authority) {
            Some(p) if p >= user => &authority[user..p],
            Some(_) => "",
            None => &authority[user..],
        };
        Some(Uri::decode(host))
    }

    pub fn port(&self) -> i32 {
        if self.is_opaque() {
            return -1;
        }
        let Some(authority) = self.encoded_authority() else { return -1 };
        match Self::find_port_separator(&authority) {
            None => -1,
            Some(p) => Uri::decode(&authority[p + 1..]).parse::<i32>().unwrap_or(-1),
        }
    }

    /// `Uri.getQueryParameter(key)` (Uri.java:1721) for a hierarchical Uri.
    pub fn query_parameter(&self, key: &str) -> Option<String> {
        if self.is_opaque() {
            return None;
        }
        let query = self.encoded_query()?;
        let encoded_key = Uri::encode(key, None);
        for part in query.split('&') {
            let (name, value) = match part.find('=') {
                Some(i) => (&part[..i], Some(&part[i + 1..])),
                None => (part, None),
            };
            if name == encoded_key {
                return Some(match value {
                    None => String::new(),
                    Some(v) => Uri::decode(&v.replace('+', " ")),
                });
            }
        }
        None
    }

    /// `Uri.normalizeScheme` (lower-cases the scheme).
    pub fn normalize_scheme(&self) -> Uri {
        match self.scheme() {
            Some(s) if s != s.to_lowercase() => self.build_upon().scheme(Some(&s.to_lowercase())).build(),
            _ => self.clone(),
        }
    }

    /// `Uri.withAppendedPath(base, encodedSegment)`.
    pub fn with_appended_path(&self, segment: &str) -> Uri {
        self.build_upon().append_encoded_path(segment).build()
    }

    /// `Uri.isPathPrefixMatch`.
    pub fn is_path_prefix_match(&self, prefix: &Uri) -> bool {
        if self.scheme() != prefix.scheme() || self.authority() != prefix.authority() {
            return false;
        }
        let (seg, pseg) = (self.path_segments(), prefix.path_segments());
        seg.len() >= pseg.len() && seg.iter().zip(pseg.iter()).all(|(a, b)| a == b)
    }

    /// `Uri.buildUpon`.
    pub fn build_upon(&self) -> UriBuilder {
        if self.is_hierarchical() {
            UriBuilder {
                scheme: self.scheme(),
                opaque_part: None,
                authority: Some(self.authority_part()),
                path: Some(self.path_part()),
                query: Some(self.query_part()),
                fragment: Some(self.fragment_part()),
            }
        } else {
            UriBuilder {
                scheme: self.scheme(),
                opaque_part: Some(self.ssp_part()),
                authority: None,
                path: None,
                query: None,
                fragment: Some(self.fragment_part()),
            }
        }
    }

    // ---- wire ---------------------------------------------------------------------------

    /// `Uri.writeToParcel(Parcel, Uri)`: null is the single int 0.
    pub fn write_nullable(p: &mut Parcel, uri: Option<&Uri>) {
        match uri {
            None => p.write_i32(NULL_TYPE_ID),
            Some(u) => u.write_to_parcel(p),
        }
    }

    /// `Uri.CREATOR.createFromParcel`: `None` for the null marker.
    pub fn read_nullable(p: &mut Parcel) -> AbiResult<Option<Uri>> {
        let ty = p.read_i32()?;
        match ty {
            NULL_TYPE_ID => Ok(None),
            STRING_URI_TYPE_ID => Ok(Some(Uri::parse(&read_string8_nn(p)?))),
            OPAQUE_URI_TYPE_ID => {
                // OpaqueUri.readFrom (Uri.java:887)
                let s = read_string8_nn(p)?;
                let su = Uri::parse(&s);
                Ok(Some(Uri {
                    kind: Kind::Opaque { scheme: su.scheme(), ssp: su.ssp_part(), fragment: su.fragment_part() },
                }))
            }
            HIERARCHICAL_URI_TYPE_ID => {
                // HierarchicalUri.readFrom (Uri.java:1206)
                let s = read_string8_nn(p)?;
                let su = Uri::parse(&s);
                Ok(Some(Uri::hierarchical(
                    su.scheme(),
                    su.authority_part(),
                    su.path_part(),
                    su.query_part(),
                    su.fragment_part(),
                )))
            }
            other => Err(AbiError::bad(format!("Unknown URI type: {other}"))),
        }
    }
}

impl Parcelable for Uri {
    /// `Uri.writeToParcel(Parcel, int)` of the concrete flavour (never null).
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.kind {
            Kind::String(s) => {
                p.write_i32(STRING_URI_TYPE_ID);
                write_string8(p, Some(s));
            }
            Kind::Opaque { .. } => {
                p.write_i32(OPAQUE_URI_TYPE_ID);
                write_string8(p, Some(&self.to_string()));
            }
            Kind::Hierarchical { .. } => {
                p.write_i32(HIERARCHICAL_URI_TYPE_ID);
                write_string8(p, Some(&self.to_string()));
            }
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        match Uri::read_nullable(p) {
            Ok(Some(u)) => Ok(u),
            Ok(None) => Err(UNEXPECTED_NULL),
            Err(e) => Err(to_status(e)),
        }
    }
}

// The Parcelable class name depends on the flavour, so `NamedParcelable` is implemented for the
// common reading case only; use `Uri::class_name` to pick the name when encoding a value.
impl NamedParcelable for Uri {
    const CLASS_NAME: &'static str = "android.net.Uri$StringUri";
}

/// `Uri.Builder`.
#[derive(Debug, Clone, Default)]
pub struct UriBuilder {
    scheme: Option<String>,
    opaque_part: Option<Part>,
    authority: Option<Part>,
    path: Option<PathPart>,
    query: Option<Part>,
    fragment: Option<Part>,
}

impl UriBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn scheme(mut self, scheme: Option<&str>) -> Self {
        // Builder.scheme: scheme.replace("://", "")
        self.scheme = scheme.map(|s| s.replace("://", ""));
        self
    }
    pub fn opaque_part(mut self, decoded: &str) -> Self {
        self.opaque_part = Some(Part::from_decoded(Some(decoded)));
        self
    }
    pub fn encoded_opaque_part(mut self, encoded: &str) -> Self {
        self.opaque_part = Some(Part::from_encoded(Some(encoded)));
        self
    }
    pub fn authority(mut self, decoded: &str) -> Self {
        self.opaque_part = None;
        self.authority = Some(Part::from_decoded(Some(decoded)));
        self
    }
    pub fn encoded_authority(mut self, encoded: &str) -> Self {
        self.opaque_part = None;
        self.authority = Some(Part::from_encoded(Some(encoded)));
        self
    }
    pub fn path(mut self, decoded: &str) -> Self {
        self.opaque_part = None;
        self.path = Some(PathPart::from_decoded(Some(decoded)));
        self
    }
    pub fn encoded_path(mut self, encoded: &str) -> Self {
        self.opaque_part = None;
        self.path = Some(PathPart::from_encoded(Some(encoded)));
        self
    }
    pub fn append_path(self, segment: &str) -> Self {
        let enc = Uri::encode(segment, None);
        self.append_encoded_path(&enc)
    }
    pub fn append_encoded_path(mut self, segment: &str) -> Self {
        self.opaque_part = None;
        self.path = Some(PathPart::append_encoded_segment(self.path.as_ref(), segment));
        self
    }
    pub fn query(mut self, decoded: &str) -> Self {
        self.opaque_part = None;
        self.query = Some(Part::from_decoded(Some(decoded)));
        self
    }
    pub fn encoded_query(mut self, encoded: &str) -> Self {
        self.opaque_part = None;
        self.query = Some(Part::from_encoded(Some(encoded)));
        self
    }
    pub fn fragment(mut self, decoded: Option<&str>) -> Self {
        self.fragment = Some(Part::from_decoded(decoded));
        self
    }
    pub fn encoded_fragment(mut self, encoded: &str) -> Self {
        self.fragment = Some(Part::from_encoded(Some(encoded)));
        self
    }
    pub fn append_query_parameter(mut self, key: &str, value: &str) -> Self {
        self.opaque_part = None;
        let param = format!("{}={}", Uri::encode(key, None), Uri::encode(value, None));
        let old = self.query.as_ref().and_then(|q| q.encoded()).unwrap_or_default();
        self.query = Some(Part::from_encoded(Some(&if old.is_empty() { param } else { format!("{old}&{param}") })));
        self
    }
    pub fn clear_query(mut self) -> Self {
        self.opaque_part = None;
        self.query = None;
        self
    }

    /// `Builder.build` (Uri.java:1571). An opaque Uri without scheme is an error in Java
    /// (`UnsupportedOperationException`): here the scheme stays "null" like a malformed parcel.
    pub fn build(self) -> Uri {
        if let Some(ssp) = self.opaque_part {
            return Uri {
                kind: Kind::Opaque { scheme: self.scheme, ssp, fragment: self.fragment.unwrap_or(Part::Null) },
            };
        }
        let mut path = match self.path {
            None | Some(PathPart::Null) => PathPart::Encoded(String::new()),
            Some(p) => p,
        };
        let has_scheme_or_authority =
            self.scheme.is_some() || self.authority.as_ref().is_some_and(|a| *a != Part::Null);
        if has_scheme_or_authority {
            path = path.make_absolute();
        }
        Uri::hierarchical(
            self.scheme,
            self.authority.unwrap_or(Part::Null),
            path,
            self.query.unwrap_or(Part::Null),
            self.fragment.unwrap_or(Part::Null),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(u: &Uri) -> Vec<u8> {
        let mut p = Parcel::new();
        u.write_to_parcel(&mut p);
        p.data().to_vec()
    }

    #[test]
    fn string_uri_golden_bytes() {
        // Uri.parse("a:b"): int32 1, String8 "a:b" = len 3, 'a' ':' 'b' NUL
        assert_eq!(wire(&Uri::parse("a:b")), vec![1, 0, 0, 0, 3, 0, 0, 0, b'a', b':', b'b', 0]);
    }

    #[test]
    fn null_uri_is_a_zero_word() {
        let mut p = Parcel::new();
        Uri::write_nullable(&mut p, None);
        assert_eq!(p.data(), &[0, 0, 0, 0]);
        p.rewind();
        assert_eq!(Uri::read_nullable(&mut p).unwrap(), None);
    }

    #[test]
    fn opaque_and_hierarchical_flavours_use_their_type_ids() {
        let o = Uri::from_parts("mailto", "a@b.c", Some("frag"));
        assert_eq!(o.to_string(), "mailto:a%40b.c#frag");
        let w = wire(&o);
        assert_eq!(&w[..4], &2i32.to_le_bytes());
        let mut p = Parcel::from_bytes(w);
        let back = Uri::read_nullable(&mut p).unwrap().unwrap();
        assert_eq!(back, o);
        assert!(back.is_opaque());
        assert_eq!(back.scheme_specific_part().as_deref(), Some("a@b.c"));
        assert_eq!(back.fragment().as_deref(), Some("frag"));

        let h = Uri::from_file("/sdcard/a b.txt");
        assert_eq!(h.to_string(), "file:///sdcard/a%20b.txt");
        let w = wire(&h);
        assert_eq!(&w[..4], &3i32.to_le_bytes());
        let mut p = Parcel::from_bytes(w);
        let back = Uri::read_nullable(&mut p).unwrap().unwrap();
        assert_eq!(back.path().as_deref(), Some("/sdcard/a b.txt"));
        assert_eq!(back.class_name(), "android.net.Uri$HierarchicalUri");
    }

    #[test]
    fn unknown_type_id_is_an_error() {
        let mut p = Parcel::from_bytes(vec![9, 0, 0, 0]);
        assert!(Uri::read_nullable(&mut p).unwrap_err().message.contains("Unknown URI type"));
    }

    #[test]
    fn parse_components_of_a_full_url() {
        let u = Uri::parse("https://user:pw@Example.com:8080/a/b%20c/d?x=1&y=a%2Bb+c#frag%21");
        assert_eq!(u.scheme().as_deref(), Some("https"));
        assert_eq!(u.encoded_authority().as_deref(), Some("user:pw@Example.com:8080"));
        assert_eq!(u.user_info().as_deref(), Some("user:pw"));
        assert_eq!(u.host().as_deref(), Some("Example.com"));
        assert_eq!(u.port(), 8080);
        assert_eq!(u.encoded_path().as_deref(), Some("/a/b%20c/d"));
        assert_eq!(u.path().as_deref(), Some("/a/b c/d"));
        assert_eq!(u.path_segments(), vec!["a", "b c", "d"]);
        assert_eq!(u.last_path_segment().as_deref(), Some("d"));
        assert_eq!(u.encoded_query().as_deref(), Some("x=1&y=a%2Bb+c"));
        assert_eq!(u.query_parameter("y").as_deref(), Some("a+b c"));
        assert_eq!(u.fragment().as_deref(), Some("frag!"));
        assert!(u.is_hierarchical() && u.is_absolute() && !u.is_relative());
    }

    #[test]
    fn opaque_string_uri_and_relative_references() {
        let u = Uri::parse("mailto:a@b.c?subject=hi");
        assert!(u.is_opaque());
        assert_eq!(u.encoded_scheme_specific_part().as_deref(), Some("a@b.c?subject=hi"));
        assert_eq!(u.path(), None);
        assert_eq!(u.host(), None);
        assert_eq!(u.port(), -1);
        let r = Uri::parse("/just/a/path?q");
        assert!(r.is_relative() && r.is_hierarchical());
        assert_eq!(r.scheme(), None);
        assert_eq!(r.path().as_deref(), Some("/just/a/path"));
        let r = Uri::parse("//host/p");
        assert_eq!(r.authority().as_deref(), Some("host"));
        assert_eq!(r.path().as_deref(), Some("/p"));
        let s = Uri::parse("scheme:");
        assert!(s.is_opaque());
    }

    #[test]
    fn content_uri_authority_with_no_path() {
        let u = Uri::parse("content://com.android.contacts");
        assert_eq!(u.authority().as_deref(), Some("com.android.contacts"));
        assert_eq!(u.path().as_deref(), Some(""));
        assert_eq!(u.path_segments(), Vec::<String>::new());
        assert_eq!(u.last_path_segment(), None);
    }

    #[test]
    fn encode_and_decode() {
        assert_eq!(Uri::encode("a b/ü~'()*", None), "a%20b%2F%C3%BC~'()*");
        assert_eq!(Uri::encode("a b/c", Some("/")), "a%20b/c");
        assert_eq!(Uri::decode("a%20b%2fc%C3%BC"), "a b/cü");
        assert_eq!(Uri::decode("100%"), "100\u{fffd}"); // UNVERIFIED treatment of a malformed escape
        assert_eq!(Uri::decode("%FF"), "\u{fffd}");
        assert_eq!(Uri::decode("a+b"), "a+b");
    }

    #[test]
    fn builder_and_parts() {
        let u = Uri::parse("content://authority/")
            .build_upon()
            .append_path("my file")
            .append_query_parameter("k", "a&b")
            .fragment(Some("f"))
            .build();
        assert_eq!(u.to_string(), "content://authority/my%20file?k=a%26b#f");
        // Part.NULL vs EMPTY
        assert_eq!(Part::from_encoded(None), Part::Null);
        assert_eq!(Part::from_decoded(Some("")), Part::Empty);
        assert!(Part::Null.is_empty() && Part::Empty.is_empty());
        assert_eq!(Part::Null.encoded(), None);
        assert_eq!(Part::Empty.decoded().as_deref(), Some(""));
        assert_eq!(Part::from_decoded(Some("a b")).encoded().as_deref(), Some("a%20b"));
        assert_eq!(PathPart::from_decoded(Some("/a b")).encoded().as_deref(), Some("/a%20b"));
        assert_eq!(PathPart::from_decoded(Some("a")).make_absolute(), PathPart::Decoded("/a".into()));
        assert_eq!(Uri::empty().to_string(), "");
    }

    #[test]
    fn equality_is_by_string_across_flavours() {
        let a = Uri::parse("file:///x");
        let b = Uri::from_file("/x");
        assert_eq!(a, b);
        assert_ne!(wire(&a), wire(&b), "same Uri, different flavour, different type id");
    }

    #[test]
    fn normalize_scheme_and_append() {
        assert_eq!(Uri::parse("HTTP://a/b").normalize_scheme().to_string(), "http://a/b");
        assert_eq!(Uri::parse("http://a/b").with_appended_path("c").to_string(), "http://a/b/c");
        assert!(Uri::parse("http://a/b/c").is_path_prefix_match(&Uri::parse("http://a/b")));
    }
}
