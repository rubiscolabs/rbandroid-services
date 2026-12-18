//! The state machine of the host side for ONE tunnel (`rbandroid-vpnd`'s `Controller`, with the kernel work behind [`HostNet`]).
//!
//! ```text
//!                        scope system + tunnel up                  VERIFY_OKS probes ok
//!   Off / AndroidOnly  ------------------------------>  Verifying ------------------------> Active
//!        ^                                                  ^                                  |  FAIL_N probes failed
//!        |  scope android-only, or no kill switch            | RECOVER_OKS ok                    v
//!        +---- tunnel gone ------------------------------  Bypassed  <------ (no kill switch) --+
//!                                                          Blocked  <------ (kill switch: tunnel gone or dead)
//!   Active + the LAN no longer reaches its own interface  ->  Failsafe (everything removed, nothing routed for `tripped` ms)
//! ```
//!
//! The controller never changes the network except through [`HostNet`]; time comes from the caller (`tick(now_ms)`), so a test drives
//! it with a fake clock, a [`RecordingHostNet`](crate::hostnet::RecordingHostNet) and a scripted [`Prober`].

use std::io;

use rbnet::model::IpPrefix;
use rbshell_api::vpn::{VpnOptions, VpnPhase, VpnScope};

use crate::hostnet::{HostNet, HostOp};
use crate::plan::{self, Policy, Tunnel};
use crate::prober::Prober;

/// Timing and thresholds (the numbers of `rbandroid-vpnd`).
#[derive(Debug, Clone)]
pub struct Settings {
    pub probe_ms: u64,
    pub verify_probe_ms: u64,
    /// Probes in a row before the host is routed.
    pub verify_oks: u32,
    /// ... before it is routed again after a failure.
    pub recover_oks: u32,
    /// Failed probes in a row = the tunnel is down.
    pub fail_n: u32,
    /// How long nothing is routed after the LAN check failed.
    pub tripped_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { probe_ms: 5_000, verify_probe_ms: 2_000, verify_oks: 2, recover_oks: 3, fail_n: 3, tripped_ms: 600_000 }
    }
}

pub struct Controller {
    host: Box<dyn HostNet>,
    prober: Box<dyn Prober>,
    st: Settings,
    options: VpnOptions,
    tunnel: Option<Tunnel>,
    /// The scope the user wants for the tunnel that is up now.
    scope: VpnScope,
    /// The tunnel last used while routed (for Blocked: the firewall names its interface; the table routes are removed with it).
    last_tunnel: Option<Tunnel>,
    phase: VpnPhase,
    problem: String,
    /// Currently applied "add" ops, in application order (what `teardown` inverts).
    installed: Vec<HostOp>,
    policy: Policy,
    oks: u32,
    fails: u32,
    next_probe_ms: u64,
    tripped_until_ms: u64,
    now_ms: u64,
    /// `System` was engaged and has not been released: a vanished tunnel is then held by the kill switch.
    engaged: bool,
    log: Vec<String>,
}

impl Controller {
    pub fn new(host: Box<dyn HostNet>, prober: Box<dyn Prober>, settings: Settings) -> Controller {
        Controller {
            host,
            prober,
            st: settings,
            options: VpnOptions::default(),
            tunnel: None,
            scope: VpnScope::AndroidOnly,
            last_tunnel: None,
            phase: VpnPhase::Off,
            problem: String::new(),
            installed: Vec::new(),
            policy: Policy::default(),
            oks: 0,
            fails: 0,
            next_probe_ms: 0,
            tripped_until_ms: 0,
            now_ms: 0,
            engaged: false,
            log: Vec::new(),
        }
    }

    /// Starts from nothing: removes what an earlier run left in the host (see [`HostNet::cleanup_stale`]).
    pub fn cleanup_stale(&mut self) -> usize {
        match self.host.cleanup_stale() {
            Ok(n) => {
                if n > 0 {
                    self.log.push(format!("removed {n} stale rule(s)/route(s)/table(s) of an earlier run"));
                }
                n
            }
            Err(e) => {
                self.log.push(format!("cleaning up an earlier run: {e}"));
                0
            }
        }
    }

    pub fn phase(&self) -> VpnPhase {
        self.phase
    }
    pub fn problem(&self) -> &str {
        &self.problem
    }
    pub fn options(&self) -> &VpnOptions {
        &self.options
    }
    pub fn installed(&self) -> &[HostOp] {
        &self.installed
    }
    /// What happened, for diagnostics (drained by the caller).
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
    /// The tunnel the held state belongs to (Blocked: the lost one).
    pub fn last_tunnel(&self) -> Option<&Tunnel> {
        self.last_tunnel.as_ref().or(self.tunnel.as_ref())
    }

    /// The Android side says: this tunnel is up with this scope (`None`: no VPN).
    pub fn set_state(&mut self, tunnel: Option<Tunnel>, scope: VpnScope, now_ms: u64) {
        self.now_ms = now_ms;
        let changed_tunnel = self.tunnel != tunnel;
        let prev = self.tunnel.take();
        self.tunnel = tunnel;
        match (&self.tunnel, scope) {
            (Some(_), VpnScope::System) => self.engaged = true,
            (Some(_), VpnScope::AndroidOnly) => self.engaged = false,
            // a vanished tunnel: `scope` the caller passes is meaningless then; `engaged` decides
            (None, _) => {}
        }
        if self.tunnel.is_some() {
            self.scope = scope;
        }
        if self.tunnel.is_none() {
            if let Some(p) = prev {
                self.last_tunnel = Some(p);
            }
        } else if changed_tunnel {
            self.oks = 0;
            self.fails = 0;
            self.next_probe_ms = now_ms;
            if self.phase == VpnPhase::Blocked && self.engaged {
                // the kill switch keeps holding while the new tunnel is verified: nothing is removed until `route()` has installed the
                // new plan (it removes the stale block AFTER the catch-all rule is in: no window in which the host is direct)
                self.log.push("a tunnel is back while the kill switch holds: verifying it".into());
            } else {
                // the tunnel changed under a routed host (another interface, other routes, other DNS): start over from nothing installed
                self.reset_installed(true);
                if matches!(self.phase, VpnPhase::Active | VpnPhase::Verifying | VpnPhase::Bypassed | VpnPhase::Failsafe) {
                    self.phase = VpnPhase::Off;
                }
            }
        }
        self.reconcile();
    }

    /// New settings (kill switch, IPv6, exemptions). Reinstalls when routed.
    pub fn set_options(&mut self, o: VpnOptions) -> Result<(), String> {
        for e in &o.exclude {
            e.parse::<IpPrefix>().map_err(|_| format!("not a prefix: {e}"))?;
            if e.ends_with("/0") {
                return Err(format!("{e} would exempt everything"));
            }
        }
        let was_routed = matches!(self.phase, VpnPhase::Active);
        let ks_off = self.options.kill_switch && !o.kill_switch;
        self.options = o;
        if was_routed {
            self.reset_installed(true);
            self.phase = VpnPhase::Verifying;
            self.oks = self.st.verify_oks.saturating_sub(1); // it was verified a moment ago: one more good probe routes again
            self.next_probe_ms = self.now_ms;
            self.probe_step(self.now_ms);
        }
        if ks_off && self.phase == VpnPhase::Blocked {
            // the user turned the kill switch off: the host is direct again
            self.release();
        }
        self.reconcile();
        Ok(())
    }

    /// Ends a held state (Blocked / Failsafe) and forgets the engagement: the host is direct.
    pub fn release(&mut self) {
        self.engaged = false;
        self.reset_installed(true);
        self.last_tunnel = if self.tunnel.is_some() { self.last_tunnel.take() } else { None };
        self.phase = if self.tunnel.is_some() { VpnPhase::AndroidOnly } else { VpnPhase::Off };
        self.problem.clear();
    }

    pub fn tick(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
        match self.phase {
            VpnPhase::Verifying | VpnPhase::Bypassed => {
                if now_ms >= self.next_probe_ms {
                    self.probe_step(now_ms);
                }
            }
            VpnPhase::Blocked if self.tunnel.is_some() && self.scope == VpnScope::System => {
                if now_ms >= self.next_probe_ms {
                    self.probe_step(now_ms);
                }
            }
            VpnPhase::Active => {
                if now_ms >= self.next_probe_ms {
                    self.probe_step(now_ms);
                }
            }
            VpnPhase::Failsafe => {
                if now_ms >= self.tripped_until_ms {
                    self.log.push("failsafe over: verifying again".into());
                    self.phase = VpnPhase::Off;
                    self.problem.clear();
                    self.reconcile();
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------------------------------------

    fn want_routed(&self) -> bool {
        self.tunnel.is_some() && self.scope == VpnScope::System
    }

    fn reconcile(&mut self) {
        match (self.tunnel.is_some(), self.scope) {
            (true, VpnScope::System) => {
                if self.phase == VpnPhase::Blocked {
                    // held: `tick` probes the tunnel and `route()` takes over when it carries traffic again
                } else if matches!(self.phase, VpnPhase::Off | VpnPhase::AndroidOnly) {
                    self.phase = VpnPhase::Verifying;
                    self.oks = 0;
                    self.fails = 0;
                    self.next_probe_ms = self.now_ms;
                    self.problem.clear();
                    self.probe_step(self.now_ms);
                }
            }
            (true, VpnScope::AndroidOnly) => {
                if self.phase != VpnPhase::AndroidOnly {
                    self.reset_installed(true);
                    self.phase = VpnPhase::AndroidOnly;
                    self.problem.clear();
                }
            }
            (false, _) => {
                if self.engaged && self.options.kill_switch && matches!(self.phase, VpnPhase::Active | VpnPhase::Verifying | VpnPhase::Bypassed | VpnPhase::Blocked) {
                    self.enter_blocked("the tunnel is gone: the kill switch holds the internet");
                } else if self.phase != VpnPhase::Off && self.phase != VpnPhase::Blocked {
                    self.reset_installed(true);
                    self.phase = VpnPhase::Off;
                    self.engaged = false;
                    self.problem.clear();
                }
            }
        }
    }

    fn probe_step(&mut self, now_ms: u64) {
        let Some(t) = self.tunnel.clone() else { return };
        let ok = self.prober.probe(&t);
        let every = if self.phase == VpnPhase::Active { self.st.probe_ms } else { self.st.verify_probe_ms };
        self.next_probe_ms = now_ms + every;
        if ok {
            self.oks += 1;
            self.fails = 0;
        } else {
            self.fails += 1;
            self.oks = 0;
        }
        match self.phase {
            VpnPhase::Verifying if self.oks >= self.st.verify_oks => self.route(),
            VpnPhase::Blocked if self.tunnel.is_some() && self.oks >= self.st.recover_oks => self.route(),
            VpnPhase::Bypassed if self.oks >= self.st.recover_oks => self.route(),
            VpnPhase::Active if self.fails >= self.st.fail_n => {
                if self.options.kill_switch {
                    self.enter_blocked("the tunnel stopped passing traffic: the kill switch holds the internet");
                } else {
                    self.log.push("the tunnel stopped passing traffic: failing open".into());
                    self.reset_installed(true);
                    self.phase = VpnPhase::Bypassed;
                    self.problem = "the tunnel stopped passing traffic: this device is direct again".into();
                    self.oks = 0;
                    self.next_probe_ms = now_ms + self.st.verify_probe_ms;
                }
            }
            _ => {}
        }
        // a Blocked host keeps probing: it goes back to routing when the tunnel recovers
    }

    fn route(&mut self) {
        let Some(t) = self.tunnel.clone() else { return };
        let skip = [t.ifindex];
        let lan = match self.host.connected_prefixes(&skip) {
            Ok(l) => l,
            Err(e) => {
                self.problem = format!("cannot read the LAN prefixes: {e}");
                return;
            }
        };
        let mut exempt: Vec<IpPrefix> = lan.iter().map(|c| c.prefix).collect();
        for e in &self.options.exclude {
            if let Ok(p) = e.parse::<IpPrefix>() {
                exempt.push(p);
            }
        }
        self.policy = Policy { kill_switch: self.options.kill_switch, block_ipv6: self.options.block_ipv6, exempt };
        let mut ops = plan::install(&t, &self.policy);
        // DNS is applied last and may fail without ruining the routes (no systemd-resolved here): the host then keeps its resolvers
        // and says so
        let dns_op = ops.iter().position(|o| matches!(o, HostOp::DnsSet { .. })).map(|i| ops.remove(i));
        // the stale installation (a held block, an older plan) goes AFTER the new one is in: the host is never unguarded in between
        let was_blocked = self.phase == VpnPhase::Blocked;
        let stale = std::mem::take(&mut self.installed);
        let failed = self.apply_all(&ops);
        if let Some(e) = failed {
            self.log.push(format!("install failed ({e}): the new part removed"));
            self.fail_route(stale, was_blocked, format!("installing the routes failed: {e}"));
            return;
        }
        // the LAN must still leave through its own interface: else take everything off at once
        for c in &lan {
            let probe = plan::probe_address(&c.prefix);
            if probe.is_ipv6() && matches!(c.prefix.address(), std::net::IpAddr::V6(a) if a.segments()[0] & 0xffc0 == 0xfe80) {
                continue; // link-local: scope id needed, never tunnelled anyway
            }
            match self.host.route_oif(probe) {
                Ok(Some(i)) if i == c.ifindex => {}
                other => {
                    self.log.push(format!("LAN check failed for {probe}: {other:?}: the new part removed"));
                    self.fail_route(stale, was_blocked, format!("the LAN ({}) stopped reaching its interface after routing: routes removed for safety", c.prefix));
                    return;
                }
            }
        }
        // the new plan is in and the LAN still routes: now the stale part (the kill switch's prohibit rule, an older plan) can go
        let gone: Vec<HostOp> = stale.into_iter().filter(|o| !self.installed.contains(o)).collect();
        for op in plan::teardown(&gone) {
            if let Err(e) = self.host.apply(&op) {
                self.log.push(format!("{op}: {e}"));
            }
        }
        self.phase = VpnPhase::Active;
        self.problem.clear();
        if let Some(d) = dns_op {
            if let Some(e) = self.apply_all(&[d]) {
                self.problem = format!("routed, but the tunnel's DNS could not be set ({e}): names are resolved outside the tunnel");
            }
        }
        self.fails = 0;
        self.last_tunnel = Some(t);
        self.log.push(format!("routing the host through {}", self.tunnel.as_ref().map(|t| t.iface.as_str()).unwrap_or("?")));
    }

    /// A route attempt failed: what it installed is removed again. A held kill switch (`was_blocked`) stays exactly as it was (fail closed,
    /// the user releases it); otherwise the host is direct and nothing is tried for `tripped_ms`.
    fn fail_route(&mut self, stale: Vec<HostOp>, was_blocked: bool, problem: String) {
        if was_blocked {
            // remove only what the attempt added (not the held block, not the firewall), then put the held block's own firewall back
            let new_only: Vec<HostOp> = self.installed.iter().filter(|o| !stale.contains(o) && !matches!(o, HostOp::NftLoad { .. })).cloned().collect();
            for op in plan::teardown(&new_only) {
                if let Err(e) = self.host.apply(&op) {
                    self.log.push(format!("{op}: {e}"));
                }
            }
            if let Some(fw) = stale.iter().find(|o| matches!(o, HostOp::NftLoad { .. })).cloned() {
                if let Err(e) = self.host.apply(&fw) {
                    self.log.push(format!("{fw}: {e}"));
                }
            }
            self.installed = stale;
            self.phase = VpnPhase::Blocked;
            self.problem = format!("{problem}; the kill switch keeps holding");
            self.next_probe_ms = self.now_ms + self.st.tripped_ms.min(60_000);
            self.oks = 0;
        } else {
            self.reset_installed(true);
            self.installed.extend(stale);
            self.reset_installed(true);
            self.phase = VpnPhase::Failsafe;
            self.problem = problem;
            self.tripped_until_ms = self.now_ms + self.st.tripped_ms;
        }
    }

    fn enter_blocked(&mut self, why: &str) {
        let Some(t) = self.tunnel.clone().or_else(|| self.last_tunnel.clone()) else {
            self.phase = VpnPhase::Off;
            return;
        };
        if self.phase == VpnPhase::Blocked {
            return;
        }
        if self.installed.is_empty() {
            // never routed (still verifying): nothing to take over, but the firewall + prohibit hold the host
            let lan = self.host.connected_prefixes(&[t.ifindex]).unwrap_or_default();
            let mut exempt: Vec<IpPrefix> = lan.iter().map(|c| c.prefix).collect();
            exempt.extend(self.options.exclude.iter().filter_map(|e| e.parse::<IpPrefix>().ok()));
            self.policy = Policy { kill_switch: true, block_ipv6: self.options.block_ipv6, exempt };
            let mut ops: Vec<HostOp> = vec![plan::firewall(&t, &self.policy)];
            for e in plan::exempt_prefixes(&self.policy) {
                ops.push(HostOp::AddRule(plan::exempt_rule(e)));
            }
            ops.push(HostOp::AddRule(plan::kill_rule()));
            self.apply_all(&ops);
        } else {
            let have_fw = self.installed.iter().any(|o| matches!(o, HostOp::NftLoad { .. }));
            let ops = plan::block(&t, &self.policy, have_fw);
            self.apply_all(&ops);
        }
        self.last_tunnel = Some(t);
        self.phase = VpnPhase::Blocked;
        self.problem = why.to_string();
        self.log.push(format!("blocked: {why}"));
        self.oks = 0;
        self.fails = 0;
    }

    /// Applies ops in order; a failing op does not stop the rest (they are independent removals/additions) and the first error is
    /// returned. Keeps `installed` in step.
    fn apply_all(&mut self, ops: &[HostOp]) -> Option<io::Error> {
        let mut first = None;
        for op in ops {
            match self.host.apply(op) {
                Ok(()) => self.note(op),
                Err(e) => {
                    self.log.push(format!("{op}: {e}"));
                    // a removal that failed leaves the thing installed; an addition that failed is not installed
                    first.get_or_insert(e);
                }
            }
        }
        first
    }

    fn note(&mut self, op: &HostOp) {
        match op {
            HostOp::AddRule(_) | HostOp::AddRoute(_) | HostOp::DnsSet { .. } | HostOp::NftLoad { .. } => self.installed.push(op.clone()),
            HostOp::DelRule(r) => self.installed.retain(|o| o != &HostOp::AddRule(r.clone())),
            HostOp::DelRoute(r) => self.installed.retain(|o| o != &HostOp::AddRoute(r.clone())),
            HostOp::DnsRevert { ifindex, .. } => self.installed.retain(|o| !matches!(o, HostOp::DnsSet { ifindex: i, .. } if i == ifindex)),
            HostOp::NftDelete => self.installed.retain(|o| !matches!(o, HostOp::NftLoad { .. })),
        }
    }

    /// Removes everything installed (exact inverse, reverse order). `quiet` is unused: kept for the call sites' readability.
    fn reset_installed(&mut self, _quiet: bool) {
        if self.installed.is_empty() {
            return;
        }
        let ops = plan::teardown(&self.installed);
        for op in &ops {
            if let Err(e) = self.host.apply(op) {
                self.log.push(format!("{op}: {e}"));
            }
        }
        self.installed.clear();
    }

    /// Whether `want_routed` currently holds (diagnostics).
    pub fn wants_system(&self) -> bool {
        self.want_routed()
    }
}
