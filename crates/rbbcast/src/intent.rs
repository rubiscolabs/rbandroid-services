//! The slice of `android.content.Intent` / `android.net.Uri` / `android.os.Bundle` that broadcast
//! delivery reads or writes. Everything else an Intent carries (ClipData, selector, source bounds,
//! the wire form of exotic extras...) rides along in [`Intent::cookie`] / [`Value::Opaque`], which the
//! adapter defines and the core never interprets.

use std::collections::{BTreeMap, BTreeSet};

/// `android.content.ComponentName`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComponentName {
    pub package: String,
    pub class: String,
}

impl ComponentName {
    pub fn new(package: &str, class: &str) -> Self {
        ComponentName { package: package.to_string(), class: class.to_string() }
    }
    /// `flattenToShortString`: `pkg/.Cls` when the class lives in the package.
    pub fn flatten_short(&self) -> String {
        if let Some(rest) = self.class.strip_prefix(self.package.as_str()) {
            if rest.starts_with('.') {
                return format!("{}/{}", self.package, rest);
            }
        }
        format!("{}/{}", self.package, self.class)
    }
}

/// The subset of `android.net.Uri` that `IntentFilter.matchData` consults.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Uri {
    pub scheme: Option<String>,
    /// `getSchemeSpecificPart()` (everything after `scheme:` up to `#`).
    pub ssp: Option<String>,
    /// `getHost()`.
    pub host: Option<String>,
    /// `getPort()`, -1 when absent.
    pub port: i32,
    /// `getPath()`.
    pub path: Option<String>,
    /// The original string (`toString()`), used for `filterEquals`.
    pub raw: String,
}

impl Uri {
    /// Parses `scheme:ssp`, `scheme://[userinfo@]host[:port]/path?query#fragment` the way
    /// `android.net.Uri.parse` splits them (no percent-decoding: tests and helpers use plain text).
    pub fn parse(s: &str) -> Uri {
        let mut u = Uri { port: -1, raw: s.to_string(), ..Default::default() };
        let colon = s.find(':');
        let first_delim = s.find(['/', '?', '#']);
        let scheme_end = match (colon, first_delim) {
            (Some(c), Some(d)) if d < c => None,
            (Some(c), _) => Some(c),
            _ => None,
        };
        let rest = match scheme_end {
            Some(c) => {
                u.scheme = Some(s[..c].to_string());
                &s[c + 1..]
            }
            None => s,
        };
        let no_frag = rest.split('#').next().unwrap_or("");
        u.ssp = Some(no_frag.to_string());
        if let Some(auth_and_path) = rest.strip_prefix("//") {
            let auth_and_path = auth_and_path.split('#').next().unwrap_or("");
            let no_query = auth_and_path.split('?').next().unwrap_or("");
            let (auth, path) = match no_query.find('/') {
                Some(i) => (&no_query[..i], &no_query[i..]),
                None => (no_query, ""),
            };
            let hostport = auth.rsplit('@').next().unwrap_or("");
            match hostport.rfind(':') {
                Some(i) if hostport[i + 1..].chars().all(|c| c.is_ascii_digit()) => {
                    if !hostport[..i].is_empty() {
                        u.host = Some(hostport[..i].to_string());
                    }
                    u.port = hostport[i + 1..].parse().unwrap_or(-1);
                }
                _ => {
                    if !hostport.is_empty() {
                        u.host = Some(hostport.to_string());
                    }
                }
            }
            u.path = Some(path.to_string());
        } else if !rest.starts_with('/') && scheme_end.is_some() {
            // opaque URI such as package:com.foo -> no host, no path
        } else {
            u.path = Some(no_frag.split('?').next().unwrap_or("").to_string());
        }
        u
    }
}

/// A value inside a [`Bundle`]. Types the core compares or inspects are modelled; everything else
/// travels as [`Value::Opaque`] (adapter-defined handle).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i32),
    Long(i64),
    Str(String),
    StrArray(Vec<String>),
    IntArray(Vec<i32>),
    Bytes(Vec<u8>),
    Opaque(u64),
}

/// `android.os.Bundle`.
pub type Bundle = BTreeMap<String, Value>;

/// `android.content.Intent` as broadcast delivery sees it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Intent {
    pub action: Option<String>,
    pub data: Option<Uri>,
    /// `Intent.getType()` (the explicit type; the *resolved* type is passed separately, like in
    /// `broadcastIntent(intent, resolvedType, ...)`).
    pub mime_type: Option<String>,
    pub categories: BTreeSet<String>,
    pub component: Option<ComponentName>,
    pub package: Option<String>,
    pub identifier: Option<String>,
    pub flags: u32,
    pub extras: Bundle,
    /// Adapter-defined handle for everything the core does not model (clip data, selector...).
    pub cookie: u64,
}

impl Intent {
    pub fn new(action: &str) -> Intent {
        Intent { action: Some(action.to_string()), ..Default::default() }
    }
    pub fn with_data(mut self, uri: &str) -> Intent {
        self.data = Some(Uri::parse(uri));
        self
    }
    pub fn with_flags(mut self, flags: u32) -> Intent {
        self.flags |= flags;
        self
    }
    pub fn with_package(mut self, pkg: &str) -> Intent {
        self.package = Some(pkg.to_string());
        self
    }
    pub fn with_component(mut self, pkg: &str, class: &str) -> Intent {
        self.component = Some(ComponentName::new(pkg, class));
        self
    }
    pub fn with_category(mut self, c: &str) -> Intent {
        self.categories.insert(c.to_string());
        self
    }
    pub fn with_extra(mut self, k: &str, v: Value) -> Intent {
        self.extras.insert(k.to_string(), v);
        self
    }
    pub fn scheme(&self) -> Option<&str> {
        self.data.as_ref().and_then(|d| d.scheme.as_deref())
    }
    pub fn has_flag(&self, f: u32) -> bool {
        self.flags & f != 0
    }
    pub fn add_flags(&mut self, f: u32) {
        self.flags |= f;
    }
    /// `Intent.isExcludingStopped`.
    pub fn is_excluding_stopped(&self) -> bool {
        use crate::consts::flags::*;
        self.flags & (FLAG_EXCLUDE_STOPPED_PACKAGES | FLAG_INCLUDE_STOPPED_PACKAGES)
            == FLAG_EXCLUDE_STOPPED_PACKAGES
    }
    pub fn get_int_extra(&self, k: &str, default: i32) -> i32 {
        match self.extras.get(k) {
            Some(Value::Int(v)) => *v,
            _ => default,
        }
    }
    pub fn get_bool_extra(&self, k: &str, default: bool) -> bool {
        match self.extras.get(k) {
            Some(Value::Bool(v)) => *v,
            _ => default,
        }
    }
    /// The package name in a `package:` data URI (`data.getSchemeSpecificPart()`).
    pub fn data_ssp(&self) -> Option<&str> {
        self.data.as_ref().and_then(|d| d.ssp.as_deref())
    }

    /// `Intent.filterEquals`: action, data, type, identifier, package, component and categories.
    /// (Extras and flags do not count.)
    pub fn filter_equals(&self, other: &Intent, self_type: Option<&str>, other_type: Option<&str>) -> bool {
        self.action == other.action
            && self.data.as_ref().map(|d| &d.raw) == other.data.as_ref().map(|d| &d.raw)
            && self_type.or(self.mime_type.as_deref()) == other_type.or(other.mime_type.as_deref())
            && self.identifier == other.identifier
            && self.package == other.package
            && self.component == other.component
            && self.categories == other.categories
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_hierarchical() {
        let u = Uri::parse("http://example.com:8080/a/b?q=1#f");
        assert_eq!(u.scheme.as_deref(), Some("http"));
        assert_eq!(u.host.as_deref(), Some("example.com"));
        assert_eq!(u.port, 8080);
        assert_eq!(u.path.as_deref(), Some("/a/b"));
        assert_eq!(u.ssp.as_deref(), Some("//example.com:8080/a/b?q=1"));
    }

    #[test]
    fn uri_opaque_package() {
        let u = Uri::parse("package:com.foo.bar");
        assert_eq!(u.scheme.as_deref(), Some("package"));
        assert_eq!(u.ssp.as_deref(), Some("com.foo.bar"));
        assert_eq!(u.host, None);
        assert_eq!(u.path, None);
        assert_eq!(u.port, -1);
    }

    #[test]
    fn uri_content_no_port() {
        let u = Uri::parse("content://media/external/images");
        assert_eq!(u.host.as_deref(), Some("media"));
        assert_eq!(u.port, -1);
        assert_eq!(u.path.as_deref(), Some("/external/images"));
    }

    #[test]
    fn filter_equals_ignores_extras_and_flags() {
        let a = Intent::new("A").with_extra("x", Value::Int(1)).with_flags(0x10);
        let b = Intent::new("A");
        assert!(a.filter_equals(&b, None, None));
        let c = Intent::new("A").with_package("p");
        assert!(!a.filter_equals(&c, None, None));
        let d = Intent::new("A").with_category("c");
        assert!(!a.filter_equals(&d, None, None));
    }

    #[test]
    fn short_component_name() {
        assert_eq!(ComponentName::new("com.a", "com.a.R").flatten_short(), "com.a/.R");
        assert_eq!(ComponentName::new("com.a", "org.b.R").flatten_short(), "com.a/org.b.R");
    }

    #[test]
    fn excluding_stopped() {
        use crate::consts::flags::*;
        let i = Intent::new("A").with_flags(FLAG_EXCLUDE_STOPPED_PACKAGES);
        assert!(i.is_excluding_stopped());
        let j = i.clone().with_flags(FLAG_INCLUDE_STOPPED_PACKAGES);
        assert!(!j.is_excluding_stopped());
    }
}
