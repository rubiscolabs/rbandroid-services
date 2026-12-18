//! Stage 8: real third-party-style APKs on the whole stack (docs/SYSTEM.md section 8).
//!
//! `run-stage.sh 8` builds two pure-Java apps with the SDK tools (`tools/android/boot/{suite,peer}-apk`) and hands their guest paths
//! to `--install-apk`. This module then acts as the shell (uid 2000), exactly like stage 5/6/7:
//!
//! 1. installs them through `IPackageInstaller` (`rbpm-install`: session, signature + manifest parse, real `dex2oat64` through rbinstalld),
//! 2. starts the suite app's activity with `rbtest am start` (zygote fork, bindApplication, LaunchActivityItem, ResumeActivityItem),
//! 3. reads what the app reports (`RbSuite: RESULT <check> PASS|FAIL <detail>` in the Android log, and files/results.txt in its data dir),
//! 4. drives the UI with the shell's input service (a tap on a ListView row, text into an EditText, Enter, Back),
//! 5. kills and restarts the process (SharedPreferences/SQLite persistence), runs `startActivityForResult` into the second app.
//!
//! Third-party APKs from the host (`--ext-apk`, packages in `--app`) are installed the same way and then launched by stage 7's driver.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::android_fs::AndroidEnv;
use crate::boot::Opts;
use crate::logd::Entry;
use crate::stage5::{as_shell, as_shell_for, dump_rbserver, Checks};
use crate::svc::{self, Reaper};

#[path = "stage8_desk.rs"]
mod desk;

/// The environment of rbserver in desk mode (`--desk`): the directories and fake desktop entries of the Linux side, created now (docs/core/desktop-bridges.md).
pub(crate) fn desk_env() -> Vec<(String, String)> {
    desk::rbserver_env()
}

const SUITE: &str = "com.rubisco.test.suite";
const PEER: &str = "com.rubisco.test.peer";

/// Every log entry from now on, in order, with stable indexes (the logd ring forgets).
struct Tape(Arc<Mutex<Vec<Entry>>>);

impl Tape {
    fn new(env: &AndroidEnv) -> Tape {
        let v: Arc<Mutex<Vec<Entry>>> = Default::default();
        let w = v.clone();
        env.logd.add_sink(move |e| w.lock().unwrap().push(e.clone()));
        Tape(v)
    }
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn after(&self, from: usize) -> Vec<Entry> {
        self.0.lock().unwrap().iter().skip(from).cloned().collect()
    }
    /// First entry after `from` whose message contains `needle` (tag filter optional).
    fn wait(&self, from: usize, needle: &str, secs: u64) -> Option<Entry> {
        let t = Instant::now();
        loop {
            if let Some(e) = self.0.lock().unwrap().iter().skip(from).find(|e| e.msg.contains(needle)) {
                return Some(e.clone());
            }
            if t.elapsed() > Duration::from_secs(secs) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn field(l: &str, key: &str) -> Option<i64> {
    let i = l.find(key)? + key.len();
    l[i..].split(|c: char| !c.is_ascii_digit() && c != '-').next()?.parse().ok()
}

/// The checks the suite app must report from `steps=core`, in its order.
const CORE_CHECKS: &[&str] = &[
    "prefs.write",
    "prefs.apply",
    "sqlite.insert_query",
    "sqlite.update_delete",
    "sqlite.file",
    "sqlite.constraint",
    "provider.insert_query",
    "provider.update",
    "provider.type",
    "provider.observer",
    "broadcast.dynamic",
    "broadcast.ordered",
    "broadcast.manifest_implicit",
    "service.bind",
    "service.messenger",
    "service.other_process",
    "service.foreground_notification",
    "service.notification_removed",
    "job.schedule",
    "job.executes",
    "shm.create_map",
    "settings.read",
];

/// What the zygote does to give an app its storage (`UnmountStorageOnInit` + `MountEmulatedStorage`), done by hand as root in a private
/// mount namespace of the Android root, printed with the propagation of the mounts involved. A failure here is what makes EVERY app
/// start abort ("Failed to mount /mnt/user/0 to /storage").
fn storage_selftest(env: &AndroidEnv) {
    eprintln!("\n=== STORAGE SELFTEST (zygote's MountEmulatedStorage by hand)");
    let sh = "/system/bin/sh";
    for (label, script) in [
        ("mountinfo", "grep -E ' /mnt | /mnt/user/0| /mnt/user/0/emulated/0| /storage| /storage/emulated/0| /data ' /proc/self/mountinfo"),
        ("rbind", "unshare -m sh -c 'mount --make-rslave / ; umount -l /storage ; mount -o rbind /mnt/user/0 /storage ; echo rbind rc=$? ; ls /storage /storage/emulated/0 | head -20'"),
        ("bind", "unshare -m sh -c 'mount --make-rslave / ; umount -l /storage ; mount -o bind /mnt/user/0 /storage ; echo bind rc=$? ; ls /storage'"),
        ("bind-no-detach", "unshare -m sh -c 'mount --make-rslave / ; mount -o rbind /mnt/user/0 /storage ; echo rbind-no-umount rc=$?'"),
        ("pass-through", "unshare -m sh -c 'mount --make-rslave / ; umount -l /storage ; mount -o rbind /mnt/pass_through/0 /storage ; echo pass-through rc=$? ; ls /storage/emulated/0 | head'"),
    ] {
        match svc::run_in_root(&env.cfg.root, &[sh, "-c", script], &env.env, 0, 0, &[]) {
            Ok((rc, out)) => eprintln!("  [{label}] rc {rc}\n{}", out.lines().map(|l| format!("      {l}")).collect::<Vec<_>>().join("\n")),
            Err(e) => eprintln!("  [{label}] {e}"),
        }
    }
}

/// The same with the raw syscalls, in a forked child that joins the Android namespace like every Android process (`enter_root`) and
/// reports each errno together with the mount table it sees.
pub fn selftest_syscalls(root: &std::path::Path) {
    for pre_ops in [false] {
        selftest_child(root, pre_ops);
    }
}

fn selftest_child(root: &std::path::Path, pre_ops: bool) {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    let mut fds = [0i32; 2];
    // SAFETY: plain pipe; the child only uses raw syscalls and write(2) on prepared buffers before _exit.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        let pid = libc::fork();
        if pid == 0 {
            let say = |s: &str| {
                libc::write(fds[1], s.as_ptr().cast(), s.len());
            };
            if svc::enter_root(root).is_err() {
                say("enter_root failed\n");
                libc::_exit(1);
            }
            let err = || std::io::Error::last_os_error().to_string();
            let mut step = |name: &str, rc: i32| say(&format!("{name}: rc {rc} {}\n", if rc != 0 { err() } else { String::new() }));
            let head = |label: &str| {
                let t = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                say(&format!("  {label}: {} mountinfo lines, ns {:?}\n", t.lines().count(), std::fs::read_link("/proc/self/ns/mnt").ok()));
            };
            head("after enter_root");
            if pre_ops {
                step("(before unshare) mount(/system, /mnt/obb, MS_BIND)", libc::mount(c"/system".as_ptr(), c"/mnt/obb".as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()));
                step("(before unshare) umount2(/mnt/obb, MNT_DETACH)", libc::umount2(c"/mnt/obb".as_ptr(), libc::MNT_DETACH));
            }
            step("unshare(NEWNS)", libc::unshare(libc::CLONE_NEWNS));
            head("after unshare");
            step("mount(rootfs, /, MS_SLAVE|MS_REC)", libc::mount(c"rootfs".as_ptr(), c"/".as_ptr(), std::ptr::null(), libc::MS_SLAVE | libc::MS_REC, std::ptr::null()));
            step("umount2(/storage, MNT_DETACH)", libc::umount2(c"/storage".as_ptr(), libc::MNT_DETACH));
            step("mount(/mnt/user/0, /storage, MS_BIND|MS_REC)", libc::mount(c"/mnt/user/0".as_ptr(), c"/storage".as_ptr(), std::ptr::null(), libc::MS_BIND | libc::MS_REC, std::ptr::null()));
            libc::_exit(0);
        }
        libc::close(fds[1]);
        let mut out = String::new();
        let _ = std::fs::File::from_raw_fd(fds[0]).read_to_string(&mut out);
        let mut st = 0;
        libc::waitpid(pid, &mut st, 0);
        eprintln!("  [raw syscalls in the Android namespace, pre_ops={pre_ops}]\n{}", out.lines().map(|l| format!("      {l}")).collect::<Vec<_>>().join("\n"));
    }
}

/// What the suite app's `steps=storage` reports.
const STORAGE_CHECKS: &[&str] = &[
    "storage.volume",
    "storage.app_dirs",
    "storage.android_dir_protected",
    "storage.public_dir",
    "storage.mediastore_insert",
    "storage.stats",
    "storage.manage_state",
];

/// 8.9 External storage as an app uses it (docs/SYSTEM.md 8.9): the volumes of `IStorageManager`, the app's own `Android/data`
/// directories made by `mkdirs`, a public directory, a MediaStore insert through the REAL MediaProvider, `StorageStatsManager`; once as
/// an ordinary app, then after the user's "all files access" toggle (`OP_MANAGE_EXTERNAL_STORAGE`, app-op 92) and a restart: the process
/// must then be started with the `external_storage` gid (1077) and `Environment.isExternalStorageManager()` must be true.
fn drive_storage(env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks, _rb0: usize, uid: i64) {
    eprintln!("\n=== STAGE 8.9: external storage ({SUITE}): ordinary app, then with MANAGE_EXTERNAL_STORAGE");
    let uid_s = uid.to_string();
    let run = |label: &str, c: &mut Checks| -> String {
        let m = tape.len();
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "storage"]);
        c.check(rc == 0, &format!("start the storage step ({label}): {}", out.trim()));
        let done = tape.wait(m, "DONE storage", 90);
        c.check(done.is_some(), &format!("the storage step finished ({label})"));
        std::thread::sleep(Duration::from_millis(500));
        results(tape, m, STORAGE_CHECKS, c);
        tape.after(m).iter().find(|e| e.msg.contains("RESULT storage.manage_state")).map(|e| e.msg.clone()).unwrap_or_default()
    };
    // the data disk keeps app-ops: default mode first, and a fresh process
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "appops", "set-mode", "92", &uid_s, SUITE, "3"]);
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    std::thread::sleep(Duration::from_secs(2));
    let plain = run("ordinary app", c);
    c.check(plain.contains("manager=false") && !plain.contains(" 1077") && !plain.contains("[1077"), &format!("without all-files access: not a storage manager, no external_storage gid: {plain}"));
    shot(env, "suite-storage");
    // the user's toggle: allowed (AppOpsService.setMode), the process is killed by StorageManagerService on denial only; restart it ourselves
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "appops", "set-mode", "92", &uid_s, SUITE, "0"]);
    c.check(rc == 0, &format!("appops set-mode MANAGE_EXTERNAL_STORAGE allow: {}", out.trim()));
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    std::thread::sleep(Duration::from_secs(2));
    let full = run("with MANAGE_EXTERNAL_STORAGE", c);
    c.check(full.contains("manager=true") && (full.contains(" 1077") || full.contains("[1077") || full.contains("1077 ") || full.contains("1077]")), &format!("with all-files access: Environment.isExternalStorageManager() and the external_storage gid (1077): {full}"));
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "appops", "set-mode", "92", &uid_s, SUITE, "3"]);
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    std::thread::sleep(Duration::from_secs(1));
}

/// What the suite app's `steps=webview` reports (`https` only with the network).
const WEBVIEW_CHECKS: &[&str] = &["webview.create", "webview.package", "webview.renderer", "webview.evaluate", "webview.js_to_java"];

/// 8.10 WebView (docs/SYSTEM.md section 15): a WebView of the REAL provider (the image's Trichrome WebView) in an ordinary app: the update
/// service answers `waitForAndGetProvider`, the app loads the provider's code and native library with the shared RELRO, the renderer is an
/// isolated process of the WebView zygote, JavaScript runs and calls back into Java, and with a network a real https page loads.
fn drive_webview(o: &Opts, env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks) {
    eprintln!("\n=== STAGE 8.10: WebView ({SUITE}): data page, JavaScript, renderer{}", if o.net { ", https://example.com" } else { "" });
    let m = tape.len();
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    std::thread::sleep(Duration::from_secs(1));
    let mut args = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "webview"];
    if o.net {
        args.extend(["--ez", "net", "true"]);
    }
    let (rc, out) = as_shell(env, &args);
    c.check(rc == 0, &format!("start the webview step: {}", out.trim()));
    let done = tape.wait(m, "DONE webview", 150);
    c.check(done.is_some(), "the webview step finished");
    std::thread::sleep(Duration::from_millis(500));
    shot(env, "suite-webview");
    let mut expect: Vec<&str> = WEBVIEW_CHECKS.to_vec();
    if o.net {
        expect.push("webview.https");
    }
    results(tape, m, &expect, c);
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
}

/// Print the app's RESULT lines after `from` and count them into `c`; names in `expect` that were never reported are failures.
fn results(tape: &Tape, from: usize, expect: &[&str], c: &mut Checks) {
    let rs: Vec<(String, bool, String)> = tape
        .after(from)
        .iter()
        .filter(|e| e.tag == "RbSuite" || e.tag == "RbPeer")
        .filter_map(|e| {
            let m = e.msg.strip_prefix("RESULT ")?;
            let mut it = m.splitn(3, ' ');
            Some((it.next()?.to_string(), it.next()? == "PASS", it.next().unwrap_or("").to_string()))
        })
        .collect();
    for n in expect {
        match rs.iter().find(|r| r.0 == *n) {
            Some((_, ok, d)) => c.check(*ok, &format!("{n}: {d}")),
            None => c.check(false, &format!("{n}: never reported by the app")),
        }
    }
    for (n, ok, d) in &rs {
        if !expect.contains(&n.as_str()) {
            c.check(*ok, &format!("{n}: {d}"));
        }
    }
}

/// Crash evidence for a package since `from`: ART/AndroidRuntime fatal lines and the rbserver "application crash" lines.
fn crashes(tape: &Tape, from: usize, rb_from: usize, pkg: &str) -> Vec<String> {
    let mut v: Vec<String> = tape
        .after(from)
        .iter()
        .filter(|e| ((e.tag == "AndroidRuntime" || e.msg.contains("FATAL EXCEPTION")) && e.msg.contains(&format!("Process: {pkg},"))) || (e.tag == "DEBUG" && (e.msg.contains(&format!("Cmdline: {pkg}")) || e.msg.contains(&format!(">>> {pkg} <<<")) || e.msg.contains("Abort message") && e.msg.contains(pkg))))
        .map(|e| e.format())
        .take(12)
        .collect();
    v.extend(svc::captured("rbserver").into_iter().skip(rb_from).filter(|l| l.contains("application crash") && l.contains(pkg)).map(|l| l.chars().take(300).collect::<String>()));
    v
}

pub(crate) fn provision(env: &AndroidEnv, test: &str) {
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "provider", "settings"]);
    std::thread::sleep(Duration::from_secs(2));
    for (ns, k) in [("global", "device_provisioned"), ("secure", "user_setup_complete")] {
        let (rc, out) = as_shell(env, &["/system/bin/cmd", "settings", "put", ns, k, "1"]);
        eprintln!("rbinit: provisioning {ns}/{k}=1: rc {rc} {}", out.trim());
    }
}

pub fn stage8(o: &Opts, env: &AndroidEnv, reaper: &Reaper) -> i32 {
    let (Some(test), Some(inst)) = (&o.rbtest, &o.rbpm_install) else {
        eprintln!("rbinit: stage 8 needs --rbtest and --rbpm-install");
        return 1;
    };
    let (test, inst) = (test.to_str().unwrap(), inst.to_str().unwrap());
    let tape = Tape::new(env);
    let mut c = Checks { bad: 0, limits: 0 };
    let rb0 = svc::captured("rbserver").len();
    provision(env, test);
    storage_selftest(env);

    // ------------------------------------------------------------------------------------------------------------ 1. install
    let mut installed_suite = false;
    for apk in &o.install_apks {
        let p = apk.to_str().unwrap();
        let t = Instant::now();
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", p]);
        c.check(rc == 0, &format!("rbpm-install {p} through IPackageInstaller ({:.1}s): {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or("")));
        installed_suite |= rc == 0 && p.contains("suite");
    }
    let (_, info) = as_shell(env, &[inst, "--device", "/dev/binder", "info", SUITE]);
    let uid: i64 = info.split("uid:").nth(1).and_then(|x| x.split_whitespace().next()).and_then(|x| x.parse().ok()).unwrap_or(-1);
    c.check(uid >= 10000, &format!("IPackageManager.getPackageInfo({SUITE}) -> uid {uid} (an app uid, assigned by rbpm)"));
    let (_, pinfo) = as_shell(env, &[inst, "--device", "/dev/binder", "info", PEER]);
    c.check(pinfo.contains(PEER) && !pinfo.contains("not installed"), "the peer app is installed too");
    if o.oracle {
        if installed_suite && uid >= 10000 {
            return drive_oracle(o, env, test, inst, &tape);
        }
        eprintln!("rbinit: ORACLE: suite app not installed");
        return 1;
    }
    if o.autofill {
        // real providers from the host (`RB_EXT_APKS`, e.g. KeePassDX): installed like the other external APKs, exercised at the end of the autofill checks
        for apk in &o.ext_apks {
            let p = apk.to_str().unwrap();
            let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", p]);
            eprintln!("EXT install {p}: rc {rc}: {}", out.lines().last().unwrap_or(""));
        }
        if installed_suite && uid >= 10000 {
            drive_autofill(env, test, &tape, &mut c, rb0);
        } else {
            c.check(false, "the suite app is not installed: no autofill checks");
        }
        eprintln!("rbinit: STAGE 8 (autofill only): {} check(s) failed", c.bad);
        return if c.bad == 0 { 0 } else { 1 };
    }
    if o.desk {
        if installed_suite && uid >= 10000 {
            desk::drive(o, env, test, &tape, &mut c, uid);
        } else {
            c.check(false, "the suite app is not installed: no desk checks");
        }
        eprintln!("rbinit: STAGE 8 (desk bridges only): {} check(s) failed", c.bad);
        return if c.bad == 0 { 0 } else { 1 };
    }
    if installed_suite && uid >= 10000 {
        drive_suite(o, env, test, &tape, &mut c, rb0, uid);
    } else if !o.install_apks.is_empty() {
        eprintln!("rbinit: suite app not installed: skipping its drive");
    }

    if installed_suite && uid >= 10000 {
        drive_pip(env, test, &tape, &mut c);
    }

    if installed_suite && uid >= 10000 {
        drive_storage(env, test, &tape, &mut c, rb0, uid);
        drive_webview(o, env, test, &tape, &mut c);
    }

    if installed_suite && uid >= 10000 {
        for apk in &o.session_apks {
            drive_session_install(env, test, inst, &tape, &mut c, rb0, apk.to_str().unwrap(), uid);
        }
    }

    // ------------------------------------------------------------------------------------------------------------ external APKs
    let mut ext_ok = vec![];
    // a clean slate for the packages under test: an earlier run's data (F-Droid keeps a crash report and shows its CrashActivity at the next launch)
    for app in &o.apps {
        let pkg = app.split('/').next().unwrap_or(app);
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "uninstall", pkg]);
        eprintln!("EXT uninstall {pkg} (clean slate): rc {rc} {}", out.lines().last().unwrap_or(""));
        if rc == 128 {
            crate::stage5::dump_stuck(&format!("uninstall {pkg} did not return"), -1);
        }
    }
    for apk in &o.ext_apks {
        let p = apk.to_str().unwrap();
        let t = Instant::now();
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", p]);
        eprintln!("EXT install {p}: rc {rc} in {:.1}s: {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or(""));
        ext_ok.push(rc == 0);
    }
    for app in o.apps.iter().filter(|_| ext_ok.iter().any(|x| *x)) {
        drive_ext(o, env, test, &tape, rb0, app);
    }
    if !o.apps.is_empty() {
        eprintln!("\n=== STAGE 8: launching third-party packages {:?} with the stage 7 driver (report only)", o.apps);
        crate::stage5::stage7(o, env, reaper);
        for pkg in &o.apps {
            for l in crashes(&tape, 0, rb0, pkg) {
                eprintln!("  EXT CRASH {pkg}: {l}");
            }
        }
    }
    eprintln!("rbinit: STAGE 8: {} check(s) failed, {} documented limit(s)", c.bad, c.limits);
    if c.bad == 0 {
        0
    } else {
        1
    }
}


// ---------------------------------------------------------------------------------------------------------------- autofill

const AFSVC: &str = "com.rubisco.test.afsvc";

/// The autofill framework end to end (docs/core/autofill.md section 10): a real AutofillManager in the suite app's login form, a real
/// `AutofillService` APK (datasets, response / dataset authentication, SaveInfo) built offline, the shell's part played through
/// `rbtest autofill` (the keyboard strip's tap = `choose`, the save prompt's button = `save`).
fn drive_autofill(env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks, _rb0: usize) {
    eprintln!("\n=== STAGE 8.A: autofill (AutofillManagerService replaced by rbsvc-autofill)");
    let ctl = |args: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "autofill"];
        a.extend_from_slice(args);
        as_shell(env, &a)
    };
    let start = |extra: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.AutofillActivity"];
        a.extend_from_slice(extra);
        as_shell(env, &a)
    };
    let stop = || {
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
        std::thread::sleep(Duration::from_millis(800));
    };
    let svc = |cls: &str| format!("{AFSVC}/{AFSVC}.{cls}");
    let state = |needle: &str| -> bool { ctl(&["state"]).1.contains(needle) };
    // waits until the control binder's state mentions `needle`
    let wait_state = |needle: &str, secs: u64| -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            if state(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(400));
        }
        false
    };

    // ---- the provider list and the selection rules
    let (rc, list) = ctl(&["services"]);
    c.check(rc == 0 && list.contains(&format!("{AFSVC}/{AFSVC}.FillService")) && list.contains("AuthFillService"), &format!("the autofill services of the package manager: {:?}", list.trim()));
    c.check(!list.contains("OpenService"), "a service without BIND_AUTOFILL_SERVICE is not listed");
    let (rc, out) = ctl(&["set-service", &svc("OpenService")]);
    c.check(rc != 0 && out.contains("BIND_AUTOFILL_SERVICE"), &format!("selecting a service without the permission is refused: {}", out.trim()));
    let (rc, out) = ctl(&["set-service", "no.such.app/.Svc"]);
    c.check(rc != 0, &format!("selecting a service that does not exist is refused: {}", out.trim()));

    // ---- no provider: the framework says so (the selection is persisted: clear what an earlier run left)
    let _ = ctl(&["set-service", "none"]);
    stop();
    let m0 = tape.len();
    let (rc, o) = start(&[]);
    c.check(rc == 0, &format!("start AutofillActivity: {}", o.trim()));
    let e = tape.wait(m0, "AF state", 40);
    c.check(e.as_ref().is_some_and(|e| e.msg.contains("enabled=false") && e.msg.contains("hasEnabledService=false")), &format!("no autofill service: the app sees autofill disabled: {:?}", e.map(|e| e.msg)));

    // ---- a plain provider with two datasets
    let (rc, out) = ctl(&["set-service", &svc("FillService")]);
    c.check(rc == 0, &format!("set-service FillService: {}", out.trim()));
    stop();
    let m1 = tape.len();
    let _ = start(&[]);
    let e = tape.wait(m1, "AF state", 40);
    c.check(e.as_ref().is_some_and(|e| e.msg.contains("enabled=true") && e.msg.contains("hasEnabledService=false") && e.msg.contains(&format!("service=ComponentInfo{{{AFSVC}/"))), &format!("AutofillManager enabled, service component {AFSVC} (hasEnabledAutofillServices is about the app itself: false): {:?}", e.map(|e| e.msg)));
    let fill = tape.wait(m1, "FILL request=", 60);
    c.check(fill.as_ref().is_some_and(|e| e.tag == "RbAfSvc" && e.msg.contains("activity=com.rubisco.test.suite/.AutofillActivity")), &format!("onFillRequest reached the service app: {:?}", fill.as_ref().map(|e| e.msg.clone())));
    if let Some(f) = &fill {
        let nodes: i64 = field(&f.msg, "nodes=").unwrap_or(0);
        c.check(nodes >= 4 && f.msg.contains("windows=1") && f.msg.contains("contexts=1"), &format!("the service read the assist structure through OUR channel: {}", f.msg));
    }
    let fields = tape.wait(m1, "FILL fields", 10);
    c.check(
        fields.as_ref().is_some_and(|e| e.msg.contains("hints=username") && e.msg.contains("hints=password") && e.msg.contains("focused=true") && e.msg.contains("idEntry=")),
        &format!("hints, focus and ids of the two fields in the structure: {:?}", fields.map(|e| e.msg)),
    );
    let got = wait_state("items=[\"alice\", \"bob\"]", 30);
    c.check(got, "the shell was offered the two datasets (alice, bob)");
    let _ = shot(env, "autofill-offered");
    let (rc, out) = ctl(&["choose", "0", "1"]);
    c.check(rc == 0, &format!("the user picks the second row: {}", out.trim()));
    let filled = tape.wait(m1, "AF filled user=bob pass=bob-secret", 30);
    c.check(filled.is_some(), "AutofillManager.autofill() put the dataset into the two EditTexts (user=bob, pass=bob-secret)");
    let _ = shot(env, "autofill-filled");

    // ---- typing a new credential and logging in: the save prompt, then the service's onSaveRequest
    stop();
    let m2 = tape.len();
    let _ = start(&["--es", "type", "user:dave,pass:hunter2", "--ez", "commit", "true"]);
    let ok = wait_state("save prompt session", 60);
    c.check(ok, "committing the form with new values asked the shell to save them");
    let _ = shot(env, "autofill-save-prompt");
    let (rc, _) = ctl(&["save", "yes"]);
    c.check(rc == 0, "the user accepts saving");
    let saved = tape.wait(m2, "SAVE user=dave pass=hunter2", 30);
    c.check(saved.as_ref().is_some_and(|e| e.tag == "RbAfSvc"), &format!("onSaveRequest carried the typed values in the structure: {:?}", saved.map(|e| e.msg)));

    // ---- a response that needs authentication
    let (rc, _) = ctl(&["set-service", &svc("AuthFillService")]);
    c.check(rc == 0, "set-service AuthFillService");
    stop();
    let m3 = tape.len();
    let _ = start(&[]);
    c.check(wait_state("items=[\"Unlock the vault\"]", 60), "the unlock row is what the shell offers");
    let (rc, _) = ctl(&["choose", "0", "0"]);
    c.check(rc == 0, "the user taps unlock");
    let auth = tape.wait(m3, "AUTH kind=response", 40);
    c.check(auth.as_ref().is_some_and(|e| e.msg.contains("structure=1 windows")), &format!("the authentication activity got the structure in the fill-in intent: {:?}", auth.map(|e| e.msg)));
    let an = tape.wait(m3, "AUTH nodes=", 10);
    c.check(an.as_ref().is_some_and(|e| field(&e.msg, "nodes=").unwrap_or(0) >= 4 && !e.msg.contains("user=null") && !e.msg.contains("pass=null")), &format!("... and could read both fields: {:?}", an.map(|e| e.msg)));
    c.check(wait_state("items=[\"carol\"]", 40), "the response returned by the authentication activity (EXTRA_AUTHENTICATION_RESULT) is offered");
    let (rc, _) = ctl(&["choose", "0", "0"]);
    c.check(rc == 0, "the user picks carol");
    c.check(tape.wait(m3, "AF filled user=carol pass=carol-secret", 30).is_some(), "the dataset of the authenticated response filled the form");

    // ---- a dataset that needs authentication
    let (rc, _) = ctl(&["set-service", &svc("DsAuthFillService")]);
    c.check(rc == 0, "set-service DsAuthFillService");
    stop();
    let m4 = tape.len();
    let _ = start(&[]);
    c.check(wait_state("items=[\"alice (locked)\", \"bob\"]", 60), "the locked dataset and the plain one are offered");
    let (rc, _) = ctl(&["choose", "0", "0"]);
    c.check(rc == 0, "the user taps the locked dataset");
    c.check(tape.wait(m4, "AUTH kind=dataset", 40).is_some(), "dataset authentication started the activity");
    c.check(tape.wait(m4, "AF filled user=alice@example.org pass=unlocked-secret", 30).is_some(), "the dataset returned by the authentication activity filled the form");

    // ---- provider switched off again
    let (rc, _) = ctl(&["set-service", "none"]);
    c.check(rc == 0, "set-service none");
    stop();
    let m5 = tape.len();
    let _ = start(&[]);
    let e = tape.wait(m5, "AF state", 40);
    c.check(e.as_ref().is_some_and(|e| e.msg.contains("enabled=false")), "after the selection is cleared autofill is off again");
    // ---- Credential Manager: getCredential / createCredential through a CredentialProviderService app and its entry activities
    eprintln!("\n=== STAGE 8.B: Credential Manager (rbsvc-autofill `credential`)");
    let cred_start = |extra: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.CredentialActivity"];
        a.extend_from_slice(extra);
        as_shell(env, &a)
    };
    let cred_state = |needle: &str, secs: u64| -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            if ctl(&["credential-state"]).1.contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(400));
        }
        false
    };
    let (rc, _) = ctl(&["credential-enable", ""]);
    c.check(rc == 0, "no credential provider enabled");
    stop();
    let mc0 = tape.len();
    let _ = cred_start(&[]);
    let e = tape.wait(mc0, "CRED GET ERROR", 60);
    c.check(e.as_ref().is_some_and(|e| e.msg.contains("TYPE_NO_CREDENTIAL")), &format!("getCredential with no provider: TYPE_NO_CREDENTIAL reaches the app: {:?}", e.map(|e| e.msg)));
    let prov = "com.rubisco.test.credprov/com.rubisco.test.credprov.CredProvider";
    let (rc, _) = ctl(&["credential-enable", prov]);
    c.check(rc == 0, "the test credential provider is enabled");
    stop();
    let mc1 = tape.len();
    let _ = cred_start(&[]);
    c.check(cred_state("selector=Some(", 60), "the entries of the provider reached the selector");
    let begin = tape.wait(mc1, "BEGIN_GET caller=com.rubisco.test.suite", 10);
    c.check(begin.as_ref().is_some_and(|e| e.tag == "RbCredProv" && e.msg.contains("signing=true") && e.msg.contains("options=1")), &format!("onBeginGetCredential carried the caller and its signing info: {:?}", begin.map(|e| e.msg)));
    let _ = shot(env, "credential-selector");
    let (rc, _) = ctl(&["credential-pick", "0", "0"]);
    c.check(rc == 0, "the user picks the entry");
    let entry = tape.wait(mc1, "ENTRY request=caller=com.rubisco.test.suite", 40);
    c.check(entry.is_some(), &format!("the provider's entry activity started with the GetCredentialRequest: {:?}", entry.map(|e| e.msg)));
    let res = tape.wait(mc1, "CRED GET RESULT", 40);
    c.check(res.as_ref().is_some_and(|e| e.msg.contains("TYPE_PASSWORD_CREDENTIAL") && e.msg.contains("id=alice@example.org") && e.msg.contains("password=correct-horse")), &format!("the credential returned by the provider's activity reached the app: {:?}", res.map(|e| e.msg)));
    stop();
    let mc2 = tape.len();
    let _ = cred_start(&["--es", "mode", "create"]);
    c.check(cred_state("selector=Some(", 60), "createCredential: the create entry reached the selector");
    let (rc, _) = ctl(&["credential-pick", "0", "0"]);
    c.check(rc == 0, "the user picks \"save\"");
    let cr = tape.wait(mc2, "CREATE type=android.credentials.TYPE_PASSWORD_CREDENTIAL id=dave@example.org password=hunter2", 40);
    c.check(cr.is_some(), "the provider's create activity got the password to save");
    let crr = tape.wait(mc2, "CRED CREATE RESULT ok", 40);
    c.check(crr.is_some(), "createCredential completed in the app");
    let (_, cst) = ctl(&["credential-state"]);
    eprintln!("--- credential service log:\n{cst}");
    let (rc, _) = ctl(&["credential-enable", ""]);
    c.check(rc == 0, "credential providers cleared");

    // ---- a real provider from F-Droid, when it was installed: KeePassDX (no database is open, so it answers with its own unlock)
    const KEEPASS: &str = "com.kunzisoft.keepass.libre";
    let (_, list) = ctl(&["services"]);
    if let Some(line) = list.lines().find(|l| l.starts_with(&format!("{KEEPASS}/"))) {
        let comp = line.split('\t').next().unwrap_or("").to_string();
        let (rc, out) = ctl(&["set-service", &comp]);
        c.check(rc == 0, &format!("a real AutofillService (KeePassDX) is selectable: {comp}: {}", out.trim()));
        stop();
        let m6 = tape.len();
        let _ = start(&[]);
        let e = tape.wait(m6, "AF state", 40);
        c.check(e.as_ref().is_some_and(|e| e.msg.contains("enabled=true") && e.msg.contains(&format!("service=ComponentInfo{{{KEEPASS}/"))), &format!("the app sees KeePassDX as the service: {:?}", e.map(|e| e.msg)));
        let bound = wait_state(&format!("onFillRequest {KEEPASS}"), 90);
        c.check(bound, "KeePassDX was bound and got the fill request with the real structure");
        // the lines of the service log after the bind of KeePassDX: its answer (an authentication response: no database is open)
        let after_bind = |st: &str| -> Vec<String> { st.lines().skip_while(|l| !l.contains(&format!("onFillRequest {KEEPASS}"))).map(str::to_string).collect() };
        let t0 = Instant::now();
        let mut st = String::new();
        while t0.elapsed() < Duration::from_secs(60) {
            st = ctl(&["state"]).1;
            if after_bind(&st).iter().any(|l| l.contains("response for session")) {
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let resp = after_bind(&st).into_iter().find(|l| l.contains("response for session")).unwrap_or_default();
        c.check(!resp.is_empty(), &format!("KeePassDX answered: {resp:?}"));
        c.check(resp.contains("auth=true") && !resp.contains("unreadable"), "KeePassDX's response (a RemoteViews with an ashmem bitmap, authentication) was read whole");
        let _ = shot(env, "autofill-keepassdx");
        for l in st.lines().filter(|l| l.contains("response for session") || l.contains("last-set") || l.contains("authenticate")) {
            eprintln!("  KEEPASSDX {l}");
        }
        let poll = |what: &str, secs: u64| -> bool {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(secs) {
                if after_bind(&ctl(&["state"]).1).iter().any(|l| l.contains(what)) {
                    return true;
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            false
        };
        let offered = poll("suggestion(s) session", 30);
        c.check(offered, "the shell is offered KeePassDX's unlock row");
        if offered {
            let (rc, _) = ctl(&["choose", "0", "0"]);
            c.check(rc == 0, "the user taps KeePassDX's unlock row");
            c.check(poll("authenticate session", 30), "its authentication IntentSender was launched");
            std::thread::sleep(Duration::from_secs(6));
            let _ = shot(env, "autofill-keepassdx-unlock");
        }
    } else {
        eprintln!("  (KeePassDX not installed: RB_EXT_APKS=android/work/af-real/keepassdx/*.apk adds the real-provider checks)");
    }
    let (_, st) = ctl(&["state"]);
    eprintln!("--- autofill service log:\n{st}");
}

/// Oracle mode, conformance level (docs/ORACLE.md section 4): `/rbs/cts-plan.txt` lines `install PATH` and `instrument NAME TIMEOUT COMPONENT CLASS [ARGS...]`;
/// the raw `am instrument -w -r` output of each goes to `/out/cts-NAME.raw` (parsed on the host by tools/oracle/cts-parse.py).
fn oracle_cts(env: &AndroidEnv, test: &str, inst: &str) {
    let Ok(plan) = std::fs::read_to_string("/rbs/cts-plan.txt") else {
        return;
    };
    // SystemUI's WM shell crash-loops on our stack (DisplayAreaOrganizer.registerOrganizer hands it no DisplayAreaInfo: SplitStatusBarHider NPE,
    // thousands of restarts that starve a long run, docs/ORACLE.md 8). CTS does not need it: switch it off for the run (`oracle_cts_keep_systemui` in the plan keeps it)
    if !plan.lines().any(|l| l.trim() == "keep-systemui") {
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "disable", "com.android.systemui"]);
        eprintln!("ORACLE-CTS pm disable com.android.systemui: rc {rc} {}", out.lines().last().unwrap_or(""));
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", "com.android.systemui"]);
    }
    if plan.lines().any(|l| l.trim() == "start-systemui") {
        // nobody starts SystemUI in this rig: start it the way the system does, to exercise its WM shell (DisplayAreaOrganizer, TaskOrganizer)
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "startservice", "com.android.systemui/.SystemUIService"]);
        eprintln!("ORACLE-CTS start systemui: rc {rc} {}", out.lines().last().unwrap_or(""));
        std::thread::sleep(Duration::from_secs(20));
    }
    for l in plan.lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w.as_slice() {
            ["install", path, ..] => {
                let t = Instant::now();
                let (rc, out) = as_shell_for(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", path], 120);
                eprintln!("ORACLE-CTS install {path}: rc {rc} {:.1}s {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or(""));
            }
            // `shell COMMAND...`: a diagnostic `sh -c` as the shell user, its output goes to the console (tools/oracle/cts-ours.py --shell)
            ["shell", rest @ ..] => {
                let t = Instant::now();
                let cmd = rest.join(" ");
                let (rc, out) = as_shell_for(env, &["/system/bin/sh", "-c", &cmd], 90);
                eprintln!("ORACLE-SHELL {cmd}: rc {rc} {:.1}s\n{}\nORACLE-SHELL-END", t.elapsed().as_secs_f32(), out.trim_end());
            }
            ["instrument", name, secs, comp, class, rest @ ..] => {
                let t = Instant::now();
                let mut a: Vec<&str> = vec!["/system/bin/timeout", "-s", "KILL", secs, test, "--device", "/dev/binder", "am", "instrument", "-w", "-r", "-e", "class", class];
                a.extend_from_slice(rest);
                a.push(comp);
                // the watchdog covers the class (`timeout` inside it is the first line of defence, the group kill the second)
                let (rc, out) = as_shell_for(env, &a, secs.parse::<u32>().unwrap_or(150) + 30);
                let _ = std::fs::write(format!("/out/cts-{name}.raw"), &out);
                eprintln!("ORACLE-CTS instrument {name} {class}: rc {rc} {:.1}s {} bytes", t.elapsed().as_secs_f32(), out.len());
            }
            _ => {}
        }
    }
}

/// Oracle mode, service level (docs/ORACLE.md section 3): the registered services with their descriptors (`service list`, what the reference prints too),
/// and, when `/rbs/svc-codes.txt` (lines `name code method`) is present, one `service call NAME CODE` per real transaction code: the first word of the reply
/// parcel and whether it is the catch-all stub's `UnsupportedOperationException` tell which transactions our face handles.
fn oracle_services(env: &AndroidEnv) {
    let (_, list) = as_shell(env, &["/system/bin/service", "list"]);
    let _ = std::fs::write("/out/service-list.txt", &list);
    eprintln!("ORACLE-SVC list: {} line(s)", list.lines().count());
    for l in list.lines() {
        eprintln!("ORACLE-SVC {l}");
    }
    let Ok(codes) = std::fs::read_to_string("/rbs/svc-codes.txt") else {
        return;
    };
    let items: Vec<(String, String, String)> = codes
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string(), it.next().unwrap_or("?").to_string()))
        })
        .collect();
    let out = Arc::new(Mutex::new(String::new()));
    let next = Arc::new(Mutex::new(0usize));
    let items = Arc::new(items);
    let t = Instant::now();
    std::thread::scope(|sc| {
        for _ in 0..6 {
            let (items, next, out) = (items.clone(), next.clone(), out.clone());
            sc.spawn(move || loop {
                let i = {
                    let mut n = next.lock().unwrap();
                    let i = *n;
                    *n += 1;
                    i
                };
                let Some((name, code, method)) = items.get(i) else { break };
                let (rc, o) = as_shell(env, &["/system/bin/service", "call", name, code]);
                let first = o.split("Parcel(").nth(1).map(|x| x.split_whitespace().next().unwrap_or("").to_string()).unwrap_or_else(|| format!("rc{rc}"));
                let snippet: String = o.lines().next().unwrap_or("").chars().take(60).collect();
                let line = format!("{name} {code} {method} {first} {}", snippet.replace(' ', "_"));
                out.lock().unwrap().push_str(&(line + "\n"));
            });
        }
    });
    let text = out.lock().unwrap().clone();
    for l in text.lines() {
        eprintln!("ORACLE-CALL {l}");
    }
    let _ = std::fs::write("/out/svc-calls.txt", &text);
    eprintln!("ORACLE-SVC calls: {} in {:.0}s", items.len(), t.elapsed().as_secs_f32());
}

/// Oracle mode (docs/ORACLE.md): the suite app's `steps=oracle` probes only, in the same start state as the reference device (fresh install,
/// POST_NOTIFICATIONS granted by the shell). Every `RESULT oracle.*` line and every `ORACLE-EVENT` line goes to stderr as `ORACLE ...` and to /out/oracle.txt.
fn drive_oracle(o: &Opts, env: &AndroidEnv, test: &str, inst: &str, tape: &Tape) -> i32 {
    eprintln!("\n=== STAGE 8 ORACLE: the suite app's differential probes");
    if o.oracle_no_probes {
        oracle_cts(env, test, inst);
        return 0;
    }
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", SUITE, "android.permission.POST_NOTIFICATIONS"]);
    eprintln!("ORACLE grant POST_NOTIFICATIONS rc {rc}");
    // the reference emulator boots with these (androidboot.qemu.settings.*, tools/oracle/ref-up.sh): same device state for both
    for (ns, k, v) in [("system", "screen_off_timeout", "2147483647"), ("global", "stay_on_while_plugged_in", "7"), ("global", "window_animation_scale", "0"), ("global", "transition_animation_scale", "0"), ("global", "animator_duration_scale", "0")] {
        let (rc, _) = as_shell(env, &["/system/bin/cmd", "settings", "put", ns, k, v]);
        eprintln!("ORACLE settings put {ns} {k} {v}: rc {rc}");
    }
    let m0 = tape.len();
    let secs = if o.oracle_secs == 0 { 900 } else { o.oracle_secs };
    // The probes resume where the app died (files/oracle-state.txt: a probe that killed the process is reported as crashed): start, and
    // start again (after a force-stop) when nothing was reported for 90 s, at most 14 times.
    let t0 = Instant::now();
    let mut done = None;
    for attempt in 1..=14 {
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "oracle"]);
        eprintln!("ORACLE am start (attempt {attempt}) rc {rc}: {}", out.trim());
        let count = || tape.after(m0).iter().filter(|e| e.tag == "RbSuite").count();
        let mut last_n = count();
        let mut last_t = Instant::now();
        loop {
            if let Some(e) = tape.after(m0).into_iter().find(|e| e.msg.starts_with("DONE oracle")) {
                done = Some(e);
                break;
            }
            let n = count();
            if n != last_n {
                last_n = n;
                last_t = Instant::now();
            }
            // the app died (a probe that aborts the process, e.g. EGL without a GPU): its pid is gone from /proc, no need to wait for the silence
            let gone = tape.after(m0).iter().rev().find(|e| e.tag == "RbSuite").map(|e| e.pid).is_some_and(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists());
            if gone && last_t.elapsed() > Duration::from_secs(4) {
                eprintln!("ORACLE: the app process is gone");
                break;
            }
            if last_t.elapsed() > Duration::from_secs(60) || t0.elapsed() > Duration::from_secs(secs) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if done.is_some() || t0.elapsed() > Duration::from_secs(secs) {
            break;
        }
        eprintln!("ORACLE: app gone or silent for 60 s: thread dump (SIGQUIT + /proc) of the app, then force-stop and resume");
        if let Some(pid) = tape.after(m0).iter().rev().find(|e| e.tag == "RbSuite").map(|e| e.pid) {
            let mut e = env.env.clone();
            e.insert("PATH".into(), "/system/bin".into());
            let sh = format!("kill -3 {pid}; sleep 3; for t in /proc/{pid}/task/*; do echo \"$t $(cat $t/comm) wchan=$(cat $t/wchan) syscall=$(cut -d' ' -f1-2 $t/syscall)\"; done");
            if let Ok((_, out)) = svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", &sh], &e, 0, 0, &[]) {
                eprintln!("ORACLE-HANG {pid}:\n{out}");
            }
        }
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
        std::thread::sleep(Duration::from_secs(2));
    }
    eprintln!("ORACLE done: {:?}", done.as_ref().map(|e| e.msg.clone()));
    std::thread::sleep(Duration::from_millis(500));
    let mut text = String::new();
    for e in tape.after(m0) {
        if e.tag == "RbSuite" && (e.msg.starts_with("RESULT oracle.") || e.msg.starts_with("DONE oracle") || e.msg.starts_with("ORACLE ")) {
            text.push_str(&e.msg);
            text.push('\n');
        }
    }
    for l in text.lines() {
        eprintln!("ORACLE {l}");
    }
    let _ = std::fs::write("/out/oracle.txt", &text);
    oracle_services(env);
    oracle_cts(env, test, inst);
    let n = text.lines().filter(|l| l.starts_with("RESULT oracle.")).count();
    eprintln!("rbinit: STAGE 8 ORACLE: {n} probe result(s), finished={}", done.is_some());
    if done.is_some() {
        0
    } else {
        1
    }
}

fn drive_suite(_o: &Opts, env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks, rb0: usize, uid: i64) {
    let start = |extra: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity"];
        a.extend_from_slice(extra);
        as_shell(env, &a)
    };
    eprintln!("\n=== STAGE 8.1: core behaviours (prefs, sqlite, provider, broadcasts, bound + foreground service in a second process, job)");
    // what the user did in the Settings: notifications allowed (the permission request itself is exercised in 8.4 with READ_CONTACTS)
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", SUITE, "android.permission.POST_NOTIFICATIONS"]);
    c.check(rc == 0, "IPermissionManager.grantRuntimePermission(POST_NOTIFICATIONS) by the shell (uid 2000)");
    let m0 = tape.len();
    let (rc, out) = start(&[]);
    c.check(rc == 0, &format!("IActivityTaskManager.startActivity({SUITE}/.MainActivity): {}", out.trim()));
    let created = tape.wait(m0, "Application.onCreate", 60);
    c.check(created.as_ref().is_some_and(|e| e.tag == "RbSuite" && e.msg.contains(&format!("uid={uid}"))), &format!("Application.onCreate in the forked process: {:?}", created.map(|e| e.msg)));
    c.check(tape.wait(m0, "MainActivity.onResume", 60).is_some(), "MainActivity.onResume (activity lifecycle through scheduleTransaction)");
    let focus = tape.wait(m0, "MainActivity.onWindowFocusChanged true", 20);
    c.check(focus.is_some(), "window focus reached the activity");
    let done = tape.wait(m0, "DONE core", 150);
    c.check(done.is_some(), &format!("the core steps finished: {:?}", done.map(|e| e.msg)));
    std::thread::sleep(Duration::from_millis(500));
    results(tape, m0, CORE_CHECKS, c);
    // an idle app draws nothing: BLASTBufferQueue gets real release / transaction callbacks from rbsf and stops faking them, and
    // nothing re-invalidates the window. Measured on a window that is on screen and not touched for 5 s.
    {
        std::thread::sleep(Duration::from_secs(3));
        let (r0, m1) = (svc::captured("rbserver").len(), tape.len());
        std::thread::sleep(Duration::from_secs(5));
        let commits = svc::captured("rbserver").iter().skip(r0).filter(|l| l.contains("sf: commit") && l.contains("buffer=true") && l.contains(SUITE)).count();
        let faking = tape.after(m1).iter().filter(|e| e.msg.contains("Faking releaseBufferCallback")).count();
        if commits > 2 {
            // what is the UI thread doing? (the app logs every message its main looper dispatches for 1.5 s)
            let mp = tape.len();
            let _ = start(&["--es", "steps", "probe"]);
            let _ = tape.wait(mp, "PROBE done", 10);
            for e in tape.after(mp).iter().filter(|e| e.tag == "RbSuite" && e.msg.starts_with("PROBE") && !e.msg.contains("FrameDisplayEventReceiver")).take(24) {
                eprintln!("  {}", e.msg);
            }
            // the same window with nothing in it but one static TextView
            let mb = tape.len();
            let r1 = svc::captured("rbserver").len();
            let _ = start(&["--es", "steps", "bare"]);
            let _ = tape.wait(mb, "BARE content replaced", 10);
            std::thread::sleep(Duration::from_secs(3));
            let r2 = svc::captured("rbserver").len();
            std::thread::sleep(Duration::from_secs(3));
            let bare = svc::captured("rbserver").iter().skip(r2).filter(|l| l.contains("sf: commit") && l.contains("buffer=true") && l.contains(SUITE)).count();
            eprintln!("  bare TextView window: {bare} commit(s) in 3 s ({r1}->{r2})");
        }
        eprintln!("  idle for 5 s: {commits} frame(s) committed by {SUITE}, {faking} BBQ fake release(s)");
        c.check(commits <= 2, &format!("an idle activity produces no frames ({commits} commits in 5 s; was ~60/s forever)"));
        c.check(faking == 0, &format!("BLASTBufferQueue never fakes a release callback: rbsf delivers the real ones ({faking} in 5 s)"));
    }
    // the app's own record: files/results.txt in its data dir (second proof channel, independent of logd)
    for dir in ["data/data", "data/user/0"] {
        let f = env.cfg.root.join(dir).join(SUITE).join("files/results.txt");
        if let Ok(t) = std::fs::read_to_string(&f) {
            let pass = t.lines().filter(|l| l.contains(" PASS ")).count();
            let fail = t.lines().filter(|l| l.contains(" FAIL ")).count();
            c.check(pass > 0, &format!("{} written by the app into its data dir: {pass} PASS / {fail} FAIL lines", f.display()));
            break;
        }
    }
    let first_launches = tape.after(m0).iter().find_map(|e| e.msg.strip_prefix("PREFS launches=").and_then(|x| x.trim().parse::<i64>().ok())).unwrap_or(-1);

    eprintln!("\n=== STAGE 8.2: UI driven by the shell's input service: tap a ListView row, type into an EditText, Enter");
    let lay = tape.after(m0);
    let lay: Vec<&Entry> = lay.iter().filter(|e| e.msg.starts_with("LAYOUT ")).collect();
    for l in &lay {
        eprintln!("  app: {}", l.msg);
    }
    let row1 = lay.iter().find(|e| e.msg.contains("list row=1")).map(|e| (field(&e.msg, "cx="), field(&e.msg, "cy=")));
    let edit = lay.iter().find(|e| e.msg.contains("LAYOUT edit")).map(|e| (field(&e.msg, "cx="), field(&e.msg, "cy=")));
    c.check(row1.is_some() && edit.is_some(), "the ListView laid out rows through the software canvas (LAYOUT lines)");
    if let Some((Some(x), Some(y))) = row1 {
        let m = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
        c.check(tape.wait(m, "LIST click pos=1", 8).is_some(), &format!("tap at ({x},{y}) became AdapterView.OnItemClick(pos 1): the touch reached the ListView through rbinput"));
    }
    if let Some((Some(x), Some(y))) = edit {
        let m = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
        std::thread::sleep(Duration::from_secs(1));
        let _ = start(&["--es", "steps", "ime"]);
        let ime = tape.wait(m, "IME showSoftInput", 10);
        c.check(ime.is_some(), &format!("onNewIntent -> imeStep: {:?}", ime.map(|e| e.msg)));
        let m2 = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "text", "Rubisco42"]);
        c.check(tape.wait(m2, "IME text=\"Rubisco42\"", 8).is_some(), "text typed with the shell's input service reached the focused EditText (TextWatcher saw \"Rubisco42\")");
        let m3 = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "key", "66"]);
        let act = tape.wait(m3, "IME editorAction=", 6);
        c.limit(act.is_some(), "Enter on the EditText ran OnEditorActionListener", "the key reaches the window (KEY down) but the single-line EditText only reports an action for IME_ACTION/Enter when the key listener path is used");
        c.limit(svc::wait_line("rbserver", "START_INPUT", Duration::from_secs(1)).is_some(), "input_method startInput reached the shell keyboard bridge", "needs --shell-bus: no keyboard peer in this boot");
    }

    eprintln!("\n=== STAGE 8.3: startActivityForResult into the same app and into the SECOND app (custom permission, other uid)");
    let m = tape.len();
    let _ = start(&["--es", "steps", "result"]);
    let done = tape.wait(m, "DONE result", 60);
    c.check(done.is_some(), &format!("both results came back: {:?}", done.map(|e| e.msg)));
    std::thread::sleep(Duration::from_millis(300));
    results(tape, m, &["result.local", "result.peer", "result.peer_provider_cross_uid"], c);
    let peer: Vec<String> = tape.after(m).iter().filter(|e| e.tag == "RbPeer").map(|e| e.msg.clone()).collect();
    for l in &peer {
        eprintln!("  peer: {l}");
    }
    c.check(peer.iter().any(|l| l.contains("PeerActivity.onResume")), "the peer app's own process was started and resumed");

    eprintln!("\n=== STAGE 8.3b: an implicit intent with two handlers: the framework's ResolverActivity (chooser), then a choice launches the target");
    let m = tape.len();
    let rbm = svc::captured("rbserver").len();
    let _ = start(&["--es", "steps", "choose"]);
    let ui = wait_rbserver(rbm, "ResolverActivity -> Resumed", 30);
    c.check(ui.is_some(), &format!("ResolverActivity resumed (the chooser is on screen): {:?}", ui.as_ref().map(|l| l.chars().take(140).collect::<String>())));
    if ui.is_some() {
        std::thread::sleep(Duration::from_secs(3));
        shot(env, "chooser");
        // the sheet is bottom-aligned in a full-screen window; positions read from the screenshot (1080x2340, 420 dpi): the first row of
        // the list (the peer app), then the "Just once" button of the sheet's footer (the buttons are enabled by the selection)
        let (fl, ft, fr, fb) = input_window_frame(rbm, "android/com.android.int").unwrap_or((0, 0, 1080, 2340));
        let (x, y1, y2) = ((fl + fr) / 2 - 24, fb - 393, fb - 89);
        let n0 = tape.len();
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y1.to_string()]);
        std::thread::sleep(Duration::from_millis(1200));
        shot(env, "chooser-selected");
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &(fl + 738).to_string(), &y2.to_string()]);
        let peer = tape.wait(n0, "PeerActivity.onResume", 20);
        c.check(peer.is_some(), "tapping a target in the chooser and \"Just once\" launched that target (the peer app resumed)");
    }
    let d = tape.wait(m, "DONE choose", 20);
    c.check(d.as_ref().is_some_and(|e| e.msg.contains("fail=0")), &format!("the chosen target answered the startActivityForResult: {:?}", d.map(|e| e.msg)));
    let _ = rbm;

    eprintln!("\n=== STAGE 8.4: runtime permissions through ACTION_REQUEST_PERMISSIONS -> the image's permission controller, answered by taps on its dialog");
    // (permission, which dialog button to press counted from the bottom (0 = the last), the decision)
    for (perm, button, allow, shot_name) in [
        ("android.permission.READ_CONTACTS", 1usize, true, "perm-contacts"),
        ("android.permission.CAMERA", 0, false, "perm-camera"),
        ("android.permission.CAMERA", 1, true, "perm-camera-2"),
    ] {
        permission_round(env, test, &tape, c, perm, button, allow, shot_name);
    }
    // POST_NOTIFICATIONS was granted by `pm grant` for the foreground-service test: the round revokes it first, then asks like a fresh install
    permission_round(env, test, &tape, c, "android.permission.POST_NOTIFICATIONS", 1, true, "perm-notifications");

    eprintln!("\n=== STAGE 8.5: manifest receiver started by a broadcast from the shell");
    let m = tape.len();
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "broadcast", &format!("{SUITE}/.SuiteReceiver"), "com.rubisco.test.suite.PING", "from-shell"]);
    c.check(rc == 0 && tape.wait(m, "SuiteReceiver.onReceive action=com.rubisco.test.suite.PING msg=from-shell", 15).is_some(), "SuiteReceiver.onReceive(msg=from-shell) from a shell broadcast (a uid 2000 sender, exported receiver)");

    eprintln!("\n=== STAGE 8.6: Back key, then kill the process and restart it: persistence of SharedPreferences / SQLite");
    let m = tape.len();
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "key", "4"]);
    let bk = tape.wait(m, "KEY down KEYCODE_BACK", 5);
    eprintln!("  Back key: reached the activity: {} ; lifecycle after it: {:?}", bk.is_some(), tape.after(m).iter().filter(|e| e.msg.starts_with("MainActivity.on")).map(|e| e.msg.clone()).collect::<Vec<_>>());
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    std::thread::sleep(Duration::from_secs(2));
    let m = tape.len();
    let (rc, _) = start(&["--es", "steps", "prefs"]);
    c.check(rc == 0, "second launch after force-stop");
    let p = tape.wait(m, "PREFS launches=", 60);
    let n = p.as_ref().and_then(|e| e.msg.strip_prefix("PREFS launches=").and_then(|x| x.trim().parse::<i64>().ok())).unwrap_or(-2);
    c.check(first_launches >= 1 && n == first_launches + 1, &format!("SharedPreferences survived the process (launches {first_launches} -> {n}): app data persisted in /data/data/{SUITE}"));
    let app2 = tape.after(m).iter().find(|e| e.msg.starts_with("Application.onCreate")).map(|e| e.pid);
    c.check(app2.is_some(), &format!("a NEW process was forked for the restart (pid {app2:?})"));

    // ------------------------------------------------------------------------------------------------------------ evidence
    let ash = tape.after(0).iter().filter(|e| e.msg.contains("ashmem creation failed") || e.msg.contains("no ashmem-memfd compat")).count();
    c.check(ash == 0, &format!("no \"ashmem creation failed\" in the log (SettingsProvider generation arrays, SharedMemory): {ash} line(s)"));
    let mut cr = crashes(tape, 0, rb0, SUITE);
    cr.extend(crashes(tape, 0, rb0, PEER));
    c.check(cr.is_empty(), &format!("no crash of {SUITE}/{PEER} in the log ({} lines)", cr.len()));
    for l in &cr {
        eprintln!("  CRASH {l}");
    }
    for e in tape.after(0).iter().filter(|e| e.tag == "RbSuite" && (e.prio >= 5 || e.msg.contains("threw"))) {
        eprintln!("  app warn/error: {}", e.format());
    }
    eprintln!("\n=== STAGE 8 evidence: rbserver lines that mean a method was not (really) implemented or a transport bug, while the apps ran");
    let mut seen = std::collections::BTreeSet::new();
    let lines: Vec<String> = svc::captured("rbserver").into_iter().skip(rb0).collect();
    for l in &lines {
        if (l.contains("UNIMPLEMENTED") || l.contains("NEUTRAL") || l.contains("BUG:") || l.contains("panicked") || l.contains("unread")) && seen.insert(l.chars().take(160).collect::<String>()) {
            eprintln!("  [rbserver] {}", &l[..l.len().min(260)]);
        }
    }
    dump_rbserver(rb0, &["permission request", "job:", "jobscheduler", "foreground"]);
}

/// A third-party app that is not ours: launch it like a launcher, wait for its first resumed activity, give it a few seconds, touch the
/// screen where a bottom navigation bar and the content would be, press Back, and report what the log and the compositor saw.
fn drive_ext(o: &Opts, env: &AndroidEnv, test: &str, tape: &Tape, rb0: usize, app: &str) {
    let pkg = app.split('/').next().unwrap_or(app);
    eprintln!("\n=== STAGE 8.7: {app}: launch, resume, frames, touches, Back");
    let m = tape.len();
    let rbm = svc::captured("rbserver").len();
    if o.net {
        // the earlier steps' tasks (the suite apps) would stay in front: start from an empty task list, like a launcher user would
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "remove-tasks"]);
        std::thread::sleep(Duration::from_secs(1));
        // what the user did in Settings: notifications allowed (the permission controller's dialog is a known open item, docs/SYSTEM.md section 8)
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", pkg, "android.permission.POST_NOTIFICATIONS"]);
        eprintln!("  pm grant {pkg} POST_NOTIFICATIONS: rc {rc} {}", out.trim());
    }
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "launch", app]);
    eprintln!("  launch rc {rc}: {}", out.trim());
    let resumed = {
        let t = Instant::now();
        loop {
            let hit = svc::captured("rbserver").iter().skip(rbm).any(|l| l.contains("task: activity#") && l.contains(&format!("{pkg}/")) && l.contains("-> Resumed"));
            if hit || t.elapsed() > Duration::from_secs(150) {
                break hit;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    eprintln!("  first activity resumed: {resumed}");
    std::thread::sleep(Duration::from_secs(8));
    let commits = svc::captured("rbserver").iter().skip(rbm).filter(|l| l.contains("sf: commit") && l.contains(pkg)).count();
    eprintln!("  frames of {pkg} committed to rbsf so far: {commits}");
    shot(env, &format!("{pkg}-launched"));
    // an app that asks for a runtime permission at start (camera, notifications, media): the permission controller's dialog is on screen:
    // answer it like a user (Allow: the second button from the bottom of the card) and see the app go on
    if let Some(l) = svc::captured("rbserver").iter().skip(rbm).find(|l| l.contains("GrantPermissionsActivity -> Resumed")) {
        let _ = l;
        let (fl, _ft, fr, fb) = input_window_frame(rbm, "com.google.android.perm").unwrap_or((28, 622, 1052, 1717));
        shot(env, &format!("{pkg}-permission"));
        let (x, y) = ((fl + fr) / 2, fb - 177 - 157);
        eprintln!("  {pkg} asked for a runtime permission: Allow at ({x},{y})");
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
        std::thread::sleep(Duration::from_secs(4));
        shot(env, &format!("{pkg}-after-allow"));
    }
    if o.net {
        watch_network_app(o, env, tape, m, pkg, if pkg == "org.fdroid.fdroid" { o.stage7_secs } else { 12 });
    }
    // `--app-script PKG=STEP;...`: what a user does in this app (browse, type, scroll); the generic five taps otherwise
    let script = o.app_scripts.iter().find_map(|s| s.strip_prefix(&format!("{pkg}=")));
    if let Some(script) = script {
        run_app_script(env, test, pkg, script);
    } else {
        for (x, y) in [(180, 2230), (540, 2230), (900, 2230), (540, 1100), (540, 400)] {
            let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
    if o.net {
        shot(env, &format!("{pkg}-after-taps"));
    }
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "key", "4"]);
    std::thread::sleep(Duration::from_secs(2));
    let cr = crashes(tape, m, rb0, pkg);
    eprintln!("  crashes of {pkg} while driving: {}", cr.len());
    for l in cr.iter().take(3) {
        eprintln!("  CRASH {l}");
    }
    let lines: Vec<String> = svc::captured("rbserver").into_iter().skip(rbm).collect();
    for l in lines.iter().filter(|l| l.contains("task: activity#") && l.contains(&format!("{pkg}/"))).take(12) {
        eprintln!("  [rbserver] {}", &l[..l.len().min(200)]);
    }
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", pkg]);
}

/// The steps of an `--app-script`: `tap:X,Y`, `swipe:X1,Y1,X2,Y2`, `key:CODE`, `text:STR`, `wait:SECS`, `shot:NAME` (the shot is saved as `PKG-NAME`),
/// `ctl:LINE` (a line for rbserver's `--insets-ctl` file), `am:ARGS` (`rbtest am ARGS`).
fn run_app_script(env: &AndroidEnv, test: &str, pkg: &str, script: &str) {
    for step in script.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let (cmd, arg) = step.split_once(':').unwrap_or((step, ""));
        let nums: Vec<String> = arg.split(',').map(|x| x.trim().to_string()).collect();
        eprintln!("  app-script {pkg}: {step}");
        match cmd {
            "tap" if nums.len() == 2 => {
                let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &nums[0], &nums[1]]);
            }
            "swipe" if nums.len() == 4 => {
                let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "swipe", &nums[0], &nums[1], &nums[2], &nums[3]]);
            }
            "key" => {
                let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "key", arg]);
            }
            "text" => {
                let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "text", arg]);
            }
            "wait" => std::thread::sleep(Duration::from_secs(arg.parse().unwrap_or(1))),
            "shot" => {
                shot(env, &format!("{pkg}-{arg}"));
            }
            // `ctl:rotation 90` / `ctl:keyboard 600` / `ctl:transient show`: a line for rbserver's `--insets-ctl /data/local/tmp/insets-ctl` (docs/core/rbshell.md 5.8)
            "ctl" => {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(env.host("/data/local/tmp/insets-ctl")) {
                    let _ = writeln!(f, "{arg}");
                }
            }
            // `cp:HOSTFILE=/guest/path`: a file of this machine put into the guest (a video for a player, 0644)
            "cp" => {
                if let Some((from, to)) = arg.split_once('=') {
                    let dest = env.host(to);
                    if let Some(d) = dest.parent() {
                        let _ = std::fs::create_dir_all(d);
                    }
                    let r = std::fs::copy(from, &dest);
                    eprintln!("  app-script {pkg}: cp {from} -> {to}: {:?}", r.map(|n| format!("{n} bytes")));
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o666));
                }
            }
            // `pip:expand` / `pip:close` / `pip:action 0` / `pip:stash 1` / `pip:request` / `pip:hide`: a line for rbserver's `--pip-ctl /data/local/tmp/rbpip.ctl`
            "pip" => {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(env.host("/data/local/tmp/rbpip.ctl")) {
                    let _ = writeln!(f, "pip {arg}");
                }
            }
            // `rbtest:appops set-mode 92 10123 pkg 0`: `rbtest ARGS` as the shell
            "rbtest" => {
                let mut v = vec![test, "--device", "/dev/binder"];
                v.extend(arg.split_whitespace());
                let (rc, out) = as_shell(env, &v);
                eprintln!("  app-script {pkg}: rbtest rc {rc} {}", out.lines().last().unwrap_or(""));
            }
            // `am:start com.x/.Main --ez edge true`: `rbtest am ...` as the shell (new launches with extras, force-stop)
            "am" => {
                let mut v = vec![test, "--device", "/dev/binder", "am"];
                v.extend(arg.split_whitespace());
                let (rc, out) = as_shell(env, &v);
                eprintln!("  app-script {pkg}: am rc {rc} {}", out.lines().last().unwrap_or(""));
            }
            other => eprintln!("  app-script {pkg}: unknown step {other:?}"),
        }
        if !matches!(cmd, "wait" | "shot" | "ctl") {
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
}

/// Ask rbserver's compositor for a readback (`RB_SF_DUMP`, `rbserver::framedump`) and copy the PNGs to `/out/shots/NAME/`
/// (the rig's `--out-dir`). Returns the layer report.
pub fn shot(env: &AndroidEnv, name: &str) -> Option<String> {
    let dir = env.host("/data/local/tmp/rbsfdump");
    let _ = std::fs::remove_file(dir.join("done"));
    if std::fs::write(dir.join("request"), b"1\n").is_err() {
        eprintln!("  SHOT {name}: no dump directory (rbserver without RB_SF_DUMP)");
        return None;
    }
    let t = Instant::now();
    while !dir.join("done").exists() {
        if t.elapsed() > Duration::from_secs(15) {
            eprintln!("  SHOT {name}: rbserver did not answer the request in 15 s");
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = std::path::Path::new("/out/shots").join(name);
    let _ = std::fs::create_dir_all(&out);
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let f = e.file_name();
            let f = f.to_string_lossy();
            if f.ends_with(".png") || f == "screen.txt" {
                if std::fs::copy(e.path(), out.join(&*f)).is_ok() {
                    n += 1;
                }
            }
        }
    }
    let rep = std::fs::read_to_string(dir.join("screen.txt")).unwrap_or_default();
    eprintln!("  SHOT {name}: {n} file(s) in /out/shots/{name}\n{}", rep.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n"));
    Some(rep)
}

/// The first rbserver log line after index `from` that contains `needle`, waiting up to `secs`.
fn wait_rbserver(from: usize, needle: &str, secs: u64) -> Option<String> {
    let t = Instant::now();
    loop {
        if let Some(l) = svc::captured("rbserver").into_iter().skip(from).find(|l| l.contains(needle)) {
            return Some(l);
        }
        if t.elapsed() > Duration::from_secs(secs) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The frame (left, top, right, bottom) of the newest input window whose name contains `name` in rbserver's `input: window list` lines
/// after index `from` (the dispatcher's window list: top-most first).
fn input_window_frame(from: usize, name: &str) -> Option<(i32, i32, i32, i32)> {
    let lines = svc::captured("rbserver");
    let l = lines.iter().skip(from).rev().find(|l| l.contains("input: window list") && l.contains(name))?;
    let i = l.find(name)?;
    let r = &l[i..];
    let f = |k: &str| field(r, k).map(|v| v as i32);
    Some((f("left: ")?, f("top: ")?, f("right: ")?, f("bottom: ")?))
}

/// One `requestPermissions` round: the suite app asks for `perm`, the permission controller's dialog is screenshot and answered by a
/// tap on its `button`-th button from the bottom (the dialog is a card of stacked buttons: Allow / Don't allow, or While using the app /
/// Only this time / Don't allow), and the decision must arrive in the app (`onRequestPermissionsResult`) and in the permission state.
#[allow(clippy::too_many_arguments)]
fn permission_round(env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks, perm: &str, button: usize, allow: bool, shot_name: &str) {
    let short = perm.rsplit('.').next().unwrap_or(perm);
    eprintln!("  --- {short}: tap button #{button} from the bottom, expecting {}", if allow { "granted" } else { "denied" });
    // the data disk keeps the app's grants from earlier runs: start every round from "not granted" (a granted permission shows no dialog)
    // (not after a denial: the second request of the same permission must find the state the user's "Don't allow" left)
    if tape.len() > 0 && !(perm.ends_with("CAMERA") && allow) {
        let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "revoke", SUITE, perm]);
        eprintln!("  pm revoke {short}: rc {rc} {}", out.trim());
        std::thread::sleep(Duration::from_secs(2));
    }
    // and without the user's earlier decisions (two denials in earlier runs make the request "fixed": no dialog)
    if !(perm.ends_with("CAMERA") && allow) {
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "pm", "reset-flags", SUITE, perm]);
    }
    let m = tape.len();
    let rbm = svc::captured("rbserver").len();
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "perm", "--es", "perm", perm]);
    let ui = wait_rbserver(rbm, "GrantPermissionsActivity -> Resumed", 40);
    c.check(ui.is_some(), &format!("{short}: the permission controller's GrantPermissionsActivity resumed (the dialog is on screen)"));
    if ui.is_some() {
        std::thread::sleep(Duration::from_secs(3));
        shot(env, shot_name);
        let (l, _t, r, b) = input_window_frame(rbm, "com.google.android.perm").unwrap_or((28, 622, 1052, 1717));
        let (x, y) = ((l + r) / 2, b - 177 - 157 * button as i32);
        eprintln!("  dialog frame bottom {b}: tap ({x},{y})");
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
    }
    let d = tape.wait(m, "DONE perm", 30);
    c.check(d.is_some(), &format!("{short}: onRequestPermissionsResult reached the app after the tap"));
    let res = tape.after(m).iter().find(|e| e.msg.starts_with("PERM onRequestPermissionsResult")).map(|e| e.msg.clone());
    eprintln!("  app: {res:?}");
    let granted = res.as_deref().is_some_and(|m| m.contains("granted=true") && m.contains("checkSelfPermission=true"));
    let denied = res.as_deref().is_some_and(|m| m.contains("granted=false") && m.contains("checkSelfPermission=false"));
    c.check(if allow { granted } else { denied }, &format!("{short}: the app saw the user's decision ({})", if allow { "granted" } else { "denied" }));
    let (_, chk) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "check", SUITE, perm]);
    c.check(chk.contains(if allow { "GRANTED" } else { "DENIED" }), &format!("{short}: the permission state changed: {}", chk.trim()));
    let (_, fl) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "flags", SUITE, perm]);
    eprintln!("  {}", fl.trim());
    for e in tape.after(m).iter().filter(|e| e.msg.starts_with("RESULT perm")) {
        c.check(e.msg.contains(" PASS"), &format!("app: {}", e.msg));
    }
    std::thread::sleep(Duration::from_secs(1));
}

/// With a NIC: let an app that talks to the network (F-Droid's repo update) run for `--stage7-secs`, print what its processes
/// log about it, take a screenshot every 30 s and report the network lines of rbserver.
fn watch_network_app(_o: &Opts, env: &AndroidEnv, tape: &Tape, m: usize, pkg: &str, secs: u64) {
    eprintln!("  --- network app {pkg}: watching {secs} s");
    let t = Instant::now();
    let mut shots = 0;
    let mut printed = 0;
    let mut cut = false;
    let keys = ["Repo", "repo", "index", "Index", "Download", "download", "UnknownHost", "ConnectException", "SocketTimeout", "SSL", "Network", "Worker", "Job", "http", "Exception"];
    let pids = |tape: &Tape| -> Vec<i32> {
        let mut v: Vec<i32> = tape.after(m).iter().filter(|e| e.msg.contains(pkg) && (e.msg.contains("Start proc") || e.msg.contains("Application"))).map(|e| e.pid).collect();
        v.sort();
        v.dedup();
        v
    };
    let _ = pids(tape);
    while t.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_secs(2));
        if t.elapsed().as_secs() / 30 >= shots {
            shot(env, &format!("{pkg}-t{:03}", t.elapsed().as_secs()));
            shots += 1;
        }
        let all = tape.after(m);
        if pkg == "org.fdroid.fdroid" && !cut && std::env::var_os("RB_NET_CUT_AFTER_INDEX").is_some() {
            // "Downloading https://f-droid.org/repo (78122646/78122646)": the whole index is local now
            let done = all.iter().any(|e| {
                e.tag == "o.f.r.RepoUpdateListener" && e.msg.contains("Downloading ") && e.msg.rsplit_once('(').and_then(|(_, t)| t.trim_end_matches(')').split_once('/')).is_some_and(|(a, b)| a == b && b.parse::<u64>().unwrap_or(0) > 10_000_000)
            });
            if done {
                cut = true;
                eprintln!("  --- the index (78 MB) is downloaded: taking eth0 down ({:?})", crate::net::set_link(false));
            }
        }
        for e in all.iter().skip(printed) {
            if e.tag == "AndroidRuntime" || e.prio >= 5 && keys.iter().any(|k| e.msg.contains(k)) || keys.iter().any(|k| e.msg.contains(k)) && (e.tag.contains("Fdroid") || e.tag.contains("FDroid") || e.tag.contains("fdroid") || e.tag.contains("Work") || e.tag.contains("Repo") || e.tag.contains("Http") || e.tag.contains("Download") || e.tag.contains("Index")) {
                eprintln!("  LOG {}", e.format().chars().take(260).collect::<String>());
            }
        }
        printed = all.len();
    }
    shot(env, &format!("{pkg}-final"));
    for l in svc::captured("rbserver").iter().filter(|l| l.contains("net:") || l.contains("default network") || l.contains("rbnetd") || l.contains("job") && l.contains(pkg)).take(60) {
        eprintln!("  [rbserver] {}", &l[..l.len().min(260)]);
    }
}

/// 8.8 The unprivileged installer flow: the suite app (an ordinary app with `REQUEST_INSTALL_PACKAGES`) installs `apk` through a
/// `PackageInstaller` session like F-Droid does. The shell is the test itself: rbserver's test prompt (`RB_SHELL_CONFIRM=accept`)
/// answers the confirmation request with `setPermissionsResult`.
fn drive_session_install(env: &AndroidEnv, test: &str, inst: &str, tape: &Tape, c: &mut Checks, rb0: usize, apk: &str, uid: i64) {
    eprintln!("\n=== STAGE 8.8: {SUITE} installs {apk} through a PackageInstaller session (REQUEST_INSTALL_PACKAGES, confirmation, update ownership)");
    let rbm = svc::captured("rbserver").len();
    // the data disk persists the AppOps of earlier runs: back to the default mode first
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "appops", "set-mode", "66", &uid.to_string(), SUITE, "3"]);
    // 1. before the user allows "install unknown apps": the app declares REQUEST_INSTALL_PACKAGES but may not install (default app-op mode)
    let m0 = tape.len();
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "install", "--es", "apk", "/nonexistent.apk"]);
    c.check(rc == 0, &format!("start the install step (no APK): {}", out.trim()));
    let can0 = tape.wait(m0, "INSTALL canRequestPackageInstalls=", 60);
    c.check(can0.as_ref().is_some_and(|e| e.msg.ends_with("false")), &format!("canRequestPackageInstalls() BEFORE the toggle (default AppOps mode): {:?}", can0.map(|e| e.msg)));
    // 2. the user's Settings toggle ("Allow from this source")
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "appops", "set-mode", "66", &uid.to_string(), SUITE, "0"]);
    c.check(rc == 0, &format!("IAppOpsService.setMode(REQUEST_INSTALL_PACKAGES, allow) by the shell: {}", out.trim()));
    let m = tape.len();
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity", "--es", "steps", "install", "--es", "apk", apk]);
    c.check(rc == 0, &format!("start the install step: {}", out.trim()));
    let can = tape.wait(m, "INSTALL canRequestPackageInstalls=", 60);
    c.check(can.as_ref().is_some_and(|e| e.msg.ends_with("true")), &format!("PackageManager.canRequestPackageInstalls() after the AppOps allow: {:?}", can.map(|e| e.msg)));
    let pend = tape.wait(m, "INSTALL status=-1", 90);
    c.check(pend.is_some(), &format!("commit(IntentSender) -> STATUS_PENDING_USER_ACTION with the confirm intent: {:?}", pend.map(|e| e.msg.chars().take(200).collect::<String>())));
    let fin = tape.wait(m, "INSTALL status=0", 120).or_else(|| tape.after(m).into_iter().find(|e| e.msg.starts_with("INSTALL status=") && !e.msg.starts_with("INSTALL status=-1")));
    c.check(fin.as_ref().is_some_and(|e| e.msg.starts_with("INSTALL status=0")), &format!("after the shell confirmed: STATUS_SUCCESS: {:?}", fin.as_ref().map(|e| e.msg.chars().take(200).collect::<String>())));
    let pkg = fin.as_ref().and_then(|e| e.msg.split("package=").nth(1)).and_then(|x| x.split_whitespace().next()).unwrap_or("").to_string();
    if !pkg.is_empty() && pkg != "null" {
        let (_, info) = as_shell(env, &[inst, "--device", "/dev/binder", "info", &pkg]);
        c.check(info.contains(&pkg) && !info.contains("not installed"), &format!("{pkg} is installed ({})", info.lines().next().unwrap_or("")));
        let (_, o) = as_shell(env, &["/system/bin/cmd", "package", "list", "packages", "-i", &pkg]);
        eprintln!("  cmd package list packages -i {pkg}: {}", o.trim());
    }
    for l in svc::captured("rbserver").iter().skip(rbm).filter(|l| l.contains("shell confirmation") || l.contains("test shell") || l.contains("install") && l.contains("session")).take(12) {
        eprintln!("  [rbserver] {}", &l[..l.len().min(260)]);
    }
}

fn mono_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

/// Stage 9: the interactive "show" stage (`tools/host/rbandroid-show.sh`, docs/NATIVE.md "Show"). Real services (stage >= 5), provisioning,
/// the `--ext-apk`s that are not installed yet, a launch of every `--app`, then it keeps running until the sandbox is killed (Ctrl-C of
/// the launcher) or `--keep S` ends it. While running it executes the lines appended to `/out/cmd` (`launch PKG[/Class]`, `stop PKG`,
/// `install /rbs/ext/x.apk`, `install-multiple A B ...`, `install-bundle PATH`), so more apps can be started without restarting the sandbox.
pub fn stage9(o: &Opts, env: &AndroidEnv, _reaper: &Reaper) -> i32 {
    let (Some(test), Some(inst)) = (&o.rbtest, &o.rbpm_install) else {
        eprintln!("rbinit: stage 9 needs --rbtest and --rbpm-install");
        return 1;
    };
    let (test, inst) = (test.to_str().unwrap(), inst.to_str().unwrap());
    let t0 = Instant::now();
    provision(env, test);
    let installed = |pkg: &str| as_shell(env, &[inst, "--device", "/dev/binder", "info", pkg]).0 == 0;
    for (i, apk) in o.ext_apks.iter().enumerate() {
        let p = apk.to_str().unwrap();
        // the i-th `--app` names the i-th APK's package: a warm /data that has it is not installed over again (dex2oat takes a while)
        if let Some(pkg) = o.apps.get(i).map(|a| a.split('/').next().unwrap_or(a)) {
            if installed(pkg) {
                eprintln!("SHOW {p}: {pkg} is installed already");
                continue;
            }
        }
        let t = Instant::now();
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", p]);
        eprintln!("SHOW install {p}: rc {rc} in {:.1}s: {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or(""));
    }
    // bundles (base + splits in ONE session); the (ext_apks.len() + j)-th `--app` names the j-th bundle's package
    for (j, b) in o.ext_bundles.iter().enumerate() {
        let p = b.to_str().unwrap();
        if let Some(pkg) = o.apps.get(o.ext_apks.len() + j).map(|a| a.split('/').next().unwrap_or(a)) {
            if installed(pkg) {
                eprintln!("SHOW {p}: {pkg} is installed already");
                continue;
            }
        }
        let t = Instant::now();
        let mut a = vec![inst, "--device", "/dev/binder", "--installer", "com.android.shell"];
        a.extend(o.install_args.iter().map(|s| s.as_str()));
        a.extend(["install-bundle", p]);
        let (rc, out) = as_shell(env, &a);
        for l in out.lines().filter(|l| !l.trim().is_empty()) {
            eprintln!("SHOW bundle {l}");
        }
        eprintln!("SHOW install-bundle {p}: rc {rc} in {:.1}s: {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or(""));
    }
    for g in &o.grants {
        if let Some((pkg, perm)) = g.split_once(':') {
            let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "pm", "grant", pkg, perm]);
            eprintln!("SHOW grant {pkg} {perm}: rc {rc} {}", out.trim());
        }
    }
    let launch = |what: &str| {
        let mut a = vec![test, "--device", "/dev/binder", "am", "launch", what];
        a.extend(o.launch_extra.iter().map(|s| s.as_str()));
        let (rc, out) = as_shell(env, &a);
        eprintln!("SHOW launch {what}: rc {rc} {}", out.trim());
    };
    for app in &o.apps {
        launch(app);
    }
    eprintln!("rbinit: SHOW READY after {:.1}s ({} app(s) launched); running until killed", t0.elapsed().as_secs_f32(), o.apps.len());
    // the control socket of the production sandbox (docs/INTEGRATION.md 3.3): `rbandroid install|remove|list|shell` on the host talk to it
    let stop = std::sync::atomic::AtomicBool::new(false);
    let cmd_loop = || -> i32 {
    let cmd = std::path::Path::new("/out/cmd");
    let mut seen = 0usize;
    loop {
        if o.keep > 0 && t0.elapsed() > Duration::from_secs(o.keep) {
            return 0;
        }
        if let Ok(text) = std::fs::read_to_string(cmd) {
            let lines: Vec<&str> = text.lines().collect();
            for l in lines.iter().skip(seen) {
                let (verb, arg) = l.trim().split_once(' ').unwrap_or((l.trim(), ""));
                match verb {
                    "launch" if !arg.is_empty() => launch(arg),
                    // `open PKG|- URI`: ACTION_VIEW in that app (or the default one), from an Android app's `.desktop` entry on the host desktop
                    "open" if !arg.is_empty() => {
                        let w: Vec<&str> = arg.split_whitespace().collect();
                        if let [pkg, uri] = w[..] {
                            let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "view", pkg, uri]);
                            eprintln!("SHOW open {uri} in {pkg}: rc {rc} {}", out.trim());
                        }
                    }
                    "stop" if !arg.is_empty() => {
                        as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", arg]);
                    }
                    // `install /rbs/ext/x.apk`, `install-multiple /rbs/ext/a.apk /rbs/ext/b.apk ...`, `install-bundle DIR|X.apkm|...`
                    "install" | "install-multiple" | "install-bundle" if !arg.is_empty() => {
                        let t = Instant::now();
                        let mut a = vec![inst, "--device", "/dev/binder", "--installer", "com.android.shell"];
                        a.extend(o.install_args.iter().map(|s| s.as_str()));
                        a.push(verb);
                        a.extend(arg.split_whitespace());
                        let (rc, out) = as_shell(env, &a);
                        for l in out.lines().filter(|l| !l.trim().is_empty()) {
                            eprintln!("SHOW {verb} {l}");
                        }
                        eprintln!("SHOW {verb} {arg}: rc {rc} in {:.1}s", t.elapsed().as_secs_f32());
                    }
                    // tools/bench: `am|input|sh ID ARGS...` runs rbtest am/input (or a shell script) as the shell uid and reports
                    // `BENCH-CMD ID t0=<ns> t1=<ns> rc=N` (CLOCK_MONOTONIC, the clock of rbsf's SFSTAT lines) + `BENCH-OUT ID line` per output line
                    // docs/GOOGLE.md: a screenshot of every window (`shot NAME` -> /out/shots/NAME/*.png) and the package manager's tool
                    // (`inst ID info|sig|list ARGS`, rbpm-install) as the shell uid, reported like the lines below
                    "shot" if !arg.is_empty() => {
                        shot(env, arg);
                    }
                    "inst" if arg.split_once(' ').is_some_and(|(id, a)| !id.is_empty() && !a.is_empty()) => {
                        let (id, a) = arg.split_once(' ').unwrap();
                        let mut v = vec![inst, "--device", "/dev/binder", "--installer", "com.android.shell"];
                        v.extend(a.split_whitespace());
                        let t0 = mono_ns();
                        let (rc, out) = as_shell(env, &v);
                        eprintln!("BENCH-CMD {id} t0={t0} t1={} rc={rc}", mono_ns());
                        for l in out.lines().filter(|l| !l.trim().is_empty()) {
                            eprintln!("BENCH-OUT {id} {l}");
                        }
                    }
                    // `rsh ID CMD...`: a shell as ROOT of the Android root (diagnostics: /proc/PID/task/*/{wchan,stack}, `kill -3 PID`), same BENCH-OUT lines
                    "rsh" if arg.split_once(' ').is_some_and(|(id, a)| !id.is_empty() && !a.is_empty()) => {
                        let (id, a) = arg.split_once(' ').unwrap();
                        let (rc, out) = match svc::run_in_root(&env.cfg.root, &["/system/bin/sh", "-c", a], &env.env, 0, 0, &[]) {
                            Ok((st, out)) => (st, out),
                            Err(e) => (-1, format!("{e}")),
                        };
                        eprintln!("BENCH-CMD {id} rc={rc}");
                        for l in out.lines().filter(|l| !l.trim().is_empty()) {
                            eprintln!("BENCH-OUT {id} {l}");
                        }
                    }
                    "am" | "input" | "pm" | "account" | "location" | "sh" if arg.split_once(' ').is_some_and(|(id, a)| !id.is_empty() && !a.is_empty()) => {
                        let (id, a) = arg.split_once(' ').unwrap();
                        let words: Vec<&str> = a.split_whitespace().collect();
                        let t0 = mono_ns();
                        let (rc, out) = if verb == "sh" {
                            as_shell(env, &["/system/bin/sh", "-c", a])
                        } else {
                            let mut v = vec![test, "--device", "/dev/binder", verb];
                            v.extend(words.iter().copied());
                            as_shell(env, &v)
                        };
                        let t1 = mono_ns();
                        eprintln!("BENCH-CMD {id} t0={t0} t1={t1} rc={rc}");
                        for l in out.lines().filter(|l| !l.trim().is_empty()) {
                            eprintln!("BENCH-OUT {id} {l}");
                        }
                    }
                    // `logd NEEDLE`: every logcat entry (of any app / service) whose tag or message contains NEEDLE, as `LOGD <line>` (hardware bridge tests:
                    // tools/android/boot/hw-test.sh reads the test app's `RBHW RESULT` lines this way)
                    "logd" if !arg.is_empty() => {
                        for e in env.logd.find(arg) {
                            eprintln!("LOGD {}", e.format());
                        }
                        eprintln!("LOGD-END {arg}");
                    }
                    "" => {}
                    _ => eprintln!("SHOW unknown command {l:?}"),
                }
            }
            seen = lines.len();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let tools = crate::ctl::Tools { test, inst, install_args: &o.install_args };
            crate::ctl::serve(env, &tools, "/out/ctl.sock", &stop);
        });
        let rc = cmd_loop();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        rc
    })
}


// ---------------------------------------------------------------------------------------------------------------------------------
// 8.7 picture-in-picture (docs/core/rbtask.md "Picture-in-picture"): enter / params / actions / stash / expand / close / auto-enter / request
// ---------------------------------------------------------------------------------------------------------------------------------

/// One line for `rbserver --pip-ctl` (the shell's controls of the PiP window: expand, close, an action, stash, move, hide = the user went home).
fn pipctl(env: &AndroidEnv, line: &str) {
    use std::io::Write;
    let f = env.host("/data/local/tmp/rbpip.ctl");
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::OpenOptions::new().create(true).append(true).open(&f).and_then(|mut h| writeln!(h, "{line}")) {
        Ok(()) => eprintln!("  pipctl: {line}"),
        Err(e) => eprintln!("  pipctl: cannot write {}: {e}", f.display()),
    }
}

/// The `WxHdp` of the newest `PIP onConfigurationChanged` / `onPictureInPictureModeChanged` line after `from`.
fn pip_dp(tape: &Tape, from: usize) -> Option<(i64, i64)> {
    tape.after(from).iter().rev().find_map(|e| {
        let m = e.msg.strip_prefix("PIP onConfigurationChanged ").or_else(|| e.msg.split("PIP onPictureInPictureModeChanged").nth(1).and_then(|r| r.split("multiWindow=").nth(1)))?;
        let dims = m.split_whitespace().find(|t| t.ends_with("dp"))?.trim_end_matches("dp");
        let (w, h) = dims.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    })
}

fn drive_pip(env: &AndroidEnv, test: &str, tape: &Tape, c: &mut Checks) {
    eprintln!("\n=== STAGE 8.7: picture-in-picture (enter, params, actions, stash, expand, close, auto-enter, request, an activity out of a bigger task)");
    let comp = format!("{SUITE}/.PipActivity");
    let start = |extra: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", comp.as_str()];
        a.extend_from_slice(extra);
        as_shell(env, &a)
    };
    let main_start = |extra: &[&str]| -> (i32, String) {
        let mut a = vec![test, "--device", "/dev/binder", "am", "start", "com.rubisco.test.suite/.MainActivity"];
        a.extend_from_slice(extra);
        as_shell(env, &a)
    };
    // -------- A. a single activity task enters PiP from its own call
    let (m, rb) = (tape.len(), svc::captured("rbserver").len());
    let (rc, _) = start(&["--es", "pipstep", "enter"]);
    c.check(rc == 0, "am start PipActivity (supportsPictureInPicture) --es pipstep enter");
    let ent = tape.wait(m, "PIP enter returned", 90);
    c.check(ent.as_ref().is_some_and(|e| e.msg.contains("returned true") && e.msg.contains("isInPip=true")), &format!("Activity.enterPictureInPictureMode -> true, isInPictureInPictureMode() true at once: {:?}", ent.map(|e| e.msg)));
    let mc = tape.wait(m, "PIP onPictureInPictureModeChanged inPip=true", 20);
    // the framework dispatches onPictureInPictureModeChanged first, onMultiWindowModeChanged(true) (the windowing mode is not fullscreen) right after
    let mw = tape.wait(m, "PIP onMultiWindowModeChanged true", 20);
    c.check(mc.as_ref().is_some_and(|e| e.msg.contains("isInPip=true")) && mw.is_some(), &format!("onPictureInPictureModeChanged(true) and onMultiWindowModeChanged(true) through the configuration's windowing mode: {:?} then {:?}", mc.as_ref().map(|e| e.msg.clone()), mw.map(|e| e.msg)));
    let pause = tape.wait(m, "PIP onPause", 20);
    c.check(pause.as_ref().is_some_and(|e| e.msg.contains("isInPip=true")), &format!("the PiP activity is PAUSED (not focusable), isInPictureInPictureMode() true inside onPause: {:?}", pause.map(|e| e.msg)));
    std::thread::sleep(Duration::from_secs(2));
    let stopped: Vec<String> = tape.after(m).iter().filter(|e| e.msg.starts_with("PIP onStop") || e.msg.starts_with("PIP onDestroy")).map(|e| e.msg.clone()).collect();
    c.check(stopped.is_empty(), &format!("a PiP activity is paused, not stopped, while it is on screen: {stopped:?}"));
    let dp = pip_dp(tape, m);
    c.check(dp.is_some_and(|(w, h)| w > 100 && w < 400 && h < 400 && (w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.1), &format!("the configuration the app got is the small 16:9 PiP window: {dp:?} dp (the display is 411x891 dp)"));
    let pinned = wait_rbserver(rb, "pip_changed", 10);
    c.check(pinned.as_ref().is_some_and(|l| l.contains("true")), &format!("the window manager and the shell were told: {:?}", pinned.map(|l| l.chars().take(120).collect::<String>())));
    // frames keep coming: the picture animates (the PiP window is visible)
    let r1 = svc::captured("rbserver").len();
    std::thread::sleep(Duration::from_secs(3));
    let frames = svc::captured("rbserver").iter().skip(r1).filter(|l| l.contains("sf: commit") && l.contains(SUITE)).count();
    c.check(frames >= 3, &format!("the PiP window is visible and drawing ({frames} frames in 3 s)"));
    shot(env, "pip-enter");

    // -------- B. controls: an action reaches the app through its PendingIntent, stash, params
    let m2 = tape.len();
    pipctl(env, "pip action 0");
    c.check(tape.wait(m2, "PIP action received index=0", 15).is_some(), "the PiP window's first RemoteAction fired its PendingIntent: the app's receiver ran (IIntentSender.send through rbpi)");
    pipctl(env, "pip action 1");
    c.check(tape.wait(m2, "PIP action received index=1", 15).is_some(), "the second RemoteAction too");
    pipctl(env, "pip stash 1");
    let st = tape.wait(m2, "PIP onPictureInPictureUiStateChanged stashed=true", 15);
    c.check(st.is_some(), "the stash state reached the activity (PipStateTransactionItem -> onPictureInPictureUiStateChanged)");
    pipctl(env, "pip stash 0");
    let m3 = tape.len();
    let _ = start(&["--es", "pipstep", "ratio"]);
    let rr = tape.wait(m3, "PIP ratio ", 20);
    c.check(rr.as_ref().is_some_and(|e| e.msg.contains("rejected") && e.msg.contains("Aspect ratio is too extreme")), &format!("setPictureInPictureParams with a 10:1 ratio throws IllegalArgumentException like Android: {:?}", rr.map(|e| e.msg)));
    let m4 = tape.len();
    let _ = start(&["--es", "pipstep", "params"]);
    c.check(tape.wait(m4, "PIP params set", 20).is_some(), "setPictureInPictureParams(9:16, no actions) accepted while pinned");
    std::thread::sleep(Duration::from_secs(2));
    let dp2 = pip_dp(tape, m4);
    c.check(dp2.is_some_and(|(w, h)| h > w && (w as f64 / h as f64 - 9.0 / 16.0).abs() < 0.1), &format!("the window followed the new aspect ratio: {dp2:?} dp"));
    shot(env, "pip-9x16");
    pipctl(env, "pip move 100 200");
    pipctl(env, "pip status");

    // -------- C. expand: back to the full window, resumed, the mode callback with false
    let m5 = tape.len();
    pipctl(env, "pip expand");
    let back = tape.wait(m5, "PIP onPictureInPictureModeChanged inPip=false", 20);
    c.check(back.as_ref().is_some_and(|e| e.msg.contains("isInPip=false")), &format!("expand: onPictureInPictureModeChanged(false): {:?}", back.map(|e| e.msg)));
    let res = tape.wait(m5, "PIP onResume isInPip=false", 20);
    c.check(res.is_some(), "expand: the activity is resumed again (focused, full window)");
    let dp3 = pip_dp(tape, m5);
    c.check(dp3.is_some_and(|(w, _)| w > 300), &format!("expand: the configuration is the full window again: {dp3:?} dp"));
    shot(env, "pip-expanded");

    // -------- D. close: the activity is finished (stopped and destroyed)
    let m6 = tape.len();
    let _ = start(&["--es", "pipstep", "enter"]);
    let _ = tape.wait(m6, "PIP onPictureInPictureModeChanged inPip=true", 30);
    std::thread::sleep(Duration::from_secs(1));
    let m7 = tape.len();
    pipctl(env, "pip close");
    let d = tape.wait(m7, "PIP onDestroy finishing=true", 20);
    c.check(d.is_some(), "close: the PiP activity was finished (onStop, onDestroy(finishing))");
    let stop_before_destroy = tape.after(m7).iter().position(|e| e.msg.starts_with("PIP onStop")).zip(tape.after(m7).iter().position(|e| e.msg.starts_with("PIP onDestroy"))).is_some_and(|(s, d)| s < d);
    c.check(stop_before_destroy, "close: onStop came before onDestroy");

    // -------- E. auto-enter: armed with setPictureInPictureParams(autoEnter), entered when the shell hides the window (the user went home)
    let m8 = tape.len();
    let _ = start(&["--es", "pipstep", "auto"]);
    c.check(tape.wait(m8, "PIP auto-enter armed", 60).is_some(), "setPictureInPictureParams(autoEnterEnabled) accepted");
    std::thread::sleep(Duration::from_secs(1));
    let m9 = tape.len();
    pipctl(env, "pip hide");
    let auto = tape.wait(m9, "PIP onPictureInPictureModeChanged inPip=true", 20);
    c.check(auto.is_some(), "auto-enter: the activity entered picture-in-picture when it left the screen");
    let ap = tape.wait(m9, "PIP onPause isInPip=true", 10);
    c.check(ap.is_some(), "auto-enter: isInPictureInPictureMode() is already true in onPause (PauseActivityItem.autoEnteringPip)");
    std::thread::sleep(Duration::from_secs(2));
    let evs: Vec<String> = tape.after(m9).iter().filter(|e| e.msg.starts_with("PIP on")).map(|e| e.msg.clone()).collect();
    c.check(!evs.iter().any(|e| e.starts_with("PIP onStop")), &format!("auto-enter: never stopped: {evs:?}"));
    pipctl(env, "pip close");
    let _ = tape.wait(m9, "PIP onDestroy finishing=true", 20);

    // -------- F. request: the system asks the activity (onPictureInPictureRequested), the app enters
    let m10 = tape.len();
    let _ = start(&["--es", "pipstep", "request"]);
    c.check(tape.wait(m10, "PIP request armed", 60).is_some(), "request armed");
    std::thread::sleep(Duration::from_secs(1));
    pipctl(env, "pip request");
    let rq = tape.wait(m10, "PIP onPictureInPictureRequested", 15);
    c.check(rq.is_some(), "requestPictureInPictureMode -> EnterPipRequestedItem -> Activity.onPictureInPictureRequested");
    c.check(tape.wait(m10, "PIP enter from request returned true", 15).is_some(), "the app entered picture-in-picture from onPictureInPictureRequested");
    pipctl(env, "pip close");
    let _ = tape.wait(m10, "PIP onDestroy finishing=true", 20);

    // -------- G. an activity of a task with company: the pinned task is a new one, the activity below is revealed, expand puts it back
    let m11 = tape.len();
    let (rc, _) = main_start(&["--es", "steps", "pipmulti"]);
    c.check(rc == 0, "MainActivity step pipmulti (starts PipActivity in its own task and enters PiP)");
    let en = tape.wait(m11, "PIP onPictureInPictureModeChanged inPip=true", 90);
    c.check(en.is_some(), "the PiP activity entered from a task with another activity below it");
    let below = tape.wait(m11, "MainActivity.onResume", 30);
    c.check(below.is_some(), "the activity below was revealed and resumed in its own task (the PiP activity moved to a new pinned task)");
    shot(env, "pip-multi");
    let m12 = tape.len();
    pipctl(env, "pip expand");
    c.check(tape.wait(m12, "PIP onResume isInPip=false", 30).is_some(), "expand: the activity went back to its task and is resumed on top");
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", SUITE]);
    eprintln!("=== STAGE 8.7 done");
}
