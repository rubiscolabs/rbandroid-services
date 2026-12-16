//! rtnetlink message encoding (golden bytes, layouts from linux/{netlink,rtnetlink,fib_rules,if_addr}.h and
//! netd's modifyIpRule) and a real-kernel test inside a network namespace the test creates.

use rbnet::model::*;
use rbnet::netd::*;
use rbnet::rtnl::*;

fn le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

#[cfg(target_endian = "little")]
#[test]
fn golden_rule_uid_range_fwmark_iif() {
    // ip rule add prio 13000 uidrange 10000-19999 fwmark 0/0x20000 iif lo lookup 1003  (AF_INET)
    let r = RuleSpec { priority: 13000, action: RuleAction::ToTable(1003), fwmark: 0, mask: 0x20000, iif: Some("lo".into()), oif: None, uid_range: Some((10000, 19999)), dst: None };
    let got = encode_rule(AF_INET, true, 7, &r);
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(80)); // nlmsg_len
    want.extend_from_slice(&[32, 0]); // RTM_NEWRULE
    want.extend_from_slice(&[0x05, 0x06]); // REQUEST|ACK|CREATE|EXCL = 0x605
    want.extend_from_slice(&le(7)); // seq
    want.extend_from_slice(&le(0)); // pid
    want.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]); // fib_rule_hdr: family=AF_INET action=FR_ACT_TO_TBL
    want.extend_from_slice(&[8, 0, 6, 0]); // FRA_PRIORITY
    want.extend_from_slice(&le(13000));
    want.extend_from_slice(&[8, 0, 15, 0]); // FRA_TABLE
    want.extend_from_slice(&le(1003));
    want.extend_from_slice(&[8, 0, 10, 0]); // FRA_FWMARK
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[8, 0, 16, 0]); // FRA_FWMASK
    want.extend_from_slice(&le(0x20000));
    want.extend_from_slice(&[12, 0, 20, 0]); // FRA_UID_RANGE
    want.extend_from_slice(&le(10000));
    want.extend_from_slice(&le(19999));
    want.extend_from_slice(&[7, 0, 3, 0, b'l', b'o', 0, 0]); // FRA_IIFNAME "lo\0" + 1 pad
    assert_eq!(got, want);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_rule_delete_and_unreachable() {
    // netd's explicit unreachable rule at 32000, family AF_INET6, delete flags
    let r = RuleSpec { priority: 32000, action: RuleAction::Unreachable, fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None };
    let got = encode_rule(AF_INET6, false, 1, &r);
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(16 + 12 + 8));
    want.extend_from_slice(&[33, 0]); // RTM_DELRULE
    want.extend_from_slice(&[0x05, 0x00]); // REQUEST|ACK
    want.extend_from_slice(&le(1));
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[10, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0]); // AF_INET6, FR_ACT_UNREACHABLE
    want.extend_from_slice(&[8, 0, 6, 0]);
    want.extend_from_slice(&le(32000));
    assert_eq!(got, want);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_rule_oif_padding() {
    // oif "tun0": 5 bytes with NUL -> attr len 9, padded to 12
    let r = RuleSpec { priority: 11000, action: RuleAction::ToTable(1005), fwmark: 0, mask: 0, iif: None, oif: Some("tun0".into()), uid_range: Some((0, 0)), dst: None };
    let got = encode_rule(AF_INET, true, 3, &r);
    let tail = &got[got.len() - 12..];
    assert_eq!(tail, &[9, 0, 17, 0, b't', b'u', b'n', b'0', 0, 0, 0, 0]);
    assert_eq!(got.len() % 4, 0);
    // decode(encode(r)) == r
    let (fam, back) = decode_rule(&got[16..]).unwrap();
    assert_eq!(fam, AF_INET);
    assert_eq!(back, r);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_prohibit_rule_for_lockdown() {
    let r = RuleSpec { priority: 14000, action: RuleAction::Prohibit, fwmark: 0, mask: 0x20000, iif: Some("lo".into()), oif: None, uid_range: Some((1, 99999)), dst: None };
    let got = encode_rule(AF_INET, true, 2, &r);
    assert_eq!(got[16 + 7], 8, "FR_ACT_PROHIBIT");
    assert!(!got.windows(4).any(|w| w == [8, 0, 15, 0]), "no FRA_TABLE for a prohibit rule");
    let (_, back) = decode_rule(&got[16..]).unwrap();
    assert_eq!(back.action, RuleAction::Prohibit);
    assert_eq!(back.uid_range, Some((1, 99999)));
}

#[cfg(target_endian = "little")]
#[test]
fn golden_addr_v4() {
    let a: LinkAddress = "10.99.0.2/32".parse().unwrap();
    let got = encode_addr(true, 9, 5, &a);
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(40));
    want.extend_from_slice(&[20, 0]); // RTM_NEWADDR
    want.extend_from_slice(&[0x05, 0x06]);
    want.extend_from_slice(&le(9));
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[2, 32, 0, 0]); // family, prefixlen, flags, scope
    want.extend_from_slice(&le(5)); // ifindex
    want.extend_from_slice(&[8, 0, 2, 0, 10, 99, 0, 2]); // IFA_LOCAL
    want.extend_from_slice(&[8, 0, 1, 0, 10, 99, 0, 2]); // IFA_ADDRESS
    assert_eq!(got, want);
    assert_eq!(decode_addr(&got[16..]).unwrap(), (5, a));
}

#[cfg(target_endian = "little")]
#[test]
fn golden_addr_v6_delete() {
    let a: LinkAddress = "fd00::2/64".parse().unwrap();
    let got = encode_addr(false, 1, 3, &a);
    assert_eq!(u16::from_le_bytes([got[4], got[5]]), 21, "RTM_DELADDR");
    assert_eq!(u16::from_le_bytes([got[6], got[7]]), 5);
    assert_eq!(&got[16..20], &[10, 64, 0, 0]);
    assert_eq!(got.len(), 16 + 8 + 20 + 20);
    assert_eq!(decode_addr(&got[16..]).unwrap().1, a);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_link_set_mtu_up() {
    let got = encode_link_set(4, 7, Some(1280), Some(true));
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(40));
    want.extend_from_slice(&[16, 0]); // RTM_NEWLINK
    want.extend_from_slice(&[0x05, 0x00]);
    want.extend_from_slice(&le(4));
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[0, 0, 0, 0]); // family, pad, type
    want.extend_from_slice(&le(7)); // index
    want.extend_from_slice(&le(1)); // flags IFF_UP
    want.extend_from_slice(&le(1)); // change IFF_UP
    want.extend_from_slice(&[8, 0, 4, 0, 0, 5, 0, 0]); // IFLA_MTU 1280
    assert_eq!(got, want);
    // down, no mtu
    let d = encode_link_set(1, 7, None, Some(false));
    assert_eq!(d.len(), 32);
    assert_eq!(&d[24..28], &le(0));
    assert_eq!(&d[28..32], &le(1));
    let (idx, flags, _, mtu) = decode_link(&got[16..]).unwrap();
    assert_eq!((idx, flags, mtu), (7, 1, Some(1280)));
}

#[cfg(target_endian = "little")]
#[test]
fn golden_route_default_via_gateway() {
    let r = RouteSpec { table: 1003, dst: IpPrefix::default_v4(), gateway: Some("10.0.0.1".parse().unwrap()), oif: 3, mtu: None, route_type: RTN_UNICAST };
    let got = encode_route(true, 2, &r);
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(52));
    want.extend_from_slice(&[24, 0]); // RTM_NEWROUTE
    want.extend_from_slice(&[0x05, 0x06]);
    want.extend_from_slice(&le(2));
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[2, 0, 0, 0, 0, 4, 0, 1]); // family, dst_len, src_len, tos, table(0: >255), proto static, scope universe, type unicast
    want.extend_from_slice(&le(0)); // rtm_flags
    want.extend_from_slice(&[8, 0, 15, 0]);
    want.extend_from_slice(&le(1003)); // RTA_TABLE
    want.extend_from_slice(&[8, 0, 4, 0]);
    want.extend_from_slice(&le(3)); // RTA_OIF
    want.extend_from_slice(&[8, 0, 5, 0, 10, 0, 0, 1]); // RTA_GATEWAY
    assert_eq!(got, want);
    assert_eq!(decode_route(&got[16..]).unwrap(), r);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_route_onlink_with_mtu() {
    let r = RouteSpec { table: 254, dst: "192.168.1.0/24".parse().unwrap(), gateway: None, oif: 2, mtu: Some(1400), route_type: RTN_UNICAST };
    let got = encode_route(true, 5, &r);
    // table 254 fits the byte; scope link (253) without gateway
    assert_eq!(&got[16..24], &[2, 24, 0, 0, 254, 4, 253, 1]);
    assert_eq!(decode_route(&got[16..]).unwrap(), r);
    // delete uses no CREATE|EXCL
    assert_eq!(u16::from_le_bytes([encode_route(false, 5, &r)[6], encode_route(false, 5, &r)[7]]), 5);
}

#[test]
fn route_v6_and_unreachable_roundtrip() {
    let r = RouteSpec { table: 1010, dst: "2001:db8::/32".parse().unwrap(), gateway: Some("fe80::1".parse().unwrap()), oif: 9, mtu: None, route_type: RTN_UNICAST };
    assert_eq!(decode_route(&encode_route(true, 1, &r)[16..]).unwrap(), r);
    let u = RouteSpec { table: 1010, dst: IpPrefix::default_v6(), gateway: None, oif: 0, mtu: None, route_type: 7 };
    assert_eq!(decode_route(&encode_route(true, 1, &u)[16..]).unwrap(), u);
}

#[test]
fn dump_request_layout() {
    let d = encode_dump(RTM_GETRULE, 11, AF_INET6);
    assert_eq!(d.len(), 28);
    assert_eq!(u16::from_ne_bytes([d[4], d[5]]), 34);
    assert_eq!(u16::from_ne_bytes([d[6], d[7]]), 0x301, "REQUEST | DUMP");
    assert_eq!(d[16], AF_INET6);
    assert_eq!(encode_dump(RTM_GETLINK, 1, 0).len(), 32);
    assert_eq!(encode_dump(RTM_GETADDR, 1, AF_INET).len(), 24);
}

#[test]
fn decoders_never_panic_on_garbage() {
    let mut x: u64 = 0x1234_5678_9abc_def0;
    for _ in 0..4000 {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let len = (x >> 33) as usize % 90;
        let mut b = Vec::with_capacity(len);
        for i in 0..len {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            b.push((x >> (24 + (i % 5))) as u8);
        }
        let _ = decode_rule(&b);
        let _ = decode_addr(&b);
        let _ = decode_route(&b);
        let _ = decode_link(&b);
        let _ = parse_attrs(&b);
        let _ = split_messages(&b);
    }
}

#[test]
fn split_messages_handles_alignment_and_truncation() {
    let a = encode_link_set(1, 2, Some(1500), None);
    let b = encode_link_set(2, 3, None, Some(true));
    let mut both = a.clone();
    both.extend_from_slice(&b);
    let m = split_messages(&both);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].2, 1);
    assert_eq!(m[1].2, 2);
    // truncated second message is dropped
    let m = split_messages(&both[..both.len() - 3]);
    assert_eq!(m.len(), 1);
}

// ---------------------------------------------------------------- the real kernel

/// Move this thread into a fresh network namespace (rootless: skip cleanly when not allowed).
fn new_netns() -> bool {
    // SAFETY: unshare(CLONE_NEWNET) only changes the calling thread's network namespace.
    let r = unsafe { libc::unshare(libc::CLONE_NEWNET) };
    if r != 0 {
        eprintln!("skipping: cannot unshare a network namespace here: {}", std::io::Error::last_os_error());
        return false;
    }
    true
}

#[test]
fn kernel_roundtrip_in_a_private_netns() {
    if !new_netns() {
        return;
    }
    let mut rt = Rtnl::open().expect("rtnetlink socket");
    // lo is down in a fresh namespace
    let links = rt.dump_links().unwrap();
    let lo = links.iter().find(|l| l.2 == "lo").expect("lo").0;
    rt.link_set(lo, Some(60000), Some(true)).unwrap();
    let links = rt.dump_links().unwrap();
    let l = links.iter().find(|l| l.2 == "lo").unwrap();
    assert_eq!(l.3, Some(60000));
    assert_eq!(l.1 & 1, 1, "IFF_UP");
    // addresses
    let a: LinkAddress = "10.99.0.2/32".parse().unwrap();
    rt.addr(true, lo, &a).unwrap();
    assert!(rt.dump_addrs(AF_INET).unwrap().iter().any(|(i, x)| *i == lo && x.address == a.address && x.prefix_length == 32));
    // duplicate add => EEXIST
    assert_eq!(rt.addr(true, lo, &a).unwrap_err().raw_os_error(), Some(libc::EEXIST));
    rt.addr(false, lo, &a).unwrap();
    assert!(!rt.dump_addrs(AF_INET).unwrap().iter().any(|(_, x)| x.address == a.address));
    // routes in a private table
    let table = ROUTE_TABLE_OFFSET_FROM_INDEX + lo;
    let route = RouteSpec { table, dst: "10.1.0.0/16".parse().unwrap(), gateway: None, oif: lo, mtu: None, route_type: RTN_UNICAST };
    rt.route(true, &route).unwrap();
    assert!(rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == table && r.dst == route.dst && r.oif == lo));
    rt.route(false, &route).unwrap();
    assert!(!rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == table && r.dst == route.dst));
}

#[test]
fn kernel_accepts_uid_range_and_fwmark_rules_in_both_families() {
    if !new_netns() {
        return;
    }
    let mut rt = Rtnl::open().unwrap();
    // The VPN uid-range rule (RULE_PRIORITY_SECURE_VPN) and the matching system rule.
    let vpn_rule = RuleSpec { priority: 13000, action: RuleAction::ToTable(1042), fwmark: 0, mask: 0x20000, iif: Some("lo".into()), oif: None, uid_range: Some((10_000, 19_999)), dst: None };
    let sys_rule = RuleSpec { priority: 13000, action: RuleAction::ToTable(1042), fwmark: 0x64 | (3 << 18), mask: 0xffff | (3 << 18), iif: None, oif: None, uid_range: None, dst: None };
    let unreachable = RuleSpec { priority: 32000, action: RuleAction::Unreachable, fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None };
    for r in [&vpn_rule, &sys_rule, &unreachable] {
        rt.rule(true, r).unwrap_or_else(|e| panic!("add {r:?}: {e}"));
    }
    for fam in [AF_INET, AF_INET6] {
        let rules = rt.dump_rules(fam).unwrap();
        assert!(rules.contains(&vpn_rule), "family {fam}: {rules:#?}");
        assert!(rules.contains(&sys_rule), "family {fam}");
        assert!(rules.contains(&unreachable), "family {fam}");
    }
    // the kernel really routes by uid range: no route in table 1042 yet => lookups fall through.
    rt.rule(false, &vpn_rule).unwrap();
    assert!(!rt.dump_rules(AF_INET).unwrap().contains(&vpn_rule));
    // deleting an absent rule is not an error (netd ignores ENOENT)
    rt.rule(false, &vpn_rule).unwrap();
}

#[test]
fn netd_plan_applied_to_the_kernel_matches_the_planner() {
    if !new_netns() {
        return;
    }
    use rbnet::host::{NativeNetworkKind, NetdOp};
    let mut rt = Rtnl::open().unwrap();
    let lo = rt.dump_links().unwrap().iter().find(|l| l.2 == "lo").unwrap().0;
    rt.link_set(lo, None, Some(true)).unwrap();
    // Plan with the real ifindex of "lo": a physical network (id 100) on lo that is the default one.
    let mut st = NetdState::new(Box::new(|n| rbnet::tun::ifindex(n).ok()));
    let mut ops = NetdState::base_rules();
    for op in [
        NetdOp::NetworkCreate { net_id: 100, kind: NativeNetworkKind::Physical },
        NetdOp::NetworkAddInterface { net_id: 100, interface: "lo".into() },
        NetdOp::NetworkAddRoute { net_id: 100, interface: "lo".into(), destination: "10.77.0.0/16".parse().unwrap(), next_hop: None, mtu: 0 },
        NetdOp::NetworkSetDefault { net_id: Some(100) },
    ] {
        ops.extend(st.apply(&op));
    }
    rt.apply(&ops).unwrap();
    let rules = rt.dump_rules(AF_INET).unwrap();
    for r in st.installed_rules() {
        assert!(rules.contains(r), "missing in kernel: {r:?}");
    }
    let table = ROUTE_TABLE_OFFSET_FROM_INDEX + lo;
    assert!(rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == table && r.dst == "10.77.0.0/16".parse().unwrap()));
    // tear it down again: the kernel loses the rules
    let mut ops = Vec::new();
    ops.extend(st.apply(&NetdOp::NetworkDestroy { net_id: 100 }));
    rt.apply(&ops).unwrap();
    let rules = rt.dump_rules(AF_INET).unwrap();
    assert!(!rules.iter().any(|r| r.priority == RULE_PRIORITY_DEFAULT_NETWORK));
    assert!(!rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == table));
}

#[test]
fn tun_device_in_a_private_netns() {
    if !new_netns() {
        return;
    }
    use rbnet::tun::{KernelTun, TunDevice};
    // /dev/net/tun may need creating (VM) and the driver may be absent: skip then.
    if !std::path::Path::new("/dev/net/tun").exists() {
        let _ = std::fs::create_dir_all("/dev/net");
        // SAFETY: mknod of a character device (10, 200) as the tun misc device.
        let c = std::ffi::CString::new("/dev/net/tun").unwrap();
        let r = unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(10, 200)) };
        if r != 0 {
            eprintln!("skipping: no /dev/net/tun");
            return;
        }
    }
    let mut t = KernelTun::new();
    let h = match t.create(1280) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("skipping: cannot create a tun device here: {e}");
            return;
        }
    };
    assert!(h.name.starts_with("tun"));
    assert!(t.exists(&h.name));
    let a: LinkAddress = "10.99.0.2/32".parse().unwrap();
    assert_eq!(t.set_addresses(&h.name, &[a]).unwrap(), 1);
    let mut rt = Rtnl::open().unwrap();
    let idx = rbnet::tun::ifindex(&h.name).unwrap();
    assert!(rt.dump_addrs(AF_INET).unwrap().iter().any(|(i, x)| *i == idx && x.address == a.address));
    let l = rt.dump_links().unwrap().into_iter().find(|l| l.0 == idx).unwrap();
    assert_eq!(l.3, Some(1280));
    assert_eq!(l.1 & 1, 1, "up");
    assert!(t.add_address(&h.name, "10.99.0.9".parse().unwrap(), 32));
    assert!(t.del_address(&h.name, "10.99.0.9".parse().unwrap(), 32));
    // a VPN plan over the real tun
    let mut st = NetdState::new(Box::new(|n| rbnet::tun::ifindex(n).ok()));
    use rbnet::host::{NativeNetworkKind, NetdOp};
    let mut ops = Vec::new();
    for op in [
        NetdOp::NetworkCreate { net_id: 101, kind: NativeNetworkKind::Virtual { secure: true, exclude_local_routes: false } },
        NetdOp::NetworkAddInterface { net_id: 101, interface: h.name.clone() },
        NetdOp::NetworkAddUidRanges { net_id: 101, ranges: vec![UidRange { start: 0, stop: 99_999 }] },
        NetdOp::NetworkAddRoute { net_id: 101, interface: h.name.clone(), destination: IpPrefix::default_v4(), next_hop: None, mtu: 0 },
    ] {
        ops.extend(st.apply(&op));
    }
    rt.apply(&ops).unwrap();
    let rules = rt.dump_rules(AF_INET).unwrap();
    assert!(rules.iter().any(|r| r.priority == RULE_PRIORITY_SECURE_VPN && r.uid_range == Some((0, 99_999))));
    assert!(rt.dump_routes(AF_INET).unwrap().iter().any(|r| r.table == ROUTE_TABLE_OFFSET_FROM_INDEX + idx && r.dst == IpPrefix::default_v4()));
    // closing the fd removes the interface; reset() on an absent one is harmless
    drop(h.fd);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!t.exists(&h.name), "the kernel removes a non-persistent tun when its fd closes");
    t.reset(&h.name);
}

#[test]
fn link_monitor_sees_a_vanishing_interface() {
    if !new_netns() {
        return;
    }
    use rbnet::tun::KernelTun;
    if !std::path::Path::new("/dev/net/tun").exists() {
        return;
    }
    let mut mon = LinkMonitor::open().unwrap();
    let h = match KernelTun::open_tun("tun%d") {
        Ok(h) => h,
        Err(_) => return,
    };
    let name = h.name.clone();
    drop(h);
    let mut seen_delete = false;
    for _ in 0..5 {
        match mon.read_events() {
            Ok(ev) => {
                if ev.iter().any(|e| e.name == name && e.deleted) {
                    seen_delete = true;
                    break;
                }
            }
            Err(_) => break,
        }
    }
    assert!(seen_delete);
}

#[cfg(target_endian = "little")]
#[test]
fn golden_rule_with_destination_prefix() {
    // ip rule add prio 5050 to 192.168.240.0/24 iif lo lookup main
    let r = RuleSpec { priority: 5050, action: RuleAction::ToTable(254), fwmark: 0, mask: 0, iif: Some("lo".into()), oif: None, uid_range: None, dst: Some("192.168.240.0/24".parse().unwrap()) };
    let got = encode_rule(AF_INET, true, 1, &r);
    assert_eq!(got[16 + 1], 24, "fib_rule_hdr.dst_len");
    let mut tail: Vec<u8> = Vec::new();
    tail.extend_from_slice(&[8, 0, 6, 0]);
    tail.extend_from_slice(&le(5050));
    tail.extend_from_slice(&[8, 0, 15, 0]);
    tail.extend_from_slice(&le(254));
    tail.extend_from_slice(&[8, 0, 1, 0, 192, 168, 240, 0]); // FRA_DST
    tail.extend_from_slice(&[7, 0, 3, 0, b'l', b'o', 0, 0]);
    assert_eq!(&got[16 + 12..], &tail[..]);
    assert_eq!(decode_rule(&got[16..]).unwrap(), (AF_INET, r.clone()));
    // IPv6 destination
    let r6 = RuleSpec { dst: Some("fd00:1::/48".parse().unwrap()), ..r };
    let g6 = encode_rule(AF_INET6, true, 1, &r6);
    assert_eq!(decode_rule(&g6[16..]).unwrap(), (AF_INET6, r6));
}

#[cfg(target_endian = "little")]
#[test]
fn golden_route_get() {
    // ip route get 8.8.8.8 uid 10123 mark 0x20064
    let got = encode_route_get(3, "8.8.8.8".parse().unwrap(), Some(10123), 0x20064, None);
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(&le(16 + 12 + 8 + 8 + 8));
    want.extend_from_slice(&[26, 0, 1, 0]); // RTM_GETROUTE, NLM_F_REQUEST
    want.extend_from_slice(&le(3));
    want.extend_from_slice(&le(0));
    want.extend_from_slice(&[2, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // family, dst_len 32
    want.extend_from_slice(&[8, 0, 1, 0, 8, 8, 8, 8]); // RTA_DST
    want.extend_from_slice(&[8, 0, 16, 0]);
    want.extend_from_slice(&le(0x20064)); // RTA_MARK
    want.extend_from_slice(&[8, 0, 25, 0]);
    want.extend_from_slice(&le(10123)); // RTA_UID
    assert_eq!(got, want);
    // forwarded lookup: src + iif, rtm_src_len set
    let f = encode_route_get_from(1, "8.8.8.8".parse().unwrap(), Some("192.168.240.1".parse().unwrap()), Some(5), None, 0, None);
    assert_eq!(f[16 + 2], 32);
    assert!(f.windows(8).any(|w| w == [8, 0, 3, 0, 5, 0, 0, 0]), "RTA_IIF");
}
