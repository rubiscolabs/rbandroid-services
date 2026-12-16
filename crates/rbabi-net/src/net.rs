//! Wire forms of `Network`, `UidRange`, `IpPrefix`, `LinkAddress`, `RouteInfo`, `ProxyInfo`, `LinkProperties`,
//! `NetworkInfo` (Android 16 QPR2, `packages/modules/Connectivity/framework/src/android/net/*.java`, each
//! `writeToParcel` / `CREATOR` cited).
//!
//! Every type is a newtype over the `rbnet` core type (`.0`): the wire form carries fields the core does not model
//! (address lifetimes, `pcscf`, DHCP server, wake-on-lan, captive portal), which are written with the Java defaults
//! and ignored on read.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rbabi_intent::{NamedParcelable, Uri};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};
use rbnet::link as core_link;
use rbnet::model as core;

use crate::util::*;

fn ip_bytes(a: IpAddr) -> Vec<u8> {
    match a {
        IpAddr::V4(v) => v.octets().to_vec(),
        IpAddr::V6(v) => v.octets().to_vec(),
    }
}

fn ip_from_bytes(b: &[u8]) -> PResult<IpAddr> {
    match b.len() {
        4 => Ok(IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]))),
        16 => {
            let mut o = [0u8; 16];
            o.copy_from_slice(b);
            Ok(IpAddr::V6(Ipv6Addr::from(o)))
        }
        _ => Err(BAD_VALUE), // InetAddress.getByAddress: UnknownHostException
    }
}

// ---- Network (Network.java writeToParcel) ------------------------------------------------------------------

/// `android.net.Network`: `writeInt(netId)`, `writeBoolean(privateDnsBypass)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network(pub core::Network);

impl Parcelable for Network {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.0.net_id);
        p.write_bool(self.0.private_dns_bypass);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let net_id = p.read_i32()?;
        let private_dns_bypass = p.read_bool()?;
        Ok(Network(core::Network { net_id, private_dns_bypass }))
    }
}
impl NamedParcelable for Network {
    const CLASS_NAME: &'static str = "android.net.Network";
}

// ---- UidRange (UidRange.java: writeInt(start), writeInt(stop)) -----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UidRange(pub core::UidRange);

impl Parcelable for UidRange {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.0.start);
        p.write_i32(self.0.stop);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.read_i32()?;
        let stop = p.read_i32()?;
        // `new UidRange(start, stop)` throws IllegalArgumentException for a bad range
        core::UidRange::new(start, stop).map(UidRange).ok_or(BAD_VALUE)
    }
}
impl NamedParcelable for UidRange {
    const CLASS_NAME: &'static str = "android.net.UidRange";
}

// ---- IpPrefix (IpPrefix.java: writeByteArray(address), writeInt(prefixLength)) ------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpPrefix(pub core::IpPrefix);

impl Parcelable for IpPrefix {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_byte_array(Some(&ip_bytes(self.0.address())));
        p.write_i32(self.0.prefix_length() as i32);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let b = p.read_byte_array()?.ok_or(UNEXPECTED_NULL)?;
        let len = p.read_i32()?;
        let addr = ip_from_bytes(&b)?;
        if !(0..=255).contains(&len) {
            return Err(BAD_VALUE);
        }
        core::IpPrefix::new(addr, len as u8).map(IpPrefix).ok_or(BAD_VALUE)
    }
}
impl NamedParcelable for IpPrefix {
    const CLASS_NAME: &'static str = "android.net.IpPrefix";
}

// ---- LinkAddress (LinkAddress.java: writeByteArray(address), prefixLength, flags, scope, deprecation, expiration) ----

pub const LIFETIME_UNKNOWN: i64 = -1;
pub const LIFETIME_PERMANENT: i64 = i64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkAddress {
    pub addr: core::LinkAddress,
    pub deprecation_time: i64,
    pub expiration_time: i64,
}

impl LinkAddress {
    pub fn new(addr: core::LinkAddress) -> LinkAddress {
        LinkAddress { addr, deprecation_time: LIFETIME_UNKNOWN, expiration_time: LIFETIME_UNKNOWN }
    }
}

impl Parcelable for LinkAddress {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_byte_array(Some(&ip_bytes(self.addr.address)));
        p.write_i32(self.addr.prefix_length as i32);
        p.write_i32(self.addr.flags);
        p.write_i32(self.addr.scope);
        p.write_i64(self.deprecation_time);
        p.write_i64(self.expiration_time);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let b = p.read_byte_array()?.ok_or(UNEXPECTED_NULL)?;
        let prefix_length = p.read_i32()?;
        let flags = p.read_i32()?;
        let scope = p.read_i32()?;
        let deprecation_time = p.read_i64()?;
        let expiration_time = p.read_i64()?;
        let address = ip_from_bytes(&b)?;
        let max = if address.is_ipv4() { 32 } else { 128 };
        if !(0..=max).contains(&prefix_length) {
            return Err(BAD_VALUE);
        }
        Ok(LinkAddress {
            addr: core::LinkAddress { address, prefix_length: prefix_length as u8, flags, scope },
            deprecation_time,
            expiration_time,
        })
    }
}
impl NamedParcelable for LinkAddress {
    const CLASS_NAME: &'static str = "android.net.LinkAddress";
}

// ---- RouteInfo (RouteInfo.java: writeParcelable(destination), writeByteArray(gateway), writeString(iface), type, mtu) ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteInfo(pub core::RouteInfo);

impl Parcelable for RouteInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_parcelable(p, Some(&IpPrefix(self.0.destination)));
        // RouteInfo constructor: a null gateway becomes `Inet4Address.ANY` / `Inet6Address.ANY`
        let gw = self.0.gateway.unwrap_or(if self.0.destination.is_ipv4() {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        });
        p.write_byte_array(Some(&ip_bytes(gw)));
        p.write_string16(self.0.interface.as_deref());
        p.write_i32(self.0.route_type as i32);
        p.write_i32(self.0.mtu);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let dest: IpPrefix = read_parcelable(p)?.ok_or(UNEXPECTED_NULL)?;
        let gw = p.read_byte_array()?;
        let interface = p.read_string16()?;
        let route_type = p.read_i32()?;
        let mtu = p.read_i32()?;
        let gateway = match gw {
            Some(b) => Some(ip_from_bytes(&b)?).filter(|a| !a.is_unspecified()),
            None => None,
        };
        if !matches!(route_type, 1 | 7 | 9) {
            return Err(BAD_VALUE);
        }
        Ok(RouteInfo(core::RouteInfo { destination: dest.0, gateway, interface, route_type: route_type as u8, mtu }))
    }
}
impl NamedParcelable for RouteInfo {
    const CLASS_NAME: &'static str = "android.net.RouteInfo";
}

// ---- ProxyInfo (ProxyInfo.java writeToParcel) ----------------------------------------------------------------

/// `ProxyInfo.parseExclusionList`: lower-cased, split on `,` (Java `split` of "" is one empty string).
fn parse_exclusion_list(s: &str) -> Vec<Option<String>> {
    s.to_lowercase().split(',').map(|x| Some(x.to_string())).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyInfo(pub core::ProxyInfo);

impl Parcelable for ProxyInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        if let Some(pac) = &self.0.pac_file_url {
            p.write_i8(1);
            Uri::parse(pac).write_to_parcel(p);
            p.write_i32(self.0.port);
            return;
        }
        p.write_i8(0);
        if !self.0.host.is_empty() {
            p.write_i8(1);
            p.write_string16(Some(&self.0.host));
            p.write_i32(self.0.port);
        } else {
            p.write_i8(0);
        }
        p.write_string16(Some(&self.0.exclusion_list));
        p.write_string_array(Some(&parse_exclusion_list(&self.0.exclusion_list)));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? != 0 {
            let url = Uri::read_from_parcel(p)?;
            let port = p.read_i32()?;
            let mut pi = core::ProxyInfo::pac(&url.to_string());
            pi.port = port;
            return Ok(ProxyInfo(pi));
        }
        let (mut host, mut port) = (String::new(), 0);
        if p.read_i32()? != 0 {
            host = p.read_string16()?.unwrap_or_default();
            port = p.read_i32()?;
        }
        let excl = p.read_string16()?.unwrap_or_default();
        let _parsed = p.read_string_array()?;
        Ok(ProxyInfo(core::ProxyInfo::direct(&host, port, &excl)))
    }
}
impl NamedParcelable for ProxyInfo {
    const CLASS_NAME: &'static str = "android.net.ProxyInfo";
}

// ---- LinkProperties (LinkProperties.java:1815-1860 writeToParcel / CREATOR) -------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkProperties(pub core_link::LinkProperties);

/// `LinkProperties.writeAddress`: `writeByteArray`, and for an IPv6 address `writeBoolean(hasScopeId)` (never set here).
fn write_address(p: &mut Parcel, a: &IpAddr) {
    p.write_byte_array(Some(&ip_bytes(*a)));
    if a.is_ipv6() {
        p.write_bool(false);
    }
}

fn read_address(p: &mut Parcel) -> PResult<Option<IpAddr>> {
    let Some(b) = p.read_byte_array()? else { return Ok(None) };
    if b.len() == 16 && p.read_bool()? {
        let _scope = p.read_i32()?;
    }
    Ok(Some(ip_from_bytes(&b)?))
}

fn read_addresses(p: &mut Parcel) -> PResult<Vec<IpAddr>> {
    let n = p.read_i32()?;
    if n < 0 || n as usize > p.data_avail() / 4 + 1 {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::new();
    for _ in 0..n {
        if let Some(a) = read_address(p)? {
            v.push(a);
        }
    }
    Ok(v)
}

impl Parcelable for LinkProperties {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let l = &self.0;
        p.write_string16(l.interface_name.as_deref());
        p.write_i32(l.link_addresses.len() as i32);
        for a in &l.link_addresses {
            write_parcelable(p, Some(&LinkAddress::new(*a)));
        }
        p.write_i32(l.dns_servers.len() as i32);
        for d in &l.dns_servers {
            write_address(p, d);
        }
        p.write_i32(0); // validated private DNS servers
        p.write_bool(l.use_private_dns);
        p.write_string16(l.private_dns_server_name.as_deref());
        p.write_i32(0); // P-CSCF servers
        p.write_string16(l.domains.as_deref());
        p.write_byte_array(None); // DHCP server address
        p.write_i32(l.mtu);
        p.write_string16(l.tcp_buffer_sizes.as_deref());
        p.write_i32(l.routes.len() as i32);
        for r in &l.routes {
            write_parcelable(p, Some(&RouteInfo(r.clone())));
        }
        match &l.http_proxy {
            Some(px) => {
                p.write_i8(1);
                write_parcelable(p, Some(&ProxyInfo(px.clone())));
            }
            None => p.write_i8(0),
        }
        write_parcelable(p, l.nat64_prefix.map(IpPrefix).as_ref());
        p.write_i32(0); // writeList(stackedLinks): empty
        p.write_bool(false); // wake-on-lan
        p.write_string16(None); // captive portal API url (a null Parcelable)
        p.write_string16(None); // captive portal data
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut l = core_link::LinkProperties::new();
        if let Some(i) = p.read_string16()? {
            l.set_interface_name(&i);
        }
        let n = p.read_i32()?;
        if n < 0 || n as usize > p.data_avail() / 4 + 1 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            let a: LinkAddress = read_parcelable(p)?.ok_or(UNEXPECTED_NULL)?;
            l.add_link_address(a.addr);
        }
        for d in read_addresses(p)? {
            l.add_dns_server(d);
        }
        let _validated = read_addresses(p)?;
        l.use_private_dns = p.read_bool()?;
        l.private_dns_server_name = p.read_string16()?;
        let _pcscf = read_addresses(p)?;
        l.domains = p.read_string16()?;
        let _dhcp = p.read_byte_array()?;
        l.mtu = p.read_i32()?;
        l.tcp_buffer_sizes = p.read_string16()?;
        let n = p.read_i32()?;
        if n < 0 || n as usize > p.data_avail() / 4 + 1 {
            return Err(BAD_VALUE);
        }
        for _ in 0..n {
            let r: RouteInfo = read_parcelable(p)?.ok_or(UNEXPECTED_NULL)?;
            let _ = l.add_route(r.0);
        }
        if p.read_i32()? == 1 {
            l.http_proxy = read_parcelable::<ProxyInfo>(p)?.map(|x| x.0);
        }
        l.nat64_prefix = read_parcelable::<IpPrefix>(p)?.map(|x| x.0);
        let stacked = p.read_i32()?; // readList: only the empty list is produced by our side; apps send none either
        if stacked != 0 {
            return Err(BAD_VALUE);
        }
        let _wol = p.read_bool()?;
        // captive portal url / data: null Parcelables (class names are not skippable otherwise)
        if p.read_string16()?.is_some() || p.read_string16()?.is_some() {
            return Err(BAD_VALUE);
        }
        Ok(LinkProperties(l))
    }
}
impl NamedParcelable for LinkProperties {
    const CLASS_NAME: &'static str = "android.net.LinkProperties";
}

// ---- NetworkInfo (NetworkInfo.java writeToParcel) ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfo(pub core_link::NetworkInfo);

const STATES: [core_link::State; 6] = [
    core_link::State::Connecting,
    core_link::State::Connected,
    core_link::State::Suspended,
    core_link::State::Disconnecting,
    core_link::State::Disconnected,
    core_link::State::Unknown,
];
const DETAILED: [core_link::DetailedState; 13] = [
    core_link::DetailedState::Idle,
    core_link::DetailedState::Scanning,
    core_link::DetailedState::Connecting,
    core_link::DetailedState::Authenticating,
    core_link::DetailedState::ObtainingIpaddr,
    core_link::DetailedState::Connected,
    core_link::DetailedState::Suspended,
    core_link::DetailedState::Disconnecting,
    core_link::DetailedState::Disconnected,
    core_link::DetailedState::Failed,
    core_link::DetailedState::Blocked,
    core_link::DetailedState::VerifyingPoorLink,
    core_link::DetailedState::CaptivePortalCheck,
];

impl Parcelable for NetworkInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let n = &self.0;
        p.write_i32(n.network_type);
        p.write_i32(n.subtype);
        p.write_string16(Some(&n.type_name));
        p.write_string16(Some(&n.subtype_name));
        p.write_string16(Some(n.state.name()));
        p.write_string16(Some(n.detailed_state.name()));
        p.write_i32(n.is_failover as i32);
        p.write_i32(n.is_available as i32);
        p.write_i32(n.is_roaming as i32);
        p.write_string16(n.reason.as_deref());
        p.write_string16(n.extra_info.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let network_type = p.read_i32()?;
        let subtype = p.read_i32()?;
        let type_name = p.read_string16()?.unwrap_or_default();
        let subtype_name = p.read_string16()?.unwrap_or_default();
        let state = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        let detailed = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        let state = *STATES.iter().find(|s| s.name() == state).ok_or(BAD_VALUE)?; // State.valueOf
        let detailed_state = *DETAILED.iter().find(|s| s.name() == detailed).ok_or(BAD_VALUE)?;
        let is_failover = p.read_i32()? != 0;
        let is_available = p.read_i32()? != 0;
        let is_roaming = p.read_i32()? != 0;
        let reason = p.read_string16()?;
        let extra_info = p.read_string16()?;
        Ok(NetworkInfo(core_link::NetworkInfo {
            network_type,
            subtype,
            type_name,
            subtype_name,
            state,
            detailed_state,
            is_failover,
            is_available,
            is_roaming,
            reason,
            extra_info,
        }))
    }
}
impl NamedParcelable for NetworkInfo {
    const CLASS_NAME: &'static str = "android.net.NetworkInfo";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::B;

    fn bytes<T: Parcelable>(v: &T) -> Vec<u8> {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        p.data().to_vec()
    }
    fn rt<T: Parcelable + PartialEq + std::fmt::Debug>(v: T) {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        p.rewind();
        let r = T::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0, "all consumed");
        assert_eq!(r, v);
    }

    #[test]
    fn network_golden() {
        // Network.writeToParcel: writeInt(netId); writeBoolean(bypass)
        assert_eq!(bytes(&Network(core::Network::new(100))), B::default().i(100).i(0).done());
        rt(Network(core::Network { net_id: 7, private_dns_bypass: true }));
    }

    #[test]
    fn uid_range_golden() {
        assert_eq!(bytes(&UidRange(core::UidRange::for_user(0))), B::default().i(0).i(99999).done());
        let mut p = Parcel::from_bytes(B::default().i(5).i(2).done());
        assert!(UidRange::read_from_parcel(&mut p).is_err(), "start > stop is an IllegalArgumentException");
    }

    #[test]
    fn ip_prefix_masks_and_golden() {
        let pr = core::IpPrefix::new("192.168.240.77".parse().unwrap(), 24).unwrap();
        assert_eq!(bytes(&IpPrefix(pr)), B::default().ba(Some(&[192, 168, 240, 0])).i(24).done());
        rt(IpPrefix(pr));
        rt(IpPrefix(core::IpPrefix::default_v6()));
    }

    #[test]
    fn link_address_golden() {
        let a = core::LinkAddress::new("192.168.240.112".parse().unwrap(), 24);
        // byte[] address, prefixLength, flags, scope (RT_SCOPE_UNIVERSE 0), deprecation -1L, expiration -1L
        assert_eq!(bytes(&LinkAddress::new(a)), B::default().ba(Some(&[192, 168, 240, 112])).i(24).i(0).i(0).l(-1).l(-1).done());
        rt(LinkAddress::new(a));
        rt(LinkAddress { addr: core::LinkAddress::new("fe80::1".parse().unwrap(), 64), deprecation_time: 5, expiration_time: LIFETIME_PERMANENT });
    }

    #[test]
    fn route_info_golden_on_link_gateway_is_any() {
        let dest = core::IpPrefix::new("192.168.240.0".parse().unwrap(), 24).unwrap();
        let r = core::RouteInfo::unicast(dest, None, Some("eth0"));
        let want = B::default()
            .s(Some("android.net.IpPrefix")).ba(Some(&[192, 168, 240, 0])).i(24)
            .ba(Some(&[0, 0, 0, 0])).s(Some("eth0")).i(1).i(0)
            .done();
        assert_eq!(bytes(&RouteInfo(r.clone())), want);
        rt(RouteInfo(r));
        let dr = core::RouteInfo::unicast(core::IpPrefix::default_v4(), Some("192.168.240.1".parse().unwrap()), Some("eth0"));
        rt(RouteInfo(dr));
        rt(RouteInfo(core::RouteInfo::unreachable(core::IpPrefix::default_v6())));
    }

    #[test]
    fn proxy_info_golden() {
        // direct: byte 0 (no pac), byte 1, host, port, exclusion list, parsed exclusion array
        let p = ProxyInfo(core::ProxyInfo::direct("proxy.example", 8080, "Example.com,localhost"));
        let want = B::default()
            .i(0).i(1).s(Some("proxy.example")).i(8080).s(Some("Example.com,localhost"))
            .i(2).s(Some("example.com")).s(Some("localhost"))
            .done();
        assert_eq!(bytes(&p), want);
        rt(ProxyInfo(core::ProxyInfo::direct("h", 1, "")));
    }

    #[test]
    fn link_properties_golden() {
        let mut l = core_link::LinkProperties::new();
        l.set_interface_name("eth0");
        l.add_link_address("192.168.240.112/24".parse().unwrap());
        l.add_dns_server("192.168.240.1".parse().unwrap());
        l.mtu = 1500;
        let want = B::default()
            .s(Some("eth0"))
            .i(1).s(Some("android.net.LinkAddress")).ba(Some(&[192, 168, 240, 112])).i(24).i(0).i(0).l(-1).l(-1)
            .i(1).ba(Some(&[192, 168, 240, 1])) // dns
            .i(0) // validated private dns
            .i(0).s(None) // usePrivateDns, privateDnsServerName
            .i(0) // pcscf
            .s(None) // domains
            .ba(None) // dhcp server
            .i(1500).s(None) // mtu, tcp buffers
            .i(0) // routes
            .i(0) // http proxy byte 0
            .s(None) // nat64 prefix
            .i(0) // stacked links list
            .i(0) // wake on lan
            .s(None).s(None) // captive portal url + data
            .done();
        assert_eq!(bytes(&LinkProperties(l.clone())), want);
        rt(LinkProperties(l));
    }

    #[test]
    fn link_properties_roundtrip_full() {
        let mut l = core_link::LinkProperties::new();
        l.set_interface_name("tun0");
        l.add_link_address("10.0.0.2/32".parse().unwrap());
        l.add_link_address("fd00::2/64".parse().unwrap());
        l.add_route(core::RouteInfo::unicast(core::IpPrefix::default_v4(), None, Some("tun0"))).unwrap();
        l.add_route(core::RouteInfo::unreachable(core::IpPrefix::default_v6())).unwrap();
        l.add_dns_server("1.1.1.1".parse().unwrap());
        l.add_dns_server("2606:4700::1111".parse().unwrap());
        l.domains = Some("example.org".into());
        l.http_proxy = Some(core::ProxyInfo::direct("p", 3128, ""));
        l.nat64_prefix = core::IpPrefix::new("64:ff9b::".parse().unwrap(), 96);
        l.use_private_dns = true;
        l.private_dns_server_name = Some("dns.example".into());
        rt(LinkProperties(l));
    }

    #[test]
    fn network_info_golden() {
        let mut n = core_link::NetworkInfo::new(9, 0, "ETHERNET", "");
        n.set_detailed_state(core_link::DetailedState::Connected, None, None);
        n.is_available = true;
        let want = B::default()
            .i(9).i(0).s(Some("ETHERNET")).s(Some("")).s(Some("CONNECTED")).s(Some("CONNECTED"))
            .i(0).i(1).i(0).s(None).s(None)
            .done();
        assert_eq!(bytes(&NetworkInfo(n.clone())), want);
        rt(NetworkInfo(n));
        let mut bad = Parcel::from_bytes(B::default().i(0).i(0).s(Some("")).s(Some("")).s(Some("NOPE")).s(Some("IDLE")).done());
        assert!(NetworkInfo::read_from_parcel(&mut bad).is_err());
    }

    #[test]
    fn unknown_parcelable_class_is_rejected() {
        let mut p = Parcel::from_bytes(B::default().s(Some("android.net.Other")).done());
        assert!(read_parcelable::<IpPrefix>(&mut p).is_err());
    }
}
