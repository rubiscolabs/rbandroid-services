//! The seams of the activity-task service: everything it needs from the rest of the system is one of
//! these traits, so the service runs unchanged against real components (package manager, activity
//! manager, window manager, Rubisco shell) and against the fakes in [`crate::fakes`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rbabi_app::{ActivityInfo, ApplicationInfo};
use rbabi_intent::{ComponentName, Intent};
use rbbinder::SpIBinder;
use rbtask::{ActivityToken, Pid, TaskId, Uid};

/// Monotonic milliseconds. The core never reads a clock itself; the service asks this one before every input.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// `Instant`-based clock (milliseconds since the service was created).
pub struct SystemClock(Instant);
impl SystemClock {
    pub fn new() -> Self {
        SystemClock(Instant::now())
    }
}
impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}
impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

/// A clock the test advances by hand.
#[derive(Default)]
pub struct ManualClock(AtomicU64);
impl ManualClock {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}
impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// The package manager's side of `startActivity`: intent resolution (`ActivityTaskSupervisor.resolveIntent`
/// / `PackageManagerInternal.resolveIntent`). All results are the **wire** `ActivityInfo` (with its
/// `ApplicationInfo`), which is what `LaunchActivityItem` carries; the service derives the core's
/// simplified `ActivityInfo` from it.
pub trait PackageResolver: Send + Sync {
    /// The best activity for an implicit (or explicit) intent, `None` when nothing matches.
    fn resolve_activity(&self, intent: &Intent, resolved_type: Option<&str>, flags: i32, user_id: i32) -> Option<ActivityInfo>;

    /// `getActivityInfo(component)`; `None` for an unknown class (`START_CLASS_NOT_FOUND`).
    fn get_activity_info(&self, component: &ComponentName, flags: i32, user_id: i32) -> Option<ActivityInfo>;

    /// Every activity matching `intent`, best first (`startNextMatchingActivity`).
    fn query_activities(&self, intent: &Intent, resolved_type: Option<&str>, flags: i32, user_id: i32) -> Vec<ActivityInfo>;

    /// The packages that run as `uid`, used to validate the `callingPackage` argument of a binder call
    /// (`ActivityTaskManagerService.assertPackageMatchesCallingUid`). `None`: unknown, do not check.
    fn packages_for_uid(&self, _uid: Uid) -> Option<Vec<String>> {
        None
    }

    /// `windowIsTranslucent` / `windowIsFloating` of the activity's theme (needs the resources, which the
    /// package manager has): the activity below stays visible. Default: opaque.
    fn is_translucent(&self, _info: &ActivityInfo) -> bool {
        false
    }
}

/// What the service asks of `ProcessStarter::start` (`ActivityManagerService.startProcessAsync`).
#[derive(Debug, Clone)]
pub struct ProcessStartRequest {
    pub process_name: String,
    pub uid: Uid,
    pub package: String,
    /// The activity the process is started for (`HostingRecord`).
    pub for_activity: Option<ActivityToken>,
    /// `HOSTING_TYPE_TOP_ACTIVITY`.
    pub is_top: bool,
    /// The `ApplicationInfo` of the activity's package (what `bindApplication` will need).
    pub application_info: Option<ApplicationInfo>,
}

/// Starts a process (zygote fork). The real implementation belongs to the activity-manager adapter; it
/// later calls `TaskService::process_attached` (or `process_start_failed`).
pub trait ProcessStarter: Send + Sync {
    /// `Err` is a failed fork (the service then reports `process_start_failed`).
    fn start(&self, req: ProcessStartRequest) -> Result<(), String>;
}

/// The window manager's view of the activity hierarchy (`rbwm`: app window tokens). Every call carries the
/// activity's token binder (the key the window manager sees in `addWindow`).
pub trait WmHooks: Send + Sync {
    /// A record joined the hierarchy (`new ActivityRecord` / `addAppToken`).
    fn activity_added(&self, token: &SpIBinder, id: ActivityToken, task: TaskId, component: &ComponentName);
    /// The activity needs a starting window (splash screen) until its first window has drawn (`ActivityRecord.showStartingWindow`):
    /// right after [`WmHooks::activity_added`] of the same record, when it opens a task and/or its process is not running. Default: none.
    fn starting_window(&self, token: &SpIBinder, id: ActivityToken, task: TaskId, component: &ComponentName, new_task: bool, process_running: bool) {
        let _ = (token, id, task, component, new_task, process_running);
    }
    /// A record left it for good.
    fn activity_removed(&self, token: &SpIBinder, id: ActivityToken, task: TaskId);
    /// `ActivityRecord.reparent`: move its windows to another task.
    fn activity_moved(&self, token: &SpIBinder, id: ActivityToken, from: TaskId, to: TaskId);
    /// `ActivityRecord.setVisibility`: show or hide the activity's windows.
    fn window_visibility(&self, token: &SpIBinder, id: ActivityToken, visible: bool);
}

pub use rbshell_api::{PipAction, PipIcon, PipWindow, ShellTasks};

/// `ActivityTaskManagerService.checkPermission`: answered by the permission service.
pub trait PermissionChecker: Send + Sync {
    fn check_permission(&self, permission: &str, pid: Pid, uid: Uid) -> bool;

    /// `ActivityRecord.checkEnterPictureInPictureAppOpsState`: `OP_PICTURE_IN_PICTURE` is `MODE_ALLOWED` for the package (the op's
    /// default mode is allowed; the user can turn it off in the Settings' "Picture-in-picture" page). Default: allowed.
    fn check_pip_app_op(&self, _uid: Uid, _package: &str) -> bool {
        true
    }
}

/// Grants everything except `START_ANY_ACTIVITY` (the same default as `rbtask::AllowAll`), so the
/// `exported` / `android:permission` checks of `startActivity` still apply.
#[derive(Default)]
pub struct AllowAllPermissions;
impl PermissionChecker for AllowAllPermissions {
    fn check_permission(&self, permission: &str, _pid: Pid, _uid: Uid) -> bool {
        permission != "android.permission.START_ANY_ACTIVITY"
    }
}

/// A `WmHooks` that does nothing.
#[derive(Default)]
pub struct NoopWm;
impl WmHooks for NoopWm {
    fn activity_added(&self, _: &SpIBinder, _: ActivityToken, _: TaskId, _: &ComponentName) {}
    fn activity_removed(&self, _: &SpIBinder, _: ActivityToken, _: TaskId) {}
    fn activity_moved(&self, _: &SpIBinder, _: ActivityToken, _: TaskId, _: TaskId) {}
    fn window_visibility(&self, _: &SpIBinder, _: ActivityToken, _: bool) {}
}

/// A `ShellTasks` that does nothing.
#[derive(Default)]
pub struct NoopShell;
impl ShellTasks for NoopShell {
    fn task_created(&self, _: TaskId, _: Option<&ComponentName>, _: Option<&str>, _: bool, _: i32) {}
    fn task_removed(&self, _: TaskId) {}
    fn task_to_front(&self, _: TaskId) {}
    fn task_to_back(&self, _: TaskId) {}
    fn task_changed(&self, _: TaskId) {}
    fn recents_changed(&self) {}
}

/// Refuses to start any process (`start` fails): a service without an activity-manager adapter.
#[derive(Default)]
pub struct NoProcessStarter;
impl ProcessStarter for NoProcessStarter {
    fn start(&self, req: ProcessStartRequest) -> Result<(), String> {
        Err(format!("no process starter configured for {}", req.process_name))
    }
}

/// All the collaborators of a [`crate::TaskService`].
#[derive(Clone)]
pub struct Hosts {
    pub resolver: std::sync::Arc<dyn PackageResolver>,
    pub starter: std::sync::Arc<dyn ProcessStarter>,
    pub wm: std::sync::Arc<dyn WmHooks>,
    pub shell: std::sync::Arc<dyn ShellTasks>,
    pub clock: std::sync::Arc<dyn Clock>,
    pub permissions: std::sync::Arc<dyn PermissionChecker>,
}
