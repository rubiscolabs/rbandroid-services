//! `PermService`: the shared state behind every binder face.
//!
//! One mutex around the functional core ([`Rbperm`]); every entry point locks it, does its work, **drains the effects
//! the core queued into an outbox while still holding the lock** (so they stay in the order the state changed), releases
//! the lock and only then delivers them (binder callbacks, kill, prompt). Delivery is serialised without a lock held
//! during the callbacks: whoever finds the outbox non-empty and nobody delivering becomes the deliverer and loops until
//! it is empty, so a callback that re-enters the service (in-process binder) cannot deadlock.
//!
//! Lock order: `reg` (binder registry) and `rb` (core) are never held together; `outbox` is a leaf lock.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rbabi_perm::AttributionSourceState;
use rbbinder::status::{DEAD_OBJECT, INVALID_OPERATION};
use rbbinder::{DeathRecipient, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::permission::i_on_permissions_change_listener::{
    IOnPermissionsChangeListener, OnPermissionsChangeListenerProxy,
};
use rbperm::appops::ClientId;
use rbperm::uidstate::{UidStateChange, procstate};
use rbperm::{
    AppOpsConfig, Caller, Effect, InstalledParams, KnownPackage, PackageState, PermError, PermissionConfig,
    PermissionDecision, Rbperm, Store, SystemConfig, WatcherId,
};

use crate::callbacks;
use crate::host::ServiceHost;
use crate::registry::{Registry, WatcherKind};
use crate::traits::*;

/// What the service is built from besides the cores' configuration.
pub struct Deps {
    pub clock: Arc<dyn Clock>,
    /// Where `permissions.rbstate` / `appops.rbstate` are kept (see [`crate::FileStore`]).
    pub store: Box<dyn Store + Send>,
    pub killer: Arc<dyn ProcessKiller>,
    pub prompt: Arc<dyn PermissionPrompt>,
    /// `None`: saves happen synchronously after each mutation and the timers (one-time permission sessions, uid-state
    /// settle) only advance when somebody calls [`PermService::tick`].
    pub scheduler: Option<Arc<dyn Scheduler>>,
    /// `Process.myPid()`; `None` = this process.
    pub my_pid: Option<i32>,
}

impl Deps {
    /// Real clocks, kills and prompts only logged, no scheduler.
    pub fn new(store: Box<dyn Store + Send>) -> Deps {
        Deps {
            clock: Arc::new(SystemClock::new()),
            store,
            killer: Arc::new(LogKiller),
            prompt: Arc::new(NoPrompt),
            scheduler: None,
            my_pid: None,
        }
    }
}

/// A [`ProcessKiller`] that only logs (until the activity manager adapter provides the real one).
pub struct LogKiller;
impl ProcessKiller for LogKiller {
    fn kill_uid(&self, uid: i32, reason: &str) {
        eprintln!("rbsvc-perm: kill uid {uid}: {reason} (no ProcessKiller installed)");
    }
}

/// A [`PermissionPrompt`] that shows nothing: the request stays pending until `cancel_permission_request`.
pub struct NoPrompt;
impl PermissionPrompt for NoPrompt {
    fn request_permissions(&self, request_id: u64, package: &str, _user_id: i32, permissions: &[String]) {
        eprintln!("rbsvc-perm: permission request #{request_id} of {package} for {permissions:?} (no PermissionPrompt installed)");
    }
}

pub(crate) enum Target {
    Watcher(WatcherId),
    Token(u64),
}

struct Dead {
    svc: Weak<PermService>,
    target: Target,
}
impl DeathRecipient for Dead {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.svc.upgrade() {
            match self.target {
                Target::Watcher(id) => s.watcher_died(id),
                Target::Token(id) => s.token_died(id),
            }
        }
    }
}

/// The permission + AppOps services' shared state. Build with [`PermService::new`], hand the faces to the service
/// manager with [`crate::install`].
pub struct PermService {
    pub(crate) me: Weak<PermService>,
    rb: Mutex<Rbperm>,
    host: Arc<ServiceHost>,
    deps_killer: Arc<dyn ProcessKiller>,
    deps_prompt: Arc<dyn PermissionPrompt>,
    scheduler: Option<Arc<dyn Scheduler>>,
    store: Mutex<Box<dyn Store + Send>>,
    pub(crate) reg: Mutex<Registry>,
    active_observers: Mutex<Vec<Arc<dyn ActiveOpsObserver>>>,
    outbox: Mutex<VecDeque<Effect>>,
    delivering: AtomicBool,
    save_scheduled: AtomicBool,
    /// Elapsed-ms until which the tick keeps re-arming itself (one-time sessions, killed-delay countdowns).
    tick_until_ms: AtomicU64,
    tick_armed: AtomicBool,
    /// The longest `revokeAfterKilledDelay` any one-time session asked for (ms): how long a process death needs the timer.
    max_killed_delay_ms: AtomicU64,
    pub(crate) my_pid: i32,
    /// Wire form of the dynamic permissions (`addPermission`) so resource ids survive `getPermissionInfo`.
    pub(crate) dynamic: Mutex<HashMap<String, rbabi_perm::PermissionInfo>>,
}

const SAVE_DELAY_MS: u64 = 200;

impl PermService {
    pub fn new(sys: SystemConfig, mut pcfg: PermissionConfig, mut acfg: AppOpsConfig, deps: Deps) -> Arc<PermService> {
        let my_pid = deps.my_pid.unwrap_or(std::process::id() as i32);
        pcfg.my_pid = my_pid;
        acfg.my_pid = my_pid;
        let host = ServiceHost::new(deps.clock.clone(), &acfg);
        let rb = Rbperm::new(sys, pcfg, acfg, host.clone());
        Arc::new_cyclic(|me| PermService {
            me: me.clone(),
            rb: Mutex::new(rb),
            host,
            deps_killer: deps.killer,
            deps_prompt: deps.prompt,
            scheduler: deps.scheduler,
            store: Mutex::new(deps.store),
            reg: Mutex::new(Registry::default()),
            active_observers: Mutex::new(Vec::new()),
            outbox: Mutex::new(VecDeque::new()),
            delivering: AtomicBool::new(false),
            save_scheduled: AtomicBool::new(false),
            tick_until_ms: AtomicU64::new(0),
            tick_armed: AtomicBool::new(false),
            max_killed_delay_ms: AtomicU64::new(0),
            my_pid,
            dynamic: Mutex::new(HashMap::new()),
        })
    }

    /// The `rbperm::Host` the core was built with (set suspended packages, user restrictions...).
    pub fn host(&self) -> &Arc<ServiceHost> {
        &self.host
    }

    /// `Process.myPid()`: what calls from our own process are recognised by.
    pub fn my_pid(&self) -> i32 {
        self.my_pid
    }

    pub fn clock_now_ms(&self) -> u64 {
        self.host.clock().now_ms()
    }

    pub(crate) fn system_caller(&self) -> Caller {
        Caller::system(self.my_pid)
    }

    // ---- the core, locked ---------------------------------------------------------------------------------------

    /// Runs `f` on the core as a **mutation** (state will be saved afterwards) and delivers the effects it queued.
    /// The integrator's way in for anything this crate has no method for (`grant_default_permissions`, ...).
    pub fn with_rbperm<R>(&self, f: impl FnOnce(&mut Rbperm) -> R) -> R {
        self.run(true, f)
    }

    /// Runs `f` on the core as a read (nothing saved), delivering effects it may still have queued.
    pub fn read_rbperm<R>(&self, f: impl FnOnce(&mut Rbperm) -> R) -> R {
        self.run(false, f)
    }

    fn run<R>(&self, mutating: bool, f: impl FnOnce(&mut Rbperm) -> R) -> R {
        let (r, produced) = self.run_ex(f);
        if mutating || produced {
            self.save_soon();
        }
        r
    }

    /// Runs `f` under the core's lock, queues its effects and delivers them; also says whether any effect was produced.
    fn run_ex<R>(&self, f: impl FnOnce(&mut Rbperm) -> R) -> (R, bool) {
        let (r, produced) = {
            let mut rb = self.rb.lock().unwrap_or_else(|e| e.into_inner());
            let r = f(&mut rb);
            let effects = rb.drain_effects();
            let produced = !effects.is_empty();
            if produced {
                self.outbox.lock().unwrap().extend(effects);
            }
            (r, produced)
        };
        self.deliver();
        (r, produced)
    }

    // ---- effect delivery ----------------------------------------------------------------------------------------

    fn deliver(&self) {
        loop {
            if self.delivering.swap(true, Ordering::AcqRel) {
                // somebody is delivering: they loop until the outbox is empty, ours included
                return;
            }
            loop {
                let batch: Vec<Effect> = self.outbox.lock().unwrap().drain(..).collect();
                if batch.is_empty() {
                    break;
                }
                for e in batch {
                    self.execute(e);
                }
            }
            self.delivering.store(false, Ordering::Release);
            if self.outbox.lock().unwrap().is_empty() {
                return;
            }
        }
    }

    /// Registers an observer told whenever an app op starts or finishes running (see [`ActiveOpsObserver`]).
    /// Binder watchers (`startWatchingActive`) are unaffected. Observers live as long as the service.
    pub fn add_active_ops_observer(&self, observer: Arc<dyn ActiveOpsObserver>) {
        self.active_observers.lock().unwrap().push(observer);
    }

    fn watcher_binder(&self, id: WatcherId) -> Option<SpIBinder> {
        self.reg.lock().unwrap().watcher_binder(id)
    }

    fn after_call(&self, id: WatcherId, r: Result<(), StatusT>) {
        if r == Err(DEAD_OBJECT) {
            self.watcher_died(id);
        }
    }

    fn execute(&self, e: Effect) {
        match e {
            Effect::RequestPermissions { request_id, package, user_id, permissions } => {
                self.deps_prompt.request_permissions(request_id, &package, user_id, &permissions);
            }
            Effect::KillUid { uid, reason } => self.deps_killer.kill_uid(uid, &reason),
            Effect::PermissionsChanged { listener, uid, device_id } => {
                if let Some(b) = self.watcher_binder(listener) {
                    let r = OnPermissionsChangeListenerProxy::new(b).on_permissions_changed(uid, &device_id);
                    self.after_call(listener, r.map_err(|s| s.transport().unwrap_or(rbbinder::status::UNKNOWN_ERROR)));
                }
            }
            Effect::NotifyOpChanged { watcher, op, uid, package, device_id } => {
                if let Some(b) = self.watcher_binder(watcher) {
                    self.after_call(watcher, callbacks::op_changed(&b, op, uid, package.as_deref(), &device_id));
                }
            }
            Effect::OpRunningChanged { op, uid, package, attribution_tag, active } => {
                // clone out of the lock: an observer may register another one, or call back into the service
                let obs: Vec<Arc<dyn ActiveOpsObserver>> = self.active_observers.lock().unwrap().clone();
                for o in obs {
                    o.op_active_changed(op, uid, &package, attribution_tag.as_deref(), active);
                }
            }
            Effect::OpActiveChanged { watcher, op, uid, package, attribution_tag, active, attribution_flags, attribution_chain_id } => {
                if let Some(b) = self.watcher_binder(watcher) {
                    self.after_call(
                        watcher,
                        callbacks::op_active_changed(&b, op, uid, &package, attribution_tag.as_deref(), 0, active, attribution_flags, attribution_chain_id),
                    );
                }
            }
            Effect::OpStarted { watcher, op, uid, package, attribution_tag, flags, mode, started_type, attribution_flags, attribution_chain_id } => {
                if let Some(b) = self.watcher_binder(watcher) {
                    self.after_call(
                        watcher,
                        callbacks::op_started(&b, op, uid, &package, attribution_tag.as_deref(), 0, flags, mode, started_type, attribution_flags, attribution_chain_id),
                    );
                }
            }
            Effect::OpNoted { watcher, op, uid, package, attribution_tag, flags, mode } => {
                if let Some(b) = self.watcher_binder(watcher) {
                    self.after_call(watcher, callbacks::op_noted(&b, op, uid, &package, attribution_tag.as_deref(), 0, flags, mode));
                }
            }
            Effect::AsyncNotedOp { watcher, op, uid, package: _, attribution_tag, message } => {
                if let Some(b) = self.watcher_binder(watcher) {
                    let a = rbabi_perm::AsyncNotedAppOp {
                        op_code: op,
                        noting_uid: uid,
                        attribution_tag,
                        message,
                        time: self.clock_now_ms() as i64,
                    };
                    self.after_call(watcher, callbacks::async_op_noted(&b, &a));
                }
            }
        }
    }

    // ---- persistence ---------------------------------------------------------------------------------------------

    /// Restores the state saved by an earlier run. Call before the first package is added.
    pub fn load(&self) -> Result<(), String> {
        let store = self.store.lock().unwrap();
        self.rb.lock().unwrap().load(&**store)
    }

    /// Saves now.
    pub fn flush(&self) {
        let mut store = self.store.lock().unwrap();
        let rb = self.rb.lock().unwrap();
        rb.save(&mut **store);
    }

    fn save_soon(&self) {
        match &self.scheduler {
            None => self.flush(),
            Some(s) => {
                if !self.save_scheduled.swap(true, Ordering::AcqRel) {
                    let me = self.me.clone();
                    s.schedule(
                        SAVE_DELAY_MS,
                        Box::new(move || {
                            if let Some(svc) = me.upgrade() {
                                svc.save_scheduled.store(false, Ordering::Release);
                                svc.flush();
                            }
                        }),
                    );
                }
            }
        }
    }

    // ---- timers ---------------------------------------------------------------------------------------------------

    /// Advances the timers: commits settled uid states and runs the one-time permission timers. The scheduler calls this;
    /// without one, call it whenever the clock moved.
    pub fn tick(&self) {
        let changes = self.host.poll_uid_states();
        let had_changes = !changes.is_empty();
        // a tick that changed nothing must not rewrite the state files every second: only effects (a revoke, a kill)
        // or uid-state commits make it a mutation
        let (_, produced) = self.run_ex(|rb| {
            Self::apply_uid_changes(rb, changes);
            rb.tick();
        });
        if produced || had_changes {
            self.save_soon();
        }
        self.rearm_tick();
    }

    fn apply_uid_changes(rb: &mut Rbperm, changes: Vec<UidStateChange>) {
        for c in changes {
            if c.process_death {
                rb.uid_process_death(c.uid);
            } else {
                rb.uid_state_changed(c.uid, c.foreground_changed);
            }
        }
    }

    /// A one-time session asked for this killed delay (see [`UidStateEvents::uid_process_death`]).
    pub(crate) fn note_killed_delay(&self, delay_ms: u64) {
        self.max_killed_delay_ms.fetch_max(delay_ms.min(24 * 60 * 60 * 1000), Ordering::AcqRel);
    }

    /// Makes sure a tick happens within `delay_ms` (and then every second while `until_ms` of the elapsed clock is ahead).
    pub(crate) fn arm_tick(&self, delay_ms: u64, until_elapsed_ms: u64) {
        self.tick_until_ms.fetch_max(until_elapsed_ms, Ordering::AcqRel);
        self.schedule_tick(delay_ms);
    }

    fn schedule_tick(&self, delay_ms: u64) {
        let Some(s) = &self.scheduler else { return };
        if self.tick_armed.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = self.me.clone();
        s.schedule(
            delay_ms,
            Box::new(move || {
                if let Some(svc) = me.upgrade() {
                    svc.tick_armed.store(false, Ordering::Release);
                    svc.tick();
                }
            }),
        );
    }

    fn rearm_tick(&self) {
        let now = self.host.clock().elapsed_ms();
        let mut delay = None;
        if now < self.tick_until_ms.load(Ordering::Acquire) {
            delay = Some(1000);
        }
        if let Some(d) = self.host.next_uid_deadline_in() {
            delay = Some(delay.map_or(d, |x: u64| x.min(d)).max(1));
        }
        if let Some(d) = delay {
            self.schedule_tick(d);
        }
    }

    // ---- the shell's side of permission prompts ------------------------------------------------------------------------

    /// `Activity.requestPermissions` as far as the permission service is concerned: decides which permissions need a
    /// prompt and queues it to the [`PermissionPrompt`]. Returns the request id (`None`: nothing to ask).
    pub fn request_permissions(&self, caller: Caller, package: &str, permissions: &[String]) -> Result<Option<u64>, PermError> {
        self.with_rbperm(|rb| rb.perms.request_permissions(caller, package, permissions)).map(|o| o.map(|(id, _)| id))
    }

    /// The user's answer; returns `(permission, granted)` in request order (what the app gets in
    /// `onRequestPermissionsResult`).
    pub fn permission_request_result(&self, request_id: u64, decisions: &[(String, PermissionDecision)]) -> Vec<(String, bool)> {
        self.with_rbperm(|rb| rb.permission_request_result(request_id, decisions))
    }

    /// The prompt was dismissed: nothing changes, the result is whatever is granted now.
    pub fn cancel_permission_request(&self, request_id: u64) -> Vec<(String, bool)> {
        self.with_rbperm(|rb| rb.perms.cancel_permission_request(request_id))
    }

    // ---- watchers ---------------------------------------------------------------------------------------------------

    pub(crate) fn watcher_register(&self, b: &SpIBinder, kind: WatcherKind, param: &str) -> WatcherId {
        let (id, new) = self.reg.lock().unwrap().watcher_register(b, kind, param);
        if new {
            self.link_death(b, Target::Watcher(id));
        }
        id
    }

    /// Drops one registration of a callback binder; returns its id if it was registered.
    pub(crate) fn watcher_unregister(&self, b: &SpIBinder, kind: WatcherKind, param: &str) -> Option<WatcherId> {
        let r = self.reg.lock().unwrap().watcher_unregister(b, kind, param);
        let (id, last) = r?;
        if let Some((binder, Some(cookie))) = last {
            let _ = binder.unlink_to_death(cookie);
        }
        Some(id)
    }

    /// Number of callback binders currently registered (tests, dumps).
    pub fn watcher_count(&self) -> usize {
        self.reg.lock().unwrap().watcher_count()
    }

    fn link_death(&self, b: &SpIBinder, target: Target) {
        let SpIBinder::Remote(_) = b else { return };
        let rec = Arc::new(Dead { svc: self.me.clone(), target });
        let tgt = match &rec.target {
            Target::Watcher(w) => Target::Watcher(*w),
            Target::Token(t) => Target::Token(*t),
        };
        match b.link_to_death(rec) {
            Ok(cookie) => match tgt {
                Target::Watcher(id) => self.reg.lock().unwrap().watcher_set_cookie(id, cookie),
                Target::Token(id) => self.reg.lock().unwrap().token_set_linked(id, b.clone(), cookie),
            },
            Err(INVALID_OPERATION) => {}
            Err(_) => match tgt {
                // already dead
                Target::Watcher(id) => self.watcher_died(id),
                Target::Token(id) => self.token_died(id),
            },
        }
    }

    /// A callback binder's process died: drop everything it had registered.
    pub(crate) fn watcher_died(&self, id: WatcherId) {
        if self.reg.lock().unwrap().watcher_remove(id).is_none() {
            return;
        }
        self.with_rbperm(|rb| {
            rb.perms.watcher_died(id);
            rb.appops.watcher_died(id);
        });
    }

    // ---- tokens ------------------------------------------------------------------------------------------------------

    /// The id of a token binder (client id of started ops, restriction token, attribution source token); a proxy is also
    /// linked to death so what it started is finished when its process dies (`ClientState.binderDied`,
    /// `RegisteredAttribution`).
    pub(crate) fn token_id(&self, b: &SpIBinder) -> u64 {
        let (id, needs_link) = {
            let mut reg = self.reg.lock().unwrap();
            let (id, _new) = reg.token_id(b);
            (id, reg.token_needs_link(id))
        };
        if needs_link && matches!(b, SpIBinder::Remote(_)) {
            self.link_death(b, Target::Token(id));
        }
        id
    }

    /// The id of a token binder without linking to death (a source of an attribution chain that is only read).
    pub(crate) fn token_id_quiet(&self, b: &SpIBinder) -> u64 {
        self.reg.lock().unwrap().token_id(b).0
    }

    pub(crate) fn client_id(&self, b: &SpIBinder) -> ClientId {
        ClientId(self.token_id(b))
    }

    /// A token holder died: finish what it started, drop its restrictions and the attribution sources registered for it.
    pub(crate) fn token_died(&self, id: u64) {
        if !self.reg.lock().unwrap().token_remove(id) {
            return;
        }
        self.with_rbperm(|rb| {
            rb.permission_checker_token_died(id);
            rb.appops.client_died(&rb.perms, ClientId(id));
            rb.perms.unregister_attribution_source(id);
        });
    }

    /// Drops registered attribution sources whose token object is gone (Android: `WeakHashMap`).
    pub(crate) fn prune_attribution_sources(&self) {
        let gone = self.reg.lock().unwrap().prune();
        if !gone.is_empty() {
            self.with_rbperm(|rb| {
                for id in gone {
                    rb.perms.unregister_attribution_source(id);
                }
            });
        }
    }

    // ---- attribution sources: wire <-> core ---------------------------------------------------------------------------

    /// `AttributionSourceState` -> the core's chain. Token binders become token ids (see [`Self::token_id_quiet`]).
    pub(crate) fn core_source(&self, st: &AttributionSourceState) -> rbperm::AttributionSource {
        rbperm::AttributionSource {
            uid: st.uid,
            pid: st.pid,
            package_name: st.package_name.clone(),
            attribution_tag: st.attribution_tag.clone(),
            token: st.token.as_ref().map(|b| self.token_id_quiet(b)),
            renounced_permissions: st.renounced_permissions.iter().flatten().flatten().cloned().collect(),
            device_id: st.device_id,
            next: st.next_source().map(|n| Box::new(self.core_source(n))),
        }
    }

    /// Links the death recipient for the tokens of a started data delivery (the first element of the chain), so a dead
    /// client does not leave ops running.
    pub(crate) fn link_chain_tokens(&self, st: &AttributionSourceState) {
        let mut cur = Some(st);
        while let Some(s) = cur {
            if let Some(t) = &s.token {
                let _ = self.token_id(t);
            }
            cur = s.next_source();
        }
    }
}

// ---- inputs from the rest of the system ----------------------------------------------------------------------------

impl UidStateEvents for PermService {
    fn uid_proc_state_changed(&self, uid: i32, proc_state: i32, capability: u32) {
        let changes = self.host.update_uid_proc_state(uid, proc_state, capability);
        let alive = proc_state != procstate::NONEXISTENT;
        self.with_rbperm(|rb| {
            if alive {
                rb.perms.one_time_uid_started(uid);
            }
            Self::apply_uid_changes(rb, changes);
        });
        self.rearm_tick();
    }

    fn uid_process_death(&self, uid: i32) {
        // the tracker forgets the uid; the core is told directly (the tracker's own death report only fires when the
        // uid had a committed state)
        let _ = self.host.update_uid_proc_state(uid, procstate::NONEXISTENT, 0);
        self.with_rbperm(|rb| rb.uid_process_death(uid));
        // a one-time session with a revoke-after-killed delay needs the timer for that long
        let delay = self.max_killed_delay_ms.load(Ordering::Acquire);
        if delay > 0 {
            let now = self.host.clock().elapsed_ms();
            self.arm_tick(delay.min(1000), now.saturating_add(delay));
        }
    }

    fn app_widget_visibility_changed(&self, uid: i32, visible: bool) {
        let changes = self.host.update_app_widget_visibility(uid, visible);
        self.with_rbperm(|rb| Self::apply_uid_changes(rb, changes));
    }

    fn set_pending_top_uid(&self, uid: i32, pending_top: bool) {
        self.host.set_pending_top(uid, pending_top);
        self.with_rbperm(|rb| rb.uid_state_changed(uid, true));
    }

    fn set_temp_allowlisted_for_fgs_while_in_use(&self, uid: i32, allowed: bool) {
        self.host.set_temp_allowlisted(uid, allowed);
        self.with_rbperm(|rb| rb.uid_state_changed(uid, true));
    }
}

impl PackageEvents for PermService {
    fn user_added(&self, user_id: i32) {
        self.with_rbperm(|rb| rb.add_user(user_id));
    }
    fn user_removed(&self, user_id: i32) {
        self.with_rbperm(|rb| rb.remove_user(user_id));
    }
    fn package_added(&self, pkg: PackageState) {
        self.with_rbperm(|rb| rb.add_package(pkg));
    }
    fn package_installed(&self, package: &str, user_id: i32, params: &InstalledParams) {
        self.with_rbperm(|rb| rb.package_installed(package, user_id, params));
    }
    fn package_removed(&self, package: &str) {
        self.with_rbperm(|rb| rb.remove_package(package));
    }
    fn package_uninstalled_for_user(&self, package: &str, user_id: i32) {
        self.with_rbperm(|rb| rb.uninstall_package_for_user(package, user_id));
    }
    fn set_known_packages(&self, kind: KnownPackage, packages: &[String]) {
        let names: Vec<&str> = packages.iter().map(String::as_str).collect();
        self.with_rbperm(|rb| rb.perms.set_known_packages(kind, &names));
    }
    fn set_installer_of_record(&self, package: &str, installer: &str) {
        self.with_rbperm(|rb| rb.perms.set_installer_of_record(package, installer));
    }
    fn on_system_ready(&self) {
        let _ = self.with_rbperm(|rb| rb.perms.on_system_ready());
    }
}

/// The token object `registerAttributionSource` hands out (`new Binder()`): identity only.
pub(crate) struct TokenBinder;
impl Remotable for TokenBinder {
    fn descriptor(&self) -> String {
        String::new()
    }
    fn on_transact(&self, _code: u32, _data: &mut rbbinder::Parcel, _reply: &mut rbbinder::Parcel, _flags: u32) -> StatusT {
        rbbinder::status::UNKNOWN_TRANSACTION
    }
}

/// Maps the core's errors to the exceptions Java would throw.
pub(crate) fn perm_status(e: PermError) -> Status {
    match e {
        PermError::Security(m) => Status::security(m),
        PermError::IllegalArgument(m) => Status::illegal_argument(m),
        PermError::NullPointer(m) => Status::null_pointer(m),
        PermError::IllegalState(m) => Status::illegal_state(m),
    }
}

pub(crate) fn appops_status(e: rbperm::AppOpsError) -> Status {
    perm_status(e.into())
}
