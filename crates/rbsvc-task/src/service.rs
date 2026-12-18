//! `TaskService`: the shared state and the machinery of the activity-task service.
//!
//! * [`TaskService::with_state`] is the only way to touch the core: it takes the state lock, ticks the clock,
//!   runs the closure, moves the effects the core produced into an ordered queue **while still holding the
//!   lock** and, once the lock is released, drains the queue ("pump"). Effects are therefore performed in the
//!   order the core produced them, never under the lock, and a call made from inside an effect (a fake
//!   `ProcessStarter` that attaches synchronously, an in-process app that answers `activityResumed` from
//!   inside `scheduleTransaction`) is queued behind the running pump instead of deadlocking.
//! * `prepare` turns effects into [`Action`]s (it needs the state: tokens, intents, infos);
//!   `execute` performs them (binder calls, host callbacks).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use rbabi_app::{ActivityInfo as WireInfo, Configuration as WireConfig, MergedConfiguration};
use rbabi_base::Rect;
use rbabi_intent::{Bundle, BinderRef, ComponentName as WireComponent, Intent as WireIntent, PersistableBundle};
use rbabi_lifecycle::*;
use rbabi_window::relayout::ActivityWindowInfo;
use rbbinder::status::*;
use std::result::Result;
use rbbinder::{DeathRecipient, Parcel, SpIBinder, Status, FLAG_ONEWAY};
use rbtask::{
    ActivityToken, AppThread, Caller, ComponentName as CoreComponent, Configuration as CoreConfig, Effect, FinalState,
    Pid, ReferrerIntent as CoreReferrerIntent, ResultInfo as CoreResultInfo, StartOptions, StartRequest, StateHandle,
    TaskError, TaskId, TaskManager, TaskManagerConfig, Uid,
};

use crate::binders::{local_key, PlainBinder};
use crate::convert::*;
use crate::directory::ProcessDirectory;
use crate::hosts::*;

/// `UserHandle` constants.
pub const USER_ALL: i32 = -1;
pub const USER_CURRENT: i32 = -2;
pub const USER_CURRENT_OR_SELF: i32 = -3;

/// `ActivityManager.PROCESS_STATE_TOP`.
const DEFAULT_PROC_STATE_TOP: i32 = PROCESS_STATE_TOP;

/// An activity finished (what the observer of [`TaskService::set_result_observer`] sees).
#[derive(Clone, Debug)]
pub struct ActivityResult {
    pub component: rbtask::ComponentName,
    /// The intent the activity was started with.
    pub launch: Option<rbabi_intent::Intent>,
    pub result_code: i32,
    /// The result intent it set.
    pub data: Option<rbabi_intent::Intent>,
}

/// Configuration of the service.
#[derive(Clone)]
pub struct TaskServiceConfig {
    pub core: TaskManagerConfig,
    /// `procState` of `ResumeActivityItem` / `LaunchActivityItem` (`PROCESS_STATE_TOP` = 2).
    pub proc_state_top: i32,
    /// `LaunchActivityItem.deviceId` (`Context.DEVICE_ID_DEFAULT` = 0).
    pub device_id: i32,
    /// Sweep the intent side table when it holds more entries than this.
    pub intent_gc_threshold: usize,
}

impl Default for TaskServiceConfig {
    fn default() -> Self {
        TaskServiceConfig {
            core: TaskManagerConfig::default(),
            proc_state_top: DEFAULT_PROC_STATE_TOP,
            device_id: 0,
            intent_gc_threshold: 512,
        }
    }
}

/// `rbtask`'s `Policy` backed by a [`PermissionChecker`].
struct CheckerPolicy(Arc<dyn PermissionChecker>);
impl rbtask::Policy for CheckerPolicy {
    fn check_permission(&self, permission: &str, pid: Pid, uid: Uid) -> bool {
        self.0.check_permission(permission, pid, uid)
    }
    fn check_pip_app_op(&self, uid: Uid, package: &str) -> bool {
        self.0.check_pip_app_op(uid, package)
    }
}

/// The core, movable between threads.
///
/// `TaskManager` is not `Send` only because its `Policy` trait object has no `Send` bound; the only policy
/// this service ever installs is [`CheckerPolicy`] (an `Arc` of a `Send + Sync` trait object), and the rest of
/// the core is plain data. (Wanted upstream: `trait Policy: Send`; see the report.)
pub(crate) struct SendCore(pub TaskManager);
// SAFETY: see above; the core is only ever used under the state mutex.
unsafe impl Send for SendCore {}

/// Per-record binders of a launch (`ActivityRecord.assistToken`, `shareableActivityToken`,
/// `initialCallerInfoAccessToken`).
#[derive(Clone)]
pub(crate) struct RecordBinders {
    pub assist: SpIBinder,
    pub shareable: SpIBinder,
    pub initial_caller: SpIBinder,
}

#[derive(Clone, Default)]
pub(crate) struct SavedState {
    pub bundle: Option<Bundle>,
    pub persistent: Option<PersistableBundle>,
}

/// Everything next to the core that the wire needs.
pub(crate) struct Extras {
    /// token binder identity -> activity.
    pub tokens: HashMap<u64, ActivityToken>,
    pub token_binders: HashMap<ActivityToken, SpIBinder>,
    pub record_binders: HashMap<ActivityToken, RecordBinders>,
    pub intents: IntentTable,
    pub infos: HashMap<CoreComponent, Arc<WireInfo>>,
    pub saved: HashMap<StateHandle, SavedState>,
    pub saved_by_token: HashMap<ActivityToken, StateHandle>,
    pub next_state: u64,
    pub back_callbacks: HashMap<ActivityToken, SpIBinder>,
    pub task_desc: HashMap<TaskId, TaskDescription>,
    pub wct: HashMap<TaskId, SpIBinder>,
    pub task_cfg: HashMap<TaskId, CoreConfig>,
    pub default_cfg: CoreConfig,
    pub config_seq: i32,
    /// Icons and `PendingIntent`s of the picture-in-picture `RemoteAction`s (the core carries handles).
    pub pip: crate::pip::PipAssets,
}

pub(crate) struct State {
    pub core: SendCore,
    pub x: Extras,
}

/// One thing to do after the state lock is released.
pub(crate) enum Action {
    Send { app: AppThread, thread: SpIBinder, tx: ClientTransaction },
    StartProcess(ProcessStartRequest),
    Wm(WmCall),
    Shell(ShellCall),
    Listeners(ListenerCall),
    RequestFinish(SpIBinder),
}

pub(crate) enum WmCall {
    Added { token: SpIBinder, id: ActivityToken, task: TaskId, component: WireComponent },
    Starting { token: SpIBinder, id: ActivityToken, task: TaskId, component: WireComponent, new_task: bool, process_running: bool },
    Removed { token: SpIBinder, id: ActivityToken, task: TaskId },
    Moved { token: SpIBinder, id: ActivityToken, from: TaskId, to: TaskId },
    Visibility { token: SpIBinder, id: ActivityToken, visible: bool },
}

pub(crate) enum ShellCall {
    /// `ShellTasks::pip_changed`
    Pip(TaskId, Option<Box<PipWindow>>),
    Created { task: TaskId, real_activity: Option<WireComponent>, affinity: Option<String>, resizeable: bool, user_id: i32 },
    Removed(TaskId),
    ToFront(TaskId),
    ToBack(TaskId),
    Changed(TaskId),
    Recents,
}

pub(crate) enum ListenerCall {
    ActivityPinned { package: String, user_id: i32, task: TaskId },
    ActivityUnpinned,
    TaskCreated { task: TaskId, component: Option<WireComponent> },
    TaskRemoved(TaskId),
    MovedToFront(Box<RunningTaskInfo>),
    MovedToBack(Box<RunningTaskInfo>),
    StackChanged,
    RecentsUpdated,
    RequestedOrientation { task: TaskId, orientation: i32 },
    DescriptionChanged(Box<RunningTaskInfo>),
}

pub(crate) struct Inner {
    pub state: Mutex<State>,
    pub queue: Mutex<VecDeque<Effect>>,
    pub pumping: AtomicBool,
    pub hosts: Hosts,
    pub cfg: TaskServiceConfig,
    pub directory: ProcessDirectory,
    pub listeners: Mutex<Vec<SpIBinder>>,
    pub controller: Mutex<Option<SpIBinder>>,
    pub atm: Mutex<Option<SpIBinder>>,
    pub intent_senders: Mutex<Option<Arc<dyn crate::atm::IntentSenderResolver>>>,
    pub assist_sink: Mutex<Option<Arc<dyn crate::atm::AssistReportSink>>>,
    /// activities that are not started as Android activities (`StartHook`)
    pub start_hook: Mutex<Option<Arc<dyn StartHook>>>,
    pub uri_grant_hook: Mutex<Option<Arc<dyn UriGrantHook>>>,
    pub shutdown: AtomicBool,
    pub timer: (Mutex<bool>, Condvar),
    /// Counters for tests and dumps.
    pub send_failures: std::sync::atomic::AtomicU64,
    pub transactions_sent: std::sync::atomic::AtomicU64,
}

/// An activity that is not an Android activity: the launch of a component of such a package (the Linux bridge, docs/core/desktop-bridges.md)
/// is handed over instead of creating an activity record and a process. `handle` returns the `START_*` result code, or `None` when the
/// component is not the hook's.
pub trait StartHook: Send + Sync {
    fn handle(&self, intent: &WireIntent, component: &CoreComponent, caller_uid: i32) -> Option<i32>;
}

/// `FLAG_GRANT_READ_URI_PERMISSION` / `FLAG_GRANT_WRITE_URI_PERMISSION` of an intent that starts an activity or is the result of one: the target gets access to
/// the content URIs the intent carries (`ActivityStarter` / `ActivityRecord.sendResult` -> `UriGrantsManagerInternal`). The system composition supplies the grants.
pub trait UriGrantHook: Send + Sync {
    /// `from_uid` hands `intent`'s URIs to `to_package` (user `user`). Never fails the start: a refused grant only means the target cannot read.
    fn grant(&self, intent: &WireIntent, from_uid: i32, to_package: &str, user: i32);
}

/// The handle every part of the system uses: binder entry points, the activity-manager adapter, the shell.
#[derive(Clone)]
pub struct TaskService {
    pub(crate) inner: Arc<Inner>,
}

struct AppDeath {
    svc: Weak<Inner>,
    app: AppThread,
    pid: Pid,
}

impl DeathRecipient for AppDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(inner) = self.svc.upgrade() {
            TaskService { inner }.handle_app_died(self.app, self.pid);
        }
    }
}

pub(crate) fn task_error(e: TaskError) -> Status {
    match e {
        TaskError::Security(m) => Status::security(m),
        TaskError::IllegalArgument(m) => Status::illegal_argument(m),
        TaskError::IllegalState(m) => Status::illegal_state(m),
    }
}

/// The arguments every `startActivity*` binder method boils down to.
pub struct StartArgs<'a> {
    pub caller_thread: Option<&'a SpIBinder>,
    pub calling_package: &'a str,
    pub intent: &'a WireIntent,
    pub resolved_type: Option<&'a str>,
    pub result_to: Option<&'a SpIBinder>,
    pub result_who: Option<&'a str>,
    pub request_code: i32,
    pub start_flags: i32,
    pub options: Option<&'a Bundle>,
    pub user_id: i32,
    /// `setInTask` (`AppTaskImpl.startActivity`): start inside this existing task.
    pub in_task: Option<TaskId>,
}

impl TaskService {
    /// The configuration of the default display's root (what a `DisplayAreaInfo` of the default display carries).
    pub fn default_wire_config(&self) -> WireConfig {
        self.with_state(|st| config_to_wire(&st.x.default_cfg, st.x.config_seq))
    }

    /// Creates the service. Nothing is registered anywhere yet: see [`crate::install`].
    pub fn new(cfg: TaskServiceConfig, hosts: Hosts) -> TaskService {
        let default_cfg = cfg.core.default_configuration.clone();
        let core = TaskManager::with_policy(cfg.core.clone(), Box::new(CheckerPolicy(hosts.permissions.clone())));
        let inner = Inner {
            state: Mutex::new(State {
                core: SendCore(core),
                x: Extras {
                    tokens: HashMap::new(),
                    token_binders: HashMap::new(),
                    record_binders: HashMap::new(),
                    intents: IntentTable::default(),
                    infos: HashMap::new(),
                    saved: HashMap::new(),
                    saved_by_token: HashMap::new(),
                    next_state: 0,
                    back_callbacks: HashMap::new(),
                    task_desc: HashMap::new(),
                    wct: HashMap::new(),
                    task_cfg: HashMap::new(),
                    default_cfg,
                    config_seq: 1,
                    pip: Default::default(),
                },
            }),
            queue: Mutex::new(VecDeque::new()),
            pumping: AtomicBool::new(false),
            hosts,
            cfg,
            directory: ProcessDirectory::new(),
            listeners: Mutex::new(Vec::new()),
            controller: Mutex::new(None),
            atm: Mutex::new(None),
            intent_senders: Mutex::new(None),
            assist_sink: Mutex::new(None),
            start_hook: Mutex::new(None),
            uri_grant_hook: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            timer: (Mutex::new(false), Condvar::new()),
            send_failures: Default::default(),
            transactions_sent: Default::default(),
        };
        rbabi_lifecycle::register_classes();
        TaskService { inner: Arc::new(inner) }
    }

    pub fn hosts(&self) -> &Hosts {
        &self.inner.hosts
    }

    pub fn directory(&self) -> &ProcessDirectory {
        &self.inner.directory
    }

    /// Number of `scheduleTransaction` calls made and how many failed.
    pub fn transaction_counts(&self) -> (u64, u64) {
        (
            self.inner.transactions_sent.load(Ordering::Relaxed),
            self.inner.send_failures.load(Ordering::Relaxed),
        )
    }

    // ------------------------------------------------------------------------------------------
    // state access and the effect pump
    // ------------------------------------------------------------------------------------------

    /// Runs `f` on the state with the clock ticked, queues the effects it produced and pumps them.
    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        self.with_state_wake(f, true)
    }

    /// [`with_state`](Self::with_state); `wake` says whether the timer thread is told to re-read the next deadline afterwards (the
    /// timer thread itself must not: it re-reads it anyway, and waking itself made it spin on the state lock for ever).
    fn with_state_wake<R>(&self, f: impl FnOnce(&mut State) -> R, wake: bool) -> R {
        let r = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = self.inner.hosts.clock.now_ms();
            st.core.0.tick(now);
            let r = f(&mut st);
            let effects = st.core.0.drain_effects();
            if !effects.is_empty() {
                self.inner.queue.lock().unwrap_or_else(|e| e.into_inner()).extend(effects);
            }
            r
        };
        self.pump();
        if wake {
            self.wake_timer();
        }
        r
    }

    /// Read-only access to the core (queries, dumps). Does not tick.
    pub fn with_core<R>(&self, f: impl FnOnce(&TaskManager) -> R) -> R {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&st.core.0)
    }

    /// Blocks until every queued effect has been performed (effects are performed by whichever thread is pumping,
    /// asynchronously with respect to the call that produced them: a binder call returns once the core accepted it).
    pub fn quiesce(&self) {
        loop {
            self.pump();
            let empty = self.inner.queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            if empty && !self.inner.pumping.load(Ordering::Acquire) {
                return;
            }
            std::thread::yield_now();
        }
    }

    fn pump(&self) {
        loop {
            if self.inner.pumping.swap(true, Ordering::Acquire) {
                return; // another thread (or an outer frame of this one) is draining: it will see our effects
            }
            loop {
                let batch = {
                    let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    let batch: Vec<Effect> = self.inner.queue.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
                    if batch.is_empty() {
                        break;
                    }
                    self.prepare(&mut st, batch)
                };
                self.execute(batch);
            }
            self.inner.pumping.store(false, Ordering::Release);
            // an effect may have been queued between the last drain and the store above
            if self.inner.queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return;
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // timer
    // ------------------------------------------------------------------------------------------

    fn wake_timer(&self) {
        let (m, cv) = &self.inner.timer;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// Advances the core's clock (fires due timeouts) and performs the resulting effects.
    pub fn tick(&self) {
        self.with_state(|_| {});
    }

    /// `tick` for the timer thread: does not wake the timer (it would find its own wake-up flag set, skip its wait and tick again at
    /// once: a busy loop that took the state lock continuously, starved every binder thread and showed up as "am launch never
    /// returns" / apps stuck in Initializing, docs/SYSTEM.md F35).
    fn tick_from_timer(&self) {
        self.with_state_wake(|_| {}, false);
    }

    /// Starts a background thread that calls [`tick`](Self::tick) when the core's next deadline is due. It
    /// stops by itself when the service is dropped.
    pub fn spawn_timer(&self) -> std::thread::JoinHandle<()> {
        let weak = Arc::downgrade(&self.inner);
        std::thread::Builder::new()
            .name("rbtask-timer".into())
            .spawn(move || loop {
                let wait_ms = {
                    let Some(inner) = weak.upgrade() else { return };
                    if inner.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    let svc = TaskService { inner };
                    svc.tick_from_timer();
                    let now = svc.inner.hosts.clock.now_ms();
                    let next = svc.with_core(|c| c.next_deadline());
                    next.map(|d| d.saturating_sub(now).clamp(1, 1000)).unwrap_or(1000)
                };
                let Some(inner) = weak.upgrade() else { return };
                let (m, cv) = &inner.timer;
                let g = m.lock().unwrap_or_else(|e| e.into_inner());
                let mut g = if *g { g } else { cv.wait_timeout(g, Duration::from_millis(wait_ms)).unwrap_or_else(|e| e.into_inner()).0 };
                *g = false;
            })
            .expect("timer thread")
    }

    // ------------------------------------------------------------------------------------------
    // tokens
    // ------------------------------------------------------------------------------------------

    /// The binder of an activity token (created on first use).
    pub(crate) fn token_binder_in(st: &mut State, id: ActivityToken) -> SpIBinder {
        if let Some(b) = st.x.token_binders.get(&id) {
            return b.clone();
        }
        let b = PlainBinder::new_binder("android.os.Binder");
        if let Some(k) = local_key(&b) {
            st.x.tokens.insert(k, id);
        }
        st.x.token_binders.insert(id, b.clone());
        b
    }

    /// The binder token of an activity (what the window manager and the app know it by).
    pub fn token_binder(&self, id: ActivityToken) -> Option<SpIBinder> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).x.token_binders.get(&id).cloned()
    }

    /// The window of the activity drew its first frame: its enter animation (there is none: no transitions here) is over, tell
    /// the app (`ActivityRecord` -> `scheduleEnterAnimationComplete` -> `Activity.onEnterAnimationComplete`). The permission
    /// controller's dialog ignores every touch until it gets this (`GrantPermissionsActivity.mEnterAnimationCompleted`).
    pub fn enter_animation_complete(&self, id: ActivityToken) {
        let sent = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some((name, uid)) = st.core.0.activity_process(id) else { return };
            let Some(thread) = self.inner.directory.thread_of_process(&name, uid) else { return };
            (thread, Self::token_binder_in(&mut st, id))
        };
        let _ = rbabi_lifecycle::schedule_enter_animation_complete(&sent.0, &sent.1);
    }

    /// The `IApplicationThread` of the process an activity runs in (autofill asks the app for its view structure through it).
    pub fn activity_thread(&self, id: ActivityToken) -> Option<SpIBinder> {
        let (name, uid) = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).core.0.activity_process(id)?;
        self.inner.directory.thread_of_process(&name, uid)
    }

    /// Plugs the hook that takes over launches of components that are not Android activities.
    pub fn set_uri_grant_hook(&self, hook: Arc<dyn UriGrantHook>) {
        *self.inner.uri_grant_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Hands the URIs of `intent` to `to_package` when it asks for it (`FLAG_GRANT_READ/WRITE_URI_PERMISSION`). Outside the state lock: the grants ask the package manager.
    pub(crate) fn grant_uris(&self, intent: &WireIntent, from_uid: i32, to_package: &str, user: i32) {
        const GRANT_READ_WRITE: i32 = 0x1 | 0x2;
        if intent.flags & GRANT_READ_WRITE == 0 || to_package.is_empty() {
            return;
        }
        let hook = self.inner.uri_grant_hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            h.grant(intent, from_uid, to_package, user);
        }
    }

    pub fn set_start_hook(&self, hook: Arc<dyn StartHook>) {
        *self.inner.start_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    fn start_hook(&self, info: &Option<(Arc<WireInfo>, bool)>, intent: &WireIntent, caller_uid: i32) -> Option<i32> {
        let hook = self.inner.start_hook.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let (i, _) = info.as_ref()?;
        hook.handle(intent, &info_component(i), caller_uid)
    }

    /// Tells `f` whenever an activity finishes, with its launch intent and the result it set (the credential manager follows its
    /// provider's activity this way). `f` runs under the service lock: it must only queue. The intents are the wire ones the app
    /// sent (the core only carries handles).
    pub fn set_result_observer(&self, f: Arc<dyn Fn(&ActivityResult) + Send + Sync>) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let lookup = st.x.intents.lookup();
        st.core.0.set_result_observer(Some(Arc::new(move |e: &rbtask::ActivityResultEvent| {
            f(&ActivityResult {
                component: e.component.clone(),
                launch: lookup.get(&e.intent).map(|i| (*i).clone()),
                result_code: e.result_code,
                data: e.data.as_ref().and_then(|d| lookup.get(d)).map(|i| (*i).clone()),
            })
        })));
    }

    /// Where `IActivityTaskManager.reportAssistContextExtras` goes (the autofill service).
    pub fn set_assist_sink(&self, sink: Arc<dyn crate::atm::AssistReportSink>) {
        *self.inner.assist_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// The activity a token binder stands for.
    pub fn activity_for_binder(&self, b: &SpIBinder) -> Option<ActivityToken> {
        let k = local_key(b)?;
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).x.tokens.get(&k).copied()
    }

    pub(crate) fn activity_in(st: &State, b: &SpIBinder) -> Option<ActivityToken> {
        st.x.tokens.get(&local_key(b)?).copied()
    }

    // ------------------------------------------------------------------------------------------
    // process inputs (the activity-manager adapter and the zygote side call these)
    // ------------------------------------------------------------------------------------------

    /// `IActivityManager.attachApplication` succeeded for `pid`: `thread` is the app's `IApplicationThread`.
    /// The activities waiting for the process are launched. Returns the id the core knows the process by.
    pub fn process_attached(&self, pid: Pid, uid: Uid, process_name: &str, thread: SpIBinder) -> AppThread {
        let (app, old) = self.inner.directory.register(pid, uid, process_name, thread.clone());
        if let Some(old) = old {
            if let Some(c) = old.death_cookie {
                let _ = old.thread.unlink_to_death(c);
            }
        }
        let death = Arc::new(AppDeath { svc: Arc::downgrade(&self.inner), app, pid });
        if let Ok(cookie) = thread.link_to_death(death) {
            self.inner.directory.set_death_cookie(app, cookie);
        }
        self.with_state(|st| st.core.0.process_attached(pid, process_name, uid, app));
        app
    }

    /// The process with `pid` died (`waitpid`, low-memory kill, binder death).
    pub fn process_died(&self, pid: Pid) {
        if let Some(r) = self.inner.directory.remove_pid(pid) {
            if let Some(c) = r.death_cookie {
                let _ = r.thread.unlink_to_death(c);
            }
        }
        self.with_state(|st| st.core.0.process_died(pid));
    }

    /// The crash handler finished the process (`ActivityManagerService.handleApplicationCrash`).
    pub fn app_crashed(&self, pid: Pid) {
        self.with_state(|st| st.core.0.app_crashed(pid));
        self.inner.directory.remove_pid(pid);
    }

    /// The fork for `process_name`/`uid` failed.
    pub fn process_start_failed(&self, process_name: &str, uid: Uid) {
        self.with_state(|st| st.core.0.process_start_failed(process_name, uid));
    }

    /// A death notification or a failed send: only acts if `app` is still the process registered for `pid`.
    pub(crate) fn handle_app_died(&self, app: AppThread, pid: Pid) {
        match self.inner.directory.by_pid(pid) {
            Some(r) if r.app == app => self.process_died(pid),
            _ => {}
        }
    }

    // ------------------------------------------------------------------------------------------
    // shell inputs
    // ------------------------------------------------------------------------------------------

    pub fn set_task_visible(&self, task: TaskId, visible: bool) -> bool {
        self.with_state(|st| st.core.0.set_task_visible(task, visible))
    }

    /// The task manager's real focused task (top-most visible task with a running activity): what the shell's idea of "the front window" is checked against.
    pub fn focused_task(&self) -> Option<TaskId> {
        self.with_state(|st| st.core.0.focused_task())
    }

    pub fn set_focused_task(&self, task: TaskId) -> bool {
        self.with_state(|st| st.core.0.set_focused_task(task))
    }

    pub fn set_task_order(&self, bottom_to_top: &[TaskId]) {
        self.with_state(|st| st.core.0.set_task_order(bottom_to_top));
    }

    pub fn move_task_to_back(&self, task: TaskId) -> bool {
        self.with_state(|st| st.core.0.move_task_to_back(task))
    }

    /// A window was resized / its windowing mode changed.
    pub fn set_task_configuration(&self, task: TaskId, config: CoreConfig) {
        self.with_state(|st| {
            st.x.task_cfg.insert(task, config.clone());
            st.core.0.set_task_configuration(task, config);
            // a pinned task keeps its windowing mode: the core's configuration is the one that counts
            if st.core.0.task_in_pip(task) {
                if let Some(c) = st.core.0.task_configuration(task) {
                    st.x.task_cfg.insert(task, c);
                }
            }
        });
    }

    /// The display's pixel size and density changed, with the new pixel bounds of the windows (`(task, bounds)`; every known task whose
    /// bounds are not listed keeps its pixels and takes the density): ONE configuration change per task, consistent (bounds, dp and density
    /// all new), as `DisplayContent.updateDisplayAndOrientation` + `resizeTask` would deliver. Tasks created later start with the display's.
    pub fn set_display_layout(&self, width_px: i32, height_px: i32, density_dpi: i32, windows: &[(TaskId, [i32; 4])]) {
        let d = density_dpi.max(1) as i64;
        let dp = |px: i64| (px * 160 / d) as i32;
        self.with_state(|st| {
            let mut c = st.x.default_cfg.clone();
            c.bounds = [0, 0, width_px, height_px];
            c.density_dpi = density_dpi.max(1);
            c.screen_width_dp = dp(width_px.max(1) as i64);
            c.screen_height_dp = dp(height_px.max(1) as i64);
            st.x.default_cfg = c.clone();
            st.x.config_seq += 1;
            st.core.0.set_new_task_configuration(c.clone());
            let mut tasks: Vec<TaskId> = st.x.task_cfg.keys().copied().collect();
            for (t, _) in windows {
                if !tasks.contains(t) {
                    tasks.push(*t);
                }
            }
            for t in tasks {
                let pinned = st.core.0.task_in_pip(t);
                let mut tc = if pinned { st.core.0.task_configuration(t) } else { None }.or_else(|| st.x.task_cfg.get(&t).cloned()).unwrap_or_else(|| c.clone());
                if let (false, Some((_, b))) = (pinned, windows.iter().find(|(w, _)| *w == t)) {
                    tc.bounds = *b;
                }
                tc.density_dpi = c.density_dpi;
                tc.locale = c.locale.clone();
                tc.night = c.night;
                tc.font_scale_pct = c.font_scale_pct;
                let (w, h) = ((tc.bounds[2] as i64 - tc.bounds[0] as i64).max(1), (tc.bounds[3] as i64 - tc.bounds[1] as i64).max(1));
                tc.screen_width_dp = dp(w);
                tc.screen_height_dp = dp(h);
                st.x.task_cfg.insert(t, tc.clone());
                st.core.0.set_task_configuration(t, tc);
            }
        });
    }

    /// The display turned or was resized under the fullscreen tasks (a phone: the shell rotates the picture, the window is the whole
    /// screen): the new display size in pixels, and every task whose bounds are still the old display's (the fullscreen ones) takes it.
    /// One configuration change per task (`screenWidthDp`, `screenHeightDp`, bounds, orientation); a no-op when nothing changes.
    pub fn set_display_follow(&self, width_px: i32, height_px: i32, density_dpi: i32) {
        let (old, windows) = self.with_state(|st| {
            let old = st.x.default_cfg.bounds;
            let ws: Vec<(TaskId, [i32; 4])> = st
                .core
                .0
                .task_z_order()
                .into_iter()
                .filter(|t| st.x.task_cfg.get(t).map(|c| c.bounds).unwrap_or(old) == old)
                .map(|t| (t, [0, 0, width_px, height_px]))
                .collect();
            (old, ws)
        });
        let same = old == [0, 0, width_px, height_px] && self.with_state(|st| st.x.default_cfg.density_dpi) == density_dpi.max(1);
        if !same {
            self.set_display_layout(width_px, height_px, density_dpi, &windows);
        }
    }

    /// Global configuration change (locale, night mode, font scale, density).
    pub fn set_default_configuration(&self, config: CoreConfig) {
        self.with_state(|st| {
            st.x.default_cfg = config.clone();
            st.x.config_seq += 1;
            st.core.0.set_default_configuration(config);
        });
    }

    pub fn remove_task(&self, task: TaskId) -> bool {
        self.with_state(|st| st.core.0.remove_task(task))
    }

    /// `AppTaskImpl.setExcludeFromRecents`: false for an unknown task.
    pub fn set_task_exclude_from_recents(&self, task: TaskId, exclude: bool) -> bool {
        self.with_state(|st| st.core.0.set_task_exclude_from_recents(task, exclude))
    }

    /// `AppTaskImpl.getTaskInfo`: `RecentTasks.createRecentTaskInfo(task, stripExtras=false, getTasksAllowed=true)` for a task that is
    /// attached or still in the recents (`MATCH_ATTACHED_TASK_OR_RECENT_TASKS`); `None` for an unknown one.
    pub fn recent_task_info(&self, task: TaskId) -> Option<RecentTaskInfo> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if !(st.core.0.task_attached(task) || st.core.0.task_in_recents(task)) {
            return None;
        }
        let mut ti = self.make_task_info(&mut st, task)?;
        if let Some(r) = st.core.0.get_recent_tasks(usize::MAX, rbtask::recent::WITH_EXCLUDED).into_iter().find(|r| r.task_id == task) {
            ti.is_running = r.running;
            ti.num_activities = r.num_activities as i32;
            ti.last_active_time = r.last_active_time as i64;
            ti.resize_mode = if r.resizeable { 2 } else { 0 };
            ti.is_resizeable = r.resizeable;
        }
        Some(RecentTaskInfo::new(ti))
    }

    pub fn move_task_to_front(&self, task: TaskId, flags: i32) -> bool {
        self.with_state(|st| st.core.0.move_task_to_front(task, flags))
    }

    /// Starts `intent` as the shell (uid 1000, what the launcher does): no caller activity, no result.
    pub fn start_activity_as_shell(&self, intent: &WireIntent, user_id: i32) -> Result<i32, Status> {
        let caller = Caller::system();
        self.start_resolved(caller, StartArgs {
            caller_thread: None,
            calling_package: "android",
            intent,
            resolved_type: None,
            result_to: None,
            result_who: None,
            request_code: -1,
            start_flags: 0,
            options: None,
            user_id,
            in_task: None,
        })
    }

    // ------------------------------------------------------------------------------------------
    // startActivity
    // ------------------------------------------------------------------------------------------

    /// `ActivityTaskManagerService.handleIncomingUser` for a single-user device.
    pub(crate) fn handle_incoming_user(&self, calling_uid: Uid, user_id: i32) -> Result<i32, Status> {
        let calling_user = calling_uid / rbtask::PER_USER_RANGE;
        match user_id {
            USER_CURRENT | USER_CURRENT_OR_SELF => Ok(0),
            u if u == calling_user || u == 0 => Ok(u),
            u => {
                if calling_uid == rbtask::SYSTEM_UID || calling_uid == rbtask::ROOT_UID {
                    Ok(u)
                } else {
                    Err(Status::security(format!(
                        "Permission Denial: Request to start activity for user {u} from uid {calling_uid} requires \
                         android.permission.INTERACT_ACROSS_USERS_FULL"
                    )))
                }
            }
        }
    }

    /// `assertPackageMatchesCallingUid`.
    pub(crate) fn check_calling_package(&self, uid: Uid, package: &str) -> Result<(), Status> {
        if package.is_empty() || uid < rbtask::FIRST_APPLICATION_UID {
            return Ok(());
        }
        match self.inner.hosts.resolver.packages_for_uid(uid) {
            Some(pkgs) if !pkgs.iter().any(|p| p == package) => {
                Err(Status::security(format!("Package {package} does not belong to {uid}")))
            }
            _ => Ok(()),
        }
    }

    /// The `Caller` of a binder `startActivity*`: identity from the binder transaction, validated against the
    /// calling app's `IApplicationThread` (`ActivityStarter.executeRequest`: an unknown caller thread is
    /// `START_PERMISSION_DENIED`).
    pub(crate) fn binder_caller(&self, thread: Option<&SpIBinder>, package: &str) -> Result<Result<Caller, i32>, Status> {
        let (pid, uid) = (rbbinder::calling_pid(), rbbinder::calling_uid() as Uid);
        self.check_calling_package(uid, package)?;
        if let Some(t) = thread {
            match self.inner.directory.by_thread(t) {
                Some(r) => return Ok(Ok(Caller::new(r.pid, r.uid, package))),
                None => return Ok(Err(rbtask::start::START_PERMISSION_DENIED)),
            }
        }
        Ok(Ok(Caller::new(pid, uid, package)))
    }

    /// Resolves the intent (the package manager's part of `ActivityStarter`), sets the component on a copy,
    /// and returns the wire info.
    pub(crate) fn resolve_for_start(
        &self,
        intent: &mut WireIntent,
        resolved_type: Option<&str>,
        user: i32,
    ) -> Option<(Arc<WireInfo>, bool)> {
        let r = &self.inner.hosts.resolver;
        let info = if let Some(c) = intent.component.clone() {
            r.get_activity_info(&c, 0, user)
        } else {
            let i = r.resolve_activity(intent, resolved_type, 0, user);
            if let Some(i) = &i {
                let c = info_component(i);
                intent.set_component(Some(comp_to_wire(&c)));
            }
            i
        };
        // the package manager is asked outside the state lock (it may call back into the system)
        info.map(|i| {
            let translucent = r.is_translucent(&i);
            (Arc::new(i), translucent)
        })
    }

    pub(crate) fn core_start_options(x: &mut Extras, o: Option<&Bundle>) -> StartOptions {
        let ao = ActivityOptions::from_bundle(o);
        StartOptions {
            avoid_move_to_front: ao.avoid_move_to_front,
            launch_task_id: (ao.launch_task_id > 0).then_some(ao.launch_task_id),
            // `ActivityOptions.makeLaunchIntoPip`
            launch_into_pip: ao.launch_into_pip_params.as_ref().filter(|p| p.is_launch_into_pip == Some(true)).map(|p| crate::pip::params_from_wire(x, p)),
            disallow_enter_pip_while_launching: ao.disallow_enter_picture_in_picture_while_launching,
        }
    }

    /// Builds the core request for a resolved start.
    fn build_request(&self, st: &mut State, caller: Caller, a: &StartArgs, user: i32, info: Option<(Arc<WireInfo>, bool)>, intent: &WireIntent) -> StartRequest {
        let core_intent = st.x.intents.to_core(intent);
        let core_info = info.as_ref().map(|(i, tr)| {
            st.x.infos.insert(info_component(i), i.clone());
            info_to_core(i, *tr)
        });
        let mut req = StartRequest {
            caller: caller.clone(),
            launch_source: if caller.uid == rbtask::SYSTEM_UID { rbtask::LaunchSource::Home } else { rbtask::LaunchSource::Application },
            intent: core_intent,
            info: core_info,
            result_to: a.result_to.and_then(|b| Self::activity_in(st, b)),
            result_who: a.result_who.map(String::from),
            request_code: a.request_code,
            start_flags: a.start_flags,
            options: Self::core_start_options(&mut st.x, a.options),
            in_task: a.in_task,
            user_id: user,
        };
        // a result target that is not one of our activities is no result target
        if req.result_to.is_none() {
            req.result_who = None;
            if req.request_code >= 0 {
                req.request_code = -1;
            }
        }
        req
    }

    /// Resolution + the core call for an already identified caller.
    pub(crate) fn start_resolved(&self, caller: Caller, a: StartArgs) -> Result<i32, Status> {
        let user = self.handle_incoming_user(caller.uid, a.user_id)?;
        let mut intent = a.intent.clone();
        let info = self.resolve_for_start(&mut intent, a.resolved_type, user);
        if let Some(code) = self.start_hook(&info, &intent, caller.uid) {
            return Ok(code);
        }
        // The package manager's "user action required" intents (`CONFIRM_INSTALL`, `CONFIRM_PRE_APPROVAL`, `CONFIRM_UNINSTALL`) name the placeholder package of the
        // package installer's UI (`rubisco.shell`): the SHELL shows that dialog, raised by the package manager itself when the request came in. An installer app
        // (F-Droid) still sends the intent it was handed; it must not fail: its `PendingIntent.send` turns every negative start result into a
        // `CanceledException` and the app reports the install as failed while the user is still looking at the dialog.
        if info.is_none() && is_shell_user_action(&intent) {
            return Ok(0);
        }
        if let Some((i, _)) = &info {
            self.grant_uris(&intent, caller.uid, &info_component(i).package, user);
        }
        let res = self.with_state(|st| {
            let req = self.build_request(st, caller, &a, user, info, &intent);
            st.core.0.start_activity(req)
        });
        res.map_err(task_error)
    }

    /// `startActivity`, `startActivityAsUser`, `startActivityWithConfig`, `startActivityAsCaller`: the shared body.
    pub fn start_activity_binder(&self, a: StartArgs) -> Result<i32, Status> {
        let caller = match self.binder_caller(a.caller_thread, a.calling_package)? {
            Ok(c) => c,
            Err(code) => return Ok(code),
        };
        self.start_resolved(caller, a)
    }

    /// `startActivities`.
    pub fn start_activities_binder(
        &self,
        caller_thread: Option<&SpIBinder>,
        calling_package: &str,
        intents: &[WireIntent],
        resolved_types: &[String],
        result_to: Option<&SpIBinder>,
        options: Option<&Bundle>,
        user_id: i32,
    ) -> Result<i32, Status> {
        if intents.is_empty() {
            return Err(Status::illegal_argument("intents are required"));
        }
        let caller = match self.binder_caller(caller_thread, calling_package)? {
            Ok(c) => c,
            Err(code) => return Ok(code),
        };
        let user = self.handle_incoming_user(caller.uid, user_id)?;
        for i in intents {
            // `ActivityStartController.startActivities`: no intent may carry file descriptors / be a bare
            // `FLAG_ACTIVITY_...` leak; the check we can do is the one on the fd flag.
            if i.flags & rbtask::flags::LAUNCHED_FROM_HISTORY as i32 != 0 && caller.uid >= rbtask::FIRST_APPLICATION_UID {
                return Err(Status::illegal_argument("startActivities: FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY is not allowed"));
            }
        }
        let res = {
            let mut resolved: Vec<(WireIntent, Option<(Arc<WireInfo>, bool)>)> = Vec::new();
            for (n, i) in intents.iter().enumerate() {
                let mut i = i.clone();
                let rt = resolved_types.get(n).map(|s| s.as_str()).filter(|s| !s.is_empty());
                let info = self.resolve_for_start(&mut i, rt, user);
                resolved.push((i, info));
            }
            self.with_state(|st| {
                let mut reqs = Vec::new();
                for (n, (i, info)) in resolved.into_iter().enumerate() {
                    let a = StartArgs {
                        caller_thread,
                        calling_package,
                        intent: &i,
                        resolved_type: None,
                        // resultTo is the caller activity of the first start; the others are started from the
                        // activity the previous one created in Android (not chainable here)
                        result_to: if n == 0 { result_to } else { None },
                        result_who: None,
                        request_code: -1,
                        start_flags: 0,
                        options: if n + 1 == intents.len() { options } else { None },
                        user_id: user,
                        in_task: None,
                    };
                    reqs.push(self.build_request(st, caller.clone(), &a, user, info, &i));
                }
                st.core.0.start_activities(reqs)
            })
        };
        res.map_err(task_error)
    }

    /// `startActivityFromRecents(taskId, options)`.
    pub fn start_activity_from_recents(&self, task: TaskId) -> Result<i32, Status> {
        self.with_state(|st| st.core.0.start_activity_from_recents(task)).map_err(task_error)
    }

    // ------------------------------------------------------------------------------------------
    // task info
    // ------------------------------------------------------------------------------------------

    /// The wire configuration of a task (its window), the default one for an unknown task.
    pub(crate) fn task_wire_config(x: &Extras, task: TaskId) -> WireConfig {
        let c = x.task_cfg.get(&task).unwrap_or(&x.default_cfg);
        config_to_wire(c, x.config_seq)
    }

    pub(crate) fn wct_binder(x: &mut Extras, task: TaskId) -> SpIBinder {
        x.wct
            .entry(task)
            .or_insert_with(|| PlainBinder::new_binder("android.window.IWindowContainerToken"))
            .clone()
    }

    /// `TaskInfo` for a task (`Task.fillTaskInfo`): the part both `RunningTaskInfo` and `RecentTaskInfo` share.
    pub(crate) fn make_task_info(&self, st: &mut State, task: TaskId) -> Option<TaskInfo> {
        let core = &st.core.0;
        if !core.task_exists(task) {
            return None;
        }
        let base_intent = core.task_base_intent(task);
        let real = core.task_real_activity(task);
        let top = core.top_activity(task).and_then(|a| core.activity_component(a));
        let n = core.task_activities(task).len() as i32;
        let visible = core.task_is_visible(task);
        let focused = core.focused_task() == Some(task);
        let attached = core.task_attached(task);
        let uid = real
            .as_ref()
            .and_then(|c| st.x.infos.get(c))
            .map(|i| i.component.application_info.uid)
            .unwrap_or(0);
        let top_info = top.as_ref().and_then(|c| st.x.infos.get(c)).map(|i| (**i).clone());
        let resizeable = top_info.as_ref().map(|i| i.resize_mode != 0).unwrap_or(true);
        let token = Self::wct_binder(&mut st.x, task);
        let mut ti = TaskInfo::new(task, BinderRef(token));
        ti.user_id = uid / rbtask::PER_USER_RANGE;
        ti.effective_uid = uid;
        ti.is_running = attached && n > 0;
        ti.base_intent = base_intent.as_ref().map(|i| st.x.intents.to_wire(i));
        ti.base_activity = real.as_ref().map(comp_to_wire);
        ti.real_activity = real.as_ref().map(comp_to_wire);
        ti.orig_activity = real.as_ref().map(comp_to_wire);
        ti.top_activity = top.as_ref().map(comp_to_wire);
        ti.num_activities = n;
        ti.last_active_time = 0;
        ti.task_description = st.x.task_desc.get(&task).cloned();
        ti.supports_multi_window = true;
        ti.resize_mode = if resizeable { 2 } else { 0 };
        ti.is_resizeable = resizeable;
        ti.configuration = Self::task_wire_config(&st.x, task);
        ti.configuration.window_configuration.activity_type = rbabi_lifecycle::ACTIVITY_TYPE_STANDARD;
        ti.top_activity_type = rbabi_lifecycle::ACTIVITY_TYPE_STANDARD;
        ti.top_activity_info = top_info;
        ti.launch_into_pip_host_task_id = -1;
        ti.last_parent_task_id_before_pip = core.pip_last_parent(task).unwrap_or(-1);
        ti.picture_in_picture_params = core.task_pip_params(task).map(|p| crate::pip::params_to_wire(&st.x, &p));
        ti.should_dock_big_overlays = core.top_activity(task).is_some_and(|a| core.activity_should_dock_big_overlays(a));
        if let Some(a) = core.top_activity(task) {
            if core.activity_pip_params(a).is_some_and(|p| p.is_launch_into_pip()) {
                ti.launch_into_pip_host_task_id = core.pip_last_parent(task).unwrap_or(-1);
            }
        }
        ti.min_width = -1;
        ti.min_height = -1;
        ti.parent_task_id = -1;
        ti.is_focused = focused;
        ti.is_visible = visible;
        ti.is_visible_requested = visible;
        Some(ti)
    }

    pub(crate) fn make_running_task_info(&self, st: &mut State, task: TaskId) -> Option<RunningTaskInfo> {
        let mut ti = self.make_task_info(st, task)?;
        if let Some(rt) = st.core.0.get_tasks(usize::MAX).into_iter().find(|r| r.task_id == task) {
            ti.last_active_time = rt.last_active_time as i64;
            ti.num_activities = rt.num_activities as i32;
            ti.is_visible = rt.visible;
            ti.is_focused = rt.focused;
        }
        Some(RunningTaskInfo::new(ti))
    }

    /// `getTasks(maxNum, ...)`: the running tasks, top of the z-order first.
    pub fn running_tasks(&self, max_num: usize, caller_uid: Uid) -> Vec<RunningTaskInfo> {
        // the permission service is asked outside the state lock
        let privileged = caller_uid < rbtask::FIRST_APPLICATION_UID
            || self.inner.hosts.permissions.check_permission("android.permission.REAL_GET_TASKS", 0, caller_uid);
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<TaskId> = st.core.0.get_tasks(max_num.max(1)).into_iter().map(|t| t.task_id).collect();
        let mut out = Vec::new();
        for id in ids {
            if let Some(r) = self.make_running_task_info(&mut st, id) {
                // `RunningTasks`: without REAL_GET_TASKS an app sees only its own tasks
                if privileged || r.task.effective_uid == caller_uid {
                    out.push(r);
                }
            }
        }
        out
    }

    /// `getRecentTasks(maxNum, flags, userId)`.
    pub fn recent_tasks(&self, max_num: usize, flags: i32, caller_uid: Uid) -> Vec<RecentTaskInfo> {
        let privileged = caller_uid < rbtask::FIRST_APPLICATION_UID
            || self.inner.hosts.permissions.check_permission("android.permission.GET_TASKS", 0, caller_uid)
            || self.inner.hosts.permissions.check_permission("android.permission.REAL_GET_TASKS", 0, caller_uid);
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let list = st.core.0.get_recent_tasks(max_num, flags);
        let mut out = Vec::new();
        for r in list {
            let Some(mut ti) = self.make_task_info(&mut st, r.task_id) else { continue };
            ti.is_running = r.running;
            ti.num_activities = r.num_activities as i32;
            ti.last_active_time = r.last_active_time as i64;
            ti.resize_mode = if r.resizeable { 2 } else { 0 };
            ti.is_resizeable = r.resizeable;
            if privileged || ti.effective_uid == caller_uid {
                out.push(RecentTaskInfo::new(ti));
            }
        }
        out
    }

    // ------------------------------------------------------------------------------------------
    // effects -> actions
    // ------------------------------------------------------------------------------------------

    fn wire_info_for(&self, st: &mut State, component: &CoreComponent) -> Option<Arc<WireInfo>> {
        if let Some(i) = st.x.infos.get(component) {
            return Some(i.clone());
        }
        let i = self.inner.hosts.resolver.get_activity_info(&comp_to_wire(component), 0, 0)?;
        let i = Arc::new(i);
        st.x.infos.insert(component.clone(), i.clone());
        Some(i)
    }

    fn results_to_wire(st: &State, v: &[CoreResultInfo]) -> Option<Vec<ResultInfo>> {
        if v.is_empty() {
            return None;
        }
        Some(
            v.iter()
                .map(|r| ResultInfo {
                    result_who: r.result_who.clone(),
                    request_code: r.request_code,
                    result_code: r.result_code,
                    data: r.data.as_ref().map(|i| st.x.intents.to_wire(i)),
                    caller_token: None,
                })
                .collect(),
        )
    }

    fn referrer_intents_to_wire(st: &State, v: &[CoreReferrerIntent]) -> Option<Vec<ReferrerIntent>> {
        if v.is_empty() {
            return None;
        }
        Some(
            v.iter()
                .map(|r| ReferrerIntent { intent: st.x.intents.to_wire(&r.intent), referrer: r.referrer.clone(), caller_token: None })
                .collect(),
        )
    }

    fn awi_for(st: &State, task: Option<TaskId>) -> ActivityWindowInfo {
        let c = task.and_then(|t| st.x.task_cfg.get(&t)).unwrap_or(&st.x.default_cfg);
        let [l, t, r, b] = c.bounds;
        let rect = Rect::new(l, t, r, b);
        ActivityWindowInfo { is_embedded: false, task_bounds: rect, task_fragment_bounds: rect }
    }

    fn final_state_item(&self, token: BinderRef, then: &FinalState) -> ClientTransactionItem {
        match then {
            FinalState::Resume { is_forward, send_compat_fake_focus } => ClientTransactionItem::ResumeActivity(ResumeActivityItem {
                activity_token: token,
                proc_state: PROCESS_STATE_UNKNOWN,
                is_forward: *is_forward,
                should_send_compat_fake_focus: *send_compat_fake_focus,
            }),
            // `PauseActivityItem(token)`: dontReport = true
            FinalState::Pause => ClientTransactionItem::PauseActivity(PauseActivityItem {
                activity_token: token,
                finished: false,
                user_leaving: false,
                dont_report: true,
                auto_entering_pip: false,
            }),
            FinalState::Stop => ClientTransactionItem::StopActivity(StopActivityItem { activity_token: token }),
        }
    }

    pub(crate) fn prepare(&self, st: &mut State, batch: Vec<Effect>) -> Vec<Action> {
        let mut actions: Vec<Action> = Vec::new();
        // per-app pending transaction, in order of first appearance (`ClientLifecycleManager` pending map)
        let mut pending: Vec<(AppThread, SpIBinder, ClientTransaction)> = Vec::new();

        macro_rules! flush {
            () => {
                for (app, thread, tx) in pending.drain(..) {
                    actions.push(Action::Send { app, thread, tx });
                }
            };
        }
        macro_rules! push_item {
            ($app:expr, $item:expr) => {{
                let app: AppThread = $app;
                let item: ClientTransactionItem = $item;
                match pending.iter_mut().find(|(a, _, _)| *a == app) {
                    Some((_, _, tx)) => {
                        tx.add(item);
                    }
                    None => {
                        if let Some(thread) = self.inner.directory.thread(app) {
                            let mut tx = ClientTransaction::new();
                            tx.add(item);
                            pending.push((app, thread, tx));
                        }
                    }
                }
            }};
        }

        for e in batch {
            match e {
                Effect::StartProcess { process_name, uid, package, for_activity, is_top } => {
                    flush!();
                    let comp = st.core.0.activity_component(for_activity);
                    let application_info = comp
                        .as_ref()
                        .and_then(|c| self.wire_info_for(st, c))
                        .map(|i| i.component.application_info.clone());
                    actions.push(Action::StartProcess(ProcessStartRequest {
                        process_name,
                        uid,
                        package,
                        for_activity: Some(for_activity),
                        is_top,
                        application_info,
                    }));
                }
                Effect::Launch(l) => {
                    // `LaunchActivityItem` + lifecycle item, dispatched immediately and alone
                    flush!();
                    let Some(thread) = self.inner.directory.thread(l.app) else { continue };
                    let Some(info) = self.wire_info_for(st, &l.info.component) else {
                        // The package vanished between start and launch: nothing sensible to send.
                        continue;
                    };
                    let token = Self::token_binder_in(st, l.token);
                    let rb = st
                        .x
                        .record_binders
                        .entry(l.token)
                        .or_insert_with(|| RecordBinders {
                            assist: PlainBinder::new_binder("android.os.Binder"),
                            shareable: PlainBinder::new_binder("android.os.Binder"),
                            initial_caller: PlainBinder::new_binder("android.os.Binder"),
                        })
                        .clone();
                    let saved = l.saved_state.and_then(|h| st.x.saved.get(&h).cloned());
                    let intent = st.x.intents.to_wire(&l.intent);
                    let cur = config_to_wire(&st.x.default_cfg, st.x.config_seq);
                    let over = config_to_wire(&l.config, st.x.config_seq);
                    let controller = if l.include_client_controller {
                        self.inner.controller.lock().unwrap_or_else(|e| e.into_inner()).clone().map(BinderRef)
                    } else {
                        None
                    };
                    let task = Some(l.task);
                    let launch = LaunchActivityItem {
                        activity_token: BinderRef(token.clone()),
                        ident: l.token.0 as i32,
                        cur_config: cur,
                        override_config: over,
                        device_id: self.inner.cfg.device_id,
                        referrer: l.referrer.clone(),
                        voice_interactor: None,
                        proc_state: self.inner.cfg.proc_state_top,
                        state: saved.as_ref().and_then(|s| s.bundle.clone()),
                        persistent_state: saved.and_then(|s| s.persistent),
                        pending_results: Self::results_to_wire(st, &l.pending_results),
                        pending_new_intents: Self::referrer_intents_to_wire(st, &l.pending_new_intents),
                        scene_transition_info: None,
                        is_forward: l.is_forward,
                        profiler_info: None,
                        assist_token: BinderRef(rb.assist),
                        activity_client_controller: controller,
                        shareable_activity_token: BinderRef(rb.shareable),
                        launched_from_bubble: false,
                        task_fragment_token: None,
                        initial_caller_info_access_token: BinderRef(rb.initial_caller),
                        activity_window_info: Self::awi_for(st, task),
                        display_id: 0,
                        intent,
                        info: (*info).clone(),
                    };
                    let mut tx = ClientTransaction::new();
                    tx.add(ClientTransactionItem::LaunchActivity(Box::new(launch)));
                    tx.add(self.final_state_item(BinderRef(token), &l.then));
                    actions.push(Action::Send { app: l.app, thread, tx });
                }
                Effect::Resume { app, token, is_forward, send_compat_fake_focus } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::ResumeActivity(ResumeActivityItem {
                        activity_token: BinderRef(t),
                        proc_state: self.inner.cfg.proc_state_top,
                        is_forward,
                        should_send_compat_fake_focus: send_compat_fake_focus,
                    }));
                }
                Effect::Pause { app, token, finishing, user_leaving, pause_immediately, auto_entering_pip } => {
                    let t = Self::token_binder_in(st, token);
                    // `TaskFragment.schedulePauseActivity`: new PauseActivityItem(token, finishing, userLeaving,
                    // pauseImmediately (the item's `dontReport`), autoEnteringPip)
                    push_item!(app, ClientTransactionItem::PauseActivity(PauseActivityItem {
                        activity_token: BinderRef(t),
                        finished: finishing,
                        user_leaving,
                        dont_report: pause_immediately,
                        auto_entering_pip,
                    }));
                }
                Effect::Stop { app, token } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::StopActivity(StopActivityItem { activity_token: BinderRef(t) }));
                }
                Effect::Start { app, token } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::StartActivity(StartActivityItem {
                        activity_token: BinderRef(t),
                        scene_transition_info: None,
                    }));
                }
                Effect::Destroy { app, token, finishing } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::DestroyActivity(DestroyActivityItem {
                        activity_token: BinderRef(t),
                        finished: finishing,
                    }));
                }
                Effect::NewIntent { app, token, intents, resume } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::NewIntent(NewIntentItem {
                        activity_token: BinderRef(t),
                        resume,
                        intents: Self::referrer_intents_to_wire(st, &intents),
                    }));
                }
                Effect::ActivityResult { app, token, results } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::ActivityResult(ActivityResultItem {
                        activity_token: BinderRef(t),
                        results: Self::results_to_wire(st, &results),
                    }));
                }
                Effect::ConfigChange { app, token, config } => {
                    let t = Self::token_binder_in(st, token);
                    let task = st.core.0.task_of_activity(token);
                    // `ActivityThread.handleActivityConfigurationChanged` drops a configuration whose seq is not newer than the one the
                    // activity already handled ("Activity already handled newer configuration"): every change gets its own seq, or a
                    // second change that no global configuration change separates from the first (a PiP window resized, expanded) is lost
                    st.x.config_seq += 1;
                    eprintln!("rbserver: task: config-change activity#{} {}x{}dp windowing_mode={} seq={}", token.0, config.screen_width_dp, config.screen_height_dp, config.windowing_mode, st.x.config_seq);
                    push_item!(app, ClientTransactionItem::ActivityConfigurationChange(ActivityConfigurationChangeItem {
                        activity_token: BinderRef(t),
                        configuration: config_to_wire(&config, st.x.config_seq),
                        activity_window_info: Self::awi_for(st, task),
                        display_id: 0,
                    }));
                }
                Effect::Relaunch { app, token, config, pending_results, pending_new_intents, then } => {
                    let t = Self::token_binder_in(st, token);
                    let task = st.core.0.task_of_activity(token);
                    let global = config_to_wire(&st.x.default_cfg, st.x.config_seq);
                    let over = config_to_wire(&config, st.x.config_seq);
                    push_item!(app, ClientTransactionItem::ActivityRelaunch(ActivityRelaunchItem {
                        activity_token: BinderRef(t.clone()),
                        pending_results: Self::results_to_wire(st, &pending_results),
                        pending_new_intents: Self::referrer_intents_to_wire(st, &pending_new_intents),
                        config: MergedConfiguration { global, override_config: over.clone(), merged: over },
                        activity_window_info: Self::awi_for(st, task),
                        config_changes: 0,
                        preserve_window: false,
                        display_id: 0,
                    }));
                    let item = self.final_state_item(BinderRef(t), &then);
                    push_item!(app, item);
                }
                Effect::TopResumedChange { app, token, on_top } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::TopResumedActivityChange(TopResumedActivityChangeItem {
                        activity_token: BinderRef(t),
                        on_top,
                    }));
                }
                Effect::EnterPipRequested { app, token } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::EnterPipRequested(EnterPipRequestedItem { activity_token: BinderRef(t) }));
                }
                Effect::PipUiState { app, token, stashed, transitioning_to_pip } => {
                    let t = Self::token_binder_in(st, token);
                    push_item!(app, ClientTransactionItem::PipStateTransaction(PipStateTransactionItem {
                        activity_token: BinderRef(t),
                        pip_state: PictureInPictureUiState { is_stashed: stashed, is_transitioning_to_pip: transitioning_to_pip },
                    }));
                }
                Effect::PipModeChanged { task, pinned } => {
                    flush!();
                    let w = if pinned { Self::pip_window_in(st, task) } else { None };
                    if pinned {
                        // the task's configuration is the core's now (windowing mode, bounds): later display changes start from it
                        if let Some(c) = st.core.0.task_configuration(task) {
                            st.x.task_cfg.insert(task, c);
                        }
                    }
                    actions.push(Action::Shell(ShellCall::Pip(task, w.map(Box::new))));
                }
                Effect::PipParamsChanged { task } => {
                    flush!();
                    if let Some(w) = Self::pip_window_in(st, task) {
                        if let Some(c) = st.core.0.task_configuration(task) {
                            st.x.task_cfg.insert(task, c);
                        }
                        actions.push(Action::Shell(ShellCall::Pip(task, Some(Box::new(w)))));
                    }
                }
                Effect::ActivityPinned { task, package, user_id } => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::ActivityPinned { package, user_id, task }));
                }
                Effect::ActivityUnpinned => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::ActivityUnpinned));
                }
                Effect::RequestFinish { token } => {
                    flush!();
                    if let Some(cb) = st.x.back_callbacks.remove(&token) {
                        actions.push(Action::RequestFinish(cb));
                    }
                }
                Effect::ActivityAdded { token, task, component } => {
                    flush!();
                    let b = Self::token_binder_in(st, token);
                    actions.push(Action::Wm(WmCall::Added { token: b, id: token, task, component: comp_to_wire(&component) }));
                }
                Effect::StartingWindow { token, task, new_task, process_running } => {
                    flush!();
                    let b = Self::token_binder_in(st, token);
                    if let Some(component) = st.core.0.activity_component(token) {
                        actions.push(Action::Wm(WmCall::Starting { token: b, id: token, task, component: comp_to_wire(&component), new_task, process_running }));
                    }
                }
                Effect::ActivityRemoved { token, task } => {
                    flush!();
                    let b = Self::token_binder_in(st, token);
                    actions.push(Action::Wm(WmCall::Removed { token: b.clone(), id: token, task }));
                    if let Some(k) = local_key(&b) {
                        st.x.tokens.remove(&k);
                    }
                    st.x.token_binders.remove(&token);
                    st.x.record_binders.remove(&token);
                    st.x.back_callbacks.remove(&token);
                    if let Some(h) = st.x.saved_by_token.remove(&token) {
                        st.x.saved.remove(&h);
                    }
                }
                Effect::ActivityMoved { token, from, to } => {
                    flush!();
                    let b = Self::token_binder_in(st, token);
                    actions.push(Action::Wm(WmCall::Moved { token: b, id: token, from, to }));
                }
                Effect::WindowVisibility { token, visible } => {
                    flush!();
                    let b = Self::token_binder_in(st, token);
                    actions.push(Action::Wm(WmCall::Visibility { token: b, id: token, visible }));
                }
                Effect::TaskCreated { task, real_activity, affinity, resizeable, user_id } => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::TaskCreated { task, component: real_activity.as_ref().map(comp_to_wire) }));
                    actions.push(Action::Shell(ShellCall::Created { task, real_activity: real_activity.as_ref().map(comp_to_wire), affinity, resizeable, user_id }));
                }
                Effect::TaskRemoved { task } => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::TaskRemoved(task)));
                    actions.push(Action::Shell(ShellCall::Removed(task)));
                }
                Effect::TaskToFront { task } => {
                    flush!();
                    if let Some(r) = self.make_running_task_info(st, task) {
                        actions.push(Action::Listeners(ListenerCall::MovedToFront(Box::new(r))));
                    }
                    actions.push(Action::Shell(ShellCall::ToFront(task)));
                }
                Effect::TaskToBack { task } => {
                    flush!();
                    if let Some(r) = self.make_running_task_info(st, task) {
                        actions.push(Action::Listeners(ListenerCall::MovedToBack(Box::new(r))));
                    }
                    actions.push(Action::Shell(ShellCall::ToBack(task)));
                }
                Effect::TaskChanged { task } => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::StackChanged));
                    actions.push(Action::Shell(ShellCall::Changed(task)));
                }
                Effect::RecentsChanged => {
                    flush!();
                    actions.push(Action::Listeners(ListenerCall::RecentsUpdated));
                    actions.push(Action::Shell(ShellCall::Recents));
                }
            }
        }
        flush!();
        self.gc(st);
        actions
    }

    /// Mark-and-sweep of the side tables, from the core's live records.
    fn gc(&self, st: &mut State) {
        if st.x.intents.len() > self.inner.cfg.intent_gc_threshold {
            let core = &st.core.0;
            let mut live: HashSet<u64> = HashSet::new();
            let mut mark = |i: &rbtask::Intent| {
                if let Some(h) = intent_handle(i) {
                    live.insert(h);
                }
            };
            for a in core.all_activities() {
                if let Some(i) = core.activity_intent(a) {
                    mark(&i);
                }
                for r in core.pending_results(a) {
                    if let Some(d) = &r.data {
                        mark(d);
                    }
                }
                for n in core.pending_new_intents(a) {
                    mark(&n.intent);
                }
            }
            for t in core.task_z_order().into_iter().chain(core.recents_order()) {
                if let Some(i) = core.task_base_intent(t) {
                    mark(&i);
                }
            }
            st.x.intents.retain(&live);
        }
        // per-task tables follow the core's tasks
        let core = &st.core.0;
        let alive: HashSet<TaskId> = core.task_z_order().into_iter().chain(core.recents_order()).collect();
        st.x.task_desc.retain(|t, _| alive.contains(t));
        st.x.wct.retain(|t, _| alive.contains(t));
        st.x.task_cfg.retain(|t, _| alive.contains(t));
    }

    // ------------------------------------------------------------------------------------------
    // performing actions
    // ------------------------------------------------------------------------------------------

    pub(crate) fn execute(&self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Send { app, thread, tx } => {
                    self.inner.transactions_sent.fetch_add(1, Ordering::Relaxed);
                    if let Err(e) = rbabi_lifecycle::schedule_transaction(&thread, &tx) {
                        self.inner.send_failures.fetch_add(1, Ordering::Relaxed);
                        // The death notification normally gets there first; a send that fails with a dead
                        // object is the same event.
                        if e == DEAD_OBJECT || e == FAILED_TRANSACTION {
                            if let Some(r) = self.inner.directory.by_app(app) {
                                self.handle_app_died(app, r.pid);
                            }
                        }
                    }
                }
                Action::StartProcess(req) => {
                    let (name, uid) = (req.process_name.clone(), req.uid);
                    if self.inner.hosts.starter.start(req).is_err() {
                        self.process_start_failed(&name, uid);
                    }
                }
                Action::Wm(c) => {
                    let wm = &self.inner.hosts.wm;
                    match c {
                        WmCall::Added { token, id, task, component } => wm.activity_added(&token, id, task, &component),
                        WmCall::Starting { token, id, task, component, new_task, process_running } => wm.starting_window(&token, id, task, &component, new_task, process_running),
                        WmCall::Removed { token, id, task } => wm.activity_removed(&token, id, task),
                        WmCall::Moved { token, id, from, to } => wm.activity_moved(&token, id, from, to),
                        WmCall::Visibility { token, id, visible } => wm.window_visibility(&token, id, visible),
                    }
                }
                Action::Shell(c) => {
                    let sh = &self.inner.hosts.shell;
                    match c {
                        ShellCall::Pip(t, w) => sh.pip_changed(t, w.as_deref()),
                        ShellCall::Created { task, real_activity, affinity, resizeable, user_id } => {
                            sh.task_created(task, real_activity.as_ref(), affinity.as_deref(), resizeable, user_id)
                        }
                        ShellCall::Removed(t) => sh.task_removed(t),
                        ShellCall::ToFront(t) => sh.task_to_front(t),
                        ShellCall::ToBack(t) => sh.task_to_back(t),
                        ShellCall::Changed(t) => sh.task_changed(t),
                        ShellCall::Recents => sh.recents_changed(),
                    }
                }
                Action::Listeners(c) => self.notify_listeners(c),
                Action::RequestFinish(cb) => {
                    // `IRequestFinishCallback.requestFinish()`: oneway, no arguments
                    use rbifaces::r#gen::android::app::i_request_finish_callback::{IRequestFinishCallback, RequestFinishCallbackProxy};
                    let _ = RequestFinishCallbackProxy::new(cb).request_finish();
                }
            }
        }
    }

    // ------------------------------------------------------------------------------------------
    // ITaskStackListener
    // ------------------------------------------------------------------------------------------

    /// `registerTaskStackListener`.
    pub fn register_task_stack_listener(&self, listener: SpIBinder) {
        let mut l = self.inner.listeners.lock().unwrap_or_else(|e| e.into_inner());
        if !l.iter().any(|x| x.ptr_eq(&listener)) {
            let weak = Arc::downgrade(&self.inner);
            struct Gone(Weak<Inner>);
            impl DeathRecipient for Gone {
                fn binder_died(&self, who: &SpIBinder) {
                    if let Some(i) = self.0.upgrade() {
                        i.listeners.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| !x.ptr_eq(who));
                    }
                }
            }
            let _ = listener.link_to_death(Arc::new(Gone(weak)));
            l.push(listener);
        }
    }

    pub fn unregister_task_stack_listener(&self, listener: &SpIBinder) {
        self.inner.listeners.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| !x.ptr_eq(listener));
    }

    pub fn listener_count(&self) -> usize {
        self.inner.listeners.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub(crate) fn notify_listeners(&self, call: ListenerCall) {
        use rbifaces::r#gen::android::app::i_task_stack_listener::{transactions as tx, ITaskStackListener, TaskStackListenerProxy, DESCRIPTOR};
        let listeners: Vec<SpIBinder> = self.inner.listeners.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut dead: Vec<SpIBinder> = Vec::new();
        for l in &listeners {
            let proxy = TaskStackListenerProxy::new(l.clone());
            // typed calls through the generated proxy, the unmapped ones (RunningTaskInfo) by hand
            let raw = |code: u32, build: &dyn Fn(&mut Parcel)| -> std::result::Result<(), rbbinder::StatusT> {
                let mut d = Parcel::new();
                d.write_interface_token(DESCRIPTOR);
                build(&mut d);
                l.transact(code, &d, FLAG_ONEWAY).map(|_| ())
            };
            let r: Result<(), Status> = match &call {
                ListenerCall::ActivityPinned { package, user_id, task } => proxy.on_activity_pinned(package, *user_id, *task, *task),
                ListenerCall::ActivityUnpinned => proxy.on_activity_unpinned(),
                ListenerCall::TaskCreated { task, component } => match component {
                    Some(c) => proxy.on_task_created(*task, c),
                    None => Ok(()),
                },
                ListenerCall::TaskRemoved(t) => proxy.on_task_removed(*t),
                ListenerCall::StackChanged => proxy.on_task_stack_changed(),
                ListenerCall::RecentsUpdated => proxy.on_recent_task_list_updated(),
                ListenerCall::RequestedOrientation { task, orientation } => {
                    proxy.on_activity_requested_orientation_changed(*task, *orientation)
                }
                ListenerCall::MovedToFront(info) => raw(tx::ON_TASK_MOVED_TO_FRONT, &|d| {
                    rbbinder::parcelable::write_typed_object(d, Some(&**info))
                })
                .map_err(Status::Transport),
                ListenerCall::MovedToBack(info) => raw(tx::ON_TASK_MOVED_TO_BACK, &|d| {
                    rbbinder::parcelable::write_typed_object(d, Some(&**info))
                })
                .map_err(Status::Transport),
                ListenerCall::DescriptionChanged(info) => raw(tx::ON_TASK_DESCRIPTION_CHANGED, &|d| {
                    rbbinder::parcelable::write_typed_object(d, Some(&**info))
                })
                .map_err(Status::Transport),
            };
            if let Err(Status::Transport(DEAD_OBJECT)) = r {
                dead.push(l.clone());
            }
        }
        if !dead.is_empty() {
            self.inner.listeners.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| !dead.iter().any(|d| d.ptr_eq(x)));
        }
    }
}

/// An intent for the package installer's UI, which the shell stands in for (see `start_resolved`).
pub(crate) fn is_shell_user_action(intent: &WireIntent) -> bool {
    intent.package.as_deref() == Some("rubisco.shell")
        && intent.component.is_none()
        && matches!(
            intent.action.as_deref(),
            Some("android.content.pm.action.CONFIRM_INSTALL" | "android.content.pm.action.CONFIRM_PRE_APPROVAL" | "android.content.pm.action.CONFIRM_UNINSTALL" | "android.intent.action.UNINSTALL_PACKAGE" | "android.intent.action.DELETE")
        )
}

#[cfg(test)]
mod shell_user_action_tests {
    use super::*;

    #[test]
    fn the_installers_confirmation_intents_are_the_shells() {
        let mut i = WireIntent::with_action("android.content.pm.action.CONFIRM_PRE_APPROVAL");
        i.package = Some("rubisco.shell".into());
        assert!(is_shell_user_action(&i));
        i.action = Some("android.content.pm.action.CONFIRM_INSTALL".into());
        assert!(is_shell_user_action(&i));
        // other packages, other actions, explicit components are ordinary starts
        i.package = Some("com.example".into());
        assert!(!is_shell_user_action(&i));
        let mut j = WireIntent::with_action("android.intent.action.VIEW");
        j.package = Some("rubisco.shell".into());
        assert!(!is_shell_user_action(&j));
    }
}
