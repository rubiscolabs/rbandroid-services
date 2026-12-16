//! A small stub resolver: DNS wire format, `getaddrinfo`/`gethostbyname`/`gethostbyaddr`/`res_nsend`
//! semantics on top of a [`DnsTransport`]. This is what `rbnetd`'s `dnsproxyd` calls (the Android
//! resolver module `libnetd_resolv.so` does the same job: caching, DoT, DNS64 and statistics are not
//! implemented, see `docs/core/rbnet.md`).

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

// ---- bionic <netdb.h> error codes (index into ai_errlist, getaddrinfo.c:253) ----
pub const EAI_ADDRFAMILY: i32 = 1;
pub const EAI_AGAIN: i32 = 2;
pub const EAI_BADFLAGS: i32 = 3;
pub const EAI_FAIL: i32 = 4;
pub const EAI_FAMILY: i32 = 5;
pub const EAI_MEMORY: i32 = 6;
pub const EAI_NODATA: i32 = 7;
pub const EAI_NONAME: i32 = 8;
pub const EAI_SERVICE: i32 = 9;
pub const EAI_SOCKTYPE: i32 = 10;
pub const EAI_SYSTEM: i32 = 11;
pub const EAI_BADHINTS: i32 = 12;
pub const EAI_PROTOCOL: i32 = 13;
pub const EAI_OVERFLOW: i32 = 14;

pub const AF_UNSPEC: i32 = 0;
pub const AF_INET: i32 = 2;
pub const AF_INET6: i32 = 10;
pub const AI_PASSIVE: i32 = 1;
pub const AI_CANONNAME: i32 = 2;
pub const AI_NUMERICHOST: i32 = 4;
pub const AI_NUMERICSERV: i32 = 0x1000;
pub const SOCK_STREAM: i32 = 1;
pub const SOCK_DGRAM: i32 = 2;
pub const SOCK_RAW: i32 = 3;
pub const IPPROTO_TCP: i32 = 6;
pub const IPPROTO_UDP: i32 = 17;

pub const T_A: u16 = 1;
pub const T_CNAME: u16 = 5;
pub const T_PTR: u16 = 12;
pub const T_AAAA: u16 = 28;
pub const RCODE_NOERROR: u8 = 0;
pub const RCODE_NXDOMAIN: u8 = 3;

/// DNS errors of the wire codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsError {
    Truncated,
    BadName,
    BadLabel,
    Loop,
}

/// Encode a query (`RD` set, one question, class IN).
pub fn encode_query(id: u16, name: &str, qtype: u16) -> Result<Vec<u8>, DnsError> {
    let mut b = Vec::with_capacity(32 + name.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    encode_name(&mut b, name)?;
    b.extend_from_slice(&qtype.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    Ok(b)
}

fn encode_name(b: &mut Vec<u8>, name: &str) -> Result<(), DnsError> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.len() > 253 {
        return Err(DnsError::BadName);
    }
    if !name.is_empty() {
        for l in name.split('.') {
            if l.is_empty() || l.len() > 63 {
                return Err(DnsError::BadLabel);
            }
            b.push(l.len() as u8);
            b.extend_from_slice(l.as_bytes());
        }
    }
    b.push(0);
    Ok(())
}

/// Decode a possibly compressed name at `pos`; returns the name and the position after it.
pub fn decode_name(msg: &[u8], mut pos: usize) -> Result<(String, usize), DnsError> {
    let mut out = String::new();
    let mut end: Option<usize> = None;
    let mut hops = 0;
    loop {
        let len = *msg.get(pos).ok_or(DnsError::Truncated)? as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xc0 == 0xc0 {
            let lo = *msg.get(pos + 1).ok_or(DnsError::Truncated)? as usize;
            if end.is_none() {
                end = Some(pos + 2);
            }
            hops += 1;
            if hops > 16 {
                return Err(DnsError::Loop);
            }
            pos = ((len & 0x3f) << 8) | lo;
            continue;
        }
        if len > 63 {
            return Err(DnsError::BadLabel);
        }
        let l = msg.get(pos + 1..pos + 1 + len).ok_or(DnsError::Truncated)?;
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(l));
        pos += 1 + len;
    }
    Ok((out, end.unwrap_or(pos)))
}

/// A parsed resource record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rr {
    pub name: String,
    pub rtype: u16,
    pub ttl: u32,
    pub data: RData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Name(String),
    Other(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub id: u16,
    pub rcode: u8,
    pub truncated: bool,
    pub answers: Vec<Rr>,
}

pub fn parse_response(msg: &[u8]) -> Result<Response, DnsError> {
    if msg.len() < 12 {
        return Err(DnsError::Truncated);
    }
    let id = u16::from_be_bytes([msg[0], msg[1]]);
    let flags = u16::from_be_bytes([msg[2], msg[3]]);
    let qd = u16::from_be_bytes([msg[4], msg[5]]) as usize;
    let an = u16::from_be_bytes([msg[6], msg[7]]) as usize;
    let mut pos = 12;
    for _ in 0..qd {
        let (_, p) = decode_name(msg, pos)?;
        pos = p + 4;
    }
    let mut answers = Vec::new();
    for _ in 0..an {
        let (name, p) = decode_name(msg, pos)?;
        let h = msg.get(p..p + 10).ok_or(DnsError::Truncated)?;
        let rtype = u16::from_be_bytes([h[0], h[1]]);
        let ttl = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        let rdlen = u16::from_be_bytes([h[8], h[9]]) as usize;
        let rd = msg.get(p + 10..p + 10 + rdlen).ok_or(DnsError::Truncated)?;
        let data = match rtype {
            T_A if rdlen == 4 => RData::A(Ipv4Addr::new(rd[0], rd[1], rd[2], rd[3])),
            T_AAAA if rdlen == 16 => RData::Aaaa(Ipv6Addr::from(<[u8; 16]>::try_from(rd).unwrap())),
            T_CNAME | T_PTR => RData::Name(decode_name(msg, p + 10)?.0),
            _ => RData::Other(rd.to_vec()),
        };
        answers.push(Rr { name, rtype, ttl, data });
        pos = p + 10 + rdlen;
    }
    Ok(Response { id, rcode: (flags & 0xf) as u8, truncated: flags & 0x0200 != 0, answers })
}

/// The reverse-lookup name of an address (`4.3.2.1.in-addr.arpa`, nibbles `.ip6.arpa`).
pub fn reverse_name(a: IpAddr) -> String {
    match a {
        IpAddr::V4(v) => {
            let o = v.octets();
            format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
        }
        IpAddr::V6(v) => {
            let mut s = String::new();
            for b in v.octets().iter().rev() {
                s.push_str(&format!("{:x}.{:x}.", b & 0xf, b >> 4));
            }
            s + "ip6.arpa"
        }
    }
}

// ---------------------------------------------------------------- transport

/// How a DNS message gets to a server (UDP with TCP fallback in the real one).
pub trait DnsTransport {
    /// Send `query` to `server` and return the raw response.
    fn exchange(&self, server: SocketAddr, query: &[u8], mark: u32) -> io::Result<Vec<u8>>;
}

fn set_mark(fd: i32, mark: u32) {
    if mark != 0 {
        // SAFETY: setsockopt with a u32 value on an open socket fd; failure (no CAP_NET_ADMIN) is
        // ignored on purpose: the query then simply follows the default routing.
        unsafe {
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_MARK, &mark as *const u32 as *const libc::c_void, 4);
        }
    }
}

/// UDP, retrying over TCP when the answer is truncated; sockets carry `SO_MARK = mark`.
pub struct UdpTransport {
    pub timeout: Duration,
}

impl Default for UdpTransport {
    fn default() -> Self {
        UdpTransport { timeout: Duration::from_millis(2000) }
    }
}

impl DnsTransport for UdpTransport {
    fn exchange(&self, server: SocketAddr, query: &[u8], mark: u32) -> io::Result<Vec<u8>> {
        let bind: SocketAddr = if server.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
        let s = UdpSocket::bind(bind)?;
        set_mark(s.as_raw_fd(), mark);
        s.set_read_timeout(Some(self.timeout))?;
        s.connect(server)?;
        s.send(query)?;
        let mut buf = vec![0u8; 4096];
        loop {
            let n = s.recv(&mut buf)?;
            if n >= 2 && buf[..2] == query[..2] {
                buf.truncate(n);
                break;
            }
        }
        if buf.len() >= 4 && buf[2] & 0x02 != 0 {
            // TC: retry over TCP.
            let mut t = TcpStream::connect_timeout(&server, self.timeout)?;
            set_mark(t.as_raw_fd(), mark);
            t.set_read_timeout(Some(self.timeout))?;
            t.write_all(&(query.len() as u16).to_be_bytes())?;
            t.write_all(query)?;
            let mut l = [0u8; 2];
            t.read_exact(&mut l)?;
            let mut r = vec![0u8; u16::from_be_bytes(l) as usize];
            t.read_exact(&mut r)?;
            return Ok(r);
        }
        Ok(buf)
    }
}

// ---------------------------------------------------------------- resolver

/// One `addrinfo` of the answer (`ai_addr` is the raw native `sockaddr`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddrInfo {
    pub flags: i32,
    pub family: i32,
    pub socktype: i32,
    pub protocol: i32,
    pub addr: Vec<u8>,
    pub canonname: Option<String>,
}

/// A `hostent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnt {
    pub name: String,
    pub aliases: Vec<String>,
    pub addrtype: i32,
    pub length: i32,
    pub addrs: Vec<IpAddr>,
}

/// `struct addrinfo` hints (-1 = no hints).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hints {
    pub flags: i32,
    pub family: i32,
    pub socktype: i32,
    pub protocol: i32,
}

impl Hints {
    pub const NONE: Hints = Hints { flags: 0, family: AF_UNSPEC, socktype: 0, protocol: 0 };
}

/// What a resolver needs to know about the network a query is for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DnsContext {
    pub net_id: u32,
    pub servers: Vec<IpAddr>,
    pub domains: Vec<String>,
    /// `SO_MARK` of the query sockets (`netId | explicit | permission`).
    pub mark: u32,
}

/// The Resolver interface `dnsproxyd` serves.
pub trait Resolver {
    fn getaddrinfo(&self, ctx: &DnsContext, host: Option<&str>, service: Option<&str>, hints: Hints) -> Result<Vec<AddrInfo>, i32>;
    fn gethostbyname(&self, ctx: &DnsContext, name: &str, af: i32) -> Result<HostEnt, i32>;
    fn gethostbyaddr(&self, ctx: &DnsContext, addr: IpAddr) -> Result<HostEnt, i32>;
    /// `res_nsend`: returns `(rcode, answer)` or `-errno`.
    fn res_nsend(&self, ctx: &DnsContext, msg: &[u8]) -> Result<(i32, Vec<u8>), i32>;
}

/// The built-in stub resolver.
pub struct StubResolver<T: DnsTransport> {
    pub transport: T,
    pub port: u16,
    /// `ndots`: names with fewer dots try the search domains first.
    pub ndots: usize,
    next_id: std::sync::atomic::AtomicU16,
}

impl<T: DnsTransport> StubResolver<T> {
    pub fn new(transport: T) -> StubResolver<T> {
        StubResolver { transport, port: 53, ndots: 1, next_id: std::sync::atomic::AtomicU16::new(0x1234) }
    }

    fn id(&self) -> u16 {
        self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Ask the servers in order; the first usable response wins.
    fn query_one(&self, ctx: &DnsContext, name: &str, qtype: u16) -> Result<Response, i32> {
        let q = encode_query(self.id(), name, qtype).map_err(|_| EAI_NONAME)?;
        let mut last_err = EAI_AGAIN;
        for s in &ctx.servers {
            match self.transport.exchange(SocketAddr::new(*s, self.port), &q, ctx.mark) {
                Ok(raw) => match parse_response(&raw) {
                    Ok(r) => return Ok(r),
                    Err(_) => last_err = EAI_FAIL,
                },
                Err(_) => last_err = EAI_AGAIN,
            }
        }
        Err(last_err)
    }

    /// The names to try for `name` (search list rules of `res_nsearch`).
    fn candidates(&self, ctx: &DnsContext, name: &str) -> Vec<String> {
        if name.ends_with('.') {
            return vec![name.trim_end_matches('.').to_string()];
        }
        let dots = name.matches('.').count();
        let mut v = Vec::new();
        let searched: Vec<String> = ctx.domains.iter().map(|d| format!("{name}.{}", d.trim_matches('.'))).collect();
        if dots >= self.ndots {
            v.push(name.to_string());
            v.extend(searched);
        } else {
            v.extend(searched);
            v.push(name.to_string());
        }
        v
    }

    /// Resolve `qtype` for `name` along the candidates; follows the CNAME chain in the answer.
    /// `Ok((canonical name, aliases, addresses))`; `Err(EAI_*)`.
    fn lookup(&self, ctx: &DnsContext, name: &str, qtype: u16) -> Result<(String, Vec<String>, Vec<IpAddr>), i32> {
        let mut result_err = EAI_NONAME;
        for cand in self.candidates(ctx, name) {
            let r = match self.query_one(ctx, &cand, qtype) {
                Ok(r) => r,
                Err(e) => {
                    result_err = e;
                    continue;
                }
            };
            match r.rcode {
                RCODE_NOERROR => {}
                RCODE_NXDOMAIN => {
                    result_err = EAI_NONAME;
                    continue;
                }
                _ => {
                    result_err = EAI_FAIL;
                    continue;
                }
            }
            let mut canon = cand.clone();
            let mut aliases = Vec::new();
            let mut addrs = Vec::new();
            // Follow CNAMEs (answers are usually in chain order, but accept any order).
            for _ in 0..8 {
                let next = r.answers.iter().find_map(|a| match &a.data {
                    RData::Name(t) if a.rtype == T_CNAME && a.name.eq_ignore_ascii_case(&canon) => Some(t.clone()),
                    _ => None,
                });
                match next {
                    Some(t) => {
                        aliases.push(canon.clone());
                        canon = t;
                    }
                    None => break,
                }
            }
            for a in &r.answers {
                if !a.name.eq_ignore_ascii_case(&canon) {
                    continue;
                }
                match (&a.data, qtype) {
                    (RData::A(v), T_A) => addrs.push(IpAddr::V4(*v)),
                    (RData::Aaaa(v), T_AAAA) => addrs.push(IpAddr::V6(*v)),
                    _ => {}
                }
            }
            if addrs.is_empty() {
                result_err = EAI_NODATA;
                continue;
            }
            if aliases.is_empty() {
                canon = cand;
            }
            return Ok((canon, aliases, addrs));
        }
        Err(result_err)
    }
}

/// `NetdClient`'s `/etc/services` subset (what `getaddrinfo(.., "http", ..)` needs).
pub fn service_port(name: &str, socktype: i32) -> Option<u16> {
    let _ = socktype;
    Some(match name {
        "ftp" => 21,
        "ssh" => 22,
        "telnet" => 23,
        "smtp" => 25,
        "domain" => 53,
        "http" => 80,
        "pop3" => 110,
        "ntp" => 123,
        "imap" => 143,
        "https" => 443,
        "imaps" => 993,
        "pop3s" => 995,
        _ => return None,
    })
}

/// `struct sockaddr_in` / `sockaddr_in6` as native bytes (little-endian family, big-endian port).
pub fn sockaddr_bytes(a: IpAddr, port: u16) -> Vec<u8> {
    match a {
        IpAddr::V4(v) => {
            let mut b = vec![0u8; 16];
            b[0..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
            b[2..4].copy_from_slice(&port.to_be_bytes());
            b[4..8].copy_from_slice(&v.octets());
            b
        }
        IpAddr::V6(v) => {
            let mut b = vec![0u8; 28];
            b[0..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
            b[2..4].copy_from_slice(&port.to_be_bytes());
            b[8..24].copy_from_slice(&v.octets());
            b
        }
    }
}

/// The `explore` table of bionic's getaddrinfo: (socktype, protocol) pairs to answer with.
fn socktypes(h: &Hints) -> Result<Vec<(i32, i32)>, i32> {
    let all = [(SOCK_STREAM, IPPROTO_TCP), (SOCK_DGRAM, IPPROTO_UDP), (SOCK_RAW, 0)];
    match h.socktype {
        0 => {
            if h.protocol == 0 {
                Ok(all.to_vec())
            } else {
                Ok(all.iter().cloned().filter(|(_, p)| *p == h.protocol).collect::<Vec<_>>()).and_then(|v: Vec<(i32, i32)>| if v.is_empty() { Err(EAI_BADHINTS) } else { Ok(v) })
            }
        }
        SOCK_STREAM => match h.protocol {
            0 | IPPROTO_TCP => Ok(vec![(SOCK_STREAM, IPPROTO_TCP)]),
            _ => Err(EAI_BADHINTS),
        },
        SOCK_DGRAM => match h.protocol {
            0 | IPPROTO_UDP => Ok(vec![(SOCK_DGRAM, IPPROTO_UDP)]),
            _ => Err(EAI_BADHINTS),
        },
        SOCK_RAW => Ok(vec![(SOCK_RAW, h.protocol)]),
        _ => Err(EAI_SOCKTYPE),
    }
}

impl<T: DnsTransport> Resolver for StubResolver<T> {
    fn getaddrinfo(&self, ctx: &DnsContext, host: Option<&str>, service: Option<&str>, hints: Hints) -> Result<Vec<AddrInfo>, i32> {
        if hints.flags & !(AI_PASSIVE | AI_CANONNAME | AI_NUMERICHOST | AI_NUMERICSERV | 0x8 | 0x400 | 0x800 | 0x20 | 0x40) != 0 {
            return Err(EAI_BADFLAGS);
        }
        if !matches!(hints.family, AF_UNSPEC | AF_INET | AF_INET6) {
            return Err(EAI_FAMILY);
        }
        if host.is_none() && service.is_none() {
            return Err(EAI_NONAME);
        }
        let socks = socktypes(&hints)?;
        let port = match service {
            None => 0u16,
            Some(s) => match s.parse::<u16>() {
                Ok(p) => p,
                Err(_) => {
                    if hints.flags & AI_NUMERICSERV != 0 {
                        return Err(EAI_NONAME);
                    }
                    service_port(s, hints.socktype).ok_or(EAI_SERVICE)?
                }
            },
        };
        let mut addrs: Vec<IpAddr> = Vec::new();
        let mut canon: Option<String> = None;
        match host {
            None => {
                // passive => wildcard, otherwise loopback.
                let (v4, v6): (IpAddr, IpAddr) = if hints.flags & AI_PASSIVE != 0 {
                    (Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into())
                } else {
                    (Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into())
                };
                if hints.family != AF_INET { addrs.push(v6); }
                if hints.family != AF_INET6 { addrs.push(v4); }
            }
            Some(h) => {
                if let Ok(a) = h.parse::<IpAddr>() {
                    if (a.is_ipv4() && hints.family == AF_INET6) || (a.is_ipv6() && hints.family == AF_INET) {
                        return Err(EAI_ADDRFAMILY);
                    }
                    addrs.push(a);
                } else if hints.flags & AI_NUMERICHOST != 0 {
                    return Err(EAI_NONAME);
                } else if h.eq_ignore_ascii_case("localhost") {
                    if hints.family != AF_INET { addrs.push(Ipv6Addr::LOCALHOST.into()); }
                    if hints.family != AF_INET6 { addrs.push(Ipv4Addr::LOCALHOST.into()); }
                    canon = Some("localhost".into());
                } else {
                    let mut err = EAI_NONAME;
                    // IPv6 first (RFC 6724 sorting lite), like the Android resolver's default.
                    if hints.family != AF_INET {
                        match self.lookup(ctx, h, T_AAAA) {
                            Ok((c, _, a)) => { canon = Some(c); addrs.extend(a); }
                            Err(e) => err = e,
                        }
                    }
                    if hints.family != AF_INET6 {
                        match self.lookup(ctx, h, T_A) {
                            Ok((c, _, a)) => { canon.get_or_insert(c); addrs.extend(a); }
                            Err(e) => if addrs.is_empty() { err = e },
                        }
                    }
                    if addrs.is_empty() {
                        return Err(err);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for a in addrs {
            for (i, (st, pr)) in socks.iter().enumerate() {
                out.push(AddrInfo {
                    flags: hints.flags,
                    family: if a.is_ipv4() { AF_INET } else { AF_INET6 },
                    socktype: *st,
                    protocol: *pr,
                    addr: sockaddr_bytes(a, port),
                    canonname: if hints.flags & AI_CANONNAME != 0 && out.is_empty() && i == 0 { canon.clone().or_else(|| host.map(str::to_string)) } else { None },
                });
            }
        }
        Ok(out)
    }

    fn gethostbyname(&self, ctx: &DnsContext, name: &str, af: i32) -> Result<HostEnt, i32> {
        let qtype = match af {
            AF_INET => T_A,
            AF_INET6 => T_AAAA,
            _ => return Err(EAI_FAMILY),
        };
        if let Ok(a) = name.parse::<IpAddr>() {
            return Ok(HostEnt { name: name.into(), aliases: vec![], addrtype: af, length: if af == AF_INET { 4 } else { 16 }, addrs: vec![a] });
        }
        if name.eq_ignore_ascii_case("localhost") {
            let a: IpAddr = if af == AF_INET { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() };
            return Ok(HostEnt { name: "localhost".into(), aliases: vec![], addrtype: af, length: if af == AF_INET { 4 } else { 16 }, addrs: vec![a] });
        }
        let (canon, aliases, addrs) = self.lookup(ctx, name, qtype)?;
        Ok(HostEnt { name: canon, aliases, addrtype: af, length: if af == AF_INET { 4 } else { 16 }, addrs })
    }

    fn gethostbyaddr(&self, ctx: &DnsContext, addr: IpAddr) -> Result<HostEnt, i32> {
        let rn = reverse_name(addr);
        let r = self.query_one(ctx, &rn, T_PTR)?;
        if r.rcode != RCODE_NOERROR {
            return Err(EAI_NONAME);
        }
        let mut names = r.answers.iter().filter_map(|a| match &a.data {
            RData::Name(n) if a.rtype == T_PTR => Some(n.clone()),
            _ => None,
        });
        let first = names.next().ok_or(EAI_NODATA)?;
        Ok(HostEnt { name: first, aliases: names.collect(), addrtype: if addr.is_ipv4() { AF_INET } else { AF_INET6 }, length: if addr.is_ipv4() { 4 } else { 16 }, addrs: vec![addr] })
    }

    fn res_nsend(&self, ctx: &DnsContext, msg: &[u8]) -> Result<(i32, Vec<u8>), i32> {
        if msg.len() < 12 {
            return Err(-libc::EINVAL);
        }
        let mut last = -libc::ETIMEDOUT;
        for s in &ctx.servers {
            match self.transport.exchange(SocketAddr::new(*s, self.port), msg, ctx.mark) {
                Ok(raw) => {
                    let rcode = if raw.len() >= 4 { (raw[3] & 0xf) as i32 } else { 0 };
                    return Ok((rcode, raw));
                }
                Err(e) => last = -e.raw_os_error().unwrap_or(libc::ETIMEDOUT),
            }
        }
        Err(last)
    }
}
