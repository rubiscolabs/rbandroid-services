use rbvpn::nft::*;

#[test]
fn the_kill_switch_ruleset_is_exactly_this() {
    let text = kill_switch_ruleset("tun0", &["169.254.0.0/16".parse().unwrap(), "fe80::/10".parse().unwrap(), "192.168.1.0/24".parse().unwrap()]);
    assert_eq!(
        text,
        "add table inet rbvpn\n\
delete table inet rbvpn\n\
table inet rbvpn {\n\
\tchain output {\n\
\t\ttype filter hook output priority -1; policy accept;\n\
\t\toifname \"lo\" accept\n\
\t\toifname \"tun0\" accept\n\
\t\tmeta mark & 0x20000 == 0x20000 accept\n\
\t\tip daddr { 169.254.0.0/16, 192.168.1.0/24 } accept\n\
\t\tip6 daddr { fe80::/10 } accept\n\
\t\tmeta l4proto tcp reject with tcp reset\n\
\t\treject\n\
\t}\n}\n"
    );
}

#[test]
fn without_ipv6_exemptions_the_ip6_line_is_absent() {
    let t = kill_switch_ruleset("wg0", &["10.0.0.0/8".parse().unwrap()]);
    assert!(!t.contains("ip6 daddr") && t.contains("ip daddr { 10.0.0.0/8 }"));
}
