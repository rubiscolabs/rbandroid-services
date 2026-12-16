//! netd planner (`NetdState`): the ip rules and routes derived from the INetd calls, and the
//! NetworkController decisions (getNetworkForConnect, checkUserNetworkAccess, canProtect).
//! Priorities/layouts: RouteController.h/.cpp, NetworkController.cpp (Android 16 QPR2).

use rbnet::consts::*;
use rbnet::host::*;
use rbnet::model::*;
use rbnet::netd::*;
use rbnet::rtnl::*;
use rbnet::testing::FakeHost;
use rbnet::*;

fn state() -> NetdState {
    // eth0 = 2, wlan0 = 3, tun0 = 7, tun1 = 8
    NetdState::new(Box::new(|n| match n {
        "eth0" => Some(2),
        "wlan0" => Some(3),
        "tun0" => Some(7),
        "tun1" => Some(8),
        _ => None,
    }))
}

fn run(st: &mut NetdState, ops: &[NetdOp]) -> Vec<RtOp> {
    ops.iter().flat_map(|o| st.apply(o)).collect()
}

fn physical(st: &mut NetdState, id: i32, iface: &str, default: bool) -> Vec<RtOp> {
    let mut ops = vec![NetdOp::NetworkCreate { net_id: id, kind: NativeNetworkKind::Physical }, NetdOp::NetworkAddInterface { net_id: id, interface: iface.into() }];
    ops.push(NetdOp::NetworkAddRoute { net_id: id, interface: iface.into(), destination: IpPrefix::default_v4(), next_hop: Some("10.0.0.1".parse().unwrap()), mtu: 0 });
    if default {
        ops.push(NetdOp::NetworkSetDefault { net_id: Some(id) });
    }
    run(st, &ops)
}

fn vpn(st: &mut NetdState, id: i32, iface: &str, secure: bool, ranges: Vec<UidRange>) -> Vec<RtOp> {
    run(
        st,
        &[
            NetdOp::NetworkCreate { net_id: id, kind: NativeNetworkKind::Virtual { secure, exclude_local_routes: false } },
            NetdOp::NetworkAddInterface { net_id: id, interface: iface.into() },
            NetdOp::NetworkAddUidRanges { net_id: id, ranges },
            NetdOp::NetworkAddRoute { net_id: id, interface: iface.into(), destination: IpPrefix::default_v4(), next_hop: None, mtu: 0 },
        ],
    )
}

fn rules(st: &NetdState) -> Vec<&RuleSpec> {
    st.installed_rules().iter().collect()
}

fn has(st: &NetdState, prio: u32, table: u32) -> Vec<&RuleSpec> {
    rules(st).into_iter().filter(|r| r.priority == prio && r.action == RuleAction::ToTable(table)).collect()
}

#[test]
fn priorities_and_offsets_are_netds() {
    assert_eq!(RULE_PRIORITY_VPN_OVERRIDE_SYSTEM, 10000);
    assert_eq!(RULE_PRIORITY_VPN_OVERRIDE_OIF, 11000);
    assert_eq!(RULE_PRIORITY_SECURE_VPN, 13000);
    assert_eq!(RULE_PRIORITY_PROHIBIT_NON_VPN, 14000);
    assert_eq!(RULE_PRIORITY_EXPLICIT_NETWORK, 16000);
    assert_eq!(RULE_PRIORITY_OUTPUT_INTERFACE, 17000);
    assert_eq!(RULE_PRIORITY_IMPLICIT_NETWORK, 23000);
    assert_eq!(RULE_PRIORITY_BYPASSABLE_VPN_NO_LOCAL_EXCLUSION, 24000);
    assert_eq!(RULE_PRIORITY_VPN_FALLTHROUGH, 28000);
    assert_eq!(RULE_PRIORITY_DEFAULT_NETWORK, 31000);
    assert_eq!(RULE_PRIORITY_UNREACHABLE, 32000);
    assert_eq!(ROUTE_TABLE_OFFSET_FROM_INDEX, 1000);
}

#[test]
fn base_rule_is_the_explicit_unreachable() {
    let ops = NetdState::base_rules();
    assert_eq!(ops.len(), 1);
    assert!(matches!(&ops[0], RtOp::AddRule(r) if r.priority == 32000 && r.action == RuleAction::Unreachable));
}

#[test]
fn physical_network_rules_and_routes() {
    let mut st = state();
    let ops = physical(&mut st, 100, "eth0", true);
    let t = 1002; // 1000 + ifindex 2
    // explicit: netId|explicit under mask netId|explicit, iif lo
    let e = has(&st, RULE_PRIORITY_EXPLICIT_NETWORK, t);
    assert_eq!(e.len(), 1);
    assert_eq!((e[0].fwmark, e[0].mask), (100 | FWMARK_EXPLICIT, FWMARK_NET_ID_MASK | FWMARK_EXPLICIT));
    assert_eq!(e[0].iif.as_deref(), Some("lo"));
    // implicit: the socket was marked with the netId at connect() without explicit selection
    let i = has(&st, RULE_PRIORITY_IMPLICIT_NETWORK, t);
    assert_eq!((i[0].fwmark, i[0].mask), (100, FWMARK_NET_ID_MASK | FWMARK_EXPLICIT));
    // default network: unset netId
    let d = has(&st, RULE_PRIORITY_DEFAULT_NETWORK, t);
    assert_eq!((d[0].fwmark, d[0].mask), (0, FWMARK_NET_ID_MASK));
    assert_eq!(d[0].iif, None);
    // output interface rules, including the root override
    assert!(rules(&st).iter().any(|r| r.priority == RULE_PRIORITY_OUTPUT_INTERFACE && r.oif.as_deref() == Some("eth0")));
    assert!(rules(&st).iter().any(|r| r.priority == RULE_PRIORITY_VPN_OVERRIDE_OIF && r.uid_range == Some((0, 0)) && r.oif.as_deref() == Some("eth0")));
    // the route is in the interface's table
    let route = st.installed_routes().iter().next().unwrap();
    assert_eq!((route.table, route.oif, route.dst), (t, 2, IpPrefix::default_v4()));
    assert_eq!(route.gateway, Some("10.0.0.1".parse().unwrap()));
}

#[test]
fn nothing_is_planned_for_an_interface_that_does_not_exist_yet() {
    let mut st = state();
    let ops = physical(&mut st, 100, "ghost0", true);
    assert!(ops.is_empty());
    assert!(st.installed_rules().is_empty());
}

#[test]
fn refresh_plans_when_the_link_appears() {
    use std::sync::{Arc, Mutex};
    let present = Arc::new(Mutex::new(false));
    let p2 = present.clone();
    let mut st = NetdState::new(Box::new(move |n| if n == "eth0" && *p2.lock().unwrap() { Some(2) } else { None }));
    physical(&mut st, 100, "eth0", true);
    assert!(st.installed_rules().is_empty());
    *present.lock().unwrap() = true;
    let ops = st.refresh();
    assert!(!ops.is_empty());
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1002).len(), 1);
    // routes before rules in one plan, and the rules sorted by priority
    let first_rule = ops.iter().position(|o| matches!(o, RtOp::AddRule(_))).unwrap();
    let last_route = ops.iter().rposition(|o| matches!(o, RtOp::AddRoute(_))).unwrap();
    assert!(last_route < first_rule);
    let prios: Vec<u32> = ops.iter().filter_map(|o| if let RtOp::AddRule(r) = o { Some(r.priority) } else { None }).collect();
    let mut sorted = prios.clone();
    sorted.sort();
    assert_eq!(prios, sorted);
}

#[test]
fn default_network_switch_moves_the_default_rule() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    physical(&mut st, 101, "wlan0", false);
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1002).len(), 1);
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1003).len(), 0);
    let ops = st.apply(&NetdOp::NetworkSetDefault { net_id: Some(101) });
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1002).len(), 0);
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1003).len(), 1);
    // exactly one delete and one add
    assert_eq!(ops.iter().filter(|o| matches!(o, RtOp::DelRule(r) if r.priority == 31000)).count(), 1);
    assert_eq!(ops.iter().filter(|o| matches!(o, RtOp::AddRule(r) if r.priority == 31000)).count(), 1);
    // idempotent
    assert!(st.apply(&NetdOp::NetworkSetDefault { net_id: Some(101) }).is_empty());
    // no default at all
    st.apply(&NetdOp::NetworkSetDefault { net_id: None });
    assert!(rules(&st).iter().all(|r| r.priority != 31000));
}

#[test]
fn destroy_removes_everything_of_the_network() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    let ops = st.apply(&NetdOp::NetworkDestroy { net_id: 100 });
    assert!(st.installed_rules().is_empty());
    assert!(st.installed_routes().is_empty());
    assert!(ops.iter().any(|o| matches!(o, RtOp::DelRoute(_))));
    assert!(ops.iter().filter(|o| matches!(o, RtOp::DelRule(_))).count() >= 4);
    assert_eq!(st.default_network(), None);
}

#[test]
fn secure_vpn_rules() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    vpn(&mut st, 101, "tun0", true, vec![UidRange { start: 0, stop: 99_999 }]);
    let t = 1007;
    // uid range rule: not protected from the VPN, any netId/explicit
    let r = has(&st, RULE_PRIORITY_SECURE_VPN, t);
    let uid_rule = r.iter().find(|r| r.uid_range.is_some()).unwrap();
    assert_eq!(uid_rule.uid_range, Some((0, 99_999)));
    assert_eq!((uid_rule.fwmark, uid_rule.mask), (0, FWMARK_PROTECTED));
    assert_eq!(uid_rule.iif.as_deref(), Some("lo"));
    // system-permission rule for this netId
    let sys = r.iter().find(|r| r.uid_range.is_none()).unwrap();
    assert_eq!(sys.fwmark, 101 | (3 << 18));
    assert_eq!(sys.mask, FWMARK_NET_ID_MASK | (3 << 18));
    // no fallthrough for a secure VPN, and the VPN's route is in its own table
    assert!(rules(&st).iter().all(|r| r.priority != RULE_PRIORITY_VPN_FALLTHROUGH));
    assert!(st.installed_routes().iter().any(|r| r.table == t && r.dst == IpPrefix::default_v4()));
    // the uid rule precedes every physical network rule
    assert!(RULE_PRIORITY_SECURE_VPN < RULE_PRIORITY_EXPLICIT_NETWORK);
    assert!(RULE_PRIORITY_SECURE_VPN < RULE_PRIORITY_DEFAULT_NETWORK);
}

#[test]
fn bypassable_vpn_rules_and_fallthrough() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    vpn(&mut st, 101, "tun0", false, vec![UidRange { start: 10_000, stop: 19_999 }]);
    let r = has(&st, RULE_PRIORITY_BYPASSABLE_VPN_NO_LOCAL_EXCLUSION, 1007);
    let uid_rule = r.iter().find(|r| r.uid_range.is_some()).unwrap();
    // bypassable: sockets that explicitly chose another network are not captured
    assert_eq!((uid_rule.fwmark, uid_rule.mask), (0, FWMARK_PROTECTED | FWMARK_EXPLICIT));
    // split tunnel: packets carrying the VPN netId fall through to the default network's table
    let ft = has(&st, RULE_PRIORITY_VPN_FALLTHROUGH, 1002);
    assert_eq!(ft.len(), 1);
    assert_eq!((ft[0].fwmark, ft[0].mask), (101, FWMARK_NET_ID_MASK));
    // when the default changes the fallthrough follows
    physical(&mut st, 102, "wlan0", false);
    st.apply(&NetdOp::NetworkSetDefault { net_id: Some(102) });
    assert_eq!(has(&st, RULE_PRIORITY_VPN_FALLTHROUGH, 1003).len(), 1);
    assert_eq!(has(&st, RULE_PRIORITY_VPN_FALLTHROUGH, 1002).len(), 0);
}

#[test]
fn uid_range_changes_replan_the_rules() {
    let mut st = state();
    vpn(&mut st, 101, "tun0", true, vec![UidRange { start: 10_000, stop: 10_999 }]);
    st.apply(&NetdOp::NetworkAddUidRanges { net_id: 101, ranges: vec![UidRange { start: 20_000, stop: 20_999 }] });
    let n = |st: &NetdState| rules(st).iter().filter(|r| r.priority == 13000 && r.uid_range.is_some()).count();
    assert_eq!(n(&st), 2);
    let ops = st.apply(&NetdOp::NetworkRemoveUidRanges { net_id: 101, ranges: vec![UidRange { start: 10_000, stop: 10_999 }] });
    assert_eq!(n(&st), 1);
    assert_eq!(ops.len(), 1);
    // adjacent ranges are merged into one rule
    st.apply(&NetdOp::NetworkAddUidRanges { net_id: 101, ranges: vec![UidRange { start: 21_000, stop: 21_999 }] });
    assert_eq!(n(&st), 1);
    assert_eq!(st.uid_ranges(101), vec![UidRange { start: 20_000, stop: 21_999 }]);
}

#[test]
fn lockdown_prohibit_rules() {
    let mut st = state();
    let ops = st.apply(&NetdOp::NetworkRejectNonSecureVpn { add: true, ranges: vec![UidRange { start: 1, stop: 10_049 }, UidRange { start: 10_051, stop: 99_999 }] });
    assert_eq!(ops.len(), 2);
    let r = rules(&st);
    assert!(r.iter().all(|r| r.priority == RULE_PRIORITY_PROHIBIT_NON_VPN && r.action == RuleAction::Prohibit && r.mask == FWMARK_PROTECTED));
    st.apply(&NetdOp::NetworkRejectNonSecureVpn { add: false, ranges: vec![UidRange { start: 1, stop: 10_049 }] });
    assert_eq!(st.installed_rules().len(), 1);
}

#[test]
fn route_updates_and_removal() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    let ops = st.apply(&NetdOp::NetworkAddRoute { net_id: 100, interface: "eth0".into(), destination: "192.168.5.0/24".parse().unwrap(), next_hop: None, mtu: 1400 });
    assert_eq!(ops.len(), 1);
    assert!(matches!(&ops[0], RtOp::AddRoute(r) if r.mtu == Some(1400) && r.table == 1002));
    // duplicate add: nothing
    assert!(st.apply(&NetdOp::NetworkAddRoute { net_id: 100, interface: "eth0".into(), destination: "192.168.5.0/24".parse().unwrap(), next_hop: None, mtu: 1400 }).is_empty());
    let ops = st.apply(&NetdOp::NetworkRemoveRoute { net_id: 100, interface: "eth0".into(), destination: "192.168.5.0/24".parse().unwrap(), next_hop: None });
    assert!(matches!(&ops[0], RtOp::DelRoute(_)));
}

#[test]
fn resolver_configuration_is_stored_per_network() {
    let mut st = state();
    st.apply(&NetdOp::NetworkCreate { net_id: 100, kind: NativeNetworkKind::Physical });
    st.apply(&NetdOp::SetResolverConfiguration { net_id: 100, servers: vec!["1.1.1.1".parse().unwrap()], domains: vec!["lan".into()] });
    let c = st.resolver_config(100).unwrap();
    assert_eq!(c.servers, vec!["1.1.1.1".parse::<std::net::IpAddr>().unwrap()]);
    assert_eq!(c.domains, vec!["lan".to_string()]);
    assert!(st.resolver_config(101).is_none());
    st.apply(&NetdOp::NetworkDestroy { net_id: 100 });
    assert!(st.resolver_config(100).is_none());
}

// ---- NetworkController decisions ----

#[test]
fn network_for_connect_and_user() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    vpn(&mut st, 101, "tun0", true, vec![UidRange { start: 10_000, stop: 19_999 }]);
    // secure VPN: connect() marks the default network (the uid rules do the capturing)...
    assert_eq!(st.network_for_connect(10_500), 100);
    // ...but getNetworkForUser (SELECT_FOR_USER) returns the VPN
    assert_eq!(st.network_for_user(10_500), 101);
    assert_eq!(st.network_for_user(20_500), 100);
    // a bypassable VPN is put in the mark at connect()
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    vpn(&mut st, 101, "tun0", false, vec![UidRange { start: 10_000, stop: 19_999 }]);
    assert_eq!(st.network_for_connect(10_500), 101);
    assert_eq!(st.network_for_connect(20_500), 100);
}

#[test]
fn permissions_of_uids() {
    let mut st = state();
    assert_eq!(st.permission_for_user(1000), PERMISSION_SYSTEM);
    assert_eq!(st.permission_for_user(0), PERMISSION_SYSTEM);
    assert_eq!(st.permission_for_user(10_500), PERMISSION_NONE);
    st.set_uid_permission(10_500, PERMISSION_NETWORK);
    assert_eq!(st.permission_for_user(10_500), PERMISSION_NETWORK);
    st.set_uid_permission(10_500, PERMISSION_SYSTEM);
    assert_eq!(st.permission_for_user(10_500), PERMISSION_SYSTEM);
    st.set_uid_permission(10_500, PERMISSION_NONE);
    assert_eq!(st.permission_for_user(10_500), PERMISSION_NONE);
}

#[test]
fn check_user_network_access() {
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    vpn(&mut st, 101, "tun0", true, vec![UidRange { start: 10_000, stop: 10_999 }]);
    assert_eq!(st.check_user_network_access(10_500, 999), -libc::ENONET);
    assert_eq!(st.check_user_network_access(-1, 100), -libc::EREMOTEIO);
    // system uids use whatever
    assert_eq!(st.check_user_network_access(1000, 101), 0);
    // a VPN only applies to its uids
    assert_eq!(st.check_user_network_access(10_500, 101), 0);
    assert_eq!(st.check_user_network_access(20_500, 101), -libc::EPERM);
    // an app under a *secure* VPN may not select the physical network unless it can protect
    assert_eq!(st.check_user_network_access(10_500, 100), -libc::EPERM);
    st.apply(&NetdOp::NetworkSetProtect { uid: 10_500, allow: true });
    assert_eq!(st.check_user_network_access(10_500, 100), 0);
    // an app outside the VPN selects the physical network freely
    assert_eq!(st.check_user_network_access(20_500, 100), 0);
}

#[test]
fn can_protect_follows_set_protect_allow() {
    let mut st = state();
    assert!(!st.can_protect(10_050));
    st.apply(&NetdOp::NetworkSetProtect { uid: 10_050, allow: true });
    assert!(st.can_protect(10_050));
    st.apply(&NetdOp::NetworkSetProtect { uid: 10_050, allow: false });
    assert!(!st.can_protect(10_050));
    assert!(st.can_protect(1000), "system apps can always protect");
    st.apply(&NetdOp::NetworkSetProtect { uid: -1, allow: true }); // a missing owner uid is ignored
    assert!(!st.can_protect(-1));
}

// ---- the whole chain: ConnectivityService effects -> netd plan ----

#[test]
fn connectivity_service_effects_drive_the_planner() {
    let mut h = FakeHost::new();
    h.add_vpn_app("org.wireguard.android", 10_050);
    h.grant(1000, PERM_CONTROL_VPN);
    let mut cs = ConnectivityService::new();
    cs.set_tun_device(Box::new(rbnet::tun::SharedFakeTun::default()));
    let mut st = state();
    let mut apply = |cs: &mut ConnectivityService, st: &mut NetdState| -> Vec<RtOp> {
        cs.take_effects().into_iter().filter_map(|e| if let Effect::Netd(o) = e { Some(o) } else { None }).flat_map(|o| st.apply(&o)).collect()
    };
    cs.host_network_changed(HostNetwork::ethernet("eth0", "eth0", "192.168.240.112/24", "192.168.240.1", &["192.168.240.1"]));
    apply(&mut cs, &mut st);
    let eth_net = cs.default_net_id().unwrap();
    assert_eq!(has(&st, RULE_PRIORITY_DEFAULT_NETWORK, 1002).len(), 1);
    assert!(st.installed_routes().iter().any(|r| r.table == 1002 && r.dst.prefix_length() == 0 && r.gateway.is_some()));
    assert_eq!(st.resolver_config(eth_net).unwrap().servers.len(), 1);
    // the VPN
    let sys = Caller::new(1000, 1, "android");
    cs.set_vpn_package_authorization(&h, &sys, "org.wireguard.android", 0, 1).unwrap();
    let vpn_app = Caller::new(10_050, 7, "org.wireguard.android");
    assert!(cs.prepare_vpn(&h, &vpn_app, Some("org.wireguard.android"), None, 0).unwrap());
    let mut cfg = rbnet::vpn::VpnConfig::new("org.wireguard.android.Vpn");
    cfg.addresses.push("10.99.0.2/32".parse().unwrap());
    cfg.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    cfg.dns_servers = Some(vec!["10.99.0.1".into()]);
    cs.establish_vpn(&h, &vpn_app, cfg).unwrap().unwrap();
    // tun0 has index 7 in this test's world
    apply(&mut cs, &mut st);
    let vpn_net = cs.get_active_network_for_uid(&h, &sys, 10_123, false).unwrap().unwrap().net_id;
    assert_ne!(vpn_net, eth_net);
    assert!(st.can_protect(10_050), "prepare allowed the VPN app to protect() sockets");
    assert_eq!(st.network_for_user(10_123), vpn_net);
    assert_eq!(st.network_for_connect(10_123), eth_net, "secure VPN: connect() marks the default network");
    assert!(rules(&st).iter().any(|r| r.priority == RULE_PRIORITY_SECURE_VPN && r.uid_range == Some((0, 99_999))));
    assert_eq!(st.resolver_config(vpn_net).unwrap().servers, vec!["10.99.0.1".parse::<std::net::IpAddr>().unwrap()]);
    // VPN gone: its rules go with it
    cs.set_vpn_package_authorization(&h, &sys, "org.wireguard.android", 0, -1).unwrap();
    cs.prepare_vpn(&h, &vpn_app, Some("org.wireguard.android"), None, 0).unwrap();
    apply(&mut cs, &mut st);
    assert!(rules(&st).iter().all(|r| r.priority != RULE_PRIORITY_SECURE_VPN));
    assert!(!st.can_protect(10_050));
}

#[test]
fn host_forwarding_rules() {
    use rbnet::netd::*;
    let mut st = state();
    physical(&mut st, 100, "eth0", true);
    // no VPN: no host rules, even when configured
    let fwd = HostForwarding { eth_iface: "eth0".into(), bridge_subnet: "192.168.240.0/24".parse().unwrap(), forward: true };
    assert!(st.set_host_forwarding(Some(fwd.clone())).is_empty());
    vpn(&mut st, 101, "tun0", true, vec![UidRange { start: 0, stop: 99_999 }]);
    let r = rules(&st);
    let at = |p: u32| r.iter().find(|x| x.priority == p).map(|x| (**x).clone());
    // bridge exemption: to the bridge subnet, locally generated, main table
    let b = at(RULE_PRIORITY_HOST_BRIDGE).unwrap();
    assert_eq!((b.action, b.iif.as_deref(), b.dst), (RuleAction::ToTable(254), Some("lo"), Some("192.168.240.0/24".parse().unwrap())));
    // replies from the tunnel to the bridge
    let back = at(RULE_PRIORITY_HOST_BACK).unwrap();
    assert_eq!((back.action, back.iif.as_deref()), (RuleAction::ToTable(254), Some("tun0")));
    // forward: from eth into the VPN table, and refuse otherwise
    let f = at(RULE_PRIORITY_HOST_FORWARD).unwrap();
    assert_eq!((f.action, f.iif.as_deref(), f.dst), (RuleAction::ToTable(1007), Some("eth0"), None));
    assert_eq!(at(RULE_PRIORITY_HOST_FORWARD_BLOCK).unwrap().action, RuleAction::Unreachable);
    // all of them precede netd's own rules
    assert!(RULE_PRIORITY_HOST_FORWARD_BLOCK < RULE_PRIORITY_VPN_OVERRIDE_SYSTEM);
    // without `forward` only the bridge exemption stays
    let ops = st.set_host_forwarding(Some(HostForwarding { forward: false, ..fwd }));
    assert_eq!(ops.len(), 3);
    assert_eq!(rules(&st).iter().filter(|x| x.priority < 6000).count(), 1);
    // switching it off removes everything
    st.set_host_forwarding(None);
    assert_eq!(rules(&st).iter().filter(|x| x.priority < 6000).count(), 0);
    // the VPN going away takes the rules with it
    st.set_host_forwarding(Some(HostForwarding { eth_iface: "eth0".into(), bridge_subnet: "192.168.240.0/24".parse().unwrap(), forward: true }));
    st.apply(&NetdOp::NetworkDestroy { net_id: 101 });
    assert_eq!(rules(&st).iter().filter(|x| x.priority < 6000).count(), 0);
}
