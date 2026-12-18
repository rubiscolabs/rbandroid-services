//! "Does the tunnel carry traffic?": the probe the host side runs before it routes anything into a tunnel (and while it does).

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

use rbnet::consts::*;

use crate::plan::Tunnel;

pub trait Prober: Send {
    /// One probe through the tunnel: `true` = something came back.
    fn probe(&mut self, t: &Tunnel) -> bool;
}

/// The fwmark of a socket that explicitly selects the VPN network (what `Network.bindSocket` does through fwmarkd): the network id,
/// the explicit bit and the system permission. The ip rules of netd send such a socket into the VPN's table.
pub fn network_mark(net_id: i32) -> u32 {
    (net_id as u32 & FWMARK_NET_ID_MASK) | FWMARK_EXPLICIT | (PERMISSION_SYSTEM << FWMARK_PERMISSION_SHIFT)
}

pub fn set_mark(fd: i32, mark: u32) -> std::io::Result<()> {
    // SAFETY: plain setsockopt on a socket we own; the value is a u32 as SO_MARK expects.
    let r = unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_MARK, &mark as *const u32 as *const libc::c_void, 4) };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// The real prober: a DNS query for `a.root-servers.net` (UDP) to the tunnel's first DNS server, from a socket marked for the VPN
/// network; any well-formed answer counts. When the VPN has no DNS server, a TCP connect to `1.1.1.1:443`.
pub struct SystemProber {
    pub timeout: Duration,
}

impl Default for SystemProber {
    fn default() -> Self {
        SystemProber { timeout: Duration::from_secs(2) }
    }
}

/// A minimal DNS query (id 0x7a11, RD, one question) for `name`, type A.
pub fn dns_query(name: &str) -> Vec<u8> {
    let mut q = vec![0x7a, 0x11, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

impl Prober for SystemProber {
    fn probe(&mut self, t: &Tunnel) -> bool {
        let mark = network_mark(t.net_id);
        if let Some(dns) = t.dns.first() {
            let bind: SocketAddr = if dns.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
            let Ok(s) = UdpSocket::bind(bind) else { return false };
            if set_mark(s.as_raw_fd(), mark).is_err() {
                return false;
            }
            let _ = s.set_read_timeout(Some(self.timeout));
            if s.send_to(&dns_query("a.root-servers.net"), SocketAddr::new(*dns, 53)).is_err() {
                return false;
            }
            let mut b = [0u8; 512];
            return matches!(s.recv_from(&mut b), Ok((n, _)) if n >= 12 && b[0] == 0x7a && b[1] == 0x11);
        }
        let target = SocketAddr::new(IpAddr::from([1, 1, 1, 1]), 443);
        match connect_marked(target, mark, self.timeout) {
            Ok(mut s) => {
                let _ = s.set_read_timeout(Some(Duration::from_millis(1)));
                let _ = s.write(&[]);
                let _ = s.read(&mut [0u8; 1]);
                true
            }
            Err(_) => false,
        }
    }
}

/// A TCP connect with `SO_MARK` set before the SYN, bounded by `timeout`.
pub fn connect_marked(addr: SocketAddr, mark: u32, timeout: Duration) -> std::io::Result<TcpStream> {
    use std::os::fd::FromRawFd;
    let fam = if addr.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 };
    // SAFETY: socket(2); the fd is wrapped in an owning TcpStream at once.
    let fd = unsafe { libc::socket(fam, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly created, valid, owned socket.
    let s = unsafe { TcpStream::from_raw_fd(fd) };
    if mark != 0 {
        set_mark(fd, mark)?;
    }
    let (sa, len) = sockaddr(addr);
    // SAFETY: `sa` is a valid sockaddr of `len` bytes.
    let r = unsafe { libc::connect(fd, &sa as *const _ as *const libc::sockaddr, len) };
    if r < 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(e);
        }
        let mut p = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(&mut p, 1, timeout.as_millis().min(i32::MAX as u128) as i32) };
        if n == 0 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut err: libc::c_int = 0;
        let mut l = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: SO_ERROR reads an int.
        unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, &mut err as *mut _ as *mut libc::c_void, &mut l) };
        if err != 0 {
            return Err(std::io::Error::from_raw_os_error(err));
        }
    }
    s.set_nonblocking(false)?;
    Ok(s)
}

fn sockaddr(a: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: sockaddr_storage is plain data; zero is valid.
    let mut st: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match a {
        SocketAddr::V4(v) => {
            let p = &mut st as *mut _ as *mut libc::sockaddr_in;
            // SAFETY: sockaddr_storage is large and aligned enough for sockaddr_in.
            unsafe {
                (*p).sin_family = libc::AF_INET as u16;
                (*p).sin_port = v.port().to_be();
                (*p).sin_addr = libc::in_addr { s_addr: u32::from_ne_bytes(v.ip().octets()) };
            }
            (st, std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t)
        }
        SocketAddr::V6(v) => {
            let p = &mut st as *mut _ as *mut libc::sockaddr_in6;
            // SAFETY: as above for sockaddr_in6.
            unsafe {
                (*p).sin6_family = libc::AF_INET6 as u16;
                (*p).sin6_port = v.port().to_be();
                (*p).sin6_addr = libc::in6_addr { s6_addr: v.ip().octets() };
                (*p).sin6_scope_id = v.scope_id();
            }
            (st, std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t)
        }
    }
}

/// A prober that answers from a script (tests): `true`/`false` per call, then `default`.
pub struct ScriptedProber {
    pub script: std::collections::VecDeque<bool>,
    pub default: bool,
    pub calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ScriptedProber {
    pub fn always(v: bool) -> ScriptedProber {
        ScriptedProber { script: Default::default(), default: v, calls: Default::default() }
    }
}

impl Prober for ScriptedProber {
    fn probe(&mut self, _t: &Tunnel) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.script.pop_front().unwrap_or(self.default)
    }
}

/// A prober whose answer a test flips from outside.
#[derive(Clone, Default)]
pub struct FlagProber(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

impl FlagProber {
    pub fn new(v: bool) -> FlagProber {
        FlagProber(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(v)))
    }
    pub fn set(&self, v: bool) {
        self.0.store(v, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Prober for FlagProber {
    fn probe(&mut self, _t: &Tunnel) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}
