//! Stage 8, desk mode (`--desk`, `RB_STAGE8_DESK=1 tools/android/boot/run-stage.sh 8`): the desktop bridges seen from an Android app
//! (docs/core/desktop-bridges.md): clipboard <-> Linux, open with / share to Linux handlers, media sessions as MPRIS players, the Linux
//! home in the document provider. The Linux side is played with plain files and a private `dbus-daemon`; nothing of the real desktop is touched.
//!
//! A child module of `stage8` (it uses its private `Tape`, `results` and friends).

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;

pub(super) const DESK: &str = "/out/desk";
const BUS: &str = "unix:path=/out/desk/bus";
const PLAYER: &str = "org.mpris.MediaPlayer2.rbandroid.com_rubisco_test_suite";

fn w(path: impl AsRef<Path>, data: impl AsRef<[u8]>) {
    if let Some(d) = path.as_ref().parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(path, data);
}

fn open_dirs(p: &str) {
    let _ = std::fs::create_dir_all(p);
    let _ = crate::sys::chmod(Path::new(p), 0o777);
}

/// A valid 1x1 PNG (a red pixel): 67 bytes.
pub(super) const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde,
    0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// Before rbserver starts: the directories, the fake desktop entries, the files the Linux side shares, the private session bus. Returns the
/// environment rbserver gets (the bridges read everything from the environment).
pub(crate) fn rbserver_env() -> Vec<(String, String)> {
    for d in [DESK, "/out/desk/clip", "/out/desk/clip/in", "/out/desk/clip/out", "/out/desk/launch", "/out/desk/share", "/out/desk/share/applications", "/out/desk/files", "/out/desk/files/docs", "/out/desk/roles", "/out/desk/none"] {
        open_dirs(d);
    }
    for (file, name, exec, mime) in [
        ("fake-browser.desktop", "Fake Browser", "/bin/true %u", "text/html;x-scheme-handler/http;x-scheme-handler/https;"),
        ("fake-notes.desktop", "Fake Notes", "/bin/true %f", "text/plain;"),
        ("fake-mail.desktop", "Fake Mail", "/bin/true %u", "x-scheme-handler/mailto;"),
        ("fake-viewer.desktop", "Fake Viewer", "/bin/true %F", "image/png;image/jpeg;"),
    ] {
        w(format!("/out/desk/share/applications/{file}"), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\nMimeType={mime}\n"));
    }
    w("/out/desk/files/docs/hello.txt", "hello from the Linux home");
    // `browser = none`: no default browser, so a link opens the chooser (with `browser = linux` the desktop's default browser takes it at once: pm_bridge.rs)
    w("/out/desk/roles/roles.conf", "browser = none\ngallery = none\n");
    // a private session bus, when the sandbox has a dbus-daemon (the native runner shares the host's /usr; the VM has none: MPRIS is then skipped)
    let dbus = ["/usr/bin/dbus-daemon", "/bin/dbus-daemon"].iter().find(|p| Path::new(p).exists());
    if let Some(d) = dbus {
        w(
            "/out/desk/bus.conf",
            format!("<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type><listen>{BUS}</listen><auth>EXTERNAL</auth><policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>\n"),
        );
        let _ = std::fs::remove_file("/out/desk/bus");
        // as uid 1000, like rbserver (a bus accepts the uid it runs as): the probe runs as 1000 too
        // not `--fork`: the child stays ours and its stderr (the daemon's complaints) goes to the log
        let r = std::process::Command::new(d).arg("--config-file=/out/desk/bus.conf").arg("--nofork").uid(1000).gid(1000).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::inherit()).spawn();
        match r {
            Ok(child) => {
                for _ in 0..50 {
                    if Path::new("/out/desk/bus").exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = crate::sys::chmod(Path::new("/out/desk/bus"), 0o777);
                eprintln!("rbinit: desk: private session bus {BUS} (pid {})", child.id());
                std::mem::forget(child);
            }
            Err(e) => eprintln!("rbinit: desk: dbus-daemon did not start: {e}"),
        }
    }
    let mut v = vec![
        ("RB_CLIP_FAKE_DIR".to_string(), "/out/desk/clip".to_string()),
        ("RB_LINUX_LAUNCH_DIR".into(), "/out/desk/launch".into()),
        ("RB_LINUX_RESCAN_SECS".into(), "3600".into()),
        ("XDG_DATA_DIRS".into(), "/out/desk/share".into()),
        ("XDG_DATA_HOME".into(), "/out/desk/none".into()),
        ("XDG_CURRENT_DESKTOP".into(), "Rubisco".into()),
        ("LC_MESSAGES".into(), "en".into()),
        ("RB_FILES_ROOTS".into(), "documents=/out/desk/files/docs:rw".into()),
        ("RB_ROLES_DIR".into(), "/out/desk/roles".into()),
    ];
    if Path::new("/out/desk/bus").exists() {
        v.push(("RB_DESK_BUS".into(), BUS.into()));
    }
    v
}

fn read(p: &str) -> Option<Vec<u8>> {
    std::fs::read(p).ok()
}

fn wait_file(p: &str, secs: u64, ok: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let t = Instant::now();
    loop {
        if let Some(b) = read(p).filter(|b| ok(b)) {
            return Some(b);
        }
        if t.elapsed() > Duration::from_secs(secs) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn gone(p: &str, secs: u64) -> bool {
    let t = Instant::now();
    while Path::new(p).exists() {
        if t.elapsed() > Duration::from_secs(secs) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn set_linux_selection(files: &[(&str, &[u8])], seq: u64) {
    let _ = std::fs::remove_dir_all("/out/desk/clip/in");
    open_dirs("/out/desk/clip/in");
    for (n, b) in files {
        w(format!("/out/desk/clip/in/{n}"), b);
    }
    w("/out/desk/clip/in/seq", seq.to_string());
}

fn probe(o: &Opts, args: &[&str]) -> Option<(i32, String)> {
    let p = o.rbdesk_probe.as_ref()?;
    let mut a: Vec<&str> = vec!["--bus", BUS];
    a.extend_from_slice(args);
    let out = std::process::Command::new(p).args(&a).uid(1000).gid(1000).output().ok()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    eprintln!("  probe {}: rc {} {}", args.join(" "), out.status.code().unwrap_or(-1), text.trim().lines().take(6).collect::<Vec<_>>().join(" | "));
    Some((out.status.code().unwrap_or(-1), text))
}

pub(super) fn drive(o: &Opts, env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks, uid: i64) {
    let _ = uid;
    let start = |step: &str, arg: Option<&str>, extra: &[&str]| -> usize {
        let m = tape.len();
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "desk", "--es", "desk", step];
        if let Some(x) = arg {
            a.extend_from_slice(&["--es", "arg", x]);
        }
        a.extend_from_slice(extra);
        let (rc, out) = as_shell(env, &a);
        eprintln!("  start desk {step}: rc {rc} {}", out.trim());
        m
    };
    let result = |m: usize, name: &str, secs: u64| -> Option<(bool, String)> {
        let e = tape.wait(m, &format!("RESULT {name} "), secs)?;
        let rest = e.msg.strip_prefix(&format!("RESULT {name} "))?;
        Some((rest.starts_with("PASS"), rest.to_string()))
    };
    let done = |m: usize, step: &str| {
        let _ = tape.wait(m, &format!("DONE desk {step}"), 40);
    };
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", SUITE, "android.permission.POST_NOTIFICATIONS"]);
    eprintln!("desk: grant rc {rc}");
    // bring the suite activity up (it keeps the window focus: clipboard reads are for the focused app)
    let m0 = tape.len();
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "prefs"]);
    c.check(rc == 0 && tape.wait(m0, "MainActivity.onWindowFocusChanged true", 60).is_some(), "the suite activity is up and has the window focus");

    let (rbfiles_ok, _) = {
        let (rc, info) = as_shell(env, &[o.rbpm_install.as_ref().unwrap().to_str().unwrap(), "--device", "/dev/binder", "info", "com.rubisco.files"]);
        (rc == 0 && info.contains("com.rubisco.files") && !info.contains("not installed"), info)
    };
    c.check(rbfiles_ok, "com.rubisco.files (the DocumentsProvider of the Linux home) is installed");
    c.check(Path::new("/data/misc/rbfiles/rbfiles.sock").exists() || env.host("/data/misc/rbfiles/rbfiles.sock").exists(), "rbserver serves the rbfiles daemon socket");

    eprintln!("\n=== DESK 1: clipboard, Android -> Linux");
    let m = start("clip_set", None, &[]);
    let r = result(m, "desk.clip.set", 40);
    c.check(r.as_ref().is_some_and(|r| r.0), &format!("an app set a text + html clip: {:?}", r.map(|r| r.1)));
    done(m, "clip_set");
    let t = wait_file("/out/desk/clip/out/text_plain", 15, |b| !b.is_empty());
    c.check(t.as_deref() == Some(b"Android says hello"), &format!("the clip was published to the Linux selection as text/plain: {:?}", t.map(|b| String::from_utf8_lossy(&b).to_string())));
    c.check(read("/out/desk/clip/out/text_plain;charset=utf-8").as_deref() == Some(b"Android says hello") && read("/out/desk/clip/out/UTF8_STRING").is_some(), "also as text/plain;charset=utf-8 and UTF8_STRING");
    c.check(read("/out/desk/clip/out/text_html").is_some_and(|b| String::from_utf8_lossy(&b).contains("<b>Android</b>")), "the html text became text/html");
    let m = start("clip_sensitive", None, &[]);
    let r = result(m, "desk.clip.sensitive_set", 40);
    c.check(r.as_ref().is_some_and(|r| r.0), &format!("a sensitive clip (EXTRA_IS_SENSITIVE) was set: {:?}", r.map(|r| r.1)));
    done(m, "clip_sensitive");
    c.check(gone("/out/desk/clip/out/text_plain", 10), "the sensitive clip replaced the published one: the old text is no longer pasteable on Linux");
    let leaked = std::fs::read_dir("/out/desk/clip/out").map(|rd| rd.flatten().any(|e| std::fs::read(e.path()).is_ok_and(|b| String::from_utf8_lossy(&b).contains("hunter2")))).unwrap_or(false);
    c.check(!leaked, "the password never reached the Linux side");

    eprintln!("\n=== DESK 2: clipboard, Linux -> Android (text, a picture through the files provider, a file of the Linux home)");
    let m = start("clip_wait_text", Some("hello from linux"), &[]);
    std::thread::sleep(Duration::from_millis(1500));
    set_linux_selection(&[("text_plain;charset=utf-8", b"hello from linux"), ("text_html", b"<i>hello from linux</i>")], 1);
    let r = result(m, "desk.clip.from_linux_text", 40);
    c.check(r.as_ref().is_some_and(|r| r.0), &format!("a copy on Linux became the Android clip (read by the focused app): {:?}", r.map(|r| r.1)));
    done(m, "clip_wait_text");

    let m = start("clip_wait_uri", None, &[]);
    std::thread::sleep(Duration::from_millis(1500));
    set_linux_selection(&[("image_png", PNG)], 2);
    let r = result(m, "desk.clip.from_linux_uri", 40);
    c.check(r.as_ref().is_some_and(|r| r.0 && r.1.contains(&format!("bytes={}", PNG.len())) && r.1.contains("hex=89504e47") && r.1.contains("type=image/png")), &format!("a picture copied on Linux was read by the app through content://com.rubisco.files.clip (grant + provider + daemon): {:?}", r.map(|r| r.1)));
    done(m, "clip_wait_uri");

    let m = start("clip_wait_uri", None, &[]);
    std::thread::sleep(Duration::from_millis(1500));
    set_linux_selection(&[("text_uri-list", b"file:///out/desk/files/docs/hello.txt\r\n")], 3);
    let r = result(m, "desk.clip.from_linux_uri", 40);
    let want = "hello from the Linux home".len();
    c.check(r.as_ref().is_some_and(|r| r.0 && r.1.contains(&format!("bytes={want}")) && r.1.contains("com.rubisco.files.documents")), &format!("a file copied on Linux was opened by the app through the document provider: {:?}", r.map(|r| r.1)));
    done(m, "clip_wait_uri");

    eprintln!("\n=== DESK 3: open with / share: the Linux handlers are activities of com.rubisco.linuxbridge");
    let m = start("share_query", None, &[]);
    done(m, "share_query");
    for n in ["desk.share.query_view", "desk.share.query_send", "desk.share.query_mailto", "desk.share.package"] {
        let r = result(m, n, 5);
        c.check(r.as_ref().is_some_and(|r| r.0), &format!("{n}: {:?}", r.map(|r| r.1)));
    }
    let n_launch = || std::fs::read_dir("/out/desk/launch").map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".launch")).count()).unwrap_or(0);
    let before = n_launch();
    let m = start("share_open", Some("Fake Browser"), &[]);
    done(m, "share_open");
    let l = wait_file(&format!("/out/desk/launch/{}.launch", before + 1), 15, |b| !b.is_empty());
    let l = l.map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
    c.check(l.contains("handler=fake-browser.desktop") && l.contains("uri=https://example.org/from-android?q=1"), &format!("an Android VIEW https to the Linux handler became a Linux launch: {l:?}"));
    let m = start("share_text", Some("Fake Notes"), &["--es", "text", "shared from Android"]);
    done(m, "share_text");
    let l = wait_file(&format!("/out/desk/launch/{}.launch", before + 2), 15, |b| !b.is_empty());
    let l = l.map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
    c.check(l.contains("handler=fake-notes.desktop") && l.contains("text=shared from Android") && l.contains("subject=A subject"), &format!("an Android SEND of text to a Linux handler: {l:?}"));
    // the framework's chooser lists the Linux handlers
    let rbm = svc::captured("rbserver").len();
    let m = start("share_chooser", None, &[]);
    let ui = wait_rbserver(rbm, "ResolverActivity -> Resumed", 40);
    c.check(ui.is_some(), "an implicit https link opens the framework's chooser with the Linux handlers in it");
    if ui.is_some() {
        std::thread::sleep(Duration::from_secs(3));
        shot(env, "desk-chooser");
        let (fl, _ft, fr, fb) = input_window_frame(rbm, "android/com.android.int").unwrap_or((0, 0, 1080, 2340));
        let (x, y1, y2) = ((fl + fr) / 2 - 24, fb - 393, fb - 89);
        let n0 = n_launch();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y1.to_string()]);
        std::thread::sleep(Duration::from_millis(1200));
        shot(env, "desk-chooser-selected");
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &(fl + 738).to_string(), &y2.to_string()]);
        let l = wait_file(&format!("/out/desk/launch/{}.launch", n0 + 1), 20, |b| !b.is_empty()).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default();
        c.check(l.contains("uri=https://example.org/chooser"), &format!("a choice in the chooser launched that Linux handler: {l:?}"));
    }
    let _ = m;

    eprintln!("\n=== DESK 4: media sessions are MPRIS players");
    // can the probe reach the private bus at all? (a rootless sandbox's dbus-daemon may refuse every client: SELinux context lookups in a user
    // namespace; MPRIS itself is verified on the host against a real dbus-daemon: crates/rbdesk/tests/dbus_bridges.rs)
    let bus_ok = o.rbdesk_probe.is_some() && Path::new("/out/desk/bus").exists() && probe(o, &["mpris", "list"]).is_some_and(|r| r.0 == 0);
    if !bus_ok {
        c.limit(false, "media sessions on the MPRIS bus", "no usable private session bus in this rig (the VM has no dbus-daemon; a rootless sandbox's may refuse clients: see `rbinit: desk:` lines); verified on the host by crates/rbdesk/tests/dbus_bridges.rs");
    } else {
        let m = start("media_start", None, &[]);
        let r = result(m, "desk.media.session_active", 40);
        c.check(r.as_ref().is_some_and(|r| r.0), &format!("an app published an active MediaSession: {:?}", r.map(|r| r.1)));
        done(m, "media_start");
        let t = Instant::now();
        let listed = loop {
            let l = probe(o, &["mpris", "list"]).map(|r| r.1).unwrap_or_default();
            if l.contains(PLAYER) || t.elapsed() > Duration::from_secs(15) {
                break l;
            }
            std::thread::sleep(Duration::from_millis(300));
        };
        c.check(listed.contains(PLAYER), &format!("the session is {PLAYER} on the session bus: {}", listed.trim()));
        let g = |p: &str| probe(o, &["mpris", "get", PLAYER, p]).map(|r| r.1).unwrap_or_default();
        c.check(g("PlaybackStatus").contains("PlaybackStatus=Playing"), "PlaybackStatus is Playing");
        let md = g("Metadata");
        c.check(md.contains("xesam:title=Desk Song") && md.contains("xesam:artist=Desk Artist") && md.contains("mpris:length=200000000"), &format!("Metadata carries title, artist and length: {}", md.replace('\n', " ")));
        c.check(g("Identity").contains("Identity="), "Identity is the app's label");
        let pos: i64 = g("Position").trim().trim_start_matches("Position=").parse().unwrap_or(-1);
        c.check(pos >= 5_000_000, &format!("Position is extrapolated from the state's update time ({pos} us)"));
        c.check(g("CanGoNext").contains("true") && g("CanSeek").contains("true"), "CanGoNext / CanSeek follow the session's actions");
        // commands reach the app's MediaSession.Callback
        for (method, arg, expect) in [("Pause", None, "MEDIA onPause"), ("Play", None, "MEDIA onPlay"), ("Next", None, "MEDIA onSkipToNext"), ("Previous", None, "MEDIA onSkipToPrevious"), ("Seek", Some("30000000"), "MEDIA onSeekTo")] {
            let mm = tape.len();
            let mut a = vec!["mpris", "call", PLAYER, method];
            if let Some(x) = arg {
                a.push(x);
            }
            let r = probe(o, &a);
            let got = tape.wait(mm, expect, 10);
            c.check(r.is_some_and(|r| r.0 == 0) && got.is_some(), &format!("MPRIS {method} reached the app's MediaSession.Callback: {:?}", got.map(|e| e.msg)));
        }
        let m = start("media_state", Some("paused"), &[]);
        done(m, "media_state");
        let t = Instant::now();
        let mut st = String::new();
        while t.elapsed() < Duration::from_secs(10) {
            st = g("PlaybackStatus");
            if st.contains("Paused") {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        c.check(st.contains("PlaybackStatus=Paused") && g("Metadata").contains("xesam:title=Second Song"), "a new PlaybackState and MediaMetadata of the app are on the bus");
        let m = start("media_stop", None, &[]);
        done(m, "media_stop");
        let t = Instant::now();
        let mut still = true;
        while t.elapsed() < Duration::from_secs(10) && still {
            still = probe(o, &["mpris", "list"]).map(|r| r.1.contains(PLAYER)).unwrap_or(false);
            std::thread::sleep(Duration::from_millis(300));
        }
        c.check(!still, "a released MediaSession leaves the bus");
    }

    // keep the picture of the final state for the report
    shot(env, "desk-final");
    let mut f = std::fs::File::create("/out/desk/done").ok();
    if let Some(f) = f.as_mut() {
        let _ = writeln!(f, "failed checks: {}", c.bad);
    }
}
