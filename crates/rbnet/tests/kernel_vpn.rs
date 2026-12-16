//! The VPN routing design checked against a real kernel (in a private network namespace the test
//! creates): a "physical" network on one tun device, an Android VPN on a second one, the ip rules
//! planned by `NetdState` from ConnectivityService's effects, and `RTM_GETROUTE` lookups with
//! uid and fwmark exactly as the kernel would route a socket of that uid carrying that mark.
//!
//! Needs `/dev/net/tun` (module `tun`): skipped when absent. Run it with
//! `tools/vm/run.sh --module tun <test binary>` to exercise it in the rootless VM.

use rbnet::caps::*;
use rbnet::consts::*;
use rbnet::cs::*;
use rbnet::fwmarkd::*;
use rbnet::host::*;
use rbnet::model::*;
use rbnet::rbnetd::Rbnetd;
use rbnet::rtnl::*;
use rbnet::testing::FakeHost;
use rbnet::tun::{ifindex, KernelTun};
use rbnet::vpn::*;

const VPN_APP: i32 = 10_050;
const APP: i32 = 10_123;
const OTHER_USER_APP: i32 = 1_010_123;

fn setup_netns_and_tun() -> Option<(String, u32)> {
    // SAFETY: only changes this thread's network namespace.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
        eprintln!("skipping: no netns: {}", std::io::Error::last_os_error());
        return None;
    }
    if !std::path::Path::new("/dev/net/tun").exists() {
        let _ = std::fs::create_dir_all("/dev/net");
        let c = std::ffi::CString::new("/dev/net/tun").unwrap();
        // SAFETY: mknod of the tun misc device node.
        if unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(10, 200)) } != 0 {
            eprintln!("skipping: no /dev/net/tun");
            return None;
        }
    }
    let h = match KernelTun::open_tun("tun%d") {
        Ok(h) => h,
        Err(e) => {
            eprintln!("skipping: no tun driver: {e}");
            return None;
        }
    };
    let name = h.name.clone();
    // keep the "physical" device alive for the rest of the test
    std::mem::forget(h);
    let idx = ifindex(&name).ok()?;
    Some((name, idx))
}

#[test]
fn uid_range_routing_protect_and_teardown_on_a_real_kernel() {
    let Some((phys, phys_idx)) = setup_netns_and_tun() else { return };
    let mut rt = Rtnl::open().unwrap();
    // The "physical" interface: 192.168.240.2/24, up.
    rt.link_set(phys_idx, Some(1500), Some(true)).unwrap();
    rt.addr(true, phys_idx, &"192.168.240.2/24".parse().unwrap()).unwrap();

    let mut h = FakeHost::new();
    h.add_vpn_app("org.wireguard.android", VPN_APP);
    h.add_app("com.example.app", APP);
    h.grant(SYSTEM_UID, PERM_CONTROL_VPN);
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    let vpn_app = Caller::new(VPN_APP, 7, "org.wireguard.android");

    let mut cs = ConnectivityService::new();
    cs.set_tun_device(Box::new(KernelTun::new()));
    let netd = Rbnetd::new(Box::new(|n| ifindex(n).ok()), true).unwrap();
    let pump = |cs: &mut ConnectivityService| {
        let ops: Vec<NetdOp> = cs.take_effects().into_iter().filter_map(|e| if let Effect::Netd(o) = e { Some(o) } else { None }).collect();
        netd.apply(&ops).unwrap_or_else(|e| panic!("applying {ops:#?}: {e}"));
    };

    // 1. the host network = the physical tun device
    cs.host_network_changed(HostNetwork::ethernet("eth0", &phys, "192.168.240.2/24", "192.168.240.1", &["192.168.240.1"]));
    pump(&mut cs);
    let phys_net = cs.default_net_id().unwrap() as u32;
    let public: std::net::IpAddr = "8.8.8.8".parse().unwrap();
    let lan: std::net::IpAddr = "192.168.240.77".parse().unwrap();
    // before the VPN every uid goes out through the physical interface via the gateway
    let (oif, gw) = rt.route_get(public, Some(APP as u32), 0).unwrap();
    assert_eq!((oif, gw), (phys_idx, Some("192.168.240.1".parse().unwrap())));

    // 2. the VPN comes up: prepare + establish, on a real tun device created by KernelTun
    cs.set_vpn_package_authorization(&h, &sys, "org.wireguard.android", 0, TYPE_VPN_SERVICE).unwrap();
    assert!(cs.prepare_vpn(&h, &vpn_app, Some("org.wireguard.android"), None, 0).unwrap());
    let mut cfg = VpnConfig::new("org.wireguard.android.Vpn");
    cfg.mtu = 1280;
    cfg.addresses.push("10.99.0.2/32".parse().unwrap());
    cfg.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    cfg.dns_servers = Some(vec!["10.99.0.1".into()]);
    let tun = cs.establish_vpn(&h, &vpn_app, cfg).unwrap().expect("tun");
    pump(&mut cs);
    let vpn_idx = ifindex(&tun.name).unwrap();
    assert_ne!(vpn_idx, phys_idx);
    let vpn_net = cs.get_active_network_for_uid(&h, &sys, APP, false).unwrap().unwrap().net_id as u32;
    assert_ne!(vpn_net, phys_net);

    // an ordinary app: its traffic enters the VPN
    assert_eq!(rt.route_get(public, Some(APP as u32), 0).unwrap().0, vpn_idx, "uid-range rule captures the app");
    // the same app when the socket asked for the physical network explicitly: still the VPN (secure VPN)
    assert_eq!(rt.route_get(public, Some(APP as u32), phys_net | FWMARK_EXPLICIT).unwrap().0, vpn_idx);
    // a socket protect()ed by the VPN app (fwmarkd: netId = default network, protected bit): physical
    let protected = phys_net | FWMARK_PROTECTED;
    assert_eq!(rt.route_get(public, Some(VPN_APP as u32), protected).unwrap(), (phys_idx, Some("192.168.240.1".parse().unwrap())));
    // an unprotected socket of the VPN app itself enters the tunnel too (the Java VPN service must protect()!)
    assert_eq!(rt.route_get(public, Some(VPN_APP as u32), 0).unwrap().0, vpn_idx);
    // another Android user is not covered by this user's VPN
    assert_eq!(rt.route_get(public, Some(OTHER_USER_APP as u32), 0).unwrap().0, phys_idx);
    // root (uid 0) is in the VPN range: rbnetd's own sockets would loop into the tunnel unless
    // protected, which is why fwmarkd/dns marks carry the protected bit
    assert_eq!(rt.route_get(public, Some(0), 0).unwrap().0, vpn_idx);
    assert_eq!(rt.route_get(public, Some(0), protected).unwrap().0, phys_idx);
    // the LAN is captured by the default route of the VPN as well (no exclusion): this is the traffic
    // the bridge exemption of rbandroid-vpnd (see the doc) keeps off the tunnel
    assert_eq!(rt.route_get(lan, Some(APP as u32), 0).unwrap().0, vpn_idx);
    // the VPN's own DNS server is reached through the tunnel by system queries (marked with the VPN netId)
    let dns_mark = vpn_net | FWMARK_EXPLICIT | (3 << FWMARK_PERMISSION_SHIFT);
    assert_eq!(rt.route_get("10.99.0.1".parse().unwrap(), Some(0), dns_mark).unwrap().0, vpn_idx);

    // 3. fwmarkd's decisions agree with the kernel's: what mark would a real connect() get?
    let st = netd.state.lock().unwrap();
    let connect_mark = |uid: i32| match process(&st, uid, &FwmarkCommand::new(ON_CONNECT, 0, 0, 0), None, libc::AF_INET, 0, None).unwrap() {
        MarkAction::Set(m) => m,
        _ => unreachable!(),
    };
    assert_eq!(Mark(connect_mark(APP)).net_id(), phys_net, "secure VPN: connect() marks the default network");
    // ...and routing with that mark still goes through the VPN (the uid rule wins, unprotected)
    assert_eq!(rt.route_get(public, Some(APP as u32), connect_mark(APP)).unwrap().0, vpn_idx);
    let protect_mark = match process(&st, VPN_APP, &FwmarkCommand::new(PROTECT_FROM_VPN, 0, 0, 0), None, libc::AF_INET, connect_mark(VPN_APP), None).unwrap() {
        MarkAction::Set(m) => m,
        _ => unreachable!(),
    };
    assert_eq!(rt.route_get(public, Some(VPN_APP as u32), protect_mark).unwrap().0, phys_idx, "after protect() the VPN app's socket bypasses the VPN");
    drop(st);

    // 4. the VPN goes away (the app closed its tun fd): the rules vanish, traffic is physical again
    drop(tun);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let name = cs.vpn(0).and_then(|v| v.interface.clone());
    if let Some(n) = name {
        cs.vpn_interface_removed(&n);
    }
    pump(&mut cs);
    netd.refresh().unwrap();
    assert_eq!(rt.route_get(public, Some(APP as u32), 0).unwrap().0, phys_idx);
    let rules = rt.dump_rules(AF_INET).unwrap();
    assert!(rules.iter().all(|r| r.priority != 13000), "no VPN rule is left: {rules:#?}");
}

#[test]
fn bypassable_vpn_lets_explicitly_bound_sockets_out() {
    let Some((phys, phys_idx)) = setup_netns_and_tun() else { return };
    let mut rt = Rtnl::open().unwrap();
    rt.link_set(phys_idx, Some(1500), Some(true)).unwrap();
    rt.addr(true, phys_idx, &"192.168.240.2/24".parse().unwrap()).unwrap();
    let mut h = FakeHost::new();
    h.add_vpn_app("org.wireguard.android", VPN_APP);
    h.grant(SYSTEM_UID, PERM_CONTROL_VPN);
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    let vpn_app = Caller::new(VPN_APP, 7, "org.wireguard.android");
    let mut cs = ConnectivityService::new();
    cs.set_tun_device(Box::new(KernelTun::new()));
    let netd = Rbnetd::new(Box::new(|n| ifindex(n).ok()), true).unwrap();
    let pump = |cs: &mut ConnectivityService| {
        let ops: Vec<NetdOp> = cs.take_effects().into_iter().filter_map(|e| if let Effect::Netd(o) = e { Some(o) } else { None }).collect();
        netd.apply(&ops).unwrap();
    };
    cs.host_network_changed(HostNetwork::ethernet("eth0", &phys, "192.168.240.2/24", "192.168.240.1", &[]));
    pump(&mut cs);
    let phys_net = cs.default_net_id().unwrap() as u32;
    cs.set_vpn_package_authorization(&h, &sys, "org.wireguard.android", 0, TYPE_VPN_SERVICE).unwrap();
    cs.prepare_vpn(&h, &vpn_app, Some("org.wireguard.android"), None, 0).unwrap();
    let mut cfg = VpnConfig::new("org.wireguard.android.Vpn");
    cfg.allow_bypass = true;
    cfg.addresses.push("10.99.0.2/32".parse().unwrap());
    cfg.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    let tun = cs.establish_vpn(&h, &vpn_app, cfg).unwrap().unwrap();
    pump(&mut cs);
    let vpn_idx = ifindex(&tun.name).unwrap();
    let public: std::net::IpAddr = "8.8.8.8".parse().unwrap();
    let vpn_net = cs.get_active_network_for_uid(&h, &sys, APP, false).unwrap().unwrap().net_id as u32;
    // unmarked: VPN
    assert_eq!(rt.route_get(public, Some(APP as u32), 0).unwrap().0, vpn_idx);
    // connect() put the VPN netId in the mark (bypassable): VPN
    assert_eq!(rt.route_get(public, Some(APP as u32), vpn_net).unwrap().0, vpn_idx);
    // an app that explicitly bound a socket to the physical network (Network.bindSocket): bypasses
    assert_eq!(rt.route_get(public, Some(APP as u32), phys_net | FWMARK_EXPLICIT).unwrap().0, phys_idx);
    // split tunnel: a VPN without a default route falls through to the default network
    let _ = tun;
}

#[test]
fn host_traffic_is_forwarded_into_the_vpn_on_a_real_kernel() {
    use rbnet::netd::{HostForwarding, RULE_PRIORITY_HOST_FORWARD};
    let Some((phys, phys_idx)) = setup_netns_and_tun() else { return };
    let mut rt = Rtnl::open().unwrap();
    rt.link_set(phys_idx, Some(1500), Some(true)).unwrap();
    rt.addr(true, phys_idx, &"192.168.240.2/24".parse().unwrap()).unwrap();
    // what rbandroid-vpnd sets in the container: forwarding on, no reverse-path filtering
    for f in ["/proc/sys/net/ipv4/ip_forward", "/proc/sys/net/ipv4/conf/all/rp_filter", &format!("/proc/sys/net/ipv4/conf/{phys}/rp_filter"), "/proc/sys/net/ipv4/conf/default/rp_filter"] {
        let _ = std::fs::write(f, if f.ends_with("ip_forward") { "1" } else { "0" });
    }
    let mut h = FakeHost::new();
    h.add_vpn_app("org.wireguard.android", VPN_APP);
    h.grant(SYSTEM_UID, PERM_CONTROL_VPN);
    let sys = Caller::new(SYSTEM_UID, 1, "android");
    let vpn_app = Caller::new(VPN_APP, 7, "org.wireguard.android");
    let mut cs = ConnectivityService::new();
    cs.set_tun_device(Box::new(KernelTun::new()));
    let netd = Rbnetd::new(Box::new(|n| ifindex(n).ok()), true).unwrap();
    let pump = |cs: &mut ConnectivityService| {
        let ops: Vec<NetdOp> = cs.take_effects().into_iter().filter_map(|e| if let Effect::Netd(o) = e { Some(o) } else { None }).collect();
        netd.apply(&ops).unwrap();
    };
    cs.host_network_changed(HostNetwork::ethernet("eth0", &phys, "192.168.240.2/24", "192.168.240.1", &[]));
    pump(&mut cs);
    cs.set_vpn_package_authorization(&h, &sys, "org.wireguard.android", 0, TYPE_VPN_SERVICE).unwrap();
    cs.prepare_vpn(&h, &vpn_app, Some("org.wireguard.android"), None, 0).unwrap();
    let mut cfg = VpnConfig::new("org.wireguard.android.Vpn");
    cfg.addresses.push("10.99.0.2/32".parse().unwrap());
    cfg.routes.push(RouteInfo::unicast(IpPrefix::default_v4(), None, None));
    let tun = cs.establish_vpn(&h, &vpn_app, cfg).unwrap().unwrap();
    pump(&mut cs);
    let vpn_idx = ifindex(&tun.name).unwrap();
    let public: std::net::IpAddr = "8.8.8.8".parse().unwrap();
    let host_ip: std::net::IpAddr = "192.168.240.1".parse().unwrap();
    let lan: std::net::IpAddr = "192.168.240.77".parse().unwrap();

    // Without the host rules: an app's LAN traffic enters the tunnel (the bug rbandroid-vpnd works around)
    assert_eq!(rt.route_get(lan, Some(APP as u32), 0).unwrap().0, vpn_idx);

    // Turn host forwarding on.
    let ops = netd.state.lock().unwrap().set_host_forwarding(Some(HostForwarding { eth_iface: phys.clone(), bridge_subnet: "192.168.240.0/24".parse().unwrap(), forward: true }));
    rt.apply(&ops).unwrap();
    // 1. the bridge subnet is never tunnelled, for every uid and mark (even the VPN app, even unmarked)
    for uid in [APP, VPN_APP, 0, 1000] {
        assert_eq!(rt.route_get(lan, Some(uid as u32), 0).unwrap().0, phys_idx, "uid {uid}");
    }
    // 2. what the host sends through the container (arriving on the eth interface) enters the VPN
    assert_eq!(rt.route_get_from(public, host_ip, phys_idx, 0).unwrap().0, vpn_idx);
    // 3. the replies coming out of the tunnel to the host go back through the bridge, not into the VPN again
    assert_eq!(rt.route_get_from(host_ip, public, vpn_idx, 0).unwrap().0, phys_idx);
    // 4. the rule set is exactly the planner's
    let rules = rt.dump_rules(AF_INET).unwrap();
    assert!(rules.iter().any(|r| r.priority == RULE_PRIORITY_HOST_FORWARD && r.iif.as_deref() == Some(phys.as_str())));
    for r in netd.state.lock().unwrap().installed_rules() {
        if r.dst.is_some() || r.priority < 6000 {
            assert!(rules.contains(r), "missing in kernel: {r:?}");
        }
    }
    // Turn it off: back to the plain behaviour
    let ops = netd.state.lock().unwrap().set_host_forwarding(None);
    rt.apply(&ops).unwrap();
    assert_eq!(rt.route_get(lan, Some(APP as u32), 0).unwrap().0, vpn_idx);
    drop(tun);
}
