//! Request/capability matching tables, from NetworkCapabilities.java / NetworkRequest.java /
//! NetworkCapabilitiesUtils.java (Android 16 QPR2).

use rbnet::caps::*;
use rbnet::consts::*;
use rbnet::model::*;
use rbnet::score::*;

fn net(caps: &[u32], transports: &[u32]) -> NetworkCapabilities {
    let mut n = NetworkCapabilities::empty();
    for c in caps {
        n.add_capability(*c);
    }
    for t in transports {
        n.add_transport_type(*t);
    }
    n
}

fn req(caps: &[u32], transports: &[u32]) -> NetworkCapabilities {
    net(caps, transports)
}

#[test]
fn constants_have_the_android_numbers() {
    let table: [(u32, u32); 38] = [
        (NET_CAPABILITY_MMS, 0), (NET_CAPABILITY_SUPL, 1), (NET_CAPABILITY_DUN, 2), (NET_CAPABILITY_FOTA, 3),
        (NET_CAPABILITY_IMS, 4), (NET_CAPABILITY_CBS, 5), (NET_CAPABILITY_WIFI_P2P, 6), (NET_CAPABILITY_IA, 7),
        (NET_CAPABILITY_RCS, 8), (NET_CAPABILITY_XCAP, 9), (NET_CAPABILITY_EIMS, 10), (NET_CAPABILITY_NOT_METERED, 11),
        (NET_CAPABILITY_INTERNET, 12), (NET_CAPABILITY_NOT_RESTRICTED, 13), (NET_CAPABILITY_TRUSTED, 14),
        (NET_CAPABILITY_NOT_VPN, 15), (NET_CAPABILITY_VALIDATED, 16), (NET_CAPABILITY_CAPTIVE_PORTAL, 17),
        (NET_CAPABILITY_NOT_ROAMING, 18), (NET_CAPABILITY_FOREGROUND, 19), (NET_CAPABILITY_NOT_CONGESTED, 20),
        (NET_CAPABILITY_NOT_SUSPENDED, 21), (NET_CAPABILITY_OEM_PAID, 22), (NET_CAPABILITY_MCX, 23),
        (NET_CAPABILITY_PARTIAL_CONNECTIVITY, 24), (NET_CAPABILITY_TEMPORARILY_NOT_METERED, 25),
        (NET_CAPABILITY_OEM_PRIVATE, 26), (NET_CAPABILITY_VEHICLE_INTERNAL, 27), (NET_CAPABILITY_NOT_VCN_MANAGED, 28),
        (NET_CAPABILITY_ENTERPRISE, 29), (NET_CAPABILITY_VSIM, 30), (NET_CAPABILITY_BIP, 31), (NET_CAPABILITY_HEAD_UNIT, 32),
        (NET_CAPABILITY_MMTEL, 33), (NET_CAPABILITY_PRIORITIZE_LATENCY, 34), (NET_CAPABILITY_PRIORITIZE_BANDWIDTH, 35),
        (NET_CAPABILITY_LOCAL_NETWORK, 36), (NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED, 37),
    ];
    for (c, n) in table {
        assert_eq!(c, n);
    }
    assert_eq!(MAX_NET_CAPABILITY, 37);
    let t: [(u32, u32); 11] = [
        (TRANSPORT_CELLULAR, 0), (TRANSPORT_WIFI, 1), (TRANSPORT_BLUETOOTH, 2), (TRANSPORT_ETHERNET, 3), (TRANSPORT_VPN, 4),
        (TRANSPORT_WIFI_AWARE, 5), (TRANSPORT_LOWPAN, 6), (TRANSPORT_TEST, 7), (TRANSPORT_USB, 8), (TRANSPORT_THREAD, 9),
        (TRANSPORT_SATELLITE, 10),
    ];
    for (c, n) in t {
        assert_eq!(c, n);
    }
    assert_eq!(MAX_TRANSPORT, 10);
    assert_eq!(TYPE_VPN, 17);
    assert_eq!(TYPE_ETHERNET, 9);
    assert_eq!(CALLBACK_AVAILABLE, 2);
    assert_eq!(CALLBACK_BLK_CHANGED, 11);
}

#[test]
fn default_capabilities() {
    let n = NetworkCapabilities::new();
    assert_eq!(n.capability_list(), vec![NET_CAPABILITY_NOT_RESTRICTED, NET_CAPABILITY_TRUSTED, NET_CAPABILITY_NOT_VPN, NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED]);
    assert_eq!(n.transports, 0);
    assert_eq!(n.owner_uid, -1);
    assert!(n.uids.is_none());
}

#[test]
fn add_capability_ignores_invalid_and_clears_forbidden() {
    let mut n = NetworkCapabilities::empty();
    n.add_capability(99);
    assert_eq!(n.capabilities, 0);
    n.add_forbidden_capability(NET_CAPABILITY_VALIDATED);
    assert!(n.has_forbidden_capability(NET_CAPABILITY_VALIDATED));
    n.add_capability(NET_CAPABILITY_VALIDATED);
    assert!(!n.has_forbidden_capability(NET_CAPABILITY_VALIDATED));
    assert!(n.has_capability(NET_CAPABILITY_VALIDATED));
    // and the other way round
    n.add_forbidden_capability(NET_CAPABILITY_VALIDATED);
    assert!(!n.has_capability(NET_CAPABILITY_VALIDATED));
}

#[test]
fn required_capabilities_must_all_be_provided() {
    let n = net(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_METERED, NET_CAPABILITY_VALIDATED], &[TRANSPORT_WIFI]);
    assert!(req(&[NET_CAPABILITY_INTERNET], &[]).satisfied_by_network_capabilities(&n));
    assert!(req(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_METERED], &[]).satisfied_by_network_capabilities(&n));
    assert!(!req(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_ROAMING], &[]).satisfied_by_network_capabilities(&n));
    assert!(req(&[], &[]).satisfied_by_network_capabilities(&n), "an empty request matches everything");
}

#[test]
fn forbidden_capabilities_must_all_be_absent() {
    let n = net(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_METERED], &[TRANSPORT_WIFI]);
    let mut r = req(&[NET_CAPABILITY_INTERNET], &[]);
    r.add_forbidden_capability(NET_CAPABILITY_NOT_METERED);
    assert!(!r.satisfied_by_network_capabilities(&n));
    let mut r2 = req(&[NET_CAPABILITY_INTERNET], &[]);
    r2.add_forbidden_capability(NET_CAPABILITY_VALIDATED);
    assert!(r2.satisfied_by_network_capabilities(&n));
}

#[test]
fn transport_types_any_of_semantics() {
    let wifi = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    let both = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI, TRANSPORT_VPN]);
    assert!(req(&[], &[TRANSPORT_WIFI]).satisfied_by_network_capabilities(&wifi));
    assert!(!req(&[], &[TRANSPORT_ETHERNET]).satisfied_by_network_capabilities(&wifi));
    // a request with several transports is satisfied by any of them
    assert!(req(&[], &[TRANSPORT_ETHERNET, TRANSPORT_WIFI]).satisfied_by_network_capabilities(&wifi));
    assert!(req(&[], &[TRANSPORT_VPN]).satisfied_by_network_capabilities(&both));
    // no transport in the request matches any network
    assert!(req(&[], &[]).satisfied_by_network_capabilities(&wifi));
}

#[test]
fn has_single_transport_is_exact() {
    let both = net(&[], &[TRANSPORT_WIFI, TRANSPORT_VPN]);
    assert!(!both.has_single_transport(TRANSPORT_WIFI));
    assert!(net(&[], &[TRANSPORT_WIFI]).has_single_transport(TRANSPORT_WIFI));
}

#[test]
fn link_bandwidth_must_be_at_least_the_requested() {
    let mut n = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    n.link_down_bandwidth_kbps = 10_000;
    n.link_up_bandwidth_kbps = 2_000;
    let mut r = req(&[], &[]);
    r.link_down_bandwidth_kbps = 10_000;
    assert!(r.satisfied_by_network_capabilities(&n));
    r.link_down_bandwidth_kbps = 10_001;
    assert!(!r.satisfied_by_network_capabilities(&n));
    r.link_down_bandwidth_kbps = 1;
    r.link_up_bandwidth_kbps = 2_001;
    assert!(!r.satisfied_by_network_capabilities(&n));
}

#[test]
fn network_specifier_matching() {
    let mut n = net(&[], &[TRANSPORT_ETHERNET]);
    let mut r = req(&[], &[]);
    r.network_specifier = Some(NetworkSpecifier::Named("eth0".into()));
    assert!(!r.satisfied_by_network_capabilities(&n));
    n.network_specifier = Some(NetworkSpecifier::Named("eth1".into()));
    assert!(!r.satisfied_by_network_capabilities(&n));
    n.network_specifier = Some(NetworkSpecifier::Named("eth0".into()));
    assert!(r.satisfied_by_network_capabilities(&n));
    n.network_specifier = Some(NetworkSpecifier::MatchAll);
    assert!(r.satisfied_by_network_capabilities(&n), "MatchAllNetworkSpecifier matches any request specifier");
}

#[test]
fn signal_strength_and_ssid() {
    let mut n = net(&[], &[TRANSPORT_WIFI]);
    n.signal_strength = -60;
    n.ssid = Some("home".into());
    let mut r = req(&[], &[]);
    r.signal_strength = -70;
    assert!(r.satisfied_by_network_capabilities(&n));
    r.signal_strength = -50;
    assert!(!r.satisfied_by_network_capabilities(&n));
    let mut r = req(&[], &[]);
    r.ssid = Some("home".into());
    assert!(r.satisfied_by_network_capabilities(&n));
    r.ssid = Some("other".into());
    assert!(!r.satisfied_by_network_capabilities(&n));
    // unspecified strength never blocks a network that has none either
    assert!(req(&[], &[]).satisfied_by_network_capabilities(&net(&[], &[])));
}

#[test]
fn uids_satisfied_by_null_uids_or_range_containment() {
    let mut vpn = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_VPN]);
    vpn.owner_uid = 10_050;
    vpn.set_uids(Some(vec![UidRange { start: 10_100, stop: 10_199 }]));
    // request from uid 10_150: inside
    let mut r = req(&[], &[]);
    r.set_single_uid(10_150);
    assert!(r.satisfied_by_network_capabilities(&vpn));
    // from uid 10_300: outside
    r.set_single_uid(10_300);
    assert!(!r.satisfied_by_network_capabilities(&vpn));
    // but the owner always satisfies (its own VPN is visible to it)
    r.set_single_uid(10_050);
    assert!(r.satisfied_by_network_capabilities(&vpn));
    // request without uids (listening for everything) matches
    r.set_uids(None);
    assert!(r.satisfied_by_network_capabilities(&vpn));
    // a network with null uids satisfies any uid request
    let mut r2 = req(&[], &[]);
    r2.set_single_uid(4242);
    assert!(r2.satisfied_by_network_capabilities(&net(&[], &[])));
}

#[test]
fn uid_range_containment_requires_a_single_covering_range() {
    let mut n = net(&[], &[TRANSPORT_VPN]);
    n.set_uids(Some(vec![UidRange { start: 100, stop: 199 }, UidRange { start: 200, stop: 299 }]));
    assert!(n.applies_to_uid_range(&UidRange { start: 120, stop: 150 }));
    // spans two adjacent ranges: not covered by a single one (UidRange.containsRange)
    assert!(!n.applies_to_uid_range(&UidRange { start: 150, stop: 250 }));
    assert!(n.applies_to_uid(250));
    assert!(!n.applies_to_uid(300));
}

#[test]
fn immutable_matching_ignores_mutable_capabilities() {
    let n = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    let r = req(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_VALIDATED], &[]);
    assert!(!r.satisfied_by_network_capabilities(&n));
    assert!(r.satisfied_by_immutable_network_capabilities(&n), "VALIDATED is mutable: ignored");
    let r = req(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_MMS], &[]);
    assert!(!r.satisfied_by_immutable_network_capabilities(&n), "MMS is immutable");
}

#[test]
fn local_network_only_matches_when_requested_or_thread() {
    let local = net(&[NET_CAPABILITY_LOCAL_NETWORK], &[TRANSPORT_WIFI]);
    let r = req(&[], &[]);
    assert!(!r.satisfied_by_network_capabilities(&local), "a local network never satisfies an ordinary request");
    let mut r2 = req(&[], &[]);
    r2.match_non_thread_local_networks = true;
    assert!(r2.satisfied_by_network_capabilities(&local));
    let thread = net(&[NET_CAPABILITY_LOCAL_NETWORK], &[TRANSPORT_THREAD]);
    assert!(req(&[], &[]).satisfied_by_network_capabilities(&thread));
}

#[test]
fn requestor_uid_and_package() {
    let mut n = net(&[], &[]);
    n.requestor_uid = 10_001;
    n.requestor_package_name = Some("a.b".into());
    let mut r = req(&[], &[]);
    assert!(r.satisfied_by_network_capabilities(&n), "unset requestor matches");
    r.requestor_uid = 10_002;
    assert!(!r.satisfied_by_network_capabilities(&n));
    r.requestor_uid = 10_001;
    assert!(r.satisfied_by_network_capabilities(&n));
    r.requestor_package_name = Some("c.d".into());
    assert!(!r.satisfied_by_network_capabilities(&n));
}

#[test]
fn restricted_capability_inference() {
    // NetworkCapabilitiesUtils.inferRestrictedCapability
    let mut n = NetworkCapabilities::new();
    n.add_capability(NET_CAPABILITY_IMS);
    n.maybe_mark_restricted();
    assert!(!n.has_capability(NET_CAPABILITY_NOT_RESTRICTED));
    // INTERNET unrestricts again
    let mut n = NetworkCapabilities::new();
    n.add_capability(NET_CAPABILITY_IMS);
    n.add_capability(NET_CAPABILITY_INTERNET);
    n.maybe_mark_restricted();
    assert!(n.has_capability(NET_CAPABILITY_NOT_RESTRICTED));
    // ENTERPRISE/OEM_PAID/OEM_PRIVATE force restricted even with INTERNET
    assert!(infer_restricted_capability(cap_bit(NET_CAPABILITY_OEM_PAID) | cap_bit(NET_CAPABILITY_INTERNET)));
    assert!(!infer_restricted_capability(cap_bit(NET_CAPABILITY_NOT_METERED)));
    assert!(infer_restricted_capability(cap_bit(NET_CAPABILITY_DUN)));
    assert!(!infer_restricted_capability(cap_bit(NET_CAPABILITY_MMS) | cap_bit(NET_CAPABILITY_DUN)));
}

#[test]
fn requestable_capabilities() {
    // VALIDATED cannot be requested by apps? It is mutable and non-requestable (only CS sets it).
    let mut r = NetworkCapabilities::new();
    r.add_capability(NET_CAPABILITY_VALIDATED);
    assert_eq!(r.first_non_requestable_capability(), Some(NET_CAPABILITY_VALIDATED));
    // TRUSTED and NOT_VCN_MANAGED are "mutable but requestable"
    let mut r = NetworkCapabilities::new();
    r.add_capability(NET_CAPABILITY_NOT_VCN_MANAGED);
    assert_eq!(r.first_non_requestable_capability(), None);
    assert_eq!(NON_REQUESTABLE_CAPABILITIES & cap_bit(NET_CAPABILITY_TRUSTED), 0);
}

#[test]
fn equal_requestable_capabilities_ignores_non_requestable() {
    let a = net(&[NET_CAPABILITY_INTERNET, NET_CAPABILITY_VALIDATED], &[TRANSPORT_WIFI]);
    let b = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    assert!(a.equal_requestable_capabilities(&b));
    let c = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_ETHERNET]);
    assert!(!a.equal_requestable_capabilities(&c));
}

#[test]
fn request_builder_marks_restricted_and_deduces_not_vcn_managed() {
    // new Builder(): default caps + single uid; INTERNET only => NOT_VCN_MANAGED deduced
    let r = NetworkRequestBuilder::new(10_100).add_capability(NET_CAPABILITY_INTERNET).build();
    assert!(r.network_capabilities.has_capability(NET_CAPABILITY_NOT_VCN_MANAGED));
    assert_eq!(r.network_capabilities.uids, Some(vec![UidRange::single(10_100)]));
    assert_eq!(r.request_id, REQUEST_ID_UNSET);
    assert_eq!(r.request_type, RequestType::None);
    assert_eq!(r.legacy_type, TYPE_NONE);
    // an unusual capability (MMS) is not VCN supported => not deduced
    let r = NetworkRequestBuilder::new(10_100).add_capability(NET_CAPABILITY_MMS).build();
    assert!(!r.network_capabilities.has_capability(NET_CAPABILITY_NOT_VCN_MANAGED));
    // a restricted-only capability drops NOT_RESTRICTED
    let r = NetworkRequestBuilder::new(10_100).add_capability(NET_CAPABILITY_IMS).build();
    assert!(!r.network_capabilities.has_capability(NET_CAPABILITY_NOT_RESTRICTED));
    // setNetworkSpecifier stops the deduction
    let r = NetworkRequestBuilder::new(1).add_capability(NET_CAPABILITY_INTERNET).set_network_specifier("eth0").build();
    assert!(!r.network_capabilities.has_capability(NET_CAPABILITY_NOT_VCN_MANAGED));
    // setIncludeOtherUidNetworks(true) removes the uid restriction
    let r = NetworkRequestBuilder::new(7).set_include_other_uid_networks(true, 7).build();
    assert!(r.network_capabilities.uids.is_none());
}

#[test]
fn request_types_ordinals_and_predicates() {
    for (i, n) in ["NONE", "LISTEN", "TRACK_DEFAULT", "REQUEST", "BACKGROUND_REQUEST", "TRACK_SYSTEM_DEFAULT", "LISTEN_FOR_BEST", "RESERVATION"].iter().enumerate() {
        let t = RequestType::from_ordinal(i as i32).unwrap();
        assert_eq!(t.name(), *n);
        assert_eq!(t as i32, i as i32);
    }
    assert!(RequestType::from_ordinal(8).is_none());
    let mk = |t| NetworkRequest::new(NetworkCapabilities::new(), TYPE_NONE, 1, t);
    assert!(mk(RequestType::Request).is_request());
    assert!(mk(RequestType::BackgroundRequest).is_request());
    assert!(mk(RequestType::BackgroundRequest).is_background_request());
    assert!(!mk(RequestType::TrackDefault).is_request());
    assert!(mk(RequestType::Listen).is_listen());
    assert!(mk(RequestType::ListenForBest).is_listen_for_best());
}

// ---- ranking (NetworkRanker.getBestNetworkByPolicy) ----

fn cand<'a>(id: i32, s: &'a FullScore, c: &'a NetworkCapabilities) -> Rankable<'a> {
    Rankable { id, score: s, caps: c }
}

#[test]
fn ranker_prefers_validated_then_transport_then_incumbent() {
    let wifi = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    let eth = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_ETHERNET]);
    let cell = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_CELLULAR]);
    let validated = FullScore { is_validated: true, ..Default::default() };
    let unvalidated = FullScore::default();
    // validated wins over unvalidated whatever the transport
    assert_eq!(get_best_network(&[cand(1, &unvalidated, &eth), cand(2, &validated, &wifi)], None), Some(2));
    // all validated: ethernet > wifi > cellular
    assert_eq!(get_best_network(&[cand(1, &validated, &wifi), cand(2, &validated, &eth), cand(3, &validated, &cell)], None), Some(2));
    assert_eq!(get_best_network(&[cand(1, &validated, &cell), cand(2, &validated, &wifi)], None), Some(2));
    // two identical wifis: the current satisfier is kept
    assert_eq!(get_best_network(&[cand(1, &validated, &wifi), cand(2, &validated, &wifi)], Some(2)), Some(2));
    assert_eq!(get_best_network(&[cand(1, &validated, &wifi), cand(2, &validated, &wifi)], Some(1)), Some(1));
    assert_eq!(get_best_network(&[], None), None);
    assert_eq!(get_best_network(&[cand(7, &unvalidated, &wifi)], None), Some(7));
}

#[test]
fn ranker_vpn_beats_everything_and_destroyed_loses() {
    let wifi = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_WIFI]);
    let vpn = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_VPN, TRANSPORT_WIFI]);
    let s_wifi = FullScore { is_validated: true, ..Default::default() };
    let s_vpn = FullScore { is_validated: false, is_vpn: true, ..Default::default() };
    assert_eq!(get_best_network(&[cand(1, &s_wifi, &wifi), cand(2, &s_vpn, &vpn)], None), Some(2), "a connected VPN is used");
    // invincible beats VPN
    let s_inv = FullScore { is_invincible: true, ..Default::default() };
    assert_eq!(get_best_network(&[cand(1, &s_inv, &wifi), cand(2, &s_vpn, &vpn)], None), Some(1));
    // exiting loses; destroyed loses
    let s_exit = FullScore { is_validated: true, exiting: true, ..Default::default() };
    assert_eq!(get_best_network(&[cand(1, &s_exit, &wifi), cand(2, &s_wifi, &wifi)], Some(1)), Some(2));
    let s_dead = FullScore { is_validated: true, is_destroyed: true, ..Default::default() };
    assert_eq!(get_best_network(&[cand(1, &s_dead, &wifi), cand(2, &s_wifi, &wifi)], Some(1)), Some(2));
}

#[test]
fn ranker_primary_transport_prefers_default_subscription() {
    let cell = net(&[NET_CAPABILITY_INTERNET], &[TRANSPORT_CELLULAR]);
    let primary = FullScore { is_validated: true, transport_primary: true, ..Default::default() };
    let other = FullScore { is_validated: true, ..Default::default() };
    assert_eq!(get_best_network(&[cand(1, &other, &cell), cand(2, &primary, &cell)], Some(1)), Some(2));
}

#[test]
fn uid_range_helpers() {
    assert_eq!(UidRange::new(5, 4), None);
    assert_eq!(UidRange::new(-1, 4), None);
    assert_eq!(UidRange::for_user(0), UidRange { start: 0, stop: 99_999 });
    assert_eq!(UidRange::for_user(10), UidRange { start: 1_000_000, stop: 1_099_999 });
    assert_eq!(UidRange { start: 0, stop: 9 }.count(), 10);
    let m = normalize_ranges(vec![UidRange { start: 10, stop: 20 }, UidRange { start: 21, stop: 30 }, UidRange { start: 5, stop: 12 }, UidRange { start: 40, stop: 41 }]);
    assert_eq!(m, vec![UidRange { start: 5, stop: 30 }, UidRange { start: 40, stop: 41 }]);
    assert_eq!(UidRange::single(7).to_string(), "7-7");
}

#[test]
fn ip_model_parsing_and_masking() {
    let p: IpPrefix = "192.168.1.77/24".parse().unwrap();
    assert_eq!(p.to_string(), "192.168.1.0/24", "IpPrefix masks the host bits");
    assert!(p.contains("192.168.1.9".parse().unwrap()));
    assert!(!p.contains("192.168.2.9".parse().unwrap()));
    assert!(!p.contains("::1".parse().unwrap()));
    assert!("1.2.3.4/33".parse::<IpPrefix>().is_err());
    let a: LinkAddress = "10.0.0.2/32".parse().unwrap();
    assert_eq!(a.scope, RT_SCOPE_UNIVERSE);
    assert_eq!(LinkAddress::new("169.254.1.1".parse().unwrap(), 16).scope, RT_SCOPE_LINK);
    assert_eq!(LinkAddress::new("127.0.0.1".parse().unwrap(), 8).scope, RT_SCOPE_HOST);
    assert_eq!(LinkAddress::new("fe80::1".parse().unwrap(), 64).scope, RT_SCOPE_LINK);
    let r = RouteInfo::unicast(IpPrefix::default_v4(), Some("10.0.0.1".parse().unwrap()), Some("eth0"));
    assert!(r.is_default_route() && r.is_ipv4_default() && !r.is_ipv6_default() && r.has_gateway());
    let host = RouteInfo::unicast("10.0.0.5/32".parse().unwrap(), None, None);
    assert!(host.is_host_route());
    assert!(RouteInfo::unreachable(IpPrefix::default_v6()).route_type == RTN_UNREACHABLE);
}
