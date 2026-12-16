//! Debug aid: `kill -USR2 <rbserver pid>` prints a Rust backtrace of every thread of the server to stderr (the `rbserver:`
//! stream of the boot log), like ART's SIGQUIT dump does for an app. Used to tell a deadlock from a slow boot (stage 7 sends it
//! when an app stays in `Initializing` or a launch call does not return).
//!
//! Not async-signal-safe (it allocates inside a signal handler on purpose: the threads we care about are blocked in a futex or a
//! binder ioctl, not inside the allocator); a thread that does not answer within 2 s is reported as "no answer" and skipped.
//! A dedicated thread drives the dump (the SIGUSR2 handler only writes a byte to a pipe).

use std::backtrace::Backtrace;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

static REQUEST_FD: AtomicI32 = AtomicI32::new(-1);
static TARGET: AtomicI32 = AtomicI32::new(0);
/// Completed dumps (tests).
pub static DUMPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DONE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_request(_sig: libc::c_int) {
    let fd = REQUEST_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write(2) of one byte is async-signal-safe.
        unsafe { libc::write(fd, b"x".as_ptr().cast(), 1) };
    }
}

extern "C" fn on_dump(_sig: libc::c_int) {
    // SAFETY: gettid has no preconditions.
    let me = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
    if me != TARGET.load(Ordering::SeqCst) {
        return;
    }
    let bt = Backtrace::force_capture();
    eprintln!("rbserver: THREAD tid={me}\n{bt}");
    DONE.store(true, Ordering::SeqCst);
}

fn dump_all() {
    let pid = std::process::id() as i32;
    // SAFETY: gettid has no preconditions.
    let me = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
    let mut tids: Vec<(i32, String)> = std::fs::read_dir("/proc/self/task")
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let tid: i32 = e.file_name().to_string_lossy().parse().ok()?;
                    let name = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default().trim().to_string();
                    Some((tid, name))
                })
                .collect()
        })
        .unwrap_or_default();
    tids.sort();
    eprintln!("rbserver: ==== THREAD DUMP: {} threads ====", tids.len());
    for (tid, name) in tids {
        if tid == me {
            continue;
        }
        eprintln!("rbserver: ---- thread {tid} '{name}'");
        DONE.store(false, Ordering::SeqCst);
        TARGET.store(tid, Ordering::SeqCst);
        // SAFETY: tgkill of a thread of this process.
        unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, libc::SIGUSR1) };
        let t = Instant::now();
        while !DONE.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !DONE.load(Ordering::SeqCst) {
            eprintln!("rbserver: thread {tid} '{name}': no answer in 2 s");
        }
    }
    TARGET.store(0, Ordering::SeqCst);
    eprintln!("rbserver: ==== END THREAD DUMP ====");
    DUMPS.fetch_add(1, Ordering::SeqCst);
}

/// Installs the SIGUSR2 request handler and the dump thread. Call once, early.
pub fn install() {
    let mut fds = [0i32; 2];
    // SAFETY: plain pipe2/sigaction calls with valid arguments.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        REQUEST_FD.store(fds[1], Ordering::Relaxed);
        for (sig, h) in [(libc::SIGUSR2, on_request as usize), (libc::SIGUSR1, on_dump as usize)] {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = h;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
        // the parent (rbinit, pid 1) may have blocked signals: threads inherit the mask, so unblock before any is created
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGUSR1);
        libc::sigaddset(&mut set, libc::SIGUSR2);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
    }
    let rfd = fds[0];
    let _ = std::thread::Builder::new().name("rbdump".into()).spawn(move || loop {
        let mut b = [0u8; 1];
        // SAFETY: read(2) into a valid one-byte buffer.
        let n = unsafe { libc::read(rfd, b.as_mut_ptr().cast(), 1) };
        if n == 1 {
            dump_all();
        } else if n < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigusr2_dumps_every_thread() {
        install();
        let _t = std::thread::Builder::new().name("sleeper".into()).spawn(|| std::thread::sleep(Duration::from_secs(5))).unwrap();
        // SAFETY: raising a signal whose handler we installed.
        unsafe { libc::kill(libc::getpid(), libc::SIGUSR2) };
        let t = Instant::now();
        while DUMPS.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(DUMPS.load(Ordering::SeqCst), 1);
    }
}
