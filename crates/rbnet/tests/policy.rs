//! INetworkPolicyManager / INetworkStatsService / IWifiManager / IEthernetManager /
//! ITetheringConnector answers.

use rbnet::consts::*;
use rbnet::cs::*;
use rbnet::host::*;
use rbnet::policy::*;
use rbnet::testing::FakeHost;

const APP: i32 = 10_123;

fn host() -> FakeHost {
    let mut h = FakeHost::new();
    h.add_app("com.example.app", APP);
    h.grant(APP, PERM_ACCESS_WIFI_STATE);
    h.grant(APP, PERM_CHANGE_WIFI_STATE);
    h
}
fn app() -> Caller {
    Caller::new(APP, 1, "com.example.app")
}
fn system() -> Caller {
    Caller::new(SYSTEM_UID, 1, "android")
}

#[test]
fn data_saver_is_off_by_default() {
    let (h, p) = (host(), NetworkPolicyService::new());
    assert_eq!(p.get_restrict_background_by_caller(&h, &app()).unwrap(), RESTRICT_BACKGROUND_STATUS_DISABLED);
    assert_eq!(p.get_restrict_background_status(&h, &app(), APP).unwrap(), 1);
    assert!(!p.is_uid_networking_blocked(APP, true));
    assert!(!p.is_uid_networking_blocked(APP, false));
    assert_eq!(p.blocked_reasons(APP), 0);
    assert!(!p.get_restrict_background(&h, &system()).unwrap());
    assert_eq!(p.get_multipath_preference(&rbnet::model::Network::new(100)), 0);
    assert_eq!(p.get_network_policy_count(), 0);
}

#[test]
fn status_of_another_uid_needs_privilege() {
    let (mut h, p) = (host(), NetworkPolicyService::new());
    assert!(matches!(p.get_restrict_background_status(&h, &app(), 10_999), Err(NetError::Security(_))));
    h.grant(APP, PERM_OBSERVE_NETWORK_POLICY);
    assert!(p.get_restrict_background_status(&h, &app(), 10_999).is_ok());
    assert!(p.is_uid_restricted_on_metered_networks(&h, &app(), 10_999).is_ok());
    h.grants.clear();
    assert!(p.get_restrict_background_by_caller(&h, &app()).is_err(), "ACCESS_NETWORK_STATE is needed");
}

#[test]
fn data_saver_enabled_state_machine() {
    let h = host();
    let mut p = NetworkPolicyService::new();
    p.register_listener(&h, &system(), CallbackId(9)).unwrap();
    let ev = p.take_events();
    assert_eq!(ev, vec![(CallbackId(9), PolicyEvent::MeteredIfacesChanged(vec![])), (CallbackId(9), PolicyEvent::RestrictBackgroundChanged(false))]);
    p.set_restrict_background(&h, &system(), true).unwrap();
    assert_eq!(p.take_events(), vec![(CallbackId(9), PolicyEvent::RestrictBackgroundChanged(true))]);
    assert_eq!(p.get_restrict_background_by_caller(&h, &app()).unwrap(), RESTRICT_BACKGROUND_STATUS_ENABLED);
    assert!(p.is_uid_networking_blocked(APP, true));
    assert!(!p.is_uid_networking_blocked(APP, false), "unmetered networks are never restricted");
    assert_eq!(p.blocked_reasons(APP), BLOCKED_METERED_REASON_DATA_SAVER);
    // allowlisted
    p.add_uid_policy(&h, &system(), APP, POLICY_ALLOW_METERED_BACKGROUND).unwrap();
    assert_eq!(p.get_restrict_background_by_caller(&h, &app()).unwrap(), RESTRICT_BACKGROUND_STATUS_WHITELISTED);
    assert_eq!(p.blocked_reasons(APP), 0);
    p.remove_uid_policy(&h, &system(), APP, POLICY_ALLOW_METERED_BACKGROUND).unwrap();
    assert_eq!(p.get_uid_policy(&h, &system(), APP).unwrap(), POLICY_NONE);
    // system uids are never restricted
    assert_eq!(p.blocked_reasons(1000), 0);
    // flip again: no event when unchanged
    p.take_events();
    p.set_restrict_background(&h, &system(), true).unwrap();
    assert!(p.take_events().is_empty());
    p.unregister_listener(CallbackId(9));
    p.set_restrict_background(&h, &system(), false).unwrap();
    assert!(p.take_events().is_empty());
}

#[test]
fn uid_policies_and_permissions() {
    let (h, mut p) = (host(), NetworkPolicyService::new());
    assert!(p.set_uid_policy(&h, &app(), APP, POLICY_REJECT_METERED_BACKGROUND).is_err());
    assert!(p.set_uid_policy(&h, &system(), 1000, POLICY_REJECT_METERED_BACKGROUND).is_err(), "policies only apply to app uids");
    p.set_uid_policy(&h, &system(), APP, POLICY_REJECT_METERED_BACKGROUND).unwrap();
    p.set_uid_policy(&h, &system(), 10_200, POLICY_REJECT_METERED_BACKGROUND).unwrap();
    assert_eq!(p.get_uids_with_policy(&h, &system(), POLICY_REJECT_METERED_BACKGROUND).unwrap(), vec![APP, 10_200]);
    assert_eq!(p.blocked_reasons(APP), BLOCKED_METERED_REASON_USER_RESTRICTED);
    assert!(p.is_uid_networking_blocked(APP, true));
    assert!(p.register_listener(&h, &app(), CallbackId(1)).is_err());
    assert!(p.set_wifi_metered_override(&h, &app(), "x", 1).is_err());
    p.set_wifi_metered_override(&h, &system(), "x", 1).unwrap();
}

#[test]
fn policy_feeds_connectivity_service_blocked_state() {
    let h = host();
    let mut p = NetworkPolicyService::new();
    let mut cs = ConnectivityService::new();
    let mut e = HostNetwork::ethernet("wlan0", "wlan0", "10.1.1.5/24", "10.1.1.1", &[]);
    e.transport = TRANSPORT_WIFI;
    e.metered = true;
    cs.host_network_changed(e);
    cs.request_network(&h, &app(), INVALID_UID, rbnet::caps::NetworkCapabilities::new(), rbnet::caps::RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    p.set_restrict_background(&h, &system(), true).unwrap();
    p.sync_blocked_reasons(&mut cs, &[APP]);
    let eff = cs.take_effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::Callback { event: CallbackEvent::BlockedStatusChanged { blocked, .. }, .. } if *blocked == BLOCKED_METERED_REASON_DATA_SAVER)));
    assert_eq!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().detailed_state, rbnet::link::DetailedState::Blocked);
}

#[test]
fn stats_service_answers_zeros() {
    let mut s = NetworkStatsService::new();
    let a = s.open_session();
    let b = s.open_session_for_usage_stats(0, "com.example.app");
    assert_ne!(a, b);
    assert_eq!(s.open_session_count(), 2);
    assert_eq!(s.session_summary().entries.len(), 0);
    assert!(s.session_relevant_uids().is_empty());
    s.close_session(a);
    assert_eq!(s.open_session_count(), 1);
    let snap = s.get_data_layer_snapshot_for_uid(APP, 12345);
    assert_eq!(snap.elapsed_realtime_ms, 12345);
    assert_eq!(snap.entries.len(), 1);
    assert_eq!((snap.entries[0].uid, snap.entries[0].rx_bytes, snap.entries[0].tx_bytes), (APP, 0, 0));
    assert!(s.get_uid_stats_for_transport(1).entries.is_empty());
    assert!(s.get_mobile_ifaces().is_empty());
    assert_eq!(s.get_stats_result(), StatsResult::default());
    let r1 = s.register_usage_callback();
    let r2 = s.register_usage_callback();
    assert_ne!(r1, r2);
    s.unregister_usage_request(r1);
    assert_eq!(s.usage_request_count(), 1);
    assert_ne!(s.register_network_stats_provider("x"), s.register_network_stats_provider("y"));
    s.notify_network_status(Some("eth0".into()));
    assert_eq!(s.last_active_iface.as_deref(), Some("eth0"));
    assert!(s.rate_limit_cache_config_disabled());
}

#[test]
fn wifi_is_enabled_but_not_configurable() {
    let (mut h, w) = (host(), WifiService::new());
    assert_eq!(w.get_wifi_enabled_state(&h, &app()).unwrap(), WIFI_STATE_ENABLED);
    assert_eq!(WIFI_STATE_ENABLED, 3);
    assert!(!w.set_wifi_enabled(&h, &app(), false).unwrap());
    assert!(w.start_scan(&h, &app()).unwrap());
    assert_eq!(w.get_scan_results(&h, &app()).unwrap(), 0);
    assert_eq!(w.get_configured_networks(), 0);
    assert!(!w.is_scan_always_available());
    assert!(!w.is_feature_supported(0));
    assert!(!w.start_soft_ap());
    assert_eq!(w.start_local_only_hotspot(), 4);
    assert_eq!(w.get_country_code(), None);
    // permissions
    h.grants.remove(&(APP, PERM_ACCESS_WIFI_STATE.to_string()));
    assert!(w.get_wifi_enabled_state(&h, &app()).is_err());
    assert!(w.get_connection_info(&h, &app(), &ConnectivityService::new()).is_err());
}

#[test]
fn wifi_connection_info_follows_the_default_network() {
    let (h, w) = (host(), WifiService::new());
    let mut cs = ConnectivityService::new();
    // no network: disconnected values
    let i = w.get_connection_info(&h, &app(), &cs).unwrap();
    assert_eq!((i.ssid.as_str(), i.rssi, i.network_id, i.link_speed_mbps), (UNKNOWN_SSID, INVALID_RSSI, INVALID_NETWORK_ID, LINK_SPEED_UNKNOWN));
    assert_eq!(i.supplicant_state, "DISCONNECTED");
    assert_eq!(i.bssid, "02:00:00:00:00:00");
    // ethernet: still "not on wifi"
    cs.host_network_changed(HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]));
    assert_eq!(w.get_connection_info(&h, &app(), &cs).unwrap().network_id, INVALID_NETWORK_ID);
    // wifi becomes the default (ethernet gone)
    cs.host_network_removed("eth0");
    let mut wifi = HostNetwork::ethernet("wlan0", "wlan0", "10.1.1.5/24", "10.1.1.1", &["10.1.1.1", "10.1.1.2"]);
    wifi.transport = TRANSPORT_WIFI;
    wifi.down_kbps = 433_000;
    cs.host_network_changed(wifi);
    let i = w.get_connection_info(&h, &app(), &cs).unwrap();
    assert_eq!(i.ssid, UNKNOWN_SSID, "the SSID is never exposed");
    assert_eq!(i.network_id, 0);
    assert_eq!(i.supplicant_state, "COMPLETED");
    assert_eq!(i.link_speed_mbps, 433);
    assert_eq!(i.ip_address, i32::from_le_bytes([10, 1, 1, 5]));
    // DhcpInfo
    let d = w.get_dhcp_info(&h, &app(), &cs).unwrap();
    assert_eq!(d.ip_address, i32::from_le_bytes([10, 1, 1, 5]));
    assert_eq!(d.gateway, i32::from_le_bytes([10, 1, 1, 1]));
    assert_eq!(d.netmask, i32::from_le_bytes([255, 255, 255, 0]));
    assert_eq!(d.dns1, i32::from_le_bytes([10, 1, 1, 1]));
    assert_eq!(d.dns2, i32::from_le_bytes([10, 1, 1, 2]));
    assert_eq!(d.server_address, d.gateway);
}

#[test]
fn wifi_locks_and_signal_levels() {
    let mut w = WifiService::new();
    assert!(w.acquire_wifi_lock());
    assert!(w.release_wifi_lock());
    assert!(!w.release_wifi_lock());
    assert!(!w.is_multicast_enabled());
    w.acquire_multicast_lock();
    assert!(w.is_multicast_enabled());
    w.release_multicast_lock();
    w.release_multicast_lock();
    assert!(!w.is_multicast_enabled());
    // WifiManager.calculateSignalLevel with 5 levels, -100..-55
    for (rssi, level) in [(-120, 0), (-100, 0), (-90, 0), (-78, 1), (-70, 2), (-60, 3), (-56, 3), (-55, 4), (-30, 4)] {
        assert_eq!(w.calculate_signal_level(rssi), level, "rssi {rssi}");
    }
}

#[test]
fn ethernet_manager_reports_the_host_interface() {
    let e = EthernetService::default();
    let mut cs = ConnectivityService::new();
    assert!(e.get_available_interfaces(&cs).is_empty());
    cs.host_network_changed(HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &[]));
    assert_eq!(e.get_available_interfaces(&cs), vec!["eth0".to_string()]);
    assert!(e.is_available(&cs, "eth0"));
    assert!(!e.is_available(&cs, "eth1"));
    assert_eq!(e.initial_states(&cs), vec![EthernetInterfaceState { iface: "eth0".into(), state: ETH_STATE_LINK_UP, role: ETH_ROLE_CLIENT }]);
    assert!(matches!(e.set_configuration(), NetError::UnsupportedOperation(_)));
    assert_eq!(e.set_configuration().exception_code(), -7);
}

#[test]
fn tethering_is_unsupported() {
    let mut t = TetheringService::default();
    assert_eq!(t.is_tethering_supported(), TETHER_ERROR_UNSUPPORTED);
    assert_eq!(t.request(), 3);
    t.register_event_callback(CallbackId(1));
    assert_eq!(t.callback_count(), 1);
    t.unregister_event_callback(CallbackId(1));
    assert_eq!(t.callback_count(), 0);
}
