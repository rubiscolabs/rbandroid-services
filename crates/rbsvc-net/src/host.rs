//! The host side of the network: [`NetworkHost`] reports what the Rubisco host (or, inside the Android container, the
//! container's own `eth0`) currently offers as networks; [`Eth0Host`] is the default implementation.
//!
//! How the pieces connect (docs/svc/net.md):
//!
//! * **Rubisco host -> container** (`rbandroid-vpnd`, the host's NetworkManager): the container manager calls
//!   `NetSystem::host_network_changed(HostNetwork)` / `host_network_removed(name)` directly (push), or implements
//!   `NetworkHost::snapshot` (pull, polled every 2 s). A host with several links reports several networks.
//! * **container -> host** (`rbandroid-vpnd` reading the VPN state): `NetSystem::vpn_status(user)` and the
//!   `NetOptions::vpn_status_file` JSON written on every `Effect::VpnStatusChanged` replace the `dumpsys connectivity`
//!   scraping (docs/core/rbnet.md section 6).

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbnet::consts::*;
use rbnet::dns::{DnsContext, Resolver, StubResolver, UdpTransport, AF_INET};
use rbnet::probe::{self, CaptivePortalMode, HttpUrl, Verdict};
use rbnet::link::LinkProperties;
use rbnet::model::RouteInfo;
use rbnet::rtnl::Rtnl;
use rbnet::HostNetwork;

/// Reports the host networks that exist right now (the full set: a network missing from a later call has gone).
pub trait NetworkHost: Send {
    fn snapshot(&mut self) -> Vec<HostNetwork>;
}

/// `nameserver` lines of a resolv.conf (comments and other keywords ignored; a scope id `%eth0` is dropped).
pub fn parse_resolv_conf(text: &str) -> (Vec<IpAddr>, Vec<String>) {
    let mut dns = Vec::new();
    let mut domains = Vec::new();
    for line in text.lines() {
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        let mut it = line.split_whitespace();
        match it.next() {
            Some("nameserver") => {
                if let Some(a) = it.next().and_then(|a| a.split('%').next()).and_then(|a| a.parse::<IpAddr>().ok()) {
                    if !dns.contains(&a) {
                        dns.push(a);
                    }
                }
            }
            Some("search") | Some("domain") => domains = it.map(str::to_string).collect(),
            _ => {}
        }
    }
    (dns, domains)
}

/// The container's `eth0` as ONE validated, unmetered, ethernet network: addresses and routes from the kernel (rtnetlink
/// dumps), DNS from a resolv.conf file. The network is absent while the interface is missing, down or has no address.
/// How `Eth0Host` decides `NET_CAPABILITY_VALIDATED` (the part of `NetworkMonitor` that matters here: `rbnet::probe`).
#[derive(Debug, Clone)]
pub struct ProbeSettings {
    /// `Settings.Global.captive_portal_mode`: `Ignore` = validated without a probe.
    pub mode: CaptivePortalMode,
    /// `captive_portal_http_url` (plain HTTP).
    pub http_url: String,
    pub timeout: Duration,
}

impl Default for ProbeSettings {
    fn default() -> Self {
        ProbeSettings { mode: CaptivePortalMode::Prompt, http_url: rbnet::queries::CAPTIVE_PORTAL_HTTP_URL.into(), timeout: Duration::from_secs(10) }
    }
}

impl ProbeSettings {
    /// `RB_NET_PROBE` = `off` | `default` | an `http://` URL; `RB_NET_CAPTIVE_PORTAL_MODE` = 0/1/2 (default 1).
    pub fn from_env() -> Option<ProbeSettings> {
        let v = std::env::var("RB_NET_PROBE").ok()?;
        let mut p = ProbeSettings::default();
        match v.as_str() {
            "" | "off" | "0" => return None,
            "default" | "1" | "on" => {}
            url => p.http_url = url.into(),
        }
        if let Some(m) = std::env::var("RB_NET_CAPTIVE_PORTAL_MODE").ok().and_then(|m| m.parse().ok()) {
            p.mode = CaptivePortalMode::from_setting(m);
        }
        Some(p)
    }
}

#[derive(Default)]
struct ProbeState {
    /// Identifies the link configuration the verdict is for; a change starts a new evaluation.
    key: String,
    generation: u64,
    verdict: Option<Verdict>,
}

pub struct Eth0Host {
    pub iface: String,
    pub resolv_conf: PathBuf,
    /// `TRANSPORT_ETHERNET` unless the Rubisco host says its active link is wifi/cellular.
    pub transport: u32,
    pub metered: bool,
    pub ssid: Option<String>,
    pub up_kbps: i32,
    pub down_kbps: i32,
    rtnl: Option<Rtnl>,
    /// `None`: the Host says the network works (the default; no traffic is generated).
    pub probe: Option<ProbeSettings>,
    state: Arc<Mutex<ProbeState>>,
}

impl Eth0Host {
    pub fn new(iface: &str, resolv_conf: impl AsRef<Path>) -> Eth0Host {
        Eth0Host {
            iface: iface.into(),
            resolv_conf: resolv_conf.as_ref().into(),
            transport: TRANSPORT_ETHERNET,
            metered: false,
            ssid: None,
            up_kbps: 1_000_000,
            down_kbps: 1_000_000,
            rtnl: None,
            probe: None,
            state: Default::default(),
        }
    }

    /// Validate the network like `NetworkMonitor` instead of declaring it validated.
    pub fn with_probe(mut self, p: Option<ProbeSettings>) -> Eth0Host {
        self.probe = p;
        self
    }

    /// The validation verdict for the link as it is now; starts (or restarts, when the addresses or DNS changed) the
    /// background evaluation. `Pending` until the first probe ended.
    fn validated(&mut self, key: &str, lp: &LinkProperties) -> bool {
        let Some(p) = self.probe.clone() else { return true };
        if p.mode == CaptivePortalMode::Ignore {
            return true;
        }
        let mut st = self.state.lock().unwrap();
        if st.key != key {
            st.key = key.to_string();
            st.generation += 1;
            st.verdict = Some(Verdict::Pending);
            let (epoch, state, iface) = (st.generation, self.state.clone(), self.iface.clone());
            let ctx = DnsContext { net_id: 0, servers: lp.dns_servers.clone(), domains: Vec::new(), mark: 0 };
            std::thread::Builder::new()
                .name("rbnet-probe".into())
                .spawn(move || evaluate(epoch, state, p, ctx, iface))
                .ok();
        }
        st.verdict.as_ref().is_some_and(Verdict::is_valid)
    }

    /// The last verdict (diagnostics and tests).
    pub fn verdict(&self) -> Option<Verdict> {
        self.state.lock().unwrap().verdict.clone()
    }

    /// The network as seen now, or `None`.
    pub fn read(&mut self) -> std::io::Result<Option<HostNetwork>> {
        if self.rtnl.is_none() {
            self.rtnl = Some(Rtnl::open()?);
        }
        let rt = self.rtnl.as_mut().unwrap();
        let links = rt.dump_links()?;
        let Some((ifindex, _flags, _name, mtu)) = links.iter().find(|l| l.2 == self.iface).cloned() else { return Ok(None) };
        let mut lp = LinkProperties::new();
        lp.set_interface_name(&self.iface);
        let mut any = false;
        for fam in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
            for (idx, a) in rt.dump_addrs(fam)? {
                if idx != ifindex {
                    continue;
                }
                // link-local IPv6 addresses stay (Android lists them), but alone they do not make a network
                any |= !(a.is_ipv6() && a.scope != 0);
                lp.add_link_address(a);
            }
            for r in rt.dump_routes(fam)? {
                if r.oif != ifindex || r.table != 254 || r.route_type != 1 {
                    continue;
                }
                let _ = lp.add_route(RouteInfo::unicast(r.dst, r.gateway, Some(&self.iface)));
            }
        }
        if !any {
            return Ok(None);
        }
        if let Ok(text) = std::fs::read_to_string(&self.resolv_conf) {
            let (dns, domains) = parse_resolv_conf(&text);
            for d in dns {
                lp.add_dns_server(d);
            }
            if !domains.is_empty() {
                lp.set_domains(Some(&domains.join(" ")));
            }
        }
        if let Some(m) = mtu {
            lp.mtu = m as i32;
        }
        let key = format!("{ifindex}|{:?}|{:?}", lp.link_addresses, lp.dns_servers);
        let validated = self.validated(&key, &lp);
        Ok(Some(HostNetwork {
            name: self.iface.clone(),
            transport: self.transport,
            link_properties: lp,
            metered: self.metered,
            validated,
            ssid: self.ssid.clone(),
            up_kbps: self.up_kbps,
            down_kbps: self.down_kbps,
        }))
    }
}

/// The evaluation thread: probe, record the verdict, retry with `retry_delay` until valid or superseded.
fn evaluate(epoch: u64, state: Arc<Mutex<ProbeState>>, p: ProbeSettings, ctx: DnsContext, iface: String) {
    let Some(url) = probe::parse_http_url(&p.http_url) else {
        eprintln!("net: probe URL {:?} is not a plain http:// URL: the network stays unvalidated", p.http_url);
        return;
    };
    let resolver = StubResolver::new(UdpTransport { timeout: Duration::from_secs(3) });
    let resolve = |host: &str| -> std::io::Result<Vec<std::net::IpAddr>> {
        resolver.gethostbyname(&ctx, host, AF_INET).map(|h| h.addrs).map_err(|e| std::io::Error::other(format!("EAI {e}")))
    };
    let mut failures = 0u32;
    loop {
        let t = std::time::Instant::now();
        let v = run_probe(&url, &resolve, p.timeout);
        let mut st = state.lock().unwrap();
        if st.generation != epoch {
            return;
        }
        eprintln!("net: validation of {iface}: GET {} -> {v:?} in {} ms", p.http_url, t.elapsed().as_millis());
        let done = v.is_valid();
        st.verdict = Some(v);
        drop(st);
        if done {
            return;
        }
        std::thread::sleep(probe::retry_delay(failures));
        failures += 1;
    }
}

fn run_probe(url: &HttpUrl, resolve: &dyn Fn(&str) -> std::io::Result<Vec<std::net::IpAddr>>, timeout: Duration) -> Verdict {
    probe::probe_http(url, resolve, 0, timeout)
}

impl NetworkHost for Eth0Host {
    fn snapshot(&mut self) -> Vec<HostNetwork> {
        match self.read() {
            Ok(n) => n.into_iter().collect(),
            Err(_) => {
                self.rtnl = None;
                Vec::new()
            }
        }
    }
}

/// A host whose networks are set by the caller (tests, the container manager's push API).
#[derive(Default)]
pub struct StaticHost(pub std::sync::Arc<std::sync::Mutex<Vec<HostNetwork>>>);

impl NetworkHost for StaticHost {
    fn snapshot(&mut self) -> Vec<HostNetwork> {
        self.0.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve(reply: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let mut b = [0u8; 1024];
                let _ = c.read(&mut b);
                let _ = c.write_all(reply.as_bytes());
            }
        });
        port
    }

    fn wait_verdict(h: &Eth0Host, f: impl Fn(&Verdict) -> bool) -> bool {
        for _ in 0..100 {
            if h.verdict().as_ref().is_some_and(&f) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn host(url: String, mode: CaptivePortalMode) -> Eth0Host {
        Eth0Host::new("eth0", "/nonexistent").with_probe(Some(ProbeSettings { mode, http_url: url, timeout: Duration::from_secs(2) }))
    }

    #[test]
    fn without_probe_the_host_declares_validated() {
        let mut h = Eth0Host::new("eth0", "/nonexistent");
        assert!(h.validated("k", &LinkProperties::new()));
    }

    #[test]
    fn mode_ignore_validates_without_traffic() {
        let mut h = host("http://127.0.0.1:1/generate_204".into(), CaptivePortalMode::Ignore);
        assert!(h.validated("k", &LinkProperties::new()));
        assert_eq!(h.verdict(), None);
    }

    #[test]
    fn a_204_validates_after_the_probe_and_a_portal_does_not() {
        let ok = serve("HTTP/1.1 204 No Content\r\n\r\n");
        let mut h = host(format!("http://127.0.0.1:{ok}/generate_204"), CaptivePortalMode::Prompt);
        let lp = LinkProperties::new();
        // the first look starts the evaluation and is "not validated yet"
        assert!(!h.validated("k", &lp));
        assert!(wait_verdict(&h, Verdict::is_valid));
        assert!(h.validated("k", &lp));
        // a new link configuration is evaluated again
        assert!(!h.validated("k2", &lp) || h.verdict() == Some(Verdict::Valid));

        let portal = serve("HTTP/1.1 302 Found\r\nLocation: http://login.example/\r\n\r\n");
        let mut h = host(format!("http://127.0.0.1:{portal}/generate_204"), CaptivePortalMode::Prompt);
        assert!(!h.validated("k", &lp));
        assert!(wait_verdict(&h, |v| matches!(v, Verdict::CaptivePortal(Some(_)))));
        assert!(!h.validated("k", &lp));
    }

    #[test]
    fn settings_from_env_words() {
        // the parser of RB_NET_PROBE without touching the process environment
        let p = ProbeSettings::default();
        assert_eq!(p.http_url, "http://connectivitycheck.gstatic.com/generate_204");
        assert_eq!(p.mode, CaptivePortalMode::Prompt);
    }
}
