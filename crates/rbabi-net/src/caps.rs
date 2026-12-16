//! `NetworkCapabilities` (NetworkCapabilities.java:2428 `writeToParcel`, :2452 CREATOR), `VpnTransportInfo`
//! (VpnTransportInfo.java `writeToParcel`), the two `NetworkSpecifier`s that exist in the checkout
//! (`StringNetworkSpecifier`, `MatchAllNetworkSpecifier`) and `NetworkRequest` (NetworkRequest.java `writeToParcel`).
//!
//! Wire order of `NetworkCapabilities`: long capabilities, long forbidden, long transports, int upKbps, int downKbps,
//! `writeParcelable(specifier)`, `writeParcelable(transportInfo)`, int signalStrength, `writeParcelableArraySet(uids)`
//! (int count / -1, each `writeParcelable(UidRange)`), int[] allowedUids, String ssid, boolean privateDnsBroken,
//! int[] administratorUids, int ownerUid, int requestorUid, String requestorPackageName, int[] subIds,
//! `writeTypedList(underlyingNetworks)`, int enterpriseId, int reservationId, boolean matchNonThreadLocalNetworks.

use rbabi_intent::NamedParcelable;
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};
use rbnet::caps as core;
use rbnet::consts::{ALL_VALID_CAPABILITIES, MAX_TRANSPORT};

use crate::net::{Network, UidRange};
use crate::util::*;

const ALL_VALID_TRANSPORTS: u64 = (1u64 << (MAX_TRANSPORT + 1)) - 1;

/// `android.net.StringNetworkSpecifier`: `writeString(specifier)`.
pub const STRING_SPECIFIER: &str = "android.net.StringNetworkSpecifier";
/// `android.net.MatchAllNetworkSpecifier`: nothing.
pub const MATCH_ALL_SPECIFIER: &str = "android.net.MatchAllNetworkSpecifier";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnTransportInfo(pub core::VpnTransportInfo);

impl Parcelable for VpnTransportInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.0.vpn_type);
        p.write_string16(self.0.session_id.as_deref());
        p.write_bool(self.0.bypassable);
        p.write_bool(self.0.long_lived_tcp_connections_expensive);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let vpn_type = p.read_i32()?;
        let session_id = p.read_string16()?;
        let bypassable = p.read_bool()?;
        let long_lived_tcp_connections_expensive = p.read_bool()?;
        Ok(VpnTransportInfo(core::VpnTransportInfo { vpn_type, session_id, bypassable, long_lived_tcp_connections_expensive }))
    }
}
impl NamedParcelable for VpnTransportInfo {
    const CLASS_NAME: &'static str = "android.net.VpnTransportInfo";
}

fn write_specifier(p: &mut Parcel, s: Option<&core::NetworkSpecifier>) {
    match s {
        None => p.write_string16(None),
        Some(core::NetworkSpecifier::Named(n)) => {
            p.write_string16(Some(STRING_SPECIFIER));
            p.write_string16(Some(n));
        }
        Some(core::NetworkSpecifier::MatchAll) => p.write_string16(Some(MATCH_ALL_SPECIFIER)),
    }
}

fn read_specifier(p: &mut Parcel) -> PResult<Option<core::NetworkSpecifier>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(c) if c == STRING_SPECIFIER => Ok(Some(core::NetworkSpecifier::Named(p.read_string16()?.unwrap_or_default()))),
        Some(c) if c == MATCH_ALL_SPECIFIER => Ok(Some(core::NetworkSpecifier::MatchAll)),
        // another specifier class: its data length is not known, the rest of the parcel cannot be parsed
        Some(_) => Err(BAD_VALUE),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCapabilities(pub core::NetworkCapabilities);

impl Parcelable for NetworkCapabilities {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let n = &self.0;
        p.write_i64((n.capabilities & ALL_VALID_CAPABILITIES) as i64);
        p.write_i64((n.forbidden & ALL_VALID_CAPABILITIES) as i64);
        p.write_i64((n.transports as u64 & ALL_VALID_TRANSPORTS) as i64);
        p.write_i32(n.link_up_bandwidth_kbps);
        p.write_i32(n.link_down_bandwidth_kbps);
        write_specifier(p, n.network_specifier.as_ref());
        write_parcelable(p, n.transport_info.clone().map(VpnTransportInfo).as_ref());
        p.write_i32(n.signal_strength);
        match &n.uids {
            None => p.write_i32(-1),
            Some(u) => {
                p.write_i32(u.len() as i32);
                for r in u {
                    write_parcelable(p, Some(&UidRange(*r)));
                }
            }
        }
        write_ints(p, &n.allowed_uids);
        p.write_string16(n.ssid.as_deref());
        p.write_bool(false); // privateDnsBroken
        write_ints(p, &n.administrator_uids);
        p.write_i32(n.owner_uid);
        p.write_i32(n.requestor_uid);
        p.write_string16(n.requestor_package_name.as_deref());
        write_ints(p, &[]); // subIds
        let un: Option<Vec<Network>> = n.underlying_networks.as_ref().map(|v| v.iter().map(|x| Network(*x)).collect());
        write_typed_seq(p, un.as_deref());
        p.write_i32(0); // enterpriseId
        p.write_i32(0); // reservationId
        p.write_bool(n.match_non_thread_local_networks);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut n = core::NetworkCapabilities::empty();
        n.capabilities = p.read_i64()? as u64 & ALL_VALID_CAPABILITIES;
        n.forbidden = p.read_i64()? as u64 & ALL_VALID_CAPABILITIES;
        n.transports = (p.read_i64()? as u64 & ALL_VALID_TRANSPORTS) as u32;
        n.link_up_bandwidth_kbps = p.read_i32()?;
        n.link_down_bandwidth_kbps = p.read_i32()?;
        n.network_specifier = read_specifier(p)?;
        n.transport_info = read_parcelable::<VpnTransportInfo>(p)?.map(|v| v.0);
        n.signal_strength = p.read_i32()?;
        let c = p.read_i32()?;
        if c >= 0 {
            if c as usize > p.data_avail() / 4 + 1 {
                return Err(BAD_VALUE);
            }
            let mut v = Vec::new();
            for _ in 0..c {
                v.push(read_parcelable::<UidRange>(p)?.ok_or(BAD_VALUE)?.0);
            }
            n.uids = Some(v);
        }
        n.allowed_uids = read_ints(p)?;
        n.ssid = p.read_string16()?;
        let _private_dns_broken = p.read_bool()?;
        n.administrator_uids = read_ints(p)?;
        n.owner_uid = p.read_i32()?;
        n.requestor_uid = p.read_i32()?;
        n.requestor_package_name = p.read_string16()?;
        let _sub_ids = p.read_i32_array()?.ok_or(UNEXPECTED_NULL)?;
        n.underlying_networks = read_typed_seq::<Network>(p)?.map(|v| v.into_iter().map(|x| x.0).collect());
        let _enterprise = p.read_i32()?;
        let _reservation = p.read_i32()?;
        n.match_non_thread_local_networks = p.read_bool()?;
        Ok(NetworkCapabilities(n))
    }
}
impl NamedParcelable for NetworkCapabilities {
    const CLASS_NAME: &'static str = "android.net.NetworkCapabilities";
}

/// `NetworkRequest.writeToParcel`: the capabilities written inline (no class name), `legacyType`, `requestId`,
/// `String type.name()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkRequest(pub core::NetworkRequest);

impl Parcelable for NetworkRequest {
    fn write_to_parcel(&self, p: &mut Parcel) {
        NetworkCapabilities(self.0.network_capabilities.clone()).write_to_parcel(p);
        p.write_i32(self.0.legacy_type);
        p.write_i32(self.0.request_id);
        p.write_string16(Some(self.0.request_type.name()));
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let nc = NetworkCapabilities::read_from_parcel(p)?.0;
        let legacy_type = p.read_i32()?;
        let request_id = p.read_i32()?;
        let t = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        let request_type = (0..8)
            .filter_map(core::RequestType::from_ordinal)
            .find(|r| r.name() == t)
            .ok_or(BAD_VALUE)?; // Type.valueOf: IllegalArgumentException
        Ok(NetworkRequest(core::NetworkRequest { network_capabilities: nc, request_id, legacy_type, request_type }))
    }
}
impl NamedParcelable for NetworkRequest {
    const CLASS_NAME: &'static str = "android.net.NetworkRequest";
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
    fn default_capabilities_golden() {
        // `new NetworkCapabilities()`: DEFAULT_CAPABILITIES, nothing else (see rbnet::caps tests)
        let n = core::NetworkCapabilities::new();
        let want = B::default()
            .l(n.capabilities as i64).l(0).l(0)
            .i(0).i(0) // bandwidth
            .s(None).s(None) // specifier, transport info
            .i(i32::MIN) // SIGNAL_STRENGTH_UNSPECIFIED
            .i(-1) // uids null
            .i(0) // allowed uids
            .s(None).i(0) // ssid, private dns broken
            .i(0) // administrator uids
            .i(-1).i(-1).s(None) // owner, requestor uid, requestor package (Process.INVALID_UID = -1)
            .i(0) // subIds
            .i(-1) // underlying networks null
            .i(0).i(0).i(0)
            .done();
        assert_eq!(bytes(&NetworkCapabilities(n.clone())), want);
        rt(NetworkCapabilities(n));
    }

    #[test]
    fn vpn_capabilities_roundtrip_and_uid_class_names() {
        let mut n = core::NetworkCapabilities::empty();
        n.add_capability(NET_CAPABILITY_INTERNET).add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
        n.add_transport_type(TRANSPORT_VPN).add_transport_type(TRANSPORT_ETHERNET);
        n.uids = Some(vec![rbnet::model::UidRange { start: 0, stop: 99999 }]);
        n.owner_uid = 10096;
        n.administrator_uids = vec![10096];
        n.transport_info = Some(core::VpnTransportInfo { vpn_type: 1, session_id: Some("WireGuard".into()), bypassable: false, long_lived_tcp_connections_expensive: false });
        n.network_specifier = Some(core::NetworkSpecifier::Named("eth0".into()));
        n.underlying_networks = Some(vec![rbnet::model::Network::new(100)]);
        let b = bytes(&NetworkCapabilities(n.clone()));
        let hay = |s: &str| b.windows(s.encode_utf16().count() * 2).any(|w| w == s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>().as_slice());
        assert!(hay("android.net.UidRange") && hay("android.net.VpnTransportInfo") && hay(STRING_SPECIFIER));
        rt(NetworkCapabilities(n));
    }

    #[test]
    fn capability_bits_are_masked_on_read() {
        let mut p = Parcel::new();
        let mut n = core::NetworkCapabilities::empty();
        n.capabilities = 1 << NET_CAPABILITY_INTERNET;
        NetworkCapabilities(n).write_to_parcel(&mut p);
        // flip a garbage bit above MAX_NET_CAPABILITY in the first long
        let mut d = p.data().to_vec();
        d[7] |= 0x80;
        let mut q = Parcel::from_bytes(d);
        let r = NetworkCapabilities::read_from_parcel(&mut q).unwrap().0;
        assert_eq!(r.capabilities, 1 << NET_CAPABILITY_INTERNET);
    }

    #[test]
    fn network_request_golden_and_roundtrip() {
        let nc = core::NetworkCapabilities::new();
        let r = core::NetworkRequest::new(nc.clone(), -1, 42, core::RequestType::Request);
        let mut want = bytes(&NetworkCapabilities(nc));
        want.extend(B::default().i(-1).i(42).s(Some("REQUEST")).done());
        assert_eq!(bytes(&NetworkRequest(r.clone())), want);
        rt(NetworkRequest(r));
        let mut bad = want.clone();
        let l = bad.len();
        bad[l - 8] = b'X'; // "REQUEST" -> "XEQUEST"
        assert!(NetworkRequest::read_from_parcel(&mut Parcel::from_bytes(bad)).is_err());
    }

    #[test]
    fn match_all_specifier_has_no_data() {
        let mut n = core::NetworkCapabilities::empty();
        n.network_specifier = Some(core::NetworkSpecifier::MatchAll);
        rt(NetworkCapabilities(n));
    }
}
