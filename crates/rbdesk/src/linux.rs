//! Linux handlers as an Android package: the **resolver bridge**.
//!
//! Android resolves an implicit intent (`ACTION_VIEW https://...`, `ACTION_SEND`, `ACTION_SENDTO mailto:`...) among the activities of the
//! installed packages. Linux programs become candidates ONLY through one virtual system package, [`BRIDGE_PACKAGE`]
//! (`com.rubisco.linuxbridge`), with **one exported activity per registered Linux handler** (a `.desktop` file with `MimeType=` /
//! `x-scheme-handler/...`) plus the pseudo handler [`PORTAL_HANDLER`] ("Default app (Linux)": `xdg-desktop-portal` `OpenURI` / `xdg-open`),
//! so the framework's own chooser, "Always" / "Just once" and the persisted preferred activities work unchanged. Nothing else exposes
//! the Linux side to Android: no package list, no files, no processes.
//!
//! ```text
//!   scan (.desktop files)  ->  [Handler]  ->  handlers.json (one file)  ->  VirtualSource: ParsedPackage "com.rubisco.linuxbridge"
//!   startActivity(component of the bridge)  ->  Launcher::launch(Handler, LaunchRequest)  ->  D-Bus: Application.Open | portal OpenURI | systemd --user unit
//! ```
//!
//! The package's activities never start a process: the activity manager hands the launch to a [`LinuxLauncher`] (`rbserver::linuxglue`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rbpm::intent::IntentFilter;
use rbpm::model::{Activity, ApkLite, MetaData, PackageSource, ParseError, ParseFlags, ParsedPackage};
use rbshell::dbus::{Bus, DbusError, Message, Type, Value};

use crate::desktop_entry::{application_dirs, desktop_id, expand_exec, takes_args, takes_one, Entry, ExecArgs};

/// The virtual package.
pub const BRIDGE_PACKAGE: &str = "com.rubisco.linuxbridge";
/// The pseudo handler that hands a URI to the desktop's default application (`xdg-desktop-portal` `OpenURI`, else `xdg-open`).
pub const PORTAL_HANDLER: &str = "xdg-open";
/// The file the package source reads (a JSON list of handlers). It sits in a directory of its own so the package manager scans it as one package.
pub const HANDLERS_FILE: &str = "base.apk";
/// `ActivityInfo.metaData` keys for the shell's own picker UI.
pub const META_DESKTOP_ID: &str = "com.rubisco.linuxbridge.desktop_id";
pub const META_ICON: &str = "com.rubisco.linuxbridge.icon";

/// Schemes that become `ACTION_VIEW` filters (an `x-scheme-handler/foo` of anything else is added too, these are the ones we
/// also give `BROWSABLE` so links in web pages and mails can reach them).
/// Links the desktop opens with its default application, whichever browser that is.
pub const WEB_SCHEMES: &[&str] = &["http", "https"];
pub const BROWSABLE_SCHEMES: &[&str] = &["http", "https", "mailto", "tel", "sms", "geo", "magnet", "ftp"];

/// One Linux application that can open something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handler {
    /// the desktop file ID (`org.mozilla.firefox.desktop`), or [`PORTAL_HANDLER`]
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub exec: String,
    pub path: Option<String>,
    pub mime_types: Vec<String>,
    /// `x-scheme-handler/foo` -> `foo`
    pub schemes: Vec<String>,
    pub dbus_activatable: bool,
    pub terminal: bool,
}

impl Handler {
    /// The activity class: stable per desktop file ID, a valid Java class name.
    pub fn class_name(&self) -> String {
        class_name_for(&self.id)
    }

    pub fn is_portal(&self) -> bool {
        self.id == PORTAL_HANDLER
    }

    fn to_json(&self) -> String {
        let q = |s: &str| json_str(s);
        let arr = |v: &[String]| format!("[{}]", v.iter().map(|s| q(s)).collect::<Vec<_>>().join(","));
        format!(
            "{{\"id\":{},\"name\":{},\"icon\":{},\"exec\":{},\"path\":{},\"mime\":{},\"schemes\":{},\"dbus\":{},\"terminal\":{}}}",
            q(&self.id),
            q(&self.name),
            self.icon.as_deref().map_or("null".into(), q),
            q(&self.exec),
            self.path.as_deref().map_or("null".into(), q),
            arr(&self.mime_types),
            arr(&self.schemes),
            self.dbus_activatable,
            self.terminal
        )
    }
}

/// `Class` of a desktop file ID: `com.rubisco.linuxbridge.H_<sanitised>_<hash>`.
pub fn class_name_for(id: &str) -> String {
    let clean: String = id.trim_end_matches(".desktop").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let mut h: u32 = 2166136261;
    for b in id.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    format!("{BRIDGE_PACKAGE}.H_{clean}_{h:08x}")
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

// ---- scanning -----------------------------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct ScanOptions {
    pub dirs: Vec<PathBuf>,
    pub locale: String,
    /// `XDG_CURRENT_DESKTOP`
    pub current_desktop: String,
    /// the Exec of an entry that starts an Android app: never a Linux handler (`rbandroid`, `rbam`)
    pub skip_exec_prefixes: Vec<String>,
    /// file ID prefixes of entries we generated for Android apps (`waydroid.`, `android.`)
    pub skip_id_prefixes: Vec<String>,
    /// handlers cannot be found by `TryExec` when it names a program that is missing
    pub check_try_exec: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            dirs: application_dirs(),
            locale: std::env::var("LC_MESSAGES").or_else(|_| std::env::var("LANG")).unwrap_or_else(|_| "en".into()),
            current_desktop: std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            skip_exec_prefixes: vec!["rbandroid ".into(), "rbam ".into()],
            skip_id_prefixes: vec!["waydroid.".into(), "android.".into()],
            check_try_exec: true,
        }
    }
}

fn which(p: &str) -> bool {
    if p.contains('/') {
        return Path::new(p).exists();
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(p).exists()))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    v.sort();
    for p in v {
        if p.is_dir() && depth < 4 {
            walk(&p, out, depth + 1);
        } else if p.extension().is_some_and(|e| e == "desktop") {
            out.push(p);
        }
    }
}

/// One handler from one file (`None` when it is not a visible application that opens something).
pub fn handler_from(id: &str, path: &Path, e: &Entry, o: &ScanOptions) -> Option<Handler> {
    if e.get("Type").as_deref() != Some("Application") || e.flag("Hidden") || e.flag("NoDisplay") || !e.shown_in(&o.current_desktop) {
        return None;
    }
    let exec = e.get("Exec")?;
    if o.skip_exec_prefixes.iter().any(|p| exec.trim_start().starts_with(p.as_str())) || e.flag("X-Rubisco-AndroidApp") || o.skip_id_prefixes.iter().any(|p| id.starts_with(p.as_str())) {
        return None;
    }
    if o.check_try_exec && e.get("TryExec").is_some_and(|t| !which(&t)) {
        return None;
    }
    let all = e.list("MimeType");
    let schemes: Vec<String> = all.iter().filter_map(|m| m.strip_prefix("x-scheme-handler/")).map(str::to_string).collect();
    let mime_types: Vec<String> = all.into_iter().filter(|m| !m.starts_with("x-scheme-handler/")).collect();
    let opens_something = !schemes.is_empty() || !mime_types.is_empty();
    if !opens_something || !(takes_args(&exec) || e.flag("DBusActivatable")) {
        return None;
    }
    Some(Handler {
        id: id.to_string(),
        name: e.localized("Name", &o.locale).unwrap_or_else(|| id.to_string()),
        icon: e.get("Icon"),
        exec,
        path: Some(path.to_string_lossy().into_owned()),
        mime_types,
        schemes,
        dbus_activatable: e.flag("DBusActivatable"),
        terminal: e.flag("Terminal"),
    })
}

/// Every Linux handler, user directories first (the first file of an ID wins, as the spec says). The pseudo handler is NOT included.
pub fn scan(o: &ScanOptions) -> Vec<Handler> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for base in &o.dirs {
        let mut files = vec![];
        walk(base, &mut files, 0);
        for f in files {
            let Some(id) = desktop_id(base, &f) else { continue };
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(e) = Entry::read(&f) {
                if let Some(h) = handler_from(&id, &f, &e, o) {
                    out.push(h);
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    out
}

/// The pseudo handler of the desktop's default application.
pub fn portal_handler() -> Handler {
    Handler {
        id: PORTAL_HANDLER.into(),
        name: "Default app (Linux)".into(),
        icon: None,
        exec: "xdg-open %u".into(),
        path: None,
        mime_types: vec![],
        schemes: BROWSABLE_SCHEMES.iter().map(|s| s.to_string()).collect(),
        dbus_activatable: false,
        terminal: false,
    }
}

// ---- the file and the package -------------------------------------------------------------------------------------------------

/// The text of the handlers file (a JSON array, stable order).
pub fn handlers_json(hs: &[Handler]) -> String {
    format!("[{}]\n", hs.iter().map(Handler::to_json).collect::<Vec<_>>().join(",\n"))
}

/// Reads the handlers file (a tiny JSON subset reader: only what [`handlers_json`] writes).
pub fn parse_handlers(text: &str) -> Option<Vec<Handler>> {
    let mut p = Json { b: text.as_bytes(), i: 0 };
    let v = p.value()?;
    let J::Arr(items) = v else { return None };
    items.into_iter().map(|it| {
        let J::Obj(o) = it else { return None };
        let s = |k: &str| o.iter().find(|(n, _)| n == k).and_then(|(_, v)| if let J::Str(s) = v { Some(s.clone()) } else { None });
        let l = |k: &str| o.iter().find(|(n, _)| n == k).and_then(|(_, v)| if let J::Arr(a) = v { Some(a.iter().filter_map(|x| if let J::Str(s) = x { Some(s.clone()) } else { None }).collect()) } else { None }).unwrap_or_default();
        let b = |k: &str| o.iter().any(|(n, v)| n == k && matches!(v, J::Bool(true)));
        Some(Handler { id: s("id")?, name: s("name")?, icon: s("icon"), exec: s("exec")?, path: s("path"), mime_types: l("mime"), schemes: l("schemes"), dbus_activatable: b("dbus"), terminal: b("terminal") })
    }).collect()
}

enum J {
    Str(String),
    Bool(bool),
    Null,
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

struct Json<'a> {
    b: &'a [u8],
    i: usize,
}

impl Json<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = Vec::new();
        while let Some(&c) = self.b.get(self.i) {
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let h = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            let ch = char::from_u32(u32::from_str_radix(h, 16).ok()?)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        o => out.push(o),
                    }
                }
                c => out.push(c),
            }
        }
        None
    }
    fn value(&mut self) -> Option<J> {
        self.ws();
        match *self.b.get(self.i)? {
            b'"' => self.string().map(J::Str),
            b'[' => {
                self.i += 1;
                let mut v = vec![];
                if self.eat(b']') {
                    return Some(J::Arr(v));
                }
                loop {
                    v.push(self.value()?);
                    if self.eat(b']') {
                        return Some(J::Arr(v));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut v = vec![];
                if self.eat(b'}') {
                    return Some(J::Obj(v));
                }
                loop {
                    let k = self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    v.push((k, self.value()?));
                    if self.eat(b'}') {
                        return Some(J::Obj(v));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b't' if self.b[self.i..].starts_with(b"true") => {
                self.i += 4;
                Some(J::Bool(true))
            }
            b'f' if self.b[self.i..].starts_with(b"false") => {
                self.i += 5;
                Some(J::Bool(false))
            }
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Some(J::Null)
            }
            _ => None,
        }
    }
}

const ACTION_VIEW: &str = "android.intent.action.VIEW";
const ACTION_SEND: &str = "android.intent.action.SEND";
const ACTION_SEND_MULTIPLE: &str = "android.intent.action.SEND_MULTIPLE";
const ACTION_SENDTO: &str = "android.intent.action.SENDTO";
const CAT_DEFAULT: &str = "android.intent.category.DEFAULT";
const CAT_BROWSABLE: &str = "android.intent.category.BROWSABLE";

fn view_filters(h: &Handler) -> Vec<IntentFilter> {
    let mut v = vec![];
    for s in &h.schemes {
        // web links have ONE owner on the Linux side: the "Default app (Linux)" entry (`gio open`, the desktop's own default browser). A second
        // entry per installed browser made every tapped link open a chooser; the Linux browsers stay reachable as handlers of their documents.
        if !h.is_portal() && WEB_SCHEMES.contains(&s.as_str()) {
            continue;
        }
        let mut f = IntentFilter::new().action(ACTION_VIEW).category(CAT_DEFAULT).scheme(s);
        if BROWSABLE_SCHEMES.contains(&s.as_str()) {
            f = f.category(CAT_BROWSABLE);
        }
        v.push(f);
    }
    if h.schemes.iter().any(|s| s == "mailto") {
        v.push(IntentFilter::new().action(ACTION_SENDTO).category(CAT_DEFAULT).category(CAT_BROWSABLE).scheme("mailto"));
    }
    if h.schemes.iter().any(|s| s == "tel") {
        v.push(IntentFilter::new().action("android.intent.action.DIAL").category(CAT_DEFAULT).category(CAT_BROWSABLE).scheme("tel"));
    }
    // documents: a type with the schemes files are handed over in
    for m in &h.mime_types {
        let mut f = IntentFilter::new().action(ACTION_VIEW).category(CAT_DEFAULT).scheme("file").scheme("content").mime(m);
        f.priority = 0;
        v.push(f);
        // sharing a file of that type to the Linux app
        v.push(IntentFilter::new().action(ACTION_SEND).action(ACTION_SEND_MULTIPLE).category(CAT_DEFAULT).mime(m));
    }
    // a mail client also takes shared text
    if h.schemes.iter().any(|s| s == "mailto") {
        v.push(IntentFilter::new().action(ACTION_SEND).category(CAT_DEFAULT).mime("text/plain"));
    }
    v
}

/// The activity of one handler.
pub fn activity_of(h: &Handler) -> Activity {
    activity_with(h, &BTreeSet::new())
}

/// The activity of one handler; `claimed` = the non-web schemes some other handler takes (the pseudo handler leaves them to it: a link a specific
/// app answers does not need the desktop's "default app" beside it, which would turn every `geo:` into a chooser).
pub fn activity_with(h: &Handler, claimed: &BTreeSet<String>) -> Activity {
    let mut a = Activity::new(&h.class_name());
    a.c.exported = true;
    a.c.non_localized_label = Some(h.name.clone());
    a.c.process_name = Some(BRIDGE_PACKAGE.into());
    a.c.intent_filters = if h.is_portal() {
        // every web / contact scheme and every kind of document: the desktop picks the app
        let mine = |s: &str| WEB_SCHEMES.contains(&s) || !claimed.contains(s);
        let mut v: Vec<IntentFilter> = h.schemes.iter().filter(|s| mine(s)).map(|s| IntentFilter::new().action(ACTION_VIEW).category(CAT_DEFAULT).category(CAT_BROWSABLE).scheme(s)).collect();
        if mine("mailto") {
            v.push(IntentFilter::new().action(ACTION_SENDTO).category(CAT_DEFAULT).category(CAT_BROWSABLE).scheme("mailto"));
        }
        v.push(IntentFilter::new().action(ACTION_VIEW).category(CAT_DEFAULT).scheme("file").scheme("content").mime("*/*"));
        v
    } else {
        view_filters(h)
    };
    a.c.meta_data.push(MetaData::new(META_DESKTOP_ID, &h.id));
    if let Some(i) = &h.icon {
        a.c.meta_data.push(MetaData::new(META_ICON, i));
    }
    a
}

/// The virtual package for `handlers` (the portal pseudo handler is added).
pub fn synth_package(handlers: &[Handler]) -> ParsedPackage {
    let mut p = ParsedPackage::new(BRIDGE_PACKAGE);
    p.version_code = 1;
    p.version_name = Some("1".into());
    p.application.process_name = BRIDGE_PACKAGE.into();
    p.application.enabled = true;
    p.application.non_localized_label = Some("Linux apps".into());
    p.min_sdk = 26;
    p.target_sdk = 36;
    // every app can see the handlers (they are what `queryIntentActivities` is for): `forceQueryable` is honoured for system packages
    p.force_queryable = true;
    p.application.has_code = false;
    p.queries_packages = vec![];
    let mut all = vec![portal_handler()];
    all.extend(handlers.iter().filter(|h| !h.is_portal()).cloned());
    let claimed: BTreeSet<String> = handlers.iter().filter(|h| !h.is_portal()).flat_map(|h| h.schemes.iter().cloned()).collect();
    p.activities = all.iter().map(|h| activity_with(h, &claimed)).collect();
    p
}

/// `PackageSource` in front of the real one: the bridge's directory is parsed from its handlers file, everything else goes through.
pub struct VirtualSource<S: PackageSource> {
    pub inner: S,
}

impl<S: PackageSource> VirtualSource<S> {
    fn bridge_file(path: &str) -> Option<PathBuf> {
        let p = Path::new(path);
        let file = if p.is_dir() { p.join(HANDLERS_FILE) } else { p.to_path_buf() };
        (file.file_name().is_some_and(|n| n == HANDLERS_FILE) && file.parent().and_then(|d| d.file_name()).is_some_and(|d| d == "rblinuxbridge" || d == "LinuxBridge")).then_some(file)
    }
}

impl<S: PackageSource> PackageSource for VirtualSource<S> {
    fn parse_lite(&mut self, path: &str, flags: ParseFlags) -> Result<ApkLite, ParseError> {
        if Self::bridge_file(path).is_some() {
            return Err(ParseError::new(rbpm::consts::INSTALL_PARSE_FAILED_NOT_APK, "the Linux bridge package cannot be installed from a session"));
        }
        self.inner.parse_lite(path, flags)
    }

    fn parse_package(&mut self, path: &str, flags: ParseFlags) -> Result<ParsedPackage, ParseError> {
        let Some(file) = Self::bridge_file(path) else { return self.inner.parse_package(path, flags) };
        let text = std::fs::read_to_string(&file).map_err(|e| ParseError::new(rbpm::consts::INSTALL_PARSE_FAILED_NOT_APK, &e.to_string()))?;
        let hs = parse_handlers(&text).ok_or_else(|| ParseError::new(rbpm::consts::INSTALL_PARSE_FAILED_BAD_MANIFEST, "bad handlers file"))?;
        let mut p = synth_package(&hs);
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        let mut lite = ApkLite::default();
        lite.package_name = BRIDGE_PACKAGE.into();
        lite.path = file.to_string_lossy().into_owned();
        lite.size = size;
        p.total_size = size;
        p.apks = vec![lite];
        // a different handler set is a different version (the package manager updates what it parsed before)
        p.version_code = 1 + fnv(text.as_bytes()) as i64 % 1_000_000_000;
        Ok(p)
    }
}

fn fnv(b: &[u8]) -> u32 {
    let mut h: u32 = 2166136261;
    for x in b {
        h = (h ^ *x as u32).wrapping_mul(16777619);
    }
    h
}

/// Writes the handlers file atomically; true when the content changed (the package manager must rescan).
pub fn write_handlers(dir: &Path, handlers: &[Handler]) -> std::io::Result<bool> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join(HANDLERS_FILE);
    let text = handlers_json(handlers);
    if std::fs::read_to_string(&file).is_ok_and(|old| old == text) {
        return Ok(false);
    }
    let tmp = dir.join(".base.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &file)?;
    Ok(true)
}

// ---- launching ----------------------------------------------------------------------------------------------------------------

/// What an intent asks the Linux side to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchRequest {
    /// URIs to open: `https://...`, `mailto:...`, `file:///...` (already mapped from Android's `content://` ones)
    pub uris: Vec<String>,
    pub mime: Option<String>,
    /// `EXTRA_TEXT` of an `ACTION_SEND` of text (the launcher writes it to a file when the app wants files)
    pub text: Option<String>,
    pub subject: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    /// no way to start it (no D-Bus, no systemd, no spawn)
    NoLauncher(String),
    Failed(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::NoLauncher(s) | LaunchError::Failed(s) => write!(f, "{s}"),
        }
    }
}

/// What `rbserver` calls when an activity of the bridge package is started.
pub trait LinuxLauncher: Send + Sync {
    fn launch(&self, handler: &Handler, req: &LaunchRequest) -> Result<(), LaunchError>;
}

/// Starts a process on the host. In the sandboxed Android root there is no host process to start, so the default is `systemd --user`.
pub trait Spawner: Send + Sync {
    fn spawn(&self, argv: &[String], cwd: Option<&Path>) -> Result<(), String>;
}

/// Plain `fork`/`exec` (only for a launcher that runs on the desktop session itself).
pub struct ProcessSpawner;

impl Spawner for ProcessSpawner {
    fn spawn(&self, argv: &[String], cwd: Option<&Path>) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        let (prog, args) = argv.split_first().ok_or("empty command")?;
        let mut c = std::process::Command::new(prog);
        c.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        // SAFETY: setsid in the child between fork and exec.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            })
        };
        let mut child = c.spawn().map_err(|e| format!("{prog}: {e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

pub const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const OPEN_URI_IFACE: &str = "org.freedesktop.portal.OpenURI";
pub const SYSTEMD_NAME: &str = "org.freedesktop.systemd1";
pub const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
pub const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
pub const APPLICATION_IFACE: &str = "org.freedesktop.Application";

/// The launcher over the session D-Bus: `org.freedesktop.Application.Open` for D-Bus activatable entries, the portal's `OpenURI` for
/// the pseudo handler, and a `systemd --user` transient unit running the expanded `Exec=` for everything else (what GNOME / KDE do for
/// their own launches, and the only way a sandbox can start a process on the host). `spawner` (when set) replaces the systemd path.
pub struct DbusLauncher {
    pub bus: Bus,
    pub spawner: Option<Arc<dyn Spawner>>,
    pub timeout: Duration,
    /// where text and subjects shared to a file-taking app are written (`$XDG_RUNTIME_DIR/rbandroid-share`, as the HOST sees it)
    pub share_dir: PathBuf,
    /// the same directory as THIS process sees it (they differ inside the Android sandbox)
    pub share_dir_local: PathBuf,
    /// replaces the id in unit names (tests)
    pub unit_tag: String,
    /// `RB_LINUX_ENV_FILE`: a `KEY=value` file of the DESKTOP's environment as the HOST sees its path (the sandbox's launcher script writes it:
    /// `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP`, `RBC_*`...). `systemd --user` units do not have the session's environment, a Wayland program started
    /// without it cannot open its window. Read by systemd (`EnvironmentFile=-`), never by us.
    pub env_file: Option<String>,
}

impl DbusLauncher {
    pub fn new(bus: Bus) -> DbusLauncher {
        let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
        let d = rt.join("rbandroid-share");
        // inside the Android sandbox the host's directory is bound at another path: `RB_LINUX_SHARE_DIR` is the host's, `RB_LINUX_SHARE_DIR_LOCAL` ours
        let env_dir = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let host = env_dir("RB_LINUX_SHARE_DIR").unwrap_or_else(|| d.clone());
        let local = env_dir("RB_LINUX_SHARE_DIR_LOCAL").unwrap_or_else(|| host.clone());
        DbusLauncher { bus, spawner: None, timeout: Duration::from_secs(10), share_dir: host, share_dir_local: local, unit_tag: String::new(), env_file: std::env::var("RB_LINUX_ENV_FILE").ok().filter(|v| v.starts_with('/')) }
    }

    fn call(&self, m: Message) -> Result<Message, LaunchError> {
        self.bus.call(m, Some(self.timeout)).map_err(|e| match e {
            DbusError::NotConnected => LaunchError::NoLauncher("the session bus is not available".into()),
            other => LaunchError::Failed(other.to_string()),
        })
    }

    fn open_uri(&self, uri: &str) -> Result<(), LaunchError> {
        let mut m = Message::method_call(PORTAL_NAME, PORTAL_PATH, OPEN_URI_IFACE, "OpenURI");
        m.body = vec![Value::s(""), Value::s(uri), Value::empty_dict_sv()];
        self.call(m).map(|_| ())
    }

    fn application_open(&self, h: &Handler, uris: &[String]) -> Result<(), LaunchError> {
        let name = h.id.trim_end_matches(".desktop");
        let path = format!("/{}", name.replace(['.', '-'], "/"));
        let (member, body) = if uris.is_empty() {
            ("Activate", vec![Value::empty_dict_sv()])
        } else {
            ("Open", vec![Value::strings(uris.iter().cloned()), Value::empty_dict_sv()])
        };
        let mut m = Message::method_call(name, &path, APPLICATION_IFACE, member);
        m.body = body;
        self.call(m).map(|_| ())
    }

    /// `StartTransientUnit(name, "fail", [("Description"), ("ExecStart"), ("Type" "exec"), ("CollectMode" ...)], [])`
    fn transient_unit(&self, h: &Handler, argv: &[String]) -> Result<(), LaunchError> {
        let sv = |k: &str, v: Value| Value::Struct(vec![Value::s(k), Value::variant(v)]);
        let exec = Value::Array(
            Type::Struct(vec![Type::Str, Type::Array(Box::new(Type::Str)), Type::Bool]),
            vec![Value::Struct(vec![Value::s(argv[0].clone()), Value::strings(argv.iter().cloned()), Value::b(false)])],
        );
        let mut plist = vec![
            sv("Description", Value::s(format!("{} (opened from Android)", h.name))),
            sv("Type", Value::s("exec")),
            sv("CollectMode", Value::s("inactive-or-failed")),
            sv("ExecStart", exec),
        ];
        if let Some(f) = &self.env_file {
            // a(sb): the file and "ignore it when it is missing" (what `EnvironmentFile=-` means)
            let files = Value::Array(Type::Struct(vec![Type::Str, Type::Bool]), vec![Value::Struct(vec![Value::s(f.clone()), Value::b(true)])]);
            plist.push(sv("EnvironmentFiles", files));
        }
        let props = Value::Array(Type::Struct(vec![Type::Str, Type::Variant]), plist);
        let unit = format!("app-rbandroid-{}-{}{}.service", sanitize_unit(&h.id), std::process::id(), self.unit_tag);
        let mut m = Message::method_call(SYSTEMD_NAME, SYSTEMD_PATH, SYSTEMD_MANAGER, "StartTransientUnit");
        m.body = vec![Value::s(unit), Value::s("fail"), props, Value::Array(Type::Struct(vec![Type::Str, Type::Array(Box::new(Type::Struct(vec![Type::Str, Type::Variant])))]), vec![])];
        self.call(m).map(|_| ())
    }

    fn run(&self, h: &Handler, argv: Vec<String>) -> Result<(), LaunchError> {
        if let Some(s) = &self.spawner {
            return s.spawn(&argv, None).map_err(LaunchError::Failed);
        }
        let argv = if h.terminal { vec!["xdg-terminal-exec".to_string()].into_iter().chain(argv).collect() } else { argv };
        // systemd wants an absolute path for the binary
        let mut argv = argv;
        if !argv[0].starts_with('/') {
            if let Some(p) = find_in_path(&argv[0]) {
                argv[0] = p;
            } else {
                argv.insert(0, "/usr/bin/env".into());
            }
        }
        self.transient_unit(h, &argv)
    }

    /// `gio open URI` as a transient unit (the program is looked up by the host's `env`, not in the sandbox): GLib reads `mimeapps.list` and starts
    /// the default application like `xdg-open` does, which the Rubisco image does not have.
    fn open_with_tool(&self, h: &Handler, uri: &str) -> Result<(), LaunchError> {
        self.run(h, vec!["gio".into(), "open".into(), uri.to_string()])
    }

    /// Writes shared text to a file the Linux app can open (for entries that take files only).
    fn share_text_file(&self, req: &LaunchRequest) -> Result<String, LaunchError> {
        let text = req.text.clone().unwrap_or_default();
        std::fs::create_dir_all(&self.share_dir_local).map_err(|e| LaunchError::Failed(e.to_string()))?;
        let name = format!("shared-{}-{}.txt", std::process::id(), unix_ms());
        let local = self.share_dir_local.join(&name);
        let body = match &req.subject {
            Some(s) if !s.is_empty() => format!("{s}\n\n{text}"),
            _ => text,
        };
        std::fs::write(&local, body).map_err(|e| LaunchError::Failed(e.to_string()))?;
        Ok(format!("file://{}", percent_path(&self.share_dir.join(&name).to_string_lossy())))
    }
}

fn unix_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn find_in_path(p: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(p)).find(|f| f.is_file()).map(|f| f.to_string_lossy().into_owned())
}

fn sanitize_unit(id: &str) -> String {
    id.trim_end_matches(".desktop").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// `/a b/é` -> `/a%20b/%C3%A9`
pub fn percent_path(p: &str) -> String {
    let mut o = String::new();
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

impl LinuxLauncher for DbusLauncher {
    fn launch(&self, h: &Handler, req: &LaunchRequest) -> Result<(), LaunchError> {
        let mut uris = req.uris.clone();
        if h.is_portal() {
            let uri = uris.first().ok_or_else(|| LaunchError::Failed("nothing to open".into()))?;
            if uri.starts_with("file:") {
                // the portal's OpenURI refuses file: URIs (they go through OpenFile with a descriptor): `gio open` does the same job
                return self.open_with_tool(h, uri);
            }
            // the portal where there is one; a desktop without it (Rubisco's: xdg-desktop-portal does not start) is served by `gio open`, which
            // reads the same defaults (mimeapps.list)
            return match self.open_uri(uri) {
                Ok(()) => Ok(()),
                Err(first @ LaunchError::NoLauncher(_)) if self.spawner.is_none() => Err(first),
                Err(first) => self.open_with_tool(h, uri).map_err(|second| LaunchError::Failed(format!("{first}; {second}"))),
            };
        }
        if uris.is_empty() && req.text.is_some() && !h.schemes.iter().any(|s| s == "mailto") {
            uris.push(self.share_text_file(req)?);
        }
        if h.dbus_activatable && self.spawner.is_none() {
            return self.application_open(h, &uris);
        }
        let entry_path = h.path.clone();
        let mut args = ExecArgs { uris: uris.clone(), name: h.name.clone(), icon: h.icon.clone(), entry_path };
        // a mail client gets the shared text as `mailto:?subject=&body=`
        if uris.is_empty() && req.text.is_some() {
            let q = |s: &str| percent_path(s).replace("%2F", "/");
            args.uris = vec![format!("mailto:?subject={}&body={}", q(req.subject.as_deref().unwrap_or("")), q(req.text.as_deref().unwrap_or("")))];
        }
        if takes_one(&h.exec) && args.uris.len() > 1 {
            // one process per URI
            for u in args.uris.clone() {
                let one = ExecArgs { uris: vec![u], ..args.clone() };
                let argv = expand_exec(&h.exec, &one).ok_or_else(|| LaunchError::Failed(format!("cannot expand Exec of {}", h.id)))?;
                self.run(h, argv)?;
            }
            return Ok(());
        }
        let argv = expand_exec(&h.exec, &args).ok_or_else(|| LaunchError::Failed(format!("cannot expand Exec of {}", h.id)))?;
        self.run(h, argv)
    }
}

// ---- tests --------------------------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn opts(dirs: Vec<PathBuf>) -> ScanOptions {
        ScanOptions { dirs, locale: "en".into(), current_desktop: "Rubisco".into(), ..ScanOptions::default() }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbdesk-linux-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(d: &Path, name: &str, text: &str) {
        let p = d.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn scanning_finds_handlers_and_skips_what_is_not_one() {
        let d = tmpdir("scan");
        let u = d.join("user");
        let s = d.join("sys");
        put(&s, "org.mozilla.firefox.desktop", "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\nIcon=firefox\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\n");
        put(&s, "viewer.desktop", "[Desktop Entry]\nType=Application\nName=Viewer\nExec=viewer %F\nMimeType=image/png;image/jpeg;\n");
        put(&s, "nomime.desktop", "[Desktop Entry]\nType=Application\nName=No\nExec=no %f\n");
        put(&s, "noargs.desktop", "[Desktop Entry]\nType=Application\nName=NoArgs\nExec=noargs\nMimeType=image/png;\n");
        put(&s, "hidden.desktop", "[Desktop Entry]\nType=Application\nName=H\nExec=h %f\nMimeType=a/b;\nNoDisplay=true\n");
        put(&s, "other-de.desktop", "[Desktop Entry]\nType=Application\nName=K\nExec=k %f\nMimeType=a/b;\nOnlyShowIn=KDE;\n");
        put(&s, "notryexec.desktop", "[Desktop Entry]\nType=Application\nName=T\nExec=t %f\nTryExec=/definitely/not/here\nMimeType=a/b;\n");
        put(&s, "waydroid.org.fdroid.desktop", "[Desktop Entry]\nType=Application\nName=F-Droid\nExec=rbandroid launch org.fdroid %U\nMimeType=application/vnd.android.package-archive;\nX-Rubisco-AndroidApp=true\n");
        put(&s, "kde/okular.desktop", "[Desktop Entry]\nType=Application\nName=Okular\nName[de]=Okular DE\nExec=okular %U\nMimeType=application/pdf;\n");
        // the user's file of the same ID wins
        put(&u, "viewer.desktop", "[Desktop Entry]\nType=Application\nName=My Viewer\nExec=myviewer %F\nMimeType=image/png;\n");
        put(&s, "dbus.desktop", "[Desktop Entry]\nType=Application\nName=Dbus App\nExec=dbusapp\nDBusActivatable=true\nMimeType=text/x-foo;\n");
        let hs = scan(&opts(vec![u.clone(), s.clone()]));
        let ids: Vec<&str> = hs.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["dbus.desktop", "org.mozilla.firefox.desktop", "viewer.desktop", "kde-okular.desktop"]);
        let f = hs.iter().find(|h| h.id == "org.mozilla.firefox.desktop").unwrap();
        assert_eq!(f.schemes, ["http", "https"]);
        assert_eq!(f.mime_types, ["text/html"]);
        assert_eq!(hs.iter().find(|h| h.id == "viewer.desktop").unwrap().name, "My Viewer");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn firefox() -> Handler {
        Handler { id: "org.mozilla.firefox.desktop".into(), name: "Firefox".into(), icon: Some("firefox".into()), exec: "firefox %u".into(), path: Some("/usr/share/applications/org.mozilla.firefox.desktop".into()), mime_types: vec!["text/html".into()], schemes: vec!["http".into(), "https".into()], dbus_activatable: false, terminal: false }
    }
    fn mailer() -> Handler {
        Handler { id: "thunderbird.desktop".into(), name: "Thunderbird".into(), icon: None, exec: "thunderbird %u".into(), path: None, mime_types: vec![], schemes: vec!["mailto".into()], dbus_activatable: false, terminal: false }
    }
    fn viewer() -> Handler {
        Handler { id: "viewer.desktop".into(), name: "Viewer \"X\"".into(), icon: None, exec: "viewer %F".into(), path: None, mime_types: vec!["image/png".into()], schemes: vec![], dbus_activatable: false, terminal: false }
    }

    #[test]
    fn handlers_file_round_trips_including_hostile_names() {
        let hs = vec![firefox(), mailer(), viewer(), Handler { name: "Näme\\ \n\t\"quoted\"".into(), ..mailer() }];
        let back = parse_handlers(&handlers_json(&hs)).unwrap();
        assert_eq!(back, hs);
        assert!(parse_handlers("not json").is_none());
        assert!(parse_handlers("[{\"id\":1}]").is_none());
        assert_eq!(parse_handlers("[]").unwrap(), vec![]);
    }

    #[test]
    fn the_package_has_one_exported_activity_per_handler_plus_the_portal() {
        let p = synth_package(&[firefox(), mailer(), viewer()]);
        assert_eq!(p.package_name, BRIDGE_PACKAGE);
        assert_eq!(p.activities.len(), 4);
        assert!(p.activities.iter().all(|a| a.c.exported && a.c.name.starts_with("com.rubisco.linuxbridge.H_")));
        let ff = p.activities.iter().find(|a| a.c.name == firefox().class_name()).unwrap();
        assert_eq!(ff.c.non_localized_label.as_deref(), Some("Firefox"));
        // web links belong to the pseudo handler only (one entry = no chooser per link)
        assert!(!ff.c.intent_filters.iter().any(|f| f.has_data_scheme("https")));
        let portal = p.activities.iter().find(|a| a.c.name == portal_handler().class_name()).unwrap();
        assert!(portal.c.intent_filters.iter().any(|f| f.has_action(ACTION_VIEW) && f.has_data_scheme("https") && f.has_category(CAT_BROWSABLE)));
        assert!(ff.c.intent_filters.iter().any(|f| f.has_action(ACTION_VIEW) && f.types == ["text/html"] && f.has_data_scheme("content")));
        let mail = p.activities.iter().find(|a| a.c.name == mailer().class_name()).unwrap();
        assert!(mail.c.intent_filters.iter().any(|f| f.has_action(ACTION_SENDTO) && f.has_data_scheme("mailto")));
        assert!(mail.c.intent_filters.iter().any(|f| f.has_action(ACTION_SEND) && f.types == ["text/plain"]));
        let v = p.activities.iter().find(|a| a.c.name == viewer().class_name()).unwrap();
        assert!(v.c.intent_filters.iter().any(|f| f.has_action(ACTION_SEND_MULTIPLE) && f.types == ["image/png"]));
        // the class names are unique and valid
        let names: BTreeSet<_> = p.activities.iter().map(|a| a.c.name.clone()).collect();
        assert_eq!(names.len(), 4);
        assert!(names.iter().all(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')));
        assert!(class_name_for("a-b.desktop") != class_name_for("a_b.desktop"), "the hash tells apart ids that clean to the same text");
    }

    #[test]
    fn the_virtual_source_parses_its_own_directory_and_forwards_the_rest() {
        struct Inner;
        impl PackageSource for Inner {
            fn parse_lite(&mut self, _p: &str, _f: ParseFlags) -> Result<ApkLite, ParseError> {
                Err(ParseError::new(1, "inner lite"))
            }
            fn parse_package(&mut self, _p: &str, _f: ParseFlags) -> Result<ParsedPackage, ParseError> {
                Err(ParseError::new(1, "inner"))
            }
        }
        let d = tmpdir("vsrc");
        let dir = d.join("rblinuxbridge");
        assert!(write_handlers(&dir, &[firefox()]).unwrap());
        assert!(!write_handlers(&dir, &[firefox()]).unwrap(), "unchanged content is not rewritten");
        let mut s = VirtualSource { inner: Inner };
        let p = s.parse_package(dir.to_str().unwrap(), ParseFlags::default()).unwrap();
        assert_eq!(p.package_name, BRIDGE_PACKAGE);
        assert_eq!(p.activities.len(), 2);
        let v1 = p.version_code;
        assert!(write_handlers(&dir, &[firefox(), mailer()]).unwrap());
        let p2 = s.parse_package(dir.join(HANDLERS_FILE).to_str().unwrap(), ParseFlags::default()).unwrap();
        assert_eq!(p2.activities.len(), 3);
        assert_ne!(p2.version_code, v1);
        assert_eq!(s.parse_package("/somewhere/else", ParseFlags::default()).unwrap_err().message, "inner");
        assert!(s.parse_lite(dir.to_str().unwrap(), ParseFlags::default()).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    struct Rec(Mutex<Vec<Vec<String>>>);
    impl Spawner for Rec {
        fn spawn(&self, argv: &[String], _c: Option<&Path>) -> Result<(), String> {
            self.0.lock().unwrap().push(argv.to_vec());
            Ok(())
        }
    }

    fn launcher_with(rec: Arc<Rec>) -> DbusLauncher {
        let bus = Bus::connect(rbshell::dbus::BusConfig::with_address("unix:path=/nonexistent/none"));
        let mut l = DbusLauncher::new(bus);
        l.spawner = Some(rec);
        l.share_dir_local = tmpdir("share");
        l.share_dir = l.share_dir_local.clone();
        l
    }

    #[test]
    fn launching_expands_the_exec_line() {
        let rec = Arc::new(Rec(Mutex::new(vec![])));
        let l = launcher_with(rec.clone());
        l.launch(&firefox(), &LaunchRequest { uris: vec!["https://example.org/a?b=c d".into()], ..Default::default() }).unwrap();
        l.launch(&viewer(), &LaunchRequest { uris: vec!["file:///home/u/a%20b.png".into(), "file:///home/u/c.png".into()], mime: Some("image/png".into()), ..Default::default() }).unwrap();
        // shared text to a mail client: mailto: with subject and body
        l.launch(&mailer(), &LaunchRequest { text: Some("hello world & more".into()), subject: Some("Hi".into()), ..Default::default() }).unwrap();
        // shared text to a file-taking app: a temp file
        let editor = Handler { id: "ed.desktop".into(), name: "Ed".into(), exec: "ed %f".into(), mime_types: vec!["text/plain".into()], schemes: vec![], ..mailer() };
        l.launch(&editor, &LaunchRequest { text: Some("note".into()), ..Default::default() }).unwrap();
        let calls = rec.0.lock().unwrap().clone();
        assert_eq!(calls[0], ["firefox", "https://example.org/a?b=c d"]);
        assert_eq!(calls[1], ["viewer", "/home/u/a b.png", "/home/u/c.png"]);
        assert_eq!(calls[2][0], "thunderbird");
        assert!(calls[2][1].starts_with("mailto:?subject=Hi&body=hello%20world%20%26%20more"), "{:?}", calls[2]);
        assert_eq!(calls[3][0], "ed");
        assert_eq!(std::fs::read_to_string(&calls[3][1]).unwrap(), "note");
        // an entry that takes one file per process gets one process per file
        rec.0.lock().unwrap().clear();
        let one = Handler { exec: "one %f".into(), ..viewer() };
        l.launch(&one, &LaunchRequest { uris: vec!["file:///a".into(), "file:///b".into()], ..Default::default() }).unwrap();
        assert_eq!(rec.0.lock().unwrap().clone(), vec![vec!["one".to_string(), "/a".into()], vec!["one".into(), "/b".into()]]);
        assert!(l.launch(&portal_handler(), &LaunchRequest::default()).is_err(), "nothing to open");
    }

    #[test]
    fn the_pseudo_handler_leaves_non_web_schemes_a_specific_app_takes() {
        let maps = Handler { id: "maps.desktop".into(), name: "Maps".into(), exec: "maps %u".into(), schemes: vec!["geo".into()], ..mailer() };
        let schemes = |p: &ParsedPackage| -> BTreeSet<String> {
            let a = p.activities.iter().find(|a| a.c.name == class_name_for(PORTAL_HANDLER)).unwrap();
            a.c.intent_filters.iter().filter(|f| f.has_action(ACTION_VIEW)).flat_map(|f| ["http", "https", "geo", "tel", "mailto"].into_iter().filter(|s| f.has_data_scheme(s))).map(String::from).collect()
        };
        let with = schemes(&synth_package(&[maps]));
        assert!(!with.contains("geo") && with.contains("https") && with.contains("tel"), "{with:?}");
        assert!(schemes(&synth_package(&[firefox()])).contains("geo"), "nobody else takes geo:");
        // the web is always the pseudo handler's, even with a browser installed
        assert!(schemes(&synth_package(&[firefox()])).contains("https"));
    }

    #[test]
    fn the_default_app_falls_back_to_gio_when_the_portal_is_absent() {
        let rec = Arc::new(Rec(Mutex::new(vec![])));
        let l = launcher_with(rec.clone());
        // the bus does not exist: the portal call fails, `gio open` (which reads mimeapps.list) is started instead
        l.launch(&portal_handler(), &LaunchRequest { uris: vec!["https://example.org/a".into()], ..Default::default() }).unwrap();
        l.launch(&portal_handler(), &LaunchRequest { uris: vec!["file:///home/u/a.txt".into()], ..Default::default() }).unwrap();
        assert_eq!(rec.0.lock().unwrap().clone(), vec![vec!["gio", "open", "https://example.org/a"], vec!["gio", "open", "file:///home/u/a.txt"]]);
    }

    #[test]
    fn percent_encoding_of_paths() {
        assert_eq!(percent_path("/run/user/1000/x y/é.txt"), "/run/user/1000/x%20y/%C3%A9.txt");
    }
}
