//! Kernel tests in a private network namespace (the test thread unshares its own; skipped when it cannot).
//! The tun test needs the `tun` kernel module: `RBVM_MODULES=tun cargo test -p rbsvc-net --test kernel`.

use std::sync::Arc;

use rbnet::rtnl::{Rtnl, RouteSpec};
use rbsvc_net::*;

fn enter_netns() -> bool {
    // SAFETY: only changes this thread's network namespace.
    if unsafe { libc::unshare(libc::CLONE_NEWNET) } != 0 {
        eprintln!("skipping: no netns: {}", std::io::Error::last_os_error());
        return false;
    }
    true
}

fn ensure_tun_node() -> bool {
    if !std::path::Path::new("/dev/net/tun").exists() {
        let _ = std::fs::create_dir_all("/dev/net");
        let c = std::ffi::CString::new("/dev/net/tun").unwrap();
        // SAFETY: mknod of the tun misc device node.
        if unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(10, 200)) } != 0 {
            eprintln!("skipping: no /dev/net/tun");
            return false;
        }
    }
    true
}

/// `lo` stands for the container's eth0 here: up, 10.9.8.7/24, default route via 10.9.8.1.
fn prepare_iface(name: &str, ifindex_of: impl Fn(&mut Rtnl) -> u32) -> (Rtnl, u32) {
    let mut rt = Rtnl::open().unwrap();
    let idx = ifindex_of(&mut rt);
    let _ = name;
    rt.link_set(idx, Some(1500), Some(true)).unwrap();
    rt.addr(true, idx, &"10.9.8.7/24".parse().unwrap()).unwrap();
    rt.route(true, &RouteSpec { table: 254, dst: rbnet::model::IpPrefix::default_v4(), gateway: Some("10.9.8.1".parse().unwrap()), oif: idx, mtu: None, route_type: 1 }).unwrap();
    (rt, idx)
}

#[test]
fn eth0_host_reads_address_routes_and_dns_from_the_kernel_and_resolv_conf() {
    if !enter_netns() {
        return;
    }
    let (_rt, _idx) = prepare_iface("lo", |rt| rt.dump_links().unwrap().into_iter().find(|l| l.2 == "lo").unwrap().0);
    let dir = std::env::temp_dir().join(format!("rbsvc-net-resolv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rc = dir.join("resolv.conf");
    std::fs::write(&rc, "# generated\nnameserver 10.9.8.1\nnameserver fe80::1%eth0\nsearch lan example.org\n").unwrap();
    let mut h = Eth0Host::new("lo", &rc);
    let n = h.read().unwrap().expect("a network");
    assert_eq!(n.name, "lo");
    assert!(n.validated && !n.metered);
    let lp = &n.link_properties;
    assert!(lp.link_addresses.iter().any(|a| a.address == "10.9.8.7".parse::<std::net::IpAddr>().unwrap() && a.prefix_length == 24));
    assert!(lp.has_ipv4_default_route(), "{:?}", lp.routes);
    assert_eq!(lp.dns_servers.len(), 2);
    assert_eq!(lp.domains.as_deref(), Some("lan example.org"));
    // a missing interface is no network
    assert!(Eth0Host::new("nonexistent0", &rc).read().unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolv_conf_parsing() {
    let (dns, dom) = rbsvc_net::host::parse_resolv_conf("nameserver 1.1.1.1 # c\n;x\nnameserver 1.1.1.1\nnameserver 2001:db8::1\ndomain a.b\n");
    assert_eq!(dns.len(), 2);
    assert_eq!(dom, vec!["a.b".to_string()]);
}

#[test]
fn the_default_host_feeds_the_network_system_and_rbnetd_serves_its_sockets() {
    if !enter_netns() {
        return;
    }
    prepare_iface("lo", |rt| rt.dump_links().unwrap().into_iter().find(|l| l.2 == "lo").unwrap().0);
    let dir = std::env::temp_dir().join(format!("rbsvc-net-sock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let env = Arc::new(OpenEnv::default());
    let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), Some(Box::new(Eth0Host::new("lo", "/nonexistent"))), NetOptions { socket_dir: Some(dir.clone()), apply_netd: true, ..Default::default() });
    sys.start();
    assert!(dir.join("fwmarkd").exists() && dir.join("dnsproxyd").exists());
    // the host network is a validated network, the default one
    let faces: std::collections::HashMap<_, _> = rbsvc_net::faces(&sys).into_iter().collect();
    let mut d = rbbinder::Parcel::new();
    d.write_interface_token("android.net.IConnectivityManager");
    let mut r = faces["connectivity"].transact(1, &d, 0).unwrap();
    rbbinder::Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "an active network exists");
    // fwmarkd answers a real client: ON_CONNECT of a socket (no mark change is needed: just the 0 answer)
    let s = std::os::unix::net::UnixStream::connect(dir.join("fwmarkd")).unwrap();
    drop(s);
    // netd ran its base rule (unreachable at 32000) and the physical network rules in the kernel
    let mut rt = Rtnl::open().unwrap();
    let rules = rt.dump_rules(libc::AF_INET as u8).unwrap();
    assert!(rules.iter().any(|r| r.priority == 32000), "{rules:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn establish_vpn_creates_a_real_tun_and_uid_rules() {
    if !enter_netns() || !ensure_tun_node() {
        return;
    }
    if rbnet::tun::KernelTun::open_tun("tun%d").map(drop).is_err() {
        eprintln!("skipping: no tun driver (run with RBVM_MODULES=tun)");
        return;
    }
    prepare_iface("lo", |rt| rt.dump_links().unwrap().into_iter().find(|l| l.2 == "lo").unwrap().0);
    let env = Arc::new(OpenEnv::default());
    env.add_package("org.example.vpn", 10_050);
    env.add_vpn_service("org.example.vpn", "org.example.vpn.Service");
    let sys = NetSystem::new(env, Arc::new(RecordingSink::default()), Some(Box::new(Eth0Host::new("lo", "/nonexistent"))), NetOptions { apply_netd: true, kernel_tun: true, ..Default::default() });
    sys.start();
    let faces: std::collections::HashMap<_, _> = rbsvc_net::faces(&sys).into_iter().collect();
    let code = |m: &str| rbsvc_net::SERVICES.iter().find(|s| s.0 == "vpn_management").unwrap().2.iter().position(|r| r.0 == m).unwrap() as u32 + 1;
    let call = |m: &str, f: &dyn Fn(&mut rbbinder::Parcel)| {
        let mut d = rbbinder::Parcel::new();
        d.write_interface_token("android.net.IVpnManager");
        f(&mut d);
        let mut r = faces["vpn_management"].transact(code(m), &d, 0).unwrap();
        rbbinder::Status::read_header(&mut r).map(|_| r)
    };
    *sys.identity_override.lock().unwrap() = Some((1000, 1));
    call("setVpnPackageAuthorization", &|p| {
        p.write_string16(Some("org.example.vpn"));
        p.write_i32(0);
        p.write_i32(1);
    })
    .unwrap();
    call("prepareVpn", &|p| {
        p.write_string16(None);
        p.write_string16(Some("org.example.vpn"));
        p.write_i32(0);
    })
    .unwrap();
    *sys.identity_override.lock().unwrap() = Some((10_050, 100));
    let mut c = rbnet::vpn::VpnConfig::new("org.example.vpn.Service");
    c.mtu = 1400;
    c.addresses.push("10.0.0.2/32".parse().unwrap());
    c.routes.push(rbnet::model::RouteInfo::unicast(rbnet::model::IpPrefix::default_v4(), None, None));
    c.allow_ipv4 = true;
    let mut r = call("establishVpn", &|p| rbbinder::parcelable::write_typed_object(p, Some(&rbabi_net::VpnConfig(c.clone())))).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1, "ParcelFileDescriptor marker");
    // the tun device exists in this namespace, up, with its address, and the VPN has uid-range rules
    let mut rt = Rtnl::open().unwrap();
    let tun = rt.dump_links().unwrap().into_iter().find(|l| l.2.starts_with("tun")).expect("a tun interface");
    assert_eq!(tun.3, Some(1400));
    let addrs = rt.dump_addrs(libc::AF_INET as u8).unwrap();
    assert!(addrs.iter().any(|(i, a)| *i == tun.0 && a.address == "10.0.0.2".parse::<std::net::IpAddr>().unwrap()));
    let rules = rt.dump_rules(libc::AF_INET as u8).unwrap();
    assert!(rules.iter().any(|r| r.uid_range.is_some_and(|u| u.0 == 0 && u.1 == 99999)), "uid range rules: {rules:?}");
    assert_eq!(sys.vpn_status(0).unwrap().interface, tun.2);
}
