//! `ProcessManager`: the container for every table plus the scheduler of timeouts.
//!
//! Behaviour is split over several `impl ProcessManager` blocks:
//! `lifecycle.rs` (ProcessList / AMS attach & death), `oom.rs` (OomAdjuster, uids, freezer),
//! `services.rs` (ActiveServices), `providers.rs` (ContentProviderHelper).
//!
//! Calling convention: every public mutator takes `now` (uptime ms, must not go backwards),
//! appends [`Effect`]s to an internal queue and, before returning, recomputes oom_adj for all
//! processes (the real AMS does this incrementally via `updateOomAdjLocked`; recomputing is
//! observably equivalent because the result is a pure function of the state, and it only emits
//! `SetOomAdj`/`SetSchedGroup`/uid-change effects for values that changed).

use std::collections::{BTreeMap, BTreeSet};

use crate::config::Config;
use crate::consts::*;
use crate::effects::*;
use crate::process::*;
use crate::records::*;
use crate::traits::*;
use crate::types::*;

/// Why a timer exists.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimerKind {
    /// `PROC_START_TIMEOUT_MSG`.
    ProcStart(ProcId, u64),
    /// `BIND_APPLICATION_TIMEOUT_*_MSG`.
    BindApp(ProcId, u64),
    /// `SERVICE_TIMEOUT_MSG`: a service callback is taking too long in this process.
    ServiceExec(ProcId),
    /// `SERVICE_FOREGROUND_TIMEOUT_MSG`.
    ServiceFg(ServiceId),
    /// `SERVICE_FOREGROUND_TIMEOUT_ANR_MSG` (after the service was stopped).
    ServiceFgAnr(ProcId, ServiceId),
    /// `ServiceRecord.restarter`.
    ServiceRestart(ServiceId),
    /// `CONTENT_PROVIDER_PUBLISH_TIMEOUT_MSG`.
    ProviderPublish(ProcId),
    /// `WAIT_FOR_CONTENT_PROVIDER_TIMEOUT_MSG`.
    ProviderWait(ProviderId),
    /// `IDLE_UIDS_MSG`.
    IdleUids,
    /// The freezer debounce for a process (`CachedAppOptimizer.freezeAppAsyncLSP`).
    Freeze(ProcId),
    /// Time-based oom_adj re-evaluation (`mFollowUpUpdateSet`).
    OomFollowUp,
    /// `decProviderCountLocked(.., enforceDelay)`: the delayed (5 s) final release of a provider
    /// connection (`removeContentProvider`).
    ProviderRemoval(ProviderConnId, bool),
}

#[derive(Debug, Clone)]
pub struct Timer {
    pub at: Millis,
    pub seq: u64,
    pub kind: TimerKind,
}

/// Crash-loop record (`AppErrors.BadProcessInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadProcessInfo {
    pub time: Millis,
    pub short_msg: String,
    pub long_msg: String,
}

/// Summary row for `ActivityManager.getRunningAppProcesses`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningAppProcess {
    pub proc: ProcId,
    pub pid: Pid,
    pub uid: Uid,
    pub process_name: String,
    pub packages: Vec<String>,
    pub importance: i32,
    pub adj: i32,
    pub proc_state: i32,
    pub is_cached: bool,
}

pub struct ProcessManager {
    pub(crate) cfg: Config,
    pub(crate) pkgs: Box<dyn PackageInfoSource>,
    pub(crate) perms: Box<dyn PermissionSource>,
    pub(crate) out: Vec<Effect>,
    pub(crate) now: Millis,

    // ---- ProcessList ----
    pub(crate) procs: BTreeMap<ProcId, ProcessRecord>,
    pub(crate) next_proc: u32,
    pub(crate) by_name: BTreeMap<(String, Uid), ProcId>,
    pub(crate) by_pid: BTreeMap<Pid, ProcId>,
    pub(crate) pending_starts: BTreeMap<u64, ProcId>,
    pub(crate) start_seq_counter: u64,
    pub(crate) uids: BTreeMap<Uid, UidRecord>,
    pub(crate) lru_counter: u64,
    pub(crate) isolated_uids_in_use: BTreeSet<Uid>,
    pub(crate) bad: BTreeMap<(String, Uid), BadProcessInfo>,
    pub(crate) crash_times: BTreeMap<(String, Uid), Millis>,
    pub(crate) crash_counts: BTreeMap<(String, Uid), (Millis, u32)>,
    pub(crate) pending_top_uids: BTreeSet<Uid>,
    /// `WebViewZygote.getPackageName()` while the WebView zygote runs: isolated services of this package are forked from it.
    pub(crate) webview_zygote_package: Option<String>,

    // ---- global inputs ----
    pub(crate) top_app: Option<ProcId>,
    pub(crate) awake: bool,
    pub(crate) adj_seq: u64,
    /// Set when an oom update changed state that needs another round (idle uid stopped services).
    pub(crate) rerun_oom: bool,

    // ---- timers ----
    pub(crate) timers: Vec<Timer>,
    pub(crate) timer_seq: u64,

    // ---- ActiveServices ----
    pub(crate) next_service: u32,
    pub(crate) next_binding: u32,
    pub(crate) next_conn: u32,
    pub(crate) services: BTreeMap<ServiceId, ServiceRecord>,
    pub(crate) services_by_name: BTreeMap<(UserId, ComponentName), ServiceId>,
    pub(crate) bindings: BTreeMap<BindingId, IntentBindRecord>,
    pub(crate) conns: BTreeMap<ConnId, ConnectionRecord>,
    /// `mServiceConnections`: connections by the client's `IServiceConnection` binder.
    pub(crate) conns_by_handle: BTreeMap<ConnHandle, Vec<ConnId>>,
    pub(crate) pending_services: Vec<ServiceId>,
    pub(crate) restarting_services: Vec<ServiceId>,
    pub(crate) destroying_services: Vec<ServiceId>,
    pub(crate) bind_seq_counter: i64,

    // ---- providers ----
    pub(crate) next_provider: u32,
    pub(crate) next_pconn: u32,
    pub(crate) providers: BTreeMap<ProviderId, ProviderRecord>,
    pub(crate) provider_by_name: BTreeMap<(UserId, String), ProviderId>,
    pub(crate) provider_by_class: BTreeMap<(UserId, ComponentName), ProviderId>,
    pub(crate) pconns: BTreeMap<ProviderConnId, ProviderConnection>,
    pub(crate) launching_providers: Vec<ProviderId>,
}

impl ProcessManager {
    pub fn new(
        cfg: Config,
        pkgs: Box<dyn PackageInfoSource>,
        perms: Box<dyn PermissionSource>,
    ) -> Self {
        Self {
            cfg,
            pkgs,
            perms,
            out: Vec::new(),
            now: 0,
            procs: BTreeMap::new(),
            next_proc: 1,
            by_name: BTreeMap::new(),
            by_pid: BTreeMap::new(),
            pending_starts: BTreeMap::new(),
            start_seq_counter: 0,
            uids: BTreeMap::new(),
            lru_counter: 0,
            isolated_uids_in_use: BTreeSet::new(),
            bad: BTreeMap::new(),
            crash_times: BTreeMap::new(),
            crash_counts: BTreeMap::new(),
            pending_top_uids: BTreeSet::new(),
            webview_zygote_package: None,
            top_app: None,
            awake: true,
            adj_seq: 0,
            rerun_oom: false,
            timers: Vec::new(),
            timer_seq: 0,
            next_service: 1,
            next_binding: 1,
            next_conn: 1,
            services: BTreeMap::new(),
            services_by_name: BTreeMap::new(),
            bindings: BTreeMap::new(),
            conns: BTreeMap::new(),
            conns_by_handle: BTreeMap::new(),
            pending_services: Vec::new(),
            restarting_services: Vec::new(),
            destroying_services: Vec::new(),
            bind_seq_counter: 0,
            next_provider: 1,
            next_pconn: 1,
            providers: BTreeMap::new(),
            provider_by_name: BTreeMap::new(),
            provider_by_class: BTreeMap::new(),
            pconns: BTreeMap::new(),
            launching_providers: Vec::new(),
        }
    }

    // ================= effect queue =================

    /// Drain the queued effects (in emission order).
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.out)
    }

    pub(crate) fn emit(&mut self, e: Effect) {
        self.out.push(e);
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.cfg
    }
    pub fn now(&self) -> Millis {
        self.now
    }

    // ================= call framing =================

    /// Run one public operation: advance the clock, run `f`, recompute oom_adj.
    pub(crate) fn op<R>(&mut self, now: Millis, f: impl FnOnce(&mut Self) -> R) -> R {
        if now > self.now {
            self.now = now;
        }
        let r = f(self);
        for _ in 0..4 {
            self.rerun_oom = false;
            self.update_oom_adj_all();
            if !self.rerun_oom {
                break;
            }
        }
        r
    }

    // ================= timers =================

    pub(crate) fn schedule(&mut self, kind: TimerKind, at: Millis) {
        self.cancel(&kind);
        self.timer_seq += 1;
        self.timers.push(Timer { at, seq: self.timer_seq, kind });
    }
    pub(crate) fn cancel(&mut self, kind: &TimerKind) {
        self.timers.retain(|t| &t.kind != kind);
    }
    pub(crate) fn has_timer(&self, kind: &TimerKind) -> bool {
        self.timers.iter().any(|t| &t.kind == kind)
    }

    /// Earliest pending timeout, for the Host's event loop (`None` when nothing is pending).
    pub fn next_deadline(&self) -> Option<Millis> {
        self.timers.iter().map(|t| t.at).min()
    }

    /// Fire every timer that is due at `now` (in deadline order). Call when the clock reaches
    /// `next_deadline()`; harmless to call more often.
    pub fn tick(&mut self, now: Millis) {
        self.op(now, |m| {
            loop {
                let now = m.now;
                let due = m
                    .timers
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.at <= now)
                    .min_by_key(|(_, t)| (t.at, t.seq))
                    .map(|(i, _)| i);
                match due {
                    Some(i) => {
                        let t = m.timers.remove(i);
                        m.fire_timer(t.kind);
                    }
                    None => break,
                }
            }
        })
    }

    fn fire_timer(&mut self, kind: TimerKind) {
        match kind {
            TimerKind::ProcStart(p, seq) => self.on_proc_start_timeout(p, seq),
            TimerKind::BindApp(p, seq) => self.on_bind_application_timeout(p, seq),
            TimerKind::ServiceExec(p) => self.on_service_exec_timeout(p),
            TimerKind::ServiceFg(s) => self.on_service_foreground_timeout(s),
            TimerKind::ServiceFgAnr(p, s) => self.on_service_foreground_anr(p, s),
            TimerKind::ServiceRestart(s) => self.perform_service_restart(s),
            TimerKind::ProviderPublish(p) => self.on_provider_publish_timeout(p),
            TimerKind::ProviderWait(p) => self.on_provider_wait_timeout(p),
            TimerKind::IdleUids => self.idle_uids(),
            TimerKind::Freeze(p) => self.on_freeze_timer(p),
            TimerKind::OomFollowUp => { /* the recompute at the end of `op` handles it */ }
            TimerKind::ProviderRemoval(c, stable) => self.handle_provider_removal(c, stable),
        }
    }

    // ================= lookups =================

    pub fn process(&self, id: ProcId) -> Option<&ProcessRecord> {
        self.procs.get(&id)
    }
    /// `ProcessList.getProcessRecordLocked(name, uid)`.
    pub fn find_process(&self, process_name: &str, uid: Uid) -> Option<ProcId> {
        self.by_name.get(&(process_name.to_string(), uid)).copied()
    }
    /// `mPidsSelfLocked.get(pid)`.
    pub fn process_by_pid(&self, pid: Pid) -> Option<ProcId> {
        self.by_pid.get(&pid).copied()
    }
    /// `getRecordForAppLOSP(IApplicationThread)`.
    pub fn process_by_thread(&self, thread: ThreadHandle) -> Option<ProcId> {
        self.procs.values().find(|p| p.thread == Some(thread)).map(|p| p.id)
    }
    pub fn uid_record(&self, uid: Uid) -> Option<&UidRecord> {
        self.uids.get(&uid)
    }
    pub fn service(&self, id: ServiceId) -> Option<&ServiceRecord> {
        self.services.get(&id)
    }
    pub fn find_service(&self, component: &ComponentName, user: UserId) -> Option<ServiceId> {
        self.services_by_name.get(&(user, component.clone())).copied()
    }
    pub fn provider(&self, id: ProviderId) -> Option<&ProviderRecord> {
        self.providers.get(&id)
    }
    pub fn provider_connection(&self, id: ProviderConnId) -> Option<&ProviderConnection> {
        self.pconns.get(&id)
    }
    pub fn binding(&self, id: BindingId) -> Option<&IntentBindRecord> {
        self.bindings.get(&id)
    }
    pub fn connection(&self, id: ConnId) -> Option<&ConnectionRecord> {
        self.conns.get(&id)
    }
    pub fn is_bad_process(&self, process_name: &str, uid: Uid) -> bool {
        self.bad.contains_key(&(process_name.to_string(), uid))
    }
    pub fn all_processes(&self) -> impl Iterator<Item = &ProcessRecord> {
        self.procs.values()
    }
    pub fn all_services(&self) -> impl Iterator<Item = &ServiceRecord> {
        self.services.values()
    }
    pub fn pending_services(&self) -> &[ServiceId] {
        &self.pending_services
    }
    pub fn restarting_services(&self) -> &[ServiceId] {
        &self.restarting_services
    }

    /// The LRU list, least recently used first (`mLruProcesses` order), restricted to attached
    /// processes. Processes with activities/recent tasks are always more recent than
    /// service-only processes, which are more recent than the rest (the three regions of
    /// `ProcessList.mLruProcesses`).
    pub fn lru_processes(&self) -> Vec<ProcId> {
        let mut v: Vec<(u8, u64, ProcId)> = self
            .procs
            .values()
            .filter(|p| p.thread.is_some() && p.pid > 0)
            .map(|p| {
                let tier = if p.activities.has_activities || p.activities.has_recent_tasks {
                    2
                } else if !p.services.running_services.is_empty()
                    || !p.providers.pub_providers.is_empty()
                {
                    1
                } else {
                    0
                };
                (tier, p.lru_seq, p.id)
            })
            .collect();
        v.sort();
        v.into_iter().map(|(_, _, id)| id).collect()
    }

    /// `getRunningAppProcesses` rows for attached processes.
    pub fn running_app_processes(&self) -> Vec<RunningAppProcess> {
        self.lru_processes()
            .into_iter()
            .rev()
            .filter_map(|id| self.procs.get(&id))
            .map(|p| RunningAppProcess {
                proc: p.id,
                pid: p.pid,
                uid: p.uid,
                process_name: p.process_name.clone(),
                packages: p.packages.iter().cloned().collect(),
                importance: proc_state_to_importance(p.state.set_proc_state),
                adj: p.state.set_adj,
                proc_state: p.state.set_proc_state,
                is_cached: p.state.set_adj >= CACHED_APP_MIN_ADJ,
            })
            .collect()
    }

    /// `ActivityManager.getUidProcessState`.
    pub fn uid_proc_state(&self, uid: Uid) -> i32 {
        self.uids.get(&uid).map(|u| u.set_proc_state).unwrap_or(PROCESS_STATE_NONEXISTENT)
    }
    /// `ActivityManager.isUidActive`: the uid has a record and is not idle (`!isSetIdle()`).
    pub fn is_uid_active(&self, uid: Uid) -> bool {
        self.uids.get(&uid).map(|u| !u.set_idle).unwrap_or(false)
    }
    /// `getUidProcessCapabilities`.
    pub fn uid_capabilities(&self, uid: Uid) -> i32 {
        self.uids.get(&uid).map(|u| u.set_capability).unwrap_or(0)
    }

    // ================= inputs from other subsystems =================

    /// rbtask: the process hosting the top resumed activity (`None` when nothing is resumed).
    pub fn set_top_app(&mut self, now: Millis, top: Option<ProcId>) {
        self.op(now, |m| {
            m.top_app = top;
            if let Some(t) = top {
                m.touch_lru(t);
            }
        })
    }

    /// Screen interactive state (`WAKEFULNESS_AWAKE`). When not awake the top process is
    /// `PROCESS_STATE_TOP_SLEEPING`.
    pub fn set_awake(&mut self, now: Millis, awake: bool) {
        self.op(now, |m| m.awake = awake)
    }

    /// rbtask: activity-derived state of a process (see [`ActivityState`]).
    pub fn set_activity_state(&mut self, now: Millis, proc: ProcId, state: ActivityState) {
        self.op(now, |m| {
            if let Some(p) = m.procs.get_mut(&proc) {
                p.activities = state;
            }
        })
    }

    /// rbbcast: the process starts/finishes executing a broadcast receiver. `sched_group` is
    /// the queue's group (`SCHED_GROUP_DEFAULT` foreground queue, `SCHED_GROUP_BACKGROUND`
    /// background queue); `None` = not receiving.
    pub fn set_receiving_broadcast(&mut self, now: Millis, proc: ProcId, sched_group: Option<i32>) {
        self.op(now, |m| {
            if let Some(p) = m.procs.get_mut(&proc) {
                p.receivers.receiving = sched_group;
            }
        })
    }

    /// `ActiveInstrumentation` attached to / removed from a process.
    pub fn set_instrumentation(&mut self, now: Millis, proc: ProcId, instr: Option<InstrumentationInfo>) {
        self.op(now, |m| {
            if let Some(p) = m.procs.get_mut(&proc) {
                p.instrumentation = instr;
            }
        })
    }

    /// `WebViewZygote.onWebViewProviderChanged` / `stopZygote`: the package whose isolated services are started from the WebView
    /// zygote (`None` = no WebView zygote: they come from the regular zygote like any isolated process).
    pub fn set_webview_zygote_package(&mut self, package: Option<String>) {
        self.webview_zygote_package = package;
    }


    /// `PendingStartActivityUids`: the uid is about to get a top activity (an activity start
    /// is in flight); background service starts into it are allowed meanwhile.
    pub fn set_pending_top_uid(&mut self, now: Millis, uid: Uid, pending: bool) {
        self.op(now, |m| {
            if pending {
                m.pending_top_uids.insert(uid);
            } else {
                m.pending_top_uids.remove(&uid);
            }
        })
    }

    /// `UidRecord.setCurAllowListed`: temp power allowlist membership of the uid
    /// (a process in an allowlisted uid is never frozen, and the uid counts as foreground
    /// for idle purposes).
    pub fn set_uid_allowlisted(&mut self, now: Millis, uid: Uid, allowlisted: bool) {
        self.op(now, |m| {
            if let Some(u) = m.uids.get_mut(&uid) {
                u.cur_allow_listed = allowlisted;
            }
        })
    }

    /// `ProcessRecord.mWaitingToKill` (task removed while the process still runs a receiver or
    /// started service): the process is killed when it becomes a background process with no
    /// started services.
    pub fn set_waiting_to_kill(&mut self, now: Millis, proc: ProcId, reason: Option<String>) {
        self.op(now, |m| {
            if let Some(p) = m.procs.get_mut(&proc) {
                p.waiting_to_kill = reason;
            }
        })
    }

    /// Bump the process in the LRU order (`updateLruProcessLocked`).
    pub fn touch(&mut self, now: Millis, proc: ProcId) {
        self.op(now, |m| m.touch_lru(proc))
    }

    pub(crate) fn touch_lru(&mut self, proc: ProcId) {
        self.lru_counter += 1;
        let c = self.lru_counter;
        let now = self.now;
        if let Some(p) = self.procs.get_mut(&proc) {
            p.lru_seq = c;
            p.state.last_activity_time = now;
        }
    }

    // ================= small helpers =================

    pub(crate) fn pr(&self, id: ProcId) -> &ProcessRecord {
        self.procs.get(&id).expect("dangling ProcId")
    }
    pub(crate) fn prm(&mut self, id: ProcId) -> &mut ProcessRecord {
        self.procs.get_mut(&id).expect("dangling ProcId")
    }
    pub(crate) fn sr(&self, id: ServiceId) -> &ServiceRecord {
        self.services.get(&id).expect("dangling ServiceId")
    }
    pub(crate) fn srm(&mut self, id: ServiceId) -> &mut ServiceRecord {
        self.services.get_mut(&id).expect("dangling ServiceId")
    }
}
