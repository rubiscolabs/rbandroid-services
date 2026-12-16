//! `fwmarkd` (`/dev/socket/fwmarkd`): the socket-marking server `libnetd_client` talks to.
//!
//! Port of `FwmarkServer::processClient` (system/netd/server/FwmarkServer.cpp) on top of
//! [`NetdState`] (our `NetworkController`). The client side is `FwmarkClient::send`: connect to the
//! socket, `sendmsg` a [`FwmarkCommand`] (+ a [`ConnectInfo`] for commands that carry a destination)
//! with the socket to mark as `SCM_RIGHTS`, then read a 4 byte `int` (0 or -errno).
//!
//! Without this server `libnetd_client` silently skips marking (`FwmarkClient::send` returns 0
//! when it cannot connect), so connect()/socket() keep working but every socket is unmarked: with a
//! VPN up, `protect()` becomes a no-op and the VPN app's own traffic loops into its tun.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};

use crate::consts::*;
use crate::netd::NetdState;

// FwmarkCommand::CmdId (FwmarkCommand.h)
pub const ON_ACCEPT: u32 = 0;
pub const ON_CONNECT: u32 = 1;
pub const SELECT_NETWORK: u32 = 2;
pub const PROTECT_FROM_VPN: u32 = 3;
pub const SELECT_FOR_USER: u32 = 4;
pub const QUERY_USER_ACCESS: u32 = 5;
pub const ON_CONNECT_COMPLETE: u32 = 6;
pub const TAG_SOCKET: u32 = 7;
pub const UNTAG_SOCKET: u32 = 8;
pub const ON_SENDMMSG: u32 = 9;
pub const ON_SENDMSG: u32 = 10;
pub const ON_SENDTO: u32 = 11;

/// `struct FwmarkCommand { CmdId cmdId; unsigned netId; uid_t uid; uint32_t trafficCtrlInfo; }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FwmarkCommand {
    pub cmd_id: u32,
    pub net_id: u32,
    pub uid: u32,
    pub traffic_ctrl_info: u32,
}

pub const COMMAND_LEN: usize = 16;
/// `struct FwmarkConnectInfo { int error; unsigned latencyMs; union { sockaddr; sockaddr_in; sockaddr_in6 } addr; }`
pub const CONNECT_INFO_LEN: usize = 4 + 4 + 28;

impl FwmarkCommand {
    pub fn new(cmd_id: u32, net_id: u32, uid: u32, info: u32) -> FwmarkCommand {
        FwmarkCommand { cmd_id, net_id, uid, traffic_ctrl_info: info }
    }
    pub fn to_bytes(&self) -> [u8; COMMAND_LEN] {
        let mut b = [0u8; COMMAND_LEN];
        b[0..4].copy_from_slice(&self.cmd_id.to_ne_bytes());
        b[4..8].copy_from_slice(&self.net_id.to_ne_bytes());
        b[8..12].copy_from_slice(&self.uid.to_ne_bytes());
        b[12..16].copy_from_slice(&self.traffic_ctrl_info.to_ne_bytes());
        b
    }
    pub fn parse(b: &[u8]) -> Option<FwmarkCommand> {
        if b.len() < COMMAND_LEN {
            return None;
        }
        let u = |o: usize| u32::from_ne_bytes(b[o..o + 4].try_into().unwrap());
        Some(FwmarkCommand { cmd_id: u(0), net_id: u(4), uid: u(8), traffic_ctrl_info: u(12) })
    }
    /// `hasDestinationAddress` (FwmarkServer.cpp:70).
    pub fn has_destination_address(&self) -> bool {
        matches!(self.cmd_id, ON_CONNECT | ON_CONNECT_COMPLETE | ON_SENDMSG | ON_SENDMMSG | ON_SENDTO)
    }
}

/// `FwmarkConnectInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectInfo {
    pub error: i32,
    pub latency_ms: u32,
    /// Raw `sockaddr_in6`-sized union (family at offset 0, native endian).
    pub addr: [u8; 28],
}

impl ConnectInfo {
    pub fn to_bytes(&self) -> [u8; CONNECT_INFO_LEN] {
        let mut b = [0u8; CONNECT_INFO_LEN];
        b[0..4].copy_from_slice(&self.error.to_ne_bytes());
        b[4..8].copy_from_slice(&self.latency_ms.to_ne_bytes());
        b[8..].copy_from_slice(&self.addr);
        b
    }
    pub fn parse(b: &[u8]) -> Option<ConnectInfo> {
        if b.len() < CONNECT_INFO_LEN {
            return None;
        }
        Some(ConnectInfo {
            error: i32::from_ne_bytes(b[0..4].try_into().unwrap()),
            latency_ms: u32::from_ne_bytes(b[4..8].try_into().unwrap()),
            addr: b[8..36].try_into().unwrap(),
        })
    }
    pub fn family(&self) -> u16 {
        u16::from_ne_bytes([self.addr[0], self.addr[1]])
    }
    /// `sin6_scope_id` when the destination is a link-local IPv6 address (else 0).
    pub fn link_local_scope_id(&self) -> u32 {
        if self.family() == libc::AF_INET6 as u16 {
            let a = &self.addr[8..24];
            if a[0] == 0xfe && (a[1] & 0xc0) == 0x80 {
                return u32::from_ne_bytes(self.addr[24..28].try_into().unwrap());
            }
        }
        0
    }
}

/// The `Fwmark` bit layout of a socket mark (Fwmark.h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mark(pub u32);

impl Mark {
    pub fn net_id(&self) -> u32 {
        self.0 & FWMARK_NET_ID_MASK
    }
    pub fn set_net_id(&mut self, n: u32) {
        self.0 = (self.0 & !FWMARK_NET_ID_MASK) | (n & FWMARK_NET_ID_MASK);
    }
    pub fn explicit(&self) -> bool {
        self.0 & FWMARK_EXPLICIT != 0
    }
    pub fn set_explicit(&mut self, v: bool) {
        self.0 = if v { self.0 | FWMARK_EXPLICIT } else { self.0 & !FWMARK_EXPLICIT };
    }
    pub fn protected(&self) -> bool {
        self.0 & FWMARK_PROTECTED != 0
    }
    pub fn set_protected(&mut self, v: bool) {
        self.0 = if v { self.0 | FWMARK_PROTECTED } else { self.0 & !FWMARK_PROTECTED };
    }
    pub fn permission(&self) -> u32 {
        (self.0 & FWMARK_PERMISSION_MASK) >> FWMARK_PERMISSION_SHIFT
    }
    pub fn set_permission(&mut self, p: u32) {
        self.0 = (self.0 & !FWMARK_PERMISSION_MASK) | ((p & 3) << FWMARK_PERMISSION_SHIFT);
    }
}

/// What `processClient` wants done with the socket: set this mark, or leave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkAction {
    Set(u32),
    Keep,
}

/// The decision core of `FwmarkServer::processClient`. `family` is the socket's `SO_DOMAIN`,
/// `mark` its current `SO_MARK`, `scope_ifname` the interface of a link-local IPv6 destination's
/// scope id (resolved by the caller). `Err` is the negative errno sent to the client.
pub fn process(state: &NetdState, uid: i32, cmd: &FwmarkCommand, info: Option<&ConnectInfo>, family: i32, mark: u32, scope_ifname: Option<&str>) -> Result<MarkAction, i32> {
    let mut permission = state.permission_for_user(uid);
    if cmd.cmd_id == QUERY_USER_ACCESS {
        if (permission & PERMISSION_SYSTEM) != PERMISSION_SYSTEM {
            return Err(-libc::EPERM);
        }
        let r = state.check_user_network_access(cmd.uid as i32, cmd.net_id as i32);
        return if r == 0 { Ok(MarkAction::Keep) } else { Err(r) };
    }
    if family != libc::AF_INET && family != libc::AF_INET6 {
        return Err(-libc::EAFNOSUPPORT);
    }
    let mut m = Mark(mark);
    match cmd.cmd_id {
        ON_ACCEPT => {
            // The kernel marked the netId and the permission bits at accept; add the user's.
            permission |= m.permission();
        }
        ON_CONNECT => {
            if !m.explicit() {
                let ll_scope = info.map_or(0, |i| i.link_local_scope_id());
                if family == libc::AF_INET6 && ll_scope != 0 {
                    m.set_net_id(scope_ifname.and_then(|n| state.network_for_interface(n)).unwrap_or(0) as u32);
                } else if !m.protected() {
                    m.set_net_id(state.network_for_connect(uid) as u32);
                } else if !state.is_virtual_network(m.net_id() as i32) {
                    m.set_net_id(state.default_network().unwrap_or(0) as u32);
                }
            }
        }
        ON_CONNECT_COMPLETE => {}
        ON_SENDMMSG | ON_SENDMSG | ON_SENDTO => return Ok(MarkAction::Keep),
        SELECT_NETWORK => {
            m.set_net_id(cmd.net_id);
            if cmd.net_id == 0 {
                m.set_explicit(false);
                m.set_protected(false);
                permission = PERMISSION_NONE;
            } else {
                let r = state.check_user_network_access(uid, cmd.net_id as i32);
                if r != 0 {
                    return Err(r);
                }
                m.set_explicit(true);
                m.set_protected(state.can_protect(uid));
            }
        }
        PROTECT_FROM_VPN => {
            if !state.can_protect(uid) {
                return Err(-libc::EPERM);
            }
            // A connect()-then-protect() VPN app got the VPN netId implicitly: reset it.
            if !m.explicit() && state.is_virtual_network(m.net_id() as i32) {
                m.set_net_id(state.default_network().unwrap_or(0) as u32);
            }
            m.set_protected(true);
            permission |= m.permission();
        }
        SELECT_FOR_USER => {
            if (permission & PERMISSION_SYSTEM) != PERMISSION_SYSTEM {
                return Err(-libc::EPERM);
            }
            m.set_net_id(state.network_for_user(cmd.uid as i32) as u32);
            m.set_protected(true);
        }
        // Traffic accounting tags need the BPF `netd_updatable` library: accepted, not applied.
        TAG_SOCKET | UNTAG_SOCKET => return Ok(MarkAction::Keep),
        _ => return Err(-libc::EPROTO),
    }
    m.set_permission(permission);
    Ok(MarkAction::Set(m.0))
}

// ---------------------------------------------------------------- fd passing + the server

/// `recvmsg` with at most one `SCM_RIGHTS` fd.
pub fn recv_with_fd(sock: RawFd, buf: &mut [u8]) -> io::Result<(usize, Option<OwnedFd>)> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
    let mut cbuf = [0u8; 64];
    // SAFETY: msghdr is plain old data; zero is a valid initial value.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cbuf.len() as _;
    // SAFETY: `msg` points at live buffers for the duration of the call.
    let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut fd = None;
    // SAFETY: walking the control messages the kernel just filled in.
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let p = libc::CMSG_DATA(c) as *const i32;
                let f = std::ptr::read_unaligned(p);
                if fd.is_none() {
                    fd = Some(OwnedFd::from_raw_fd(f));
                } else {
                    libc::close(f);
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    Ok((n as usize, fd))
}

/// `sendmsg` with an optional `SCM_RIGHTS` fd (the `FwmarkClient::send` side).
pub fn send_with_fd(sock: RawFd, data: &[u8], fd: Option<RawFd>) -> io::Result<()> {
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut libc::c_void, iov_len: data.len() };
    // SAFETY: CMSG_SPACE is a pure size computation.
    let space = unsafe { libc::CMSG_SPACE(4) } as usize;
    let mut cbuf = vec![0u8; space];
    // SAFETY: msghdr is plain old data; zero is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    if let Some(f) = fd {
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = space as _;
        // SAFETY: the control buffer is large enough for one fd; pointers come from CMSG_* on it.
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut i32, f);
        }
    }
    // SAFETY: `msg` points at live buffers.
    let n = unsafe { libc::sendmsg(sock, &msg, 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn getsockopt_int(fd: RawFd, level: i32, name: i32) -> io::Result<i32> {
    let mut v: i32 = 0;
    let mut l = 4 as libc::socklen_t;
    // SAFETY: valid pointer/length for an int option.
    let r = unsafe { libc::getsockopt(fd, level, name, &mut v as *mut i32 as *mut libc::c_void, &mut l) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(v) }
}

/// Handle one client connection exactly like `FwmarkServer::onDataAvailable`: always answer
/// with an int, then close.
pub fn serve_one(stream: &UnixStream, state: &Mutex<NetdState>) -> io::Result<()> {
    let sock = stream.as_raw_fd();
    let peer = crate::dnsproxyd::peer_uid(sock);
    let mut buf = [0u8; COMMAND_LEN + CONNECT_INFO_LEN + 8];
    let result: i32 = match recv_with_fd(sock, &mut buf) {
        Err(e) => -e.raw_os_error().unwrap_or(libc::EIO),
        Ok((0, _)) => -libc::ESHUTDOWN,
        Ok((n, fd)) => {
            let cmd = FwmarkCommand::parse(&buf[..n]);
            match cmd {
                None => -libc::EBADMSG,
                Some(cmd) => {
                    let expected = COMMAND_LEN + if cmd.has_destination_address() { CONNECT_INFO_LEN } else { 0 };
                    if n != expected {
                        -libc::EBADMSG
                    } else {
                        let info = if cmd.has_destination_address() { ConnectInfo::parse(&buf[COMMAND_LEN..n]) } else { None };
                        run_command(state, peer, &cmd, info.as_ref(), fd)
                    }
                }
            }
        }
    };
    // SAFETY: writing 4 bytes from a live i32 to an open socket.
    unsafe {
        libc::send(sock, &result as *const i32 as *const libc::c_void, 4, libc::MSG_NOSIGNAL);
    }
    Ok(())
}

fn run_command(state: &Mutex<NetdState>, uid: i32, cmd: &FwmarkCommand, info: Option<&ConnectInfo>, fd: Option<OwnedFd>) -> i32 {
    if cmd.cmd_id == QUERY_USER_ACCESS {
        let st = state.lock().unwrap();
        return match process(&st, uid, cmd, info, libc::AF_INET, 0, None) {
            Ok(_) => 0,
            Err(e) => e,
        };
    }
    let Some(fd) = fd else { return -libc::EBADF };
    let raw = fd.as_raw_fd();
    let family = match getsockopt_int(raw, libc::SOL_SOCKET, libc::SO_DOMAIN) {
        Ok(f) => f,
        Err(e) => return -e.raw_os_error().unwrap_or(libc::EIO),
    };
    let mark = match getsockopt_int(raw, libc::SOL_SOCKET, libc::SO_MARK) {
        Ok(f) => f as u32,
        Err(e) => return -e.raw_os_error().unwrap_or(libc::EIO),
    };
    let scope_name = info.map(|i| i.link_local_scope_id()).filter(|s| *s != 0).and_then(|idx| {
        let mut b = [0 as libc::c_char; libc::IF_NAMESIZE];
        // SAFETY: `b` has IF_NAMESIZE bytes as if_indextoname requires.
        let p = unsafe { libc::if_indextoname(idx, b.as_mut_ptr()) };
        if p.is_null() {
            None
        } else {
            // SAFETY: if_indextoname NUL-terminated the buffer.
            Some(unsafe { std::ffi::CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned())
        }
    });
    let r = {
        let st = state.lock().unwrap();
        process(&st, uid, cmd, info, family, mark, scope_name.as_deref())
    };
    match r {
        Err(e) => e,
        Ok(MarkAction::Keep) => 0,
        Ok(MarkAction::Set(m)) => {
            // SAFETY: setting SO_MARK with a u32 on an fd we hold.
            let rc = unsafe { libc::setsockopt(raw, libc::SOL_SOCKET, libc::SO_MARK, &m as *const u32 as *const libc::c_void, 4) };
            if rc < 0 { -io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO) } else { 0 }
        }
    }
}

/// Serve the listener: one thread per connection (connections are one command long).
pub fn serve_listener(listener: UnixListener, state: Arc<Mutex<NetdState>>) -> io::Result<()> {
    for c in listener.incoming() {
        let s = c?;
        let st = state.clone();
        std::thread::spawn(move || {
            let _ = serve_one(&s, &st);
        });
    }
    Ok(())
}

/// The client side (`FwmarkClient::send`): returns what the server answered (0 or -errno).
/// Like the real client, an unreachable server is "no error".
pub fn client_send(path: &std::path::Path, cmd: &FwmarkCommand, info: Option<&ConnectInfo>, fd: Option<RawFd>) -> io::Result<i32> {
    let s = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(_) => return Ok(0),
    };
    let mut data = cmd.to_bytes().to_vec();
    if let Some(i) = info {
        data.extend_from_slice(&i.to_bytes());
    }
    send_with_fd(s.as_raw_fd(), &data, if cmd.cmd_id == QUERY_USER_ACCESS { None } else { fd })?;
    let mut r = [0u8; 4];
    // SAFETY: reading into a 4 byte stack buffer.
    let n = unsafe { libc::recv(s.as_raw_fd(), r.as_mut_ptr() as *mut libc::c_void, 4, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(i32::from_ne_bytes(r))
}
