//! STAGE 1: the Android filesystem view and environment, built inside a new mount namespace.
//!
//! The root is the extracted Android 16 rootfs (the ext4 image of `android/rootfs`, auto-mounted by the VM rig at
//! `/mnt/data`) bind-mounted at `/aroot`; on top of it we mount what Android's init mounts (see `docs/BOOT.md` for
//! the evidence of every item). Android processes are started with `chroot(/aroot)`; our own daemons run outside
//! the chroot and reach the same files under `/aroot` (binder, sockets).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rbprops::PropertyService;
use rbprops::service::InitOptions;

use crate::{rc, svc, sys};

pub const SYSTEM_UID: u32 = 1000;
pub const SYSTEM_GID: u32 = 1000;
/// init: `user system / group system reserved_disk` (derive_classpath.rc); AID_RESERVED_DISK 1065.
pub const RESERVED_DISK_GID: u32 = 1065;
/// `_PATH_DEFPATH` of the Android build (bionic/libc/include/paths.h) as init exports it.
pub const DEFPATH: &str = "/product/bin:/apex/com.android.runtime/bin:/apex/com.android.art/bin:/system_ext/bin:/system/bin:/system/xbin:/odm/bin:/vendor/bin:/vendor/xbin";

#[derive(Clone, Debug)]
pub struct Config {
    /// Where the Android rootfs is already mounted (the rig auto-mounts the first bare-fs disk at /mnt/data).
    pub root_src: PathBuf,
    /// The Android root we build (mountpoint, inside rbinit's mount namespace).
    pub root: PathBuf,
    /// A rw block device or mounted dir used as /data (persisted across runs); tmpfs when `None`.
    pub data_src: Option<PathBuf>,
    /// Extra properties (`name=value`), applied last (`ro.*` too: they are set before anything else runs).
    pub props: Vec<(String, String)>,
    /// Fake kernel command line for `ro.boot.*` (`androidboot.x=y`).
    pub cmdline: String,
    /// `classpaths.env` of the rootfs worker (fallback if derive_classpath fails).
    pub classpaths_env: Option<PathBuf>,
    /// Do not try the real derive_classpath.
    pub skip_derive_classpath: bool,
    /// `libashmem_memfd.so` (tools/android/ashmem): the memfd path of libcutils' ashmem for kernels without the ashmem driver.
    /// Copied to `/system/lib64/libashmem_memfd.so` at setup and LD_PRELOADed into the zygote (see [`ASHMEM_SHIM_PATH`]).
    pub ashmem_shim: Option<PathBuf>,
    /// Trees laid out like `/vendor` layered over the image's vendor partition (`--vendor-overlay`, `gfx::mount_vendor_overlay`):
    /// the Mesa Vulkan HAL of `android/mesa/out/<arch>/vendor` for `--gfx vulkan`. First wins.
    pub vendor_overlay: Vec<PathBuf>,
    /// `libnative_shim.so` (tools/android/native-shim): setpriority/sched_setscheduler that report success where the rootless sandbox
    /// (tools/host/run-native.sh) cannot raise priorities. Copied to [`NATIVE_SHIM_PATH`] and LD_PRELOADed into the zygote.
    pub native_shim: Option<PathBuf>,
}

/// Where [`Config::native_shim`] is installed inside the Android root.
pub const NATIVE_SHIM_PATH: &str = "/system/lib64/libnative_shim.so";

/// Where [`Config::ashmem_shim`] is installed inside the Android root (a `/system/lib64` path is in every namespace's search path).
pub const ASHMEM_SHIM_PATH: &str = "/system/lib64/libashmem_memfd.so";

impl Default for Config {
    fn default() -> Self {
        Config {
            root_src: "/mnt/data".into(),
            root: "/aroot".into(),
            data_src: None,
            props: vec![],
            cmdline: "androidboot.hardware=ranchu androidboot.selinux=permissive androidboot.rubisco=1".into(),
            classpaths_env: None,
            skip_derive_classpath: false,
            ashmem_shim: None,
            native_shim: None,
            vendor_overlay: vec![],
        }
    }
}

/// The result of stage 1: everything later stages need.
pub struct AndroidEnv {
    pub cfg: Config,
    pub props: Arc<PropertyService>,
    /// Environment for Android processes (init.environ.rc exports + PATH + classpaths).
    pub env: BTreeMap<String, String>,
    pub logd: Arc<crate::logd::Logd>,
    pub notes: Vec<String>,
}

impl AndroidEnv {
    pub fn host(&self, dev_path: &str) -> PathBuf {
        self.cfg.root.join(dev_path.trim_start_matches('/'))
    }
}

macro_rules! note {
    ($n:expr, $($a:tt)*) => {{ let m = format!($($a)*); eprintln!("rbinit: {m}"); $n.push(m); }};
}

/// Unshare the namespaces and become pid 1 of a fresh pid namespace. Returns in the *child* (pid 1); the
/// parent waits for it and exits with its status (never returns).
pub fn enter_namespaces() -> io::Result<()> {
    if std::env::var_os("RBNATIVE").is_some() {
        // tools/host/run-native.sh (rbnative): the sandbox already is a private user + mount + pid + ipc + uts + net namespace
        // and we are its pid 1; unshare(NEWPID) here would only add a useless nesting level
        sys::sethostname("localhost").ok();
        return Ok(());
    }
    sys::unshare(libc::CLONE_NEWNS | libc::CLONE_NEWPID | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC)?;
    // SAFETY: fork in a single-threaded process.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            sys::sethostname("localhost").ok();
            Ok(())
        }
        pid => {
            let mut st = 0;
            // SAFETY: valid pid and pointer.
            unsafe { libc::waitpid(pid, &mut st, 0) };
            std::process::exit(if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) });
        }
    }
}

fn mknod(path: &Path, mode: u32, major: u32, minor: u32) -> io::Result<()> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: valid path, plain syscall.
    if unsafe { libc::mknod(c.as_ptr(), mode, libc::makedev(major, minor)) } != 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(io::Error::new(e.kind(), format!("mknod {}: {e}", path.display())));
        }
    }
    sys::chmod(path, mode & 0o7777)
}

/// Build the whole environment. Must run in the pid-1 child of [`enter_namespaces`].
pub fn setup(cfg: &Config) -> io::Result<AndroidEnv> {
    let mut notes = vec![];
    let root = cfg.root.as_path();
    let p = |d: &str| root.join(d.trim_start_matches('/'));

    // --- 1. root: the rootfs image bind-mounted; system partitions read-only like on a device
    sys::set_propagation("/", libc::MS_PRIVATE | libc::MS_REC)?;
    sys::bind(&cfg.root_src, root, true)?;
    for d in ["system", "system_ext", "product", "vendor", "apex", "system_dlkm"] {
        if p(d).is_dir() {
            sys::bind(p(d), p(d), true)?;
            sys::remount_ro(p(d))?;
        }
    }
    note!(notes, "root: {} bound at {}; /system /system_ext /product /vendor /apex read-only", cfg.root_src.display(), root.display());
    if !cfg.vendor_overlay.is_empty() {
        match crate::gfx::mount_vendor_overlay(root, &cfg.vendor_overlay) {
            Ok(()) => note!(notes, "vendor overlay: {:?} over /vendor", cfg.vendor_overlay),
            Err(e) => return Err(io::Error::new(e.kind(), format!("vendor overlay {:?}: {e}", cfg.vendor_overlay))),
        }
    }

    // --- 1b. host bridge (rootless VM rig only): our own daemons are dynamically linked glibc programs added by the rig at
    // `/rbs/...`; they run INSIDE the Android root (uid 1000, so every path they hand to apps is an Android path), so the
    // rig's `/rbs` and its libraries are made visible there (read-only). Not part of Android; the phone build links bionic/musl.
    for d in ["/rbs", "/usr/lib64"] {
        if Path::new(d).is_dir() {
            sys::mkdir_p(&p(d), 0o755)?;
            sys::bind(d, p(d), true)?;
            sys::remount_ro(p(d)).ok();
        }
    }
    if Path::new("/out").is_dir() {
        // the rig's output directory (what the program writes under /out comes back to the host): recordings
        sys::mkdir_p(&p("/out"), 0o777)?;
        sys::bind("/out", p("/out"), true)?;
        sys::chmod(Path::new("/out"), 0o777).ok();
    }
    if Path::new("/usr/lib64").is_dir() && !p("/lib64").exists() {
        sys::symlink("usr/lib64", &p("/lib64")).ok();
    }

    // --- 2. /dev: tmpfs + the char nodes Android's ueventd/init make (init.rc `on early-init`, ueventd.rc)
    sys::mount_fs("tmpfs", p("/dev"), "tmpfs", libc::MS_NOSUID, Some("mode=0755"))?;
    for (n, mode, maj, min) in [
        ("null", 0o666, 1, 3),
        ("zero", 0o666, 1, 5),
        ("full", 0o666, 1, 7),
        ("random", 0o666, 1, 8),
        ("urandom", 0o666, 1, 9),
        ("kmsg", 0o600, 1, 11),
        ("tty", 0o666, 5, 0),
        ("console", 0o600, 5, 1),
        ("ptmx", 0o666, 5, 2),
        ("fuse", 0o666, 10, 229),
        ("tun", 0o666, 10, 200),
        ("hwrng", 0o660, 10, 183),
    ] {
        let node = p(&format!("/dev/{n}"));
        let mut r = mknod(&node, libc::S_IFCHR | mode, maj, min);
        if r.is_err() && std::env::var_os("RBNATIVE").is_some() {
            // a user namespace cannot mknod: bind the host's node (rbnative put the usable ones in /dev) or, for the ones a
            // user may not open (kmsg console hwrng tun), /dev/null so that opens succeed and writes vanish
            let src = if n == "ptmx" { None } else { Some(Path::new("/dev").join(n)).filter(|s| s.exists() && n != "kmsg") };
            r = match src {
                _ if n == "ptmx" => Ok(()), // symlinked to pts/ptmx below
                Some(s) => sys::bind(&s, &node, false),
                None if matches!(n, "kmsg" | "console" | "hwrng" | "tun") => sys::bind("/dev/null", &node, false),
                None => r,
            };
        }
        let _ = r.map_err(|e| note!(notes, "{e}"));
    }
    sys::mount_fs("devpts", p("/dev/pts"), "devpts", 0, Some("mode=0620,ptmxmode=0666"))?;
    if std::env::var_os("RBNATIVE").is_some() {
        let _ = sys::symlink("pts/ptmx", &p("/dev/ptmx"));
        // --gpu: the render node and the system dma-buf heap (the user's own devices; apps need them for Vulkan/GL and gralloc)
        if std::env::var_os("RB_GPU").is_some() {
            for n in ["dri/renderD128", "dma_heap/system"] {
                let src = Path::new("/dev").join(n);
                if src.exists() {
                    let _ = sys::bind(&src, p(&format!("/dev/{n}")), false).map_err(|e| note!(notes, "gpu node {n}: {e}"));
                }
            }
        }
    }
    // the V4L2 video decoder the outer namespace bound in (rbnative --v4l2-dec): hardware video decode
    if std::env::var_os("RB_V4L2_DEC").is_some() && Path::new("/dev/video-decoder").exists() {
        let _ = sys::bind("/dev/video-decoder", p("/dev/video-decoder"), false).map_err(|e| note!(notes, "video decoder node: {e}"));
    }
    sys::mkdir_p(&p("/dev/socket"), 0o755)?;
    // logd first: everything below that logs (linkerconfig, bionic's async_safe) is visible
    let logd = crate::logd::Logd::new(200_000);
    logd.print_to_stderr();
    logd.serve(&p("/dev/socket/logdw"))?;
    let _ = crate::logd::serve_blackhole(&p("/dev/socket/statsdw"), 1066).map_err(|e| note!(notes, "statsdw stand-in: {e}"));
    sys::mkdir_p(&p("/dev/shm"), 0o755).ok();
    sys::mount_fs("tmpfs", p("/dev/shm"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777")).ok();
    sys::mount_fs("proc", p("/proc"), "proc", 0, None)?;
    sys::mount_fs("sysfs", p("/sys"), "sysfs", 0, None)?;
    if std::env::var_os("RBNATIVE").is_some() && !p("/sys/kernel/tracing/trace_marker").exists() && p("/sys/kernel/tracing").is_dir() {
        // a user namespace cannot mount tracefs: libcutils' atrace opens /sys/kernel/tracing/trace_marker at startup; give it a sink
        // (a bound /dev/null: the fd then reads as /dev/null, which the zygote's fd allowlist accepts, and nothing accumulates)
        let r = sys::mount_fs("tmpfs", p("/sys/kernel/tracing"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,size=4k"))
            .and_then(|_| std::fs::File::create(p("/sys/kernel/tracing/trace_marker")).map(|_| ()))
            .and_then(|_| sys::bind("/dev/null", p("/sys/kernel/tracing/trace_marker"), false));
        if let Err(e) = r {
            note!(notes, "trace_marker stand-in: {e}");
        }
    }
    sys::mount_fs("tmpfs", p("/tmp"), "tmpfs", 0, Some("mode=0771,uid=2000,gid=2000")).ok();
    sys::mount_fs("tmpfs", p("/linkerconfig"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755"))?;
    sys::mount_fs("tmpfs", p("/mnt"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, Some("mode=0755,uid=0,gid=1000"))?;
    sys::mount_fs("tmpfs", p("/storage"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, Some("mode=0751,uid=0,gid=1000"))?;

    // --- 3. cgroups (system/core/libprocessgroup + /system/etc/cgroups.json): v1 cpu/cpuset/blkio, v2 at /sys/fs/cgroup
    for (ctl, path, mode) in [("cpu", "/dev/cpuctl", 0o755), ("cpuset", "/dev/cpuset", 0o755), ("blkio", "/dev/blkio", 0o775)] {
        match sys::mount_fs("none", p(path), "cgroup", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, Some(ctl)) {
            Ok(()) => {
                let _ = sys::chmod(&p(path), mode);
                let _ = sys::chown(&p(path), SYSTEM_UID, SYSTEM_GID);
            }
            Err(e) => note!(notes, "cgroup v1 {ctl}: {e}"),
        }
    }
    match sys::mount_fs("none", p("/sys/fs/cgroup"), "cgroup2", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None) {
        Ok(()) => {
            let _ = std::fs::write(p("/sys/fs/cgroup/cgroup.subtree_control"), "+memory");
            // libprocessgroup (CreateProcessGroup) puts every app in /sys/fs/cgroup/apps/uid_<uid>/pid_<pid>; Android's cgroup
            // setup creates `apps` and `system` first (zygote aborts without: "Failed to make and chown /sys/fs/cgroup/apps/uid_10000")
            for d in ["apps", "system"] {
                let _ = sys::mkdir_own(&p(&format!("/sys/fs/cgroup/{d}")), 0o755, SYSTEM_UID, SYSTEM_GID);
            }
            let _ = sys::chmod(&p("/sys/fs/cgroup"), 0o775);
            let _ = sys::chown(&p("/sys/fs/cgroup"), SYSTEM_UID, SYSTEM_GID);
        }
        Err(e) => note!(notes, "cgroup2: {e}"),
    }

    // --- 4. binderfs (init.rc: mount binder binder /dev/binderfs stats=global; symlinks /dev/binder...)
    sys::mount_fs("binder", p("/dev/binderfs"), "binder", 0, Some("stats=global")).or_else(|_| sys::mount_fs("binder", p("/dev/binderfs"), "binder", 0, None))?;
    sys::chmod(&p("/dev/binderfs"), 0o755)?;
    for n in ["binder", "hwbinder", "vndbinder"] {
        sys::symlink(&format!("/dev/binderfs/{n}"), &p(&format!("/dev/{n}")))?;
        sys::chmod(&p(&format!("/dev/binderfs/{n}")), 0o666)?;
    }

    // --- 5. /data: a real disk (persisted dalvik-cache) or tmpfs
    match &cfg.data_src {
        Some(d) => {
            sys::bind(d, p("/data"), false)?;
            // Android mounts /data nosuid,nodev (CTS FileSystemPermissionTest.testDataIsNosuid)
            let _ = sys::remount_bind_with(p("/data"), libc::MS_NOSUID | libc::MS_NODEV).map_err(|e| note!(notes, "/data nosuid: {e}"));
            note!(notes, "/data: {} (persistent)", d.display());
        }
        None => {
            sys::mount_fs("tmpfs", p("/data"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0771"))?;
            note!(notes, "/data: tmpfs");
        }
    }
    // /odm and /oem are read-only partitions on Android (CTS FileSystemPermissionTest): a read-only bind of themselves
    for d in ["/odm", "/oem"] {
        if p(d).is_dir() {
            let _ = sys::bind(p(d), p(d), false).and_then(|_| sys::remount_ro(p(d))).map_err(|e| note!(notes, "{d} read-only: {e}"));
        }
    }
    sys::chmod(&p("/data"), 0o771)?;
    sys::chown(&p("/data"), SYSTEM_UID, SYSTEM_GID)?;

    // --- 6. apex-info-list.xml (apexd's output; linkerconfig and ART read it)
    ensure_apex_info_list(root, &mut notes)?;

    // --- 6b. ashmem: the kernels we run on have no ashmem driver and no ashmem-on-memfd ioctl, which libcutils insists on
    if let Some(shim) = &cfg.ashmem_shim {
        match install_ashmem_shim(root, shim) {
            Ok(()) => note!(notes, "ashmem: {} installed as {ASHMEM_SHIM_PATH} (memfd regions for ashmem_create_region)", shim.display()),
            Err(e) => note!(notes, "WARNING: ashmem shim {} not installed: {e}", shim.display()),
        }
    }

    // --- 6c. the rootless sandbox's priority shim (see Config::native_shim)
    if let Some(shim) = &cfg.native_shim {
        match install_shim(root, shim, NATIVE_SHIM_PATH) {
            Ok(()) => note!(notes, "native shim: {} installed as {NATIVE_SHIM_PATH}", shim.display()),
            Err(e) => note!(notes, "WARNING: native shim {} not installed: {e}", shim.display()),
        }
    }

    // --- 7. properties: /dev/__properties__ + property_service socket (rbprops)
    let mut opts = InitOptions::default();
    opts.cmdline = Some(cfg.cmdline.clone());
    opts.bootconfig = Some(String::new());
    opts.overrides = cfg.props.clone();
    let (props, rep) = PropertyService::from_dirs(root, &p("/dev/__properties__"), &opts)
        .map_err(|e| io::Error::other(format!("rbprops init: {e}")))?;
    note!(notes, "properties: {} ({} ro.*), {} context areas, {} failed, {} files loaded", rep.properties, rep.ro, rep.areas, rep.failed.len(), rep.load.loaded.len());
    for f in rep.failed.iter().take(5) {
        note!(notes, "prop warning: {f}");
    }
    std::mem::forget(props.serve(&p("/dev/socket/property_service"), 0o666, None)?);

    // --- 8. init.rc skeleton: `on early-init`, `on init`, then (after /data) `on post-fs-data`
    let rc_text = std::fs::read_to_string(p("/system/etc/init/hw/init.rc"))?;
    let envrc = std::fs::read_to_string(p("/init.environ.rc")).unwrap_or_default();
    let sections: Vec<_> = rc::parse(&envrc).into_iter().chain(rc::parse(&rc_text)).collect();
    let get = {
        let pr = props.clone();
        move |n: &str| pr.get(n)
    };
    let mut it = rc::Interp::new(root, &get);
    for t in ["early-init", "init"] {
        it.run_trigger(&sections, t);
    }
    user0_dirs(root)?;
    it.run_trigger(&sections, "post-fs-data");
    emulated_storage(root, &mut notes);
    note!(notes, "init.rc: {} commands executed, {} failed; ignored: {:?}; would start: {} services", it.report.executed, it.report.failed.len(), it.report.ignored, it.report.services.len());
    if std::env::var_os("RB_RC_DEBUG").is_some() {
        for f in &it.report.failed {
            eprintln!("rbinit: rc fail: {f}");
        }
    }
    // group failures by command + errno: most are kernel/hardware knobs the VM does not have (documented in BOOT.md)
    let mut hist: BTreeMap<String, usize> = BTreeMap::new();
    for f in &it.report.failed {
        let cmd = f.split(": ").nth(1).and_then(|c| c.split_whitespace().next()).unwrap_or("?");
        let target = f.split(": ").nth(1).and_then(|c| c.split_whitespace().nth(1)).unwrap_or("?");
        let dir = target.rsplit_once('/').map_or(target, |(d, _)| d);
        let err = f.rsplit(": ").next().unwrap_or("");
        *hist.entry(format!("{cmd} {dir}/* -> {err}")).or_default() += 1;
    }
    for (k, v) in &hist {
        note!(notes, "init.rc failed x{v}: {k}");
    }
    let mut env: BTreeMap<String, String> = it.env.clone();
    env.insert("PATH".into(), DEFPATH.into());
    drop(it);

    // --- 9. /linkerconfig: the real linkerconfig, as init does (`linkerconfig --target /linkerconfig`)
    let (st, out) = svc::run_in_root(root, &["/apex/com.android.runtime/bin/linkerconfig", "--target", "/linkerconfig"], &env, 0, 0, &[])?;
    let n = std::fs::read_dir(p("/linkerconfig")).map(|d| d.count()).unwrap_or(0);
    note!(notes, "linkerconfig: {} -> {n} entries in /linkerconfig{}", svc::describe_status(st), if out.trim().is_empty() { String::new() } else { format!(" ({})", out.trim().replace('\n', " | ")) });

    // --- 10. classpaths: derive_sdk / derive_classpath (init.rc: exec_start), else the decoded classpaths.env
    if !cfg.skip_derive_classpath {
        let mut e = env.clone();
        e.insert("LD_LIBRARY_PATH".into(), String::new());
        let (st, out) = svc::run_in_root(root, &["/apex/com.android.sdkext/bin/derive_classpath", "/data/system/environ/classpath"], &e, SYSTEM_UID, SYSTEM_GID, &[SYSTEM_GID, RESERVED_DISK_GID])?;
        note!(notes, "derive_classpath: {} {}", svc::describe_status(st), out.trim().replace('\n', " | "));
    }
    let mut exports = std::fs::read_to_string(p("/data/system/environ/classpath")).map(|t| rc::parse_exports(&t)).unwrap_or_default();
    if exports.iter().all(|(k, _)| k != "BOOTCLASSPATH") {
        if let Some(f) = &cfg.classpaths_env {
            exports = rc::parse_exports(&std::fs::read_to_string(f)?);
            note!(notes, "classpaths: derive_classpath gave nothing, using {} ({} exports)", f.display(), exports.len());
        } else {
            note!(notes, "WARNING: no BOOTCLASSPATH (derive_classpath failed and no --classpaths-env)");
        }
    } else {
        note!(notes, "classpaths: from derive_classpath ({} exports)", exports.len());
    }
    env.extend(exports);
    // `RBENV_NAME=value` in rbinit's own environment (rbnative --env, tools/phone/start.sh RBNG_ANDROID_ENV) becomes `NAME=value` in every Android
    // process (zygote and its children): Mesa/turnip tuning (MESA_SHADER_CACHE_DIR, TU_DEBUG, ...) without rebuilding the image. A value that is an
    // absolute path under /data is created world-writable (sticky) first: apps of different uids share it.
    for (k, v) in std::env::vars() {
        if let Some(name) = k.strip_prefix("RBENV_") {
            if v.starts_with("/data/") {
                let d = p(&v);
                let _ = std::fs::create_dir_all(&d);
                let _ = std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o1777));
            }
            note!(notes, "android env: {name}={v}");
            env.insert(name.to_string(), v);
        }
    }

    // --- 11. the long-lived Android mount namespace every Android process joins (see svc::create_android_ns)
    let holder = svc::create_android_ns(root)?;
    note!(notes, "android mount namespace: held by pid {holder}");

    Ok(AndroidEnv { cfg: cfg.clone(), props, env, logd, notes })
}

/// One directory of the emulated-storage skeleton: `(path, mode, uid, gid)`.
pub type StorageDir = (&'static str, u32, u32, u32);

const AID_MEDIA_RW: u32 = 1023;
/// `AID_EVERYBODY` of user 0 (the gid the zygote hands every app so that `/mnt/user/0` is searchable).
const AID_EVERYBODY: u32 = 9997;
const AID_SHELL: u32 = 2000;

/// The per-user views vold keeps under `/mnt` and the zygote bind-mounts at `/storage` (`MountEmulatedStorage`): the default view for
/// apps with a storage mount mode, `pass_through` for MediaProvider's uid, `installer` for apps that may install, `androidwritable` for
/// the downloads / external-storage providers. Each holds `emulated/0` (here a bind of `/data/media/0`: there is no FUSE daemon) and the
/// `primary` / `self/primary` symlinks that `/sdcard` and `/storage/self/primary` go through.
pub fn storage_view_dirs() -> Vec<StorageDir> {
    let mut v: Vec<StorageDir> = vec![("/mnt/user", 0o755, 0, 0), ("/mnt/pass_through", 0o700, 0, 0), ("/mnt/installer", 0o700, 0, 0), ("/mnt/androidwritable", 0o700, 0, 0)];
    // modes of `PrepareDir` in Zygote.cpp for user 0: /mnt/user/0 is searchable by the shell and by group everybody
    v.extend([
        ("/mnt/user/0", 0o710, AID_SHELL, AID_EVERYBODY),
        ("/mnt/user/0/self", 0o755, 0, 0),
        ("/mnt/user/0/emulated", 0o755, 0, 0),
        ("/mnt/user/0/emulated/0", 0o755, 0, 0),
        ("/mnt/pass_through/0", 0o710, 0, AID_MEDIA_RW),
        ("/mnt/pass_through/0/self", 0o710, 0, AID_MEDIA_RW),
        ("/mnt/pass_through/0/emulated", 0o710, 0, AID_MEDIA_RW),
        ("/mnt/pass_through/0/emulated/0", 0o710, 0, AID_MEDIA_RW),
        ("/mnt/installer/0", 0o710, 0, AID_EVERYBODY),
        ("/mnt/installer/0/self", 0o755, 0, 0),
        ("/mnt/installer/0/emulated", 0o755, 0, 0),
        ("/mnt/installer/0/emulated/0", 0o755, 0, 0),
        ("/mnt/androidwritable/0", 0o710, 0, AID_EVERYBODY),
        ("/mnt/androidwritable/0/self", 0o755, 0, 0),
        ("/mnt/androidwritable/0/emulated", 0o755, 0, 0),
        ("/mnt/androidwritable/0/emulated/0", 0o755, 0, 0),
    ]);
    v
}

/// The backing tree of the primary emulated volume (`/data/media/0`, vold's `EmulatedVolume` raw path) and the standard directories
/// `MediaProvider` would create: everything below is shared and world-writable (setgid `media_rw`), except `Android/{data,obb,media}`
/// which are traversable but not listable (`IStorageManager.mkdirs` creates the per-app directories inside).
pub fn storage_backing_dirs() -> Vec<StorageDir> {
    let mut v: Vec<StorageDir> = vec![("/data/media", 0o770, AID_MEDIA_RW, AID_MEDIA_RW), ("/data/media/0", 0o2777, AID_MEDIA_RW, AID_MEDIA_RW)];
    for d in ["Alarms", "Audiobooks", "DCIM", "Documents", "Download", "Movies", "Music", "Notifications", "Pictures", "Podcasts", "Recordings", "Ringtones"] {
        v.push((Box::leak(format!("/data/media/0/{d}").into_boxed_str()), 0o2777, AID_MEDIA_RW, AID_MEDIA_RW));
    }
    for d in ["Android", "Android/data", "Android/obb", "Android/media"] {
        v.push((Box::leak(format!("/data/media/0/{d}").into_boxed_str()), 0o2771, AID_MEDIA_RW, AID_MEDIA_RW));
    }
    v
}

/// The emulated storage of user 0 (docs/SYSTEM.md 8.9). vold is not here: `/data/media/0` is bind-mounted at `emulated/0` of every view
/// instead of being served by a FUSE daemon, the views get their `primary` symlinks, and `/mnt/user/0` is bound at `/storage` like init's
/// `post-fs` does. An app the zygote started with a storage mount mode then sees `/storage/emulated/0` (and `/sdcard`) as real, writable
/// directories; the access control between apps is the ownership of `Android/data/<pkg>` (created by `IStorageManager.mkdirs`).
fn emulated_storage(root: &Path, notes: &mut Vec<String>) {
    let p = |d: &str| root.join(d.trim_start_matches('/'));
    let mut failed = vec![];
    for (d, mode, uid, gid) in storage_backing_dirs().into_iter().chain(storage_view_dirs()) {
        if let Err(e) = sys::mkdir_own(&p(d), mode, uid, gid) {
            failed.push(format!("{d}: {e}"));
        }
    }
    let mut bound = 0;
    for view in ["/mnt/user/0", "/mnt/pass_through/0", "/mnt/installer/0", "/mnt/androidwritable/0"] {
        let target = p(&format!("{view}/emulated/0"));
        if !sys::is_mountpoint(&target) {
            match sys::bind(p("/data/media/0"), &target, false) {
                Ok(()) => bound += 1,
                Err(e) => failed.push(format!("bind {view}/emulated/0: {e}")),
            }
        }
        for link in [format!("{view}/primary"), format!("{view}/self/primary")] {
            let _ = std::fs::remove_file(p(&link));
            if let Err(e) = sys::symlink("/storage/emulated/0", &p(&link)) {
                failed.push(format!("symlink {link}: {e}"));
            }
        }
    }
    // init.rc `post-fs`: `mount none /mnt/user/0 /storage bind rec`
    if !sys::is_mountpoint(&p("/storage/emulated/0")) {
        if let Err(e) = sys::bind(p("/mnt/user/0"), p("/storage"), true) {
            failed.push(format!("bind /storage: {e}"));
        }
    }
    // legacy names: /mnt/sdcard (init.rc), /mnt/runtime/default/self/primary
    let _ = sys::symlink("/storage/self/primary", &p("/mnt/sdcard"));
    note!(notes, "emulated storage: /data/media/0 bound at {bound} view(s) + /storage{}", if failed.is_empty() { String::new() } else { format!("; FAILED: {failed:?}") });
}

/// What vold's `init_user0` / `prepare_user_storage` creates for user 0.
fn user0_dirs(root: &Path) -> io::Result<()> {
    let p = |d: &str| root.join(d.trim_start_matches('/'));
    sys::mkdir_own(&p("/data/data"), 0o771, SYSTEM_UID, SYSTEM_GID)?;
    let _ = std::fs::create_dir_all(p("/data/user"));
    sys::symlink("/data/data", &p("/data/user/0"))?;
    for (d, mode, uid, gid) in [
        ("/data/user_de/0", 0o771, 1000, 1000),
        ("/data/system_ce/0", 0o770, 1000, 1000),
        ("/data/system_de/0", 0o770, 1000, 1000),
        ("/data/misc_ce/0", 0o771, 1000, 9998),
        ("/data/misc_de/0", 0o771, 1000, 9998),
        ("/data/media/0", 0o770, 1023, 1023),
        ("/data/vendor_ce/0", 0o771, 0, 0),
        ("/data/vendor_de/0", 0o771, 0, 0),
    ] {
        sys::mkdir_own(&p(d), mode, uid, gid)?;
    }
    Ok(())
}

/// apexd writes `/apex/apex-info-list.xml`; the rootfs worker's extractor writes it into the image. If it is missing
/// we generate it from `/apex/<name>/apex_manifest.pb` (field 1 = name, field 2 = version) in a tmpfs file bound over it.
fn ensure_apex_info_list(root: &Path, notes: &mut Vec<String>) -> io::Result<()> {
    let list = root.join("apex/apex-info-list.xml");
    if list.exists() {
        note!(notes, "apex-info-list.xml: present in the image ({} bytes)", std::fs::metadata(&list)?.len());
        return Ok(());
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<apex-info-list>\n");
    let mut names: Vec<_> = std::fs::read_dir(root.join("apex"))?.filter_map(Result::ok).filter(|e| !e.file_name().to_string_lossy().contains('@') && e.path().join("apex_manifest.pb").exists()).collect();
    names.sort_by_key(|e| e.file_name());
    for e in &names {
        let pb = std::fs::read(e.path().join("apex_manifest.pb"))?;
        let (name, ver) = parse_manifest(&pb);
        xml.push_str(&format!("<apex-info moduleName=\"{name}\" modulePath=\"/system/apex/{name}.apex\" preinstalledModulePath=\"/system/apex/{name}.apex\" versionCode=\"{ver}\" versionName=\"\" isFactory=\"true\" isActive=\"true\" lastUpdateMillis=\"0\" provideSharedApexLibs=\"false\"/>\n"));
    }
    xml.push_str("</apex-info-list>\n");
    let tmp = root.join("tmp/apex-info-list.xml");
    std::fs::write(&tmp, xml)?;
    // /apex is a read-only bind: bind a file over the (nonexistent) name is impossible, so remount rw briefly
    sys::mount("none", root.join("apex"), None, libc::MS_REMOUNT | libc::MS_BIND, None)?;
    std::fs::copy(&tmp, &list)?;
    sys::remount_ro(root.join("apex"))?;
    note!(notes, "apex-info-list.xml: generated for {} apexes", names.len());
    Ok(())
}

/// Copies the ashmem shim into the (read-only) `/system` of the Android root.
fn install_ashmem_shim(root: &Path, src: &Path) -> io::Result<()> {
    sys::mount("none", root.join("system"), None, libc::MS_REMOUNT | libc::MS_BIND, None)?;
    let r = (|| {
        let dst = root.join(ASHMEM_SHIM_PATH.trim_start_matches('/'));
        std::fs::copy(src, &dst)?;
        std::fs::set_permissions(&dst, std::os::unix::fs::PermissionsExt::from_mode(0o644))
    })();
    let _ = sys::remount_ro(root.join("system"));
    r
}

/// Copies a shim library into the (read-only) `/system` of the Android root (the same remount dance as [`install_ashmem_shim`]).
fn install_shim(root: &Path, src: &Path, dst_android: &str) -> io::Result<()> {
    sys::mount("none", root.join("system"), None, libc::MS_REMOUNT | libc::MS_BIND, None)?;
    let r = (|| {
        let dst = root.join(dst_android.trim_start_matches('/'));
        std::fs::copy(src, &dst)?;
        std::fs::set_permissions(&dst, std::os::unix::fs::PermissionsExt::from_mode(0o644))
    })();
    let _ = sys::remount_ro(root.join("system"));
    r
}

/// Minimal protobuf read of `ApexManifest` { string name = 1; int64 version = 2; }.
pub fn parse_manifest(b: &[u8]) -> (String, u64) {
    let (mut i, mut name, mut ver) = (0, String::new(), 0u64);
    let varint = |i: &mut usize| {
        let (mut v, mut s) = (0u64, 0);
        while *i < b.len() {
            let c = b[*i];
            *i += 1;
            v |= ((c & 0x7f) as u64) << s;
            s += 7;
            if c & 0x80 == 0 {
                break;
            }
        }
        v
    };
    while i < b.len() {
        let tag = varint(&mut i);
        match tag & 7 {
            0 => {
                let v = varint(&mut i);
                if tag >> 3 == 2 {
                    ver = v;
                }
            }
            2 => {
                let l = varint(&mut i) as usize;
                if tag >> 3 == 1 {
                    name = String::from_utf8_lossy(&b[i..(i + l).min(b.len())]).into_owned();
                }
                i += l;
            }
            1 => i += 8,
            5 => i += 4,
            _ => break,
        }
    }
    (name, ver)
}

#[cfg(test)]
mod tests {
    #[test]
    fn emulated_storage_skeleton_matches_what_the_zygote_and_vold_expect() {
        let views = super::storage_view_dirs();
        let find = |p: &str| views.iter().find(|d| d.0 == p).copied().unwrap_or_else(|| panic!("{p} missing"));
        // every view the zygote can bind at /storage (MountEmulatedStorage) has emulated/0 and the `self` directory
        for v in ["/mnt/user/0", "/mnt/pass_through/0", "/mnt/installer/0", "/mnt/androidwritable/0"] {
            find(v);
            find(&format!("{v}/emulated/0"));
            find(&format!("{v}/self"));
        }
        // Zygote.cpp: PrepareDir(/mnt/user/0, 0710, AID_SHELL, everybody) and PrepareDir(/mnt/pass_through/0, 0710, AID_ROOT, AID_MEDIA_RW)
        assert_eq!(find("/mnt/user/0"), ("/mnt/user/0", 0o710, 2000, 9997));
        assert_eq!(find("/mnt/pass_through/0"), ("/mnt/pass_through/0", 0o710, 0, 1023));
        // parents come before children (mkdir order)
        for (i, d) in views.iter().enumerate() {
            if let Some((parent, _)) = d.0.rsplit_once('/') {
                if !parent.is_empty() && parent != "/mnt" {
                    assert!(views[..i].iter().any(|p| p.0 == parent), "{} before its parent {parent}", d.0);
                }
            }
        }
        let backing = super::storage_backing_dirs();
        let m = |p: &str| backing.iter().find(|d| d.0 == p).unwrap_or_else(|| panic!("{p}")).1;
        assert_eq!(m("/data/media/0"), 0o2777, "shared part: world-writable, setgid media_rw");
        assert_eq!(m("/data/media/0/Android/data"), 0o2771, "traversable, not listable: the apps' own directories are made by mkdirs");
        assert_eq!(m("/data/media/0/Download"), 0o2777);
    }

    #[test]
    fn manifest_pb() {
        // name="com.x" version=7 plus an unknown length-delimited field 4
        let mut b = vec![0x0a, 5];
        b.extend(b"com.x");
        b.extend([0x10, 7, 0x22, 2, 1, 2]);
        assert_eq!(super::parse_manifest(&b), ("com.x".to_string(), 7));
    }
}
