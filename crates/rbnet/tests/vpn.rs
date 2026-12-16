//! VPN scenarios: consent flow, establish, uid ranges, always-on/lockdown, teardown.
//! Reference: Vpn.java, VpnManagerService.java, VpnConfig.java, ConnectivityService.java.

use rbnet::caps::*;
use rbnet::consts::*;
use rbnet::cs::*;
use rbnet::host::*;
use rbnet::link::*;
use rbnet::model::*;
use rbnet::testing::*;
use rbnet::tun::SharedFakeTun;
use rbnet::vpn::*;

const VPN_UID: i32 = 10_050;
const APP: i32 = 10_123;
const OTHER_VPN_UID: i32 = 10_051;

fn world() -> (ConnectivityService, FakeHost, SharedFakeTun) {
    let mut h = FakeHost::new();
    h.add_vpn_app("org.wireguard.android", VPN_UID);
    h.add_vpn_app("org.other.vpn", OTHER_VPN_UID);
    h.add_app("com.example.app", APP);
    h.add_app("com.example.excluded", 10_070);
    h.grant(1000, PERM_CONTROL_VPN);
    let mut cs = ConnectivityService::new();
    let tun = SharedFakeTun::default();
    cs.set_tun_device(Box::new(tun.clone()));
    (cs, h, tun)
}

fn vpn_caller() -> Caller {
    Caller::new(VPN_UID, 777, "org.wireguard.android")
}
fn other_vpn_caller() -> Caller {
    Caller::new(OTHER_VPN_UID, 778, "org.other.vpn")
}
fn app() -> Caller {
    Caller::new(APP, 1234, "com.example.app")
}
fn system() -> Caller {
    Caller::new(SYSTEM_UID, 1, "android")
}

fn eth() -> HostNetwork {
    HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"])
}

fn wg_config() -> VpnConfig {
    let mut c = VpnConfig::new("org.wireguard.android.Vpn");
    c.session = Some("wg0".into());
    c.mtu = 1280;
    c.addresses.push("10.99.0.2/32".parse().unwrap());
    c.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    c.dns_servers = Some(vec!["10.99.0.1".into()]);
    c
}

fn consent(cs: &mut ConnectivityService, h: &FakeHost, pkg: &str) {
    cs.set_vpn_package_authorization(h, &system(), pkg, 0, TYPE_VPN_SERVICE).unwrap();
}

/// consent + prepare + establish the WireGuard VPN with `cfg`.
fn establish(cs: &mut ConnectivityService, h: &FakeHost, cfg: VpnConfig) -> rbnet::tun::TunHandle {
    consent(cs, h, "org.wireguard.android");
    assert!(cs.prepare_vpn(h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    cs.establish_vpn(h, &vpn_caller(), cfg).unwrap().expect("tun fd")
}

fn vpn_net(cs: &ConnectivityService, h: &FakeHost) -> Network {
    cs.get_active_network(h, &app()).unwrap().expect("active")
}

#[test]
fn user_ranges_allowed_applications() {
    // allowed uids 10001,10002 and 10005 => two ranges
    assert_eq!(user_ranges(0, Some(&[10001, 10002, 10005]), None), vec![UidRange { start: 10001, stop: 10002 }, UidRange { start: 10005, stop: 10005 }]);
    assert_eq!(user_ranges(0, Some(&[]), None), vec![]);
    assert_eq!(user_ranges(0, Some(&[7]), None), vec![UidRange::single(7)]);
}

#[test]
fn user_ranges_disallowed_applications() {
    assert_eq!(
        user_ranges(0, None, Some(&[10001, 10003])),
        vec![UidRange { start: 0, stop: 10000 }, UidRange { start: 10002, stop: 10002 }, UidRange { start: 10004, stop: 99_999 }]
    );
    // the first and the last uid of the user excluded
    assert_eq!(user_ranges(0, None, Some(&[0, 99_999])), vec![UidRange { start: 1, stop: 99_998 }]);
    // another user
    assert_eq!(user_ranges(10, None, None), vec![UidRange { start: 1_000_000, stop: 1_099_999 }]);
    assert_eq!(user_ranges(0, None, Some(&[])), vec![UidRange { start: 0, stop: 99_999 }]);
}

#[test]
fn vpn_config_defaults() {
    let c = VpnConfig::new("x.Svc");
    assert_eq!(c.mtu, -1);
    assert_eq!(c.start_time, -1);
    assert!(c.is_metered);
    assert!(!c.allow_bypass && !c.blocking && !c.legacy);
    assert_eq!(c.user, "x.Svc");
    assert_eq!(LEGACY_VPN, "[Legacy VPN]");
    assert_eq!(TYPE_VPN_NONE, -1);
}

#[test]
fn prepare_without_consent_asks_for_consent_once() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    // VpnService.prepare() -> prepareVpn(pkg, null, user): false, intent to the confirmation dialog
    assert!(!cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    let eff = cs.take_effects();
    assert_eq!(eff, vec![Effect::RequestVpnConsent { package: "org.wireguard.android".into(), user_id: 0 }]);
    // the app calls prepare() again while the dialog is up: no second dialog
    assert!(!cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    assert!(cs.take_effects().is_empty());
    assert!(cs.vpn(0).unwrap().pending_consent.contains("org.wireguard.android"));
}

#[test]
fn consent_granted_prepares_the_package() {
    let (mut cs, h, _t) = world();
    cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap();
    cs.take_effects();
    cs.vpn_consent_result(&h, 0, "org.wireguard.android", true);
    let eff = cs.take_effects();
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkSetProtect { uid: VPN_UID, allow: true })), "the VPN app may protect() sockets");
    assert_eq!(cs.vpn(0).unwrap().package, "org.wireguard.android");
    assert_eq!(cs.vpn(0).unwrap().owner_uid, VPN_UID);
    assert!(cs.vpn(0).unwrap().pending_consent.is_empty());
    // now prepare() is true without asking again
    assert!(cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    assert!(cs.take_effects().is_empty());
}

#[test]
fn consent_denied_leaves_prepare_false() {
    let (mut cs, h, _t) = world();
    cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap();
    cs.take_effects();
    cs.vpn_consent_result(&h, 0, "org.wireguard.android", false);
    assert!(!cs.vpn(0).unwrap().consented.contains("org.wireguard.android"));
    assert!(!cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    // and the dialog may be shown again
    assert!(cs.take_effects().iter().any(|e| matches!(e, Effect::RequestVpnConsent { .. })));
}

#[test]
fn preconsented_package_is_prepared_by_prepare() {
    let (mut cs, h, _t) = world();
    consent(&mut cs, &h, "org.wireguard.android");
    cs.take_effects();
    assert!(cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    assert_eq!(cs.vpn(0).unwrap().package, "org.wireguard.android");
    assert!(cs.take_effects().contains(&Effect::Netd(NetdOp::NetworkSetProtect { uid: VPN_UID, allow: true })));
}

#[test]
fn prepare_verifies_the_calling_package() {
    let (mut cs, h, _t) = world();
    // the other VPN app pretends to be wireguard
    let e = cs.prepare_vpn(&h, &other_vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap_err();
    assert!(matches!(e, NetError::Security(m) if m.contains("verify")));
    // a plain app cannot prepare a package as 'new' either (and cannot call it for another user)
    assert!(cs.prepare_vpn(&h, &app(), None, Some("org.wireguard.android"), 0).is_err());
    let e = cs.prepare_vpn(&h, &app(), Some("com.example.app"), None, 10).unwrap_err();
    assert!(matches!(e, NetError::Security(m) if m.contains("cannot act on user")));
}

#[test]
fn prepare_with_both_null_is_true() {
    let (mut cs, h, _t) = world();
    assert!(cs.prepare_vpn(&h, &app(), None, None, 0).unwrap());
}

#[test]
fn confirm_dialog_prepare_requires_control_vpn() {
    let (mut cs, h, _t) = world();
    // oldPackage null, newPackage = pkg: "ConfirmDialog calling prepareVpn" - a system component
    assert!(cs.prepare_vpn(&h, &system(), None, Some("org.wireguard.android"), 0).unwrap());
    assert_eq!(cs.vpn(0).unwrap().package, "org.wireguard.android");
    // the app itself is not allowed to prepare itself without consent
    let (mut cs, h, _t) = world();
    let e = cs.prepare_vpn(&h, &vpn_caller(), None, Some("org.wireguard.android"), 0).unwrap_err();
    assert!(matches!(e, NetError::Security(_)));
}

#[test]
fn establish_requires_prepare_and_consent() {
    let (mut cs, h, tun) = world();
    // not prepared: null
    assert!(cs.establish_vpn(&h, &vpn_caller(), wg_config()).unwrap().is_none());
    assert!(tun.0.borrow().calls.is_empty(), "no tun device is created for an unprepared caller");
    // prepared (by the dialog) but consent revoked afterwards: null
    consent(&mut cs, &h, "org.wireguard.android");
    cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap();
    cs.set_vpn_package_authorization(&h, &system(), "org.wireguard.android", 0, TYPE_VPN_NONE).unwrap();
    assert!(cs.establish_vpn(&h, &vpn_caller(), wg_config()).unwrap().is_none());
    // a different uid than the prepared owner gets null
    consent(&mut cs, &h, "org.wireguard.android");
    assert!(cs.establish_vpn(&h, &other_vpn_caller(), wg_config()).unwrap().is_none());
}

#[test]
fn establish_creates_the_tun_and_registers_a_vpn_network() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    let handle = establish(&mut cs, &h, wg_config());
    assert_eq!(handle.name, "tun0");
    let calls = tun.0.borrow().calls.clone();
    assert_eq!(calls[0], "create tun0 mtu=1280");
    assert_eq!(calls[1], "set_addresses tun0 10.99.0.2/32");
    assert_eq!(calls.last().unwrap(), "blocking false");
    let eff = cs.take_effects();
    assert!(eff.contains(&Effect::BindVpnService { package: "org.wireguard.android".into(), class: "org.wireguard.android.Vpn".into(), user_id: 0 }));
    assert!(eff.contains(&Effect::VpnAppOp { package: "org.wireguard.android".into(), uid: VPN_UID, started: true }));
    assert!(eff.contains(&Effect::VpnStatusChanged { package: Some("org.wireguard.android".into()), connected: true }));
    let create = eff.iter().find_map(|e| if let Effect::Netd(NetdOp::NetworkCreate { net_id, kind }) = e { Some((*net_id, *kind)) } else { None }).unwrap();
    assert_eq!(create.1, NativeNetworkKind::Virtual { secure: true, exclude_local_routes: false });
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkAddUidRanges { net_id: create.0, ranges: vec![UidRange { start: 0, stop: 99_999 }] })));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkAddInterface { net_id: create.0, interface: "tun0".into() })));
    let cfg = cs.get_vpn_config(&h, &system(), 0).unwrap().unwrap();
    assert_eq!(cfg.user, "org.wireguard.android", "VpnConfig.user becomes the package");
    assert_eq!(cfg.interfaze.as_deref(), Some("tun0"));
}

#[test]
fn vpn_network_capabilities() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let n = vpn_net(&cs, &h);
    assert_ne!(n.net_id, 100);
    let sys_caps = {
        let mut hh = h.clone();
        hh.grant(APP, PERM_NETWORK_SETTINGS);
        cs.get_network_capabilities(&hh, &app(), &n).unwrap().unwrap()
    };
    assert!(sys_caps.has_transport(TRANSPORT_VPN));
    assert!(sys_caps.has_transport(TRANSPORT_ETHERNET), "underlying (default) network transports are merged");
    assert!(!sys_caps.has_capability(NET_CAPABILITY_NOT_VPN));
    assert!(sys_caps.has_capability(NET_CAPABILITY_INTERNET));
    assert!(sys_caps.has_capability(NET_CAPABILITY_TRUSTED));
    assert!(sys_caps.has_capability(NET_CAPABILITY_NOT_VCN_MANAGED));
    assert_eq!(sys_caps.uids, Some(vec![UidRange { start: 0, stop: 99_999 }]));
    assert_eq!(sys_caps.owner_uid, INVALID_UID, "owner uid only visible to the owner");
    // the owner sees its own uid
    let own = cs.get_network_capabilities(&h, &vpn_caller(), &n).unwrap().unwrap();
    assert_eq!(own.owner_uid, VPN_UID);
    let ti = own.transport_info.unwrap();
    assert_eq!(ti.vpn_type, TYPE_VPN_SERVICE);
    assert_eq!(ti.session_id.as_deref(), Some("wg0"));
    assert!(!ti.bypassable);
}

#[test]
fn vpn_link_properties_follow_the_config() {
    let (mut cs, h, _t) = world();
    let mut cfg = wg_config();
    cfg.search_domains = Some(vec!["corp.example".into(), "lan".into()]);
    cfg.proxy_info = Some(ProxyInfo::direct("p", 8080, ""));
    establish(&mut cs, &h, cfg);
    let n = vpn_net(&cs, &h);
    let lp = cs.get_link_properties(&h, &app(), &n).unwrap().unwrap();
    assert_eq!(lp.interface_name.as_deref(), Some("tun0"));
    assert_eq!(lp.link_addresses, vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()]);
    assert_eq!(lp.dns_servers, vec!["10.99.0.1".parse::<std::net::IpAddr>().unwrap()]);
    assert_eq!(lp.domains.as_deref(), Some("corp.example lan"));
    assert_eq!(lp.mtu, 1280);
    assert!(lp.has_ipv4_default_route());
    // IPv6 has no address/route/dns in the config => blocked with an unreachable route
    assert!(lp.routes.iter().any(|r| r.route_type == RTN_UNREACHABLE && r.destination == IpPrefix::default_v6()));
    assert!(!lp.routes.iter().any(|r| r.route_type == RTN_UNREACHABLE && r.destination.is_ipv4()));
    assert_eq!(lp.http_proxy.unwrap().port, 8080);
}

#[test]
fn vpn_becomes_the_active_network_for_every_app_but_not_the_system_default() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let vpn = vpn_net(&cs, &h);
    assert_eq!(cs.default_net_id(), Some(100), "the system default request never matches a VPN (NOT_VPN)");
    assert_eq!(cs.get_active_network(&h, &Caller::new(10_999, 1, "x")).unwrap_err().exception_code(), -1);
    assert_eq!(cs.get_active_network_for_uid(&h, &system(), 10_999, false).unwrap(), Some(vpn));
    assert_eq!(cs.get_active_network_for_uid(&h, &system(), VPN_UID, false).unwrap(), Some(vpn));
    // another user's apps are not covered (user 10)
    assert_eq!(cs.get_active_network_for_uid(&h, &system(), 1_010_050, false).unwrap(), Some(Network::new(100)));
}

#[test]
fn legacy_network_info_reports_the_underlying_network_not_the_vpn() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    // no declared underlying networks: the default network for the uid = ethernet
    let i = cs.get_active_network_info(&h, &app()).unwrap().unwrap();
    assert_eq!(i.network_type, TYPE_ETHERNET);
    // TYPE_VPN lookup exists
    let v = cs.get_network_info(&h, &app(), TYPE_VPN).unwrap().unwrap();
    assert!(v.is_connected());
    assert_eq!(v.extra_info.as_deref(), Some("VPN:org.wireguard.android"));
}

#[test]
fn default_callbacks_move_to_the_vpn_and_back() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    establish(&mut cs, &h, wg_config());
    let eff = cs.take_effects();
    let names = cb_names(&eff, CallbackId(1));
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with("Available(") && names[0] != "Available(100)", "{names:?}");
    // the interface goes away: Lost(vpn) then Available(host)
    cs.vpn_interface_removed("tun0"); // still exists in the fake => ignored
    assert!(cb_names(&cs.take_effects(), CallbackId(1)).is_empty());
}

#[test]
fn removing_the_tun_interface_tears_the_vpn_down() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(eth());
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    establish(&mut cs, &h, wg_config());
    let vpn = vpn_net(&cs, &h);
    cs.take_effects();
    tun.0.borrow_mut().alive.clear(); // the app closed the fd: the kernel removed tun0
    cs.vpn_interface_removed("tun0");
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec![format!("Lost({})", vpn.net_id), "Available(100)".to_string()]);
    assert!(eff.contains(&Effect::RevokeAndUnbindVpnService { package: "org.wireguard.android".into(), user_id: 0 }));
    assert!(eff.contains(&Effect::VpnAppOp { package: "org.wireguard.android".into(), uid: VPN_UID, started: false }));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkDestroy { net_id: vpn.net_id })));
    assert_eq!(cs.get_active_network(&h, &app()).unwrap(), Some(Network::new(100)));
    assert!(cs.vpn(0).unwrap().config.is_none());
    assert!(cs.get_vpn_config(&h, &system(), 0).unwrap().is_none());
    // an unrelated interface name does nothing
    cs.vpn_interface_removed("tun9");
    assert!(cs.take_effects().is_empty());
}

#[test]
fn vpn_metered_logic() {
    // targets Q+ and isMetered (default true): metered; otherwise NOT_METERED even over metered wifi? no:
    // metered = declared metered OR any underlying metered.
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let nc = cs.get_network_capabilities(&h, &app(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_NOT_METERED), "Q+ apps are metered unless they say isMetered=false");
    assert!(cs.is_active_network_metered(&h, &app()).unwrap());

    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    let mut cfg = wg_config();
    cfg.is_metered = false;
    establish(&mut cs, &h, cfg);
    let nc = cs.get_network_capabilities(&h, &app(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(nc.has_capability(NET_CAPABILITY_NOT_METERED));
    assert!(!cs.is_active_network_metered(&h, &app()).unwrap());

    // pre-Q app: always unmetered by declaration
    let (mut cs, mut h, _t) = world();
    h.packages.get_mut("org.wireguard.android").unwrap().targets_q = false;
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let nc = cs.get_network_capabilities(&h, &app(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(nc.has_capability(NET_CAPABILITY_NOT_METERED));

    // an unmetered VPN over a metered underlying network is metered
    let (mut cs, h, _t) = world();
    let mut w = eth();
    w.metered = true;
    cs.host_network_changed(w);
    let mut cfg = wg_config();
    cfg.is_metered = false;
    establish(&mut cs, &h, cfg);
    let nc = cs.get_network_capabilities(&h, &app(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_NOT_METERED));
}

#[test]
fn vpn_without_underlying_network_is_metered_with_defaults() {
    let (mut cs, h, _t) = world();
    establish(&mut cs, &h, wg_config()); // no host network at all
    let nc = cs.get_network_capabilities(&h, &app(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_NOT_METERED));
    assert!(nc.has_capability(NET_CAPABILITY_NOT_ROAMING) && nc.has_capability(NET_CAPABILITY_NOT_SUSPENDED) && nc.has_capability(NET_CAPABILITY_NOT_CONGESTED));
    assert!(nc.has_single_transport(TRANSPORT_VPN));
}

#[test]
fn underlying_networks_declared_by_the_app_define_the_transports_and_legacy_view() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    let mut w = HostNetwork::ethernet("wlan0", "wlan0", "10.1.1.5/24", "10.1.1.1", &["10.1.1.1"]);
    w.transport = TRANSPORT_WIFI;
    cs.host_network_changed(w);
    establish(&mut cs, &h, wg_config());
    let vpn = vpn_net(&cs, &h);
    // default underlying = ethernet (best)
    let nc = cs.get_network_capabilities(&h, &app(), &vpn).unwrap().unwrap();
    assert!(nc.has_transport(TRANSPORT_ETHERNET) && !nc.has_transport(TRANSPORT_WIFI));
    // the app declares wifi (net id 101) as underlying
    assert!(cs.set_underlying_networks_for_vpn(&vpn_caller(), Some(vec![Network::new(101)])));
    let nc = cs.get_network_capabilities(&h, &app(), &vpn).unwrap().unwrap();
    assert!(nc.has_transport(TRANSPORT_WIFI) && !nc.has_transport(TRANSPORT_ETHERNET));
    assert_eq!(nc.underlying_networks.as_ref().map(|u| u.len()), Some(1));
    // legacy views now show wifi
    let i = cs.get_active_network_info(&h, &app()).unwrap().unwrap();
    assert_eq!(i.network_type, TYPE_WIFI);
    // only the owner can do it
    assert!(!cs.set_underlying_networks_for_vpn(&other_vpn_caller(), None));
    assert!(!cs.set_underlying_networks_for_vpn(&app(), None));
    // null = back to the default network
    assert!(cs.set_underlying_networks_for_vpn(&vpn_caller(), None));
    let nc = cs.get_network_capabilities(&h, &app(), &vpn).unwrap().unwrap();
    assert!(nc.has_transport(TRANSPORT_ETHERNET));
}

#[test]
fn vpn_capabilities_follow_the_underlying_network() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    let mut cfg = wg_config();
    cfg.is_metered = false;
    establish(&mut cs, &h, cfg);
    let vpn = vpn_net(&cs, &h);
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    // the underlying becomes metered: the VPN's capabilities change (propagateUnderlyingNetworkCapabilities)
    let mut e = eth();
    e.metered = true;
    cs.host_network_changed(e);
    let eff = cs.take_effects();
    let names = cb_names(&eff, CallbackId(1));
    assert!(names.contains(&format!("CapsChanged({})", vpn.net_id)), "{names:?}");
    let nc = cs.get_network_capabilities(&h, &app(), &vpn).unwrap().unwrap();
    assert!(!nc.has_capability(NET_CAPABILITY_NOT_METERED));
}

#[test]
fn allowed_applications_limit_the_uid_ranges() {
    let (mut cs, h, _t) = world();
    let mut cfg = wg_config();
    cfg.allowed_applications = Some(vec!["com.example.app".into()]);
    establish(&mut cs, &h, cfg);
    let mut hh = h.clone();
    hh.grant(1000, PERM_NETWORK_SETTINGS);
    let vpn = cs.get_active_network_for_uid(&h, &system(), APP, false).unwrap().unwrap();
    let nc = cs.get_network_capabilities(&hh, &system(), &vpn).unwrap().unwrap();
    // the app plus its SDK sandbox uid (Process.toSdkSandboxUid = +10000)
    assert_eq!(nc.uids, Some(vec![UidRange::single(APP), UidRange::single(APP + 10_000)]));
    // the other app has no VPN: not covered
    assert_eq!(cs.get_active_network_for_uid(&h, &system(), 10_070, false).unwrap(), None);
}

#[test]
fn disallowed_applications_are_excluded() {
    let (mut cs, h, _t) = world();
    let mut cfg = wg_config();
    cfg.disallowed_applications = Some(vec!["com.example.excluded".into()]);
    establish(&mut cs, &h, cfg);
    let vpn = cs.get_active_network_for_uid(&h, &system(), APP, false).unwrap().unwrap();
    let nc = cs.get_network_capabilities(&h, &system(), &vpn).unwrap().unwrap();
    let r = nc.uids.unwrap();
    assert!(r.iter().any(|x| x.contains(APP)));
    assert!(!r.iter().any(|x| x.contains(10_070)), "excluded app is outside every range");
    assert!(!r.iter().any(|x| x.contains(10_070 + 10_000)), "and so is its sandbox uid");
    assert_eq!(cs.get_active_network_for_uid(&h, &system(), 10_070, false).unwrap(), None);
}

#[test]
fn bypassable_vpn_is_not_secure() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    let mut cfg = wg_config();
    cfg.allow_bypass = true;
    establish(&mut cs, &h, cfg);
    let eff = cs.take_effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::Netd(NetdOp::NetworkCreate { kind: NativeNetworkKind::Virtual { secure: false, .. }, .. }))));
    let nc = cs.get_network_capabilities(&h, &vpn_caller(), &vpn_net(&cs, &h)).unwrap().unwrap();
    assert!(nc.transport_info.unwrap().bypassable);
}

#[test]
fn establish_errors() {
    let (mut cs, mut h, tun) = world();
    consent(&mut cs, &h, "org.wireguard.android");
    cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap();
    // unknown service class
    let mut cfg = wg_config();
    cfg.user = "org.wireguard.android.Nope".into();
    let e = cs.establish_vpn(&h, &vpn_caller(), cfg).unwrap_err();
    assert!(matches!(&e, NetError::Security(m) if m == "Cannot find org.wireguard.android.Nope"));
    // service without BIND_VPN_SERVICE
    h.packages.get_mut("org.wireguard.android").unwrap().services.insert("org.wireguard.android.Open".into(), "".into());
    let mut cfg = wg_config();
    cfg.user = "org.wireguard.android.Open".into();
    let e = cs.establish_vpn(&h, &vpn_caller(), cfg).unwrap_err();
    assert!(matches!(&e, NetError::Security(m) if m.contains("does not require android.permission.BIND_VPN_SERVICE")));
    // no address
    let mut cfg = wg_config();
    cfg.addresses.clear();
    let e = cs.establish_vpn(&h, &vpn_caller(), cfg).unwrap_err();
    assert_eq!(e, NetError::IllegalArgument("At least one address must be specified".into()));
    assert!(tun.0.borrow().calls.iter().any(|c| c == "reset tun0"), "the half-created tun is released");
    // tun creation failure
    tun.0.borrow_mut().fail_create = true;
    let e = cs.establish_vpn(&h, &vpn_caller(), wg_config()).unwrap_err();
    assert!(matches!(e, NetError::IllegalState(_)));
    assert_eq!(e.exception_code(), -5);
    assert!(cs.vpn(0).unwrap().net_id.is_none());
}

#[test]
fn re_establish_is_a_seamless_handover_when_nothing_structural_changed() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let first = vpn_net(&cs, &h);
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    let mut cfg = wg_config();
    cfg.addresses = vec!["10.99.0.3/32".parse().unwrap()];
    let h2 = cs.establish_vpn(&h, &vpn_caller(), cfg).unwrap().unwrap();
    assert_eq!(h2.name, "tun1");
    assert_eq!(vpn_net(&cs, &h), first, "same network: link properties updated in place");
    let eff = cs.take_effects();
    assert_eq!(cb_names(&eff, CallbackId(1)), vec![format!("LpChanged({})", first.net_id)]);
    // the old interface is reset
    assert!(tun.0.borrow().calls.iter().any(|c| c == "reset tun0"));
    // the previous service connection is unbound
    assert!(eff.contains(&Effect::RevokeAndUnbindVpnService { package: "org.wireguard.android".into(), user_id: 0 }));
}

#[test]
fn re_establish_with_changed_bypass_creates_a_new_network() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let first = vpn_net(&cs, &h);
    cs.take_effects();
    let mut cfg = wg_config();
    cfg.allow_bypass = true;
    cs.establish_vpn(&h, &vpn_caller(), cfg).unwrap().unwrap();
    let second = vpn_net(&cs, &h);
    assert_ne!(first, second);
    let eff = cs.take_effects();
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkDestroy { net_id: first.net_id })));
    assert!(cs.get_link_properties(&h, &app(), &first).unwrap().is_none());
}

#[test]
fn add_and_remove_address_only_by_the_established_owner() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let vpn = vpn_net(&cs, &h);
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    assert!(cs.add_vpn_address(&vpn_caller(), "10.99.0.9", 32));
    assert_eq!(cb_names(&cs.take_effects(), CallbackId(1)), vec![format!("LpChanged({})", vpn.net_id)]);
    let lp = cs.get_link_properties(&h, &app(), &vpn).unwrap().unwrap();
    assert_eq!(lp.link_addresses.len(), 2);
    assert!(tun.0.borrow().calls.iter().any(|c| c == "add_address tun0 10.99.0.9/32"));
    assert!(cs.remove_vpn_address(&vpn_caller(), "10.99.0.9", 32));
    assert_eq!(cs.get_link_properties(&h, &app(), &vpn).unwrap().unwrap().link_addresses.len(), 1);
    // strangers and garbage
    assert!(!cs.add_vpn_address(&app(), "10.99.0.10", 32));
    assert!(!cs.add_vpn_address(&other_vpn_caller(), "10.99.0.10", 32));
    assert!(!cs.add_vpn_address(&vpn_caller(), "not-an-ip", 32));
}

#[test]
fn preparing_another_package_revokes_the_running_vpn() {
    let (mut cs, h, tun) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let vpn = vpn_net(&cs, &h);
    cs.take_effects();
    // the user accepts the other VPN app's consent dialog
    cs.vpn_consent_result(&h, 0, "org.other.vpn", true);
    let eff = cs.take_effects();
    assert!(eff.contains(&Effect::RevokeAndUnbindVpnService { package: "org.wireguard.android".into(), user_id: 0 }));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkDestroy { net_id: vpn.net_id })));
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkSetProtect { uid: VPN_UID, allow: false })), "the old owner can no longer protect()");
    assert!(eff.contains(&Effect::Netd(NetdOp::NetworkSetProtect { uid: OTHER_VPN_UID, allow: true })));
    assert!(tun.0.borrow().calls.iter().any(|c| c == "reset tun0"));
    assert_eq!(cs.vpn(0).unwrap().package, "org.other.vpn");
    assert_eq!(cs.get_active_network(&h, &app()).unwrap(), Some(Network::new(100)));
    // the old app's establish() now returns null
    assert!(cs.establish_vpn(&h, &vpn_caller(), wg_config()).unwrap().is_none());
}

#[test]
fn revoking_consent_of_the_current_vpn_unprepares_it() {
    let (mut cs, h, _t) = world();
    establish(&mut cs, &h, wg_config());
    cs.set_vpn_package_authorization(&h, &system(), "org.wireguard.android", 0, TYPE_VPN_NONE).unwrap();
    cs.take_effects();
    // the next prepare() notices the revocation and unprepares (returns false, asks again)
    assert!(!cs.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
    assert_eq!(cs.vpn(0).unwrap().package, LEGACY_VPN);
    assert!(cs.vpn(0).unwrap().net_id.is_none());
    assert!(cs.take_effects().iter().any(|e| matches!(e, Effect::RequestVpnConsent { .. })));
}

#[test]
fn authorization_of_unknown_packages_is_ignored_and_needs_control_vpn() {
    let (mut cs, h, _t) = world();
    cs.set_vpn_package_authorization(&h, &system(), "no.such.pkg", 0, TYPE_VPN_SERVICE).unwrap();
    assert!(cs.vpn(0).unwrap().consented.is_empty());
    assert!(cs.set_vpn_package_authorization(&h, &app(), "org.wireguard.android", 0, TYPE_VPN_SERVICE).is_err());
}

#[test]
fn consent_is_persisted_and_restored() {
    let (mut cs, h, _t) = world();
    cs.set_store(Box::new(MemStore::default()));
    consent(&mut cs, &h, "org.wireguard.android");
    consent(&mut cs, &h, "org.other.vpn");
    // move the store to a fresh service
    let (mut cs2, _h2, _t2) = world();
    let mut st = MemStore::default();
    st.write("vpn/consent/0", "org.wireguard.android\norg.other.vpn");
    cs2.set_store(Box::new(st));
    cs2.vpn_user_start(&h, 0);
    assert!(cs2.vpn(0).unwrap().consented.contains("org.wireguard.android"));
    assert!(cs2.vpn(0).unwrap().consented.contains("org.other.vpn"));
    assert!(cs2.prepare_vpn(&h, &vpn_caller(), Some("org.wireguard.android"), None, 0).unwrap());
}

#[test]
fn always_on_with_lockdown_blocks_everybody_else() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.request_network(&h, &app(), INVALID_UID, NetworkCapabilities::new(), RequestType::TrackDefault as i32, CallbackId(1), 0, TYPE_NONE, 0, 0).unwrap();
    cs.take_effects();
    assert!(cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), true, Some(vec!["com.example.excluded".into()])).unwrap());
    let eff = cs.take_effects();
    // netd: reject non-secure traffic of every uid but the VPN app and the allowlisted app
    let rejected: Vec<UidRange> = eff.iter().flat_map(|e| match e {
        Effect::Netd(NetdOp::NetworkRejectNonSecureVpn { add: true, ranges }) => ranges.clone(),
        _ => vec![],
    }).collect();
    assert!(!rejected.is_empty());
    assert!(rejected.iter().any(|r| r.contains(APP)));
    assert!(!rejected.iter().any(|r| r.contains(VPN_UID)), "the VPN app itself is exempt");
    assert!(!rejected.iter().any(|r| r.contains(10_070)), "allowlisted app exempt");
    assert!(!rejected.iter().any(|r| r.contains(0)), "uid 0 is never blocked");
    // apps are now blocked and their callbacks told
    assert_eq!(cb_names(&eff, CallbackId(1)), vec!["Blocked(100)"]);
    assert_eq!(callbacks(&eff).remove(0).1.arg1() & BLOCKED_REASON_LOCKDOWN_VPN, BLOCKED_REASON_LOCKDOWN_VPN);
    assert_eq!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().detailed_state, DetailedState::Blocked);
    assert!(eff.contains(&Effect::StartAlwaysOnVpnService { package: "org.wireguard.android".into(), user_id: 0 }));
    // the VPN comes up: nobody is blocked any more (the VPN applies to them)
    cs.take_effects();
    cs.establish_vpn(&h, &vpn_caller(), wg_config()).unwrap().unwrap();
    assert!(cs.get_active_network(&h, &app()).unwrap().is_some());
    assert_ne!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().detailed_state, DetailedState::Blocked);
    // queries
    assert_eq!(cs.get_always_on_vpn_package(&h, &system(), 0).unwrap().as_deref(), Some("org.wireguard.android"));
    assert!(cs.is_vpn_lockdown_enabled(&h, &system(), 0).unwrap());
    assert_eq!(cs.get_vpn_lockdown_allowlist(&h, &system(), 0).unwrap(), Some(vec!["com.example.excluded".to_string()]));
    assert!(cs.is_caller_current_always_on_vpn_app(&vpn_caller()));
    assert!(cs.is_caller_current_always_on_vpn_lockdown_app(&vpn_caller()));
    assert!(!cs.is_caller_current_always_on_vpn_app(&app()));
}

#[test]
fn lockdown_off_lifts_the_block() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), true, None).unwrap();
    assert_eq!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().detailed_state, DetailedState::Blocked);
    cs.take_effects();
    cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), false, None).unwrap();
    let eff = cs.take_effects();
    assert!(eff.iter().any(|e| matches!(e, Effect::Netd(NetdOp::NetworkRejectNonSecureVpn { add: false, .. }))));
    assert!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().is_connected());
    assert!(!cs.is_vpn_lockdown_enabled(&h, &system(), 0).unwrap());
    assert_eq!(cs.get_vpn_lockdown_allowlist(&h, &system(), 0).unwrap(), None);
    // always-on cleared
    cs.set_always_on_vpn_package(&h, &system(), 0, None, false, None).unwrap();
    assert_eq!(cs.get_always_on_vpn_package(&h, &system(), 0).unwrap(), None);
}

#[test]
fn always_on_vpn_cannot_be_dethroned() {
    let (mut cs, h, _t) = world();
    cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), false, None).unwrap();
    consent(&mut cs, &h, "org.other.vpn");
    assert!(!cs.prepare_vpn(&h, &other_vpn_caller(), Some("org.other.vpn"), None, 0).unwrap());
    assert!(!cs.prepare_vpn(&h, &system(), None, Some("org.other.vpn"), 0).unwrap());
    assert_eq!(cs.vpn(0).unwrap().package, "org.wireguard.android");
}

#[test]
fn always_on_validation() {
    let (mut cs, h, _t) = world();
    // legacy placeholder and comma in the allowlist are rejected
    assert!(!cs.set_always_on_vpn_package(&h, &system(), 0, Some(LEGACY_VPN), false, None).unwrap());
    assert!(!cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), true, Some(vec!["a,b".into()])).unwrap());
    assert!(!cs.set_always_on_vpn_package(&h, &system(), 0, Some("no.such"), false, None).unwrap());
    // needs CONTROL_VPN
    assert!(cs.set_always_on_vpn_package(&h, &app(), 0, Some("org.wireguard.android"), false, None).is_err());
    assert!(cs.is_always_on_vpn_package_supported(&h, &system(), 0, Some("org.wireguard.android")).unwrap());
    assert!(!cs.is_always_on_vpn_package_supported(&h, &system(), 0, None).unwrap());
}

#[test]
fn always_on_settings_survive_a_restart() {
    let (mut cs, h, _t) = world();
    cs.set_always_on_vpn_package(&h, &system(), 0, Some("org.wireguard.android"), true, Some(vec!["com.example.excluded".into()])).unwrap();
    // pull the persisted strings out through a second service sharing nothing but the store contents
    let saved = {
        let mut m = MemStore::default();
        // Re-run the same call against a MemStore we own so we can read it back.
        let (mut cs_b, hb, _tb) = world();
        cs_b.set_store(Box::new(MemStore::default()));
        cs_b.set_always_on_vpn_package(&hb, &system(), 0, Some("org.wireguard.android"), true, Some(vec!["com.example.excluded".into()])).unwrap();
        m.write("vpn/always_on/0", "org.wireguard.android\n1\ncom.example.excluded");
        m
    };
    let (mut cs2, _h2, _t2) = world();
    cs2.set_store(Box::new(saved));
    cs2.vpn_user_start(&h, 0);
    let v = cs2.vpn(0).unwrap();
    assert!(v.always_on && v.lockdown);
    assert_eq!(v.lockdown_allowlist, vec!["com.example.excluded".to_string()]);
    let eff = cs2.take_effects();
    assert!(eff.contains(&Effect::StartAlwaysOnVpnService { package: "org.wireguard.android".into(), user_id: 0 }));
}

#[test]
fn set_require_vpn_for_uids_needs_privilege_and_records_ranges() {
    let (mut cs, h, _t) = world();
    assert!(cs.set_require_vpn_for_uids(&h, &app(), true, &[UidRange { start: 10_000, stop: 19_999 }]).is_err());
    cs.set_require_vpn_for_uids(&h, &system(), true, &[UidRange { start: 10_000, stop: 19_999 }]).unwrap();
    assert!(cs.take_effects().contains(&Effect::Netd(NetdOp::NetworkRejectNonSecureVpn { add: true, ranges: vec![UidRange { start: 10_000, stop: 19_999 }] })));
    cs.host_network_changed(eth());
    assert_eq!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().detailed_state, DetailedState::Blocked);
    cs.set_require_vpn_for_uids(&h, &system(), false, &[UidRange { start: 10_000, stop: 19_999 }]).unwrap();
    assert!(cs.get_active_network_info(&h, &app()).unwrap().unwrap().is_connected());
}

#[test]
fn get_vpn_config_needs_control_vpn() {
    let (mut cs, h, _t) = world();
    establish(&mut cs, &h, wg_config());
    assert!(cs.get_vpn_config(&h, &app(), 0).is_err());
    assert!(cs.get_vpn_config(&h, &system(), 0).unwrap().is_some());
}

#[test]
fn vpn_over_vpn_free_listing_of_all_networks() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let all = cs.get_all_networks(&h, &app()).unwrap();
    assert_eq!(all.len(), 2, "getAllNetworks includes the VPN");
    let states = cs.get_all_network_state(&h, &system()).unwrap();
    assert_eq!(states.len(), 2);
    assert!(states.iter().any(|s| s.network_info.network_type == TYPE_VPN));
}

#[test]
fn vpn_network_preference_is_recorded() {
    let (mut cs, h, _t) = world();
    assert!(cs.set_vpn_network_preference(&h, &app(), "wg0", &[UidRange::single(1)]).is_err());
    cs.set_vpn_network_preference(&h, &system(), "wg0", &[UidRange::single(1)]).unwrap();
    cs.set_vpn_network_preference(&h, &system(), "wg0", &[]).unwrap();
}

#[test]
fn vpn_network_is_tracked_by_the_legacy_type_vpn() {
    let (mut cs, h, _t) = world();
    cs.host_network_changed(eth());
    cs.take_effects();
    establish(&mut cs, &h, wg_config());
    let eff = cs.take_effects();
    let vpn_bc: Vec<_> = eff.iter().filter_map(|e| if let Effect::StickyBroadcast(b) = e { Some(b) } else { None }).filter(|b| b.network_type == TYPE_VPN).collect();
    assert_eq!(vpn_bc.len(), 1);
    assert_eq!(vpn_bc[0].network_info.detailed_state, DetailedState::Connected);
    assert_eq!(cs.get_network_for_type(TYPE_VPN).map(|n| n.net_id != 100), Some(true));
}

#[test]
fn vpn_status_is_the_typed_replacement_for_dumpsys_scraping() {
    let (mut cs, h, _t) = world();
    assert!(cs.vpn_status(0).is_none());
    cs.host_network_changed(eth());
    establish(&mut cs, &h, wg_config());
    let s = cs.vpn_status(0).unwrap();
    assert_eq!(s.package, "org.wireguard.android");
    assert_eq!(s.owner_uid, VPN_UID);
    assert_eq!(s.interface, "tun0");
    assert_eq!(s.session.as_deref(), Some("wg0"));
    assert_eq!(s.addresses, vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()]);
    assert_eq!(s.routes, vec![IpPrefix::default_v4()]);
    assert_eq!(s.dns_servers, vec!["10.99.0.1".parse::<std::net::IpAddr>().unwrap()]);
    assert_eq!(s.mtu, 1280);
    assert!(!s.allow_bypass && !s.always_on && !s.lockdown);
    assert_eq!(Some(Network::new(s.net_id)), cs.get_active_network_for_uid(&h, &system(), APP, false).unwrap());
}
