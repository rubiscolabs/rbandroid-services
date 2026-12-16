//! fwmarkd decisions (port of FwmarkServer::processClient on NetdState) and the unix-socket
//! server with fd passing.

use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};

use rbnet::consts::*;
use rbnet::fwmarkd::*;
use rbnet::host::*;
use rbnet::model::*;
use rbnet::netd::*;

const VPN_APP: i32 = 10_050;
const APP: i32 = 10_123;
const OUTSIDE: i32 = 1_020_000; // another user: not in the VPN's range

fn world(secure: bool) -> NetdState {
    let mut st = NetdState::new(Box::new(|n| match n {
        "eth0" => Some(2),
        "tun0" => Some(7),
        _ => None,
    }));
    for op in [
        NetdOp::NetworkCreate { net_id: 100, kind: NativeNetworkKind::Physical },
        NetdOp::NetworkAddInterface { net_id: 100, interface: "eth0".into() },
        NetdOp::NetworkSetDefault { net_id: Some(100) },
        NetdOp::NetworkCreate { net_id: 101, kind: NativeNetworkKind::Virtual { secure, exclude_local_routes: false } },
        NetdOp::NetworkAddInterface { net_id: 101, interface: "tun0".into() },
        NetdOp::NetworkAddUidRanges { net_id: 101, ranges: vec![UidRange { start: 0, stop: 99_999 }] },
        NetdOp::NetworkSetProtect { uid: VPN_APP, allow: true },
    ] {
        st.apply(&op);
    }
    st
}

fn cmd(id: u32, net: u32) -> FwmarkCommand {
    FwmarkCommand::new(id, net, 0, 0)
}

fn mark_of(r: Result<MarkAction, i32>) -> Mark {
    match r.unwrap() {
        MarkAction::Set(m) => Mark(m),
        MarkAction::Keep => panic!("expected a mark"),
    }
}

#[test]
fn struct_layouts() {
    assert_eq!(COMMAND_LEN, 16);
    assert_eq!(CONNECT_INFO_LEN, 36);
    let c = FwmarkCommand::new(SELECT_NETWORK, 100, 10_001, 0xabcd);
    let b = c.to_bytes();
    assert_eq!(FwmarkCommand::parse(&b).unwrap(), c);
    assert!(FwmarkCommand::parse(&b[..15]).is_none());
    let mut a = [0u8; 28];
    a[0..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
    a[8] = 0xfe;
    a[9] = 0x80;
    a[24..28].copy_from_slice(&5u32.to_ne_bytes());
    let ci = ConnectInfo { error: 0, latency_ms: 12, addr: a };
    assert_eq!(ConnectInfo::parse(&ci.to_bytes()).unwrap(), ci);
    assert_eq!(ci.link_local_scope_id(), 5);
    a[9] = 0x00; // not link-local
    assert_eq!(ConnectInfo { error: 0, latency_ms: 0, addr: a }.link_local_scope_id(), 0);
    // which commands carry a destination
    for id in [ON_CONNECT, ON_CONNECT_COMPLETE, ON_SENDTO, ON_SENDMSG, ON_SENDMMSG] {
        assert!(cmd(id, 0).has_destination_address());
    }
    for id in [ON_ACCEPT, SELECT_NETWORK, PROTECT_FROM_VPN, SELECT_FOR_USER, QUERY_USER_ACCESS, TAG_SOCKET, UNTAG_SOCKET] {
        assert!(!cmd(id, 0).has_destination_address());
    }
    assert_eq!([ON_ACCEPT, ON_CONNECT, SELECT_NETWORK, PROTECT_FROM_VPN, SELECT_FOR_USER, QUERY_USER_ACCESS, ON_CONNECT_COMPLETE, TAG_SOCKET, UNTAG_SOCKET, ON_SENDMMSG, ON_SENDMSG, ON_SENDTO], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
}

#[test]
fn mark_bit_layout() {
    let mut m = Mark(0);
    m.set_net_id(100);
    m.set_explicit(true);
    m.set_protected(true);
    m.set_permission(PERMISSION_SYSTEM);
    assert_eq!(m.0, 100 | (1 << 16) | (1 << 17) | (3 << 18));
    assert_eq!((m.net_id(), m.explicit(), m.protected(), m.permission()), (100, true, true, 3));
    m.set_net_id(0xffff_ffff);
    assert_eq!(m.net_id(), 0xffff, "the netId field is 16 bits");
    assert!(m.explicit() && m.protected());
    m.set_explicit(false);
    m.set_protected(false);
    m.set_permission(1);
    assert_eq!(m.0, 0xffff | (1 << 18));
}

#[test]
fn on_connect_marks_the_default_network_with_the_users_permission() {
    let st = world(true);
    let m = mark_of(process(&st, OUTSIDE, &cmd(ON_CONNECT, 0), None, libc::AF_INET, 0, None));
    assert_eq!(m.net_id(), 100);
    assert!(!m.explicit() && !m.protected());
    assert_eq!(m.permission(), PERMISSION_NONE);
    // a system uid gets the system permission bits
    let m = mark_of(process(&st, 1000, &cmd(ON_CONNECT, 0), None, libc::AF_INET6, 0, None));
    assert_eq!(m.permission(), PERMISSION_SYSTEM);
}

#[test]
fn on_connect_secure_vs_bypassable_vpn() {
    // secure VPN: the mark stays the default network; the uid-range rules capture the traffic
    let st = world(true);
    assert_eq!(mark_of(process(&st, APP, &cmd(ON_CONNECT, 0), None, libc::AF_INET, 0, None)).net_id(), 100);
    // bypassable: the VPN's netId goes into the mark
    let st = world(false);
    assert_eq!(mark_of(process(&st, APP, &cmd(ON_CONNECT, 0), None, libc::AF_INET, 0, None)).net_id(), 101);
}

#[test]
fn on_connect_keeps_an_explicit_selection() {
    let st = world(false);
    let mut explicit = Mark(0);
    explicit.set_net_id(100);
    explicit.set_explicit(true);
    let m = mark_of(process(&st, APP, &cmd(ON_CONNECT, 0), None, libc::AF_INET, explicit.0, None));
    assert_eq!(m.net_id(), 100, "an explicit binding is never replaced at connect()");
    assert!(m.explicit());
}

#[test]
fn on_connect_protected_sockets() {
    // FwmarkServer.cpp ON_CONNECT: with the protect bit set, a VPN netId is kept (a proxy acting on
    // behalf of a user under that VPN), any other netId is replaced by the default network's.
    let st = world(false);
    let mut m = Mark(0);
    m.set_net_id(101);
    m.set_protected(true);
    let out = mark_of(process(&st, VPN_APP, &cmd(ON_CONNECT, 0), None, libc::AF_INET, m.0, None));
    assert_eq!(out.net_id(), 101);
    assert!(out.protected());
    // protected socket without a network (the VPN app's): the default network
    let mut m2 = Mark(0);
    m2.set_protected(true);
    let out = mark_of(process(&st, VPN_APP, &cmd(ON_CONNECT, 0), None, libc::AF_INET, m2.0, None));
    assert_eq!((out.net_id(), out.protected()), (100, true), "a protected VPN-app socket leaves through the physical network");
}

#[test]
fn on_connect_link_local_ipv6_uses_the_scope_interface() {
    let st = world(true);
    let mut a = [0u8; 28];
    a[0..2].copy_from_slice(&(libc::AF_INET6 as u16).to_ne_bytes());
    a[8] = 0xfe;
    a[9] = 0x80;
    a[24..28].copy_from_slice(&2u32.to_ne_bytes());
    let ci = ConnectInfo { error: 0, latency_ms: 0, addr: a };
    let m = mark_of(process(&st, APP, &cmd(ON_CONNECT, 0), Some(&ci), libc::AF_INET6, 0, Some("eth0")));
    assert_eq!(m.net_id(), 100);
    // an unknown interface: no network
    let m = mark_of(process(&st, APP, &cmd(ON_CONNECT, 0), Some(&ci), libc::AF_INET6, 0, Some("nope0")));
    assert_eq!(m.net_id(), 0);
}

#[test]
fn select_network() {
    let st = world(true);
    // an app outside the VPN selects the physical network
    let m = mark_of(process(&st, OUTSIDE, &cmd(SELECT_NETWORK, 100), None, libc::AF_INET, 0, None));
    assert_eq!((m.net_id(), m.explicit(), m.protected()), (100, true, false));
    // an app under a secure VPN may not (-EPERM) unless it can protect
    assert_eq!(process(&st, APP, &cmd(SELECT_NETWORK, 100), None, libc::AF_INET, 0, None), Err(-libc::EPERM));
    // ...but may select the VPN itself
    let m = mark_of(process(&st, APP, &cmd(SELECT_NETWORK, 101), None, libc::AF_INET, 0, None));
    assert_eq!(m.net_id(), 101);
    // the VPN app (can protect) may select the physical network, and its socket is protected
    let m = mark_of(process(&st, VPN_APP, &cmd(SELECT_NETWORK, 100), None, libc::AF_INET, 0, None));
    assert_eq!((m.net_id(), m.explicit(), m.protected()), (100, true, true));
    // unknown network
    assert_eq!(process(&st, APP, &cmd(SELECT_NETWORK, 999), None, libc::AF_INET, 0, None), Err(-libc::ENONET));
    // netId 0 clears the selection and the permission
    let mut m = Mark(0);
    m.set_net_id(100);
    m.set_explicit(true);
    m.set_protected(true);
    m.set_permission(3);
    let out = mark_of(process(&st, VPN_APP, &cmd(SELECT_NETWORK, 0), None, libc::AF_INET, m.0, None));
    assert_eq!(out.0, 0);
}

#[test]
fn protect_from_vpn() {
    let st = world(true);
    // the VPN app protects a fresh socket
    let m = mark_of(process(&st, VPN_APP, &cmd(PROTECT_FROM_VPN, 0), None, libc::AF_INET, 0, None));
    assert!(m.protected());
    // another app may not
    assert_eq!(process(&st, APP, &cmd(PROTECT_FROM_VPN, 0), None, libc::AF_INET, 0, None), Err(-libc::EPERM));
    // a system uid may
    assert!(mark_of(process(&st, 1000, &cmd(PROTECT_FROM_VPN, 0), None, libc::AF_INET, 0, None)).protected());
    // connect() then protect(): the implicit VPN netId is reset to the default network
    let mut implicit = Mark(0);
    implicit.set_net_id(101);
    let m = mark_of(process(&st, VPN_APP, &cmd(PROTECT_FROM_VPN, 0), None, libc::AF_INET, implicit.0, None));
    assert_eq!((m.net_id(), m.protected()), (100, true));
    // an explicit VPN selection stays
    let mut expl = Mark(0);
    expl.set_net_id(101);
    expl.set_explicit(true);
    let m = mark_of(process(&st, VPN_APP, &cmd(PROTECT_FROM_VPN, 0), None, libc::AF_INET, expl.0, None));
    assert_eq!(m.net_id(), 101);
}

#[test]
fn select_for_user_and_query_user_access_need_system() {
    let st = world(true);
    let mut c = cmd(SELECT_FOR_USER, 0);
    c.uid = APP as u32;
    assert_eq!(process(&st, APP, &c, None, libc::AF_INET, 0, None), Err(-libc::EPERM));
    let m = mark_of(process(&st, 1000, &c, None, libc::AF_INET, 0, None));
    assert_eq!((m.net_id(), m.protected()), (101, true), "the VPN of that user");
    c.uid = OUTSIDE as u32;
    assert_eq!(mark_of(process(&st, 1000, &c, None, libc::AF_INET, 0, None)).net_id(), 100);
    // QUERY_USER_ACCESS (no fd in the protocol)
    let mut q = cmd(QUERY_USER_ACCESS, 101);
    q.uid = OUTSIDE as u32;
    assert_eq!(process(&st, 1000, &q, None, libc::AF_INET, 0, None), Err(-libc::EPERM), "uid outside the VPN cannot use it");
    q.uid = APP as u32;
    assert_eq!(process(&st, 1000, &q, None, libc::AF_INET, 0, None), Ok(MarkAction::Keep));
    assert_eq!(process(&st, APP, &q, None, libc::AF_INET, 0, None), Err(-libc::EPERM), "only system may ask");
}

#[test]
fn on_accept_adds_the_users_permission() {
    let st = world(true);
    let mut m = Mark(0);
    m.set_net_id(100);
    m.set_permission(PERMISSION_NETWORK);
    // a system user accepting on a socket the kernel marked NETWORK: union = SYSTEM (3)
    let out = mark_of(process(&st, 1000, &cmd(ON_ACCEPT, 0), None, libc::AF_INET, m.0, None));
    assert_eq!(out.permission(), PERMISSION_SYSTEM);
    assert_eq!(out.net_id(), 100);
}

#[test]
fn misc_commands() {
    let st = world(true);
    for id in [ON_SENDTO, ON_SENDMSG, ON_SENDMMSG, TAG_SOCKET, UNTAG_SOCKET] {
        assert_eq!(process(&st, APP, &cmd(id, 0), None, libc::AF_INET, 0x1234, None), Ok(MarkAction::Keep), "cmd {id}");
    }
    assert_eq!(process(&st, APP, &cmd(77, 0), None, libc::AF_INET, 0, None), Err(-libc::EPROTO));
    // only inet sockets are marked
    assert_eq!(process(&st, APP, &cmd(ON_CONNECT, 0), None, libc::AF_UNIX, 0, None), Err(-libc::EAFNOSUPPORT));
    // ON_CONNECT_COMPLETE re-applies the permission
    let m = mark_of(process(&st, 1000, &cmd(ON_CONNECT_COMPLETE, 0), None, libc::AF_INET, 100, None));
    assert_eq!(m.net_id(), 100);
    assert_eq!(m.permission(), PERMISSION_SYSTEM);
}

// ---------------------------------------------------------------- the real server

fn can_set_mark() -> bool {
    // SAFETY: plain socket + setsockopt on our own fd.
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        let v: u32 = 0;
        let r = libc::setsockopt(s, libc::SOL_SOCKET, libc::SO_MARK, &v as *const u32 as *const libc::c_void, 4);
        libc::close(s);
        r == 0
    }
}

fn so_mark(fd: i32) -> u32 {
    let mut v: u32 = 0;
    let mut l = 4 as libc::socklen_t;
    // SAFETY: valid pointer/len for an int option.
    unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_MARK, &mut v as *mut u32 as *mut libc::c_void, &mut l);
    }
    v
}

#[test]
fn server_marks_a_real_socket_over_a_unix_socket_with_fd_passing() {
    if !can_set_mark() {
        eprintln!("skipping: SO_MARK needs CAP_NET_ADMIN");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rbnet-fwmarkd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fwmarkd");
    let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let st = Arc::new(Mutex::new(world(true)));
    let st2 = st.clone();
    std::thread::spawn(move || {
        let _ = serve_listener(l, st2);
    });
    // The test process runs as root (uid 0) in the VM => PERMISSION_SYSTEM; peers are identified by SO_PEERCRED.
    let sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // any AF_INET socket
    let fd = sock.as_raw_fd();
    // ON_CONNECT: default network + the system permission
    let ci = ConnectInfo { error: 0, latency_ms: 0, addr: {
        let mut a = [0u8; 28];
        a[0..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
        a
    } };
    assert_eq!(client_send(&path, &cmd(ON_CONNECT, 0), Some(&ci), Some(fd)).unwrap(), 0);
    let m = Mark(so_mark(fd));
    assert_eq!(m.net_id(), 100);
    assert_eq!(m.permission(), PERMISSION_SYSTEM);
    // SELECT_NETWORK 101 (the VPN): explicit
    assert_eq!(client_send(&path, &cmd(SELECT_NETWORK, 101), None, Some(fd)).unwrap(), 0);
    let m = Mark(so_mark(fd));
    assert_eq!((m.net_id(), m.explicit(), m.protected()), (101, true, true));
    // unknown network: -ENONET and the mark is untouched
    assert_eq!(client_send(&path, &cmd(SELECT_NETWORK, 4242), None, Some(fd)).unwrap(), -libc::ENONET);
    assert_eq!(Mark(so_mark(fd)).net_id(), 101);
    // PROTECT_FROM_VPN
    assert_eq!(client_send(&path, &cmd(SELECT_NETWORK, 0), None, Some(fd)).unwrap(), 0);
    assert_eq!(so_mark(fd), 0);
    assert_eq!(client_send(&path, &cmd(PROTECT_FROM_VPN, 0), None, Some(fd)).unwrap(), 0);
    assert!(Mark(so_mark(fd)).protected());
    // QUERY_USER_ACCESS needs no fd
    let mut q = cmd(QUERY_USER_ACCESS, 101);
    q.uid = APP as u32;
    assert_eq!(client_send(&path, &q, None, None).unwrap(), 0);
    q.uid = OUTSIDE as u32;
    assert_eq!(client_send(&path, &q, None, None).unwrap(), -libc::EPERM);
    // a state change is seen by the next command: drop the default network
    st.lock().unwrap().apply(&NetdOp::NetworkSetDefault { net_id: None });
    assert_eq!(client_send(&path, &cmd(SELECT_NETWORK, 0), None, Some(fd)).unwrap(), 0);
    assert_eq!(client_send(&path, &cmd(ON_CONNECT, 0), Some(&ci), Some(fd)).unwrap(), 0);
    assert_eq!(Mark(so_mark(fd)).net_id(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_rejects_garbage_and_missing_fds() {
    let dir = std::env::temp_dir().join(format!("rbnet-fwmarkd2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fwmarkd");
    let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let st = Arc::new(Mutex::new(world(true)));
    std::thread::spawn(move || {
        let _ = serve_listener(l, st);
    });
    // A command that needs an fd but has none: -EBADF
    assert_eq!(client_send(&path, &cmd(ON_ACCEPT, 0), None, None).unwrap(), -libc::EBADF);
    // wrong length (ON_CONNECT without its ConnectInfo): -EBADMSG
    assert_eq!(client_send(&path, &cmd(ON_CONNECT, 0), None, None).unwrap(), -libc::EBADMSG);
    // a short garbage message
    use std::io::Write;
    let mut s = std::os::unix::net::UnixStream::connect(&path).unwrap();
    s.write_all(&[1, 2, 3]).unwrap();
    let mut r = [0u8; 4];
    use std::io::Read;
    s.read_exact(&mut r).unwrap();
    assert_eq!(i32::from_ne_bytes(r), -libc::EBADMSG);
    // no server at all: the real client assumes success (libnetd_client behaviour: the socket stays unmarked)
    assert_eq!(client_send(&dir.join("absent"), &cmd(ON_CONNECT, 0), None, None).unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
