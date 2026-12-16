//! What the binder faces need from the system: queries and the executors of a send's primary action.
//!
//! [`PiEnv`] is the seam; [`AmEnv`] is the real implementation over `rbsvc-am`'s `Core` (broadcasts and services run through
//! it as the creator) plus an [`ActivityLauncher`] for activities; `fakes::FakeEnv` records instead.

use std::sync::Arc;

use rbabi_intent::Intent;
use rbbinder::SpIBinder;
use rbsvc_am::ops::{Caller, PackageBroadcast};
use rbsvc_am::Core;

use crate::core::pi::*;
use crate::core::*;

/// Starting activities as the creator, and what the task manager knows (`rbsvc-task`).
pub trait ActivityLauncher: Send + Sync {
    /// `ActivityTaskManagerInternal.startActivityInPackage` / `startActivitiesInPackage` (`a.all_intents`). `Err` = it
    /// threw a `RuntimeException`.
    fn start_activity(&self, a: &StartActivity, result_to: Option<&SpIBinder>) -> Result<i32, ()>;
    /// `ActivityTaskManagerInternal.sendActivityResult(-1, activity, who, requestCode, code, intent)`.
    fn send_activity_result(&self, _activity: &SpIBinder, _who: Option<&str>, _request_code: i32, _code: i32, _intent: &Intent) {}
    /// `ActivityRecord.isInRootTaskLocked(token)` + `finishing`.
    fn activity_state(&self, _token: &SpIBinder) -> ActivityState {
        ActivityState::Alive
    }
    /// `ActivityTaskManagerInternal.isUidForeground(uid)`; `None` = the task manager does not know (the process state is
    /// used).
    fn is_uid_foreground(&self, _uid: i32) -> Option<bool> {
        None
    }
}

/// A launcher that refuses to start activities (no task manager wired): `startActivity` fails like a `RuntimeException`.
pub struct NoLauncher;
impl ActivityLauncher for NoLauncher {
    fn start_activity(&self, _a: &StartActivity, _result_to: Option<&SpIBinder>) -> Result<i32, ()> {
        Err(())
    }
}

/// The system as the PendingIntent service sees it.
pub trait PiEnv: Send + Sync {
    // ---- queries ----
    fn is_same_app(&self, package: &str, uid: i32) -> bool;
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32>;
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool;
    fn current_user(&self) -> i32 {
        0
    }
    fn activity_state(&self, _token: &SpIBinder) -> ActivityState {
        ActivityState::Alive
    }
    fn is_uid_foreground(&self, _uid: i32) -> bool {
        false
    }
    fn target_sdk_of_package(&self, _package: &str, _user_id: i32) -> i32 {
        10_000
    }
    fn target_sdk_of_uid(&self, _uid: i32) -> i32 {
        10_000
    }
    fn has_process(&self, _pid: i32) -> bool {
        true
    }
    fn is_allowlist_manager(&self, _pid: i32) -> bool {
        false
    }
    /// `UserController.handleIncomingUser(pid, uid, userId, allowAll, ALLOW_NON_FULL, name, null)`.
    fn handle_incoming_user(&self, pid: i32, uid: i32, user: i32, allow_all: bool, name: &str) -> Result<i32, PiError>;

    /// `PackageManager.getNameForUid(uid)`.
    fn name_for_uid(&self, _uid: i32) -> Option<String> {
        None
    }

    // ---- executors ----
    fn start_activity(&self, a: &StartActivity, result_to: Option<&SpIBinder>) -> Result<i32, ()>;
    fn send_activity_result(&self, activity: &SpIBinder, who: Option<&str>, request_code: i32, code: i32, intent: &Intent);
    /// `broadcastIntentInPackage`; the binders are the sender's `IApplicationThread` and `IIntentReceiver` (`resultTo`).
    fn broadcast(&self, b: &StartBroadcast, thread: Option<&SpIBinder>, receiver: Option<&SpIBinder>) -> Result<i32, ()>;
    /// `startServiceInPackage`: `Err(true)` = `TransactionTooLargeException`.
    fn start_service(&self, s: &StartService) -> Result<(), bool>;
    /// `tempAllowlistForPendingIntent` after the permission rules of the core.
    fn temp_allowlist(&self, t: &TempAllowlist);
    /// Alarm/job owners drop what they hold for this canceled PendingIntent.
    fn pending_intent_canceled(&self, _id: PiId, _reason: i32) {}
    /// `Slog.wtf("Too many PendingIntent created for uid ...")`.
    fn too_many_pending_intents(&self, _uid: i32, _recent: &[String]) {}
}

/// A [`PiWorld`] over a [`PiEnv`], with the state of the hosting activity decided by the caller (it holds the token binder).
pub struct WorldAdapter<'a> {
    pub env: &'a dyn PiEnv,
    pub activity: Option<(ActivityToken, ActivityState)>,
}

impl PiWorld for WorldAdapter<'_> {
    fn is_same_app(&self, package: &str, uid: i32) -> bool {
        self.env.is_same_app(package, uid)
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.env.package_uid(package, user_id)
    }
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        self.env.check_permission(permission, pid, uid)
    }
    fn current_user(&self) -> i32 {
        self.env.current_user()
    }
    fn activity_state(&self, activity: ActivityToken) -> ActivityState {
        match self.activity {
            Some((a, s)) if a == activity => s,
            _ => ActivityState::Missing,
        }
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.env.is_uid_foreground(uid)
    }
    fn target_sdk_of_package(&self, package: &str, user_id: i32) -> i32 {
        self.env.target_sdk_of_package(package, user_id)
    }
    fn target_sdk_of_uid(&self, uid: i32) -> i32 {
        self.env.target_sdk_of_uid(uid)
    }
    fn has_process(&self, pid: i32) -> bool {
        self.env.has_process(pid)
    }
    fn is_allowlist_manager(&self, pid: i32) -> bool {
        self.env.is_allowlist_manager(pid)
    }
}

// ---- the real environment over rbsvc-am ---------------------------------------------------------------------------------

/// [`PiEnv`] over the activity manager's [`Core`]: packages and permissions from its host seams, broadcasts and service
/// starts through its cores as the creator, activities through the [`ActivityLauncher`].
pub struct AmEnv {
    pub core: Arc<Core>,
    pub launcher: Arc<dyn ActivityLauncher>,
}

impl AmEnv {
    pub fn new(core: Arc<Core>, launcher: Arc<dyn ActivityLauncher>) -> AmEnv {
        AmEnv { core, launcher }
    }
}

impl PiEnv for AmEnv {
    fn is_same_app(&self, package: &str, uid: i32) -> bool {
        self.core.host.packages.application_info(package, user_id_of(uid)).is_some_and(|a| is_same_app(a.uid, uid))
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.core.host.packages.application_info(package, user_id).map(|a| a.uid)
    }
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        self.core.check_permission(permission, pid, uid)
    }
    fn activity_state(&self, token: &SpIBinder) -> ActivityState {
        self.launcher.activity_state(token)
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.launcher.is_uid_foreground(uid).unwrap_or_else(|| self.core.uid_proc_state(uid) <= rbproc::PROCESS_STATE_TOP)
    }
    fn target_sdk_of_package(&self, package: &str, user_id: i32) -> i32 {
        self.core.host.packages.application_info(package, user_id).map_or(10_000, |a| a.target_sdk_version)
    }
    fn target_sdk_of_uid(&self, uid: i32) -> i32 {
        let pkgs = self.core.host.packages.packages_for_uid(uid);
        pkgs.iter().filter_map(|p| self.core.host.packages.application_info(p, user_id_of(uid))).map(|a| a.target_sdk_version).min().unwrap_or(10_000)
    }
    fn has_process(&self, pid: i32) -> bool {
        self.core.with_pm(|pm, _| pm.process_by_pid(pid).is_some())
    }
    fn handle_incoming_user(&self, pid: i32, uid: i32, user: i32, allow_all: bool, name: &str) -> Result<i32, PiError> {
        self.core.handle_incoming_user(Caller { pid, uid }, user, allow_all, name).map_err(|e| match e {
            rbabi_am::ServiceException::Plain(s) => match s {
                rbbinder::Status::Exception { code, message } if code == rbbinder::status::EX_ILLEGAL_ARGUMENT => PiError::IllegalArgument(message),
                rbbinder::Status::Exception { message, .. } => PiError::Security(message),
                other => PiError::Security(format!("{other:?}")),
            },
            rbabi_am::ServiceException::Parcelable { message, .. } => PiError::IllegalState(message),
        })
    }

    fn name_for_uid(&self, uid: i32) -> Option<String> {
        self.core.host.packages.packages_for_uid(uid).into_iter().next()
    }
    fn start_activity(&self, a: &StartActivity, result_to: Option<&SpIBinder>) -> Result<i32, ()> {
        self.launcher.start_activity(a, result_to)
    }
    fn send_activity_result(&self, activity: &SpIBinder, who: Option<&str>, request_code: i32, code: i32, intent: &Intent) {
        self.launcher.send_activity_result(activity, who, request_code, code, intent);
    }
    fn broadcast(&self, b: &StartBroadcast, thread: Option<&SpIBinder>, receiver: Option<&SpIBinder>) -> Result<i32, ()> {
        self.core
            .broadcast_intent_in_package(PackageBroadcast {
                package: b.package.clone(),
                feature: b.feature.clone(),
                uid: b.creator_uid,
                real_calling_uid: b.calling_uid,
                real_calling_pid: b.calling_pid,
                intent: b.intent.clone(),
                resolved_type: b.resolved_type.clone(),
                result_to_thread: thread.cloned(),
                result_to: receiver.cloned(),
                result_code: b.result_code,
                result_extras: b.result_extras.clone(),
                required_permission: b.required_permission.clone(),
                options: b.options.clone(),
                ordered: b.ordered,
                sticky: false,
                user_id: b.user_id,
            })
            .map_err(|_| ())
    }
    fn start_service(&self, s: &StartService) -> Result<(), bool> {
        // `startServiceInPackage` runs as the creator with the sender's BackgroundStartPrivileges. rbsvc-am's startService
        // has no such parameter: a sender that is allowed to start foreground services from the background makes the creator
        // "pending top" for the duration of the call (the same exemption an activity launch gives).
        let allow_bg = s.bal.allows_background_fgs_starts();
        if allow_bg {
            self.core.with_pm(|pm, now| pm.set_pending_top_uid(now, s.creator_uid, true));
        }
        let r = self.core.start_service(
            None,
            s.intent.clone(),
            s.resolved_type.clone(),
            s.foreground,
            &s.package,
            s.user_id,
            Caller { pid: -1, uid: s.creator_uid },
        );
        if allow_bg {
            self.core.with_pm(|pm, now| pm.set_pending_top_uid(now, s.creator_uid, false));
        }
        r.map(|_| ()).map_err(|_| false)
    }
    fn temp_allowlist(&self, t: &TempAllowlist) {
        if t.kind == TEMPORARY_ALLOW_LIST_TYPE_NONE || t.duration <= 0 {
            return;
        }
        self.core.temp_allowlist_uid(t.target_uid, t.duration as u64);
    }
}
