//! The nftables kill switch: one table, `inet rbvpn`, loaded with `nft -f -` and removed with `nft delete table inet rbvpn`.
//! The text is generated here (pure) so a test can compare it byte for byte.

use rbnet::model::IpPrefix;

pub const TABLE: &str = "rbvpn";
/// The fwmark bit `protect()` sets on the VPN app's own sockets (`FWMARK_PROTECTED`).
pub const PROTECTED_BIT: u32 = 0x20000;

/// The ruleset of the kill switch for the output path:
///
/// * `lo`, the tunnel interface and sockets the VPN app protected (its own transport to the server) are accepted;
/// * every exempt prefix (the LAN) is accepted;
/// * everything else leaves through nothing: it is rejected (`icmp`/`tcp reset`, so apps fail at once instead of hanging).
///
/// It is the belt over the policy rules' braces: it also stops traffic that was routed before the rules changed, traffic of sockets
/// bound to an interface, and the window between a tunnel going away and the rules following.
pub fn kill_switch_ruleset(tunnel_iface: &str, exempt: &[IpPrefix]) -> String {
    let v4: Vec<String> = exempt.iter().filter(|p| p.is_ipv4()).map(|p| format!("{}/{}", p.address(), p.prefix_length())).collect();
    let v6: Vec<String> = exempt.iter().filter(|p| p.is_ipv6()).map(|p| format!("{}/{}", p.address(), p.prefix_length())).collect();
    let mut s = String::new();
    // `add` + `delete` make the load idempotent: it replaces an older table of ours in the same transaction
    s.push_str(&format!("add table inet {TABLE}\ndelete table inet {TABLE}\n"));
    s.push_str(&format!("table inet {TABLE} {{\n"));
    s.push_str("\tchain output {\n");
    s.push_str("\t\ttype filter hook output priority -1; policy accept;\n");
    s.push_str("\t\toifname \"lo\" accept\n");
    s.push_str(&format!("\t\toifname \"{tunnel_iface}\" accept\n"));
    s.push_str(&format!("\t\tmeta mark & 0x{PROTECTED_BIT:x} == 0x{PROTECTED_BIT:x} accept\n"));
    if !v4.is_empty() {
        s.push_str(&format!("\t\tip daddr {{ {} }} accept\n", v4.join(", ")));
    }
    if !v6.is_empty() {
        s.push_str(&format!("\t\tip6 daddr {{ {} }} accept\n", v6.join(", ")));
    }
    s.push_str("\t\tmeta l4proto tcp reject with tcp reset\n");
    s.push_str("\t\treject\n");
    s.push_str("\t}\n}\n");
    s
}
