//! Socket bridges of the rootless sandbox (`rbnative --bridge-socket`, docs/INTEGRATION.md 3.2, docs/NATIVE.md "Bridges").
//!
//! The sandbox is a user namespace of the desktop user: Android's `system` uid (1000) is a *subuid* of the user as the kernel and the
//! session's daemons see it. A connection from there to a socket of the user's session (the D-Bus session bus, PulseAudio / PipeWire)
//! fails the peer-credential check (`SO_PEERCRED` says `525287`, not the user), and `/run/user/UID` is mode 0700 anyway. The Wayland socket
//! is handled by handing over an already connected fd (`rbnative --wayland`); a bus connection has to be re-made after every disconnect, so it
//! needs a path.
//!
//! The bridge is a **relay in the supervisor** (`rbnative`'s own process, outside the sandbox, running as the user): it listens on a socket
//! that the sandbox gets bind-mounted at `GUEST`, accepts only the sandbox's own uids (root of the namespace and one named uid: `system`),
//! connects to the real socket as the user and copies bytes both ways.
//!
//! * [`Kind::Dbus`]: the first line of the SASL handshake, `AUTH EXTERNAL <hex of the decimal uid>`, names the *client's* uid (1000); the bus
//!   daemon compares it with the peer credentials of the connection (the user) and refuses. The relay rewrites that one line with the user's uid and
//!   passes everything after it untouched. No other byte is changed; no file descriptor is passed (the shell bridge uses none).
//! * [`Kind::Raw`]: bytes only (PulseAudio's native protocol over a Unix socket authenticates by file access and a cookie of the user that the
//!   client reads itself; the relay is the same user, so it passes). Ancillary data (`SCM_RIGHTS`: PulseAudio's memfd shared memory) is not
//!   forwarded: a client must not negotiate shm (rbaudio's does not).
//!
//! One thread (`rbnative-bridge`) polls every listener and every connection; it does no blocking I/O except `connect()` to the real socket
//! (a local socket: immediate) and stops when [`Relay::stop`] is called (before the supervisor forks its janitor).

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dbus,
    Raw,
}

/// One bridge: what the sandbox connects to (`listener`) and where the bytes go (`real`).
pub struct Bridge {
    pub listener: UnixListener,
    /// The real socket of the user's session.
    pub real: PathBuf,
    pub kind: Kind,
    /// The uid the real daemon must see (the user's).
    pub real_uid: u32,
    /// Peers allowed to connect, as the supervisor sees them (host uids: the user = the namespace's root, the mapped `system` uid).
    pub allowed_peers: Vec<u32>,
    pub label: String,
}

/// A listening socket at `path`, world-connectable (the access control is the peer check and the guest-side ownership of the bound file),
/// non-blocking.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::remove_file(path);
    let l = bind_long(path)?;
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o666))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// `UnixListener::bind` for a path longer than `sockaddr_un` (108 bytes): through the directory's `/proc/self/fd/N`.
fn bind_long(path: &Path) -> io::Result<UnixListener> {
    if path.as_os_str().len() < 100 {
        return UnixListener::bind(path);
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return UnixListener::bind(path) };
    let d = std::fs::File::open(dir)?;
    UnixListener::bind(PathBuf::from(format!("/proc/self/fd/{}", d.as_raw_fd())).join(name))
}

fn connect_long(path: &Path) -> io::Result<UnixStream> {
    if path.as_os_str().len() < 100 {
        return UnixStream::connect(path);
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return UnixStream::connect(path) };
    let d = std::fs::File::open(dir)?;
    UnixStream::connect(PathBuf::from(format!("/proc/self/fd/{}", d.as_raw_fd())).join(name))
}

/// The credentials of the process on the other end of `s`, as this process (the supervisor) sees them.
pub fn peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred: libc::ucred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt SO_PEERCRED into a ucred of the right size.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0).then_some(cred.uid)
}

/// `AUTH EXTERNAL <hex(uid)>` as D-Bus writes it (hex of the ASCII decimal).
fn external_line(uid: u32) -> String {
    let hex: String = uid.to_string().bytes().map(|b| format!("{b:02x}")).collect();
    format!("AUTH EXTERNAL {hex}\r\n")
}

/// The client's first handshake bytes with its `AUTH EXTERNAL` line naming `uid`; `None` when they are not that line (passed through as they are).
/// `first` holds everything up to and including the first `\r\n` (after an optional leading NUL).
pub fn rewrite_auth(first: &[u8], uid: u32) -> Option<Vec<u8>> {
    let (nul, rest) = match first.first() {
        Some(0) => (&first[..1], &first[1..]),
        _ => (&first[..0], first),
    };
    let text = std::str::from_utf8(rest).ok()?;
    let text = text.strip_suffix("\r\n")?;
    let args = text.strip_prefix("AUTH EXTERNAL")?;
    // `AUTH EXTERNAL` with no argument (the server then asks with DATA): not ours
    if args.trim().is_empty() {
        return None;
    }
    let mut out = nul.to_vec();
    out.extend_from_slice(external_line(uid).as_bytes());
    Some(out)
}

const LIMIT: usize = 256 * 1024;

struct Conn {
    client: UnixStream,
    server: UnixStream,
    bridge: usize,
    /// The handshake line is still being collected (D-Bus bridges only).
    auth: Option<Vec<u8>>,
    to_server: Vec<u8>,
    to_client: Vec<u8>,
    client_eof: bool,
    server_eof: bool,
}

pub struct Relay {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Relay {
    /// Starts the relay thread over `bridges`.
    pub fn spawn(bridges: Vec<Bridge>) -> io::Result<Relay> {
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let thread = std::thread::Builder::new().name("rbnative-bridge".into()).spawn(move || run(bridges, &st))?;
        Ok(Relay { stop, thread: Some(thread) })
    }

    /// Stops the thread and closes every connection (call it before forking: the supervisor's janitor needs a single-threaded process).
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(bridges: Vec<Bridge>, stop: &AtomicBool) {
    let mut conns: Vec<Conn> = vec![];
    let mut buf = vec![0u8; 64 * 1024];
    while !stop.load(Ordering::SeqCst) {
        // poll set: every listener, then for each connection its two sockets
        let mut fds: Vec<libc::pollfd> = vec![];
        for b in &bridges {
            fds.push(libc::pollfd { fd: b.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        for c in &conns {
            let want_c_in = !c.client_eof && c.to_server.len() < LIMIT;
            let want_s_in = !c.server_eof && c.to_client.len() < LIMIT;
            fds.push(libc::pollfd { fd: c.client.as_raw_fd(), events: (if want_c_in { libc::POLLIN } else { 0 }) | (if c.to_client.is_empty() { 0 } else { libc::POLLOUT }), revents: 0 });
            fds.push(libc::pollfd { fd: c.server.as_raw_fd(), events: (if want_s_in { libc::POLLIN } else { 0 }) | (if c.to_server.is_empty() { 0 } else { libc::POLLOUT }), revents: 0 });
        }
        // SAFETY: poll over a valid pollfd array; 100 ms so `stop` is noticed.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
        if n <= 0 {
            continue;
        }
        let nb = bridges.len();
        for (i, b) in bridges.iter().enumerate() {
            if fds[i].revents & libc::POLLIN == 0 {
                continue;
            }
            while let Ok((client, _)) = b.listener.accept() {
                match accept(b, i, client) {
                    Ok(c) => conns.push(c),
                    Err(e) => eprintln!("rbnative: bridge {}: {e}", b.label),
                }
            }
        }
        for (k, c) in conns.iter_mut().enumerate() {
            let (cf, sf) = (fds.get(nb + 2 * k).map(|p| p.revents).unwrap_or(0), fds.get(nb + 2 * k + 1).map(|p| p.revents).unwrap_or(0));
            let b = &bridges[c.bridge];
            // writes first (they free buffer space), then reads
            if cf & libc::POLLOUT != 0 {
                flush(&mut c.client, &mut c.to_client, &mut c.server_eof);
            }
            if sf & libc::POLLOUT != 0 {
                flush(&mut c.server, &mut c.to_server, &mut c.client_eof);
            }
            if cf & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !c.client_eof {
                match c.client.read(&mut buf) {
                    Ok(0) => c.client_eof = true,
                    Ok(m) => from_client(c, b, &buf[..m]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => c.client_eof = true,
                }
            }
            if sf & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !c.server_eof {
                match c.server.read(&mut buf) {
                    Ok(0) => c.server_eof = true,
                    Ok(m) => c.to_client.extend_from_slice(&buf[..m]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => c.server_eof = true,
                }
            }
            // push what can go right away
            if !c.to_server.is_empty() {
                flush(&mut c.server, &mut c.to_server, &mut c.client_eof);
            }
            if !c.to_client.is_empty() {
                flush(&mut c.client, &mut c.to_client, &mut c.server_eof);
            }
        }
        // a side that closed is closed for the other once its data is delivered
        conns.retain_mut(|c| {
            if c.client_eof && c.to_server.is_empty() || c.server_eof && c.to_client.is_empty() {
                let _ = c.client.shutdown(std::net::Shutdown::Both);
                let _ = c.server.shutdown(std::net::Shutdown::Both);
                false
            } else {
                true
            }
        });
    }
}

fn accept(b: &Bridge, idx: usize, client: UnixStream) -> io::Result<Conn> {
    let peer = peer_uid(&client);
    if !peer.is_some_and(|p| b.allowed_peers.contains(&p)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("refused a connection from uid {peer:?}")));
    }
    let server = connect_long(&b.real).map_err(|e| io::Error::new(e.kind(), format!("cannot reach {}: {e}", b.real.display())))?;
    client.set_nonblocking(true)?;
    server.set_nonblocking(true)?;
    Ok(Conn {
        client,
        server,
        bridge: idx,
        auth: (b.kind == Kind::Dbus).then(Vec::new),
        to_server: vec![],
        to_client: vec![],
        client_eof: false,
        server_eof: false,
    })
}

fn from_client(c: &mut Conn, b: &Bridge, data: &[u8]) {
    let Some(pending) = c.auth.as_mut() else {
        c.to_server.extend_from_slice(data);
        return;
    };
    pending.extend_from_slice(data);
    // the first line is complete once `\r\n` is there
    let Some(end) = pending.windows(2).position(|w| w == b"\r\n").map(|p| p + 2) else {
        if pending.len() > 4096 {
            c.client_eof = true;
        }
        return;
    };
    let rest = pending.split_off(end);
    let first = std::mem::take(pending);
    c.auth = None;
    match rewrite_auth(&first, b.real_uid) {
        Some(line) => c.to_server.extend_from_slice(&line),
        None => c.to_server.extend_from_slice(&first),
    }
    c.to_server.extend_from_slice(&rest);
}

/// Writes as much of `pending` as the socket takes; a broken socket drops it and marks the other side's peer finished.
fn flush(s: &mut UnixStream, pending: &mut Vec<u8>, other_eof: &mut bool) {
    while !pending.is_empty() {
        match s.write(pending) {
            Ok(0) => break,
            Ok(n) => {
                pending.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                pending.clear();
                *other_eof = true;
                break;
            }
        }
    }
}

/// A short pause for tests that wait on the relay thread.
#[doc(hidden)]
pub fn settle() {
    std::thread::sleep(Duration::from_millis(150));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_the_external_line_and_nothing_else() {
        let first = b"\0AUTH EXTERNAL 31303030\r\n";
        assert_eq!(rewrite_auth(first, 1000).unwrap(), first.to_vec());
        let out = rewrite_auth(first, 524287).unwrap();
        assert_eq!(out, b"\0AUTH EXTERNAL 353234323837\r\n".to_vec());
        // without the leading NUL (a second connection of the same client library never sends it, a test might)
        assert_eq!(rewrite_auth(b"AUTH EXTERNAL 31303030\r\n", 1).unwrap(), b"AUTH EXTERNAL 31\r\n".to_vec());
        // other mechanisms, a bare AUTH, garbage: not ours
        assert!(rewrite_auth(b"\0AUTH\r\n", 1).is_none());
        assert!(rewrite_auth(b"\0AUTH EXTERNAL\r\n", 1).is_none());
        assert!(rewrite_auth(b"\0AUTH DBUS_COOKIE_SHA1 31\r\n", 1).is_none());
        assert!(rewrite_auth(b"\xff\xfe\r\n", 1).is_none());
    }

    fn tmp(name: &str) -> PathBuf {
        // socket paths must fit sockaddr_un: the runtime dir is short
        let d = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp")).join(format!("rbbr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn me() -> u32 {
        // SAFETY: getuid has no preconditions.
        unsafe { libc::getuid() }
    }

    #[test]
    fn a_dbus_bridge_rewrites_the_first_line_and_relays_the_rest() {
        let d = tmp("dbus");
        let real = d.join("real");
        let server = UnixListener::bind(&real).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut got = vec![];
            let mut b = [0u8; 256];
            // the line, then BEGIN
            while !got.ends_with(b"BEGIN\r\n") {
                let n = s.read(&mut b).unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&b[..n]);
            }
            s.write_all(b"OK 0123456789abcdef\r\n").unwrap();
            tx.send(got).unwrap();
            // and then a big reply the relay must deliver whole
            s.write_all(&vec![7u8; 300_000]).unwrap();
        });
        let listen_path = d.join("bridge");
        let l = listen(&listen_path).unwrap();
        let relay = Relay::spawn(vec![Bridge { listener: l, real, kind: Kind::Dbus, real_uid: 4242, allowed_peers: vec![me()], label: "test".into() }]).unwrap();
        let mut c = UnixStream::connect(&listen_path).unwrap();
        // split across writes: the relay has to collect the line
        c.write_all(b"\0AUTH EXTERNAL 3").unwrap();
        settle();
        c.write_all(b"1303030\r\nBEGIN\r\n").unwrap();
        let mut line = [0u8; 21];
        c.read_exact(&mut line).unwrap();
        assert_eq!(&line, b"OK 0123456789abcdef\r\n");
        let seen = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(seen, b"\0AUTH EXTERNAL 34323432\r\nBEGIN\r\n".to_vec(), "the server saw the user's uid, then BEGIN untouched");
        let mut big = vec![];
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut chunk = vec![0u8; 65536];
        while big.len() < 300_000 {
            let n = c.read(&mut chunk).unwrap();
            assert!(n > 0, "closed early at {}", big.len());
            big.extend_from_slice(&chunk[..n]);
        }
        assert!(big.iter().all(|b| *b == 7));
        t.join().unwrap();
        relay.stop();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_peer_that_is_not_allowed_is_refused() {
        let d = tmp("deny");
        let real = d.join("real");
        let _server = UnixListener::bind(&real).unwrap();
        let listen_path = d.join("bridge");
        let l = listen(&listen_path).unwrap();
        // allowed list does not name us
        let relay = Relay::spawn(vec![Bridge { listener: l, real, kind: Kind::Raw, real_uid: 1, allowed_peers: vec![me().wrapping_add(1)], label: "deny".into() }]).unwrap();
        let mut c = UnixStream::connect(&listen_path).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut b = [0u8; 4];
        // the relay closes at once: EOF (or a reset), never data
        assert!(matches!(c.read(&mut b), Ok(0) | Err(_)));
        relay.stop();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_raw_bridge_passes_bytes_both_ways() {
        let d = tmp("raw");
        let real = d.join("real");
        let server = UnixListener::bind(&real).unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut b = [0u8; 5];
            s.read_exact(&mut b).unwrap();
            s.write_all(&b).unwrap();
        });
        let listen_path = d.join("bridge");
        let l = listen(&listen_path).unwrap();
        let relay = Relay::spawn(vec![Bridge { listener: l, real, kind: Kind::Raw, real_uid: 1, allowed_peers: vec![me()], label: "raw".into() }]).unwrap();
        let mut c = UnixStream::connect(&listen_path).unwrap();
        // a Dbus-looking line is NOT rewritten on a raw bridge
        c.write_all(b"\0AUTH").unwrap();
        let mut b = [0u8; 5];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"\0AUTH");
        t.join().unwrap();
        relay.stop();
        let _ = std::fs::remove_dir_all(&d);
    }
}
