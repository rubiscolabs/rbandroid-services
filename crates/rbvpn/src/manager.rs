//! [`VpnManager`]: what the shell and `rbandroid vpn` talk to. It follows the Android side's running VPNs (`VpnBackend`), keeps
//! the host side in step with each one's scope (routes through a [`Controller`], or the rootless [`Gateway`]), and answers
//! `rbshell_api::vpn::VpnControl`.
//!
//! Who may do what (docs/svc/net.md "Security"):
//! * going back to `android-only` and `disconnect` are always allowed to every caller (they remove privilege);
//! * `system` from the shell ([`Caller::Shell`]) is the user's own decision and applies at once (and may be remembered);
//! * `system` from anybody else raises the prompt "`<app>` wants to route your whole device" through the shell's prompt seam and
//!   changes nothing until the user accepts.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rbnet::vpn::{ScopeAuthority, ScopeOutcome, VpnScope as NetScope, VpnStatus};
use rbshell_api::vpn::{Caller, ScopeResult, VpnControl, VpnEvents, VpnInfo, VpnOptions, VpnPhase, VpnScope};

use crate::controller::Controller;
use crate::plan::Tunnel;
use crate::socks::{Gateway, GatewayConfig};

/// The Android side as the manager needs it.
pub trait VpnBackend: Send + Sync {
    fn statuses(&self) -> Vec<VpnStatus>;
    fn set_scope(&self, user_id: i32, scope: NetScope, authority: ScopeAuthority, remember: bool) -> Result<ScopeOutcome, String>;
    fn disconnect(&self, user_id: i32) -> bool;
    /// `if_nametoindex` of the tunnel (a fake in tests).
    fn ifindex(&self, iface: &str) -> Option<u32>;
}

/// The real backend: `rbsvc_net::NetSystem`.
pub struct NetBackend(pub Arc<rbsvc_net::NetSystem>);

impl VpnBackend for NetBackend {
    fn statuses(&self) -> Vec<VpnStatus> {
        self.0.vpn_statuses()
    }
    fn set_scope(&self, user_id: i32, scope: NetScope, authority: ScopeAuthority, remember: bool) -> Result<ScopeOutcome, String> {
        self.0.set_vpn_scope(user_id, scope, authority, remember).map_err(|e| format!("{e:?}"))
    }
    fn disconnect(&self, user_id: i32) -> bool {
        self.0.disconnect_vpn(user_id)
    }
    fn ifindex(&self, iface: &str) -> Option<u32> {
        rbnet::tun::ifindex(iface).ok()
    }
}

/// Labels and icons of the VPN apps.
pub trait AppInfo: Send + Sync {
    fn label(&self, package: &str) -> Option<String>;
    fn icon(&self, package: &str) -> Option<String>;
}

pub struct NoAppInfo;
impl AppInfo for NoAppInfo {
    fn label(&self, _: &str) -> Option<String> {
        None
    }
    fn icon(&self, _: &str) -> Option<String> {
        None
    }
}

/// How the host side serves `system` scope.
pub enum HostSide {
    /// Policy routes + DNS + kill switch on this host (rootful: the phone / the OS with root).
    Routes(Controller),
    /// The rootless fallback: a SOCKS5 + DNS gateway.
    Gateway(GatewayConfig),
    /// Nothing can be done (system scope is refused).
    None,
}

struct Inner {
    side: HostSide,
    gateway: Option<(Tunnel, Gateway)>,
    options: VpnOptions,
    /// The last list told to the shell.
    infos: Vec<VpnInfo>,
    /// Where `Blocked` keeps a VPN that is gone (the shell shows it, the user releases it).
    ghost: Option<VpnInfo>,
    last_seen: Option<VpnInfo>,
    options_file: Option<std::path::PathBuf>,
}

pub struct VpnManager {
    backend: Arc<dyn VpnBackend>,
    apps: Arc<dyn AppInfo>,
    inner: Mutex<Inner>,
    events: Mutex<Option<Arc<dyn VpnEvents>>>,
    t0: Instant,
}

pub fn vpn_id(user_id: i32, package: &str) -> String {
    format!("{user_id}:{package}")
}

fn parse_id(id: &str) -> Option<(i32, &str)> {
    let (u, p) = id.split_once(':')?;
    Some((u.parse().ok()?, p))
}

fn scope_of(s: NetScope) -> VpnScope {
    match s {
        NetScope::AndroidOnly => VpnScope::AndroidOnly,
        NetScope::System => VpnScope::System,
    }
}

fn tunnel_of(s: &VpnStatus, ifindex: u32) -> Tunnel {
    Tunnel {
        iface: s.interface.clone(),
        ifindex,
        net_id: s.net_id,
        addresses: s.addresses.clone(),
        routes: s.routes.clone(),
        dns: s.dns_servers.clone(),
        search_domains: s.search_domains.clone(),
        mtu: s.mtu,
    }
}

impl VpnManager {
    pub fn new(backend: Arc<dyn VpnBackend>, apps: Arc<dyn AppInfo>, side: HostSide) -> Arc<VpnManager> {
        let mut side = side;
        if let HostSide::Routes(c) = &mut side {
            // a crash or a restart must not leave the host half-routed (or blocked) with nobody to release it: start from nothing
            c.cleanup_stale();
        }
        Arc::new(VpnManager {
            backend,
            apps,
            inner: Mutex::new(Inner { side, gateway: None, options: VpnOptions::default(), infos: Vec::new(), ghost: None, last_seen: None, options_file: None }),
            events: Mutex::new(None),
            t0: Instant::now(),
        })
    }

    /// Keeps the host side's settings in a file (`kill_switch=true` lines), read now and written on every change.
    pub fn persist_options(&self, path: impl Into<std::path::PathBuf>) {
        let path = path.into();
        let mut o = VpnOptions::default();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for l in text.lines() {
                match l.split_once('=') {
                    Some(("kill_switch", v)) => o.kill_switch = v.trim() == "true",
                    Some(("block_ipv6", v)) => o.block_ipv6 = v.trim() != "false",
                    Some(("exclude", v)) => o.exclude = v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect(),
                    _ => {}
                }
            }
        }
        let mut g = self.inner.lock().unwrap();
        g.options_file = Some(path);
        if let HostSide::Routes(c) = &mut g.side {
            let _ = c.set_options(o.clone());
        }
        g.options = o;
    }

    pub fn set_events(&self, e: Arc<dyn VpnEvents>) {
        *self.events.lock().unwrap() = Some(e);
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    /// Follows the Android side: call it whenever a VPN changes (`NetSystem::watch_vpns`) and about every 500 ms (probes, timers).
    pub fn refresh(&self) {
        let statuses = self.backend.statuses();
        let now = self.now_ms();
        let (changed, list) = {
            let mut g = self.inner.lock().unwrap();
            self.sync(&mut g, &statuses, now)
        };
        if changed {
            if let Some(e) = self.events.lock().unwrap().clone() {
                e.changed(&list);
            }
        }
    }

    /// The timer: `refresh` every `period` on a thread that ends when the manager is dropped.
    pub fn spawn_timer(self: &Arc<Self>, period: std::time::Duration) {
        let w = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("rbvpn-timer".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(period);
                    let Some(m) = w.upgrade() else { return };
                    m.refresh();
                }
            })
            .ok();
    }

    fn sync(&self, g: &mut Inner, statuses: &[VpnStatus], now: u64) -> (bool, Vec<VpnInfo>) {
        let main = statuses.first();
        let tunnel = main.and_then(|s| self.backend.ifindex(&s.interface).map(|i| tunnel_of(s, i)));
        let scope = main.map(|s| scope_of(s.scope)).unwrap_or(VpnScope::AndroidOnly);
        let mut phase = VpnPhase::AndroidOnly;
        let mut problem = String::new();
        let mut ghost_blocked = false;
        let kill_switch = g.options.kill_switch;
        match &mut g.side {
            HostSide::Routes(c) => {
                c.set_state(tunnel.clone(), scope, now);
                c.tick(now);
                phase = c.phase();
                problem = c.problem().to_string();
                ghost_blocked = phase == VpnPhase::Blocked && tunnel.is_none();
            }
            HostSide::Gateway(cfg) => {
                let want = tunnel.clone().filter(|_| scope == VpnScope::System);
                let running = g.gateway.as_ref().map(|(t, _)| t.clone());
                if want != running {
                    if let Some((_, mut gw)) = g.gateway.take() {
                        gw.stop();
                    }
                    if let Some(t) = want {
                        match Gateway::start(cfg, &t) {
                            Ok(gw) => g.gateway = Some((t, gw)),
                            Err(e) => problem = format!("cannot start the SOCKS gateway: {e}"),
                        }
                    }
                }
                phase = if g.gateway.is_some() { VpnPhase::Active } else { VpnPhase::AndroidOnly };
            }
            HostSide::None => {}
        }
        let mut list = Vec::new();
        for (i, s) in statuses.iter().enumerate() {
            let mut info = self.info_of(s, kill_switch);
            if i == 0 {
                info.phase = phase;
                info.problem = problem.clone();
            } else {
                info.phase = VpnPhase::AndroidOnly;
            }
            list.push(info);
        }
        if let Some(i) = list.first() {
            g.last_seen = Some(i.clone());
        }
        if ghost_blocked {
            let mut gh = g.ghost.clone().or_else(|| g.last_seen.clone()).unwrap_or_default();
            gh.phase = VpnPhase::Blocked;
            gh.problem = problem.clone();
            gh.scope = VpnScope::System;
            gh.interface.clear();
            gh.kill_switch = true;
            g.ghost = Some(gh.clone());
            list.push(gh);
        } else {
            g.ghost = None;
            if statuses.is_empty() {
                g.last_seen = None;
            }
        }
        let changed = list != g.infos;
        g.infos = list.clone();
        (changed, list)
    }

    fn info_of(&self, s: &VpnStatus, kill_switch: bool) -> VpnInfo {
        VpnInfo {
            id: vpn_id(s.user_id, &s.package),
            user_id: s.user_id,
            package: s.package.clone(),
            label: self.apps.label(&s.package).unwrap_or_else(|| s.package.clone()),
            icon: self.apps.icon(&s.package).unwrap_or_default(),
            session: s.session.clone().unwrap_or_default(),
            interface: s.interface.clone(),
            addresses: s.addresses.iter().map(|a| format!("{}/{}", a.address, a.prefix_length)).collect(),
            routes: s.routes.iter().map(|r| r.to_string()).collect(),
            dns: s.dns_servers.clone(),
            search_domains: s.search_domains.clone(),
            mtu: s.mtu,
            always_on: s.always_on,
            lockdown: s.lockdown,
            scope: scope_of(s.scope),
            phase: VpnPhase::AndroidOnly,
            problem: String::new(),
            scope_pending: s.scope_pending,
            kill_switch,
            started_ms: s.start_time_ms,
        }
    }

    /// The commands the host side has applied (diagnostics, tests).
    pub fn installed(&self) -> Vec<String> {
        match &self.inner.lock().unwrap().side {
            HostSide::Routes(c) => c.installed().iter().map(|o| o.to_string()).collect(),
            _ => vec![],
        }
    }

    /// Where the SOCKS gateway listens now, if it runs.
    pub fn gateway(&self) -> Option<(crate::socks::Listen, Option<std::net::SocketAddr>)> {
        self.inner.lock().unwrap().gateway.as_ref().map(|(_, g)| (g.socks.clone(), g.dns))
    }

    pub fn take_controller_log(&self) -> Vec<String> {
        match &mut self.inner.lock().unwrap().side {
            HostSide::Routes(c) => c.take_log(),
            _ => vec![],
        }
    }
}

impl VpnControl for VpnManager {
    fn list(&self) -> Vec<VpnInfo> {
        self.refresh();
        self.inner.lock().unwrap().infos.clone()
    }

    fn set_scope(&self, id: &str, scope: VpnScope, caller: Caller, remember: bool) -> ScopeResult {
        let Some((user, package)) = parse_id(id) else { return ScopeResult::UnknownVpn };
        // a held (Blocked) ghost: the user's way out is "android-only" (= release)
        {
            let mut g = self.inner.lock().unwrap();
            if g.ghost.as_ref().is_some_and(|x| x.id == id) {
                if scope == VpnScope::AndroidOnly {
                    if let HostSide::Routes(c) = &mut g.side {
                        c.release();
                    }
                    drop(g);
                    self.refresh();
                    return ScopeResult::Applied;
                }
                return ScopeResult::Refused("the VPN is gone; release the kill switch first".into());
            }
        }
        let known = self.backend.statuses().iter().any(|s| s.user_id == user && s.package == package);
        if !known {
            return ScopeResult::UnknownVpn;
        }
        if scope == VpnScope::System && matches!(self.inner.lock().unwrap().side, HostSide::None) {
            return ScopeResult::Refused("this system has no host side for VPNs (no root, no gateway)".into());
        }
        let authority = if caller == Caller::Shell { ScopeAuthority::User } else { ScopeAuthority::Unconfirmed };
        let ns = match scope {
            VpnScope::AndroidOnly => NetScope::AndroidOnly,
            VpnScope::System => NetScope::System,
        };
        let r = self.backend.set_scope(user, ns, authority, remember && caller == Caller::Shell);
        self.refresh();
        match r {
            Ok(ScopeOutcome::Applied) => ScopeResult::Applied,
            Ok(ScopeOutcome::NeedsConsent) => ScopeResult::ConsentRequested,
            Err(e) => ScopeResult::Refused(e),
        }
    }

    fn disconnect(&self, id: &str) -> bool {
        let Some((user, package)) = parse_id(id) else { return false };
        {
            let mut g = self.inner.lock().unwrap();
            if g.ghost.as_ref().is_some_and(|x| x.id == id) {
                if let HostSide::Routes(c) = &mut g.side {
                    c.release();
                }
                drop(g);
                self.refresh();
                return true;
            }
            // the user ends the VPN on purpose: the kill switch must not hold the host afterwards
            if let HostSide::Routes(c) = &mut g.side {
                if self.backend.statuses().iter().any(|s| s.user_id == user && s.package == package) {
                    c.release();
                }
            }
        }
        let ok = self.backend.disconnect(user);
        self.refresh();
        ok
    }

    fn options(&self) -> VpnOptions {
        self.inner.lock().unwrap().options.clone()
    }

    fn set_options(&self, options: VpnOptions) -> Result<(), String> {
        {
            let mut g = self.inner.lock().unwrap();
            if let HostSide::Routes(c) = &mut g.side {
                c.set_options(options.clone())?;
            }
            for e in &options.exclude {
                e.parse::<rbnet::model::IpPrefix>().map_err(|_| format!("not a prefix: {e}"))?;
            }
            g.options = options.clone();
            if let Some(p) = &g.options_file {
                let text = format!("kill_switch={}\nblock_ipv6={}\nexclude={}\n", options.kill_switch, options.block_ipv6, options.exclude.join(","));
                let _ = std::fs::write(p, text);
            }
        }
        self.refresh();
        Ok(())
    }
}

/// Test aid: a backend that serves a scripted list and records what was asked of it.
#[derive(Default)]
pub struct FakeBackend {
    pub statuses: Mutex<Vec<VpnStatus>>,
    pub calls: Mutex<Vec<String>>,
    pub needs_consent: Mutex<bool>,
    pub ifindex: Mutex<BTreeMap<String, u32>>,
}

impl VpnBackend for FakeBackend {
    fn statuses(&self) -> Vec<VpnStatus> {
        self.statuses.lock().unwrap().clone()
    }
    fn set_scope(&self, user_id: i32, scope: NetScope, authority: ScopeAuthority, remember: bool) -> Result<ScopeOutcome, String> {
        self.calls.lock().unwrap().push(format!("set_scope {user_id} {} {authority:?} remember={remember}", scope.as_str()));
        if scope == NetScope::System && authority == ScopeAuthority::Unconfirmed && *self.needs_consent.lock().unwrap() {
            return Ok(ScopeOutcome::NeedsConsent);
        }
        if let Some(s) = self.statuses.lock().unwrap().iter_mut().find(|s| s.user_id == user_id) {
            s.scope = scope;
        }
        Ok(ScopeOutcome::Applied)
    }
    fn disconnect(&self, user_id: i32) -> bool {
        self.calls.lock().unwrap().push(format!("disconnect {user_id}"));
        let mut s = self.statuses.lock().unwrap();
        let had = s.iter().any(|x| x.user_id == user_id);
        s.retain(|x| x.user_id != user_id);
        had
    }
    fn ifindex(&self, iface: &str) -> Option<u32> {
        self.ifindex.lock().unwrap().get(iface).copied()
    }
}
