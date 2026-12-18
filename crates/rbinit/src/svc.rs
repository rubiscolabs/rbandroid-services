//! Starting processes the way init starts services: optional chroot into the Android root, uid/gid/groups,
//! an environment, listening sockets passed as fds (`ANDROID_SOCKET_<name>`), stdout/stderr forwarded to our
//! stderr with a prefix. Plus a reaper (we are pid 1 of our pid namespace).

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};

/// A `socket NAME stream MODE USER GROUP` line of a service definition, created by us and handed over.
pub struct SocketSpec {
    pub name: String,
    /// Path inside the Android root, e.g. `/dev/socket/zygote`.
    pub path: PathBuf,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

pub struct Spec {
    pub name: String,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub chroot: Option<PathBuf>,
    pub cwd: String,
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
    pub sockets: Vec<SocketSpec>,
    /// Android root as seen by us, to place the sockets (`root/dev/socket/...`).
    pub root: PathBuf,
    /// Paths to `writepid`.
    pub writepid: Vec<PathBuf>,
    /// stdin/stdout/stderr = /dev/null, like init's services: the zygote's fd allowlist aborts on pipes ("Unsupported st_mode for FD 62: FIFO").
    pub stdio_null: bool,
    /// Linux capabilities (bit = `CAP_*` number) the process keeps after dropping to `uid` (permitted, effective,
    /// inheritable and ambient, so they survive the exec): what init's `capabilities` option / zygote's
    /// `--capabilities` give system_server. `0` = none (a plain uid change drops everything).
    pub caps: u64,
    /// Do not call `setgroups` (keep the supplementary groups of the caller). Only for rbnative's `--gpu`: the host's `video` group (which
    /// owns /dev/dma_heap/system) cannot be mapped into the user namespace, but a process that never calls setgroups keeps it.
    pub keep_groups: bool,
}

impl Spec {
    pub fn new(name: &str, argv: &[&str]) -> Spec {
        Spec {
            name: name.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: BTreeMap::new(),
            chroot: None,
            cwd: "/".into(),
            uid: 0,
            gid: 0,
            groups: vec![],
            sockets: vec![],
            root: PathBuf::from("/"),
            writepid: vec![],
            stdio_null: false,
            caps: 0,
            keep_groups: false,
        }
    }
}

/// `CAP_*` numbers (linux/capability.h) used by the Rubisco daemons.
pub mod cap {
    pub const CHOWN: u64 = 1 << 0;
    pub const FOWNER: u64 = 1 << 3;
    pub const DAC_OVERRIDE: u64 = 1 << 1;
    pub const KILL: u64 = 1 << 5;
    pub const NET_BIND_SERVICE: u64 = 1 << 10;
    pub const NET_BROADCAST: u64 = 1 << 11;
    pub const NET_ADMIN: u64 = 1 << 12;
    pub const NET_RAW: u64 = 1 << 13;
    pub const IPC_LOCK: u64 = 1 << 14;
    pub const SYS_MODULE: u64 = 1 << 16;
    pub const SYS_PTRACE: u64 = 1 << 19;
    pub const SYS_NICE: u64 = 1 << 23;
    pub const SYS_RESOURCE: u64 = 1 << 24;
    pub const SYS_TIME: u64 = 1 << 25;
    pub const SYS_TTY_CONFIG: u64 = 1 << 26;
    pub const WAKE_ALARM: u64 = 1 << 35;
    pub const BLOCK_SUSPEND: u64 = 1 << 36;
    /// What `ZygoteInit.forkSystemServer` grants system_server, plus what the Rust server needs because it writes
    /// `/proc/<pid>/oom_score_adj` and cgroup files itself (lmkd/cgroup helpers in stock Android) and because it stands in for vold's
    /// `setupAppDir` (`IStorageManager.mkdirs`: creates `Android/data/<pkg>` owned by the app's uid: CHOWN, FOWNER; docs/SYSTEM.md 8.9).
    pub const SYSTEM_SERVER: u64 = IPC_LOCK | KILL | NET_ADMIN | NET_BIND_SERVICE | NET_BROADCAST | NET_RAW | SYS_MODULE | SYS_NICE
        | SYS_PTRACE | SYS_TIME | SYS_TTY_CONFIG | WAKE_ALARM | BLOCK_SUSPEND | SYS_RESOURCE | DAC_OVERRIDE | CHOWN | FOWNER;
}

/// Keep `caps` across the uid change and the exec. Between fork and exec: raw syscalls only.
///
/// # Safety
/// Call in a freshly forked child, before `setuid` (`prepare`) and right after it (`apply`).
unsafe fn caps_prepare() -> io::Result<()> {
    // SAFETY: plain prctl.
    if unsafe { libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// # Safety
/// See [`caps_prepare`]; call after `setuid`.
unsafe fn caps_apply(mask: u64) -> io::Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let hdr = Header { version: 0x2008_0522, pid: 0 };
    let lo = mask as u32;
    let hi = (mask >> 32) as u32;
    let data = [Data { effective: lo, permitted: lo, inheritable: lo }, Data { effective: hi, permitted: hi, inheritable: hi }];
    // SAFETY: capset(2) with a v3 header and two data structs.
    if unsafe { libc::syscall(libc::SYS_capset, &hdr as *const Header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for c in 0..64u64 {
        if mask & (1 << c) != 0 {
            // SAFETY: PR_CAP_AMBIENT_RAISE of a cap that is permitted and inheritable.
            if unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, c as libc::c_ulong, 0, 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// fd of `/proc/<holder>/ns/mnt`: the one long-lived mount namespace all Android processes live in (like init's).
static ANDROID_NS_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// fd of the Android root directory (inside the namespace), received from the holder over a socketpair.
static ANDROID_ROOT_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Create the Android mount namespace: a child that unshares the mount namespace, makes `root` its real root
/// (the rootfs moved over `/`) and then just sleeps; Android processes `setns` into it.
///
/// Why not a bare `chroot` per process: `/proc/self/fd/N` and `/proc/self/maps` then show `/aroot/...` paths and
/// ART's fd allowlist at fork aborts the zygote ("Not allowlisted (4): /aroot/sys/kernel/tracing/trace_marker").
/// Why not an `unshare + pivot_root` per process: the zygote itself `unshare`s again at startup
/// (`UnmountStorageOnInit`), and with a private copy per service the fds it opened before (trace_marker) belong to a
/// mount tree its new root cannot reach, so the same abort comes back with root-less paths ("/trace_marker").
/// A single long-lived namespace is what Android has.
pub fn create_android_ns(root: &Path) -> io::Result<i32> {
    let c = std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
    let mut sv = [0i32; 2];
    // SAFETY: valid pointer to two ints.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, sv.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the child only makes raw syscalls on prepared data until it pauses forever.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // SAFETY: child of a fork; async-signal-safe syscalls only.
        unsafe {
            // initramfs-style switch_root, not pivot_root: `setns` always puts a process at `mnt_ns->root` (the
            // namespace's ORIGINAL root mount, which pivot_root does not change), so the Android root must be mounted
            // exactly ON that root dentry ("MS_MOVE over /"): then a joiner's "/" resolves to it, and d_path (which
            // stops at the process root) yields clean "/system/..." paths.
            let ok = libc::unshare(libc::CLONE_NEWNS) == 0
                && libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) == 0
                && libc::chdir(c.as_ptr()) == 0
                && libc::mount(c".".as_ptr(), c"/".as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()) == 0
                && libc::chroot(c".".as_ptr()) == 0
                && libc::chdir(c"/".as_ptr()) == 0;
            if !ok {
                libc::_exit(111);
            }
            // send two fds to the parent: our root directory (the mount moved over "/") and OUR OWN mount namespace. The namespace fd is
            // opened HERE through `/proc/self`, never by the parent through `/proc/<holder pid>`: rbinit is pid 1 of a fresh pid namespace
            // but its `/proc` is still the procfs of the outer one (the rig's initramfs mount), where the holder's pid means some OTHER
            // process (pid 9 = a kernel thread, in the VM). `setns` then joined the VM's initial mount namespace while the root fd belonged to
            // this one: path walks worked, but every mount/umount/unshare-then-mount of an Android process failed with EINVAL
            // (`check_mnt`: the root mount is not in the caller's namespace), so no zygote child could `MountEmulatedStorage`.
            let rfd = libc::open(c"/".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC);
            let nfd = libc::open(c"/proc/self/ns/mnt".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
            let mut dummy = [0u8; 1];
            let mut iov = libc::iovec { iov_base: dummy.as_mut_ptr().cast(), iov_len: 1 };
            let mut cbuf = [0u64; 8];
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(8) as _; // `as _`: usize on glibc, u32 on musl
            let cm = libc::CMSG_FIRSTHDR(&msg);
            (*cm).cmsg_level = libc::SOL_SOCKET;
            (*cm).cmsg_type = libc::SCM_RIGHTS;
            (*cm).cmsg_len = libc::CMSG_LEN(8) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cm) as *mut [i32; 2], [rfd, nfd]);
            if rfd < 0 || nfd < 0 || libc::sendmsg(sv[1], &msg, 0) < 0 {
                libc::_exit(112);
            }
            loop {
                libc::pause();
            }
        }
    }
    // the holder sends its root directory and its mount namespace once it has switched roots (see above); a holder that died first
    // closes the socket and shows up here
    let (rfd, nfd) = {
        let mut dummy = [0u8; 1];
        let mut iov = libc::iovec { iov_base: dummy.as_mut_ptr().cast(), iov_len: 1 };
        let mut cbuf = [0u64; 8];
        // SAFETY: zeroed msghdr pointed at live buffers; CMSG_* walk what the kernel wrote.
        let got = unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = std::mem::size_of_val(&cbuf) as _;
            let mut tv = libc::timeval { tv_sec: 5, tv_usec: 0 };
            libc::setsockopt(sv[0], libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&mut tv as *mut libc::timeval).cast(), std::mem::size_of::<libc::timeval>() as u32);
            if libc::recvmsg(sv[0], &mut msg, libc::MSG_CMSG_CLOEXEC) < 0 {
                None
            } else {
                let cm = libc::CMSG_FIRSTHDR(&msg);
                if cm.is_null() || ((*cm).cmsg_len as usize) < libc::CMSG_LEN(8) as usize {
                    Some(Err("namespace holder sent no fds"))
                } else {
                    Some(Ok(std::ptr::read_unaligned(libc::CMSG_DATA(cm) as *const [i32; 2])))
                }
            }
        };
        match got {
            Some(Ok([r, n])) => (r, n),
            Some(Err(e)) => return Err(io::Error::other(e)),
            None => {
                let why = io::Error::last_os_error();
                return Err(match wait_exit(pid, std::time::Duration::from_millis(200)) {
                    Some(st) => io::Error::other(format!("namespace holder exited: {}", describe_status(st))),
                    None => io::Error::other(format!("namespace holder did not send its root: {why}")),
                });
            }
        }
    };
    ANDROID_ROOT_FD.store(rfd, std::sync::atomic::Ordering::SeqCst);
    ANDROID_NS_FD.store(nfd, std::sync::atomic::Ordering::SeqCst);
    Ok(pid)
}

/// Enter the Android namespace (or, if none was created, pivot into `root` in a private copy).
///
/// # Safety
/// Call only in a freshly forked child (own fs_struct), between fork and exec.
pub unsafe fn enter_root(root: &Path) -> io::Result<()> {
    let fd = ANDROID_NS_FD.load(std::sync::atomic::Ordering::SeqCst);
    // SAFETY: raw syscalls on valid fds / NUL-terminated strings.
    unsafe {
        if fd >= 0 {
            // setns leaves root = cwd = the namespace's original root (O), shadowed by the Android root moved over it:
            // fchdir into the holder's root dir fd and chroot(".") (what switch_root does)
            let rfd = ANDROID_ROOT_FD.load(std::sync::atomic::Ordering::SeqCst);
            if libc::setns(fd, libc::CLONE_NEWNS) != 0 || libc::fchdir(rfd) != 0 || libc::chroot(c".".as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
                let e = io::Error::last_os_error();
                return Err(io::Error::new(e.kind(), format!("enter_root setns: {e}")));
            }
            return Ok(());
        }
        let c = std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).unwrap();
        if libc::unshare(libc::CLONE_NEWNS) != 0
            || libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) != 0
            || libc::chdir(c.as_ptr()) != 0
            || libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) != 0
            || libc::umount2(c".".as_ptr(), libc::MNT_DETACH) != 0
            || libc::chdir(c"/".as_ptr()) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Spawn. Returns the pid; output is forwarded by a thread.
pub fn spawn(spec: &Spec) -> io::Result<i32> {
    let mut cmd = Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..]).env_clear().envs(&spec.env).current_dir("/");
    if spec.stdio_null {
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    } else {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    // Listening sockets are created in the child AFTER chroot, so that their bound name is the in-chroot path
    // (`/dev/socket/zygote`): libcutils' android_get_control_socket() compares getsockname() with that path and
    // returns -1 on a mismatch (seen as "Unable to fetch Zygote socket file descriptor" when we bound them from outside).
    struct Sock {
        path: std::ffi::CString,
        uid: u32,
        gid: u32,
        mode: u32,
        fd: i32,
    }
    let in_chroot = spec.chroot.is_some();
    let mut socks: Vec<Sock> = vec![];
    for (i, s) in spec.sockets.iter().enumerate() {
        let host = if in_chroot { s.path.clone() } else { spec.root.join(s.path.strip_prefix("/").unwrap_or(&s.path)) };
        let fd = 100 + i as i32;
        cmd.env(format!("ANDROID_SOCKET_{}", s.name), fd.to_string());
        socks.push(Sock { path: std::ffi::CString::new(host.as_os_str().as_encoded_bytes()).unwrap(), uid: s.uid, gid: s.gid, mode: s.mode, fd });
    }
    // init runs its services with umask 077 and every app inherits it from the zygote (oracle probe proc.status.Umask: 0077 on real Android, 0022 here before)
    let set_umask = spec.name == "zygote";
    let (chroot, cwd, uid, gid, groups, caps, keep_groups) = (spec.chroot.clone(), spec.cwd.clone(), spec.uid, spec.gid, spec.groups.clone(), spec.caps, spec.keep_groups);
    let writepid = spec.writepid.iter().map(|p| spec.root.join(p.strip_prefix("/").unwrap_or(p))).collect::<Vec<_>>();
    // SAFETY: between fork and exec the closure only makes raw syscalls (chroot, socket, bind, listen, dup2, ...)
    // on data prepared before the fork; no allocation happens on the success path.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(r) = &chroot {
                enter_root(r)?;
            }
            let c = std::ffi::CString::new(cwd.as_str()).unwrap();
            if libc::chdir(c.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            for s in &socks {
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut addr: libc::sockaddr_un = std::mem::zeroed();
                addr.sun_family = libc::AF_UNIX as u16;
                let b = s.path.as_bytes();
                if b.len() >= addr.sun_path.len() {
                    return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
                }
                for (i, ch) in b.iter().enumerate() {
                    addr.sun_path[i] = *ch as libc::c_char;
                }
                libc::unlink(s.path.as_ptr());
                if libc::bind(fd, (&addr as *const libc::sockaddr_un).cast(), std::mem::size_of::<libc::sockaddr_un>() as u32) != 0
                    || libc::chown(s.path.as_ptr(), s.uid, s.gid) != 0
                    || libc::chmod(s.path.as_ptr(), s.mode) != 0
                    || libc::listen(fd, 8) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                if libc::dup2(fd, s.fd) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::close(fd);
            }
            if !keep_groups && libc::setgroups(groups.len(), groups.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if caps != 0 {
                caps_prepare()?;
            }
            if libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            if caps != 0 {
                caps_apply(caps)?;
            }
            if set_umask {
                libc::umask(0o077);
            }
            Ok(())
        });
    }
    let mut child = {
        let _g = SPAWN_LOCK.lock().unwrap();
        touch_child_activity();
        cmd.spawn().map_err(|e| io::Error::new(e.kind(), format!("spawn {}: {e}", spec.argv[0])))?
    };
    let pid = child.id() as i32;
    for p in writepid {
        let _ = std::fs::write(p, format!("{pid}\n"));
    }
    forward(&spec.name, child.stdout.take(), false);
    forward(&spec.name, child.stderr.take(), true);
    std::mem::forget(child); // we reap with the Reaper
    Ok(pid)
}

fn forward<R: std::io::Read + Send + 'static>(name: &str, r: Option<R>, _err: bool) {
    let Some(r) = r else { return };
    let name = name.to_string();
    std::thread::spawn(move || {
        for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
            let l = String::from_utf8_lossy(&line).into_owned();
            eprintln!("[{name}] {l}");
            CAPTURED.lock().unwrap().push((name.clone(), l));
        }
    });
}

/// Every line our services printed (stdout/stderr), so the test driver can assert on them.
static CAPTURED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Every captured line of every service, in arrival order.
pub fn captured_all() -> Vec<(String, String)> {
    CAPTURED.lock().unwrap().clone()
}

pub fn captured(service: &str) -> Vec<String> {
    CAPTURED.lock().unwrap().iter().filter(|(n, _)| n == service).map(|(_, l)| l.clone()).collect()
}

/// Wait until a line of `service` contains `needle`.
pub fn wait_line(service: &str, needle: &str, timeout: std::time::Duration) -> Option<String> {
    let start = std::time::Instant::now();
    loop {
        if let Some(l) = captured(service).into_iter().find(|l| l.contains(needle)) {
            return Some(l);
        }
        if start.elapsed() > timeout {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Exit statuses of every child (we are pid 1 of our pid namespace and reap all of them).
static EXITS: Mutex<BTreeMap<i32, i32>> = Mutex::new(BTreeMap::new());
static EXITS_CV: Condvar = Condvar::new();
static SPAWN_LOCK: Mutex<()> = Mutex::new(());
/// Milliseconds (of `mono_ms`) of the last spawn / reaped child: the reaper polls fast around those and slowly while nothing happens
static LAST_CHILD_ACTIVITY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn mono_ms() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
}

fn touch_child_activity() {
    LAST_CHILD_ACTIVITY_MS.store(mono_ms(), std::sync::atomic::Ordering::Relaxed);
}

/// Reaps every child (pid 1 duty) and lets callers wait for a specific pid.
pub struct Reaper;

impl Reaper {
    pub fn start() -> Arc<Reaper> {
        std::thread::Builder::new()
            .name("reaper".into())
            .spawn(move || loop {
                let mut st = 0;
                let pid = {
                    // never reap while std::process::Command::spawn is running: on a failed pre_exec it does its own waitpid
                    let _g = SPAWN_LOCK.lock().unwrap();
                    // SAFETY: valid pointer to a live c_int.
                    unsafe { libc::waitpid(-1, &mut st, libc::WNOHANG) }
                };
                if pid > 0 {
                    touch_child_activity();
                    EXITS.lock().unwrap().insert(pid, st);
                    EXITS_CV.notify_all();
                } else {
                    // 5 ms while children are being started or have just exited (a waiter wants the status promptly), 100 ms otherwise:
                    // a 5 ms poll for ever was 200 wakeups a second of an idle system
                    let recent = mono_ms().saturating_sub(LAST_CHILD_ACTIVITY_MS.load(std::sync::atomic::Ordering::Relaxed)) < 3000;
                    std::thread::sleep(std::time::Duration::from_millis(if recent { 5 } else { 100 }));
                }
            })
            .unwrap();
        Arc::new(Reaper)
    }

    /// Wait up to `timeout` for `pid` to exit; returns its raw wait status.
    pub fn wait(&self, pid: i32, timeout: std::time::Duration) -> Option<i32> {
        wait_exit(pid, timeout)
    }

    pub fn exited(&self, pid: i32) -> Option<i32> {
        EXITS.lock().unwrap().get(&pid).copied()
    }
}

pub fn wait_exit(pid: i32, timeout: std::time::Duration) -> Option<i32> {
    let g = EXITS.lock().unwrap();
    let (g, _) = EXITS_CV.wait_timeout_while(g, timeout, |m| !m.contains_key(&pid)).unwrap();
    g.get(&pid).copied()
}

pub fn describe_status(st: i32) -> String {
    if libc::WIFEXITED(st) {
        format!("exit {}", libc::WEXITSTATUS(st))
    } else if libc::WIFSIGNALED(st) {
        format!("killed by signal {}", libc::WTERMSIG(st))
    } else {
        format!("status {st:#x}")
    }
}

pub const RUN_TIMEOUT_S: u32 = 20;

/// Run a command to completion in the Android root as `uid`; returns (status, combined output).
pub fn run_in_root(root: &Path, argv: &[&str], env: &BTreeMap<String, String>, uid: u32, gid: u32, groups: &[u32]) -> io::Result<(i32, String)> {
    run_in_root_for(root, argv, env, uid, gid, groups, RUN_TIMEOUT_S)
}

/// [`run_in_root`] with a watchdog of `timeout_s` seconds. The command runs in its own process group and the watchdog kills the WHOLE group: a
/// `timeout -s KILL N cmd` wrapper killed alone left `cmd` running as an orphan that kept the output pipe open, so the reader (and the driver of a
/// long CTS class) never saw EOF (the "instrumentation stall", docs/ORACLE.md 8).
pub fn run_in_root_for(root: &Path, argv: &[&str], env: &BTreeMap<String, String>, uid: u32, gid: u32, groups: &[u32], timeout_s: u32) -> io::Result<(i32, String)> {
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..]).env_clear().envs(env).stdin(Stdio::null());
    let (r, w) = pipe()?;
    cmd.stdout(Stdio::from(w.try_clone()?)).stderr(Stdio::from(w));
    let root = root.to_path_buf();
    let groups = groups.to_vec();
    // SAFETY: only async-signal-safe libc calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            libc::setpgid(0, 0);
            enter_root(&root)?;
            if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = {
        let _g = SPAWN_LOCK.lock().unwrap();
        touch_child_activity();
        cmd.spawn().map_err(|e| io::Error::new(e.kind(), format!("spawn {}: {e}", argv[0])))?
    };
    drop(cmd); // closes our copies of the write end
    let pid = child.id() as i32;
    std::mem::forget(child);
    // watchdog: a hung Android command must not hang the whole boot test
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (d, t) = (done.clone(), timed_out.clone());
        std::thread::spawn(move || {
            for _ in 0..(timeout_s * 10) {
                if d.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            t.store(true, std::sync::atomic::Ordering::SeqCst);
            // SAFETY: plain kill of our own child.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        });
    }
    let mut out = String::new();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::fs::File::from(r), &mut bytes)?;
    out.push_str(&String::from_utf8_lossy(&bytes));
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    if timed_out.load(std::sync::atomic::Ordering::SeqCst) {
        out.push_str(&format!("\n[rbinit: TIMEOUT after {timeout_s}s, killed {}]", argv[0]));
    }
    let st = wait_exit(pid, std::time::Duration::from_secs(10)).unwrap_or(-1);
    Ok((st, out))
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0i32; 2];
    // SAFETY: fds has room for two ints.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: freshly created fds we own.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

#[allow(dead_code)]
fn _keep(fd: OwnedFd) -> i32 {
    fd.into_raw_fd()
}
