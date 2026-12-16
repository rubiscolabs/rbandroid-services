//! A minimal rtnetlink client: message encoding (pure, golden-tested) and a tiny socket wrapper.
//!
//! The rule encoding mirrors netd's `modifyIpRule` (system/netd/server/RouteController.cpp:268):
//! `nlmsghdr`, `fib_rule_hdr{action}`, then the attributes in the order
//! `FRA_PRIORITY, FRA_TABLE, FRA_FWMARK, FRA_FWMASK, FRA_UID_RANGE, FRA_IIFNAME, FRA_OIFNAME`
//! (the mark/mask only when the mask is non-zero), sent once for `AF_INET` and once for `AF_INET6`.

use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::model::{IpPrefix, LinkAddress, RTN_UNICAST};

// ---- netlink / rtnetlink constants (linux/netlink.h, rtnetlink.h, fib_rules.h, if_addr.h) ----
pub const NLM_F_REQUEST: u16 = 0x1;
pub const NLM_F_ACK: u16 = 0x4;
pub const NLM_F_ROOT: u16 = 0x100;
pub const NLM_F_MATCH: u16 = 0x200;
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;
pub const NLM_F_EXCL: u16 = 0x200;
pub const NLM_F_CREATE: u16 = 0x400;
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const RTM_NEWLINK: u16 = 16;
pub const RTM_DELLINK: u16 = 17;
pub const RTM_GETLINK: u16 = 18;
pub const RTM_NEWADDR: u16 = 20;
pub const RTM_DELADDR: u16 = 21;
pub const RTM_GETADDR: u16 = 22;
pub const RTM_NEWROUTE: u16 = 24;
pub const RTM_DELROUTE: u16 = 25;
pub const RTM_GETROUTE: u16 = 26;
pub const RTM_NEWRULE: u16 = 32;
pub const RTM_DELRULE: u16 = 33;
pub const RTM_GETRULE: u16 = 34;

pub const FRA_DST: u16 = 1;
pub const FRA_IIFNAME: u16 = 3;
pub const FRA_PRIORITY: u16 = 6;
pub const FRA_FWMARK: u16 = 10;
pub const FRA_TABLE: u16 = 15;
pub const FRA_FWMASK: u16 = 16;
pub const FRA_OIFNAME: u16 = 17;
pub const FRA_UID_RANGE: u16 = 20;
pub const FR_ACT_TO_TBL: u8 = 1;
pub const FR_ACT_UNREACHABLE: u8 = 7;
pub const FR_ACT_PROHIBIT: u8 = 8;

pub const RTA_DST: u16 = 1;
pub const RTA_SRC: u16 = 2;
pub const RTA_IIF: u16 = 3;
pub const RTA_OIF: u16 = 4;
pub const RTA_GATEWAY: u16 = 5;
pub const RTA_PRIORITY: u16 = 6;
pub const RTA_METRICS: u16 = 8;
pub const RTA_TABLE: u16 = 15;
pub const RTA_MARK: u16 = 16;
pub const RTA_UID: u16 = 25;
pub const RTAX_MTU: u16 = 2;
pub const RTPROT_STATIC: u8 = 4;
pub const SCOPE_UNIVERSE: u8 = 0;
pub const SCOPE_LINK: u8 = 253;
pub const RT_TABLE_MAIN: u32 = 254;

pub const IFA_ADDRESS: u16 = 1;
pub const IFA_LOCAL: u16 = 2;
pub const IFLA_IFNAME: u16 = 3;
pub const IFLA_MTU: u16 = 4;
pub const IFF_UP: u32 = 1;

pub const AF_INET: u8 = 2;
pub const AF_INET6: u8 = 10;

/// `NLA_ALIGN`.
fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// What a rule does when it matches (`fib_rule_hdr.action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleAction {
    ToTable(u32),
    Unreachable,
    Prohibit,
}

/// An `ip rule` (netd's `modifyIpRule` arguments). `mask == 0` means "no fwmark match".
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuleSpec {
    pub priority: u32,
    pub action: RuleAction,
    pub fwmark: u32,
    pub mask: u32,
    pub iif: Option<String>,
    pub oif: Option<String>,
    /// Inclusive uid range.
    pub uid_range: Option<(u32, u32)>,
    /// `to PREFIX` (`FRA_DST`); `None` = any destination. A rule with a destination exists for one family only.
    pub dst: Option<IpPrefix>,
}

impl RuleSpec {
    pub fn table(priority: u32, table: u32) -> RuleSpec {
        RuleSpec { priority, action: RuleAction::ToTable(table), fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None }
    }
}

/// A route in a table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RouteSpec {
    pub table: u32,
    pub dst: IpPrefix,
    pub gateway: Option<IpAddr>,
    pub oif: u32,
    pub mtu: Option<u32>,
    pub route_type: u8,
}

/// The kernel changes the planner asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtOp {
    /// Applied to both IPv4 and IPv6, like netd.
    AddRule(RuleSpec),
    DelRule(RuleSpec),
    AddRoute(RouteSpec),
    DelRoute(RouteSpec),
}

struct Builder {
    buf: Vec<u8>,
}

impl Builder {
    /// `nlmsghdr` + fixed payload (the length is patched by `finish`).
    fn new(ty: u16, flags: u16, seq: u32, fixed: &[u8]) -> Builder {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&ty.to_ne_bytes());
        buf.extend_from_slice(&flags.to_ne_bytes());
        buf.extend_from_slice(&seq.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(fixed);
        Builder { buf }
    }
    fn attr(&mut self, ty: u16, data: &[u8]) {
        let len = 4 + data.len();
        self.buf.extend_from_slice(&(len as u16).to_ne_bytes());
        self.buf.extend_from_slice(&ty.to_ne_bytes());
        self.buf.extend_from_slice(data);
        let pad = align4(len) - len;
        self.buf.extend(std::iter::repeat(0u8).take(pad));
    }
    fn attr_u32(&mut self, ty: u16, v: u32) {
        self.attr(ty, &v.to_ne_bytes());
    }
    fn attr_str(&mut self, ty: u16, s: &str) {
        let mut d = s.as_bytes().to_vec();
        d.push(0);
        self.attr(ty, &d);
    }
    fn finish(mut self) -> Vec<u8> {
        let l = self.buf.len() as u32;
        self.buf[0..4].copy_from_slice(&l.to_ne_bytes());
        self.buf
    }
}

/// `NETLINK_RULE_CREATE_FLAGS` / `NETLINK_REQUEST_FLAGS` of netd.
pub fn rule_flags(add: bool) -> u16 {
    if add { NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL } else { NLM_F_REQUEST | NLM_F_ACK }
}

/// Encode an `RTM_NEWRULE` / `RTM_DELRULE` for one family (`AF_INET` or `AF_INET6`).
pub fn encode_rule(family: u8, add: bool, seq: u32, r: &RuleSpec) -> Vec<u8> {
    // struct fib_rule_hdr { u8 family, dst_len, src_len, tos, table, res1, res2, action; u32 flags }
    let action = match r.action {
        RuleAction::ToTable(_) => FR_ACT_TO_TBL,
        RuleAction::Unreachable => FR_ACT_UNREACHABLE,
        RuleAction::Prohibit => FR_ACT_PROHIBIT,
    };
    let mut hdr = [0u8; 12];
    hdr[0] = family;
    if let Some(d) = &r.dst {
        hdr[1] = d.prefix_length();
    }
    hdr[7] = action;
    let mut b = Builder::new(if add { RTM_NEWRULE } else { RTM_DELRULE }, rule_flags(add), seq, &hdr);
    b.attr_u32(FRA_PRIORITY, r.priority);
    if let RuleAction::ToTable(t) = r.action {
        if t != 0 {
            b.attr_u32(FRA_TABLE, t);
        }
    }
    if r.mask != 0 {
        b.attr_u32(FRA_FWMARK, r.fwmark);
        b.attr_u32(FRA_FWMASK, r.mask);
    }
    if let Some(d) = &r.dst {
        b.attr(FRA_DST, &addr_bytes(d.address()));
    }
    if let Some((s, e)) = r.uid_range {
        let mut d = [0u8; 8];
        d[..4].copy_from_slice(&s.to_ne_bytes());
        d[4..].copy_from_slice(&e.to_ne_bytes());
        b.attr(FRA_UID_RANGE, &d);
    }
    if let Some(i) = &r.iif {
        b.attr_str(FRA_IIFNAME, i);
    }
    if let Some(o) = &r.oif {
        b.attr_str(FRA_OIFNAME, o);
    }
    b.finish()
}

fn addr_bytes(a: IpAddr) -> Vec<u8> {
    match a {
        IpAddr::V4(v) => v.octets().to_vec(),
        IpAddr::V6(v) => v.octets().to_vec(),
    }
}

/// `RTM_NEWADDR` / `RTM_DELADDR`.
pub fn encode_addr(add: bool, seq: u32, ifindex: u32, a: &LinkAddress) -> Vec<u8> {
    // struct ifaddrmsg { u8 family, prefixlen, flags, scope; u32 index }
    let family = if a.address.is_ipv4() { AF_INET } else { AF_INET6 };
    let mut f = [0u8; 8];
    f[0] = family;
    f[1] = a.prefix_length;
    f[2] = (a.flags & 0xff) as u8;
    f[3] = a.scope as u8;
    f[4..].copy_from_slice(&ifindex.to_ne_bytes());
    let flags = if add { NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL } else { NLM_F_REQUEST | NLM_F_ACK };
    let mut b = Builder::new(if add { RTM_NEWADDR } else { RTM_DELADDR }, flags, seq, &f);
    let bytes = addr_bytes(a.address);
    b.attr(IFA_LOCAL, &bytes);
    b.attr(IFA_ADDRESS, &bytes);
    b.finish()
}

/// `RTM_NEWLINK` changing the MTU and/or the up flag of an existing link.
pub fn encode_link_set(seq: u32, ifindex: u32, mtu: Option<u32>, up: Option<bool>) -> Vec<u8> {
    // struct ifinfomsg { u8 family, pad; u16 type; i32 index; u32 flags, change }
    let mut f = [0u8; 16];
    f[4..8].copy_from_slice(&(ifindex as i32).to_ne_bytes());
    if let Some(u) = up {
        f[8..12].copy_from_slice(&(if u { IFF_UP } else { 0 }).to_ne_bytes());
        f[12..16].copy_from_slice(&IFF_UP.to_ne_bytes());
    }
    let mut b = Builder::new(RTM_NEWLINK, NLM_F_REQUEST | NLM_F_ACK, seq, &f);
    if let Some(m) = mtu {
        b.attr_u32(IFLA_MTU, m);
    }
    b.finish()
}

/// `RTM_NEWROUTE` / `RTM_DELROUTE` (netd `modifyIpRoute`: protocol static, scope link when
/// there is no gateway).
pub fn encode_route(add: bool, seq: u32, r: &RouteSpec) -> Vec<u8> {
    // struct rtmsg { u8 family, dst_len, src_len, tos, table, protocol, scope, type; u32 flags }
    let family = if r.dst.is_ipv4() { AF_INET } else { AF_INET6 };
    let mut f = [0u8; 12];
    f[0] = family;
    f[1] = r.dst.prefix_length();
    f[4] = if r.table < 256 { r.table as u8 } else { 0 };
    f[5] = RTPROT_STATIC;
    f[6] = if r.gateway.is_some() || r.route_type != RTN_UNICAST { SCOPE_UNIVERSE } else { SCOPE_LINK };
    f[7] = r.route_type;
    let flags = if add { NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL } else { NLM_F_REQUEST | NLM_F_ACK };
    let mut b = Builder::new(if add { RTM_NEWROUTE } else { RTM_DELROUTE }, flags, seq, &f);
    b.attr_u32(RTA_TABLE, r.table);
    if r.dst.prefix_length() > 0 {
        b.attr(RTA_DST, &addr_bytes(r.dst.address()));
    }
    if r.oif != 0 {
        b.attr_u32(RTA_OIF, r.oif);
    }
    if let Some(g) = r.gateway {
        b.attr(RTA_GATEWAY, &addr_bytes(g));
    }
    if let Some(m) = r.mtu {
        // RTA_METRICS { RTAX_MTU }
        let mut n = Vec::new();
        n.extend_from_slice(&8u16.to_ne_bytes());
        n.extend_from_slice(&RTAX_MTU.to_ne_bytes());
        n.extend_from_slice(&m.to_ne_bytes());
        b.attr(RTA_METRICS, &n);
    }
    b.finish()
}

/// `RTM_GETROUTE` for a single destination: what `ip route get DST uid U mark M` asks. The kernel
/// answers with the route it would use for locally generated traffic, going through the ip rules.
pub fn encode_route_get(seq: u32, dst: IpAddr, uid: Option<u32>, mark: u32, oif: Option<u32>) -> Vec<u8> {
    encode_route_get_from(seq, dst, None, None, uid, mark, oif)
}

/// `RTM_GETROUTE` for a *forwarded* packet (`ip route get DST from SRC iif IIF`).
pub fn encode_route_get_from(seq: u32, dst: IpAddr, src: Option<IpAddr>, iif: Option<u32>, uid: Option<u32>, mark: u32, oif: Option<u32>) -> Vec<u8> {
    let (family, bits) = if dst.is_ipv4() { (AF_INET, 32u8) } else { (AF_INET6, 128u8) };
    let mut f = [0u8; 12];
    f[0] = family;
    f[1] = bits;
    let mut b = Builder::new(RTM_GETROUTE, NLM_F_REQUEST, seq, &f);
    b.attr(RTA_DST, &addr_bytes(dst));
    if let Some(s) = src {
        b.attr(RTA_SRC, &addr_bytes(s));
        // rtm_src_len
        b.buf[16 + 2] = bits;
    }
    if let Some(i) = iif {
        b.attr_u32(RTA_IIF, i);
    }
    if mark != 0 {
        b.attr_u32(RTA_MARK, mark);
    }
    if let Some(u) = uid {
        b.attr_u32(RTA_UID, u);
    }
    if let Some(o) = oif {
        b.attr_u32(RTA_OIF, o);
    }
    b.finish()
}

/// A dump request (`NLM_F_DUMP`) for rules/addresses/routes/links of a family.
pub fn encode_dump(ty: u16, seq: u32, family: u8) -> Vec<u8> {
    let fixed_len = match ty {
        RTM_GETLINK => 16,
        RTM_GETADDR => 8,
        _ => 12,
    };
    let mut f = vec![0u8; fixed_len];
    f[0] = family;
    Builder::new(ty, NLM_F_REQUEST | NLM_F_DUMP, seq, &f).finish()
}

// ---------------------------------------------------------------- decoding (for dumps)

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap())
}
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_ne_bytes(b[o..o + 2].try_into().unwrap())
}

/// The `(type, payload)` of every attribute starting at `b`.
pub fn parse_attrs(mut b: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    while b.len() >= 4 {
        let len = u16_at(b, 0) as usize;
        let ty = u16_at(b, 2) & 0x3fff;
        if len < 4 || len > b.len() {
            break;
        }
        out.push((ty, b[4..len].to_vec()));
        let adv = align4(len).min(b.len());
        b = &b[adv..];
    }
    out
}

/// Split a receive buffer in netlink messages: `(type, flags, seq, payload)`.
pub fn split_messages(mut b: &[u8]) -> Vec<(u16, u16, u32, Vec<u8>)> {
    let mut out = Vec::new();
    while b.len() >= 16 {
        let len = u32_at(b, 0) as usize;
        if len < 16 || len > b.len() {
            break;
        }
        out.push((u16_at(b, 4), u16_at(b, 6), u32_at(b, 8), b[16..len].to_vec()));
        let adv = align4(len).min(b.len());
        b = &b[adv..];
    }
    out
}

/// Decode an `RTM_NEWRULE` payload (after the nlmsghdr) into `(family, RuleSpec)`.
pub fn decode_rule(payload: &[u8]) -> Option<(u8, RuleSpec)> {
    if payload.len() < 12 {
        return None;
    }
    let family = payload[0];
    let dst_len = payload[1];
    let action = payload[7];
    let mut table = payload[4] as u32;
    let mut spec = RuleSpec { priority: 0, action: RuleAction::Unreachable, fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None };
    for (ty, d) in parse_attrs(&payload[12..]) {
        match ty {
            FRA_PRIORITY => spec.priority = u32_at(&d, 0),
            FRA_DST => spec.dst = ip_from(family, &d).and_then(|a| IpPrefix::new(a, dst_len)),
            FRA_TABLE => table = u32_at(&d, 0),
            FRA_FWMARK => spec.fwmark = u32_at(&d, 0),
            FRA_FWMASK => spec.mask = u32_at(&d, 0),
            FRA_UID_RANGE if d.len() >= 8 => spec.uid_range = Some((u32_at(&d, 0), u32_at(&d, 4))),
            FRA_IIFNAME => spec.iif = Some(cstr(&d)),
            FRA_OIFNAME => spec.oif = Some(cstr(&d)),
            _ => {}
        }
    }
    spec.action = match action {
        FR_ACT_TO_TBL => RuleAction::ToTable(table),
        FR_ACT_PROHIBIT => RuleAction::Prohibit,
        _ => RuleAction::Unreachable,
    };
    // The kernel reports mask 0xffffffff-less rules with fwmark 0/mask 0 when unset.
    Some((family, spec))
}

fn cstr(d: &[u8]) -> String {
    let end = d.iter().position(|c| *c == 0).unwrap_or(d.len());
    String::from_utf8_lossy(&d[..end]).into_owned()
}

/// Decode an `RTM_NEWADDR` payload: `(ifindex, LinkAddress)`.
pub fn decode_addr(payload: &[u8]) -> Option<(u32, LinkAddress)> {
    if payload.len() < 8 {
        return None;
    }
    let family = payload[0];
    let plen = payload[1];
    let idx = u32_at(payload, 4);
    let mut addr = None;
    for (ty, d) in parse_attrs(&payload[8..]) {
        if ty == IFA_ADDRESS || ty == IFA_LOCAL {
            let a = ip_from(family, &d)?;
            if ty == IFA_LOCAL || addr.is_none() {
                addr = Some(a);
            }
        }
    }
    Some((idx, LinkAddress::new(addr?, plen)))
}

fn ip_from(family: u8, d: &[u8]) -> Option<IpAddr> {
    match (family, d.len()) {
        (AF_INET, 4) => Some(IpAddr::from(<[u8; 4]>::try_from(d).ok()?)),
        (AF_INET6, 16) => Some(IpAddr::from(<[u8; 16]>::try_from(d).ok()?)),
        _ => None,
    }
}

/// Decode an `RTM_NEWROUTE` payload.
pub fn decode_route(payload: &[u8]) -> Option<RouteSpec> {
    if payload.len() < 12 {
        return None;
    }
    let family = payload[0];
    let dst_len = payload[1];
    let mut table = payload[4] as u32;
    let rtype = payload[7];
    let (mut dst, mut gw, mut oif, mut mtu) = (None, None, 0, None);
    for (ty, d) in parse_attrs(&payload[12..]) {
        match ty {
            RTA_TABLE => table = u32_at(&d, 0),
            RTA_DST => dst = ip_from(family, &d),
            RTA_GATEWAY => gw = ip_from(family, &d),
            RTA_OIF => oif = u32_at(&d, 0),
            RTA_METRICS => {
                for (t2, d2) in parse_attrs(&d) {
                    if t2 == RTAX_MTU {
                        mtu = Some(u32_at(&d2, 0));
                    }
                }
            }
            _ => {}
        }
    }
    let dst = dst.unwrap_or(if family == AF_INET { IpAddr::from([0u8; 4]) } else { IpAddr::from([0u8; 16]) });
    Some(RouteSpec { table, dst: IpPrefix::new(dst, dst_len)?, gateway: gw, oif, mtu, route_type: rtype })
}

/// Decode an `RTM_NEWLINK`/`RTM_DELLINK` payload: `(ifindex, flags, name, mtu)`.
pub fn decode_link(payload: &[u8]) -> Option<(u32, u32, String, Option<u32>)> {
    if payload.len() < 16 {
        return None;
    }
    let idx = u32_at(payload, 4);
    let flags = u32_at(payload, 8);
    let mut name = String::new();
    let mut mtu = None;
    for (ty, d) in parse_attrs(&payload[16..]) {
        match ty {
            IFLA_IFNAME => name = cstr(&d),
            IFLA_MTU => mtu = Some(u32_at(&d, 0)),
            _ => {}
        }
    }
    Some((idx, flags, name, mtu))
}

// ---------------------------------------------------------------- the socket

/// A `NETLINK_ROUTE` socket doing synchronous request/ACK exchanges.
pub struct Rtnl {
    fd: OwnedFd,
    seq: u32,
}

fn open_nl(groups: u32) -> io::Result<OwnedFd> {
    // SAFETY: plain socket(2); the returned fd is owned from here.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly created valid socket.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_nl is plain old data; zero is a valid initial value.
    let mut sa: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    sa.nl_family = libc::AF_NETLINK as u16;
    sa.nl_groups = groups;
    // SAFETY: `sa` outlives the call and the length matches.
    let r = unsafe { libc::bind(fd.as_raw_fd(), &sa as *const _ as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_nl>() as u32) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    let tv = libc::timeval { tv_sec: 5, tv_usec: 0 };
    // SAFETY: valid timeval pointer and length.
    unsafe {
        libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const _ as *const libc::c_void, std::mem::size_of::<libc::timeval>() as u32);
    }
    Ok(fd)
}

fn send_all(fd: &OwnedFd, msg: &[u8]) -> io::Result<()> {
    // SAFETY: msg is a valid readable buffer for its length.
    let n = unsafe { libc::send(fd.as_raw_fd(), msg.as_ptr() as *const libc::c_void, msg.len(), 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn recv(fd: &OwnedFd, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: buf is a valid writable buffer for its length.
    let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

impl Rtnl {
    pub fn open() -> io::Result<Rtnl> {
        Ok(Rtnl { fd: open_nl(0)?, seq: 1 })
    }
    fn next_seq(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }

    /// Send a request that asks for an ACK; `Err` carries the kernel's errno.
    fn exchange(&mut self, msg: &[u8]) -> io::Result<()> {
        send_all(&self.fd, msg)?;
        let mut buf = vec![0u8; 8192];
        loop {
            let n = recv(&self.fd, &mut buf)?;
            for (ty, _f, _seq, p) in split_messages(&buf[..n]) {
                if ty == NLMSG_ERROR && p.len() >= 4 {
                    let e = i32::from_ne_bytes(p[0..4].try_into().unwrap());
                    return if e == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(-e)) };
                }
            }
        }
    }

    /// Dump: returns `(type, payload)` of every message until `NLMSG_DONE`.
    pub fn dump(&mut self, ty: u16, family: u8) -> io::Result<Vec<(u16, Vec<u8>)>> {
        let seq = self.next_seq();
        send_all(&self.fd, &encode_dump(ty, seq, family))?;
        let mut out = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            let n = recv(&self.fd, &mut buf)?;
            for (t, _f, _s, p) in split_messages(&buf[..n]) {
                match t {
                    NLMSG_DONE => return Ok(out),
                    NLMSG_ERROR => {
                        let e = i32::from_ne_bytes(p[0..4].try_into().unwrap());
                        if e != 0 {
                            return Err(io::Error::from_raw_os_error(-e));
                        }
                    }
                    _ => out.push((t, p)),
                }
            }
        }
    }

    pub fn link_set(&mut self, ifindex: u32, mtu: Option<u32>, up: Option<bool>) -> io::Result<()> {
        let s = self.next_seq();
        self.exchange(&encode_link_set(s, ifindex, mtu, up))
    }

    pub fn addr(&mut self, add: bool, ifindex: u32, a: &LinkAddress) -> io::Result<()> {
        let s = self.next_seq();
        self.exchange(&encode_addr(add, s, ifindex, a))
    }

    /// Remove every address of the interface.
    pub fn flush_addrs(&mut self, ifindex: u32) -> io::Result<()> {
        for fam in [AF_INET, AF_INET6] {
            let mut todo = Vec::new();
            for (_t, p) in self.dump(RTM_GETADDR, fam)? {
                if let Some((idx, a)) = decode_addr(&p) {
                    if idx == ifindex {
                        todo.push(a);
                    }
                }
            }
            for a in todo {
                let _ = self.addr(false, ifindex, &a);
            }
        }
        Ok(())
    }

    pub fn route(&mut self, add: bool, r: &RouteSpec) -> io::Result<()> {
        let s = self.next_seq();
        self.exchange(&encode_route(add, s, r))
    }

    /// `modifyIpRule`: IPv4 then IPv6, like netd. Deleting a rule that is not there is not an error.
    pub fn rule(&mut self, add: bool, r: &RuleSpec) -> io::Result<()> {
        let fams: &[u8] = match &r.dst {
            Some(d) if d.is_ipv4() => &[AF_INET],
            Some(_) => &[AF_INET6],
            None => &[AF_INET, AF_INET6],
        };
        for &fam in fams {
            let s = self.next_seq();
            match self.exchange(&encode_rule(fam, add, s, r)) {
                Ok(()) => {}
                Err(e) if !add && e.raw_os_error() == Some(libc::ENOENT) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Apply planner output, in order. A failing operation does not stop the others (a later one may be independent
    /// and the planner already considers the whole plan installed); the first error is returned.
    pub fn apply(&mut self, ops: &[RtOp]) -> io::Result<()> {
        let mut first: Option<io::Error> = None;
        for op in ops {
            let r = match op {
                RtOp::AddRule(r) => self.rule(true, r),
                RtOp::DelRule(r) => self.rule(false, r),
                RtOp::AddRoute(r) => match self.route(true, r) {
                    Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
                    other => other,
                },
                RtOp::DelRoute(r) => match self.route(false, r) {
                    Err(e) if e.raw_os_error() == Some(libc::ESRCH) || e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
                    other => other,
                },
            };
            if let Err(e) = r {
                first.get_or_insert(e);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Ask the kernel which route (through the ip rules) traffic to `dst` takes for `uid` with
    /// socket mark `mark`: `Ok(Some((oif, gateway)))`, or `Err` (`ENETUNREACH`, `EACCES`...).
    pub fn route_get(&mut self, dst: IpAddr, uid: Option<u32>, mark: u32) -> io::Result<(u32, Option<IpAddr>)> {
        let seq = self.next_seq();
        send_all(&self.fd, &encode_route_get(seq, dst, uid, mark, None))?;
        self.read_route_reply()
    }

    /// Like [`Rtnl::route_get`] for a packet *forwarded* from `src` arriving on interface `iif`.
    pub fn route_get_from(&mut self, dst: IpAddr, src: IpAddr, iif: u32, mark: u32) -> io::Result<(u32, Option<IpAddr>)> {
        let seq = self.next_seq();
        send_all(&self.fd, &encode_route_get_from(seq, dst, Some(src), Some(iif), None, mark, None))?;
        self.read_route_reply()
    }

    fn read_route_reply(&mut self) -> io::Result<(u32, Option<IpAddr>)> {
        let mut buf = vec![0u8; 8192];
        loop {
            let n = recv(&self.fd, &mut buf)?;
            for (t, _f, _s, p) in split_messages(&buf[..n]) {
                match t {
                    NLMSG_ERROR if p.len() >= 4 => {
                        let e = i32::from_ne_bytes(p[0..4].try_into().unwrap());
                        return Err(io::Error::from_raw_os_error(-e));
                    }
                    RTM_NEWROUTE => {
                        let r = decode_route(&p).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                        return Ok((r.oif, r.gateway));
                    }
                    _ => {}
                }
            }
        }
    }

    /// All the rules of a family as the kernel reports them.
    pub fn dump_rules(&mut self, family: u8) -> io::Result<Vec<RuleSpec>> {
        Ok(self.dump(RTM_GETRULE, family)?.into_iter().filter_map(|(_t, p)| decode_rule(&p).map(|x| x.1)).collect())
    }
    /// All the routes of a family (every table).
    pub fn dump_routes(&mut self, family: u8) -> io::Result<Vec<RouteSpec>> {
        Ok(self.dump(RTM_GETROUTE, family)?.into_iter().filter_map(|(_t, p)| decode_route(&p)).collect())
    }
    pub fn dump_addrs(&mut self, family: u8) -> io::Result<Vec<(u32, LinkAddress)>> {
        Ok(self.dump(RTM_GETADDR, family)?.into_iter().filter_map(|(_t, p)| decode_addr(&p)).collect())
    }
    pub fn dump_links(&mut self) -> io::Result<Vec<(u32, u32, String, Option<u32>)>> {
        Ok(self.dump(RTM_GETLINK, 0)?.into_iter().filter_map(|(_t, p)| decode_link(&p)).collect())
    }
}

/// Link add/remove notifications (`RTMGRP_LINK`): how the Vpn learns the tun interface vanished
/// (`INetworkManagementEventObserver.interfaceRemoved`).
pub struct LinkMonitor {
    fd: OwnedFd,
}

/// A link event: the interface name and whether it was deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEvent {
    pub name: String,
    pub deleted: bool,
}

impl LinkMonitor {
    pub fn open() -> io::Result<LinkMonitor> {
        Ok(LinkMonitor { fd: open_nl(1)? })
    }
    /// Block (up to the 5 s receive timeout) for the next batch of events.
    pub fn read_events(&mut self) -> io::Result<Vec<LinkEvent>> {
        let mut buf = vec![0u8; 8192];
        let n = recv(&self.fd, &mut buf)?;
        Ok(split_messages(&buf[..n])
            .into_iter()
            .filter(|m| m.0 == RTM_NEWLINK || m.0 == RTM_DELLINK)
            .filter_map(|(t, _f, _s, p)| decode_link(&p).map(|l| LinkEvent { name: l.2, deleted: t == RTM_DELLINK }))
            .collect())
    }
}
