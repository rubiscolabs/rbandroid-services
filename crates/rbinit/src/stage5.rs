//! Stages 5R and 6: a REAL app started by the REAL services (docs/BOOT.md, docs/SYSTEM.md).
//!
//! Everything the app does is caused by a client acting as the shell (uid 2000, inside the Android root): the package is
//! installed through `IPackageInstaller` (`rbpm-install`), a service is started through `IActivityManager.startService`
//! (so the activity manager asks the zygote for the process), a broadcast reaches a manifest receiver, a content provider
//! is published, and (stage 6) an activity is started through `IActivityTaskManager.startActivity`, receives a touch
//! and a key, and asks for the keyboard.

use std::time::{Duration, Instant};

use crate::android_fs::AndroidEnv;
use crate::boot::{Opts, show_n};
use crate::svc::{self, Reaper};

pub const PKG: &str = "com.rubisco.test.hello";
const SHELL_UID: u32 = 2000;

/// Run a client binary of ours as the shell uid inside the Android root.
pub(crate) fn as_shell(env: &AndroidEnv, argv: &[&str]) -> (i32, String) {
    as_shell_for(env, argv, svc::RUN_TIMEOUT_S)
}

/// [`as_shell`] with a watchdog of `secs` seconds for the whole process group (long commands: CTS instrumentation).
pub(crate) fn as_shell_for(env: &AndroidEnv, argv: &[&str], secs: u32) -> (i32, String) {
    let mut e = env.env.clone();
    e.insert("RUST_BACKTRACE".into(), "1".into());
    match svc::run_in_root_for(&env.cfg.root, argv, &e, SHELL_UID, SHELL_UID, &[SHELL_UID, 3003], secs) {
        Ok((st, out)) => {
            eprintln!("--- shell$ {}: {}\n{}", argv[1..].join(" "), svc::describe_status(st), out.trim_end());
            (if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 }, out)
        }
        Err(e) => {
            eprintln!("--- shell$ {}: ERROR {e}", argv[1..].join(" "));
            (-1, String::new())
        }
    }
}

/// Wait until the Android log (all processes) has a line with `needle`; returns the formatted line.
pub fn wait_log(env: &AndroidEnv, needle: &str, secs: u64) -> Option<String> {
    let t = Instant::now();
    loop {
        if let Some(l) = env.logd.find(needle).first() {
            return Some(l.format());
        }
        if t.elapsed() > Duration::from_secs(secs) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) struct Checks {
    pub(crate) bad: u32,
    pub(crate) limits: u32,
}

impl Checks {
    /// A check that cannot pass in the VM for a known, documented reason (docs/SYSTEM.md "Where stage 6 stops").
    pub(crate) fn limit(&mut self, ok: bool, what: &str, why: &str) {
        if ok {
            eprintln!("CHECK ok   {what}");
        } else {
            eprintln!("LIMIT      {what}  <- {why}");
            self.limits += 1;
        }
    }
    pub(crate) fn check(&mut self, ok: bool, what: &str) {
        eprintln!("CHECK {} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.bad += 1;
        }
    }
}

pub(crate) fn dump_rbserver(from: usize, filters: &[&str]) {
    for (i, l) in svc::captured("rbserver").iter().enumerate().skip(from) {
        if filters.iter().any(|f| l.contains(f)) {
            eprintln!("  [rbserver] {}", &l[..l.len().min(300)]);
        }
    }
}

pub fn stage5(o: &Opts, env: &AndroidEnv, _reaper: &Reaper) -> i32 {
    let (Some(test), Some(inst)) = (&o.rbtest, &o.rbpm_install) else {
        eprintln!("rbinit: stage 5 needs --rbtest and --rbpm-install");
        return 1;
    };
    let (test, inst) = (test.to_str().unwrap(), inst.to_str().unwrap());
    let apk = o.apk.as_ref().map(|p| p.to_str().unwrap().to_string()).unwrap_or_default();
    let mut c = Checks { bad: 0, limits: 0 };
    let mark = svc::captured("rbserver").len();

    // 0. a clean slate (RB_STAGE5_FRESH=0 keeps an installed copy): the install below is then a FIRST install, the app starts "not launched" and its
    // first process start sends PACKAGE_FIRST_LAUNCH like on a new phone, right before the explicit broadcast that follows (docs/SYSTEM.md F70)
    if std::env::var("RB_STAGE5_FRESH").map_or(true, |v| v != "0") {
        let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "uninstall", PKG]);
        eprintln!("rbinit: stage 5 clean slate: uninstall {PKG}: rc {rc} {}", out.lines().last().unwrap_or(""));
    }

    // 1. the package manager installs the test APK (session API, as the shell's `pm install`): app data by installd, dexopt
    let t = Instant::now();
    let (rc, out) = as_shell(env, &[inst, "--device", "/dev/binder", "--installer", "com.android.shell", "install", &apk]);
    c.check(rc == 0, &format!("rbpm-install of {PKG} through IPackageInstaller ({:.1}s): {}", t.elapsed().as_secs_f32(), out.lines().last().unwrap_or("")));
    let (_, info) = as_shell(env, &[inst, "--device", "/dev/binder", "info", PKG]);
    c.check(!info.contains("not installed") && info.contains(PKG), "IPackageManager.getPackageInfo sees the installed package");

    // 2. start the service: IActivityManager.startService from the shell; the process is started BY rbserver (rbproc -> zygote)
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "startservice", &format!("{PKG}/.HelloService")]);
    c.check(rc == 0, &format!("startService accepted: {}", out.trim()));
    let app_oncreate = wait_log(env, "Application.onCreate pkg=", 25);
    c.check(app_oncreate.is_some(), &format!("Application.onCreate in the app process forked by the zygote at the activity manager's request: {:?}", app_oncreate));
    if app_oncreate.is_none() {
        banner_evidence(env, mark);
        eprintln!("rbinit: STAGE 5R FAILED: the app never reached Application.onCreate");
        return 1;
    }
    let legacy_http = wait_log(env, "legacy http: ", 10);
    c.check(legacy_http.as_deref().is_some_and(|l| l.contains("legacy http: loaded")), &format!("<uses-library org.apache.http.legacy required=false> reaches the app's class loader (ApplicationInfo.sharedLibraryInfos): {:?}", legacy_http));
    let storage = wait_log(env, "storage view: ", 10);
    c.check(storage.as_deref().is_some_and(|l| l.contains("dir=true") && l.contains("Download=true") && !l.contains("entries=-1")), &format!("the zygote's MountEmulatedStorage gave the app /storage/emulated/0 (the primary emulated volume, /data/media/0): {storage:?}"));
    let svc_create = wait_log(env, "HelloService.onCreate", 20);
    c.check(svc_create.is_some(), &format!("HelloService.onCreate (scheduleCreateService): {:?}", svc_create));
    let svc_cmd = wait_log(env, "HelloService.onStartCommand", 20);
    c.check(svc_cmd.is_some(), &format!("HelloService.onStartCommand (scheduleServiceArgs): {:?}", svc_cmd));

    // 3. a broadcast to the manifest receiver (the process is already running: rbbcast delivers through scheduleReceiver)
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "broadcast", &format!("{PKG}/.HelloReceiver"), "com.rubisco.test.hello.PING", "hello-from-shell"]);
    c.check(rc == 0, "broadcastIntent accepted");
    let rcv = wait_log(env, "HelloReceiver.onReceive", 20);
    c.check(rcv.is_some(), &format!("HelloReceiver.onReceive (rbbcast -> scheduleReceiver): {:?}", rcv));

    // 3b. a job: the app schedules it through IJobScheduler (the receiver does it), rbserver's JobScheduler binds HelloJobService
    // through the activity manager, calls IJobService.startJob (onStartJob in the app), the app answers IJobCallback (start ack,
    // jobFinished)
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "broadcast", &format!("{PKG}/.HelloReceiver"), "com.rubisco.test.hello.SCHEDULE_JOB", "job-payload"]);
    c.check(rc == 0, "broadcastIntent (SCHEDULE_JOB) accepted");
    let sched = wait_log(env, "JobScheduler.schedule ->", 20);
    c.check(sched.as_deref().is_some_and(|l| l.contains("-> 1 ")), &format!("IJobScheduler.schedule answered RESULT_SUCCESS: {sched:?}"));
    let started = wait_log(env, "HelloJobService.onStartJob", 30);
    c.check(started.as_deref().is_some_and(|l| l.contains("extra=job-payload")), &format!("JobService.onStartJob called through IJobService.startJob with the job's extras: {started:?}"));
    let finished = wait_log(env, "HelloJobService.jobFinished", 10);
    c.check(finished.is_some(), &format!("JobService.jobFinished sent back through IJobCallback: {finished:?}"));
    let done = (0..150).any(|_| {
        let ok = svc::captured("rbserver")[mark..].iter().any(|l| l.contains("misc: job") && l.contains("jobFinished"));
        if !ok {
            std::thread::sleep(Duration::from_millis(100));
        }
        ok
    });
    c.check(done, "rbserver's JobScheduler received IJobCallback.jobFinished from the app");

    // 4. stop the service, then the content provider through the activity manager
    let (_, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "stopservice", &format!("{PKG}/.HelloService")]);
    c.check(wait_log(env, "HelloService.onDestroy", 10).is_some(), "HelloService.onDestroy (stopService)");
    let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "provider", "com.rubisco.test.hello.provider"]);
    c.check(rc == 0, "getContentProviderExternal answered with a holder");
    c.check(wait_log(env, "HelloProvider.onCreate", 10).is_some(), "HelloProvider.onCreate (scheduleInstallProvider / publishContentProviders)");

    // 5. Android Keystore: keystore2 on the software KeyMint of the image (`boot.rs`): the platform's own client creates keys through
    // `android.system.keystore2.IKeystoreService/default` (what an app's AndroidKeyStore does). RB_NO_KEYSTORE=1 skips it.
    if env.cfg.root.join("system/bin/keystore_cli_v2").exists() && std::env::var("RB_NO_KEYSTORE").is_err() {
        std::thread::sleep(Duration::from_secs(3));
        let (rc, out) = as_shell_for(env, &["/system/bin/keystore_cli_v2", "generate", "--name=rbtest_key"], 60);
        c.check(rc == 0 && !out.contains("Unable to connect") && !out.contains("Failed"), &format!("keystore_cli_v2 generate (keystore2 + software KeyMint): rc {rc}: {}", out.lines().last().unwrap_or("")));
        // (brillo-platform-test aborts on its Keymaster-era HMAC-SHA*-16/32 cases, which KeyMint refuses by design: it is the AES / HMAC-64 keys that count)
        let (_, out) = as_shell_for(env, &["/system/bin/keystore_cli_v2", "brillo-platform-test"], 120);
        c.check(out.contains("AES-256-GCM Key Characteristics") && out.contains("HMAC-SHA256-64 Key Characteristics"), "keystore_cli_v2 brillo-platform-test: AES-256-GCM and HMAC-SHA256-64 keys created by keystore2");
        // an app's AndroidKeyStore: an EC key, then one with an attestation challenge, each signs and verifies
        let (rc, _) = as_shell(env, &[test, "--device", "/dev/binder", "am", "broadcast", &format!("{PKG}/.HelloReceiver"), "com.rubisco.test.hello.KEYSTORE", "x"]);
        c.check(rc == 0, "broadcastIntent (KEYSTORE) accepted");
        let k0 = wait_log(env, "HelloReceiver: keystore ec attest=0", 30);
        c.check(k0.as_deref().is_some_and(|l| l.contains("sigVerified=true")), &format!("AndroidKeyStore EC key: generate, sign, verify through keystore2: {k0:?}"));
        let k1 = wait_log(env, "HelloReceiver: keystore ec attest=1", 30);
        c.limit(k1.as_deref().is_some_and(|l| l.contains("sigVerified=true") && !l.contains("chain=0")), "AndroidKeyStore EC key with an attestation challenge", &format!("{k1:?}"));
    }

    banner_evidence(env, mark);
    if c.bad == 0 {
        eprintln!("rbinit: STAGE 5R OK: Application.onCreate, Service, manifest BroadcastReceiver and ContentProvider driven by the real rbserver");
        0
    } else {
        eprintln!("rbinit: STAGE 5R FAILED: {} check(s)", c.bad);
        1
    }
}

fn banner_evidence(env: &AndroidEnv, mark: usize) {
    eprintln!("\n=== STAGE 5R evidence: rbserver trace (activity manager, package manager) ===");
    dump_rbserver(mark, &["am:", "pm broadcast", "misc: job", "effects:", "UNIMPLEMENTED", "perm:"]);
    eprintln!("\n=== the app's own log (tag RbHello and process lifecycle) ===");
    for e in env.logd.snapshot().iter().filter(|e| e.tag == "RbHello" || e.msg.contains("Process") && e.msg.contains(PKG)) {
        eprintln!("  {}", e.format());
    }
}

pub fn stage6(o: &Opts, env: &AndroidEnv, _reaper: &Reaper) -> i32 {
    let Some(test) = &o.rbtest else { return 1 };
    let test = test.to_str().unwrap();
    let mut c = Checks { bad: 0, limits: 0 };
    let mark = svc::captured("rbserver").len();
    let (rc, out) = as_shell(env, &[test, "--device", "/dev/binder", "am", "start", &format!("{PKG}/.HelloActivity")]);
    c.check(rc == 0, &format!("IActivityTaskManager.startActivity: {}", out.trim()));
    for (needle, what) in [
        ("HelloActivity.onCreate", "Activity.onCreate (LaunchActivityItem through scheduleTransaction)"),
        ("HelloActivity.onStart", "Activity.onStart"),
        ("HelloActivity.onResume", "Activity.onResume (ResumeActivityItem)"),
    ] {
        let l = wait_log(env, needle, 40);
        c.check(l.is_some(), &format!("{what}: {:?}", l));
    }
    // the window manager side, observed in rbserver's trace: the app's ViewRootImpl opened a session (IWindowManager.openSession),
    // added the window (IWindowSession.addToDisplayAsUser), asked for a surface (relayout -> rbwm CreateLayer -> rbsf createSurface)
    std::thread::sleep(Duration::from_secs(3));
    let log: Vec<String> = svc::captured("rbserver").into_iter().skip(mark).collect();
    let has = |n: &str| log.iter().any(|l| l.contains(n));
    c.check(has("shell: WindowAdded"), "IWindowSession.addToDisplayAsUser: rbwm added the activity's window (shell effect WindowAdded)");
    c.check(has("sf: createSurface"), "relayout: rbwm CreateLayer -> SurfaceProvider -> rbsf ISurfaceComposerClient.createSurface (SurfaceControl built from the handle binder)");
    c.check(has("input: channel '"), "input channel created for the window (InputChannel pair: client end to the app, server end to rbinput)");
    c.check(has("input: effect FocusChanged"), "rbinput dispatcher focused the window (focus event published to the app's channel)");
    c.check(has("shell: ImeTargetChanged"), "rbwm made the window the IME target");
    // what the VM cannot do: the app's UI thread dies/blocks at its first buffer allocation (no gralloc HAL), after which nothing
    // the app would answer exists any more: focus, touch, keys, startInput
    let gl = env.logd.find("gralloc-mapper is missing").first().map(|l| l.format()).or_else(|| env.logd.find("Waited for hwservicemanager.ready").first().map(|l| l.format()));
    c.limit(gl.is_none(), "app allocates graphic buffers", &format!("STOP: {}", gl.clone().unwrap_or_default()));
    let wfocus = wait_log(env, "HelloActivity.onWindowFocusChanged true", 3);
    c.limit(wfocus.is_some(), "window focus reached the app", "its UI thread is blocked in the first dequeueBuffer (gralloc)");
    // the first frame: the app's buffer (allocated by our gralloc) travels BLAST -> rbsf -> the compositor host as an ImportBuffer
    let imported = svc::wait_line("rbserver", "sf: import buffer", Duration::from_secs(5)).is_some();
    if gl.is_none() {
        c.check(imported, "rbsf's Host got ImportBuffer: the app's first frame reached the compositor through finishDrawing/BLAST");
    } else {
        c.limit(imported, "rbsf's Host got ImportBuffer", "no gralloc HAL in this boot (RB_GRALLOC=0)");
    }
    let ime = svc::wait_line("rbserver", "START_INPUT", Duration::from_secs(3));
    c.limit(ime.is_some(), "input_method startInput reached the keyboard", "InputMethodManager runs on the UI thread, after window focus");
    let (_, out) = as_shell(env, &[test, "--device", "/dev/binder", "input", "tap", "540", "1200"]);
    c.check(out.contains("injectTouch"), "touch injected into rbinput (display coordinates, as the shell does)");
    let t = wait_log(env, "HelloActivity.onTouchEvent action=0", 3);
    c.limit(t.is_some(), "synthetic touch DOWN reached Activity.onTouchEvent", "the UI thread cannot read its input channel (see above); the event is queued for the window");
    let (_, _) = as_shell(env, &[test, "--device", "/dev/binder", "input", "text", "hi"]);
    let k = wait_log(env, "HelloActivity.dispatchKeyEvent", 3);
    c.limit(k.is_some(), "key events reached the activity", "same");
    // where is the UI thread? SIGQUIT makes ART dump every thread's stack into the log
    if let Some(pid) = env.logd.find("HelloActivity.onResume").first().map(|l| l.pid) {
        // SAFETY: plain kill(2) of a pid we started (we are pid 1 of the VM).
        unsafe { libc::kill(pid, libc::SIGQUIT) };
        std::thread::sleep(Duration::from_secs(3));
        let all: Vec<String> = env.logd.snapshot().iter().filter(|e| e.pid == pid).map(|e| e.msg.clone()).collect();
        // the dump arrives as one log message per chunk: search the text, not the entries
        let text = all.join("\n");
        if let Some(i) = text.find("\"main\" prio") {
            let frames: Vec<&str> = text[i..].lines().filter(|l| l.contains("native:") || l.contains("at ") || l.contains("\"main\"")).take(16).collect();
            eprintln!("rbinit: the app's UI thread after SIGQUIT (ART thread dump):\n    {}", frames.join("\n    "));
        } else {
            eprintln!("rbinit: no thread dump found for pid {pid}");
        }
    }
    std::thread::sleep(Duration::from_secs(1));
    eprintln!("\n=== STAGE 6 evidence: rbserver trace (window manager, surfaces, input, keyboard) ===");
    dump_rbserver(mark, &["wm:", "shell:", "UNIMPLEMENTED", "input:", "sf:", "ime:", "FACE"]);
    eprintln!("rbinit: STAGE 6: {} hard check(s) failed, {} documented limit(s)", c.bad, c.limits);
    let _ = show_n;
    if c.bad == 0 {
        0
    } else {
        eprintln!("rbinit: STAGE 6 incomplete: {} check(s) failed", c.bad);
        1
    }
}

// ======================================================================================================================
// Stage 7: real system apps of the image, launched through the launcher path (MAIN + LAUNCHER of the package).
// ======================================================================================================================

/// The default list (`--app PKG` replaces it): the Settings app and the apps whose providers it needs, simple UI apps, the browser
/// and the store.
pub const STAGE7_APPS: &[&str] = &[
    "com.android.settings",
    "com.google.android.contacts",
    "com.google.android.calendar",
    "com.google.android.deskclock",
    "com.android.camera2",
    "com.google.android.documentsui",
    "com.google.android.apps.photos",
    "com.google.android.apps.nexuslauncher",
    "com.android.chrome",
    "com.google.android.webview",
    "com.android.vending",
];

#[derive(Default)]
struct AppReport {
    pkg: String,
    installed: bool,
    uid: i64,
    launch_rc: i32,
    launch_out: String,
    starts: usize,
    deaths: usize,
    lifecycle: Vec<String>,
    crashes: Vec<String>,
    lookups: Vec<String>,
    /// looked up by the app and not published by anyone
    unpublished: Vec<String>,
    /// (service, code, name or "?", kind, count)
    missing: Vec<(String, u32, String, String, u64)>,
    resumed: bool,
    created: bool,
}

fn field<'a>(l: &'a str, key: &str) -> Option<&'a str> {
    let i = l.find(key)? + key.len();
    let rest = &l[i..];
    Some(rest.split(|c: char| c.is_whitespace() || c == ',' || c == ':' || c == ')').next().unwrap_or(""))
}

/// pids (in our pid namespace) whose `/proc/PID/comm` is `comm`, or, with `uid`, owned by that uid.
fn pids_where(comm: Option<&str>, uid: Option<u32>) -> Vec<i32> {
    let mut v = vec![];
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
            if let Some(c) = comm {
                // the main thread's `comm` is renamed by the binder thread pool: match the program in argv[0]
                let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let argv0 = String::from_utf8_lossy(cmd.split(|b| *b == 0).next().unwrap_or(&[])).into_owned();
                if argv0.rsplit('/').next() == Some(c) {
                    v.push(pid);
                }
            } else if let Some(u) = uid {
                let st = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
                if st.lines().find(|l| l.starts_with("Uid:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|x| x.parse::<u32>().ok()) == Some(u) {
                    v.push(pid);
                }
            }
        }
    }
    v
}

/// The number `kill(2)` takes for a pid read from `/proc`: rbinit's `/proc` is the outer namespace's (`NSpid:` lists the numbers from
/// the outer namespace to the innermost one, ours), while rbinit itself is pid 1 of the Android pid namespace.
fn ns_pid(path: &str, outer: i32) -> i32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|st| st.lines().find(|l| l.starts_with("NSpid:")).and_then(|l| l.split_whitespace().last().and_then(|x| x.parse().ok())))
        .unwrap_or(outer)
}

/// `/proc/PID/task/*/{comm,wchan,syscall}` of a process: works when the process cannot print (a signal-driven dump needs stderr and an
/// allocator that may be what is stuck). For read/recv/write-like syscalls the fd's link says what it waits on (socket / pipe / binder).
fn proc_tasks(label: &str, pid: i32) {
    let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
    let mut tids: Vec<i32> = rd.flatten().filter_map(|e| e.file_name().to_string_lossy().parse().ok()).collect();
    tids.sort();
    let st = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let sig: Vec<&str> = st.lines().filter(|l| l.starts_with("ShdPnd") || l.starts_with("SigCgt") || l.starts_with("SigIgn") || l.starts_with("SigBlk")).collect();
    eprintln!("rbinit: PROC {label} pid {pid}: {} threads; {}", tids.len(), sig.join(" "));
    for t in tids {
        let rd = |f: &str| std::fs::read_to_string(format!("/proc/{pid}/task/{t}/{f}")).unwrap_or_default().trim().to_string();
        let (comm, wchan, sc) = (rd("comm"), rd("wchan"), rd("syscall"));
        let f: Vec<&str> = sc.split_whitespace().collect();
        let what = match (f.first().copied(), f.get(1)) {
            (Some(n @ ("0" | "1" | "17" | "18" | "44" | "45" | "46" | "47" | "7" | "16" | "232" | "281")), Some(fd)) => {
                let fdn = i64::from_str_radix(fd.trim_start_matches("0x"), 16).unwrap_or(-1);
                let sysname = match n { "0" => "read", "1" => "write", "17" => "pread64", "18" => "pwrite64", "44" => "sendto", "45" => "recvfrom", "46" => "sendmsg", "47" => "recvmsg", "7" => "poll", "16" => "ioctl", "232" => "epoll_wait", _ => "epoll_pwait" };
                let link = std::fs::read_link(format!("/proc/{pid}/task/{t}/fd/{fdn}")).map(|p| p.display().to_string()).unwrap_or_default();
                format!("{sysname}(fd {fdn} {link})")
            }
            (Some("202"), Some(addr)) => format!("futex({addr})"),
            (Some(n), _) => format!("syscall {n}"),
            _ => "running".to_string(),
        };
        let tst = std::fs::read_to_string(format!("/proc/{pid}/task/{t}/status")).unwrap_or_default();
        let tsig: Vec<String> = tst.lines().filter(|l| l.starts_with("SigPnd") || l.starts_with("SigBlk")).map(|l| l.split_whitespace().collect::<Vec<_>>().join("=")).collect();
        eprintln!("rbinit: PROC   {t:>6} {comm:<16} {what} wchan={wchan} {}", tsig.join(" "));
    }
}

/// What is everybody doing? rbserver's own thread dump (SIGUSR2, `rbserver::threaddump`) and ART's SIGQUIT dump of the app's
/// processes; both go to the log that rbinit prints. Used when a launch call does not return or the activity never resumes.
pub(crate) fn dump_stuck(why: &str, uid: i64) {
    eprintln!("rbinit: STUCK ({why}): thread dumps of rbserver and of uid {uid}'s processes");
    let sp = pids_where(Some("rbserver"), None);
    for p in &sp {
        proc_tasks("rbserver", *p);
    }
    for z in ["zygote64", "rbinstalld"] {
        for p in pids_where(Some(z), None) {
            proc_tasks(z, p);
        }
    }
    eprintln!("rbinit: rbserver pids {sp:?}; uid {uid} pids {:?}", if uid >= 0 { pids_where(None, Some(uid as u32)) } else { vec![] });
    for p in sp {
        let ip = ns_pid(&format!("/proc/{p}/status"), p);
        // SAFETY: plain kill(2) of a process we started.
        let rc = unsafe { libc::kill(ip, libc::SIGUSR2) };
        eprintln!("rbinit: kill({ip} [outer {p}], SIGUSR2) = {rc} ({})", std::io::Error::last_os_error());
        // also straight at its `rbdump` thread: a process-directed signal goes to a thread that has it unblocked
        if let Ok(rd) = std::fs::read_dir(format!("/proc/{p}/task")) {
            for e in rd.flatten() {
                let tid: i32 = e.file_name().to_string_lossy().parse().unwrap_or(0);
                if std::fs::read_to_string(format!("/proc/{p}/task/{tid}/comm")).is_ok_and(|c| c.trim() == "rbdump") {
                    let itid = ns_pid(&format!("/proc/{p}/task/{tid}/status"), tid);
                    // SAFETY: tgkill of a thread of that process.
                    let rc = unsafe { libc::syscall(libc::SYS_tgkill, ip, itid, libc::SIGUSR2) };
                    eprintln!("rbinit: tgkill({ip}, {itid}, SIGUSR2) = {rc}");
                }
            }
        }
    }
    if uid >= 0 {
        // not our own servers (rbserver, rbservicemanager, rbinstalld... run as uid 1000 too: SIGQUIT would kill them)
        let is_ours = |p: &i32| {
            let cmd = std::fs::read(format!("/proc/{p}/cmdline")).unwrap_or_default();
            let argv0 = String::from_utf8_lossy(cmd.split(|b| *b == 0).next().unwrap_or(&[])).into_owned();
            argv0.rsplit('/').next().is_some_and(|n| n.starts_with("rb"))
        };
        for p in pids_where(None, Some(uid as u32)).into_iter().filter(|p| !is_ours(p)) {
            // SAFETY: plain kill(2) of an app process.
            unsafe { libc::kill(ns_pid(&format!("/proc/{p}/status"), p), libc::SIGQUIT) };
        }
    }
    std::thread::sleep(Duration::from_secs(6));
}

/// Does a CLIENT (`IContentProvider.call(GET_global)` through the activity manager's provider holder: what `Settings.Global.getInt` does) see what
/// `cmd settings` (the `settings` service the provider registered itself) sees? They differ when the system process holds TWO SettingsProvider
/// instances (docs/SYSTEM.md F50: "Device is not provisioned" as the first app after a fresh disk). Prints the probe lines and an INCONSISTENT warning.
fn probe_settings_client(env: &AndroidEnv, label: &str) {
    let c = "/system/bin/content";
    let value = |out: &str| out.split("value=").nth(1).map(|v| v.trim_end_matches(|ch| ch == '}' || ch == ']' || ch == ' ' || ch == '\n').split(',').next().unwrap_or("").to_string());
    let mut agree = true;
    for (table, key) in [("global", "device_provisioned"), ("secure", "user_setup_complete")] {
        let uri = format!("content://settings/{table}");
        let method = format!("GET_{table}");
        let (rc, out) = as_shell(env, &[c, "call", "--uri", &uri, "--method", &method, "--arg", key, "--extra", "_track_generation:s:x"]);
        let (grc, got) = as_shell(env, &["/system/bin/cmd", "settings", "get", table, key]);
        let (client, service) = (value(&out), got.trim().to_string());
        eprintln!("rbinit: client probe ({label}) {table}/{key}: content call rc {rc} -> {client:?}; cmd settings rc {grc} -> {service:?}");
        agree &= client.as_deref() == Some(service.as_str());
    }
    if !agree {
        eprintln!("rbinit: client probe ({label}) INCONSISTENT: the activity manager's settings provider and the settings service differ (two SettingsProvider instances: docs/SYSTEM.md F50)");
    }
}

pub fn stage7(o: &Opts, env: &AndroidEnv, _reaper: &Reaper) -> i32 {
    let (Some(test), Some(inst)) = (&o.rbtest, &o.rbpm_install) else { return 1 };
    let (test, inst) = (test.to_str().unwrap(), inst.to_str().unwrap());
    let apps: Vec<String> = if o.apps.is_empty() { STAGE7_APPS.iter().map(|s| s.to_string()).collect() } else { o.apps.clone() };
    let mut reports: Vec<AppReport> = vec![];
    // provisioning: what Setup Wizard would have done. The real SettingsProvider (process `system`) answers `cmd settings`
    // through the `settings` service it registers itself, so start it first.
    let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "provider", "settings"]);
    let _ = wait_log(env, "SettingsState: ", 10);
    std::thread::sleep(Duration::from_secs(1));
    // `cmd settings put` talks to the provider of process `system`, which on a cold data disk is still starting (a put that times out
    // or reaches a provider whose state is not loaded leaves the device unprovisioned: apps then show their setup flows): put, read
    // back, retry. Everything an app reads from this provider afterwards (`Settings.Global.DEVICE_PROVISIONED`) is 1.
    for (ns, k) in [("global", "device_provisioned"), ("secure", "user_setup_complete")] {
        for attempt in 1..=4 {
            let (rc, out) = as_shell(env, &["/system/bin/cmd", "settings", "put", ns, k, "1"]);
            let (grc, got) = as_shell(env, &["/system/bin/cmd", "settings", "get", ns, k]);
            eprintln!("rbinit: provisioning {ns}/{k}=1 (attempt {attempt}): put rc {rc} {}; read back rc {grc} {:?}", out.trim(), got.trim());
            if rc == 0 && grc == 0 && got.trim() == "1" {
                break;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }
    probe_settings_client(env, "after provisioning, before the first launch");
    // one dump of the idle server: proves the dump path works on this boot (a stuck app's dump is then meaningful) and is the baseline
    // to compare with (threads waiting on a mutex there are the interesting ones)
    if std::env::var_os("RB_NO_STUCK_DUMP").is_none() {
        dump_stuck("baseline before the first launch", -1);
    }
    for app in &apps {
        // `PKG` launches MAIN+LAUNCHER of the package; `PKG/Class` launches that component (a package with several launcher
        // aliases would otherwise open the system chooser, which is what a launcher never does: it starts a component)
        let launch_target = app.clone();
        let pkg = &app.split('/').next().unwrap_or(app).to_string();
        let mut r = AppReport { pkg: pkg.clone(), launch_rc: -1, uid: -1, ..Default::default() };
        eprintln!("\n=== STAGE 7: {pkg}");
        let (rc, out) = {
            let mut e = env.env.clone();
            e.insert("RUST_BACKTRACE".into(), "1".into());
            match svc::run_in_root(&env.cfg.root, &[inst, "--device", "/dev/binder", "info", pkg], &e, SHELL_UID, SHELL_UID, &[SHELL_UID, 3003]) {
                Ok((st, out)) => (if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 }, out),
                Err(_) => (-1, String::new()),
            }
        };
        r.installed = rc == 0;
        if !r.installed {
            reports.push(r);
            continue;
        }
        r.uid = out.split("uid:").nth(1).and_then(|x| x.split_whitespace().next()).and_then(|x| x.parse().ok()).unwrap_or(-1);
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "debug", "counts", "-1"]);
        let mark = svc::captured("rbserver").len();
        let smark = svc::captured("rbsm").len();
        let mut largv = vec![test, "--device", "/dev/binder", "am", "launch", launch_target.as_str()];
        largv.extend(o.launch_extra.iter().map(|s| s.as_str()));
        let (rc, out) = as_shell(env, &largv);
        r.launch_rc = rc;
        r.launch_out = out.trim().to_string();
        let t = Instant::now();
        let mut resumed_at: Option<Instant> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let lines: Vec<String> = svc::captured("rbserver").into_iter().skip(mark).collect();
            let up = format!("uid={} ", r.uid);
            let deaths = lines.iter().filter(|l| l.contains("process died") && l.contains(&up)).count();
            if lines.iter().any(|l| l.contains("task: activity#") && l.contains(&format!("{pkg}/")) && l.contains("-> Resumed")) && resumed_at.is_none() {
                resumed_at = Some(Instant::now());
            }
            if resumed_at.is_some_and(|x| x.elapsed() > Duration::from_secs(4)) || deaths >= 3 || t.elapsed() > Duration::from_secs(o.stage7_secs.max(10)) || rc != 0 {
                break;
            }
        }
        if resumed_at.is_none() {
            probe_settings_client(env, &format!("{pkg} not resumed"));
            // what does the provider say now? (an app that sees DEVICE_PROVISIONED=0 exits at once: "Device is not provisioned")
            for (ns, k) in [("global", "device_provisioned"), ("secure", "user_setup_complete")] {
                let (grc, got) = as_shell(env, &["/system/bin/cmd", "settings", "get", ns, k]);
                eprintln!("rbinit: {pkg} not resumed: provider says {ns}/{k} = {:?} (rc {grc}); app log: {:?}", got.trim(), env.logd.find("not provisioned").first().map(|l| l.format()));
            }
        }
        if resumed_at.is_none() && std::env::var_os("RB_NO_STUCK_DUMP").is_none() {
            dump_stuck(if rc != 0 { "am launch did not return" } else { "never resumed" }, r.uid);
        }
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "debug", "counts", &r.uid.to_string()]);
        std::thread::sleep(Duration::from_millis(300));
        let lines: Vec<String> = svc::captured("rbserver").into_iter().skip(mark).collect();
        let slines: Vec<String> = svc::captured("rbsm").into_iter().skip(smark).collect();
        let up = format!("uid={} ", r.uid);
        r.starts = lines.iter().filter(|l| l.contains("process attached") && l.contains(&up)).count();
        r.deaths = lines.iter().filter(|l| l.contains("process died") && l.contains(&up)).count();
        for l in &lines {
            if l.contains("task: activity#") && l.contains(&format!("{pkg}/")) {
                let st = l.split("-> ").nth(1).unwrap_or("").to_string();
                let comp = l.split(' ').nth(3).unwrap_or("").to_string();
                r.lifecycle.push(format!("{} {st}", comp.rsplit('/').next().unwrap_or("")));
                r.created = true;
                if st.starts_with("Resumed") {
                    r.resumed = true;
                }
            }
            if l.contains("application crash") && l.contains(&up) {
                r.crashes.push(l.split("crash ").nth(1).unwrap_or(l).chars().take(220).collect());
            }
        }
        for l in &slines {
            if l.contains(&up) {
                if let Some(n) = l.split('"').nth(1) {
                    if !r.lookups.contains(&n.to_string()) {
                        r.lookups.push(n.to_string());
                    }
                    if (l.contains("not found") || l.contains("null")) && !r.unpublished.contains(&n.to_string()) {
                        r.unpublished.push(n.to_string());
                    }
                }
            }
        }
        // the methods answered neutrally / not at all, by frequency (names from the one-time FACE / UNIMPLEMENTED lines)
        let mut names: std::collections::HashMap<(String, u32), (String, String)> = Default::default();
        for l in svc::captured("rbserver") {
            if let Some(i) = l.find("FACE ") {
                let rest = &l[i + 5..];
                let service = rest.split(' ').next().unwrap_or("").to_string();
                let after = rest.split(") ").nth(1).unwrap_or("");
                let name = after.split(' ').next().unwrap_or("?").to_string();
                let code: u32 = field(after, "code=").and_then(|c| c.parse().ok()).unwrap_or(0);
                let kind = if after.contains("NEUTRAL") { "neutral" } else if after.contains("throws") { "throws" } else { "accepted" };
                names.insert((service, code), (name, kind.to_string()));
            } else if let Some(i) = l.find("UNIMPLEMENTED ") {
                let rest = &l[i + 14..];
                let service = rest.split(' ').next().unwrap_or("").to_string();
                let code: u32 = field(rest, "code=").and_then(|c| c.parse().ok()).unwrap_or(0);
                names.insert((service, code), ("?".into(), "unimplemented".into()));
            }
        }
        for l in &lines {
            if let Some(i) = l.find("COUNT ") {
                let rest = &l[i + 6..];
                let mut it = rest.split(' ');
                let _uid = it.next();
                let service = it.next().unwrap_or("").to_string();
                let code: u32 = field(rest, "code=").and_then(|c| c.parse().ok()).unwrap_or(0);
                let n: u64 = field(rest, " n=").and_then(|c| c.parse().ok()).unwrap_or(0);
                if let Some((name, kind)) = names.get(&(service.clone(), code)) {
                    if kind != "accepted" {
                        r.missing.push((service, code, name.clone(), kind.clone(), n));
                    }
                }
            }
        }
        r.missing.sort_by(|a, b| b.4.cmp(&a.4));
        eprintln!("  launch: rc={} {}", r.launch_rc, r.launch_out);
        eprintln!("  process starts={} deaths={} lifecycle={:?}", r.starts, r.deaths, r.lifecycle);
        for c in &r.crashes {
            eprintln!("  CRASH {c}");
        }
        eprintln!("  services looked up: {}", r.lookups.join(" "));
        eprintln!("  looked up and NOT published: {}", r.unpublished.join(" "));
        for (s, c, n, k, cnt) in r.missing.iter().take(12) {
            eprintln!("  {k:13} {cnt:5}x {s}.{n} (code {c})");
        }
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "remove-tasks"]);
        let _ = as_shell(env, &[test, "--device", "/dev/binder", "am", "force-stop", pkg]);
        std::thread::sleep(Duration::from_millis(500));
        reports.push(r);
    }
    // summary
    eprintln!("\n=== STAGE 7 summary: how far each app got");
    eprintln!("{:46} {:>5} {:>7} {:>6} {:>8} {:>8}", "package", "uid", "starts", "deaths", "created", "resumed");
    let mut agg: std::collections::HashMap<(String, String), (u64, String)> = Default::default();
    for r in &reports {
        if !r.installed {
            eprintln!("{:46} not installed", r.pkg);
            continue;
        }
        eprintln!("{:46} {:>5} {:>7} {:>6} {:>8} {:>8}  {}", r.pkg, r.uid, r.starts, r.deaths, r.created, r.resumed, r.crashes.first().map(|c| c.chars().take(90).collect::<String>()).unwrap_or_default());
        for (s, _c, n, k, cnt) in &r.missing {
            let e = agg.entry((s.clone(), n.clone())).or_insert((0, k.clone()));
            e.0 += cnt;
        }
    }
    let mut unp: std::collections::HashMap<String, usize> = Default::default();
    for r in &reports {
        for n in &r.unpublished {
            *unp.entry(n.clone()).or_default() += 1;
        }
    }
    let mut uv: Vec<_> = unp.into_iter().collect();
    uv.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    eprintln!("services looked up and not published (apps asking): {:?}", uv);
    let mut v: Vec<_> = agg.into_iter().collect();
    v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    eprintln!("top missing/neutral methods over all apps:");
    for ((s, n), (cnt, k)) in v.iter().take(25) {
        eprintln!("  {cnt:6}x {k:13} {s}.{n}");
    }
    let resumed = reports.iter().filter(|r| r.resumed).count();
    eprintln!("rbinit: STAGE 7: {resumed}/{} apps reached Activity resumed; {} created", reports.len(), reports.iter().filter(|r| r.created).count());
    0
}
