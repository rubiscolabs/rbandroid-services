//! `TaskManager`: the state of Android's `ActivityTaskManagerService` / `RootWindowContainer` /
//! `ActivityTaskSupervisor` / `RecentTasks`, reduced to what Rubisco needs (one display, one
//! window per task, shell-driven visibility and focus), plus the public query helpers.
//!
//! The behaviour lives in the sibling modules: [`crate::starter`] (`ActivityStarter`),
//! [`crate::lifecycle`] (`TaskFragment`/`ActivityRecord`/`ActivityTaskSupervisor` state machine and
//! the client controller methods), [`crate::recents`] (`RecentTasks`), [`crate::tasks`] (`Task`
//! level operations: reset/reparent/remove/move) and [`crate::process`] (process attach/death).

use std::collections::BTreeMap;

use crate::effects::*;
use crate::model::*;
use crate::types::*;

/// Static configuration.
#[derive(Clone, Debug)]
pub struct TaskManagerConfig {
    /// `ActivityTaskManager.getMaxRecentTasksStatic()` (48 normally, 36 on low RAM).
    pub max_recent_tasks: usize,
    /// `config_minNumVisibleRecentTasks` (negative = unlimited).
    pub min_num_visible_recent_tasks: i32,
    /// `config_maxNumVisibleRecentTasks` (negative = unlimited).
    pub max_num_visible_recent_tasks: i32,
    /// `config_activeTasksSessionDurationMs`-like: recents older than this (beyond the minimum) are
    /// not "visible"; 0 disables.
    pub active_tasks_session_ms: u64,
    /// Configuration new tasks start with.
    pub default_configuration: Configuration,
    /// Picture-in-picture capabilities and window policy (`docs/core/rbtask.md`, "Picture-in-picture").
    pub pip: crate::pip::PipConfig,
}

impl Default for TaskManagerConfig {
    fn default() -> Self {
        Self {
            max_recent_tasks: 48,
            min_num_visible_recent_tasks: 5,
            max_num_visible_recent_tasks: -1,
            active_tasks_session_ms: 7 * 24 * 60 * 60 * 1000,
            default_configuration: Configuration::default(),
            pip: crate::pip::PipConfig::default(),
        }
    }
}

/// A client process (`WindowProcessController`).
#[derive(Clone, Debug)]
pub(crate) struct Process {
    pub key: ProcKey,
    pub pid: Option<Pid>,
    pub app: Option<AppThread>,
    /// When `StartProcess` was requested (for the launch timeout), while `app` is `None`.
    pub requested_at: u64,
    /// `hasEverLaunchedActivity`.
    pub ever_launched: bool,
}

/// Work posted to the "handler" (runs at the end of the current input).
#[derive(Clone, Debug)]
pub(crate) enum Posted {
    Result { target: ActivityToken, from: Option<ActivityToken>, info: ResultInfo },
}

/// The core. All fields are private to the crate; use the methods.
pub struct TaskManager {
    pub(crate) cfg: TaskManagerConfig,
    pub(crate) policy: Box<dyn Policy>,
    pub(crate) now: u64,
    pub(crate) next_task_id: TaskId,
    pub(crate) next_token: u64,
    pub(crate) next_seq: u64,
    pub(crate) tasks: BTreeMap<TaskId, Task>,
    pub(crate) records: BTreeMap<ActivityToken, ActivityRecord>,
    /// Attached tasks, bottom to top (the shell's z-order / focus order).
    pub(crate) z_order: Vec<TaskId>,
    /// `RecentTasks.mTasks`, most recent first.
    pub(crate) recents: Vec<TaskId>,
    /// `RecentTasks.mHiddenTasks`: alive tasks that fell out of the recents list.
    pub(crate) hidden_tasks: Vec<TaskId>,
    pub(crate) procs: BTreeMap<ProcKey, Process>,
    pub(crate) pid_map: BTreeMap<Pid, ProcKey>,
    /// `mStoppingActivities`, `mFinishingActivities`, `mNoHistoryActivities`.
    pub(crate) stopping: Vec<ActivityToken>,
    pub(crate) finishing_list: Vec<ActivityToken>,
    pub(crate) no_history: Vec<ActivityToken>,
    /// An idle pass was requested with zero delay (`IDLE_NOW_MSG`).
    pub(crate) idle_now: bool,
    pub(crate) posted: Vec<Posted>,
    /// `mTopResumedActivity` and the legacy "waiting for the previous one to release" bookkeeping.
    pub(crate) top_resumed: Option<ActivityToken>,
    pub(crate) last_reported_top: Option<ActivityToken>,
    pub(crate) waiting_top_lost: Option<ActivityToken>,
    pub(crate) top_lost_deadline: Option<u64>,
    /// `ActivityTaskSupervisor.mUserLeaving` for pauses caused by the current input.
    pub(crate) user_leaving: bool,
    /// `isNextTransitionForward` for resumes caused by the current input.
    pub(crate) forward: bool,
    pub(crate) effects: Vec<Effect>,
    /// Bumped by every state change; `settle` loops until it stops moving.
    pub(crate) mutations: u64,
    /// Bumped when a pause/resume/launch/process start is initiated (`resumeFocusedTasksTopActivities`
    /// "did something").
    pub(crate) resume_ops: u64,
    /// `CountQuotaTracker` of `setPictureInPictureParams` aspect ratio changes, per package (ms timestamps).
    pub(crate) pip_quota: BTreeMap<String, Vec<u64>>,
    /// Lock task mode is active (`getLockTaskModeState() != LOCK_TASK_MODE_NONE`): no PiP.
    pub(crate) lock_task_active: bool,
    /// Stable insets of the display for PiP placement: `[left, top, right, bottom]`.
    pub(crate) pip_insets: [i32; 4],
    /// Told when any activity finishes (with its launch intent and the result it set): the credential manager follows the
    /// activity of a provider's entry this way (`rbsvc-autofill`). Must not call back into the manager.
    pub(crate) result_observer: Option<std::sync::Arc<dyn Fn(&ActivityResultEvent) + Send + Sync>>,
}

/// An activity finished: what the observer of [`TaskManager::set_result_observer`] sees.
#[derive(Clone, Debug)]
pub struct ActivityResultEvent {
    pub component: ComponentName,
    pub intent: Intent,
    pub result_code: i32,
    pub data: Option<Intent>,
}

impl TaskManager {
    /// Installs the observer of finishing activities (`None` removes it).
    pub fn set_result_observer(&mut self, f: Option<std::sync::Arc<dyn Fn(&ActivityResultEvent) + Send + Sync>>) {
        self.result_observer = f;
    }

    pub fn new(cfg: TaskManagerConfig) -> Self {
        Self::with_policy(cfg, Box::new(AllowAll))
    }

    pub fn with_policy(cfg: TaskManagerConfig, policy: Box<dyn Policy>) -> Self {
        Self {
            cfg,
            policy,
            now: 0,
            next_task_id: 1,
            next_token: 1,
            next_seq: 1,
            tasks: BTreeMap::new(),
            records: BTreeMap::new(),
            z_order: Vec::new(),
            recents: Vec::new(),
            hidden_tasks: Vec::new(),
            procs: BTreeMap::new(),
            pid_map: BTreeMap::new(),
            stopping: Vec::new(),
            finishing_list: Vec::new(),
            no_history: Vec::new(),
            idle_now: false,
            posted: Vec::new(),
            top_resumed: None,
            last_reported_top: None,
            waiting_top_lost: None,
            top_lost_deadline: None,
            user_leaving: false,
            forward: true,
            effects: Vec::new(),
            mutations: 0,
            resume_ops: 0,
            pip_quota: BTreeMap::new(),
            lock_task_active: false,
            pip_insets: [0; 4],
            result_observer: None,
        }
    }

    // ------------------------------------------------------------------ effects / time

    /// Take the effects produced so far (in order).
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// Hand the pending effects to `host` in order.
    pub fn flush(&mut self, host: &mut dyn Host) {
        for e in self.drain_effects() {
            host.effect(e);
        }
    }

    /// The clock the core last saw (set by [`TaskManager::tick`]).
    pub fn now(&self) -> u64 {
        self.now
    }

    pub(crate) fn push(&mut self, e: Effect) {
        self.mutations += 1;
        self.effects.push(e);
    }

    // ------------------------------------------------------------------ small accessors

    pub(crate) fn rec(&self, t: ActivityToken) -> &ActivityRecord {
        self.records.get(&t).expect("activity record")
    }
    pub(crate) fn rec_mut(&mut self, t: ActivityToken) -> &mut ActivityRecord {
        self.records.get_mut(&t).expect("activity record")
    }
    pub(crate) fn task(&self, t: TaskId) -> &Task {
        self.tasks.get(&t).expect("task")
    }
    pub(crate) fn task_mut(&mut self, t: TaskId) -> &mut Task {
        self.tasks.get_mut(&t).expect("task")
    }

    pub(crate) fn set_state(&mut self, t: ActivityToken, s: ActivityState) {
        let r = self.rec_mut(t);
        if r.state != s {
            r.state = s;
            self.mutations += 1;
        }
    }

    /// `ActivityRecord.isInAnyTask`: the record exists and is in a task.
    pub(crate) fn in_history(&self, t: ActivityToken) -> bool {
        self.records.get(&t).map(|r| r.task.is_some()).unwrap_or(false)
    }

    /// Top-most activity of `task` that is not finishing (`getTopNonFinishingActivity`).
    pub(crate) fn top_non_finishing(&self, task: TaskId) -> Option<ActivityToken> {
        self.task(task).activities.iter().rev().copied().find(|a| !self.rec(*a).finishing)
    }

    /// `Task.topRunningActivity` (`canBeTopRunning`: not finishing).
    pub(crate) fn top_running(&self, task: TaskId) -> Option<ActivityToken> {
        self.top_non_finishing(task)
    }

    /// `Task.getRootActivity`: bottom-most non-finishing activity.
    pub(crate) fn root_activity(&self, task: TaskId) -> Option<ActivityToken> {
        self.task(task).activities.iter().copied().find(|a| !self.rec(*a).finishing)
    }

    pub(crate) fn is_root_of_task(&self, a: ActivityToken) -> bool {
        match self.rec(a).task {
            Some(t) => self.root_activity(t) == Some(a),
            None => false,
        }
    }

    pub(crate) fn activity_above(&self, a: ActivityToken) -> Option<ActivityToken> {
        let t = self.rec(a).task?;
        let acts = &self.task(t).activities;
        let i = acts.iter().position(|x| *x == a)?;
        acts.get(i + 1).copied()
    }

    pub(crate) fn activity_below(&self, a: ActivityToken) -> Option<ActivityToken> {
        let t = self.rec(a).task?;
        let acts = &self.task(t).activities;
        let i = acts.iter().position(|x| *x == a)?;
        if i == 0 { None } else { acts.get(i - 1).copied() }
    }

    pub(crate) fn z_index(&self, t: TaskId) -> Option<usize> {
        self.z_order.iter().position(|x| *x == t)
    }

    /// Tasks top to bottom.
    pub(crate) fn tasks_top_down(&self) -> Vec<TaskId> {
        self.z_order.iter().rev().copied().collect()
    }

    /// `anyTaskForId(MATCH_ATTACHED_TASK_OR_RECENT_TASKS)`.
    pub(crate) fn any_task(&self, id: TaskId) -> Option<TaskId> {
        match self.tasks.get(&id) {
            Some(t) if t.attached || t.in_recents => Some(id),
            _ => None,
        }
    }

    pub(crate) fn proc_attached(&self, key: &ProcKey) -> Option<AppThread> {
        self.procs.get(key).and_then(|p| p.app)
    }

    pub(crate) fn app_of(&self, a: ActivityToken) -> Option<AppThread> {
        let k = self.rec(a).app.as_ref()?;
        self.proc_attached(k)
    }

    /// `ActivityRecord.attachedToProcess`.
    pub(crate) fn attached(&self, a: ActivityToken) -> bool {
        self.app_of(a).is_some()
    }

    pub(crate) fn alloc_token(&mut self) -> (ActivityToken, u64) {
        let t = ActivityToken(self.next_token);
        self.next_token += 1;
        let s = self.next_seq;
        self.next_seq += 1;
        (t, s)
    }

    // ------------------------------------------------------------------ public queries

    /// All attached tasks, bottom to top.
    pub fn task_z_order(&self) -> Vec<TaskId> {
        self.z_order.clone()
    }

    /// Recents order, most recent first (includes tasks with no running activities).
    pub fn recents_order(&self) -> Vec<TaskId> {
        self.recents.clone()
    }

    pub fn task_exists(&self, task: TaskId) -> bool {
        self.tasks.contains_key(&task)
    }

    /// Activities of a task, bottom to top (finishing ones included until they are removed).
    pub fn task_activities(&self, task: TaskId) -> Vec<ActivityToken> {
        self.tasks.get(&task).map(|t| t.activities.clone()).unwrap_or_default()
    }

    /// Top-most non-finishing activity of `task`.
    pub fn top_activity(&self, task: TaskId) -> Option<ActivityToken> {
        self.tasks.get(&task).and_then(|_| self.top_non_finishing(task))
    }

    pub fn root_activity_of(&self, task: TaskId) -> Option<ActivityToken> {
        self.tasks.get(&task).and_then(|_| self.root_activity(task))
    }

    pub fn activity_exists(&self, a: ActivityToken) -> bool {
        self.records.contains_key(&a)
    }

    pub fn activity_state(&self, a: ActivityToken) -> Option<ActivityState> {
        self.records.get(&a).map(|r| r.state)
    }

    /// The process (name, uid) hosting the activity, once one was assigned (`ActivityRecord.app`).
    pub fn activity_process(&self, a: ActivityToken) -> Option<(String, Uid)> {
        self.records.get(&a).and_then(|r| r.app.as_ref()).map(|k| (k.name.clone(), k.uid))
    }

    pub fn activity_finishing(&self, a: ActivityToken) -> bool {
        self.records.get(&a).map(|r| r.finishing).unwrap_or(false)
    }

    /// `android:configChanges` of the activity: the configuration changes it handles itself (`onConfigurationChanged`) instead of being relaunched.
    pub fn activity_config_changes(&self, a: ActivityToken) -> Option<u32> {
        self.records.get(&a).map(|r| r.info.config_changes)
    }

    pub fn activity_component(&self, a: ActivityToken) -> Option<ComponentName> {
        self.records.get(&a).map(|r| r.component.clone())
    }

    pub fn activity_intent(&self, a: ActivityToken) -> Option<Intent> {
        self.records.get(&a).map(|r| r.intent.clone())
    }

    pub fn activity_visible_requested(&self, a: ActivityToken) -> bool {
        self.records.get(&a).map(|r| r.visible_requested).unwrap_or(false)
    }

    /// Whether the activity still keeps a saved instance state (`hasSavedState`).
    pub fn activity_has_saved_state(&self, a: ActivityToken) -> bool {
        self.records.get(&a).map(|r| r.saved_state.is_some()).unwrap_or(false)
    }

    /// Pending (not yet delivered) results and new intents.
    pub fn pending_results(&self, a: ActivityToken) -> Vec<ResultInfo> {
        self.records.get(&a).map(|r| r.results.iter().map(|p| p.info.clone()).collect()).unwrap_or_default()
    }
    pub fn pending_new_intents(&self, a: ActivityToken) -> Vec<ReferrerIntent> {
        self.records.get(&a).map(|r| r.new_intents.clone()).unwrap_or_default()
    }

    pub fn task_of_activity(&self, a: ActivityToken) -> Option<TaskId> {
        self.records.get(&a).and_then(|r| r.task)
    }

    pub fn task_is_visible(&self, task: TaskId) -> bool {
        self.tasks.get(&task).map(|t| t.visible).unwrap_or(false)
    }

    pub fn task_attached(&self, task: TaskId) -> bool {
        self.tasks.get(&task).map(|t| t.attached).unwrap_or(false)
    }

    pub fn task_in_recents(&self, task: TaskId) -> bool {
        self.tasks.get(&task).map(|t| t.in_recents).unwrap_or(false)
    }

    pub fn task_affinity(&self, task: TaskId) -> Option<String> {
        self.tasks.get(&task).and_then(|t| t.affinity.clone())
    }

    pub fn task_base_intent(&self, task: TaskId) -> Option<Intent> {
        self.tasks.get(&task).and_then(|t| t.base_intent().cloned())
    }

    pub fn task_real_activity(&self, task: TaskId) -> Option<ComponentName> {
        self.tasks.get(&task).and_then(|t| t.real_activity.clone())
    }

    /// The focused task: the top-most visible task with a running activity.
    pub fn focused_task(&self) -> Option<TaskId> {
        // the pinned task is not focusable (`WindowConfiguration.canReceiveKeys`): focus never lands on it
        self.z_order
            .iter()
            .rev()
            .copied()
            .find(|t| self.task(*t).visible && self.task(*t).pip.is_none() && self.top_running(*t).is_some())
    }

    /// The activity that currently has the top resumed state (focus), if any.
    pub fn top_resumed_activity(&self) -> Option<ActivityToken> {
        self.top_resumed
    }

    /// All records that are not yet removed, in creation order.
    pub fn all_activities(&self) -> Vec<ActivityToken> {
        self.records.keys().copied().collect()
    }

    /// The earliest timer deadline (ms), so the adapter can arm one real timer.
    pub fn next_deadline(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        let mut upd = |d: Option<u64>| {
            if let Some(d) = d {
                best = Some(best.map_or(d, |b| b.min(d)));
            }
        };
        for r in self.records.values() {
            upd(r.pause_deadline);
            upd(r.stop_deadline);
            upd(r.destroy_deadline);
            upd(r.idle_deadline);
        }
        upd(self.top_lost_deadline);
        for p in self.procs.values() {
            if p.app.is_none() {
                upd(Some(p.requested_at + timeouts::LAUNCH_TIMEOUT));
            }
        }
        best
    }

    /// Human readable dump of tasks and activities (debugging).
    pub fn dump(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("z_order={:?} recents={:?} top_resumed={:?}\n", self.z_order, self.recents, self.top_resumed));
        for (id, t) in &self.tasks {
            out.push_str(&format!(
                "task {id} attached={} visible={} recents={} aff={:?}\n",
                t.attached, t.visible, t.in_recents, t.affinity
            ));
            for a in &t.activities {
                let r = self.rec(*a);
                out.push_str(&format!(
                    "   #{} {} {:?} fin={} vis={} app={:?} stopping={}\n",
                    a.0,
                    r.component.flatten_to_short_string(),
                    r.state,
                    r.finishing,
                    r.visible_requested,
                    r.app.as_ref().map(|k| k.name.clone()),
                    self.stopping.contains(a)
                ));
            }
        }
        out
    }

    /// Assert the structural invariants (used by the fuzz tests; cheap enough to call anywhere).
    pub fn check_invariants(&self) -> Result<(), String> {
        let mut seen: BTreeMap<ActivityToken, TaskId> = BTreeMap::new();
        for (tid, t) in &self.tasks {
            for a in &t.activities {
                let Some(r) = self.records.get(a) else {
                    return Err(format!("task {tid} lists missing record {a:?}"));
                };
                if r.task != Some(*tid) {
                    return Err(format!("record {a:?} in task {tid} says task {:?}", r.task));
                }
                if let Some(prev) = seen.insert(*a, *tid) {
                    return Err(format!("record {a:?} is in tasks {prev} and {tid}"));
                }
            }
            if t.attached != self.z_order.contains(tid) {
                return Err(format!("task {tid} attached={} but z_order={:?}", t.attached, self.z_order));
            }
            if !t.attached && !t.in_recents && (!t.activities.is_empty()) && !self.hidden_tasks.contains(tid) {
                return Err(format!("task {tid} is detached, not in recents, but has activities"));
            }
            if t.in_recents != self.recents.contains(tid) {
                return Err(format!("task {tid} in_recents={} vs list", t.in_recents));
            }
        }
        for (a, r) in &self.records {
            if let Some(t) = r.task {
                if seen.get(a) != Some(&t) {
                    return Err(format!("record {a:?} claims task {t} but is not listed in it"));
                }
            } else {
                return Err(format!("record {a:?} with no task is still in the table"));
            }
        }
        let mut dedup = self.z_order.clone();
        dedup.sort();
        dedup.dedup();
        if dedup.len() != self.z_order.len() {
            return Err("duplicate in z_order".into());
        }
        let mut dedup = self.recents.clone();
        dedup.sort();
        dedup.dedup();
        if dedup.len() != self.recents.len() {
            return Err("duplicate in recents".into());
        }
        // at most one top-resumed notion
        if let Some(top) = self.top_resumed {
            let Some(r) = self.records.get(&top) else {
                return Err("top resumed record vanished".into());
            };
            if r.state != ActivityState::Resumed {
                return Err(format!("top resumed {top:?} in state {:?}", r.state));
            }
        }
        // per task at most one RESUMED, one PAUSING
        for (tid, t) in &self.tasks {
            let resumed = t.activities.iter().filter(|a| self.rec(**a).state == ActivityState::Resumed).count();
            if resumed > 1 {
                return Err(format!("task {tid} has {resumed} resumed activities"));
            }
        }
        // picture-in-picture: one pinned task at most, on top of the z-order, with the pinned windowing mode; nothing else is pinned;
        // its top activity never RESUMED (not focusable) and it is never the focused task
        let pinned: Vec<TaskId> = self.tasks.iter().filter(|(_, t)| t.pip.is_some()).map(|(i, _)| *i).collect();
        if pinned.len() > 1 {
            return Err(format!("more than one pinned task: {pinned:?}"));
        }
        for (tid, t) in &self.tasks {
            let mode_pinned = t.config.windowing_mode == crate::pip::WINDOWING_MODE_PINNED;
            if mode_pinned != t.pip.is_some() {
                return Err(format!("task {tid}: windowing mode {} but pip state {}", t.config.windowing_mode, t.pip.is_some()));
            }
            if t.pip.is_some() {
                if !t.attached {
                    return Err(format!("pinned task {tid} is not attached"));
                }
                if self.z_order.last() != Some(tid) {
                    return Err(format!("pinned task {tid} is not on top of {:?}", self.z_order));
                }
                if self.focused_task() == Some(*tid) {
                    return Err(format!("pinned task {tid} is focused"));
                }
                for a in &t.activities {
                    let r = self.rec(*a);
                    if r.state == ActivityState::Resumed && !r.info.has_flag(info_flags::ALWAYS_FOCUSABLE) {
                        return Err(format!("{a:?} of pinned task {tid} is resumed"));
                    }
                }
            }
            if let Some(c) = t.child_pip_task {
                if !self.tasks.contains_key(&c) {
                    return Err(format!("task {tid} links to missing pinned task {c}"));
                }
            }
        }
        for l in [&self.stopping, &self.finishing_list, &self.no_history] {
            for a in l {
                if !self.records.contains_key(a) {
                    return Err(format!("list references removed record {a:?}"));
                }
            }
        }
        Ok(())
    }
}
