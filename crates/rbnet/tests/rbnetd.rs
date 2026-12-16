//! `Rbnetd`: the daemon object wiring NetdState, the kernel and the two sockets together.

use std::io::{Read, Write};

use rbnet::consts::*;
use rbnet::fwmarkd::*;
use rbnet::host::*;
use rbnet::rbnetd::Rbnetd;
use rbnet::rtnl::*;

fn dry() -> Rbnetd {
    Rbnetd::new(Box::new(|n| if n == "eth0" { Some(2) } else { None }), false).unwrap()
}

#[test]
fn apply_returns_the_plan_without_touching_the_kernel() {
    let d = dry();
    let ops = d
        .apply(&[
            NetdOp::NetworkCreate { net_id: 100, kind: NativeNetworkKind::Physical },
            NetdOp::NetworkAddInterface { net_id: 100, interface: "eth0".into() },
            NetdOp::NetworkSetDefault { net_id: Some(100) },
        ])
        .unwrap();
    assert!(ops.iter().any(|o| matches!(o, RtOp::AddRule(r) if r.priority == 31000)));
    assert_eq!(d.state.lock().unwrap().default_network(), Some(100));
    // refresh with nothing new is empty
    assert!(d.refresh().unwrap().is_empty());
}

#[test]
fn serves_dnsproxyd_and_fwmarkd_sockets() {
    let d = dry();
    d.apply(&[NetdOp::NetworkCreate { net_id: 100, kind: NativeNetworkKind::Physical }, NetdOp::NetworkAddInterface { net_id: 100, interface: "eth0".into() }, NetdOp::NetworkSetDefault { net_id: Some(100) }])
        .unwrap();
    let dir = std::env::temp_dir().join(format!("rbnet-rbnetd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (fw, dns) = d.serve(&dir).unwrap();
    // dnsproxyd answers numeric hosts without any network
    let mut c = std::os::unix::net::UnixStream::connect(&dns).unwrap();
    c.write_all(b"getaddrinfo 192.0.2.7 8080 0 0 1 6 0\0").unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    assert_eq!(&out[..4], b"222\0");
    assert!(out.windows(4).any(|w| w == [192, 0, 2, 7]));
    // getdnsnetid goes through the network table: netid 0 -> the default network
    let mut c = std::os::unix::net::UnixStream::connect(&dns).unwrap();
    c.write_all(b"getdnsnetid 0\0").unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    assert_eq!(&out[4..8], &100u32.to_be_bytes());
    // fwmarkd: a QUERY_USER_ACCESS from a system client (root here) about the network
    let mut q = FwmarkCommand::new(QUERY_USER_ACCESS, 100, 10_123, 0);
    assert_eq!(client_send(&fw, &q, None, None).unwrap(), 0);
    q.net_id = 999;
    assert_eq!(client_send(&fw, &q, None, None).unwrap(), -libc::ENONET);
    let _ = std::fs::remove_dir_all(&dir);
}
