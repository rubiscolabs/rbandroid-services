//! The Rubisco additions to `Vpn.java`: who a VPN session serves (`VpnScope`), system-side disconnect, per-app exclusions,
//! the persistent store, and the profile store. The Android behaviour they sit on is tested in `vpn.rs`.

use rbnet::caps::*;
use rbnet::consts::*;
use rbnet::cs::*;
use rbnet::host::*;
use rbnet::model::*;
use rbnet::testing::*;
use rbnet::tun::SharedFakeTun;
use rbnet::vpn::*;

const VPN_UID: i32 = 10_050;
const APP: i32 = 10_123;
const PKG: &str = "org.wireguard.android";

fn world() -> (ConnectivityService, FakeHost, SharedFakeTun) {
    let mut h = FakeHost::new();
    h.add_vpn_app(PKG, VPN_UID);
    h.add_vpn_app("org.other.vpn", 10_051);
    h.add_app("com.example.app", APP);
    h.add_app("com.example.excluded", 10_070);
    h.grant(1000, PERM_CONTROL_VPN);
    let mut cs = ConnectivityService::new();
    let tun = SharedFakeTun::default();
    cs.set_tun_device(Box::new(tun.clone()));
    (cs, h, tun)
}

fn vpn_caller() -> Caller {
    Caller::new(VPN_UID, 777, PKG)
}
fn system() -> Caller {
    Caller::new(SYSTEM_UID, 1, "android")
}

fn cfg() -> VpnConfig {
    let mut c = VpnConfig::new("org.wireguard.android.Vpn");
    c.session = Some("wg0".into());
    c.mtu = 1280;
    c.addresses.push("10.99.0.2/32".parse().unwrap());
    c.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    c.dns_servers = Some(vec!["10.99.0.1".into()]);
    c
}

fn up(cs: &mut ConnectivityService, h: &FakeHost) {
    cs.set_vpn_package_authorization(h, &system(), PKG, 0, TYPE_VPN_SERVICE).unwrap();
    assert!(cs.prepare_vpn(h, &vpn_caller(), Some(PKG), None, 0).unwrap());
    cs.establish_vpn(h, &vpn_caller(), cfg()).unwrap().expect("tun");
    cs.take_effects();
}

#[test]
fn a_new_session_serves_android_only() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    let s = cs.vpn_status(0).unwrap();
    assert_eq!(s.scope, VpnScope::AndroidOnly);
    assert!(!s.scope_pending && !s.bypassable);
    assert_eq!(s.uid_ranges, vec![UidRange { start: 0, stop: 99_999 }]);
    assert_eq!(cs.vpn_statuses().len(), 1);
}

#[test]
fn the_user_may_offer_the_tunnel_to_the_system_and_take_it_back() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    assert_eq!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::User, false).unwrap(), ScopeOutcome::Applied);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::System);
    let fx = cs.take_effects();
    assert!(fx.contains(&Effect::VpnScopeChanged { package: PKG.into(), user_id: 0, scope: VpnScope::System }), "{fx:?}");
    assert!(fx.iter().any(|e| matches!(e, Effect::VpnStatusChanged { connected: true, .. })));
    // same value again: no event
    cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::User, false).unwrap();
    assert!(cs.take_effects().is_empty());
    // back to Android only: always allowed, from anybody
    assert_eq!(cs.set_vpn_scope(0, VpnScope::AndroidOnly, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::Applied);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly);
}

#[test]
fn anyone_else_needs_a_consent_prompt_for_the_whole_device() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    assert_eq!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::NeedsConsent);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly, "nothing changes before the user answers");
    assert!(cs.vpn_status(0).unwrap().scope_pending);
    assert_eq!(cs.take_effects(), vec![Effect::RequestVpnScopeConsent { package: PKG.into(), user_id: 0 }]);
    // asking again while the prompt is open does not raise a second one
    assert_eq!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::NeedsConsent);
    assert!(cs.take_effects().is_empty());
    // refused
    cs.vpn_scope_consent_result(0, PKG, false);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly);
    assert!(!cs.vpn_status(0).unwrap().scope_pending);
    // accepted (a new request)
    cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, true).unwrap();
    cs.vpn_scope_consent_result(0, PKG, true);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::System);
    // `remember` is honoured for the user only: no saved consent came out of an unconfirmed request
    assert!(cs.vpn(0).unwrap().scope_consented.is_empty());
}

#[test]
fn an_answer_for_a_request_nobody_made_does_nothing() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    cs.vpn_scope_consent_result(0, PKG, true);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly, "a granted answer without a pending request is ignored");
    cs.vpn_scope_consent_result(0, "org.other.vpn", true);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly);
}

#[test]
fn a_consent_for_a_replaced_session_is_not_applied_to_the_new_one() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap();
    // another VPN app is prepared while the prompt is open
    cs.set_vpn_package_authorization(&h, &system(), "org.other.vpn", 0, TYPE_VPN_SERVICE).unwrap();
    assert!(cs.prepare_vpn(&h, &Caller::new(10_051, 5, "org.other.vpn"), Some("org.other.vpn"), None, 0).unwrap());
    let mut other = cfg();
    other.user = "org.other.vpn.Vpn".into();
    cs.establish_vpn(&h, &Caller::new(10_051, 5, "org.other.vpn"), other).unwrap().expect("tun");
    cs.vpn_scope_consent_result(0, PKG, true);
    let s = cs.vpn_status(0).unwrap();
    assert_eq!(s.package, "org.other.vpn");
    assert_eq!(s.scope, VpnScope::AndroidOnly);
}

#[test]
fn remembered_consent_makes_the_next_session_system_on_request_and_is_persisted() {
    let (mut cs, h, _t) = world();
    cs.set_store(Box::new(MemStore::default()));
    up(&mut cs, &h);
    cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::User, true).unwrap();
    assert!(cs.vpn(0).unwrap().scope_consented.contains(PKG));
    // the session ends: the scope is back to Android only (a new session must be offered again)
    cs.disconnect_vpn(&h, 0);
    up(&mut cs, &h);
    assert_eq!(cs.vpn_status(0).unwrap().scope, VpnScope::AndroidOnly);
    // an unconfirmed request is applied at once for a package the user saved
    assert_eq!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::Applied);
    // forgetting the consent
    cs.set_vpn_scope(0, VpnScope::AndroidOnly, ScopeAuthority::User, true).unwrap();
    assert!(cs.vpn(0).unwrap().scope_consented.is_empty());
    assert_eq!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::Unconfirmed, false).unwrap(), ScopeOutcome::NeedsConsent);
}

#[test]
fn scope_consent_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("rbnet-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let (mut cs, h, _t) = world();
        cs.set_store(Box::new(DirStore::new(&dir)));
        up(&mut cs, &h);
        cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::User, true).unwrap();
    }
    let (mut cs, h, _t) = world();
    cs.set_store(Box::new(DirStore::new(&dir)));
    cs.vpn_user_start(&h, 0);
    assert!(cs.vpn(0).unwrap().scope_consented.contains(PKG));
    assert!(cs.vpn(0).unwrap().consented.contains(PKG));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scope_needs_a_running_vpn() {
    let (mut cs, _h, _t) = world();
    assert!(matches!(cs.set_vpn_scope(0, VpnScope::System, ScopeAuthority::User, false), Err(NetError::IllegalState(_))));
}

#[test]
fn the_system_can_disconnect_the_vpn_and_the_app_is_told() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]));
    up(&mut cs, &h);
    assert!(cs.disconnect_vpn(&h, 0));
    let fx = cs.take_effects();
    assert!(fx.contains(&Effect::RevokeAndUnbindVpnService { package: PKG.into(), user_id: 0 }), "{fx:?}");
    assert!(fx.contains(&Effect::VpnAppOp { package: PKG.into(), uid: VPN_UID, started: false }));
    assert!(cs.vpn_status(0).is_none());
    assert!(tun.0.borrow().calls.iter().any(|c| c == "reset tun0"));
    // nothing to disconnect twice
    assert!(!cs.disconnect_vpn(&h, 0));
    // consent is kept: the app can prepare and establish again without a prompt
    assert!(cs.prepare_vpn(&h, &vpn_caller(), Some(PKG), None, 0).unwrap());
    assert!(cs.establish_vpn(&h, &vpn_caller(), cfg()).unwrap().is_some());
}

#[test]
fn disconnecting_an_always_on_vpn_restarts_it() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    assert!(cs.set_always_on_vpn_package(&h, &system(), 0, Some(PKG), false, None).unwrap());
    cs.take_effects();
    assert!(cs.disconnect_vpn(&h, 0));
    let fx = cs.take_effects();
    assert!(fx.contains(&Effect::StartAlwaysOnVpnService { package: PKG.into(), user_id: 0 }), "{fx:?}");
    assert_eq!(cs.vpn(0).unwrap().package, PKG, "nobody else may take the always-on slot");
}

#[test]
fn app_exclusion_list_removes_apps_from_the_ranges() {
    let (mut cs, h, _t) = world();
    up(&mut cs, &h);
    let before = cs.vpn_status(0).unwrap();
    assert!(before.uid_ranges.iter().any(|r| r.contains(10_070)));
    assert!(cs.set_app_exclusion_list(&h, &system(), 0, PKG, vec!["com.example.excluded".into(), "com.example.excluded".into()]).unwrap());
    let s = cs.vpn_status(0).unwrap();
    assert!(!s.uid_ranges.iter().any(|r| r.contains(10_070)), "{:?}", s.uid_ranges);
    assert!(!s.uid_ranges.iter().any(|r| r.contains(10_070 + 10_000)));
    assert!(s.uid_ranges.iter().any(|r| r.contains(APP)));
    assert_ne!(s.net_id, before.net_id, "a new network carries the new ranges");
    assert_eq!(cs.get_app_exclusion_list(&h, &system(), 0, PKG).unwrap(), vec!["com.example.excluded".to_string()]);
    // survives a reconnect of the same app
    cs.disconnect_vpn(&h, 0);
    up(&mut cs, &h);
    assert!(!cs.vpn_status(0).unwrap().uid_ranges.iter().any(|r| r.contains(10_070)));
    // clearing
    assert!(cs.set_app_exclusion_list(&h, &system(), 0, PKG, vec![]).unwrap());
    assert!(cs.vpn_status(0).unwrap().uid_ranges.iter().any(|r| r.contains(10_070)));
    // unknown package, and no permission
    assert!(!cs.set_app_exclusion_list(&h, &system(), 0, "no.such.pkg", vec![]).unwrap());
    assert!(cs.set_app_exclusion_list(&h, &Caller::new(APP, 3, "com.example.app"), 0, PKG, vec![]).is_err());
}

#[test]
fn exclusions_come_back_from_the_store() {
    let (mut cs, h, _t) = world();
    cs.set_store(Box::new(MemStore::default()));
    cs.set_app_exclusion_list(&h, &system(), 0, PKG, vec!["com.example.excluded".into()]).unwrap();
    // `MemStore` cannot be moved out: write the keys by hand like the first service did
    let (mut cs2, _h2, _t2) = world();
    let mut st = MemStore::default();
    st.write("vpn/exclusion_pkgs/0", PKG);
    st.write(&format!("vpn/exclusion/0/{PKG}"), "com.example.excluded");
    cs2.set_store(Box::new(st));
    cs2.vpn_user_start(&h, 0);
    assert_eq!(cs2.get_app_exclusion_list(&h, &system(), 0, PKG).unwrap(), vec!["com.example.excluded".to_string()]);
}

#[test]
fn an_exclusion_does_not_widen_an_allow_list_vpn() {
    let (mut cs, h, _t) = world();
    let mut c = cfg();
    c.allowed_applications = Some(vec!["com.example.app".into()]);
    cs.set_vpn_package_authorization(&h, &system(), PKG, 0, TYPE_VPN_SERVICE).unwrap();
    cs.prepare_vpn(&h, &vpn_caller(), Some(PKG), None, 0).unwrap();
    cs.establish_vpn(&h, &vpn_caller(), c).unwrap().unwrap();
    cs.set_app_exclusion_list(&h, &system(), 0, PKG, vec!["com.example.excluded".into()]).unwrap();
    let r = cs.vpn_status(0).unwrap().uid_ranges;
    assert_eq!(r, vec![UidRange::single(APP), UidRange::single(APP + 10_000)]);
}

#[test]
fn the_profile_store_is_for_the_system_only() {
    let (mut cs, _h, _t) = world();
    assert!(cs.profile_store_put(&system(), "VPN_profile1", &[1, 2, 255]));
    assert!(cs.profile_store_put(&system(), "VPN_profile2", &[]));
    assert!(!cs.profile_store_put(&Caller::new(APP, 1, "x"), "VPN_evil", &[1]));
    assert_eq!(cs.profile_store_get(&system(), "VPN_profile1"), Some(vec![1, 2, 255]));
    assert_eq!(cs.profile_store_get(&Caller::new(APP, 1, "x"), "VPN_profile1"), None);
    assert_eq!(cs.profile_store_list(&system(), "VPN_"), vec!["VPN_profile1".to_string(), "VPN_profile2".to_string()]);
    assert!(cs.profile_store_remove(&system(), "VPN_profile1"));
    assert!(!cs.profile_store_remove(&system(), "VPN_profile1"));
    assert_eq!(cs.profile_store_list(&system(), "VPN_"), vec!["VPN_profile2".to_string()]);
}

#[test]
fn dir_store_keys_cannot_escape_the_directory() {
    let dir = std::env::temp_dir().join(format!("rbnet-dirstore-{}", std::process::id()));
    let mut s = DirStore::new(&dir);
    s.write("vpn/consent/0", "a\nb");
    s.write("../../escape", "x");
    assert_eq!(s.read("vpn/consent/0").as_deref(), Some("a\nb"));
    assert!(!dir.join("../escape").exists() && !dir.parent().unwrap().join("escape").exists());
    assert_eq!(s.read("../../escape").as_deref(), Some("x"));
    let _ = std::fs::remove_dir_all(&dir);
}
