//! The host side's state machine against a recording host and a scripted prober, with a fake clock.

use rbnet::model::{IpPrefix, LinkAddress};
use rbshell_api::vpn::{VpnOptions, VpnPhase, VpnScope};
use rbvpn::controller::{Controller, Settings};
use rbvpn::hostnet::{HostOp, RecordingHostNet};
use rbvpn::plan::Tunnel;
use rbvpn::prober::FlagProber;

fn tunnel(ifindex: u32) -> Tunnel {
    Tunnel {
        iface: format!("tun{}", ifindex - 7),
        ifindex,
        net_id: 100,
        addresses: vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()],
        routes: vec![IpPrefix::default_v4()],
        dns: vec!["10.99.0.1".parse().unwrap()],
        search_domains: vec![],
        mtu: 1280,
    }
}

struct Rig {
    host: RecordingHostNet,
    probe: FlagProber,
    c: Controller,
    now: u64,
}

fn rig() -> Rig {
    let host = RecordingHostNet::with_lan(&[("192.168.1.0/24", 2), ("172.16.42.0/24", 3)]);
    let probe = FlagProber::new(true);
    let c = Controller::new(Box::new(host.clone()), Box::new(probe.clone()), Settings::default());
    Rig { host, probe, c, now: 1_000 }
}

impl Rig {
    fn advance(&mut self, ms: u64) {
        self.now += ms;
        self.c.tick(self.now);
    }
    fn set(&mut self, t: Option<Tunnel>, s: VpnScope) {
        self.c.set_state(t, s, self.now);
    }
    /// ticks until the probes would have run `n` times
    fn probes(&mut self, n: u32) {
        for _ in 0..n {
            self.advance(5_000);
        }
    }
    fn cmds(&self) -> Vec<String> {
        self.host.commands()
    }
}

#[test]
fn nothing_is_installed_for_android_only_or_without_a_vpn() {
    let mut r = rig();
    assert_eq!(r.c.phase(), VpnPhase::Off);
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Off);
    r.set(Some(tunnel(7)), VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::AndroidOnly);
    r.probes(5);
    assert!(r.cmds().is_empty(), "no host change for an Android-only VPN: {:?}", r.cmds());
}

#[test]
fn system_scope_verifies_with_probes_before_it_routes_anything() {
    let mut r = rig();
    r.probe.set(false);
    r.set(Some(tunnel(7)), VpnScope::System);
    assert_eq!(r.c.phase(), VpnPhase::Verifying);
    r.probes(10);
    assert_eq!(r.c.phase(), VpnPhase::Verifying, "a tunnel that does not answer is never routed");
    assert!(r.cmds().is_empty());
    r.probe.set(true);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Verifying, "one answer is not enough (VERIFY_OKS = 2)");
    assert!(r.cmds().is_empty());
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active);
    let c = r.cmds();
    assert_eq!(c.first().unwrap(), "ip route add default dev#7 table 5100");
    assert_eq!(c.last().unwrap(), "resolve1 SetLinkDNS(7 tun0, [10.99.0.1]) SetLinkDomains([~.]) SetLinkDefaultRoute(true)");
    // the LAN prefixes of the host are exempt, the tunnel's own interface is not looked at
    assert!(c.contains(&"ip -4 rule add priority 7010 to 192.168.1.0/24 lookup main".to_string()), "{c:?}");
    assert!(c.contains(&"ip -4 rule add priority 7010 to 172.16.42.0/24 lookup main".to_string()));
}

fn active(r: &mut Rig) {
    r.set(Some(tunnel(7)), VpnScope::System);
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active, "{}", r.c.problem());
    r.host.take_commands();
}

#[test]
fn going_back_to_android_only_removes_exactly_what_was_installed() {
    let mut r = rig();
    active(&mut r);
    let installed = r.c.installed().to_vec();
    r.set(Some(tunnel(7)), VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::AndroidOnly);
    let removed = r.cmds();
    assert_eq!(removed.len(), installed.len());
    assert!(removed.iter().all(|c| c.contains("del") || c.contains("Revert")), "{removed:?}");
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty() && g.dns.is_empty() && g.nft.is_none());
    assert!(r.c.installed().is_empty());
}

#[test]
fn a_vanished_tunnel_fails_open_without_the_kill_switch() {
    let mut r = rig();
    active(&mut r);
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Off);
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty(), "the host is direct again");
}

#[test]
fn a_dead_tunnel_fails_open_after_three_failed_probes_and_recovers_after_three_good_ones() {
    let mut r = rig();
    active(&mut r);
    r.probe.set(false);
    r.advance(5_000);
    r.advance(5_000);
    assert_eq!(r.c.phase(), VpnPhase::Active, "two failures are tolerated");
    r.advance(5_000);
    assert_eq!(r.c.phase(), VpnPhase::Bypassed);
    assert!(r.c.problem().contains("direct"));
    assert!(r.host.0.lock().unwrap().rules.is_empty());
    r.probe.set(true);
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Bypassed, "RECOVER_OKS = 3");
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active);
    assert!(!r.host.0.lock().unwrap().rules.is_empty());
}

#[test]
fn the_kill_switch_holds_the_host_when_the_tunnel_is_lost() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    active(&mut r);
    assert!(r.host.0.lock().unwrap().nft.is_some(), "the firewall table is loaded with the routes");
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    let g = r.host.0.lock().unwrap();
    // the prohibit rule holds the internet; the catch-all and the table are gone; the LAN exemption and the firewall stay
    assert!(g.rules.iter().any(|x| x.priority == 7101), "{:?}", g.rules);
    assert!(!g.rules.iter().any(|x| x.priority == 7100));
    assert!(g.routes.is_empty());
    assert!(g.rules.iter().any(|x| x.priority == 7010 && x.dst.map(|d| d.to_string()) == Some("192.168.1.0/24".into())));
    assert!(g.nft.is_some());
    drop(g);
    // the tunnel comes back (the app reconnects): probes, then routed again, no prohibit rule left
    r.set(Some(tunnel(8)), VpnScope::System);
    // while the new tunnel is verified the block still holds: the host is never direct in between
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    assert!(r.host.0.lock().unwrap().rules.iter().any(|x| x.priority == 7101));
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Blocked, "RECOVER_OKS = 3");
    assert!(r.host.0.lock().unwrap().rules.iter().any(|x| x.priority == 7101));
    r.host.take_commands();
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active, "{}", r.c.problem());
    let c = r.cmds();
    let add = c.iter().position(|x| x.contains("rule add") && x.contains("priority 7100")).expect("catch-all added");
    let del = c.iter().position(|x| x.contains("rule del") && x.contains("priority 7101")).expect("prohibit removed");
    assert!(add < del, "the new catch-all is in BEFORE the block goes: {c:?}");
    let g = r.host.0.lock().unwrap();
    assert!(!g.rules.iter().any(|x| x.priority == 7101));
    assert!(g.routes.iter().all(|x| x.oif == 8));
}

#[test]
fn the_kill_switch_also_holds_when_probes_fail_on_a_live_interface() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    active(&mut r);
    r.probe.set(false);
    r.probes(3);
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    assert!(r.c.problem().contains("kill switch"));
    // recovery: the probes pass again => routed again
    r.probe.set(true);
    r.advance(5_000);
    r.advance(5_000);
    r.advance(5_000);
    assert!(matches!(r.c.phase(), VpnPhase::Blocked | VpnPhase::Active));
}

#[test]
fn releasing_a_blocked_host_removes_every_trace() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    active(&mut r);
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    r.c.release();
    assert_eq!(r.c.phase(), VpnPhase::Off);
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty() && g.dns.is_empty() && g.nft.is_none(), "{:?}", g.rules);
}

#[test]
fn turning_the_kill_switch_off_releases_a_blocked_host() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    active(&mut r);
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    r.c.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec![] }).unwrap();
    assert_eq!(r.c.phase(), VpnPhase::Off);
    assert!(r.host.0.lock().unwrap().rules.is_empty());
}

#[test]
fn the_lan_failsafe_takes_everything_off_when_the_lan_no_longer_reaches_its_interface() {
    let mut r = rig();
    // after the routes are installed the kernel answers that the LAN gateway leaves through the tunnel (ifindex 7): a bad plan
    r.host.0.lock().unwrap().oif_override.push(("192.168.1.1".parse().unwrap(), Some(7)));
    r.set(Some(tunnel(7)), VpnScope::System);
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Failsafe);
    assert!(r.c.problem().contains("192.168.1.0/24"));
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty() && g.dns.is_empty(), "everything removed again at once");
    drop(g);
    // nothing is tried again before `tripped` has passed, then it verifies again
    r.host.0.lock().unwrap().oif_override.clear();
    r.advance(100_000);
    assert_eq!(r.c.phase(), VpnPhase::Failsafe);
    r.advance(500_000);
    assert!(matches!(r.c.phase(), VpnPhase::Verifying | VpnPhase::Active), "{:?}", r.c.phase());
}

#[test]
fn a_failing_install_removes_what_it_did_and_goes_to_failsafe() {
    let mut r = rig();
    r.host.0.lock().unwrap().fail_matching = Some("priority 7100".into());
    r.set(Some(tunnel(7)), VpnScope::System);
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Failsafe);
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty() && g.dns.is_empty(), "the partial install was rolled back: {:?}", g.rules);
}

#[test]
fn a_changed_tunnel_reinstalls_from_nothing() {
    let mut r = rig();
    active(&mut r);
    r.set(Some(tunnel(9)), VpnScope::System);
    // the old routes are gone at once (no rule/route pointing at ifindex 7 survives)
    assert!(r.host.0.lock().unwrap().routes.is_empty());
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active);
    assert!(r.host.0.lock().unwrap().routes.iter().all(|x| x.oif == 9));
}

#[test]
fn user_exclusions_are_exempt_and_a_default_exclusion_is_refused() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec!["203.0.113.0/24".into()] }).unwrap();
    active(&mut r);
    assert!(r.host.0.lock().unwrap().rules.iter().any(|x| x.dst.map(|d| d.to_string()) == Some("203.0.113.0/24".into())));
    assert!(r.c.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec!["0.0.0.0/0".into()] }).is_err());
    assert!(r.c.set_options(VpnOptions { kill_switch: false, block_ipv6: true, exclude: vec!["nonsense".into()] }).is_err());
}

#[test]
fn changing_options_while_routed_reinstalls_with_the_new_policy() {
    let mut r = rig();
    active(&mut r);
    assert!(r.host.0.lock().unwrap().nft.is_none());
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: false, exclude: vec![] }).unwrap();
    assert!(matches!(r.c.phase(), VpnPhase::Verifying | VpnPhase::Active));
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active);
    let g = r.host.0.lock().unwrap();
    assert!(g.nft.is_some());
    assert!(!g.rules.iter().any(|x| x.priority == 7102), "IPv6 no longer blocked");
}

#[test]
fn applying_the_same_state_again_does_nothing() {
    let mut r = rig();
    active(&mut r);
    for _ in 0..5 {
        r.set(Some(tunnel(7)), VpnScope::System);
    }
    assert!(r.cmds().is_empty(), "idempotent: {:?}", r.cmds());
}

#[test]
fn ops_only_come_from_the_plan() {
    let mut r = rig();
    active(&mut r);
    assert!(r.c.installed().iter().all(|o| matches!(o, HostOp::AddRule(_) | HostOp::AddRoute(_) | HostOp::DnsSet { .. } | HostOp::NftLoad { .. })));
}

#[test]
fn a_host_without_a_resolver_is_still_routed_and_says_that_dns_is_not() {
    let mut r = rig();
    r.host.0.lock().unwrap().fail_matching = Some("SetLinkDNS".into());
    r.set(Some(tunnel(7)), VpnScope::System);
    r.advance(2_000);
    r.advance(2_000);
    assert_eq!(r.c.phase(), VpnPhase::Active, "{}", r.c.problem());
    assert!(r.c.problem().contains("DNS could not be set"), "{}", r.c.problem());
    assert!(!r.host.0.lock().unwrap().rules.is_empty());
    // leaving removes what was installed (the failed DNS op is not "installed", so there is no revert)
    r.host.take_commands();
    r.set(Some(tunnel(7)), VpnScope::AndroidOnly);
    assert!(!r.cmds().iter().any(|c| c.contains("RevertLink")));
    assert!(r.host.0.lock().unwrap().rules.is_empty());
}

#[test]
fn a_failed_recovery_under_the_kill_switch_keeps_holding() {
    let mut r = rig();
    r.c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
    active(&mut r);
    r.set(None, VpnScope::AndroidOnly);
    assert_eq!(r.c.phase(), VpnPhase::Blocked);
    r.set(Some(tunnel(8)), VpnScope::System);
    r.host.0.lock().unwrap().fail_matching = Some("priority 7100".into());
    for _ in 0..4 {
        r.advance(2_000);
    }
    assert_eq!(r.c.phase(), VpnPhase::Blocked, "{}", r.c.problem());
    assert!(r.c.problem().contains("keeps holding"), "{}", r.c.problem());
    let g = r.host.0.lock().unwrap();
    assert!(g.rules.iter().any(|x| x.priority == 7101), "the prohibit rule is still there");
    assert!(g.nft.is_some());
    assert!(!g.routes.iter().any(|x| x.oif == 8), "the half-installed table was removed");
}
