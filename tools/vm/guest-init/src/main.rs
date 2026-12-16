//! rbvm-init: PID 1 of the rbvm test VM.
//!
//! Everything it needs comes from files in the initramfs under /rbvm (written by
//! run.py): cmd, env, cwd, flags, modules, mounts. The host talks to it through
//! virtio-serial ports (found by name in /sys/class/virtio-ports):
//!   rb.stdout / rb.stderr  the program's stdout / stderr
//!   rb.ctl                 "EXIT <code>\n" when the program ended, "WARN <text>\n"
//!   rb.out                 a tar stream of /out (only with the `out` flag)
//! Kernel/init diagnostics go to the serial console (ttyS0), which the host only
//! shows on failure or with RBVM_DEBUG=1.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MS_RDONLY: libc::c_ulong = libc::MS_RDONLY;

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

fn mount(src: &str, tgt: &str, fs: &str, flags: libc::c_ulong, data: &str) -> io::Result<()> {
    let (s, t, f, d) = (cstr(src), cstr(tgt), cstr(fs), cstr(data));
    // SAFETY: all pointers are valid NUL-terminated strings for the call's duration.
    let r = unsafe { libc::mount(s.as_ptr(), t.as_ptr(), f.as_ptr(), flags, d.as_ptr().cast()) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn log(msg: &str) {
    // fd 2 is /dev/console (ttyS0) until the program is started.
    let _ = writeln!(io::stderr(), "rbvm-init: {msg}");
}

struct Ctl(Option<File>);

impl Ctl {
    fn line(&mut self, s: &str) {
        if let Some(f) = &mut self.0 {
            let _ = f.write_all(format!("{s}\n").as_bytes());
        }
    }
    fn warn(&mut self, s: &str) {
        log(s);
        self.line(&format!("WARN {}", s.replace('\n', " ")));
    }
}

fn mkdir(p: &str) {
    let _ = fs::create_dir_all(p);
}

fn setup_filesystems() {
    mkdir("/proc");
    mkdir("/sys");
    mkdir("/dev");
    let _ = mount("proc", "/proc", "proc", 0, "");
    let _ = mount("sysfs", "/sys", "sysfs", 0, "");
    if let Err(e) = mount("devtmpfs", "/dev", "devtmpfs", 0, "mode=0755") {
        log(&format!("devtmpfs: {e}"));
    }
    for (d, fs, data) in [
        ("/dev/pts", "devpts", "mode=0620,ptmxmode=0666"),
        ("/dev/shm", "tmpfs", "mode=1777"),
        ("/tmp", "tmpfs", "mode=1777"),
        ("/run", "tmpfs", "mode=0755"),
        ("/sys/fs/cgroup", "cgroup2", ""),
        ("/sys/fs/bpf", "bpf", ""),
    ] {
        mkdir(d);
        // keep a populated /tmp or /run (the program or --add files may live there)
        if (d == "/tmp" || d == "/run") && fs::read_dir(d).map(|mut r| r.next().is_some()).unwrap_or(false) {
            let _ = fs::set_permissions(d, std::os::unix::fs::PermissionsExt::from_mode(0o1777));
            continue;
        }
        let _ = mount(fs, d, fs, 0, data);
    }
    for (t, l) in [
        ("/proc/self/fd", "/dev/fd"),
        ("/proc/self/fd/0", "/dev/stdin"),
        ("/proc/self/fd/1", "/dev/stdout"),
        ("/proc/self/fd/2", "/dev/stderr"),
        ("pts/ptmx", "/dev/ptmx"),
    ] {
        let _ = std::os::unix::fs::symlink(t, l);
    }
    mkdir("/dev/binderfs");
    if let Err(e) = mount("binder", "/dev/binderfs", "binder", 0, "") {
        log(&format!("binderfs: {e}"));
    }
    // SAFETY: valid pointer + length.
    unsafe { libc::sethostname(b"rbvm".as_ptr().cast(), 4) };
}

fn loopback_up() {
    #[repr(C)]
    struct Ifreq {
        name: [u8; 16],
        flags: i16,
        pad: [u8; 22],
    }
    // SAFETY: plain socket + ioctls on a properly sized, zero-initialised struct.
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if s < 0 {
            return;
        }
        let mut r = Ifreq { name: [0; 16], flags: 0, pad: [0; 22] };
        r.name[..2].copy_from_slice(b"lo");
        if libc::ioctl(s, libc::SIOCGIFFLAGS as _, &mut r) == 0 {
            r.flags |= (libc::IFF_UP | libc::IFF_RUNNING) as i16;
            libc::ioctl(s, libc::SIOCSIFFLAGS as _, &r);
        }
        libc::close(s);
    }
}

fn read_lines(p: &str) -> Vec<String> {
    fs::read_to_string(p)
        .map(|s| s.lines().filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

fn read_nul_list(p: &str) -> Vec<String> {
    fs::read(p)
        .map(|b| {
            b.split(|&c| c == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
        })
        .unwrap_or_default()
}

fn load_modules(ctl: &mut Ctl) {
    for m in read_lines("/rbvm/modules") {
        let f = match File::open(&m) {
            Ok(f) => f,
            Err(e) => {
                ctl.warn(&format!("module {m}: {e}"));
                continue;
            }
        };
        // SAFETY: finit_module(fd, "", 0) with a valid fd and NUL-terminated params.
        let r = unsafe { libc::syscall(libc::SYS_finit_module, f.as_raw_fd(), b"\0".as_ptr(), 0) };
        if r != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EEXIST) {
                ctl.warn(&format!("insmod {m}: {e}"));
            }
        }
    }
}

fn find_ports() -> HashMap<String, String> {
    let mut want_all = HashMap::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        want_all.clear();
        if let Ok(rd) = fs::read_dir("/sys/class/virtio-ports") {
            for e in rd.flatten() {
                let dev = e.file_name().to_string_lossy().into_owned();
                if let Ok(n) = fs::read_to_string(e.path().join("name")) {
                    if Path::new(&format!("/dev/{dev}")).exists() {
                        want_all.insert(n.trim().to_string(), format!("/dev/{dev}"));
                    }
                }
            }
        }
        if (want_all.contains_key("rb.ctl") && want_all.contains_key("rb.stdout")) || Instant::now() > deadline {
            return want_all;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn open_port(ports: &HashMap<String, String>, name: &str) -> Option<File> {
    let p = ports.get(name)?;
    OpenOptions::new().read(true).write(true).open(p).ok()
}

/// Resolve "diskN[/P]" (N is 1-based, matching --disk order) or a /dev path.
fn resolve_dev(spec: &str) -> String {
    let Some(rest) = spec.strip_prefix("disk") else {
        return spec.to_string();
    };
    let (n, part) = match rest.split_once('/') {
        Some((n, p)) => (n, Some(p)),
        None => (rest, None),
    };
    let want = format!("rbd{n}");
    if let Ok(rd) = fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Ok(s) = fs::read_to_string(e.path().join("serial")) {
                if s.trim() == want {
                    return match part {
                        Some(p) => format!("/dev/{name}{p}"),
                        None => format!("/dev/{name}"),
                    };
                }
            }
        }
    }
    spec.to_string()
}

#[repr(C)]
struct LoopInfo64 {
    lo_device: u64,
    lo_inode: u64,
    lo_rdevice: u64,
    lo_offset: u64,
    lo_sizelimit: u64,
    lo_number: u32,
    lo_encrypt_type: u32,
    lo_encrypt_key_size: u32,
    lo_flags: u32,
    lo_file_name: [u8; 64],
    lo_crypt_name: [u8; 64],
    lo_encrypt_key: [u8; 32],
    lo_init: [u64; 2],
}

#[repr(C)]
struct LoopConfig {
    fd: u32,
    block_size: u32,
    info: LoopInfo64,
    reserved: [u64; 8],
}

fn loop_attach(dev: &str, offset: u64, size: u64, ro: bool) -> io::Result<String> {
    const LOOP_CONFIGURE: libc::c_ulong = 0x4C0A;
    const LOOP_CTL_GET_FREE: libc::c_ulong = 0x4C82;
    let ctl = OpenOptions::new().read(true).write(true).open("/dev/loop-control")?;
    // SAFETY: simple ioctl on an open fd.
    let n = unsafe { libc::ioctl(ctl.as_raw_fd(), LOOP_CTL_GET_FREE as _) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let ldev = format!("/dev/loop{n}");
    for _ in 0..200 {
        if Path::new(&ldev).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let backing = OpenOptions::new().read(true).write(!ro).open(dev)?;
    let l = OpenOptions::new().read(true).write(!ro).open(&ldev)?;
    // SAFETY: ioctl with valid fds and a properly laid out loop_config.
    unsafe {
        let mut cfg: LoopConfig = std::mem::zeroed();
        cfg.fd = backing.as_raw_fd() as u32;
        cfg.info.lo_offset = offset;
        cfg.info.lo_sizelimit = size;
        cfg.info.lo_flags = 4 | if ro { 1 } else { 0 }; // AUTOCLEAR | READ_ONLY
        if libc::ioctl(l.as_raw_fd(), LOOP_CONFIGURE as _, &cfg) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // the loop device keeps the backing file open; autoclear detaches it on last close
    std::mem::forget(l);
    Ok(ldev)
}

fn do_mounts(ctl: &mut Ctl) {
    // line: src \t target \t fstype \t opts \t offset \t size
    for l in read_lines("/rbvm/mounts") {
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 6 {
            continue;
        }
        let (src, tgt, fst, opts) = (f[0], f[1], f[2], f[3]);
        let off: u64 = f[4].parse().unwrap_or(0);
        let size: u64 = f[5].parse().unwrap_or(0);
        let mut flags = 0;
        let mut data = Vec::new();
        for o in opts.split(',').filter(|o| !o.is_empty()) {
            match o {
                "ro" => flags |= MS_RDONLY,
                "rw" => {}
                "noexec" => flags |= libc::MS_NOEXEC,
                "nosuid" => flags |= libc::MS_NOSUID,
                "nodev" => flags |= libc::MS_NODEV,
                o => data.push(o),
            }
        }
        let mut dev = resolve_dev(src);
        for _ in 0..1000 {
            if Path::new(&dev).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            dev = resolve_dev(src);
        }
        if off != 0 || size != 0 {
            match loop_attach(&dev, off, size, flags & MS_RDONLY != 0) {
                Ok(l) => dev = l,
                Err(e) => {
                    ctl.warn(&format!("loop {src}@{off}+{size}: {e}"));
                    continue;
                }
            }
        }
        mkdir(tgt);
        let data = data.join(",");
        let try_list: Vec<String> = if fst.is_empty() || fst == "auto" {
            let have = fs::read_to_string("/proc/filesystems").unwrap_or_default();
            ["ext4", "erofs", "squashfs", "f2fs", "vfat"]
                .iter()
                .filter(|n| have.lines().any(|l| l.split_whitespace().last() == Some(n)))
                .map(|s| s.to_string())
                .collect()
        } else {
            vec![fst.to_string()]
        };
        let mut last = io::Error::from_raw_os_error(libc::ENODEV);
        let mut ok = false;
        for t in &try_list {
            match mount(&dev, tgt, t, flags, &data) {
                Ok(()) => {
                    ok = true;
                    break;
                }
                Err(e) => last = e,
            }
        }
        if !ok {
            ctl.warn(&format!("mount {src} ({dev}) on {tgt} failed: {last}"));
        }
    }
}

// ---------------------------------------------------------------- tar writer

fn put(buf: &mut [u8], off: usize, len: usize, s: &[u8]) {
    let n = s.len().min(len);
    buf[off..off + n].copy_from_slice(&s[..n]);
}

fn put_oct(buf: &mut [u8], off: usize, len: usize, v: u64) {
    let s = format!("{:0w$o}", v, w = len - 1);
    let s = if s.len() > len - 1 { "7".repeat(len - 1) } else { s };
    put(buf, off, len, s.as_bytes());
}

fn header(name: &[u8], md: &fs::Metadata, typ: u8, size: u64, link: &[u8]) -> [u8; 512] {
    let mut h = [0u8; 512];
    let (prefix, base): (&[u8], &[u8]) = if name.len() <= 100 {
        (&[], name)
    } else {
        // split at a '/' so that prefix <= 155 and base <= 100
        let mut cut = None;
        for (i, &c) in name.iter().enumerate() {
            if c == b'/' && i <= 155 && name.len() - i - 1 <= 100 {
                cut = Some(i);
            }
        }
        match cut {
            Some(i) => (&name[..i], &name[i + 1..]),
            None => (&[], &name[..100]),
        }
    };
    put(&mut h, 0, 100, base);
    put_oct(&mut h, 100, 8, (md.mode() & 0o7777) as u64);
    put_oct(&mut h, 108, 8, md.uid() as u64);
    put_oct(&mut h, 116, 8, md.gid() as u64);
    put_oct(&mut h, 124, 12, size);
    put_oct(&mut h, 136, 12, md.mtime().max(0) as u64);
    h[156] = typ;
    put(&mut h, 157, 100, link);
    put(&mut h, 257, 6, b"ustar\0");
    put(&mut h, 263, 2, b"00");
    put(&mut h, 345, 155, prefix);
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    let s = format!("{:06o}\0 ", sum);
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

fn tar_entry<W: Write>(w: &mut W, name: &str, path: &Path, md: &fs::Metadata) -> io::Result<()> {
    let ft = md.file_type();
    let nb = name.as_bytes();
    let long = |w: &mut W, typ: u8, data: &[u8]| -> io::Result<()> {
        let mut d = data.to_vec();
        d.push(0);
        let mut h = header(b"././@LongLink", md, typ, d.len() as u64, b"");
        h[257..265].copy_from_slice(b"ustar  \0");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        h[148..156].copy_from_slice(format!("{:06o}\0 ", sum).as_bytes());
        w.write_all(&h)?;
        w.write_all(&d)?;
        w.write_all(&vec![0u8; (512 - d.len() % 512) % 512])
    };
    if ft.is_dir() {
        let mut n = name.to_string();
        n.push('/');
        if n.len() > 255 {
            long(w, b'L', n.as_bytes())?;
        }
        w.write_all(&header(n.as_bytes(), md, b'5', 0, b""))
    } else if ft.is_symlink() {
        let t = fs::read_link(path)?;
        let tb = t.to_string_lossy().into_owned().into_bytes();
        if tb.len() > 100 {
            long(w, b'K', &tb)?;
        }
        if nb.len() > 255 {
            long(w, b'L', nb)?;
        }
        w.write_all(&header(nb, md, b'2', 0, &tb))
    } else if ft.is_file() {
        if nb.len() > 255 {
            long(w, b'L', nb)?;
        }
        let size = md.len();
        let mut f = File::open(path)?;
        w.write_all(&header(nb, md, b'0', size, b""))?;
        let mut left = size;
        let mut buf = vec![0u8; 1 << 20];
        while left > 0 {
            let want = left.min(buf.len() as u64) as usize;
            let n = f.read(&mut buf[..want])?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            left -= n as u64;
        }
        // file shrank while being read: pad so the archive stays well-formed
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            buf[..n].fill(0);
            w.write_all(&buf[..n])?;
            left -= n as u64;
        }
        w.write_all(&vec![0u8; ((512 - size % 512) % 512) as usize])
    } else if ft.is_fifo() || ft.is_socket() || ft.is_block_device() || ft.is_char_device() {
        Ok(()) // not representable / not useful
    } else {
        Ok(())
    }
}

fn tar_dir<W: Write>(w: &mut W, root: &Path, rel: &str) -> io::Result<()> {
    let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
    let mut ents: Vec<_> = fs::read_dir(&dir)?.flatten().collect();
    ents.sort_by_key(|e| e.file_name());
    for e in ents {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        let Ok(md) = fs::symlink_metadata(e.path()) else { continue };
        tar_entry(w, &r, &e.path(), &md)?;
        if md.is_dir() {
            tar_dir(w, root, &r)?;
        }
    }
    Ok(())
}

struct Counting<W: Write>(W, u64);

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn send_out(port: File, ctl: &mut Ctl) -> u64 {
    let mut w = Counting(BufWriter::with_capacity(1 << 20, port), 0);
    let r = tar_dir(&mut w, Path::new("/out"), "")
        .and_then(|_| w.write_all(&[0u8; 1024]))
        .and_then(|_| w.flush());
    if let Err(e) = r {
        ctl.warn(&format!("sending /out: {e}"));
    }
    w.1
}

/// Copy a child's pipe to a virtio port, counting bytes (the host needs the counts to know
/// that nothing is still queued inside qemu when we power off).
fn pump(mut from: impl Read + Send + 'static, mut to: File) -> std::thread::JoinHandle<u64> {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        let mut total = 0u64;
        loop {
            match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    total += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        total
    })
}

/// Wait (max `secs`) for the host's "ACK" on the ctl port.
fn wait_ack(ctl: &Ctl, secs: i32) {
    let Some(f) = &ctl.0 else { return };
    let mut pfd = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut pfd, 1, secs * 1000) };
}

// ------------------------------------------------------------------- main

fn poweroff() -> ! {
    // SAFETY: plain syscalls.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn main() {
    setup_filesystems();
    let mut ports = find_ports();
    let mut ctl = Ctl(open_port(&ports, "rb.ctl"));
    load_modules(&mut ctl);
    loopback_up();
    do_mounts(&mut ctl);
    let flags = read_lines("/rbvm/flags");
    let has = |f: &str| flags.iter().any(|l| l == f);
    ports.retain(|_, _| true);

    let cmd = read_nul_list("/rbvm/cmd");
    if cmd.is_empty() {
        ctl.warn("no command");
        ctl.line("EXIT 125");
        poweroff();
    }
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()),
        ("HOME".into(), "/root".into()),
        ("USER".into(), "root".into()),
        ("LOGNAME".into(), "root".into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("RB_BINDERFS".into(), "/dev/binderfs".into()),
        ("RBVM".into(), "1".into()),
    ];
    for kv in read_nul_list("/rbvm/env") {
        if let Some((k, v)) = kv.split_once('=') {
            env.retain(|(ek, _)| ek != k);
            env.push((k.to_string(), v.to_string()));
        }
    }
    let cwd = fs::read_to_string("/rbvm/cwd").unwrap_or_else(|_| "/".into());
    let cwd = cwd.trim_end_matches('\n').to_string();

    let mut pump_ports: Option<(File, File)> = None;
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]).env_clear().envs(env.iter().cloned());
    if Path::new(&cwd).is_dir() {
        c.current_dir(&cwd);
    }
    if has("shell") {
        // interactive: the serial console becomes the controlling tty
        c.stdin(Stdio::null());
        // SAFETY: only async-signal-safe libc calls between fork and exec.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                let t = cstr("/dev/ttyS0");
                let fd = libc::open(t.as_ptr(), libc::O_RDWR);
                if fd >= 0 {
                    libc::ioctl(fd, libc::TIOCSCTTY as _, 0);
                    libc::dup2(fd, 0);
                    libc::dup2(fd, 1);
                    libc::dup2(fd, 2);
                }
                Ok(())
            });
        }
    } else {
        c.stdin(Stdio::null());
        match (open_port(&ports, "rb.stdout"), open_port(&ports, "rb.stderr")) {
            (Some(o), Some(e)) => {
                c.stdout(Stdio::piped()).stderr(Stdio::piped());
                pump_ports = Some((o, e));
            }
            _ => ctl.warn("stdout/stderr ports missing; output goes to the serial console"),
        }
    }
    let mut pumps = Vec::new();
    let code = match c.spawn() {
        Ok(mut child) => {
            if let Some((o, e)) = pump_ports.take() {
                if let Some(so) = child.stdout.take() {
                    pumps.push(pump(so, o));
                }
                if let Some(se) = child.stderr.take() {
                    pumps.push(pump(se, e));
                }
            }
            let pid = child.id() as libc::pid_t;
            loop {
                let mut st: libc::c_int = 0;
                // SAFETY: waitpid with valid out-pointer; reaps orphans re-parented to us.
                let r = unsafe { libc::waitpid(-1, &mut st, 0) };
                if r == pid {
                    let es = std::process::ExitStatus::from_raw(st);
                    break match (es.code(), es.signal()) {
                        (Some(c), _) => c,
                        (_, Some(s)) => 128 + s,
                        _ => 125,
                    };
                }
                if r < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break 125;
                }
            }
        }
        Err(e) => {
            ctl.warn(&format!("cannot execute {}: {e}", cmd[0]));
            127
        }
    };
    // SAFETY: kill everything else that is still running (we are PID 1).
    unsafe { libc::kill(-1, libc::SIGKILL) };
    let mut counts: Vec<u64> = pumps.into_iter().map(|h| h.join().unwrap_or(0)).collect();
    counts.resize(2, 0);
    let mut out_bytes = 0;
    if has("out") {
        if let Some(p) = open_port(&ports, "rb.out") {
            out_bytes = send_out(p, &mut ctl);
        } else {
            ctl.warn("rb.out port missing");
        }
    }
    ctl.line(&format!("EXIT {code} {} {} {out_bytes}", counts[0], counts[1]));
    wait_ack(&ctl, 20);
    poweroff();
}
