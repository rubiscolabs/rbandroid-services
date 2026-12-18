//! Default holders of the Android roles (the "default apps" of Android 16: browser, dialer, SMS, home, assistant, gallery).
//!
//! Two small files in `/data/system/rbandroid/` (`$RB_ROLES_DIR`):
//!
//! * `roles.conf`: the DEFAULTS (written by the image / the administrator), `role = holder` per line, `#` comments;
//! * `roles.state`: the USER's choices (written by this crate whenever `RoleManager` changes a holder: Settings > Default apps, the
//!   browser chooser's "Always"...), same format; it wins over `roles.conf`.
//!
//! `role` is a short name (`browser`, `dialer`, `sms`, `home`, `assistant`, `gallery`, also `notes`, `wallet`) or a full
//! `android.app.role.X`; `holder` is an Android package name, **`none`** (nobody holds it: the role is empty, no app is the default),
//! or **`linux`** for `browser` only (the virtual `com.rubisco.linuxbridge` package: the Linux desktop's default browser opens web links;
//! the pseudo handler of `linux.rs`). A role that appears in neither file keeps what the rest of the system seeds (`home` =
//! `$RB_HOME_PACKAGE`). A holder that is not installed is ignored when the roles are applied (the entry stays: it applies once the app
//! is installed).
//!
//! The shell's UI contract (settings screen "Default apps"): list `RoleManager.getRoleHoldersAsUser(role)` and the packages that can hold
//! a role (`RoleManager.isRoleAvailable` + the PM's activities for the role's intent), set with `RoleManager.addRoleHolderAsUser` /
//! `clearRoleHoldersAsUser`; every change reaches `roles.state` by itself. See docs/core/desktop-bridges.md section 3.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ROLE_PREFIX: &str = "android.app.role.";

/// (short name, role)
pub const ROLES: &[(&str, &str)] = &[
    ("browser", "android.app.role.BROWSER"),
    ("dialer", "android.app.role.DIALER"),
    ("sms", "android.app.role.SMS"),
    ("home", "android.app.role.HOME"),
    ("assistant", "android.app.role.ASSISTANT"),
    ("gallery", "android.app.role.SYSTEM_GALLERY"),
    ("notes", "android.app.role.NOTES"),
    ("wallet", "android.app.role.WALLET"),
];

/// `browser` -> `android.app.role.BROWSER`; full names pass; anything else `None`.
pub fn role_name(key: &str) -> Option<String> {
    let k = key.trim();
    if let Some((_, r)) = ROLES.iter().find(|(s, _)| s.eq_ignore_ascii_case(k)) {
        return Some(r.to_string());
    }
    (k.starts_with(ROLE_PREFIX) && k.len() > ROLE_PREFIX.len() && k[ROLE_PREFIX.len()..].chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).then(|| k.to_string())
}

/// Who holds a role by configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holder {
    Package(String),
    /// the role is empty
    None,
    /// the Linux desktop (browser only): `com.rubisco.linuxbridge`
    Linux,
}

impl Holder {
    pub fn parse(v: &str) -> Option<Holder> {
        let v = v.trim();
        match v.to_ascii_lowercase().as_str() {
            "none" | "" => Some(Holder::None),
            "linux" => Some(Holder::Linux),
            _ => rbpm_name_ok(v).then(|| Holder::Package(v.to_string())),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Holder::Package(p) => p.clone(),
            Holder::None => "none".into(),
            Holder::Linux => "linux".into(),
        }
    }

    /// The package that holds the role, if any (`Linux` is the bridge package).
    pub fn package(&self) -> Option<String> {
        match self {
            Holder::Package(p) => Some(p.clone()),
            Holder::None => None,
            Holder::Linux => Some(crate::linux::BRIDGE_PACKAGE.to_string()),
        }
    }
}

fn rbpm_name_ok(p: &str) -> bool {
    !p.is_empty() && p.contains('.') && p.split('.').all(|s| !s.is_empty() && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// `role -> holder`, from the files; the state file wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roles {
    pub conf: BTreeMap<String, Holder>,
    pub state: BTreeMap<String, Holder>,
}

/// One file's lines: `(role, holder)` pairs and the lines that were refused (for the log).
pub fn parse(text: &str) -> (BTreeMap<String, Holder>, Vec<String>) {
    let mut out = BTreeMap::new();
    let mut bad = vec![];
    for l in text.lines() {
        let l = l.split('#').next().unwrap_or("").trim();
        if l.is_empty() {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            bad.push(l.to_string());
            continue;
        };
        match (role_name(k), Holder::parse(v)) {
            (Some(r), Some(h)) if !(h == Holder::Linux && r != "android.app.role.BROWSER") => {
                out.insert(r, h);
            }
            _ => bad.push(l.to_string()),
        }
    }
    (out, bad)
}

/// `browser = linux; dialer = none` under what `roles.conf` already says; returns the refused entries.
fn apply_defaults(conf: &mut BTreeMap<String, Holder>, text: &str) -> Vec<String> {
    let (def, bad) = parse(&text.replace(';', "\n"));
    for (k, v) in def {
        conf.entry(k).or_insert(v);
    }
    bad
}

impl Roles {
    pub fn dir_from_env() -> PathBuf {
        std::env::var_os("RB_ROLES_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/data/system/rbandroid"))
    }

    pub fn load(dir: &Path) -> (Roles, Vec<String>) {
        let rd = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_default();
        let (mut conf, mut bad) = parse(&rd("roles.conf"));
        let (state, b2) = parse(&rd("roles.state"));
        bad.extend(b2);
        // `RB_ROLES_DEFAULT="browser = linux; dialer = none"`: the host's defaults when `roles.conf` does not say (the sandbox's launcher script sets
        // `browser = linux`: with no Android browser installed a tapped link goes to the desktop's)
        if let Ok(d) = std::env::var("RB_ROLES_DEFAULT") {
            bad.extend(apply_defaults(&mut conf, &d));
        }
        (Roles { conf, state }, bad)
    }

    /// The effective holder of a role, `None` = nothing configured (keep the system default).
    pub fn effective(&self, role: &str) -> Option<&Holder> {
        self.state.get(role).or_else(|| self.conf.get(role))
    }

    /// Every configured role, effective holders.
    pub fn all(&self) -> BTreeMap<String, Holder> {
        let mut m = self.conf.clone();
        m.extend(self.state.clone());
        m
    }

    /// Records the user's choice and rewrites `roles.state` (atomically). A role the system left empty is `none`.
    pub fn record(&mut self, dir: &Path, role: &str, holder: Holder) -> std::io::Result<()> {
        if self.state.get(role) == Some(&holder) {
            return Ok(());
        }
        self.state.insert(role.to_string(), holder);
        std::fs::create_dir_all(dir)?;
        let mut text = String::from("# the user's default apps (written by rbserver; roles.conf has the defaults)\n");
        for (r, h) in &self.state {
            let short = ROLES.iter().find(|(_, full)| full == r).map(|(s, _)| *s).unwrap_or(r.as_str());
            text.push_str(&format!("{short} = {}\n", h.text()));
        }
        let tmp = dir.join(".roles.state.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, dir.join("roles.state"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_full_role_names() {
        assert_eq!(role_name("browser").as_deref(), Some("android.app.role.BROWSER"));
        assert_eq!(role_name(" Gallery ").as_deref(), Some("android.app.role.SYSTEM_GALLERY"));
        assert_eq!(role_name("android.app.role.NOTES").as_deref(), Some("android.app.role.NOTES"));
        assert_eq!(role_name("android.app.role.bad name"), None);
        assert_eq!(role_name("launcher"), None);
    }

    #[test]
    fn holders_package_none_or_linux() {
        assert_eq!(Holder::parse("none"), Some(Holder::None));
        assert_eq!(Holder::parse("NONE"), Some(Holder::None));
        assert_eq!(Holder::parse("linux"), Some(Holder::Linux));
        assert_eq!(Holder::parse("org.mozilla.firefox"), Some(Holder::Package("org.mozilla.firefox".into())));
        assert_eq!(Holder::parse("Not A Package"), None);
        assert_eq!(Holder::parse("single"), None, "a package name has a dot");
        assert_eq!(Holder::Linux.package().as_deref(), Some("com.rubisco.linuxbridge"));
        assert_eq!(Holder::None.package(), None);
    }

    #[test]
    fn config_lines_comments_and_refusals() {
        let (m, bad) = parse("# defaults\nbrowser = org.mozilla.firefox # fox\ndialer=none\nsms = linux\nhome = rubisco.shell\nnonsense\nunknown = a.b\ngallery = org.fossify.gallery\nbrowser2 = x\n");
        assert_eq!(m["android.app.role.BROWSER"], Holder::Package("org.mozilla.firefox".into()));
        assert_eq!(m["android.app.role.DIALER"], Holder::None);
        assert!(!m.contains_key("android.app.role.SMS"), "linux is for the browser only");
        assert_eq!(m["android.app.role.SYSTEM_GALLERY"], Holder::Package("org.fossify.gallery".into()));
        assert_eq!(bad, ["sms = linux", "nonsense", "unknown = a.b", "browser2 = x"]);
        let (m, _) = parse("browser = linux\n");
        assert_eq!(m["android.app.role.BROWSER"], Holder::Linux);
    }

    #[test]
    fn host_defaults_fill_only_what_the_conf_leaves_open() {
        let (mut m, _) = parse("dialer = none\n");
        let bad = apply_defaults(&mut m, "browser = linux; dialer = org.x.dialer; bogus");
        assert_eq!(bad, ["bogus"]);
        assert_eq!(m["android.app.role.BROWSER"], Holder::Linux);
        assert_eq!(m["android.app.role.DIALER"], Holder::None, "roles.conf wins");
    }

    #[test]
    fn user_state_wins_and_is_persisted() {
        let d = std::env::temp_dir().join(format!("rbdesk-roles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("roles.conf"), "browser = org.mozilla.firefox\nhome = rubisco.shell\n").unwrap();
        let (mut r, bad) = Roles::load(&d);
        assert!(bad.is_empty());
        assert_eq!(r.effective("android.app.role.BROWSER"), Some(&Holder::Package("org.mozilla.firefox".into())));
        r.record(&d, "android.app.role.BROWSER", Holder::Linux).unwrap();
        r.record(&d, "android.app.role.DIALER", Holder::None).unwrap();
        let (r2, _) = Roles::load(&d);
        assert_eq!(r2.effective("android.app.role.BROWSER"), Some(&Holder::Linux));
        assert_eq!(r2.effective("android.app.role.DIALER"), Some(&Holder::None));
        assert_eq!(r2.effective("android.app.role.HOME"), Some(&Holder::Package("rubisco.shell".into())), "the default stays");
        assert_eq!(r2.effective("android.app.role.SMS"), None);
        assert!(std::fs::read_to_string(d.join("roles.state")).unwrap().contains("browser = linux"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
