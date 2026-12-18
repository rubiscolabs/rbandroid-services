//! The rootless gateway: SOCKS5 protocol, access control, relay, DNS forwarding.

use std::io::{Cursor, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbnet::model::{IpPrefix, LinkAddress};
use rbvpn::plan::Tunnel;
use rbvpn::socks::*;

/// What the upstream looks like: an echo server on loopback; the connector records what it was asked for.
struct EchoConnector {
    echo: SocketAddr,
    asked: Mutex<Vec<Target>>,
    fail: Mutex<Option<i32>>,
}

impl Connector for EchoConnector {
    fn connect(&self, t: &Target) -> std::io::Result<TcpStream> {
        self.asked.lock().unwrap().push(t.clone());
        if let Some(e) = *self.fail.lock().unwrap() {
            return Err(std::io::Error::from_raw_os_error(e));
        }
        TcpStream::connect(self.echo)
    }
}

fn echo_server() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut b = [0u8; 4096];
                while let Ok(n) = s.read(&mut b) {
                    if n == 0 || s.write_all(&b[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    a
}

fn connector() -> Arc<EchoConnector> {
    Arc::new(EchoConnector { echo: echo_server(), asked: Mutex::new(vec![]), fail: Mutex::new(None) })
}

struct Duplex {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}
impl Read for Duplex {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.input.read(b)
    }
}
impl Write for Duplex {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.output.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn run(input: &[u8], c: &EchoConnector) -> (Option<TcpStream>, Vec<u8>) {
    let mut d = Duplex { input: Cursor::new(input.to_vec()), output: vec![] };
    let r = handshake(&mut d, c).unwrap();
    (r, d.output)
}

fn connect_v4(ip: [u8; 4], port: u16) -> Vec<u8> {
    let mut v = vec![5, 1, 0, /*req*/ 5, 1, 0, 1];
    v.extend_from_slice(&ip);
    v.extend_from_slice(&port.to_be_bytes());
    v
}

#[test]
fn a_connect_to_a_public_address_goes_to_the_connector_and_is_answered_ok() {
    let c = connector();
    let (up, out) = run(&connect_v4([203, 0, 113, 9], 80), &c);
    assert!(up.is_some());
    assert_eq!(&out[..2], &[5, 0], "method: none");
    assert_eq!(out[2..5], [5, REP_OK, 0]);
    assert_eq!(c.asked.lock().unwrap().as_slice(), &[Target::Addr("203.0.113.9:80".parse().unwrap())]);
}

#[test]
fn domain_and_ipv6_targets_are_passed_through_unresolved() {
    let c = connector();
    let mut v = vec![5, 1, 0, 5, 1, 0, 3, 11];
    v.extend_from_slice(b"example.org");
    v.extend_from_slice(&443u16.to_be_bytes());
    let (up, _) = run(&v, &c);
    assert!(up.is_some());
    let mut v6 = vec![5, 1, 0, 5, 1, 0, 4];
    v6.extend_from_slice(&"2001:db8::7".parse::<std::net::Ipv6Addr>().unwrap().octets());
    v6.extend_from_slice(&8080u16.to_be_bytes());
    run(&v6, &c);
    assert_eq!(c.asked.lock().unwrap().as_slice(), &[Target::Name("example.org".into(), 443), Target::Addr("[2001:db8::7]:8080".parse().unwrap())]);
}

#[test]
fn loopback_unspecified_and_link_local_targets_are_refused_without_connecting() {
    let c = connector();
    for ip in [[127, 0, 0, 1], [0, 0, 0, 0], [169, 254, 1, 1], [224, 0, 0, 1], [255, 255, 255, 255]] {
        let (up, out) = run(&connect_v4(ip, 22), &c);
        assert!(up.is_none());
        assert_eq!(out[3], REP_NOT_ALLOWED, "{ip:?}");
    }
    assert!(c.asked.lock().unwrap().is_empty(), "the connector was never asked");
    assert!(!target_allowed(&"::1".parse().unwrap()) && !target_allowed(&"fe80::1".parse().unwrap()) && !target_allowed(&"::ffff:127.0.0.1".parse().unwrap()));
    assert!(target_allowed(&"10.0.0.5".parse().unwrap()) && target_allowed(&"2001:db8::1".parse().unwrap()));
}

#[test]
fn only_connect_without_authentication_is_offered() {
    let c = connector();
    // BIND (2) and UDP ASSOCIATE (3)
    for cmd in [2u8, 3] {
        let mut v = vec![5, 1, 0, 5, cmd, 0, 1, 203, 0, 113, 9];
        v.extend_from_slice(&80u16.to_be_bytes());
        let (up, out) = run(&v, &c);
        assert!(up.is_none());
        assert_eq!(out[3], REP_CMD_UNSUPPORTED);
    }
    // only user/password offered: no acceptable method
    let (up, out) = run(&[5, 1, 2], &c);
    assert!(up.is_none());
    assert_eq!(out, vec![5, 0xff]);
    // an unknown address type
    let (up, out) = run(&[5, 1, 0, 5, 1, 0, 9], &c);
    assert!(up.is_none());
    assert_eq!(out[3], REP_ATYP_UNSUPPORTED);
    // not SOCKS5 at all
    let mut d = Duplex { input: Cursor::new(b"GET / HTTP/1.1\r\n".to_vec()), output: vec![] };
    assert!(handshake(&mut d, &*c).is_err());
    assert!(c.asked.lock().unwrap().is_empty());
}

#[test]
fn connect_errors_map_to_socks_replies() {
    let c = connector();
    for (errno, rep) in [(libc::ECONNREFUSED, REP_REFUSED), (libc::ENETUNREACH, REP_NET_UNREACHABLE), (libc::EHOSTUNREACH, REP_HOST_UNREACHABLE), (libc::ETIMEDOUT, REP_TTL), (libc::EACCES, REP_NOT_ALLOWED), (libc::EIO, REP_FAILURE)] {
        *c.fail.lock().unwrap() = Some(errno);
        let (up, out) = run(&connect_v4([203, 0, 113, 9], 80), &c);
        assert!(up.is_none());
        assert_eq!(out[3], rep, "errno {errno}");
    }
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("v{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&d);
    d
}

fn socks_connect(s: &mut UnixStream, ip: [u8; 4], port: u16) -> Vec<u8> {
    s.write_all(&connect_v4(ip, port)).unwrap();
    let mut r = [0u8; 12];
    s.read_exact(&mut r[..2]).unwrap();
    s.read_exact(&mut r[..10]).unwrap();
    r[..10].to_vec()
}

#[test]
fn the_unix_gateway_relays_data_both_ways_and_is_private() {
    let c = connector();
    let path = tmp("gw.sock");
    let cfg = GatewayConfig { socks: Listen::Unix(path.clone()), dns: None, allowed_uid: None, dns_port: 53 };
    let mut gw = Gateway::start_with(&cfg, c.clone(), None).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode_bits(), 0o600);
    let mut s = UnixStream::connect(&path).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let reply = socks_connect(&mut s, [203, 0, 113, 9], 80);
    assert_eq!(reply[1], REP_OK);
    s.write_all(b"hello through the gateway").unwrap();
    let mut got = vec![0u8; 25];
    s.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"hello through the gateway");
    // 1 MiB in both directions
    let big: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
    let mut w = s.try_clone().unwrap();
    let b2 = big.clone();
    let t = std::thread::spawn(move || w.write_all(&b2).unwrap());
    let mut back = vec![0u8; big.len()];
    s.read_exact(&mut back).unwrap();
    t.join().unwrap();
    assert!(back == big);
    drop(s);
    gw.stop();
    assert!(!path.exists(), "the socket file is removed on stop");
}

trait ModeBits {
    fn mode_bits(&self) -> u32;
}
impl ModeBits for std::fs::Permissions {
    fn mode_bits(&self) -> u32 {
        std::os::unix::fs::PermissionsExt::mode(self) & 0o777
    }
}

#[test]
fn another_uid_is_dropped_before_the_handshake() {
    let c = connector();
    let path = tmp("other.sock");
    // SAFETY: getuid never fails.
    let me = unsafe { libc::getuid() };
    let cfg = GatewayConfig { socks: Listen::Unix(path.clone()), dns: None, allowed_uid: Some(me + 1), dns_port: 53 };
    let mut gw = Gateway::start_with(&cfg, c.clone(), None).unwrap();
    let mut s = UnixStream::connect(&path).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let _ = s.write_all(&connect_v4([203, 0, 113, 9], 80));
    let mut b = [0u8; 2];
    let r = s.read(&mut b);
    assert!(matches!(r, Ok(0) | Err(_)), "no SOCKS answer for a foreign uid: {r:?}");
    assert!(c.asked.lock().unwrap().is_empty());
    gw.stop();
}

#[test]
fn the_tcp_gateway_listens_on_loopback_only() {
    let c = connector();
    let cfg = GatewayConfig { socks: Listen::Loopback("0.0.0.0:0".parse().unwrap()), dns: None, allowed_uid: None, dns_port: 53 };
    assert!(Gateway::start_with(&cfg, c.clone(), None).is_err());
    let cfg = GatewayConfig { socks: Listen::Loopback("127.0.0.1:0".parse().unwrap()), dns: None, allowed_uid: None, dns_port: 53 };
    let mut gw = Gateway::start_with(&cfg, c, None).unwrap();
    let Listen::Loopback(a) = gw.socks.clone() else { panic!() };
    let mut s = TcpStream::connect(a).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(&connect_v4([203, 0, 113, 9], 80)).unwrap();
    let mut r = [0u8; 12];
    s.read_exact(&mut r).unwrap();
    assert_eq!(r[3], REP_OK);
    gw.stop();
    let cfg = GatewayConfig { socks: Listen::Unix(tmp("x")), dns: Some("0.0.0.0:0".parse().unwrap()), allowed_uid: None, dns_port: 53 };
    assert!(Gateway::start_with(&cfg, connector(), Some(&tunnel(vec![]))).is_err(), "the DNS forwarder is loopback only too");
}

fn tunnel(dns: Vec<IpAddr>) -> Tunnel {
    Tunnel { iface: "tun0".into(), ifindex: 7, net_id: 100, addresses: vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()], routes: vec![IpPrefix::default_v4()], dns, search_domains: vec![], mtu: 1280 }
}

/// A DNS server on loopback that answers every A query with 203.0.113.5.
fn dns_server() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = s.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut b = [0u8; 512];
        while let Ok((n, from)) = s.recv_from(&mut b) {
            let mut r = b[..n].to_vec();
            r[2] = 0x81;
            r[3] = 0x80;
            r[7] = 1;
            r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 203, 0, 113, 5]);
            let _ = s.send_to(&r, from);
        }
    });
    port
}

#[test]
fn the_dns_forwarder_asks_the_tunnels_server_and_the_connector_resolves_through_it() {
    let port = dns_server();
    let t = tunnel(vec!["127.0.0.1".parse().unwrap()]);
    let cfg = GatewayConfig { socks: Listen::Unix(tmp("dns.sock")), dns: Some("127.0.0.1:0".parse().unwrap()), allowed_uid: None, dns_port: port };
    let mut gw = Gateway::start(&cfg, &t).unwrap();
    let a = gw.dns.unwrap();
    let c = UdpSocket::bind("127.0.0.1:0").unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let q = rbnet::dns::encode_query(0x4242, "tunnel.test", 1).unwrap();
    c.send_to(&q, a).unwrap();
    let mut b = [0u8; 512];
    let (n, _) = c.recv_from(&mut b).unwrap();
    let r = rbnet::dns::parse_response(&b[..n]).unwrap();
    assert_eq!(r.id, 0x4242);
    assert_eq!(r.answers.len(), 1);
    gw.stop();
    let mut tc = TunnelConnector::new(&t);
    tc.dns_port = port;
    let ips = tc.resolve("tunnel.test").unwrap();
    assert!(ips.contains(&"203.0.113.5".parse().unwrap()), "{ips:?}");
}
