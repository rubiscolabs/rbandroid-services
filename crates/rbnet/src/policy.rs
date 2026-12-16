//! The small network services around ConnectivityService: `INetworkPolicyManager`,
//! `INetworkStatsService` (+ session), `IWifiManager`, `IEthernetManager`, `ITetheringConnector`.
//!
//! Rubisco's host owns the real network, so these answer "no restrictions, nothing measured, wifi
//! enabled but not configurable". Each method documents the answer; the table is repeated in
//! `docs/core/rbnet.md`.

use std::collections::{BTreeMap, BTreeSet};

use crate::consts::*;
use crate::cs::ConnectivityService;
use crate::host::*;
use crate::link::{LinkProperties, NetworkInfo};
use crate::model::Network;

/// `NetworkPolicyManager.POLICY_*` (NetworkPolicyManager.java).
pub const POLICY_NONE: i32 = 0;
pub const POLICY_REJECT_METERED_BACKGROUND: i32 = 1;
pub const POLICY_ALLOW_METERED_BACKGROUND: i32 = 4;

/// Events for `INetworkPolicyListener` (oneway).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyEvent {
    UidRulesChanged { uid: i32, rules: i32 },
    MeteredIfacesChanged(Vec<String>),
    RestrictBackgroundChanged(bool),
    UidPoliciesChanged { uid: i32, policies: i32 },
    BlockedReasonChanged { uid: i32, old: i32, new: i32 },
}

/// `INetworkPolicyManager` (NetworkPolicyManagerService, essentials).
///
/// Data saver is off and nothing else restricts: `getRestrictBackgroundStatus` = DISABLED,
/// `isUidNetworkingBlocked` = false. The state machine is still real (a Rubisco settings UI can
/// flip `setRestrictBackground`), only the battery saver/doze/standby/firewall inputs are absent.
#[derive(Debug, Default)]
pub struct NetworkPolicyService {
    restrict_background: bool,
    uid_policies: BTreeMap<i32, i32>,
    listeners: BTreeSet<CallbackId>,
    metered_ifaces: Vec<String>,
    wifi_metered_overrides: BTreeMap<String, i32>,
    pub events: Vec<(CallbackId, PolicyEvent)>,
}

fn enforce(host: &dyn Host, c: &Caller, perm: &str) -> NetResult<()> {
    if host.check_permission(perm, c.pid, c.uid) {
        Ok(())
    } else {
        Err(NetError::Security(format!("Neither user {} nor current process has {}.", c.uid, perm)))
    }
}

impl NetworkPolicyService {
    pub fn new() -> NetworkPolicyService {
        NetworkPolicyService::default()
    }
    fn emit(&mut self, e: PolicyEvent) {
        for l in self.listeners.iter() {
            self.events.push((*l, e.clone()));
        }
    }
    pub fn take_events(&mut self) -> Vec<(CallbackId, PolicyEvent)> {
        std::mem::take(&mut self.events)
    }

    /// `registerListener` (CONNECTIVITY_INTERNAL / OBSERVE_NETWORK_POLICY / MANAGE_NETWORK_POLICY):
    /// the listener immediately learns the current background-restriction state and metered ifaces.
    pub fn register_listener(&mut self, host: &dyn Host, c: &Caller, l: CallbackId) -> NetResult<()> {
        if !(host.check_permission(PERM_OBSERVE_NETWORK_POLICY, c.pid, c.uid) || host.check_permission(PERM_MANAGE_NETWORK_POLICY, c.pid, c.uid)) {
            return Err(NetError::Security(format!("Neither user {} nor current process has {}.", c.uid, PERM_OBSERVE_NETWORK_POLICY)));
        }
        self.listeners.insert(l);
        self.events.push((l, PolicyEvent::MeteredIfacesChanged(self.metered_ifaces.clone())));
        self.events.push((l, PolicyEvent::RestrictBackgroundChanged(self.restrict_background)));
        Ok(())
    }
    pub fn unregister_listener(&mut self, l: CallbackId) {
        self.listeners.remove(&l);
    }

    /// `setUidPolicy` / `addUidPolicy` / `removeUidPolicy` (MANAGE_NETWORK_POLICY).
    pub fn set_uid_policy(&mut self, host: &dyn Host, c: &Caller, uid: i32, policy: i32) -> NetResult<()> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        if uid < FIRST_APPLICATION_UID {
            return Err(NetError::IllegalArgument(format!("cannot apply policy to UID {uid}")));
        }
        if policy == POLICY_NONE { self.uid_policies.remove(&uid); } else { self.uid_policies.insert(uid, policy); }
        self.emit(PolicyEvent::UidPoliciesChanged { uid, policies: policy });
        Ok(())
    }
    pub fn add_uid_policy(&mut self, host: &dyn Host, c: &Caller, uid: i32, policy: i32) -> NetResult<()> {
        let old = *self.uid_policies.get(&uid).unwrap_or(&POLICY_NONE);
        self.set_uid_policy(host, c, uid, old | policy)
    }
    pub fn remove_uid_policy(&mut self, host: &dyn Host, c: &Caller, uid: i32, policy: i32) -> NetResult<()> {
        let old = *self.uid_policies.get(&uid).unwrap_or(&POLICY_NONE);
        self.set_uid_policy(host, c, uid, old & !policy)
    }
    pub fn get_uid_policy(&self, host: &dyn Host, c: &Caller, uid: i32) -> NetResult<i32> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        Ok(*self.uid_policies.get(&uid).unwrap_or(&POLICY_NONE))
    }
    pub fn get_uids_with_policy(&self, host: &dyn Host, c: &Caller, policy: i32) -> NetResult<Vec<i32>> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        Ok(self.uid_policies.iter().filter(|(_, p)| **p == policy).map(|(u, _)| *u).collect())
    }

    /// `setRestrictBackground` (MANAGE_NETWORK_POLICY): the Data Saver switch.
    pub fn set_restrict_background(&mut self, host: &dyn Host, c: &Caller, on: bool) -> NetResult<()> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        if self.restrict_background != on {
            self.restrict_background = on;
            self.emit(PolicyEvent::RestrictBackgroundChanged(on));
        }
        Ok(())
    }
    pub fn get_restrict_background(&self, host: &dyn Host, c: &Caller) -> NetResult<bool> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        Ok(self.restrict_background)
    }

    fn status_for(&self, uid: i32) -> i32 {
        if !self.restrict_background {
            RESTRICT_BACKGROUND_STATUS_DISABLED
        } else if self.uid_policies.get(&uid).map_or(false, |p| p & POLICY_ALLOW_METERED_BACKGROUND != 0) {
            RESTRICT_BACKGROUND_STATUS_WHITELISTED
        } else {
            RESTRICT_BACKGROUND_STATUS_ENABLED
        }
    }
    /// `getRestrictBackgroundByCaller` (ACCESS_NETWORK_STATE): DISABLED (1) unless Data Saver is on.
    pub fn get_restrict_background_by_caller(&self, host: &dyn Host, c: &Caller) -> NetResult<i32> {
        enforce(host, c, PERM_ACCESS_NETWORK_STATE)?;
        Ok(self.status_for(c.uid))
    }
    /// `getRestrictBackgroundStatus(uid)` (the caller's own uid, or MANAGE/OBSERVE_NETWORK_POLICY).
    pub fn get_restrict_background_status(&self, host: &dyn Host, c: &Caller, uid: i32) -> NetResult<i32> {
        if uid != c.uid {
            if !(host.check_permission(PERM_MANAGE_NETWORK_POLICY, c.pid, c.uid) || host.check_permission(PERM_OBSERVE_NETWORK_POLICY, c.pid, c.uid)) {
                return Err(NetError::Security(format!("Neither user {} nor current process has {}.", c.uid, PERM_OBSERVE_NETWORK_POLICY)));
            }
        }
        Ok(self.status_for(uid))
    }

    /// The reasons ConnectivityService must hold for a uid
    /// (`ConnectivityManager.setUidBlockedReasons`): Data Saver for non-allowed uids on metered networks.
    pub fn blocked_reasons(&self, uid: i32) -> i32 {
        let mut r = BLOCKED_REASON_NONE;
        if uid >= FIRST_APPLICATION_UID {
            if self.restrict_background && self.status_for(uid) == RESTRICT_BACKGROUND_STATUS_ENABLED {
                r |= BLOCKED_METERED_REASON_DATA_SAVER;
            }
            if self.uid_policies.get(&uid).map_or(false, |p| p & POLICY_REJECT_METERED_BACKGROUND != 0) {
                r |= BLOCKED_METERED_REASON_USER_RESTRICTED;
            }
        }
        r
    }
    /// `isUidNetworkingBlocked(uid, meteredNetwork)`: false unless a metered restriction applies.
    pub fn is_uid_networking_blocked(&self, uid: i32, metered: bool) -> bool {
        metered && self.blocked_reasons(uid) & BLOCKED_METERED_REASON_MASK != 0
    }
    /// `isUidRestrictedOnMeteredNetworks` (OBSERVE_NETWORK_POLICY).
    pub fn is_uid_restricted_on_metered_networks(&self, host: &dyn Host, c: &Caller, uid: i32) -> NetResult<bool> {
        enforce(host, c, PERM_OBSERVE_NETWORK_POLICY)?;
        Ok(self.blocked_reasons(uid) & BLOCKED_METERED_REASON_MASK != 0)
    }
    /// Push every known uid's reasons into ConnectivityService (call after a policy change).
    pub fn sync_blocked_reasons(&self, cs: &mut ConnectivityService, uids: &[i32]) {
        for u in uids {
            cs.set_uid_blocked_reasons(*u, self.blocked_reasons(*u));
        }
    }
    /// `getMultipathPreference`: 0 (no multipath preference).
    pub fn get_multipath_preference(&self, _network: &Network) -> i32 {
        0
    }
    /// `setWifiMeteredOverride` (MANAGE_NETWORK_POLICY): remembered, not acted on.
    pub fn set_wifi_metered_override(&mut self, host: &dyn Host, c: &Caller, network_id: &str, v: i32) -> NetResult<()> {
        enforce(host, c, PERM_MANAGE_NETWORK_POLICY)?;
        self.wifi_metered_overrides.insert(network_id.to_string(), v);
        Ok(())
    }
    /// The host tells which interfaces are metered (`onMeteredIfacesChanged`).
    pub fn set_metered_ifaces(&mut self, ifaces: Vec<String>) {
        if self.metered_ifaces != ifaces {
            self.metered_ifaces = ifaces.clone();
            self.emit(PolicyEvent::MeteredIfacesChanged(ifaces));
        }
    }
    /// `getNetworkPolicies`, `getSubscriptionPlans`...: no policies, no plans.
    pub fn get_network_policy_count(&self) -> usize {
        0
    }
}

// ------------------------------------------------------------------------------ stats

/// One row of `android.net.NetworkStats` (what `getDataLayerSnapshotForUid` returns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatsEntry {
    pub iface: String,
    pub uid: i32,
    pub set: i32,
    pub tag: i32,
    pub rx_bytes: i64,
    pub rx_packets: i64,
    pub tx_bytes: i64,
    pub tx_packets: i64,
    pub operations: i64,
}

/// `android.net.NetworkStats` (the snapshot, zero rows).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkStatsSnapshot {
    pub elapsed_realtime_ms: i64,
    pub entries: Vec<StatsEntry>,
}

/// `android.net.netstats.StatsResult`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatsResult {
    pub rx_packets: i64,
    pub rx_bytes: i64,
    pub tx_packets: i64,
    pub tx_bytes: i64,
}

/// `INetworkStatsService` (minimal): nothing is measured. `getDataLayerSnapshotForUid` returns the
/// uid's rows as zero, the session API (`openSession`/`openSessionForUsageStats`) hands out empty
/// sessions, usage callbacks are accepted and never fire.
#[derive(Debug, Default)]
pub struct NetworkStatsService {
    next_session: u32,
    sessions: BTreeSet<u32>,
    next_request: i32,
    usage_requests: BTreeSet<i32>,
    next_provider: u32,
    /// `notifyNetworkStatus`: the last interface set (active iface, ifaces of the networks).
    pub last_active_iface: Option<String>,
}

impl NetworkStatsService {
    pub fn new() -> NetworkStatsService {
        NetworkStatsService::default()
    }
    /// `openSession`: the adapter creates an `INetworkStatsSession` binder for the returned id; every
    /// session query answers empty ([`NetworkStatsService::session_summary`]).
    pub fn open_session(&mut self) -> u32 {
        self.next_session += 1;
        self.sessions.insert(self.next_session);
        self.next_session
    }
    /// `openSessionForUsageStats(flags, callingPackage)`: same (the usage-access permission check
    /// belongs to the caller of `NetworkStatsManager`).
    pub fn open_session_for_usage_stats(&mut self, _flags: i32, _calling_package: &str) -> u32 {
        self.open_session()
    }
    /// `INetworkStatsSession.close`.
    pub fn close_session(&mut self, id: u32) {
        self.sessions.remove(&id);
    }
    pub fn open_session_count(&self) -> usize {
        self.sessions.len()
    }
    /// The session summary/history/all-uid queries: an empty `NetworkStats`.
    pub fn session_summary(&self) -> NetworkStatsSnapshot {
        NetworkStatsSnapshot::default()
    }
    /// `INetworkStatsSession.getRelevantUids`: none.
    pub fn session_relevant_uids(&self) -> Vec<i32> {
        Vec::new()
    }
    /// `getDataLayerSnapshotForUid(uid)`: one zero row for the uid (`TrafficStats` readers then see 0 bytes).
    pub fn get_data_layer_snapshot_for_uid(&self, uid: i32, elapsed_realtime_ms: i64) -> NetworkStatsSnapshot {
        NetworkStatsSnapshot {
            elapsed_realtime_ms,
            entries: vec![StatsEntry { iface: "all".into(), uid, set: 0, tag: 0, rx_bytes: 0, rx_packets: 0, tx_bytes: 0, tx_packets: 0, operations: 0 }],
        }
    }
    /// `getUidStatsForTransport(transport)`: no rows.
    pub fn get_uid_stats_for_transport(&self, _transport: i32) -> NetworkStatsSnapshot {
        NetworkStatsSnapshot::default()
    }
    /// `getMobileIfaces`: none (no cellular modem inside Android).
    pub fn get_mobile_ifaces(&self) -> Vec<String> {
        Vec::new()
    }
    /// `getUidStats` / `getIfaceStats` / `getTotalStats`: zeros.
    pub fn get_stats_result(&self) -> StatsResult {
        StatsResult::default()
    }
    /// `incrementOperationCount`, `forceUpdate`, `noteUidForeground`, `advisePersistThreshold`,
    /// `setStatsProviderWarningAndLimitAsync`: accepted, no effect.
    pub fn note_ignored_call(&self) {}
    /// `notifyNetworkStatus(defaultNetworks, snapshots, activeIface, underlyingInfos)` from ConnectivityService.
    pub fn notify_network_status(&mut self, active_iface: Option<String>) {
        self.last_active_iface = active_iface;
    }
    /// `registerUsageCallback(callingPackage, request, callback)`: returns the request with an id
    /// (`DataUsageRequest.requestId`); the callback never fires.
    pub fn register_usage_callback(&mut self) -> i32 {
        self.next_request += 1;
        self.usage_requests.insert(self.next_request);
        self.next_request
    }
    pub fn unregister_usage_request(&mut self, id: i32) {
        self.usage_requests.remove(&id);
    }
    pub fn usage_request_count(&self) -> usize {
        self.usage_requests.len()
    }
    /// `registerNetworkStatsProvider(tag, provider)`: returns a handle for `INetworkStatsProviderCallback`.
    pub fn register_network_stats_provider(&mut self, _tag: &str) -> u32 {
        self.next_provider += 1;
        self.next_provider
    }
    /// `getRateLimitCacheConfig`: no rate limiting (all zero config = TrafficStats reads native counters directly).
    pub fn rate_limit_cache_config_disabled(&self) -> bool {
        true
    }
}

// ------------------------------------------------------------------------------ wifi

/// `WifiManager.WIFI_STATE_*`.
pub const WIFI_STATE_DISABLING: i32 = 0;
pub const WIFI_STATE_DISABLED: i32 = 1;
pub const WIFI_STATE_ENABLING: i32 = 2;
pub const WIFI_STATE_ENABLED: i32 = 3;
pub const WIFI_STATE_UNKNOWN: i32 = 4;
/// `WifiManager.UNKNOWN_SSID`.
pub const UNKNOWN_SSID: &str = "<unknown ssid>";
/// `WifiInfo.DEFAULT_MAC_ADDRESS`, `INVALID_RSSI`, `LINK_SPEED_UNKNOWN`; `WifiConfiguration.INVALID_NETWORK_ID`.
pub const DEFAULT_MAC_ADDRESS: &str = "02:00:00:00:00:00";
pub const INVALID_RSSI: i32 = -127;
pub const LINK_SPEED_UNKNOWN: i32 = -1;
pub const INVALID_NETWORK_ID: i32 = -1;
/// `LocalOnlyHotspotCallback.ERROR_*` as returned by `startLocalOnlyHotspot`.
pub const LOCAL_ONLY_HOTSPOT_ERROR_INCOMPATIBLE_MODE: i32 = 3;
pub const LOCAL_ONLY_HOTSPOT_ERROR_TETHERING_DISALLOWED: i32 = 4;
/// `WifiManager.RSSI_LEVELS`.
pub const RSSI_LEVELS: i32 = 5;

/// The `WifiInfo` fields `getConnectionInfo` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiConnectionInfo {
    pub ssid: String,
    pub bssid: String,
    pub rssi: i32,
    pub link_speed_mbps: i32,
    pub frequency_mhz: i32,
    pub network_id: i32,
    pub supplicant_state: &'static str,
    pub mac_address: String,
    pub ip_address: i32,
}

/// `android.net.DhcpInfo`: IPv4 addresses as ints (first octet in the low byte, `NetworkUtils.inetAddressToInt`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DhcpInfo {
    pub ip_address: i32,
    pub gateway: i32,
    pub netmask: i32,
    pub dns1: i32,
    pub dns2: i32,
    pub server_address: i32,
    pub lease_duration: i32,
}

fn v4_to_int(a: std::net::Ipv4Addr) -> i32 {
    i32::from_le_bytes(a.octets())
}

/// `IWifiManager` answers. The wifi state is the host's: always enabled, never configurable.
#[derive(Debug, Default)]
pub struct WifiService {
    pub multicast_lock_count: u32,
    pub wifi_lock_count: u32,
}

impl WifiService {
    pub fn new() -> WifiService {
        WifiService::default()
    }
    /// `getWifiEnabledState` (ACCESS_WIFI_STATE): always `WIFI_STATE_ENABLED`.
    pub fn get_wifi_enabled_state(&self, host: &dyn Host, c: &Caller) -> NetResult<i32> {
        enforce(host, c, PERM_ACCESS_WIFI_STATE)?;
        Ok(WIFI_STATE_ENABLED)
    }
    /// `setWifiEnabled(package, enable)`: `false` ("not allowed": the host owns the radio).
    pub fn set_wifi_enabled(&self, host: &dyn Host, c: &Caller, _enable: bool) -> NetResult<bool> {
        enforce(host, c, PERM_CHANGE_WIFI_STATE)?;
        Ok(false)
    }
    /// `getConnectionInfo(package, featureId)`: when the default network's transport is wifi,
    /// a "connected" `WifiInfo` with unknown SSID (`<unknown ssid>`), the default BSSID and MAC,
    /// netId 0, `COMPLETED`; otherwise the disconnected values (-127 dBm, netId -1, `DISCONNECTED`).
    pub fn get_connection_info(&self, host: &dyn Host, c: &Caller, cs: &ConnectivityService) -> NetResult<WifiConnectionInfo> {
        enforce(host, c, PERM_ACCESS_WIFI_STATE)?;
        let on_wifi = cs.default_is_wifi();
        let lp = cs.default_link_properties();
        let ip = lp.as_ref().and_then(|l| l.link_addresses.iter().find_map(|a| match a.address { std::net::IpAddr::V4(v) => Some(v4_to_int(v)), _ => None })).unwrap_or(0);
        Ok(if on_wifi {
            WifiConnectionInfo {
                ssid: UNKNOWN_SSID.into(),
                bssid: DEFAULT_MAC_ADDRESS.into(),
                rssi: -55,
                link_speed_mbps: cs.default_downstream_kbps().map_or(LINK_SPEED_UNKNOWN, |k| (k / 1000).max(1)),
                frequency_mhz: 5180,
                network_id: 0,
                supplicant_state: "COMPLETED",
                mac_address: DEFAULT_MAC_ADDRESS.into(),
                ip_address: ip,
            }
        } else {
            WifiConnectionInfo {
                ssid: UNKNOWN_SSID.into(),
                bssid: DEFAULT_MAC_ADDRESS.into(),
                rssi: INVALID_RSSI,
                link_speed_mbps: LINK_SPEED_UNKNOWN,
                frequency_mhz: -1,
                network_id: INVALID_NETWORK_ID,
                supplicant_state: "DISCONNECTED",
                mac_address: DEFAULT_MAC_ADDRESS.into(),
                ip_address: 0,
            }
        })
    }
    /// `getDhcpInfo(package)`: from the default network's IPv4 link properties.
    pub fn get_dhcp_info(&self, host: &dyn Host, c: &Caller, cs: &ConnectivityService) -> NetResult<DhcpInfo> {
        enforce(host, c, PERM_ACCESS_WIFI_STATE)?;
        let mut d = DhcpInfo::default();
        if let Some(lp) = cs.default_link_properties() {
            if let Some(a) = lp.link_addresses.iter().find(|a| a.is_ipv4()) {
                if let std::net::IpAddr::V4(v) = a.address {
                    d.ip_address = v4_to_int(v);
                    let bits = if a.prefix_length == 0 { 0u32 } else { u32::MAX << (32 - a.prefix_length as u32) };
                    d.netmask = v4_to_int(std::net::Ipv4Addr::from(bits));
                }
            }
            if let Some(g) = lp.routes.iter().find(|r| r.is_ipv4_default()).and_then(|r| r.gateway) {
                if let std::net::IpAddr::V4(v) = g {
                    d.gateway = v4_to_int(v);
                    d.server_address = d.gateway;
                }
            }
            let dns: Vec<i32> = lp.dns_servers.iter().filter_map(|a| if let std::net::IpAddr::V4(v) = a { Some(v4_to_int(*v)) } else { None }).collect();
            d.dns1 = *dns.first().unwrap_or(&0);
            d.dns2 = *dns.get(1).unwrap_or(&0);
        }
        Ok(d)
    }
    /// `startScan(package, featureId)`: `true` (accepted); `getScanResults` stays empty.
    pub fn start_scan(&self, host: &dyn Host, c: &Caller) -> NetResult<bool> {
        enforce(host, c, PERM_CHANGE_WIFI_STATE)?;
        Ok(true)
    }
    /// `getScanResults(package, featureId)`: empty.
    pub fn get_scan_results(&self, host: &dyn Host, c: &Caller) -> NetResult<usize> {
        enforce(host, c, PERM_ACCESS_WIFI_STATE)?;
        Ok(0)
    }
    /// `getConfiguredNetworks` / `getPrivilegedConfiguredNetworks` / `getNetworkSuggestions`: empty.
    pub fn get_configured_networks(&self) -> usize {
        0
    }
    /// `isScanAlwaysAvailable`: false.
    pub fn is_scan_always_available(&self) -> bool {
        false
    }
    /// `isFeatureSupported(feature)`: no optional wifi feature is supported.
    pub fn is_feature_supported(&self, _feature: i32) -> bool {
        false
    }
    /// `acquireWifiLock`/`releaseWifiLock`: always granted.
    pub fn acquire_wifi_lock(&mut self) -> bool {
        self.wifi_lock_count += 1;
        true
    }
    pub fn release_wifi_lock(&mut self) -> bool {
        let had = self.wifi_lock_count > 0;
        self.wifi_lock_count = self.wifi_lock_count.saturating_sub(1);
        had
    }
    /// `acquireMulticastLock`/`releaseMulticastLock`, `isMulticastEnabled`.
    pub fn acquire_multicast_lock(&mut self) {
        self.multicast_lock_count += 1;
    }
    pub fn release_multicast_lock(&mut self) {
        self.multicast_lock_count = self.multicast_lock_count.saturating_sub(1);
    }
    pub fn is_multicast_enabled(&self) -> bool {
        self.multicast_lock_count > 0
    }
    /// `calculateSignalLevel(rssi)` (WifiManager.java:5736, 5 levels, -100..-55 dBm).
    pub fn calculate_signal_level(&self, rssi: i32) -> i32 {
        if rssi <= -100 {
            0
        } else if rssi >= -55 {
            RSSI_LEVELS - 1
        } else {
            (((rssi + 100) as f32) * ((RSSI_LEVELS - 1) as f32) / 45.0) as i32
        }
    }
    /// `startSoftAp`/`startTetheredHotspot`: false. `startLocalOnlyHotspot`: `ERROR_TETHERING_DISALLOWED`.
    pub fn start_soft_ap(&self) -> bool {
        false
    }
    pub fn start_local_only_hotspot(&self) -> i32 {
        LOCAL_ONLY_HOTSPOT_ERROR_TETHERING_DISALLOWED
    }
    /// `getCountryCode`: none.
    pub fn get_country_code(&self) -> Option<String> {
        None
    }
}

// ------------------------------------------------------------------------------ ethernet

/// `EthernetManager.STATE_*` / `ROLE_*`.
pub const ETH_STATE_ABSENT: i32 = 0;
pub const ETH_STATE_LINK_DOWN: i32 = 1;
pub const ETH_STATE_LINK_UP: i32 = 2;
pub const ETH_ROLE_NONE: i32 = 0;
pub const ETH_ROLE_CLIENT: i32 = 1;

/// What `IEthernetServiceListener.onInterfaceStateChanged(iface, state, role, IpConfiguration)` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EthernetInterfaceState {
    pub iface: String,
    pub state: i32,
    pub role: i32,
}

/// `IEthernetManager`: reports the host's ethernet interface (if the default or any host network
/// is ethernet); configuration is read-only DHCP (`IpAssignment.DHCP`, `ProxySettings.NONE`).
#[derive(Debug, Default)]
pub struct EthernetService;

impl EthernetService {
    /// `getAvailableInterfaces` / `getInterfaceList`: the interfaces of ethernet host networks.
    pub fn get_available_interfaces(&self, cs: &ConnectivityService) -> Vec<String> {
        cs.ethernet_interfaces()
    }
    /// `isAvailable(iface)`.
    pub fn is_available(&self, cs: &ConnectivityService, iface: &str) -> bool {
        cs.ethernet_interfaces().iter().any(|i| i == iface)
    }
    /// `addListener(listener, flags)`: the initial state callbacks for each interface (link up, client).
    pub fn initial_states(&self, cs: &ConnectivityService) -> Vec<EthernetInterfaceState> {
        cs.ethernet_interfaces().into_iter().map(|i| EthernetInterfaceState { iface: i, state: ETH_STATE_LINK_UP, role: ETH_ROLE_CLIENT }).collect()
    }
    /// `setConfiguration` / `updateConfiguration` / `enableInterface` / `disableInterface` /
    /// `setEthernetEnabled` / `requestTetheredInterface`: `UnsupportedOperation` (the host owns it).
    pub fn set_configuration(&self) -> NetError {
        NetError::UnsupportedOperation("Ethernet is managed by the Rubisco host".into())
    }
}

// ------------------------------------------------------------------------------ tethering

/// `TetheringManager.TETHER_ERROR_UNSUPPORTED`.
pub const TETHER_ERROR_UNSUPPORTED: i32 = 3;
pub const TETHER_ERROR_NO_ERROR: i32 = 0;

/// `ITetheringConnector`: tethering is unsupported; every request completes with
/// `TETHER_ERROR_UNSUPPORTED` through its `IIntResultListener`, `isTetheringSupported` answers it too.
#[derive(Debug, Default)]
pub struct TetheringService {
    callbacks: BTreeSet<CallbackId>,
}

impl TetheringService {
    pub fn is_tethering_supported(&self) -> i32 {
        TETHER_ERROR_UNSUPPORTED
    }
    /// `tether`, `untether`, `setUsbTethering`, `startTethering`, `stopTethering`, `stopAllTethering`...
    pub fn request(&self) -> i32 {
        TETHER_ERROR_UNSUPPORTED
    }
    /// `registerTetheringEventCallback`: accepted; the first event is the empty state.
    pub fn register_event_callback(&mut self, cb: CallbackId) {
        self.callbacks.insert(cb);
    }
    pub fn unregister_event_callback(&mut self, cb: CallbackId) {
        self.callbacks.remove(&cb);
    }
    pub fn callback_count(&self) -> usize {
        self.callbacks.len()
    }
}

// helpers used by the services above, implemented on ConnectivityService.
impl ConnectivityService {
    /// Link properties of the system default network.
    pub fn default_link_properties(&self) -> Option<LinkProperties> {
        self.default_net_id().and_then(|d| self.network_link_properties(d))
    }
    /// Whether the system default network is wifi.
    pub fn default_is_wifi(&self) -> bool {
        self.default_net_id().map_or(false, |d| self.network_has_transport(d, TRANSPORT_WIFI))
    }
    /// Downstream bandwidth of the default network.
    pub fn default_downstream_kbps(&self) -> Option<i32> {
        self.default_net_id().and_then(|d| self.network_downstream_kbps(d))
    }
    /// The interface names of the ethernet host networks.
    pub fn ethernet_interfaces(&self) -> Vec<String> {
        self.host_interfaces_with_transport(TRANSPORT_ETHERNET)
    }
    /// The `NetworkInfo` of the default network (used by `INetworkStatsService.notifyNetworkStatus`).
    pub fn default_network_info(&self) -> Option<NetworkInfo> {
        self.default_net_id().and_then(|d| self.network_info_of(d))
    }
}
