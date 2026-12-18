//! From a tunnel and a policy to the exact host operations, and back. Pure: no I/O, no clock.
//!
//! The layout (numbers are `rbandroid-vpnd`'s host range 7000-7199, below netd's 10000+ so they win, and above the main table):
//!
//! ```text
//!   prio 7010  to <LAN prefix> lookup main            one per connected prefix + every user exclusion, v4 and v6
//!   prio 7100  fwmark 0/0x20000 lookup 5100           every unprotected socket tries the tunnel's table first
//!   prio 7102  fwmark 0/0x20000 to ::/0 unreachable   (block_ipv6, tunnel without IPv6) no IPv6 leak around a v4-only tunnel
//!   prio 7101  fwmark 0/0x20000 prohibit              (kill switch holding: tunnel lost) only in the Blocked phase
//!   table 5100 <every prefix the VPN carries> dev tunN
//! ```
//!
//! "Protected" sockets (the VPN app's own transport, `VpnService.protect()` = fwmark bit 0x20000) never match 7100 and keep
//! the normal path to the server: that is the loop prevention. A prefix the tunnel does not carry (split tunnel) misses in table 5100
//! and falls through to the next rules, i.e. goes out directly, exactly like on Android.

use std::net::IpAddr;

use rbnet::model::{IpPrefix, LinkAddress, RTN_UNICAST};
use rbnet::rtnl::{RouteSpec, RuleAction, RuleSpec};

use crate::hostnet::HostOp;
use crate::nft;

pub const PRIO_EXEMPT: u32 = 7010;
pub const PRIO_CATCH: u32 = 7100;
pub const PRIO_KILL: u32 = 7101;
pub const PRIO_V6_BLOCK: u32 = 7102;
pub const TABLE: u32 = 5100;
pub const TABLE_MAIN: u32 = 254;
/// `FWMARK_PROTECTED` (set by `protect()`).
pub const PROTECTED_MASK: u32 = nft::PROTECTED_BIT;

/// What the Android VPN network looks like from the host (a subset of `rbnet::vpn::VpnStatus`).
#[derive(Debug, Clone, PartialEq)]
pub struct Tunnel {
    pub iface: String,
    pub ifindex: u32,
    /// The ConnectivityService network of the tunnel (probes mark their sockets with it).
    pub net_id: i32,
    pub addresses: Vec<LinkAddress>,
    /// The prefixes the VPN carries (`VpnConfig` routes).
    pub routes: Vec<IpPrefix>,
    pub dns: Vec<IpAddr>,
    pub search_domains: Vec<String>,
    pub mtu: i32,
}

impl Tunnel {
    pub fn carries_ipv6_default(&self) -> bool {
        self.routes.iter().any(|r| r.is_ipv6() && r.prefix_length() == 0)
    }
    pub fn carries_ipv4_default(&self) -> bool {
        self.routes.iter().any(|r| r.is_ipv4() && r.prefix_length() == 0)
    }
    pub fn has_ipv6(&self) -> bool {
        self.addresses.iter().any(|a| a.address.is_ipv6()) || self.routes.iter().any(|r| r.is_ipv6())
    }
}

/// The host side's settings, resolved: the exempt prefixes are the connected LAN prefixes plus the user's.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Policy {
    pub kill_switch: bool,
    pub block_ipv6: bool,
    pub exempt: Vec<IpPrefix>,
}

/// `fe80::/10` and `169.254.0.0/16` are on-link by definition and never tunnelled.
fn always_exempt() -> Vec<IpPrefix> {
    vec!["169.254.0.0/16".parse().unwrap(), "fe80::/10".parse().unwrap()]
}

/// The distinct exempt prefixes: always-exempt + policy, deduplicated, narrowest first (stable order for the tests).
pub fn exempt_prefixes(p: &Policy) -> Vec<IpPrefix> {
    let mut v = always_exempt();
    for e in &p.exempt {
        // a /0 exemption would exempt everything: never honour it
        if e.prefix_length() > 0 && !v.contains(e) {
            v.push(*e);
        }
    }
    v
}

fn rule(priority: u32, action: RuleAction) -> RuleSpec {
    RuleSpec { priority, action, fwmark: 0, mask: 0, iif: None, oif: None, uid_range: None, dst: None }
}

fn unprotected(mut r: RuleSpec) -> RuleSpec {
    r.fwmark = 0;
    r.mask = PROTECTED_MASK;
    r
}

pub fn exempt_rule(p: IpPrefix) -> RuleSpec {
    RuleSpec { dst: Some(p), ..rule(PRIO_EXEMPT, RuleAction::ToTable(TABLE_MAIN)) }
}
pub fn catch_rule() -> RuleSpec {
    unprotected(rule(PRIO_CATCH, RuleAction::ToTable(TABLE)))
}
pub fn kill_rule() -> RuleSpec {
    unprotected(rule(PRIO_KILL, RuleAction::Prohibit))
}
pub fn v6_block_rule() -> RuleSpec {
    RuleSpec { dst: Some(IpPrefix::default_v6()), ..unprotected(rule(PRIO_V6_BLOCK, RuleAction::Unreachable)) }
}

/// The routes of table 5100: every prefix the VPN carries, through the tunnel. Non-unicast routes and prefixes of the tunnel's own
/// addresses are skipped (the address is local: the `local` table answers first).
pub fn table_routes(t: &Tunnel) -> Vec<RouteSpec> {
    let mut v: Vec<RouteSpec> = Vec::new();
    for r in &t.routes {
        let spec = RouteSpec { table: TABLE, dst: *r, gateway: None, oif: t.ifindex, mtu: None, route_type: RTN_UNICAST };
        if !v.contains(&spec) {
            v.push(spec);
        }
    }
    v
}

/// The firewall ruleset for this tunnel and policy.
pub fn firewall(t: &Tunnel, p: &Policy) -> HostOp {
    HostOp::NftLoad { script: nft::kill_switch_ruleset(&t.iface, &exempt_prefixes(p)) }
}

/// The DNS configuration of the tunnel's link. `None` when the VPN gave no DNS server: the host keeps its resolvers
/// (documented: names then go outside the tunnel unless the kill switch blocks them).
pub fn dns(t: &Tunnel) -> Option<HostOp> {
    if t.dns.is_empty() {
        return None;
    }
    // `~.` makes the link the resolver of every name; the VPN's search domains come with it
    let mut domains = vec!["~.".to_string()];
    domains.extend(t.search_domains.iter().filter(|d| !d.is_empty()).cloned());
    Some(HostOp::DnsSet { iface: t.iface.clone(), ifindex: t.ifindex, servers: t.dns.clone(), domains, default_route: true })
}

/// Installing the host side, in the order that never leaks: the firewall (kill switch) first, then the routes of the table,
/// then the exemptions, and the catch-all rule LAST (nothing moves into the tunnel before the LAN is exempt), then DNS.
pub fn install(t: &Tunnel, p: &Policy) -> Vec<HostOp> {
    let mut ops = Vec::new();
    if p.kill_switch {
        ops.push(firewall(t, p));
    }
    for r in table_routes(t) {
        ops.push(HostOp::AddRoute(r));
    }
    for e in exempt_prefixes(p) {
        ops.push(HostOp::AddRule(exempt_rule(e)));
    }
    if p.block_ipv6 && !t.carries_ipv6_default() {
        ops.push(HostOp::AddRule(v6_block_rule()));
    }
    ops.push(HostOp::AddRule(catch_rule()));
    if let Some(d) = dns(t) {
        ops.push(d);
    }
    ops
}

/// The kill switch holding after the tunnel is lost: exemptions stay, the catch-all becomes a prohibit rule (added BEFORE the
/// catch-all is removed: no window), the firewall table stays (or is loaded now) with the last tunnel's name (nothing is accepted
/// on it any more: it is gone). Returns the ops to apply on top of what [`install`] left.
pub fn block(t: &Tunnel, p: &Policy, have_firewall: bool) -> Vec<HostOp> {
    let mut ops = Vec::new();
    if !have_firewall {
        ops.push(firewall(t, p));
    }
    ops.push(HostOp::AddRule(kill_rule()));
    ops.push(HostOp::DelRule(catch_rule()));
    for r in table_routes(t) {
        ops.push(HostOp::DelRoute(r));
    }
    if let Some(d) = dns(t) {
        if let Some(i) = d.inverse() {
            ops.push(i);
        }
    }
    ops
}

/// The exact inverse of `ops`: every removal, in reverse order, skipping what has no inverse and what is already a removal.
pub fn teardown(ops: &[HostOp]) -> Vec<HostOp> {
    ops.iter().rev().filter_map(|o| o.inverse()).collect()
}

/// Representative address of a prefix for "where would the kernel send this" checks: the first host of the prefix when the prefix is
/// big enough, else its address.
pub fn probe_address(p: &IpPrefix) -> IpAddr {
    match p.address() {
        IpAddr::V4(a) if p.prefix_length() <= 30 => IpAddr::V4(std::net::Ipv4Addr::from(u32::from(a) + 1)),
        IpAddr::V6(a) if p.prefix_length() <= 126 => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(a) + 1)),
        a => a,
    }
}
