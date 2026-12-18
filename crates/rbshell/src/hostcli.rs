//! `rbandroid` as the desktop user runs it: the verbs that manage the Android sandbox of the OS image (`rbandroid-ng.service`) and its apps.
//! The verbs the shell calls (`launch`, `close`, `rotation`) are in [`crate::rbam`] (D-Bus to rbserver); everything else is here and talks to
//! the user unit and to the sandbox's control socket (`$XDG_RUNTIME_DIR/rbandroid-ng/out/ctl.sock`, `rbinit::ctl`):
//!
//! ```text
//! rbandroid start [--no-wait]       Android up in the background (the user unit), until it answers
//! rbandroid stop                    Android down (the user unit stops; /data stays)
//! rbandroid status [--json]         is it up, what is open (exit 0 up, 3 down)
//! rbandroid install FILE...         an .apk, or a bundle (.apkm .xapk .apks), through the package installer; starts Android first
//! rbandroid remove PACKAGE          uninstall
//! rbandroid installed PACKAGE       exit 0 when installed (works while Android is stopped: the app grid entries)
//! rbandroid list [--json]           the installed packages
//! rbandroid packages [--json]      every package with version, signer, times, sizes, label and icon (the store's inventory; never starts Android)
//! rbandroid shell [--] CMD...       a command in Android's shell (uid 2000); `input ...` goes to the test driver's injector
//! rbandroid app-info PKG           Android's App info page of a package, in a window
//! rbandroid google status|set ...  the Google services setting (none, microg, own)
//! rbandroid roles [--json]|set ROLE PKG|none   the default apps (browser, dialer, sms, home, assistant, gallery, notes, wallet)
//! rbandroid focus                  the package of the focused Android window (exit 1: none)
//! rbandroid idle [MINUTES]          stop Android after MINUTES (default 10) with no window, foreground service or VPN
//! rbandroid cleanup-waydroid [--dry-run]   removes the app grid entries Waydroid left (the unit runs it at every start)
//! rbandroid migrate-from-waydroid   see crate::migrate
//! ```
//! `launch` / `close` / `rotation` / `open` / `vpn` are `rbam`'s (the same binary).
//!
//! **Idle policy** (replaces Waydroid's freezer + `rbandroid-idle.timer`): `rbandroid-idle.timer` runs `rbandroid idle` every minute. It asks
//! rbserver for `Status` (`{"tasks":N,"foreground_services":N,"vpn":bool}`); with all three zero for `MINUTES` in a row (the first idle
//! observation is remembered in `$XDG_RUNTIME_DIR/rbandroid-cli/idle-since`) it stops the unit. A launch in flight (`launch.lock`) postpones
//! it. A stopped Android costs no memory; the next launch boots it again (warm: tens of seconds on the 6T).

use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const UNIT: &str = "rbandroid-ng.service";
pub const DEFAULT_BASE: &str = "/usr/lib/rbandroid-ng";
/// Idle minutes before the sandbox is stopped when nothing is using it.
pub const DEFAULT_IDLE_MINUTES: f64 = 10.0;

/// Where everything is (overridable like the unit's environment: `RBNG_*`).
#[derive(Clone, Debug)]
pub struct Paths {
    /// The image's program directory (`RBNG_BASE`).
    pub base: PathBuf,
    /// The sandbox's run directory (`$XDG_RUNTIME_DIR/rbandroid-ng`).
    pub run: PathBuf,
    pub ctl: PathBuf,
    /// Android's `/data` (files owned by subuids: only the janitor of `rbnative` deletes them).
    pub data: PathBuf,
    /// Where APKs are staged for the sandbox (`/rbs/ext` inside).
    pub apks: PathBuf,
    /// What Android's apps leave for the shell: `applications/waydroid.<pkg>.desktop`, `icons/` (an `XDG_DATA_DIRS` entry of the session).
    pub xdg: PathBuf,
    /// The CLI's own state: locks, the idle clock.
    pub cli: PathBuf,
}

impl Paths {
    pub fn from_env() -> Paths {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let rt = var("XDG_RUNTIME_DIR").unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
        let share = var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join("rbandroid-ng");
        let run = var("RBNG_RUN").unwrap_or_else(|| rt.join("rbandroid-ng"));
        Paths {
            base: var("RBNG_BASE").unwrap_or_else(|| PathBuf::from(DEFAULT_BASE)),
            ctl: run.join("out/ctl.sock"),
            run,
            data: var("RBNG_DATA").unwrap_or_else(|| share.join("data")),
            apks: var("RBNG_APKS").unwrap_or_else(|| share.join("apks")),
            xdg: var("RBNG_XDG").unwrap_or_else(|| share.join("xdg")),
            cli: rt.join("rbandroid-cli"),
        }
    }

    pub fn entry(&self, package: &str) -> PathBuf {
        self.xdg.join("applications").join(format!("waydroid.{package}.desktop"))
    }
}

pub fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------------------------
// the unit and the control socket
// ---------------------------------------------------------------------------------------------------------------

fn systemctl(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).output()
}

/// The user unit is running (or starting).
pub fn unit_active() -> bool {
    systemctl(&["is-active", "--quiet", UNIT]).map(|o| o.status.success()).unwrap_or(false)
}

/// One request to the sandbox's control socket: (exit status of what ran, its output lines).
pub fn ctl_call(p: &Paths, request: &str, timeout: Duration) -> Result<(i32, Vec<String>), String> {
    let mut s = UnixStream::connect(&p.ctl).map_err(|e| format!("Android is not running ({}: {e})", p.ctl.display()))?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(Duration::from_secs(10))).ok();
    s.write_all(request.as_bytes()).and_then(|_| s.write_all(b"\n")).map_err(|e| e.to_string())?;
    let mut text = String::new();
    s.read_to_string(&mut text).map_err(|e| format!("no answer from Android: {e}"))?;
    parse_reply(&text)
}

pub fn parse_reply(text: &str) -> Result<(i32, Vec<String>), String> {
    let mut out = vec![];
    let mut rc = None;
    for l in text.lines() {
        if let Some(o) = l.strip_prefix("o ") {
            out.push(o.to_string());
        } else if let Some(r) = l.strip_prefix("rc ") {
            rc = r.trim().parse().ok();
        }
    }
    rc.map(|r| (r, out)).ok_or_else(|| "Android's answer was cut off".to_string())
}

pub fn ctl_up(p: &Paths) -> bool {
    ctl_call(p, "ping", Duration::from_secs(3)).is_ok()
}

/// Starts Android if it is not up and waits until it answers (`wait`: a first boot of a fresh /data takes minutes).
pub fn ensure_running(p: &Paths, wait: Duration) -> Result<(), String> {
    if ctl_up(p) {
        return Ok(());
    }
    if !unit_active() {
        let o = systemctl(&["start", "--no-block", UNIT]).map_err(|e| format!("cannot run systemctl: {e}"))?;
        if !o.status.success() {
            return Err(format!("cannot start {UNIT}: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
    }
    let t = Instant::now();
    while t.elapsed() < wait {
        if ctl_up(p) {
            return Ok(());
        }
        if !unit_active() && t.elapsed() > Duration::from_secs(3) {
            return Err(format!("{UNIT} stopped while starting (journalctl --user -u {UNIT})"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("Android did not come up within {} s (journalctl --user -u {UNIT})", wait.as_secs()))
}

/// A best-effort desktop notification (an install started from a file manager has no window to say what happened in).
pub fn notify(summary: &str, body: &str) {
    let _ = Command::new("notify-send").args(["--app-name=Android apps", "--icon=android", summary, body]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn print_lines(lines: &[String]) {
    for l in lines {
        println!("{l}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// locks
// ---------------------------------------------------------------------------------------------------------------

/// An advisory lock on `$XDG_RUNTIME_DIR/rbandroid-cli/NAME`, held until dropped.
pub struct Lock(fs::File);

impl Lock {
    pub fn take(p: &Paths, name: &str, exclusive: bool, wait: bool) -> Option<Lock> {
        let _ = fs::create_dir_all(&p.cli);
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(p.cli.join(name)).ok()?;
        let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH } | if wait { 0 } else { libc::LOCK_NB };
        // SAFETY: flock on our own open fd.
        (unsafe { libc::flock(f.as_raw_fd(), op) } == 0).then_some(Lock(f))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// status / start / stop / idle
// ---------------------------------------------------------------------------------------------------------------

/// What rbserver says is open (`Apps.Status`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub tasks: u32,
    pub foreground_services: u32,
    pub vpn: bool,
}

impl Usage {
    pub fn busy(&self) -> bool {
        self.tasks > 0 || self.foreground_services > 0 || self.vpn
    }

    pub fn parse(json: &str) -> Option<Usage> {
        let j = crate::json::parse(json).ok()?;
        let num = |k: &str| match j.get(k) {
            Some(crate::json::Json::Num(n)) => Some(*n as u32),
            _ => None,
        };
        Some(Usage {
            tasks: num("tasks")?,
            foreground_services: num("foreground_services")?,
            vpn: matches!(j.get("vpn"), Some(crate::json::Json::Bool(true))),
        })
    }
}

/// `Apps.Status` (the JSON) over the session bus; `None` when rbserver is not (yet) there.
pub fn status_json(bus: Option<&str>) -> Option<String> {
    use crate::rbam::AppControl;
    crate::rbam::open_dbus_noactivate(bus, Duration::from_millis(800))?.status().ok()
}

pub fn usage(bus: Option<&str>) -> Option<Usage> {
    Usage::parse(&status_json(bus)?)
}

/// The package of the focused task (`""` when none).
pub fn focus_of(json: &str) -> String {
    crate::json::parse(json).ok().and_then(|j| j.get("focus").and_then(|f| f.str().map(str::to_string))).unwrap_or_default()
}

/// `rbandroid focus`: prints the focused package; exit 0 when there is one (rbdev checks it before typing into a test window).
pub fn cmd_focus() -> i32 {
    match status_json(None) {
        Some(j) => {
            let f = focus_of(&j);
            println!("{f}");
            if f.is_empty() { 1 } else { 0 }
        }
        None => {
            eprintln!("rbandroid: Android is not running");
            3
        }
    }
}

pub fn cmd_status(p: &Paths, args: &[String]) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let up = unit_active();
    let u = if up { usage(None) } else { None };
    if json {
        let (t, f, v) = u.map(|u| (u.tasks as i64, u.foreground_services as i64, u.vpn)).unwrap_or((-1, -1, false));
        println!("{{\"running\":{up},\"ready\":{},\"tasks\":{t},\"foreground_services\":{f},\"vpn\":{v}}}", u.is_some());
    } else if up {
        println!("Session: RUNNING");
        match u {
            Some(u) => println!("Tasks: {}\nForeground services: {}\nVPN: {}", u.tasks, u.foreground_services, if u.vpn { "yes" } else { "no" }),
            None => println!("(starting: rbserver is not on the session bus yet)"),
        }
    } else {
        println!("Session: STOPPED");
    }
    if up { 0 } else { 3 }
}

pub fn cmd_start(p: &Paths, args: &[String]) -> i32 {
    let wait = if args.iter().any(|a| a == "--no-wait") { Duration::ZERO } else { Duration::from_secs(600) };
    if wait.is_zero() {
        return match systemctl(&["start", "--no-block", UNIT]) {
            Ok(o) if o.status.success() => 0,
            _ => 1,
        };
    }
    match ensure_running(p, wait) {
        Ok(()) => {
            println!("Android is up");
            0
        }
        Err(e) => {
            eprintln!("rbandroid: {e}");
            1
        }
    }
}

pub fn cmd_stop() -> i32 {
    match systemctl(&["stop", UNIT]) {
        Ok(o) if o.status.success() => 0,
        Ok(o) => {
            eprintln!("rbandroid: {}", String::from_utf8_lossy(&o.stderr).trim());
            1
        }
        Err(e) => {
            eprintln!("rbandroid: cannot run systemctl: {e}");
            1
        }
    }
}

/// What the idle check decides, given what it saw: `Stop` when the sandbox has been idle for `minutes`.
#[derive(Debug, PartialEq, Eq)]
pub enum IdleVerdict {
    /// Not running / not ready / busy: the clock is reset.
    Reset,
    /// Idle since a moment ago (the clock starts).
    Start,
    /// Idle, not long enough.
    Wait,
    Stop,
}

pub fn idle_verdict(active: bool, usage: Option<Usage>, since: Option<f64>, now: f64, minutes: f64) -> IdleVerdict {
    if !active {
        return IdleVerdict::Reset;
    }
    let Some(u) = usage else { return IdleVerdict::Reset };
    if u.busy() {
        return IdleVerdict::Reset;
    }
    match since {
        None => IdleVerdict::Start,
        Some(s) if now - s >= minutes * 60.0 => IdleVerdict::Stop,
        Some(_) => IdleVerdict::Wait,
    }
}

pub fn cmd_idle(p: &Paths, args: &[String]) -> i32 {
    let minutes = args.first().and_then(|a| a.parse::<f64>().ok()).unwrap_or(DEFAULT_IDLE_MINUTES);
    let _ = fs::create_dir_all(&p.cli);
    let clock = p.cli.join("idle-since");
    let since = fs::read_to_string(&clock).ok().and_then(|s| s.trim().parse::<f64>().ok());
    let active = unit_active();
    let u = if active { usage(None) } else { None };
    match idle_verdict(active, u, since, now_s(), minutes) {
        IdleVerdict::Reset => {
            let _ = fs::remove_file(&clock);
            0
        }
        IdleVerdict::Start => {
            let _ = fs::write(&clock, format!("{}", now_s()));
            0
        }
        IdleVerdict::Wait => 0,
        IdleVerdict::Stop => {
            // a launch in flight takes the lock shared: never stop under it
            let Some(_l) = Lock::take(p, "launch.lock", true, false) else { return 0 };
            let _ = fs::remove_file(&clock);
            eprintln!("rbandroid: idle for {minutes} minutes: stopping Android");
            cmd_stop()
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// install / remove / installed / list / shell
// ---------------------------------------------------------------------------------------------------------------

/// The name a file gets in the staging directory: no spaces or shell characters (the control socket splits on whitespace).
pub fn safe_name(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    while s.starts_with(['.', '-']) {
        s.remove(0);
    }
    if s.is_empty() {
        s = "app".into();
    }
    s.chars().take(100).collect()
}

/// `reason` of a refused installation: the installer says `status=N ... message=Failure [INSTALL_FAILED_...: details]`.
pub fn explain(output: &str) -> String {
    if let Some(i) = output.find("Failure [") {
        let rest = &output[i + 9..];
        if let Some(j) = rest.find(']') {
            return rest[..j].trim().to_string();
        }
    }
    if let Some(i) = output.rfind("message=") {
        let m = output[i + 8..].trim();
        if !m.is_empty() {
            return m.chars().take(240).collect();
        }
    }
    let t = output.trim();
    if t.is_empty() { "Android didn't say why.".into() } else { t.chars().rev().take(240).collect::<Vec<_>>().into_iter().rev().collect() }
}

pub fn cmd_install(p: &Paths, files: &[String]) -> i32 {
    if files.is_empty() {
        eprintln!("usage: rbandroid install FILE.apk|FILE.apkm|FILE.xapk|FILE.apks...");
        return 2;
    }
    let mut worst = 0;
    for f in files {
        let path = match fs::canonicalize(f) {
            Ok(p) if p.is_file() => p,
            _ => {
                notify(&format!("Couldn't install {f}"), "The file isn't there any more.");
                eprintln!("rbandroid: {f}: no such file");
                worst = worst.max(1);
                continue;
            }
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let running = ctl_up(p);
        notify(&format!("Installing {name}"), if running { "" } else { "Starting Android first…" });
        if let Err(e) = ensure_running(p, Duration::from_secs(600)) {
            notify(&format!("Couldn't install {name}"), "Android didn't start.");
            eprintln!("rbandroid: {e}");
            worst = worst.max(1);
            continue;
        }
        let _ = fs::create_dir_all(&p.apks);
        let staged = format!("rbi-{}-{}", std::process::id(), safe_name(&name));
        let dst = p.apks.join(&staged);
        // a copy (reflinked where the filesystem can): the sandbox reads the staging directory, not the user's files
        let st = Command::new("cp").arg("--reflink=auto").arg(&path).arg(&dst).status();
        if !st.map(|s| s.success()).unwrap_or(false) {
            notify(&format!("Couldn't install {name}"), "The file couldn't be copied.");
            worst = worst.max(1);
            continue;
        }
        let r = ctl_call(p, &format!("install-bundle /rbs/ext/{staged}"), Duration::from_secs(900));
        let _ = fs::remove_file(&dst);
        match r {
            Ok((0, out)) => {
                print_lines(&out);
                notify(&format!("Installed {name}"), "It's in your apps.");
            }
            Ok((rc, out)) => {
                print_lines(&out);
                let why = explain(&out.join("\n"));
                eprintln!("rbandroid: couldn't install {name}: {why}");
                notify(&format!("Couldn't install {name}"), &why);
                worst = worst.max(if rc == 0 { 1 } else { rc.clamp(1, 125) });
            }
            Err(e) => {
                eprintln!("rbandroid: {e}");
                notify(&format!("Couldn't install {name}"), &e);
                worst = worst.max(1);
            }
        }
    }
    worst
}

pub fn valid_package(p: &str) -> bool {
    !p.is_empty() && p.len() < 256 && p.contains('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
}

pub fn cmd_remove(p: &Paths, args: &[String]) -> i32 {
    let [pkg] = args else {
        eprintln!("usage: rbandroid remove PACKAGE");
        return 2;
    };
    if !valid_package(pkg) {
        eprintln!("rbandroid: not a package name: {pkg:?}");
        return 2;
    }
    if let Err(e) = ensure_running(p, Duration::from_secs(600)) {
        eprintln!("rbandroid: {e}");
        return 1;
    }
    match ctl_call(p, &format!("uninstall {pkg}"), Duration::from_secs(120)) {
        Ok((0, out)) => {
            print_lines(&out);
            0
        }
        Ok((_, out)) => {
            print_lines(&out);
            eprintln!("rbandroid: couldn't remove {pkg}: {}", explain(&out.join("\n")));
            1
        }
        Err(e) => {
            eprintln!("rbandroid: {e}");
            1
        }
    }
}

/// Packages of the app grid entries (what is installed and launchable), readable while Android is stopped.
pub fn entry_packages(p: &Paths) -> Vec<String> {
    let mut v = vec![];
    if let Ok(rd) = fs::read_dir(p.xdg.join("applications")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(pkg) = n.strip_prefix("waydroid.").and_then(|r| r.strip_suffix(".desktop")) {
                v.push(pkg.to_string());
            }
        }
    }
    v.sort();
    v
}

pub fn cmd_installed(p: &Paths, args: &[String]) -> i32 {
    let [pkg] = args else {
        eprintln!("usage: rbandroid installed PACKAGE");
        return 2;
    };
    if !valid_package(pkg) {
        return 2;
    }
    let yes = if ctl_up(p) {
        matches!(ctl_call(p, &format!("info {pkg}"), Duration::from_secs(30)), Ok((0, _)))
    } else {
        entry_packages(p).iter().any(|e| e == pkg)
    };
    println!("{pkg} {}installed", if yes { "" } else { "not " });
    if yes { 0 } else { 1 }
}

pub fn cmd_list(p: &Paths, args: &[String]) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let pkgs: Vec<(String, String)> = if ctl_up(p) {
        match ctl_call(p, "list", Duration::from_secs(60)) {
            Ok((0, out)) => out
                .iter()
                .filter_map(|l| {
                    let pk = l.strip_prefix("package:")?;
                    let (name, rest) = pk.split_once(' ').unwrap_or((pk, ""));
                    Some((name.to_string(), rest.trim_start_matches("versionCode:").to_string()))
                })
                .collect(),
            _ => vec![],
        }
    } else {
        entry_packages(p).into_iter().map(|n| (n, String::new())).collect()
    };
    if json {
        let items: Vec<String> = pkgs.iter().map(|(n, v)| format!("{{\"package\":\"{n}\",\"versionCode\":{}}}", if v.is_empty() { "null".to_string() } else { v.clone() })).collect();
        println!("[{}]", items.join(","));
    } else {
        for (n, v) in &pkgs {
            if v.is_empty() { println!("package:{n}") } else { println!("package:{n} versionCode:{v}") }
        }
    }
    0
}

/// Runs `script` as root of the sandbox's user namespace (`rbnative --run`): the only way for the user to read or write what Android's uids own, with or
/// without Android running. Returns stdout.
fn userns_sh(p: &Paths, script: &str) -> Result<String, String> {
    let rbnative = p.base.join("bin/rbnative");
    let o = Command::new(&rbnative)
        .args(["--run", "--idmap", "android", "--", "/bin/sh", "-c", script])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", rbnative.display()))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("failed").to_string());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// `rbandroid app-info PKG`: Android's own "App info" page of the package (permissions, storage, notifications) in a window; starts Android.
pub fn cmd_app_info(p: &Paths, args: &[String]) -> i32 {
    let [pkg] = args else {
        eprintln!("usage: rbandroid app-info PACKAGE");
        return 2;
    };
    if !valid_package(pkg) {
        eprintln!("rbandroid: not a package name: {pkg:?}");
        return 2;
    }
    if let Err(e) = ensure_running(p, Duration::from_secs(600)) {
        eprintln!("rbandroid: {e}");
        return 1;
    }
    match ctl_call(p, &format!("am action android.settings.APPLICATION_DETAILS_SETTINGS package:{pkg}"), Duration::from_secs(60)) {
        Ok((0, out)) => {
            print_lines(&out);
            0
        }
        Ok((_, out)) => {
            print_lines(&out);
            1
        }
        Err(e) => {
            eprintln!("rbandroid: {e}");
            1
        }
    }
}

/// `<data>/system/rubisco/google.json` as the Google services setting (docs/GOOGLE.md 7): (mode, store).
pub fn parse_google(text: &str) -> (String, String) {
    let j = crate::json::parse(text).ok();
    let g = |k: &str| j.as_ref().and_then(|j| j.get(k)).and_then(|v| v.str()).map(str::to_string);
    let mode = g("mode").unwrap_or_else(|| "microg".into());
    let store = g("store").unwrap_or_else(|| if mode == "microg" { "fakestore".into() } else { "none".into() });
    (mode, store)
}

pub fn google_file(mode: &str, store: &str) -> Result<String, String> {
    match mode {
        "none" => Ok("{\"mode\":\"none\"}".into()),
        "microg" if store == "fakestore" || store == "none" => Ok(format!("{{\"mode\":\"microg\",\"store\":\"{store}\"}}")),
        "own" => Ok("{\"mode\":\"image\"}".into()),
        _ => Err(format!("unknown Google services setting {mode:?} (none, microg, own; --store fakestore|none)")),
    }
}

/// `rbandroid google status | set none|microg|own [--store fakestore|none]`: the Google services setting; never starts Android (read or written in the user
/// namespace; it takes effect at the next start).
pub fn cmd_google(p: &Paths, args: &[String]) -> i32 {
    let file = p.data.join("system/rubisco/google.json");
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["status"] | [] => {
            let text = userns_sh(p, &format!("cat '{}' 2>/dev/null || true", file.display())).unwrap_or_default();
            let (mode, store) = parse_google(&text);
            let microg = if mode == "microg" && ctl_up(p) {
                ctl_call(p, "info com.google.android.gms", Duration::from_secs(20)).ok().filter(|(rc, _)| *rc == 0).and_then(|(_, out)| out.iter().find_map(|l| l.split("versionName:").nth(1).map(|v| v.trim().to_string())))
            } else {
                None
            };
            let mj = microg.map(|v| format!("\"{}\"", jesc(&v))).unwrap_or_else(|| "null".into());
            println!("{{\"mode\":\"{mode}\",\"store\":\"{store}\",\"microg\":{mj},\"selfCheck\":\"unknown\"}}");
            0
        }
        ["set", mode, rest @ ..] => {
            let store = match rest {
                [] => "fakestore",
                ["--store", s] => s,
                _ => {
                    eprintln!("usage: rbandroid google set none|microg|own [--store fakestore|none]");
                    return 2;
                }
            };
            let body = match google_file(mode, store) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("rbandroid: {e}");
                    return 2;
                }
            };
            // the directories Android's system uid (1000) owns, so rbserver can write next to the file
            let (sys, dir) = (p.data.join("system"), p.data.join("system/rubisco"));
            let script = format!(
                "set -e; for d in '{s}' '{d}'; do [ -d \"$d\" ] || {{ mkdir -p \"$d\"; chown 1000:1000 \"$d\"; chmod 775 \"$d\"; }}; done; printf '%s\\n' '{body}' > '{f}'; chown 1000:1000 '{f}'; chmod 644 '{f}'",
                s = sys.display(), d = dir.display(), f = file.display()
            );
            match userns_sh(p, &script) {
                Ok(_) => {
                    println!("Google services: {mode}{} (takes effect when Android restarts)", if *mode == "microg" { format!(", store {store}") } else { String::new() });
                    0
                }
                Err(e) => {
                    eprintln!("rbandroid: cannot write the setting: {e}");
                    1
                }
            }
        }
        _ => {
            eprintln!("usage: rbandroid google status | set none|microg|own [--store fakestore|none]");
            2
        }
    }
}

/// `rbandroid roles [--json] | set ROLE PACKAGE|none`: the default apps (RoleManager). Needs Android running (exit 3), never starts it.
pub fn cmd_roles(p: &Paths, args: &[String]) -> i32 {
    use crate::rbam::AppControl;
    let Some(a) = crate::rbam::open_dbus_noactivate(None, Duration::from_millis(1500)) else {
        eprintln!("rbandroid: Android is not running (roles are Android's: start it first)");
        return 3;
    };
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["set", role, pkg] => match a.set_role(role, if *pkg == "none" { None } else { Some(pkg) }) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("rbandroid: roles set {role}: {e}");
                1
            }
        },
        rest if rest.is_empty() || *rest == ["--json"] => {
            let raw = match a.roles() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("rbandroid: {e}");
                    return 4;
                }
            };
            let Ok(list) = crate::json::parse(&raw) else {
                eprintln!("rbandroid: unreadable roles");
                return 4;
            };
            let label_of = |pkg: &str| -> String {
                if pkg == "linux" {
                    "Default app (Linux)".into()
                } else {
                    entry_fields(p, pkg).map(|(n, _)| n).filter(|n| !n.is_empty()).unwrap_or_else(|| pkg.to_string())
                }
            };
            let sv = |j: &crate::json::Json, k: &str| j.get(k).and_then(|v| v.str()).unwrap_or("").to_string();
            let mut rows = vec![];
            for r in list.arr() {
                let cands: Vec<String> = r.get("candidates").map(|c| c.arr()).unwrap_or(&[]).iter().filter_map(|c| c.str()).map(|c| format!("{{\"package\":\"{}\",\"label\":\"{}\"}}", jesc(c), jesc(&label_of(c)))).collect();
                rows.push(format!("{{\"role\":\"{}\",\"label\":\"{}\",\"holder\":\"{}\",\"candidates\":[{}]}}", jesc(&sv(r, "role")), jesc(&sv(r, "label")), jesc(&sv(r, "holder")), cands.join(",")));
            }
            if rest.is_empty() {
                for r in list.arr() {
                    let h = sv(r, "holder");
                    println!("{}: {}", sv(r, "role"), if h.is_empty() { "-".to_string() } else { label_of(&h) });
                }
            } else {
                println!("[{}]", rows.join(","));
            }
            0
        }
        _ => {
            eprintln!("usage: rbandroid roles [--json] | roles set ROLE PACKAGE|none");
            2
        }
    }
}

/// What Waydroid left in the user's own applications directory: `waydroid.*.desktop` entries it generated (marked `X-WayDroid-App`, or running
/// `waydroid` / `rbandroid launch` without our `X-Rubisco-AndroidApp` marker). They shadow the app grid entries this stack writes (the shell lists the
/// user's directory first and an id is the file name) and show apps that are not installed any more. Returns (file, name) of each; with `remove` they are deleted.
pub fn waydroid_leftovers(remove: bool) -> Vec<(PathBuf, String)> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let dir = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join("applications");
    let mut out = vec![];
    let Ok(rd) = fs::read_dir(&dir) else { return out };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if !(n.starts_with("waydroid.") && n.ends_with(".desktop")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(e.path()) else { continue };
        if text.contains("X-Rubisco-AndroidApp=true") {
            continue;
        }
        let waydroids = text.contains("X-WayDroid") || text.lines().any(|l| l.starts_with("Exec=") && (l.contains("waydroid ") || l.contains("rbandroid launch")));
        if !waydroids {
            continue;
        }
        let name = text.lines().find_map(|l| l.strip_prefix("Name=")).unwrap_or("").to_string();
        if !remove || fs::remove_file(e.path()).is_ok() {
            out.push((e.path(), name));
        }
    }
    out.sort();
    out
}

/// `rbandroid cleanup-waydroid [--dry-run]`: removes Waydroid's leftover app entries (run by the unit at every start, and by `migrate-from-waydroid`).
/// What was removed is printed and appended to `~/.local/share/rbandroid-ng/cleanup.log`.
pub fn cmd_cleanup_waydroid(p: &Paths, args: &[String]) -> i32 {
    if Path::new("/usr/bin/waydroid").exists() && std::env::var_os("RBANDROID_FORCE_CLEANUP").is_none() {
        return 0;
    }
    let dry = args.iter().any(|a| a == "--dry-run");
    let gone = waydroid_leftovers(!dry);
    for (f, n) in &gone {
        println!("{} Waydroid entry {} ({n})", if dry { "would remove" } else { "removed" }, f.display());
    }
    if !gone.is_empty() && !dry {
        let log = p.xdg.parent().map(|d| d.join("cleanup.log")).unwrap_or_default();
        let text: String = gone.iter().map(|(f, n)| format!("{} removed {} ({n})\n", now_s() as u64, f.display())).collect();
        let _ = fs::OpenOptions::new().create(true).append(true).open(&log).and_then(|mut h| h.write_all(text.as_bytes()));
    }
    0
}

/// JSON string escaping.
fn jesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// `Name=` and `Icon=` of the app grid entry of `package` (the launcher label and icon rbserver wrote).
pub fn entry_fields(p: &Paths, package: &str) -> Option<(String, String)> {
    let text = fs::read_to_string(p.entry(package)).ok()?;
    let (mut name, mut icon) = (String::new(), String::new());
    for l in text.lines() {
        if l.starts_with("[Desktop Action") {
            break;
        }
        if let Some(n) = l.strip_prefix("Name=") {
            if name.is_empty() {
                name = n.to_string();
            }
        } else if let Some(i) = l.strip_prefix("Icon=") {
            if icon.is_empty() {
                icon = i.to_string();
            }
        }
    }
    Some((name, icon))
}

/// `du -sk` lines of the sandbox (`<KB> data/<pkg>`, `<KB> app/<random>/<pkg>-<hash>`) as (package -> (app bytes, data bytes)).
pub fn parse_sizes(lines: &[String]) -> std::collections::HashMap<String, (u64, u64)> {
    let mut m: std::collections::HashMap<String, (u64, u64)> = Default::default();
    for l in lines {
        let Some((kb, path)) = l.split_once(char::is_whitespace) else { continue };
        let (Ok(kb), path) = (kb.trim().parse::<u64>(), path.trim()) else { continue };
        if let Some(pkg) = path.strip_prefix("data/") {
            m.entry(pkg.to_string()).or_default().1 += kb * 1024;
        } else if let Some(dir) = path.strip_prefix("app/").and_then(|r| r.rsplit('/').next()) {
            if let Some((pkg, _)) = dir.rsplit_once('-') {
                m.entry(pkg.to_string()).or_default().0 += kb * 1024;
            }
        }
    }
    m
}

/// `rbandroid packages [--json]`: every installed package with version, signer, times, installer, sizes and the launcher's label and icon, as
/// `com.rubisco.Android.Apps.Packages` of the store (JSON array). Never starts Android: exit 3 when it is not running.
pub fn cmd_packages(p: &Paths, args: &[String]) -> i32 {
    if !ctl_up(p) {
        eprintln!("rbandroid: Android is not running");
        return 3;
    }
    let (rc, out) = match ctl_call(p, "packages", Duration::from_secs(120)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("rbandroid: {e}");
            return 4;
        }
    };
    let text = out.join("\n");
    let Some(start) = text.find('[') else {
        eprintln!("rbandroid: no package list ({rc}): {}", text.lines().last().unwrap_or(""));
        return 4;
    };
    let Ok(list) = crate::json::parse(&text[start..]) else {
        eprintln!("rbandroid: unreadable package list");
        return 4;
    };
    let sizes = ctl_call(p, "sizes", Duration::from_secs(120)).map(|(_, l)| parse_sizes(&l)).unwrap_or_default();
    let num = |j: &crate::json::Json, k: &str| match j.get(k) {
        Some(crate::json::Json::Num(n)) => *n as i64,
        _ => 0,
    };
    let sv = |j: &crate::json::Json, k: &str| j.get(k).and_then(|v| v.str()).unwrap_or("").to_string();
    let mut rows = vec![];
    for j in list.arr() {
        let pkg = sv(j, "package");
        let entry = entry_fields(p, &pkg);
        let (label, icon) = entry.clone().unwrap_or_default();
        let (app, data) = sizes.get(&pkg).copied().unwrap_or((0, 0));
        let system = matches!(j.get("system"), Some(crate::json::Json::Bool(true)));
        rows.push(format!(
            "{{\"package\":\"{}\",\"label\":\"{}\",\"version_code\":{},\"version_name\":\"{}\",\"system\":{},\"launchable\":{},\"installer\":\"{}\",\"signer\":\"{}\",\"installed_ms\":{},\"updated_ms\":{},\"size_app\":{},\"size_data\":{},\"icon\":\"{}\"}}",
            jesc(&pkg), jesc(&label), num(j, "version_code"), jesc(&sv(j, "version_name")), system, entry.is_some(), jesc(&sv(j, "installer")), jesc(&sv(j, "signer")),
            num(j, "installed_ms"), num(j, "updated_ms"), app, data, jesc(&icon)
        ));
    }
    if args.iter().any(|a| a == "--json") {
        println!("[{}]", rows.join(","));
    } else {
        for j in list.arr() {
            println!("package:{} versionCode:{}", sv(j, "package"), num(j, "version_code"));
        }
    }
    0
}

pub fn cmd_shell(p: &Paths, args: &[String]) -> i32 {
    let mut a: Vec<&str> = args.iter().map(String::as_str).collect();
    if a.first() == Some(&"--") {
        a.remove(0);
    }
    if a.is_empty() {
        eprintln!("usage: rbandroid shell [--] COMMAND...");
        return 2;
    }
    // `sh -c 'input text ...'` (rbdev) is what the injector of the test driver does; `input` itself needs `cmd input`, which rbserver does not serve
    let line = if a[0] == "sh" && a.get(1) == Some(&"-c") && a.len() >= 3 { a[2..].join(" ") } else { a.join(" ") };
    let req = match line.strip_prefix("input keyevent ") {
        Some(rest) => format!("input key {rest}"),
        None => match line.strip_prefix("input ") {
            Some(rest) => format!("input {rest}"),
            None => format!("sh {line}"),
        },
    };
    if !ctl_up(p) {
        eprintln!("rbandroid: Android is not running (rbandroid start)");
        return 3;
    }
    match ctl_call(p, &req, Duration::from_secs(300)) {
        Ok((rc, out)) => {
            print_lines(&out);
            rc
        }
        Err(e) => {
            eprintln!("rbandroid: {e}");
            4
        }
    }
}

/// The compositor's rotation of the phone (`$XDG_RUNTIME_DIR/rubisco-rotation`): degrees clockwise, 0 when unknown.
pub fn held_rotation() -> i32 {
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_default();
    fs::read_to_string(rt.join("rubisco-rotation")).ok().and_then(|s| s.trim().parse::<i32>().ok()).map(|d| d.rem_euclid(360)).unwrap_or(0)
}

/// Whether `path` is the program of the user's image (used by tests).
pub fn exists(p: &Path) -> bool {
    p.exists()
}

// ---------------------------------------------------------------------------------------------------------------
// the verbs
// ---------------------------------------------------------------------------------------------------------------

/// The verbs of this module: `Some(exit status)`, or `None` when `args` is one of `rbam`'s (launch, close, rotation, open, vpn...).
pub fn run(args: &[String]) -> Option<i32> {
    let p = Paths::from_env();
    let rest = &args[1.min(args.len())..];
    Some(match args.first().map(String::as_str)? {
        "start" if rest.is_empty() || rest == ["--no-wait"] => cmd_start(&p, rest),
        "stop" if rest.is_empty() => cmd_stop(),
        "status" => cmd_status(&p, rest),
        "install" => cmd_install(&p, rest),
        "remove" | "uninstall" => cmd_remove(&p, rest),
        "installed" => cmd_installed(&p, rest),
        "list" => cmd_list(&p, rest),
        "packages" => cmd_packages(&p, rest),
        "shell" => cmd_shell(&p, rest),
        "idle" => cmd_idle(&p, rest),
        "focus" => cmd_focus(),
        "app-info" => cmd_app_info(&p, rest),
        "google" => cmd_google(&p, rest),
        "roles" => cmd_roles(&p, rest),
        "cleanup-waydroid" => cmd_cleanup_waydroid(&p, rest),
        "migrate-from-waydroid" => crate::migrate::run(&p, rest),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_parsed() {
        assert_eq!(parse_reply("o a b\no c\nrc 3\n").unwrap(), (3, vec!["a b".into(), "c".into()]));
        assert!(parse_reply("o a\n").is_err());
        assert_eq!(parse_reply("rc 0\n").unwrap(), (0, vec![]));
    }

    #[test]
    fn usage_json() {
        assert_eq!(focus_of("{\"tasks\":1,\"focus\":\"org.fdroid.fdroid\"}"), "org.fdroid.fdroid");
        assert_eq!(focus_of("{}"), "");
        let u = Usage::parse("{\"tasks\":2,\"foreground_services\":0,\"vpn\":false}").unwrap();
        assert_eq!(u, Usage { tasks: 2, foreground_services: 0, vpn: false });
        assert!(u.busy());
        assert!(!Usage::parse("{\"tasks\":0,\"foreground_services\":0,\"vpn\":false}").unwrap().busy());
        assert!(Usage::parse("{\"tasks\":0,\"foreground_services\":0,\"vpn\":true}").unwrap().busy());
        assert!(Usage::parse("{\"tasks\":0}").is_none());
    }

    #[test]
    fn sizes_of_du() {
        let m = parse_sizes(&["120\tdata/org.a.b".into(), "4\tapp/~~x==/org.a.b-y==".into(), "10\tapp/~~z==/org.c.d-w==".into(), "garbage".into()]);
        assert_eq!(m["org.a.b"], (4 * 1024, 120 * 1024));
        assert_eq!(m["org.c.d"], (10 * 1024, 0));
        assert_eq!(jesc("a\"b\\c\n"), "a\\\"b\\\\c ");
    }

    #[test]
    fn google_settings() {
        assert_eq!(parse_google(""), ("microg".into(), "fakestore".into()));
        assert_eq!(parse_google("{\"mode\":\"none\"}"), ("none".into(), "none".into()));
        assert_eq!(parse_google("{\"mode\":\"microg\",\"store\":\"none\"}"), ("microg".into(), "none".into()));
        assert_eq!(google_file("own", "x").unwrap(), "{\"mode\":\"image\"}");
        assert_eq!(google_file("microg", "fakestore").unwrap(), "{\"mode\":\"microg\",\"store\":\"fakestore\"}");
        assert!(google_file("microg", "evil").is_err() && google_file("play", "none").is_err());
    }

    #[test]
    fn the_idle_clock() {
        let idle = Some(Usage::default());
        let busy = Some(Usage { tasks: 1, ..Default::default() });
        let fg = Some(Usage { foreground_services: 1, ..Default::default() });
        // not running, or not ready: nothing to time
        assert_eq!(idle_verdict(false, idle, Some(0.0), 9999.0, 10.0), IdleVerdict::Reset);
        assert_eq!(idle_verdict(true, None, Some(0.0), 9999.0, 10.0), IdleVerdict::Reset);
        // a window or a foreground service resets the clock
        assert_eq!(idle_verdict(true, busy, Some(0.0), 9999.0, 10.0), IdleVerdict::Reset);
        assert_eq!(idle_verdict(true, fg, Some(0.0), 9999.0, 10.0), IdleVerdict::Reset);
        // first idle observation starts it; 10 minutes later it stops
        assert_eq!(idle_verdict(true, idle, None, 100.0, 10.0), IdleVerdict::Start);
        assert_eq!(idle_verdict(true, idle, Some(100.0), 100.0 + 599.0, 10.0), IdleVerdict::Wait);
        assert_eq!(idle_verdict(true, idle, Some(100.0), 100.0 + 600.0, 10.0), IdleVerdict::Stop);
    }

    #[test]
    fn staging_names_and_reasons() {
        assert_eq!(safe_name("My App (1).apk"), "My_App__1_.apk");
        assert_eq!(safe_name("../../x"), "_.._x");
        assert_eq!(safe_name("---"), "app");
        assert_eq!(explain("status=1 legacy=-25 package=a.b session=3 message=Failure [INSTALL_FAILED_VERSION_DOWNGRADE: x]"), "INSTALL_FAILED_VERSION_DOWNGRADE: x");
        assert_eq!(explain("status=7 message=Blocked"), "Blocked");
        assert_eq!(explain(""), "Android didn't say why.");
        assert!(valid_package("org.fdroid.fdroid") && !valid_package("nodot") && !valid_package("a b.c") && !valid_package("a.b/../c"));
    }

    #[test]
    fn ctl_call_talks_to_a_server_and_parses_the_reply() {
        use std::io::BufRead;
        let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp")).join(format!("rbhc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&rt);
        fs::create_dir_all(&rt).unwrap();
        let sock = rt.join("ctl.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(c.try_clone().unwrap()).read_line(&mut line).unwrap();
            c.write_all(format!("o you said {}\nrc 7\n", line.trim()).as_bytes()).unwrap();
        });
        let p = Paths { base: rt.clone(), run: rt.clone(), ctl: sock, data: rt.clone(), apks: rt.clone(), xdg: rt.clone(), cli: rt.clone() };
        assert_eq!(ctl_call(&p, "info a.b", Duration::from_secs(5)).unwrap(), (7, vec!["you said info a.b".to_string()]));
        t.join().unwrap();
        // nobody listens any more: not running
        assert!(ctl_call(&p, "ping", Duration::from_secs(1)).is_err());
        assert!(!ctl_up(&p));
        let _ = fs::remove_dir_all(&rt);
    }

    #[test]
    fn paths_follow_the_environment() {
        // not set: the XDG defaults (the unit sets RBNG_*; the shell's session sets HOME and XDG_RUNTIME_DIR)
        let p = Paths::from_env();
        assert!(p.ctl.ends_with("out/ctl.sock"));
        assert!(p.entry("a.b").ends_with("applications/waydroid.a.b.desktop"));
    }
}
