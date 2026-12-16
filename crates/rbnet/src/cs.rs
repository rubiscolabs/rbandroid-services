//! The ConnectivityService core (service-connectivity `ConnectivityService.java`, Android 16 QPR2).
//!
//! Functional core: no binder, no threads, no clock of its own (the adapter calls [`ConnectivityService::tick`]
//! with the current time), no I/O. State changes are reported through [`Effect`]s which the adapter
//! drains with [`ConnectivityService::take_effects`] after every call (an `Effect::Callback`
//! becomes a `Messenger.send`, `Effect::Netd` a call into `rbnetd`, ...). Effects are queued in
//! order, and the order is the order the Java service would send the messages in.
//!
//! What it models, and where the rules come from:
//! * networks come from the Host ([`ConnectivityService::host_network_changed`]) and from the VPN
//!   ([`crate::vpn`]); both are `NetworkAgentInfo`s;
//! * a default request (`createDefaultRequest`: INTERNET + NOT_VCN_MANAGED + the default capabilities,
//!   so it is never satisfied by a VPN) plus the app requests; `rematchAllNetworksAndRequests`
//!   (rank with [`crate::score`], reassign, callbacks in the order of `applyNetworkReassignment`);
//! * `getActiveNetworkForUid`, `getVpnForUid`, `getNetworkAgentInfoForUid`, legacy `NetworkInfo`s,
//!   the legacy type tracker and the sticky `CONNECTIVITY_ACTION` broadcast.

use std::collections::{BTreeMap, BTreeSet};

use crate::caps::*;
use crate::consts::*;
use crate::host::*;
use crate::link::*;
use crate::model::*;
use crate::score::*;

/// A network the Host (NetworkManager / systemd-networkd / the container's eth0) reports.
#[derive(Debug, Clone, PartialEq)]
pub struct HostNetwork {
    /// Stable name of the host connection, e.g. "eth0" (the key for later updates).
    pub name: String,
    /// `TRANSPORT_ETHERNET`, `TRANSPORT_WIFI`, `TRANSPORT_CELLULAR`...
    pub transport: u32,
    pub link_properties: LinkProperties,
    pub metered: bool,
    /// The Host says the network works (we never probe: `NET_CAPABILITY_VALIDATED`).
    pub validated: bool,
    pub ssid: Option<String>,
    pub up_kbps: i32,
    pub down_kbps: i32,
}

impl HostNetwork {
    /// An ethernet-like, unmetered, validated network on `iface` (what the container's eth0 is).
    pub fn ethernet(name: &str, iface: &str, addr: &str, gateway: &str, dns: &[&str]) -> HostNetwork {
        let mut lp = LinkProperties::new();
        lp.set_interface_name(iface);
        let a: LinkAddress = addr.parse().expect("address");
        lp.add_link_address(a);
        lp.add_route(RouteInfo::unicast(a.prefix(), None, Some(iface))).unwrap();
        lp.add_route(RouteInfo::unicast(IpPrefix::default_v4(), Some(gateway.parse().unwrap()), Some(iface))).unwrap();
        for d in dns {
            lp.add_dns_server(d.parse().unwrap());
        }
        HostNetwork {
            name: name.into(),
            transport: TRANSPORT_ETHERNET,
            link_properties: lp,
            metered: false,
            validated: true,
            ssid: None,
            up_kbps: 1_000_000,
            down_kbps: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentKind {
    Host(String),
    Vpn(i32),
}

/// `NetworkAgentInfo`.
#[derive(Debug, Clone)]
pub(crate) struct Nai {
    pub net_id: i32,
    pub kind: AgentKind,
    /// The capabilities as the agent declared them (the Host's / the Vpn's view).
    pub declared_caps: NetworkCapabilities,
    /// What apps see (`declared_caps` + the capabilities ConnectivityService manages).
    pub caps: NetworkCapabilities,
    pub lp: LinkProperties,
    pub info: NetworkInfo,
    pub score: FullScore,
    pub ever_connected: bool,
    pub validated: bool,
    pub requests: BTreeSet<i32>,
    pub declared_underlying: Option<Vec<Network>>,
    pub allow_bypass: bool,
    #[allow(dead_code)] // kept for dumpsys
    pub exclude_local_routes: bool,
    /// Set by `begin_network_teardown`: when the network is torn down (ms).
    pub teardown_at: Option<u64>,
}

impl Nai {
    pub fn network(&self) -> Network {
        Network::new(self.net_id)
    }
    pub fn is_vpn(&self) -> bool {
        matches!(self.kind, AgentKind::Vpn(_))
    }
    pub fn satisfies(&self, r: &NetworkRequest) -> bool {
        self.ever_connected && r.network_capabilities.satisfied_by_network_capabilities(&self.caps)
    }
}

/// `NetworkRequestInfo`.
#[derive(Debug, Clone)]
pub(crate) struct Nri {
    pub request: NetworkRequest,
    pub as_uid: i32,
    pub uid: i32,
    #[allow(dead_code)] // kept for dumpsys
    pub pid: i32,
    #[allow(dead_code)]
    pub package: String,
    pub callback: Option<CallbackId>,
    #[allow(dead_code)]
    pub callback_flags: i32,
    pub declared_methods: i32,
    pub satisfier: Option<i32>,
    pub deadline_ms: Option<u64>,
    /// `mDefaultRequest`.
    pub is_system_default: bool,
}

/// `DECLARED_METHODS_ALL` / `_NONE` (ConnectivityManager.NetworkCallback).
pub const DECLARED_METHODS_ALL: i32 = !0;
pub const DECLARED_METHODS_NONE: i32 = 0;
/// `MAX_NETWORK_REQUESTS_PER_UID - 1` (ConnectivityService.java: 100 - 1).
pub const MAX_NETWORK_REQUESTS_PER_UID: usize = 99;
/// `ConnectivityManager.Errors.TOO_MANY_REQUESTS`.
pub const ERROR_TOO_MANY_REQUESTS: i32 = 1;
/// `NetIdManager.MIN_NET_ID`: first netId handed out (netd's `NETID_UNSET` = 0 and the reserved
/// dummy / local ids sit below).
pub const MIN_NET_ID: i32 = 100;
pub const MAX_NET_ID: i32 = 65535 - 1;

/// `LegacyTypeTracker`.
#[derive(Debug, Clone, Default)]
pub(crate) struct LegacyTracker {
    pub supported: BTreeSet<i32>,
    pub lists: BTreeMap<i32, Vec<i32>>,
    /// The network the tracker last saw as the system default.
    pub default: Option<i32>,
}

/// The ConnectivityService core.
pub struct ConnectivityService {
    pub(crate) next_net_id: i32,
    pub(crate) next_request_id: i32,
    pub(crate) next_provider_id: i32,
    pub(crate) networks: BTreeMap<i32, Nai>,
    pub(crate) requests: Vec<Nri>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) now_ms: u64,
    pub(crate) legacy: LegacyTracker,
    pub(crate) default_inet_condition: i32,
    pub(crate) global_proxy: Option<ProxyInfo>,
    pub(crate) uid_blocked_reasons: BTreeMap<i32, i32>,
    pub(crate) vpn_blocked_ranges: Vec<UidRange>,
    pub(crate) vpn_network_preferences: BTreeMap<String, Vec<UidRange>>,
    pub(crate) firewall_rules: BTreeMap<(i32, i32), i32>,
    pub(crate) firewall_chains: BTreeSet<i32>,
    pub(crate) data_saver_enabled: bool,
    pub(crate) connectivity_reports: Vec<(i32, i32, bool)>,
    pub(crate) vpns: BTreeMap<i32, crate::vpn::Vpn>,
    pub(crate) tun: Box<dyn crate::tun::TunDevice>,
    pub(crate) store: Box<dyn crate::vpn::Store>,
}

impl Default for ConnectivityService {
    fn default() -> Self {
        ConnectivityService::new()
    }
}

fn legacy_type_for_transport(t: u32) -> i32 {
    // NetworkCapabilitiesUtils.deduceTransportTypeForLegacyNetworkType, inverted.
    match t {
        TRANSPORT_WIFI => TYPE_WIFI,
        TRANSPORT_CELLULAR => TYPE_MOBILE,
        TRANSPORT_ETHERNET => TYPE_ETHERNET,
        TRANSPORT_VPN => TYPE_VPN,
        TRANSPORT_BLUETOOTH => TYPE_BLUETOOTH,
        TRANSPORT_TEST => TYPE_TEST,
        _ => TYPE_NONE,
    }
}

impl ConnectivityService {
    /// A service with the default request registered and the legacy types the Rubisco phone
    /// reports as supported: WIFI, ETHERNET, MOBILE (always reported DISCONNECTED: apps that do
    /// `getNetworkInfo(TYPE_MOBILE).isConnected()` must not get null) and VPN.
    pub fn new() -> ConnectivityService {
        let mut cs = ConnectivityService {
            next_net_id: MIN_NET_ID,
            next_request_id: FIRST_REQUEST_ID,
            next_provider_id: 0,
            networks: BTreeMap::new(),
            requests: Vec::new(),
            effects: Vec::new(),
            now_ms: 0,
            legacy: LegacyTracker::default(),
            default_inet_condition: 0,
            global_proxy: None,
            uid_blocked_reasons: BTreeMap::new(),
            vpn_blocked_ranges: Vec::new(),
            vpn_network_preferences: BTreeMap::new(),
            firewall_rules: BTreeMap::new(),
            firewall_chains: BTreeSet::new(),
            data_saver_enabled: false,
            connectivity_reports: Vec::new(),
            vpns: BTreeMap::new(),
            tun: Box::new(crate::tun::NoTun),
            store: Box::new(crate::vpn::MemStore::default()),
        };
        cs.legacy.supported.extend([TYPE_WIFI, TYPE_ETHERNET, TYPE_MOBILE, TYPE_VPN]);
        // createDefaultRequest(): createDefaultInternetRequestForTransport(TYPE_NONE, REQUEST)
        let mut nc = NetworkCapabilities::new();
        nc.add_capability(NET_CAPABILITY_INTERNET);
        nc.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
        nc.requestor_uid = SYSTEM_UID;
        nc.requestor_package_name = Some("android".into());
        let id = cs.next_request_id();
        let req = NetworkRequest::new(nc, TYPE_NONE, id, RequestType::Request);
        cs.requests.push(Nri {
            request: req,
            as_uid: SYSTEM_UID,
            uid: SYSTEM_UID,
            pid: 0,
            package: "android".into(),
            callback: None,
            callback_flags: 0,
            declared_methods: DECLARED_METHODS_ALL,
            satisfier: None,
            deadline_ms: None,
            is_system_default: true,
        });
        cs
    }

    /// Plug the real (or fake) tun device factory used by `establishVpn`.
    pub fn set_tun_device(&mut self, tun: Box<dyn crate::tun::TunDevice>) {
        self.tun = tun;
    }
    /// Plug persistence for the VPN consent / always-on settings.
    pub fn set_store(&mut self, store: Box<dyn crate::vpn::Store>) {
        self.store = store;
    }

    pub(crate) fn next_request_id(&mut self) -> i32 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }
    fn next_net_id(&mut self) -> i32 {
        loop {
            let id = self.next_net_id;
            self.next_net_id = if id >= MAX_NET_ID { MIN_NET_ID } else { id + 1 };
            if !self.networks.contains_key(&id) {
                return id;
            }
        }
    }
    pub(crate) fn push(&mut self, e: Effect) {
        self.effects.push(e);
    }
    /// Drain the effects queued since the last call (in order).
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
    /// Time passes: request timeouts (`EVENT_TIMEOUT_NETWORK_REQUEST` -> onUnavailable) and
    /// scheduled network teardowns.
    pub fn tick(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
        // Timed-out requests.
        let due: Vec<i32> = self
            .requests
            .iter()
            .filter(|n| n.deadline_ms.map_or(false, |d| d <= now_ms) && n.satisfier.is_none())
            .map(|n| n.request.request_id)
            .collect();
        for id in due {
            if let Some(i) = self.nri_index(id) {
                let nri = self.requests.remove(i);
                self.remove_request_bookkeeping(&nri);
                self.callback_for(&nri, None, CallbackEvent::Unavailable);
            }
        }
        // Lingering networks whose time is up.
        let gone: Vec<i32> =
            self.networks.values().filter(|n| n.teardown_at.map_or(false, |t| t <= now_ms)).map(|n| n.net_id).collect();
        for id in gone {
            self.disconnect_and_destroy(id);
        }
    }

    // ------------------------------------------------------------------ host networks

    /// Capabilities the Host's declaration implies (before ConnectivityService adds VALIDATED/FOREGROUND).
    fn host_declared_caps(h: &HostNetwork) -> NetworkCapabilities {
        let mut nc = NetworkCapabilities::new();
        nc.add_transport_type(h.transport);
        nc.add_capability(NET_CAPABILITY_INTERNET);
        nc.add_capability(NET_CAPABILITY_NOT_ROAMING);
        nc.add_capability(NET_CAPABILITY_NOT_CONGESTED);
        nc.add_capability(NET_CAPABILITY_NOT_SUSPENDED);
        nc.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
        nc.set_capability(NET_CAPABILITY_NOT_METERED, !h.metered);
        nc.link_up_bandwidth_kbps = h.up_kbps;
        nc.link_down_bandwidth_kbps = h.down_kbps;
        nc.ssid = h.ssid.clone();
        nc
    }

    fn find_host(&self, name: &str) -> Option<i32> {
        self.networks.values().find(|n| matches!(&n.kind, AgentKind::Host(h) if h == name)).map(|n| n.net_id)
    }

    /// The Host reports a (new or changed) network. A new name registers an agent and connects it
    /// (`registerNetworkAgent` + `CONNECTED`: netd network create, interface, routes, DNS, rematch,
    /// callbacks); a known name updates link properties and capabilities in place.
    pub fn host_network_changed(&mut self, h: HostNetwork) {
        let declared = Self::host_declared_caps(&h);
        match self.find_host(&h.name) {
            None => {
                let legacy = legacy_type_for_transport(h.transport);
                let net_id = self.register_agent(
                    AgentKind::Host(h.name.clone()),
                    declared,
                    h.link_properties.clone(),
                    legacy,
                    h.validated,
                    false,
                    false,
                );
                let _ = net_id;
            }
            Some(id) => {
                if let Some(n) = self.networks.get_mut(&id) {
                    n.validated = h.validated;
                }
                self.update_agent_link_properties(id, h.link_properties.clone());
                self.update_agent_capabilities(id, declared);
            }
        }
    }

    /// The Host's network went away (`NetworkAgent.unregister()` => `DISCONNECTED`).
    pub fn host_network_removed(&mut self, name: &str) {
        if let Some(id) = self.find_host(name) {
            self.disconnect_and_destroy(id);
        }
    }

    /// The Host's validity verdict changed (`NetworkMonitor` result): adds/removes
    /// `NET_CAPABILITY_VALIDATED` (and rematches, as `updateCapabilities` does).
    pub fn host_network_validated(&mut self, name: &str, validated: bool) {
        if let Some(id) = self.find_host(name) {
            if let Some(n) = self.networks.get_mut(&id) {
                n.validated = validated;
                n.score.is_validated = validated;
                if validated {
                    n.score.ever_validated = true;
                }
            }
            let declared = self.networks[&id].declared_caps.clone();
            self.update_agent_capabilities(id, declared);
        }
    }

    /// Graceful removal ("the host will drop this network in `linger_ms`", e.g. wifi roaming):
    /// sends `onLosing(maxMsToLive)` to the requests it satisfies, then `tick` disconnects it.
    pub fn begin_network_teardown(&mut self, name: &str, linger_ms: u64) {
        if let Some(id) = self.find_host(name) {
            let at = self.now_ms + linger_ms;
            if let Some(n) = self.networks.get_mut(&id) {
                n.teardown_at = Some(at);
            }
            self.notify_network_callbacks(id, |n| CallbackEvent::Losing { network: n, max_ms_to_live: linger_ms as i32 });
        }
    }

    // ------------------------------------------------------------------ agents

    /// `handleRegisterNetworkAgent` + the first `CONNECTED` `NetworkInfo`: allocate a netId,
    /// create the native network, set interfaces/routes/DNS, then rematch (callbacks).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_agent(
        &mut self,
        kind: AgentKind,
        declared: NetworkCapabilities,
        lp: LinkProperties,
        legacy_type: i32,
        validated: bool,
        allow_bypass: bool,
        exclude_local_routes: bool,
    ) -> i32 {
        let net_id = self.next_net_id();
        let mut info = NetworkInfo::new(legacy_type, 0, network_type_name(legacy_type), "");
        info.is_available = true;
        info.set_detailed_state(DetailedState::Connecting, None, None);
        let is_vpn = matches!(kind, AgentKind::Vpn(_));
        let mut nai = Nai {
            net_id,
            kind,
            declared_caps: declared.clone(),
            caps: declared,
            lp: lp.clone(),
            info,
            score: FullScore { is_vpn, is_validated: validated, ever_validated: validated, ever_evaluated: true, ..Default::default() },
            ever_connected: false,
            validated,
            requests: BTreeSet::new(),
            declared_underlying: None,
            allow_bypass,
            exclude_local_routes,
            teardown_at: None,
        };
        // updateNetworkInfo(CONNECTED): shouldCreateNativeNetwork -> createNativeNetwork.
        let native = if is_vpn {
            NativeNetworkKind::Virtual { secure: !allow_bypass, exclude_local_routes }
        } else {
            NativeNetworkKind::Physical
        };
        self.push(Effect::Netd(NetdOp::NetworkCreate { net_id, kind: native }));
        // The first mixInCapabilities (VALIDATED, FOREGROUND, underlying capabilities for VPNs).
        nai.info.set_detailed_state(DetailedState::Connected, None, None);
        nai.ever_connected = true;
        nai.score.is_unmetered = !nai.declared_caps.is_metered();
        self.networks.insert(net_id, nai);
        let caps = self.mix_in_capabilities(net_id, &self.networks[&net_id].declared_caps.clone());
        {
            let n = self.networks.get_mut(&net_id).unwrap();
            n.caps = caps;
        }
        self.apply_initial_link_properties(net_id);
        if let Some(AgentKind::Vpn(_)) = self.networks.get(&net_id).map(|n| n.kind.clone()) {
            let ranges = self.networks[&net_id].caps.uids.clone().unwrap_or_default();
            if !ranges.is_empty() {
                self.push(Effect::Netd(NetdOp::NetworkAddUidRanges { net_id, ranges }));
            }
        }
        self.rematch();
        self.refresh_vpn_capabilities();
        net_id
    }

    /// `applyInitialLinkProperties` / `updateLinkProperties` for a new network: interfaces, routes, DNS.
    fn apply_initial_link_properties(&mut self, net_id: i32) {
        let lp = self.networks[&net_id].lp.clone();
        self.apply_link_properties_diff(net_id, &LinkProperties::new(), &lp);
    }

    /// Netd calls that turn `old` link properties into `new` (`updateInterfaces`, `updateRoutes`,
    /// `updateDnses` in ConnectivityService.updateLinkProperties).
    fn apply_link_properties_diff(&mut self, net_id: i32, old: &LinkProperties, new: &LinkProperties) {
        if old.interface_name != new.interface_name {
            if let Some(i) = &old.interface_name {
                self.push(Effect::Netd(NetdOp::NetworkRemoveInterface { net_id, interface: i.clone() }));
            }
            if let Some(i) = &new.interface_name {
                self.push(Effect::Netd(NetdOp::NetworkAddInterface { net_id, interface: i.clone() }));
            }
        }
        let iface = new.interface_name.clone().or_else(|| old.interface_name.clone()).unwrap_or_default();
        for r in &old.routes {
            if !new.routes.contains(r) && r.route_type == RTN_UNICAST {
                self.push(Effect::Netd(NetdOp::NetworkRemoveRoute {
                    net_id,
                    interface: r.interface.clone().unwrap_or_else(|| iface.clone()),
                    destination: r.destination,
                    next_hop: r.gateway,
                }));
            }
        }
        // On-link routes first: netd (the kernel) refuses `default via 10.0.2.2` in a table that has no route to 10.0.2.0/24 yet
        // (ENETUNREACH), and a link's route list may come in any order (a kernel dump lists 0.0.0.0/0 first).
        let mut added: Vec<&RouteInfo> = new.routes.iter().collect();
        added.sort_by_key(|r| r.gateway.is_some());
        for r in added {
            if !old.routes.contains(r) && r.route_type == RTN_UNICAST {
                self.push(Effect::Netd(NetdOp::NetworkAddRoute {
                    net_id,
                    interface: r.interface.clone().unwrap_or_else(|| iface.clone()),
                    destination: r.destination,
                    next_hop: r.gateway,
                    mtu: r.mtu,
                }));
            }
        }
        if old.dns_servers != new.dns_servers || old.domains != new.domains || old == &LinkProperties::new() {
            let domains: Vec<String> = new
                .domains
                .as_deref()
                .map(|d| d.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default();
            self.push(Effect::Netd(NetdOp::SetResolverConfiguration {
                net_id,
                servers: new.dns_servers.clone(),
                domains,
            }));
        }
        if old.mtu != new.mtu && new.mtu > 0 {
            if let Some(i) = &new.interface_name {
                self.push(Effect::Netd(NetdOp::InterfaceSetMtu { interface: i.clone(), mtu: new.mtu }));
            }
        }
    }

    /// `handleUpdateLinkProperties`: apply to netd, `CALLBACK_IP_CHANGED` to the requests it satisfies.
    pub(crate) fn update_agent_link_properties(&mut self, net_id: i32, new_lp: LinkProperties) {
        let Some(old) = self.networks.get(&net_id).map(|n| n.lp.clone()) else { return };
        if old == new_lp {
            return;
        }
        self.apply_link_properties_diff(net_id, &old, &new_lp);
        let proxy_changed = old.http_proxy != new_lp.http_proxy;
        self.networks.get_mut(&net_id).unwrap().lp = new_lp.clone();
        self.notify_network_callbacks(net_id, |n| CallbackEvent::LinkPropertiesChanged {
            network: n,
            link_properties: new_lp.clone(),
        });
        if proxy_changed && self.is_default_network(net_id) {
            self.push(Effect::ProxyChanged);
        }
        self.refresh_vpn_capabilities();
    }

    /// `updateCapabilities`: mix in the managed capabilities, then if only listen requests are
    /// affected (`processListenRequests`) or else rematch + `CALLBACK_CAP_CHANGED`.
    pub(crate) fn update_agent_capabilities(&mut self, net_id: i32, declared: NetworkCapabilities) {
        let Some(old) = self.networks.get(&net_id).cloned() else { return };
        let new_nc = self.mix_in_capabilities(net_id, &declared);
        {
            let n = self.networks.get_mut(&net_id).unwrap();
            n.declared_caps = declared;
            n.score.is_unmetered = !new_nc.is_metered();
            n.score.is_validated = n.validated;
        }
        if old.caps == new_nc {
            return;
        }
        // VPN uid ranges changed => netd.
        if old.caps.uids != new_nc.uids && old.kind != AgentKind::Host(String::new()) && old.is_vpn() {
            let o = old.caps.uids.clone().unwrap_or_default();
            let nw = new_nc.uids.clone().unwrap_or_default();
            let removed: Vec<UidRange> = o.iter().filter(|r| !nw.contains(r)).cloned().collect();
            let added: Vec<UidRange> = nw.iter().filter(|r| !o.contains(r)).cloned().collect();
            if !added.is_empty() {
                self.push(Effect::Netd(NetdOp::NetworkAddUidRanges { net_id, ranges: added }));
            }
            if !removed.is_empty() {
                self.push(Effect::Netd(NetdOp::NetworkRemoveUidRanges { net_id, ranges: removed }));
            }
        }
        self.networks.get_mut(&net_id).unwrap().caps = new_nc.clone();
        let old_score = old.score;
        let new_score = self.networks[&net_id].score;
        if old_score == new_score && new_nc.equal_requestable_capabilities(&old.caps) {
            // processListenRequests: lost, then CAP_CHANGED, then newly satisfied.
            self.process_newly_lost_listen_requests(net_id);
            self.notify_network_callbacks(net_id, |n| CallbackEvent::CapabilitiesChanged {
                network: n,
                caps: new_nc.clone(),
            });
            self.process_newly_satisfied_listen_requests(net_id);
        } else {
            self.rematch();
            if self.networks.contains_key(&net_id) {
                let nc = self.networks[&net_id].caps.clone();
                self.notify_network_callbacks(net_id, |n| CallbackEvent::CapabilitiesChanged { network: n, caps: nc.clone() });
            }
        }
        // updateNetworkInfoForRoamingAndSuspended
        let prev_susp = !old.caps.has_capability(NET_CAPABILITY_NOT_SUSPENDED);
        let susp = !new_nc.has_capability(NET_CAPABILITY_NOT_SUSPENDED);
        if prev_susp != susp && self.networks.contains_key(&net_id) {
            self.notify_network_callbacks(net_id, |n| {
                if susp { CallbackEvent::Suspended { network: n } } else { CallbackEvent::Resumed { network: n } }
            });
        }
        // Metered changes change the blocked state of uids with metered restrictions.
        if old.caps.is_metered() != new_nc.is_metered() {
            self.notify_blocked_for_metered_change(net_id, old.caps.is_metered(), new_nc.is_metered());
        }
        self.refresh_vpn_capabilities();
    }

    /// `mixInCapabilities` (ConnectivityService.java): VALIDATED / FOREGROUND, NOT_SUSPENDED and
    /// NOT_ROAMING for non-cellular, and for VPNs the capabilities derived from the underlying networks.
    pub(crate) fn mix_in_capabilities(&self, net_id: i32, declared: &NetworkCapabilities) -> NetworkCapabilities {
        let mut nc = declared.clone();
        let Some(nai) = self.networks.get(&net_id) else { return nc };
        nc.set_capability(NET_CAPABILITY_VALIDATED, nai.validated);
        nc.remove_capability(NET_CAPABILITY_CAPTIVE_PORTAL);
        nc.remove_capability(NET_CAPABILITY_PARTIAL_CONNECTIVITY);
        nc.set_capability(NET_CAPABILITY_FOREGROUND, !self.is_background_network(nai));
        if !nc.has_transport(TRANSPORT_CELLULAR) {
            nc.add_capability(NET_CAPABILITY_NOT_SUSPENDED);
            nc.add_capability(NET_CAPABILITY_NOT_ROAMING);
        }
        if nai.is_vpn() {
            self.apply_underlying_capabilities(nai, declared, &mut nc);
        }
        nc
    }

    fn is_background_network(&self, nai: &Nai) -> bool {
        if nai.is_vpn() {
            return false;
        }
        let (mut fg, mut bg) = (0, 0);
        for rid in &nai.requests {
            if let Some(n) = self.requests.iter().find(|r| r.request.request_id == *rid) {
                match n.request.request_type {
                    RequestType::Request | RequestType::Reservation => fg += 1,
                    RequestType::BackgroundRequest => bg += 1,
                    _ => {}
                }
            }
        }
        fg == 0 && bg > 0
    }

    /// `applyUnderlyingCapabilities` (ConnectivityService.java:11085).
    fn apply_underlying_capabilities(&self, vpn: &Nai, agent_caps: &NetworkCapabilities, new_nc: &mut NetworkCapabilities) {
        let mut underlying: Option<Vec<Network>> = vpn.declared_underlying.clone();
        if underlying.is_none() {
            // underlyingNetworksOrDefault: the default network of the VPN's owner.
            if let Some(d) = self.default_network_for_uid(agent_caps.owner_uid) {
                underlying = Some(vec![Network::new(d)]);
            }
        }
        let mut transports: u32 = agent_caps.transports;
        let (mut down, mut up) = (LINK_BANDWIDTH_UNSPECIFIED, LINK_BANDWIDTH_UNSPECIFIED);
        let mut metered = !agent_caps.has_capability(NET_CAPABILITY_NOT_METERED);
        let (mut roaming, mut congested, mut suspended) = (false, false, true);
        let mut had = false;
        let mut new_under: Option<Vec<Network>> = None;
        if let Some(list) = underlying {
            let mut v = Vec::new();
            for n in list {
                let Some(u) = self.networks.get(&n.net_id) else { continue };
                if u.net_id == vpn.net_id {
                    continue;
                }
                had = true;
                transports |= u.caps.transports;
                down = min_bandwidth(down, u.caps.link_down_bandwidth_kbps);
                up = min_bandwidth(up, u.caps.link_up_bandwidth_kbps);
                metered |= !u.caps.has_capability(NET_CAPABILITY_NOT_METERED);
                roaming |= !u.caps.has_capability(NET_CAPABILITY_NOT_ROAMING);
                congested |= !u.caps.has_capability(NET_CAPABILITY_NOT_CONGESTED);
                suspended &= !u.caps.has_capability(NET_CAPABILITY_NOT_SUSPENDED);
                v.push(n);
            }
            new_under = Some(v);
        }
        if !had {
            metered = true;
            roaming = false;
            congested = false;
            suspended = false;
        }
        new_nc.transports = transports;
        new_nc.link_down_bandwidth_kbps = down;
        new_nc.link_up_bandwidth_kbps = up;
        new_nc.set_capability(NET_CAPABILITY_NOT_METERED, !metered);
        new_nc.set_capability(NET_CAPABILITY_NOT_ROAMING, !roaming);
        new_nc.set_capability(NET_CAPABILITY_NOT_CONGESTED, !congested);
        new_nc.set_capability(NET_CAPABILITY_NOT_SUSPENDED, !suspended);
        new_nc.underlying_networks = new_under;
    }

    /// `propagateUnderlyingNetworkCapabilities`: recompute every VPN's capabilities.
    pub(crate) fn refresh_vpn_capabilities(&mut self) {
        let ids: Vec<i32> = self.networks.values().filter(|n| n.is_vpn()).map(|n| n.net_id).collect();
        for id in ids {
            let declared = self.networks[&id].declared_caps.clone();
            let new_nc = self.mix_in_capabilities(id, &declared);
            if new_nc != self.networks[&id].caps {
                self.networks.get_mut(&id).unwrap().caps = new_nc.clone();
                self.rematch();
                if self.networks.contains_key(&id) {
                    self.notify_network_callbacks(id, |n| CallbackEvent::CapabilitiesChanged { network: n, caps: new_nc.clone() });
                }
            }
        }
    }

    /// `updateNetworkInfo(DISCONNECTED)` => `disconnectAndDestroyNetwork`.
    pub(crate) fn disconnect_and_destroy(&mut self, net_id: i32) {
        let Some(nai) = self.networks.get(&net_id).cloned() else { return };
        let was_default = self.is_default_network(net_id);
        if was_default {
            self.default_inet_condition = 0;
        }
        // CALLBACK_LOST to every request the network satisfied (before it is removed).
        self.notify_network_callbacks(net_id, |n| CallbackEvent::Lost { network: n });
        // The legacy tracker (DISCONNECTED broadcast) while the network info still exists.
        let mut info = nai.info.clone();
        info.set_detailed_state(DetailedState::Disconnected, None, None);
        self.networks.get_mut(&net_id).unwrap().info = info;
        let legacy_type = nai.info.network_type;
        // Remove from the tracker, and clear the satisfier of the requests it was serving.
        let had_default_request = self.requests.iter().any(|r| r.is_system_default && r.satisfier == Some(net_id));
        for r in self.requests.iter_mut() {
            if r.satisfier == Some(net_id) {
                r.satisfier = None;
            }
        }
        if let Some(ifc) = nai.lp.interface_name.clone() {
            self.push(Effect::Netd(NetdOp::NetworkRemoveInterface { net_id, interface: ifc }));
        }
        if had_default_request {
            self.push(Effect::Netd(NetdOp::NetworkSetDefault { net_id: None }));
        }
        self.push(Effect::Netd(NetdOp::NetworkDestroy { net_id }));
        if self.legacy.default == Some(net_id) {
            self.legacy.default = None;
        }
        self.legacy_remove(legacy_type, net_id, was_default);
        if nai.is_vpn() {
            self.legacy_remove(TYPE_VPN, net_id, false);
        }
        self.networks.remove(&net_id);
        self.refresh_vpn_capabilities();
        // The remaining networks take over (callbacks: Available(new) after Lost(old)).
        self.rematch();
        if nai.is_vpn() {
            self.push(Effect::ProxyChanged);
        }
    }

    // ------------------------------------------------------------------ rematch

    fn nri_index(&self, request_id: i32) -> Option<usize> {
        self.requests.iter().position(|r| r.request.request_id == request_id)
    }

    /// The default (system) request's satisfier.
    pub(crate) fn default_network(&self) -> Option<i32> {
        self.requests.iter().find(|r| r.is_system_default).and_then(|r| r.satisfier)
    }
    pub(crate) fn is_default_network(&self, net_id: i32) -> bool {
        self.default_network() == Some(net_id)
    }

    /// `getDefaultNetworkForUid`: the satisfier of the default request for the uid
    /// (no per-profile preferences in Rubisco: always the system default).
    pub(crate) fn default_network_for_uid(&self, _uid: i32) -> Option<i32> {
        self.default_network()
    }

    /// `rematchAllNetworksAndRequests` + `applyNetworkReassignment`.
    pub(crate) fn rematch(&mut self) {
        // computeNetworkReassignment: per (non-listen) request, rank the networks that satisfy it.
        let mut changes: Vec<(usize, Option<i32>, Option<i32>)> = Vec::new();
        for (i, nri) in self.requests.iter().enumerate() {
            if nri.request.is_listen() {
                continue;
            }
            let cands: Vec<Rankable<'_>> = self
                .networks
                .values()
                .filter(|n| n.satisfies(&nri.request))
                .map(|n| Rankable { id: n.net_id, score: &n.score, caps: &n.caps })
                .collect();
            let best = get_best_network(&cands, nri.satisfier);
            if best != nri.satisfier {
                changes.push((i, nri.satisfier, best));
            }
        }
        if changes.is_empty() {
            // Nothing is reassigned, but listen requests may have changed.
            self.rematch_listens();
            self.update_legacy_tracker_for_rematch();
            return;
        }
        // updateSatisfiersForRematchRequest
        for (i, old, new) in &changes {
            let rid = self.requests[*i].request.request_id;
            if let Some(o) = old {
                if let Some(n) = self.networks.get_mut(o) {
                    n.requests.remove(&rid);
                }
            }
            if let Some(nw) = new {
                if let Some(n) = self.networks.get_mut(nw) {
                    n.requests.insert(rid);
                }
            }
            self.requests[*i].satisfier = *new;
        }
        // processDefaultNetworkChanges: the system default => netd + legacy tracker.
        let default_change = changes.iter().find(|(i, _, _)| self.requests[*i].is_system_default).cloned();
        if let Some((_, old, new)) = default_change {
            self.make_default(old, new);
        }
        // Callbacks of the reassignments (notifyNetworkAvailable / CALLBACK_LOST for the old network).
        for (i, old, new) in &changes {
            let nri = self.requests[*i].clone();
            if let Some(nw) = new {
                self.notify_network_available(*nw, &nri);
            } else if let Some(o) = old {
                self.callback_for(&nri, Some(*o), CallbackEvent::Lost { network: Network::new(*o) });
            }
        }
        // Listen requests, in network order.
        self.rematch_listens();
        // Background/foreground changes of the network capabilities.
        let ids: Vec<i32> = self.networks.keys().cloned().collect();
        for id in ids {
            if let Some(n) = self.networks.get(&id) {
                let declared = n.declared_caps.clone();
                let nc = self.mix_in_capabilities(id, &declared);
                if nc != self.networks[&id].caps && !self.networks[&id].is_vpn() {
                    self.networks.get_mut(&id).unwrap().caps = nc.clone();
                    self.notify_network_callbacks(id, |n| CallbackEvent::CapabilitiesChanged { network: n, caps: nc.clone() });
                }
            }
        }
        self.update_legacy_tracker_for_rematch();
    }

    fn rematch_listens(&mut self) {
        let ids: Vec<i32> = self.networks.keys().cloned().collect();
        for id in ids {
            self.process_newly_lost_listen_requests(id);
            self.process_newly_satisfied_listen_requests(id);
        }
    }

    fn process_newly_lost_listen_requests(&mut self, net_id: i32) {
        let Some(nai) = self.networks.get(&net_id).cloned() else { return };
        let lost: Vec<usize> = (0..self.requests.len())
            .filter(|i| {
                let r = &self.requests[*i].request;
                r.is_listen() && nai.requests.contains(&r.request_id) && !nai.satisfies(r)
            })
            .collect();
        for i in lost {
            let nri = self.requests[i].clone();
            self.networks.get_mut(&net_id).unwrap().requests.remove(&nri.request.request_id);
            self.callback_for(&nri, Some(net_id), CallbackEvent::Lost { network: Network::new(net_id) });
        }
    }

    fn process_newly_satisfied_listen_requests(&mut self, net_id: i32) {
        let Some(nai) = self.networks.get(&net_id).cloned() else { return };
        let newly: Vec<usize> = (0..self.requests.len())
            .filter(|i| {
                let r = &self.requests[*i].request;
                r.is_listen() && nai.satisfies(r) && !nai.requests.contains(&r.request_id)
            })
            .collect();
        for i in newly {
            let nri = self.requests[i].clone();
            self.networks.get_mut(&net_id).unwrap().requests.insert(nri.request.request_id);
            self.notify_network_available(net_id, &nri);
        }
    }

    /// `makeDefault`: tell netd, remember the legacy inet condition.
    fn make_default(&mut self, _old: Option<i32>, new: Option<i32>) {
        self.push(Effect::Netd(NetdOp::NetworkSetDefault { net_id: new }));
        self.default_inet_condition = match new.and_then(|n| self.networks.get(&n)) {
            Some(n) if n.validated => 100,
            _ => 0,
        };
        // Proxy of the new default network.
        self.push(Effect::ProxyChanged);
    }

    // ------------------------------------------------------------------ callbacks

    /// `callCallbackForRequest`: no callback for the default request, filter by declared methods.
    pub(crate) fn callback_for(&mut self, nri: &Nri, _nai: Option<i32>, event: CallbackEvent) {
        let Some(cb) = nri.callback else { return };
        // isCallbackOverridden: (declaredMethods & (1 << callbackId)) != 0
        if nri.declared_methods != DECLARED_METHODS_ALL && (nri.declared_methods & (1 << event.code())) == 0 {
            return;
        }
        self.effects.push(Effect::Callback { callback: cb, request: nri.request.clone(), event });
    }

    fn nri_by_id(&self, rid: i32) -> Option<Nri> {
        self.requests.iter().find(|r| r.request.request_id == rid).cloned()
    }

    /// `notifyNetworkAvailable`: CALLBACK_AVAILABLE with caps, link properties and blocked state.
    fn notify_network_available(&mut self, net_id: i32, nri: &Nri) {
        let Some(nai) = self.networks.get(&net_id) else { return };
        let ev = CallbackEvent::Available {
            network: nai.network(),
            caps: nai.caps.clone(),
            link_properties: nai.lp.clone(),
            blocked: self.blocked_state(nai, nri.as_uid),
        };
        self.callback_for(nri, Some(net_id), ev);
    }

    /// `notifyNetworkCallbacks(nai, type)`: to every request the network is satisfying.
    pub(crate) fn notify_network_callbacks(&mut self, net_id: i32, mk: impl Fn(Network) -> CallbackEvent) {
        let Some(nai) = self.networks.get(&net_id) else { return };
        let rids: Vec<i32> = nai.requests.iter().cloned().collect();
        for rid in rids {
            if let Some(nri) = self.nri_by_id(rid) {
                self.callback_for(&nri, Some(net_id), mk(Network::new(net_id)));
            }
        }
    }

    // ------------------------------------------------------------------ blocked state

    /// `isUidBlockedByVpn` (ConnectivityService.java:8037).
    pub(crate) fn is_uid_blocked_by_vpn(&self, uid: i32) -> bool {
        if let Some(v) = self.vpn_for_uid(uid) {
            if !self.networks[&v].allow_bypass {
                return false;
            }
        }
        self.vpn_blocked_ranges.iter().any(|r| r.contains(uid))
    }

    /// `getBlockedState(uid, reasons, metered, vpnBlocked)`.
    fn blocked_state_for(reasons: i32, metered: bool, vpn_blocked: bool) -> i32 {
        let mut r = reasons;
        if !metered {
            r &= !BLOCKED_METERED_REASON_MASK;
        }
        if vpn_blocked { r | BLOCKED_REASON_LOCKDOWN_VPN } else { r & !BLOCKED_REASON_LOCKDOWN_VPN }
    }

    pub(crate) fn blocked_state(&self, nai: &Nai, uid: i32) -> i32 {
        Self::blocked_state_for(
            *self.uid_blocked_reasons.get(&uid).unwrap_or(&BLOCKED_REASON_NONE),
            nai.caps.is_metered(),
            self.is_uid_blocked_by_vpn(uid),
        )
    }

    /// The policy layer (NetworkPolicyManagerService) tells which reasons block a uid
    /// (`ConnectivityManager.setUidBlockedReasons` / `onBlockedReasonChanged`): fires
    /// `CALLBACK_BLK_CHANGED` for the networks the uid's requests are on.
    pub fn set_uid_blocked_reasons(&mut self, uid: i32, reasons: i32) {
        let old_reasons = *self.uid_blocked_reasons.get(&uid).unwrap_or(&BLOCKED_REASON_NONE);
        if old_reasons == reasons {
            return;
        }
        if reasons == BLOCKED_REASON_NONE {
            self.uid_blocked_reasons.remove(&uid);
        } else {
            self.uid_blocked_reasons.insert(uid, reasons);
        }
        let vpn_blocked = self.is_uid_blocked_by_vpn(uid);
        let ids: Vec<i32> = self.networks.keys().cloned().collect();
        for id in ids {
            let metered = self.networks[&id].caps.is_metered();
            let old = Self::blocked_state_for(old_reasons, metered, vpn_blocked);
            let new = Self::blocked_state_for(reasons, metered, vpn_blocked);
            if old != new {
                self.notify_blocked(id, uid, new);
            }
        }
    }

    pub(crate) fn notify_blocked_pub(&mut self, net_id: i32, uid: i32, blocked: i32) {
        self.notify_blocked(net_id, uid, blocked)
    }

    fn notify_blocked(&mut self, net_id: i32, uid: i32, blocked: i32) {
        let rids: Vec<i32> = self.networks[&net_id].requests.iter().cloned().collect();
        for rid in rids {
            if let Some(nri) = self.nri_by_id(rid) {
                if nri.as_uid == uid {
                    self.callback_for(&nri, Some(net_id), CallbackEvent::BlockedStatusChanged { network: Network::new(net_id), blocked });
                }
            }
        }
    }

    fn notify_blocked_for_metered_change(&mut self, net_id: i32, old_metered: bool, new_metered: bool) {
        let uids: Vec<i32> = self.uid_blocked_reasons.keys().cloned().collect();
        for uid in uids {
            let r = self.uid_blocked_reasons[&uid];
            let vb = self.is_uid_blocked_by_vpn(uid);
            let old = Self::blocked_state_for(r, old_metered, vb);
            let new = Self::blocked_state_for(r, new_metered, vb);
            if old != new {
                self.notify_blocked(net_id, uid, new);
            }
        }
    }

    // ------------------------------------------------------------------ legacy tracker

    pub(crate) fn legacy_add(&mut self, t: i32, net_id: i32) {
        if !self.legacy.supported.contains(&t) {
            return;
        }
        let list = self.legacy.lists.entry(t).or_default();
        if list.contains(&net_id) {
            return;
        }
        list.push(net_id);
        let first = list.len() == 1;
        let is_default = self.is_default_network(net_id);
        if first || is_default {
            self.send_legacy_broadcast(net_id, DetailedState::Connected, t);
        }
    }

    pub(crate) fn legacy_remove(&mut self, t: i32, net_id: i32, was_default: bool) {
        let Some(list) = self.legacy.lists.get_mut(&t) else { return };
        if list.is_empty() {
            return;
        }
        let was_first = list[0] == net_id;
        let Some(pos) = list.iter().position(|x| *x == net_id) else { return };
        list.remove(pos);
        let replacement = list.first().cloned();
        if was_first || was_default {
            self.send_legacy_broadcast(net_id, DetailedState::Disconnected, t);
        }
        if let Some(rep) = replacement {
            if was_first {
                self.send_legacy_broadcast(rep, DetailedState::Connected, t);
            }
        }
    }

    /// `updateLegacyTypeTrackerAndVpnLockdownForRematch`.
    fn update_legacy_tracker_for_rematch(&mut self) {
        let def = self.default_network();
        if def != self.legacy.default {
            let old = self.legacy.default;
            self.legacy.default = def;
            if let Some(o) = old {
                if let Some(t) = self.networks.get(&o).map(|n| n.info.network_type) {
                    self.legacy_remove(t, o, true);
                }
            }
            if let Some(n) = def.and_then(|d| self.networks.get(&d)) {
                let t = n.info.network_type;
                let id = n.net_id;
                self.legacy_add(t, id);
            }
        }
        // A VPN is tracked as TYPE_VPN.
        let vpns: Vec<i32> = self.networks.values().filter(|n| n.is_vpn() && n.ever_connected).map(|n| n.net_id).collect();
        for v in vpns {
            self.legacy_add(TYPE_VPN, v);
        }
    }

    /// `sendLegacyNetworkBroadcast`.
    fn send_legacy_broadcast(&mut self, net_id: i32, state: DetailedState, t: i32) {
        let Some(nai) = self.networks.get(&net_id) else { return };
        let mut info = nai.info.clone();
        info.network_type = t;
        if state != DetailedState::Disconnected {
            info.set_detailed_state(state, None, info.extra_info.clone().as_deref());
            let b = ConnectivityBroadcast {
                network_info: info.clone(),
                network_type: t,
                is_failover: false,
                reason: None,
                extra_info: info.extra_info.clone(),
                other_network_info: None,
                no_connectivity: false,
                inet_condition: self.default_inet_condition,
            };
            self.push(Effect::StickyBroadcast(b));
        } else {
            let reason = info.reason.clone();
            info.set_detailed_state(state, reason.as_deref(), info.extra_info.clone().as_deref());
            let mut other = None;
            let mut no_conn = false;
            if nai.requests.iter().any(|r| self.requests.iter().any(|n| n.is_system_default && n.request.request_id == *r)) {
                // The default request's current satisfier (already the new one, or None).
                let sat = self.default_network().and_then(|d| self.networks.get(&d));
                match sat {
                    Some(s) if s.net_id != net_id => other = Some(s.info.clone()),
                    _ => no_conn = true,
                }
            }
            self.push(Effect::StickyBroadcast(ConnectivityBroadcast {
                network_info: info.clone(),
                network_type: t,
                is_failover: false,
                reason: info.reason.clone(),
                extra_info: info.extra_info.clone(),
                other_network_info: other.clone(),
                no_connectivity: no_conn,
                inet_condition: self.default_inet_condition,
            }));
            if let Some(o) = other {
                let ot = o.network_type;
                self.push(Effect::StickyBroadcast(ConnectivityBroadcast {
                    network_info: o,
                    network_type: ot,
                    is_failover: false,
                    reason: None,
                    extra_info: None,
                    other_network_info: None,
                    no_connectivity: false,
                    inet_condition: self.default_inet_condition,
                }));
            }
        }
    }

    // ------------------------------------------------------------------ requests

    fn enforce(&self, host: &dyn Host, c: &Caller, perm: &str) -> NetResult<()> {
        if host.check_permission(perm, c.pid, c.uid) {
            Ok(())
        } else {
            Err(NetError::Security(format!(
                "ConnectivityService: Neither user {} nor current process has {}.",
                c.uid, perm
            )))
        }
    }
    fn has(&self, host: &dyn Host, c: &Caller, perm: &str) -> bool {
        host.check_permission(perm, c.pid, c.uid)
    }
    pub(crate) fn enforce_access(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        self.enforce(host, c, PERM_ACCESS_NETWORK_STATE)
    }
    fn has_network_stack(&self, host: &dyn Host, c: &Caller) -> bool {
        self.has(host, c, PERM_NETWORK_STACK) || self.has(host, c, PERM_MAINLINE_NETWORK_STACK)
    }
    pub(crate) fn has_settings(&self, host: &dyn Host, c: &Caller) -> bool {
        self.has_network_stack(host, c) || self.has(host, c, PERM_NETWORK_SETTINGS)
    }
    pub(crate) fn enforce_network_stack_or_settings(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        if self.has_settings(host, c) {
            Ok(())
        } else {
            Err(NetError::Security(format!(
                "ConnectivityService: Neither user {} nor current process has {}.",
                c.uid, PERM_NETWORK_STACK
            )))
        }
    }
    /// `enforceChangePermission`: CHANGE_NETWORK_STATE, or WRITE_SETTINGS.
    fn enforce_change(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        if self.has(host, c, PERM_CHANGE_NETWORK_STATE) || self.has(host, c, PERM_WRITE_SETTINGS) {
            return Ok(());
        }
        Err(NetError::Security(format!(
            "ConnectivityService: Neither user {} nor current process has {}.",
            c.uid, PERM_CHANGE_NETWORK_STATE
        )))
    }

    /// `restrictRequestUidsForCallerAndSetRequestorInfo`.
    fn restrict_request_uids(&self, host: &dyn Host, c: &Caller, nc: &mut NetworkCapabilities) {
        if !self.has_settings(host, c) && nc.uids.is_some() {
            nc.set_single_uid(c.uid);
        }
        nc.requestor_uid = c.uid;
        nc.requestor_package_name = Some(c.package.clone());
        nc.administrator_uids.clear();
        nc.owner_uid = INVALID_UID;
    }

    fn ensure_requestable(&self, nc: &NetworkCapabilities) -> NetResult<()> {
        self.ensure_listenable(nc)?;
        if let Some(bad) = nc.first_non_requestable_capability() {
            return Err(NetError::IllegalArgument(format!("Cannot request network with capability {bad}")));
        }
        Ok(())
    }
    fn ensure_listenable(&self, nc: &NetworkCapabilities) -> NetResult<()> {
        if nc.network_specifier == Some(NetworkSpecifier::MatchAll) {
            return Err(NetError::IllegalArgument("A MatchAllNetworkSpecifier is not permitted".into()));
        }
        if !nc.allowed_uids.is_empty() {
            return Err(NetError::IllegalArgument("Can't request access UIDs".into()));
        }
        Ok(())
    }

    fn count_for_uid(&self, uid: i32) -> usize {
        self.requests.iter().filter(|r| r.uid == uid && r.callback.is_some()).count()
    }

    /// `requestNetwork` (IConnectivityManager): REQUEST / BACKGROUND_REQUEST / TRACK_DEFAULT /
    /// TRACK_SYSTEM_DEFAULT / LISTEN_FOR_BEST. Returns the registered `NetworkRequest`; matching
    /// networks produce `Effect::Callback`s immediately.
    #[allow(clippy::too_many_arguments)]
    pub fn request_network(
        &mut self,
        host: &dyn Host,
        caller: &Caller,
        as_uid: i32,
        caps: NetworkCapabilities,
        req_type: i32,
        callback: CallbackId,
        timeout_ms: i32,
        legacy_type: i32,
        callback_flags: i32,
        declared_methods: i32,
    ) -> NetResult<NetworkRequest> {
        let declared = if declared_methods == 0 { DECLARED_METHODS_ALL } else { declared_methods };
        if legacy_type != TYPE_NONE && !self.has_network_stack(host, caller) {
            return Err(NetError::Security("Insufficient permissions to specify legacy type".into()));
        }
        let default_nc = self.requests.iter().find(|r| r.is_system_default).unwrap().request.network_capabilities.clone();
        let calling_uid = caller.uid;
        let as_uid = if as_uid != INVALID_UID {
            if !self.has_settings(host, caller) {
                return Err(NetError::Security(format!(
                    "ConnectivityService: Neither user {} nor current process has {}.",
                    caller.uid, PERM_NETWORK_SETTINGS
                )));
            }
            as_uid
        } else {
            calling_uid
        };
        let rt = RequestType::from_ordinal(req_type)
            .ok_or_else(|| NetError::IllegalArgument(format!("Unsupported request type {req_type}")))?;
        let mut nc;
        match rt {
            RequestType::TrackDefault => {
                // copyDefaultNetworkCapabilitiesForUid
                nc = default_nc.clone();
                nc.remove_capability(NET_CAPABILITY_NOT_VPN);
                nc.set_single_uid(as_uid);
                self.restrict_request_uids(host, caller, &mut nc);
                self.enforce_access(host, caller)?;
            }
            RequestType::TrackSystemDefault => {
                if !self.has_settings(host, caller) {
                    return Err(NetError::Security("ConnectivityService: needs NETWORK_SETTINGS".into()));
                }
                nc = default_nc.clone();
            }
            RequestType::BackgroundRequest | RequestType::Request | RequestType::Reservation => {
                if rt == RequestType::BackgroundRequest && !self.has_settings(host, caller) {
                    return Err(NetError::Security("ConnectivityService: needs NETWORK_STACK or NETWORK_SETTINGS".into()));
                }
                nc = caps.clone();
                // enforceNetworkRequestPermissions
                if !nc.has_capability(NET_CAPABILITY_NOT_RESTRICTED) {
                    if !self.has(host, caller, PERM_CONNECTIVITY_USE_RESTRICTED_NETWORKS) && !self.has_settings(host, caller) {
                        return Err(NetError::Security(format!(
                            "ConnectivityService: Neither user {} nor current process has {}.",
                            caller.uid, PERM_CONNECTIVITY_USE_RESTRICTED_NETWORKS
                        )));
                    }
                } else {
                    self.enforce_change(host, caller)?;
                }
                // enforceMeteredApnPolicy: not applicable (the policy never restricts metered).
                nc.match_non_thread_local_networks = false;
                if !nc.has_capability(NET_CAPABILITY_LOCAL_NETWORK) {
                    nc.add_forbidden_capability(NET_CAPABILITY_LOCAL_NETWORK);
                }
            }
            RequestType::ListenForBest => {
                self.enforce_access(host, caller)?;
                nc = caps.clone();
                if !nc.has_capability(NET_CAPABILITY_LOCAL_NETWORK) {
                    nc.add_forbidden_capability(NET_CAPABILITY_LOCAL_NETWORK);
                }
            }
            _ => return Err(NetError::IllegalArgument(format!("Unsupported request type {rt:?}"))),
        }
        self.ensure_requestable(&nc)?;
        // ensureSufficientPermissionsForRequest
        if nc.ssid.is_some() && !self.has_settings(host, caller) {
            return Err(NetError::Security("Insufficient permissions to request a specific SSID".into()));
        }
        if !host.uid_has_package(caller.uid, &caller.package) {
            return Err(NetError::Security(format!("Package {} does not belong to uid {}", caller.package, caller.uid)));
        }
        if rt == RequestType::ListenForBest && !self.has(host, caller, "android.permission.NETWORK_SETTINGS") {
            nc.add_capability(NET_CAPABILITY_FOREGROUND);
        }
        self.restrict_request_uids(host, caller, &mut nc);
        if timeout_ms < 0 {
            return Err(NetError::IllegalArgument("Bad timeout specified".into()));
        }
        if rt == RequestType::TrackSystemDefault && !nc.equal_requestable_capabilities(&default_nc) {
            return Err(NetError::IllegalState("TRACK_SYSTEM_DEFAULT capabilities don't match default request".into()));
        }
        if self.count_for_uid(caller.uid) >= MAX_NETWORK_REQUESTS_PER_UID {
            return Err(NetError::ServiceSpecific(ERROR_TOO_MANY_REQUESTS));
        }
        let rid = self.next_request_id();
        let request = NetworkRequest::new(nc, legacy_type, rid, rt);
        let nri = Nri {
            request: request.clone(),
            as_uid,
            uid: caller.uid,
            pid: caller.pid,
            package: caller.package.clone(),
            callback: Some(callback),
            callback_flags,
            declared_methods: declared,
            satisfier: None,
            deadline_ms: if timeout_ms > 0 { Some(self.now_ms + timeout_ms as u64) } else { None },
            is_system_default: false,
        };
        self.register_request(nri);
        Ok(request)
    }

    /// `listenForNetwork` (IConnectivityManager).
    pub fn listen_for_network(
        &mut self,
        host: &dyn Host,
        caller: &Caller,
        caps: NetworkCapabilities,
        callback: CallbackId,
        callback_flags: i32,
        declared_methods: i32,
    ) -> NetResult<NetworkRequest> {
        let declared = if declared_methods == 0 { DECLARED_METHODS_ALL } else { declared_methods };
        self.enforce_access(host, caller)?;
        let mut nc = caps;
        if nc.ssid.is_some() && !self.has_settings(host, caller) {
            return Err(NetError::Security("Insufficient permissions to request a specific SSID".into()));
        }
        if !host.uid_has_package(caller.uid, &caller.package) {
            return Err(NetError::Security(format!("Package {} does not belong to uid {}", caller.package, caller.uid)));
        }
        self.restrict_request_uids(host, caller, &mut nc);
        // restrictBackgroundRequestForCaller: apps without USE_BACKGROUND_NETWORKS only see foreground networks.
        if !self.has_settings(host, caller) {
            nc.add_capability(NET_CAPABILITY_FOREGROUND);
        }
        self.ensure_listenable(&nc)?;
        if self.count_for_uid(caller.uid) >= MAX_NETWORK_REQUESTS_PER_UID {
            return Err(NetError::ServiceSpecific(ERROR_TOO_MANY_REQUESTS));
        }
        let rid = self.next_request_id();
        let request = NetworkRequest::new(nc, TYPE_NONE, rid, RequestType::Listen);
        let nri = Nri {
            request: request.clone(),
            as_uid: caller.uid,
            uid: caller.uid,
            pid: caller.pid,
            package: caller.package.clone(),
            callback: Some(callback),
            callback_flags,
            declared_methods: declared,
            satisfier: None,
            deadline_ms: None,
            is_system_default: false,
        };
        self.register_request(nri);
        Ok(request)
    }

    /// `handleRegisterNetworkRequest`: add and rematch (the existing networks call back now).
    fn register_request(&mut self, nri: Nri) {
        self.requests.push(nri);
        self.rematch();
    }

    /// `releaseNetworkRequest(NetworkRequest)`: the app unregisters its callback (or its binder
    /// died). Unknown or foreign requests are ignored.
    pub fn release_network_request(&mut self, caller_uid: i32, request: &NetworkRequest) {
        let Some(i) = self.nri_index(request.request_id) else { return };
        if self.requests[i].is_system_default || self.requests[i].uid != caller_uid && caller_uid != SYSTEM_UID && caller_uid != ROOT_UID {
            return;
        }
        let nri = self.requests.remove(i);
        self.remove_request_bookkeeping(&nri);
    }

    /// All the requests of a callback whose binder died.
    pub fn release_callback(&mut self, callback: CallbackId) {
        let ids: Vec<i32> = self.requests.iter().filter(|r| r.callback == Some(callback)).map(|r| r.request.request_id).collect();
        for id in ids {
            if let Some(i) = self.nri_index(id) {
                let nri = self.requests.remove(i);
                self.remove_request_bookkeeping(&nri);
            }
        }
    }

    /// `handleRemoveNetworkRequest`: detach from the satisfier network.
    fn remove_request_bookkeeping(&mut self, nri: &Nri) {
        for n in self.networks.values_mut() {
            n.requests.remove(&nri.request.request_id);
        }
    }

    /// The default `NetworkRequest` (`getDefaultRequest`).
    pub fn get_default_request(&self) -> NetworkRequest {
        self.requests.iter().find(|r| r.is_system_default).unwrap().request.clone()
    }

    /// Number of registered requests (callbacks included) - for tests and `dumpsys`.
    pub fn request_count(&self) -> usize {
        self.requests.len()
    }
}

/// `NetworkCapabilities.minBandwidth`: UNSPECIFIED (0) means unknown and loses.
pub fn min_bandwidth(a: i32, b: i32) -> i32 {
    if a == LINK_BANDWIDTH_UNSPECIFIED {
        b
    } else if b == LINK_BANDWIDTH_UNSPECIFIED {
        a
    } else {
        a.min(b)
    }
}
