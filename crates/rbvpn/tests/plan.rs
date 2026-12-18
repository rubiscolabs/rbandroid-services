//! The host plan: exact commands, order, inverse, netlink bytes.

use rbnet::model::{IpPrefix, LinkAddress};
use rbvpn::hostnet::{HostNet, HostOp, RecordingHostNet};
use rbvpn::plan::*;

fn tunnel() -> Tunnel {
    Tunnel {
        iface: "tun0".into(),
        ifindex: 7,
        net_id: 100,
        addresses: vec!["10.99.0.2/32".parse::<LinkAddress>().unwrap()],
        routes: vec![IpPrefix::default_v4()],
        dns: vec!["10.99.0.1".parse().unwrap()],
        search_domains: vec!["corp.example".into()],
        mtu: 1280,
    }
}

fn policy() -> Policy {
    Policy { kill_switch: false, block_ipv6: true, exempt: vec!["192.168.1.0/24".parse().unwrap(), "fd00:1::/64".parse().unwrap()] }
}

fn cmds(ops: &[HostOp]) -> Vec<String> {
    ops.iter().map(|o| o.to_string()).collect()
}

#[test]
fn the_install_plan_is_exactly_this_and_in_this_order() {
    let ops = install(&tunnel(), &policy());
    assert_eq!(
        cmds(&ops),
        vec![
            "ip route add default dev#7 table 5100",
            "ip -4 rule add priority 7010 to 169.254.0.0/16 lookup main",
            "ip -6 rule add priority 7010 to fe80::/10 lookup main",
            "ip -4 rule add priority 7010 to 192.168.1.0/24 lookup main",
            "ip -6 rule add priority 7010 to fd00:1::/64 lookup main",
            "ip -6 rule add priority 7102 fwmark 0x0/0x20000 to ::/0 unreachable",
            "ip -4+-6 rule add priority 7100 fwmark 0x0/0x20000 lookup 5100",
            "resolve1 SetLinkDNS(7 tun0, [10.99.0.1]) SetLinkDomains([~., corp.example]) SetLinkDefaultRoute(true)",
        ]
    );
    // the catch-all rule comes after every exemption and after the table is filled: nothing moves into the tunnel early
    let catch = ops.iter().position(|o| *o == HostOp::AddRule(catch_rule())).unwrap();
    assert!(ops[..catch].iter().filter(|o| matches!(o, HostOp::AddRule(_))).count() >= 4);
    assert!(matches!(ops[0], HostOp::AddRoute(_)));
}

#[test]
fn the_kill_switch_loads_the_firewall_before_anything_else() {
    let mut p = policy();
    p.kill_switch = true;
    let ops = install(&tunnel(), &p);
    assert!(matches!(&ops[0], HostOp::NftLoad { script } if script.contains("oifname \"tun0\" accept")));
}

#[test]
fn ipv6_is_blocked_only_when_the_tunnel_has_no_ipv6_default() {
    let mut t = tunnel();
    assert!(install(&t, &policy()).contains(&HostOp::AddRule(v6_block_rule())));
    t.routes.push(IpPrefix::default_v6());
    assert!(!install(&t, &policy()).contains(&HostOp::AddRule(v6_block_rule())), "the tunnel carries IPv6: route it");
    let mut p = policy();
    p.block_ipv6 = false;
    assert!(!install(&tunnel(), &p).contains(&HostOp::AddRule(v6_block_rule())), "block_ipv6 off: IPv6 leaves directly");
}

#[test]
fn split_tunnel_routes_fill_the_table_and_everything_else_falls_through() {
    let mut t = tunnel();
    t.routes = vec!["10.99.0.0/24".parse().unwrap(), "172.16.0.0/12".parse().unwrap(), "10.99.0.0/24".parse().unwrap()];
    let routes = table_routes(&t);
    assert_eq!(routes.len(), 2, "duplicates are dropped");
    assert!(routes.iter().all(|r| r.table == TABLE && r.oif == 7));
    // no default route in the table: unmatched traffic misses and continues with the next rules (direct)
    assert!(!routes.iter().any(|r| r.dst.prefix_length() == 0));
}

#[test]
fn exemptions_never_include_a_default_prefix() {
    let mut p = policy();
    p.exempt.push(IpPrefix::default_v4());
    p.exempt.push("192.168.1.0/24".parse().unwrap());
    let e = exempt_prefixes(&p);
    assert!(!e.iter().any(|x| x.prefix_length() == 0));
    assert_eq!(e.iter().filter(|x| x.to_string() == "192.168.1.0/24").count(), 1);
    assert!(e.iter().any(|x| x.to_string() == "169.254.0.0/16") && e.iter().any(|x| x.to_string() == "fe80::/10"));
}

#[test]
fn teardown_is_the_exact_inverse_in_reverse_order() {
    let ops = install(&tunnel(), &policy());
    let down = teardown(&ops);
    assert_eq!(down.len(), ops.len());
    assert_eq!(down[0].to_string(), "resolve1 RevertLink(7 tun0)");
    assert_eq!(down[1].to_string(), "ip -4+-6 rule del priority 7100 fwmark 0x0/0x20000 lookup 5100");
    assert_eq!(down.last().unwrap().to_string(), "ip route del default dev#7 table 5100");
    // applying the plan and the teardown to a recording host leaves no state
    let mut h = RecordingHostNet::new();
    for o in ops.iter().chain(down.iter()) {
        h.apply(o).unwrap();
    }
    let g = h.0.lock().unwrap();
    assert!(g.rules.is_empty() && g.routes.is_empty() && g.dns.is_empty() && g.nft.is_none(), "{:?}", g.rules);
}

#[test]
fn blocking_adds_the_prohibit_rule_before_it_removes_the_catch_all() {
    let ops = block(&tunnel(), &policy(), true);
    let c = cmds(&ops);
    let add = c.iter().position(|x| x.contains("priority 7101") && x.contains("rule add")).unwrap();
    let del = c.iter().position(|x| x.contains("priority 7100") && x.contains("rule del")).unwrap();
    assert!(add < del, "no window without a rule: {c:?}");
    assert!(c.iter().any(|x| x == "ip route del default dev#7 table 5100"));
    assert!(!ops.iter().any(|o| matches!(o, HostOp::NftLoad { .. })), "the firewall was already there");
    assert!(block(&tunnel(), &policy(), false).iter().any(|o| matches!(o, HostOp::NftLoad { .. })));
}

#[test]
fn dns_is_left_alone_when_the_vpn_has_no_dns_server() {
    let mut t = tunnel();
    t.dns.clear();
    assert!(dns(&t).is_none());
    assert!(!install(&t, &policy()).iter().any(|o| matches!(o, HostOp::DnsSet { .. })));
}

#[test]
fn rule_messages_are_the_netd_encoding_for_both_families() {
    let msgs = HostOp::AddRule(catch_rule()).netlink(10);
    assert_eq!(msgs.len(), 2, "a rule without a destination goes to IPv4 and IPv6");
    // nlmsghdr: len, type RTM_NEWRULE (32), flags REQUEST|ACK|CREATE|EXCL, seq 10 / 11
    for (i, m) in msgs.iter().enumerate() {
        assert_eq!(u16::from_ne_bytes([m[4], m[5]]), 32);
        assert_eq!(u16::from_ne_bytes([m[6], m[7]]), 0x1 | 0x4 | 0x400 | 0x200);
        assert_eq!(u32::from_ne_bytes([m[8], m[9], m[10], m[11]]), 10 + i as u32);
        assert_eq!(m[16], if i == 0 { 2 } else { 10 }, "family");
        assert_eq!(m[16 + 7], 1, "FR_ACT_TO_TBL");
    }
    // the attribute payloads: priority 7100, table 5100, fwmark 0, fwmask 0x20000
    let m = &msgs[0];
    let has = |needle: &[u8]| m.windows(needle.len()).any(|w| w == needle);
    assert!(has(&7100u32.to_ne_bytes()) && has(&5100u32.to_ne_bytes()) && has(&0x20000u32.to_ne_bytes()));
    // a rule with a destination is one family only
    assert_eq!(HostOp::AddRule(exempt_rule("192.168.1.0/24".parse().unwrap())).netlink(1).len(), 1);
    assert_eq!(HostOp::AddRule(v6_block_rule()).netlink(1)[0][16], 10);
    // the removal of an installed rule is the same rule with RTM_DELRULE (33)
    assert_eq!(u16::from_ne_bytes([HostOp::DelRule(catch_rule()).netlink(1)[0][4], HostOp::DelRule(catch_rule()).netlink(1)[0][5]]), 33);
    // routes
    let r = HostOp::AddRoute(table_routes(&tunnel())[0].clone()).netlink(5);
    assert_eq!(r.len(), 1);
    assert_eq!(u16::from_ne_bytes([r[0][4], r[0][5]]), 24, "RTM_NEWROUTE");
    assert!(r[0].windows(4).any(|w| w == 5100u32.to_ne_bytes()) && r[0].windows(4).any(|w| w == 7u32.to_ne_bytes()));
    // DNS and nft do not use netlink
    assert!(HostOp::NftDelete.netlink(1).is_empty());
}

#[test]
fn the_probe_address_of_a_prefix_is_its_first_host() {
    assert_eq!(probe_address(&"192.168.1.0/24".parse().unwrap()).to_string(), "192.168.1.1");
    assert_eq!(probe_address(&"10.0.0.7/32".parse().unwrap()).to_string(), "10.0.0.7");
    assert_eq!(probe_address(&"fd00:1::/64".parse().unwrap()).to_string(), "fd00:1::1");
}
