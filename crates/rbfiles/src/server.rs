//! The socket server: one thread per client, requests answered in order, descriptors of opened files sent with `SCM_RIGHTS`.
//!
//! Who may talk: the peer's uid (`SO_PEERCRED`) must pass `auth` (the system supplies "the uid of package `com.rubisco.files`, or
//! system / root"). The socket file is world-connectable (an app process must reach it), the check is the daemon's.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::fs::{Fs, FsError, Mode};
use crate::protocol::*;

pub type Auth = Arc<dyn Fn(u32) -> bool + Send + Sync>;

#[derive(Default)]
pub struct Counters {
    pub accepted: AtomicU64,
    pub refused: AtomicU64,
    pub requests: AtomicU64,
}

pub struct Server {
    pub path: PathBuf,
    stop: Arc<AtomicBool>,
    pub counters: Arc<Counters>,
    join: Option<std::thread::JoinHandle<()>>,
}

pub fn peer_uid(s: &UnixStream) -> io::Result<u32> {
    // SAFETY: getsockopt SO_PEERCRED into a ucred.
    let mut c: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(c.uid)
}

impl Server {
    /// Binds `path` (a stale socket file is replaced, the mode is 0666) and serves on a background thread.
    pub fn start(path: &Path, fs: Arc<Fs>, auth: Auth) -> io::Result<Server> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let _ = std::fs::remove_file(path);
        let l = UnixListener::bind(path)?;
        // SAFETY: chmod of the socket we just created.
        unsafe { libc::chmod(std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap().as_ptr(), 0o666) };
        l.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let (st, ct) = (stop.clone(), counters.clone());
        let join = std::thread::Builder::new().name("rbfiles-accept".into()).spawn(move || {
            while !st.load(Ordering::SeqCst) {
                match l.accept() {
                    Ok((s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let ok = peer_uid(&s).map(|u| auth(u)).unwrap_or(false);
                        if !ok {
                            ct.refused.fetch_add(1, Ordering::Relaxed);
                            continue; // dropped: the peer sees a closed socket
                        }
                        ct.accepted.fetch_add(1, Ordering::Relaxed);
                        let (fs, ct2) = (fs.clone(), ct.clone());
                        std::thread::Builder::new().name("rbfiles-client".into()).spawn(move || serve(s, &fs, &ct2)).ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(std::time::Duration::from_millis(20)),
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                }
            }
        })?;
        Ok(Server { path: path.to_path_buf(), stop, counters, join: Some(join) })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn err_reply(e: &FsError) -> Vec<u8> {
    let mut w = W::default();
    w.u8(status_of(e)).str(&e.to_string());
    w.0
}

fn serve(mut s: UnixStream, fs: &Fs, ct: &Counters) {
    loop {
        let Ok(req) = read_frame(&mut s) else { return };
        ct.requests.fetch_add(1, Ordering::Relaxed);
        let (reply, fd) = handle(fs, &req);
        let r = match fd {
            Some(fd) => write_frame_with_fd(&s, &reply, fd.as_raw_fd()),
            None => write_frame(&mut s, &reply),
        };
        if r.is_err() {
            return;
        }
    }
}

fn writable_of(fs: &Fs, doc: &str) -> bool {
    crate::fs::parse_doc(doc).ok().and_then(|(r, _)| fs.config().root(&r).map(|r| r.writable)).unwrap_or(false)
}

/// One request -> (reply payload, descriptor to attach).
pub fn handle(fs: &Fs, req: &[u8]) -> (Vec<u8>, Option<std::os::fd::OwnedFd>) {
    let mut r = Rd::new(req);
    let mut w = W::default();
    let bad = || (err_reply(&FsError::Invalid("malformed request".into())), None);
    let Some(opc) = r.u8() else { return bad() };
    macro_rules! arg {
        ($e:expr) => {
            match $e {
                Some(v) => v,
                None => return bad(),
            }
        };
    }
    macro_rules! tri {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => return (err_reply(&e), None),
            }
        };
    }
    w.u8(status::OK);
    match opc {
        op::HELLO => {
            w.u32(VERSION).str("rbfiles");
        }
        op::ROOTS => {
            let roots: Vec<_> = fs.config().roots.iter().filter(|r| !r.hidden).collect();
            w.u16(roots.len() as u16);
            for r in roots {
                w.str(&r.id).str(&r.title).u8(r.writable as u8).i64(fs.available(&r.id) as i64);
            }
        }
        op::STAT => {
            let doc = arg!(r.str());
            let s = tri!(fs.stat(&doc));
            w.stat(&s, writable_of(fs, &doc));
        }
        op::LIST => {
            let doc = arg!(r.str());
            let v = tri!(fs.list(&doc));
            let wr = writable_of(fs, &doc);
            w.u32(v.len() as u32);
            for s in &v {
                w.stat(s, wr);
            }
        }
        op::OPEN => {
            let doc = arg!(r.str());
            let mode = arg!(r.str());
            let Some(m) = Mode::parse(&mode) else { return (err_reply(&FsError::Invalid(format!("mode {mode}"))), None) };
            let fd = tri!(fs.open(&doc, m));
            return (w.0, Some(fd));
        }
        op::CREATE => {
            let (p, n, d) = (arg!(r.str()), arg!(r.str()), arg!(r.u8()));
            w.str(&tri!(fs.create(&p, &n, d != 0)));
        }
        op::DELETE => {
            tri!(fs.delete(&arg!(r.str())));
        }
        op::RENAME => {
            let (d, n) = (arg!(r.str()), arg!(r.str()));
            w.str(&tri!(fs.rename(&d, &n)));
        }
        op::COPY => {
            let (d, p) = (arg!(r.str()), arg!(r.str()));
            w.str(&tri!(fs.copy(&d, &p)));
        }
        op::MOVE => {
            let (d, p) = (arg!(r.str()), arg!(r.str()));
            w.str(&tri!(fs.move_to(&d, &p)));
        }
        op::IS_CHILD => {
            let (p, d) = (arg!(r.str()), arg!(r.str()));
            w.u8(tri!(fs.is_child(&p, &d)) as u8);
        }
        op::SEARCH => {
            let (d, q, lim) = (arg!(r.str()), arg!(r.str()), arg!(r.u32()));
            let v = tri!(fs.search(&d, &q, lim.min(200) as usize));
            let wr = writable_of(fs, &d);
            w.u32(v.len() as u32);
            for (id, s) in &v {
                w.str(id).stat(s, wr);
            }
        }
        _ => {
            let mut e = W::default();
            e.u8(status::UNKNOWN_OP).str("unknown operation");
            return (e.0, None);
        }
    }
    (w.0, None)
}
