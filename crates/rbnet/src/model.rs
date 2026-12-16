//! Plain model types: `Network`, `UidRange`, `IpPrefix`, `LinkAddress`, `RouteInfo`,
//! `ProxyInfo`. Field names follow the Android classes
//! (`android.net.{Network,UidRange,IpPrefix,LinkAddress,RouteInfo,ProxyInfo}`).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use crate::consts::PER_USER_RANGE;

/// `android.net.Network`: parcel = `int netId, int privateDnsBypass` (Network.java).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Network {
    pub net_id: i32,
    pub private_dns_bypass: bool,
}

impl Network {
    pub const fn new(net_id: i32) -> Network {
        Network { net_id, private_dns_bypass: false }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.net_id)
    }
}

/// `android.net.UidRange` (inclusive on both ends; start <= stop, both >= 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UidRange {
    pub start: i32,
    pub stop: i32,
}

impl UidRange {
    /// Throws like the Java constructor: `None` when `start < 0`, `stop < 0` or `start > stop`.
    pub fn new(start: i32, stop: i32) -> Option<UidRange> {
        if start < 0 || stop < 0 || start > stop {
            return None;
        }
        Some(UidRange { start, stop })
    }
    pub fn single(uid: i32) -> UidRange {
        UidRange { start: uid, stop: uid }
    }
    /// `UidRange.createForUser`: all the uids of one user.
    pub fn for_user(user_id: i32) -> UidRange {
        UidRange { start: user_id * PER_USER_RANGE, stop: (user_id + 1) * PER_USER_RANGE - 1 }
    }
    pub fn contains(&self, uid: i32) -> bool {
        self.start <= uid && uid <= self.stop
    }
    pub fn contains_range(&self, other: &UidRange) -> bool {
        self.start <= other.start && other.stop <= self.stop
    }
    pub fn overlaps(&self, other: &UidRange) -> bool {
        self.start <= other.stop && other.start <= self.stop
    }
    pub fn count(&self) -> i64 {
        1 + self.stop as i64 - self.start as i64
    }
}

impl fmt::Display for UidRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.start, self.stop)
    }
}

/// `UidRange.containsUid`.
pub fn uid_in_ranges(ranges: &[UidRange], uid: i32) -> bool {
    ranges.iter().any(|r| r.contains(uid))
}

/// Sort and merge touching/overlapping ranges (the kernel does not like overlapping
/// `FRA_UID_RANGE` rules for one table, and netd's `UidRanges` is a sorted set).
pub fn normalize_ranges(mut v: Vec<UidRange>) -> Vec<UidRange> {
    v.sort();
    let mut out: Vec<UidRange> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(last) if r.start as i64 <= last.stop as i64 + 1 => {
                if r.stop > last.stop {
                    last.stop = r.stop;
                }
            }
            _ => out.push(r),
        }
    }
    out
}

/// `android.net.IpPrefix`: an address with the host bits masked off, plus a length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IpPrefix {
    addr: IpAddr,
    len: u8,
}

fn mask_addr(addr: IpAddr, len: u8) -> IpAddr {
    match addr {
        IpAddr::V4(a) => {
            let l = len.min(32) as u32;
            let m = if l == 0 { 0 } else { u32::MAX << (32 - l) };
            IpAddr::V4(Ipv4Addr::from(u32::from(a) & m))
        }
        IpAddr::V6(a) => {
            let l = len.min(128) as u32;
            let m = if l == 0 { 0 } else { u128::MAX << (128 - l) };
            IpAddr::V6(Ipv6Addr::from(u128::from(a) & m))
        }
    }
}

impl IpPrefix {
    /// Like `new IpPrefix(InetAddress, prefixLength)`: masks the host bits. `None` if the
    /// length is out of range for the family.
    pub fn new(addr: IpAddr, len: u8) -> Option<IpPrefix> {
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if len > max {
            return None;
        }
        Some(IpPrefix { addr: mask_addr(addr, len), len })
    }
    pub fn default_v4() -> IpPrefix {
        IpPrefix { addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED), len: 0 }
    }
    pub fn default_v6() -> IpPrefix {
        IpPrefix { addr: IpAddr::V6(Ipv6Addr::UNSPECIFIED), len: 0 }
    }
    pub fn address(&self) -> IpAddr {
        self.addr
    }
    pub fn prefix_length(&self) -> u8 {
        self.len
    }
    pub fn is_ipv4(&self) -> bool {
        self.addr.is_ipv4()
    }
    pub fn is_ipv6(&self) -> bool {
        self.addr.is_ipv6()
    }
    pub fn contains(&self, a: IpAddr) -> bool {
        a.is_ipv4() == self.addr.is_ipv4() && mask_addr(a, self.len) == self.addr
    }
}

impl FromStr for IpPrefix {
    type Err = ();
    fn from_str(s: &str) -> Result<IpPrefix, ()> {
        let (a, l) = s.split_once('/').ok_or(())?;
        let addr: IpAddr = a.parse().map_err(|_| ())?;
        let len: u8 = l.parse().map_err(|_| ())?;
        IpPrefix::new(addr, len).ok_or(())
    }
}

impl fmt::Display for IpPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.len)
    }
}

/// `RouteInfo.RTN_*` route types (kernel `RTN_UNICAST` = 1, `RTN_UNREACHABLE` = 7, `RTN_THROW` = 9).
pub const RTN_UNICAST: u8 = 1;
pub const RTN_UNREACHABLE: u8 = 7;
pub const RTN_THROW: u8 = 9;

/// Kernel address scopes (`RT_SCOPE_*`) as `LinkAddress.getScope` reports them.
pub const RT_SCOPE_UNIVERSE: i32 = 0;
pub const RT_SCOPE_LINK: i32 = 253;
pub const RT_SCOPE_HOST: i32 = 254;

/// `android.net.LinkAddress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkAddress {
    pub address: IpAddr,
    pub prefix_length: u8,
    pub flags: i32,
    pub scope: i32,
}

impl LinkAddress {
    pub fn new(address: IpAddr, prefix_length: u8) -> LinkAddress {
        LinkAddress { address, prefix_length, flags: 0, scope: Self::scope_for(address) }
    }
    /// `LinkAddress.scopeForUnicastAddress`.
    pub fn scope_for(a: IpAddr) -> i32 {
        match a {
            IpAddr::V4(v) if v.is_loopback() => RT_SCOPE_HOST,
            IpAddr::V4(v) if v.is_link_local() => RT_SCOPE_LINK,
            IpAddr::V6(v) if v.is_loopback() => RT_SCOPE_HOST,
            IpAddr::V6(v) if (v.segments()[0] & 0xffc0) == 0xfe80 => RT_SCOPE_LINK,
            _ => RT_SCOPE_UNIVERSE,
        }
    }
    pub fn is_ipv4(&self) -> bool {
        self.address.is_ipv4()
    }
    pub fn is_ipv6(&self) -> bool {
        self.address.is_ipv6()
    }
    pub fn is_global_preferred(&self) -> bool {
        // LinkAddress.isGlobalPreferred: scope universe and not deprecated/tentative (flags
        // IFA_F_DEPRECATED = 0x20, IFA_F_TENTATIVE = 0x40).
        self.scope == RT_SCOPE_UNIVERSE && (self.flags & (0x20 | 0x40)) == 0
    }
    pub fn prefix(&self) -> IpPrefix {
        IpPrefix::new(self.address, self.prefix_length).expect("valid prefix")
    }
}

impl FromStr for LinkAddress {
    type Err = ();
    fn from_str(s: &str) -> Result<LinkAddress, ()> {
        let (a, l) = s.split_once('/').ok_or(())?;
        let addr: IpAddr = a.parse().map_err(|_| ())?;
        let len: u8 = l.parse().map_err(|_| ())?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if len > max {
            return Err(());
        }
        Ok(LinkAddress::new(addr, len))
    }
}

impl fmt::Display for LinkAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix_length)
    }
}

/// `android.net.RouteInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteInfo {
    pub destination: IpPrefix,
    /// `None` = on-link ("unspecified" gateway in Android).
    pub gateway: Option<IpAddr>,
    pub interface: Option<String>,
    pub route_type: u8,
    pub mtu: i32,
}

impl RouteInfo {
    pub fn unicast(destination: IpPrefix, gateway: Option<IpAddr>, interface: Option<&str>) -> RouteInfo {
        RouteInfo {
            destination,
            gateway: gateway.filter(|g| !g.is_unspecified()),
            interface: interface.map(str::to_string),
            route_type: RTN_UNICAST,
            mtu: 0,
        }
    }
    pub fn unreachable(destination: IpPrefix) -> RouteInfo {
        RouteInfo { destination, gateway: None, interface: None, route_type: RTN_UNREACHABLE, mtu: 0 }
    }
    pub fn is_default_route(&self) -> bool {
        self.route_type == RTN_UNICAST && self.destination.prefix_length() == 0
    }
    pub fn is_ipv4_default(&self) -> bool {
        self.is_default_route() && self.destination.is_ipv4()
    }
    pub fn is_ipv6_default(&self) -> bool {
        self.is_default_route() && self.destination.is_ipv6()
    }
    pub fn has_gateway(&self) -> bool {
        self.gateway.is_some()
    }
    pub fn is_host_route(&self) -> bool {
        let max = if self.destination.is_ipv4() { 32 } else { 128 };
        self.destination.prefix_length() == max && self.gateway.is_none()
    }
    /// `RouteInfo.matches(InetAddress)`: does this route's prefix cover `dest`?
    pub fn matches(&self, dest: IpAddr) -> bool {
        self.destination.contains(dest)
    }
}

impl fmt::Display for RouteInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ->", self.destination)?;
        match self.gateway {
            Some(g) => write!(f, " {g}")?,
            None => write!(f, " 0.0.0.0")?,
        }
        if let Some(i) = &self.interface {
            write!(f, " {i}")?;
        }
        if self.route_type != RTN_UNICAST {
            write!(f, " unreachable")?;
        }
        Ok(())
    }
}

/// `android.net.ProxyInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyInfo {
    pub host: String,
    pub port: i32,
    pub exclusion_list: String,
    pub pac_file_url: Option<String>,
}

impl ProxyInfo {
    pub fn direct(host: &str, port: i32, exclusion_list: &str) -> ProxyInfo {
        ProxyInfo { host: host.into(), port, exclusion_list: exclusion_list.into(), pac_file_url: None }
    }
    pub fn pac(url: &str) -> ProxyInfo {
        ProxyInfo { host: "localhost".into(), port: -1, exclusion_list: String::new(), pac_file_url: Some(url.into()) }
    }
    pub fn is_pac_proxy(&self) -> bool {
        self.pac_file_url.is_some()
    }
}
