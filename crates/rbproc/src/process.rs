//! `ProcessRecord`, `ProcessStateRecord`, `ProcessServiceRecord`, `ProcessProviderRecord`,
//! `ProcessReceiverRecord`, `ProcessCachedOptimizerRecord`, `ProcessErrorStateRecord`, `UidRecord`.
//!
//! Fields are public for reading (tests, the adapter's `getRunningAppProcesses`, dumps); only
//! `ProcessManager` mutates them.

use std::collections::{BTreeMap, BTreeSet};

use crate::consts::*;
use crate::effects::{HostingRecord, InstrumentationInfo};
use crate::types::*;

/// What `ActivityTaskManager` (rbtask) knows about the process's activities
/// (`WindowProcessController` state read by `OomAdjuster`). rbtask pushes this with
/// `ProcessManager::set_activity_state` whenever it changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActivityState {
    /// `hasActivities()`: at least one activity record (any state).
    pub has_activities: bool,
    /// `ACTIVITY_STATE_FLAG_IS_VISIBLE`.
    pub visible: bool,
    /// `ACTIVITY_STATE_FLAG_IS_PAUSING_OR_PAUSED`.
    pub paused: bool,
    /// `ACTIVITY_STATE_FLAG_IS_STOPPING`.
    pub stopping: bool,
    /// `ACTIVITY_STATE_FLAG_IS_STOPPING_FINISHING`.
    pub stopping_finishing: bool,
    /// `ACTIVITY_STATE_FLAG_MASK_MIN_TASK_LAYER`: minimum task layer of visible activities (0 = top-most).
    pub min_task_layer: i32,
    /// `hasRecentTasks()`.
    pub has_recent_tasks: bool,
    /// `getPerceptibleTaskStoppedTimeMillis`: when the last perceptible task stopped (`None` = never).
    pub perceptible_task_stopped_time: Option<Millis>,
    /// `ProcessRecord.mHasTopUi` (`setHasTopUi`).
    pub has_top_ui: bool,
    /// The process hosts the home/launcher activity (`isHomeProcess`).
    pub is_home: bool,
    /// The process hosted the previous foreground UI (`isPreviousProcess`).
    pub is_previous: bool,
    /// `isHeavyWeightProcess`.
    pub is_heavy_weight: bool,
    /// `isBackupProcess`: target of a running backup agent.
    pub is_backup_target: bool,
    /// `mHasOverlayUi` (toast/system alert window).
    pub has_overlay_ui: bool,
    pub running_remote_animation: bool,
    /// `mForcingToImportant` is set (toast shown): treat as `PERCEPTIBLE_APP_ADJ`/`TRANSIENT_BACKGROUND`.
    pub forcing_to_important: bool,
    /// `hasShownUi`: the process showed UI since it was started (affects cached-service policy).
    pub has_shown_ui: bool,
}

/// Process-wide inputs from the broadcast queue (`ProcessReceiverRecord`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReceiverState {
    /// `Some(sched_group)` while the process is executing a broadcast receiver (`isReceivingBroadcast`);
    /// the sched group follows the queue (`SCHED_GROUP_DEFAULT` foreground, `SCHED_GROUP_BACKGROUND` background).
    pub receiving: Option<i32>,
}

/// `ProcessStateRecord` (the oom-adj bookkeeping).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessState {
    pub max_adj: i32,
    pub cur_raw_adj: i32,
    pub set_raw_adj: i32,
    pub cur_adj: i32,
    pub set_adj: i32,
    pub cur_proc_state: i32,
    pub cur_raw_proc_state: i32,
    pub set_proc_state: i32,
    pub cur_sched_group: i32,
    pub set_sched_group: i32,
    pub cur_capability: i32,
    pub set_capability: i32,
    /// `mCurCpuTimeReasons` / `mCurImplicitCpuTimeReasons` (`CPU_TIME_REASON_*`).
    pub cur_cpu_reasons: u32,
    pub cur_implicit_cpu_reasons: u32,
    pub has_foreground_activities: bool,
    pub rep_foreground_activities: bool,
    pub has_visible_activities: bool,
    pub adj_type: &'static str,
    pub adj_seq: u64,
    pub completed_adj_seq: u64,
    pub system_no_ui: bool,
    pub service_b: bool,
    pub cached_adj: i32,
    pub cached_foreground_activities: bool,
    pub cached_has_visible_activities: bool,
    pub cached_proc_state: i32,
    pub cached_sched_group: i32,
    pub cached_adj_type: &'static str,
    pub has_started_services: bool,
    pub should_not_freeze: bool,
    pub last_state_time: Millis,
    pub last_top_time: Millis,
    pub last_activity_time: Millis,
    pub when_unimportant: Millis,
    pub last_invisible_time: Millis,
    /// Time of the next time-based re-evaluation this process needs (`mFollowupUpdateUptimeMs`).
    pub followup_update: Option<Millis>,
    /// `UidRecord`-visible: `isCached()` as of the last apply.
    pub set_cached: bool,
    pub last_cached_time: Millis,
}

impl Default for ProcessState {
    fn default() -> Self {
        Self {
            max_adj: UNKNOWN_ADJ,
            cur_raw_adj: INVALID_ADJ,
            set_raw_adj: INVALID_ADJ,
            cur_adj: INVALID_ADJ,
            set_adj: INVALID_ADJ,
            cur_proc_state: PROCESS_STATE_NONEXISTENT,
            cur_raw_proc_state: PROCESS_STATE_NONEXISTENT,
            set_proc_state: PROCESS_STATE_NONEXISTENT,
            cur_sched_group: SCHED_GROUP_BACKGROUND,
            set_sched_group: SCHED_GROUP_BACKGROUND,
            cur_capability: PROCESS_CAPABILITY_NONE,
            set_capability: PROCESS_CAPABILITY_NONE,
            cur_cpu_reasons: 0,
            cur_implicit_cpu_reasons: 0,
            has_foreground_activities: false,
            rep_foreground_activities: false,
            has_visible_activities: false,
            adj_type: "",
            adj_seq: 0,
            completed_adj_seq: 0,
            system_no_ui: false,
            service_b: false,
            cached_adj: INVALID_ADJ,
            cached_foreground_activities: false,
            cached_has_visible_activities: false,
            cached_proc_state: PROCESS_STATE_CACHED_EMPTY,
            cached_sched_group: SCHED_GROUP_BACKGROUND,
            cached_adj_type: "",
            has_started_services: false,
            should_not_freeze: false,
            last_state_time: 0,
            last_top_time: 0,
            last_activity_time: 0,
            when_unimportant: 0,
            last_invisible_time: 0,
            followup_update: None,
            set_cached: false,
            last_cached_time: 0,
        }
    }
}

impl ProcessState {
    /// `ProcessStateRecord.isCached()`: `curAdj >= CACHED_APP_MIN_ADJ`.
    pub fn is_cached(&self) -> bool {
        self.cur_adj >= CACHED_APP_MIN_ADJ
    }
}

/// `ProcessCachedOptimizerRecord` (freezer state).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FreezerState {
    pub frozen: bool,
    /// A freeze is scheduled at `freeze_at`.
    pub pending_freeze: bool,
    pub freeze_at: Millis,
    /// `mEarliestFreezableTimeMillis`.
    pub earliest_freezable_time: Millis,
    pub freeze_unfreeze_time: Millis,
}

/// `ProcessErrorStateRecord` (the parts used for crash handling).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ErrorState {
    /// `isBad()`.
    pub bad: bool,
    pub crashing: bool,
    pub not_responding: bool,
}

/// `ProcessServiceRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcServices {
    /// `mServices`: services whose `app` is this process.
    pub running_services: BTreeSet<ServiceId>,
    /// `mConnections`: connections where this process is the *client*.
    pub connections: BTreeSet<ConnId>,
    /// `mExecutingServices`.
    pub executing_services: BTreeSet<ServiceId>,
    pub exec_services_fg: bool,
    pub treat_like_activity: bool,
    /// `mConnectionGroup`/`mConnectionImportance` (isolated services of the same group).
    pub connection_group: i32,
    pub connection_importance: i32,
    /// An ANR timer for executing services is armed (`mScheduleServiceTimeoutPending`).
    pub service_timeout_pending: bool,
    /// Foreground-service types last reported to observers (`None` = no foreground services,
    /// `mHasReportedForegroundServices`).
    pub reported_fgs_types: Option<i32>,
}

/// `ProcessProviderRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcProviders {
    /// `mPubProviders` keyed by provider class name.
    pub pub_providers: BTreeMap<String, ProviderId>,
    /// `mConProviders`: connections where this process is the client.
    pub con_providers: BTreeSet<ProviderConnId>,
    pub last_provider_time: Option<Millis>,
}

/// `ProcessRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRecord {
    pub id: ProcId,
    pub process_name: String,
    /// The uid the process runs as (`ProcessRecord.uid`: the isolated uid for isolated processes).
    pub uid: Uid,
    /// `ProcessRecord.info`.
    pub info: AppInfo,
    pub user_id: UserId,
    pub isolated: bool,
    pub isolated_entry_point: Option<(String, Vec<String>)>,
    pub hosting: HostingRecord,
    pub pid: Pid,
    pub start_seq: u64,
    pub start_uid: Uid,
    pub pending_start: bool,
    pub start_uptime: Millis,
    pub bind_application_time: Option<Millis>,
    /// `IApplicationThread` once attached.
    pub thread: Option<ThreadHandle>,
    /// `bindApplication` sent but `finishAttachApplication` not yet received (`mPendingFinishAttach`).
    pub pending_finish_attach: bool,
    pub killed: bool,
    pub killed_by_am: bool,
    pub removed: bool,
    pub persistent: bool,
    pub waiting_to_kill: Option<String>,
    pub instrumentation: Option<InstrumentationInfo>,
    pub activities: ActivityState,
    pub receivers: ReceiverState,
    pub state: ProcessState,
    pub freezer: FreezerState,
    pub error: ErrorState,
    pub services: ProcServices,
    pub providers: ProcProviders,
    /// Packages hosted (`mPkgList` keys).
    pub packages: BTreeSet<String>,
    /// Monotonic LRU stamp (higher = more recently used).
    pub lru_seq: u64,
}

impl ProcessRecord {
    /// `isProcessRunning`/`getThread() != null`.
    pub fn is_running(&self) -> bool {
        self.thread.is_some() && self.pid > 0
    }
    /// `isThreadReady`: running and past `finishAttachApplication` (a process that was asked to
    /// die but whose death was not observed yet still counts, as in `ProcessRecord.isThreadReady`).
    pub fn thread_ready(&self) -> bool {
        self.is_running() && !self.pending_finish_attach
    }
    pub fn is_persistent(&self) -> bool {
        self.persistent
    }
}

/// `UidRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidRecord {
    pub uid: Uid,
    pub cur_proc_state: i32,
    pub set_proc_state: i32,
    pub cur_capability: i32,
    pub set_capability: i32,
    pub idle: bool,
    pub set_idle: bool,
    pub ephemeral: bool,
    pub last_background_time: Millis,
    pub last_idle_time: Millis,
    pub has_foreground_services: bool,
    pub cur_allow_listed: bool,
    pub set_allow_listed: bool,
    pub proc_adj_changed: bool,
    pub proc_state_seq: u64,
    pub num_procs: u32,
    /// `mCurAdj`-like: best (lowest) oom_adj among the uid's processes this round.
    pub cur_best_adj: i32,
}

impl UidRecord {
    pub fn new(uid: Uid) -> Self {
        Self {
            uid,
            cur_proc_state: PROCESS_STATE_NONEXISTENT,
            set_proc_state: PROCESS_STATE_NONEXISTENT,
            cur_capability: 0,
            set_capability: 0,
            idle: false,
            set_idle: false,
            ephemeral: false,
            last_background_time: 0,
            last_idle_time: 0,
            has_foreground_services: false,
            cur_allow_listed: false,
            set_allow_listed: false,
            proc_adj_changed: false,
            proc_state_seq: 0,
            num_procs: 0,
            cur_best_adj: UNKNOWN_ADJ,
        }
    }
    /// `UidRecord.reset()`: start of a computation round.
    pub fn reset(&mut self) {
        self.cur_proc_state = PROCESS_STATE_CACHED_EMPTY;
        self.cur_capability = 0;
        self.has_foreground_services = false;
        self.cur_best_adj = UNKNOWN_ADJ;
    }
}
