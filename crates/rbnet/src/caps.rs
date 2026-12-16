//! `android.net.NetworkCapabilities` and `NetworkRequest` request matching.
//!
//! The matching rules are those of `NetworkCapabilities.satisfiedByNetworkCapabilities`
//! (NetworkCapabilities.java:2253): capabilities (required and forbidden), transport types
//! (empty request set matches all), link bandwidth, network specifier, signal strength, uids,
//! SSID, requestor and `LOCAL_NETWORK` handling. `onlyImmutable` mode ignores the mutable
//! capabilities (`MUTABLE_CAPABILITIES`).

use crate::consts::*;
use crate::model::{Network, UidRange};

/// A `NetworkSpecifier`. Android has many subclasses; here exact-match strings plus the
/// `MatchAllNetworkSpecifier` that only networks (never requests) may carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkSpecifier {
    Named(String),
    MatchAll,
}

/// `VpnTransportInfo` (VpnTransportInfo.java): type, sessionId, bypassable, longLivedTcpConnectionsExpensive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnTransportInfo {
    /// `VpnManager.TYPE_VPN_SERVICE` = 1, `TYPE_VPN_PLATFORM` = 2, `TYPE_VPN_LEGACY` = 3, `TYPE_VPN_OEM` = 4.
    pub vpn_type: i32,
    pub session_id: Option<String>,
    pub bypassable: bool,
    pub long_lived_tcp_connections_expensive: bool,
}

pub const TYPE_VPN_SERVICE: i32 = 1;
pub const TYPE_VPN_PLATFORM: i32 = 2;
pub const TYPE_VPN_LEGACY: i32 = 3;
pub const TYPE_VPN_OEM: i32 = 4;

/// `android.net.NetworkCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCapabilities {
    pub capabilities: u64,
    pub forbidden: u64,
    pub transports: u32,
    pub link_up_bandwidth_kbps: i32,
    pub link_down_bandwidth_kbps: i32,
    pub network_specifier: Option<NetworkSpecifier>,
    pub transport_info: Option<VpnTransportInfo>,
    pub signal_strength: i32,
    /// `None` = "applies to all uids" (Java `null`).
    pub uids: Option<Vec<UidRange>>,
    pub allowed_uids: Vec<i32>,
    pub owner_uid: i32,
    pub administrator_uids: Vec<i32>,
    pub ssid: Option<String>,
    pub requestor_uid: i32,
    pub requestor_package_name: Option<String>,
    pub underlying_networks: Option<Vec<Network>>,
    pub match_non_thread_local_networks: bool,
}

impl Default for NetworkCapabilities {
    fn default() -> Self {
        NetworkCapabilities::new()
    }
}

impl NetworkCapabilities {
    /// `new NetworkCapabilities()`: only `DEFAULT_CAPABILITIES` set (NOT_RESTRICTED, TRUSTED,
    /// NOT_VPN, NOT_BANDWIDTH_CONSTRAINED).
    pub fn new() -> NetworkCapabilities {
        let mut n = NetworkCapabilities::empty();
        n.capabilities = DEFAULT_CAPABILITIES;
        n
    }
    /// `clearAll()` state (also `Builder.withoutDefaultCapabilities`).
    pub fn empty() -> NetworkCapabilities {
        NetworkCapabilities {
            capabilities: 0,
            forbidden: 0,
            transports: 0,
            link_up_bandwidth_kbps: LINK_BANDWIDTH_UNSPECIFIED,
            link_down_bandwidth_kbps: LINK_BANDWIDTH_UNSPECIFIED,
            network_specifier: None,
            transport_info: None,
            signal_strength: SIGNAL_STRENGTH_UNSPECIFIED,
            uids: None,
            allowed_uids: Vec::new(),
            owner_uid: INVALID_UID,
            administrator_uids: Vec::new(),
            ssid: None,
            requestor_uid: INVALID_UID,
            requestor_package_name: None,
            underlying_networks: None,
            match_non_thread_local_networks: false,
        }
    }
    pub fn clear_all(&mut self) {
        *self = NetworkCapabilities::empty();
    }

    // ---- capabilities ----
    fn valid_cap(c: u32) -> bool {
        c <= MAX_NET_CAPABILITY
    }
    /// `addCapability`: invalid capabilities are ignored (logged in Java); also removes the
    /// capability from the forbidden set.
    pub fn add_capability(&mut self, c: u32) -> &mut Self {
        if Self::valid_cap(c) {
            self.capabilities |= cap_bit(c);
            self.forbidden &= !cap_bit(c);
        }
        self
    }
    pub fn remove_capability(&mut self, c: u32) -> &mut Self {
        if Self::valid_cap(c) {
            self.capabilities &= !cap_bit(c);
        }
        self
    }
    pub fn set_capability(&mut self, c: u32, v: bool) -> &mut Self {
        if v { self.add_capability(c) } else { self.remove_capability(c) }
    }
    /// `addForbiddenCapability`: also removes it from the requested capabilities.
    pub fn add_forbidden_capability(&mut self, c: u32) -> &mut Self {
        if Self::valid_cap(c) {
            self.forbidden |= cap_bit(c);
            self.capabilities &= !cap_bit(c);
        }
        self
    }
    pub fn remove_forbidden_capability(&mut self, c: u32) -> &mut Self {
        if Self::valid_cap(c) {
            self.forbidden &= !cap_bit(c);
        }
        self
    }
    pub fn has_capability(&self, c: u32) -> bool {
        Self::valid_cap(c) && self.capabilities & cap_bit(c) != 0
    }
    pub fn has_forbidden_capability(&self, c: u32) -> bool {
        Self::valid_cap(c) && self.forbidden & cap_bit(c) != 0
    }
    /// `getCapabilities()` in ascending order.
    pub fn capability_list(&self) -> Vec<u32> {
        (0..=MAX_NET_CAPABILITY).filter(|c| self.capabilities & cap_bit(*c) != 0).collect()
    }
    pub fn is_metered(&self) -> bool {
        !self.has_capability(NET_CAPABILITY_NOT_METERED)
    }
    /// `maybeMarkCapabilitiesRestricted`: `NetworkCapabilitiesUtils.inferRestrictedCapability`.
    pub fn maybe_mark_restricted(&mut self) {
        if infer_restricted_capability(self.capabilities) {
            self.remove_capability(NET_CAPABILITY_NOT_RESTRICTED);
        }
    }
    /// `describeFirstNonRequestableCapability` -> the offending capability, if any.
    pub fn first_non_requestable_capability(&self) -> Option<u32> {
        let bad = (self.capabilities | self.forbidden) & NON_REQUESTABLE_CAPABILITIES;
        if bad == 0 {
            None
        } else {
            Some(bad.trailing_zeros())
        }
    }

    // ---- transports ----
    pub fn add_transport_type(&mut self, t: u32) -> &mut Self {
        assert!(t <= MAX_TRANSPORT, "TransportType {t} out of range");
        self.transports |= 1 << t;
        self
    }
    pub fn remove_transport_type(&mut self, t: u32) -> &mut Self {
        self.transports &= !(1 << t);
        self
    }
    pub fn has_transport(&self, t: u32) -> bool {
        t <= MAX_TRANSPORT && self.transports & (1 << t) != 0
    }
    pub fn transport_list(&self) -> Vec<u32> {
        (0..=MAX_TRANSPORT).filter(|t| self.transports & (1 << t) != 0).collect()
    }
    /// `hasSingleTransport`.
    pub fn has_single_transport(&self, t: u32) -> bool {
        self.transports == 1 << t
    }

    // ---- uids ----
    /// `setSingleUid`.
    pub fn set_single_uid(&mut self, uid: i32) -> &mut Self {
        self.uids = Some(vec![UidRange::single(uid)]);
        self
    }
    pub fn set_uids(&mut self, u: Option<Vec<UidRange>>) -> &mut Self {
        self.uids = u.map(|mut v| {
            v.sort();
            v.dedup();
            v
        });
        self
    }
    /// `appliesToUid`: `null` uids apply to everybody; the owner uid always counts.
    pub fn applies_to_uid(&self, uid: i32) -> bool {
        match &self.uids {
            None => true,
            Some(r) => r.iter().any(|x| x.contains(uid)),
        }
    }
    /// `appliesToUidRange` (NetworkCapabilities.java:2108).
    pub fn applies_to_uid_range(&self, required: &UidRange) -> bool {
        match &self.uids {
            None => true,
            Some(r) => r.iter().any(|x| x.contains_range(required)),
        }
    }
    /// `satisfiedByUids` (NetworkCapabilities.java:2091). `self` is the request.
    pub fn satisfied_by_uids(&self, nc: &NetworkCapabilities) -> bool {
        let (Some(req), Some(_)) = (&self.uids, &nc.uids) else {
            return true; // The network satisfies everything.
        };
        for r in req {
            if r.contains(nc.owner_uid) {
                return true;
            }
            if !nc.applies_to_uid_range(r) {
                return false;
            }
        }
        true
    }

    // ---- matching ----
    fn satisfied_by_net_caps(&self, nc: &NetworkCapabilities, only_immutable: bool) -> bool {
        let mut req = self.capabilities;
        let mut forb = self.forbidden;
        if only_immutable {
            req &= !MUTABLE_CAPABILITIES;
            forb &= !MUTABLE_CAPABILITIES;
        }
        (nc.capabilities & req) == req && (forb & nc.capabilities) == 0
    }
    fn satisfied_by_transports(&self, nc: &NetworkCapabilities) -> bool {
        self.transports == 0 || (self.transports & nc.transports) != 0
    }
    fn satisfied_by_bandwidth(&self, nc: &NetworkCapabilities) -> bool {
        !(self.link_up_bandwidth_kbps > nc.link_up_bandwidth_kbps
            || self.link_down_bandwidth_kbps > nc.link_down_bandwidth_kbps)
    }
    fn satisfied_by_specifier(&self, nc: &NetworkCapabilities) -> bool {
        match &self.network_specifier {
            None => true,
            Some(s) => {
                Some(s) == nc.network_specifier.as_ref()
                    || nc.network_specifier == Some(NetworkSpecifier::MatchAll)
            }
        }
    }
    fn satisfied_by_signal(&self, nc: &NetworkCapabilities) -> bool {
        self.signal_strength <= nc.signal_strength
    }
    fn satisfied_by_ssid(&self, nc: &NetworkCapabilities) -> bool {
        self.ssid.is_none() || self.ssid == nc.ssid
    }
    fn satisfied_by_requestor(&self, nc: &NetworkCapabilities) -> bool {
        if self.requestor_uid == INVALID_UID || nc.requestor_uid == INVALID_UID {
            return true;
        }
        if self.requestor_uid != nc.requestor_uid {
            return false;
        }
        match (&self.requestor_package_name, &nc.requestor_package_name) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }
    /// `satisfiedByMatchNonThreadLocalNetworks` (NetworkCapabilities.java:3013).
    fn satisfied_by_local(&self, nc: &NetworkCapabilities) -> bool {
        if !nc.has_capability(NET_CAPABILITY_LOCAL_NETWORK) {
            return true;
        }
        if self.match_non_thread_local_networks {
            return true;
        }
        nc.has_transport(TRANSPORT_THREAD)
    }
    fn satisfied_by_inner(&self, nc: &NetworkCapabilities, only_immutable: bool) -> bool {
        self.satisfied_by_net_caps(nc, only_immutable)
            && self.satisfied_by_transports(nc)
            && (only_immutable || self.satisfied_by_bandwidth(nc))
            && self.satisfied_by_specifier(nc)
            && (only_immutable || self.satisfied_by_signal(nc))
            && (only_immutable || self.satisfied_by_uids(nc))
            && (only_immutable || self.satisfied_by_ssid(nc))
            && (only_immutable || self.satisfied_by_requestor(nc))
            && self.satisfied_by_local(nc)
    }
    /// `satisfiedByNetworkCapabilities`: does a network with `nc` satisfy this request?
    pub fn satisfied_by_network_capabilities(&self, nc: &NetworkCapabilities) -> bool {
        self.satisfied_by_inner(nc, false)
    }
    /// `satisfiedByImmutableNetworkCapabilities`.
    pub fn satisfied_by_immutable_network_capabilities(&self, nc: &NetworkCapabilities) -> bool {
        self.satisfied_by_inner(nc, true)
    }
    /// `equalRequestableCapabilities`: same capabilities but for the non-requestable ones,
    /// same transports, same specifier.
    pub fn equal_requestable_capabilities(&self, o: &NetworkCapabilities) -> bool {
        (self.capabilities & !NON_REQUESTABLE_CAPABILITIES) == (o.capabilities & !NON_REQUESTABLE_CAPABILITIES)
            && (self.forbidden & !NON_REQUESTABLE_CAPABILITIES) == (o.forbidden & !NON_REQUESTABLE_CAPABILITIES)
            && self.transports == o.transports
            && self.network_specifier == o.network_specifier
    }
    /// `NetworkRequest.Builder.build` post-processing: `maybeMarkCapabilitiesRestricted` and
    /// `deduceNotVcnManagedCapability` (adds NOT_VCN_MANAGED when every requested capability is
    /// one a VCN supports).
    pub fn finish_request(&mut self, deduce_not_vcn_managed: bool) {
        self.maybe_mark_restricted();
        if deduce_not_vcn_managed && self.network_specifier.is_none() {
            if self.capability_list().iter().all(|c| VCN_SUPPORTED_CAPABILITIES.contains(c)) {
                self.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
            }
        }
    }
}

/// `NetworkCapabilitiesUtils.inferRestrictedCapability(long)`.
pub fn infer_restricted_capability(caps: u64) -> bool {
    if caps & FORCE_RESTRICTED_CAPABILITIES != 0 {
        return true;
    }
    if caps & UNRESTRICTED_CAPABILITIES != 0 {
        return false;
    }
    caps & RESTRICTED_CAPABILITIES != 0
}

/// `NetworkRequest.Type` (ordinal = what `requestNetwork(reqType)` carries on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestType {
    None = 0,
    Listen = 1,
    TrackDefault = 2,
    Request = 3,
    BackgroundRequest = 4,
    TrackSystemDefault = 5,
    ListenForBest = 6,
    Reservation = 7,
}

impl RequestType {
    pub fn from_ordinal(i: i32) -> Option<RequestType> {
        Some(match i {
            0 => RequestType::None,
            1 => RequestType::Listen,
            2 => RequestType::TrackDefault,
            3 => RequestType::Request,
            4 => RequestType::BackgroundRequest,
            5 => RequestType::TrackSystemDefault,
            6 => RequestType::ListenForBest,
            7 => RequestType::Reservation,
            _ => return None,
        })
    }
    /// The enum constant name the parcel carries (`type.name()`).
    pub fn name(&self) -> &'static str {
        match self {
            RequestType::None => "NONE",
            RequestType::Listen => "LISTEN",
            RequestType::TrackDefault => "TRACK_DEFAULT",
            RequestType::Request => "REQUEST",
            RequestType::BackgroundRequest => "BACKGROUND_REQUEST",
            RequestType::TrackSystemDefault => "TRACK_SYSTEM_DEFAULT",
            RequestType::ListenForBest => "LISTEN_FOR_BEST",
            RequestType::Reservation => "RESERVATION",
        }
    }
}

/// `android.net.NetworkRequest` (parcel: NetworkCapabilities, legacyType, requestId, type name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkRequest {
    pub network_capabilities: NetworkCapabilities,
    pub request_id: i32,
    pub legacy_type: i32,
    pub request_type: RequestType,
}

impl NetworkRequest {
    pub fn new(nc: NetworkCapabilities, legacy_type: i32, request_id: i32, t: RequestType) -> NetworkRequest {
        NetworkRequest { network_capabilities: nc, request_id, legacy_type, request_type: t }
    }
    pub fn is_listen(&self) -> bool {
        self.request_type == RequestType::Listen
    }
    pub fn is_listen_for_best(&self) -> bool {
        self.request_type == RequestType::ListenForBest
    }
    /// `isRequest`: REQUEST, BACKGROUND_REQUEST or RESERVATION.
    pub fn is_request(&self) -> bool {
        matches!(self.request_type, RequestType::Request | RequestType::BackgroundRequest | RequestType::Reservation)
    }
    pub fn is_background_request(&self) -> bool {
        self.request_type == RequestType::BackgroundRequest
    }
    pub fn can_be_satisfied_by(&self, nc: &NetworkCapabilities) -> bool {
        self.network_capabilities.satisfied_by_network_capabilities(nc)
    }
}

/// `NetworkRequest.Builder`.
#[derive(Debug, Clone)]
pub struct NetworkRequestBuilder {
    nc: NetworkCapabilities,
    deduce_not_vcn_managed: bool,
}

impl NetworkRequestBuilder {
    /// `new NetworkRequest.Builder()`: default capabilities and `setSingleUid(Process.myUid())`.
    pub fn new(my_uid: i32) -> Self {
        let mut nc = NetworkCapabilities::new();
        nc.set_single_uid(my_uid);
        NetworkRequestBuilder { nc, deduce_not_vcn_managed: true }
    }
    pub fn add_capability(mut self, c: u32) -> Self {
        self.nc.add_capability(c);
        if c == NET_CAPABILITY_NOT_VCN_MANAGED {
            self.deduce_not_vcn_managed = false;
        }
        self
    }
    pub fn remove_capability(mut self, c: u32) -> Self {
        self.nc.remove_capability(c);
        if c == NET_CAPABILITY_NOT_VCN_MANAGED {
            self.deduce_not_vcn_managed = false;
        }
        self
    }
    pub fn add_transport_type(mut self, t: u32) -> Self {
        self.nc.add_transport_type(t);
        self
    }
    pub fn clear_capabilities(mut self) -> Self {
        self.nc.clear_all();
        self.deduce_not_vcn_managed = false;
        self
    }
    pub fn set_network_specifier(mut self, s: &str) -> Self {
        self.nc.network_specifier = Some(NetworkSpecifier::Named(s.into()));
        self.deduce_not_vcn_managed = false;
        self
    }
    pub fn set_include_other_uid_networks(mut self, include: bool, my_uid: i32) -> Self {
        if include {
            self.nc.uids = None;
        } else {
            self.nc.set_single_uid(my_uid);
        }
        self
    }
    /// `build()`: legacy type NONE, request id UNSET, type NONE.
    pub fn build(self) -> NetworkRequest {
        let mut nc = self.nc;
        nc.finish_request(self.deduce_not_vcn_managed);
        NetworkRequest::new(nc, TYPE_NONE, REQUEST_ID_UNSET, RequestType::None)
    }
}
