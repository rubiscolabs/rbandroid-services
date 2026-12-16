//! `android.net.LinkProperties` and the legacy `android.net.NetworkInfo`.

use std::net::IpAddr;

use crate::model::{IpPrefix, LinkAddress, ProxyInfo, RouteInfo};

/// `android.net.LinkProperties` (the parts ConnectivityService, apps and netd use).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkProperties {
    pub interface_name: Option<String>,
    pub link_addresses: Vec<LinkAddress>,
    pub dns_servers: Vec<IpAddr>,
    pub use_private_dns: bool,
    pub private_dns_server_name: Option<String>,
    /// Space separated search domains, as `LinkProperties.getDomains()` returns them.
    pub domains: Option<String>,
    pub routes: Vec<RouteInfo>,
    pub http_proxy: Option<ProxyInfo>,
    /// 0 = unset.
    pub mtu: i32,
    pub tcp_buffer_sizes: Option<String>,
    pub nat64_prefix: Option<IpPrefix>,
}

impl LinkProperties {
    pub fn new() -> LinkProperties {
        LinkProperties::default()
    }
    pub fn set_interface_name(&mut self, name: &str) {
        self.interface_name = Some(name.to_string());
        // setInterfaceName rewrites the interface of the routes already added.
        for r in &mut self.routes {
            r.interface = Some(name.to_string());
        }
    }

    /// `addLinkAddress`: replaces an address with the same address+prefix (flags may change),
    /// returns whether anything changed.
    pub fn add_link_address(&mut self, a: LinkAddress) -> bool {
        match self
            .link_addresses
            .iter()
            .position(|x| x.address == a.address && x.prefix_length == a.prefix_length)
        {
            None => {
                self.link_addresses.push(a);
                true
            }
            Some(i) if self.link_addresses[i] == a => false,
            Some(i) => {
                self.link_addresses[i] = a;
                true
            }
        }
    }
    pub fn remove_link_address(&mut self, a: &LinkAddress) -> bool {
        if let Some(i) = self
            .link_addresses
            .iter()
            .position(|x| x.address == a.address && x.prefix_length == a.prefix_length)
        {
            self.link_addresses.remove(i);
            true
        } else {
            false
        }
    }
    /// `addRoute`: the route must be on this interface (`Err` = Java's IllegalArgumentException);
    /// a route without interface is stored with this link's name; same (dest,gateway) replaces.
    pub fn add_route(&mut self, mut r: RouteInfo) -> Result<bool, String> {
        if let Some(i) = &r.interface {
            if Some(i) != self.interface_name.as_ref() {
                return Err(format!(
                    "Route added with non-matching interface: {} vs. {:?}",
                    i, self.interface_name
                ));
            }
        }
        if r.interface.is_none() {
            r.interface = self.interface_name.clone();
        }
        match self
            .routes
            .iter()
            .position(|x| x.destination == r.destination && x.gateway == r.gateway && x.interface == r.interface)
        {
            None => {
                self.routes.push(r);
                Ok(true)
            }
            Some(i) if self.routes[i] == r => Ok(false),
            Some(i) => {
                self.routes[i] = r;
                Ok(true)
            }
        }
    }
    pub fn remove_route(&mut self, r: &RouteInfo) -> bool {
        if let Some(i) = self.routes.iter().position(|x| {
            x.destination == r.destination && x.gateway == r.gateway && x.interface == r.interface
        }) {
            self.routes.remove(i);
            true
        } else {
            false
        }
    }
    pub fn add_dns_server(&mut self, a: IpAddr) -> bool {
        if self.dns_servers.contains(&a) {
            false
        } else {
            self.dns_servers.push(a);
            true
        }
    }
    pub fn set_domains(&mut self, d: Option<&str>) {
        self.domains = d.map(str::to_string);
    }

    pub fn has_ipv4_address(&self) -> bool {
        self.link_addresses.iter().any(|a| a.is_ipv4())
    }
    pub fn has_global_ipv6_address(&self) -> bool {
        self.link_addresses.iter().any(|a| a.is_ipv6() && a.is_global_preferred())
    }
    pub fn has_ipv4_default_route(&self) -> bool {
        self.routes.iter().any(|r| r.is_ipv4_default())
    }
    pub fn has_ipv6_default_route(&self) -> bool {
        self.routes.iter().any(|r| r.is_ipv6_default())
    }
    pub fn has_ipv4_dns_server(&self) -> bool {
        self.dns_servers.iter().any(|d| d.is_ipv4())
    }
    pub fn has_ipv6_dns_server(&self) -> bool {
        self.dns_servers.iter().any(|d| d.is_ipv6())
    }
    /// `isIpv4Provisioned` = address + default route + DNS.
    pub fn is_ipv4_provisioned(&self) -> bool {
        self.has_ipv4_address() && self.has_ipv4_default_route() && self.has_ipv4_dns_server()
    }
    pub fn is_ipv6_provisioned(&self) -> bool {
        self.has_global_ipv6_address() && self.has_ipv6_default_route() && self.has_ipv6_dns_server()
    }
    pub fn is_provisioned(&self) -> bool {
        self.is_ipv4_provisioned() || self.is_ipv6_provisioned()
    }
    pub fn is_ipv4_only(&self) -> bool {
        self.has_ipv4_address() && !self.has_global_ipv6_address()
    }
    /// All the interfaces this link uses (here: no stacked links, so at most one).
    pub fn all_interface_names(&self) -> Vec<String> {
        self.interface_name.iter().cloned().collect()
    }
    /// `LinkProperties.getAllRoutes` filtered to the default ones.
    pub fn default_routes(&self) -> impl Iterator<Item = &RouteInfo> {
        self.routes.iter().filter(|r| r.is_default_route())
    }
}

/// `NetworkInfo.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Connecting,
    Connected,
    Suspended,
    Disconnecting,
    Disconnected,
    Unknown,
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Connecting => "CONNECTING",
            State::Connected => "CONNECTED",
            State::Suspended => "SUSPENDED",
            State::Disconnecting => "DISCONNECTING",
            State::Disconnected => "DISCONNECTED",
            State::Unknown => "UNKNOWN",
        }
    }
}

/// `NetworkInfo.DetailedState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetailedState {
    Idle,
    Scanning,
    Connecting,
    Authenticating,
    ObtainingIpaddr,
    Connected,
    Suspended,
    Disconnecting,
    Disconnected,
    Failed,
    Blocked,
    VerifyingPoorLink,
    CaptivePortalCheck,
}

impl DetailedState {
    /// `NetworkInfo.stateMap` (NetworkInfo.java static block).
    pub fn state(&self) -> State {
        use DetailedState::*;
        match self {
            Idle | Scanning | Disconnected | Failed | Blocked => State::Disconnected,
            Connecting | Authenticating | ObtainingIpaddr | VerifyingPoorLink | CaptivePortalCheck => {
                State::Connecting
            }
            Connected => State::Connected,
            Suspended => State::Suspended,
            Disconnecting => State::Disconnecting,
        }
    }
    pub fn name(&self) -> &'static str {
        use DetailedState::*;
        match self {
            Idle => "IDLE",
            Scanning => "SCANNING",
            Connecting => "CONNECTING",
            Authenticating => "AUTHENTICATING",
            ObtainingIpaddr => "OBTAINING_IPADDR",
            Connected => "CONNECTED",
            Suspended => "SUSPENDED",
            Disconnecting => "DISCONNECTING",
            Disconnected => "DISCONNECTED",
            Failed => "FAILED",
            Blocked => "BLOCKED",
            VerifyingPoorLink => "VERIFYING_POOR_LINK",
            CaptivePortalCheck => "CAPTIVE_PORTAL_CHECK",
        }
    }
}

/// `ConnectivityManager.getNetworkTypeName`.
pub fn network_type_name(t: i32) -> &'static str {
    match t {
        0 => "MOBILE",
        1 => "WIFI",
        2 => "MOBILE_MMS",
        3 => "MOBILE_SUPL",
        4 => "MOBILE_DUN",
        5 => "MOBILE_HIPRI",
        6 => "WIMAX",
        7 => "BLUETOOTH",
        8 => "DUMMY",
        9 => "ETHERNET",
        10 => "MOBILE_FOTA",
        11 => "MOBILE_IMS",
        12 => "MOBILE_CBS",
        13 => "WIFI_P2P",
        14 => "MOBILE_IA",
        15 => "MOBILE_EMERGENCY",
        16 => "PROXY",
        17 => "VPN",
        _ => "UNKNOWN",
    }
}

/// Legacy `android.net.NetworkInfo` (parcel order: type, subtype, typeName, subtypeName,
/// state name, detailed state name, isFailover, isAvailable, isRoaming, reason, extraInfo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfo {
    pub network_type: i32,
    pub subtype: i32,
    pub type_name: String,
    pub subtype_name: String,
    pub state: State,
    pub detailed_state: DetailedState,
    pub is_failover: bool,
    pub is_available: bool,
    pub is_roaming: bool,
    pub reason: Option<String>,
    pub extra_info: Option<String>,
}

impl NetworkInfo {
    /// `new NetworkInfo(type, subtype, typeName, subtypeName)`: DetailedState IDLE and State UNKNOWN.
    pub fn new(network_type: i32, subtype: i32, type_name: &str, subtype_name: &str) -> NetworkInfo {
        NetworkInfo {
            network_type,
            subtype,
            type_name: type_name.into(),
            subtype_name: subtype_name.into(),
            state: State::Unknown,
            detailed_state: DetailedState::Idle,
            is_failover: false,
            is_available: false,
            is_roaming: false,
            reason: None,
            extra_info: None,
        }
    }
    /// `setDetailedState` also moves `state` through the state map.
    pub fn set_detailed_state(&mut self, d: DetailedState, reason: Option<&str>, extra: Option<&str>) {
        self.detailed_state = d;
        self.state = d.state();
        self.reason = reason.map(str::to_string);
        self.extra_info = extra.map(str::to_string);
    }
    pub fn is_connected(&self) -> bool {
        self.state == State::Connected
    }
    pub fn is_connected_or_connecting(&self) -> bool {
        self.state == State::Connected || self.state == State::Connecting
    }
    pub fn is_suspended(&self) -> bool {
        self.state == State::Suspended
    }
}
