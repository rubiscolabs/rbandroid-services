//! `rblogd`: a minimal logd. Reads the datagram socket `/dev/socket/logdw` that liblog (`__android_log_write`,
//! `android.util.Log`, bionic's `async_safe_format_log`) writes to, and hands every entry to a sink.
//!
//! Wire format (system/logging/liblog/logger_write.cpp, `LogdWrite`): one `sendmsg` datagram, iov[0] =
//! `android_log_header_t` (`logger.h`, packed): `uint8 id` (log buffer: 0 main, 1 radio, 2 events, 3 system,
//! 4 crash, 5 stats, 6 security, 7 kernel), `uint16 tid`, `log_time realtime { uint32 tv_sec; uint32 tv_nsec }`
//! = 11 bytes; then the payload. For text buffers the payload is `uint8 priority, tag\0, message\0`; for
//! the events buffer it is `uint32 event_tag` + binary TLV. The pid is not in the datagram: logd gets it from
//! SO_PASSCRED (we do the same).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const HEADER_LEN: usize = 11;
pub const BUF_NAMES: [&str; 8] = ["main", "radio", "events", "system", "crash", "stats", "security", "kernel"];

#[derive(Clone, Debug)]
pub struct Entry {
    pub buf: u8,
    pub pid: i32,
    pub uid: u32,
    pub tid: u16,
    pub sec: u32,
    pub nsec: u32,
    /// 2 verbose .. 7 fatal (android_LogPriority); 0 for binary buffers.
    pub prio: u8,
    pub tag: String,
    pub msg: String,
}

impl Entry {
    pub fn prio_char(&self) -> char {
        b"?!VDIWEFS".get(self.prio as usize).copied().unwrap_or(b'?') as char
    }
    /// `logcat -v threadtime`-like line (with the buffer and uid).
    pub fn format(&self) -> String {
        let t = self.sec % 86400;
        format!(
            "{:02}:{:02}:{:02}.{:03} {:5} {:5} {} {}: {}",
            t / 3600,
            t / 60 % 60,
            t % 60,
            self.nsec / 1_000_000,
            self.pid,
            self.tid,
            self.prio_char(),
            self.tag,
            self.msg
        )
    }
}

/// Parse one datagram. `None` if it is too short to be a log entry.
pub fn parse(buf: &[u8], pid: i32, uid: u32) -> Option<Entry> {
    if buf.len() < HEADER_LEN + 1 {
        return None;
    }
    let id = buf[0];
    let tid = u16::from_le_bytes([buf[1], buf[2]]);
    let sec = u32::from_le_bytes(buf[3..7].try_into().ok()?);
    let nsec = u32::from_le_bytes(buf[7..11].try_into().ok()?);
    let p = &buf[HEADER_LEN..];
    let (prio, tag, msg) = if id == 2 || id == 6 {
        let t = if p.len() >= 4 { u32::from_le_bytes(p[..4].try_into().ok()?) } else { 0 };
        (0, format!("event:{t}"), format!("{} bytes", p.len().saturating_sub(4)))
    } else {
        let prio = p[0];
        let rest = &p[1..];
        let te = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let tag = String::from_utf8_lossy(&rest[..te]).into_owned();
        let m = &rest[(te + 1).min(rest.len())..];
        let me = m.iter().position(|&c| c == 0).unwrap_or(m.len());
        (prio, tag, String::from_utf8_lossy(&m[..me]).trim_end_matches('\n').to_string())
    };
    Some(Entry { buf: id, pid, uid, tid, sec, nsec, prio, tag, msg })
}

type Sink = Box<dyn Fn(&Entry) + Send + Sync>;

/// Keeps the last entries and calls the sinks.
pub struct Logd {
    sinks: Mutex<Vec<Sink>>,
    ring: Mutex<std::collections::VecDeque<Entry>>,
    cap: usize,
}

impl Logd {
    pub fn new(cap: usize) -> Arc<Logd> {
        Arc::new(Logd { sinks: Mutex::new(vec![]), ring: Mutex::new(Default::default()), cap })
    }
    pub fn add_sink(&self, f: impl Fn(&Entry) + Send + Sync + 'static) {
        self.sinks.lock().unwrap().push(Box::new(f));
    }
    /// Print every entry to stderr as `[log] line`.
    pub fn print_to_stderr(&self) {
        self.add_sink(|e| eprintln!("[log {}] {}", BUF_NAMES.get(e.buf as usize).unwrap_or(&"?"), e.format()));
    }
    fn push(&self, e: Entry) {
        for s in self.sinks.lock().unwrap().iter() {
            s(&e);
        }
        let mut r = self.ring.lock().unwrap();
        if r.len() >= self.cap {
            r.pop_front();
        }
        r.push_back(e);
    }
    /// All entries still in the ring whose line contains `needle`.
    pub fn find(&self, needle: &str) -> Vec<Entry> {
        self.ring.lock().unwrap().iter().filter(|e| e.tag.contains(needle) || e.msg.contains(needle)).cloned().collect()
    }
    pub fn snapshot(&self) -> Vec<Entry> {
        self.ring.lock().unwrap().iter().cloned().collect()
    }

    /// Bind `path` (mode 0666 like logd's `socket logdw dgram+passcred 0222 logd logd`; we use 0666 for simplicity)
    /// and serve it from a thread.
    pub fn serve(self: &Arc<Self>, path: &Path) -> io::Result<()> {
        let _ = std::fs::remove_file(path);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let sock = std::os::unix::net::UnixDatagram::bind(path)?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
        let one: libc::c_int = 1;
        // SAFETY: valid fd, pointer to a live c_int of the stated size.
        let r = unsafe {
            libc::setsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PASSCRED, (&one as *const libc::c_int).cast(), 4)
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        let fd: OwnedFd = sock.into();
        let me = self.clone();
        std::thread::Builder::new().name("rblogd".into()).spawn(move || me.run(fd))?;
        Ok(())
    }

    fn run(&self, fd: OwnedFd) {
        let mut buf = vec![0u8; 65536];
        let mut cbuf = [0u8; 128];
        loop {
            let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
            // SAFETY: zeroed msghdr is a valid initial value; we then point it at live buffers.
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr().cast();
            msg.msg_controllen = cbuf.len() as _; // `as _`: usize on glibc, u32 on musl
            // SAFETY: msg points at live buffers for the duration of the call.
            let n = unsafe { libc::recvmsg(fd.as_raw_fd(), &mut msg, 0) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("rblogd: recvmsg: {e}");
                return;
            }
            let (mut pid, mut uid) = (0, 0);
            // SAFETY: CMSG_* walk the control buffer the kernel filled in.
            unsafe {
                let mut c = libc::CMSG_FIRSTHDR(&msg);
                while !c.is_null() {
                    if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_CREDENTIALS {
                        let cred = std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const libc::ucred);
                        pid = cred.pid;
                        uid = cred.uid;
                    }
                    c = libc::CMSG_NXTHDR(&msg, c);
                }
            }
            if let Some(e) = parse(&buf[..n as usize], pid, uid) {
                self.push(e);
            }
        }
    }
}

/// Keep the unused import lint quiet for `FromRawFd` on old toolchains.
#[allow(dead_code)]
fn _unused(fd: i32) -> OwnedFd {
    // SAFETY: never called.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_liblog_datagram() {
        // id=0 main, tid=0x1234, sec=3661, nsec=5_000_000; prio=4 (info) "Tag\0hello\n\0"
        let mut d = vec![0u8, 0x34, 0x12];
        d.extend(3661u32.to_le_bytes());
        d.extend(5_000_000u32.to_le_bytes());
        d.push(4);
        d.extend(b"Tag\0hello\n\0");
        let e = parse(&d, 77, 1000).unwrap();
        assert_eq!((e.buf, e.tid, e.prio, e.tag.as_str(), e.msg.as_str()), (0, 0x1234, 4, "Tag", "hello"));
        assert_eq!(e.format(), "01:01:01.005    77  4660 I Tag: hello");
        assert!(parse(&d[..8], 0, 0).is_none());
    }
}

/// A datagram socket at `path` (mode 0222, owner `owner` like init.rc's `socket statsdw dgram+passcred 0222 statsd statsd`) whose messages are read and dropped.
///
/// No statsd runs here, and libstatssocket's writer thread (`socket_writer_q`, in EVERY app process) answers a missing socket by retrying
/// every 5 ms: 200 wakeups a second per process, for nothing. With a socket there, its sends just succeed.
pub fn serve_blackhole(path: &Path, owner: u32) -> io::Result<()> {
    let _ = std::fs::remove_file(path);
    let sock = std::os::unix::net::UnixDatagram::bind(path)?;
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o222))?;
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: a valid NUL-terminated path; chown of the socket we just made.
    unsafe { libc::chown(c.as_ptr(), owner, owner) };
    std::thread::Builder::new().name("rbstatsdw".into()).spawn(move || {
        let mut buf = vec![0u8; 65536];
        loop {
            if let Err(e) = sock.recv(&mut buf) {
                if e.kind() != io::ErrorKind::Interrupted {
                    return;
                }
            }
        }
    })?;
    Ok(())
}
