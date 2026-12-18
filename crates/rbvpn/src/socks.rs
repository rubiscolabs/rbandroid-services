//! The rootless gateway: a SOCKS5 server and a DNS forwarder whose upstream sockets leave through the Android VPN's tunnel.
//!
//! When the whole-system routes cannot (or should not) be installed (a laptop, a dev machine, a Rubisco OS without root for the
//! services), a Linux app that supports a proxy can still use the tunnel: it connects to the gateway (a Unix socket, 0600, or a
//! loopback port) and the gateway opens the connection from the process that owns the Android network, with `SO_MARK` selecting the
//! VPN network (`netId | explicit | system permission`), exactly what `Network.bindSocket` does for an Android app. The tunnel's own
//! DNS answers the names (`socks5h` semantics: the proxy resolves).
//!
//! Security: only `CONNECT`; no authentication methods other than "none" because the transport is the authentication (a Unix socket
//! that only the owner can open, checked with `SO_PEERCRED`; or a loopback port the owner opted into); loopback, unspecified and
//! link-local targets are refused (the gateway runs next to services that must not become reachable from other users' apps).

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rbnet::dns::{encode_query, parse_response, DnsTransport, RData, UdpTransport, T_A, T_AAAA};

use crate::plan::Tunnel;
use crate::prober::{connect_marked, network_mark};

pub const SOCKS_VERSION: u8 = 5;
pub const REP_OK: u8 = 0;
pub const REP_FAILURE: u8 = 1;
pub const REP_NOT_ALLOWED: u8 = 2;
pub const REP_NET_UNREACHABLE: u8 = 3;
pub const REP_HOST_UNREACHABLE: u8 = 4;
pub const REP_REFUSED: u8 = 5;
pub const REP_TTL: u8 = 6;
pub const REP_CMD_UNSUPPORTED: u8 = 7;
pub const REP_ATYP_UNSUPPORTED: u8 = 8;

/// Where a connection goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Addr(SocketAddr),
    Name(String, u16),
}

/// Opens the upstream connection (the real one: through the tunnel; tests: a fake).
pub trait Connector: Send + Sync {
    fn connect(&self, target: &Target) -> io::Result<TcpStream>;
}

/// What a refused target looks like to the client.
pub fn target_allowed(a: &IpAddr) -> bool {
    match a {
        IpAddr::V4(v) => !(v.is_loopback() || v.is_unspecified() || v.is_link_local() || v.is_broadcast() || v.is_multicast()),
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return target_allowed(&IpAddr::V4(m));
            }
            !(v.is_loopback() || v.is_unspecified() || v.is_multicast() || (v.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

fn reply_for(e: &io::Error) -> u8 {
    match e.raw_os_error() {
        Some(libc::ECONNREFUSED) => REP_REFUSED,
        Some(libc::ENETUNREACH) => REP_NET_UNREACHABLE,
        Some(libc::EHOSTUNREACH) => REP_HOST_UNREACHABLE,
        Some(libc::ETIMEDOUT) => REP_TTL,
        Some(libc::EACCES) | Some(libc::EPERM) => REP_NOT_ALLOWED,
        _ => match e.kind() {
            io::ErrorKind::TimedOut => REP_TTL,
            io::ErrorKind::ConnectionRefused => REP_REFUSED,
            _ => REP_FAILURE,
        },
    }
}

/// The `BND.ADDR`/`BND.PORT` part of a reply.
fn bound(a: Option<SocketAddr>) -> Vec<u8> {
    match a {
        Some(SocketAddr::V4(v)) => {
            let mut b = vec![1];
            b.extend_from_slice(&v.ip().octets());
            b.extend_from_slice(&v.port().to_be_bytes());
            b
        }
        Some(SocketAddr::V6(v)) => {
            let mut b = vec![4];
            b.extend_from_slice(&v.ip().octets());
            b.extend_from_slice(&v.port().to_be_bytes());
            b
        }
        None => vec![1, 0, 0, 0, 0, 0, 0],
    }
}

fn reply(s: &mut impl Write, rep: u8, bnd: Option<SocketAddr>) -> io::Result<()> {
    let mut m = vec![SOCKS_VERSION, rep, 0];
    m.extend(bound(bnd));
    s.write_all(&m)
}

/// The SOCKS5 server side of one client, up to the established upstream connection (`Ok(Some)`), or a refusal (`Ok(None)`: the error
/// reply was sent). Protocol only: the data relay is [`relay`].
pub fn handshake<S: Read + Write>(s: &mut S, conn: &dyn Connector) -> io::Result<Option<TcpStream>> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h)?;
    if h[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not SOCKS5"));
    }
    let mut methods = vec![0u8; h[1] as usize];
    s.read_exact(&mut methods)?;
    if !methods.contains(&0) {
        s.write_all(&[SOCKS_VERSION, 0xff])?;
        return Ok(None);
    }
    s.write_all(&[SOCKS_VERSION, 0])?;
    let mut r = [0u8; 4];
    s.read_exact(&mut r)?;
    if r[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad request version"));
    }
    let target = match r[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a)?;
            let mut p = [0u8; 2];
            s.read_exact(&mut p)?;
            Target::Addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(a)), u16::from_be_bytes(p)))
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a)?;
            let mut p = [0u8; 2];
            s.read_exact(&mut p)?;
            Target::Addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(a)), u16::from_be_bytes(p)))
        }
        3 => {
            let mut l = [0u8; 1];
            s.read_exact(&mut l)?;
            let mut n = vec![0u8; l[0] as usize];
            s.read_exact(&mut n)?;
            let mut p = [0u8; 2];
            s.read_exact(&mut p)?;
            match String::from_utf8(n) {
                Ok(name) if !name.is_empty() => Target::Name(name, u16::from_be_bytes(p)),
                _ => {
                    reply(s, REP_FAILURE, None)?;
                    return Ok(None);
                }
            }
        }
        _ => {
            reply(s, REP_ATYP_UNSUPPORTED, None)?;
            return Ok(None);
        }
    };
    if r[1] != 1 {
        // BIND and UDP ASSOCIATE are not offered
        reply(s, REP_CMD_UNSUPPORTED, None)?;
        return Ok(None);
    }
    if let Target::Addr(a) = &target {
        if !target_allowed(&a.ip()) {
            reply(s, REP_NOT_ALLOWED, None)?;
            return Ok(None);
        }
    }
    match conn.connect(&target) {
        Ok(up) => {
            reply(s, REP_OK, up.local_addr().ok())?;
            Ok(Some(up))
        }
        Err(e) => {
            reply(s, reply_for(&e), None)?;
            Ok(None)
        }
    }
}

/// Copies both ways until either side closes.
pub fn relay(client: &mut (impl Read + Write + Send), up: TcpStream, mut copy_back: impl Write + Send + 'static) -> io::Result<()> {
    let mut up_r = up.try_clone()?;
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match up_r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if copy_back.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = up_r.shutdown(std::net::Shutdown::Both);
    });
    let mut up_w = up;
    let mut buf = [0u8; 16 * 1024];
    loop {
        match client.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if up_w.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = up_w.shutdown(std::net::Shutdown::Both);
    let _ = t.join();
    Ok(())
}

// ---------------------------------------------------------------------------------------------- the tunnel connector

/// Connects through the tunnel: names are resolved by the tunnel's DNS (sockets marked for the VPN network), connections carry the
/// VPN network's mark.
pub struct TunnelConnector {
    pub mark: u32,
    pub dns: Vec<IpAddr>,
    pub connect_timeout: Duration,
    /// The DNS servers' port (53; tests use another).
    pub dns_port: u16,
    transport: UdpTransport,
}

impl TunnelConnector {
    pub fn new(t: &Tunnel) -> TunnelConnector {
        TunnelConnector { mark: network_mark(t.net_id), dns: t.dns.clone(), connect_timeout: Duration::from_secs(10), dns_port: 53, transport: UdpTransport::default() }
    }

    /// A and AAAA of `name` through the tunnel's DNS (IPv4 first).
    pub fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        let mut out = Vec::new();
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no DNS server in the tunnel");
        for qtype in [T_A, T_AAAA] {
            let q = encode_query(0x5a5a ^ qtype, name, qtype).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad name"))?;
            for s in &self.dns {
                match self.transport.exchange(SocketAddr::new(*s, self.dns_port), &q, self.mark) {
                    Ok(raw) => match parse_response(&raw) {
                        Ok(r) => {
                            for a in r.answers {
                                match a.data {
                                    RData::A(v) => out.push(IpAddr::V4(v)),
                                    RData::Aaaa(v) => out.push(IpAddr::V6(v)),
                                    _ => {}
                                }
                            }
                            break;
                        }
                        Err(_) => last = io::Error::new(io::ErrorKind::InvalidData, "bad DNS answer"),
                    },
                    Err(e) => last = e,
                }
            }
        }
        if out.is_empty() { Err(last) } else { Ok(out) }
    }
}

impl Connector for TunnelConnector {
    fn connect(&self, target: &Target) -> io::Result<TcpStream> {
        let addrs: Vec<SocketAddr> = match target {
            Target::Addr(a) => vec![*a],
            Target::Name(n, port) => {
                if let Ok(ip) = n.parse::<IpAddr>() {
                    vec![SocketAddr::new(ip, *port)]
                } else {
                    self.resolve(n)?.into_iter().filter(target_allowed_ip).map(|ip| SocketAddr::new(ip, *port)).collect()
                }
            }
        };
        if addrs.is_empty() {
            return Err(io::Error::from_raw_os_error(libc::EHOSTUNREACH));
        }
        let mut last = io::Error::from_raw_os_error(libc::EHOSTUNREACH);
        for a in addrs {
            if !target_allowed(&a.ip()) {
                last = io::Error::from_raw_os_error(libc::EACCES);
                continue;
            }
            match connect_marked(a, self.mark, self.connect_timeout) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

fn target_allowed_ip(a: &IpAddr) -> bool {
    target_allowed(a)
}

// ---------------------------------------------------------------------------------------------- DNS forwarder

/// A UDP DNS forwarder: every datagram goes to the tunnel's DNS servers from a marked socket, the answer goes back.
pub fn serve_dns(sock: UdpSocket, t: &Tunnel, port: u16, stop: Arc<AtomicBool>) {
    let transport = Arc::new(UdpTransport::default());
    let servers = t.dns.clone();
    let mark = network_mark(t.net_id);
    let busy = Arc::new(AtomicUsize::new(0));
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buf = vec![0u8; 4096];
    while !stop.load(Ordering::SeqCst) {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        if n < 12 || busy.load(Ordering::SeqCst) >= 64 {
            continue;
        }
        let q = buf[..n].to_vec();
        let (tr, sv, out, b) = (transport.clone(), servers.clone(), sock.try_clone().unwrap(), busy.clone());
        b.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            for s in sv {
                if let Ok(ans) = tr.exchange(SocketAddr::new(s, port), &q, mark) {
                    let _ = out.send_to(&ans, from);
                    break;
                }
            }
            b.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

// ---------------------------------------------------------------------------------------------- the gateway

/// Where the SOCKS5 server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listen {
    /// A Unix socket (mode 0600, only `allowed_uid` may connect).
    Unix(PathBuf),
    /// A loopback TCP port: every local user can connect to it (the owner opted in with `--allow-loopback`).
    Loopback(SocketAddr),
}

#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub socks: Listen,
    /// A loopback UDP port for the DNS forwarder (`None`: none).
    pub dns: Option<SocketAddr>,
    /// The uid that may use a Unix socket gateway (default: the uid of this process).
    pub allowed_uid: Option<u32>,
    /// The tunnel's DNS port (53).
    pub dns_port: u16,
}

/// A running gateway (SOCKS5 + DNS forwarder) for one tunnel. Dropping it stops the listeners.
pub struct Gateway {
    stop: Arc<AtomicBool>,
    pub socks: Listen,
    pub dns: Option<SocketAddr>,
    threads: Vec<std::thread::JoinHandle<()>>,
    path: Option<PathBuf>,
}

fn peer_uid(fd: i32) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED fills a `ucred` of `len` bytes.
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    if r == 0 { Some(cred.uid) } else { None }
}

impl Gateway {
    /// Starts the gateway with a custom connector (tests) or the tunnel's.
    pub fn start_with(cfg: &GatewayConfig, conn: Arc<dyn Connector>, tunnel: Option<&Tunnel>) -> io::Result<Gateway> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut path = None;
        let mut socks = cfg.socks.clone();
        match &cfg.socks {
            Listen::Unix(p) => {
                let _ = std::fs::remove_file(p);
                let l = UnixListener::bind(p)?;
                // 0600 BEFORE anybody can connect: the bind created it with the umask's mode, so tighten at once and rely on SO_PEERCRED too
                std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
                l.set_nonblocking(true)?;
                path = Some(p.clone());
                // SAFETY: getuid never fails.
                let uid = cfg.allowed_uid.unwrap_or_else(|| unsafe { libc::getuid() });
                let (st, c) = (stop.clone(), conn.clone());
                threads.push(std::thread::spawn(move || {
                    while !st.load(Ordering::SeqCst) {
                        match l.accept() {
                            Ok((s, _)) => {
                                if peer_uid(s.as_raw_fd()) != Some(uid) {
                                    continue; // dropped: not the owner
                                }
                                let c = c.clone();
                                std::thread::spawn(move || serve_unix(s, c));
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
                            Err(_) => break,
                        }
                    }
                }));
            }
            Listen::Loopback(a) => {
                if !a.ip().is_loopback() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "the TCP gateway only listens on loopback"));
                }
                let l = TcpListener::bind(a)?;
                socks = Listen::Loopback(l.local_addr()?);
                l.set_nonblocking(true)?;
                let (st, c) = (stop.clone(), conn.clone());
                threads.push(std::thread::spawn(move || {
                    while !st.load(Ordering::SeqCst) {
                        match l.accept() {
                            Ok((s, _)) => {
                                let _ = s.set_nonblocking(false);
                                let c = c.clone();
                                std::thread::spawn(move || serve_tcp(s, c));
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
                            Err(_) => break,
                        }
                    }
                }));
            }
        }
        let mut dns_addr = None;
        if let (Some(a), Some(t)) = (cfg.dns, tunnel) {
            if !a.ip().is_loopback() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "the DNS gateway only listens on loopback"));
            }
            let s = UdpSocket::bind(a)?;
            dns_addr = Some(s.local_addr()?);
            let (st, t) = (stop.clone(), t.clone());
            let port = cfg.dns_port;
            threads.push(std::thread::spawn(move || serve_dns(s, &t, port, st)));
        }
        Ok(Gateway { stop, socks, dns: dns_addr, threads, path })
    }

    /// Starts the gateway for a tunnel: connections leave through it.
    pub fn start(cfg: &GatewayConfig, tunnel: &Tunnel) -> io::Result<Gateway> {
        let mut c = TunnelConnector::new(tunnel);
        c.dns_port = cfg.dns_port;
        Gateway::start_with(cfg, Arc::new(c), Some(tunnel))
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_unix(mut s: UnixStream, c: Arc<dyn Connector>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(Some(up)) = handshake(&mut s, &*c) else { return };
    let _ = s.set_read_timeout(None);
    let Ok(back) = s.try_clone() else { return };
    let _ = relay(&mut s, up, back);
}

fn serve_tcp(mut s: TcpStream, c: Arc<dyn Connector>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(Some(up)) = handshake(&mut s, &*c) else { return };
    let _ = s.set_read_timeout(None);
    let Ok(back) = s.try_clone() else { return };
    let _ = relay(&mut s, up, back);
}
