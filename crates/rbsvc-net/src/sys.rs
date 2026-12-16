//! [`NetSystem`]: the networking cores of `rbnet` (ConnectivityService + VPN, policy, stats, wifi, ethernet,
//! tethering) behind one lock, with every effect they queue executed *outside* the lock: callbacks to apps
//! (`IMessenger.send`), `INetworkPolicyListener` events, netd operations (`Rbnetd`, rtnetlink), broadcasts and VPN
//! requests (an [`EffectSink`]).
//!
//! Lock order: the core lock is never held while calling out (apps, rbnetd, the sink).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use rbbinder::binder::DeathRecipient;
use rbbinder::{FLAG_ONEWAY, Parcel, SpIBinder};
use rbnet::consts::{NET_CAPABILITY_INTERNET, NET_CAPABILITY_NOT_METERED, NET_CAPABILITY_NOT_ROAMING, NET_CAPABILITY_VALIDATED, TRANSPORT_CELLULAR, TRANSPORT_ETHERNET, TRANSPORT_WIFI};
use rbnet::host::{CallbackId, Caller, Effect, NetdOp};
use rbnet::policy::{EthernetService, NetworkPolicyService, NetworkStatsService, PolicyEvent, TetheringService, WifiService};
use rbnet::rbnetd::Rbnetd;
use rbnet::vpn::VpnStatus;
use rbnet::{ConnectivityService, HostNetwork};

use crate::env::NetEnv;
use crate::host::NetworkHost;

/// What the integrator does with the effects that are not callbacks or netd operations.
pub trait EffectSink: Send + Sync {
    /// `StickyBroadcast`, `ProxyChanged`, `RequestVpnConsent`, `BindVpnService`, `RevokeAndUnbindVpnService`,
    /// `VpnAppOp`, `StartAlwaysOnVpnService`, `VpnStatusChanged`.
    fn handle(&self, e: &Effect);
}

/// The shell's VPN consent dialog ("Connection request: <app> wants to set up a VPN connection"). Called, outside every
/// lock, when an app's `VpnService.prepare()` finds no consent (`rbnet`'s `Effect::RequestVpnConsent`). The user's
/// answer comes back through [`NetSystem::vpn_consent_result`] (grant = consent + prepare the package, deny = the
/// request is dropped and a later `prepare()` asks again). `rbshell`'s `ShellBridge::request_vpn_consent` is the real one;
/// without any installed prompt every request is denied at once.
pub trait VpnConsentPrompt: Send + Sync {
    fn request_vpn_consent(&self, package: &str, user_id: i32);
}

/// A prompt that records the requests (tests).
#[derive(Default)]
pub struct RecordingVpnPrompt(pub Mutex<Vec<(String, i32)>>);
impl VpnConsentPrompt for RecordingVpnPrompt {
    fn request_vpn_consent(&self, package: &str, user_id: i32) {
        self.0.lock().unwrap().push((package.to_string(), user_id));
    }
}

/// Logs to stderr (the default).
pub struct LogSink;
impl EffectSink for LogSink {
    fn handle(&self, e: &Effect) {
        eprintln!("rbsvc-net: effect {e:?}");
    }
}

/// A sink that records (tests).
#[derive(Default)]
pub struct RecordingSink(pub Mutex<Vec<Effect>>);
impl EffectSink for RecordingSink {
    fn handle(&self, e: &Effect) {
        self.0.lock().unwrap().push(e.clone());
    }
}

/// Everything the cores keep, behind the one lock.
pub struct Core {
    pub cs: ConnectivityService,
    pub policy: NetworkPolicyService,
    pub stats: NetworkStatsService,
    pub wifi: WifiService,
    pub eth: EthernetService,
    pub teth: TetheringService,
}

struct SendCore(Core);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CbKind {
    Network,
    Policy,
    Ethernet,
    Tethering,
}

struct CbEntry {
    binder: SpIBinder,
    kind: CbKind,
    requests: BTreeSet<i32>,
    cookie: Option<(SpIBinder, u64)>,
}

#[derive(Default)]
struct Regs {
    next: u64,
    entries: HashMap<u64, CbEntry>,
    by_request: HashMap<i32, u64>,
}

#[derive(Debug, Clone, Default)]
pub struct NetOptions {
    /// Where `fwmarkd` and `dnsproxyd` are bound (`/dev/socket`); `None` = do not serve them.
    pub socket_dir: Option<PathBuf>,
    /// Apply netd operations to the kernel (rtnetlink, needs CAP_NET_ADMIN) instead of only planning them.
    pub apply_netd: bool,
    /// `establishVpn` creates a real tun device (`/dev/net/tun`, needs CAP_NET_ADMIN) instead of refusing.
    pub kernel_tun: bool,
    /// JSON written on every `VpnStatusChanged` for `rbandroid-vpnd`.
    pub vpn_status_file: Option<PathBuf>,
}

/// The part of the default network that consumers such as the job scheduler care about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DefaultNetwork {
    /// There is a default network.
    pub present: bool,
    /// `NET_CAPABILITY_INTERNET`.
    pub internet: bool,
    /// `NET_CAPABILITY_VALIDATED`.
    pub validated: bool,
    /// not `NET_CAPABILITY_NOT_METERED`.
    pub metered: bool,
    /// not `NET_CAPABILITY_NOT_ROAMING`.
    pub roaming: bool,
    pub cellular: bool,
    pub wifi: bool,
    pub ethernet: bool,
}

type DefaultWatcher = Box<dyn Fn(&DefaultNetwork) + Send + Sync>;

pub struct NetSystem {
    core: Mutex<SendCore>,
    pub env: Arc<dyn NetEnv>,
    sink: Arc<dyn EffectSink>,
    vpn_prompt: Mutex<Option<Arc<dyn VpnConsentPrompt>>>,
    pub rbnetd: OnceLock<Arc<Rbnetd>>,
    regs: Mutex<Regs>,
    host: Mutex<Option<Box<dyn NetworkHost>>>,
    known: Mutex<BTreeMap<String, HostNetwork>>,
    start: Instant,
    opts: NetOptions,
    weak: Weak<NetSystem>,
    /// Test seam: pretend the caller of every binder call is `(uid, pid)` (in-process calls carry the test process's own identity).
    pub identity_override: Mutex<Option<(i32, i32)>>,
    watchers: Mutex<Vec<DefaultWatcher>>,
    last_default: Mutex<Option<DefaultNetwork>>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

struct Death {
    sys: Weak<NetSystem>,
    id: CallbackId,
}
impl DeathRecipient for Death {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.sys.upgrade() {
            s.callback_died(self.id);
        }
    }
}

impl NetSystem {
    pub fn new(env: Arc<dyn NetEnv>, sink: Arc<dyn EffectSink>, host: Option<Box<dyn NetworkHost>>, opts: NetOptions) -> Arc<NetSystem> {
        let mut cs = ConnectivityService::new();
        if opts.kernel_tun {
            cs.set_tun_device(Box::new(rbnet::tun::KernelTun::new()));
        }
        let core = Core {
            cs,
            policy: NetworkPolicyService::new(),
            stats: NetworkStatsService::new(),
            wifi: WifiService::new(),
            eth: EthernetService,
            teth: TetheringService::default(),
        };
        Arc::new_cyclic(|w| NetSystem {
            core: Mutex::new(SendCore(core)),
            env,
            sink,
            vpn_prompt: Mutex::new(None),
            rbnetd: OnceLock::new(),
            regs: Mutex::new(Regs { next: 1, ..Default::default() }),
            host: Mutex::new(host),
            known: Mutex::new(BTreeMap::new()),
            start: Instant::now(),
            opts,
            weak: w.clone(),
            identity_override: Mutex::new(None),
            watchers: Mutex::new(Vec::new()),
            last_default: Mutex::new(None),
            log: Box::new(|m| eprintln!("rbsvc-net: {m}")),
        })
    }

    /// `ConnectivityService.systemReady`-style start: Rbnetd (sockets + netd operations), first host poll, timer thread.
    pub fn start(self: &Arc<Self>) {
        match Rbnetd::new(Box::new(|n| rbnet::tun::ifindex(n).ok()), self.opts.apply_netd) {
            Ok(d) => {
                let d = Arc::new(d);
                if let Some(dir) = &self.opts.socket_dir {
                    match d.serve(dir) {
                        Ok((a, b)) => (self.log)(&format!("rbnetd serving {} and {}", a.display(), b.display())),
                        Err(e) => (self.log)(&format!("rbnetd cannot serve in {}: {e}", dir.display())),
                    }
                }
                let _ = self.rbnetd.set(d);
            }
            Err(e) => (self.log)(&format!("rbnetd unavailable: {e}")),
        }
        self.poll_host();
        let w = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("rbnet-timer".into())
            .spawn(move || {
                let mut n = 0u64;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let Some(s) = w.upgrade() else { return };
                    s.tick();
                    n += 1;
                    if n % 4 == 0 {
                        s.poll_host();
                    }
                }
            })
            .ok();
    }

    /// Plug a tun device factory (tests: `FakeTun`; production: `KernelTun` through `NetOptions::kernel_tun`).
    pub fn set_tun_device(&self, tun: Box<dyn rbnet::tun::TunDevice>) {
        self.core.lock().unwrap().0.cs.set_tun_device(tun);
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Builds the `Caller` of the current binder call (`package` as the app passed it; empty = look it up).
    pub fn caller(&self, package: &str) -> Caller {
        let (uid, pid) = self.identity_override.lock().unwrap().unwrap_or((rbbinder::calling_uid() as i32, rbbinder::calling_pid()));
        let pkg = if package.is_empty() { self.env.package_of_uid(uid).unwrap_or_default() } else { package.to_string() };
        Caller::new(uid, pid, &pkg)
    }

    /// Runs `f` on the cores under the lock, then executes the effects it queued.
    pub fn with_core<R>(&self, f: impl FnOnce(&mut Core, &dyn rbnet::Host) -> R) -> R {
        let (r, effects, events) = {
            let mut g = self.core.lock().unwrap();
            let host: &dyn rbnet::Host = &*self.env;
            let r = f(&mut g.0, host);
            let effects = g.0.cs.take_effects();
            let events = g.0.policy.take_events();
            (r, effects, events)
        };
        self.run_effects(effects);
        self.run_policy(events);
        r
    }

    fn run_effects(&self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Callback { callback, request, event } => {
                    let b = self.regs.lock().unwrap().entries.get(&callback.0).map(|e| e.binder.clone());
                    if let Some(b) = b {
                        match rbabi_net::state::callback_message(&request, &event) {
                            Ok(m) => {
                                if let Err(st) = rbabi_net::state::send_message(&b, &m) {
                                    (self.log)(&format!("callback {} to {:?}: transact failed {st}", event.code(), callback));
                                }
                            }
                            Err(err) => (self.log)(&format!("callback message: {err}")),
                        }
                    }
                }
                Effect::Netd(op) => self.apply_netd(&[op]),
                Effect::RequestVpnConsent { .. } => {
                    self.sink.handle(&e);
                    if let Effect::RequestVpnConsent { package, user_id } = &e {
                        self.ask_vpn_consent(package, *user_id);
                    }
                }
                Effect::VpnStatusChanged { .. } => {
                    self.write_vpn_status();
                    self.sink.handle(&e);
                }
                other => self.sink.handle(&other),
            }
        }
    }

    /// Installs the shell's consent dialog (see [`VpnConsentPrompt`]); replaces an earlier one.
    pub fn set_vpn_consent_prompt(&self, prompt: Arc<dyn VpnConsentPrompt>) {
        *self.vpn_prompt.lock().unwrap() = Some(prompt);
    }

    /// The user's answer to a [`VpnConsentPrompt`] request (`ConnectivityService.vpn_consent_result`).
    pub fn vpn_consent_result(&self, user_id: i32, package: &str, granted: bool) {
        self.with_core(|c, h| c.cs.vpn_consent_result(h, user_id, package, granted));
    }

    fn ask_vpn_consent(&self, package: &str, user_id: i32) {
        let prompt = self.vpn_prompt.lock().unwrap().clone();
        match prompt {
            Some(p) => p.request_vpn_consent(package, user_id),
            // nobody to ask: refused now, so the request is not left pending (and the app may ask again)
            None => self.vpn_consent_result(user_id, package, false),
        }
    }

    fn apply_netd(&self, ops: &[NetdOp]) {
        if let Some(d) = self.rbnetd.get() {
            if let Err(e) = d.apply(ops) {
                (self.log)(&format!("netd {ops:?}: {e}"));
            }
        }
    }

    fn run_policy(&self, events: Vec<(CallbackId, PolicyEvent)>) {
        for (id, ev) in events {
            let b = self.regs.lock().unwrap().entries.get(&id.0).map(|e| e.binder.clone());
            let Some(b) = b else { continue };
            let mut d = Parcel::new();
            d.write_interface_token("android.net.INetworkPolicyListener");
            let code = match ev {
                PolicyEvent::UidRulesChanged { uid, rules } => {
                    d.write_i32(uid);
                    d.write_i32(rules);
                    1
                }
                PolicyEvent::MeteredIfacesChanged(v) => {
                    let v: Vec<Option<String>> = v.into_iter().map(Some).collect();
                    d.write_string_array(Some(&v));
                    2
                }
                PolicyEvent::RestrictBackgroundChanged(on) => {
                    d.write_bool(on);
                    3
                }
                PolicyEvent::UidPoliciesChanged { uid, policies } => {
                    d.write_i32(uid);
                    d.write_i32(policies);
                    4
                }
                PolicyEvent::BlockedReasonChanged { uid, old, new } => {
                    d.write_i32(uid);
                    d.write_i32(old);
                    d.write_i32(new);
                    7
                }
            };
            let _ = b.transact(code, &d, FLAG_ONEWAY);
        }
    }

    // ---- callbacks registry -------------------------------------------------------------------------------

    /// Registers an app binder (a `Messenger`, an `INetworkPolicyListener`...) and links to the death of `token`
    /// (the callback's token binder, else `binder` itself).
    pub fn register_callback(&self, kind: CbKind, binder: SpIBinder, token: Option<&SpIBinder>) -> CallbackId {
        let id = {
            let mut r = self.regs.lock().unwrap();
            let id = r.next;
            r.next += 1;
            id
        };
        let watched = token.cloned().unwrap_or_else(|| binder.clone());
        let cookie = watched.link_to_death(Arc::new(Death { sys: self.weak.clone(), id: CallbackId(id) })).ok().map(|c| (watched, c));
        self.regs.lock().unwrap().entries.insert(id, CbEntry { binder, kind, requests: BTreeSet::new(), cookie });
        CallbackId(id)
    }

    /// Remembers that `request_id` belongs to the callback (for `releaseNetworkRequest`).
    pub fn attach_request(&self, id: CallbackId, request_id: i32) {
        let mut r = self.regs.lock().unwrap();
        if let Some(e) = r.entries.get_mut(&id.0) {
            e.requests.insert(request_id);
        }
        r.by_request.insert(request_id, id.0);
    }

    /// A request was released: forget the callback when it was its last one.
    pub fn detach_request(&self, request_id: i32) {
        let mut r = self.regs.lock().unwrap();
        let Some(cb) = r.by_request.remove(&request_id) else { return };
        let empty = r.entries.get_mut(&cb).map(|e| {
            e.requests.remove(&request_id);
            e.requests.is_empty() && e.kind == CbKind::Network
        });
        if empty == Some(true) {
            if let Some(e) = r.entries.remove(&cb) {
                if let Some((b, c)) = e.cookie {
                    let _ = b.unlink_to_death(c);
                }
            }
        }
    }

    pub fn drop_callback(&self, id: CallbackId) {
        let mut r = self.regs.lock().unwrap();
        if let Some(e) = r.entries.remove(&id.0) {
            for q in e.requests {
                r.by_request.remove(&q);
            }
            if let Some((b, c)) = e.cookie {
                let _ = b.unlink_to_death(c);
            }
        }
    }

    /// Finds the registered listener of kind `kind` whose binder is `b`.
    pub fn find_callback(&self, kind: CbKind, b: &SpIBinder) -> Option<CallbackId> {
        self.regs.lock().unwrap().entries.iter().find(|(_, e)| e.kind == kind && e.binder.ptr_eq(b)).map(|(i, _)| CallbackId(*i))
    }

    pub fn callback_count(&self) -> usize {
        self.regs.lock().unwrap().entries.len()
    }

    fn callback_died(&self, id: CallbackId) {
        let kind = self.regs.lock().unwrap().entries.get(&id.0).map(|e| e.kind);
        let Some(kind) = kind else { return };
        self.with_core(|c, _| match kind {
            CbKind::Network => c.cs.release_callback(id),
            CbKind::Policy => c.policy.unregister_listener(id),
            CbKind::Tethering => c.teth.unregister_event_callback(id),
            CbKind::Ethernet => {}
        });
        self.drop_callback(id);
    }

    // ---- the host ----------------------------------------------------------------------------------------

    /// Push API for the container manager / the Rubisco host (see [`crate::host`]).
    pub fn host_network_changed(&self, h: HostNetwork) {
        let changed = self.known.lock().unwrap().insert(h.name.clone(), h.clone()).as_ref() != Some(&h);
        if changed {
            self.with_core(|c, _| c.cs.host_network_changed(h));
            self.refresh_netd();
        }
    }

    pub fn host_network_removed(&self, name: &str) {
        if self.known.lock().unwrap().remove(name).is_some() {
            self.with_core(|c, _| c.cs.host_network_removed(name));
            self.refresh_netd();
        }
    }

    fn refresh_netd(&self) {
        if let Some(d) = self.rbnetd.get() {
            let _ = d.refresh();
        }
    }

    /// Pull API: reads the [`NetworkHost`] and applies the difference.
    pub fn poll_host(&self) {
        let snap = match self.host.lock().unwrap().as_mut() {
            Some(h) => h.snapshot(),
            None => return,
        };
        let names: BTreeSet<String> = snap.iter().map(|n| n.name.clone()).collect();
        for n in snap {
            self.host_network_changed(n);
        }
        let gone: Vec<String> = self.known.lock().unwrap().keys().filter(|k| !names.contains(*k)).cloned().collect();
        for g in gone {
            self.host_network_removed(&g);
        }
    }

    pub fn tick(&self) {
        let now = self.now_ms();
        self.with_core(|c, _| c.cs.tick(now));
        self.notify_default_watchers();
    }

    /// The system default network as consumers see it now.
    pub fn default_network_now(&self) -> DefaultNetwork {
        let caps = self.core.lock().unwrap().0.cs.default_network_capabilities();
        match caps {
            None => DefaultNetwork::default(),
            Some(c) => DefaultNetwork {
                present: true,
                internet: c.has_capability(NET_CAPABILITY_INTERNET),
                validated: c.has_capability(NET_CAPABILITY_VALIDATED),
                metered: !c.has_capability(NET_CAPABILITY_NOT_METERED),
                roaming: !c.has_capability(NET_CAPABILITY_NOT_ROAMING),
                cellular: c.has_transport(TRANSPORT_CELLULAR),
                wifi: c.has_transport(TRANSPORT_WIFI),
                ethernet: c.has_transport(TRANSPORT_ETHERNET),
            },
        }
    }

    /// Call `f` with the current state now and on every change of the default network or its capabilities (from the
    /// 500 ms timer thread; `f` runs outside every lock of this crate).
    pub fn watch_default_network(&self, f: impl Fn(&DefaultNetwork) + Send + Sync + 'static) {
        f(&self.default_network_now());
        self.watchers.lock().unwrap().push(Box::new(f));
    }

    fn notify_default_watchers(&self) {
        let now = self.default_network_now();
        {
            let mut last = self.last_default.lock().unwrap();
            if *last == Some(now) {
                return;
            }
            *last = Some(now);
        }
        (self.log)(&format!("default network now {now:?}"));
        for w in self.watchers.lock().unwrap().iter() {
            w(&now);
        }
    }

    pub fn vpn_status(&self, user_id: i32) -> Option<VpnStatus> {
        self.core.lock().unwrap().0.cs.vpn_status(user_id)
    }

    fn write_vpn_status(&self) {
        let Some(path) = &self.opts.vpn_status_file else { return };
        let json = match self.vpn_status(0) {
            None => "{\"connected\":false}\n".to_string(),
            Some(s) => {
                let list = |v: Vec<String>| format!("[{}]", v.iter().map(|x| format!("\"{x}\"")).collect::<Vec<_>>().join(","));
                format!(
                    "{{\"connected\":true,\"package\":\"{}\",\"owner_uid\":{},\"net_id\":{},\"interface\":\"{}\",\"session\":{},\"addresses\":{},\"routes\":{},\"dns_servers\":{},\"mtu\":{},\"allow_bypass\":{},\"always_on\":{},\"lockdown\":{}}}\n",
                    s.package,
                    s.owner_uid,
                    s.net_id,
                    s.interface,
                    s.session.map(|x| format!("\"{x}\"")).unwrap_or_else(|| "null".into()),
                    list(s.addresses.iter().map(|a| format!("{}/{}", a.address, a.prefix_length)).collect()),
                    list(s.routes.iter().map(|r| r.to_string()).collect()),
                    list(s.dns_servers.iter().map(|d| d.to_string()).collect()),
                    s.mtu,
                    s.allow_bypass,
                    s.always_on,
                    s.lockdown
                )
            }
        };
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}
