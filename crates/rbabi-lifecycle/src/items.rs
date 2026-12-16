//! The `ClientTransactionItem`s of Android 16 QPR2 (`android.app.servertransaction.*`): what
//! system_server sends to an app inside `IApplicationThread.scheduleTransaction`.
//!
//! Every item is written by [`ClientTransactionItem::write_body`] exactly as its Java
//! `writeToParcel` does, *without* the class name that `Parcel.writeParcelable` puts in front (that
//! is added by [`crate::ClientTransaction`]). The order and the types of the fields come from
//! `frameworks/base/core/java/android/app/servertransaction/*.java` of `android16-qpr2-release`.
//!
//! `ActivityTransactionItem` subclasses start with `writeStrongBinder(activityToken)`
//! (`ActivityTransactionItem.java:96`); `WindowStateTransactionItem` subclasses start with
//! `writeStrongBinder(window.asBinder())` (`WindowStateTransactionItem.java:90`); the other
//! direct `ClientTransactionItem`s (`LaunchActivityItem`, `ConfigurationChangeItem`,
//! `WindowContext*Item`) have no common prefix.
//!
//! None of these items has an aconfig-gated branch in `writeToParcel`/`CREATOR` (checked: no
//! `Flags.` reference in the directory outside `TransactionExecutor`).

use rbabi_app::{
    ActivityInfo, Configuration, MergedConfiguration, ProfilerInfo,
};
use rbabi_intent::{Bundle, Intent, PersistableBundle};
use rbabi_window::insets::{InsetsSourceControlArray, InsetsState};
use rbabi_window::relayout::{ActivityWindowInfo, WindowRelayoutResult};
use rbabi_window::surface::SurfaceControl;
use rbbinder::parcelable::{read_typed_list, write_typed_list};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::result::*;
use crate::util::*;

/// `ActivityLifecycleItem` lifecycle states (`ActivityLifecycleItem.java:44-52`).
pub mod lifecycle_state {
    pub const UNDEFINED: i32 = -1;
    pub const PRE_ON_CREATE: i32 = 0;
    pub const ON_CREATE: i32 = 1;
    pub const ON_START: i32 = 2;
    pub const ON_RESUME: i32 = 3;
    pub const ON_PAUSE: i32 = 4;
    pub const ON_STOP: i32 = 5;
    pub const ON_DESTROY: i32 = 6;
    pub const ON_RESTART: i32 = 7;
}

/// `ActivityManager.PROCESS_STATE_UNKNOWN` (`ResumeActivityItem` skips the update for it).
pub const PROCESS_STATE_UNKNOWN: i32 = -1;
/// `ActivityManager.PROCESS_STATE_TOP`.
pub const PROCESS_STATE_TOP: i32 = 2;

// ---- the items ------------------------------------------------------------------------------

/// `LaunchActivityItem` (`LaunchActivityItem.java:215-247` write, `:249-290` read).
///
/// Order: activityToken, ident, `Configuration` curConfig (typed), `Configuration` overrideConfig
/// (typed), deviceId, referrer (String16), voiceInteractor (strong interface), procState,
/// `writeBundle(state)`, `writePersistableBundle(persistentState)`, typed list pendingResults,
/// typed list pendingNewIntents, typed `SceneTransitionInfo`, isForward, typed `ProfilerInfo`,
/// assistToken, activityClientController (strong interface), shareableActivityToken,
/// launchedFromBubble, taskFragmentToken, initialCallerInfoAccessToken, typed
/// `ActivityWindowInfo`, displayId, typed `Intent`, typed `ActivityInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchActivityItem {
    pub activity_token: BinderRef,
    pub ident: i32,
    pub cur_config: Configuration,
    pub override_config: Configuration,
    pub device_id: i32,
    pub referrer: Option<String>,
    pub voice_interactor: Option<BinderRef>,
    pub proc_state: i32,
    pub state: Option<Bundle>,
    pub persistent_state: Option<PersistableBundle>,
    pub pending_results: Option<Vec<ResultInfo>>,
    pub pending_new_intents: Option<Vec<ReferrerIntent>>,
    pub scene_transition_info: Option<SceneTransitionInfo>,
    pub is_forward: bool,
    pub profiler_info: Option<ProfilerInfo>,
    pub assist_token: BinderRef,
    pub activity_client_controller: Option<BinderRef>,
    pub shareable_activity_token: BinderRef,
    pub launched_from_bubble: bool,
    pub task_fragment_token: Option<BinderRef>,
    pub initial_caller_info_access_token: BinderRef,
    pub activity_window_info: ActivityWindowInfo,
    pub display_id: i32,
    pub intent: Intent,
    pub info: ActivityInfo,
}

impl LaunchActivityItem {
    fn write(&self, p: &mut Parcel) {
        write_binder(p, Some(&self.activity_token));
        p.write_i32(self.ident);
        typed(p, Some(&self.cur_config));
        typed(p, Some(&self.override_config));
        p.write_i32(self.device_id);
        p.write_string16(self.referrer.as_deref());
        write_binder(p, self.voice_interactor.as_ref());
        p.write_i32(self.proc_state);
        Bundle::write_nullable(p, self.state.as_ref());
        PersistableBundle::write_nullable(p, self.persistent_state.as_ref());
        write_typed_list(p, self.pending_results.as_deref());
        write_typed_list(p, self.pending_new_intents.as_deref());
        typed(p, self.scene_transition_info.as_ref());
        p.write_bool(self.is_forward);
        typed(p, self.profiler_info.as_ref());
        write_binder(p, Some(&self.assist_token));
        write_binder(p, self.activity_client_controller.as_ref());
        write_binder(p, Some(&self.shareable_activity_token));
        p.write_bool(self.launched_from_bubble);
        write_binder(p, self.task_fragment_token.as_ref());
        write_binder(p, Some(&self.initial_caller_info_access_token));
        typed(p, Some(&self.activity_window_info));
        p.write_i32(self.display_id);
        typed(p, Some(&self.intent));
        typed(p, Some(&self.info));
    }

    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(LaunchActivityItem {
            activity_token: read_binder_nn(p)?,
            ident: p.read_i32()?,
            cur_config: read_typed_nn(p)?,
            override_config: read_typed_nn(p)?,
            device_id: p.read_i32()?,
            referrer: p.read_string16()?,
            voice_interactor: read_binder(p)?,
            proc_state: p.read_i32()?,
            state: Bundle::read_nullable(p).map_err(abi)?,
            persistent_state: PersistableBundle::read_nullable(p).map_err(abi)?,
            pending_results: read_typed_list(p)?,
            pending_new_intents: read_typed_list(p)?,
            scene_transition_info: read_typed(p)?,
            is_forward: p.read_bool()?,
            profiler_info: read_typed(p)?,
            assist_token: read_binder_nn(p)?,
            activity_client_controller: read_binder(p)?,
            shareable_activity_token: read_binder_nn(p)?,
            launched_from_bubble: p.read_bool()?,
            task_fragment_token: read_binder(p)?,
            initial_caller_info_access_token: read_binder_nn(p)?,
            activity_window_info: read_typed_nn(p)?,
            display_id: p.read_i32()?,
            intent: read_typed_nn(p)?,
            info: read_typed_nn(p)?,
        })
    }
}

/// `ResumeActivityItem` (`ResumeActivityItem.java:120-135`): token, procState, isForward,
/// shouldSendCompatFakeFocus.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeActivityItem {
    pub activity_token: BinderRef,
    pub proc_state: i32,
    pub is_forward: bool,
    pub should_send_compat_fake_focus: bool,
}

/// `PauseActivityItem` (`PauseActivityItem.java:100-115`): token, finished, userLeaving,
/// dontReport, autoEnteringPip. The server passes `pauseImmediately` as `dontReport`
/// (`TaskFragment.schedulePauseActivity`, `TaskFragment.java:2103`); the shortcut constructor
/// `PauseActivityItem(token)` means `dontReport = true`.
#[derive(Debug, Clone, PartialEq)]
pub struct PauseActivityItem {
    pub activity_token: BinderRef,
    pub finished: bool,
    pub user_leaving: bool,
    pub dont_report: bool,
    pub auto_entering_pip: bool,
}

/// `StopActivityItem`: the token only.
#[derive(Debug, Clone, PartialEq)]
pub struct StopActivityItem {
    pub activity_token: BinderRef,
}

/// `DestroyActivityItem`: token, finished.
#[derive(Debug, Clone, PartialEq)]
pub struct DestroyActivityItem {
    pub activity_token: BinderRef,
    pub finished: bool,
}

/// `StartActivityItem`: token, typed `SceneTransitionInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct StartActivityItem {
    pub activity_token: BinderRef,
    pub scene_transition_info: Option<SceneTransitionInfo>,
}

/// `NewIntentItem` (`NewIntentItem.java`): token, `writeBoolean(resume)`, typed list of
/// `ReferrerIntent`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewIntentItem {
    pub activity_token: BinderRef,
    pub resume: bool,
    pub intents: Option<Vec<ReferrerIntent>>,
}

/// `ActivityResultItem`: token, typed list of `ResultInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityResultItem {
    pub activity_token: BinderRef,
    pub results: Option<Vec<ResultInfo>>,
}

/// `ActivityRelaunchItem` (`ActivityRelaunchItem.java`): token, typed list pendingResults, typed
/// list pendingNewIntents, typed `MergedConfiguration`, typed `ActivityWindowInfo`, configChanges,
/// preserveWindow, displayId.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityRelaunchItem {
    pub activity_token: BinderRef,
    pub pending_results: Option<Vec<ResultInfo>>,
    pub pending_new_intents: Option<Vec<ReferrerIntent>>,
    pub config: MergedConfiguration,
    pub activity_window_info: ActivityWindowInfo,
    pub config_changes: i32,
    pub preserve_window: bool,
    pub display_id: i32,
}

/// `ActivityConfigurationChangeItem`: token, typed `Configuration`, typed `ActivityWindowInfo`,
/// displayId.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityConfigurationChangeItem {
    pub activity_token: BinderRef,
    pub configuration: Configuration,
    pub activity_window_info: ActivityWindowInfo,
    pub display_id: i32,
}

/// `ConfigurationChangeItem` (process-wide config; no token): typed `Configuration`, deviceId.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigurationChangeItem {
    pub configuration: Configuration,
    pub device_id: i32,
}

/// `TopResumedActivityChangeItem`: token, onTop.
#[derive(Debug, Clone, PartialEq)]
pub struct TopResumedActivityChangeItem {
    pub activity_token: BinderRef,
    pub on_top: bool,
}

/// `MoveToDisplayItem`: token, targetDisplayId, typed `Configuration`, typed `ActivityWindowInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveToDisplayItem {
    pub activity_token: BinderRef,
    pub target_display_id: i32,
    pub configuration: Configuration,
    pub activity_window_info: ActivityWindowInfo,
}

/// `EnterPipRequestedItem`: the token only.
#[derive(Debug, Clone, PartialEq)]
pub struct EnterPipRequestedItem {
    pub activity_token: BinderRef,
}

/// `PipStateTransactionItem`: token, then `PictureInPictureUiState.writeToParcel` **inline** (no
/// typed-object marker, `PipStateTransactionItem.java:80`).
#[derive(Debug, Clone, PartialEq)]
pub struct PipStateTransactionItem {
    pub activity_token: BinderRef,
    pub pip_state: PictureInPictureUiState,
}

/// `TransferSplashScreenViewStateItem`: token, typed `SplashScreenViewParcelable` (opaque, see
/// below), typed `SurfaceControl`.
///
/// `SplashScreenViewParcelable` carries `Bitmap`s and a `SurfacePackage` (file descriptors and
/// binders); it is only produced by the starting-window machinery, which Rubisco does not have.
/// Writing is supported for an absent value and for **raw bytes** the caller produced; reading a
/// present one is refused (its length cannot be known).
#[derive(Debug, Clone)]
pub struct TransferSplashScreenViewStateItem {
    pub activity_token: BinderRef,
    /// The exact bytes `SplashScreenViewParcelable.writeToParcel` produced (no fds/binders).
    pub splash_screen_view: Option<Vec<u8>>,
    pub starting_window_leash: Option<SurfaceControl>,
}

impl PartialEq for TransferSplashScreenViewStateItem {
    fn eq(&self, o: &Self) -> bool {
        self.activity_token == o.activity_token && self.splash_screen_view == o.splash_screen_view
    }
}

/// `RefreshCallbackItem`: token, postExecutionState.
#[derive(Debug, Clone, PartialEq)]
pub struct RefreshCallbackItem {
    pub activity_token: BinderRef,
    pub post_execution_state: i32,
}

/// `WindowStateResizeItem` (`WindowStateResizeItem.java:150-178`): the `IWindow` binder, then
/// `WindowRelayoutResult.writeToParcel` inline (frames, merged configuration, insets state,
/// typed active controls, syncSeqId, typed activityWindowInfo), reportDraw, forceLayout,
/// displayId, syncWithBuffers, dragResizing.
#[derive(Debug, Clone)]
pub struct WindowStateResizeItem {
    pub window: BinderRef,
    pub layout: WindowRelayoutResult<Configuration>,
    pub report_draw: bool,
    pub force_layout: bool,
    pub display_id: i32,
    pub sync_with_buffers: bool,
    pub drag_resizing: bool,
}

impl PartialEq for WindowStateResizeItem {
    fn eq(&self, o: &Self) -> bool {
        self.window == o.window
            && self.layout.frames == o.layout.frames
            && self.layout.merged_configuration == o.layout.merged_configuration
            && self.layout.insets_state == o.layout.insets_state
            && self.layout.sync_seq_id == o.layout.sync_seq_id
            && self.layout.activity_window_info == o.layout.activity_window_info
            && (self.report_draw, self.force_layout, self.display_id, self.sync_with_buffers, self.drag_resizing)
                == (o.report_draw, o.force_layout, o.display_id, o.sync_with_buffers, o.drag_resizing)
    }
}

/// `WindowStateInsetsControlChangeItem`: the `IWindow` binder, typed `InsetsState`, typed
/// `InsetsSourceControl.Array`.
#[derive(Debug, Clone)]
pub struct WindowStateInsetsControlChangeItem {
    pub window: BinderRef,
    pub insets_state: InsetsState,
    pub active_controls: InsetsSourceControlArray,
}

impl PartialEq for WindowStateInsetsControlChangeItem {
    fn eq(&self, o: &Self) -> bool {
        self.window == o.window && self.insets_state == o.insets_state
    }
}

/// `WindowContextInfoChangeItem` (no token): clientToken, typed `WindowContextInfo` (= typed
/// `Configuration` + displayId).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowContextInfoChangeItem {
    pub client_token: BinderRef,
    pub configuration: Configuration,
    pub display_id: i32,
}

/// `WindowContextWindowRemovalItem`: clientToken.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowContextWindowRemovalItem {
    pub client_token: BinderRef,
}

// ---- the registry ---------------------------------------------------------------------------

/// Any `ClientTransactionItem` this crate knows (the classes of `android.app.servertransaction`
/// that `ClientTransaction.CREATOR` can read in Android 16 QPR2).
#[derive(Debug, Clone, PartialEq)]
pub enum ClientTransactionItem {
    LaunchActivity(Box<LaunchActivityItem>),
    ResumeActivity(ResumeActivityItem),
    PauseActivity(PauseActivityItem),
    StopActivity(StopActivityItem),
    DestroyActivity(DestroyActivityItem),
    StartActivity(StartActivityItem),
    NewIntent(NewIntentItem),
    ActivityResult(ActivityResultItem),
    ActivityRelaunch(ActivityRelaunchItem),
    ActivityConfigurationChange(ActivityConfigurationChangeItem),
    ConfigurationChange(ConfigurationChangeItem),
    TopResumedActivityChange(TopResumedActivityChangeItem),
    MoveToDisplay(MoveToDisplayItem),
    EnterPipRequested(EnterPipRequestedItem),
    PipStateTransaction(PipStateTransactionItem),
    TransferSplashScreenViewState(TransferSplashScreenViewStateItem),
    RefreshCallback(RefreshCallbackItem),
    WindowStateResize(Box<WindowStateResizeItem>),
    WindowStateInsetsControlChange(Box<WindowStateInsetsControlChangeItem>),
    WindowContextInfoChange(WindowContextInfoChangeItem),
    WindowContextWindowRemoval(WindowContextWindowRemovalItem),
}

/// `Class.getName()` of every item, the string `writeParcelable` puts in front of its data.
pub mod class_name {
    const P: &str = "android.app.servertransaction.";
    pub const LAUNCH_ACTIVITY: &str = "android.app.servertransaction.LaunchActivityItem";
    pub const RESUME_ACTIVITY: &str = "android.app.servertransaction.ResumeActivityItem";
    pub const PAUSE_ACTIVITY: &str = "android.app.servertransaction.PauseActivityItem";
    pub const STOP_ACTIVITY: &str = "android.app.servertransaction.StopActivityItem";
    pub const DESTROY_ACTIVITY: &str = "android.app.servertransaction.DestroyActivityItem";
    pub const START_ACTIVITY: &str = "android.app.servertransaction.StartActivityItem";
    pub const NEW_INTENT: &str = "android.app.servertransaction.NewIntentItem";
    pub const ACTIVITY_RESULT: &str = "android.app.servertransaction.ActivityResultItem";
    pub const ACTIVITY_RELAUNCH: &str = "android.app.servertransaction.ActivityRelaunchItem";
    pub const ACTIVITY_CONFIGURATION_CHANGE: &str =
        "android.app.servertransaction.ActivityConfigurationChangeItem";
    pub const CONFIGURATION_CHANGE: &str = "android.app.servertransaction.ConfigurationChangeItem";
    pub const TOP_RESUMED_ACTIVITY_CHANGE: &str =
        "android.app.servertransaction.TopResumedActivityChangeItem";
    pub const MOVE_TO_DISPLAY: &str = "android.app.servertransaction.MoveToDisplayItem";
    pub const ENTER_PIP_REQUESTED: &str = "android.app.servertransaction.EnterPipRequestedItem";
    pub const PIP_STATE_TRANSACTION: &str = "android.app.servertransaction.PipStateTransactionItem";
    pub const TRANSFER_SPLASH_SCREEN_VIEW_STATE: &str =
        "android.app.servertransaction.TransferSplashScreenViewStateItem";
    pub const REFRESH_CALLBACK: &str = "android.app.servertransaction.RefreshCallbackItem";
    pub const WINDOW_STATE_RESIZE: &str = "android.app.servertransaction.WindowStateResizeItem";
    pub const WINDOW_STATE_INSETS_CONTROL_CHANGE: &str =
        "android.app.servertransaction.WindowStateInsetsControlChangeItem";
    pub const WINDOW_CONTEXT_INFO_CHANGE: &str =
        "android.app.servertransaction.WindowContextInfoChangeItem";
    pub const WINDOW_CONTEXT_WINDOW_REMOVAL: &str =
        "android.app.servertransaction.WindowContextWindowRemovalItem";
    #[allow(dead_code)]
    pub(crate) const PREFIX: &str = P;
}

impl ClientTransactionItem {
    /// The class name written in front of the item.
    pub fn class_name(&self) -> &'static str {
        use ClientTransactionItem::*;
        match self {
            LaunchActivity(_) => class_name::LAUNCH_ACTIVITY,
            ResumeActivity(_) => class_name::RESUME_ACTIVITY,
            PauseActivity(_) => class_name::PAUSE_ACTIVITY,
            StopActivity(_) => class_name::STOP_ACTIVITY,
            DestroyActivity(_) => class_name::DESTROY_ACTIVITY,
            StartActivity(_) => class_name::START_ACTIVITY,
            NewIntent(_) => class_name::NEW_INTENT,
            ActivityResult(_) => class_name::ACTIVITY_RESULT,
            ActivityRelaunch(_) => class_name::ACTIVITY_RELAUNCH,
            ActivityConfigurationChange(_) => class_name::ACTIVITY_CONFIGURATION_CHANGE,
            ConfigurationChange(_) => class_name::CONFIGURATION_CHANGE,
            TopResumedActivityChange(_) => class_name::TOP_RESUMED_ACTIVITY_CHANGE,
            MoveToDisplay(_) => class_name::MOVE_TO_DISPLAY,
            EnterPipRequested(_) => class_name::ENTER_PIP_REQUESTED,
            PipStateTransaction(_) => class_name::PIP_STATE_TRANSACTION,
            TransferSplashScreenViewState(_) => class_name::TRANSFER_SPLASH_SCREEN_VIEW_STATE,
            RefreshCallback(_) => class_name::REFRESH_CALLBACK,
            WindowStateResize(_) => class_name::WINDOW_STATE_RESIZE,
            WindowStateInsetsControlChange(_) => class_name::WINDOW_STATE_INSETS_CONTROL_CHANGE,
            WindowContextInfoChange(_) => class_name::WINDOW_CONTEXT_INFO_CHANGE,
            WindowContextWindowRemoval(_) => class_name::WINDOW_CONTEXT_WINDOW_REMOVAL,
        }
    }

    /// `ClientTransactionItem.getActivityToken()`: the activity an item targets, if any.
    pub fn activity_token(&self) -> Option<&BinderRef> {
        use ClientTransactionItem::*;
        match self {
            LaunchActivity(i) => Some(&i.activity_token),
            ResumeActivity(i) => Some(&i.activity_token),
            PauseActivity(i) => Some(&i.activity_token),
            StopActivity(i) => Some(&i.activity_token),
            DestroyActivity(i) => Some(&i.activity_token),
            StartActivity(i) => Some(&i.activity_token),
            NewIntent(i) => Some(&i.activity_token),
            ActivityResult(i) => Some(&i.activity_token),
            ActivityRelaunch(i) => Some(&i.activity_token),
            ActivityConfigurationChange(i) => Some(&i.activity_token),
            TopResumedActivityChange(i) => Some(&i.activity_token),
            MoveToDisplay(i) => Some(&i.activity_token),
            EnterPipRequested(i) => Some(&i.activity_token),
            PipStateTransaction(i) => Some(&i.activity_token),
            TransferSplashScreenViewState(i) => Some(&i.activity_token),
            RefreshCallback(i) => Some(&i.activity_token),
            ConfigurationChange(_) | WindowStateResize(_) | WindowStateInsetsControlChange(_)
            | WindowContextInfoChange(_) | WindowContextWindowRemoval(_) => None,
        }
    }

    /// `isActivityLifecycleItem()`: Resume, Pause, Stop, Destroy, Start.
    pub fn is_activity_lifecycle_item(&self) -> bool {
        self.target_state().is_some()
    }

    /// `ActivityLifecycleItem.getTargetState()` (`None` for the other items).
    pub fn target_state(&self) -> Option<i32> {
        use ClientTransactionItem::*;
        match self {
            StartActivity(_) => Some(lifecycle_state::ON_START),
            ResumeActivity(_) => Some(lifecycle_state::ON_RESUME),
            PauseActivity(_) => Some(lifecycle_state::ON_PAUSE),
            StopActivity(_) => Some(lifecycle_state::ON_STOP),
            DestroyActivity(_) => Some(lifecycle_state::ON_DESTROY),
            _ => None,
        }
    }

    /// Writes the item as its `writeToParcel` does (without the class name).
    pub fn write_body(&self, p: &mut Parcel) {
        use ClientTransactionItem::*;
        match self {
            LaunchActivity(i) => i.write(p),
            ResumeActivity(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_i32(i.proc_state);
                p.write_bool(i.is_forward);
                p.write_bool(i.should_send_compat_fake_focus);
            }
            PauseActivity(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_bool(i.finished);
                p.write_bool(i.user_leaving);
                p.write_bool(i.dont_report);
                p.write_bool(i.auto_entering_pip);
            }
            StopActivity(i) => write_binder(p, Some(&i.activity_token)),
            DestroyActivity(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_bool(i.finished);
            }
            StartActivity(i) => {
                write_binder(p, Some(&i.activity_token));
                typed(p, i.scene_transition_info.as_ref());
            }
            NewIntent(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_bool(i.resume);
                write_typed_list(p, i.intents.as_deref());
            }
            ActivityResult(i) => {
                write_binder(p, Some(&i.activity_token));
                write_typed_list(p, i.results.as_deref());
            }
            ActivityRelaunch(i) => {
                write_binder(p, Some(&i.activity_token));
                write_typed_list(p, i.pending_results.as_deref());
                write_typed_list(p, i.pending_new_intents.as_deref());
                typed(p, Some(&i.config));
                typed(p, Some(&i.activity_window_info));
                p.write_i32(i.config_changes);
                p.write_bool(i.preserve_window);
                p.write_i32(i.display_id);
            }
            ActivityConfigurationChange(i) => {
                write_binder(p, Some(&i.activity_token));
                typed(p, Some(&i.configuration));
                typed(p, Some(&i.activity_window_info));
                p.write_i32(i.display_id);
            }
            ConfigurationChange(i) => {
                typed(p, Some(&i.configuration));
                p.write_i32(i.device_id);
            }
            TopResumedActivityChange(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_bool(i.on_top);
            }
            MoveToDisplay(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_i32(i.target_display_id);
                typed(p, Some(&i.configuration));
                typed(p, Some(&i.activity_window_info));
            }
            EnterPipRequested(i) => write_binder(p, Some(&i.activity_token)),
            PipStateTransaction(i) => {
                write_binder(p, Some(&i.activity_token));
                i.pip_state.write_to_parcel(p);
            }
            TransferSplashScreenViewState(i) => {
                write_binder(p, Some(&i.activity_token));
                match &i.splash_screen_view {
                    Some(raw) => {
                        p.write_i32(1);
                        p.write_bytes_padded(raw);
                    }
                    None => p.write_i32(0),
                }
                typed(p, i.starting_window_leash.as_ref());
            }
            RefreshCallback(i) => {
                write_binder(p, Some(&i.activity_token));
                p.write_i32(i.post_execution_state);
            }
            WindowStateResize(i) => {
                write_binder(p, Some(&i.window));
                i.layout.write_to_parcel(p);
                p.write_bool(i.report_draw);
                p.write_bool(i.force_layout);
                p.write_i32(i.display_id);
                p.write_bool(i.sync_with_buffers);
                p.write_bool(i.drag_resizing);
            }
            WindowStateInsetsControlChange(i) => {
                write_binder(p, Some(&i.window));
                typed(p, Some(&i.insets_state));
                typed(p, Some(&i.active_controls));
            }
            WindowContextInfoChange(i) => {
                write_binder(p, Some(&i.client_token));
                // `WindowContextInfo.writeToParcel` as a typed object: marker, typed Configuration, displayId.
                p.write_i32(1);
                typed(p, Some(&i.configuration));
                p.write_i32(i.display_id);
            }
            WindowContextWindowRemoval(i) => write_binder(p, Some(&i.client_token)),
        }
    }

    /// Reads the body of the item of class `class` (the mirror of [`write_body`](Self::write_body)).
    /// An unknown class is `BAD_TYPE`.
    pub fn read_body(class: &str, p: &mut Parcel) -> PResult<ClientTransactionItem> {
        use ClientTransactionItem as I;
        Ok(match class {
            class_name::LAUNCH_ACTIVITY => I::LaunchActivity(Box::new(LaunchActivityItem::read(p)?)),
            class_name::RESUME_ACTIVITY => I::ResumeActivity(ResumeActivityItem {
                activity_token: read_binder_nn(p)?,
                proc_state: p.read_i32()?,
                is_forward: p.read_bool()?,
                should_send_compat_fake_focus: p.read_bool()?,
            }),
            class_name::PAUSE_ACTIVITY => I::PauseActivity(PauseActivityItem {
                activity_token: read_binder_nn(p)?,
                finished: p.read_bool()?,
                user_leaving: p.read_bool()?,
                dont_report: p.read_bool()?,
                auto_entering_pip: p.read_bool()?,
            }),
            class_name::STOP_ACTIVITY => I::StopActivity(StopActivityItem { activity_token: read_binder_nn(p)? }),
            class_name::DESTROY_ACTIVITY => I::DestroyActivity(DestroyActivityItem {
                activity_token: read_binder_nn(p)?,
                finished: p.read_bool()?,
            }),
            class_name::START_ACTIVITY => I::StartActivity(StartActivityItem {
                activity_token: read_binder_nn(p)?,
                scene_transition_info: read_typed(p)?,
            }),
            class_name::NEW_INTENT => I::NewIntent(NewIntentItem {
                activity_token: read_binder_nn(p)?,
                resume: p.read_bool()?,
                intents: read_typed_list(p)?,
            }),
            class_name::ACTIVITY_RESULT => I::ActivityResult(ActivityResultItem {
                activity_token: read_binder_nn(p)?,
                results: read_typed_list(p)?,
            }),
            class_name::ACTIVITY_RELAUNCH => I::ActivityRelaunch(ActivityRelaunchItem {
                activity_token: read_binder_nn(p)?,
                pending_results: read_typed_list(p)?,
                pending_new_intents: read_typed_list(p)?,
                config: read_typed_nn(p)?,
                activity_window_info: read_typed_nn(p)?,
                config_changes: p.read_i32()?,
                preserve_window: p.read_bool()?,
                display_id: p.read_i32()?,
            }),
            class_name::ACTIVITY_CONFIGURATION_CHANGE => {
                I::ActivityConfigurationChange(ActivityConfigurationChangeItem {
                    activity_token: read_binder_nn(p)?,
                    configuration: read_typed_nn(p)?,
                    activity_window_info: read_typed_nn(p)?,
                    display_id: p.read_i32()?,
                })
            }
            class_name::CONFIGURATION_CHANGE => I::ConfigurationChange(ConfigurationChangeItem {
                configuration: read_typed_nn(p)?,
                device_id: p.read_i32()?,
            }),
            class_name::TOP_RESUMED_ACTIVITY_CHANGE => I::TopResumedActivityChange(TopResumedActivityChangeItem {
                activity_token: read_binder_nn(p)?,
                on_top: p.read_bool()?,
            }),
            class_name::MOVE_TO_DISPLAY => I::MoveToDisplay(MoveToDisplayItem {
                activity_token: read_binder_nn(p)?,
                target_display_id: p.read_i32()?,
                configuration: read_typed_nn(p)?,
                activity_window_info: read_typed_nn(p)?,
            }),
            class_name::ENTER_PIP_REQUESTED => {
                I::EnterPipRequested(EnterPipRequestedItem { activity_token: read_binder_nn(p)? })
            }
            class_name::PIP_STATE_TRANSACTION => I::PipStateTransaction(PipStateTransactionItem {
                activity_token: read_binder_nn(p)?,
                pip_state: PictureInPictureUiState::read_from_parcel(p)?,
            }),
            class_name::TRANSFER_SPLASH_SCREEN_VIEW_STATE => {
                let activity_token = read_binder_nn(p)?;
                if p.read_i32()? != 0 {
                    return Err(BAD_TYPE); // SplashScreenViewParcelable: length unknown (see the type's docs)
                }
                I::TransferSplashScreenViewState(TransferSplashScreenViewStateItem {
                    activity_token,
                    splash_screen_view: None,
                    starting_window_leash: read_typed(p)?,
                })
            }
            class_name::REFRESH_CALLBACK => I::RefreshCallback(RefreshCallbackItem {
                activity_token: read_binder_nn(p)?,
                post_execution_state: p.read_i32()?,
            }),
            class_name::WINDOW_STATE_RESIZE => {
                let window = read_binder_nn(p)?;
                I::WindowStateResize(Box::new(WindowStateResizeItem {
                    window,
                    layout: WindowRelayoutResult::<Configuration>::read_from_parcel(p)?,
                    report_draw: p.read_bool()?,
                    force_layout: p.read_bool()?,
                    display_id: p.read_i32()?,
                    sync_with_buffers: p.read_bool()?,
                    drag_resizing: p.read_bool()?,
                }))
            }
            class_name::WINDOW_STATE_INSETS_CONTROL_CHANGE => {
                I::WindowStateInsetsControlChange(Box::new(WindowStateInsetsControlChangeItem {
                    window: read_binder_nn(p)?,
                    insets_state: read_typed_nn(p)?,
                    active_controls: read_typed_nn(p)?,
                }))
            }
            class_name::WINDOW_CONTEXT_INFO_CHANGE => {
                let client_token = read_binder_nn(p)?;
                if p.read_i32()? == 0 {
                    return Err(UNEXPECTED_NULL);
                }
                I::WindowContextInfoChange(WindowContextInfoChangeItem {
                    client_token,
                    configuration: read_typed_nn(p)?,
                    display_id: p.read_i32()?,
                })
            }
            class_name::WINDOW_CONTEXT_WINDOW_REMOVAL => {
                I::WindowContextWindowRemoval(WindowContextWindowRemovalItem { client_token: read_binder_nn(p)? })
            }
            _ => return Err(BAD_TYPE),
        })
    }
}
