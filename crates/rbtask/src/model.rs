//! Internal model: `ActivityRecord` and `Task` (Android: `ActivityRecord.java`, `Task.java`).

use crate::pip::PictureInPictureParams;
use crate::types::*;

/// Timeouts (ActivityRecord.java / ActivityTaskSupervisor.java), milliseconds.
pub mod timeouts {
    /// `ActivityRecord.PAUSE_TIMEOUT`.
    pub const PAUSE_TIMEOUT: u64 = 500;
    /// `ActivityRecord.STOP_TIMEOUT`.
    pub const STOP_TIMEOUT: u64 = 11_000;
    /// `ActivityRecord.DESTROY_TIMEOUT`.
    pub const DESTROY_TIMEOUT: u64 = 10_000;
    /// `ActivityTaskSupervisor.IDLE_TIMEOUT`.
    pub const IDLE_TIMEOUT: u64 = 10_000;
    /// `ActivityTaskSupervisor.LAUNCH_TIMEOUT` (here: how long a started process may take to attach).
    pub const LAUNCH_TIMEOUT: u64 = 10_000;
    /// `ActivityTaskSupervisor.TOP_RESUMED_STATE_LOSS_TIMEOUT`.
    pub const TOP_RESUMED_STATE_LOSS_TIMEOUT: u64 = 500;
    /// `ActivityRecord.MAX_STOPPING_TO_FORCE`.
    pub const MAX_STOPPING_TO_FORCE: usize = 3;
    /// `ActivityRecord.handleAppDied`: relaunch-loop guard window.
    pub const RELAUNCH_LOOP_WINDOW: u64 = 60_000;
    /// `ActivityStarter.MAX_TASK_WEIGHT_FOR_ADDING_ACTIVITY`.
    pub const MAX_TASK_WEIGHT: usize = 300;
}

/// Key of a client process: `(processName, uid)` (`ProcessMap` / `mProcessNames`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcKey {
    pub name: String,
    pub uid: Uid,
}

/// A result waiting for `onActivityResult` (`ActivityResult` in Android).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingResult {
    pub from: Option<ActivityToken>,
    pub info: ResultInfo,
}

#[derive(Clone, Debug)]
pub(crate) struct ActivityRecord {
    pub token: ActivityToken,
    pub seq: u64,
    /// `None` once taken from history (removed).
    pub task: Option<TaskId>,
    pub intent: Intent,
    pub info: ActivityInfo,
    /// `mActivityComponent` (the intent component, possibly an alias).
    pub component: ComponentName,
    pub task_affinity: String,
    pub user_id: UserId,
    pub state: ActivityState,
    pub finishing: bool,
    pub launched_from_uid: Uid,
    pub launched_from_package: String,
    pub launch_source: LaunchSource,
    pub result_to: Option<ActivityToken>,
    pub result_who: Option<String>,
    pub request_code: i32,
    pub results: Vec<PendingResult>,
    pub new_intents: Vec<ReferrerIntent>,
    pub saved_state: Option<StateHandle>,
    /// `mHaveState` (initially true; false after the client reported resumed).
    pub have_state: bool,
    pub state_not_needed: bool,
    pub has_been_launched: bool,
    pub launch_count: u32,
    pub last_launch_time: u64,
    pub app: Option<ProcKey>,
    pub visible_requested: bool,
    pub idle: bool,
    pub delayed_resume: bool,
    pub app_stopped: bool,
    pub is_forward: bool,
    pub last_reported_config: Option<Configuration>,
    pub pause_deadline: Option<u64>,
    pub stop_deadline: Option<u64>,
    pub destroy_deadline: Option<u64>,
    pub idle_deadline: Option<u64>,
    /// `ActivityRecord.pictureInPictureArgs`.
    pub pip_args: PictureInPictureParams,
    /// `ActivityRecord.supportsEnterPipOnTaskSwitch`: a task switch is under way, so this activity may enter PiP
    /// while it pauses (`Task.enableEnterPipOnTaskSwitch`); cleared once pinned and when its pause completes.
    pub enter_pip_on_task_switch: bool,
    /// `mPauseSchedulePendingForPip`: the pause waits for the PiP entry (auto-enter).
    pub pause_pending_for_pip: bool,
    /// `mAutoEnteringPip` while the entry is running.
    pub auto_entering_pip: bool,
    /// `ActivityOptions.disallowEnterPictureInPictureWhileLaunching` of the launch that is covering this activity: it may not
    /// auto-enter PiP before this time (the shell hides the old task a moment after the launch, which Android handles inside
    /// the launch itself).
    pub pip_disallowed_until: u64,
    /// `ActivityRecord.shouldDockBigOverlays`.
    pub should_dock_big_overlays: bool,
    /// `ActivityOptions.makeLaunchIntoPip`: this record was launched straight into PiP.
    pub launch_into_pip: bool,
}

impl ActivityRecord {
    pub fn is_no_history(&self) -> bool {
        self.intent.flags & flags::NO_HISTORY != 0 || self.info.no_history()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Task {
    /// Bottom to top.
    pub activities: Vec<ActivityToken>,
    pub intent: Option<Intent>,
    pub affinity_intent: Option<Intent>,
    pub affinity: Option<String>,
    pub root_affinity: Option<String>,
    pub real_activity: Option<ComponentName>,
    pub user_id: UserId,
    pub effective_uid: Uid,
    pub never_relinquish_identity: bool,
    pub calling_uid: Uid,
    pub calling_package: String,
    pub auto_remove_recents: bool,
    pub root_was_reset: bool,
    pub in_recents: bool,
    pub has_been_visible: bool,
    /// In the window hierarchy (z-order list). Detached tasks live on only in recents.
    pub attached: bool,
    /// Shell-driven.
    pub visible: bool,
    pub resize_mode: i32,
    pub config: Configuration,
    pub last_active_time: u64,
    /// `mReuseTask`: the task is being cleared to be reused by a launch.
    pub clearing_to_reuse: bool,
    pub in_remove_task: bool,
    pub max_recents: i32,
    /// The `ActivityInfo` the task identity (base intent) was taken from.
    pub info: Option<ActivityInfo>,
    /// Set while the task is the (one) pinned root task of the display.
    pub pip: Option<PipTask>,
    /// `Task.mChildPipActivity`: the pinned task this task gave its top activity to.
    pub child_pip_task: Option<TaskId>,
}

/// What a pinned task remembers (`Task.mLastNonFullscreenBounds`, `ActivityRecord.mLastParentBeforePip`, the stash state).
#[derive(Clone, Debug)]
pub(crate) struct PipTask {
    /// `ActivityRecord.getLastParentBeforePip`: the task the activity returns to on expand (it exists only when
    /// the activity had company in its task: a single activity task is pinned as it is).
    pub last_parent: Option<TaskId>,
    /// Windowing mode and bounds the window had before: restored when it leaves PiP.
    pub restore: Configuration,
    /// `PictureInPictureUiState`.
    pub stashed: bool,
}

impl Task {
    pub fn new(_id: TaskId, config: Configuration, now: u64) -> Self {
        Self {
            activities: Vec::new(),
            intent: None,
            affinity_intent: None,
            affinity: None,
            root_affinity: None,
            real_activity: None,
            user_id: 0,
            effective_uid: 0,
            never_relinquish_identity: true,
            calling_uid: 0,
            calling_package: String::new(),
            auto_remove_recents: false,
            root_was_reset: false,
            in_recents: false,
            has_been_visible: false,
            attached: false,
            visible: false,
            resize_mode: resize_mode::RESIZEABLE,
            config,
            last_active_time: now,
            clearing_to_reuse: false,
            in_remove_task: false,
            max_recents: 16,
            info: None,
            pip: None,
            child_pip_task: None,
        }
    }

    /// `Task.getBaseIntent`.
    pub fn base_intent(&self) -> Option<&Intent> {
        self.intent.as_ref().or(self.affinity_intent.as_ref())
    }
    /// The same intent as [`Task::base_intent`], mutable (`AppTaskImpl.setExcludeFromRecents` edits its flags).
    pub fn base_intent_mut(&mut self) -> Option<&mut Intent> {
        if self.intent.is_some() {
            self.intent.as_mut()
        } else {
            self.affinity_intent.as_mut()
        }
    }
}
