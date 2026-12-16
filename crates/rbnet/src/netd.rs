//! `NetdState`: the part of `netd` that Rubisco needs, as a functional core.
//!
//! Consumes the [`NetdOp`]s ConnectivityService emits (the `INetd` calls) and keeps
//! (a) the *network table* (`NetworkController`: networks, interfaces, uid ranges, default
//! network, protect allowances, permissions, DNS configuration) that `fwmarkd` and `dnsproxyd`
//! consult, and (b) the *desired kernel state* (`RouteController`): the `ip rule`s and the routes
//! of the per-interface tables. After each op it diffs the desired state against what it already
//! installed and returns the [`RtOp`]s that turn one into the other (`crate::rtnl` sends them).
//!
//! Rule priorities, table numbers and fwmark layouts are those of netd
//! (RouteController.h / RouteController.cpp, Fwmark.h, Permission.h in android16-qpr2-release).
//! Not implemented: tethering, local networks, the incoming-packet mark (iptables), per-uid
//! default networks (no profiles), legacy routes tables, `SUB_PRIORITY` of overlapping uid ranges.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use crate::consts::*;
use crate::host::{NativeNetworkKind, NetdOp};
use crate::model::{IpPrefix, UidRange, RTN_UNICAST};
use crate::rtnl::*;

// RouteController.h:34..85
pub const RULE_PRIORITY_VPN_OVERRIDE_SYSTEM: u32 = 10000;
pub const RULE_PRIORITY_VPN_OVERRIDE_OIF: u32 = 11000;
pub const RULE_PRIORITY_VPN_OUTPUT_TO_LOCAL: u32 = 12000;
pub const RULE_PRIORITY_SECURE_VPN: u32 = 13000;
pub const RULE_PRIORITY_PROHIBIT_NON_VPN: u32 = 14000;
pub const RULE_PRIORITY_UID_EXPLICIT_NETWORK: u32 = 15000;
pub const RULE_PRIORITY_EXPLICIT_NETWORK: u32 = 16000;
pub const RULE_PRIORITY_OUTPUT_INTERFACE: u32 = 17000;
pub const RULE_PRIORITY_LEGACY_SYSTEM: u32 = 18000;
pub const RULE_PRIORITY_LEGACY_NETWORK: u32 = 19000;
pub const RULE_PRIORITY_LOCAL_NETWORK: u32 = 20000;
pub const RULE_PRIORITY_UID_IMPLICIT_NETWORK: u32 = 22000;
pub const RULE_PRIORITY_IMPLICIT_NETWORK: u32 = 23000;
pub const RULE_PRIORITY_BYPASSABLE_VPN_NO_LOCAL_EXCLUSION: u32 = 24000;
pub const RULE_PRIORITY_BYPASSABLE_VPN_LOCAL_EXCLUSION: u32 = 27000;
pub const RULE_PRIORITY_VPN_FALLTHROUGH: u32 = 28000;
pub const RULE_PRIORITY_UID_DEFAULT_NETWORK: u32 = 29000;
pub const RULE_PRIORITY_DEFAULT_NETWORK: u32 = 31000;
pub const RULE_PRIORITY_UNREACHABLE: u32 = 32000;
// Rubisco additions (container side of the host-through-VPN design; same numbers as rbandroid-vpnd:
// below netd's 10000+ so that they win). See docs/core/rbnet.md "Routing the host through an Android VPN".
pub const RULE_PRIORITY_HOST_BRIDGE: u32 = 5050;
pub const RULE_PRIORITY_HOST_BACK: u32 = 5099;
pub const RULE_PRIORITY_HOST_FORWARD: u32 = 5100;
pub const RULE_PRIORITY_HOST_FORWARD_BLOCK: u32 = 5101;
/// `RT_TABLE_MAIN`.
pub const TABLE_MAIN: u32 = 254;
/// `ROUTE_TABLE_OFFSET_FROM_INDEX`: a physical/virtual interface's table is 1000 + ifindex.
pub const ROUTE_TABLE_OFFSET_FROM_INDEX: u32 = 1000;

#[derive(Debug, Clone)]
struct NetEntry {
    kind: NativeNetworkKind,
    ifaces: Vec<String>,
    uid_ranges: Vec<UidRange>,
    routes: Vec<(String, IpPrefix, Option<IpAddr>, i32)>,
}

/// DNS configuration of a network (`setResolverConfiguration`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolverConfig {
    pub servers: Vec<IpAddr>,
    pub domains: Vec<String>,
}

/// What the host needs to forward its own traffic into an Android VPN (the Rubisco host reaches the
/// container through `eth_iface`; `bridge_subnet` is the host<->container bridge whose services
/// - keyboard, location, notifications - must never enter the tunnel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostForwarding {
    pub eth_iface: String,
    pub bridge_subnet: IpPrefix,
    /// Forward what arrives on `eth_iface` into the VPN's table (otherwise only the bridge exemption is kept).
    pub forward: bool,
}

type IfIndex = Box<dyn Fn(&str) -> Option<u32> + Send>;

/// The netd core. `ifindex` maps an interface name to its kernel index (`if_nametoindex`); the
/// tables are derived from it, so a network whose interface does not exist yet is planned later
/// (call [`NetdState::refresh`] when links change).
pub struct NetdState {
    host_fwd: Option<HostForwarding>,
    nets: BTreeMap<i32, NetEntry>,
    default_net: Option<i32>,
    protect_allowed: BTreeSet<i32>,
    system_uids: BTreeSet<i32>,
    network_uids: BTreeSet<i32>,
    reject: Vec<UidRange>,
    resolvers: BTreeMap<i32, ResolverConfig>,
    ifindex: IfIndex,
    rules: BTreeSet<RuleSpec>,
    routes: BTreeSet<RouteSpec>,
}

impl NetdState {
    pub fn new(ifindex: IfIndex) -> NetdState {
        NetdState {
            host_fwd: None,
            nets: BTreeMap::new(),
            default_net: None,
            protect_allowed: BTreeSet::new(),
            system_uids: BTreeSet::new(),
            network_uids: BTreeSet::new(),
            reject: Vec::new(),
            resolvers: BTreeMap::new(),
            ifindex,
            rules: BTreeSet::new(),
            routes: BTreeSet::new(),
        }
    }

    /// The rules netd installs once at startup: the explicit `unreachable` at 32000 (the kernel's
    /// default `from all lookup main` rule is flushed by the caller).
    pub fn base_rules() -> Vec<RtOp> {
        vec![RtOp::AddRule(RuleSpec { priority: RULE_PRIORITY_UNREACHABLE, action: RuleAction::Unreachable, fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None })]
    }

    fn table(&self, iface: &str) -> Option<u32> {
        (self.ifindex)(iface).map(|i| ROUTE_TABLE_OFFSET_FROM_INDEX + i)
    }

    /// Apply one op to the network table and return the kernel changes it causes.
    pub fn apply(&mut self, op: &NetdOp) -> Vec<RtOp> {
        match op {
            NetdOp::NetworkCreate { net_id, kind } => {
                self.nets.insert(*net_id, NetEntry { kind: *kind, ifaces: Vec::new(), uid_ranges: Vec::new(), routes: Vec::new() });
            }
            NetdOp::NetworkDestroy { net_id } => {
                self.nets.remove(net_id);
                self.resolvers.remove(net_id);
                if self.default_net == Some(*net_id) {
                    self.default_net = None;
                }
            }
            NetdOp::NetworkAddInterface { net_id, interface } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    if !n.ifaces.contains(interface) {
                        n.ifaces.push(interface.clone());
                    }
                }
            }
            NetdOp::NetworkRemoveInterface { net_id, interface } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    n.ifaces.retain(|i| i != interface);
                    n.routes.retain(|r| &r.0 != interface);
                }
            }
            NetdOp::NetworkAddUidRanges { net_id, ranges } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    n.uid_ranges.extend(ranges.iter().cloned());
                    n.uid_ranges = crate::model::normalize_ranges(std::mem::take(&mut n.uid_ranges));
                }
            }
            NetdOp::NetworkRemoveUidRanges { net_id, ranges } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    n.uid_ranges.retain(|r| !ranges.contains(r));
                }
            }
            NetdOp::NetworkSetDefault { net_id } => self.default_net = *net_id,
            NetdOp::NetworkAddRoute { net_id, interface, destination, next_hop, mtu } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    let e = (interface.clone(), *destination, *next_hop, *mtu);
                    if !n.routes.contains(&e) {
                        n.routes.push(e);
                    }
                }
            }
            NetdOp::NetworkRemoveRoute { net_id, interface, destination, next_hop } => {
                if let Some(n) = self.nets.get_mut(net_id) {
                    n.routes.retain(|r| !(&r.0 == interface && &r.1 == destination && &r.2 == next_hop));
                }
            }
            NetdOp::SetResolverConfiguration { net_id, servers, domains } => {
                self.resolvers.insert(*net_id, ResolverConfig { servers: servers.clone(), domains: domains.clone() });
            }
            NetdOp::NetworkSetProtect { uid, allow } => {
                if *uid >= 0 {
                    if *allow { self.protect_allowed.insert(*uid); } else { self.protect_allowed.remove(uid); }
                }
            }
            NetdOp::NetworkRejectNonSecureVpn { add, ranges } => {
                for r in ranges {
                    if *add {
                        if !self.reject.contains(r) {
                            self.reject.push(*r);
                        }
                    } else {
                        self.reject.retain(|x| x != r);
                    }
                }
            }
            NetdOp::InterfaceSetMtu { .. } => {}
        }
        self.reconcile()
    }

    /// Enable (or disable with `None`) the host-through-VPN rules.
    pub fn set_host_forwarding(&mut self, f: Option<HostForwarding>) -> Vec<RtOp> {
        self.host_fwd = f;
        self.reconcile()
    }

    /// Re-plan after links appeared or disappeared (the interface index changes the tables).
    pub fn refresh(&mut self) -> Vec<RtOp> {
        self.reconcile()
    }

    /// Set the permission of an app uid (`networkSetPermissionForUser`): `PERMISSION_NETWORK` (1) or `PERMISSION_SYSTEM` (3).
    pub fn set_uid_permission(&mut self, uid: i32, permission: u32) {
        self.system_uids.remove(&uid);
        self.network_uids.remove(&uid);
        match permission {
            PERMISSION_SYSTEM => {
                self.system_uids.insert(uid);
            }
            PERMISSION_NETWORK => {
                self.network_uids.insert(uid);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ desired state

    /// The mask/value of the permission field for a network permission (NONE = not matched).
    fn perm_bits(perm: u32) -> u32 {
        perm << FWMARK_PERMISSION_SHIFT
    }

    fn desired_rules(&self) -> BTreeSet<RuleSpec> {
        let mut out = BTreeSet::new();
        let lo = Some("lo".to_string());
        let default_ifaces: Vec<(String, u32)> = self
            .default_net
            .and_then(|d| self.nets.get(&d))
            .map(|n| n.ifaces.iter().filter_map(|i| self.table(i).map(|t| (i.clone(), t))).collect())
            .unwrap_or_default();
        for (net_id, n) in &self.nets {
            let nid = *net_id as u32 & FWMARK_NET_ID_MASK;
            for iface in &n.ifaces {
                let Some(t) = self.table(iface) else { continue };
                // modifyOutputInterfaceRules: root override + the oif rule.
                out.insert(RuleSpec { priority: RULE_PRIORITY_VPN_OVERRIDE_OIF, action: RuleAction::ToTable(t), fwmark: 0, mask: 0, iif: lo.clone(), oif: Some(iface.clone()), uid_range: Some((0, 0)), dst: None });
                out.insert(RuleSpec { priority: RULE_PRIORITY_OUTPUT_INTERFACE, action: RuleAction::ToTable(t), fwmark: 0, mask: 0, iif: lo.clone(), oif: Some(iface.clone()), uid_range: None, dst: None });
                match n.kind {
                    NativeNetworkKind::Physical => {
                        // modifyExplicitNetworkRule / modifyImplicitNetworkRule (permission NONE).
                        out.insert(RuleSpec { priority: RULE_PRIORITY_EXPLICIT_NETWORK, action: RuleAction::ToTable(t), fwmark: nid | FWMARK_EXPLICIT, mask: FWMARK_NET_ID_MASK | FWMARK_EXPLICIT, iif: lo.clone(), oif: None, uid_range: None, dst: None });
                        out.insert(RuleSpec { priority: RULE_PRIORITY_IMPLICIT_NETWORK, action: RuleAction::ToTable(t), fwmark: nid, mask: FWMARK_NET_ID_MASK | FWMARK_EXPLICIT, iif: lo.clone(), oif: None, uid_range: None, dst: None });
                    }
                    NativeNetworkKind::Virtual { secure, exclude_local_routes } => {
                        let prio = if secure {
                            RULE_PRIORITY_SECURE_VPN
                        } else if exclude_local_routes {
                            RULE_PRIORITY_BYPASSABLE_VPN_LOCAL_EXCLUSION
                        } else {
                            RULE_PRIORITY_BYPASSABLE_VPN_NO_LOCAL_EXCLUSION
                        };
                        // modifyVpnUidRangeRule: sockets not protected from the VPN (and, for a bypassable
                        // VPN, not explicitly bound to another network) go through the VPN.
                        for r in &n.uid_ranges {
                            let (fwmark, mask) = if secure { (0, FWMARK_PROTECTED) } else { (0, FWMARK_PROTECTED | FWMARK_EXPLICIT) };
                            out.insert(RuleSpec { priority: prio, action: RuleAction::ToTable(t), fwmark, mask, iif: lo.clone(), oif: None, uid_range: Some((r.start as u32, r.stop as u32)), dst: None });
                        }
                        // modifyVpnSystemPermissionRule: system apps with this netId in their mark.
                        out.insert(RuleSpec { priority: prio, action: RuleAction::ToTable(t), fwmark: nid | Self::perm_bits(PERMISSION_SYSTEM), mask: FWMARK_NET_ID_MASK | Self::perm_bits(PERMISSION_SYSTEM), iif: None, oif: None, uid_range: None, dst: None });
                        // modifyVpnFallthroughRule (bypassable/split tunnel): a miss in the VPN table
                        // falls back to the default network's table.
                        if !secure {
                            for (_, dt) in &default_ifaces {
                                out.insert(RuleSpec { priority: RULE_PRIORITY_VPN_FALLTHROUGH, action: RuleAction::ToTable(*dt), fwmark: nid, mask: FWMARK_NET_ID_MASK, iif: None, oif: None, uid_range: None, dst: None });
                            }
                        }
                    }
                }
            }
        }
        // modifyDefaultNetwork.
        for (_, dt) in &default_ifaces {
            out.insert(RuleSpec { priority: RULE_PRIORITY_DEFAULT_NETWORK, action: RuleAction::ToTable(*dt), fwmark: 0, mask: FWMARK_NET_ID_MASK, iif: None, oif: None, uid_range: None, dst: None });
        }
        // Host forwarding (rbandroid-vpnd's container rules): needs a VPN with an interface.
        if let Some(f) = &self.host_fwd {
            let vpn = self.nets.iter().find(|(_, n)| matches!(n.kind, NativeNetworkKind::Virtual { .. })).and_then(|(_, n)| n.ifaces.first().cloned().and_then(|i| self.table(&i).map(|t| (i, t))));
            if let Some((vif, vt)) = vpn {
                let mk = |prio, action, iif: Option<&str>, dst: Option<IpPrefix>| RuleSpec { priority: prio, action, fwmark: 0, mask: 0, iif: iif.map(str::to_string), oif: None, uid_range: None, dst };
                // the bridge to the host is never tunnelled, for any uid or mark
                out.insert(mk(RULE_PRIORITY_HOST_BRIDGE, RuleAction::ToTable(TABLE_MAIN), Some("lo"), Some(f.bridge_subnet)));
                if f.forward {
                    // replies from the tunnel to the bridge subnet go back to the host through main
                    out.insert(mk(RULE_PRIORITY_HOST_BACK, RuleAction::ToTable(TABLE_MAIN), Some(&vif), Some(f.bridge_subnet)));
                    // what the host sends through us enters the VPN; if the VPN has no route: refused, never leaked
                    out.insert(mk(RULE_PRIORITY_HOST_FORWARD, RuleAction::ToTable(vt), Some(&f.eth_iface), None));
                    out.insert(mk(RULE_PRIORITY_HOST_FORWARD_BLOCK, RuleAction::Unreachable, Some(&f.eth_iface), None));
                }
            }
        }
        // networkRejectNonSecureVpn: prohibit unprotected traffic of these uids.
        for r in &self.reject {
            out.insert(RuleSpec { priority: RULE_PRIORITY_PROHIBIT_NON_VPN, action: RuleAction::Prohibit, fwmark: 0, mask: FWMARK_PROTECTED, iif: lo.clone(), oif: None, uid_range: Some((r.start as u32, r.stop as u32)), dst: None });
        }
        out
    }

    fn desired_routes(&self) -> BTreeSet<RouteSpec> {
        let mut out = BTreeSet::new();
        for n in self.nets.values() {
            for (iface, dst, gw, mtu) in &n.routes {
                if !n.ifaces.contains(iface) {
                    continue;
                }
                let Some(idx) = (self.ifindex)(iface) else { continue };
                out.insert(RouteSpec { table: ROUTE_TABLE_OFFSET_FROM_INDEX + idx, dst: *dst, gateway: *gw, oif: idx, mtu: if *mtu > 0 { Some(*mtu as u32) } else { None }, route_type: RTN_UNICAST });
            }
        }
        out
    }

    fn reconcile(&mut self) -> Vec<RtOp> {
        let want_rules = self.desired_rules();
        let want_routes = self.desired_routes();
        let mut ops = Vec::new();
        // Deletions first (rules, then routes), additions after, rules by priority.
        for r in self.rules.difference(&want_rules) {
            ops.push(RtOp::DelRule(r.clone()));
        }
        for r in self.routes.difference(&want_routes) {
            ops.push(RtOp::DelRoute(r.clone()));
        }
        // Routes before rules: a rule must not point at an empty table for long.
        // On-link routes (no gateway) before routes through a gateway: the kernel refuses `default via 10.0.2.2` in a table
        // that does not yet have the route to 10.0.2.0/24 ("Network is unreachable"), and the set order puts 0.0.0.0/0 first.
        let mut adds: Vec<&RouteSpec> = want_routes.difference(&self.routes).collect();
        adds.sort_by_key(|r| r.gateway.is_some());
        for r in adds {
            ops.push(RtOp::AddRoute(r.clone()));
        }
        let mut adds: Vec<&RuleSpec> = want_rules.difference(&self.rules).collect();
        adds.sort_by_key(|r| r.priority);
        for r in adds {
            ops.push(RtOp::AddRule(r.clone()));
        }
        self.rules = want_rules;
        self.routes = want_routes;
        ops
    }

    // ------------------------------------------------------------ NetworkController queries

    pub fn default_network(&self) -> Option<i32> {
        self.default_net
    }
    pub fn is_valid_network(&self, net_id: i32) -> bool {
        self.nets.contains_key(&net_id)
    }
    pub fn is_virtual_network(&self, net_id: i32) -> bool {
        matches!(self.nets.get(&net_id), Some(NetEntry { kind: NativeNetworkKind::Virtual { .. }, .. }))
    }
    fn is_secure(&self, net_id: i32) -> bool {
        matches!(self.nets.get(&net_id), Some(NetEntry { kind: NativeNetworkKind::Virtual { secure: true, .. }, .. }))
    }
    /// `NetworkController::getNetworkForInterface`.
    pub fn network_for_interface(&self, iface: &str) -> Option<i32> {
        self.nets.iter().find(|(_, n)| n.ifaces.iter().any(|i| i == iface)).map(|(id, _)| *id)
    }
    /// `getPermissionForUserLocked`: system uids have `PERMISSION_SYSTEM`.
    pub fn permission_for_user(&self, uid: i32) -> u32 {
        if uid < 0 {
            return PERMISSION_NONE; // INVALID_UID is (uid_t)-1 in netd: no permission
        }
        if uid < FIRST_APPLICATION_UID || self.system_uids.contains(&uid) {
            PERMISSION_SYSTEM
        } else if self.network_uids.contains(&uid) {
            PERMISSION_NETWORK
        } else {
            PERMISSION_NONE
        }
    }
    /// `getVirtualNetworkForUserLocked`: the lowest-numbered VPN network whose uid ranges contain the uid.
    fn virtual_network_for_user(&self, uid: i32) -> Option<i32> {
        self.nets
            .iter()
            .find(|(_, n)| matches!(n.kind, NativeNetworkKind::Virtual { .. }) && n.uid_ranges.iter().any(|r| r.contains(uid)))
            .map(|(id, _)| *id)
    }
    /// `getNetworkForUser`: the VPN applying to the uid, else the default network.
    pub fn network_for_user(&self, uid: i32) -> i32 {
        self.virtual_network_for_user(uid).or(self.default_net).unwrap_or(0)
    }
    /// `getNetworkForConnect`: a *bypassable* VPN applying to the uid, else the default network
    /// (a secure VPN is never put in the mark: the uid rules route the traffic).
    pub fn network_for_connect(&self, uid: i32) -> i32 {
        if let Some(v) = self.virtual_network_for_user(uid) {
            if !self.is_secure(v) {
                return v;
            }
        }
        self.default_net.unwrap_or(0)
    }
    /// `isProtectableLocked`.
    pub fn is_protectable(&self, uid: i32) -> bool {
        self.protect_allowed.contains(&uid)
    }
    /// `canProtectLocked`: system apps, or apps allowed by `networkSetProtectAllow` (the VPN owner).
    pub fn can_protect(&self, uid: i32) -> bool {
        (self.permission_for_user(uid) & PERMISSION_SYSTEM) == PERMISSION_SYSTEM || self.is_protectable(uid)
    }
    /// `checkUserNetworkAccessLocked`: 0 or a negative errno.
    pub fn check_user_network_access(&self, uid: i32, net_id: i32) -> i32 {
        if !self.nets.contains_key(&net_id) {
            return -libc::ENONET;
        }
        if uid < 0 {
            return -libc::EREMOTEIO;
        }
        let perm = self.permission_for_user(uid);
        if (perm & PERMISSION_SYSTEM) == PERMISSION_SYSTEM {
            return 0;
        }
        if self.is_virtual_network(net_id) {
            let applies = self.nets[&net_id].uid_ranges.iter().any(|r| r.contains(uid));
            return if applies { 0 } else { -libc::EPERM };
        }
        // A secure VPN applies to the uid: it can only select another network if it may protect.
        if let Some(v) = self.virtual_network_for_user(uid) {
            if self.is_secure(v) && !self.is_protectable(uid) {
                return -libc::EPERM;
            }
        }
        // Physical network permission NONE: everybody may use it.
        0
    }
    pub fn resolver_config(&self, net_id: i32) -> Option<&ResolverConfig> {
        self.resolvers.get(&net_id)
    }
    /// The table and interface used to reach a network (the first interface that exists).
    pub fn table_for_network(&self, net_id: i32) -> Option<(String, u32)> {
        self.nets.get(&net_id)?.ifaces.iter().find_map(|i| self.table(i).map(|t| (i.clone(), t)))
    }
    pub fn uid_ranges(&self, net_id: i32) -> Vec<UidRange> {
        self.nets.get(&net_id).map(|n| n.uid_ranges.clone()).unwrap_or_default()
    }
    pub fn installed_rules(&self) -> &BTreeSet<RuleSpec> {
        &self.rules
    }
    pub fn installed_routes(&self) -> &BTreeSet<RouteSpec> {
        &self.routes
    }
}


/// DNS contexts for `dnsproxyd`, backed by a shared [`NetdState`] (`NetworkController::getNetworkContext`).
///
/// Network choice: an explicit netid wins; netid 0 means "the uid's network" (a VPN that applies, else
/// the default network). The query sockets are marked `netId | explicit | PERMISSION_SYSTEM`, and for a
/// physical network also `protectedFromVpn` so that they bypass the VPN's uid-range rules.
pub struct NetdContexts(pub std::sync::Arc<std::sync::Mutex<NetdState>>);

impl crate::dnsproxyd::ContextProvider for NetdContexts {
    fn context(&self, net_id: u32, uid: i32) -> Option<crate::dns::DnsContext> {
        let st = self.0.lock().ok()?;
        let net = if net_id != 0 { net_id as i32 } else { st.network_for_user(uid) };
        let cfg = st.resolver_config(net)?;
        let mut mark = (net as u32 & FWMARK_NET_ID_MASK) | FWMARK_EXPLICIT | (PERMISSION_SYSTEM << FWMARK_PERMISSION_SHIFT);
        if !st.is_virtual_network(net) {
            mark |= FWMARK_PROTECTED;
        }
        Some(crate::dns::DnsContext { net_id: net as u32, servers: cfg.servers.clone(), domains: cfg.domains.clone(), mark })
    }
    fn app_net_id(&self, net_id: u32, uid: i32) -> u32 {
        let st = self.0.lock().unwrap();
        if net_id != 0 { net_id } else { st.network_for_user(uid) as u32 }
    }
}
