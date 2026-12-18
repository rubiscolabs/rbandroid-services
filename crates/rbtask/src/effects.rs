//! Effects: everything the core asks the outside world to do. The core never performs I/O; it
//! appends effects in program order and the adapter drains them (`TaskManager::drain_effects`)
//! after each input and applies them in order.
//!
//! The `ClientTransactionItem` each client-bound effect maps to is named in its doc comment
//! (`android.app.servertransaction.*`). Effects for the same `app` that are emitted
//! consecutively by one input may be batched into one `ClientTransaction`, as Android does.

use crate::types::*;

/// What the client should do after `LaunchActivityItem` (the "desired final state" lifecycle item).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinalState {
    /// `ResumeActivityItem(token, isForward, shouldSendCompatFakeFocus)`.
    Resume { is_forward: bool, send_compat_fake_focus: bool },
    /// `PauseActivityItem(token)`: visible but not resumed.
    Pause,
    /// `StopActivityItem(token)`: launched invisible.
    Stop,
}

/// `LaunchActivityItem` (+ final lifecycle item). See `ActivityTaskSupervisor.realStartActivityLocked`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchActivity {
    pub app: AppThread,
    pub pid: Pid,
    pub token: ActivityToken,
    pub task: TaskId,
    pub intent: Intent,
    pub info: ActivityInfo,
    /// `ActivityRecord.getSavedState()` (`Bundle state`), `None` on a fresh launch.
    pub saved_state: Option<StateHandle>,
    /// Pending `onActivityResult`s, only when launching to resume (`andResume`).
    pub pending_results: Vec<ResultInfo>,
    /// Pending `onNewIntent`s, only when launching to resume.
    pub pending_new_intents: Vec<ReferrerIntent>,
    pub is_forward: bool,
    pub referrer: Option<String>,
    pub config: Configuration,
    /// `ActivityRecord.launchCount` after this launch (restarts after process death count).
    pub launch_count: u32,
    /// First activity ever launched in this process: the client wants the
    /// `IActivityClientController` binder in the item (`activityClientController != null`).
    pub include_client_controller: bool,
    pub then: FinalState,
}

/// One effect. Variants documented with the Android call they correspond to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    // ---- process management (AMS `startProcessAsync`) ----
    /// Start the process `process_name` for uid `uid` (zygote fork). The adapter must later call
    /// `process_attached` (or `process_start_failed`). `for_activity` is the hosting record.
    StartProcess {
        process_name: String,
        uid: Uid,
        package: String,
        for_activity: ActivityToken,
        /// The activity is the top running one of a visible task (`HOSTING_TYPE_TOP_ACTIVITY`).
        is_top: bool,
    },

    // ---- client transactions (IApplicationThread.scheduleTransaction) ----
    /// `LaunchActivityItem` + lifecycle item.
    Launch(Box<LaunchActivity>),
    /// `ResumeActivityItem`. Preceded by `ActivityResult`/`NewIntent` effects if any were pending.
    Resume { app: AppThread, token: ActivityToken, is_forward: bool, send_compat_fake_focus: bool },
    /// `PauseActivityItem(token, finished, userLeaving, pauseImmediately, autoEnteringPip)`.
    Pause {
        app: AppThread,
        token: ActivityToken,
        finishing: bool,
        user_leaving: bool,
        pause_immediately: bool,
        /// `PauseActivityItem.mAutoEnteringPip`: the activity is pausing because it auto-enters picture-in-picture, so the
        /// client sets `isInPictureInPictureMode()` before `onPause` (`ActivityThread.handlePauseActivity`).
        auto_entering_pip: bool,
    },
    /// `StopActivityItem`.
    Stop { app: AppThread, token: ActivityToken },
    /// `StartActivityItem` (activity visible but not resumed after having been stopped).
    Start { app: AppThread, token: ActivityToken },
    /// `DestroyActivityItem(token, finished)`.
    Destroy { app: AppThread, token: ActivityToken, finishing: bool },
    /// `NewIntentItem(token, intents, resume)`.
    NewIntent {
        app: AppThread,
        token: ActivityToken,
        intents: Vec<ReferrerIntent>,
        /// The activity is RESUMED: client must stay resumed after the callback.
        resume: bool,
    },
    /// `ActivityResultItem(token, results)`.
    ActivityResult { app: AppThread, token: ActivityToken, results: Vec<ResultInfo> },
    /// `ActivityConfigurationChangeItem` (activity handles the change itself).
    ConfigChange { app: AppThread, token: ActivityToken, config: Configuration },
    /// `ActivityRelaunchItem` (+ final lifecycle item): the activity does not handle the change.
    Relaunch {
        app: AppThread,
        token: ActivityToken,
        config: Configuration,
        pending_results: Vec<ResultInfo>,
        pending_new_intents: Vec<ReferrerIntent>,
        /// The lifecycle item that follows the relaunch (the state the activity ends in).
        then: FinalState,
    },
    /// `TopResumedActivityChangeItem(token, onTop)`.
    TopResumedChange { app: AppThread, token: ActivityToken, on_top: bool },
    /// `EnterPipRequestedItem`: the system asks the activity to enter picture-in-picture
    /// (`ActivityClientController.requestPictureInPictureMode`); the client calls `onPictureInPictureRequested()`.
    EnterPipRequested { app: AppThread, token: ActivityToken },
    /// `PipStateTransactionItem(token, PictureInPictureUiState)`: `Activity.onPictureInPictureUiStateChanged`.
    PipUiState { app: AppThread, token: ActivityToken, stashed: bool, transitioning_to_pip: bool },
    /// `IRequestFinishCallback.requestFinish()` (default `onBackPressed`): the client finishes the
    /// activity itself, which comes back as `finish_activity`.
    RequestFinish { token: ActivityToken },

    // ---- window manager (rbwm: `AppWindowToken` / `ActivityRecord` windows) ----
    /// A record joined the hierarchy (`addAppToken`/`new ActivityRecord`).
    ActivityAdded { token: ActivityToken, task: TaskId, component: ComponentName },
    /// The activity needs a starting window (splash screen) until its first window has drawn (`ActivityRecord.showStartingWindow` with
    /// `STARTING_WINDOW_TYPE_SPLASH_SCREEN`): it opens a task (`new_task`) and/or its process is not running yet (`!process_running`).
    /// Always right after `ActivityAdded` of the same token.
    StartingWindow { token: ActivityToken, task: TaskId, new_task: bool, process_running: bool },
    /// A record left the hierarchy for good (`removeAppToken`).
    ActivityRemoved { token: ActivityToken, task: TaskId },
    /// A record moved to another task (`ActivityRecord.reparent`, task affinity): move its windows.
    ActivityMoved { token: ActivityToken, from: TaskId, to: TaskId },
    /// `ActivityRecord.setVisibility` / `setVisibleRequested`: show or hide the app's windows.
    WindowVisibility { token: ActivityToken, visible: bool },

    // ---- shell (one task == one window) ----
    /// `ITaskStackListener.onTaskCreated`.
    TaskCreated {
        task: TaskId,
        real_activity: Option<ComponentName>,
        affinity: Option<String>,
        resizeable: bool,
        user_id: UserId,
    },
    /// `ITaskStackListener.onTaskRemoved`: close the window.
    TaskRemoved { task: TaskId },
    /// `onTaskMovedToFront` / `moveTaskToFront`: raise + focus the window (it is also marked visible).
    TaskToFront { task: TaskId },
    /// `moveTaskToBack`: lower the window (it stays visible unless the shell decides otherwise).
    TaskToBack { task: TaskId },
    /// The task's base intent / top activity / activity count changed (`onTaskStackChanged`).
    TaskChanged { task: TaskId },
    /// The recents list changed (`mTaskNotificationController.notifyTaskListUpdated`).
    RecentsChanged,

    // ---- picture-in-picture (the shell draws the PiP window; see `docs/core/rbtask.md` "Picture-in-picture") ----
    /// The task's window is now (`pinned`) or no longer the picture-in-picture window (`RootWindowContainer.notifyActivityPipModeChanged`,
    /// the windowing mode of the task became / stopped being `WINDOWING_MODE_PINNED`). `TaskManager::task_bounds`-like data
    /// comes from `pip_info(task)`.
    PipModeChanged { task: TaskId, pinned: bool },
    /// The PiP params (aspect ratio, actions, title...) or the bounds of the pinned task changed
    /// (`Task.onPictureInPictureParamsChanged` -> `dispatchTaskInfoChangedIfNeeded(force)`).
    PipParamsChanged { task: TaskId },
    /// `ITaskStackListener.onActivityPinned(packageName, userId, taskId, rootTaskId)`.
    ActivityPinned { task: TaskId, package: String, user_id: UserId },
    /// `ITaskStackListener.onActivityUnpinned()`.
    ActivityUnpinned,
}

/// The host side of the seam: the adapter implements this and calls
/// `TaskManager::flush(&mut host)` after every input. Tests use [`RecordingHost`].
pub trait Host {
    fn effect(&mut self, effect: Effect);
}

/// A `Host` that records everything (the test fake).
#[derive(Default, Debug)]
pub struct RecordingHost {
    pub effects: Vec<Effect>,
}

impl Host for RecordingHost {
    fn effect(&mut self, effect: Effect) {
        self.effects.push(effect);
    }
}

/// Permission policy (`ActivityTaskManagerService.checkPermission`): answered by the adapter from
/// the permission service.
pub trait Policy: Send + Sync {
    fn check_permission(&self, permission: &str, pid: Pid, uid: Uid) -> bool;

    /// `ActivityRecord.checkEnterPictureInPictureAppOpsState`: `AppOpsManager.OP_PICTURE_IN_PICTURE` is `MODE_ALLOWED`
    /// for the package (the default mode of the op is allowed).
    fn check_pip_app_op(&self, _uid: Uid, _package: &str) -> bool {
        true
    }
}

/// Grants every permission except `START_ANY_ACTIVITY` (default), so the `exported` /
/// `android:permission` checks of `startActivity` still apply.
#[derive(Default, Debug, Clone)]
pub struct AllowAll;
impl Policy for AllowAll {
    fn check_permission(&self, permission: &str, _pid: Pid, _uid: Uid) -> bool {
        permission != "android.permission.START_ANY_ACTIVITY"
    }
}
