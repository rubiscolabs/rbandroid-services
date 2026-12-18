//! `rbnative`: run a program as pid 1 of a private, rootless sandbox on THIS host (no VM, no root): the native counterpart of
//! `tools/vm/run.sh` for the Android boot stages. See `docs/NATIVE.md`.
//!
//! ```text
//! rbnative --name N --dir RUNDIR --rootfs android/rootfs [--timeout S] [--gpu] [--net none|pasta] [--data-dir D] [--out-dir D]
//!          [--keep-run] [--idmap android|compact] [--add HOST:GUEST[:rw][:own=UID]]... [--bridge-socket REAL:GUEST[:dbus|raw][:uid=N]]...
//!          [--env K=V]... [--check] -- PROGRAM ARGS...
//! ```
//!
//! `--add HOST:GUEST:own=UID` makes the bind-mounted file or directory owned by the sandbox's UID (Android's `system` is 1000), which is what a
//! service inside needs to write into a directory of the user's. `--bridge-socket REAL:GUEST` is the host-side relay of [`rbinit::bridge`]: a
//! socket of the user's session (the session bus, PulseAudio) as a socket at GUEST that only the sandbox's root and UID can use.
//!
//! What it builds (all with unprivileged namespaces, nothing outside `RUNDIR` is written):
//!
//! * a user namespace with a MULTI-id map made by `newuidmap`/`newgidmap` (inside 0 = you, inside 1.. = your subuid range), so
//!   zygote/installd can `setuid(10000+)`, `setgroups(...)` for real;
//! * mount, pid (the program is pid 1), ipc, uts, net (loopback only), cgroup namespaces;
//! * a "VM-like" root (what `tools/vm/run.sh` gives the guest): `/usr` of the host (ro), `/dev` (host nodes bound in), `/proc`, `/sys`,
//!   `/tmp`, `/run`, `/out`, the program and every `--add` at its guest path, `/mnt/data` = the Android root (overlayfs over the extracted
//!   `android/rootfs/rootdir`, with `system vendor system_ext product` as overlays and `apex system_dlkm` read-only binds) and
//!   `/mnt/data2` = the data directory. The same `rbinit boot --root-src /mnt/data --data /mnt/data2 ...` command line as in the VM works;
//! * a supervisor (this process, outside the sandbox): timeout watchdog, SIGINT/SIGTERM handling, `cgroup.kill`, and a janitor that
//!   re-enters the user namespace to delete files owned by subuids (which you cannot delete from outside).

use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rbinit::sys;

#[derive(Clone, Debug)]
struct Add {
    host: PathBuf,
    guest: PathBuf,
    rw: bool,
    /// Owned by this uid (and gid) of the sandbox after the bind (`:own=UID`).
    own: Option<u32>,
}

/// `--bridge-socket REAL:GUEST[:dbus|raw][:uid=N]`
#[derive(Clone, Debug)]
struct BridgeOpt {
    real: PathBuf,
    guest: PathBuf,
    kind: rbinit::bridge::Kind,
    uid: Option<u32>,
}

#[derive(Clone, Debug, Default)]
struct Opts {
    name: String,
    dir: PathBuf,
    rootfs: PathBuf,
    timeout: u64,
    gpu: bool,
    /// `--v4l2-dec`: bind the host's V4L2 video decoder (Venus) into the guest as /dev/video-decoder (hardware video decode, docs/HWDEC.md).
    v4l2_dec: bool,
    net: String,
    data_dir: Option<PathBuf>,
    data_template: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    keep_run: bool,
    idmap: String,
    adds: Vec<Add>,
    bridges: Vec<BridgeOpt>,
    env: Vec<(String, String)>,
    prog: Vec<String>,
    check: bool,
    clean: bool,
    /// `--run`: PROGRAM as root of a user namespace with the sandbox's id map, no other namespace (the data migration: chown to subuids).
    run: bool,
    verbose: bool,
    /// `--wayland PATH`: a Wayland compositor socket on the HOST. Connected here (as you) and the connected fd handed to the program as
    /// `RB_WAYLAND_FD` (the sandbox's uid 1000 could not connect to your 0755 socket itself, and the path is not visible inside).
    wayland: Option<PathBuf>,
    wayland_fd: Option<i32>,
}

fn die(m: &str) -> ! {
    eprintln!("rbnative: {m}");
    std::process::exit(125)
}

fn parse() -> Opts {
    let mut o = Opts { timeout: 600, net: "none".into(), idmap: "android".into(), ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = |n: &str| it.next().unwrap_or_else(|| die(&format!("{n} needs a value")));
        match a.as_str() {
            "--name" => o.name = val(&a),
            "--dir" => o.dir = val(&a).into(),
            "--rootfs" => o.rootfs = val(&a).into(),
            "--timeout" => o.timeout = val(&a).parse().unwrap_or_else(|_| die("bad --timeout")),
            "--gpu" => o.gpu = true,
            "--v4l2-dec" => o.v4l2_dec = true,
            "--net" => o.net = val(&a),
            "--data-dir" => o.data_dir = Some(val(&a).into()),
            "--data-template" => o.data_template = Some(val(&a).into()),
            "--out-dir" => o.out_dir = Some(val(&a).into()),
            "--keep-run" => o.keep_run = true,
            "--wayland" => o.wayland = Some(val(&a).into()),
            "--idmap" => o.idmap = val(&a),
            "--check" => o.check = true,
            "--clean" => o.clean = true,
            "--run" => o.run = true,
            "-v" | "--verbose" => o.verbose = true,
            "--env" => {
                let kv = val(&a);
                let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), ""));
                o.env.push((k.into(), v.into()));
            }
            "--add" => {
                let spec = val(&a);
                let mut it2 = spec.split(':');
                let h = it2.next().unwrap_or_default().to_string();
                let g = it2.next().map(String::from).unwrap_or_else(|| h.clone());
                let (mut rw, mut own) = (false, None);
                for f in it2 {
                    match f {
                        "rw" => rw = true,
                        _ if f.starts_with("own=") => own = Some(f[4..].parse().unwrap_or_else(|_| die("bad --add own=UID"))),
                        _ => die(&format!("--add {spec}: unknown option {f:?}")),
                    }
                }
                o.adds.push(Add { host: abs(Path::new(&h)), guest: g.into(), rw, own });
            }
            "--bridge-socket" => {
                let spec = val(&a);
                let mut it2 = spec.split(':');
                let real = it2.next().unwrap_or_default().to_string();
                let guest = it2.next().map(String::from).unwrap_or_else(|| die("--bridge-socket REAL:GUEST[:dbus|raw][:uid=N]"));
                let (mut kind, mut uid) = (rbinit::bridge::Kind::Raw, None);
                for f in it2 {
                    match f {
                        "dbus" => kind = rbinit::bridge::Kind::Dbus,
                        "raw" => kind = rbinit::bridge::Kind::Raw,
                        _ if f.starts_with("uid=") => uid = Some(f[4..].parse().unwrap_or_else(|_| die("bad --bridge-socket uid=N"))),
                        _ => die(&format!("--bridge-socket {spec}: unknown option {f:?}")),
                    }
                }
                o.bridges.push(BridgeOpt { real: abs(Path::new(&real)), guest: guest.into(), kind, uid });
            }
            "--" => {
                o.prog = it.by_ref().collect();
                break;
            }
            _ => die(&format!("unknown option {a}")),
        }
    }
    if o.name.is_empty() {
        o.name = format!("p{}", std::process::id());
    }
    if o.dir.as_os_str().is_empty() && !o.run {
        die("--dir is required");
    }
    if o.rootfs.as_os_str().is_empty() && !o.clean && !o.run {
        die("--rootfs is required");
    }
    if o.prog.is_empty() && !o.check && !o.clean {
        die("no program (after --)");
    }
    if !o.dir.as_os_str().is_empty() {
        o.dir = abs(&o.dir);
    }
    if !o.rootfs.as_os_str().is_empty() {
        o.rootfs = abs(&o.rootfs);
    }
    o.data_dir = o.data_dir.map(|d| abs(&d));
    o.data_template = o.data_template.map(|d| abs(&d));
    o.out_dir = o.out_dir.map(|d| abs(&d));
    if let Some(p) = o.wayland.clone() {
        // connect now (before any namespace): the fd is inherited by the forked supervisor children; child_b keeps exactly this one
        // a path over sockaddr_un's 108 bytes (a socket deep in a project tree) is reached through an fd of its directory
        let dirfd = p.parent().and_then(|d| fs::File::open(d).ok());
        let via = match (&dirfd, p.file_name()) {
            (Some(d), Some(n)) if p.as_os_str().len() >= 100 => {
                use std::os::fd::AsRawFd;
                PathBuf::from(format!("/proc/self/fd/{}", d.as_raw_fd())).join(n)
            }
            _ => p.clone(),
        };
        match std::os::unix::net::UnixStream::connect(&via) {
            Ok(s) => {
                use std::os::fd::IntoRawFd;
                let fd = s.into_raw_fd();
                // SAFETY: clearing CLOEXEC on our own fd (the exec of the program must inherit it).
                unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
                o.wayland_fd = Some(fd);
            }
            Err(e) => die(&format!("cannot connect to the Wayland socket {}: {e}", p.display())),
        }
    }
    o
}

fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap().join(p) }
}

fn cs(p: impl AsRef<Path>) -> CString {
    CString::new(p.as_ref().as_os_str().as_encoded_bytes()).unwrap()
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0i32; 2];
    // SAFETY: valid pointer to two ints.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        die("pipe");
    }
    // SAFETY: fresh fds from pipe2.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn write_fd(fd: &OwnedFd, b: &[u8]) {
    // SAFETY: borrowing the fd for one write.
    let mut f = unsafe { fs::File::from_raw_fd(libc::dup(fd.as_raw_fd())) };
    let _ = f.write_all(b);
}

fn read_fd(fd: &OwnedFd, n: usize) -> Option<Vec<u8>> {
    // SAFETY: duplicate fd owned by the temporary File.
    let mut f = unsafe { fs::File::from_raw_fd(libc::dup(fd.as_raw_fd())) };
    let mut b = vec![0u8; n];
    f.read_exact(&mut b).ok()?;
    Some(b)
}

static SIG: AtomicBool = AtomicBool::new(false);
extern "C" fn on_sig(_: i32) {
    SIG.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------------------------------------------- id maps

fn username() -> String {
    // SAFETY: getpwuid returns a pointer into static storage (single-threaded use).
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() {
            return std::env::var("USER").unwrap_or_default();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

/// First entry of /etc/subuid or /etc/subgid for this user (by name or numeric uid): (start, count).
fn subrange(file: &str) -> io::Result<(u32, u32)> {
    let text = fs::read_to_string(file)?;
    let (name, uid) = (username(), unsafe { libc::getuid() }.to_string());
    for l in text.lines() {
        let p: Vec<&str> = l.split(':').collect();
        if p.len() == 3 && (p[0] == name || p[0] == uid) {
            return Ok((p[1].parse().unwrap_or(0), p[2].parse().unwrap_or(0)));
        }
    }
    Err(io::Error::other(format!("{file}: no range for {name}")))
}

/// Inside-id ranges (start, len) that map consecutively onto the subordinate range. 0 is mapped separately (to you).
fn inside_ranges(kind: &str, avail: u32) -> Vec<(u32, u32)> {
    let r: Vec<(u32, u32)> = match kind {
        // every id Android uses: system/app uids and gids 1..29999 (AID_APP 10000+, AID_CACHE_GID 20000+), AID_SHARED_GID 50000+, AID_ISOLATED 99000+
        "android" => vec![(1, 29999), (50000, 10000), (99000, 1000)],
        "compact" => vec![(1, 65535)],
        _ => die("--idmap android|compact"),
    };
    let total: u32 = r.iter().map(|x| x.1).sum();
    if total > avail {
        die(&format!("the subuid range has {avail} ids, the {kind} map needs {total}"));
    }
    r
}

/// The host uid of the sandbox's `inside` uid under the map [`run_idmap`] writes (inside root = the caller; the ranges follow in `sub` order).
fn host_of_inside(ranges: &[(u32, u32)], sub_start: u32, inside: u32) -> Option<u32> {
    if inside == 0 {
        // SAFETY: getuid has no preconditions.
        return Some(unsafe { libc::getuid() });
    }
    let mut out = sub_start;
    for (start, n) in ranges {
        if inside >= *start && inside < start + n {
            return Some(out + (inside - start));
        }
        out += n;
    }
    None
}

fn run_idmap(tool: &str, pid: i32, own: u32, sub: (u32, u32), ranges: &[(u32, u32)]) -> io::Result<()> {
    let mut a: Vec<String> = vec![pid.to_string(), "0".into(), own.to_string(), "1".into()];
    let mut out = sub.0;
    for (s, n) in ranges {
        a.extend([s.to_string(), out.to_string(), n.to_string()]);
        out += n;
    }
    let st = Command::new(tool).args(&a).status().map_err(|e| io::Error::new(e.kind(), format!("{tool}: {e}")))?;
    if !st.success() {
        return Err(io::Error::other(format!("{tool} {} failed: {st}", a.join(" "))));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------- cgroup

struct Cgroup {
    path: PathBuf,
}

impl Cgroup {
    /// A child of OUR cgroup (systemd delegates the user's scope to the user): the sandbox lives and dies in it (`cgroup.kill`).
    fn create(name: &str) -> Option<Cgroup> {
        let me = fs::read_to_string("/proc/self/cgroup").ok()?;
        let rel = me.lines().find_map(|l| l.strip_prefix("0::"))?;
        let p = PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/')).join(format!("rbnative-{name}"));
        fs::create_dir(&p).ok()?;
        Some(Cgroup { path: p })
    }
    fn add(&self, pid: i32) -> io::Result<()> {
        fs::write(self.path.join("cgroup.procs"), pid.to_string())
    }
    fn kill(&self) {
        let _ = fs::write(self.path.join("cgroup.kill"), "1");
    }
    fn populated(&self) -> bool {
        fs::read_to_string(self.path.join("cgroup.events")).map(|t| t.contains("populated 1")).unwrap_or(false)
    }
}

// ---------------------------------------------------------------------------------------------------------------- supervisor

fn main() {
    let o = parse();
    if o.check {
        std::process::exit(check(&o));
    }
    if o.clean {
        std::process::exit(clean(&o));
    }
    if o.run {
        std::process::exit(run_in_userns(&o));
    }
    std::process::exit(supervise(&o));
}

fn check(o: &Opts) -> i32 {
    let mut bad = 0;
    let mut t = |ok: bool, what: String| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            bad += 1;
        }
    };
    for tool in ["/usr/bin/newuidmap", "/usr/bin/newgidmap"] {
        t(Path::new(tool).exists(), format!("{tool} present"));
    }
    t(subrange("/etc/subuid").is_ok(), format!("/etc/subuid range: {:?}", subrange("/etc/subuid").ok()));
    t(subrange("/etc/subgid").is_ok(), format!("/etc/subgid range: {:?}", subrange("/etc/subgid").ok()));
    t(fs::read_to_string("/proc/sys/user/max_user_namespaces").map(|s| s.trim() != "0").unwrap_or(false), "user.max_user_namespaces > 0".into());
    t(fs::read_to_string("/proc/filesystems").map(|s| s.contains("overlay") && s.contains("binder")).unwrap_or(false), "kernel has overlayfs + binderfs".into());
    t(Cgroup::create("check").map(|c| { let _ = fs::remove_dir(&c.path); }).is_some(), "can create a child of the current cgroup (delegation)".into());
    t(o.rootfs.join("rootdir").is_dir() && o.rootfs.join("system").is_dir(), format!("{} is the extracted Android rootfs", o.rootfs.display()));
    t(Path::new("/dev/dri/renderD128").exists(), "/dev/dri/renderD128 (for --gpu)".into());
    t(Path::new("/dev/dma_heap/system").exists(), "/dev/dma_heap/system (for --gpu)".into());
    bad
}

/// `--clean --dir D`: delete a run directory left behind by a killed supervisor (files owned by subuids need the user namespace).
fn clean(o: &Opts) -> i32 {
    let (Ok(su), Ok(sg)) = (subrange("/etc/subuid"), subrange("/etc/subgid")) else { die("no subuid/subgid range") };
    let (ur, gr) = (inside_ranges(&o.idmap, su.1), inside_ranges(&o.idmap, sg.1));
    let (c2p_r, c2p_w) = pipe();
    let (p2c_r, p2c_w) = pipe();
    // SAFETY: single-threaded fork.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        if sys::unshare(libc::CLONE_NEWUSER).is_err() {
            std::process::exit(125);
        }
        write_fd(&c2p_w, b"U");
        read_fd(&p2c_r, 1);
        let mut rc = 0;
        if let Err(e) = rm_rf(&o.dir) {
            eprintln!("rbnative: cannot remove {}: {e}", o.dir.display());
            rc = 1;
        }
        // the sandbox's cgroup (a killed supervisor leaves it): kill what is in it, then remove it
        if !o.name.is_empty() {
            if let Some(cg) = fs::read_to_string("/proc/self/cgroup").ok().and_then(|me| me.lines().find_map(|l| l.strip_prefix("0::").map(String::from))) {
                // we are in the user namespace only (same cgroup as the caller): the leftover is a sibling-level child of it
                let p = PathBuf::from("/sys/fs/cgroup").join(cg.trim_start_matches('/')).join(format!("rbnative-{}", o.name));
                if p.is_dir() {
                    let _ = fs::write(p.join("cgroup.kill"), "1");
                    std::thread::sleep(Duration::from_millis(100));
                    rmdir_tree(&p);
                }
            }
        }
        std::process::exit(rc);
    }
    read_fd(&c2p_r, 1);
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if let Err(e) = run_idmap("/usr/bin/newuidmap", pid, uid, su, &ur).and_then(|_| run_idmap("/usr/bin/newgidmap", pid, gid, sg, &gr)) {
        die(&format!("{e}"));
    }
    write_fd(&p2c_w, b"M");
    reap_exit(pid)
}

/// `--run -- PROGRAM ARGS`: the program as root of a fresh user namespace with the sandbox's id map (inside 0 = you, 1.. = your subuids), stdin /
/// stdout / stderr inherited. How the files of the sandbox's uids are written (or deleted) from outside, without a mount namespace.
fn run_in_userns(o: &Opts) -> i32 {
    let (Ok(su), Ok(sg)) = (subrange("/etc/subuid"), subrange("/etc/subgid")) else { die("no subuid/subgid range") };
    let (ur, gr) = (inside_ranges(&o.idmap, su.1), inside_ranges(&o.idmap, sg.1));
    let (c2p_r, c2p_w) = pipe();
    let (p2c_r, p2c_w) = pipe();
    // SAFETY: single-threaded fork.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        if sys::unshare(libc::CLONE_NEWUSER).is_err() {
            std::process::exit(125);
        }
        write_fd(&c2p_w, b"U");
        read_fd(&p2c_r, 1);
        let (prog, args) = o.prog.split_first().unwrap_or_else(|| die("no program (after --)"));
        let e = Command::new(prog).args(args).exec();
        eprintln!("rbnative: cannot exec {prog}: {e}");
        std::process::exit(127);
    }
    read_fd(&c2p_r, 1);
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if let Err(e) = run_idmap("/usr/bin/newuidmap", pid, uid, su, &ur).and_then(|_| run_idmap("/usr/bin/newgidmap", pid, gid, sg, &gr)) {
        die(&format!("{e}"));
    }
    write_fd(&p2c_w, b"M");
    reap_exit(pid)
}

fn supervise(o: &Opts) -> i32 {
    let t0 = Instant::now();
    let (sub_u, sub_g) = match (subrange("/etc/subuid"), subrange("/etc/subgid")) {
        (Ok(u), Ok(g)) => (u, g),
        (Err(e), _) | (_, Err(e)) => die(&format!("{e} (see docs/NATIVE.md: /etc/subuid and /etc/subgid are needed)")),
    };
    let (ur, gr) = (inside_ranges(&o.idmap, sub_u.1), inside_ranges(&o.idmap, sub_g.1));
    if let Err(e) = fs::create_dir_all(&o.dir) {
        die(&format!("cannot create {}: {e}", o.dir.display()));
    }
    // --bridge-socket: one listening socket per bridge in the run directory, bind-mounted into the sandbox like an --add file; the relay
    // thread (started once the sandbox exists) connects to the real socket as the user
    let mut with_bridges = o.clone();
    let mut bridges: Vec<rbinit::bridge::Bridge> = vec![];
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    for (i, b) in o.bridges.iter().enumerate() {
        let lp = o.dir.join("bridge").join(i.to_string());
        let listener = rbinit::bridge::listen(&lp).unwrap_or_else(|e| die(&format!("bridge {}: cannot listen on {}: {e}", b.guest.display(), lp.display())));
        // who may connect: the namespace's root (= us) and the one uid it was given (as the host sees it)
        let mut allowed_peers = vec![me];
        if let Some(h) = b.uid.and_then(|n| host_of_inside(&ur, sub_u.0, n)) {
            allowed_peers.push(h);
        }
        with_bridges.adds.push(Add { host: lp, guest: b.guest.clone(), rw: true, own: b.uid });
        bridges.push(rbinit::bridge::Bridge { listener, real: b.real.clone(), kind: b.kind, real_uid: me, allowed_peers, label: b.guest.display().to_string() });
    }
    let o = &with_bridges;
    // SAFETY: async-signal-safe handler that only stores an atomic.
    unsafe {
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, on_sig as extern "C" fn(i32) as usize);
        }
    }
    let cg = Cgroup::create(&o.name);
    let (c2p_r, c2p_w) = pipe();
    let (p2c_r, p2c_w) = pipe();
    // SAFETY: single-threaded fork.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        die("fork");
    }
    if pid == 0 {
        drop(c2p_r);
        drop(p2c_w);
        child_a(o, c2p_w, p2c_r);
    }
    drop(c2p_w);
    drop(p2c_r);
    let rc;
    let mut userns: Option<fs::File> = None;
    let mut bridges = Some(bridges);
    let mut relay: Option<rbinit::bridge::Relay> = None;
    'run: {
        if read_fd(&c2p_r, 1).is_none() {
            eprintln!("rbnative: the sandbox process died before its user namespace existed");
            rc = 125;
            break 'run;
        }
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        if let Err(e) = run_idmap("/usr/bin/newuidmap", pid, uid, sub_u, &ur).and_then(|_| run_idmap("/usr/bin/newgidmap", pid, gid, sub_g, &gr)) {
            eprintln!("rbnative: id map: {e}");
            // SAFETY: plain kill of our child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            rc = 125;
            break 'run;
        }
        match &cg {
            Some(c) => {
                if let Err(e) = c.add(pid) {
                    eprintln!("rbnative: cannot move the sandbox into {}: {e}", c.path.display());
                }
            }
            None => eprintln!("rbnative: no delegated cgroup: no cgroup.kill, the pid namespace is the only containment"),
        }
        userns = fs::File::open(format!("/proc/{pid}/ns/user")).ok();
        write_fd(&p2c_w, b"M");
        if let Some(b) = bridges.take().filter(|b| !b.is_empty()) {
            match rbinit::bridge::Relay::spawn(b) {
                Ok(r) => relay = Some(r),
                Err(e) => eprintln!("rbnative: cannot start the bridge relay: {e}"),
            }
        }
        let Some(b) = read_fd(&c2p_r, 4) else {
            eprintln!("rbnative: the sandbox died while building its namespaces");
            rc = reap_exit(pid);
            break 'run;
        };
        let bpid = i32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
        if o.verbose {
            eprintln!("rbnative: sandbox pid {pid} (pid 1 of its pid namespace = host pid {bpid}), cgroup {:?}, setup {:.2}s", cg.as_ref().map(|c| &c.path), t0.elapsed().as_secs_f32());
        }
        // --net pasta: a user-space (passt) network for the sandbox's OWN net namespace: a tap `eth0` appears inside it with the
        // addressing of qemu's slirp (10.0.2.15/24, gw 10.0.2.2, dns 10.0.2.3) so that `rbinit boot --net` works unchanged.
        // Nothing on the host is configured: pasta only opens sockets as this user.
        let mut pasta: Option<std::process::Child> = None;
        if o.net == "pasta" {
            match Command::new("pasta")
                .args([if std::env::var_os("RB_PASTA_DEBUG").is_some() { "-d" } else { "-q" }, "-f", "--no-netns-quit", "-I", "eth0", "-a", "10.0.2.15", "-n", "24", "-g", "10.0.2.2", "--dns-forward", "10.0.2.3", "--no-dhcp", "--no-ndp", "--no-ra", "-t", "none", "-u", "none", "-T", "none", "-U", "none"])
                .arg(bpid.to_string())
                .spawn()
            {
                Ok(c) => pasta = Some(c),
                Err(e) => eprintln!("rbnative: cannot start pasta ({e}): the sandbox has loopback only"),
            }
        }
        let deadline = (o.timeout > 0).then(|| Instant::now() + Duration::from_secs(o.timeout));
        let mut why = 0;
        loop {
            let mut st = 0;
            // SAFETY: waitpid on our own child.
            let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
            if r == pid {
                rc = if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) };
                break;
            }
            if SIG.load(Ordering::SeqCst) {
                eprintln!("rbnative: interrupted, killing the sandbox");
                kill_all(cg.as_ref(), pid, bpid);
                why = 143;
            } else if deadline.is_some_and(|d| Instant::now() > d) && why == 0 {
                eprintln!("rbnative: timeout after {} s, killing the whole sandbox", o.timeout);
                kill_all(cg.as_ref(), pid, bpid);
                why = 124;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(mut c) = pasta.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if why != 0 {
            break 'run;
        }
        kill_all(cg.as_ref(), pid, bpid);
        // nothing may outlive the run
        for _ in 0..100 {
            if !cg.as_ref().is_some_and(|c| c.populated()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = t0;
        // the janitor forks: no relay thread may be running then
        if let Some(r) = relay.take() {
            r.stop();
        }
        return finish(o, cg, userns, rc);
    }
    // timeout / interrupt / failure path
    if let Some(r) = relay.take() {
        r.stop();
    }
    let mut st = 0;
    // SAFETY: reaping our child (it may already be gone).
    unsafe { libc::waitpid(pid, &mut st, 0) };
    let code = if SIG.load(Ordering::SeqCst) { 143 } else if t0.elapsed().as_secs() >= o.timeout && o.timeout > 0 { 124 } else { rc };
    finish(o, cg, userns, code)
}

fn reap_exit(pid: i32) -> i32 {
    let mut st = 0;
    // SAFETY: waitpid on our child.
    unsafe { libc::waitpid(pid, &mut st, 0) };
    if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) }
}

fn kill_all(cg: Option<&Cgroup>, a: i32, b: i32) {
    if let Some(c) = cg {
        c.kill();
    }
    // SAFETY: SIGKILL to our own sandbox processes (pid 1 of the pid namespace takes the whole namespace with it).
    unsafe {
        libc::kill(b, libc::SIGKILL);
        libc::kill(a, libc::SIGKILL);
    }
}

/// Wait until nothing is left in the cgroup, then delete the run directory (and the cgroup) from INSIDE the user namespace:
/// files created by the sandbox are owned by subuids, which this user cannot touch from outside.
fn finish(o: &Opts, cg: Option<Cgroup>, userns: Option<fs::File>, rc: i32) -> i32 {
    if let Some(c) = &cg {
        for _ in 0..200 {
            c.kill();
            if !c.populated() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if c.populated() {
            eprintln!("rbnative: WARNING: processes survive in {} (cgroup.kill did not empty it)", c.path.display());
        }
    }
    let mut targets: Vec<PathBuf> = vec![];
    if !o.keep_run {
        targets.push(o.dir.clone());
    }
    if let Some(c) = &cg {
        targets.push(c.path.clone());
    }
    if !targets.is_empty() {
        janitor(userns.as_ref(), &targets);
    }
    rc
}

/// `rm -rf` in a child that has joined the sandbox's user namespace (we own it, so we have every capability in it).
fn janitor(userns: Option<&fs::File>, targets: &[PathBuf]) {
    // SAFETY: fork in a single-threaded process; the child only calls setns + std fs functions and _exit.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        if let Some(f) = userns {
            // SAFETY: setns on a user namespace fd we own.
            if unsafe { libc::setns(f.as_raw_fd(), libc::CLONE_NEWUSER) } != 0 {
                eprintln!("rbnative: janitor cannot join the user namespace: {}", io::Error::last_os_error());
            }
        }
        for t in targets {
            if t.starts_with("/sys/fs/cgroup") {
                rmdir_tree(t);
            } else if let Err(e) = rm_rf(t) {
                eprintln!("rbnative: cannot remove {}: {e}", t.display());
            }
        }
        // SAFETY: leave without running the parent's atexit handlers.
        unsafe { libc::_exit(0) };
    }
    let mut st = 0;
    // SAFETY: reaping our janitor.
    unsafe { libc::waitpid(pid, &mut st, 0) };
}

fn rmdir_tree(p: &Path) {
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                rmdir_tree(&e.path());
            }
        }
    }
    let _ = fs::remove_dir(p);
}

fn rm_rf(p: &Path) -> io::Result<()> {
    let md = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if md.is_dir() {
        // directories without rwx (overlay workdir is 000): we are ns-root with CAP_DAC_OVERRIDE for mapped ids, but be safe
        let _ = fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        for e in fs::read_dir(p)? {
            rm_rf(&e?.path())?;
        }
        fs::remove_dir(p)
    } else {
        fs::remove_file(p)
    }
}

// ---------------------------------------------------------------------------------------------------------------- process A (new user ns)

fn child_a(o: &Opts, c2p: OwnedFd, p2c: OwnedFd) -> ! {
    // SAFETY: plain syscalls in a freshly forked, single-threaded child.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(s, libc::SIG_DFL);
        }
    }
    if let Err(e) = sys::unshare(libc::CLONE_NEWUSER) {
        eprintln!("rbnative: {e} (user namespaces disabled?)");
        std::process::exit(125);
    }
    write_fd(&c2p, b"U");
    if read_fd(&p2c, 1).is_none() {
        std::process::exit(125);
    }
    // the maps exist now: we are root (uid 0 = you) with every capability inside the namespace
    // SAFETY: re-arm after the credential change.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    let flags = libc::CLONE_NEWNS | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS | libc::CLONE_NEWNET | libc::CLONE_NEWCGROUP | libc::CLONE_NEWPID;
    if let Err(e) = sys::unshare(flags) {
        eprintln!("rbnative: {e}");
        std::process::exit(125);
    }
    // SAFETY: fork; the child is pid 1 of the new pid namespace.
    let b = unsafe { libc::fork() };
    if b < 0 {
        std::process::exit(125);
    }
    if b == 0 {
        drop(c2p);
        drop(p2c);
        child_b(o);
    }
    write_fd(&c2p, &b.to_ne_bytes());
    let mut st = 0;
    // SAFETY: waiting for our own child.
    unsafe { libc::waitpid(b, &mut st, 0) };
    std::process::exit(if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 128 + libc::WTERMSIG(st) })
}

// ---------------------------------------------------------------------------------------------------------------- process B (pid 1)

fn child_b(o: &Opts) -> ! {
    // SAFETY: arm the death signal; if the parent dies the whole pid namespace goes.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    let argv = match sandbox(o) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("rbnative: sandbox setup failed: {e}");
            std::process::exit(125);
        }
    };
    // nothing but 0 1 2 may leak in from the caller (flock's lock fd, the shell's fds): the zygote aborts at its first fork on an unknown fd
    // SAFETY: close_range on our own fds.
    match o.wayland_fd {
        // ... except the connected Wayland socket (rbinit marks it close-on-exec again and gives it to rbserver only)
        Some(k) if k >= 3 => unsafe {
            if k > 3 {
                libc::syscall(libc::SYS_close_range, 3u32, (k - 1) as u32, 0u32);
            }
            libc::syscall(libc::SYS_close_range, (k + 1) as u32, u32::MAX, 0u32);
        },
        _ => unsafe {
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
        },
    }
    let (prog, args) = argv.split_first().unwrap();
    let mut cmd = Command::new(prog);
    cmd.args(args).env_clear();
    for (k, v) in sandbox_env(o) {
        cmd.env(k, v);
    }
    let e = cmd.exec();
    eprintln!("rbnative: cannot exec {prog}: {e}");
    std::process::exit(127)
}

/// Same environment the VM rig gives the program: PATH HOME USER TMPDIR + every RB_* / RUST_* / CARGO_* of the host.
fn sandbox_env(o: &Opts) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![
        ("PATH".into(), "/usr/local/bin:/usr/bin:/usr/sbin:/bin:/sbin".into()),
        ("HOME".into(), "/root".into()),
        ("USER".into(), "root".into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("RBNATIVE".into(), "1".into()),
    ];
    for (k, val) in std::env::vars() {
        if k.starts_with("RB_") || k.starts_with("RUST_") || k.starts_with("CARGO_") {
            v.push((k, val));
        }
    }
    if o.gpu {
        v.push(("RB_GPU".into(), "1".into()));
    }
    if o.v4l2_dec {
        v.push(("RB_V4L2_DEC".into(), "1".into()));
    }
    if let Some(k) = o.wayland_fd {
        v.push(("RB_WAYLAND_FD".into(), k.to_string()));
    }
    v.extend(o.env.iter().cloned());
    v
}

fn overlay(lower: &Path, up: &Path, work: &Path, target: &Path) -> io::Result<()> {
    for d in [up, work, target] {
        sys::mkdir_p(d, 0o755)?;
    }
    for p in [lower, up, work] {
        if p.to_string_lossy().contains([',', ':']) {
            return Err(io::Error::other(format!("overlay path with ',' or ':' not supported: {}", p.display())));
        }
    }
    let opts = format!("lowerdir={},upperdir={},workdir={},userxattr", lower.display(), up.display(), work.display());
    sys::mount("overlay", target, Some("overlay"), 0, Some(&opts))
}

fn ro_bind(src: &Path, dst: &Path) -> io::Result<()> {
    sys::bind(src, dst, true)?;
    sys::remount_ro(dst)
}

fn note(o: &Opts, m: &str) {
    if o.verbose {
        eprintln!("rbnative: {m}");
    }
}

/// Build the sandbox root and switch into it. Returns the program's argv (guest paths).
fn sandbox(o: &Opts) -> io::Result<Vec<String>> {
    sys::set_propagation("/", libc::MS_PRIVATE | libc::MS_REC)?;
    let root = o.dir.join("vmroot");
    sys::mkdir_p(&root, 0o755)?;
    sys::mount("tmpfs", &root, Some("tmpfs"), libc::MS_NOSUID, Some("mode=0755,size=256m"))?;
    let g = |p: &str| root.join(p.trim_start_matches('/'));
    for d in ["usr", "dev", "proc", "sys", "tmp", "run", "mnt/data", "mnt/data2", "rbs", "out", "etc", "root", "var"] {
        sys::mkdir_p(&g(d), 0o755)?;
    }
    for (l, t) in [("lib64", "usr/lib64"), ("lib", "usr/lib"), ("bin", "usr/bin"), ("sbin", "usr/sbin")] {
        sys::symlink(t, &g(l))?;
    }
    ro_bind(Path::new("/usr"), &g("usr"))?;

    // --- /dev: host nodes bound in (mknod is not allowed in a user namespace)
    sys::mount("tmpfs", g("dev"), Some("tmpfs"), libc::MS_NOSUID, Some("mode=0755"))?;
    let mut nodes: Vec<&str> = vec!["null", "zero", "full", "random", "urandom", "tty", "fuse"];
    if o.gpu {
        nodes.extend(["dri/renderD128", "dma_heap/system"]);
    }
    for n in nodes {
        let src = Path::new("/dev").join(n);
        if !src.exists() {
            note(o, &format!("host node {} missing, skipped", src.display()));
            continue;
        }
        if let Err(e) = sys::bind(&src, g(&format!("dev/{n}")), false) {
            eprintln!("rbnative: warning: {e}");
        }
    }
    if o.v4l2_dec {
        // the stateful video decoder (qcom-venus-decoder on the OnePlus 6T, s5p-mfc-dec on the Tensor G4 Pixel 9a): found by its name, whatever /dev/videoN it got
        let found = std::fs::read_dir("/sys/class/video4linux").ok().and_then(|d| {
            d.filter_map(|e| e.ok()).find(|e| {
                std::fs::read_to_string(e.path().join("name")).map(|n| matches!(n.trim(), "qcom-venus-decoder" | "s5p-mfc-dec")).unwrap_or(false)
            })
        });
        match found {
            Some(e) => {
                let src = Path::new("/dev").join(e.file_name());
                if let Err(err) = sys::bind(&src, g("dev/video-decoder"), false) {
                    eprintln!("rbnative: warning: {err}");
                }
            }
            None => note(o, "no V4L2 video decoder (qcom-venus-decoder / s5p-mfc-dec), skipped"),
        }
    }
    sys::mount_fs("devpts", g("dev/pts"), "devpts", libc::MS_NOSUID | libc::MS_NOEXEC, Some("mode=0620,ptmxmode=0666,newinstance"))?;
    sys::symlink("pts/ptmx", &g("dev/ptmx"))?;
    for (l, t) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        sys::symlink(t, &g(&format!("dev/{l}")))?;
    }
    sys::mount_fs("tmpfs", g("dev/shm"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777"))?;

    // --- /proc and /sys: fresh mounts (we own the pid and net namespaces; /sys has the real GPU device tree for libdrm)
    sys::mount("proc", g("proc"), Some("proc"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None)?;
    sys::mount("sysfs", g("sys"), Some("sysfs"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None)?;
    sys::mount("tmpfs", g("tmp"), Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777"))?;
    sys::mount("tmpfs", g("run"), Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755"))?;

    // --- the program and the --add files at their guest paths (read-only unless :rw)
    let prog_host = which(&o.prog[0])?;
    let mut o = o.clone();
    o.prog[0] = prog_host.to_string_lossy().into_owned();
    let o = &o;
    let mut adds = o.adds.clone();
    adds.push(Add { host: prog_host.clone(), guest: prog_host.clone(), rw: false, own: None });
    for (i, a) in adds.iter().enumerate() {
        let dst = g(&a.guest.to_string_lossy());
        let mut src = a.host.clone();
        if src.is_file() && !a.rw {
            // a private (reflink) copy: cargo replaces target/debug/* while we run, and a bind mount of a replaced file reads as
            // "(deleted)" (rbinit's current_exe() then no longer names a file). Free on btrfs/xfs, a plain copy elsewhere.
            let cp = o.dir.join("files").join(i.to_string());
            sys::mkdir_p(&cp, 0o755)?;
            let cp = cp.join(src.file_name().unwrap_or_default());
            let st = Command::new("/usr/bin/cp").arg("--reflink=auto").arg(&src).arg(&cp).status()?;
            if !st.success() {
                return Err(io::Error::other(format!("cp {} failed", src.display())));
            }
            src = cp;
        }
        sys::bind(&src, &dst, true)?;
        if !a.rw {
            sys::remount_ro(&dst)?;
        }
        if let Some(uid) = a.own {
            // the bound inode is the host's: its owner becomes the sandbox's `uid` (a subuid as the host sees it), so a service running as
            // that uid can write where the user's own account (the namespace's root) could, and nobody else in the sandbox can
            // SAFETY: chown / chmod on a valid NUL-terminated path.
            unsafe {
                let c = cs(&dst);
                if libc::chown(c.as_ptr(), uid, uid) != 0 {
                    return Err(io::Error::other(format!("chown {} to {uid}: {}", dst.display(), io::Error::last_os_error())));
                }
                libc::chmod(c.as_ptr(), if src.is_dir() { 0o755 } else { 0o600 });
            }
        }
    }
    if let Some(out) = &o.out_dir {
        sys::mkdir_p(out, 0o777)?;
        sys::bind(out, g("out"), true)?;
    }

    // --- the Android root: /mnt/data (overlay over rootdir) with the partitions mounted below it, /mnt/data2 = /data
    let md = g("mnt/data");
    let rfs = &o.rootfs;
    overlay(&rfs.join("rootdir"), &o.dir.join("up-root"), &o.dir.join("wk-root"), &md)?;
    for d in ["system", "system_ext", "product", "vendor", "system_dlkm", "apex"] {
        let (src, dst) = (rfs.join(d), md.join(d));
        if !src.is_dir() {
            continue;
        }
        sys::mkdir_p(&dst, 0o755)?;
        // the partitions rbinit/rbgralloc write into (the ashmem shim, mapper.rubisco.so, vintf fragment) get a private upper layer
        if matches!(d, "system" | "system_ext" | "product" | "vendor") {
            overlay(&src, &o.dir.join(format!("up-{d}")), &o.dir.join(format!("wk-{d}")), &dst)?;
        } else {
            ro_bind(&src, &dst)?;
        }
    }
    let data = o.data_dir.clone().unwrap_or_else(|| o.dir.join("data"));
    sys::mkdir_p(&data, 0o771)?;
    if let Some(t) = &o.data_template {
        // a warm /data (package database, dalvik-cache) copied as a btrfs/xfs reflink: seconds instead of the 2.5 minute first-boot scan.
        // Done here, inside the user namespace, because the template is full of files owned by subuids
        let t0 = Instant::now();
        let st = Command::new("/usr/bin/cp").arg("-a").arg("--reflink=auto").arg(format!("{}/.", t.display())).arg(&data).status()?;
        if !st.success() {
            return Err(io::Error::other(format!("cp of the data template {} failed: {st}", t.display())));
        }
        note(o, &format!("data template {} copied in {:.2}s", t.display(), t0.elapsed().as_secs_f32()));
    }
    sys::bind(&data, g("mnt/data2"), false)?;

    // --- switch into it the way an initramfs does (MS_MOVE over "/", not pivot_root: the Android namespace holder later
    // `setns`es its processes to the namespace's ROOT mount, so the Android root must be mounted exactly on that root)
    // SAFETY: plain syscalls on valid C strings.
    unsafe {
        let r = cs(&root);
        if libc::chdir(r.as_ptr()) != 0 || libc::mount(c".".as_ptr(), c"/".as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()) != 0 || libc::chroot(c".".as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
            return Err(io::Error::other(format!("switch root: {}", io::Error::last_os_error())));
        }
    }
    loopback_up()?;
    sys::sethostname("rbnative").ok();
    if o.net == "pasta" {
        // the supervisor attaches pasta to this net namespace a moment after we exist: wait for the tap (seen through our /sys)
        let t = Instant::now();
        while !Path::new("/sys/class/net/eth0").exists() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(20));
        }
        note(o, &format!("net: eth0 {} after {:.2}s", if Path::new("/sys/class/net/eth0").exists() { "present" } else { "MISSING" }, t.elapsed().as_secs_f32()));
    }
    Ok(o.prog.clone())
}

fn which(p: &str) -> io::Result<PathBuf> {
    let c = Path::new(p);
    if c.is_absolute() || p.contains('/') {
        return fs::canonicalize(c);
    }
    for d in std::env::var("PATH").unwrap_or_default().split(':') {
        let f = Path::new(d).join(p);
        if f.is_file() {
            return fs::canonicalize(f);
        }
    }
    Err(io::Error::other(format!("{p}: not found in PATH")))
}

/// `ip link set lo up` (the net namespace is ours: loopback only)
fn loopback_up() -> io::Result<()> {
    // SAFETY: socket + ioctl on a zeroed ifreq with a NUL-terminated name.
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        for (i, b) in b"lo\0".iter().enumerate() {
            ifr.ifr_name[i] = *b as libc::c_char;
        }
        ifr.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as i16;
        let r = libc::ioctl(s, libc::SIOCSIFFLAGS as _, &ifr);
        let e = io::Error::last_os_error();
        libc::close(s);
        if r != 0 {
            return Err(e);
        }
    }
    Ok(())
}
