//! The adapter core: both functional cores behind two locks, the tables that map the cores' opaque handles to real
//! binder objects, the cross-core wiring and the effect executor.
//!
//! ## Threading
//!
//! * `State` (one `Mutex`) holds the `ProcessManager`, the `Broadcaster` and the binder tables. Every binder call runs
//!   [`Core::run`]: lock, call the cores, [`Core::settle`] (drain both cores' effects to a fixpoint, translating each into an
//!   *action*), unlock, then [`Core::pump`] executes the actions.
//! * Actions are pushed to one of three **lanes** (`Binder`: calls on apps, observers and sinks; `Zygote`: process
//!   starts; `Kernel`: kill/oom/freezer) *while the state lock is held*, so each lane's order is the cores' order; a
//!   lane is drained by one thread at a time, outside every lock. All calls on apps are oneway, so the drain never
//!   blocks on an app. The zygote lane blocks on the zygote socket and so has its own lane.
//! * Results that feed back (zygote answered, a call hit `DEAD_OBJECT`, a kill happened) re-enter through `run`.
//! * The cores' timers: after every `run` the earliest deadline of both is given to the [`Scheduler`](crate::traits::Scheduler).
//!
//! ## Handles
//!
//! `ThreadHandle`/`ConnHandle`/`BinderHandle`/`ExternalToken` = [`binder_key`] of the binder (the address of a local
//! object, or `1<<63 | proxy handle`). `ServiceId`, `BindingId` and `ProviderConnId` are exposed to apps as local token
//! binders ([`Token`]) that the tables map back.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock, Weak};

use rbabi_am as am;
use rbabi_app::{BindApplicationArgs, ProviderInfoList};
use rbabi_intent::{Bundle, Intent, Value};
use rbbcast as bc;
use rbbinder::status::*;
use rbbinder::{DeathRecipient, Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};
use rbifaces::r#gen::android::app::i_application_thread::{ApplicationThreadProxy, IApplicationThread};
use rbifaces::r#gen::android::app::i_process_observer::{IProcessObserver, ProcessObserverProxy};
use rbifaces::r#gen::android::app::i_uid_observer::{IUidObserver, UidObserverProxy};
use rbproc as pm;

use crate::convert::*;
use crate::stores::*;
use crate::traits::*;

/// The identity of a binder object: the address of a local one, `1<<63 | handle` of a proxy.
pub fn binder_key(b: &SpIBinder) -> u64 {
    match b {
        SpIBinder::Local(l) => rbbinder::binder::local_id(l),
        SpIBinder::Remote(p) => (1u64 << 63) | p.handle() as u64,
    }
}

/// An anonymous binder object (Java `new Binder()`): what `ServiceRecord`, `IntentBindRecord` and
/// `ContentProviderConnection` are on the wire. It answers nothing.
pub struct Token {
    desc: &'static str,
}

impl Token {
    pub fn new(desc: &'static str) -> SpIBinder {
        SpIBinder::new_local(Token { desc })
    }
}

impl Remotable for Token {
    fn descriptor(&self) -> String {
        self.desc.to_string()
    }
    fn on_transact(&self, _code: u32, _data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        UNKNOWN_TRANSACTION
    }
}

/// Tunables of the service itself.
#[derive(Debug, Clone)]
pub struct AmOptions {
    pub proc: pm::Config,
    pub bcast: bc::Config,
    /// Kill a process that does not finish `bindApplication` / publish its providers in time.
    pub kill_on_startup_anr: bool,
    /// `android.app.skip_ref_content_provider` (ENABLED in the Android 16 QPR2 image: `tools/android/aconfig.py get`).
    pub skip_ref_content_provider: bool,
    /// The bounded process start queue (docs/SYSTEM.md F53).
    pub starts: crate::startq::StartQueueConfig,
    /// Process to call "system" for `ProcessInfo.packages` of the callers without a package list.
    pub trace: bool,
}

impl Default for AmOptions {
    fn default() -> Self {
        AmOptions {
            proc: pm::Config::default(),
            bcast: bc::Config::default(),
            kill_on_startup_anr: true,
            skip_ref_content_provider: true,
            starts: crate::startq::StartQueueConfig::default(),
            trace: false,
        }
    }
}

/// Everything the service needs from outside.
#[derive(Clone)]
pub struct Host {
    pub clock: Arc<dyn Clock>,
    pub scheduler: Arc<dyn Scheduler>,
    pub packages: Arc<dyn PackageQuery>,
    pub perms: Arc<dyn PermissionQuery>,
    pub boot: Arc<dyn BootInfo>,
    pub starter: Arc<dyn ProcessStarter>,
    pub kernel: Arc<dyn KernelOps>,
}

pub(crate) type Action = Box<dyn FnOnce(&Core) + Send>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    Binder = 0,
    Zygote = 1,
    Kernel = 2,
}

#[derive(Default)]
struct LaneQ {
    items: VecDeque<Action>,
    draining: bool,
}

pub(crate) struct ThreadEntry {
    pub binder: SpIBinder,
    pub pid: i32,
    pub death_cookie: Option<u64>,
}

struct UidObserverReg {
    key: u64,
    binder: SpIBinder,
    which: i32,
    cutpoint: i32,
    uids: Option<HashSet<i32>>,
    last_states: HashMap<i32, i32>,
    calling_uid: i32,
}

/// All the state behind the main lock.
pub struct State {
    pub pm: pm::ProcessManager,
    pub bc: bc::Broadcaster,
    pub(crate) pending_bc: Vec<bc::Effect>,
    pub(crate) by_key: HashMap<u64, (SpIBinder, i32)>,
    pub(crate) threads: HashMap<u64, ThreadEntry>,
    service_tokens: HashMap<pm::ServiceId, SpIBinder>,
    pub(crate) service_by_key: HashMap<u64, pm::ServiceId>,
    binding_tokens: HashMap<pm::BindingId, SpIBinder>,
    pub(crate) binding_by_key: HashMap<u64, pm::BindingId>,
    pconn_tokens: HashMap<pm::ProviderConnId, SpIBinder>,
    pub(crate) pconn_by_key: HashMap<u64, pm::ProviderConnId>,
    /// ContentProviderConnection tokens whose record is gone (connection dropped when its counts hit zero). In the
    /// real AMS the Java object outlives the record, so a client that still holds the old holder and calls
    /// `unstableProviderDied` / `removeContentProvider` / `refContentProvider` with it gets no error
    /// (Play Store: "unstableProviderDied: not a ContentProviderConnection"). The token is kept (so its key is
    /// never reused by another object) in a bounded FIFO.
    pub(crate) retired_pconn: std::collections::VecDeque<(u64, SpIBinder)>,
    uid_observers: Vec<UidObserverReg>,
    proc_observers: Vec<(u64, SpIBinder)>,
    bc_known: HashSet<i32>,
    last_bc: HashMap<i32, bc::ProcessState>,
    temp_allow: Vec<(u64, i32)>,
    notifs: HashMap<u64, Arc<NotificationBlob>>,
    next_notif: u64,
    /// Broadcast intents to garbage collect: (cookie, user, action, queued at).
    cookie_gc: Vec<(u64, i32, Option<String>, u64, Option<u64>)>,
    /// `ActiveInstrumentation`s (`am instrument`): what to tell the shell's `IInstrumentationWatcher` when the process finishes or dies.
    pub(crate) instr: HashMap<pm::ProcId, ActiveInstr>,
    /// `ProcessRecord.mPkgDeps`: packages a process depends on (the WebView provider, `addPackageDependency`), by pid.
    pub(crate) pkg_deps: HashMap<i32, std::collections::BTreeSet<String>>,
}

/// One running instrumentation (`ActivityManagerService.mActiveInstrumentation`).
pub(crate) struct ActiveInstr {
    pub class: rbabi_intent::ComponentName,
    pub watcher: Option<SpIBinder>,
    pub target_package: String,
    pub user: i32,
    /// The target app's uid and the uid that started the instrumentation (WindowManagerService.hasTouchModePermission: the instrumentation source's permissions count).
    pub app_uid: i32,
    pub source_uid: i32,
}

impl State {
    pub(crate) fn binder(&self, key: u64) -> Option<SpIBinder> {
        self.by_key.get(&key).map(|(b, _)| b.clone())
    }
    pub(crate) fn remember(&mut self, b: &SpIBinder, owner_pid: i32) -> u64 {
        let k = binder_key(b);
        self.by_key.entry(k).or_insert_with(|| (b.clone(), owner_pid));
        k
    }
    pub(crate) fn service_token(&mut self, id: pm::ServiceId) -> SpIBinder {
        if let Some(t) = self.service_tokens.get(&id) {
            return t.clone();
        }
        let t = Token::new("android.app.ServiceRecord");
        self.service_by_key.insert(binder_key(&t), id);
        self.service_tokens.insert(id, t.clone());
        t
    }
    pub(crate) fn binding_token(&mut self, id: pm::BindingId) -> SpIBinder {
        if let Some(t) = self.binding_tokens.get(&id) {
            return t.clone();
        }
        let t = Token::new("android.app.IntentBindRecord");
        self.binding_by_key.insert(binder_key(&t), id);
        self.binding_tokens.insert(id, t.clone());
        t
    }
    /// A ContentProviderConnection token of a connection that no longer exists.
    pub(crate) fn is_retired_pconn(&self, key: u64) -> bool {
        self.retired_pconn.iter().any(|(k, _)| *k == key)
    }
    pub(crate) fn pconn_token(&mut self, id: pm::ProviderConnId) -> SpIBinder {
        if let Some(t) = self.pconn_tokens.get(&id) {
            return t.clone();
        }
        let t = Token::new("android.app.ContentProviderConnection");
        self.pconn_by_key.insert(binder_key(&t), id);
        self.pconn_tokens.insert(id, t.clone());
        t
    }
    /// Drops the tokens of services/bindings/provider connections the process manager no longer knows.
    fn prune_tokens(&mut self) {
        let dead_s: Vec<pm::ServiceId> =
            self.service_tokens.keys().filter(|id| self.pm.service(**id).is_none()).copied().collect();
        for id in dead_s {
            if let Some(t) = self.service_tokens.remove(&id) {
                self.service_by_key.remove(&binder_key(&t));
            }
        }
        let dead_b: Vec<pm::BindingId> =
            self.binding_tokens.keys().filter(|id| self.pm.binding(**id).is_none()).copied().collect();
        for id in dead_b {
            if let Some(t) = self.binding_tokens.remove(&id) {
                self.binding_by_key.remove(&binder_key(&t));
            }
        }
        let dead_c: Vec<pm::ProviderConnId> =
            self.pconn_tokens.keys().filter(|id| self.pm.provider_connection(**id).is_none()).copied().collect();
        for id in dead_c {
            if let Some(t) = self.pconn_tokens.remove(&id) {
                let k = binder_key(&t);
                self.pconn_by_key.remove(&k);
                self.retired_pconn.push_back((k, t));
                while self.retired_pconn.len() > 2048 {
                    self.retired_pconn.pop_front();
                }
            }
        }
    }
}

struct ThreadDeath {
    core: Weak<Core>,
    key: u64,
}

impl DeathRecipient for ThreadDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(c) = self.core.upgrade() {
            c.thread_died(self.key);
        }
    }
}

pub struct Core {
    pub host: Host,
    pub opts: AmOptions,
    pub(crate) stores: Arc<Mutex<Stores>>,
    pub(crate) st: Mutex<State>,
    lanes: [Mutex<LaneQ>; 3],
    /// Bounded process start queue (docs/SYSTEM.md F53): its own lock, never held across a call out.
    starts: Mutex<crate::startq::StartQueue>,
    sinks: RwLock<Vec<Arc<dyn ProcessEventsSink>>>,
    handlers: RwLock<Vec<Arc<dyn crate::hooks::CodeHandler>>>,
    me: Weak<Core>,
}

impl Ticker for Core {
    fn tick(&self) {
        self.run(|st, now, env| {
            st.pm.tick(now);
            self.dispatch_starts(now); // expiry of waiting requests and lost slots
            let e = st.bc.tick(env, now);
            st.pending_bc.extend(e);
            let mut expired = Vec::new();
            st.temp_allow.retain(|(until, uid)| {
                if *until <= now {
                    expired.push(*uid);
                    false
                } else {
                    true
                }
            });
            for uid in expired {
                st.pm.set_uid_allowlisted(now, uid, false);
            }
            Core::gc_intents(&self.stores, st, now);
        });
    }
}

impl Core {
    pub fn new(host: Host, opts: AmOptions) -> Arc<Core> {
        let stores = Arc::new(Mutex::new(Stores::default()));
        let pkgs = ProcPackages { query: host.packages.clone(), stores: stores.clone() };
        let perms = ProcPerms { perms: host.perms.clone() };
        let st = State {
            pm: pm::ProcessManager::new(opts.proc.clone(), Box::new(pkgs), Box::new(perms)),
            bc: bc::Broadcaster::new(opts.bcast.clone()),
            pending_bc: Vec::new(),
            by_key: HashMap::new(),
            threads: HashMap::new(),
            service_tokens: HashMap::new(),
            service_by_key: HashMap::new(),
            binding_tokens: HashMap::new(),
            binding_by_key: HashMap::new(),
            pconn_tokens: HashMap::new(),
            pconn_by_key: HashMap::new(),
            retired_pconn: std::collections::VecDeque::new(),
            uid_observers: Vec::new(),
            proc_observers: Vec::new(),
            bc_known: HashSet::new(),
            last_bc: HashMap::new(),
            temp_allow: Vec::new(),
            notifs: HashMap::new(),
            next_notif: 1,
            cookie_gc: Vec::new(),
            instr: HashMap::new(),
            pkg_deps: HashMap::new(),
        };
        let starts = crate::startq::StartQueue::new(opts.starts.clone());
        let core = Arc::new_cyclic(|me| Core {
            host,
            opts,
            stores,
            st: Mutex::new(st),
            lanes: Default::default(),
            starts: Mutex::new(starts),
            sinks: RwLock::new(Vec::new()),
            handlers: RwLock::new(Vec::new()),
            me: me.clone(),
        });
        let t: Arc<dyn Ticker> = core.clone();
        core.host.scheduler.set_ticker(Arc::downgrade(&t));
        core
    }

    pub fn add_sink(&self, s: Arc<dyn ProcessEventsSink>) {
        self.sinks.write().unwrap().push(s);
    }

    /// Installs a [`crate::hooks::CodeHandler`]: its codes are answered by it instead of this service.
    pub fn add_handler(&self, h: Arc<dyn crate::hooks::CodeHandler>) {
        self.handlers.write().unwrap().push(h);
    }

    /// `ActivityManagerService.tempAllowlistUidLocked(uid, duration)`: the uid bypasses the background-start checks for
    /// `duration_ms` (what a PendingIntent allowlist duration does for the creator); the timer lifts it.
    pub fn temp_allowlist_uid(&self, uid: i32, duration_ms: u64) {
        self.run(|st, now, _| {
            st.pm.set_uid_allowlisted(now, uid, true);
            st.temp_allow.push((now + duration_ms, uid));
        });
    }

    /// The handler that owns `code`, if any.
    pub fn handler_for(&self, code: u32) -> Option<Arc<dyn crate::hooks::CodeHandler>> {
        self.handlers.read().unwrap().iter().find(|h| h.codes().contains(&code)).cloned()
    }

    /// Tells the handlers a package was force-stopped (outside every lock).
    pub fn notify_package_force_stopped(&self, package: &str, user_id: i32) {
        let hs: Vec<_> = self.handlers.read().unwrap().clone();
        for h in hs {
            h.package_force_stopped(package, user_id);
        }
    }

    fn env(&self) -> BcastEnv {
        BcastEnv { query: self.host.packages.clone(), perms: self.host.perms.clone(), stores: self.stores.clone() }
    }

    /// Runs `f` with the state locked, settles the cores' effects and executes the resulting actions.
    pub fn run<R>(&self, f: impl FnOnce(&mut State, u64, &BcastEnv) -> R) -> R {
        let env = self.env();
        let r = {
            let mut st = self.st.lock().unwrap();
            let now = self.host.clock.uptime_ms();
            let r = f(&mut st, now, &env);
            self.settle(&mut st, now, &env);
            st.prune_tokens();
            let next = [st.pm.next_deadline(), st.bc.next_wakeup(), st.temp_allow.iter().map(|t| t.0).min(), self.starts.lock().unwrap().next_deadline()]
                .into_iter()
                .flatten()
                .min();
            self.host.scheduler.arm(next);
            r
        };
        self.pump();
        r
    }

    pub(crate) fn push(&self, lane: Lane, a: Action) {
        self.lanes[lane as usize].lock().unwrap().items.push_back(a);
    }

    /// Executes queued actions, one drainer per lane.
    pub fn pump(&self) {
        for l in &self.lanes {
            {
                let mut q = l.lock().unwrap();
                if q.draining {
                    continue;
                }
                q.draining = true;
            }
            loop {
                let a = {
                    let mut q = l.lock().unwrap();
                    match q.items.pop_front() {
                        Some(a) => a,
                        None => {
                            q.draining = false;
                            break;
                        }
                    }
                };
                a(self);
            }
        }
    }

    fn sinks(&self) -> Vec<Arc<dyn ProcessEventsSink>> {
        self.sinks.read().unwrap().clone()
    }

    fn sink_action(&self, f: impl Fn(&dyn ProcessEventsSink) + Send + 'static) {
        let sinks = self.sinks();
        if sinks.is_empty() {
            return;
        }
        self.push(Lane::Binder, Box::new(move |_| sinks.iter().for_each(|s| f(s.as_ref()))));
    }

    pub(crate) fn trace(&self, what: &str) {
        if self.opts.trace {
            eprintln!("rbsvc-am: {what}");
        }
    }

    // ================= settle: the cross-core fixpoint =================

    fn settle(&self, st: &mut State, now: u64, env: &BcastEnv) {
        for _ in 0..256 {
            let pe = st.pm.take_effects();
            let be = std::mem::take(&mut st.pending_bc);
            let changed = self.sync_bc_states(st, now, env);
            if pe.is_empty() && be.is_empty() && !changed {
                return;
            }
            let mut ready = Vec::new();
            for e in pe {
                self.translate_pm(st, now, e, &mut ready);
            }
            for r in ready {
                let info = bc::ProcessInfo {
                    pid: r.pid,
                    uid: r.uid,
                    process_name: r.process_name.clone(),
                    app_thread: bc::BinderId(r.thread),
                    packages: r.packages.clone(),
                    target_sdk: r.target_sdk,
                    persistent: r.persistent,
                    instant_app: false,
                };
                st.bc_known.insert(r.pid);
                let eff = st.bc.process_attached(env, now, info);
                st.pending_bc.extend(eff);
            }
            for e in be {
                self.translate_bc(st, now, env, e);
            }
        }
        self.trace("settle: no fixpoint after 256 rounds");
    }

    /// Pushes `setProcessAndUidState` for every attached process whose scheduling-relevant state changed.
    fn sync_bc_states(&self, st: &mut State, now: u64, env: &BcastEnv) -> bool {
        let mut updates = Vec::new();
        for p in st.pm.all_processes() {
            if p.pid <= 0 || p.thread.is_none() || !st.bc_known.contains(&p.pid) {
                continue;
            }
            let uid_state = st.pm.uid_proc_state(p.uid);
            let s = bc::ProcessState {
                uid_foreground: uid_state <= pm::PROCESS_STATE_TOP,
                freezable: p.freezer.frozen || p.freezer.pending_freeze,
                instrumented: p.instrumentation.is_some(),
                persistent: p.persistent,
                top: p.state.set_proc_state == pm::PROCESS_STATE_TOP,
                debugging: false,
                crashing: p.error.crashing,
                killed: p.killed,
                in_full_backup: false,
                reported_proc_state: p.state.set_proc_state,
            };
            if st.last_bc.get(&p.pid) != Some(&s) {
                updates.push((p.pid, s));
            }
        }
        let changed = !updates.is_empty();
        for (pid, s) in updates {
            st.last_bc.insert(pid, s);
            let e = st.bc.set_process_state(env, now, pid, s);
            st.pending_bc.extend(e);
        }
        changed
    }

    // ================= rbproc effects =================

    fn thread_binder(&self, st: &State, h: pm::ThreadHandle) -> Option<SpIBinder> {
        st.threads.get(&h.0).map(|t| t.binder.clone())
    }

    /// An action that calls `f` on the app's `IApplicationThread`; `DEAD_OBJECT` declares the process dead.
    fn app_call(
        &self,
        st: &State,
        thread: pm::ThreadHandle,
        what: &'static str,
        f: impl FnOnce(&ApplicationThreadProxy) -> rbbinder::Result<()> + Send + 'static,
    ) {
        let Some(b) = self.thread_binder(st, thread) else {
            self.trace(&format!("{what}: no thread {:x}", thread.0));
            return;
        };
        let key = thread.0;
        self.push(
            Lane::Binder,
            Box::new(move |core| {
                let p = ApplicationThreadProxy::new(b);
                if let Err(e) = f(&p) {
                    core.call_failed(key, what, e);
                }
            }),
        );
    }

    fn raw_app_call(&self, st: &State, thread: pm::ThreadHandle, what: &'static str, code: u32, parcel: Parcel) {
        let Some(b) = self.thread_binder(st, thread) else { return };
        let key = thread.0;
        self.push(
            Lane::Binder,
            Box::new(move |core| {
                if let Err(s) = b.transact(code, &parcel, FLAG_ONEWAY) {
                    core.call_failed(key, what, Status::Transport(s));
                }
            }),
        );
    }

    pub(crate) fn call_failed(&self, thread_key: u64, what: &str, e: Status) {
        self.trace(&format!("{what} failed: {e}"));
        if matches!(e, Status::Transport(DEAD_OBJECT) | Status::Transport(FAILED_TRANSACTION)) {
            self.thread_died(thread_key);
        }
    }

    /// Simulates the binder death notification of the process `pid`'s `IApplicationThread` (tests, and the
    /// integrator's own pid-based death sources such as a pidfd poller).
    pub fn thread_died_for_test(&self, pid: i32) {
        let key = self.st.lock().unwrap().threads.iter().find(|(_, t)| t.pid == pid).map(|(k, _)| *k);
        match key {
            Some(k) => self.thread_died(k),
            None => self.process_died_pid(pid),
        }
    }

    pub(crate) fn thread_died(&self, key: u64) {
        self.run(|st, now, _| {
            let pid = match st.threads.get(&key) {
                Some(t) => t.pid,
                None => return,
            };
            st.pm.process_died(now, pid);
            if st.threads.get(&key).map(|t| t.pid) == Some(pid) {
                // the manager did not know it (never attached): forget it anyway
                if let Some(t) = st.threads.remove(&key) {
                    st.by_key.remove(&key);
                    drop(t);
                }
            }
        });
    }

    pub(crate) fn process_died_pid(&self, pid: i32) {
        if pid <= 0 {
            return;
        }
        self.run(|st, now, _| {
            st.pm.process_died(now, pid);
        });
    }

    fn holder_to_wire(&self, st: &mut State, h: &pm::ProviderHolder, caller_pid: i32) -> am::ContentProviderHolder {
        let info = {
            let s = self.stores.lock().unwrap();
            s.providers.get(&h.info.handle).map(|p| (**p).clone())
        };
        let info = info.unwrap_or_else(|| {
            let mut p = rbabi_app::ProviderInfo::new(rbabi_app::ComponentInfo::default(), &h.info.authority);
            p.component.item.name = Some(h.info.name.class.clone());
            p.component.item.package_name = Some(h.info.name.package.clone());
            p
        });
        let mut w = am::ContentProviderHolder::new(info);
        w.provider = h.provider.and_then(|b| st.binder(b.0));
        w.connection = h.connection.map(|c| st.pconn_token(c));
        w.no_release_needed = h.no_release_needed;
        w.local = h.local;
        if self.opts.skip_ref_content_provider && h.connection.is_some() {
            // ContentProviderRecord.newHolder (flag android.app.skip_ref_content_provider ON): a persistent provider process
            let proc_state = st
                .pm
                .provider(h.provider_id)
                .and_then(|r| r.proc)
                .and_then(|p| st.pm.process(p))
                .map(|p| p.state.cur_proc_state);
            if matches!(proc_state, Some(pm::PROCESS_STATE_PERSISTENT) | Some(pm::PROCESS_STATE_PERSISTENT_UI)) {
                w.no_release_needed_if_unstable = true;
            }
        }
        let _ = caller_pid;
        w
    }

    pub(crate) fn holder_for_reply(&self, st: &mut State, h: &pm::ProviderHolder, pid: i32) -> am::ContentProviderHolder {
        self.holder_to_wire(st, h, pid)
    }

    fn build_bind_application(&self, st: &State, a: &pm::BindApplicationArgs) -> Option<Parcel> {
        let (info, providers) = {
            let s = self.stores.lock().unwrap();
            let info = s.app_by_handle(a.app_info.handle).map(|x| (*x).clone())?;
            let providers: Vec<_> =
                a.providers.iter().filter_map(|p| s.providers.get(&p.handle).map(|x| (**x).clone())).collect();
            (info, providers)
        };
        let isolated = st.pm.process(a.proc).map(|p| p.isolated).unwrap_or(false);
        let boot = &self.host.boot;
        let mut args = BindApplicationArgs::for_app(
            &a.process_name,
            info.clone(),
            boot.configuration(),
            boot.compat_info(&info),
            boot.application_shared_memory_fd(),
        );
        args.provider_list = Some(ProviderInfoList(providers));
        args.sdk_sandbox_client_app_volume_uuid = a.sdk_sandbox_client_app_volume_uuid.clone();
        args.sdk_sandbox_client_app_package = a.sdk_sandbox_client_app_package.clone();
        args.is_sdk_in_sandbox = a.is_sdk_in_sandbox;
        args.test_name = a.instrumentation_name.as_ref().map(|c| rbabi_app::ComponentName { package: c.package.clone(), class: c.class.clone() });
        if let Some(h) = a.instrumentation_arguments_handle {
            if let Some(b) = self.stores.lock().unwrap().bundle(h) {
                use rbbinder::parcelable::Parcelable;
                let mut p = Parcel::new();
                b.write_to_parcel(&mut p);
                args.test_arguments = Some(rbabi_app::RawBundle(p.data().to_vec()));
            }
        }
        args.test_watcher = a.instrumentation_watcher.and_then(|b| st.binder(b.0));
        args.ui_automation_connection = a.instrumentation_ui_connection.and_then(|b| st.binder(b.0));
        args.debug_mode = a.debug_mode;
        args.enable_binder_tracking = a.enable_binder_tracking;
        args.track_allocation = a.track_allocation;
        args.restricted_backup_mode = a.restricted_backup_mode;
        args.persistent = a.persistent;
        args.services = Some(boot.common_services(isolated));
        args.core_settings = Some(boot.core_settings());
        args.build_serial = boot.build_serial(&info);
        if info.uid >= pm::FIRST_APPLICATION_UID {
            args.autofill_options = boot.autofill_options(info.uid);
            args.content_capture_options = boot.content_capture_options(info.uid);
        }
        // PlatformCompat: the changes that are off for this app (target SDK), unless the process manager already decided
        args.disabled_compat_changes = Some(if a.disabled_compat_changes.is_empty() { crate::compat::disabled_for(info.target_sdk_version) } else { a.disabled_compat_changes.clone() });
        args.loggable_compat_changes = Some(a.loggable_compat_changes.clone());
        args.log_change_checks_to_stats_d = a.log_change_checks_to_statsd;
        args.serialized_system_font_map = boot.font_map();
        args.start_requested_elapsed_time = a.start_requested_elapsed_time as i64;
        args.start_requested_uptime = a.start_requested_uptime as i64;
        match am::bind_application(&args) {
            Ok(p) => Some(p),
            Err(e) => {
                self.trace(&format!("bindApplication parcel failed: {e}"));
                None
            }
        }
    }

    fn intent_for(&self, r: &pm::IntentRef) -> Intent {
        match self.stores.lock().unwrap().intent(r.handle) {
            Some(s) => s.intent.clone(),
            None => {
                // evicted: rebuild what the key says (action, component)
                let mut i = Intent::new();
                let mut parts = r.key.split('|');
                if let Some(a) = parts.next().filter(|a| !a.is_empty()) {
                    i.set_action(Some(a));
                }
                i
            }
        }
    }

    /// Hands the free start slots to the waiting requests (never blocks: the forks run on the zygote lane, outside the AM lock).
    fn dispatch_starts(&self, now: u64) {
        let (ready, snap) = {
            let mut q = self.starts.lock().unwrap();
            let r = q.take_ready(now);
            (r, (q.starting(), q.waiting(), q.stats))
        };
        if !ready.fork.is_empty() || !ready.expired.is_empty() {
            self.trace(&format!(
                "start queue: forking {} (starting {}, waiting {}; so far queued {} forked {} max starting {} max waiting {} queue timeouts {} slot timeouts {}); failing {} expired",
                ready.fork.iter().map(|r| r.process_name.as_str()).collect::<Vec<_>>().join(","),
                snap.0, snap.1, snap.2.queued, snap.2.forked, snap.2.max_starting, snap.2.max_waiting, snap.2.queue_timeouts, snap.2.slot_timeouts, ready.expired.len()
            ));
        }
        for (seq, why) in ready.expired {
            self.push(Lane::Zygote, Box::new(move |core| core.run(|st, now, _| st.pm.process_start_failed(now, seq, &why))));
        }
        for req in ready.fork {
            let (seq, proc) = (req.start_seq, req.proc);
            if req.isolated && rbproc::consts::is_isolated_uid(req.uid) {
                // before the fork: the new process's first `getPackageInfo` must already see what its owner sees
                self.host.packages.add_isolated_uid(req.uid, req.owner_uid);
            }
            self.push(
                Lane::Zygote,
                Box::new(move |core| match core.host.starter.start(&req) {
                    Ok(pid) => {
                        let valid = core.run(|st, now, _| st.pm.process_started(now, seq, pid));
                        if !valid {
                            core.run(|_, now, _| core.release_start(proc, now));
                        }
                    }
                    Err(why) => {
                        core.run(|st, now, _| {
                            core.release_start(proc, now);
                            st.pm.process_start_failed(now, seq, &why)
                        });
                    }
                }),
            );
        }
    }

    /// The start of `proc` ended (attached, failed, died): its slot goes to the next waiting request.
    pub(crate) fn release_start(&self, proc: pm::ProcId, now: u64) {
        let released = self.starts.lock().unwrap().release(proc);
        if released {
            self.dispatch_starts(now);
        }
    }

    fn translate_pm(&self, st: &mut State, now: u64, e: pm::Effect, ready: &mut Vec<Ready>) {
        use pm::Effect as E;
        match e {
            E::StartProcess(req) => {
                let waiting = {
                    let mut q = self.starts.lock().unwrap();
                    q.push(req, now);
                    (q.waiting(), q.starting())
                };
                if waiting.0 > 1 {
                    self.trace(&format!("start queue: {} waiting, {} starting", waiting.0, waiting.1));
                }
                self.dispatch_starts(now);
            }
            E::KillProcess(k) => {
                let (pid, uid, why) = (k.pid, k.uid, k.description.clone());
                // why a process was killed is the first question when an app "just closes": say it (the kill itself leaves no trace in the app)
                self.trace(&format!("kill pid={pid} uid={uid} process={} reason={} {why}", k.process_name, k.reason));
                self.push(
                    Lane::Kernel,
                    Box::new(move |core| {
                        if pid > 0 {
                            core.host.kernel.kill(pid, uid, &why);
                            core.process_died_pid(pid);
                        }
                    }),
                );
            }
            E::SetOomAdj { pid, uid, adj } => {
                self.push(Lane::Kernel, Box::new(move |c| c.host.kernel.set_oom_adj(pid, uid, adj)))
            }
            E::SetSchedGroup { pid, uid, group } => {
                self.push(Lane::Kernel, Box::new(move |c| c.host.kernel.set_sched_group(pid, uid, group)))
            }
            E::FreezeProcess { pid, uid, proc } => self.push(
                Lane::Kernel,
                Box::new(move |c| {
                    if c.host.kernel.freeze(pid, uid, true).is_err() {
                        c.run(|st, now, _| st.pm.freeze_failed(now, proc));
                    }
                }),
            ),
            E::UnfreezeProcess { pid, uid, .. } => {
                self.push(Lane::Kernel, Box::new(move |c| drop(c.host.kernel.freeze(pid, uid, false))))
            }
            E::BindApplication(a) => {
                self.release_start(a.proc, now); // attached: the start is over, the next queued process may fork
                if let Some(p) = self.build_bind_application(st, &a) {
                    self.raw_app_call(st, a.thread, "bindApplication", am::BIND_APPLICATION, p);
                }
            }
            E::RunIsolatedEntryPoint { thread, entry_point, args } => {
                self.app_call(st, thread, "runIsolatedEntryPoint", move |p| p.run_isolated_entry_point(&entry_point, &args))
            }
            E::ScheduleCreateService { thread, service, info, process_state } => {
                let token = st.service_token(service);
                let full = self.stores.lock().unwrap().services.get(&info.handle).map(|s| (**s).clone());
                let Some(full) = full else {
                    self.trace(&format!("scheduleCreateService: no service info for handle {:?}", info.handle));
                    return;
                };
                self.trace(&format!("scheduleCreateService {:?} (token {:?})", full.component.application_info.item.package_name, token));
                let compat = self.host.boot.compat_info(&full.component.application_info);
                self.app_call(st, thread, "scheduleCreateService", move |p| {
                    p.schedule_create_service(&token, &full, &compat, process_state)
                });
            }
            E::ScheduleBindService { thread, service, binding, intent, rebind, process_state, bind_seq } => {
                let token = st.service_token(service);
                let bt = st.binding_token(binding);
                let i = self.intent_for(&intent);
                self.app_call(st, thread, "scheduleBindService", move |p| {
                    p.schedule_bind_service(&token, &bt, &i, rebind, process_state, bind_seq)
                });
            }
            E::ScheduleUnbindService { thread, service, binding, intent } => {
                let token = st.service_token(service);
                let bt = st.binding_token(binding);
                let i = self.intent_for(&intent);
                self.app_call(st, thread, "scheduleUnbindService", move |p| p.schedule_unbind_service(&token, &bt, &i));
            }
            E::ScheduleServiceArgs { thread, service, args } => {
                let token = st.service_token(service);
                let items: Vec<am::ServiceStartArgs> = args
                    .iter()
                    .map(|a| am::ServiceStartArgs {
                        task_removed: a.task_removed,
                        start_id: a.start_id,
                        flags: a.flags,
                        args: a.intent.as_ref().map(|i| self.intent_for(i)),
                    })
                    .collect();
                self.raw_app_call(st, thread, "scheduleServiceArgs", am::SCHEDULE_SERVICE_ARGS, am::schedule_service_args(&token, &items));
            }
            E::ScheduleStopService { thread, service } => {
                let token = st.service_token(service);
                self.app_call(st, thread, "scheduleStopService", move |p| p.schedule_stop_service(&token));
            }
            E::ScheduleInstallProvider { thread, provider } => {
                let full = self.stores.lock().unwrap().providers.get(&provider.handle).map(|s| (**s).clone());
                if let Some(full) = full {
                    self.app_call(st, thread, "scheduleInstallProvider", move |p| p.schedule_install_provider(&full));
                }
            }
            E::UnstableProviderDied { thread, provider } => {
                if let Some(b) = st.binder(provider.0) {
                    self.app_call(st, thread, "unstableProviderDied", move |p| p.unstable_provider_died(&b));
                }
            }
            E::ScheduleExit { thread } => self.app_call(st, thread, "scheduleExit", |p| p.schedule_exit()),
            E::ScheduleCrash { thread, message, type_id, component } => {
                let mut extras = Bundle::new();
                if let Some(c) = component {
                    // RemoteServiceException.ForegroundServiceDidNotStartInTimeException.createExtrasForService
                    extras.put("serviceclassname", Value::String(c.class));
                }
                self.app_call(st, thread, "scheduleCrash", move |p| p.schedule_crash(&message, type_id, &extras));
            }
            E::ServiceConnected { conn, component, binder, dead } => {
                let Some(cb) = st.binder(conn.0) else { return };
                let svc = binder.and_then(|b| st.binder(b.0));
                let name = comp_to_wire(&component);
                self.push(
                    Lane::Binder,
                    Box::new(move |_| {
                        let mut p = Parcel::new();
                        p.write_interface_token("android.app.IServiceConnection");
                        rbbinder::parcelable::write_typed_object(&mut p, Some(&name));
                        p.write_strong_binder(svc.as_ref());
                        p.write_bool(dead);
                        let _ = cb.transact(1, &p, FLAG_ONEWAY);
                    }),
                );
            }
            E::ProcessAttached { proc, pid, uid, process_name } => {
                self.proc_observer_started(st, proc, pid, uid, &process_name);
                self.sink_action(move |s| {
                    s.process_attached(ProcessInfoRef { proc, pid, uid, process_name: &process_name })
                });
            }
            E::ProcessReady { proc, pid, uid, process_name, thread } => {
                let (packages, target_sdk, persistent) = st
                    .pm
                    .process(proc)
                    .map(|p| (p.packages.iter().cloned().collect::<Vec<_>>(), p.info.target_sdk_version, p.persistent))
                    .unwrap_or_default();
                ready.push(Ready { pid, uid, process_name: process_name.clone(), thread: thread.0, packages, target_sdk, persistent });
                self.sink_action(move |s| s.process_ready(ProcessInfoRef { proc, pid, uid, process_name: &process_name }));
            }
            E::ProcessStartFailed { proc, process_name, uid, reason } => {
                self.release_start(proc, now);
                let env = self.env();
                let eff = st.bc.process_start_failed(&env, now, &process_name, uid);
                st.pending_bc.extend(eff);
                self.sink_action(move |s| s.process_start_failed(&process_name, uid, &reason));
            }
            E::ProcessDied(d) => {
                self.release_start(d.proc, now);
                if rbproc::consts::is_isolated_uid(d.uid) {
                    self.host.packages.remove_isolated_uid(d.uid);
                }
                if let Some(i) = st.instr.remove(&d.proc) {
                    self.host.perms.instrumentation_finished(i.app_uid);
                    // handleAppDiedLocked: finishInstrumentationLocked(app, RESULT_CANCELED, "Process crashed.")
                    let mut b = Bundle::new();
                    b.put_string("shortMsg", "Process crashed.");
                    self.notify_instrumentation_finished(&i, 0, &b);
                }
                // threads table + death link
                let keys: Vec<u64> = st.threads.iter().filter(|(_, t)| t.pid == d.pid).map(|(k, _)| *k).collect();
                for k in keys {
                    if let Some(t) = st.threads.remove(&k) {
                        st.by_key.remove(&k);
                        if let Some(c) = t.death_cookie {
                            let b = t.binder;
                            self.push(Lane::Binder, Box::new(move |_| {
                                let _ = b.unlink_to_death(c);
                            }));
                        }
                    }
                }
                let dead_keys: Vec<u64> =
                    st.by_key.iter().filter(|(_, (_, owner))| *owner == d.pid && d.pid > 0).map(|(k, _)| *k).collect();
                for k in dead_keys {
                    st.by_key.remove(&k);
                }
                st.bc_known.remove(&d.pid);
                st.last_bc.remove(&d.pid);
                let env = self.env();
                let eff = st.bc.process_died(&env, now, d.pid);
                st.pending_bc.extend(eff);
                self.proc_observer_died(st, d.pid, d.uid);
                self.sink_action(move |s| s.process_died(&d));
            }
            E::UidChanged(c) => {
                self.dispatch_uid_change(st, &c);
                self.sink_action(move |s| s.uid_changed(&c));
            }
            E::ForegroundActivitiesChanged { pid, uid, foreground } => {
                for (_, b) in &st.proc_observers {
                    let b = b.clone();
                    self.push(
                        Lane::Binder,
                        Box::new(move |_| drop(ProcessObserverProxy::new(b).on_foreground_activities_changed(pid, uid, foreground))),
                    );
                }
                self.sink_action(move |s| s.foreground_activities_changed(pid, uid, foreground));
            }
            E::ForegroundServicesChanged { pid, uid, types } => {
                for (_, b) in &st.proc_observers {
                    let b = b.clone();
                    self.push(
                        Lane::Binder,
                        Box::new(move |_| drop(ProcessObserverProxy::new(b).on_foreground_services_changed(pid, uid, types))),
                    );
                }
            }
            E::PostForegroundNotification { package, uid, user, id, notification, .. } => {
                let blob = st.notifs.get(&notification.0).cloned();
                self.sink_action(move |s| s.foreground_notification(true, &package, uid, user, id, blob.as_deref()));
            }
            E::CancelForegroundNotification { package, uid, user, id } => {
                self.sink_action(move |s| s.foreground_notification(false, &package, uid, user, id, None));
            }
            E::AppNotResponding { proc: _, pid, uid, process_name, kind } => {
                let what = format!("{kind:?}");
                let startup = matches!(kind, pm::AnrKind::BindApplication | pm::AnrKind::ProviderPublish);
                if startup && self.opts.kill_on_startup_anr && pid > 0 {
                    st.pm.kill_pid(now, pid, pm::EXIT_REASON_ANR, "startup timeout");
                }
                self.sink_action(move |s| s.anr(pid, uid, &process_name, &what));
            }
            E::NotifyContentProviderPublishStatus { thread, holder, authorities, user, published } => {
                let pid = st.threads.get(&thread.0).map(|t| t.pid).unwrap_or(0);
                let wire = holder.as_ref().map(|h| self.holder_to_wire(st, h, pid));
                let p = am::notify_content_provider_publish_status(wire.as_ref(), &authorities, user, published);
                self.raw_app_call(st, thread, "notifyContentProviderPublishStatus", am::NOTIFY_CONTENT_PROVIDER_PUBLISH_STATUS, p);
            }
        }
    }

    fn proc_observer_started(&self, st: &State, proc: pm::ProcId, pid: i32, uid: i32, name: &str) {
        let pkg = st.pm.process(proc).map(|p| p.info.package_name.clone()).unwrap_or_default();
        let pkg_uid = st.pm.process(proc).map(|p| p.info.uid).unwrap_or(uid);
        for (_, b) in &st.proc_observers {
            let (b, pkg, name) = (b.clone(), pkg.clone(), name.to_string());
            self.push(
                Lane::Binder,
                Box::new(move |_| drop(ProcessObserverProxy::new(b).on_process_started(pid, uid, pkg_uid, &pkg, &name))),
            );
        }
    }

    fn proc_observer_died(&self, st: &State, pid: i32, uid: i32) {
        for (_, b) in &st.proc_observers {
            let b = b.clone();
            self.push(Lane::Binder, Box::new(move |_| drop(ProcessObserverProxy::new(b).on_process_died(pid, uid))));
        }
    }

    /// `UidObserverController.dispatchUidsChangedForObserver` for one change.
    fn dispatch_uid_change(&self, st: &mut State, c: &pm::UidChange) {
        let change = c.change;
        for reg in st.uid_observers.iter_mut() {
            if let Some(u) = &reg.uids {
                if !u.contains(&c.uid) {
                    continue;
                }
            }
            if user_of(c.uid) != user_of(reg.calling_uid) && reg.calling_uid >= pm::FIRST_APPLICATION_UID {
                continue;
            }
            if change == pm::UID_CHANGE_PROCSTATE && reg.which & 1 == 0 {
                continue;
            }
            let b = reg.binder.clone();
            let key = reg.key;
            let mut calls: Vec<Box<dyn FnOnce(&UidObserverProxy) -> rbbinder::Result<()> + Send>> = Vec::new();
            let uid = c.uid;
            if change & pm::UID_CHANGE_IDLE != 0 {
                if reg.which & 4 != 0 {
                    let eph = c.ephemeral;
                    calls.push(Box::new(move |p| p.on_uid_idle(uid, eph)));
                }
            } else if change & pm::UID_CHANGE_ACTIVE != 0 && reg.which & 8 != 0 {
                calls.push(Box::new(move |p| p.on_uid_active(uid)));
            }
            if reg.which & 16 != 0 {
                if change & pm::UID_CHANGE_CACHED != 0 {
                    calls.push(Box::new(move |p| p.on_uid_cached_changed(uid, true)));
                } else if change & pm::UID_CHANGE_UNCACHED != 0 {
                    calls.push(Box::new(move |p| p.on_uid_cached_changed(uid, false)));
                }
            }
            if change & pm::UID_CHANGE_GONE != 0 {
                if reg.which & 2 != 0 {
                    let eph = c.ephemeral;
                    calls.push(Box::new(move |p| p.on_uid_gone(uid, eph)));
                }
                reg.last_states.remove(&c.uid);
            } else {
                let mut report = false;
                if reg.which & 1 != 0 {
                    report = true;
                    if reg.cutpoint >= 0 {
                        let last = reg.last_states.get(&c.uid).copied().unwrap_or(pm::PROCESS_STATE_UNKNOWN);
                        if last != pm::PROCESS_STATE_UNKNOWN {
                            report = (last <= reg.cutpoint) != (c.proc_state <= reg.cutpoint);
                        } else {
                            report = c.proc_state != pm::PROCESS_STATE_NONEXISTENT;
                        }
                    }
                }
                if reg.which & (1 << 5) != 0 {
                    report |= change & pm::UID_CHANGE_CAPABILITY != 0;
                }
                if report {
                    reg.last_states.insert(c.uid, c.proc_state);
                    let (ps, seq, cap) = (c.proc_state, c.proc_state_seq as i64, c.capability);
                    calls.push(Box::new(move |p| p.on_uid_state_changed(uid, ps, seq, cap)));
                }
            }
            if calls.is_empty() {
                continue;
            }
            self.push(
                Lane::Binder,
                Box::new(move |core| {
                    let p = UidObserverProxy::new(b);
                    for f in calls {
                        if let Err(Status::Transport(DEAD_OBJECT)) = f(&p) {
                            core.run(|st, _, _| st.uid_observers.retain(|r| r.key != key));
                            break;
                        }
                    }
                }),
            );
        }
    }

    // ================= rbbcast effects =================

    fn translate_bc(&self, st: &mut State, now: u64, env: &BcastEnv, e: bc::Effect) {
        use bc::Effect as E;
        if self.opts.trace {
            let dbg = format!("{e:?}");
            if !dbg.contains("PACKAGE_ADDED") && !dbg.contains("PACKAGE_REMOVED") {
                self.trace(&format!("bcast effect {}", dbg.chars().take(260).collect::<String>()));
            }
        }
        match e {
            E::DeliverToRegistered(d) => {
                let (Some(thread), Some(recv)) = (st.binder(d.app_thread.0), st.binder(d.receiver.0)) else {
                    self.trace("DeliverToRegistered: receiver or thread gone");
                    return;
                };
                if !d.assume_delivered {
                    self.set_receiving(st, now, d.app_thread.0, &d.intent);
                }
                let call = self.receiver_call(&d.intent, d.result_code, &d.result_data, &d.result_extras, d.ordered, d.sticky, d.assume_delivered, d.sending_user, d.process_state, d.sent_from_uid, &d.sent_from_package);
                let p = am::schedule_registered_receiver(&recv, &call);
                self.raw_thread_call(thread, d.app_thread.0, "scheduleRegisteredReceiver", am::SCHEDULE_REGISTERED_RECEIVER, p);
            }
            E::DeliverToManifest(d) => {
                self.trace(&format!("DeliverToManifest {} action={:?}", d.receiver.component.flatten_short(), d.intent.action));
                let Some(thread) = st.binder(d.app_thread.0) else {
                    self.trace("DeliverToManifest: the app thread binder is gone");
                    return;
                };
                let user = user_of(d.receiver.uid);
                let info = self
                    .stores
                    .lock()
                    .unwrap()
                    .activities
                    .get(&(d.receiver.component.package.clone(), d.receiver.component.class.clone(), user))
                    .cloned();
                let Some(info) = info else {
                    self.trace(&format!("DeliverToManifest: no ActivityInfo for {}", d.receiver.component.flatten_short()));
                    return;
                };
                let compat = self.host.boot.compat_info(&info.component.application_info);
                self.set_receiving(st, now, d.app_thread.0, &d.intent);
                let call = self.receiver_call(&d.intent, d.result_code, &d.result_data, &d.result_extras, d.ordered, false, false, d.sending_user, d.process_state, d.sent_from_uid, &d.sent_from_package);
                let p = am::schedule_receiver(&info, &compat, &call);
                self.raw_thread_call(thread, d.app_thread.0, "scheduleReceiver", am::SCHEDULE_RECEIVER, p);
            }
            E::FinishedBroadcast(f) => {
                let Some(recv) = st.binder(f.result_to.0) else { return };
                let call = self.receiver_call(&f.intent, f.result_code, &f.result_data, &f.result_extras, false, f.sticky, true, f.sending_user, f.process_state, f.sent_from_uid, &f.sent_from_package);
                match (f.app_thread, f.pid) {
                    (Some(t), Some(_)) => {
                        if let Some(thread) = st.binder(t.0) {
                            let p = am::schedule_registered_receiver(&recv, &call);
                            self.raw_thread_call(thread, t.0, "scheduleRegisteredReceiver(resultTo)", am::SCHEDULE_REGISTERED_RECEIVER, p);
                        }
                    }
                    _ => {
                        let p = am::perform_receive(&call);
                        self.push(Lane::Binder, Box::new(move |_| drop(recv.transact(am::PERFORM_RECEIVE, &p, FLAG_ONEWAY))));
                    }
                }
            }
            E::StartProcess(sp) => {
                let user = user_of(sp.uid);
                let app = {
                    let pkg = sp.receiver.component.package.clone();
                    self.host.packages.application_info(&pkg, user)
                };
                let Some(app) = app else {
                    let eff = st.bc.process_start_failed(env, now, &sp.process_name, sp.uid);
                    st.pending_bc.extend(eff);
                    return;
                };
                let core_app = self.stores.lock().unwrap().put_app(&app);
                let mut req = pm::StartRequest::new(
                    &core_app,
                    pm::HostingRecord::new(pm::HostingType::BroadcastReceiver, &sp.component.flatten_short()),
                );
                req.process_name = sp.process_name.clone();
                // The broadcast engine only learns of a process when it is READY (`finishAttachApplication`), but `ActivityManagerService`'s
                // own notion of "warm" is "has an IApplicationThread", i.e. attached. In the window between the two (Application.onCreate is
                // running) the engine asks for a "cold start" of a process that is alive: with `knownToBeDead` the process manager would kill it
                // ("An application record is attached to a previous process") and start another. Let it be: `ProcessReady` follows and the
                // engine delivers to the running process then.
                let attaching = st
                    .pm
                    .find_process(&sp.process_name, sp.uid)
                    .and_then(|id| st.pm.process(id))
                    .is_some_and(|p| p.pid > 0 && p.thread.is_some() && !p.killed && p.pending_finish_attach);
                req.known_to_be_dead = !attaching;
                req.from_background = sp.intent_flags & 0x4 != 0; // Intent.FLAG_FROM_BACKGROUND
                if sp.latency_sensitive {
                    req.zygote_policy_flags |= 1; // ZYGOTE_POLICY_FLAG_LATENCY_SENSITIVE
                }
                match st.pm.start_process(now, req) {
                    pm::StartOutcome::Refused(_) => {
                        let eff = st.bc.process_start_failed(env, now, &sp.process_name, sp.uid);
                        st.pending_bc.extend(eff);
                    }
                    _ => {}
                }
            }
            E::Anr(a) => {
                if let Some(p) = st.pm.process_by_pid(a.pid) {
                    st.pm.set_receiving_broadcast(now, p, None);
                }
                let (pid, uid, name) = (a.pid, a.uid, a.process_name.clone());
                let what = format!("broadcast receiver {} ({} ms)", a.class_name.clone().unwrap_or_default(), a.timeout_ms);
                self.sink_action(move |s| s.anr(pid, uid, &name, &what));
            }
            E::Skipped(s) => self.trace(&format!("broadcast {} skipped: {}", s.broadcast, s.reason)),
            E::SideEffect(se) => {
                match &se {
                    bc::SideEffect::PackageRemoved { package, user, kill_process, .. }
                    | bc::SideEffect::PackageChanged { package, user, kill_process, .. } => {
                        if *kill_process {
                            st.pm.force_stop_package(now, package, *user);
                        }
                    }
                    _ => {}
                }
                self.sink_action(move |s| s.broadcast_side_effect(&se));
            }
            E::BroadcastCompleted { .. } => {}
            E::TempAllowlist { uid, duration_ms, .. } => {
                st.pm.set_uid_allowlisted(now, uid, true);
                st.temp_allow.push((now + duration_ms, uid));
            }
            E::ColdStartAbandoned { process_name, uid } => self.trace(&format!("cold start abandoned: {process_name}/{uid}")),
        }
    }

    /// `ProcessReceiverRecord.incrementCurReceivers`: the process executes a broadcast receiver (`SCHED_GROUP_DEFAULT` for a
    /// foreground broadcast queue, background otherwise); cleared by `finishReceiver`, an ANR or the process dying.
    fn set_receiving(&self, st: &mut State, now: u64, thread_key: u64, intent: &bc::Intent) {
        const FLAG_RECEIVER_FOREGROUND: u32 = 0x1000_0000;
        let Some(proc) = st.pm.process_by_thread(pm::ThreadHandle(thread_key)) else { return };
        let group = if intent.flags & FLAG_RECEIVER_FOREGROUND != 0 { pm::SCHED_GROUP_DEFAULT } else { pm::SCHED_GROUP_BACKGROUND };
        st.pm.set_receiving_broadcast(now, proc, Some(group));
    }

    fn raw_thread_call(&self, thread: SpIBinder, key: u64, what: &'static str, code: u32, parcel: Parcel) {
        self.push(
            Lane::Binder,
            Box::new(move |core| {
                if let Err(s) = thread.transact(code, &parcel, FLAG_ONEWAY) {
                    core.call_failed(key, what, Status::Transport(s));
                }
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn receiver_call(
        &self,
        intent: &bc::Intent,
        result_code: i32,
        data: &Option<String>,
        extras: &Option<bc::Bundle>,
        ordered: bool,
        sticky: bool,
        assume_delivered: bool,
        sending_user: i32,
        process_state: i32,
        sent_from_uid: i32,
        sent_from_package: &Option<String>,
    ) -> am::ReceiverCall {
        let (wire_intent, wire_extras) = {
            let s = self.stores.lock().unwrap();
            let wi = match s.intent(intent.cookie) {
                Some(st) => intent_apply_core(&st.intent, intent),
                None => intent_from_bc(intent),
            };
            let we = bundle_handle(extras).and_then(|h| s.bundle(h)).map(|b| (*b).clone());
            (wi, we)
        };
        am::ReceiverCall {
            intent: wire_intent,
            result_code,
            data: data.clone(),
            extras: wire_extras,
            ordered,
            sticky,
            assume_delivered,
            sending_user,
            process_state,
            sent_from_uid,
            sent_from_package: sent_from_package.clone(),
        }
    }

    /// Drops the stored intents of broadcasts that cannot be in flight any more (10 minutes) and are not sticky.
    fn gc_intents(stores: &Arc<Mutex<Stores>>, st: &mut State, now: u64) {
        const TTL: u64 = 10 * 60 * 1000;
        let mut keep = Vec::new();
        let old = std::mem::take(&mut st.cookie_gc);
        for (cookie, user, action, at, bundle) in old {
            if now.saturating_sub(at) < TTL {
                keep.push((cookie, user, action, at, bundle));
                continue;
            }
            let sticky = action
                .as_deref()
                .map(|a| st.bc.sticky_broadcasts(a, user).iter().any(|i| i.cookie == cookie))
                .unwrap_or(false);
            if sticky {
                keep.push((cookie, user, action, now, bundle));
            } else {
                let mut s = stores.lock().unwrap();
                s.remove_intent(cookie);
                if let Some(b) = bundle {
                    s.remove_bundle(b);
                }
            }
        }
        st.cookie_gc = keep;
    }

    pub(crate) fn note_broadcast_cookie(&self, st: &mut State, cookie: u64, user: i32, action: Option<String>, now: u64, bundle: Option<u64>) {
        st.cookie_gc.push((cookie, user, action, now, bundle));
    }

    pub(crate) fn add_notification(&self, st: &mut State, blob: NotificationBlob) -> pm::NotificationRef {
        let id = st.next_notif;
        st.next_notif += 1;
        st.notifs.insert(id, Arc::new(blob));
        if st.notifs.len() > 4096 {
            let min = *st.notifs.keys().min().unwrap();
            st.notifs.remove(&min);
        }
        pm::NotificationRef(id)
    }

    pub(crate) fn register_thread_death(&self, binder: &SpIBinder, key: u64) {
        let rec: Arc<dyn DeathRecipient> = Arc::new(ThreadDeath { core: self.me.clone(), key });
        match binder.link_to_death(rec) {
            Ok(cookie) => {
                self.run(|st, _, _| {
                    if let Some(t) = st.threads.get_mut(&key) {
                        t.death_cookie = Some(cookie);
                    }
                });
            }
            // a local object (in-process peer, tests) cannot die separately from us
            Err(INVALID_OPERATION) => {}
            Err(_) => {
                // already dead
                self.thread_died(key);
            }
        }
    }

    pub(crate) fn add_uid_observer(&self, binder: SpIBinder, which: i32, cutpoint: i32, uid: i32, uids: Option<HashSet<i32>>) -> u64 {
        self.run(|st, _, _| {
            let key = binder_key(&binder);
            st.uid_observers.retain(|r| r.key != key);
            st.uid_observers.push(UidObserverReg {
                key,
                binder,
                which,
                cutpoint,
                uids,
                last_states: HashMap::new(),
                calling_uid: uid,
            });
            key
        })
    }

    pub(crate) fn remove_uid_observer(&self, binder: &SpIBinder) {
        let key = binder_key(binder);
        self.run(|st, _, _| st.uid_observers.retain(|r| r.key != key));
    }

    pub(crate) fn change_observed_uid(&self, key: u64, uid: i32, add: bool) {
        self.run(|st, _, _| {
            if let Some(r) = st.uid_observers.iter_mut().find(|r| r.key == key) {
                if let Some(u) = r.uids.as_mut() {
                    if add {
                        u.insert(uid);
                    } else {
                        u.remove(&uid);
                    }
                }
            }
        })
    }

    pub(crate) fn add_process_observer(&self, binder: SpIBinder) {
        self.run(|st, _, _| {
            let key = binder_key(&binder);
            if !st.proc_observers.iter().any(|(k, _)| *k == key) {
                st.proc_observers.push((key, binder));
            }
        })
    }

    pub(crate) fn remove_process_observer(&self, binder: &SpIBinder) {
        let key = binder_key(binder);
        self.run(|st, _, _| st.proc_observers.retain(|(k, _)| *k != key));
    }
}

pub(crate) struct Ready {
    pid: i32,
    uid: i32,
    process_name: String,
    thread: u64,
    packages: Vec<String>,
    target_sdk: i32,
    persistent: bool,
}
