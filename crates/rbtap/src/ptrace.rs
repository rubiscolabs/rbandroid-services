//! `rbtrace`'s engine: a ptrace tracer (libc only) that follows a process tree and feeds the
//! binder ioctls of every thread to an [`Observer`].
//!
//! Two ways to get tracees:
//! * [`Tracer::spawn`]: fork + exec a command. With `Options::seccomp` (the default for a
//!   spawned tree) the child installs a seccomp-bpf filter, inherited by everything it forks,
//!   that raises `SECCOMP_RET_TRACE` only for `ioctl(_, BINDER_WRITE_READ, _)`; the tracer is
//!   then woken for binder ioctls only (two stops per ioctl, none for any other syscall).
//!   This is what to use for a whole Android userland (`rbtrace -- /init`, `-- zygote`).
//! * [`Tracer::attach`]: `PTRACE_SEIZE` every thread of running processes. No seccomp filter can
//!   be injected into a running process, so every syscall of every traced thread stops twice
//!   (`PTRACE_SYSCALL`): slow, fine for short recordings of a small process.
//!
//! Both follow `fork`/`vfork`/`clone`/`exec` (so zygote's children are traced from their first
//! instruction) and use `PTRACE_GET_SYSCALL_INFO` (Linux 5.3+) to read syscall numbers and
//! arguments portably.

// errno of the calling thread (bionic: __errno, glibc: __errno_location): rbtrace also runs on Android (tools/oracle/ref-root.sh)
#[cfg(target_os = "android")]
unsafe fn errno_ptr() -> *mut i32 {
    unsafe { libc::__errno() }
}
#[cfg(not(target_os = "android"))]
unsafe fn errno_ptr() -> *mut i32 {
    unsafe { libc::__errno_location() }
}

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};

use rbbinder::sys::BINDER_WRITE_READ;

use crate::observe::{bwr_from_bytes, EntryState, Mem, Observer};
use crate::rec::{Event, Kind, ProcInfo};

const PTRACE_CONT: u32 = 7;
const PTRACE_DETACH: u32 = 17;
const PTRACE_SYSCALL: u32 = 24;
const PTRACE_GETEVENTMSG: u32 = 0x4201;
const PTRACE_SEIZE: u32 = 0x4206;
const PTRACE_INTERRUPT: u32 = 0x4207;
const PTRACE_LISTEN: u32 = 0x4208;
const PTRACE_GET_SYSCALL_INFO: u32 = 0x420e;

const O_TRACESYSGOOD: usize = 0x1;
const O_TRACEFORK: usize = 0x2;
const O_TRACEVFORK: usize = 0x4;
const O_TRACECLONE: usize = 0x8;
const O_TRACEEXEC: usize = 0x10;
const O_TRACESECCOMP: usize = 0x80;
const O_EXITKILL: usize = 0x10_0000;

const EVENT_FORK: i32 = 1;
const EVENT_VFORK: i32 = 2;
const EVENT_CLONE: i32 = 3;
const EVENT_EXEC: i32 = 4;
const EVENT_SECCOMP: i32 = 7;
const EVENT_STOP: i32 = 128;

const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
const AUDIT_ARCH_I386: u32 = 0x4000_0003;
#[allow(dead_code)]
const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;
#[allow(dead_code)]
const AUDIT_ARCH_ARM: u32 = 0x4000_0028;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_TRACE: u32 = 0x7ff0_0000;
const COMPAT_IOCTL_NR: u64 = 54; // i386 and arm EABI

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    STOP.store(true, Ordering::SeqCst);
}

fn ptrace(req: u32, tid: i32, addr: usize, data: usize) -> io::Result<i64> {
    // SAFETY: ptrace(2) with integer-valued arguments; PEEK-style requests are not used.
    unsafe {
        *errno_ptr() = 0;
        let r = libc::ptrace(req as _, tid, addr as *mut c_void, data as *mut c_void);
        if r == -1 && *errno_ptr() != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(r)
    }
}

pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Reads `/proc/TGID/mem` (and fd links) of traced processes.
#[derive(Default)]
pub struct ProcMem {
    files: RefCell<HashMap<i32, File>>,
}

impl ProcMem {
    /// The address space of `tgid` changed (exec): reopen on next use.
    pub fn forget(&self, tgid: i32) {
        self.files.borrow_mut().remove(&tgid);
    }
}

impl Mem for ProcMem {
    fn read(&self, tgid: i32, addr: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut files = self.files.borrow_mut();
        if !files.contains_key(&tgid) {
            files.insert(tgid, File::open(format!("/proc/{tgid}/mem"))?);
        }
        let f = &files[&tgid];
        let mut buf = vec![0u8; len];
        f.read_exact_at(&mut buf, addr)?;
        Ok(buf)
    }
    fn fd_link(&self, tgid: i32, fd: i32) -> Option<String> {
        std::fs::read_link(format!("/proc/{tgid}/fd/{fd}")).ok().map(|p| p.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Use a seccomp-bpf filter so that only binder ioctls stop (spawn only).
    pub seccomp: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { seccomp: true }
    }
}

struct Th {
    tgid: i32,
    /// First stop not seen yet (swallow the initial SIGSTOP of a non-seized child).
    fresh: bool,
    entry: Option<EntryState>,
    /// Address of the `binder_write_read` of the ioctl in progress.
    bwr_addr: u64,
    /// A detach was requested: detach at the next stop.
    detaching: bool,
}

/// What a syscall stop is about, from `PTRACE_GET_SYSCALL_INFO`.
struct SysInfo {
    op: u8,
    arch: u32,
    nr: u64,
    args: [u64; 6],
}

fn syscall_info(tid: i32) -> Option<SysInfo> {
    let mut buf = [0u8; 128];
    let n = ptrace(PTRACE_GET_SYSCALL_INFO, tid, buf.len(), buf.as_mut_ptr() as usize).ok()?;
    if n < 24 {
        return None;
    }
    let u64at = |o: usize| u64::from_ne_bytes(buf[o..o + 8].try_into().unwrap());
    let op = buf[0];
    let arch = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
    let (nr, args) = match op {
        1 | 3 => {
            let mut a = [0u64; 6];
            for (i, x) in a.iter_mut().enumerate() {
                *x = u64at(32 + i * 8);
            }
            (u64at(24), a)
        }
        _ => (0, [0; 6]),
    };
    Some(SysInfo { op, arch, nr, args })
}

fn is_binder_ioctl(i: &SysInfo) -> bool {
    let native = match i.arch {
        a if a == native_arch() => libc::SYS_ioctl as u64,
        AUDIT_ARCH_I386 | AUDIT_ARCH_ARM => COMPAT_IOCTL_NR,
        _ => return false,
    };
    i.nr == native && (i.args[1] & 0xffff_ffff) as u32 == BINDER_WRITE_READ
}

const fn native_arch() -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        AUDIT_ARCH_X86_64
    }
    #[cfg(target_arch = "aarch64")]
    {
        AUDIT_ARCH_AARCH64
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        0
    }
}

/// The seccomp-bpf program: `RET_TRACE` for `ioctl(_, BINDER_WRITE_READ, _)` in the native and
/// the compat ABI, `RET_ALLOW` for everything else.
pub fn seccomp_program() -> Vec<libc::sock_filter> {
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const RET_K: u16 = 0x06;
    let stmt = |code: u16, k: u32| libc::sock_filter { code, jt: 0, jf: 0, k };
    let jeq = |k: u32, jt: u8, jf: u8| libc::sock_filter { code: JEQ_K, jt, jf, k };
    let mut archs = vec![(native_arch(), libc::SYS_ioctl as u32)];
    #[cfg(target_arch = "x86_64")]
    archs.push((AUDIT_ARCH_I386, COMPAT_IOCTL_NR as u32));
    #[cfg(target_arch = "aarch64")]
    archs.push((AUDIT_ARCH_ARM, COMPAT_IOCTL_NR as u32));
    let mut p = Vec::new();
    for (arch, nr) in archs {
        // seccomp_data: nr @0, arch @4, ip @8, args[i] @16+8*i (little endian: low word first)
        p.push(stmt(LD_W_ABS, 4));
        p.push(jeq(arch, 0, 5));
        p.push(stmt(LD_W_ABS, 0));
        p.push(jeq(nr, 0, 3));
        p.push(stmt(LD_W_ABS, 16 + 8));
        p.push(jeq(BINDER_WRITE_READ, 0, 1));
        p.push(stmt(RET_K, SECCOMP_RET_TRACE));
    }
    p.push(stmt(RET_K, SECCOMP_RET_ALLOW));
    p
}

fn proc_comm(tgid: i32) -> String {
    std::fs::read_to_string(format!("/proc/{tgid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}
fn proc_cmdline(tgid: i32) -> String {
    let b = std::fs::read(format!("/proc/{tgid}/cmdline")).unwrap_or_default();
    let s: Vec<String> = b.split(|c| *c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    s.join(" ")
}
fn proc_ppid(tgid: i32) -> i32 {
    let s = std::fs::read_to_string(format!("/proc/{tgid}/stat")).unwrap_or_default();
    // pid (comm) state ppid ...: comm may contain spaces and parentheses
    s.rfind(')')
        .and_then(|i| s[i + 1..].split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}
fn tgid_of(tid: i32) -> Option<i32> {
    std::fs::read_to_string(format!("/proc/{tid}/status"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("Tgid:")?.trim().parse().ok())
}

pub struct Tracer {
    opts: Options,
    obs: Observer,
    mem: ProcMem,
    threads: HashMap<i32, Th>,
    tgids: HashMap<i32, usize>,
    sink: Box<dyn FnMut(Event)>,
    root: Option<i32>,
    exit_code: i32,
    detach_all: bool,
}

impl Tracer {
    /// `sink` receives every event, in order.
    pub fn new(opts: Options, sink: impl FnMut(Event) + 'static) -> Tracer {
        Tracer {
            opts,
            obs: Observer::new(),
            mem: ProcMem::default(),
            threads: HashMap::new(),
            tgids: HashMap::new(),
            sink: Box::new(sink),
            root: None,
            exit_code: 0,
            detach_all: false,
        }
    }

    fn options_word(&self) -> usize {
        let mut o = O_TRACESYSGOOD | O_TRACEFORK | O_TRACEVFORK | O_TRACECLONE | O_TRACEEXEC | O_EXITKILL;
        if self.opts.seccomp {
            o |= O_TRACESECCOMP;
        }
        o
    }

    fn flush(&mut self) {
        for e in self.obs.take_events() {
            (self.sink)(e);
        }
    }

    fn emit_proc(&mut self, tgid: i32, what: &str) {
        let mut e = Event::new(Kind::Proc, now_ns());
        e.pid = tgid;
        let (comm, cmdline, ppid) = if what == "exit" {
            (String::new(), String::new(), 0)
        } else {
            (proc_comm(tgid), proc_cmdline(tgid), proc_ppid(tgid))
        };
        e.proc_ = Some(ProcInfo { what: what.into(), ppid, comm, cmdline });
        self.obs.push(e);
    }

    /// Forks and execs `argv` under trace (with the seccomp filter when `opts.seccomp`).
    pub fn spawn(&mut self, argv: &[String]) -> io::Result<i32> {
        let cargs: Vec<CString> = argv
            .iter()
            .map(|a| CString::new(a.as_str()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput)))
            .collect::<io::Result<_>>()?;
        if cargs.is_empty() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let prog = seccomp_program();
        let fprog = libc::sock_fprog { len: prog.len() as u16, filter: prog.as_ptr() as *mut libc::sock_filter };
        let mut pipefd = [0i32; 2];
        // SAFETY: plain syscalls; the child only calls async-signal-safe functions on memory
        // prepared before the fork.
        unsafe {
            if libc::pipe2(pipefd.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            let pid = libc::fork();
            if pid < 0 {
                return Err(io::Error::last_os_error());
            }
            if pid == 0 {
                if self.opts.seccomp {
                    if libc::geteuid() != 0 {
                        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                    }
                    if libc::prctl(libc::PR_SET_SECCOMP, 2, &fprog as *const libc::sock_fprog, 0, 0) < 0 {
                        libc::_exit(126);
                    }
                }
                let mut b = 0u8;
                libc::read(pipefd[0], &mut b as *mut u8 as *mut c_void, 1);
                libc::execvp(ptrs[0], ptrs.as_ptr());
                libc::_exit(127);
            }
            libc::close(pipefd[0]);
            if let Err(e) = ptrace(PTRACE_SEIZE, pid, 0, self.options_word()) {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
                return Err(e);
            }
            self.threads.insert(pid, Th { tgid: pid, fresh: true, entry: None, bwr_addr: 0, detaching: false });
            *self.tgids.entry(pid).or_default() += 1;
            self.root = Some(pid);
            let one = 1u8;
            libc::write(pipefd[1], &one as *const u8 as *const c_void, 1);
            libc::close(pipefd[1]);
            // the child's name and arguments before exec are ours: the exec event reports the real ones
            self.emit_proc(pid, "seen");
            self.flush();
            Ok(pid)
        }
    }

    /// Attaches to every thread of `pid` (it need not be our child). Seccomp is not available.
    pub fn attach(&mut self, pid: i32) -> io::Result<()> {
        self.opts.seccomp = false;
        let mut seen: Vec<i32> = Vec::new();
        for _ in 0..3 {
            let tids: Vec<i32> = std::fs::read_dir(format!("/proc/{pid}/task"))?
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect();
            let mut new = false;
            for tid in tids {
                if seen.contains(&tid) {
                    continue;
                }
                new = true;
                seen.push(tid);
                ptrace(PTRACE_SEIZE, tid, 0, self.options_word())?;
                let _ = ptrace(PTRACE_INTERRUPT, tid, 0, 0);
                self.threads.insert(tid, Th { tgid: pid, fresh: true, entry: None, bwr_addr: 0, detaching: false });
                *self.tgids.entry(pid).or_default() += 1;
            }
            if !new {
                break;
            }
        }
        self.emit_proc(pid, "seen");
        self.flush();
        Ok(())
    }

    fn resume(&mut self, tid: i32, sig: i32) {
        let Some(th) = self.threads.get(&tid) else { return };
        let req = if self.opts.seccomp && th.entry.is_none() { PTRACE_CONT } else { PTRACE_SYSCALL };
        let _ = ptrace(req, tid, 0, sig as usize);
    }

    fn drop_thread(&mut self, tid: i32) {
        self.obs.thread_exit(tid);
        if let Some(th) = self.threads.remove(&tid) {
            let n = self.tgids.entry(th.tgid).or_default();
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.tgids.remove(&th.tgid);
                self.mem.forget(th.tgid);
                self.emit_proc(th.tgid, "exit");
            }
        }
    }

    fn adopt(&mut self, tid: i32) {
        if self.threads.contains_key(&tid) {
            return;
        }
        let tgid = tgid_of(tid).unwrap_or(tid);
        if !self.tgids.contains_key(&tgid) {
            self.emit_proc(tgid, "seen");
        }
        *self.tgids.entry(tgid).or_default() += 1;
        self.threads.insert(tid, Th { tgid, fresh: true, entry: None, bwr_addr: 0, detaching: false });
    }

    fn begin_detach(&mut self) {
        self.detach_all = true;
        for (tid, th) in self.threads.iter_mut() {
            th.detaching = true;
            let _ = ptrace(PTRACE_INTERRUPT, *tid, 0, 0);
        }
    }

    /// Traces until every tracee is gone (or SIGINT/SIGTERM arrives). Returns the exit status of
    /// the spawned command (128+N if it died of signal N), 0 after attaching.
    pub fn run(&mut self) -> io::Result<i32> {
        STOP.store(false, Ordering::SeqCst);
        // SAFETY: installing a handler that only stores to an atomic; no SA_RESTART so that
        // waitpid returns EINTR and the loop can look at STOP.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(i32) as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
        while !self.threads.is_empty() {
            if STOP.load(Ordering::SeqCst) && !self.detach_all {
                if self.opts.seccomp {
                    // the filter would turn every later binder ioctl into ENOSYS: let EXITKILL end them
                    break;
                }
                self.begin_detach();
            }
            let mut status = 0i32;
            // SAFETY: waitpid with a valid out pointer.
            let tid = unsafe { libc::waitpid(-1, &mut status, libc::__WALL) };
            if tid < 0 {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => break,
                    _ => return Err(e),
                }
            }
            self.handle(tid, status);
            self.flush();
        }
        self.flush();
        Ok(self.exit_code)
    }

    fn handle(&mut self, tid: i32, status: i32) {
        if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
            if Some(tid) == self.root {
                self.exit_code =
                    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
            }
            self.drop_thread(tid);
            return;
        }
        if !libc::WIFSTOPPED(status) {
            return;
        }
        self.adopt(tid);
        let sig = libc::WSTOPSIG(status);
        let event = (status >> 16) & 0xffff;
        let (fresh, detaching) = {
            let th = self.threads.get_mut(&tid).unwrap();
            let f = th.fresh;
            th.fresh = false;
            (f, th.detaching)
        };
        if detaching {
            // a real signal in signal-delivery-stop is passed on, everything else is dropped
            let real_signal = event == 0 && sig != libc::SIGTRAP && sig != (libc::SIGTRAP | 0x80) && sig != libc::SIGSTOP;
            let _ = ptrace(PTRACE_DETACH, tid, 0, if real_signal { sig as usize } else { 0 });
            self.drop_thread(tid);
            return;
        }
        let tgid = self.threads[&tid].tgid;
        match event {
            EVENT_FORK | EVENT_VFORK | EVENT_CLONE => {
                let mut newtid: libc::c_ulong = 0;
                if ptrace(PTRACE_GETEVENTMSG, tid, 0, &mut newtid as *mut _ as usize).is_ok() {
                    // The new thread starts with its own stop; adopt() resolves its tgid then.
                    // A forked child is a new process.
                    let nt = newtid as i32;
                    if !self.threads.contains_key(&nt) {
                        let ntg = if event == EVENT_CLONE { tgid } else { nt };
                        if !self.tgids.contains_key(&ntg) {
                            self.emit_proc(ntg, "seen");
                        }
                        *self.tgids.entry(ntg).or_default() += 1;
                        self.threads.insert(nt, Th { tgid: ntg, fresh: true, entry: None, bwr_addr: 0, detaching: false });
                    }
                }
                self.resume(tid, 0);
            }
            EVENT_EXEC => {
                self.mem.forget(tgid);
                self.emit_proc(tgid, "exec");
                self.resume(tid, 0);
            }
            EVENT_SECCOMP => {
                if let Some(i) = syscall_info(tid) {
                    self.sys_enter(tid, tgid, &i);
                }
                self.resume(tid, 0);
            }
            EVENT_STOP => {
                if sig == libc::SIGTRAP {
                    self.resume(tid, 0);
                } else {
                    // a real group-stop: keep the tracee stopped but stay informed
                    let _ = ptrace(PTRACE_LISTEN, tid, 0, 0);
                }
            }
            _ => {
                if sig == (libc::SIGTRAP | 0x80) {
                    if let Some(i) = syscall_info(tid) {
                        match i.op {
                            1 => self.sys_enter(tid, tgid, &i),
                            2 => self.sys_exit(tid, tgid),
                            _ => {}
                        }
                    }
                    self.resume(tid, 0);
                } else if sig == libc::SIGSTOP && fresh {
                    self.resume(tid, 0);
                } else if sig == libc::SIGTRAP {
                    self.resume(tid, 0);
                } else {
                    self.resume(tid, sig);
                }
            }
        }
    }

    fn read_bwr(&self, tgid: i32, addr: u64) -> Option<rbbinder::sys::BinderWriteRead> {
        bwr_from_bytes(&self.mem.read(tgid, addr, 48).ok()?)
    }

    fn sys_enter(&mut self, tid: i32, tgid: i32, i: &SysInfo) {
        if !is_binder_ioctl(i) {
            return;
        }
        let Some(bwr) = self.read_bwr(tgid, i.args[2]) else { return };
        let st = self.obs.on_enter(now_ns(), tgid, tid, &bwr, &self.mem);
        if let Some(th) = self.threads.get_mut(&tid) {
            th.bwr_addr = i.args[2];
            th.entry = Some(st);
        }
    }

    fn sys_exit(&mut self, tid: i32, tgid: i32) {
        let Some(th) = self.threads.get_mut(&tid) else { return };
        let (Some(st), addr) = (th.entry.take(), th.bwr_addr) else { return };
        let after = self.read_bwr(tgid, addr);
        self.obs.on_exit(now_ns(), tgid, tid, st, after, &self.mem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seccomp_program_shape() {
        let p = seccomp_program();
        let archs = if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) { 2 } else { 1 };
        assert_eq!(p.len(), 7 * archs + 1);
        assert_eq!(p.last().unwrap().k, SECCOMP_RET_ALLOW);
        // every jump lands inside the program
        for (i, f) in p.iter().enumerate() {
            if f.code == 0x15 {
                assert!(i + 1 + f.jt.max(f.jf) as usize <= p.len() - 1, "jump out of range at {i}");
            }
        }
        assert_eq!(p[1].jf, 5);
        assert_eq!(p[6].k, SECCOMP_RET_TRACE);
    }

    #[test]
    fn proc_helpers_work_on_ourselves() {
        let me = std::process::id() as i32;
        assert_eq!(tgid_of(me), Some(me));
        assert!(!proc_comm(me).is_empty());
        assert!(proc_ppid(me) > 0);
        assert!(!proc_cmdline(me).is_empty());
    }
}
