//! The stub resolver and the dnsproxyd protocol. The wire expectations come from reading both
//! ends of the real protocol: bionic (getaddrinfo.c, gethnamaddr.c), libnetd_client
//! (NetdClient.cpp) and netd's DnsProxyListener.cpp / SocketClient.cpp.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use rbnet::dns::*;
use rbnet::dnsproxyd::*;

// ---------------------------------------------------------------- a tiny authoritative "server"

/// What a name answers.
#[derive(Clone, Default)]
struct Zone {
    a: BTreeMap<String, Vec<Ipv4Addr>>,
    aaaa: BTreeMap<String, Vec<std::net::Ipv6Addr>>,
    cname: BTreeMap<String, String>,
    ptr: BTreeMap<String, String>,
    nodata: Vec<String>,
}

fn put_name(b: &mut Vec<u8>, n: &str) {
    for l in n.split('.') {
        b.push(l.len() as u8);
        b.extend_from_slice(l.as_bytes());
    }
    b.push(0);
}

fn rr(b: &mut Vec<u8>, name: &str, ty: u16, data: &[u8]) {
    put_name(b, name);
    b.extend_from_slice(&ty.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&60u32.to_be_bytes());
    b.extend_from_slice(&(data.len() as u16).to_be_bytes());
    b.extend_from_slice(data);
}

impl Zone {
    /// Answer a raw query message the way a recursive server would.
    fn answer(&self, q: &[u8]) -> Vec<u8> {
        let (name, p) = decode_name(q, 12).unwrap();
        let qtype = u16::from_be_bytes([q[p], q[p + 1]]);
        let name = name.to_ascii_lowercase();
        let mut ans: Vec<(String, u16, Vec<u8>)> = Vec::new();
        let mut cur = name.clone();
        let mut known = false;
        for _ in 0..4 {
            if let Some(t) = self.cname.get(&cur) {
                let mut d = Vec::new();
                put_name(&mut d, t);
                ans.push((cur.clone(), T_CNAME, d));
                cur = t.clone();
                known = true;
            }
        }
        match qtype {
            T_A => {
                if let Some(v) = self.a.get(&cur) {
                    known = true;
                    for x in v {
                        ans.push((cur.clone(), T_A, x.octets().to_vec()));
                    }
                }
            }
            T_AAAA => {
                if let Some(v) = self.aaaa.get(&cur) {
                    known = true;
                    for x in v {
                        ans.push((cur.clone(), T_AAAA, x.octets().to_vec()));
                    }
                }
            }
            T_PTR => {
                if let Some(t) = self.ptr.get(&cur) {
                    known = true;
                    let mut d = Vec::new();
                    put_name(&mut d, t);
                    ans.push((cur.clone(), T_PTR, d));
                }
            }
            _ => {}
        }
        if self.nodata.contains(&cur) {
            known = true;
        }
        let mut out = Vec::new();
        out.extend_from_slice(&q[0..2]);
        let rcode: u16 = if known || self.a.contains_key(&cur) || self.aaaa.contains_key(&cur) { 0 } else { 3 };
        out.extend_from_slice(&(0x8180u16 | rcode).to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(ans.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        put_name(&mut out, &name);
        out.extend_from_slice(&qtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        for (n, t, d) in ans {
            rr(&mut out, &n, t, &d);
        }
        out
    }
}

struct FakeNet {
    zone: Zone,
    /// servers that answer; others time out
    up: Vec<IpAddr>,
    log: RefCell<Vec<(SocketAddr, String, u16, u32)>>,
}

impl DnsTransport for FakeNet {
    fn exchange(&self, server: SocketAddr, query: &[u8], mark: u32) -> io::Result<Vec<u8>> {
        let (n, p) = decode_name(query, 12).unwrap();
        let qt = u16::from_be_bytes([query[p], query[p + 1]]);
        self.log.borrow_mut().push((server, n, qt, mark));
        if !self.up.contains(&server.ip()) {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        Ok(self.zone.answer(query))
    }
}

fn zone() -> Zone {
    let mut z = Zone::default();
    z.a.insert("example.com".into(), vec![Ipv4Addr::new(93, 184, 216, 34)]);
    z.aaaa.insert("example.com".into(), vec!["2606:2800:220:1::1".parse().unwrap()]);
    z.a.insert("v4only.test".into(), vec![Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2)]);
    z.cname.insert("www.alias.test".into(), "real.alias.test".into());
    z.a.insert("real.alias.test".into(), vec![Ipv4Addr::new(10, 1, 1, 1)]);
    z.a.insert("printer.lan".into(), vec![Ipv4Addr::new(192, 168, 1, 7)]);
    z.nodata.push("v4only.test".into());
    z.ptr.insert("34.216.184.93.in-addr.arpa".into(), "example.com".into());
    z
}

fn ctx() -> DnsContext {
    DnsContext { net_id: 100, servers: vec!["10.0.0.53".parse().unwrap()], domains: vec![], mark: 0x30064 | 0x10000 }
}

fn resolver(up: &[&str]) -> StubResolver<FakeNet> {
    StubResolver::new(FakeNet { zone: zone(), up: up.iter().map(|s| s.parse().unwrap()).collect(), log: RefCell::new(vec![]) })
}

// ---------------------------------------------------------------- wire codec

#[test]
fn query_encoding_golden() {
    let q = encode_query(0x1234, "example.com", T_A).unwrap();
    let mut want = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    want.extend_from_slice(b"\x07example\x03com\x00");
    want.extend_from_slice(&[0, 1, 0, 1]);
    assert_eq!(q, want);
    let q = encode_query(1, "a.b.", T_AAAA).unwrap();
    assert_eq!(&q[12..], &b"\x01a\x01b\x00\x00\x1c\x00\x01"[..], "a trailing dot is not encoded twice");
    assert!(encode_query(1, &"a".repeat(64), T_A).is_err());
    assert!(encode_query(1, "a..b", T_A).is_err());
}

#[test]
fn name_decoding_handles_compression_and_attacks() {
    // "www" + pointer to offset 13 ("example.com" at the question)
    let mut m = encode_query(1, "example.com", T_A).unwrap();
    let ptr_at = m.len();
    m.extend_from_slice(&[3, b'w', b'w', b'w', 0xc0, 12]);
    let (n, end) = decode_name(&m, ptr_at).unwrap();
    assert_eq!(n, "www.example.com");
    assert_eq!(end, ptr_at + 6);
    // pointer loop
    let evil = [0xc0, 0x00];
    assert_eq!(decode_name(&evil, 0).unwrap_err(), DnsError::Loop);
    // truncated
    assert_eq!(decode_name(&[5, b'a'], 0).unwrap_err(), DnsError::Truncated);
    assert_eq!(decode_name(&[0x80, 0], 0).unwrap_err(), DnsError::BadLabel);
}

#[test]
fn response_parsing() {
    let z = zone();
    let q = encode_query(7, "www.alias.test", T_A).unwrap();
    let r = parse_response(&z.answer(&q)).unwrap();
    assert_eq!(r.id, 7);
    assert_eq!(r.rcode, 0);
    assert_eq!(r.answers.len(), 2);
    assert_eq!(r.answers[0].rtype, T_CNAME);
    assert_eq!(r.answers[0].data, RData::Name("real.alias.test".into()));
    assert_eq!(r.answers[1].data, RData::A(Ipv4Addr::new(10, 1, 1, 1)));
    let nx = parse_response(&z.answer(&encode_query(8, "nope.test", T_A).unwrap())).unwrap();
    assert_eq!(nx.rcode, RCODE_NXDOMAIN);
    assert!(parse_response(&[1, 2, 3]).is_err());
}

#[test]
fn response_parser_never_panics() {
    let base = zone().answer(&encode_query(7, "example.com", T_AAAA).unwrap());
    let mut x = 0xdead_beef_u64;
    for i in 0..3000 {
        let mut m = base.clone();
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let n = (x >> 40) as usize % 4;
        for _ in 0..n {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let pos = (x >> 33) as usize % m.len();
            m[pos] = (x >> 20) as u8;
        }
        if i % 7 == 0 {
            m.truncate((x >> 25) as usize % (m.len() + 1));
        }
        let _ = parse_response(&m);
    }
}

#[test]
fn reverse_names() {
    assert_eq!(reverse_name("93.184.216.34".parse().unwrap()), "34.216.184.93.in-addr.arpa");
    assert_eq!(reverse_name("2001:db8::1".parse().unwrap()), "1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa");
}

// ---------------------------------------------------------------- getaddrinfo

fn gai(r: &StubResolver<FakeNet>, host: Option<&str>, svc: Option<&str>, h: Hints) -> Result<Vec<AddrInfo>, i32> {
    r.getaddrinfo(&ctx(), host, svc, h)
}

fn sa_addr(a: &AddrInfo) -> (IpAddr, u16) {
    let port = u16::from_be_bytes([a.addr[2], a.addr[3]]);
    match a.family {
        AF_INET => (IpAddr::from(<[u8; 4]>::try_from(&a.addr[4..8]).unwrap()), port),
        _ => (IpAddr::from(<[u8; 16]>::try_from(&a.addr[8..24]).unwrap()), port),
    }
}

#[test]
fn getaddrinfo_resolves_both_families_with_three_socktypes() {
    let r = resolver(&["10.0.0.53"]);
    let v = gai(&r, Some("example.com"), Some("443"), Hints::NONE).unwrap();
    // IPv6 first, then IPv4; each address x (STREAM/6, DGRAM/17, RAW/0)
    assert_eq!(v.len(), 6);
    assert_eq!(v[0].family, AF_INET6);
    assert_eq!(v[3].family, AF_INET);
    assert_eq!((v[0].socktype, v[0].protocol), (SOCK_STREAM, 6));
    assert_eq!((v[1].socktype, v[1].protocol), (SOCK_DGRAM, 17));
    assert_eq!((v[2].socktype, v[2].protocol), (SOCK_RAW, 0));
    assert_eq!(sa_addr(&v[3]), (IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443));
    assert_eq!(v[3].addr.len(), 16);
    assert_eq!(v[0].addr.len(), 28);
    assert_eq!(u16::from_ne_bytes([v[3].addr[0], v[3].addr[1]]), 2);
    assert_eq!(u16::from_ne_bytes([v[0].addr[0], v[0].addr[1]]), 10);
    // the queries carry the network's mark
    assert!(r.transport.log.borrow().iter().all(|(_, _, _, m)| *m == 0x30064));
}

#[test]
fn getaddrinfo_respects_family_and_socktype_hints() {
    let r = resolver(&["10.0.0.53"]);
    let h = Hints { flags: 0, family: AF_INET, socktype: SOCK_STREAM, protocol: 0 };
    let v = gai(&r, Some("example.com"), Some("http"), h).unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(sa_addr(&v[0]), (IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 80));
    let h6 = Hints { flags: 0, family: AF_INET6, socktype: SOCK_DGRAM, protocol: 0 };
    let v = gai(&r, Some("example.com"), None, h6).unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].family, AF_INET6);
    assert_eq!(sa_addr(&v[0]).1, 0);
    // only the requested family is queried
    assert_eq!(r.transport.log.borrow().iter().filter(|(_, _, t, _)| *t == T_A).count(), 1);
}

#[test]
fn getaddrinfo_numeric_and_localhost_need_no_query() {
    let r = resolver(&[]);
    let v = gai(&r, Some("192.0.2.1"), Some("22"), Hints::NONE).unwrap();
    assert_eq!(sa_addr(&v[0]), (IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 22));
    let v = gai(&r, Some("::1"), None, Hints::NONE).unwrap();
    assert_eq!(v[0].family, AF_INET6);
    let v = gai(&r, Some("localhost"), None, Hints { flags: 0, family: AF_INET, socktype: SOCK_STREAM, protocol: 0 }).unwrap();
    assert_eq!(sa_addr(&v[0]).0, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(r.transport.log.borrow().is_empty());
}

#[test]
fn getaddrinfo_passive_null_host() {
    let r = resolver(&[]);
    let p = gai(&r, None, Some("8080"), Hints { flags: AI_PASSIVE, family: AF_INET, socktype: SOCK_STREAM, protocol: 0 }).unwrap();
    assert_eq!(sa_addr(&p[0]), (IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080));
    let l = gai(&r, None, Some("8080"), Hints { flags: 0, family: AF_INET, socktype: SOCK_STREAM, protocol: 0 }).unwrap();
    assert_eq!(sa_addr(&l[0]), (IpAddr::V4(Ipv4Addr::LOCALHOST), 8080));
    assert_eq!(gai(&r, None, None, Hints::NONE).unwrap_err(), EAI_NONAME);
}

#[test]
fn getaddrinfo_canonname_follows_the_cname_chain() {
    let r = resolver(&["10.0.0.53"]);
    let h = Hints { flags: AI_CANONNAME, family: AF_INET, socktype: SOCK_STREAM, protocol: 0 };
    let v = gai(&r, Some("www.alias.test"), None, h).unwrap();
    assert_eq!(v[0].canonname.as_deref(), Some("real.alias.test"));
    assert_eq!(sa_addr(&v[0]).0, IpAddr::V4(Ipv4Addr::new(10, 1, 1, 1)));
    // without the flag, no canonical name
    let v = gai(&r, Some("www.alias.test"), None, Hints { flags: 0, ..h }).unwrap();
    assert!(v[0].canonname.is_none());
}

#[test]
fn getaddrinfo_errors() {
    let r = resolver(&["10.0.0.53"]);
    assert_eq!(gai(&r, Some("nope.test"), None, Hints::NONE).unwrap_err(), EAI_NONAME, "NXDOMAIN");
    // a name with no AAAA but with A: the A answer is enough
    assert!(gai(&r, Some("v4only.test"), None, Hints::NONE).is_ok());
    // a name that exists but has no data of the requested family
    let h6 = Hints { flags: 0, family: AF_INET6, socktype: SOCK_STREAM, protocol: 0 };
    assert_eq!(gai(&r, Some("v4only.test"), None, h6).unwrap_err(), EAI_NODATA);
    assert_eq!(gai(&r, Some("example.com"), Some("nosuchservice"), Hints::NONE).unwrap_err(), EAI_SERVICE);
    assert_eq!(gai(&r, Some("example.com"), Some("http"), Hints { flags: AI_NUMERICSERV, ..Hints::NONE }).unwrap_err(), EAI_NONAME);
    assert_eq!(gai(&r, Some("example.com"), None, Hints { flags: AI_NUMERICHOST, ..Hints::NONE }).unwrap_err(), EAI_NONAME);
    assert_eq!(gai(&r, Some("example.com"), None, Hints { flags: 0x7777_0000, ..Hints::NONE }).unwrap_err(), EAI_BADFLAGS);
    assert_eq!(gai(&r, Some("example.com"), None, Hints { family: 99, ..Hints::NONE }).unwrap_err(), EAI_FAMILY);
    assert_eq!(gai(&r, Some("example.com"), None, Hints { socktype: 77, ..Hints::NONE }).unwrap_err(), EAI_SOCKTYPE);
    assert_eq!(gai(&r, Some("example.com"), None, Hints { socktype: SOCK_STREAM, protocol: 17, ..Hints::NONE }).unwrap_err(), EAI_BADHINTS);
    assert_eq!(gai(&r, Some("1.2.3.4"), None, Hints { family: AF_INET6, ..Hints::NONE }).unwrap_err(), EAI_ADDRFAMILY);
    // servers down: temporary failure
    let down = resolver(&[]);
    assert_eq!(gai(&down, Some("example.com"), None, Hints::NONE).unwrap_err(), EAI_AGAIN);
    // no servers at all
    let mut c = ctx();
    c.servers.clear();
    assert_eq!(r.getaddrinfo(&c, Some("example.com"), None, Hints::NONE).unwrap_err(), EAI_AGAIN);
}

#[test]
fn second_server_is_used_when_the_first_is_down() {
    let r = resolver(&["10.0.0.54"]);
    let mut c = ctx();
    c.servers = vec!["10.0.0.53".parse().unwrap(), "10.0.0.54".parse().unwrap()];
    let v = r.getaddrinfo(&c, Some("example.com"), None, Hints { family: AF_INET, socktype: SOCK_STREAM, ..Hints::NONE }).unwrap();
    assert_eq!(v.len(), 1);
    let log = r.transport.log.borrow();
    assert_eq!(log[0].0.ip(), "10.0.0.53".parse::<IpAddr>().unwrap());
    assert_eq!(log[1].0.ip(), "10.0.0.54".parse::<IpAddr>().unwrap());
}

#[test]
fn search_domains_are_tried_for_short_names() {
    let r = resolver(&["10.0.0.53"]);
    let mut c = ctx();
    c.domains = vec!["lan".into()];
    let v = r.getaddrinfo(&c, Some("printer"), None, Hints { family: AF_INET, socktype: SOCK_STREAM, ..Hints::NONE }).unwrap();
    assert_eq!(sa_addr(&v[0]).0, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 7)));
    let names: Vec<String> = r.transport.log.borrow().iter().map(|l| l.1.clone()).collect();
    assert_eq!(names, vec!["printer.lan"], "ndots=1: a dotless name tries the search list first and stops at the first hit");
    // a dotted name is tried as-is first
    let r = resolver(&["10.0.0.53"]);
    let _ = r.getaddrinfo(&c, Some("example.com"), None, Hints { family: AF_INET, socktype: SOCK_STREAM, ..Hints::NONE });
    assert_eq!(r.transport.log.borrow()[0].1, "example.com");
    // an absolute name is never searched
    let r = resolver(&["10.0.0.53"]);
    let _ = r.getaddrinfo(&c, Some("nope."), None, Hints { family: AF_INET, socktype: SOCK_STREAM, ..Hints::NONE });
    assert_eq!(r.transport.log.borrow().len(), 1);
}

#[test]
fn gethostbyname_and_addr() {
    let r = resolver(&["10.0.0.53"]);
    let h = r.gethostbyname(&ctx(), "www.alias.test", AF_INET).unwrap();
    assert_eq!(h.name, "real.alias.test");
    assert_eq!(h.aliases, vec!["www.alias.test".to_string()]);
    assert_eq!((h.addrtype, h.length), (AF_INET, 4));
    assert_eq!(h.addrs, vec![IpAddr::V4(Ipv4Addr::new(10, 1, 1, 1))]);
    assert_eq!(r.gethostbyname(&ctx(), "nope.test", AF_INET).unwrap_err(), EAI_NONAME);
    assert_eq!(r.gethostbyname(&ctx(), "x", 99).unwrap_err(), EAI_FAMILY);
    assert_eq!(r.gethostbyname(&ctx(), "1.2.3.4", AF_INET).unwrap().addrs, vec![IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))]);
    let p = r.gethostbyaddr(&ctx(), "93.184.216.34".parse().unwrap()).unwrap();
    assert_eq!(p.name, "example.com");
    assert_eq!(r.gethostbyaddr(&ctx(), "1.1.1.1".parse().unwrap()).unwrap_err(), EAI_NONAME);
}

#[test]
fn res_nsend_passes_the_message_through() {
    let r = resolver(&["10.0.0.53"]);
    let q = encode_query(0x4242, "example.com", T_A).unwrap();
    let (rcode, ans) = r.res_nsend(&ctx(), &q).unwrap();
    assert_eq!(rcode, 0);
    assert_eq!(&ans[0..2], &[0x42, 0x42]);
    let (rcode, _) = r.res_nsend(&ctx(), &encode_query(1, "nope.test", T_A).unwrap()).unwrap();
    assert_eq!(rcode, 3, "NXDOMAIN is an rcode, not an error");
    assert!(r.res_nsend(&ctx(), &[1, 2]).unwrap_err() < 0);
    let down = resolver(&[]);
    assert_eq!(down.res_nsend(&ctx(), &q).unwrap_err(), -libc::ETIMEDOUT);
}

// ---------------------------------------------------------------- real UDP/TCP on loopback

fn skip_if_no_loopback() -> bool {
    std::net::UdpSocket::bind("127.0.0.1:0").is_err()
}

#[test]
fn udp_transport_roundtrip_on_loopback() {
    if skip_if_no_loopback() {
        return;
    }
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    let z = zone();
    let t = std::thread::spawn(move || {
        let mut b = [0u8; 512];
        let (n, from) = sock.recv_from(&mut b).unwrap();
        sock.send_to(&z.answer(&b[..n]), from).unwrap();
    });
    let mut r = StubResolver::new(UdpTransport { timeout: std::time::Duration::from_secs(2) });
    r.port = port;
    let c = DnsContext { net_id: 1, servers: vec!["127.0.0.1".parse().unwrap()], domains: vec![], mark: 0 };
    let h = r.gethostbyname(&c, "example.com", AF_INET).unwrap();
    assert_eq!(h.addrs, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);
    t.join().unwrap();
}

#[test]
fn udp_transport_falls_back_to_tcp_on_truncation() {
    if skip_if_no_loopback() {
        return;
    }
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    let udp = match std::net::UdpSocket::bind(("127.0.0.1", port)) {
        Ok(u) => u,
        Err(_) => return,
    };
    let z = zone();
    let z2 = z.clone();
    let tu = std::thread::spawn(move || {
        let mut b = [0u8; 512];
        let (n, from) = udp.recv_from(&mut b).unwrap();
        let mut a = z.answer(&b[..n]);
        a[2] |= 0x02; // TC
        a.truncate(12);
        udp.send_to(&a, from).unwrap();
    });
    let tt = std::thread::spawn(move || {
        let (mut s, _) = tcp.accept().unwrap();
        let mut l = [0u8; 2];
        s.read_exact(&mut l).unwrap();
        let mut q = vec![0u8; u16::from_be_bytes(l) as usize];
        s.read_exact(&mut q).unwrap();
        let a = z2.answer(&q);
        s.write_all(&(a.len() as u16).to_be_bytes()).unwrap();
        s.write_all(&a).unwrap();
    });
    let mut r = StubResolver::new(UdpTransport::default());
    r.port = port;
    let c = DnsContext { net_id: 1, servers: vec!["127.0.0.1".parse().unwrap()], domains: vec![], mark: 0 };
    let h = r.gethostbyname(&c, "example.com", AF_INET).unwrap();
    assert_eq!(h.addrs.len(), 1);
    tu.join().unwrap();
    tt.join().unwrap();
}

// ---------------------------------------------------------------- dnsproxyd framing

struct Ctxs;
impl ContextProvider for Ctxs {
    fn context(&self, net_id: u32, uid: i32) -> Option<DnsContext> {
        let _ = uid;
        let mut c = ctx();
        c.net_id = if net_id == 0 { 100 } else { net_id };
        Some(c)
    }
    fn app_net_id(&self, net_id: u32, _uid: i32) -> u32 {
        if net_id == 0 { 100 } else { net_id }
    }
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// bionic's `android_getaddrinfo_proxy` reader (getaddrinfo.c:395-540) over a byte slice.
fn bionic_read_addrinfo(mut b: &[u8]) -> Result<Vec<AddrInfo>, i32> {
    fn be32(b: &mut &[u8]) -> Option<i32> {
        if b.len() < 4 {
            return None;
        }
        let v = i32::from_be_bytes(b[..4].try_into().unwrap());
        *b = &b[4..];
        Some(v)
    }
    if b.len() < 4 {
        return Err(EAI_NODATA);
    }
    let code: i32 = std::str::from_utf8(&b[..3]).unwrap().trim().parse().unwrap_or(0); // strtol(buf)
    b = &b[4..];
    if code != 222 {
        return Err(EAI_NODATA);
    }
    let mut out = Vec::new();
    loop {
        let more = be32(&mut b).ok_or(EAI_NODATA)?;
        if more == 0 {
            return Ok(out);
        }
        let flags = be32(&mut b).ok_or(EAI_NODATA)?;
        let family = be32(&mut b).ok_or(EAI_NODATA)?;
        let socktype = be32(&mut b).ok_or(EAI_NODATA)?;
        let protocol = be32(&mut b).ok_or(EAI_NODATA)?;
        let alen = be32(&mut b).ok_or(EAI_NODATA)? as usize;
        if alen > 128 || b.len() < alen {
            return Err(EAI_NODATA);
        }
        let addr = b[..alen].to_vec();
        b = &b[alen..];
        let nlen = be32(&mut b).ok_or(EAI_NODATA)? as usize;
        let canon = if nlen != 0 {
            let n = &b[..nlen];
            assert_eq!(n[nlen - 1], 0, "the proxy must NUL terminate ai_canonname");
            b = &b[nlen..];
            Some(String::from_utf8(n[..nlen - 1].to_vec()).unwrap())
        } else {
            None
        };
        out.push(AddrInfo { flags, family, socktype, protocol, addr, canonname: canon });
    }
}

/// bionic's `android_read_hostent` (gethnamaddr.c:560).
fn bionic_read_hostent(mut b: &[u8]) -> Option<HostEnt> {
    fn u32be(b: &mut &[u8]) -> Option<u32> {
        if b.len() < 4 {
            return None;
        }
        let v = u32::from_be_bytes(b[..4].try_into().unwrap());
        *b = &b[4..];
        Some(v)
    }
    let code: i32 = std::str::from_utf8(&b[..3]).ok()?.parse().ok()?;
    b = &b[4..];
    if code != 222 {
        return None;
    }
    let sz = u32be(&mut b)? as usize;
    let name = String::from_utf8(b[..sz - 1].to_vec()).ok()?;
    b = &b[sz..];
    let mut aliases = vec![];
    loop {
        let s = u32be(&mut b)? as usize;
        if s == 0 {
            break;
        }
        aliases.push(String::from_utf8(b[..s - 1].to_vec()).ok()?);
        b = &b[s..];
    }
    let addrtype = u32be(&mut b)? as i32;
    let length = u32be(&mut b)? as i32;
    let mut addrs = vec![];
    loop {
        let s = u32be(&mut b)? as usize;
        if s == 0 {
            break;
        }
        let raw = &b[..s];
        b = &b[s..];
        addrs.push(if length == 4 { IpAddr::from(<[u8; 4]>::try_from(&raw[..4]).unwrap()) } else { IpAddr::from(<[u8; 16]>::try_from(raw).unwrap()) });
    }
    Some(HostEnt { name, aliases, addrtype, length, addrs })
}

#[test]
fn framing_helpers() {
    assert_eq!(code(222), b"222\0");
    assert_eq!(code(5), b"005\0");
    assert_eq!(binary_msg(401, &[1, 2, 3, 4]), b"401\0\x00\x00\x00\x04\x01\x02\x03\x04");
    assert_eq!(binary_msg(401, &[]), b"401\0\x00\x00\x00\x00");
    assert_eq!(text_msg(500, "Command not recognized"), b"500 Command not recognized\0");
    assert_eq!(NETID_USE_LOCAL_NAMESERVERS, 0x8000_0000);
    let (w, n) = next_command(b"getaddrinfo a b\0rest").unwrap();
    assert_eq!(w, vec!["getaddrinfo", "a", "b"]);
    assert_eq!(n, 16);
    assert!(next_command(b"no terminator").is_none());
}

#[test]
fn getaddrinfo_command_roundtrips_through_the_bionic_reader() {
    let r = resolver(&["10.0.0.53"]);
    let reply = handle_command(&words("getaddrinfo example.com 443 -1 -1 -1 -1 0"), 10_123, &r, &Ctxs);
    let v = bionic_read_addrinfo(&reply).unwrap();
    assert_eq!(v.len(), 6);
    assert_eq!(sa_addr(&v[3]), (IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443));
    assert_eq!(v[0], gai(&r, Some("example.com"), Some("443"), Hints::NONE).unwrap()[0]);
    // explicit hints + canonname
    let reply = handle_command(&words("getaddrinfo www.alias.test ^ 2 2 1 6 100"), 10_123, &r, &Ctxs);
    let v = bionic_read_addrinfo(&reply).unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].canonname.as_deref(), Some("real.alias.test"));
}

#[test]
fn getaddrinfo_golden_bytes() {
    let r = resolver(&[]);
    let reply = handle_command(&words("getaddrinfo 127.0.0.1 80 0 0 1 6 0"), 0, &r, &Ctxs);
    let mut want: Vec<u8> = b"222\0".to_vec();
    want.extend_from_slice(&1u32.to_be_bytes()); // have_more
    want.extend_from_slice(&0u32.to_be_bytes()); // ai_flags
    want.extend_from_slice(&2u32.to_be_bytes()); // AF_INET
    want.extend_from_slice(&1u32.to_be_bytes()); // SOCK_STREAM
    want.extend_from_slice(&6u32.to_be_bytes()); // IPPROTO_TCP
    want.extend_from_slice(&16u32.to_be_bytes()); // ai_addrlen
    want.extend_from_slice(&[2, 0, 0, 80, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]); // sockaddr_in (LE family, BE port)
    want.extend_from_slice(&0u32.to_be_bytes()); // no canonname
    want.extend_from_slice(&0u32.to_be_bytes()); // end
    #[cfg(target_endian = "little")]
    assert_eq!(reply, want);
}

#[test]
fn getaddrinfo_failure_is_401_with_the_eai_code() {
    let r = resolver(&["10.0.0.53"]);
    let reply = handle_command(&words("getaddrinfo nope.test ^ -1 -1 -1 -1 0"), 0, &r, &Ctxs);
    assert_eq!(&reply[..4], b"401\0");
    assert_eq!(&reply[4..8], &4u32.to_be_bytes());
    assert_eq!(i32::from_ne_bytes(reply[8..12].try_into().unwrap()), EAI_NONAME);
    assert_eq!(reply.len(), 12);
    // bionic's reader maps every failure to EAI_NODATA
    assert_eq!(bionic_read_addrinfo(&reply).unwrap_err(), EAI_NODATA);
}

#[test]
fn gethostbyname_and_gethostbyaddr_roundtrip_through_the_bionic_reader() {
    let r = resolver(&["10.0.0.53"]);
    let reply = handle_command(&words("gethostbyname 0 www.alias.test 2"), 1, &r, &Ctxs);
    let h = bionic_read_hostent(&reply).unwrap();
    assert_eq!(h.name, "real.alias.test");
    assert_eq!(h.aliases, vec!["www.alias.test"]);
    assert_eq!(h.addrs, vec![IpAddr::V4(Ipv4Addr::new(10, 1, 1, 1))]);
    assert_eq!((h.addrtype, h.length), (2, 4));
    // each address is a 16 byte chunk on the wire
    let tail = &reply[reply.len() - (4 + 16 + 4)..];
    assert_eq!(&tail[..4], &16u32.to_be_bytes());
    let reply = handle_command(&words("gethostbyaddr 93.184.216.34 4 2 0"), 1, &r, &Ctxs);
    assert_eq!(bionic_read_hostent(&reply).unwrap().name, "example.com");
    // failure: 401 + zero length
    let reply = handle_command(&words("gethostbyname 0 nope.test 2"), 1, &r, &Ctxs);
    assert_eq!(reply, binary_msg(401, &[]));
    assert!(bionic_read_hostent(&reply).is_none());
}

#[test]
fn resnsend_uses_base64_and_returns_rcode_len_answer() {
    let r = resolver(&["10.0.0.53"]);
    let q = encode_query(0xabcd, "example.com", T_A).unwrap();
    let cmd = format!("resnsend 0 0 {}", base64_encode(&q));
    let reply = handle_command(&words(&cmd), 10_001, &r, &Ctxs);
    assert_eq!(&reply[0..4], &0u32.to_be_bytes(), "rcode NOERROR");
    let len = u32::from_be_bytes(reply[4..8].try_into().unwrap()) as usize;
    assert_eq!(reply.len(), 8 + len);
    assert_eq!(&reply[8..10], &[0xab, 0xcd]);
    // errors are -errno as be32
    let r2 = resolver(&[]);
    let reply = handle_command(&words(&cmd), 10_001, &r2, &Ctxs);
    assert_eq!(reply, (-libc::ETIMEDOUT as i32).to_be_bytes());
    let reply = handle_command(&words("resnsend 0 0"), 10_001, &r, &Ctxs);
    assert_eq!(reply, (-libc::EINVAL as i32).to_be_bytes());
    let reply = handle_command(&words("resnsend x 0 AAAA"), 10_001, &r, &Ctxs);
    assert_eq!(reply, (-libc::EINVAL as i32).to_be_bytes());
}

#[test]
fn getdnsnetid() {
    let r = resolver(&[]);
    let reply = handle_command(&words("getdnsnetid 0"), 1, &r, &Ctxs);
    let mut want = b"222\0".to_vec();
    want.extend_from_slice(&100u32.to_be_bytes());
    assert_eq!(reply, want);
    // the "use local nameservers" flag is preserved
    let reply = handle_command(&words(&format!("getdnsnetid {}", 105 | NETID_USE_LOCAL_NAMESERVERS)), 1, &r, &Ctxs);
    assert_eq!(&reply[4..], &(105 | NETID_USE_LOCAL_NAMESERVERS).to_be_bytes());
    // wrong arity: 222 + -EINVAL
    let reply = handle_command(&words("getdnsnetid"), 1, &r, &Ctxs);
    assert_eq!(&reply[4..], &(-libc::EINVAL as i32).to_be_bytes());
}

#[test]
fn bad_commands() {
    let r = resolver(&[]);
    assert_eq!(handle_command(&words("frobnicate 1 2"), 1, &r, &Ctxs), b"500 Command not recognized\0");
    assert_eq!(handle_command(&[], 1, &r, &Ctxs), b"500 Command not recognized\0");
    let reply = handle_command(&words("getaddrinfo a b"), 1, &r, &Ctxs);
    assert!(reply.starts_with(b"501 "), "{:?}", String::from_utf8_lossy(&reply));
    assert_eq!(*reply.last().unwrap(), 0);
    let reply = handle_command(&words("getaddrinfo a b x y z w q"), 1, &r, &Ctxs);
    assert!(reply.starts_with(b"501 "));
    let reply = handle_command(&words("gethostbyname 0 a"), 1, &r, &Ctxs);
    assert!(reply.starts_with(b"501 "));
    let reply = handle_command(&words("gethostbyaddr notanip 4 2 0"), 1, &r, &Ctxs);
    assert!(reply.starts_with(b"501 "));
}

#[test]
fn base64_matches_the_standard_alphabet() {
    for (plain, enc) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
        assert_eq!(base64_encode(plain.as_bytes()), enc);
        assert_eq!(base64_decode(enc).unwrap(), plain.as_bytes());
    }
    assert!(base64_decode("!!!").is_none());
    let data: Vec<u8> = (0..=255u8).collect();
    assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data);
}

/// A duplex fed in small pieces to prove the NUL framing does not depend on read boundaries.
struct Pipe {
    input: Vec<Vec<u8>>,
    out: Vec<u8>,
}
impl Read for Pipe {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.input.is_empty() {
            return Ok(0);
        }
        let c = self.input.remove(0);
        b[..c.len()].copy_from_slice(&c);
        Ok(c.len())
    }
}
impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.out.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn connection_serves_several_commands_with_arbitrary_chunking() {
    let r = resolver(&["10.0.0.53"]);
    let mut p = Pipe {
        input: vec![
            b"getdnsnet".to_vec(),
            b"id 0\0gethostbyname 0 exam".to_vec(),
            b"ple.com 2".to_vec(),
            b"\0".to_vec(),
            b"nonsense\0".to_vec(),
        ],
        out: vec![],
    };
    serve_connection(&mut p, 10_123, &r, &Ctxs).unwrap();
    let out = p.out;
    // first reply: 222 + netid 100
    assert_eq!(&out[..4], b"222\0");
    assert_eq!(&out[4..8], &100u32.to_be_bytes());
    let rest = &out[8..];
    let h = bionic_read_hostent(rest).unwrap();
    assert_eq!(h.name, "example.com");
    assert!(out.ends_with(b"500 Command not recognized\0"));
}

#[test]
fn oversized_command_closes_the_connection() {
    let r = resolver(&[]);
    let mut p = Pipe { input: vec![vec![b'a'; 1000]; 6], out: vec![] };
    serve_connection(&mut p, 1, &r, &Ctxs).unwrap();
    assert!(p.out.is_empty());
}

#[test]
fn unix_socket_server_end_to_end() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = std::env::temp_dir().join(format!("rbnet-dnsproxyd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("dnsproxyd");
    let l = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(_) => return,
    };
    let res = Arc::new(resolver(&["10.0.0.53"]));
    // StubResolver<FakeNet> holds a RefCell: wrap it so it is Send+Sync for the test.
    struct Sync_(StubResolver<FakeNet>);
    // SAFETY: the test serialises access (one connection at a time) so the RefCell is never shared.
    unsafe impl Send for Sync_ {}
    unsafe impl Sync for Sync_ {}
    impl Resolver for Sync_ {
        fn getaddrinfo(&self, c: &DnsContext, h: Option<&str>, s: Option<&str>, hi: Hints) -> Result<Vec<AddrInfo>, i32> { self.0.getaddrinfo(c, h, s, hi) }
        fn gethostbyname(&self, c: &DnsContext, n: &str, af: i32) -> Result<HostEnt, i32> { self.0.gethostbyname(c, n, af) }
        fn gethostbyaddr(&self, c: &DnsContext, a: IpAddr) -> Result<HostEnt, i32> { self.0.gethostbyaddr(c, a) }
        fn res_nsend(&self, c: &DnsContext, m: &[u8]) -> Result<(i32, Vec<u8>), i32> { self.0.res_nsend(c, m) }
    }
    drop(res);
    let res = Arc::new(Sync_(resolver(&["10.0.0.53"])));
    std::thread::spawn(move || {
        let _ = serve_listener(l, res, Arc::new(Ctxs));
    });
    // The client of NetdClient.cpp `dns_open_proxy` + bionic: connect, write the command with its NUL, read.
    let mut c = UnixStream::connect(&path).unwrap();
    c.write_all(b"getaddrinfo example.com 80 0 0 1 6 0\0").unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    let v = bionic_read_addrinfo(&out).unwrap();
    assert_eq!(v.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
