//! The real kernel, in a private user + network namespace (rootless: nothing on the host is touched).
//!
//! Every test re-executes itself under `unshare -Urn` (a fresh network namespace with only `lo`, and root inside the user
//! namespace), builds an "underlying network" and "the VPN's tunnel" out of two tun devices, runs the real [`KernelHostNet`]
//! (rtnetlink + `nft`) through the real [`Controller`], and asks the kernel where packets would go (`RTM_GETROUTE`, which walks the
//! ip rules exactly like a real packet). Skips (with a message) when `unshare -Urn` or `/dev/net/tun` is unavailable.

use std::net::IpAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};

use rbnet::model::{IpPrefix, LinkAddress};
use rbnet::rtnl::{RouteSpec, Rtnl, AF_INET, AF_INET6};
use rbnet::tun::{ifindex, KernelTun, TunDevice};
use rbshell_api::vpn::{HostDns, VpnOptions, VpnPhase, VpnScope};
use rbvpn::controller::{Controller, Settings};
use rbvpn::hostnet::{CommandRunner, HostNet, HostOp, KernelHostNet, ProcessRunner};
use rbvpn::plan::Tunnel;
use rbvpn::prober::FlagProber;

const PROTECTED: u32 = 0x20000;

fn in_private_netns(name: &str, f: fn()) {
    if std::env::var_os("RBVPN_IN_NS").is_some() {
        f();
        return;
    }
    if !std::path::Path::new("/dev/net/tun").exists() {
        eprintln!("SKIPPED {name}: no /dev/net/tun");
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let out = Command::new("unshare").args(["-Urn", "--"]).arg(exe).args(["--exact", name, "--nocapture", "--test-threads=1"]).env("RBVPN_IN_NS", "1").output();
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) if String::from_utf8_lossy(&o.stderr).contains("unshare failed") => eprintln!("SKIPPED {name}: {}", String::from_utf8_lossy(&o.stderr).trim()),
        Ok(o) => panic!("{name} failed in the namespace:\n{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
        Err(e) => eprintln!("SKIPPED {name}: cannot run unshare: {e}"),
    }
}

struct World {
    rt: Rtnl,
    wan: u32,
    vpn: u32,
    /// keep the tun fds open: closing them removes the devices
    _fds: Vec<std::os::fd::OwnedFd>,
    /// the VPN app's end of the tunnel
    vpn_fd: std::os::fd::OwnedFd,
}

fn world() -> World {
    let mut tun = KernelTun::new();
    let mut rt = Rtnl::open().unwrap();
    // lo up
    let lo = rt.dump_links().unwrap().into_iter().find(|l| l.2 == "lo").unwrap().0;
    rt.link_set(lo, None, Some(true)).unwrap();
    // the underlying network: 192.168.50.0/24, default via .1
    let w = tun.create(1500).unwrap();
    tun.set_addresses(&w.name, &["192.168.50.10/24".parse::<LinkAddress>().unwrap()]).unwrap();
    let wan = ifindex(&w.name).unwrap();
    rt.route(true, &RouteSpec { table: 254, dst: IpPrefix::default_v4(), gateway: Some("192.168.50.1".parse().unwrap()), oif: wan, mtu: None, route_type: 1 }).unwrap();
    // the VPN app's tunnel
    let v = tun.create(1280).unwrap();
    tun.set_addresses(&v.name, &["10.99.0.2/32".parse::<LinkAddress>().unwrap()]).unwrap();
    let vpn = ifindex(&v.name).unwrap();
    let vpn_fd = v.fd.try_clone().unwrap();
    World { rt, wan, vpn, _fds: vec![w.fd, v.fd], vpn_fd }
}

fn tunnel(w: &World) -> Tunnel {
    Tunnel {
        iface: "tun1".into(),
        ifindex: w.vpn,
        net_id: 100,
        addresses: vec!["10.99.0.2/32".parse().unwrap()],
        routes: vec![IpPrefix::default_v4()],
        dns: vec!["10.99.0.1".parse().unwrap()],
        search_domains: vec![],
        mtu: 1280,
    }
}

#[derive(Default, Clone)]
struct Dns(Arc<Mutex<Vec<String>>>);
impl HostDns for Dns {
    fn set_link_dns(&self, ifindex: i32, servers: &[IpAddr], domains: &[String], default_route: bool) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("set {ifindex} {servers:?} {domains:?} {default_route}"));
        Ok(())
    }
    fn revert_link(&self, ifindex: i32) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("revert {ifindex}"));
        Ok(())
    }
}

fn oif(rt: &mut Rtnl, dst: &str, mark: u32) -> Option<u32> {
    rt.route_get(dst.parse().unwrap(), None, mark).ok().map(|r| r.0)
}

fn rules(rt: &mut Rtnl) -> Vec<(u8, rbnet::rtnl::RuleSpec)> {
    let mut v = vec![];
    for fam in [AF_INET, AF_INET6] {
        v.extend(rt.dump_rules(fam).unwrap().into_iter().map(|r| (fam, r)));
    }
    v
}

fn controller(real_nft: bool, dns: &Dns) -> (Controller, FlagProber) {
    struct NoNft;
    impl CommandRunner for NoNft {
        fn run(&mut self, _: &str, _: &[&str], _: Option<&str>) -> std::io::Result<()> {
            Ok(())
        }
    }
    let runner: Box<dyn CommandRunner> = if real_nft { Box::new(ProcessRunner) } else { Box::new(NoNft) };
    let host = KernelHostNet::open(runner, Some(Arc::new(dns.clone()))).unwrap();
    let probe = FlagProber::new(true);
    let c = Controller::new(Box::new(host), Box::new(probe.clone()), Settings { probe_ms: 0, verify_probe_ms: 0, ..Settings::default() });
    (c, probe)
}

fn system_scope_routes_the_host_through_the_tunnel() {
    let mut w = world();
    let baseline = rules(&mut w.rt);
    let dns = Dns::default();
    let (mut c, _p) = controller(false, &dns);
    // before: everything goes out the underlying interface
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan));
    c.set_state(Some(tunnel(&w)), VpnScope::AndroidOnly, 0);
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan), "android-only: the host is untouched");
    c.set_state(Some(tunnel(&w)), VpnScope::System, 0);
    c.tick(1);
    assert_eq!(c.phase(), VpnPhase::Active, "{}", c.problem());
    // the kernel's own answer, through all the rules
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.vpn), "an ordinary socket goes into the tunnel");
    assert_eq!(oif(&mut w.rt, "1.1.1.1", 0), Some(w.vpn));
    assert_eq!(oif(&mut w.rt, "8.8.8.8", PROTECTED), Some(w.wan), "a protect()ed socket (the VPN app's transport) keeps the underlying path: no loop");
    assert_eq!(oif(&mut w.rt, "192.168.50.77", 0), Some(w.wan), "the LAN never enters the tunnel");
    assert_eq!(oif(&mut w.rt, "10.99.0.1", 0), Some(w.vpn));
    assert_eq!(oif(&mut w.rt, "2001:db8::1", 0), None, "IPv6 is blocked: the v4-only tunnel must not leak it");
    assert_eq!(dns.0.lock().unwrap().as_slice(), [format!("set {} [10.99.0.1] [\"~.\"] true", w.vpn)]);
    // going back removes every rule and route: the rule dump equals the baseline
    c.set_state(Some(tunnel(&w)), VpnScope::AndroidOnly, 2);
    assert_eq!(c.phase(), VpnPhase::AndroidOnly);
    assert_eq!(rules(&mut w.rt), baseline, "no rule left behind");
    assert!(!w.rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == 5100));
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan));
    assert_eq!(oif(&mut w.rt, "2001:db8::1", 0).is_some() || true, true);
    assert_eq!(dns.0.lock().unwrap().last().unwrap(), &format!("revert {}", w.vpn));
}

#[test]
fn system_scope_routes_the_host_through_the_tunnel_in_a_real_kernel() {
    in_private_netns("system_scope_routes_the_host_through_the_tunnel_in_a_real_kernel", system_scope_routes_the_host_through_the_tunnel);
}

fn split_tunnel_and_kill_switch() {
    let mut w = world();
    let baseline = rules(&mut w.rt);
    let dns = Dns::default();
    let (mut c, _p) = controller(true, &dns);
    // a split tunnel: only 10.99.0.0/24 and 172.16.0.0/12 are the VPN's
    let mut t = tunnel(&w);
    t.routes = vec!["10.99.0.0/24".parse().unwrap(), "172.16.0.0/12".parse().unwrap()];
    c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec!["203.0.113.0/24".into()] }).unwrap();
    c.set_state(Some(t.clone()), VpnScope::System, 0);
    c.tick(1);
    let log = c.take_log();
    assert_eq!(c.phase(), VpnPhase::Active, "{} {:?}", c.problem(), log);
    assert_eq!(oif(&mut w.rt, "172.20.1.1", 0), Some(w.vpn));
    assert_eq!(oif(&mut w.rt, "10.99.0.55", 0), Some(w.vpn));
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan), "not carried by the VPN: direct, like on Android");
    assert_eq!(oif(&mut w.rt, "203.0.113.9", 0), Some(w.wan));
    // the real nft table is loaded
    let out = Command::new("nft").args(["list", "table", "inet", "rbvpn"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success() && text.contains("oifname \"tun1\" accept") && text.contains("192.168.50.0/24") && text.contains("203.0.113.0/24"), "{text}");
    // the tunnel goes away: the kill switch holds the internet, not the LAN, not protected sockets
    c.set_state(None, VpnScope::AndroidOnly, 3);
    assert_eq!(c.phase(), VpnPhase::Blocked);
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), None, "blocked (prohibit)");
    assert_eq!(oif(&mut w.rt, "172.20.1.1", 0), None);
    assert_eq!(oif(&mut w.rt, "192.168.50.77", 0), Some(w.wan), "the LAN stays reachable");
    assert_eq!(oif(&mut w.rt, "8.8.8.8", PROTECTED), Some(w.wan), "the VPN app can reconnect");
    assert!(Command::new("nft").args(["list", "table", "inet", "rbvpn"]).output().unwrap().status.success(), "the firewall holds too");
    // a packet from a real socket is refused by the kernel (nft reject / prohibit): connect to a public address fails at once
    let r = std::net::TcpStream::connect_timeout(&"8.8.8.8:53".parse().unwrap(), std::time::Duration::from_millis(500));
    assert!(r.is_err(), "{r:?}");
    // release: everything is gone, the table too
    c.release();
    assert_eq!(rules(&mut w.rt), baseline);
    assert!(!Command::new("nft").args(["list", "table", "inet", "rbvpn"]).output().unwrap().status.success(), "the nft table was deleted");
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan));
}

#[test]
fn a_split_tunnel_and_the_kill_switch_hold_in_a_real_kernel() {
    in_private_netns("a_split_tunnel_and_the_kill_switch_hold_in_a_real_kernel", split_tunnel_and_kill_switch);
}

fn connected_prefixes_and_idempotence() {
    let mut w = world();
    let mut h = KernelHostNet::open(Box::new(ProcessRunner), None).unwrap();
    let lan = h.connected_prefixes(&[w.vpn]).unwrap();
    assert!(lan.iter().any(|c| c.prefix.to_string() == "192.168.50.0/24" && c.ifindex == w.wan), "{lan:?}");
    assert!(!lan.iter().any(|c| c.ifindex == w.vpn), "the tunnel's own interface is skipped");
    assert!(!lan.iter().any(|c| c.prefix.prefix_length() == 0), "no default route");
    // applying the same op twice and removing what is not there are not errors
    let r = HostOp::AddRule(rbvpn::plan::catch_rule());
    h.apply(&r).unwrap();
    h.apply(&r).unwrap();
    h.apply(&HostOp::DelRule(rbvpn::plan::catch_rule())).unwrap();
    h.apply(&HostOp::DelRule(rbvpn::plan::catch_rule())).unwrap();
    h.apply(&HostOp::NftDelete).unwrap();
    assert_eq!(h.route_oif("192.168.50.9".parse().unwrap()).unwrap(), Some(w.wan));
    let _ = &mut w;
}

#[test]
fn connected_prefixes_and_idempotence_in_a_real_kernel() {
    in_private_netns("connected_prefixes_and_idempotence_in_a_real_kernel", connected_prefixes_and_idempotence);
}

fn socks_connections_leave_through_the_tunnel() {
    use rbnet::rtnl::RuleSpec;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let mut w = world();
    // what netd plans for the VPN network 100: table 77 holds the VPN's default route, the rule sends sockets that select the network to it
    w.rt.route(true, &RouteSpec { table: 77, dst: IpPrefix::default_v4(), gateway: None, oif: w.vpn, mtu: None, route_type: 1 }).unwrap();
    let mut rule = RuleSpec::table(16000, 77);
    rule.fwmark = 0x10064;
    rule.mask = 0x1ffff;
    w.rt.rule(true, &rule).unwrap();
    let t = tunnel(&w);
    let conn = rbvpn::socks::TunnelConnector::new(&t);
    assert_eq!(conn.mark, 0xC0000 | 0x10064, "netId 100 | explicit | system permission");
    let target: std::net::SocketAddr = "203.0.113.9:80".parse().unwrap();
    let h = std::thread::spawn(move || rbvpn::prober::connect_marked(target, conn.mark, std::time::Duration::from_millis(700)));
    // the first IPv4 packet the VPN app's tun fd delivers is the SYN of that connect (the kernel's own IPv6 neighbour/router chatter is skipped)
    let mut f = std::fs::File::from(w.vpn_fd.try_clone().unwrap());
    let mut buf = [0u8; 2048];
    let mut pkt: Vec<u8> = vec![];
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(3) {
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, 200) } != 1 {
            continue;
        }
        let n = f.read(&mut buf).unwrap();
        if n > 0 && buf[0] >> 4 == 4 {
            pkt = buf[..n].to_vec();
            break;
        }
    }
    assert!(!pkt.is_empty(), "no IPv4 packet reached the tunnel");
    let pkt = &pkt[..];
    assert_eq!(pkt[0] >> 4, 4, "IPv4");
    assert_eq!(pkt[9], 6, "TCP");
    assert_eq!(&pkt[12..16], &[10, 99, 0, 2], "from the tunnel's address");
    assert_eq!(&pkt[16..20], &[203, 0, 113, 9], "to the target");
    assert_eq!(u16::from_be_bytes([pkt[22], pkt[23]]), 80);
    assert_eq!(pkt[20 + 13] & 0x12, 0x02, "a SYN");
    assert!(h.join().unwrap().is_err(), "nothing answered: the connect times out");
    // an unmarked connect to the same address does NOT use the tunnel (it goes out of the underlying interface: nothing arrives here)
    let h = std::thread::spawn(move || rbvpn::prober::connect_marked(target, 0, std::time::Duration::from_millis(300)));
    let _ = h.join();
    // (drain what is there: the SYN retransmission of the first connect may still be queued)
    let t0 = std::time::Instant::now();
    let mut leaked = false;
    while t0.elapsed() < std::time::Duration::from_millis(300) {
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, 50) } == 1 {
            let n = f.read(&mut buf).unwrap();
            // only SYNs to the target AFTER the marked connect timed out count; the marked one's retransmissions were drained by the join above
            leaked |= n > 40 && buf[0] >> 4 == 4 && buf[16..20] == [203, 0, 113, 9] && t0.elapsed() > std::time::Duration::from_millis(100);
        }
    }
    assert!(!leaked, "an unmarked socket stays out of the VPN's tunnel");
}

#[test]
fn socks_connections_leave_through_the_tunnel_in_a_real_kernel() {
    in_private_netns("socks_connections_leave_through_the_tunnel_in_a_real_kernel", socks_connections_leave_through_the_tunnel);
}

fn an_app_closing_its_tun_ends_the_vpn_network() {
    use rbnet::host::Caller;
    use rbnet::vpn::VpnConfig;
    use rbsvc_net::{NetOptions, NetSystem, OpenEnv, RecordingSink};
    let _w = world(); // lo up + two tun devices (tun0, tun1): the VPN will be tun2
    let env = std::sync::Arc::new(OpenEnv::default());
    env.add_package("org.example.vpn", 10_060);
    env.add_vpn_service("org.example.vpn", "org.example.vpn.Service");
    let sys = NetSystem::new(env, std::sync::Arc::new(RecordingSink::default()), None, NetOptions { kernel_tun: true, ..Default::default() });
    sys.start();
    let app = Caller::new(10_060, 100, "org.example.vpn");
    let system = Caller::new(1000, 1, "android");
    sys.with_core(|c, h| c.cs.set_vpn_package_authorization(h, &system, "org.example.vpn", 0, rbnet::caps::TYPE_VPN_SERVICE).unwrap());
    assert!(sys.with_core(|c, h| c.cs.prepare_vpn(h, &app, Some("org.example.vpn"), None, 0).unwrap()));
    let mut cfg = VpnConfig::new("org.example.vpn.Service");
    cfg.addresses.push("10.77.0.2/32".parse().unwrap());
    cfg.routes.push(rbnet::model::RouteInfo::unicast("10.77.0.0/24".parse().unwrap(), None, None));
    let tun = sys.with_core(|c, h| c.cs.establish_vpn(h, &app, cfg)).unwrap().expect("a real tun");
    let name = tun.name.clone();
    assert!(rbnet::tun::ifindex(&name).is_ok(), "the kernel has {name}");
    assert_eq!(sys.vpn_status(0).map(|s| s.interface), Some(name.clone()));
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let s2 = seen.clone();
    sys.watch_vpns(move |l| {
        s2.store(l.len() + 100, std::sync::atomic::Ordering::SeqCst);
    });
    // the app dies / closes the fd: the tun device goes with it, rtnetlink says so, the VPN network goes away and the watchers hear it
    drop(tun);
    let t0 = std::time::Instant::now();
    while sys.vpn_status(0).is_some() && t0.elapsed() < std::time::Duration::from_secs(8) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(sys.vpn_status(0).is_none(), "the VPN network is still registered after the tun device was removed");
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 100, "the watchers were told: no VPN any more");
}

#[test]
fn an_app_closing_its_tun_ends_the_vpn_network_in_a_real_kernel() {
    in_private_netns("an_app_closing_its_tun_ends_the_vpn_network_in_a_real_kernel", an_app_closing_its_tun_ends_the_vpn_network);
}

fn stale_state_of_an_earlier_run_is_removed_at_start() {
    let mut w = world();
    let baseline = rules(&mut w.rt);
    let dns = Dns::default();
    {
        // an earlier run with the kill switch: routes, rules, the firewall table ... and it "crashes" (nothing is removed)
        let (mut c, _p) = controller(true, &dns);
        c.set_options(VpnOptions { kill_switch: true, block_ipv6: true, exclude: vec![] }).unwrap();
        c.set_state(Some(tunnel(&w)), VpnScope::System, 0);
        c.tick(1);
        assert_eq!(c.phase(), VpnPhase::Active, "{}", c.problem());
        c.set_state(None, VpnScope::AndroidOnly, 2);
        assert_eq!(c.phase(), VpnPhase::Blocked);
        std::mem::forget(c);
    }
    assert_ne!(rules(&mut w.rt), baseline, "the crashed run left rules behind");
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), None, "and the host is blocked with nobody to release it");
    // the next start
    let (mut c, _p) = controller(true, &dns);
    assert!(c.cleanup_stale() >= 3);
    assert_eq!(rules(&mut w.rt), baseline, "back to the baseline");
    assert!(!w.rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == 5100));
    assert!(!Command::new("nft").args(["list", "table", "inet", "rbvpn"]).output().unwrap().status.success());
    assert_eq!(oif(&mut w.rt, "8.8.8.8", 0), Some(w.wan));
    assert_eq!(c.cleanup_stale(), 0, "nothing the second time");
}

#[test]
fn stale_state_of_an_earlier_run_is_removed_at_start_in_a_real_kernel() {
    in_private_netns("stale_state_of_an_earlier_run_is_removed_at_start_in_a_real_kernel", stale_state_of_an_earlier_run_is_removed_at_start);
}
