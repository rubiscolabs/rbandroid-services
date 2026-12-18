//! `VpnManager`: the contract the shell and the CLI rely on, over a scripted Android side and a recording host.

use std::sync::{Arc, Mutex};

use rbnet::model::{IpPrefix, LinkAddress, UidRange};
use rbnet::vpn::{VpnScope as NetScope, VpnStatus};
use rbshell_api::vpn::*;
use rbvpn::controller::{Controller, Settings};
use rbvpn::hostnet::RecordingHostNet;
use rbvpn::manager::*;
use rbvpn::prober::FlagProber;
use rbvpn::socks::{GatewayConfig, Listen};

fn status(scope: NetScope) -> VpnStatus {
    VpnStatus {
        user_id: 0,
        package: "com.wireguard.android".into(),
        owner_uid: 10_050,
        net_id: 100,
        interface: "tun0".into(),
        session: Some("wg-test".into()),
        addresses: vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()],
        routes: vec![IpPrefix::default_v4()],
        dns_servers: vec!["10.99.0.1".parse().unwrap()],
        mtu: 1280,
        allow_bypass: false,
        always_on: false,
        lockdown: false,
        scope,
        start_time_ms: 42,
        uid_ranges: vec![UidRange { start: 0, stop: 99_999 }],
        bypassable: false,
        scope_pending: false,
        search_domains: vec![],
    }
}

struct Apps;
impl AppInfo for Apps {
    fn label(&self, p: &str) -> Option<String> {
        (p == "com.wireguard.android").then(|| "WireGuard".to_string())
    }
    fn icon(&self, p: &str) -> Option<String> {
        (p == "com.wireguard.android").then(|| "/icons/wg.png".to_string())
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<Vec<VpnInfo>>>);
impl VpnEvents for Events {
    fn changed(&self, v: &[VpnInfo]) {
        self.0.lock().unwrap().push(v.to_vec());
    }
}

struct Rig {
    back: Arc<FakeBackend>,
    host: RecordingHostNet,
    probe: FlagProber,
    m: Arc<VpnManager>,
    ev: Arc<Events>,
}

fn rig() -> Rig {
    let back = Arc::new(FakeBackend::default());
    back.ifindex.lock().unwrap().insert("tun0".into(), 7);
    back.ifindex.lock().unwrap().insert("tun1".into(), 8);
    let host = RecordingHostNet::with_lan(&[("192.168.1.0/24", 2)]);
    let probe = FlagProber::new(true);
    let st = Settings { probe_ms: 0, verify_probe_ms: 0, ..Settings::default() };
    let c = Controller::new(Box::new(host.clone()), Box::new(probe.clone()), st);
    let m = VpnManager::new(back.clone(), Arc::new(Apps), HostSide::Routes(c));
    let ev = Arc::new(Events::default());
    m.set_events(ev.clone());
    Rig { back, host, probe, m, ev }
}

const ID: &str = "0:com.wireguard.android";

#[test]
fn the_list_describes_each_vpn_for_the_shell() {
    let r = rig();
    assert!(r.m.list().is_empty());
    r.back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    let l = r.m.list();
    assert_eq!(l.len(), 1);
    let v = &l[0];
    assert_eq!((v.id.as_str(), v.package.as_str(), v.label.as_str(), v.icon.as_str()), (ID, "com.wireguard.android", "WireGuard", "/icons/wg.png"));
    assert_eq!((v.session.as_str(), v.interface.as_str(), v.mtu, v.started_ms), ("wg-test", "tun0", 1280, 42));
    assert_eq!(v.addresses, vec!["10.99.0.2/32".to_string()]);
    assert_eq!(v.routes, vec!["0.0.0.0/0".to_string()]);
    assert_eq!(v.dns, vec!["10.99.0.1".parse::<std::net::IpAddr>().unwrap()]);
    assert_eq!((v.scope, v.phase), (VpnScope::AndroidOnly, VpnPhase::AndroidOnly));
    assert_eq!(r.m.get(ID).unwrap(), *v);
    assert!(r.m.get("0:nope").is_none());
}

#[test]
fn the_shell_chooses_system_and_the_host_is_routed_after_the_tunnel_is_verified() {
    let r = rig();
    r.back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    r.m.list();
    assert_eq!(r.m.set_scope(ID, VpnScope::System, Caller::Shell, true), ScopeResult::Applied);
    assert_eq!(r.back.calls.lock().unwrap().last().unwrap(), "set_scope 0 system User remember=true");
    r.m.refresh();
    let v = r.m.get(ID).unwrap();
    assert_eq!((v.scope, v.phase), (VpnScope::System, VpnPhase::Active), "{}", v.problem);
    assert!(r.m.installed().iter().any(|c| c.contains("rule add priority 7100")), "{:?}", r.m.installed());
    // the shell was told (the list changed at least once with phase Active)
    assert!(r.ev.0.lock().unwrap().iter().any(|l| l.iter().any(|v| v.phase == VpnPhase::Active)));
    // back to android-only: by anyone
    assert_eq!(r.m.set_scope(ID, VpnScope::AndroidOnly, Caller::Other, false), ScopeResult::Applied);
    assert_eq!(r.m.get(ID).unwrap().phase, VpnPhase::AndroidOnly);
    assert!(r.host.0.lock().unwrap().rules.is_empty());
}

#[test]
fn another_caller_gets_the_consent_prompt_and_nothing_is_routed() {
    let r = rig();
    *r.back.needs_consent.lock().unwrap() = true;
    r.back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    assert_eq!(r.m.set_scope(ID, VpnScope::System, Caller::Other, true), ScopeResult::ConsentRequested);
    // `remember` is dropped for anybody but the shell
    assert_eq!(r.back.calls.lock().unwrap().last().unwrap(), "set_scope 0 system Unconfirmed remember=false");
    r.m.refresh();
    assert_eq!(r.m.get(ID).unwrap().phase, VpnPhase::AndroidOnly);
    assert!(r.host.commands().is_empty());
    // the user accepts in the shell's prompt: the Android side flips the scope, the manager follows
    r.back.statuses.lock().unwrap()[0].scope = NetScope::System;
    r.m.refresh();
    assert_eq!(r.m.get(ID).unwrap().phase, VpnPhase::Active);
}

#[test]
fn unknown_ids_and_a_host_without_a_host_side_are_refused() {
    let r = rig();
    assert_eq!(r.m.set_scope("0:nope", VpnScope::System, Caller::Shell, false), ScopeResult::UnknownVpn);
    assert_eq!(r.m.set_scope("garbage", VpnScope::System, Caller::Shell, false), ScopeResult::UnknownVpn);
    assert!(!r.m.disconnect("garbage"));
    let back = Arc::new(FakeBackend::default());
    back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    let m = VpnManager::new(back.clone(), Arc::new(NoAppInfo), HostSide::None);
    assert!(matches!(m.set_scope(ID, VpnScope::System, Caller::Shell, false), ScopeResult::Refused(_)));
    assert!(back.calls.lock().unwrap().is_empty(), "the Android side was not even asked");
    assert_eq!(m.set_scope(ID, VpnScope::AndroidOnly, Caller::Other, false), ScopeResult::Applied);
    assert_eq!(m.list()[0].label, "com.wireguard.android", "no label: the package name");
}

#[test]
fn disconnect_asks_the_android_side_and_never_leaves_the_kill_switch_holding() {
    let r = rig();
    r.m.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    r.back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    r.m.set_scope(ID, VpnScope::System, Caller::Shell, false);
    r.m.refresh();
    assert_eq!(r.m.get(ID).unwrap().phase, VpnPhase::Active);
    assert!(r.m.disconnect(ID));
    assert_eq!(r.back.calls.lock().unwrap().last().unwrap(), "disconnect 0");
    assert!(r.m.list().is_empty(), "the user ended it: no ghost, no block");
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.nft.is_none() && g.routes.is_empty(), "the host is direct: {:?}", g.rules);
}

#[test]
fn a_lost_tunnel_under_the_kill_switch_stays_in_the_list_until_the_user_releases_it() {
    let r = rig();
    r.m.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    r.back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    r.m.set_scope(ID, VpnScope::System, Caller::Shell, false);
    r.m.refresh();
    // the app dies: the tun goes away
    r.back.statuses.lock().unwrap().clear();
    let l = r.m.list();
    assert_eq!(l.len(), 1, "a ghost entry holds the block visibly");
    assert_eq!((l[0].id.as_str(), l[0].phase), (ID, VpnPhase::Blocked));
    assert!(l[0].problem.contains("kill switch"), "{}", l[0].problem);
    assert!(r.host.0.lock().unwrap().rules.iter().any(|x| x.priority == 7101));
    // the shell's UI offers "release": android-only on the ghost
    assert_eq!(r.m.set_scope(ID, VpnScope::System, Caller::Shell, false), ScopeResult::Refused("the VPN is gone; release the kill switch first".into()));
    assert_eq!(r.m.set_scope(ID, VpnScope::AndroidOnly, Caller::Other, false), ScopeResult::Applied);
    assert!(r.m.list().is_empty());
    assert!(r.host.0.lock().unwrap().rules.is_empty() && r.host.0.lock().unwrap().nft.is_none());
}

#[test]
fn options_are_validated_applied_and_persisted() {
    let r = rig();
    let path = std::env::temp_dir().join(format!("v{}-opts", std::process::id()));
    let _ = std::fs::remove_file(&path);
    r.m.persist_options(&path);
    assert_eq!(r.m.options(), VpnOptions::default());
    r.m.set_options(VpnOptions { kill_switch: true, block_ipv6: false, exclude: vec!["10.9.0.0/16".into()] }).unwrap();
    assert!(r.m.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec!["0.0.0.0/0".into()] }).is_err());
    assert!(r.m.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec!["zzz".into()] }).is_err());
    assert_eq!(r.m.options().exclude, vec!["10.9.0.0/16".to_string()], "a refused change changes nothing");
    // a second manager reads the file
    let r2 = rig();
    r2.m.persist_options(&path);
    assert_eq!(r2.m.options(), VpnOptions { kill_switch: true, block_ipv6: false, exclude: vec!["10.9.0.0/16".into()] });
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_vpn_that_reappears_with_another_interface_is_followed() {
    let r = rig();
    r.back.statuses.lock().unwrap().push(status(NetScope::System));
    r.m.refresh();
    r.m.refresh();
    assert_eq!(r.m.get(ID).unwrap().phase, VpnPhase::Active);
    let mut s = status(NetScope::System);
    s.interface = "tun1".into();
    s.net_id = 101;
    *r.back.statuses.lock().unwrap() = vec![s];
    r.m.refresh();
    r.m.refresh();
    assert_eq!(r.m.get(ID).unwrap().interface, "tun1");
    assert!(r.host.0.lock().unwrap().routes.iter().all(|x| x.oif == 8), "{:?}", r.host.0.lock().unwrap().routes);
    r.probe.set(false);
    r.m.refresh();
}

#[test]
fn the_gateway_mode_runs_a_socks_server_only_while_the_scope_is_system() {
    let back = Arc::new(FakeBackend::default());
    back.ifindex.lock().unwrap().insert("tun0".into(), 7);
    back.statuses.lock().unwrap().push(status(NetScope::AndroidOnly));
    let path = std::env::temp_dir().join(format!("v{}-gw", std::process::id()));
    let cfg = GatewayConfig { socks: Listen::Unix(path.clone()), dns: Some("127.0.0.1:0".parse().unwrap()), allowed_uid: None, dns_port: 53 };
    let m = VpnManager::new(back.clone(), Arc::new(Apps), HostSide::Gateway(cfg));
    m.refresh();
    assert!(m.gateway().is_none() && !path.exists());
    assert_eq!(m.set_scope(ID, VpnScope::System, Caller::Shell, false), ScopeResult::Applied);
    let (listen, dns) = m.gateway().expect("running");
    assert_eq!(listen, Listen::Unix(path.clone()));
    assert!(dns.is_some());
    assert!(path.exists());
    assert_eq!(m.get(ID).unwrap().phase, VpnPhase::Active);
    m.set_scope(ID, VpnScope::AndroidOnly, Caller::Other, false);
    assert!(m.gateway().is_none());
    assert!(!path.exists(), "the socket is gone with the scope");
}
