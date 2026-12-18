//! `DefaultPermissionGrantPolicy` from the image's `etc/default-permissions/*.xml` (`<exceptions><exception package="..." [sha256-cert-digest="AA:BB:.."]>
//! <permission name="..." fixed="true|false" whitelisted="true|false"/>`): the runtime permissions the platform pre-grants to the image's system apps.
//! Without it real Google Play services starts with nothing granted (no phone state, contacts, location, notifications...: its provider reads fail with
//! `Permission Denial`). Only for the `image` Google mode: Rubisco's own policy elsewhere stays [`rbperm::manager::NoDefaultGrants`] ("nothing is granted
//! until the user decides"), microG has its own list (`google::MicrogGrants`).

use std::collections::BTreeSet;
use std::path::Path;

use rbperm::manager::{DefaultGrant, DefaultGrants};
use rbperm::PackageState;

/// One `<exception>`: package, the optional certificate digest (lower-case hex, no colons) and its permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub package: String,
    pub cert_digest: Option<String>,
    /// (permission, fixed, whitelisted)
    pub permissions: Vec<(String, bool, bool)>,
}

#[derive(Debug, Default)]
pub struct ImageGrants {
    pub exceptions: Vec<Exception>,
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pat = format!("{name}=\"");
    let mut from = 0;
    while let Some(i) = tag[from..].find(&pat) {
        let at = from + i;
        // the attribute name must start at a word boundary (`package=` not `xpackage=`)
        if at == 0 || tag.as_bytes()[at - 1].is_ascii_whitespace() {
            let rest = &tag[at + pat.len()..];
            return rest.find('"').map(|j| &rest[..j]);
        }
        from = at + pat.len();
    }
    None
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

impl ImageGrants {
    pub fn parse(&mut self, xml: &str) {
        let x = strip_comments(xml);
        let mut cur: Option<Exception> = None;
        let mut rest = x.as_str();
        while let Some(i) = rest.find('<') {
            let Some(j) = rest[i..].find('>') else { break };
            let tag = &rest[i + 1..i + j];
            rest = &rest[i + j + 1..];
            let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
            let closing = tag.starts_with('/');
            match (name, closing) {
                ("exception", false) => {
                    if let Some(c) = cur.take() {
                        self.exceptions.push(c);
                    }
                    if let Some(p) = attr(tag, "package") {
                        let d = attr(tag, "sha256-cert-digest").map(|d| d.replace(':', "").to_lowercase());
                        cur = Some(Exception { package: p.to_string(), cert_digest: d, permissions: vec![] });
                        if tag.trim_end().ends_with('/') {
                            self.exceptions.push(cur.take().unwrap());
                        }
                    }
                }
                ("exception", true) => {
                    if let Some(c) = cur.take() {
                        self.exceptions.push(c);
                    }
                }
                ("permission", false) => {
                    if let (Some(c), Some(n)) = (cur.as_mut(), attr(tag, "name")) {
                        let fixed = attr(tag, "fixed") == Some("true");
                        let white = attr(tag, "whitelisted") == Some("true");
                        c.permissions.push((n.to_string(), fixed, white));
                    }
                }
                _ => {}
            }
        }
        if let Some(c) = cur.take() {
            self.exceptions.push(c);
        }
    }

    /// Every `<partition>/etc/default-permissions/*.xml` under `root`.
    pub fn load(root: &str) -> ImageGrants {
        let mut g = ImageGrants::default();
        for part in ["system", "system_ext", "product", "vendor", "odm"] {
            let d = Path::new(root).join(part).join("etc/default-permissions");
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "xml")).collect();
            files.sort();
            for f in files {
                if let Ok(t) = std::fs::read_to_string(&f) {
                    g.parse(&t);
                }
            }
        }
        g
    }
}

impl DefaultGrants for ImageGrants {
    fn default_grants(&self, package: &PackageState, _user_id: i32) -> Vec<DefaultGrant> {
        // `DefaultPermissionGrantPolicy` only touches system packages of the image
        if !package.is_system {
            return vec![];
        }
        // the package's signing digests are lower-case hex SHA-256 (`rbperm::signing::SigningInfo`)
        let digests: BTreeSet<String> = package.signing.signatures.iter().map(|s| s.to_lowercase()).collect();
        let mut out = vec![];
        for e in self.exceptions.iter().filter(|e| e.package == package.package_name) {
            if e.cert_digest.as_ref().is_some_and(|d| !digests.contains(d)) {
                continue;
            }
            // one grant per (fixed, whitelisted) combination
            for (fixed, white) in [(false, false), (false, true), (true, false), (true, true)] {
                let perms: BTreeSet<String> = e.permissions.iter().filter(|(_, f, w)| *f == fixed && *w == white).map(|(n, _, _)| n.clone()).collect();
                if !perms.is_empty() {
                    out.push(DefaultGrant { package: package.package_name.clone(), permissions: perms, system_fixed: fixed, ignore_system_package: false, whitelist_restricted_permissions: white });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<exceptions>
    <!-- Google Play services -->
    <exception package="com.google.android.gms">
        <permission name="android.permission.READ_CONTACTS" fixed="false"/>
        <permission name="android.permission.ACCESS_FINE_LOCATION" fixed="true" whitelisted="true" />
    </exception>
    <exception package="com.other" sha256-cert-digest="AA:BB:CC">
        <permission name="android.permission.CAMERA"/>
    </exception>
    <exception package="com.empty"/>
</exceptions>"#;

    #[test]
    fn parses_exceptions_permissions_and_digests() {
        let mut g = ImageGrants::default();
        g.parse(XML);
        assert_eq!(g.exceptions.len(), 3);
        assert_eq!(g.exceptions[0].package, "com.google.android.gms");
        assert_eq!(g.exceptions[0].permissions, vec![("android.permission.READ_CONTACTS".into(), false, false), ("android.permission.ACCESS_FINE_LOCATION".into(), true, true)]);
        assert_eq!(g.exceptions[1].cert_digest.as_deref(), Some("aabbcc"));
        assert!(g.exceptions[2].permissions.is_empty());
    }
}
