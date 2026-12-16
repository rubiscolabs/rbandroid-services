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
use crate::stage5::{as_shell, dump_rbserver, Checks};
use crate::svc::{self, Reaper};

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
    if installed_suite && uid >= 10000 {
        drive_suite(o, env, test, &tape, &mut c, rb0, uid);
    } else if !o.install_apks.is_empty() {
        eprintln!("rbinit: suite app not installed: skipping its drive");
    }

    if installed_suite && uid >= 10000 {
        drive_storage(env, test, &tape, &mut c, rb0, uid);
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

/// Oracle mode, conformance level (docs/ORACLE.md section 4): `/rbs/cts-plan.txt` lines `install PATH` and `instrument NAME TIMEOUT COMPONENT CLASS [ARGS...]`;
/// the raw `am instrument -w -r` output of each goes to `/out/cts-NAME.raw` (parsed on the host by tools/oracle/cts-parse.py).
fn oracle_cts(env: &AndroidEnv, test: &str, inst: &str) {
    let Ok(plan) = std::fs::read_to_string("/rbs/cts-plan.txt") else {
        return;
    };
    for l in plan.lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w.as_slice() {
            ["install", path, ..] => {
                let t = Instant::now();
                let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", path]);
                eprintln!("ORACLE-CTS install {path}: rc {rc} {:.1}s {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or(""));
            }
            ["instrument", name, secs, comp, class, rest @ ..] => {
                let t = Instant::now();
                let mut a: Vec<&str> = vec!["/system/bin/timeout", "-s", "KILL", secs, test, "--device", "/dev/binder", "am", "instrument", "-w", "-r", "-e", "class", class];
                a.extend_from_slice(rest);
                a.push(comp);
                let (rc, out) = as_shell(env, &a);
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
    for (x, y) in [(180, 2230), (540, 2230), (900, 2230), (540, 1100), (540, 400)] {
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", &x.to_string(), &y.to_string()]);
        std::thread::sleep(Duration::from_millis(1500));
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
/// `install /rbs/ext/x.apk`), so more apps can be started without restarting the sandbox.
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
                    "stop" if !arg.is_empty() => {
                        as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", arg]);
                    }
                    "install" if !arg.is_empty() => {
                        as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", arg]);
                    }
                    // tools/bench: `am|input|sh ID ARGS...` runs rbtest am/input (or a shell script) as the shell uid and reports
                    // `BENCH-CMD ID t0=<ns> t1=<ns> rc=N` (CLOCK_MONOTONIC, the clock of rbsf's SFSTAT lines) + `BENCH-OUT ID line` per output line
                    "am" | "input" | "sh" if arg.split_once(' ').is_some_and(|(id, a)| !id.is_empty() && !a.is_empty()) => {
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
                    "" => {}
                    _ => eprintln!("SHOW unknown command {l:?}"),
                }
            }
            seen = lines.len();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
