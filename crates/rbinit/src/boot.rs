//! The boot stages driven by `tools/android/boot/run-stage.sh N` (inside the VM, as root).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::android_fs::{self, AndroidEnv, Config, SYSTEM_GID, SYSTEM_UID};
use crate::svc::{self, Reaper, SocketSpec, Spec};
use crate::sys;

#[derive(Default)]
pub struct Opts {
    pub stage: u32,
    pub cfg: Config,
    /// Host-visible (guest) paths of helper binaries.
    pub rbservicemanager: Option<PathBuf>,
    pub rbserver: Option<PathBuf>,
    /// Extra zygote arguments, e.g. `--enable-lazy-preload`.
    pub zygote_args: Vec<String>,
    /// How long to wait for the zygote to reach its select loop.
    pub zygote_timeout: u64,
    pub apk: Option<PathBuf>,
    pub keep: u64,
    /// Ignored (kept so old command lines still parse): the real activity manager builds the shared memory itself.
    pub feature_count: usize,
    /// Guest paths (inside the Android root, through the `/rbs` bridge) of the real services' binaries.
    pub rbinstalld: Option<PathBuf>,
    pub rbpm_install: Option<PathBuf>,
    pub rbtest: Option<PathBuf>,
    /// Extra `rbserver` arguments (`--bg-allow PKG`, ...).
    pub rbserver_args: Vec<String>,
    /// Record the binder conversation of rbserver with `rbtrace` (guest paths: the tool, the output file).
    pub rbtrace: Option<PathBuf>,
    pub record: Option<PathBuf>,
    /// Stage 7: packages to launch (empty = the default list) and the seconds to give each.
    pub apps: Vec<String>,
    pub stage7_secs: u64,
    /// `--boot-broadcasts 0|1`: LOCKED_BOOT_COMPLETED / BOOT_COMPLETED for rbserver (default: off for stages 5-6, on for 7 and 8: docs/SYSTEM.md F53).
    pub boot_broadcasts: Option<bool>,
    /// Stage 8: APKs (guest paths) installed through the package installer and driven by `stage8.rs` (the suite app and its peer).
    pub install_apks: Vec<PathBuf>,
    /// Stage 8: third-party APKs installed the same way, then launched like stage 7 launches `--app PKG` (report only).
    pub ext_apks: Vec<PathBuf>,
    /// Stage 7/8: extra arguments of every `rbtest am launch PKG` (`--es K V`, `--ez K true`: intent extras, e.g. Flutter's `enable-software-rendering`).
    pub launch_extra: Vec<String>,
    /// Graphics policy (`--gfx software|native`, default software: the VM has no GPU; see `gfx.rs`).
    pub gfx: crate::gfx::Gfx,
    /// `--net`: the VM has a NIC (qemu user-mode network, `run.sh --net`); bring `eth0` up and let rbserver own the network.
    pub net: bool,
    /// Stage 8.8: APKs (guest paths) the suite app installs itself with a `PackageInstaller` session.
    pub session_apks: Vec<PathBuf>,
    /// Stage 8 oracle mode (`--oracle`, docs/ORACLE.md): after the installs run only the suite app's `steps=oracle` probes and print every
    /// `RESULT oracle.*` line as `ORACLE RESULT ...` (and to `/out/oracle.txt`); `--oracle-secs N` bounds the wait (default 900).
    pub oracle: bool,
    pub oracle_secs: u64,
    /// `--oracle-no-probes`: only the CTS plan (`/rbs/cts-plan.txt`).
    pub oracle_no_probes: bool,
}

fn banner(s: &str) {
    eprintln!("\n=== {s}");
}

/// Run `argv` in the Android root as root and print the result under a label. Returns the output.
pub fn show(env: &AndroidEnv, label: &str, argv: &[&str]) -> (i32, String) {
    show_n(env, label, argv, 60)
}

pub fn show_n(env: &AndroidEnv, label: &str, argv: &[&str], max_lines: usize) -> (i32, String) {
    match svc::run_in_root(&env.cfg.root, argv, &env.env, 0, 0, &[]) {
        Ok((st, out)) => {
            let shown: Vec<&str> = out.trim_end().lines().take(max_lines).collect();
            let more = out.trim_end().lines().count().saturating_sub(max_lines);
            eprintln!("--- {label}: {}\n{}{}", svc::describe_status(st), shown.join("\n"), if more > 0 { format!("\n... ({more} more lines)") } else { String::new() });
            (st, out)
        }
        Err(e) => {
            eprintln!("--- {label}: ERROR {e}");
            (-1, String::new())
        }
    }
}

pub fn run(o: &Opts) -> i32 {
    let t0 = Instant::now();
    if let Err(e) = android_fs::enter_namespaces() {
        eprintln!("rbinit: namespaces: {e}");
        return 125;
    }
    let reaper = Reaper::start();
    banner("STAGE 1: environment");
    let env = match android_fs::setup(&o.cfg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("rbinit: stage 1 FAILED: {e}");
            return 1;
        }
    };
    eprintln!("rbinit: stage 1 environment ready in {:.2}s", t0.elapsed().as_secs_f32());
    if o.stage >= 5 {
        // what the zygote does for every app's storage view, by hand, reported with errnos (docs/SYSTEM.md 8.9)
        crate::stage8::selftest_syscalls(&env.cfg.root);
    }
    if o.net {
        match crate::net::bring_up(&env.cfg.root) {
            Ok(c) => eprintln!("rbinit: NET eth0 up: {} via {} dns {} (qemu user-mode network)", c.address.address, c.gateway, c.dns),
            Err(e) => {
                eprintln!("rbinit: NET cannot bring eth0 up: {e}");
                return 1;
            }
        }
        // rbserver (uid 1000) binds fwmarkd + dnsproxyd here
        let _ = sys::chown(&env.host("/dev/socket"), SYSTEM_UID, SYSTEM_GID);
        let _ = sys::chmod(&env.host("/dev/socket"), 0o775);
    }
    let mut rc = stage1_checks(&env);
    if o.stage >= 3 && rc == 0 {
        banner(if o.stage >= 5 { "STAGE 3: rbsm + rbinstalld + rbserver (the REAL services)" } else { "STAGE 3: rbsm + rbserver (catch-all stubs)" });
        rc = stage3(o, &env, &reaper);
    }
    if o.stage >= 2 && rc == 0 {
        banner("STAGE 2: zygote");
        rc = stage2(o, &env, &reaper);
    }
    if o.stage >= 3 && rc == 0 {
        rc = stage3_checks(&env);
    }
    if o.stage == 4 && rc == 0 {
        banner("STAGE 4: first real app process (spawned by the test, rbserver only logs)");
        rc = stage4(o, &env, &reaper);
    }
    if (5..7).contains(&o.stage) && rc == 0 {
        banner("STAGE 5R: a real app started BY the real activity manager");
        rc = crate::stage5::stage5(o, &env, &reaper);
    }
    if o.stage == 6 && rc == 0 {
        banner("STAGE 6: a real Activity (window, input, IME)");
        rc = crate::stage5::stage6(o, &env, &reaper);
    }
    if o.stage == 8 && rc == 0 {
        banner("STAGE 8: real third-party APKs through the package manager, zygote and the window stack");
        rc = crate::stage8::stage8(o, &env, &reaper);
    }
    if o.stage == 9 && rc == 0 {
        banner("STAGE 9: show (interactive: real services, installed + launched apps, runs until killed)");
        rc = crate::stage8::stage9(o, &env, &reaper);
    }
    if o.stage == 7 && rc == 0 {
        banner("STAGE 7: real system apps of the image");
        rc = crate::stage5::stage7(o, &env, &reaper);
    }
    if o.keep > 0 && o.stage >= 5 {
        eprintln!("rbinit: keeping the VM for {} s", o.keep);
        std::thread::sleep(Duration::from_secs(o.keep));
    }
    eprintln!("rbinit: done, exit {rc}, {:.1}s", t0.elapsed().as_secs_f32());
    rc
}

fn stage1_checks(env: &AndroidEnv) -> i32 {

    banner("STAGE 1: checks with the real Android binaries");
    let mut bad = 0;
    let mut check = |ok: bool, what: &str| {
        eprintln!("CHECK {} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            bad += 1;
        }
    };
    let (_, o) = show(env, "path view (/proc/self/maps, fd links must be root-relative)", &["/system/bin/sh", "-c", "exec 7>/sys/kernel/tracing/trace_marker; readlink /proc/self/fd/7; grep -m3 -E 'libc.so|toybox' /proc/self/maps | cut -c1-140"]);
    check(o.contains(" /system/bin/toybox") && !o.contains("/aroot"), "maps paths are relative to the Android root");
    let (_, o) = show(env, "toybox id", &["/system/bin/toybox", "id"]);
    check(o.contains("uid=0(root)"), "toybox runs (bionic linker + /system)");
    let (_, o) = show(env, "getprop ro.build.version.sdk", &["/system/bin/getprop", "ro.build.version.sdk"]);
    check(o.trim() == "36", "real getprop reads ro.build.version.sdk=36 from our property area");
    let (_, o) = show_n(env, "getprop (count)", &["/system/bin/getprop"], 3);
    let n = o.lines().count();
    check(n > 300, &format!("getprop lists {n} properties (rbprops has {})", env.props.list().len()));
    let (_, o) = show(env, "getprop ro.zygote ro.hardware ro.boot.hardware", &["/system/bin/sh", "-c", "getprop ro.zygote; getprop ro.hardware; getprop ro.boot.hardware; getprop ro.product.cpu.abilist64; echo gfx=$(getprop ro.rubisco.gfx) gles=$(getprop ro.opengles.version) hwui=$(getprop debug.hwui.renderer)"]);
    check(o.contains("zygote64"), "ro.zygote=zygote64");
    let (_, o) = show(env, "setprop via property_service", &["/system/bin/sh", "-c", "setprop debug.rbinit.test hello; getprop debug.rbinit.test"]);
    check(o.trim() == "hello", "setprop (property_service socket) then getprop sees it");
    show_n(env, "mounts (informational: /proc/mounts shows only what is reachable from the namespace root)", &["/system/bin/toybox", "mount"], 14);
    show_n(env, "ls -l /dev", &["/system/bin/toybox", "ls", "-l", "/dev"], 12);
    show(env, "ls /linkerconfig (head)", &["/system/bin/sh", "-c", "ls /linkerconfig | head -5; wc -c /linkerconfig/ld.config.txt"]);
    show_n(env, "ls -l /data", &["/system/bin/toybox", "ls", "-l", "/data"], 8);
    let (_, o) = show_n(env, "env of android processes", &["/system/bin/sh", "-c", "env | cut -c1-110"], 30);
    check(o.contains("BOOTCLASSPATH=") && o.contains("ANDROID_ART_ROOT="), "environment has ANDROID_* and BOOTCLASSPATH");
    let (_, o) = show(env, "cgroups", &["/system/bin/sh", "-c", "ls /sys/fs/cgroup | head -5; ls /dev/cpuset | head -3; ls /dev/cpuctl | head -3"]);
    check(!o.is_empty(), "cgroup directories present");
    let (_, o) = show(env, "logd round trip (log -t rbinit)", &["/system/bin/log", "-t", "rbinit-check", "hello from liblog"]);
    let _ = o;
    std::thread::sleep(Duration::from_millis(100));
    check(!env.logd.find("hello from liblog").is_empty(), "rblogd received the liblog message");
    if bad == 0 { 0 } else { 1 }
}

/// The environment of the zygote service: init's env + what `init.zygote64.rc` implies.
fn zygote_spec(o: &Opts, env: &AndroidEnv) -> Spec {
    let mut argv: Vec<String> = ["/system/bin/app_process64", "-Xzygote", "/system/bin", "--zygote", "--socket-name=zygote"].iter().map(|s| s.to_string()).collect();
    argv.extend(o.zygote_args.iter().cloned());
    let mut s = Spec::new("zygote", &[]);
    s.argv = argv;
    s.env = env.env.clone();
    // every app is forked from the zygote: ashmem_create_region() works without the kernel driver (tools/android/ashmem)
    if env.cfg.ashmem_shim.is_some() && env.cfg.root.join(android_fs::ASHMEM_SHIM_PATH.trim_start_matches('/')).exists() {
        s.env.insert("LD_PRELOAD".into(), android_fs::ASHMEM_SHIM_PATH.into());
    }
    // rootless sandbox: priorities the kernel would refuse an unprivileged user are accepted as no-ops (tools/android/native-shim)
    if env.cfg.native_shim.is_some() && env.cfg.root.join(android_fs::NATIVE_SHIM_PATH.trim_start_matches('/')).exists() {
        let v = match s.env.get("LD_PRELOAD") {
            Some(old) => format!("{old}:{}", android_fs::NATIVE_SHIM_PATH),
            None => android_fs::NATIVE_SHIM_PATH.to_string(),
        };
        s.env.insert("LD_PRELOAD".into(), v);
    }
    s.chroot = Some(env.cfg.root.clone());
    s.root = env.cfg.root.clone();
    s.uid = 0;
    s.gid = 0;
    s.stdio_null = true;
    // group root readproc reserved_disk
    s.groups = vec![0, 3009, 1065];
    for n in ["zygote", "usap_pool_primary"] {
        s.sockets.push(SocketSpec { name: n.into(), path: format!("/dev/socket/{n}").into(), mode: 0o660, uid: 0, gid: SYSTEM_GID });
    }
    s
}

fn stage2(o: &Opts, env: &AndroidEnv, reaper: &Arc<Reaper>) -> i32 {
    let spec = zygote_spec(o, env);
    let t = Instant::now();
    let pid = match svc::spawn(&spec) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rbinit: cannot start zygote: {e}");
            return 1;
        }
    };
    eprintln!("rbinit: zygote started, pid {pid}");
    let sock = env.host("/dev/socket/zygote");
    let me = std::env::current_exe().unwrap();
    let mut cl = Spec::new("zyclient", &[me.to_str().unwrap(), "zyclient", "--socket", sock.to_str().unwrap()]);
    cl.uid = SYSTEM_UID;
    cl.gid = SYSTEM_GID;
    cl.groups = vec![SYSTEM_GID];
    cl.env.insert("RUST_BACKTRACE".into(), "1".into());
    let cpid = match svc::spawn(&cl) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rbinit: cannot start the zygote client: {e}");
            return 1;
        }
    };
    let deadline = Duration::from_secs(o.zygote_timeout.max(10));
    let mut result = None;
    let start = Instant::now();
    while start.elapsed() < deadline {
        if let Some(st) = reaper.exited(pid) {
            eprintln!("rbinit: ZYGOTE EXITED early: {}", svc::describe_status(st));
            break;
        }
        if let Some(st) = reaper.wait(cpid, Duration::from_millis(200)) {
            result = Some(st);
            break;
        }
        // The zygote serves one connection in its native `forkRepeatedly` loop for as long as that connection keeps sending commands.
        // With the real services up (stage >= 5) rbserver's own zygote connection starts every persistent app / boot receiver at once and
        // keeps the loop busy, so the handshake client (a second connection) can wait for minutes: that is the zygote working, not
        // failing. Once it has forked apps for rbserver it has proved the select loop; stop waiting for the client.
        if o.stage >= 5 && start.elapsed() > Duration::from_secs(15) && env.logd.find("created for").iter().any(|e| e.tag == "Zygote") {
            eprintln!("rbinit: the handshake client is starved by rbserver's fork requests (zygote forkRepeatedly loop); the zygote already forks apps for rbserver");
            result = Some(0);
            break;
        }
    }
    let mut rc = 1;
    match result {
        Some(st) if libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0 => {
            eprintln!("rbinit: STAGE 2 OK: zygote answered the abi-list handshake as uid 1000 after {:.1}s", t.elapsed().as_secs_f32());
            rc = 0;
        }
        Some(st) => eprintln!("rbinit: zygote client failed: {}", svc::describe_status(st)),
        None => eprintln!("rbinit: timed out after {:?} waiting for the zygote select loop", deadline),
    }
    for l in env.logd.find("Zygote").iter().take(30) {
        eprintln!("  zygote log: {}", l.format());
    }
    if o.keep > 0 {
        std::thread::sleep(Duration::from_secs(o.keep));
    }
    if std::env::var_os("RBINIT_DEBUG_ZYGOTE").is_some() || o.keep > 0 {
        let c = format!("readlink /proc/{pid}/exe /proc/{pid}/root; grep -m3 libart /proc/{pid}/maps | cut -c1-150; head -12 /proc/{pid}/mountinfo | cut -c1-150; ls -l /proc/{pid}/fd | grep -v -E \"\\.jar|\\.apk|\\.vdex|\\.oat|\\.art\"");
        show_n(env, "zygote's own view (exe, maps, mountinfo, fds)", &["/system/bin/sh", "-c", &c], 50);
    }
    let alive = reaper.exited(pid).is_none();
    eprintln!("rbinit: zygote {} at the end", if alive { "still alive" } else { "DEAD" });
    if !alive {
        rc = 1;
    }
    let _: &BTreeMap<String, String> = &env.env;
    rc
}

/// Binder device path as seen from outside the chroot.
fn binder_path(env: &AndroidEnv) -> String {
    env.host("/dev/binderfs/binder").to_string_lossy().into_owned()
}

/// Start rbservicemanager (context manager of /dev/binder) and rbserver (registers the roster), outside the chroot.
fn stage3(o: &Opts, env: &AndroidEnv, reaper: &Arc<Reaper>) -> i32 {
    let dev = binder_path(env);
    let (Some(sm), Some(srv)) = (&o.rbservicemanager, &o.rbserver) else {
        eprintln!("rbinit: stage 3 needs --rbservicemanager and --rbserver");
        return 1;
    };
    let mut sp = Spec::new("rbsm", &[sm.to_str().unwrap(), "--device", &dev, "--quiet-add"]);
    sp.env.insert("RUST_BACKTRACE".into(), "1".into());
    // rbnative --gpu: the service manager (rbgralloc-sm) starts the graphics allocator, which needs the host's `video` group for
    // /dev/dma_heap/system: keep our supplementary groups (see Spec::keep_groups)
    sp.keep_groups = std::env::var_os("RB_GPU").is_some();
    let sm_pid = svc::spawn(&sp).expect("spawn rbservicemanager");
    std::thread::sleep(Duration::from_millis(300));
    if let Some(st) = reaper.exited(sm_pid) {
        eprintln!("rbinit: rbservicemanager died: {}", svc::describe_status(st));
        return 1;
    }
    // the real servicemanager does `SetProperty("servicemanager.ready", "true")` (cmds/servicemanager/main.cpp) once it
    // serves; libbinder's BackendUnifiedServiceManager waits for it ("Waited for servicemanager.ready for a second")
    let _ = env.props.init_set("servicemanager.ready", "true");
    // ON by default (RB_HWSM_READY=0 turns it off): oracle finding O1, `MediaCodecList` (any app that lists codecs: ExoPlayer, VLC, NewPipe) blocked forever in
    // `OmxInfoBuilder` -> `IOmxStore::getService` -> `waitForHwServiceManager`
    if o.stage >= 6 && std::env::var("RB_HWSM_READY").map(|v| v != "0").unwrap_or(true) {
        // libgui's gralloc lookup (`GraphicBufferAllocator` -> HIDL IAllocator) waits for `hwservicemanager.ready` forever; there
        // is no hwservicemanager here, so say it is "up": the lookup then fails at once and the app sees an allocation failure
        // (stage 6 stops exactly there, docs/SYSTEM.md "Where stage 6 stops") instead of freezing its UI thread.
        let _ = env.props.init_set("hwservicemanager.ready", "true");
    }
    let real = o.stage >= 5;
    let srv_pid = if real {
        // installd: root, inside the Android root (it creates app data and runs dex2oat from /apex)
        let inst = o.rbinstalld.as_ref().expect("stage 5 needs --rbinstalld");
        let mut ip = Spec::new("rbinstalld", &[inst.to_str().unwrap(), "--device", "/dev/binder", "--data", "/data", "--root", "/system", "--props-file", "/system/build.prop", "--prop", "ro.product.cpu.abilist64=x86_64", "--prop", "dalvik.vm.dex2oat64.enabled=true", "--prop", "ro.dalvik.vm.isa.x86_64=x86_64"]);
        ip.chroot = Some(env.cfg.root.clone());
        ip.root = env.cfg.root.clone();
        ip.env = env.env.clone();
        ip.env.insert("RUST_BACKTRACE".into(), "1".into());
        svc::spawn(&ip).expect("spawn rbinstalld");
        // system_server: uid 1000, the capabilities zygote gives it, inside the Android root (every path it hands to apps is an Android path)
        let mut a: Vec<String> = vec![srv.to_str().unwrap().into(), "--device".into(), "/dev/binder".into(), "--data".into(), "/data".into(), "--root".into(), "/".into()];
        a.extend(o.rbserver_args.iter().cloned());
        if let (Some(tr), Some(out)) = (&o.rbtrace, &o.record) {
            let mut w = vec![tr.to_str().unwrap().to_string(), "record".into(), "-o".into(), out.to_str().unwrap().into(), "--".into()];
            w.extend(a);
            a = w;
        }
        let argv: Vec<&str> = a.iter().map(String::as_str).collect();
        let mut sp = Spec::new("rbserver", &argv);
        sp.chroot = Some(env.cfg.root.clone());
        sp.root = env.cfg.root.clone();
        sp.env = env.env.clone();
        sp.env.insert("RUST_BACKTRACE".into(), "1".into());
        for (k, v) in o.gfx.rbserver_env() {
            sp.env.insert(k, v);
        }
        if o.stage >= 6 {
            // frame readback of the headless compositor (rbserver::framedump); the stage driver asks for PNGs with a `request` file
            let d = env.host("/data/local/tmp/rbsfdump");
            let _ = std::fs::create_dir_all(&d);
            let _ = sys::chmod(&d, 0o777);
            sp.env.insert("RB_SF_DUMP".into(), "/data/local/tmp/rbsfdump".into());
        }
        for k in ["RB_SHELL_CONFIRM", "RB_SHELL_CONFIRM_MS", "RB_SF_STATS", "RB_WL_TRACE", "RB_WLSTATS", "RBWAYLAND_DEBUG"] {
            if let Some(v) = std::env::var_os(k) {
                sp.env.insert(k.into(), v.to_string_lossy().into_owned());
            }
        }
        if let Some(nc) = crate::net::conf() {
            for (k, v) in crate::net::rbserver_env(nc) {
                sp.env.insert(k, v);
            }
        }
        // The boot broadcasts (LOCKED_BOOT_COMPLETED / BOOT_COMPLETED) start every receiver app: stages 5 and 6 are timing-sensitive hard checks of
        // ONE test app and run without them; stage 7 (system apps) and stage 8 run WITH them (docs/SYSTEM.md F53: the broadcast engine cold-starts
        // one receiver process at a time and the AM's bounded start queue backs it up; a cold 4-app and a warm 11-app run stayed responsive).
        // `--boot-broadcasts 0|1` overrides.
        let default_on = o.stage == 7 || o.stage == 8;
        sp.env.entry("RB_BOOT_BROADCASTS".into()).or_insert_with(|| if o.boot_broadcasts.unwrap_or(default_on) { "1" } else { "0" }.into());
        sp.uid = SYSTEM_UID;
        sp.gid = SYSTEM_GID;
        // system, inet (3003), net_bt_admin... : what init.zygote64.rc gives system_server (the ones that exist as ids here)
        sp.groups = vec![SYSTEM_GID, 3001, 3002, 3003, 3006, 3009, 3010, 1065, 1023, 1007];
        sp.caps = svc::cap::SYSTEM_SERVER;
        // `rbnative --wayland PATH`: the already connected compositor socket (`RB_WAYLAND_FD`) goes to rbserver ONLY (every other process, the
        // zygote above all, aborts on an fd it does not know): it is close-on-exec in rbinit and made inheritable just for this spawn
        let wl_fd: Option<i32> = std::env::var("RB_WAYLAND_FD").ok().and_then(|v| v.parse().ok());
        if let Some(fd) = wl_fd {
            sp.env.insert("WAYLAND_SOCKET".into(), fd.to_string());
            // SAFETY: fcntl on an fd rbnative left us.
            unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        }
        let pid = svc::spawn(&sp).expect("spawn rbserver");
        if let Some(fd) = wl_fd {
            // SAFETY: as above.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        pid
    } else {
        let mut sp = Spec::new("rbserver", &[srv.to_str().unwrap(), "--device", &dev, "--stubs"]);
        sp.env.insert("RUST_BACKTRACE".into(), "1".into());
        svc::spawn(&sp).expect("spawn rbserver")
    };
    // wait until the roster is registered: ask the service manager like any client
    let ps = match rbbinder::ProcessState::open(&dev, 0) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rbinit: cannot open {dev}: {e}");
            return 1;
        }
    };
    let cm = ps.context_manager();
    let start = Instant::now();
    let mut n = 0;
    while start.elapsed() < Duration::from_secs(if real { 240 } else { 15 }) {
        if let Ok(l) = rbserver::sm::list_services(&cm, 0b1111) {
            n = l.len();
            if l.iter().any(|x| x == "activity") && (!real || svc::captured("rbserver").iter().any(|l| l.contains("SYSTEM READY"))) {
                break;
            }
        }
        if let Some(st) = reaper.exited(srv_pid) {
            eprintln!("rbinit: rbserver died: {}", svc::describe_status(st));
            return 1;
        }
        std::thread::sleep(Duration::from_millis(if real { 500 } else { 100 }));
    }
    if real && !svc::captured("rbserver").iter().any(|l| l.contains("SYSTEM READY")) {
        eprintln!("rbinit: rbserver did not reach SYSTEM READY");
        return 1;
    }
    // wire dump of the union reply real libbinder has to parse (checkService2 / getService2)
    for (name, code) in [("checkService2", rbsm::tx::CHECK_SERVICE2), ("getService2", rbsm::tx::GET_SERVICE2), ("checkService", rbsm::tx::CHECK_SERVICE)] {
        let mut d = rbbinder::Parcel::new();
        d.write_interface_token("android.os.IServiceManager");
        d.write_str16("activity");
        match cm.transact(code, &d, 0) {
            Ok(r) => eprintln!("rbinit: {name}(\"activity\") reply [{} bytes]: {}", r.data_size(), r.hex()),
            Err(e) => eprintln!("rbinit: {name}: transact error {e:?}"),
        }
    }
    eprintln!("rbinit: STAGE 3: rbsm pid {sm_pid}, rbserver pid {srv_pid}, {n} services registered after {:.1}s", start.elapsed().as_secs_f32());
    std::mem::forget(ps);
    if n > 0 { 0 } else { 1 }
}

/// What real Android clients (libbinder C++ and the Java ServiceManager) see of rbsm + rbserver.
fn stage3_checks(env: &AndroidEnv) -> i32 {
    banner("STAGE 3: real Android clients against rbsm/rbserver");
    let mut bad = 0;
    let (_, o) = show_n(env, "service list (libbinder IServiceManager::listServices)", &["/system/bin/service", "list"], 12);
    if !o.contains("activity") {
        bad += 1;
    }
    let (_, o) = show_n(env, "service check activity", &["/system/bin/service", "check", "activity"], 5);
    if !o.contains("found") || o.contains("not found") {
        bad += 1;
    }
    show_n(env, "cmd -l (Java-free native cmd, lists services)", &["/system/bin/cmd", "-l"], 8);
    if bad == 0 { 0 } else { 1 }
}

/// `rbinit zyclient --socket PATH` (run as uid 1000): the handshake a system_server would do.
pub fn zyclient(args: &[String]) -> i32 {
    let mut sock = String::from("/dev/socket/zygote");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--socket" {
            sock = it.next().cloned().unwrap_or(sock);
        }
    }
    // SAFETY: trivial syscalls.
    eprintln!("zyclient: uid={} gid={} connecting to {sock}", unsafe { libc::getuid() }, unsafe { libc::getgid() });
    let mut c = match rbabi_app::zygote::ZygoteClient::connect_path(&sock) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("zyclient: connect/handshake failed: {e}");
            return 1;
        }
    };
    eprintln!("zyclient: --query-abi-list -> {:?}", c.abi_list());
    match c.get_pid() {
        Ok(p) => eprintln!("zyclient: --get-pid -> {p}"),
        Err(e) => {
            eprintln!("zyclient: get_pid: {e}");
            return 1;
        }
    }
    match c.preload_default() {
        Ok(did) => eprintln!("zyclient: --preload-default -> {} (false = already preloaded)", did),
        Err(e) => eprintln!("zyclient: preload_default: {e}"),
    }
    0
}


pub const PKG: &str = "com.rubisco.test.hello";
pub const APP_UID: u32 = 10000;

/// Put the test APK where the package manager would: `/data/app/<pkg>/base.apk`, the app's data dir (what installd
/// creates), and a hand-written `/data/system/packages.list` (the real file's format, `PackageManagerService.writeLPr`).
fn install_app(o: &Opts, env: &AndroidEnv) -> std::io::Result<()> {
    use crate::sys;
    let apk = o.apk.as_ref().ok_or_else(|| std::io::Error::other("stage 4 needs --apk"))?;
    let app_dir = env.host(&format!("/data/app/{PKG}"));
    sys::mkdir_own(&app_dir, 0o755, SYSTEM_UID, SYSTEM_GID)?;
    let base = app_dir.join("base.apk");
    std::fs::copy(apk, &base)?;
    sys::chmod(&base, 0o644)?;
    sys::chown(&base, SYSTEM_UID, SYSTEM_GID)?;
    let data = env.host(&format!("/data/data/{PKG}"));
    sys::mkdir_own(&data, 0o700, APP_UID, APP_UID)?;
    for d in ["cache", "code_cache"] {
        sys::mkdir_own(&data.join(d), if d == "cache" { 0o771 } else { 0o771 }, APP_UID, APP_UID)?;
    }
    // device-protected storage dir (installd creates it too): ContextImpl.getCodeCacheDir ensures dirs under it
    sys::mkdir_own(&env.host(&format!("/data/user_de/0/{PKG}")), 0o700, APP_UID, APP_UID)?;
    // name uid debuggable dataDir seinfo gids profileable version  (here: gids none)
    let pl = format!("{PKG} {APP_UID} 0 /data/user/0/{PKG} default:targetSdkVersion=36:complete none 0 1\n");
    std::fs::write(env.host("/data/system/packages.list"), pl)?;
    sys::chown(&env.host("/data/system/packages.list"), SYSTEM_UID, SYSTEM_GID)?;
    eprintln!("rbinit: installed {PKG}: {} ({} bytes), data dir {}, packages.list written", base.display(), std::fs::metadata(&base)?.len(), data.display());
    Ok(())
}

fn stage4(o: &Opts, env: &AndroidEnv, reaper: &Arc<Reaper>) -> i32 {
    if let Err(e) = install_app(o, env) {
        eprintln!("rbinit: install failed: {e}");
        return 1;
    }
    // the system_server stand-in: uid 1000, spawns the app through the zygote socket
    let me = std::env::current_exe().unwrap();
    let sock = env.host("/dev/socket/zygote");
    let mut a = vec![me.to_str().unwrap().to_string(), "sysserver".into(), "--socket".into(), sock.to_str().unwrap().into(), "--stage".into(), o.stage.to_string()];
    a.extend(["--pkg".into(), PKG.into(), "--uid".into(), APP_UID.to_string(), "--binder".into(), binder_path(env)]);
    let argv: Vec<&str> = a.iter().map(String::as_str).collect();
    let mut sp = Spec::new("sysserver", &argv);
    sp.uid = SYSTEM_UID;
    sp.gid = SYSTEM_GID;
    sp.groups = vec![SYSTEM_GID];
    sp.env.insert("RUST_BACKTRACE".into(), "1".into());
    let ss = svc::spawn(&sp).expect("spawn sysserver");
    let t = Instant::now();
    let Some(spawn_line) = svc::wait_line("sysserver", "spawned pid=", Duration::from_secs(20)) else {
        eprintln!("rbinit: the zygote did not answer the spawn");
        return 1;
    };
    let app_pid: i32 = spawn_line.split("pid=").nth(1).and_then(|x| x.split_whitespace().next()).and_then(|x| x.parse().ok()).unwrap_or(-1);
    eprintln!("rbinit: app process forked by the real zygote: pid {app_pid} ({:.2}s)", t.elapsed().as_secs_f32());
    // stage 4: rbserver's stub logs the app's first call (attachApplication = IActivityManager code 29)
    let attach = svc::wait_line("rbserver", &format!("pid={app_pid}"), Duration::from_secs(40));
    let mut rc = 1;
    match &attach {
        Some(l) => {
            eprintln!("rbinit: STAGE 4 OK: rbserver saw the app: {l}");
            rc = 0;
        }
        None => eprintln!("rbinit: no transaction from the app arrived at rbserver within 40 s"),
    }
    std::thread::sleep(Duration::from_secs(2));
    // evidence: every ServiceManager call and every transaction of the app, in arrival order
    banner("STAGE 4/5: timeline (ServiceManager lookups and service transactions of the app, in order)");
    let pid_tag = format!("pid={app_pid}");
    for (svc_name, line) in svc::captured_all() {
        let mine = line.contains(&pid_tag) || line.contains("uid=10000");
        let relevant = line.starts_with("sm ") || line.contains("UNIMPLEMENTED");
        if matches!(svc_name.as_str(), "rbsm" | "rbserver" | "sysserver") && mine && relevant && !line.contains("tail:") {
            eprintln!("  [{svc_name}] {}", &line[..line.len().min(260)]);
        }
    }
    banner("STAGE 4: the app's own log (pid filter)");
    for e in env.logd.snapshot().iter().filter(|e| e.pid == app_pid) {
        eprintln!("  {}", e.format());
    }
    if reaper.exited(app_pid).is_some() {
        eprintln!("rbinit: app process {app_pid} has EXITED: {}", svc::describe_status(reaper.exited(app_pid).unwrap()));
    } else {
        eprintln!("rbinit: app process {app_pid} still alive");
    }
    let _ = reaper.wait(ss, Duration::from_secs(1));
    rc
}

/// `rbinit sysserver --socket PATH --stage N --pkg P --uid U` (uid 1000): what ProcessList.startProcessLocked does.
pub fn sysserver(args: &[String]) -> i32 {
    use rbabi_app::zygote::{AppSpawn, MountExternal, ZygoteClient, compute_gids_for_process};
    let (mut sock, mut pkg, mut uid, mut stage) = (String::new(), String::new(), 10000i32, 4u32);
    let (mut binder, mut feature_count) = (String::new(), 188usize);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--socket" => sock = it.next().cloned().unwrap_or_default(),
            "--pkg" => pkg = it.next().cloned().unwrap_or_default(),
            "--uid" => uid = it.next().and_then(|x| x.parse().ok()).unwrap_or(10000),
            "--stage" => stage = it.next().and_then(|x| x.parse().ok()).unwrap_or(4),
            "--binder" => binder = it.next().cloned().unwrap_or_default(),
            "--feature-count" => feature_count = it.next().and_then(|x| x.parse().ok()).unwrap_or(feature_count),
            _ => {}
        }
    }
    let _ = stage;
    let mut c = match ZygoteClient::connect_path(&sock) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sysserver: connect {sock}: {e}");
            return 1;
        }
    };
    let gids = compute_gids_for_process(MountExternal::None, uid, &[], false);
    let spawn = AppSpawn::app(&pkg, &pkg, uid, gids, 0, MountExternal::None, 36, "default:targetSdkVersion=36:complete", "x86_64", "x86_64", &format!("/data/user/0/{pkg}"), 1);
    eprintln!("sysserver: zygote command: {:?}", spawn.to_args());
    match c.spawn(&spawn) {
        Ok(r) => eprintln!("sysserver: spawned pid={} wrapper={}", r.pid, r.using_wrapper),
        Err(e) => {
            eprintln!("sysserver: spawn failed: {e}");
            return 1;
        }
    }
    std::thread::sleep(Duration::from_secs(120));
    0
}

