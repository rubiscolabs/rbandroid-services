//! The effect boundary of the Linux side: everything that changes the host's network goes through [`HostNet`].
//!
//! [`HostOp`] is a typed description of one change (an `ip rule`, a route in a table, per-link DNS, the nftables table).
//! [`HostOp::fmt`] prints it as the equivalent shell command, which is what the tests assert; [`HostOp::netlink`] gives the exact
//! rtnetlink messages the kernel implementation sends (built by `rbnet::rtnl`, the code that is golden-tested against netd).
//! * [`KernelHostNet`]: the real one (rtnetlink + `nft -f -` + resolved). Only the rootful phone / OS uses it, and the private-namespace
//!   kernel tests (`tests/kernel.rs`, `unshare -Urn`).
//! * [`RecordingHostNet`]: records every op and message, answers `connected_prefixes` / `route_oif` from a script, and can fail on
//!   demand. The default for every other test.

use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use rbnet::model::{IpPrefix, RTN_UNICAST};
use rbnet::rtnl::{self, RouteSpec, RuleAction, RuleSpec, Rtnl, AF_INET, AF_INET6};
use rbshell_api::vpn::HostDns;

/// One change of the host's network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostOp {
    AddRule(RuleSpec),
    DelRule(RuleSpec),
    AddRoute(RouteSpec),
    DelRoute(RouteSpec),
    /// `SetLinkDNS` + `SetLinkDomains` + `SetLinkDefaultRoute` of systemd-resolved for the tunnel's link.
    DnsSet { iface: String, ifindex: u32, servers: Vec<IpAddr>, domains: Vec<String>, default_route: bool },
    /// `RevertLink`.
    DnsRevert { iface: String, ifindex: u32 },
    /// `nft -f -` with this script.
    NftLoad { script: String },
    /// `nft delete table inet rbvpn`.
    NftDelete,
}

fn rule_words(r: &RuleSpec) -> String {
    let mut w = format!("priority {}", r.priority);
    if r.mask != 0 {
        w.push_str(&format!(" fwmark {:#x}/{:#x}", r.fwmark, r.mask));
    }
    if let Some((a, b)) = r.uid_range {
        w.push_str(&format!(" uidrange {a}-{b}"));
    }
    if let Some(d) = &r.dst {
        w.push_str(&format!(" to {}/{}", d.address(), d.prefix_length()));
    }
    if let Some(i) = &r.iif {
        w.push_str(&format!(" iif {i}"));
    }
    if let Some(o) = &r.oif {
        w.push_str(&format!(" oif {o}"));
    }
    match r.action {
        RuleAction::ToTable(254) => w.push_str(" lookup main"),
        RuleAction::ToTable(t) => w.push_str(&format!(" lookup {t}")),
        RuleAction::Unreachable => w.push_str(" unreachable"),
        RuleAction::Prohibit => w.push_str(" prohibit"),
    }
    w
}

fn rule_families(r: &RuleSpec) -> &'static [(u8, &'static str)] {
    match &r.dst {
        Some(d) if d.is_ipv4() => &[(AF_INET, "-4")],
        Some(_) => &[(AF_INET6, "-6")],
        None => &[(AF_INET, "-4"), (AF_INET6, "-6")],
    }
}

fn route_words(r: &RouteSpec) -> String {
    let dst = if r.dst.prefix_length() == 0 { "default".to_string() } else { format!("{}/{}", r.dst.address(), r.dst.prefix_length()) };
    let ty = match r.route_type {
        RTN_UNICAST => "",
        rbnet::model::RTN_UNREACHABLE => "unreachable ",
        _ => "type? ",
    };
    let table = if r.table == 254 { "main".to_string() } else { r.table.to_string() };
    let mut w = format!("{ty}{dst}");
    if let Some(g) = r.gateway {
        w.push_str(&format!(" via {g}"));
    }
    if r.oif != 0 {
        w.push_str(&format!(" dev#{}", r.oif));
    }
    w.push_str(&format!(" table {table}"));
    if let Some(m) = r.mtu {
        w.push_str(&format!(" mtu {m}"));
    }
    w
}

impl std::fmt::Display for HostOp {
    /// The shell command that does the same (the family flag shows which families an `ip rule` goes to).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostOp::AddRule(r) | HostOp::DelRule(r) => {
                let verb = if matches!(self, HostOp::AddRule(_)) { "add" } else { "del" };
                let fam = rule_families(r).iter().map(|x| x.1).collect::<Vec<_>>().join("+");
                write!(f, "ip {fam} rule {verb} {}", rule_words(r))
            }
            HostOp::AddRoute(r) => write!(f, "ip route add {}", route_words(r)),
            HostOp::DelRoute(r) => write!(f, "ip route del {}", route_words(r)),
            HostOp::DnsSet { iface, ifindex, servers, domains, default_route } => write!(
                f,
                "resolve1 SetLinkDNS({ifindex} {iface}, [{}]) SetLinkDomains([{}]) SetLinkDefaultRoute({default_route})",
                servers.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(", "),
                domains.join(", ")
            ),
            HostOp::DnsRevert { iface, ifindex } => write!(f, "resolve1 RevertLink({ifindex} {iface})"),
            HostOp::NftLoad { script } => write!(f, "nft -f - <<{}", script.lines().count()),
            HostOp::NftDelete => write!(f, "nft delete table inet rbvpn"),
        }
    }
}

impl HostOp {
    /// The rtnetlink messages the kernel implementation sends for this op, with sequence numbers starting at `seq` (none for
    /// DNS and nft: they do not go through netlink). Exactly what [`KernelHostNet`] puts on the wire.
    pub fn netlink(&self, seq: u32) -> Vec<Vec<u8>> {
        match self {
            HostOp::AddRule(r) | HostOp::DelRule(r) => {
                let add = matches!(self, HostOp::AddRule(_));
                rule_families(r).iter().enumerate().map(|(i, (fam, _))| rtnl::encode_rule(*fam, add, seq + i as u32, r)).collect()
            }
            HostOp::AddRoute(r) => vec![rtnl::encode_route(true, seq, r)],
            HostOp::DelRoute(r) => vec![rtnl::encode_route(false, seq, r)],
            _ => vec![],
        }
    }

    /// The inverse of an `Add*` / `*Set` / `*Load` op (`None` for ops that are already removals).
    pub fn inverse(&self) -> Option<HostOp> {
        Some(match self {
            HostOp::AddRule(r) => HostOp::DelRule(r.clone()),
            HostOp::AddRoute(r) => HostOp::DelRoute(r.clone()),
            HostOp::DnsSet { iface, ifindex, .. } => HostOp::DnsRevert { iface: iface.clone(), ifindex: *ifindex },
            HostOp::NftLoad { .. } => HostOp::NftDelete,
            _ => return None,
        })
    }
}

/// A connected (on-link) prefix of a real interface of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connected {
    pub prefix: IpPrefix,
    pub ifindex: u32,
}

/// Everything the Linux side asks of the host.
pub trait HostNet: Send {
    /// Applies one op. Idempotent: adding what exists and removing what does not exist are not errors.
    fn apply(&mut self, op: &HostOp) -> io::Result<()>;
    /// The on-link prefixes of the host's interfaces (main table, no gateway), except the interfaces in `skip`, loopback and the
    /// IPv6 link-local prefix excluded by the caller. These are the LAN: never routed into a tunnel.
    fn connected_prefixes(&mut self, skip_ifindex: &[u32]) -> io::Result<Vec<Connected>>;
    /// The interface a locally generated, unmarked packet to `dst` would leave through now (through all the ip rules): the check
    /// that the LAN still goes where it went before.
    fn route_oif(&mut self, dst: IpAddr) -> io::Result<Option<u32>>;
    /// Removes what an earlier run of this crate left (a crash, a restart of rbserver): every ip rule with a priority in 7000..=7199, every route of
    /// table 5100, the nft table `inet rbvpn`. Returns how many things were removed. Called once when the host side starts: it starts from nothing.
    fn cleanup_stale(&mut self) -> io::Result<usize> {
        Ok(0)
    }
}

/// A way to run `nft` (tests: a recording runner).
pub trait CommandRunner: Send {
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&str>) -> io::Result<()>;
}

/// Runs the real program.
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&str>) -> io::Result<()> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut c = Command::new(program);
        c.args(args).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = c.spawn()?;
        if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
            si.write_all(text.as_bytes())?;
        }
        let out = child.wait_with_output()?;
        if out.status.success() { Ok(()) } else { Err(io::Error::other(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))) }
    }
}

/// The real host: rtnetlink for rules and routes, `nft` for the firewall table, `systemd-resolved` for DNS.
pub struct KernelHostNet {
    rtnl: Rtnl,
    runner: Box<dyn CommandRunner>,
    dns: Option<Arc<dyn HostDns>>,
}

impl KernelHostNet {
    pub fn open(runner: Box<dyn CommandRunner>, dns: Option<Arc<dyn HostDns>>) -> io::Result<KernelHostNet> {
        Ok(KernelHostNet { rtnl: Rtnl::open()?, runner, dns })
    }
}

fn is_gone(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOENT) | Some(libc::ESRCH) | Some(libc::EADDRNOTAVAIL))
}

impl HostNet for KernelHostNet {
    fn apply(&mut self, op: &HostOp) -> io::Result<()> {
        match op {
            HostOp::AddRule(r) => match self.rtnl.rule(true, r) {
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
                other => other,
            },
            HostOp::DelRule(r) => match self.rtnl.rule(false, r) {
                Err(e) if is_gone(&e) => Ok(()),
                other => other,
            },
            HostOp::AddRoute(r) => match self.rtnl.route(true, r) {
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
                other => other,
            },
            HostOp::DelRoute(r) => match self.rtnl.route(false, r) {
                Err(e) if is_gone(&e) => Ok(()),
                other => other,
            },
            HostOp::DnsSet { ifindex, servers, domains, default_route, .. } => match &self.dns {
                Some(d) => d.set_link_dns(*ifindex as i32, servers, domains, *default_route).map_err(io::Error::other),
                None => Err(io::Error::new(io::ErrorKind::Unsupported, "no resolver backend")),
            },
            HostOp::DnsRevert { ifindex, .. } => match &self.dns {
                Some(d) => d.revert_link(*ifindex as i32).map_err(io::Error::other),
                None => Ok(()),
            },
            HostOp::NftLoad { script } => self.runner.run("nft", &["-f", "-"], Some(script)),
            HostOp::NftDelete => match self.runner.run("nft", &["delete", "table", "inet", crate::nft::TABLE], None) {
                // "No such file or directory": the table is not there
                Err(e) if e.to_string().contains("No such file") => Ok(()),
                other => other,
            },
        }
    }

    fn connected_prefixes(&mut self, skip: &[u32]) -> io::Result<Vec<Connected>> {
        let loopbacks: Vec<u32> = self.rtnl.dump_links()?.into_iter().filter(|l| l.1 & 8 != 0 /* IFF_LOOPBACK */).map(|l| l.0).collect();
        let up: std::collections::HashSet<u32> = self.rtnl.dump_links()?.into_iter().filter(|l| l.1 & rtnl::IFF_UP != 0).map(|l| l.0).collect();
        let mut out = Vec::new();
        for fam in [AF_INET, AF_INET6] {
            for r in self.rtnl.dump_routes(fam)? {
                if r.table != rtnl::RT_TABLE_MAIN || r.route_type != RTN_UNICAST || r.gateway.is_some() || r.dst.prefix_length() == 0 {
                    continue;
                }
                if r.oif == 0 || skip.contains(&r.oif) || loopbacks.contains(&r.oif) || !up.contains(&r.oif) {
                    continue;
                }
                let c = Connected { prefix: r.dst, ifindex: r.oif };
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        Ok(out)
    }

    fn cleanup_stale(&mut self) -> io::Result<usize> {
        let mut n = 0;
        for fam in [AF_INET, AF_INET6] {
            for r in self.rtnl.dump_rules(fam)? {
                if (7000..=7199).contains(&r.priority) {
                    // (`Rtnl::rule` deletes in both families when the rule has no destination: the second pass finds nothing left)
                    if self.rtnl.rule(false, &r).is_ok() {
                        n += 1;
                    }
                }
            }
            for r in self.rtnl.dump_routes(fam)? {
                if r.table == crate::plan::TABLE && self.rtnl.route(false, &r).is_ok() {
                    n += 1;
                }
            }
        }
        if self.runner.run("nft", &["delete", "table", "inet", crate::nft::TABLE], None).is_ok() {
            n += 1;
        }
        Ok(n)
    }

    fn route_oif(&mut self, dst: IpAddr) -> io::Result<Option<u32>> {
        match self.rtnl.route_get(dst, None, 0) {
            Ok((oif, _)) => Ok(Some(oif)),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENETUNREACH) | Some(libc::EACCES) | Some(libc::EHOSTUNREACH)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// What a [`RecordingHostNet`] saw (shared with the test through an `Arc`).
#[derive(Default)]
pub struct Recorded {
    /// Every op applied, in order (failed ones too).
    pub ops: Vec<HostOp>,
    /// `ops` as shell commands.
    pub commands: Vec<String>,
    /// The rtnetlink messages of the ops, in order (sequence numbers 1, 2, ...).
    pub netlink: Vec<Vec<u8>>,
    /// The state the ops leave: rules, routes, dns, nft table (what a kernel would hold).
    pub rules: Vec<RuleSpec>,
    pub routes: Vec<RouteSpec>,
    pub dns: Vec<(u32, Vec<IpAddr>, Vec<String>, bool)>,
    pub nft: Option<String>,
    /// Scripted answers.
    pub connected: Vec<Connected>,
    /// `route_oif` answers by destination (default: the interface of the connected prefix containing it).
    pub oif_override: Vec<(IpAddr, Option<u32>)>,
    /// Make every op whose command line contains this fail with `EPERM`.
    pub fail_matching: Option<String>,
    seq: u32,
}

impl Recorded {
    pub fn clear_log(&mut self) {
        self.ops.clear();
        self.commands.clear();
        self.netlink.clear();
    }
}

/// A [`HostNet`] that records instead of changing anything.
#[derive(Clone, Default)]
pub struct RecordingHostNet(pub Arc<Mutex<Recorded>>);

impl RecordingHostNet {
    pub fn new() -> RecordingHostNet {
        RecordingHostNet::default()
    }
    pub fn with_lan(prefixes: &[(&str, u32)]) -> RecordingHostNet {
        let r = RecordingHostNet::default();
        r.0.lock().unwrap().connected = prefixes.iter().map(|(p, i)| Connected { prefix: p.parse().unwrap(), ifindex: *i }).collect();
        r
    }
    pub fn commands(&self) -> Vec<String> {
        self.0.lock().unwrap().commands.clone()
    }
    pub fn take_commands(&self) -> Vec<String> {
        let mut g = self.0.lock().unwrap();
        g.ops.clear();
        g.netlink.clear();
        std::mem::take(&mut g.commands)
    }
}

impl HostNet for RecordingHostNet {
    fn apply(&mut self, op: &HostOp) -> io::Result<()> {
        let mut g = self.0.lock().unwrap();
        let cmd = op.to_string();
        g.ops.push(op.clone());
        g.commands.push(cmd.clone());
        let seq = g.seq + 1;
        let msgs = op.netlink(seq);
        g.seq += msgs.len().max(1) as u32;
        g.netlink.extend(msgs);
        if g.fail_matching.as_deref().is_some_and(|m| cmd.contains(m)) {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        match op {
            HostOp::AddRule(r) => {
                if !g.rules.contains(r) {
                    g.rules.push(r.clone());
                }
            }
            HostOp::DelRule(r) => g.rules.retain(|x| x != r),
            HostOp::AddRoute(r) => {
                if !g.routes.contains(r) {
                    g.routes.push(r.clone());
                }
            }
            HostOp::DelRoute(r) => g.routes.retain(|x| x != r),
            HostOp::DnsSet { ifindex, servers, domains, default_route, .. } => {
                g.dns.retain(|d| d.0 != *ifindex);
                g.dns.push((*ifindex, servers.clone(), domains.clone(), *default_route));
            }
            HostOp::DnsRevert { ifindex, .. } => g.dns.retain(|d| d.0 != *ifindex),
            HostOp::NftLoad { script } => g.nft = Some(script.clone()),
            HostOp::NftDelete => g.nft = None,
        }
        Ok(())
    }

    fn connected_prefixes(&mut self, skip: &[u32]) -> io::Result<Vec<Connected>> {
        Ok(self.0.lock().unwrap().connected.iter().filter(|c| !skip.contains(&c.ifindex)).cloned().collect())
    }

    fn cleanup_stale(&mut self) -> io::Result<usize> {
        let mut g = self.0.lock().unwrap();
        let n = g.rules.iter().filter(|r| (7000..=7199).contains(&r.priority)).count() + g.routes.iter().filter(|r| r.table == 5100).count() + usize::from(g.nft.is_some());
        g.rules.retain(|r| !(7000..=7199).contains(&r.priority));
        g.routes.retain(|r| r.table != 5100);
        g.nft = None;
        if n > 0 {
            g.commands.push("cleanup: ip rule del priority 7000-7199; ip route flush table 5100; nft delete table inet rbvpn".into());
        }
        Ok(n)
    }

    fn route_oif(&mut self, dst: IpAddr) -> io::Result<Option<u32>> {
        let g = self.0.lock().unwrap();
        if let Some((_, v)) = g.oif_override.iter().find(|(d, _)| *d == dst) {
            return Ok(*v);
        }
        Ok(g.connected.iter().find(|c| c.prefix.contains(dst)).map(|c| c.ifindex))
    }
}
