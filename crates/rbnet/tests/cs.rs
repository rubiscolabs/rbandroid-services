//! ConnectivityService scenarios (host networks, requests, callbacks, legacy views).
//! Behaviour reference: ConnectivityService.java (Android 16 QPR2), cited in the service.

use rbnet::caps::*;
use rbnet::consts::*;
use rbnet::cs::*;
use rbnet::host::*;
use rbnet::link::*;
use rbnet::model::*;
use rbnet::testing::*;

const APP: i32 = 10_123;
const APP2: i32 = 10_124;

fn world() -> (ConnectivityService, FakeHost) {
    let mut h = FakeHost::new();
    h.add_app("com.example.app", APP);
    h.add_app("com.example.two", APP2);
    // an app with no network permissions at all
    h.add_package("com.example.noperm", 10_200);
    (ConnectivityService::new(), h)
}

fn app() -> Caller {
    Caller::new(APP, 1234, "com.example.app")
}
fn app2() -> Caller {
    Caller::new(APP2, 1235, "com.example.two")
}

fn eth() -> HostNetwork {
    HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"])
}

fn wifi() -> HostNetwork {
    let mut w = HostNetwork::ethernet("wlan0", "wlan0", "10.1.1.5/24", "10.1.1.1", &["10.1.1.1"]);
    w.transport = TRANSPORT_WIFI;
    w.metered = true;
    w.ssid = Some("home".into());
    w
}

fn internet_caps() -> NetworkCapabilities {
    let mut n = NetworkCapabilities::new();
    n.add_capability(NET_CAPABILITY_INTERNET);
    n
}

fn reg_default(cs: &mut ConnectivityService, h: &FakeHost, c: &Caller, cb: u64) -> NetworkRequest {
    cs.request_network(h, c, INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(cb), 0, TYPE_NONE, 0, 0).unwrap()
}

fn reg_request(cs: &mut ConnectivityService, h: &FakeHost, c: &Caller, caps: NetworkCapabilities, cb: u64, timeout: i32) -> NetResult<NetworkRequest> {
    cs.request_network(h, c, INVALID_UID, caps, RequestType::Request as i32, CallbackId(cb), timeout, TYPE_NONE, 0, 0)
}

fn reg_listen(cs: &mut ConnectivityService, h: &FakeHost, c: &Caller, caps: NetworkCapabilities, cb: u64) -> NetworkRequest {
    cs.listen_for_network(h, c, caps, CallbackId(cb), 0, 0).unwrap()
}

#[test]
fn host_network_becomes_default_with_netd_setup() {
    let (mut cs, _h) = world();
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    let net_id = cs.default_net_id().expect("default network");
    assert_eq!(net_id, MIN_NET_ID);
    let ops: Vec<&NetdOp> = eff.iter().filter_map(|e| if let Effect::Netd(o) = e { Some(o) } else { None }).collect();
    assert_eq!(ops[0], &NetdOp::NetworkCreate { net_id, kind: NativeNetworkKind::Physical });
    assert!(ops.contains(&&NetdOp::NetworkAddInterface { net_id, interface: "eth0".into() }));
    assert!(ops.iter().any(|o| matches!(o, NetdOp::NetworkAddRoute { destination, next_hop: Some(_), .. } if destination.prefix_length() == 0)));
    assert!(ops.contains(&&NetdOp::SetResolverConfiguration { net_id, servers: vec!["192.168.240.1".parse().unwrap()], domains: vec![] }));
    assert!(ops.contains(&&NetdOp::NetworkSetDefault { net_id: Some(net_id) }));
    // create before set-default
    let ci = ops.iter().position(|o| matches!(o, NetdOp::NetworkCreate { .. })).unwrap();
    let di = ops.iter().position(|o| matches!(o, NetdOp::NetworkSetDefault { .. })).unwrap();
    assert!(ci < di);
}

#[test]
fn host_network_capabilities_are_what_apps_expect() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let n = cs.get_active_network(&h, &app()).unwrap().unwrap();
    let nc = cs.get_network_capabilities(&h, &app(), &n).unwrap().unwrap();
    for c in [NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_METERED, NET_CAPABILITY_VALIDATED, NET_CAPABILITY_NOT_VPN, NET_CAPABILITY_TRUSTED,
        NET_CAPABILITY_NOT_ROAMING, NET_CAPABILITY_NOT_SUSPENDED, NET_CAPABILITY_NOT_RESTRICTED, NET_CAPABILITY_FOREGROUND, NET_CAPABILITY_NOT_CONGESTED, NET_CAPABILITY_NOT_VCN_MANAGED] {
        assert!(nc.has_capability(c), "missing capability {c}");
    }
    assert!(!nc.has_capability(NET_CAPABILITY_CAPTIVE_PORTAL));
    assert!(nc.has_transport(TRANSPORT_ETHERNET));
    assert!(nc.has_single_transport(TRANSPORT_ETHERNET));
    assert_eq!(nc.link_down_bandwidth_kbps, 1_000_000);
}

#[test]
fn metered_host_network_lacks_not_metered() {
    let (mut cs, h) = world();
    cs.host_network_changed(wifi());
    assert!(cs.is_active_network_metered(&h, &app()).unwrap());
    let n = cs.get_active_network(&h, &app()).unwrap().unwrap();
    let nc = cs.get_network_capabilities(&h, &app(), &n).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_NOT_METERED));
    assert!(nc.has_transport(TRANSPORT_WIFI));
}

#[test]
fn no_network_means_metered_and_no_active_network() {
    let (cs, h) = world();
    assert_eq!(cs.get_active_network(&h, &app()).unwrap(), None);
    assert!(cs.is_active_network_metered(&h, &app()).unwrap(), "no network = metered");
    assert_eq!(cs.get_active_network_info(&h, &app()).unwrap(), None);
    assert!(!cs.is_default_network_active());
    assert_eq!(cs.get_all_networks(&h, &app()).unwrap(), vec![]);
}

#[test]
fn access_network_state_is_enforced() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let noperm = Caller::new(10_200, 9, "com.example.noperm");
    let e = cs.get_active_network(&h, &noperm).unwrap_err();
    assert!(matches!(e, NetError::Security(_)));
    assert_eq!(e.exception_code(), -1);
    assert!(e.message().contains("ACCESS_NETWORK_STATE"));
    assert!(cs.get_all_networks(&h, &noperm).is_err());
    assert!(cs.is_active_network_metered(&h, &noperm).is_err());
    assert!(cs.get_active_network_info(&h, &noperm).is_err());
    assert!(cs.is_network_supported(&h, &noperm, TYPE_WIFI).is_err());
    // NETWORK_STACK-only calls
    assert!(cs.get_active_network_for_uid(&h, &app(), APP, false).is_err());
    assert!(cs.get_all_network_state(&h, &app()).is_err());
    // system uid has everything
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    assert!(cs.get_active_network_for_uid(&h, &sys, APP, false).unwrap().is_some());
    assert_eq!(cs.get_all_network_state(&h, &sys).unwrap().len(), 1);
}

#[test]
fn default_callback_before_network_waits_then_available() {
    let (mut cs, h) = world();
    let r = reg_default(&mut cs, &h, &app(), 1);
    assert_eq!(r.request_type, RequestType::TrackDefault);
    assert!(cs.take_effects().is_empty(), "no network yet, no callback");
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Available(100)"]);
    // the Available carries caps, link properties and the blocked state in one message
    let (_, ev) = callbacks(&eff).remove(0);
    match ev {
        CallbackEvent::Available { network, caps, link_properties, blocked } => {
            assert_eq!(network.net_id, 100);
            assert!(caps.has_capability(NET_CAPABILITY_VALIDATED));
            assert_eq!(link_properties.interface_name.as_deref(), Some("eth0"));
            assert_eq!(blocked, BLOCKED_REASON_NONE);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn default_callback_after_network_is_immediate() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    reg_default(&mut cs, &h, &app(), 7);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(7)), vec!["Available(100)"]);
}

#[test]
fn default_callback_request_is_restricted_to_the_callers_uid() {
    let (mut cs, h) = world();
    let r = reg_default(&mut cs, &h, &app(), 1);
    assert_eq!(r.network_capabilities.uids, Some(vec![UidRange::single(APP)]));
    assert!(!r.network_capabilities.has_capability(NET_CAPABILITY_NOT_VPN), "TRACK_DEFAULT removes NOT_VPN so a VPN can satisfy it");
    assert_eq!(r.network_capabilities.requestor_uid, APP);
    assert_eq!(r.network_capabilities.requestor_package_name.as_deref(), Some("com.example.app"));
}

#[test]
fn request_network_internet_gets_available() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    let r = reg_request(&mut cs, &h, &app(), internet_caps(), 3, 0).unwrap();
    assert_eq!(r.request_type, RequestType::Request);
    assert!(r.request_id >= FIRST_REQUEST_ID);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(3)), vec!["Available(100)"]);
}

#[test]
fn request_network_for_missing_transport_times_out_with_unavailable() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    let mut caps = internet_caps();
    caps.add_transport_type(TRANSPORT_CELLULAR);
    cs.tick(1_000);
    reg_request(&mut cs, &h, &app(), caps, 4, 5_000).unwrap();
    assert!(cs.take_effects().is_empty());
    cs.tick(5_999);
    assert!(cs.take_effects().is_empty());
    cs.tick(6_000);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(4)), vec!["Unavailable"]);
    // the request is gone: no second callback
    cs.tick(60_000);
    assert!(cs.take_effects().is_empty());
}

#[test]
fn satisfied_request_does_not_time_out() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    reg_request(&mut cs, &h, &app(), internet_caps(), 4, 5_000).unwrap();
    cs.take_effects();
    cs.tick(100_000);
    assert!(cs.take_effects().is_empty());
}

#[test]
fn request_for_wifi_is_satisfied_when_wifi_comes() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    let mut caps = internet_caps();
    caps.add_transport_type(TRANSPORT_WIFI);
    reg_request(&mut cs, &h, &app(), caps, 5, 0).unwrap();
    assert!(cs.take_effects().is_empty());
    cs.host_network_changed(wifi());
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(5)), vec!["Available(101)"]);
}

#[test]
fn negative_timeout_and_bad_type_are_illegal_arguments() {
    let (mut cs, h) = world();
    let e = reg_request(&mut cs, &h, &app(), internet_caps(), 1, -1).unwrap_err();
    assert!(matches!(e, NetError::IllegalArgument(_)));
    assert_eq!(e.exception_code(), -3);
    let e = cs.request_network(&h, &app(), INVALID_UID, internet_caps(), 99, CallbackId(2), 0, TYPE_NONE, 0, 0).unwrap_err();
    assert!(matches!(e, NetError::IllegalArgument(m) if m.contains("Unsupported request type")));
    // LISTEN is not a valid requestNetwork type
    let e = cs.request_network(&h, &app(), INVALID_UID, internet_caps(), RequestType::Listen as i32, CallbackId(2), 0, TYPE_NONE, 0, 0).unwrap_err();
    assert!(matches!(e, NetError::IllegalArgument(_)));
}

#[test]
fn non_requestable_capability_is_rejected() {
    let (mut cs, h) = world();
    let mut caps = internet_caps();
    caps.add_capability(NET_CAPABILITY_VALIDATED);
    let e = reg_request(&mut cs, &h, &app(), caps, 1, 0).unwrap_err();
    assert!(matches!(e, NetError::IllegalArgument(m) if m.contains("Cannot request network")));
}

#[test]
fn change_network_state_is_needed_to_request() {
    let (mut cs, mut h) = world();
    h.grants.remove(&(APP, PERM_CHANGE_NETWORK_STATE.to_string()));
    let e = reg_request(&mut cs, &h, &app(), internet_caps(), 1, 0).unwrap_err();
    assert!(matches!(e, NetError::Security(m) if m.contains("CHANGE_NETWORK_STATE")));
    // WRITE_SETTINGS is an acceptable substitute
    h.grant(APP, PERM_WRITE_SETTINGS);
    assert!(reg_request(&mut cs, &h, &app(), internet_caps(), 1, 0).is_ok());
}

#[test]
fn restricted_networks_need_the_restricted_permission() {
    let (mut cs, mut h) = world();
    let mut caps = NetworkCapabilities::new();
    caps.add_capability(NET_CAPABILITY_IMS);
    caps.maybe_mark_restricted();
    assert!(reg_request(&mut cs, &h, &app(), caps.clone(), 1, 0).is_err());
    h.grant(APP, PERM_CONNECTIVITY_USE_RESTRICTED_NETWORKS);
    assert!(reg_request(&mut cs, &h, &app(), caps, 1, 0).is_ok());
}

#[test]
fn legacy_type_requires_network_stack() {
    let (mut cs, mut h) = world();
    let e = cs.request_network(&h, &app(), INVALID_UID, internet_caps(), RequestType::Request as i32, CallbackId(1), 0, TYPE_MOBILE_MMS, 0, 0).unwrap_err();
    assert!(matches!(e, NetError::Security(m) if m.contains("legacy type")));
    h.grant(APP, PERM_NETWORK_STACK);
    assert!(cs.request_network(&h, &app(), INVALID_UID, internet_caps(), RequestType::Request as i32, CallbackId(1), 0, TYPE_MOBILE_MMS, 0, 0).is_ok());
}

#[test]
fn as_uid_needs_settings_permission() {
    let (mut cs, h) = world();
    let e = cs.request_network(&h, &app(), 10_999, internet_caps(), RequestType::Request as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap_err();
    assert!(matches!(e, NetError::Security(_)));
}

#[test]
fn listen_gets_available_lost_and_caps_updates() {
    let (mut cs, h) = world();
    let r = reg_listen(&mut cs, &h, &app(), internet_caps(), 9);
    assert_eq!(r.request_type, RequestType::Listen);
    assert!(r.network_capabilities.has_capability(NET_CAPABILITY_FOREGROUND), "unprivileged listeners only see foreground networks");
    assert!(cs.take_effects().is_empty());
    cs.host_network_changed(eth());
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(9)), vec!["Available(100)"]);
    // link properties change
    let mut e = eth();
    e.link_properties.add_dns_server("1.1.1.1".parse().unwrap());
    cs.host_network_changed(e);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(9)), vec!["LpChanged(100)"]);
    // metered flips: capabilities changed
    let mut e = eth();
    e.link_properties.add_dns_server("1.1.1.1".parse().unwrap());
    e.metered = true;
    cs.host_network_changed(e);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(9)), vec!["CapsChanged(100)"]);
    cs.host_network_removed("eth0");
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(9)), vec!["Lost(100)"]);
}

#[test]
fn unchanged_host_update_produces_no_callbacks() {
    let (mut cs, h) = world();
    reg_listen(&mut cs, &h, &app(), internet_caps(), 9);
    cs.host_network_changed(eth());
    cs.take_effects();
    cs.host_network_changed(eth());
    assert!(cs.take_effects().is_empty());
}

#[test]
fn listen_for_validated_sees_the_network_only_once_validated() {
    let (mut cs, h) = world();
    let mut caps = internet_caps();
    caps.add_capability(NET_CAPABILITY_VALIDATED);
    // VALIDATED cannot be *requested* but can be listened for
    reg_listen(&mut cs, &h, &app(), caps, 11);
    let mut e = eth();
    e.validated = false;
    cs.host_network_changed(e.clone());
    assert!(cs.take_effects().iter().all(|x| !matches!(x, Effect::Callback { callback: CallbackId(11), .. })));
    cs.host_network_validated("eth0", true);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(11)), vec!["Available(100)"]);
    // and loses it again when validation fails
    cs.host_network_validated("eth0", false);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(11)), vec!["Lost(100)"]);
}

#[test]
fn unvalidated_host_network_is_still_the_default() {
    let (mut cs, h) = world();
    let mut e = eth();
    e.validated = false;
    cs.host_network_changed(e);
    let n = cs.get_active_network(&h, &app()).unwrap().unwrap();
    let nc = cs.get_network_capabilities(&h, &app(), &n).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_VALIDATED));
}

#[test]
fn default_switches_to_ethernet_when_it_appears_and_back_when_it_goes() {
    let (mut cs, h) = world();
    reg_default(&mut cs, &h, &app(), 1);
    cs.host_network_changed(wifi());
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(1)), vec!["Available(100)"]);
    assert_eq!(cs.default_net_id(), Some(100));
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Available(101)"], "a default switch is one onAvailable for the new network");
    assert_eq!(cs.default_net_id(), Some(101));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkSetDefault { net_id: Some(101) })));
    // ethernet unplugged: Lost(eth) then Available(wifi)
    cs.host_network_removed("eth0");
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Lost(101)", "Available(100)"]);
    assert_eq!(cs.default_net_id(), Some(100));
}

#[test]
fn losing_the_only_network_clears_the_default() {
    let (mut cs, h) = world();
    reg_default(&mut cs, &h, &app(), 1);
    cs.host_network_changed(eth());
    cs.take_effects();
    cs.host_network_removed("eth0");
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Lost(100)"]);
    assert_eq!(cs.default_net_id(), None);
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkSetDefault { net_id: None })));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkDestroy { net_id: 100 })));
    assert_eq!(cs.get_active_network(&h, &app()).unwrap(), None);
}

#[test]
fn release_stops_callbacks_and_removes_the_request() {
    let (mut cs, h) = world();
    let before = cs.request_count();
    let r = reg_listen(&mut cs, &h, &app(), internet_caps(), 2);
    assert_eq!(cs.request_count(), before + 1);
    cs.release_network_request(APP, &r);
    assert_eq!(cs.request_count(), before);
    cs.host_network_changed(eth());
    assert!(cs.take_effects().iter().all(|e| !matches!(e, Effect::Callback { .. })));
}

#[test]
fn another_uid_cannot_release_my_request() {
    let (mut cs, h) = world();
    let r = reg_listen(&mut cs, &h, &app(), internet_caps(), 2);
    cs.release_network_request(APP2, &r);
    cs.host_network_changed(eth());
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(2)), vec!["Available(100)"]);
}

#[test]
fn the_default_request_cannot_be_released() {
    let (mut cs, _h) = world();
    let d = cs.get_default_request();
    cs.release_network_request(SYSTEM_UID, &d);
    cs.host_network_changed(eth());
    assert_eq!(cs.default_net_id(), Some(100));
}

#[test]
fn binder_death_releases_every_request_of_the_callback() {
    let (mut cs, h) = world();
    reg_listen(&mut cs, &h, &app(), internet_caps(), 33);
    reg_listen(&mut cs, &h, &app(), NetworkCapabilities::new(), 33);
    reg_listen(&mut cs, &h, &app(), NetworkCapabilities::new(), 34);
    cs.release_callback(CallbackId(33));
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    assert!(cb_names(&eff, CallbackId(33)).is_empty());
    assert_eq!(cb_names(&eff, CallbackId(34)).len(), 1);
}

#[test]
fn per_uid_request_limit() {
    let (mut cs, h) = world();
    for i in 0..MAX_NETWORK_REQUESTS_PER_UID {
        cs.listen_for_network(&h, &app(), internet_caps(), CallbackId(1000 + i as u64), 0, 0).unwrap();
    }
    let e = cs.listen_for_network(&h, &app(), internet_caps(), CallbackId(5), 0, 0).unwrap_err();
    assert_eq!(e, NetError::ServiceSpecific(ERROR_TOO_MANY_REQUESTS));
    assert_eq!(e.exception_code(), -8);
    // another uid is not affected
    assert!(cs.listen_for_network(&h, &app2(), internet_caps(), CallbackId(6), 0, 0).is_ok());
}

#[test]
fn declared_methods_filter_callbacks() {
    let (mut cs, h) = world();
    // only onLost and onCapabilitiesChanged are overridden by this callback
    let declared = (1 << CALLBACK_LOST) | (1 << CALLBACK_CAP_CHANGED);
    cs.listen_for_network(&h, &app(), internet_caps(), CallbackId(8), 0, declared).unwrap();
    cs.host_network_changed(eth());
    assert!(cb_names(&cs.take_effects(), CallbackId(8)).is_empty(), "onAvailable not overridden");
    let mut e = eth();
    e.metered = true;
    cs.host_network_changed(e);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(8)), vec!["CapsChanged(100)"]);
    cs.host_network_removed("eth0");
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(8)), vec!["Lost(100)"]);
}

#[test]
fn two_listeners_get_callbacks_in_registration_order() {
    let (mut cs, h) = world();
    reg_listen(&mut cs, &h, &app(), internet_caps(), 1);
    reg_listen(&mut cs, &h, &app2(), internet_caps(), 2);
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    let order: Vec<u64> = callbacks(&eff).iter().map(|(c, _)| c.0).collect();
    assert_eq!(order, vec![1, 2]);
}

#[test]
fn begin_network_teardown_sends_losing_then_lost() {
    let (mut cs, h) = world();
    cs.tick(10_000);
    reg_listen(&mut cs, &h, &app(), internet_caps(), 1);
    cs.host_network_changed(wifi());
    cs.take_effects();
    cs.begin_network_teardown("wlan0", 30_000);
    let eff = cs.take_effects();
    let (_, ev) = callbacks(&eff).remove(0);
    assert_eq!(ev, CallbackEvent::Losing { network: Network::new(100), max_ms_to_live: 30_000 });
    assert_eq!(ev.code(), CALLBACK_LOSING);
    assert_eq!(ev.arg1(), 30_000);
    cs.tick(39_999);
    assert!(cs.take_effects().is_empty());
    cs.tick(40_000);
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(1)), vec!["Lost(100)"]);
    assert_eq!(cs.default_net_id(), None);
}

#[test]
fn legacy_network_info_for_ethernet() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let i = cs.get_active_network_info(&h, &app()).unwrap().unwrap();
    assert_eq!(i.network_type, TYPE_ETHERNET);
    assert_eq!(i.type_name, "ETHERNET");
    assert!(i.is_connected());
    assert_eq!(i.detailed_state, DetailedState::Connected);
    assert!(i.is_available);
    let by_type = cs.get_network_info(&h, &app(), TYPE_ETHERNET).unwrap().unwrap();
    assert_eq!(by_type.state, State::Connected);
    // other supported types are reported disconnected, not null
    let mobile = cs.get_network_info(&h, &app(), TYPE_MOBILE).unwrap().unwrap();
    assert_eq!(mobile.state, State::Disconnected);
    assert_eq!(mobile.detailed_state, DetailedState::Disconnected);
    assert!(mobile.is_available);
    // unsupported ones are null
    assert_eq!(cs.get_network_info(&h, &app(), TYPE_BLUETOOTH).unwrap(), None);
    assert_eq!(cs.get_network_info(&h, &app(), TYPE_WIMAX).unwrap(), None);
    assert!(cs.is_network_supported(&h, &app(), TYPE_WIFI).unwrap());
    assert!(!cs.is_network_supported(&h, &app(), TYPE_WIMAX).unwrap());
    assert_eq!(cs.get_network_for_type(TYPE_ETHERNET), Some(Network::new(100)));
    assert_eq!(cs.get_network_for_type(TYPE_WIFI), None);
}

#[test]
fn get_all_network_info_lists_supported_types() {
    let (mut cs, h) = world();
    cs.host_network_changed(wifi());
    let all = cs.get_all_network_info(&h, &app()).unwrap();
    let types: Vec<i32> = all.iter().map(|i| i.network_type).collect();
    assert_eq!(types, vec![TYPE_MOBILE, TYPE_WIFI, TYPE_ETHERNET, TYPE_VPN]);
    assert!(all.iter().find(|i| i.network_type == TYPE_WIFI).unwrap().is_connected());
    assert!(!all.iter().find(|i| i.network_type == TYPE_ETHERNET).unwrap().is_connected());
}

#[test]
fn legacy_info_is_blocked_when_the_uid_is_blocked() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.set_uid_blocked_reasons(APP, BLOCKED_REASON_BATTERY_SAVER);
    let i = cs.get_active_network_info(&h, &app()).unwrap().unwrap();
    assert_eq!(i.detailed_state, DetailedState::Blocked);
    assert_eq!(i.state, State::Disconnected);
    // other uids are fine, and getActiveNetwork hides the network of a blocked uid
    assert!(cs.get_active_network_info(&h, &app2()).unwrap().unwrap().is_connected());
    assert_eq!(cs.get_active_network(&h, &app()).unwrap(), None);
    // NETWORK_STACK callers can ignore the block
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    assert!(cs.get_active_network_for_uid(&h, &sys, APP, true).unwrap().is_some());
    assert!(cs.get_active_network_for_uid(&h, &sys, APP, false).unwrap().is_none());
}

#[test]
fn metered_only_block_reasons_do_not_block_unmetered_networks() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth()); // unmetered
    cs.set_uid_blocked_reasons(APP, BLOCKED_METERED_REASON_DATA_SAVER);
    assert!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().is_connected());
    // but a metered network is blocked
    cs.host_network_removed("eth0");
    cs.host_network_changed(wifi());
    let i = cs.get_active_network_info(&h, &app()).unwrap().unwrap();
    assert_eq!(i.detailed_state, DetailedState::Blocked);
}

#[test]
fn blocked_status_callbacks() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    reg_default(&mut cs, &h, &app(), 1);
    reg_default(&mut cs, &h, &app2(), 2);
    cs.take_effects();
    cs.set_uid_blocked_reasons(APP, BLOCKED_REASON_DOZE);
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Blocked(100)"], "only the blocked uid's callbacks");
    assert!(cb_names(&eff, CallbackId(2)).is_empty());
    let ev = callbacks(&eff).remove(0).1;
    assert_eq!(ev.arg1(), BLOCKED_REASON_DOZE);
    assert_eq!(ev.code(), CALLBACK_BLK_CHANGED);
    // same reasons again: nothing
    cs.set_uid_blocked_reasons(APP, BLOCKED_REASON_DOZE);
    assert!(cs.take_effects().is_empty());
    // unblocked
    cs.set_uid_blocked_reasons(APP, BLOCKED_REASON_NONE);
    assert_eq!(callbacks(&cs.take_effects()).remove(0).1.arg1(), 0);
}

#[test]
fn available_reports_the_blocked_state_at_registration() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.set_uid_blocked_reasons(APP, BLOCKED_REASON_APP_STANDBY);
    cs.take_effects();
    reg_default(&mut cs, &h, &app(), 1);
    let eff = cs.take_effects();
    match callbacks(&eff).remove(0).1 {
        CallbackEvent::Available { blocked, .. } => assert_eq!(blocked, BLOCKED_REASON_APP_STANDBY),
        o => panic!("{o:?}"),
    }
}

#[test]
fn metered_change_notifies_blocked_status_for_metered_reasons() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    reg_default(&mut cs, &h, &app(), 1);
    cs.set_uid_blocked_reasons(APP, BLOCKED_METERED_REASON_DATA_SAVER);
    cs.take_effects();
    let mut e = eth();
    e.metered = true;
    cs.host_network_changed(e);
    let names = cb_names(&cs.take_effects(), CallbackId(1));
    assert!(names.contains(&"CapsChanged(100)".to_string()));
    assert!(names.contains(&"Blocked(100)".to_string()), "{names:?}");
}

#[test]
fn sticky_connectivity_action_on_connect_and_disconnect() {
    let (mut cs, _h) = world();
    cs.host_network_changed(eth());
    let eff = cs.take_effects();
    let b: Vec<&ConnectivityBroadcast> = eff.iter().filter_map(|e| if let Effect::StickyBroadcast(b) = e { Some(b) } else { None }).collect();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].network_type, TYPE_ETHERNET);
    assert_eq!(b[0].network_info.detailed_state, DetailedState::Connected);
    assert!(!b[0].no_connectivity);
    assert_eq!(b[0].inet_condition, 100);
    cs.host_network_removed("eth0");
    let eff = cs.take_effects();
    let b: Vec<&ConnectivityBroadcast> = eff.iter().filter_map(|e| if let Effect::StickyBroadcast(b) = e { Some(b) } else { None }).collect();
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].network_info.detailed_state, DetailedState::Disconnected);
    assert!(b[0].no_connectivity, "EXTRA_NO_CONNECTIVITY when the default was lost");
    assert_eq!(b[0].inet_condition, 0);
    assert_eq!(CONNECTIVITY_ACTION, "android.net.conn.CONNECTIVITY_CHANGE");
}

#[test]
fn disconnect_broadcast_carries_the_other_network_when_one_remains() {
    let (mut cs, _h) = world();
    cs.host_network_changed(wifi());
    cs.host_network_changed(eth());
    cs.take_effects();
    cs.host_network_removed("eth0");
    let eff = cs.take_effects();
    let b: Vec<&ConnectivityBroadcast> = eff.iter().filter_map(|e| if let Effect::StickyBroadcast(b) = e { Some(b) } else { None }).collect();
    // DISCONNECTED(ethernet) then CONNECTED(wifi)
    assert!(b.len() >= 2, "{b:?}");
    assert_eq!(b[0].network_type, TYPE_ETHERNET);
    assert_eq!(b[0].network_info.detailed_state, DetailedState::Disconnected);
    let last = b.last().unwrap();
    assert_eq!(last.network_type, TYPE_WIFI);
    assert_eq!(last.network_info.detailed_state, DetailedState::Connected);
}

#[test]
fn link_properties_queries() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let n = cs.get_active_network(&h, &app()).unwrap().unwrap();
    let lp = cs.get_link_properties(&h, &app(), &n).unwrap().unwrap();
    assert_eq!(lp.dns_servers, vec!["192.168.240.1".parse::<std::net::IpAddr>().unwrap()]);
    assert!(lp.has_ipv4_default_route());
    assert!(lp.is_provisioned());
    assert_eq!(cs.get_active_link_properties(&h, &app()).unwrap().unwrap(), lp);
    assert_eq!(cs.get_link_properties_for_type(&h, &app(), TYPE_ETHERNET).unwrap().unwrap(), lp);
    assert_eq!(cs.get_link_properties(&h, &app(), &Network::new(999)).unwrap(), None);
    assert_eq!(cs.get_network_capabilities(&h, &app(), &Network::new(999)).unwrap(), None);
}

#[test]
fn network_capabilities_are_redacted_for_ordinary_apps() {
    let (mut cs, mut h) = world();
    cs.host_network_changed(wifi());
    let n = Network::new(100);
    let nc = cs.get_network_capabilities(&h, &app(), &n).unwrap().unwrap();
    assert_eq!(nc.ssid, None, "SSID is only for NETWORK_SETTINGS holders");
    assert_eq!(nc.owner_uid, INVALID_UID);
    assert!(nc.administrator_uids.is_empty());
    h.grant(APP, PERM_NETWORK_SETTINGS);
    let nc = cs.get_network_capabilities(&h, &app(), &n).unwrap().unwrap();
    assert_eq!(nc.ssid.as_deref(), Some("home"));
}

#[test]
fn package_must_belong_to_the_caller() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let liar = Caller::new(APP, 1, "com.example.two");
    assert!(cs.get_network_capabilities(&h, &liar, &Network::new(100)).is_err());
    assert!(cs.listen_for_network(&h, &liar, internet_caps(), CallbackId(1), 0, 0).is_err());
}

#[test]
fn report_network_connectivity_needs_internet_and_is_recorded() {
    let (mut cs, mut h) = world();
    cs.host_network_changed(eth());
    cs.report_network_connectivity(&h, &app(), None, false).unwrap();
    assert_eq!(cs.connectivity_reports(), &[(APP, 100, false)]);
    cs.report_network_connectivity(&h, &app(), Some(&Network::new(100)), true).unwrap();
    assert_eq!(cs.connectivity_reports().len(), 2);
    h.grants.remove(&(APP, PERM_INTERNET.to_string()));
    assert!(matches!(cs.report_network_connectivity(&h, &app(), None, true), Err(NetError::Security(_))));
}

#[test]
fn proxies() {
    let (mut cs, h) = world();
    let mut e = eth();
    e.link_properties.http_proxy = Some(ProxyInfo::direct("proxy.lan", 3128, ""));
    cs.host_network_changed(e);
    let eff = cs.take_effects();
    assert!(eff.contains(&Effect::ProxyChanged));
    assert_eq!(cs.get_proxy_for_network(&app(), None).unwrap().host, "proxy.lan");
    assert_eq!(cs.get_proxy_for_network(&app(), Some(&Network::new(100))).unwrap().port, 3128);
    // the global proxy wins; setting it needs NETWORK_STACK
    assert!(cs.set_global_proxy(&h, &app(), Some(ProxyInfo::direct("g", 1, ""))).is_err());
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    cs.set_global_proxy(&h, &sys, Some(ProxyInfo::direct("g", 1, ""))).unwrap();
    assert_eq!(cs.get_proxy_for_network(&app(), None).unwrap().host, "g");
    assert_eq!(cs.get_global_proxy().unwrap().host, "g");
}

#[test]
fn default_network_capabilities_for_user_skip_restricted() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let v = cs.get_default_network_capabilities_for_user(&h, &app(), 0).unwrap();
    assert_eq!(v.len(), 1);
    assert!(v[0].has_transport(TRANSPORT_ETHERNET));
}

#[test]
fn firewall_bookkeeping_needs_privilege() {
    let (mut cs, mut h) = world();
    assert!(cs.set_uid_firewall_rule(&h, &app(), 1, 10_000, 2).is_err());
    h.grant(APP, PERM_MANAGE_NETWORK_POLICY);
    cs.set_uid_firewall_rule(&h, &app(), 1, 10_000, 2).unwrap();
    assert_eq!(cs.get_uid_firewall_rule(&h, &app(), 1, 10_000).unwrap(), 2);
    cs.set_firewall_chain_enabled(&h, &app(), 1, true).unwrap();
    assert!(cs.get_firewall_chain_enabled(&h, &app(), 1).unwrap());
    cs.replace_firewall_chain(&h, &app(), 1, &[1, 2, 3]).unwrap();
    assert_eq!(cs.get_uid_firewall_rule(&h, &app(), 1, 2).unwrap(), 1);
    assert_eq!(cs.get_uid_firewall_rule(&h, &app(), 1, 10_000).unwrap(), 0);
    cs.set_data_saver_enabled(&h, &app(), true).unwrap();
}

#[test]
fn misc_constants_and_stubs() {
    let (cs, _h) = world();
    assert!(cs.get_tetherable_ifaces().is_empty());
    assert_eq!(cs.get_last_tether_error("wlan0"), 1);
    assert!(cs.should_avoid_bad_wifi());
    assert_eq!(cs.get_restore_default_network_delay(0), 60_000);
    assert_eq!(cs.get_enabled_connectivity_manager_features(), 1);
    assert!(cs.get_supported_keepalives().is_empty());
    assert_eq!(cs.get_connection_owner_uid(), -1);
}

#[test]
fn request_route_to_host_address() {
    let (mut cs, h) = world();
    assert!(!cs.request_route_to_host_address(&h, &app(), TYPE_ETHERNET, &[8, 8, 8, 8]).unwrap());
    cs.host_network_changed(eth());
    assert!(cs.request_route_to_host_address(&h, &app(), TYPE_ETHERNET, &[8, 8, 8, 8]).unwrap());
    assert!(!cs.request_route_to_host_address(&h, &app(), TYPE_ETHERNET, &[8, 8]).unwrap());
}

#[test]
fn listen_for_best_and_track_system_default() {
    let (mut cs, mut h) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    // TRACK_SYSTEM_DEFAULT needs the settings permission
    assert!(cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackSystemDefault as i32, CallbackId(3), 0, TYPE_NONE, 0, 0).is_err());
    h.grant(APP, PERM_NETWORK_SETTINGS);
    let dnc = cs.get_default_request().network_capabilities;
    cs.request_network(&h, &app(), INVALID_UID, dnc, RequestType::TrackSystemDefault as i32, CallbackId(3), 0, TYPE_NONE, 0, 0).unwrap();
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(3)), vec!["Available(100)"]);
    // LISTEN_FOR_BEST works for ordinary apps
    cs.request_network(&h, &app2(), INVALID_UID, internet_caps(), RequestType::ListenForBest as i32, CallbackId(4), 0, TYPE_NONE, 0, 0).unwrap();
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(4)), vec!["Available(100)"]);
}

#[test]
fn tracking_default_is_not_a_request_for_background_state() {
    // A network only tracked by a TRACK_DEFAULT callback keeps FOREGROUND (it also satisfies the default request).
    let (mut cs, h) = world();
    reg_default(&mut cs, &h, &app(), 1);
    cs.host_network_changed(eth());
    let nc = cs.get_network_capabilities(&h, &app(), &Network::new(100)).unwrap().unwrap();
    assert!(nc.has_capability(NET_CAPABILITY_FOREGROUND));
}

#[test]
fn network_ids_start_at_100_and_are_unique() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    cs.host_network_changed(wifi());
    let ids: Vec<i32> = cs.get_all_networks(&h, &app()).unwrap().iter().map(|n| n.net_id).collect();
    assert_eq!(ids, vec![100, 101]);
    cs.host_network_removed("eth0");
    cs.host_network_changed(HostNetwork::ethernet("eth1", "eth1", "10.9.9.9/24", "10.9.9.1", &[]));
    let ids: Vec<i32> = cs.get_all_networks(&h, &app()).unwrap().iter().map(|n| n.net_id).collect();
    assert_eq!(ids, vec![101, 102], "ids are not reused immediately");
}

#[test]
fn removed_network_is_forgotten_by_queries_and_request_satisfiers() {
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let r = reg_request(&mut cs, &h, &app(), internet_caps(), 1, 0).unwrap();
    cs.take_effects();
    cs.host_network_removed("eth0");
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Lost(100)"]);
    // the request stays: a new network satisfies it again
    cs.host_network_changed(eth());
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(1)), vec!["Available(101)"]);
    let _ = r;
}

#[test]
fn provider_ids_bandwidth_update_and_redaction() {
    let (mut cs, mut h) = world();
    cs.host_network_changed(eth());
    assert!(cs.register_network_provider(&h, &app()).is_err());
    h.grant(APP, "android.permission.NETWORK_FACTORY");
    assert_eq!(cs.register_network_provider(&h, &app()).unwrap(), 1, "NetworkProvider.FIRST_PROVIDER_ID");
    assert_eq!(cs.register_network_provider(&h, &app()).unwrap(), 2);
    assert!(cs.request_bandwidth_update(&h, &app(), &Network::new(100)).unwrap());
    assert!(!cs.request_bandwidth_update(&h, &app(), &Network::new(1)).unwrap());
    let lp = cs.get_link_properties(&h, &app(), &Network::new(100)).unwrap().unwrap();
    assert_eq!(cs.get_redacted_link_properties_for_package(&h, &app(), &lp).unwrap(), lp);
}

#[test]
fn on_link_routes_reach_netd_before_gateway_routes() {
    // the kernel dump of a main table lists 0.0.0.0/0 before 10.0.2.0/24; `default via 10.0.2.2` only installs after the on-link route
    let (mut cs, _h) = world();
    let mut n = eth();
    let routes: Vec<_> = n.link_properties.routes.clone();
    n.link_properties.routes = routes.into_iter().rev().collect();
    assert!(n.link_properties.routes[0].gateway.is_some(), "default route first");
    cs.host_network_changed(n);
    let adds: Vec<(u8, bool)> = cs
        .take_effects()
        .iter()
        .filter_map(|e| if let Effect::Netd(NetdOp::NetworkAddRoute { destination, next_hop, .. }) = e { Some((destination.prefix_length(), next_hop.is_some())) } else { None })
        .collect();
    assert_eq!(adds.len(), 2);
    assert!(!adds[0].1 && adds[1].1, "{adds:?}");
}

#[test]
fn get_network_info_for_own_uid_needs_only_access_network_state() {
    // ConnectivityManager.getNetworkInfo(Network) passes Process.myUid(): GMS' Cronet init crashed on a NETWORK_STACK check here
    let (mut cs, h) = world();
    cs.host_network_changed(eth());
    let net = Network::new(cs.default_net_id().unwrap());
    assert!(cs.get_network_info_for_uid(&h, &app(), &net, APP, false).unwrap().is_some());
    // another uid's view is the privileged form
    assert!(cs.get_network_info_for_uid(&h, &app(), &net, APP2, false).is_err());
}
