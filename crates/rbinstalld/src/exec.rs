//! Running child processes the way installd does, behind a trait.
//!
//! installd never runs dex2oat/profman/dexoptanalyzer in-process: it `fork`s, drops privileges to
//! the app (`setgid/setuid/capset` = `drop_capabilities`), optionally lowers the scheduling
//! priority, `flock`s the output, `execv`s the tool, and waits for it (`wait_child_with_timeout`:
//! a `pidfd` + `poll`, `SIGKILL` on timeout). Some work (reconciling secondary dex files, hashing
//! them) is done *in* the forked child, with the app's identity, so that a symlink planted by the
//! app cannot make root touch somebody else's file.
//!
//! [`Spawner`] is that fork. The real one is [`RealSpawner`]; tests use [`FakeSpawner`], which
//! runs the closure/handler inline and records what would have been executed. In the brief's
//! words [`DexoptRunner`] and [`ProfmanRunner`] are this trait (the daemon holds one `Arc` of each
//! so a test can fake dex2oat and profman separately).
//!
//! installd sets no rlimits itself (the children inherit init's), so neither do we; a
//! [`ForkRequest::rlimit_cpu_secs`] is there for callers that want one.

use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

/// A raw `wait(2)` status, like the C++ keeps in an `int`.
pub type WaitStatus = i32;

pub fn w_exited(s: WaitStatus) -> bool {
    s & 0x7f == 0
}
pub fn w_exitstatus(s: WaitStatus) -> i32 {
    (s >> 8) & 0xff
}
pub fn w_termsig(s: WaitStatus) -> i32 {
    s & 0x7f
}
/// `W_EXITCODE(code, 0)`.
pub fn exited(code: i32) -> WaitStatus {
    (code & 0xff) << 8
}
/// A status of "killed by signal `sig`".
pub fn signaled(sig: i32) -> WaitStatus {
    sig & 0x7f
}

/// `DexoptReturnCodes` (dexopt_return_codes.h): exit codes installd itself emits, which must not
/// overlap the tools'.
pub mod codes {
    pub const SET_GID: i32 = 64;
    pub const SET_UID: i32 = 65;
    pub const CAP_SET: i32 = 66;
    pub const FLOCK: i32 = 67;
    pub const PROFMAN_EXEC: i32 = 68;
    pub const SET_SCHED_POLICY: i32 = 70;
    pub const SET_PRIORITY: i32 = 71;
    pub const DEX2OAT_EXEC: i32 = 72;
    pub const INSTRUCTION_SET_LENGTH: i32 = 73;
    pub const HASH_VALIDATE_PATH: i32 = 74;
    pub const HASH_OPEN_PATH: i32 = 75;
    pub const HASH_READ_DEX: i32 = 76;
    pub const HASH_WRITE: i32 = 77;

    /// `get_installd_return_code_name`.
    pub fn name(code: i32) -> Option<&'static str> {
        Some(match code {
            SET_GID => "setgid",
            SET_UID => "setuid",
            CAP_SET => "capset",
            FLOCK => "flock",
            PROFMAN_EXEC => "exec(profman)",
            SET_SCHED_POLICY => "setschedpolicy",
            SET_PRIORITY => "setpriority",
            DEX2OAT_EXEC => "exec(dex2oat)",
            INSTRUCTION_SET_LENGTH => "instruction-set-length",
            HASH_VALIDATE_PATH => "hash(validate-path)",
            HASH_OPEN_PATH => "hash(open-path)",
            HASH_READ_DEX => "hash(read-dex)",
            HASH_WRITE => "hash(write)",
            _ => return None,
        })
    }
}

/// A program to `execv` in the child.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Job {
    /// `argv[0]` is the binary.
    pub argv: Vec<String>,
    /// Descriptors (valid in the parent) that must stay open across the exec.
    pub keep_fds: Vec<RawFd>,
    /// `flock(fd, LOCK_EX | LOCK_NB)` in the child before the exec; failure exits with `codes::FLOCK`.
    pub flock_fd: Option<RawFd>,
    /// The exit code when the exec itself fails.
    pub exec_fail_code: i32,
}

/// What the closure of a forked child decides.
pub enum ChildAction {
    /// `_exit(code)`.
    Exit(i32),
    /// Replace the child by this program.
    Exec(Job),
}

/// State a forked-child closure can use. `out` is sent to the parent (the child's stdout).
#[derive(Default)]
pub struct ChildCtx {
    pub out: Vec<u8>,
}

pub enum ChildWork<'a> {
    /// Just exec this (allocation free in the child).
    Exec(&'a Job),
    /// Run this in the child, with the app's identity, then exit or exec.
    Closure(&'a mut dyn FnMut(&mut ChildCtx) -> ChildAction),
}

pub struct ForkRequest<'a> {
    /// `drop_capabilities(uid)` in the child (`setgid(uid)`, `setuid(uid)`, empty capability set).
    pub uid: Option<u32>,
    /// `setpriority(PRIO_PROCESS, 0, ANDROID_PRIORITY_BACKGROUND)` before dropping privileges
    /// (`SetDex2OatScheduling`).
    pub background: bool,
    /// Kill the child with `SIGKILL` after this long.
    pub timeout_ms: u64,
    /// Collect the child's stdout.
    pub capture_stdout: bool,
    /// `RLIMIT_CPU` in the child, if any.
    pub rlimit_cpu_secs: Option<u64>,
    pub work: ChildWork<'a>,
    /// Called in the parent with the child's pid right after the fork (before waiting): the
    /// registry `controlDexOptBlocking` kills from.
    pub on_spawn: &'a mut dyn FnMut(i32),
}

#[derive(Debug)]
pub struct ForkResult {
    pub status: WaitStatus,
    pub stdout: Vec<u8>,
    /// `fork`/pipe failed: nothing ran.
    pub spawn_error: Option<io::Error>,
}

pub trait Spawner: Send + Sync {
    /// Forks, runs the work in the child, waits (with the timeout).
    fn run(&self, req: ForkRequest<'_>) -> ForkResult;
    /// `SIGKILL` a child started by `run` (called from `controlDexOptBlocking`).
    fn kill(&self, pid: i32);
}

/// The runner of dex2oat / dexoptanalyzer (see module docs).
pub type DexoptRunner = dyn Spawner;
/// The runner of profman.
pub type ProfmanRunner = dyn Spawner;

// ---------------------------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct RealSpawner;

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}
const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
/// `ANDROID_PRIORITY_BACKGROUND`.
const ANDROID_PRIORITY_BACKGROUND: i32 = 10;

/// `drop_capabilities(uid)`: `setgid(uid)`, `setuid(uid)`, `capset({})`. Async-signal-safe.
/// Returns the `DexoptReturnCodes` exit code of the step that failed.
///
/// # Safety
/// Only call in a forked child (it irrevocably changes the process identity).
pub unsafe fn drop_capabilities(uid: u32) -> Result<(), i32> {
    // SAFETY: plain syscalls.
    unsafe {
        if libc::setgid(uid) != 0 {
            return Err(codes::SET_GID);
        }
        if libc::setuid(uid) != 0 {
            return Err(codes::SET_UID);
        }
        let hdr = CapHeader { version: LINUX_CAPABILITY_VERSION_3, pid: 0 };
        let data = [CapData::default(); 2];
        if libc::syscall(libc::SYS_capset, &hdr as *const CapHeader, data.as_ptr()) < 0 {
            return Err(codes::CAP_SET);
        }
    }
    Ok(())
}

/// Child side of `Exec`: leaves only `keep_fds` open, flocks, execs. Never returns.
///
/// # Safety
/// In a forked child only.
unsafe fn exec_job(job: &Job, stdout_fd: Option<RawFd>) -> ! {
    // (allocates: for jobs built in a forked closure; the plain `Exec` work is prepared before the fork)
    let cargs: Vec<CString> = job.argv.iter().map(|a| CString::new(a.as_str()).unwrap_or_default()).collect();
    let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: `ptrs` is a NULL terminated array of valid C strings.
    unsafe { exec_prepared(job, &ptrs, stdout_fd) }
}

/// The async-signal-safe part of the exec: only libc calls, on data prepared before the fork.
///
/// # Safety
/// In a forked child only; `argv` must be a NULL terminated array of valid C strings.
unsafe fn exec_prepared(job: &Job, argv: &[*const libc::c_char], stdout_fd: Option<RawFd>) -> ! {
    // SAFETY: async-signal-safe libc calls only.
    unsafe {
        for &fd in &job.keep_fds {
            let fl = libc::fcntl(fd, libc::F_GETFD);
            if fl >= 0 {
                libc::fcntl(fd, libc::F_SETFD, fl & !libc::FD_CLOEXEC);
            }
        }
        if let Some(fd) = stdout_fd
            && libc::dup2(fd, 1) < 0
        {
            libc::_exit(job.exec_fail_code);
        }
        if let Some(fd) = job.flock_fd
            && libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) != 0
        {
            libc::_exit(codes::FLOCK);
        }
        if let Some(first) = argv.first().copied()
            && !first.is_null()
        {
            libc::execv(first, argv.as_ptr());
        }
        libc::_exit(job.exec_fail_code)
    }
}

fn pidfd_open(pid: i32) -> i32 {
    // SAFETY: pidfd_open(pid, 0).
    unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 }
}

/// `wait_child` (a blocking `waitpid`), 255 exit on failure.
fn wait_child(pid: i32) -> WaitStatus {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waitpid on our child.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            return status;
        }
        if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return exited(255);
    }
}

/// `wait_child_with_timeout`: wait for `pid` at most `timeout_ms`, then kill it with `SIGKILL`.
/// Returns the raw status.
pub fn wait_child_with_timeout(pid: i32, timeout_ms: u64) -> WaitStatus {
    let pfd = pidfd_open(pid);
    if pfd < 0 {
        // No pidfd: poll with WNOHANG.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: waitpid on our child.
            let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if r == pid {
                return status;
            }
            if std::time::Instant::now() >= deadline {
                // SAFETY: signal our child.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                return wait_child(pid);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let mut p = libc::pollfd { fd: pfd, events: libc::POLLIN, revents: 0 };
    let r = loop {
        // SAFETY: one pollfd.
        let r = unsafe { libc::poll(&mut p, 1, timeout_ms.min(i32::MAX as u64) as i32) };
        if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break r;
    };
    // SAFETY: closing our pidfd.
    unsafe { libc::close(pfd) };
    if r <= 0 {
        // poll failed or timed out
        // SAFETY: signal our child.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    wait_child(pid)
}

fn read_all_with_deadline(fd: RawFd, deadline: std::time::Instant, out: &mut Vec<u8>) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd.
        let r = unsafe { libc::poll(&mut p, 1, ms) };
        if r < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if r <= 0 {
            return false;
        }
        // SAFETY: reading into a stack buffer.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return true;
        }
        if n == 0 {
            return true;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
}

fn write_all(fd: RawFd, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        // SAFETY: writing from a slice.
        let n = unsafe { libc::write(fd, b.as_ptr().cast(), b.len()) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

impl Spawner for RealSpawner {
    fn run(&self, req: ForkRequest<'_>) -> ForkResult {
        let ForkRequest { uid, background, timeout_ms, capture_stdout, rlimit_cpu_secs, work, on_spawn } = req;
        let mut pipe_fds = [-1i32; 2];
        if capture_stdout {
            // SAFETY: pipe2 fills two ints.
            if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
                return ForkResult { status: exited(255), stdout: vec![], spawn_error: Some(io::Error::last_os_error()) };
            }
        }
        let (pr, pw) = (pipe_fds[0], pipe_fds[1]);
        let mut work = work;
        // The argv of plain `Exec` work is built before the fork: no allocation in the child.
        let prepared: Option<(Vec<CString>, Vec<*const libc::c_char>)> = match &work {
            ChildWork::Exec(job) => {
                let c: Vec<CString> = job.argv.iter().map(|a| CString::new(a.as_str()).unwrap_or_default()).collect();
                let mut p: Vec<*const libc::c_char> = c.iter().map(|x| x.as_ptr()).collect();
                p.push(std::ptr::null());
                Some((c, p))
            }
            ChildWork::Closure(_) => None,
        };
        // SAFETY: the child only calls async-signal-safe functions up to the exec for `Exec`
        // work; `Closure` work also allocates (as the C++ installd does after fork); glibc's
        // malloc is fork-safe.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let e = io::Error::last_os_error();
            if capture_stdout {
                // SAFETY: closing our pipe.
                unsafe {
                    libc::close(pr);
                    libc::close(pw);
                }
            }
            return ForkResult { status: exited(255), stdout: vec![], spawn_error: Some(e) };
        }
        if pid == 0 {
            // ---- child
            // SAFETY: we are the child; see above.
            unsafe {
                if capture_stdout {
                    libc::close(pr);
                }
                if let Some(secs) = rlimit_cpu_secs {
                    let rl = libc::rlimit { rlim_cur: secs, rlim_max: secs };
                    libc::setrlimit(libc::RLIMIT_CPU, &rl);
                }
                if background && libc::setpriority(libc::PRIO_PROCESS, 0, ANDROID_PRIORITY_BACKGROUND) < 0 {
                    libc::_exit(codes::SET_PRIORITY);
                }
                if let Some(u) = uid
                    && let Err(code) = drop_capabilities(u)
                {
                    libc::_exit(code);
                }
                let stdout = if capture_stdout { Some(pw) } else { None };
                match &mut work {
                    ChildWork::Exec(job) => {
                        let (_keep_alive, ptrs) = prepared.as_ref().expect("prepared before the fork");
                        exec_prepared(job, ptrs, stdout)
                    }
                    ChildWork::Closure(f) => {
                        let mut ctx = ChildCtx::default();
                        match f(&mut ctx) {
                            ChildAction::Exit(code) => {
                                if capture_stdout && !write_all(pw, &ctx.out) {
                                    libc::_exit(codes::HASH_WRITE);
                                }
                                libc::_exit(code)
                            }
                            ChildAction::Exec(job) => {
                                if capture_stdout && !ctx.out.is_empty() {
                                    write_all(pw, &ctx.out);
                                }
                                exec_job(&job, stdout)
                            }
                        }
                    }
                }
            }
        }
        // ---- parent
        if capture_stdout {
            // SAFETY: closing the write end in the parent.
            unsafe { libc::close(pw) };
        }
        on_spawn(pid);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let mut stdout = Vec::new();
        let mut timed_out = false;
        if capture_stdout {
            if !read_all_with_deadline(pr, deadline, &mut stdout) {
                timed_out = true;
            }
            // SAFETY: closing our pipe end.
            unsafe { libc::close(pr) };
        }
        let status = if timed_out {
            // SAFETY: signal our child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            wait_child(pid)
        } else {
            let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
            wait_child_with_timeout(pid, left)
        };
        ForkResult { status, stdout, spawn_error: None }
    }

    fn kill(&self, pid: i32) {
        // SAFETY: signalling a pid we spawned.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

// ---------------------------------------------------------------------------------------------
// Fake implementation
// ---------------------------------------------------------------------------------------------

/// Runs "children" inline. `Exec` work is passed to the handler (which plays dex2oat/profman:
/// it can write to the output descriptors named in the job's arguments and returns the wait
/// status); `Closure` work runs the closure in this process. Every executed [`Job`] and every
/// request's `(uid, background)` is recorded.
pub struct FakeSpawner {
    handler: Mutex<Box<dyn FnMut(&Job) -> WaitStatus + Send>>,
    jobs: Mutex<Vec<Job>>,
    requests: Mutex<Vec<(Option<u32>, bool)>>,
    next_pid: AtomicI32,
    killed: Mutex<Vec<i32>>,
}

impl FakeSpawner {
    /// A spawner whose every job exits 0.
    pub fn ok() -> FakeSpawner {
        FakeSpawner::with(|_| exited(0))
    }
    pub fn with(handler: impl FnMut(&Job) -> WaitStatus + Send + 'static) -> FakeSpawner {
        FakeSpawner {
            handler: Mutex::new(Box::new(handler)),
            jobs: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            next_pid: AtomicI32::new(1000),
            killed: Mutex::new(Vec::new()),
        }
    }
    /// The jobs executed so far.
    pub fn jobs(&self) -> Vec<Job> {
        self.jobs.lock().unwrap().clone()
    }
    /// `(uid, background)` of every `run`.
    pub fn requests(&self) -> Vec<(Option<u32>, bool)> {
        self.requests.lock().unwrap().clone()
    }
    pub fn killed(&self) -> Vec<i32> {
        self.killed.lock().unwrap().clone()
    }
}

impl Spawner for FakeSpawner {
    fn run(&self, req: ForkRequest<'_>) -> ForkResult {
        let ForkRequest { uid, background, work, on_spawn, .. } = req;
        self.requests.lock().unwrap().push((uid, background));
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        on_spawn(pid);
        let mut ctx = ChildCtx::default();
        let mut work = work;
        let exec = |job: &Job, this: &FakeSpawner| {
            this.jobs.lock().unwrap().push(job.clone());
            (this.handler.lock().unwrap())(job)
        };
        let status = match &mut work {
            ChildWork::Exec(job) => exec(job, self),
            ChildWork::Closure(f) => match f(&mut ctx) {
                ChildAction::Exit(c) => exited(c),
                ChildAction::Exec(job) => exec(&job, self),
            },
        };
        ForkResult { status, stdout: ctx.out, spawn_error: None }
    }
    fn kill(&self, pid: i32) {
        self.killed.lock().unwrap().push(pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_status_helpers() {
        assert!(w_exited(exited(3)));
        assert_eq!(w_exitstatus(exited(3)), 3);
        assert!(!w_exited(signaled(9)));
        assert_eq!(w_termsig(signaled(9)), 9);
        assert_eq!(exited(0), 0);
        assert_eq!(codes::name(codes::FLOCK), Some("flock"));
        assert_eq!(codes::name(1), None);
    }

    #[test]
    fn fake_spawner_runs_closures_and_records_jobs() {
        let f = FakeSpawner::with(|j| if j.argv[0] == "/bad" { exited(1) } else { exited(0) });
        let mut spawned = vec![];
        let mut c = |ctx: &mut ChildCtx| {
            ctx.out.extend_from_slice(b"hi");
            ChildAction::Exit(7)
        };
        let r = f.run(ForkRequest {
            uid: Some(10123),
            background: false,
            timeout_ms: 1000,
            capture_stdout: true,
            rlimit_cpu_secs: None,
            work: ChildWork::Closure(&mut c),
            on_spawn: &mut |p| spawned.push(p),
        });
        assert_eq!((w_exitstatus(r.status), r.stdout.as_slice()), (7, &b"hi"[..]));
        assert_eq!(spawned.len(), 1);
        let job = Job { argv: vec!["/bad".into()], ..Default::default() };
        let r = f.run(ForkRequest {
            uid: None,
            background: true,
            timeout_ms: 1000,
            capture_stdout: false,
            rlimit_cpu_secs: None,
            work: ChildWork::Exec(&job),
            on_spawn: &mut |_| {},
        });
        assert_eq!(w_exitstatus(r.status), 1);
        assert_eq!(f.jobs(), vec![job]);
        assert_eq!(f.requests(), vec![(Some(10123), false), (None, true)]);
    }
}
