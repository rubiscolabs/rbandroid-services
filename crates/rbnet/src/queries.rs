//! The read side of `IConnectivityManager`: what apps ask ConnectivityService about networks.
//! Each method cites the Java method it ports. Permission failures are `NetError::Security`.

use crate::caps::*;
use crate::consts::*;
use crate::cs::*;
use crate::host::*;
use crate::link::*;
use crate::model::*;

/// `android.net.NetworkState` / `NetworkStateSnapshot` (what `getAllNetworkState` returns).
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkState {
    pub network: Network,
    pub network_info: NetworkInfo,
    pub link_properties: LinkProperties,
    pub network_capabilities: NetworkCapabilities,
}

/// `TetheringManager.TETHER_ERROR_UNKNOWN_IFACE` (what `getLastTetherError` answers: no iface is tetherable).
pub const TETHER_ERROR_UNKNOWN_IFACE: i32 = 1;
/// `ConnectivityService.mRestoreDefaultNetworkDelay` default (`RESTORE_DEFAULT_NETWORK_DELAY`, 60 s).
pub const RESTORE_DEFAULT_NETWORK_DELAY_MS: i32 = 60_000;
/// `ConnectivityManager.FEATURE_USE_DECLARED_METHODS_FOR_CALLBACKS`.
pub const FEATURE_USE_DECLARED_METHODS_FOR_CALLBACKS: i64 = 1;
/// `config_captive_portal_http_url` default (the Rubisco host never has a captive portal).
pub const CAPTIVE_PORTAL_HTTP_URL: &str = "http://connectivitycheck.gstatic.com/generate_204";

impl ConnectivityService {
    /// `getVpnForUid`: a connected VPN network applying to the uid.
    pub(crate) fn vpn_for_uid(&self, uid: i32) -> Option<i32> {
        self.networks
            .values()
            .find(|n| n.is_vpn() && n.ever_connected && n.caps.applies_to_uid(uid))
            .map(|n| n.net_id)
    }

    /// `getVpnUnderlyingNetworks` (the VPN's explicitly declared underlying networks, if any).
    pub(crate) fn vpn_underlying_networks(&self, uid: i32) -> Option<Vec<Network>> {
        if self.legacy_lockdown_enabled() {
            return None;
        }
        self.vpn_for_uid(uid).and_then(|v| self.networks[&v].declared_underlying.clone())
    }

    pub(crate) fn legacy_lockdown_enabled(&self) -> bool {
        false
    }

    /// `getNetworkAgentInfoForUid`.
    pub(crate) fn network_agent_for_uid(&self, uid: i32) -> Option<i32> {
        let mut nai = self.default_network_for_uid(uid);
        if let Some(under) = self.vpn_underlying_networks(uid) {
            nai = under.first().map(|n| n.net_id).filter(|id| self.networks.contains_key(id));
        }
        nai
    }

    /// `createDefaultNetworkCapabilitiesForUid`: INTERNET + NOT_VCN_MANAGED (no NOT_VPN) for one uid.
    fn default_caps_for_uid(uid: i32) -> NetworkCapabilities {
        let mut nc = NetworkCapabilities::new();
        nc.add_capability(NET_CAPABILITY_INTERNET);
        nc.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
        nc.remove_capability(NET_CAPABILITY_NOT_VPN);
        nc.set_uids(Some(vec![UidRange::single(uid)]));
        nc
    }

    /// `isNetworkWithCapabilitiesBlocked`.
    pub(crate) fn is_blocked(&self, nc: Option<&NetworkCapabilities>, uid: i32, ignore_blocked: bool) -> bool {
        if ignore_blocked {
            return false;
        }
        if self.is_uid_blocked_by_vpn(uid) {
            return true;
        }
        let metered = nc.map_or(true, |n| n.is_metered());
        let mut reasons = *self.uid_blocked_reasons.get(&uid).unwrap_or(&BLOCKED_REASON_NONE);
        if !metered {
            reasons &= !BLOCKED_METERED_REASON_MASK;
        }
        reasons != BLOCKED_REASON_NONE
    }

    /// `getActiveNetworkForUidInternal`.
    fn active_network_for_uid(&self, uid: i32, ignore_blocked: bool) -> Option<Network> {
        if let Some(v) = self.vpn_for_uid(uid) {
            let required = Self::default_caps_for_uid(uid);
            if required.satisfied_by_network_capabilities(&self.networks[&v].caps) {
                return Some(self.networks[&v].network());
            }
        }
        let nai = self.default_network_for_uid(uid).and_then(|d| self.networks.get(&d))?;
        if self.is_blocked(Some(&nai.caps), uid, ignore_blocked) {
            return None;
        }
        Some(nai.network())
    }

    /// `getActiveNetwork` (ACCESS_NETWORK_STATE).
    pub fn get_active_network(&self, host: &dyn Host, c: &Caller) -> NetResult<Option<Network>> {
        self.enforce_access(host, c)?;
        Ok(self.active_network_for_uid(c.uid, false))
    }

    /// `getActiveNetworkForUid` (NETWORK_STACK).
    pub fn get_active_network_for_uid(&self, host: &dyn Host, c: &Caller, uid: i32, ignore_blocked: bool) -> NetResult<Option<Network>> {
        self.enforce_network_stack(host, c)?;
        Ok(self.active_network_for_uid(uid, ignore_blocked))
    }

    pub(crate) fn enforce_network_stack(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        if host.check_permission(PERM_NETWORK_STACK, c.pid, c.uid) || host.check_permission(PERM_MAINLINE_NETWORK_STACK, c.pid, c.uid) {
            Ok(())
        } else {
            Err(NetError::Security(format!("ConnectivityService: Neither user {} nor current process has {}.", c.uid, PERM_NETWORK_STACK)))
        }
    }

    /// `filterNetworkInfo`: the legacy type, BLOCKED when the uid is blocked.
    fn filter_network_info(&self, info: &NetworkInfo, t: i32, nc: &NetworkCapabilities, uid: i32, ignore_blocked: bool) -> NetworkInfo {
        let mut f = info.clone();
        f.network_type = t;
        f.type_name = network_type_name(t).to_string();
        if self.is_blocked(Some(nc), uid, ignore_blocked) {
            f.set_detailed_state(DetailedState::Blocked, None, None);
        }
        f
    }

    fn filtered_info_for_nai(&self, id: i32, uid: i32, ignore_blocked: bool) -> NetworkInfo {
        let n = &self.networks[&id];
        self.filter_network_info(&n.info, n.info.network_type, &n.caps, uid, ignore_blocked)
    }

    /// `makeFakeNetworkInfo`: a DISCONNECTED (or BLOCKED) info for a supported type with no network.
    fn fake_network_info(&self, t: i32, uid: i32) -> NetworkInfo {
        let mut i = NetworkInfo::new(t, 0, network_type_name(t), "");
        i.is_available = true;
        let blocked = self.is_blocked(Some(&NetworkCapabilities::new()), uid, false);
        i.set_detailed_state(if blocked { DetailedState::Blocked } else { DetailedState::Disconnected }, None, None);
        i
    }

    fn info_for_type(&self, t: i32, uid: i32) -> Option<NetworkInfo> {
        if !self.legacy.supported.contains(&t) {
            return None;
        }
        match self.legacy.lists.get(&t).and_then(|l| l.first()).filter(|id| self.networks.contains_key(id)) {
            None => Some(self.fake_network_info(t, uid)),
            Some(id) => {
                let n = &self.networks[id];
                Some(self.filter_network_info(&n.info, t, &n.caps, uid, false))
            }
        }
    }

    /// `getActiveNetworkInfo`.
    pub fn get_active_network_info(&self, host: &dyn Host, c: &Caller) -> NetResult<Option<NetworkInfo>> {
        self.enforce_access(host, c)?;
        Ok(self.network_agent_for_uid(c.uid).map(|id| self.filtered_info_for_nai(id, c.uid, false)))
    }

    /// `getActiveNetworkInfoForUid` (NETWORK_STACK).
    pub fn get_active_network_info_for_uid(&self, host: &dyn Host, c: &Caller, uid: i32, ignore_blocked: bool) -> NetResult<Option<NetworkInfo>> {
        self.enforce_network_stack(host, c)?;
        Ok(self.network_agent_for_uid(uid).map(|id| self.filtered_info_for_nai(id, uid, ignore_blocked)))
    }

    /// `getNetworkInfo(int networkType)`: a VPN that declares underlying networks answers with the
    /// underlying network when its type matches; otherwise the legacy tracker (or a fake DISCONNECTED).
    pub fn get_network_info(&self, host: &dyn Host, c: &Caller, network_type: i32) -> NetResult<Option<NetworkInfo>> {
        self.enforce_access(host, c)?;
        if self.vpn_underlying_networks(c.uid).is_some() {
            return Ok(match self.network_agent_for_uid(c.uid) {
                None => None,
                Some(id) => {
                    let i = self.filtered_info_for_nai(id, c.uid, false);
                    if i.network_type == network_type { Some(i) } else { self.info_for_type(network_type, c.uid) }
                }
            });
        }
        Ok(self.info_for_type(network_type, c.uid))
    }

    /// `getNetworkInfoForUid(network, uid, ignoreBlocked)` (NETWORK_STACK).
    pub fn get_network_info_for_uid(&self, host: &dyn Host, c: &Caller, network: &Network, uid: i32, ignore_blocked: bool) -> NetResult<Option<NetworkInfo>> {
        // `ConnectivityManager.getNetworkInfo(Network)` is public API and calls this with `Process.myUid()` (ACCESS_NETWORK_STATE); asking for
        // ANOTHER uid's view is the privileged form. (Requiring NETWORK_STACK for both crashed GMS' Cronet init, `CronetInit` thread.)
        if uid == c.uid {
            self.enforce_access(host, c)?;
        } else {
            self.enforce_network_stack(host, c)?;
        }
        Ok(self.networks.get(&network.net_id).map(|_| self.filtered_info_for_nai(network.net_id, uid, ignore_blocked)))
    }

    /// `getAllNetworkInfo`: one entry per supported legacy type, TYPE_MOBILE..TYPE_TEST.
    pub fn get_all_network_info(&self, host: &dyn Host, c: &Caller) -> NetResult<Vec<NetworkInfo>> {
        self.enforce_access(host, c)?;
        let mut v = Vec::new();
        for t in 0..=MAX_NETWORK_TYPE {
            if let Some(i) = self.get_network_info(host, c, t)? {
                v.push(i);
            }
        }
        Ok(v)
    }

    /// `getNetworkForType` (the network the legacy tracker holds for the type, NETWORK_STACK in Android 16: no permission check).
    pub fn get_network_for_type(&self, network_type: i32) -> Option<Network> {
        self.legacy.lists.get(&network_type).and_then(|l| l.first()).map(|id| Network::new(*id))
    }

    /// `getAllNetworks`: every connected network, VPNs included.
    pub fn get_all_networks(&self, host: &dyn Host, c: &Caller) -> NetResult<Vec<Network>> {
        self.enforce_access(host, c)?;
        Ok(self.networks.values().map(|n| n.network()).collect())
    }

    /// `isNetworkSupported`.
    pub fn is_network_supported(&self, host: &dyn Host, c: &Caller, network_type: i32) -> NetResult<bool> {
        self.enforce_access(host, c)?;
        Ok(self.legacy.supported.contains(&network_type))
    }

    /// `createWithSensitiveInfoSanitizedIfNecessaryWhenParceled` (without location info).
    fn redact_caps(&self, host: &dyn Host, c: &Caller, nc: &NetworkCapabilities) -> NetworkCapabilities {
        let mut n = nc.clone();
        if !self.has_settings(host, c) {
            n.uids = None;
            n.ssid = None;
        }
        if !(host.check_permission(PERM_NETWORK_STACK, c.pid, c.uid) || host.check_permission(PERM_MAINLINE_NETWORK_STACK, c.pid, c.uid)) {
            n.administrator_uids.clear();
        }
        n.allowed_uids.clear();
        if c.uid != nc.owner_uid || !nc.has_transport(TRANSPORT_VPN) {
            n.owner_uid = INVALID_UID;
        }
        n
    }

    /// `getNetworkCapabilities(network, package, tag)`; `None` for an unknown network.
    pub fn get_network_capabilities(&self, host: &dyn Host, c: &Caller, network: &Network) -> NetResult<Option<NetworkCapabilities>> {
        if !host.uid_has_package(c.uid, &c.package) {
            return Err(NetError::Security(format!("Package {} does not belong to uid {}", c.package, c.uid)));
        }
        self.enforce_access(host, c)?;
        Ok(self.networks.get(&network.net_id).map(|n| self.redact_caps(host, c, &n.caps)))
    }

    /// `getRedactedNetworkCapabilitiesForPackage`.
    pub fn get_redacted_network_capabilities_for_package(&self, host: &dyn Host, c: &Caller, nc: &NetworkCapabilities) -> NetResult<NetworkCapabilities> {
        self.enforce_access(host, c)?;
        Ok(self.redact_caps(host, c, nc))
    }

    /// `getLinkProperties(network)`.
    pub fn get_link_properties(&self, host: &dyn Host, c: &Caller, network: &Network) -> NetResult<Option<LinkProperties>> {
        self.enforce_access(host, c)?;
        Ok(self.networks.get(&network.net_id).map(|n| n.lp.clone()))
    }

    /// `getActiveLinkProperties`.
    pub fn get_active_link_properties(&self, host: &dyn Host, c: &Caller) -> NetResult<Option<LinkProperties>> {
        self.enforce_access(host, c)?;
        Ok(self.network_agent_for_uid(c.uid).map(|id| self.networks[&id].lp.clone()))
    }

    /// `getLinkPropertiesForType`.
    pub fn get_link_properties_for_type(&self, host: &dyn Host, c: &Caller, network_type: i32) -> NetResult<Option<LinkProperties>> {
        self.enforce_access(host, c)?;
        Ok(self.get_network_for_type(network_type).and_then(|n| self.networks.get(&n.net_id)).map(|n| n.lp.clone()))
    }

    /// `getAllNetworkStateSnapshots` / `getAllNetworkState` (NETWORK_STACK): connected networks only.
    pub fn get_all_network_state(&self, host: &dyn Host, c: &Caller) -> NetResult<Vec<NetworkState>> {
        self.enforce_network_stack(host, c)?;
        Ok(self
            .networks
            .values()
            .filter(|n| n.info.is_connected())
            .map(|n| NetworkState { network: n.network(), network_info: n.info.clone(), link_properties: n.lp.clone(), network_capabilities: n.caps.clone() })
            .collect())
    }

    /// `getDefaultNetworkCapabilitiesForUser`: the capabilities of the default network (and of the
    /// calling uid's VPN underlying networks), restricted networks left out.
    pub fn get_default_network_capabilities_for_user(&self, host: &dyn Host, c: &Caller, _user_id: i32) -> NetResult<Vec<NetworkCapabilities>> {
        self.enforce_access(host, c)?;
        let mut out: Vec<(i32, NetworkCapabilities)> = Vec::new();
        if let Some(d) = self.default_network().and_then(|d| self.networks.get(&d)) {
            if d.caps.has_capability(NET_CAPABILITY_NOT_RESTRICTED) {
                out.push((d.net_id, self.redact_caps(host, c, &d.caps)));
            }
        }
        if let Some(under) = self.vpn_underlying_networks(c.uid) {
            for n in under {
                if let Some(nai) = self.networks.get(&n.net_id) {
                    out.retain(|(id, _)| *id != n.net_id);
                    out.push((n.net_id, self.redact_caps(host, c, &nai.caps)));
                }
            }
        }
        Ok(out.into_iter().map(|(_, n)| n).collect())
    }

    /// `isActiveNetworkMetered`: no network = metered (the Java default).
    pub fn is_active_network_metered(&self, host: &dyn Host, c: &Caller) -> NetResult<bool> {
        self.enforce_access(host, c)?;
        Ok(match self.active_network_for_uid(c.uid, false).and_then(|n| self.networks.get(&n.net_id)) {
            Some(n) => !n.caps.has_capability(NET_CAPABILITY_NOT_METERED),
            None => true,
        })
    }

    /// `requestRouteToHostAddress` (legacy): true if a network of that type is connected, as the
    /// host route is already covered by the network's routes.
    pub fn request_route_to_host_address(&mut self, host: &dyn Host, c: &Caller, network_type: i32, host_address: &[u8]) -> NetResult<bool> {
        if !(host.check_permission(PERM_CHANGE_NETWORK_STATE, c.pid, c.uid) || host.check_permission(PERM_WRITE_SETTINGS, c.pid, c.uid)) {
            return Err(NetError::Security(format!("ConnectivityService: Neither user {} nor current process has {}.", c.uid, PERM_CHANGE_NETWORK_STATE)));
        }
        if host_address.len() != 4 && host_address.len() != 16 {
            return Ok(false);
        }
        Ok(self.get_network_for_type(network_type).is_some())
    }

    /// `reportNetworkConnectivity` (ACCESS_NETWORK_STATE + INTERNET). The Host owns validation,
    /// so the report is only recorded (`connectivity_reports`), never re-evaluated.
    pub fn report_network_connectivity(&mut self, host: &dyn Host, c: &Caller, network: Option<&Network>, has_connectivity: bool) -> NetResult<()> {
        self.enforce_access(host, c)?;
        if !host.check_permission(PERM_INTERNET, c.pid, c.uid) {
            return Err(NetError::Security(format!("ConnectivityService: Neither user {} nor current process has {}.", c.uid, PERM_INTERNET)));
        }
        let id = match network {
            Some(n) => Some(n.net_id),
            None => self.default_network(),
        };
        if let Some(id) = id {
            self.connectivity_reports.push((c.uid, id, has_connectivity));
        }
        Ok(())
    }

    /// The reports `reportNetworkConnectivity` received: (uid, netId, hasConnectivity).
    pub fn connectivity_reports(&self) -> &[(i32, i32, bool)] {
        &self.connectivity_reports
    }

    /// `getGlobalProxy`.
    pub fn get_global_proxy(&self) -> Option<ProxyInfo> {
        self.global_proxy.clone()
    }

    /// `setGlobalProxy` (NETWORK_STACK).
    pub fn set_global_proxy(&mut self, host: &dyn Host, c: &Caller, p: Option<ProxyInfo>) -> NetResult<()> {
        self.enforce_network_stack(host, c)?;
        if self.global_proxy != p {
            self.global_proxy = p;
            self.push(Effect::ProxyChanged);
        }
        Ok(())
    }

    /// `getProxyForNetwork(null)` = the caller's active network's proxy.
    pub fn get_proxy_for_network(&self, c: &Caller, network: Option<&Network>) -> Option<ProxyInfo> {
        if let Some(g) = &self.global_proxy {
            return Some(g.clone());
        }
        let id = match network {
            None => self.active_network_for_uid(c.uid, true)?.net_id,
            Some(n) => {
                // queryUserAccess: the uid can use the network if it is not subject to a different VPN.
                let applies = self.networks.get(&n.net_id)?;
                if applies.is_vpn() && !applies.caps.applies_to_uid(c.uid) {
                    return None;
                }
                n.net_id
            }
        };
        self.networks.get(&id).and_then(|n| n.lp.http_proxy.clone())
    }

    /// `setRequireVpnForUids` (NETWORK_STACK or NETWORK_SETTINGS): lockdown ranges; emits the
    /// netd `networkRejectNonSecureVpn` and updates the blocked status of every uid in the ranges.
    pub fn set_require_vpn_for_uids(&mut self, host: &dyn Host, c: &Caller, require: bool, ranges: &[UidRange]) -> NetResult<()> {
        self.enforce_network_stack_or_settings(host, c)?;
        self.apply_require_vpn_for_uids(require, ranges);
        Ok(())
    }

    pub(crate) fn apply_require_vpn_for_uids(&mut self, require: bool, ranges: &[UidRange]) {
        // blocked state before
        let uids_before: Vec<(i32, bool)> = self.uids_with_requests().into_iter().map(|u| (u, self.is_uid_blocked_by_vpn(u))).collect();
        let mut new_ranges = self.vpn_blocked_ranges.clone();
        for r in ranges {
            if require {
                new_ranges.push(*r);
            } else if let Some(i) = new_ranges.iter().position(|x| x == r) {
                new_ranges.remove(i);
            }
        }
        self.vpn_blocked_ranges = new_ranges;
        self.push(Effect::Netd(NetdOp::NetworkRejectNonSecureVpn { add: require, ranges: ranges.to_vec() }));
        for (uid, before) in uids_before {
            let after = self.is_uid_blocked_by_vpn(uid);
            if before != after {
                let ids: Vec<i32> = self.networks.keys().cloned().collect();
                for id in ids {
                    let reasons = *self.uid_blocked_reasons.get(&uid).unwrap_or(&BLOCKED_REASON_NONE);
                    let metered = self.networks[&id].caps.is_metered();
                    let mut r = reasons;
                    if !metered {
                        r &= !BLOCKED_METERED_REASON_MASK;
                    }
                    let blocked = if after { r | BLOCKED_REASON_LOCKDOWN_VPN } else { r & !BLOCKED_REASON_LOCKDOWN_VPN };
                    self.notify_blocked_pub(id, uid, blocked);
                }
            }
        }
    }

    fn uids_with_requests(&self) -> Vec<i32> {
        let mut v: Vec<i32> = self.requests.iter().filter(|r| r.callback.is_some()).map(|r| r.as_uid).collect();
        v.sort();
        v.dedup();
        v
    }

    /// `isDefaultNetworkActive`: true when a default network exists.
    pub fn is_default_network_active(&self) -> bool {
        self.default_network().is_some()
    }

    /// Tethering stubs: nothing is tetherable on Rubisco (the host owns tethering).
    pub fn get_tetherable_ifaces(&self) -> Vec<String> {
        Vec::new()
    }
    pub fn get_last_tether_error(&self, _iface: &str) -> i32 {
        TETHER_ERROR_UNKNOWN_IFACE
    }

    /// `shouldAvoidBadWifi`: true (the config default `config_networkAvoidBadWifi` = 1).
    pub fn should_avoid_bad_wifi(&self) -> bool {
        true
    }
    /// `getMultipathPreference`: 0 (MULTIPATH_PREFERENCE_NONE; the policy engine is not run).
    pub fn get_multipath_preference(&self, _network: &Network) -> i32 {
        0
    }
    /// `getRestoreDefaultNetworkDelay`.
    pub fn get_restore_default_network_delay(&self, _network_type: i32) -> i32 {
        RESTORE_DEFAULT_NETWORK_DELAY_MS
    }
    /// `getSupportedKeepalives`: none (the host keeps its connections alive).
    pub fn get_supported_keepalives(&self) -> Vec<i32> {
        Vec::new()
    }
    /// `getRedactedLinkPropertiesForPackage(lp, uid, package, tag)`: Rubisco's link properties carry no
    /// location/captive-portal sensitive fields, so the answer is the input.
    pub fn get_redacted_link_properties_for_package(&self, host: &dyn Host, c: &Caller, lp: &LinkProperties) -> NetResult<LinkProperties> {
        self.enforce_access(host, c)?;
        Ok(lp.clone())
    }
    /// `requestBandwidthUpdate(network)` (ACCESS_NETWORK_STATE): true when the network exists (the Host
    /// pushes bandwidth through `host_network_changed`, there is no agent to ask).
    pub fn request_bandwidth_update(&self, host: &dyn Host, c: &Caller, network: &Network) -> NetResult<bool> {
        self.enforce_access(host, c)?;
        Ok(self.networks.contains_key(&network.net_id))
    }
    /// `registerNetworkProvider(messenger, name)` (NETWORK_FACTORY or settings): ids start at
    /// `NetworkProvider.FIRST_PROVIDER_ID` = 1; there are no offers to evaluate.
    pub fn register_network_provider(&mut self, host: &dyn Host, c: &Caller) -> NetResult<i32> {
        if !(self.has_settings(host, c) || host.check_permission("android.permission.NETWORK_FACTORY", c.pid, c.uid)) {
            return Err(NetError::Security(format!("ConnectivityService: Neither user {} nor current process has android.permission.NETWORK_FACTORY.", c.uid)));
        }
        self.next_provider_id += 1;
        Ok(self.next_provider_id)
    }
    /// `getEnabledConnectivityManagerFeatures`.
    pub fn get_enabled_connectivity_manager_features(&self) -> i64 {
        FEATURE_USE_DECLARED_METHODS_FOR_CALLBACKS
    }
    /// `getConnectionOwnerUid`: needs `sock_diag`; not implemented, answers `INVALID_UID`.
    pub fn get_connection_owner_uid(&self) -> i32 {
        INVALID_UID
    }

    // ---- firewall bookkeeping (no enforcement: FIREWALL_CHAIN_* in ConnectivityManager) ----

    /// `setUidFirewallRule(chain, uid, rule)` (NETWORK_SETTINGS / MANAGE_NETWORK_POLICY).
    pub fn set_uid_firewall_rule(&mut self, host: &dyn Host, c: &Caller, chain: i32, uid: i32, rule: i32) -> NetResult<()> {
        self.enforce_firewall(host, c)?;
        if rule == 0 {
            self.firewall_rules.remove(&(chain, uid));
        } else {
            self.firewall_rules.insert((chain, uid), rule);
        }
        Ok(())
    }
    pub fn get_uid_firewall_rule(&self, host: &dyn Host, c: &Caller, chain: i32, uid: i32) -> NetResult<i32> {
        self.enforce_firewall(host, c)?;
        Ok(*self.firewall_rules.get(&(chain, uid)).unwrap_or(&0))
    }
    pub fn set_firewall_chain_enabled(&mut self, host: &dyn Host, c: &Caller, chain: i32, enable: bool) -> NetResult<()> {
        self.enforce_firewall(host, c)?;
        if enable { self.firewall_chains.insert(chain); } else { self.firewall_chains.remove(&chain); }
        Ok(())
    }
    pub fn get_firewall_chain_enabled(&self, host: &dyn Host, c: &Caller, chain: i32) -> NetResult<bool> {
        self.enforce_firewall(host, c)?;
        Ok(self.firewall_chains.contains(&chain))
    }
    pub fn replace_firewall_chain(&mut self, host: &dyn Host, c: &Caller, chain: i32, uids: &[i32]) -> NetResult<()> {
        self.enforce_firewall(host, c)?;
        self.firewall_rules.retain(|(ch, _), _| *ch != chain);
        for u in uids {
            self.firewall_rules.insert((chain, *u), 1);
        }
        Ok(())
    }
    pub fn set_data_saver_enabled(&mut self, host: &dyn Host, c: &Caller, enable: bool) -> NetResult<()> {
        self.enforce_firewall(host, c)?;
        self.data_saver_enabled = enable;
        Ok(())
    }
    fn enforce_firewall(&self, host: &dyn Host, c: &Caller) -> NetResult<()> {
        if self.has_settings(host, c) || host.check_permission(PERM_MANAGE_NETWORK_POLICY, c.pid, c.uid) {
            Ok(())
        } else {
            Err(NetError::Security(format!("ConnectivityService: Neither user {} nor current process has {}.", c.uid, PERM_NETWORK_STACK)))
        }
    }

    /// `setVpnNetworkPreference(session, ranges)` (NETWORK_SETTINGS): recorded per VPN session.
    pub fn set_vpn_network_preference(&mut self, host: &dyn Host, c: &Caller, session: &str, ranges: &[UidRange]) -> NetResult<()> {
        self.enforce_network_stack_or_settings(host, c)?;
        if ranges.is_empty() {
            self.vpn_network_preferences.remove(session);
        } else {
            self.vpn_network_preferences.insert(session.to_string(), ranges.to_vec());
        }
        Ok(())
    }

    /// The system default network, for tests and `dumpsys` (netId).
    pub fn default_net_id(&self) -> Option<i32> {
        self.default_network()
    }

    /// The capabilities apps see on the system default network (what `getNetworkCapabilities(getActiveNetwork())` returns,
    /// without the caller-specific redaction), or `None` without a default network.
    pub fn default_network_capabilities(&self) -> Option<NetworkCapabilities> {
        self.networks.get(&self.default_network()?).map(|n| n.caps.clone())
    }
}

// small read-only accessors used by `policy` (kept here: they touch the private Nai).
impl ConnectivityService {
    pub(crate) fn network_link_properties(&self, id: i32) -> Option<LinkProperties> {
        self.networks.get(&id).map(|n| n.lp.clone())
    }
    pub(crate) fn network_has_transport(&self, id: i32, t: u32) -> bool {
        self.networks.get(&id).map_or(false, |n| n.caps.has_transport(t))
    }
    pub(crate) fn network_downstream_kbps(&self, id: i32) -> Option<i32> {
        self.networks.get(&id).map(|n| n.caps.link_down_bandwidth_kbps)
    }
    pub(crate) fn network_info_of(&self, id: i32) -> Option<NetworkInfo> {
        self.networks.get(&id).map(|n| n.info.clone())
    }
    pub(crate) fn host_interfaces_with_transport(&self, t: u32) -> Vec<String> {
        self.networks
            .values()
            .filter(|n| !n.is_vpn() && n.caps.has_transport(t))
            .filter_map(|n| n.lp.interface_name.clone())
            .collect()
    }
}
