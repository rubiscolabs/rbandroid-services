//! Plain data types of the task manager core: ids, intents, `ActivityInfo`, results, configuration.
//!
//! Field names follow the Android class they model (`android.content.Intent`,
//! `android.content.pm.ActivityInfo`, `android.app.ResultInfo`, ...). Conversion to and from the
//! wire parcelables is the binder adapter's job.

use std::collections::BTreeSet;

/// Task id (`Task.mTaskId`). Ids are allocated by the core, starting at 1, never reused.
pub type TaskId = i32;
pub const INVALID_TASK_ID: TaskId = -1;
pub type Pid = i32;
pub type Uid = i32;
pub type UserId = i32;

pub const SYSTEM_UID: Uid = 1000;
pub const ROOT_UID: Uid = 0;
pub const PER_USER_RANGE: Uid = 100_000;
pub const FIRST_APPLICATION_UID: Uid = 10_000;
pub const FIRST_ISOLATED_UID: Uid = 99_000;
pub const LAST_ISOLATED_UID: Uid = 99_999;
pub const INVALID_UID: Uid = -1;

/// Identity of one `ActivityRecord` (the server side of `ActivityRecord.token`). The adapter owns
/// the mapping token <-> `IBinder`. Allocated by the core, never reused.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActivityToken(pub u64);

/// Opaque handle of a client `IApplicationThread` (what lifecycle transactions are sent to).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppThread(pub u64);

/// Opaque handle of a saved-instance-state `Bundle` the adapter keeps (`ActivityRecord.mIcicle`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StateHandle(pub u64);

/// `android.content.ComponentName`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ComponentName {
    pub package: String,
    pub class: String,
}

impl ComponentName {
    pub fn new(package: &str, class: &str) -> Self {
        Self { package: package.to_string(), class: class.to_string() }
    }
    /// `flattenToShortString`.
    pub fn flatten_to_short_string(&self) -> String {
        match self.class.strip_prefix(&self.package) {
            Some(rest) if rest.starts_with('.') => format!("{}/{}", self.package, rest),
            _ => format!("{}/{}", self.package, self.class),
        }
    }
}

/// `Intent.FLAG_ACTIVITY_*` values (Intent.java).
pub mod flags {
    pub const NO_HISTORY: u32 = 0x4000_0000;
    pub const SINGLE_TOP: u32 = 0x2000_0000;
    pub const NEW_TASK: u32 = 0x1000_0000;
    pub const MULTIPLE_TASK: u32 = 0x0800_0000;
    pub const CLEAR_TOP: u32 = 0x0400_0000;
    pub const FORWARD_RESULT: u32 = 0x0200_0000;
    pub const PREVIOUS_IS_TOP: u32 = 0x0100_0000;
    pub const EXCLUDE_FROM_RECENTS: u32 = 0x0080_0000;
    pub const BROUGHT_TO_FRONT: u32 = 0x0040_0000;
    pub const RESET_TASK_IF_NEEDED: u32 = 0x0020_0000;
    pub const LAUNCHED_FROM_HISTORY: u32 = 0x0010_0000;
    /// Deprecated alias: `FLAG_ACTIVITY_CLEAR_WHEN_TASK_RESET == FLAG_ACTIVITY_NEW_DOCUMENT`.
    pub const CLEAR_WHEN_TASK_RESET: u32 = 0x0008_0000;
    pub const NEW_DOCUMENT: u32 = CLEAR_WHEN_TASK_RESET;
    pub const NO_USER_ACTION: u32 = 0x0004_0000;
    pub const REORDER_TO_FRONT: u32 = 0x0002_0000;
    pub const NO_ANIMATION: u32 = 0x0001_0000;
    pub const CLEAR_TASK: u32 = 0x0000_8000;
    pub const TASK_ON_HOME: u32 = 0x0000_4000;
    pub const RETAIN_IN_RECENTS: u32 = 0x0000_2000;
    pub const LAUNCH_ADJACENT: u32 = 0x0000_1000;
}

/// `ActivityInfo.FLAG_*` values (ActivityInfo.java).
pub mod info_flags {
    pub const MULTIPROCESS: u32 = 0x0001;
    pub const FINISH_ON_TASK_LAUNCH: u32 = 0x0002;
    pub const CLEAR_TASK_ON_LAUNCH: u32 = 0x0004;
    pub const ALWAYS_RETAIN_TASK_STATE: u32 = 0x0008;
    pub const STATE_NOT_NEEDED: u32 = 0x0010;
    pub const EXCLUDE_FROM_RECENTS: u32 = 0x0020;
    pub const ALLOW_TASK_REPARENTING: u32 = 0x0040;
    pub const NO_HISTORY: u32 = 0x0080;
    pub const SHOW_FOR_ALL_USERS: u32 = 0x0400;
    pub const IMMERSIVE: u32 = 0x0800;
    pub const RELINQUISH_TASK_IDENTITY: u32 = 0x1000;
    pub const AUTO_REMOVE_FROM_RECENTS: u32 = 0x2000;
    pub const RESUME_WHILE_PAUSING: u32 = 0x4000;
    pub const ALWAYS_FOCUSABLE: u32 = 0x40000;
    pub const SUPPORTS_PICTURE_IN_PICTURE: u32 = 0x400000;
    pub const SHOW_WHEN_LOCKED: u32 = 0x800000;
    pub const TURN_SCREEN_ON: u32 = 0x1000000;
}

/// `Configuration.CONFIG_*` bits used in `ActivityInfo.configChanges` and for diffing.
pub mod config_bits {
    pub const LOCALE: u32 = 0x0004;
    pub const ORIENTATION: u32 = 0x0080;
    pub const SCREEN_LAYOUT: u32 = 0x0100;
    pub const UI_MODE: u32 = 0x0200;
    pub const SCREEN_SIZE: u32 = 0x0400;
    pub const SMALLEST_SCREEN_SIZE: u32 = 0x0800;
    pub const DENSITY: u32 = 0x1000;
    pub const FONT_SCALE: u32 = 0x4000_0000;
    pub const WINDOW_CONFIGURATION: u32 = 0x2000_0000;
}

/// `android.content.Intent` (the parts the task manager reads). `extras` is an opaque blob the
/// core only carries (`Bundle`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Intent {
    pub action: Option<String>,
    pub data: Option<String>,
    pub mime_type: Option<String>,
    pub identifier: Option<String>,
    pub package: Option<String>,
    pub component: Option<ComponentName>,
    pub categories: BTreeSet<String>,
    pub flags: u32,
    pub extras: Vec<u8>,
}

pub const ACTION_MAIN: &str = "android.intent.action.MAIN";
pub const CATEGORY_LAUNCHER: &str = "android.intent.category.LAUNCHER";

impl Intent {
    /// An explicit intent for `component`.
    pub fn for_component(component: ComponentName) -> Self {
        Self { component: Some(component), ..Default::default() }
    }
    /// `ACTION_MAIN` + `CATEGORY_LAUNCHER` for `component` (what a launcher fires).
    pub fn main_launcher(component: ComponentName) -> Self {
        let mut i = Self::for_component(component);
        i.action = Some(ACTION_MAIN.to_string());
        i.categories.insert(CATEGORY_LAUNCHER.to_string());
        i
    }
    pub fn with_flags(mut self, f: u32) -> Self {
        self.flags |= f;
        self
    }
    pub fn with_data(mut self, d: &str) -> Self {
        self.data = Some(d.to_string());
        self
    }
    pub fn with_action(mut self, a: &str) -> Self {
        self.action = Some(a.to_string());
        self
    }
    /// `Intent.filterEquals`: action, data, type, identifier, package, component, categories.
    pub fn filter_equals(&self, other: &Intent) -> bool {
        self.action == other.action
            && self.data == other.data
            && self.mime_type == other.mime_type
            && self.identifier == other.identifier
            && self.package == other.package
            && self.component == other.component
            && self.categories == other.categories
    }
    /// `Intent.isDocument`.
    pub fn is_document(&self) -> bool {
        self.flags & flags::NEW_DOCUMENT == flags::NEW_DOCUMENT
    }
    /// `ActivityRecord.isMainIntent`.
    pub fn is_main_intent(&self) -> bool {
        self.action.as_deref() == Some(ACTION_MAIN)
            && self.categories.contains(CATEGORY_LAUNCHER)
            && self.categories.len() == 1
            && self.data.is_none()
            && self.mime_type.is_none()
    }
}

/// `android.app.ReferrerIntent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferrerIntent {
    pub intent: Intent,
    pub referrer: Option<String>,
}

/// `android.app.ResultInfo` (pending result for `onActivityResult`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultInfo {
    pub result_who: Option<String>,
    pub request_code: i32,
    pub result_code: i32,
    pub data: Option<Intent>,
    /// uid of the activity that produced the result (`INVALID_UID` for synthetic cancels).
    pub caller_uid: Uid,
}

pub const RESULT_CANCELED: i32 = 0;
pub const RESULT_OK: i32 = -1;

/// `ActivityInfo.launchMode`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(i32)]
pub enum LaunchMode {
    Multiple = 0,
    SingleTop = 1,
    SingleTask = 2,
    SingleInstance = 3,
    SingleInstancePerTask = 4,
}

/// `ActivityInfo.documentLaunchMode`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(i32)]
pub enum DocumentLaunchMode {
    None = 0,
    IntoExisting = 1,
    Always = 2,
    Never = 3,
}

/// `ActivityInfo.RESIZE_MODE_*`.
pub mod resize_mode {
    pub const UNRESIZEABLE: i32 = 0;
    pub const RESIZEABLE_VIA_SDK_VERSION: i32 = 1;
    pub const RESIZEABLE: i32 = 2;
}

/// `ActivityInfo.SCREEN_ORIENTATION_*` subset.
pub mod orientation {
    pub const UNSET: i32 = -2;
    pub const UNSPECIFIED: i32 = -1;
    pub const LANDSCAPE: i32 = 0;
    pub const PORTRAIT: i32 = 1;
}

/// `android.content.pm.ActivityInfo` (+ the `ApplicationInfo.uid` / `processName` bits the task
/// manager needs). Build with [`ActivityInfo::new`] and tweak the public fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityInfo {
    /// `packageName` + `name`.
    pub component: ComponentName,
    /// `targetActivity` of an `<activity-alias>`.
    pub target_activity: Option<String>,
    /// `taskAffinity` (defaults to the package name).
    pub task_affinity: String,
    /// `processName`.
    pub process_name: String,
    /// `applicationInfo.uid`.
    pub uid: Uid,
    pub launch_mode: LaunchMode,
    pub document_launch_mode: DocumentLaunchMode,
    /// `ActivityInfo.flags` (see [`info_flags`]).
    pub flags: u32,
    /// `ActivityInfo.configChanges` (`android:configChanges`, see [`config_bits`]).
    pub config_changes: u32,
    pub screen_orientation: i32,
    pub resize_mode: i32,
    pub exported: bool,
    pub permission: Option<String>,
    /// `windowIsTranslucent` / `windowIsFloating` (the activity below stays visible).
    pub translucent: bool,
}

impl ActivityInfo {
    pub fn new(package: &str, class: &str, uid: Uid) -> Self {
        Self {
            component: ComponentName::new(package, class),
            target_activity: None,
            task_affinity: package.to_string(),
            process_name: package.to_string(),
            uid,
            launch_mode: LaunchMode::Multiple,
            document_launch_mode: DocumentLaunchMode::None,
            flags: 0,
            config_changes: 0,
            screen_orientation: orientation::UNSPECIFIED,
            resize_mode: resize_mode::RESIZEABLE,
            exported: true,
            permission: None,
            translucent: false,
        }
    }
    pub fn package_name(&self) -> &str {
        &self.component.package
    }
    pub fn has_flag(&self, f: u32) -> bool {
        self.flags & f != 0
    }
    pub fn resizeable(&self) -> bool {
        self.resize_mode != resize_mode::UNRESIZEABLE
    }
    /// `ActivityInfo.isNoHistory` flag part (the intent flag is added by the record).
    pub fn no_history(&self) -> bool {
        self.has_flag(info_flags::NO_HISTORY)
    }
}

/// Minimal `Configuration`: what the shell hands a task window and what the core diffs to decide
/// between `ConfigChange` and `Relaunch` (`ActivityRecord.ensureActivityConfiguration`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub bounds: [i32; 4],
    pub screen_width_dp: i32,
    pub screen_height_dp: i32,
    pub density_dpi: i32,
    /// `WindowConfiguration.WINDOWING_MODE_*` (5 = freeform in Android).
    pub windowing_mode: i32,
    pub locale: String,
    pub night: bool,
    pub font_scale_pct: i32,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            bounds: [0, 0, 1080, 2340],
            screen_width_dp: 411,
            screen_height_dp: 891,
            density_dpi: 420,
            windowing_mode: 5,
            locale: "en-US".to_string(),
            night: false,
            font_scale_pct: 100,
        }
    }
}

impl Configuration {
    /// Bitmask of `config_bits` that differ (`Configuration.diff`, window configuration included).
    pub fn diff(&self, o: &Configuration) -> u32 {
        use config_bits::*;
        let mut d = 0;
        if self.locale != o.locale {
            d |= LOCALE;
        }
        if self.font_scale_pct != o.font_scale_pct {
            d |= FONT_SCALE;
        }
        if self.night != o.night {
            d |= UI_MODE;
        }
        if self.density_dpi != o.density_dpi {
            d |= DENSITY;
        }
        if (self.screen_width_dp, self.screen_height_dp) != (o.screen_width_dp, o.screen_height_dp) {
            d |= SCREEN_SIZE;
            if self.screen_width_dp.min(self.screen_height_dp)
                != o.screen_width_dp.min(o.screen_height_dp)
            {
                d |= SMALLEST_SCREEN_SIZE;
            }
            if (self.screen_width_dp > self.screen_height_dp)
                != (o.screen_width_dp > o.screen_height_dp)
            {
                d |= ORIENTATION;
            }
        }
        if self.bounds != o.bounds || self.windowing_mode != o.windowing_mode {
            d |= WINDOW_CONFIGURATION;
        }
        d
    }
}

/// Who calls `startActivity` (the identity of the calling process).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub pid: Pid,
    pub uid: Uid,
    pub package: String,
}

impl Caller {
    pub fn new(pid: Pid, uid: Uid, package: &str) -> Self {
        Self { pid, uid, package: package.to_string() }
    }
    /// The Rubisco shell / system (pid 0, uid 1000): the "launcher".
    pub fn system() -> Self {
        Self { pid: 0, uid: SYSTEM_UID, package: "android".to_string() }
    }
}

/// Where a launch comes from (`ActivityRecord.mLaunchSourceType`); only `Home` matters: a root
/// activity launched by the shell with `ACTION_MAIN/CATEGORY_LAUNCHER` goes to the back instead of
/// finishing on back (`ActivityClientController.shouldMoveTaskToBack`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LaunchSource {
    System,
    /// The Rubisco shell (what Android calls home/launcher).
    Home,
    Application,
}

/// The subset of `ActivityOptions` the task manager understands.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StartOptions {
    /// `ActivityOptions.setAvoidMoveToFront`: start in the background (no focus, no raise, task
    /// created invisible and not resumed).
    pub avoid_move_to_front: bool,
    /// `ActivityOptions.setLaunchTaskId`: launch into this existing task.
    pub launch_task_id: Option<TaskId>,
    /// `ActivityOptions.makeLaunchIntoPip(params)`: the new activity (started by an activity of the same task) goes
    /// straight to picture-in-picture, with these params (`isLaunchIntoPip` set).
    pub launch_into_pip: Option<crate::pip::PictureInPictureParams>,
    /// `ActivityOptions.setDisallowEnterPictureInPictureWhileLaunching`: the activity being left must not auto-enter PiP.
    pub disallow_enter_pip_while_launching: bool,
}

/// A `startActivity` request (`ActivityStarter.Request`, already resolved by the adapter).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRequest {
    pub caller: Caller,
    pub launch_source: LaunchSource,
    /// Must carry a component (the adapter resolves implicit intents).
    pub intent: Intent,
    /// Resolved `ActivityInfo`; `None` with a component = class not found.
    pub info: Option<ActivityInfo>,
    /// `resultTo`: the calling activity (also the `sourceRecord`).
    pub result_to: Option<ActivityToken>,
    pub result_who: Option<String>,
    /// `requestCode`; `>= 0` means "send a result back".
    pub request_code: i32,
    /// `ActivityManager.START_FLAG_*`.
    pub start_flags: i32,
    pub options: StartOptions,
    /// `inTask` (`AppTask.startActivity`).
    pub in_task: Option<TaskId>,
    pub user_id: UserId,
}

impl StartRequest {
    /// A request from `caller` for `intent`/`info`, no result requested.
    pub fn new(caller: Caller, intent: Intent, info: ActivityInfo) -> Self {
        let launch_source = if caller.uid == SYSTEM_UID {
            LaunchSource::Home
        } else {
            LaunchSource::Application
        };
        Self {
            caller,
            launch_source,
            intent,
            info: Some(info),
            result_to: None,
            result_who: None,
            request_code: -1,
            start_flags: 0,
            options: StartOptions::default(),
            in_task: None,
            user_id: 0,
        }
    }
    pub fn from_activity(mut self, token: ActivityToken) -> Self {
        self.result_to = Some(token);
        self
    }
    pub fn for_result(mut self, token: ActivityToken, who: Option<&str>, code: i32) -> Self {
        self.result_to = Some(token);
        self.result_who = who.map(|s| s.to_string());
        self.request_code = code;
        self
    }
}

/// `ActivityManager.START_*` result codes.
pub mod start {
    pub const START_VOICE_HIDDEN_SESSION: i32 = -100;
    pub const START_NOT_CURRENT_USER_ACTIVITY: i32 = -98;
    pub const START_NOT_VOICE_COMPATIBLE: i32 = -97;
    pub const START_CANCELED: i32 = -96;
    pub const START_NOT_ACTIVITY: i32 = -95;
    pub const START_PERMISSION_DENIED: i32 = -94;
    pub const START_FORWARD_AND_REQUEST_CONFLICT: i32 = -93;
    pub const START_CLASS_NOT_FOUND: i32 = -92;
    pub const START_INTENT_NOT_RESOLVED: i32 = -91;
    pub const START_SUCCESS: i32 = 0;
    pub const START_RETURN_INTENT_TO_CALLER: i32 = 1;
    pub const START_TASK_TO_FRONT: i32 = 2;
    pub const START_DELIVERED_TO_TOP: i32 = 3;
    pub const START_SWITCHES_CANCELED: i32 = 100;
    pub const START_ABORTED: i32 = 102;
    pub const START_FLAG_ONLY_IF_NEEDED: i32 = 1;
}

/// Exceptions the binder methods throw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskError {
    /// `SecurityException` (message).
    Security(String),
    /// `IllegalArgumentException`.
    IllegalArgument(String),
    /// `IllegalStateException`.
    IllegalState(String),
}

/// `Activity.FINISH_TASK_*` for `finishActivity`.
pub mod finish_task {
    pub const DONT_FINISH_TASK_WITH_ACTIVITY: i32 = 0;
    pub const FINISH_TASK_WITH_ROOT_ACTIVITY: i32 = 1;
    pub const FINISH_TASK_WITH_ACTIVITY: i32 = 2;
}

/// `ActivityManager.MOVE_TASK_*` for `moveTaskToFront`.
pub mod move_task {
    pub const WITH_HOME: i32 = 1;
    pub const NO_USER_ACTION: i32 = 2;
}

/// `ActivityManager.RECENT_*` flags for `getRecentTasks`.
pub mod recent {
    pub const WITH_EXCLUDED: i32 = 1;
    pub const IGNORE_UNAVAILABLE: i32 = 2;
}

/// `ActivityRecord.State`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActivityState {
    Initializing,
    Started,
    Resumed,
    Pausing,
    Paused,
    Stopping,
    Stopped,
    Finishing,
    Destroying,
    Destroyed,
    RestartingProcess,
}

/// `ActivityManager.RecentTaskInfo` (the useful part).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentTaskInfo {
    pub task_id: TaskId,
    /// `persistentId`: the task id, or `INVALID_TASK_ID`-like -1 `taskId` when not running.
    pub running: bool,
    pub base_intent: Option<Intent>,
    pub base_activity: Option<ComponentName>,
    pub top_activity: Option<ComponentName>,
    pub affinity: Option<String>,
    pub num_activities: usize,
    pub last_active_time: u64,
    pub resizeable: bool,
}

/// `ActivityManager.RunningTaskInfo` (the useful part).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningTaskInfo {
    pub task_id: TaskId,
    pub base_activity: Option<ComponentName>,
    pub top_activity: Option<ComponentName>,
    pub num_activities: usize,
    pub num_running: usize,
    pub visible: bool,
    pub focused: bool,
    pub last_active_time: u64,
    /// `WindowConfiguration.WINDOWING_MODE_*` of the task (2 = pinned: the picture-in-picture window).
    pub windowing_mode: i32,
}
