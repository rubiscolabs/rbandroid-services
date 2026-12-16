//! State of the broadcast core and the per-process queue machine (BroadcastQueueImpl +
//! BroadcastProcessQueue + BroadcastRecord of Android 16 QPR2).
//!
//! The registration, sending and policy parts live in `register.rs`, `send.rs`, `skip.rs` and
//! `query.rs`; they extend [`Broadcaster`] with more `impl` blocks.

use crate::consts::user::*;
use crate::host::*;
use crate::intent::{Bundle, ComponentName, Intent};
use crate::types::*;
use crate::filter::Filter;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// Everything an input needs from outside: queries ([`Host`]) and the manifest roster.
pub trait Env: Host + PackageInfoSource {}
impl<T: Host + PackageInfoSource> Env for T {}

/// Value plus the effects an input produced.
#[derive(Debug)]
pub struct Outcome<T> {
    pub value: T,
    pub effects: Vec<Effect>,
}

/// `BroadcastRecord.DELIVERY_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Pending,
    Delivered,
    Skipped,
    Timeout,
    Scheduled,
    Failure,
    Deferred,
}

impl Delivery {
    pub fn is_terminal(self) -> bool {
        matches!(self, Delivery::Delivered | Delivery::Skipped | Delivery::Timeout | Delivery::Failure)
    }
    /// `isDeliveryStateBeyond`: terminal or deferred.
    pub fn is_beyond(self) -> bool {
        self.is_terminal() || self == Delivery::Deferred
    }
}

/// A dynamically registered receiver filter (`BroadcastFilter`).
#[derive(Debug)]
pub(crate) struct RegFilter {
    pub seq: u64,
    /// The `IIntentReceiver` (key of the `ReceiverList`).
    pub receiver: BinderId,
    pub pid: Pid,
    pub uid: i32,
    pub owning_user_id: i32,
    pub process_name: String,
    pub package: String,
    pub feature: Option<String>,
    pub receiver_id: Option<String>,
    pub required_permission: Option<String>,
    pub exported: bool,
    pub instant_app: bool,
    pub visible_to_instant_app: bool,
    pub filter: Filter,
}

#[derive(Debug)]
pub(crate) struct ReceiverList {
    pub pid: Pid,
    pub uid: i32,
    pub user_id: i32,
    pub filters: Vec<Arc<RegFilter>>,
}

/// One receiver of a broadcast: a registered filter or a manifest receiver (`BroadcastFilter` or `ResolveInfo`).
#[derive(Clone, Debug)]
pub(crate) enum Target {
    Reg(Arc<RegFilter>),
    Man { info: Arc<ReceiverInfo>, priority: i32 },
}

impl Target {
    pub fn process_name(&self) -> &str {
        match self {
            Target::Reg(f) => &f.process_name,
            Target::Man { info, .. } => &info.process_name,
        }
    }
    pub fn uid(&self) -> i32 {
        match self {
            Target::Reg(f) => f.uid,
            Target::Man { info, .. } => info.uid,
        }
    }
    pub fn priority(&self) -> i32 {
        match self {
            Target::Reg(f) => f.filter.priority,
            Target::Man { priority, .. } => *priority,
        }
    }
    pub fn is_registered(&self) -> bool {
        matches!(self, Target::Reg(_))
    }
    pub fn package(&self) -> &str {
        match self {
            Target::Reg(f) => &f.package,
            Target::Man { info, .. } => &info.component.package,
        }
    }
    pub fn limit_priority_scope(&self) -> bool {
        match self {
            Target::Reg(_) => true,
            Target::Man { info, .. } => info.limit_priority_scope,
        }
    }
    /// `BroadcastRecord.isReceiverEquals`.
    pub fn same_as(&self, o: &Target) -> bool {
        match (self, o) {
            (Target::Reg(a), Target::Reg(b)) => Arc::ptr_eq(a, b),
            (Target::Man { info: a, .. }, Target::Man { info: b, .. }) => a.component == b.component,
            _ => false,
        }
    }
    pub fn desc(&self) -> ReceiverDesc {
        match self {
            Target::Reg(f) => ReceiverDesc::Registered {
                receiver: f.receiver,
                package: f.package.clone(),
                uid: f.uid,
                pid: f.pid,
            },
            Target::Man { info, .. } => ReceiverDesc::Manifest { component: info.component.clone(), uid: info.uid },
        }
    }
}

/// `BroadcastRecord`.
#[derive(Debug)]
pub(crate) struct Record {
    pub id: BroadcastId,
    pub intent: Intent,
    pub resolved_type: Option<String>,
    pub caller_pid: Pid,
    pub caller_uid: i32,
    pub caller_package: Option<String>,
    pub caller_instant_app: bool,
    pub caller_instrumented: bool,
    #[allow(dead_code)]
    pub caller_target_sdk: i32,
    #[allow(dead_code)]
    pub real_calling_uid: i32,
    pub required_permissions: Vec<String>,
    pub excluded_permissions: Vec<String>,
    pub excluded_packages: Vec<String>,
    pub app_op: i32,
    pub options: Option<BroadcastOptions>,
    pub receivers: Vec<Target>,
    pub delivery: Vec<Delivery>,
    pub blocked_until_beyond: Vec<i32>,
    pub result_to: Option<ResultTo>,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub result_extras: Option<Bundle>,
    pub result_abort: bool,
    pub ordered: bool,
    pub sticky: bool,
    pub initial_sticky: bool,
    pub prioritized: bool,
    pub urgent: bool,
    pub defer_until_active: bool,
    pub user_id: i32,
    pub original_sticky_calling_uid: i32,
    pub timeout_exempt: bool,
    pub beyond_count: usize,
    pub terminal_count: usize,
    pub enqueue_time: i64,
    pub dispatch_time: i64,
    pub anr_count: u32,
    /// `notifyFinishBroadcast` already reported.
    pub completed: bool,
}

/// A record shared between the per-process queues that hold one of its receivers each. A plain
/// mutex (never contended: the core is driven from one place at a time) keeps `Broadcaster: Send`.
#[derive(Debug)]
pub(crate) struct Locked<T>(std::sync::Mutex<T>);

impl<T> Locked<T> {
    pub fn new(v: T) -> Self {
        Locked(std::sync::Mutex::new(v))
    }
    pub fn borrow(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().expect("record lock")
    }
    pub fn borrow_mut(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().expect("record lock")
    }
}

pub(crate) type RecRef = Arc<Locked<Record>>;

impl Record {
    pub fn is_foreground(&self) -> bool {
        self.intent.flags & crate::consts::flags::FLAG_RECEIVER_FOREGROUND != 0
    }
    pub fn is_replace_pending(&self) -> bool {
        self.intent.flags & crate::consts::flags::FLAG_RECEIVER_REPLACE_PENDING != 0
    }
    pub fn is_no_abort(&self) -> bool {
        self.intent.flags & crate::consts::flags::FLAG_RECEIVER_NO_ABORT != 0
    }
    pub fn is_offload(&self) -> bool {
        self.intent.flags & crate::consts::flags::FLAG_RECEIVER_OFFLOAD != 0
    }
    pub fn is_alarm(&self) -> bool {
        self.options.as_ref().map(|o| o.alarm).unwrap_or(false)
    }
    pub fn is_interactive(&self) -> bool {
        self.options.as_ref().map(|o| o.interactive).unwrap_or(false)
    }
    pub fn share_identity(&self) -> bool {
        self.options.as_ref().map(|o| o.share_identity).unwrap_or(false)
    }
    /// `BroadcastRecord.isAssumedDelivered`.
    pub fn is_assumed_delivered(&self, idx: usize) -> bool {
        self.receivers[idx].is_registered() && !self.ordered && self.result_to.is_none()
    }
    /// `BroadcastRecord.isBlocked`.
    pub fn is_blocked(&self, idx: usize) -> bool {
        (self.beyond_count as i64) < self.blocked_until_beyond[idx] as i64
    }
    pub fn all_receivers_pending(&self) -> bool {
        self.terminal_count == 0 && self.dispatch_time <= 0
    }
    pub fn matches_record(&self, other: &Record) -> bool {
        self.receivers.len() == other.receivers.len()
            && self.receivers.iter().zip(other.receivers.iter()).all(|(a, b)| a.same_as(b))
    }
    pub fn contains_receiver(&self, t: &Target) -> bool {
        self.receivers.iter().any(|x| x.same_as(t))
    }
    pub fn contains_all_receivers(&self, others: &[Target]) -> bool {
        others.iter().all(|o| self.contains_receiver(o))
    }

    /// `BroadcastRecord.setDeliveryState`; returns None when nothing changed (already terminal or
    /// same state), else whether `beyond_count` moved.
    pub fn apply_delivery_state(&mut self, idx: usize, new: Delivery) -> Option<(bool, usize)> {
        let old = self.delivery[idx];
        if old.is_terminal() || old == new {
            return None;
        }
        if new.is_terminal() {
            self.terminal_count += 1;
        }
        self.delivery[idx] = new;
        let old_beyond = self.beyond_count;
        if idx >= self.beyond_count {
            let mut i = self.beyond_count;
            while i < self.delivery.len() {
                if self.delivery[i].is_beyond() {
                    self.beyond_count = i + 1;
                } else {
                    break;
                }
                i += 1;
            }
        }
        Some((self.beyond_count != old_beyond, old_beyond))
    }
}

/// `BroadcastRecord.calculateBlockedUntilBeyondCount`.
pub(crate) fn calculate_blocked_until_beyond(receivers: &[Target], ordered: bool) -> Vec<i32> {
    let n = receivers.len();
    let mut blocked = vec![0i32; n];
    if ordered {
        for (i, b) in blocked.iter_mut().enumerate() {
            *b = i as i32;
        }
        return blocked;
    }
    let change_enabled: Vec<bool> = receivers.iter().map(|r| r.limit_priority_scope()).collect();
    let mut last_tranche_priority = 0;
    let mut current_tranche_priority = 0;
    let mut last_tranche_priority_index: i32 = -1;
    let mut last_tranche_change_disabled_index: i32 = -1;
    let mut current_tranche_change_disabled_index: i32 = -1;
    for i in 0..n {
        let this_priority = receivers[i].priority();
        if i == 0 {
            current_tranche_priority = this_priority;
            if !change_enabled[i] {
                current_tranche_change_disabled_index = i as i32;
            }
            continue;
        }
        if this_priority != current_tranche_priority {
            if current_tranche_change_disabled_index != -1 {
                last_tranche_change_disabled_index = current_tranche_change_disabled_index;
            }
            last_tranche_priority = current_tranche_priority;
            last_tranche_priority_index = i as i32 - 1;
            current_tranche_priority = this_priority;
            current_tranche_change_disabled_index = -1;
        }
        if !change_enabled[i] {
            current_tranche_change_disabled_index = i as i32;
            blocked[i] = last_tranche_priority_index + 1;
        } else if this_priority != last_tranche_priority && last_tranche_change_disabled_index != -1 {
            blocked[i] = last_tranche_change_disabled_index + 1;
        }
    }
    if n > 0
        && (last_tranche_priority_index == -1
            || (last_tranche_change_disabled_index == -1 && current_tranche_change_disabled_index == -1))
    {
        for b in blocked.iter_mut() {
            *b = -1;
        }
    }
    blocked
}

/// `BroadcastRecord.isPrioritized`.
pub(crate) fn is_prioritized(blocked: &[i32], ordered: bool) -> bool {
    !ordered && !blocked.is_empty() && blocked[0] != -1
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub rec: RecRef,
    pub idx: usize,
    pub re_enqueued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    Urgent,
    Normal,
    Offload,
}

/// `BroadcastProcessQueue.REASON_*` (the ones this port produces).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Empty,
    Cached,
    Normal,
    MaxPending,
    Blocked,
    Instrumented,
    Persistent,
    ForceDelayed,
    CachedInfiniteDefer,
    ContainsForeground,
    ContainsOrdered,
    ContainsAlarm,
    ContainsPrioritized,
    ContainsInteractive,
    ContainsResultTo,
    ContainsInstrumented,
    ContainsManifest,
    Foreground,
    CoreUid,
    TopProcess,
}

/// `BroadcastProcessQueue`: one per (process name, uid).
pub(crate) struct ProcQueue {
    pub process_name: String,
    pub uid: i32,
    pub app: Option<Pid>,
    pub pending: VecDeque<Entry>,
    pub pending_urgent: VecDeque<Entry>,
    pub pending_offload: VecDeque<Entry>,
    pub active: Option<Entry>,
    pub active_count_since_idle: usize,
    pub active_assumed_count_since_idle: usize,
    pub active_via_cold_start: bool,
    pub consecutive_urgent: usize,
    pub consecutive_normal: usize,
    pub n_enqueued: usize,
    pub n_deferred: usize,
    pub n_foreground: usize,
    pub n_foreground_deferred: usize,
    pub n_ordered: usize,
    pub n_alarm: usize,
    pub n_prioritized: usize,
    pub n_prioritized_deferred: usize,
    pub n_interactive: usize,
    pub n_result_to: usize,
    pub n_instrumented: usize,
    pub n_manifest: usize,
    pub runnable_at: i64,
    pub reason: Reason,
    pub invalidated: bool,
    pub runnable_key: Option<(i64, u64)>,
    pub last_deferred_states: bool,
    pub uid_foreground: bool,
    pub freezable: bool,
    pub proc_instrumented: bool,
    pub persistent: bool,
    pub top: bool,
    pub timeout_deadline: Option<i64>,
    pub process_start_initiated: i64,
}

impl ProcQueue {
    fn new(process_name: &str, uid: i32) -> ProcQueue {
        ProcQueue {
            process_name: process_name.to_string(),
            uid,
            app: None,
            pending: VecDeque::new(),
            pending_urgent: VecDeque::new(),
            pending_offload: VecDeque::new(),
            active: None,
            active_count_since_idle: 0,
            active_assumed_count_since_idle: 0,
            active_via_cold_start: false,
            consecutive_urgent: 0,
            consecutive_normal: 0,
            n_enqueued: 0,
            n_deferred: 0,
            n_foreground: 0,
            n_foreground_deferred: 0,
            n_ordered: 0,
            n_alarm: 0,
            n_prioritized: 0,
            n_prioritized_deferred: 0,
            n_interactive: 0,
            n_result_to: 0,
            n_instrumented: 0,
            n_manifest: 0,
            runnable_at: i64::MAX,
            reason: Reason::Empty,
            invalidated: true,
            runnable_key: None,
            last_deferred_states: false,
            uid_foreground: false,
            freezable: false,
            proc_instrumented: false,
            persistent: false,
            top: false,
            timeout_deadline: None,
            process_start_initiated: 0,
        }
    }

    pub fn deque(&self, w: Which) -> &VecDeque<Entry> {
        match w {
            Which::Urgent => &self.pending_urgent,
            Which::Normal => &self.pending,
            Which::Offload => &self.pending_offload,
        }
    }
    pub fn deque_mut(&mut self, w: Which) -> &mut VecDeque<Entry> {
        match w {
            Which::Urgent => &mut self.pending_urgent,
            Which::Normal => &mut self.pending,
            Which::Offload => &mut self.pending_offload,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.pending_urgent.is_empty() && self.pending_offload.is_empty()
    }
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len() + self.pending_urgent.len() + self.pending_offload.len()
    }
    pub fn is_runnable(&self) -> bool {
        self.runnable_at != i64::MAX
    }

    fn on_enqueued(&mut self, e: &Entry, add: bool) {
        let r = e.rec.borrow();
        let d: isize = if add { 1 } else { -1 };
        fn upd(c: &mut usize, d: isize) {
            *c = (*c as isize + d).max(0) as usize;
        }
        upd(&mut self.n_enqueued, d);
        if r.defer_until_active {
            upd(&mut self.n_deferred, d);
        }
        if r.is_foreground() {
            if r.defer_until_active {
                upd(&mut self.n_foreground_deferred, d);
            }
            upd(&mut self.n_foreground, d);
        }
        if r.ordered {
            upd(&mut self.n_ordered, d);
        }
        if r.is_alarm() {
            upd(&mut self.n_alarm, d);
        }
        if r.prioritized {
            if r.defer_until_active {
                upd(&mut self.n_prioritized_deferred, d);
            }
            upd(&mut self.n_prioritized, d);
        }
        if r.is_interactive() {
            upd(&mut self.n_interactive, d);
        }
        if r.result_to.is_some() {
            upd(&mut self.n_result_to, d);
        }
        if r.caller_instrumented {
            upd(&mut self.n_instrumented, d);
        }
        if !r.receivers[e.idx].is_registered() {
            upd(&mut self.n_manifest, d);
        }
        self.invalidated = true;
    }
}

/// A sticky broadcast (`BroadcastController.StickyBroadcast`).
#[derive(Clone, Debug)]
pub(crate) struct Sticky {
    pub intent: Intent,
    pub resolved_type: Option<String>,
    pub defer_until_active: bool,
    pub original_calling_uid: i32,
}

#[derive(Debug)]
pub(crate) struct Proc {
    pub info: ProcessInfo,
    pub state: ProcessState,
    pub receiver_lists: HashSet<BinderId>,
}

pub(crate) struct ManifestIndex {
    /// `PackageInfoSource::manifest_generation` the index was built at.
    pub generation: u64,
    pub all: Vec<Arc<ReceiverInfo>>,
    pub by_action: HashMap<String, Vec<(usize, usize)>>,
    pub by_component: HashMap<ComponentName, usize>,
    pub all_filters: Vec<(usize, usize)>,
}

/// The broadcast core. All state lives here; every input takes `(&dyn Env, now_ms)` and returns the
/// effects it produced.
pub struct Broadcaster {
    pub(crate) cfg: Config,
    pub(crate) now: i64,
    pub(crate) effects: Vec<Effect>,
    pub(crate) next_broadcast_id: u64,
    pub(crate) next_seq: u64,
    pub(crate) procs: HashMap<Pid, Proc>,
    pub(crate) proc_by_thread: HashMap<BinderId, Pid>,
    pub(crate) proc_by_name: HashMap<(String, i32), Pid>,
    pub(crate) receiver_lists: HashMap<BinderId, ReceiverList>,
    pub(crate) reg_all: BTreeMap<u64, Arc<RegFilter>>,
    pub(crate) reg_by_action: HashMap<String, BTreeMap<u64, Arc<RegFilter>>>,
    pub(crate) stickies: BTreeMap<UserId, HashMap<String, Vec<Sticky>>>,
    pub(crate) manifest_index: HashMap<UserId, Arc<ManifestIndex>>,
    pub(crate) queues: Vec<Option<ProcQueue>>,
    pub(crate) queue_free: Vec<usize>,
    pub(crate) queue_by_key: HashMap<(String, i32), usize>,
    pub(crate) runnable: BTreeSet<(i64, u64, usize)>,
    pub(crate) runnable_seq: u64,
    pub(crate) running: Vec<Option<usize>>,
    pub(crate) running_cold_start: Option<usize>,
    pub(crate) timeouts: BTreeSet<(i64, usize)>,
    pub(crate) dirty: bool,
    pub(crate) stats: Stats,
}

/// Counters for tests and dumpsys-like output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub broadcasts_enqueued: u64,
    pub deliveries_scheduled: u64,
    pub skipped: u64,
    pub failures: u64,
    pub timeouts: u64,
}

impl Broadcaster {
    pub fn new(cfg: Config) -> Broadcaster {
        let slots = cfg.max_running_process_queues + cfg.extra_running_urgent_process_queues;
        Broadcaster {
            cfg,
            now: 0,
            effects: Vec::new(),
            next_broadcast_id: 1,
            next_seq: 1,
            procs: HashMap::new(),
            proc_by_thread: HashMap::new(),
            proc_by_name: HashMap::new(),
            receiver_lists: HashMap::new(),
            reg_all: BTreeMap::new(),
            reg_by_action: HashMap::new(),
            stickies: BTreeMap::new(),
            manifest_index: HashMap::new(),
            queues: Vec::new(),
            queue_free: Vec::new(),
            queue_by_key: HashMap::new(),
            runnable: BTreeSet::new(),
            runnable_seq: 0,
            running: vec![None; slots],
            running_cold_start: None,
            timeouts: BTreeSet::new(),
            dirty: false,
            stats: Stats::default(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.cfg
    }
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// `ActivityManagerService.systemReady` flips `mProcessesReady`.
    pub fn set_processes_ready(&mut self, ready: bool) {
        self.cfg.processes_ready = ready;
    }

    pub(crate) fn begin(&mut self, now: u64) {
        self.now = self.now.max(now as i64);
    }

    pub(crate) fn finish(&mut self, env: &dyn Env) -> Vec<Effect> {
        self.update_running_list(env);
        std::mem::take(&mut self.effects)
    }

    // ----------------------------------------------------------------------------------------
    // process table
    // ----------------------------------------------------------------------------------------

    /// `attachApplication` completed: the process is ready to receive `IApplicationThread` calls.
    /// If a cold start for this (process name, uid) queue was pending, delivery continues.
    pub fn process_attached(&mut self, env: &dyn Env, now: u64, info: ProcessInfo) -> Vec<Effect> {
        self.begin(now);
        let pid = info.pid;
        // recycle any stale record for the same (name, uid) or pid
        if self.procs.contains_key(&pid) {
            self.drop_process(env, pid);
        }
        if let Some(old) = self.proc_by_name.get(&(info.process_name.clone(), info.uid)).copied() {
            if old != pid {
                self.drop_process(env, old);
            }
        }
        self.proc_by_thread.insert(info.app_thread, pid);
        self.proc_by_name.insert((info.process_name.clone(), info.uid), pid);
        let key = (info.process_name.clone(), info.uid);
        let persistent = info.persistent;
        self.procs.insert(
            pid,
            Proc {
                info,
                state: ProcessState { persistent, ..Default::default() },
                receiver_lists: HashSet::new(),
            },
        );
        if let Some(&q) = self.queue_by_key.get(&key) {
            self.set_queue_process(env, q, Some(pid));
            if self.running_cold_start == Some(q) {
                self.queue_mut(q).process_start_initiated = 0;
                self.running_cold_start = None;
                if self.queue(q).is_active() && self.schedule_receiver_warm(env, q) {
                    self.demote_from_running(env, q);
                }
                self.dirty = true;
            }
        }
        self.finish(env)
    }

    /// The process died (`cleanUpApplicationRecordLocked`): its registered receivers vanish, the
    /// broadcast it was handling fails, pending registered deliveries are skipped.
    pub fn process_died(&mut self, env: &dyn Env, now: u64, pid: Pid) -> Vec<Effect> {
        self.begin(now);
        self.drop_process(env, pid);
        self.finish(env)
    }

    fn drop_process(&mut self, env: &dyn Env, pid: Pid) {
        let Some(proc) = self.procs.remove(&pid) else { return };
        self.proc_by_thread.remove(&proc.info.app_thread);
        let key = (proc.info.process_name.clone(), proc.info.uid);
        if self.proc_by_name.get(&key) == Some(&pid) {
            self.proc_by_name.remove(&key);
        }
        for rl in proc.receiver_lists.iter().copied().collect::<Vec<_>>() {
            self.remove_receiver_list(rl);
        }
        // onApplicationCleanupLocked
        let Some(&q) = self.queue_by_key.get(&key) else { return };
        if self.queue(q).app != Some(pid) {
            return;
        }
        // keep the queue alive while we clean it up
        self.set_queue_process_raw(q, None);
        if self.queue(q).is_active() {
            self.finish_receiver_active(env, q, Delivery::Failure, "onApplicationCleanupLocked");
            self.demote_from_running(env, q);
        }
        if self.alive(q) {
            let did = self.skip_matching(env, q, true, &mut |_, t| t.is_registered());
            if did || self.queue(q).is_empty() {
                self.update_runnable_list(env, q);
                self.dirty = true;
            }
        }
    }

    /// `startProcessLocked` returned null / the pending start died before attaching.
    pub fn process_start_failed(&mut self, env: &dyn Env, now: u64, process_name: &str, uid: i32) -> Vec<Effect> {
        self.begin(now);
        if let Some(&q) = self.queue_by_key.get(&(process_name.to_string(), uid)) {
            if self.running_cold_start == Some(q) {
                self.queue_mut(q).process_start_initiated = 0;
                self.running_cold_start = None;
                if self.queue(q).is_active() {
                    // wasActiveBroadcastReEnqueued ? FAILURE : re-enqueue once
                    let re = self.queue(q).active.as_ref().map(|e| e.re_enqueued).unwrap_or(false);
                    if re {
                        self.finish_receiver_active(env, q, Delivery::Failure, "invalid start with re-enqueued broadcast");
                    } else {
                        self.re_enqueue_active(q);
                    }
                    self.demote_from_running(env, q);
                }
                self.dirty = true;
            }
        }
        self.finish(env)
    }

    /// Pushes the live scheduling state of a process (`setProcessAndUidState`).
    pub fn set_process_state(&mut self, env: &dyn Env, now: u64, pid: Pid, st: ProcessState) -> Vec<Effect> {
        self.begin(now);
        if let Some(p) = self.procs.get_mut(&pid) {
            p.state = st;
            let key = (p.info.process_name.clone(), p.info.uid);
            if let Some(&q) = self.queue_by_key.get(&key) {
                if self.queue(q).app == Some(pid) {
                    self.set_queue_process(env, q, Some(pid));
                }
            }
            self.dirty = true;
        }
        self.finish(env)
    }

    // ----------------------------------------------------------------------------------------
    // queue plumbing
    // ----------------------------------------------------------------------------------------

    pub(crate) fn queue(&self, q: usize) -> &ProcQueue {
        self.queues[q].as_ref().expect("queue exists")
    }
    pub(crate) fn queue_mut(&mut self, q: usize) -> &mut ProcQueue {
        self.queues[q].as_mut().expect("queue exists")
    }

    pub(crate) fn get_or_create_queue(&mut self, name: &str, uid: i32) -> usize {
        if let Some(&q) = self.queue_by_key.get(&(name.to_string(), uid)) {
            return q;
        }
        let pq = ProcQueue::new(name, uid);
        let q = if let Some(i) = self.queue_free.pop() {
            self.queues[i] = Some(pq);
            i
        } else {
            self.queues.push(Some(pq));
            self.queues.len() - 1
        };
        self.queue_by_key.insert((name.to_string(), uid), q);
        // adopt a process that is already running
        if let Some(&pid) = self.proc_by_name.get(&(name.to_string(), uid)) {
            self.queue_mut(q).app = Some(pid);
            self.apply_proc_state_to_queue(q, Some(pid));
        }
        q
    }

    fn remove_queue(&mut self, q: usize) {
        if let Some(pq) = self.queues[q].take() {
            if let Some(k) = pq.runnable_key {
                self.runnable.remove(&(k.0, k.1, q));
            }
            if let Some(d) = pq.timeout_deadline {
                self.timeouts.remove(&(d, q));
            }
            self.queue_by_key.remove(&(pq.process_name.clone(), pq.uid));
            self.queue_free.push(q);
        }
    }

    fn apply_proc_state_to_queue(&mut self, q: usize, pid: Option<Pid>) -> bool {
        let (uidfg, frz, inst, pers, top) = match pid.and_then(|p| self.procs.get(&p)) {
            Some(p) => (
                p.state.uid_foreground,
                p.state.freezable,
                p.state.instrumented,
                p.state.persistent || p.info.persistent,
                p.state.top,
            ),
            None => (false, false, false, false, false),
        };
        let pq = self.queue_mut(q);
        let changed = pq.uid_foreground != uidfg
            || pq.freezable != frz
            || pq.proc_instrumented != inst
            || pq.persistent != pers
            || pq.top != top;
        pq.uid_foreground = uidfg;
        pq.freezable = frz;
        pq.proc_instrumented = inst;
        pq.persistent = pers;
        pq.top = top;
        if changed {
            pq.invalidated = true;
        }
        changed
    }

    pub(crate) fn alive(&self, q: usize) -> bool {
        self.queues.get(q).map(|x| x.is_some()).unwrap_or(false)
    }

    fn set_queue_process_raw(&mut self, q: usize, pid: Option<Pid>) {
        self.queue_mut(q).app = pid;
        self.apply_proc_state_to_queue(q, pid);
    }

    pub(crate) fn set_queue_process(&mut self, env: &dyn Env, q: usize, pid: Option<Pid>) {
        self.queue_mut(q).app = pid;
        let changed = self.apply_proc_state_to_queue(q, pid);
        if changed {
            self.update_runnable_list(env, q);
        }
    }

    pub(crate) fn is_process_warm(&self, q: usize) -> bool {
        match self.queue(q).app {
            Some(pid) => self.procs.get(&pid).map(|p| !p.state.killed).unwrap_or(false),
            None => false,
        }
    }

    fn running_size(&self) -> usize {
        self.running.iter().filter(|s| s.is_some()).count()
    }

    fn running_urgent_count(&self) -> usize {
        self.running
            .iter()
            .flatten()
            .filter(|&&q| self.queue(q).active.as_ref().map(|e| e.rec.borrow().urgent).unwrap_or(false))
            .count()
    }

    fn running_index_of(&self, q: usize) -> Option<usize> {
        self.running.iter().position(|s| *s == Some(q))
    }

    // ---- which deque is next ----

    fn pick(&self, q: &ProcQueue, high: Which, low: Which, consecutive: usize, max: usize) -> Which {
        let hq = q.deque(high);
        let lq = q.deque(low);
        if hq.is_empty() {
            return low;
        }
        if lq.is_empty() {
            return high;
        }
        let lp = lq.front().unwrap();
        let hp = hq.front().unwrap();
        let (lp_enq, lp_blocked) = {
            let r = lp.rec.borrow();
            (r.enqueue_time, r.is_blocked(lp.idx))
        };
        let hp_enq = hp.rec.borrow().enqueue_time;
        let should_consider_lp = consecutive >= max;
        let eligible = should_consider_lp && lp_enq <= hp_enq && !lp_blocked;
        if eligible { low } else { high }
    }

    pub(crate) fn which_next(&self, q: &ProcQueue) -> Which {
        let next_normal = self.pick(
            q,
            Which::Normal,
            Which::Offload,
            q.consecutive_normal,
            self.cfg.max_consecutive_normal_dispatches,
        );
        // second level: urgent vs (normal|offload)
        let hq = q.deque(Which::Urgent);
        let lq = q.deque(next_normal);
        if hq.is_empty() {
            return next_normal;
        }
        if lq.is_empty() {
            return Which::Urgent;
        }
        let lp = lq.front().unwrap();
        let hp = hq.front().unwrap();
        let (lp_enq, lp_blocked) = {
            let r = lp.rec.borrow();
            (r.enqueue_time, r.is_blocked(lp.idx))
        };
        let hp_enq = hp.rec.borrow().enqueue_time;
        let should_consider_lp = q.consecutive_urgent >= self.cfg.max_consecutive_urgent_dispatches;
        if should_consider_lp && lp_enq <= hp_enq && !lp_blocked { next_normal } else { Which::Urgent }
    }

    pub(crate) fn peek_next(&self, q: &ProcQueue) -> Option<Entry> {
        let w = self.which_next(q);
        q.deque(w).front().cloned()
    }

    pub(crate) fn is_pending_urgent(&self, q: usize) -> bool {
        let pq = self.queue(q);
        self.peek_next(pq).map(|e| e.rec.borrow().urgent).unwrap_or(false)
    }

    fn remove_next(&mut self, q: usize) -> Option<Entry> {
        let w = {
            let pq = self.queue(q);
            self.which_next(pq)
        };
        let pq = self.queue_mut(q);
        match w {
            Which::Urgent => pq.consecutive_urgent += 1,
            Which::Normal => {
                pq.consecutive_urgent = 0;
                pq.consecutive_normal += 1;
            }
            Which::Offload => {
                pq.consecutive_urgent = 0;
                pq.consecutive_normal = 0;
            }
        }
        pq.deque_mut(w).pop_front()
    }

    // ---- runnable_at ----

    /// `BroadcastProcessQueue.updateRunnableAt`.
    pub(crate) fn update_runnable_at(&mut self, q: usize) {
        if !self.queue(q).invalidated {
            return;
        }
        let next = {
            let pq = self.queue(q);
            self.peek_next(pq)
        };
        let cfg = self.cfg.clone();
        let pq = self.queue_mut(q);
        pq.invalidated = false;
        let Some(next) = next else {
            pq.runnable_at = i64::MAX;
            pq.reason = Reason::Empty;
            return;
        };
        let r = next.rec.borrow();
        let runnable_at = r.enqueue_time;
        if r.is_blocked(next.idx) {
            pq.runnable_at = i64::MAX;
            pq.reason = Reason::Blocked;
            return;
        }
        let (at, reason);
        if pq.n_foreground > pq.n_foreground_deferred {
            at = runnable_at + cfg.delay_urgent_ms;
            reason = Reason::ContainsForeground;
        } else if pq.n_interactive > 0 {
            at = runnable_at + cfg.delay_urgent_ms;
            reason = Reason::ContainsInteractive;
        } else if pq.n_instrumented > 0 {
            at = runnable_at + cfg.delay_urgent_ms;
            reason = Reason::ContainsInstrumented;
        } else if pq.proc_instrumented {
            at = runnable_at + cfg.delay_urgent_ms;
            reason = Reason::Instrumented;
        } else if pq.uid_foreground {
            at = runnable_at + cfg.delay_foreground_proc_ms;
            reason = Reason::Foreground;
        } else if pq.top {
            at = runnable_at + cfg.delay_foreground_proc_ms;
            reason = Reason::TopProcess;
        } else if pq.persistent {
            at = runnable_at + cfg.delay_persistent_proc_ms;
            reason = Reason::Persistent;
        } else if pq.n_ordered > 0 {
            at = runnable_at;
            reason = Reason::ContainsOrdered;
        } else if pq.n_alarm > 0 {
            at = runnable_at;
            reason = Reason::ContainsAlarm;
        } else if pq.n_prioritized > pq.n_prioritized_deferred {
            at = runnable_at;
            reason = Reason::ContainsPrioritized;
        } else if pq.n_manifest > 0 {
            at = runnable_at;
            reason = Reason::ContainsManifest;
        } else if pq.freezable {
            if r.defer_until_active {
                if pq.n_deferred == pq.n_enqueued {
                    at = i64::MAX;
                    reason = Reason::CachedInfiniteDefer;
                } else if r.is_foreground() {
                    at = runnable_at + cfg.delay_urgent_ms;
                    reason = Reason::ContainsForeground;
                } else if r.prioritized {
                    at = runnable_at;
                    reason = Reason::ContainsPrioritized;
                } else if r.result_to.is_some() {
                    at = runnable_at;
                    reason = Reason::ContainsResultTo;
                } else {
                    at = runnable_at + cfg.delay_cached_ms;
                    reason = Reason::Cached;
                }
            } else {
                at = runnable_at + cfg.delay_cached_ms;
                reason = Reason::Cached;
            }
        } else if pq.n_result_to > 0 {
            at = runnable_at;
            reason = Reason::ContainsResultTo;
        } else if is_core(pq.uid) {
            at = runnable_at;
            reason = Reason::CoreUid;
        } else {
            at = runnable_at + cfg.delay_normal_ms;
            reason = Reason::Normal;
        }
        pq.runnable_at = at;
        pq.reason = reason;
        if pq.pending_len() >= cfg.max_pending_broadcasts {
            // too many pending: bypass any delay
            pq.runnable_at = pq.runnable_at.min(runnable_at);
            pq.reason = Reason::MaxPending;
        }
    }

    fn should_be_deferred(&mut self, q: usize) -> bool {
        self.update_runnable_at(q);
        matches!(self.queue(q).reason, Reason::Cached | Reason::CachedInfiniteDefer)
    }

    /// Entries of `q` matching `pred`, newest last (does not mutate).
    fn collect_matching(
        &self,
        q: usize,
        pred: &mut dyn FnMut(&Record, &Target) -> bool,
    ) -> Vec<(RecRef, usize)> {
        let pq = self.queue(q);
        let mut out = Vec::new();
        for w in [Which::Normal, Which::Urgent, Which::Offload] {
            for e in pq.deque(w) {
                let r = e.rec.borrow();
                if pred(&r, &r.receivers[e.idx]) {
                    out.push((e.rec.clone(), e.idx));
                }
            }
        }
        out
    }

    /// `forEachMatchingBroadcast(pred, mBroadcastConsumerSkip, andRemove)`: skips matching pending
    /// entries. With `remove`, the entries also leave the queue. Returns whether anything matched.
    pub(crate) fn skip_matching(
        &mut self,
        env: &dyn Env,
        q: usize,
        remove: bool,
        pred: &mut dyn FnMut(&Record, &Target) -> bool,
    ) -> bool {
        let matched = self.collect_matching(q, &mut *pred);
        if matched.is_empty() {
            return false;
        }
        if remove {
            // remove exactly the matched entries (by identity of (record, idx)) from every deque
            let set: HashSet<(usize, usize)> =
                matched.iter().map(|(r, i)| (Arc::as_ptr(r) as *const u8 as usize, *i)).collect();
            let mut removed: Vec<Entry> = Vec::new();
            {
                let pq = self.queue_mut(q);
                for w in [Which::Normal, Which::Urgent, Which::Offload] {
                    let dq = pq.deque_mut(w);
                    let mut keep = VecDeque::with_capacity(dq.len());
                    for e in dq.drain(..) {
                        if set.contains(&(Arc::as_ptr(&e.rec) as *const u8 as usize, e.idx)) {
                            removed.push(e);
                        } else {
                            keep.push_back(e);
                        }
                    }
                    *dq = keep;
                }
                for e in &removed {
                    pq.on_enqueued(e, false);
                }
            }
        } else {
            self.queue_mut(q).invalidated = true;
        }
        for (rec, idx) in matched {
            self.set_delivery_state(env, None, &rec, idx, Delivery::Skipped, "mBroadcastConsumerSkip");
        }
        true
    }

    /// `updateDeferredStates` (`BroadcastProcessQueue`).
    fn update_deferred_states(&mut self, env: &dyn Env, q: usize) {
        let want = self.should_be_deferred(q);
        if self.queue(q).last_deferred_states == want {
            return;
        }
        self.queue_mut(q).last_deferred_states = want;
        if want {
            let pairs = self.collect_pending_state(q, Delivery::Pending);
            for (rec, idx) in pairs {
                self.set_delivery_state(env, None, &rec, idx, Delivery::Deferred, "mBroadcastConsumerDeferApply");
            }
        } else {
            self.clear_deferred_states_inner(env, q);
        }
        self.queue_mut(q).invalidated = true;
    }

    fn collect_pending_state(&self, q: usize, st: Delivery) -> Vec<(RecRef, usize)> {
        let pq = self.queue(q);
        let mut out = Vec::new();
        for w in [Which::Normal, Which::Urgent, Which::Offload] {
            for e in pq.deque(w) {
                if e.rec.borrow().delivery[e.idx] == st {
                    out.push((e.rec.clone(), e.idx));
                }
            }
        }
        out
    }

    fn clear_deferred_states_inner(&mut self, env: &dyn Env, q: usize) {
        let pairs = self.collect_pending_state(q, Delivery::Deferred);
        for (rec, idx) in pairs {
            // DEFERRED -> PENDING is the only transition out of a non-terminal beyond state
            self.force_pending(env, &rec, idx);
        }
    }

    /// `mBroadcastConsumerDeferClear`: setDeliveryState(PENDING) from DEFERRED.
    fn force_pending(&mut self, _env: &dyn Env, rec: &RecRef, idx: usize) {
        let mut r = rec.borrow_mut();
        if r.delivery[idx] == Delivery::Deferred {
            r.delivery[idx] = Delivery::Pending;
            // beyond_count is a high-water mark in Java and is never lowered
        }
    }

    pub(crate) fn clear_deferred_states(&mut self, env: &dyn Env, q: usize) {
        if self.queue(q).last_deferred_states {
            self.queue_mut(q).last_deferred_states = false;
            self.clear_deferred_states_inner(env, q);
            self.queue_mut(q).invalidated = true;
        }
    }

    /// `BroadcastQueueImpl.updateRunnableList`.
    pub(crate) fn update_runnable_list(&mut self, env: &dyn Env, q: usize) {
        if self.queues.get(q).map(|x| x.is_none()).unwrap_or(true) {
            return;
        }
        if self.running_index_of(q).is_some() {
            return;
        }
        self.update_deferred_states(env, q);
        self.update_runnable_at(q);
        let (at, old_key) = {
            let pq = self.queue(q);
            (pq.runnable_at, pq.runnable_key)
        };
        if at != i64::MAX {
            match old_key {
                Some(k) if k.0 == at => {}
                other => {
                    if let Some(k) = other {
                        self.runnable.remove(&(k.0, k.1, q));
                    }
                    self.runnable_seq += 1;
                    let key = (at, self.runnable_seq);
                    self.runnable.insert((key.0, key.1, q));
                    self.queue_mut(q).runnable_key = Some(key);
                }
            }
        } else if let Some(k) = old_key {
            self.runnable.remove(&(k.0, k.1, q));
            self.queue_mut(q).runnable_key = None;
        }
        // If app isn't running, and there's nothing in the queue, clean up
        let drop_it = {
            let pq = self.queue(q);
            pq.is_empty() && !pq.is_active() && !self.is_process_warm(q)
        };
        if drop_it {
            self.remove_queue(q);
        }
    }

    // ----------------------------------------------------------------------------------------
    // enqueue
    // ----------------------------------------------------------------------------------------

    /// `BroadcastQueueImpl.enqueueBroadcastLocked`.
    pub(crate) fn enqueue_broadcast(&mut self, env: &dyn Env, rec: RecRef) {
        self.stats.broadcasts_enqueued += 1;
        self.apply_delivery_group_policy(env, &rec);
        rec.borrow_mut().enqueue_time = self.now;
        let n = rec.borrow().receivers.len();
        let mut replaced: Vec<RecRef> = Vec::new();
        let mut enqueued_any = false;
        for i in 0..n {
            let (pname, uid) = {
                let r = rec.borrow();
                (r.receivers[i].process_name().to_string(), r.receivers[i].uid())
            };
            let q = self.get_or_create_queue(&pname, uid);
            if let Some(reason) = self.should_skip(env, &rec, i, true) {
                self.set_delivery_state(
                    env,
                    None,
                    &rec,
                    i,
                    Delivery::Skipped,
                    &format!("skipped by policy at enqueue: {}", reason),
                );
                // the queue may have been created only for this receiver
                self.update_runnable_list(env, q);
                continue;
            }
            enqueued_any = true;
            if let Some(rep) = self.enqueue_or_replace(env, q, &rec, i) {
                if !replaced.iter().any(|x| Arc::ptr_eq(x, &rep)) {
                    replaced.push(rep);
                }
            }
            self.update_runnable_list(env, q);
            self.dirty = true;
        }
        for r in replaced {
            let m = r.borrow().receivers.len();
            for idx in 0..m {
                if !r.borrow().delivery[idx].is_terminal() {
                    self.skip_and_cancel(env, &r, idx);
                }
            }
        }
        if n == 0 || !enqueued_any {
            self.schedule_result_to(&rec);
            self.notify_finish_broadcast(&rec);
        }
    }

    fn skip_and_cancel(&mut self, env: &dyn Env, rec: &RecRef, idx: usize) {
        self.set_delivery_state(env, None, rec, idx, Delivery::Skipped, "mBroadcastConsumerSkipAndCanceled");
        let mut r = rec.borrow_mut();
        r.result_code = 0; // Activity.RESULT_CANCELED
        r.result_data = None;
        r.result_extras = None;
    }

    fn which_for_record(r: &Record) -> Which {
        if r.urgent {
            Which::Urgent
        } else if r.is_offload() {
            Which::Offload
        } else {
            Which::Normal
        }
    }

    /// `BroadcastProcessQueue.enqueueOrReplaceBroadcast`; returns a replaced record.
    fn enqueue_or_replace(&mut self, env: &dyn Env, q: usize, rec: &RecRef, idx: usize) -> Option<RecRef> {
        let (replace_pending, group_policy_all) = {
            let r = rec.borrow();
            (
                r.is_replace_pending(),
                r.options
                    .as_ref()
                    .map(|o| o.delivery_group_policy == crate::consts::options::DELIVERY_GROUP_POLICY_ALL)
                    .unwrap_or(true),
            )
        };
        let which = Self::which_for_record(&rec.borrow());
        if replace_pending && group_policy_all {
            if let Some(old) = self.replace_in_queue(q, which, rec, idx) {
                let apply_defer = self.queue(q).last_deferred_states
                    && self.should_be_deferred(q)
                    && rec.borrow().delivery[idx] == Delivery::Pending;
                if apply_defer {
                    self.set_delivery_state(env, None, rec, idx, Delivery::Deferred, "mBroadcastConsumerDeferApply");
                }
                return Some(old);
            }
        }
        let e = Entry { rec: rec.clone(), idx, re_enqueued: false };
        {
            let pq = self.queue_mut(q);
            pq.deque_mut(which).push_back(e.clone());
            pq.on_enqueued(&e, true);
        }
        let apply_defer = self.queue(q).last_deferred_states
            && self.should_be_deferred(q)
            && rec.borrow().delivery[idx] == Delivery::Pending;
        if apply_defer {
            self.set_delivery_state(env, None, rec, idx, Delivery::Deferred, "mBroadcastConsumerDeferApply");
        }
        None
    }

    fn replace_in_queue(&mut self, q: usize, which: Which, rec: &RecRef, idx: usize) -> Option<RecRef> {
        let len = self.queue(q).deque(which).len();
        let target = rec.borrow().receivers[idx].clone();
        let mut found: Option<usize> = None;
        for pos in (0..len).rev() {
            let e = &self.queue(q).deque(which)[pos];
            if Arc::ptr_eq(&e.rec, rec) {
                break;
            }
            let t = e.rec.borrow();
            let r = rec.borrow();
            let same = r.caller_uid == t.caller_uid
                && r.user_id == t.user_id
                && r.intent.filter_equals(&t.intent, r.resolved_type.as_deref(), t.resolved_type.as_deref())
                && target.same_as(&t.receivers[e.idx])
                && t.all_receivers_pending()
                && r.matches_record(&t);
            if same {
                found = Some(pos);
                break;
            }
        }
        let pos = found?;
        let old_entry = self.queue(q).deque(which)[pos].clone();
        let old_rec = old_entry.rec.clone();
        {
            let pq = self.queue_mut(q);
            pq.on_enqueued(&old_entry, false);
        }
        let new_entry = Entry { rec: rec.clone(), idx, re_enqueued: false };
        {
            let pq = self.queue_mut(q);
            pq.deque_mut(which)[pos] = new_entry.clone();
            pq.on_enqueued(&new_entry, true);
        }
        // copyEnqueueTimeFrom
        let t = old_rec.borrow().enqueue_time;
        rec.borrow_mut().enqueue_time = t;
        Some(old_rec)
    }

    /// `applyDeliveryGroupPolicy`: only `MOST_RECENT` is implemented (keys or `filterEquals`).
    fn apply_delivery_group_policy(&mut self, env: &dyn Env, rec: &RecRef) {
        let policy = rec
            .borrow()
            .options
            .as_ref()
            .map(|o| o.delivery_group_policy)
            .unwrap_or(crate::consts::options::DELIVERY_GROUP_POLICY_ALL);
        if policy != crate::consts::options::DELIVERY_GROUP_POLICY_MOST_RECENT {
            return;
        }
        let qs: Vec<usize> = self.queue_by_key.values().copied().collect();
        for q in qs {
            if !self.alive(q) {
                continue;
            }
            let candidates = {
                let new = rec.borrow();
                let mut pred = |r: &Record, t: &Target| -> bool {
                    // identity of record is checked by the caller below
                    if r.delivery.iter().all(|d| d.is_terminal()) {
                        return false;
                    }
                    if new.caller_uid != r.caller_uid || new.user_id != r.user_id {
                        return false;
                    }
                    if !matches_delivery_group(&new, r) {
                        return false;
                    }
                    if r.ordered {
                        new.contains_all_receivers(&r.receivers)
                    } else if r.prioritized || r.result_to.is_some() {
                        new.contains_all_receivers(&r.receivers)
                    } else {
                        new.contains_receiver(t)
                    }
                };
                self.collect_matching(q, &mut pred)
            };
            if candidates.is_empty() {
                continue;
            }
            let set: HashSet<(usize, usize)> =
                candidates.iter().map(|(r, i)| (Arc::as_ptr(r) as *const u8 as usize, *i)).collect();
            let mut removed: Vec<Entry> = Vec::new();
            {
                let pq = self.queue_mut(q);
                for w in [Which::Normal, Which::Urgent, Which::Offload] {
                    let dq = pq.deque_mut(w);
                    let mut keep = VecDeque::with_capacity(dq.len());
                    for e in dq.drain(..) {
                        if !Arc::ptr_eq(&e.rec, rec) && set.contains(&(Arc::as_ptr(&e.rec) as *const u8 as usize, e.idx)) {
                            removed.push(e);
                        } else {
                            keep.push_back(e);
                        }
                    }
                    *dq = keep;
                }
                for e in &removed {
                    pq.on_enqueued(e, false);
                }
            }
            for e in removed {
                if !e.rec.borrow().delivery[e.idx].is_terminal() {
                    self.skip_and_cancel(env, &e.rec, e.idx);
                }
            }
            self.update_runnable_list(env, q);
        }
    }

    // ----------------------------------------------------------------------------------------
    // running list
    // ----------------------------------------------------------------------------------------

    /// `BroadcastQueueImpl.updateRunningListLocked`, run to a fixpoint (the Java handler re-posts
    /// the update message until nothing more can be promoted).
    pub(crate) fn update_running_list(&mut self, env: &dyn Env) {
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 10_000_000 {
                break;
            }
            self.dirty = false;
            if !self.update_running_pass(env) && !self.dirty {
                break;
            }
        }
    }

    fn update_running_pass(&mut self, env: &dyn Env) -> bool {
        let slots = self.cfg.max_running_process_queues + self.cfg.extra_running_urgent_process_queues;
        if self.running.len() < slots {
            self.running.resize(slots, None);
        }
        let used_extra = self.running_urgent_count().min(self.cfg.extra_running_urgent_process_queues);
        let mut avail: isize = self.running.len() as isize - self.running_size() as isize - used_extra as isize;
        if avail <= 0 {
            return false;
        }
        let mut progressed = false;
        let mut cursor: Option<(i64, u64, usize)> = None;
        while avail > 0 {
            let key = match cursor {
                None => self.runnable.iter().next().cloned(),
                Some(c) => self
                    .runnable
                    .range((std::ops::Bound::Excluded(c), std::ops::Bound::Unbounded))
                    .next()
                    .cloned(),
            };
            let Some(key) = key else { break };
            cursor = Some(key);
            let q = key.2;
            let (runnable_at, runnable) = {
                self.update_runnable_at(q);
                let pq = self.queue(q);
                (pq.runnable_at, pq.is_runnable())
            };
            if !runnable || runnable_at != key.0 {
                // stale position: re-sort it and keep scanning
                self.update_runnable_list(env, q);
                progressed = true;
                continue;
            }
            if self.running_size() >= self.cfg.max_running_process_queues && !self.is_pending_urgent(q) {
                continue;
            }
            if runnable_at > self.now {
                break;
            }
            self.clear_deferred_states(env, q);
            self.update_warm_process(env, q);
            let warm = self.is_process_warm(q);
            if !warm {
                if self.running_cold_start.is_none() {
                    self.running_cold_start = Some(q);
                    self.queue_mut(q).process_start_initiated = 0;
                } else if self.is_pending_cold_start_valid() {
                    continue;
                } else {
                    self.clear_invalid_pending_cold_start(env);
                    self.running_cold_start = Some(q);
                    self.queue_mut(q).process_start_initiated = 0;
                }
            }
            self.promote_to_running(q);
            progressed = true;
            let completed = if warm { self.schedule_receiver_warm(env, q) } else { self.schedule_receiver_cold(env, q) };
            if completed {
                self.demote_from_running(env, q);
            }
            avail -= 1;
        }
        self.check_pending_cold_start_validity(env);
        progressed
    }

    fn update_warm_process(&mut self, env: &dyn Env, q: usize) {
        if !self.is_process_warm(q) {
            let key = {
                let pq = self.queue(q);
                (pq.process_name.clone(), pq.uid)
            };
            let pid = self.proc_by_name.get(&key).copied();
            self.queue_mut(q).app = pid;
            self.apply_proc_state_to_queue(q, pid);
            let _ = env;
        }
    }

    fn is_pending_cold_start_valid(&self) -> bool {
        let Some(q) = self.running_cold_start else { return false };
        let pq = self.queue(q);
        if pq.process_start_initiated > 0
            && (self.now - pq.process_start_initiated) as u64 > self.cfg.pending_cold_start_abandon_ms
        {
            return false;
        }
        true
    }

    fn clear_invalid_pending_cold_start(&mut self, env: &dyn Env) {
        let Some(q) = self.running_cold_start else { return };
        let (name, uid) = {
            let pq = self.queue(q);
            (pq.process_name.clone(), pq.uid)
        };
        self.effects.push(Effect::ColdStartAbandoned { process_name: name, uid });
        let re = self.queue(q).active.as_ref().map(|e| e.re_enqueued).unwrap_or(false);
        if self.queue(q).is_active() {
            if re {
                self.finish_receiver_active(env, q, Delivery::Failure, "invalid start with re-enqueued broadcast");
            } else {
                self.re_enqueue_active(q);
            }
        }
        self.queue_mut(q).process_start_initiated = 0;
        self.running_cold_start = None;
        if self.queue(q).is_active() {
            self.demote_from_running(env, q);
        }
        self.dirty = true;
    }

    fn check_pending_cold_start_validity(&mut self, env: &dyn Env) {
        if self.running_cold_start.is_some() && !self.is_pending_cold_start_valid() {
            self.clear_invalid_pending_cold_start(env);
        }
    }

    fn re_enqueue_active(&mut self, q: usize) {
        let Some(mut e) = self.queue(q).active.clone() else { return };
        e.re_enqueued = true;
        let which = Self::which_for_record(&e.rec.borrow());
        let pq = self.queue_mut(q);
        pq.deque_mut(which).push_front(e.clone());
        pq.on_enqueued(&e, true);
    }

    fn promote_to_running(&mut self, q: usize) {
        let slot = self.running.iter().position(|s| s.is_none()).expect("free running slot");
        self.running[slot] = Some(q);
        if let Some(k) = self.queue_mut(q).runnable_key.take() {
            self.runnable.remove(&(k.0, k.1, q));
        }
        self.make_active_next_pending(q);
    }

    fn make_active_next_pending(&mut self, q: usize) {
        let e = self.remove_next(q).expect("promoted queue has a pending broadcast");
        let assumed = e.rec.borrow().is_assumed_delivered(e.idx);
        {
            let pq = self.queue_mut(q);
            pq.on_enqueued(&e, false);
            pq.active = Some(e);
            pq.active_count_since_idle += 1;
            if assumed {
                pq.active_assumed_count_since_idle += 1;
            }
            pq.active_via_cold_start = false;
        }
    }

    pub(crate) fn demote_from_running(&mut self, env: &dyn Env, q: usize) {
        if !self.queue(q).is_active() {
            return;
        }
        {
            let pq = self.queue_mut(q);
            pq.active = None;
            pq.active_count_since_idle = 0;
            pq.active_assumed_count_since_idle = 0;
            pq.active_via_cold_start = false;
            pq.invalidated = true;
        }
        if let Some(i) = self.running_index_of(q) {
            self.running[i] = None;
        }
        self.update_runnable_list(env, q);
        self.dirty = true;
    }

    // ----------------------------------------------------------------------------------------
    // scheduling
    // ----------------------------------------------------------------------------------------

    fn schedule_receiver_cold(&mut self, env: &dyn Env, q: usize) -> bool {
        self.queue_mut(q).active_via_cold_start = true;
        let e = self.queue(q).active.clone().expect("active");
        let target = e.rec.borrow().receivers[e.idx].clone();
        let info = match &target {
            Target::Reg(_) => {
                // Ignore registered receivers from a previous PID
                self.running_cold_start = None;
                self.finish_receiver_active(env, q, Delivery::Skipped, "BroadcastFilter for cold app");
                return true;
            }
            Target::Man { info, .. } => info.clone(),
        };
        if let Some(reason) = self.should_skip_receiver(env, q, &e.rec, e.idx) {
            self.running_cold_start = None;
            self.finish_receiver_active(env, q, Delivery::Skipped, &reason);
            return true;
        }
        let (flags, action, boot_upgrade, latency, bid) = {
            let r = e.rec.borrow();
            (
                r.intent.flags | crate::consts::flags::FLAG_FROM_BACKGROUND,
                r.intent.action.clone(),
                r.intent.flags & crate::consts::flags::FLAG_RECEIVER_BOOT_UPGRADE != 0,
                r.options.as_ref().map(|o| o.temporary_app_allowlist_duration_ms > 0).unwrap_or(false),
                r.id,
            )
        };
        self.effects.push(Effect::StartProcess(StartProcess {
            broadcast: bid,
            process_name: info.process_name.clone(),
            uid: info.uid,
            component: info.component.clone(),
            intent_flags: flags,
            intent_action: action,
            allow_while_booting: boot_upgrade,
            latency_sensitive: latency,
            receiver: info,
        }));
        self.queue_mut(q).process_start_initiated = self.now.max(1);
        false
    }

    /// `scheduleReceiverWarmLocked`; true when the queue finished and can be demoted.
    pub(crate) fn schedule_receiver_warm(&mut self, env: &dyn Env, q: usize) -> bool {
        while self.queue(q).is_active() {
            let e = self.queue(q).active.clone().unwrap();
            {
                let mut r = e.rec.borrow_mut();
                if r.terminal_count == 0 {
                    r.dispatch_time = self.now.max(1);
                }
            }
            match self.should_skip_receiver(env, q, &e.rec, e.idx) {
                None => {
                    if self.dispatch_receivers(env, q, &e.rec, e.idx) {
                        return false;
                    }
                }
                Some(reason) => self.finish_receiver_active(env, q, Delivery::Skipped, &reason),
            }
            if self.should_retire(q) {
                break;
            }
            self.make_active_next_pending(q);
        }
        true
    }

    fn should_retire(&mut self, q: usize) -> bool {
        self.update_runnable_at(q);
        let pq = self.queue(q);
        let retire = if is_core(pq.uid) {
            let non_blocking = pq.active_assumed_count_since_idle;
            let blocking = pq.active_count_since_idle - pq.active_assumed_count_since_idle;
            blocking >= self.cfg.max_core_running_blocking_broadcasts
                || non_blocking >= self.cfg.max_core_running_non_blocking_broadcasts
        } else {
            pq.active_count_since_idle >= self.cfg.max_running_active_broadcasts
        };
        !pq.is_runnable() || !self.is_process_warm(q) || retire
    }

    /// `dispatchReceivers`; true when blocking (we wait for `finishReceiver`).
    fn dispatch_receivers(&mut self, env: &dyn Env, q: usize, rec: &RecRef, idx: usize) -> bool {
        let app_pid = self.queue(q).app.expect("warm queue has a process");
        let (assume, exempt, fg, bid) = {
            let r = rec.borrow();
            (r.is_assumed_delivered(idx), r.timeout_exempt, r.is_foreground(), r.id)
        };
        if self.cfg.processes_ready && !exempt && !assume {
            let t = if fg { self.cfg.fg_timeout_ms } else { self.cfg.bg_timeout_ms } as i64;
            self.set_timeout(q, self.now + t);
        } else {
            self.clear_timeout(q);
        }
        // temporary allowlist
        let allow = rec.borrow().options.as_ref().and_then(|o| {
            if o.temporary_app_allowlist_duration_ms > 0 {
                Some((o.temporary_app_allowlist_duration_ms, o.temporary_app_allowlist_reason))
            } else {
                None
            }
        });
        if let Some((d, reason)) = allow {
            let uid = self.queue(q).uid;
            self.effects.push(Effect::TempAllowlist { uid, duration_ms: d, reason: format!("broadcast {} reason {}", bid, reason) });
        }
        self.set_delivery_state(env, Some(q), rec, idx, Delivery::Scheduled, "scheduleReceiverWarmLocked");
        self.stats.deliveries_scheduled += 1;
        let (app_thread, proc_state) = {
            let p = self.procs.get(&app_pid).expect("proc");
            (p.info.app_thread, p.state.reported_proc_state)
        };
        let r = rec.borrow();
        let share = r.share_identity();
        let sent_uid = if share { r.caller_uid } else { INVALID_UID };
        let sent_pkg = if share { r.caller_package.clone() } else { None };
        let target = r.receivers[idx].clone();
        match target {
            Target::Reg(f) => {
                let intent = r.intent.clone();
                self.effects.push(Effect::DeliverToRegistered(RegisteredDelivery {
                    broadcast: r.id,
                    pid: app_pid,
                    app_thread,
                    receiver: f.receiver,
                    intent,
                    result_code: r.result_code,
                    result_data: r.result_data.clone(),
                    result_extras: r.result_extras.clone(),
                    ordered: r.ordered,
                    sticky: r.initial_sticky,
                    assume_delivered: assume,
                    sending_user: r.user_id,
                    process_state: proc_state,
                    sent_from_uid: sent_uid,
                    sent_from_package: sent_pkg,
                }));
                drop(r);
                if assume {
                    self.finish_receiver_active(env, q, Delivery::Delivered, "assuming delivered");
                    return false;
                }
                true
            }
            Target::Man { info, .. } => {
                let mut intent = r.intent.clone();
                intent.component = Some(info.component.clone());
                self.effects.push(Effect::DeliverToManifest(ManifestDelivery {
                    broadcast: r.id,
                    pid: app_pid,
                    app_thread,
                    receiver: info.clone(),
                    intent,
                    result_code: r.result_code,
                    result_data: r.result_data.clone(),
                    result_extras: r.result_extras.clone(),
                    ordered: r.ordered,
                    assume_delivered: false,
                    sending_user: r.user_id,
                    process_state: proc_state,
                    sent_from_uid: sent_uid,
                    sent_from_package: sent_pkg,
                }));
                // the process hosts the receiver's package from now on (notifyScheduleReceiver)
                drop(r);
                if let Some(p) = self.procs.get_mut(&app_pid) {
                    if !p.info.packages.iter().any(|x| x == &info.component.package) {
                        p.info.packages.push(info.component.package.clone());
                    }
                }
                true
            }
        }
    }

    fn set_timeout(&mut self, q: usize, deadline: i64) {
        self.clear_timeout(q);
        self.queue_mut(q).timeout_deadline = Some(deadline);
        self.timeouts.insert((deadline, q));
    }

    fn clear_timeout(&mut self, q: usize) {
        if let Some(d) = self.queue_mut(q).timeout_deadline.take() {
            self.timeouts.remove(&(d, q));
        }
    }

    /// `finishReceiverActiveLocked`.
    pub(crate) fn finish_receiver_active(&mut self, env: &dyn Env, q: usize, st: Delivery, reason: &str) {
        let Some(e) = self.queue(q).active.clone() else { return };
        self.clear_timeout(q);
        self.set_delivery_state(env, Some(q), &e.rec, e.idx, st, reason);
        if st == Delivery::Timeout {
            self.stats.timeouts += 1;
            let app = self.queue(q).app;
            let debugging = app.and_then(|p| self.procs.get(&p)).map(|p| p.state.debugging).unwrap_or(false);
            let mut r = e.rec.borrow_mut();
            r.anr_count += 1;
            if let (Some(pid), false) = (app, debugging) {
                let target = r.receivers[e.idx].clone();
                let (package, class) = match &target {
                    Target::Reg(f) => (f.package.clone(), None),
                    Target::Man { info, .. } => (info.component.package.clone(), Some(info.component.class.clone())),
                };
                let fg = r.is_foreground();
                self.effects.push(Effect::Anr(Anr {
                    broadcast: r.id,
                    pid,
                    uid: self.queue(q).uid,
                    process_name: self.queue(q).process_name.clone(),
                    package,
                    class_name: class,
                    intent_action: r.intent.action.clone(),
                    timeout_ms: if fg { self.cfg.fg_timeout_ms } else { self.cfg.bg_timeout_ms },
                    foreground: fg,
                }));
            }
        }
    }

    /// `BroadcastQueueImpl.setDeliveryState`.
    pub(crate) fn set_delivery_state(
        &mut self,
        env: &dyn Env,
        _q: Option<usize>,
        rec: &RecRef,
        idx: usize,
        new: Delivery,
        reason: &str,
    ) {
        let res = rec.borrow_mut().apply_delivery_state(idx, new);
        let Some((beyond_changed, old_beyond)) = res else { return };
        if new.is_terminal() {
            let (bid, desc) = {
                let r = rec.borrow();
                (r.id, r.receivers[idx].desc())
            };
            match new {
                Delivery::Skipped => {
                    self.stats.skipped += 1;
                    self.effects.push(Effect::Skipped(Skipped { broadcast: bid, receiver: desc, reason: reason.to_string() }));
                }
                Delivery::Failure => {
                    self.stats.failures += 1;
                    self.effects.push(Effect::Skipped(Skipped {
                        broadcast: bid,
                        receiver: desc,
                        reason: format!("failure: {}", reason),
                    }));
                }
                _ => {}
            }
            let all = {
                let r = rec.borrow();
                r.terminal_count == r.receivers.len()
            };
            if all {
                self.notify_finish_broadcast(rec);
            }
        }
        if beyond_changed {
            let (all_beyond, ordered, prioritized) = {
                let r = rec.borrow();
                (r.beyond_count == r.receivers.len(), r.ordered, r.prioritized)
            };
            if all_beyond {
                self.schedule_result_to(rec);
            }
            if ordered || prioritized {
                // Our terminal state here might be enough for another process blocked on us to now
                // be runnable. Receivers of an ordered broadcast unblock strictly in order, so
                // only the ones from the old high-water mark up to the new one can have changed.
                let mut touched: Vec<(String, i32)> = Vec::new();
                {
                    let r = rec.borrow();
                    for i in old_beyond..r.receivers.len() {
                        if ordered && r.blocked_until_beyond[i] as i64 > r.beyond_count as i64 {
                            break;
                        }
                        if !r.delivery[i].is_terminal() || i == idx {
                            touched.push((r.receivers[i].process_name().to_string(), r.receivers[i].uid()));
                        }
                    }
                }
                for key in touched {
                    if let Some(&oq) = self.queue_by_key.get(&key) {
                        self.queue_mut(oq).invalidated = true;
                        self.update_runnable_list(env, oq);
                    }
                }
                self.dirty = true;
            }
        }
    }

    fn notify_finish_broadcast(&mut self, rec: &RecRef) {
        let mut r = rec.borrow_mut();
        if r.completed {
            return;
        }
        r.completed = true;
        self.effects.push(Effect::BroadcastCompleted {
            broadcast: r.id,
            action: r.intent.action.clone(),
            user: r.user_id,
        });
    }

    /// `scheduleResultTo`: deliver the final result to the sender (once).
    pub(crate) fn schedule_result_to(&mut self, rec: &RecRef) {
        let (rt, fin) = {
            let mut r = rec.borrow_mut();
            let Some(rt) = r.result_to.take() else { return };
            let share = r.share_identity();
            let pid = rt.app;
            (
                rt,
                (
                    r.id,
                    r.intent.clone(),
                    r.result_code,
                    r.result_data.clone(),
                    r.result_extras.clone(),
                    r.initial_sticky,
                    r.user_id,
                    if share { r.caller_uid } else { INVALID_UID },
                    if share { r.caller_package.clone() } else { None },
                    pid,
                ),
            )
        };
        let (bid, intent, code, data, extras, sticky, user, suid, spkg, pid) = fin;
        match pid {
            Some(pid) => {
                let Some(p) = self.procs.get(&pid) else { return };
                let (thread, state) = (p.info.app_thread, p.state.reported_proc_state);
                self.effects.push(Effect::FinishedBroadcast(FinishedBroadcast {
                    broadcast: Some(bid),
                    pid: Some(pid),
                    app_thread: Some(thread),
                    result_to: rt.receiver,
                    intent,
                    result_code: code,
                    result_data: data,
                    result_extras: extras,
                    canceled: false,
                    sticky,
                    sending_user: user,
                    process_state: state,
                    sent_from_uid: suid,
                    sent_from_package: spkg,
                }));
            }
            None => {
                self.effects.push(Effect::FinishedBroadcast(FinishedBroadcast {
                    broadcast: Some(bid),
                    pid: None,
                    app_thread: None,
                    result_to: rt.receiver,
                    intent,
                    result_code: code,
                    result_data: data,
                    result_extras: extras,
                    canceled: false,
                    sticky,
                    sending_user: user,
                    process_state: -1,
                    sent_from_uid: suid,
                    sent_from_package: spkg,
                }));
            }
        }
    }

    /// `scheduleCanceledResultTo`.
    pub(crate) fn schedule_canceled_result_to(&mut self, rt: Option<ResultTo>, intent: &Intent, user: i32, share_uid: i32, share_pkg: Option<String>) {
        let Some(rt) = rt else { return };
        let (pid, thread, state) = match rt.app.and_then(|p| self.procs.get(&p).map(|x| (p, x))) {
            Some((p, proc_)) => (Some(p), Some(proc_.info.app_thread), proc_.state.reported_proc_state),
            None if rt.app.is_none() => (None, None, -1),
            None => return,
        };
        self.effects.push(Effect::FinishedBroadcast(FinishedBroadcast {
            broadcast: None,
            pid,
            app_thread: thread,
            result_to: rt.receiver,
            intent: intent.clone(),
            result_code: 0,
            result_data: None,
            result_extras: None,
            canceled: true,
            sticky: false,
            sending_user: user,
            process_state: state,
            sent_from_uid: share_uid,
            sent_from_package: share_pkg,
        }));
    }

    // ----------------------------------------------------------------------------------------
    // finishReceiver, timeouts, tick
    // ----------------------------------------------------------------------------------------

    /// `IActivityManager.finishReceiver(who, resultCode, resultData, map, abortBroadcast, flags)`:
    /// the app finished handling the receiver it was given (`who` is its `IApplicationThread`).
    pub fn finish_receiver(
        &mut self,
        env: &dyn Env,
        now: u64,
        who: BinderId,
        result_code: i32,
        result_data: Option<String>,
        result_extras: Option<Bundle>,
        result_abort: bool,
        _flags: i32,
    ) -> Vec<Effect> {
        self.begin(now);
        if let Some(&pid) = self.proc_by_thread.get(&who) {
            self.finish_receiver_locked(env, pid, result_code, result_data, result_extras, result_abort);
        }
        self.finish(env)
    }

    fn finish_receiver_locked(
        &mut self,
        env: &dyn Env,
        pid: Pid,
        result_code: i32,
        result_data: Option<String>,
        result_extras: Option<Bundle>,
        result_abort: bool,
    ) -> bool {
        let Some(proc_) = self.procs.get(&pid) else { return false };
        let key = (proc_.info.process_name.clone(), proc_.info.uid);
        let Some(&q) = self.queue_by_key.get(&key) else { return false };
        if !self.queue(q).is_active() {
            return false;
        }
        let e = self.queue(q).active.clone().unwrap();
        {
            let mut r = e.rec.borrow_mut();
            if r.ordered {
                r.result_code = result_code;
                r.result_data = result_data;
                r.result_extras = result_extras;
                if !r.is_no_abort() {
                    r.result_abort = result_abort;
                }
            }
        }
        // To ensure that "beyond" high-water marks are updated in a monotonic way, we finish this
        // receiver before possibly skipping any remaining aborted receivers
        self.finish_receiver_active(env, q, Delivery::Delivered, "remote app");
        let (aborted, n) = {
            let r = e.rec.borrow();
            (r.result_abort, r.receivers.len())
        };
        if aborted {
            for i in e.idx + 1..n {
                self.set_delivery_state(env, None, &e.rec, i, Delivery::Skipped, "resultAbort");
            }
        }
        if self.should_retire(q) {
            self.demote_from_running(env, q);
            return true;
        }
        self.make_active_next_pending(q);
        if self.schedule_receiver_warm(env, q) {
            self.demote_from_running(env, q);
            return true;
        }
        false
    }

    /// Fires due timers and promotes queues whose `runnable_at` has come.
    pub fn tick(&mut self, env: &dyn Env, now: u64) -> Vec<Effect> {
        self.begin(now);
        loop {
            let due = self.timeouts.iter().next().cloned();
            match due {
                Some((deadline, q)) if deadline <= self.now => {
                    self.timeouts.remove(&(deadline, q));
                    self.queue_mut(q).timeout_deadline = None;
                    if self.queue(q).is_active() {
                        self.finish_receiver_active(env, q, Delivery::Timeout, "deliveryTimeoutLocked");
                        self.demote_from_running(env, q);
                    }
                }
                _ => break,
            }
        }
        self.dirty = true;
        self.finish(env)
    }

    /// The earliest time (ms) at which `tick` has something to do, if any.
    pub fn next_wakeup(&self) -> Option<u64> {
        let mut best: Option<i64> = None;
        let mut consider = |t: i64| {
            best = Some(best.map_or(t, |b| b.min(t)));
        };
        if let Some((d, _)) = self.timeouts.iter().next() {
            consider(*d);
        }
        if let Some((at, _, _)) = self.runnable.iter().next() {
            consider(*at);
        }
        if let Some(q) = self.running_cold_start {
            let s = self.queue(q).process_start_initiated;
            if s > 0 {
                consider(s + self.cfg.pending_cold_start_abandon_ms as i64 + 1);
            }
        }
        best.map(|b| b.max(0) as u64)
    }

    /// No pending, running or cold-starting work (a `waitForIdle` check).
    pub fn is_idle(&self) -> bool {
        self.queues.iter().flatten().all(|q| q.is_empty() && !q.is_active())
    }

    /// Number of receivers still queued across all processes.
    pub fn pending_receivers(&self) -> usize {
        self.queues.iter().flatten().map(|q| q.pending_len() + usize::from(q.is_active())).sum()
    }

    pub fn running_queues(&self) -> usize {
        self.running_size()
    }

    /// Package-manager changes (install, enable/disable, uninstall) invalidate the receiver index.
    pub fn package_changed(&mut self, user: Option<UserId>) {
        match user {
            Some(u) => {
                self.manifest_index.remove(&u);
            }
            None => self.manifest_index.clear(),
        }
    }

    /// `cleanupDisabledPackageReceiversLocked`: skip pending manifest deliveries of a disabled or
    /// removed package (optionally only the given classes), or of a whole user when `package` is None.
    pub fn cleanup_disabled_package_receivers(
        &mut self,
        env: &dyn Env,
        now: u64,
        package: Option<&str>,
        classes: Option<&[String]>,
        user: UserId,
    ) -> Vec<Effect> {
        self.begin(now);
        let qs: Vec<usize> = self.queue_by_key.values().copied().collect();
        for q in qs {
            if !self.alive(q) {
                continue;
            }
            let uid = self.queue(q).uid;
            if package.is_none() && user != USER_ALL && user_id(uid) != user {
                continue;
            }
            if package.is_some() && user != USER_ALL && user_id(uid) != user {
                continue;
            }
            let pkg = package.map(|s| s.to_string());
            let classes: Option<Vec<String>> = classes.map(|c| c.to_vec());
            let did = self.skip_matching(env, q, true, &mut |_, t| match (&pkg, &classes, t) {
                (Some(p), Some(cl), Target::Man { info, .. }) => &info.component.package == p && cl.contains(&info.component.class),
                (Some(_), Some(_), _) => false,
                (Some(p), None, t) => t.package() == p,
                (None, _, _) => true,
            });
            if did {
                self.update_runnable_list(env, q);
                self.dirty = true;
            }
        }
        self.finish(env)
    }

    /// A multi-line description of the queues (for `dumpsys activity broadcasts`).
    pub fn dump(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("rbbcast: now={} running={} runnable={}\n", self.now, self.running_size(), self.runnable.len()));
        for (i, q) in self.queues.iter().enumerate() {
            if let Some(q) = q {
                s.push_str(&format!(
                    "  queue#{} {}/{} app={:?} pending={} active={} runnableAt={} reason={:?}\n",
                    i,
                    q.process_name,
                    q.uid,
                    q.app,
                    q.pending_len(),
                    q.is_active(),
                    q.runnable_at,
                    q.reason
                ));
            }
        }
        s
    }
}

/// `BroadcastRecord.matchesDeliveryGroup` (keys only; the matching-filter variant is not modelled).
fn matches_delivery_group(new: &Record, old: &Record) -> bool {
    let key = |r: &Record| -> Option<(String, String)> {
        let o = r.options.as_ref()?;
        match (&o.delivery_group_namespace, &o.delivery_group_key) {
            (Some(n), Some(k)) => Some((n.clone(), k.clone())),
            _ => None,
        }
    };
    let (nk, ok) = (key(new), key(old));
    if nk.is_none() && ok.is_none() {
        return new.intent.filter_equals(&old.intent, new.resolved_type.as_deref(), old.resolved_type.as_deref());
    }
    nk == ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::Filter;

    fn man(pkg: &str, prio: i32, scoped: bool) -> Target {
        let mut r = ReceiverInfo::new(pkg, "R", 10001);
        r.limit_priority_scope = scoped;
        r.filters.push(Filter::for_action("A").priority(prio));
        Target::Man { info: Arc::new(r), priority: prio }
    }

    #[test]
    fn blocked_counts_for_ordered_are_the_index() {
        let rs = vec![man("a", 1, true), man("b", 1, true), man("c", 1, true)];
        assert_eq!(calculate_blocked_until_beyond(&rs, true), vec![0, 1, 2]);
    }

    #[test]
    fn nothing_is_blocked_when_every_app_has_scoped_priorities() {
        let rs = vec![man("a", 10, true), man("b", 10, true), man("c", 5, true)];
        let b = calculate_blocked_until_beyond(&rs, false);
        assert_eq!(b, vec![-1, -1, -1]);
        assert!(!is_prioritized(&b, false));
    }

    #[test]
    fn a_legacy_app_waits_for_the_tranche_before_it() {
        let rs = vec![man("a", 10, true), man("b", 10, true), man("c", 5, false), man("d", 5, true)];
        let b = calculate_blocked_until_beyond(&rs, false);
        assert_eq!(b, vec![0, 0, 2, 0]);
        assert!(is_prioritized(&b, false));
    }

    #[test]
    fn single_tranche_is_unconstrained_even_with_legacy_apps() {
        let rs = vec![man("a", 5, false), man("b", 5, true)];
        assert_eq!(calculate_blocked_until_beyond(&rs, false), vec![-1, -1]);
    }

    #[test]
    fn delivery_state_helper_tracks_the_beyond_high_water_mark() {
        let rec = |n: usize| Record {
            id: 1,
            intent: Intent::new("A"),
            resolved_type: None,
            caller_pid: 0,
            caller_uid: 1000,
            caller_package: None,
            caller_instant_app: false,
            caller_instrumented: false,
            caller_target_sdk: 36,
            real_calling_uid: 1000,
            required_permissions: vec![],
            excluded_permissions: vec![],
            excluded_packages: vec![],
            app_op: -1,
            options: None,
            receivers: (0..n).map(|i| man(&format!("p{}", i), 0, true)).collect(),
            delivery: vec![Delivery::Pending; n],
            blocked_until_beyond: vec![-1; n],
            result_to: None,
            result_code: 0,
            result_data: None,
            result_extras: None,
            result_abort: false,
            ordered: false,
            sticky: false,
            initial_sticky: false,
            prioritized: false,
            urgent: false,
            defer_until_active: false,
            user_id: 0,
            original_sticky_calling_uid: -1,
            timeout_exempt: false,
            beyond_count: 0,
            terminal_count: 0,
            enqueue_time: 0,
            dispatch_time: 0,
            anr_count: 0,
            completed: false,
        };
        let mut r = rec(3);
        // finishing receiver 1 first does not move the mark: receiver 0 is still pending
        assert_eq!(r.apply_delivery_state(1, Delivery::Delivered), Some((false, 0)));
        assert_eq!(r.beyond_count, 0);
        // finishing 0 pulls it past both
        assert_eq!(r.apply_delivery_state(0, Delivery::Skipped), Some((true, 0)));
        assert_eq!(r.beyond_count, 2);
        // deferred counts as beyond but is not terminal
        assert_eq!(r.apply_delivery_state(2, Delivery::Deferred), Some((true, 2)));
        assert_eq!(r.beyond_count, 3);
        assert_eq!(r.terminal_count, 2);
        // terminal states are final, repeats are no-ops
        assert_eq!(r.apply_delivery_state(0, Delivery::Delivered), None);
        assert_eq!(r.apply_delivery_state(2, Delivery::Deferred), None);
    }
}
