//! `NetworkState` (NetworkState.java `writeToParcel`), `NetworkStateSnapshot` (framework-t, `writeToParcel`),
//! `DhcpInfo` (DhcpInfo.java), `VpnConfig` (core/java/com/android/internal/net/VpnConfig.java `writeToParcel` /
//! `CREATOR`), `WifiInfo` (Wifi module `WifiInfo.java` `writeToParcel`) and the `android.os.Message` +
//! `Messenger` delivery of `ConnectivityService` callbacks.

use rbabi_intent::{Bundle, NamedParcelable, PendingIntent};
use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, PResult, Parcel, Parcelable, SpIBinder};
use rbnet::host::CallbackEvent;
use rbnet::{caps as core_caps, link as core_link, model as core_model, vpn as core_vpn};

use crate::caps::{NetworkCapabilities, NetworkRequest};
use crate::net::{LinkAddress, LinkProperties, Network, NetworkInfo, ProxyInfo, RouteInfo};
use crate::util::*;

// ---- NetworkState / NetworkStateSnapshot -----------------------------------------------------------------------

/// `android.net.NetworkState`: `writeParcelable` x4 (networkInfo, linkProperties, networkCapabilities, network),
/// `writeString(subscriberId)`, `writeInt(legacyNetworkType)`.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkState {
    pub network_info: Option<core_link::NetworkInfo>,
    pub link_properties: Option<core_link::LinkProperties>,
    pub network_capabilities: Option<core_caps::NetworkCapabilities>,
    pub network: Option<core_model::Network>,
    pub subscriber_id: Option<String>,
    pub legacy_network_type: i32,
}

impl Parcelable for NetworkState {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_parcelable(p, self.network_info.clone().map(NetworkInfo).as_ref());
        write_parcelable(p, self.link_properties.clone().map(LinkProperties).as_ref());
        write_parcelable(p, self.network_capabilities.clone().map(NetworkCapabilities).as_ref());
        write_parcelable(p, self.network.map(Network).as_ref());
        p.write_string16(self.subscriber_id.as_deref());
        p.write_i32(self.legacy_network_type);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(NetworkState {
            network_info: read_parcelable::<NetworkInfo>(p)?.map(|v| v.0),
            link_properties: read_parcelable::<LinkProperties>(p)?.map(|v| v.0),
            network_capabilities: read_parcelable::<NetworkCapabilities>(p)?.map(|v| v.0),
            network: read_parcelable::<Network>(p)?.map(|v| v.0),
            subscriber_id: p.read_string16()?,
            legacy_network_type: p.read_i32()?,
        })
    }
}
impl NamedParcelable for NetworkState {
    const CLASS_NAME: &'static str = "android.net.NetworkState";
}

/// `android.net.NetworkStateSnapshot`: `writeParcelable` x3 (network, networkCapabilities, linkProperties),
/// `writeString(subscriberId)`, `writeInt(legacyType)`.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkStateSnapshot {
    pub network: core_model::Network,
    pub network_capabilities: core_caps::NetworkCapabilities,
    pub link_properties: core_link::LinkProperties,
    pub subscriber_id: Option<String>,
    pub legacy_type: i32,
}

impl Parcelable for NetworkStateSnapshot {
    fn write_to_parcel(&self, p: &mut Parcel) {
        write_parcelable(p, Some(&Network(self.network)));
        write_parcelable(p, Some(&NetworkCapabilities(self.network_capabilities.clone())));
        write_parcelable(p, Some(&LinkProperties(self.link_properties.clone())));
        p.write_string16(self.subscriber_id.as_deref());
        p.write_i32(self.legacy_type);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(NetworkStateSnapshot {
            network: read_parcelable::<Network>(p)?.ok_or(UNEXPECTED_NULL)?.0,
            network_capabilities: read_parcelable::<NetworkCapabilities>(p)?.ok_or(UNEXPECTED_NULL)?.0,
            link_properties: read_parcelable::<LinkProperties>(p)?.ok_or(UNEXPECTED_NULL)?.0,
            subscriber_id: p.read_string16()?,
            legacy_type: p.read_i32()?,
        })
    }
}
impl NamedParcelable for NetworkStateSnapshot {
    const CLASS_NAME: &'static str = "android.net.NetworkStateSnapshot";
}

// ---- DhcpInfo -------------------------------------------------------------------------------------------------

/// `android.net.DhcpInfo`: seven ints (ipAddress, gateway, netmask, dns1, dns2, serverAddress, leaseDuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DhcpInfo {
    pub ip_address: i32,
    pub gateway: i32,
    pub netmask: i32,
    pub dns1: i32,
    pub dns2: i32,
    pub server_address: i32,
    pub lease_duration: i32,
}

impl Parcelable for DhcpInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        for v in [self.ip_address, self.gateway, self.netmask, self.dns1, self.dns2, self.server_address, self.lease_duration] {
            p.write_i32(v);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(DhcpInfo {
            ip_address: p.read_i32()?,
            gateway: p.read_i32()?,
            netmask: p.read_i32()?,
            dns1: p.read_i32()?,
            dns2: p.read_i32()?,
            server_address: p.read_i32()?,
            lease_duration: p.read_i32()?,
        })
    }
}
impl NamedParcelable for DhcpInfo {
    const CLASS_NAME: &'static str = "android.net.DhcpInfo";
}

// ---- VpnConfig ------------------------------------------------------------------------------------------------

/// `com.android.internal.net.VpnConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct VpnConfig(pub core_vpn::VpnConfig);

impl Parcelable for VpnConfig {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let c = &self.0;
        p.write_string16(Some(&c.user));
        p.write_string16(c.interfaze.as_deref());
        p.write_string16(c.session.as_deref());
        p.write_i32(c.mtu);
        let a: Vec<LinkAddress> = c.addresses.iter().map(|x| LinkAddress::new(*x)).collect();
        write_typed_seq(p, Some(&a));
        let r: Vec<RouteInfo> = c.routes.iter().cloned().map(RouteInfo).collect();
        write_typed_seq(p, Some(&r));
        write_string_list(p, c.dns_servers.as_deref());
        write_string_list(p, c.search_domains.as_deref());
        write_string_list(p, c.allowed_applications.as_deref());
        write_string_list(p, c.disallowed_applications.as_deref());
        p.write_string16(None); // configureIntent: a null Parcelable
        p.write_i64(c.start_time);
        for b in [c.legacy, c.blocking, c.allow_bypass, c.allow_ipv4, c.allow_ipv6, c.is_metered, c.requires_internet_validation, c.exclude_local_routes] {
            p.write_i32(b as i32);
        }
        let un: Option<Vec<Network>> = c.underlying_networks.as_ref().map(|v| v.iter().map(|n| Network(*n)).collect());
        write_typed_seq(p, un.as_deref());
        write_parcelable(p, c.proxy_info.clone().map(ProxyInfo).as_ref());
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut c = core_vpn::VpnConfig::new("");
        c.user = p.read_string16()?.unwrap_or_default();
        c.interfaze = p.read_string16()?;
        c.session = p.read_string16()?;
        c.mtu = p.read_i32()?;
        c.addresses = read_typed_seq::<LinkAddress>(p)?.unwrap_or_default().into_iter().map(|a| a.addr).collect();
        c.routes = read_typed_seq::<RouteInfo>(p)?.unwrap_or_default().into_iter().map(|r| r.0).collect();
        c.dns_servers = read_string_list(p)?;
        c.search_domains = read_string_list(p)?;
        c.allowed_applications = read_string_list(p)?;
        c.disallowed_applications = read_string_list(p)?;
        // configureIntent: `readParcelable(null, PendingIntent.class)`: class name, then the PendingIntent's one binder
        if let Some(cls) = p.read_string16()? {
            if cls != PendingIntent::CLASS_NAME {
                return Err(BAD_VALUE);
            }
            let _ = PendingIntent::read_from_parcel(p)?;
        }
        c.start_time = p.read_i64()?;
        c.legacy = p.read_i32()? != 0;
        c.blocking = p.read_i32()? != 0;
        c.allow_bypass = p.read_i32()? != 0;
        c.allow_ipv4 = p.read_i32()? != 0;
        c.allow_ipv6 = p.read_i32()? != 0;
        c.is_metered = p.read_i32()? != 0;
        c.requires_internet_validation = p.read_i32()? != 0;
        c.exclude_local_routes = p.read_i32()? != 0;
        c.underlying_networks = read_typed_seq::<Network>(p)?.map(|v| v.into_iter().map(|n| n.0).collect());
        c.proxy_info = read_parcelable::<ProxyInfo>(p)?.map(|x| x.0);
        Ok(VpnConfig(c))
    }
}
impl NamedParcelable for VpnConfig {
    const CLASS_NAME: &'static str = "com.android.internal.net.VpnConfig";
}

// ---- WifiInfo -------------------------------------------------------------------------------------------------

pub const UNKNOWN_SSID: &str = "<unknown ssid>";
pub const DEFAULT_MAC_ADDRESS: &str = "02:00:00:00:00:00";

/// `android.net.wifi.WifiInfo` (what `IWifiManager.getConnectionInfo` returns). Only `writeToParcel` is
/// implemented (apps never send one). Defaults are those of `new WifiInfo()`.
#[derive(Debug, Clone, PartialEq)]
pub struct WifiInfo {
    pub network_id: i32,
    pub rssi: i32,
    pub link_speed: i32,
    pub frequency: i32,
    /// IPv4 address bytes (the `InetAddress`), `None` = no address.
    pub ip_address: Option<[u8; 4]>,
    /// `WifiSsid` bytes; `None` makes `getSSID()` answer `<unknown ssid>`.
    pub ssid: Option<Vec<u8>>,
    pub bssid: Option<String>,
    pub mac_address: String,
    pub metered_hint: bool,
    /// `SupplicantState.name()`.
    pub supplicant_state: String,
}

impl WifiInfo {
    /// `new WifiInfo()`: nothing connected (`INVALID_RSSI` -127, no network id, speeds unknown).
    pub fn disconnected() -> WifiInfo {
        WifiInfo {
            network_id: -1,
            rssi: -127,
            link_speed: -1,
            frequency: -1,
            ip_address: None,
            ssid: None,
            bssid: None,
            mac_address: DEFAULT_MAC_ADDRESS.into(),
            metered_hint: false,
            supplicant_state: "UNINITIALIZED".into(),
        }
    }
}

impl Parcelable for WifiInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.network_id);
        p.write_i32(self.rssi);
        p.write_i32(self.link_speed);
        p.write_i32(0); // mTxLinkSpeed (not set by the constructor)
        p.write_i32(0); // mRxLinkSpeed
        p.write_i32(self.frequency);
        match self.ip_address {
            Some(a) => {
                p.write_i8(1);
                p.write_byte_array(Some(&a));
            }
            None => p.write_i8(0),
        }
        match &self.ssid {
            Some(s) => {
                p.write_i32(1);
                p.write_byte_array(Some(s)); // WifiSsid.writeToParcel
            }
            None => p.write_i32(0),
        }
        p.write_string16(self.bssid.as_deref());
        p.write_string16(Some(&self.mac_address));
        for b in [self.metered_hint, false, false, false, false, false] {
            // mMeteredHint, mEphemeral, mTrusted, mOemPaid, mOemPrivate, mCarrierMerged
            p.write_i32(b as i32);
        }
        p.write_i32(0); // score
        p.write_bool(true); // mIsUsable
        p.write_i64(0); // txSuccess
        p.write_f64(0.0);
        p.write_i64(0); // txRetries
        p.write_f64(0.0);
        p.write_i64(0); // txBad
        p.write_f64(0.0);
        p.write_i64(0); // rxSuccess
        p.write_f64(0.0);
        p.write_string16(Some(&self.supplicant_state)); // SupplicantState.writeToParcel: name()
        p.write_i32(0); // mOsuAp
        p.write_string16(None); // requesting package
        p.write_string16(None); // fqdn
        p.write_string16(None); // provider friendly name
        p.write_i32(0); // wifi standard (unknown)
        p.write_i32(0); // max supported tx link speed
        p.write_i32(0); // max supported rx link speed
        p.write_string16(None); // passpoint unique id
        p.write_i32(-1); // subscription id (INVALID_SUBSCRIPTION_ID)
        p.write_i32(-1); // writeTypedList(null information elements)
        p.write_i32(0); // mIsPrimary (isAtLeastS)
        p.write_i32(-1); // security type
        p.write_i32(0); // mRestricted
        p.write_string16(None); // network key
        p.write_string16(None); // writeParcelable(mApMldMacAddress = null)
        p.write_i32(-1); // mApMloLinkId (MloLink.INVALID_MLO_LINK_ID)
        p.write_i32(0); // writeTypedList(mAffiliatedMloLinks): empty
        p.write_bool(false); // mApTidToLinkMappingNegotiationSupported
        p.write_i32(0); // writeList(mVendorData): empty
    }
    fn read_from_parcel(_p: &mut Parcel) -> PResult<Self> {
        Err(INVALID_OPERATION)
    }
}
impl NamedParcelable for WifiInfo {
    const CLASS_NAME: &'static str = "android.net.wifi.WifiInfo";
}

// ---- android.os.Message and the callback delivery ---------------------------------------------------------------

/// `android.os.Message` as `Message.writeToParcel` writes it (no `obj`, no `replyTo`).
#[derive(Debug, Clone)]
pub struct Message {
    pub what: i32,
    pub arg1: i32,
    pub arg2: i32,
    pub when: i64,
    pub data: Option<Bundle>,
    pub sending_uid: i32,
    pub work_source_uid: i32,
}

impl Message {
    pub fn new(what: i32) -> Message {
        Message { what, arg1: 0, arg2: 0, when: 0, data: None, sending_uid: -1, work_source_uid: -1 }
    }
    /// `writeToParcel`: what, arg1, arg2, `0` (no obj), `when`, `writeBundle(data)`, null `Messenger`, sendingUid,
    /// workSourceUid. (Message.java `writeToParcel`.)
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.what);
        p.write_i32(self.arg1);
        p.write_i32(self.arg2);
        p.write_i32(0);
        p.write_i64(self.when);
        match &self.data {
            None => p.write_i32(-1),
            Some(b) => b.write_to_parcel(p),
        }
        p.write_strong_binder(None);
        p.write_i32(self.sending_uid);
        p.write_i32(self.work_source_uid);
    }
}

pub const IMESSENGER: &str = "android.os.IMessenger";

/// `IMessenger.send(Message)` (oneway, code 1, typed object).
pub fn send_message(messenger: &SpIBinder, m: &Message) -> std::result::Result<(), rbbinder::StatusT> {
    let mut d = Parcel::new();
    d.write_interface_token(IMESSENGER);
    d.write_i32(1);
    m.write_to_parcel(&mut d);
    messenger.transact(1, &d, FLAG_ONEWAY).map(|_| ())
}

/// The `Message` ConnectivityService sends for `event` to a callback registered with `request`
/// (`callCallbackForRequest`): `what` = CALLBACK_*, `arg1`, bundle keyed by simple class names:
/// `NetworkRequest`, `Network`, and per kind `NetworkCapabilities`, `LinkProperties`, `LocalNetworkInfo` (null).
pub fn callback_message(request: &core_caps::NetworkRequest, event: &CallbackEvent) -> std::result::Result<Message, rbabi_intent::AbiError> {
    let mut b = Bundle::new();
    b.put_parcelable("NetworkRequest", &NetworkRequest(request.clone()))?;
    if let Some(n) = event.network() {
        b.put_parcelable("Network", &Network(n))?;
    }
    match event {
        CallbackEvent::Available { caps, link_properties, .. } => {
            b.put_parcelable("NetworkCapabilities", &NetworkCapabilities(caps.clone()))?;
            b.put_parcelable("LinkProperties", &LinkProperties(link_properties.clone()))?;
            b.put_null("LocalNetworkInfo");
        }
        CallbackEvent::CapabilitiesChanged { caps, .. } => {
            b.put_parcelable("NetworkCapabilities", &NetworkCapabilities(caps.clone()))?;
        }
        CallbackEvent::LinkPropertiesChanged { link_properties, .. } => {
            b.put_parcelable("LinkProperties", &LinkProperties(link_properties.clone()))?;
        }
        _ => {}
    }
    let mut m = Message::new(event.code());
    m.arg1 = event.arg1();
    m.data = Some(b);
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::B;
    use rbnet::consts::*;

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
        assert_eq!(p.data_avail(), 0);
        assert_eq!(r, v);
    }

    #[test]
    fn network_state_golden() {
        let s = NetworkState {
            network_info: None,
            link_properties: None,
            network_capabilities: None,
            network: Some(core_model::Network::new(100)),
            subscriber_id: None,
            legacy_network_type: 9,
        };
        let want = B::default().s(None).s(None).s(None).s(Some("android.net.Network")).i(100).i(0).s(None).i(9).done();
        assert_eq!(bytes(&s), want);
        rt(s);
    }

    #[test]
    fn network_state_snapshot_roundtrip() {
        let h = rbnet::HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]);
        let mut nc = core_caps::NetworkCapabilities::new();
        nc.add_capability(NET_CAPABILITY_INTERNET).add_transport_type(TRANSPORT_ETHERNET);
        rt(NetworkStateSnapshot { network: core_model::Network::new(100), network_capabilities: nc, link_properties: h.link_properties, subscriber_id: None, legacy_type: 9 });
    }

    #[test]
    fn dhcp_info_golden() {
        let d = DhcpInfo { ip_address: 1, gateway: 2, netmask: 3, dns1: 4, dns2: 5, server_address: 6, lease_duration: 7 };
        assert_eq!(bytes(&d), B::default().i(1).i(2).i(3).i(4).i(5).i(6).i(7).done());
        rt(d);
    }

    #[test]
    fn vpn_config_golden_prefix_and_roundtrip() {
        let mut c = core_vpn::VpnConfig::new("com.example.vpn.Service");
        c.interfaze = Some("tun0".into());
        c.session = Some("Example".into());
        c.mtu = 1280;
        c.addresses.push("10.0.0.2/32".parse().unwrap());
        c.routes.push(core_model::RouteInfo::unicast(core_model::IpPrefix::default_v4(), None, Some("tun0")));
        c.dns_servers = Some(vec!["10.0.0.1".into()]);
        c.allowed_applications = Some(vec!["com.a".into(), "com.b".into()]);
        c.start_time = 12345;
        c.allow_ipv4 = true;
        c.underlying_networks = Some(vec![core_model::Network::new(100)]);
        c.proxy_info = Some(core_model::ProxyInfo::direct("p", 1, ""));
        let b = bytes(&VpnConfig(c.clone()));
        let head = B::default()
            .s(Some("com.example.vpn.Service")).s(Some("tun0")).s(Some("Example")).i(1280)
            .i(1).i(1).ba(Some(&[10, 0, 0, 2])).i(32).i(0).i(0).l(-1).l(-1) // typed list: count, marker, LinkAddress
            .done();
        assert_eq!(&b[..head.len()], &head[..]);
        rt(VpnConfig(c));
        let mut d = core_vpn::VpnConfig::new("x");
        d.dns_servers = None;
        rt(VpnConfig(d));
    }

    #[test]
    fn wifi_info_disconnected_layout() {
        let b = bytes(&WifiInfo::disconnected());
        let head = B::default()
            .i(-1).i(-127).i(-1).i(0).i(0).i(-1) // netId, rssi, linkSpeed, tx, rx, frequency
            .i(0) // no ip address (writeByte(0))
            .i(0) // no ssid
            .s(None).s(Some(DEFAULT_MAC_ADDRESS))
            .done();
        assert_eq!(&b[..head.len()], &head[..]);
        assert_eq!(b.len() % 4, 0);
    }

    #[test]
    fn callback_message_carries_the_bundle_keys_and_what() {
        use rbnet::host::CallbackEvent;
        let nc = core_caps::NetworkCapabilities::new();
        let req = core_caps::NetworkRequest::new(nc.clone(), -1, 3, core_caps::RequestType::Request);
        let h = rbnet::HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &[]);
        let m = callback_message(
            &req,
            &CallbackEvent::Available { network: core_model::Network::new(100), caps: nc, link_properties: h.link_properties, blocked: 0 },
        )
        .unwrap();
        assert_eq!(m.what, CALLBACK_AVAILABLE);
        let d = m.data.unwrap();
        for k in ["NetworkRequest", "Network", "NetworkCapabilities", "LinkProperties", "LocalNetworkInfo"] {
            assert!(d.contains_key(k), "{k}");
        }
        let n: Network = d.get_parcelable_as("Network").unwrap();
        assert_eq!(n.0.net_id, 100);
        let lost = callback_message(&req, &CallbackEvent::Lost { network: core_model::Network::new(100) }).unwrap();
        assert_eq!(lost.what, CALLBACK_LOST);
        assert_eq!(lost.data.unwrap().len(), 2);
        let un = callback_message(&req, &CallbackEvent::Unavailable).unwrap();
        assert_eq!(un.data.unwrap().len(), 1);
    }

    #[test]
    fn message_wire_layout() {
        let mut m = Message::new(1);
        m.arg1 = 7;
        let mut p = Parcel::new();
        m.write_to_parcel(&mut p);
        // what, arg1, arg2, obj flag, when (8), bundle null (-1), null binder (24 + 4 stability), uids
        assert_eq!(&p.data()[..16], &B::default().i(1).i(7).i(0).i(0).done()[..]);
        assert_eq!(&p.data()[16..28], &B::default().l(0).i(-1).done()[..]);
    }
}
