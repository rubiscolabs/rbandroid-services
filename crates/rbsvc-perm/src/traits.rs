//! The seams of the binder adapter: everything the permission and AppOps services need from (or tell to) the rest of the
//! system, as small object-safe traits. The functional core (`rbperm`) only asks questions through `rbperm::Host`; these
//! traits are about *doing things* (kill a uid, prompt the user, run something later) and about *events coming in* (a
//! package was installed, a process changed state).

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rbperm::{InstalledParams, KnownPackage, PackageState};

/// Time. `now_ms` is the wall clock (access times), `elapsed_ms` the monotonic clock since boot-ish (durations,
/// one-time permission sessions, uid-state settle delays).
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
    fn elapsed_ms(&self) -> u64;
}

/// The real clocks.
pub struct SystemClock {
    start: Instant,
}
impl SystemClock {
    pub fn new() -> Self {
        SystemClock { start: Instant::now() }
    }
}
impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}
impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }
    fn elapsed_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
}

/// `Effect::KillUid`: the uid's processes must go (a runtime permission was revoked, gids changed...). The activity
/// manager adapter implements this with its process killer.
pub trait ProcessKiller: Send + Sync {
    fn kill_uid(&self, uid: i32, reason: &str);
}

pub use rbshell_api::PermissionPrompt;

/// Run something later (one-time permission timers, uid-state settle delays, debounced saves). The service never
/// sleeps or spawns threads itself.
pub trait Scheduler: Send + Sync {
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send + 'static>);
}

/// A scheduler that runs each task on a short-lived thread after sleeping. Fine for a few timers; a real server
/// should hand over its looper's timer instead.
pub struct ThreadScheduler;
impl Scheduler for ThreadScheduler {
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send + 'static>) {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            task();
        });
    }
}

/// Events from the activity manager side (rbproc / the activity manager adapter) the AppOps core needs: the uid state
/// drives `MODE_FOREGROUND` resolution, running-op pausing and the one-time permission session countdown.
/// Implemented by [`crate::PermService`].
pub trait UidStateEvents: Send + Sync {
    /// A uid's process state changed (`ActivityManager.PROCESS_STATE_*`, `PROCESS_CAPABILITY_*` bits). Lowering the
    /// importance is delayed by the settle time (`AppOpsUidStateTrackerImpl`).
    fn uid_proc_state_changed(&self, uid: i32, proc_state: i32, capability: u32);
    /// The uid's last process died.
    fn uid_process_death(&self, uid: i32);
    /// `AppOpsUidStateTracker.updateAppWidgetVisibility`: the uid shows (or stopped showing) an app widget.
    fn app_widget_visibility_changed(&self, uid: i32, visible: bool);
    /// `ActivityManagerInternal.isPendingTopUid` changed.
    fn set_pending_top_uid(&self, uid: i32, pending_top: bool);
    /// `ActivityManagerInternal.isTempAllowlistedForFgsWhileInUse` changed.
    fn set_temp_allowlisted_for_fgs_while_in_use(&self, uid: i32, allowed: bool);
}

/// Events from the package manager adapter (rbpm): the core learns of packages and users through these.
/// Implemented by [`crate::PermService`].
pub trait PackageEvents: Send + Sync {
    fn user_added(&self, user_id: i32);
    fn user_removed(&self, user_id: i32);
    /// A package was scanned (`onPackageAdded`).
    fn package_added(&self, pkg: PackageState);
    /// A package was installed or updated for a user (`onPackageInstalled`).
    fn package_installed(&self, package: &str, user_id: i32, params: &InstalledParams);
    /// The package left the system.
    fn package_removed(&self, package: &str);
    fn package_uninstalled_for_user(&self, package: &str, user_id: i32);
    /// `KnownPackages` roles (installer, verifier, permission controller...).
    fn set_known_packages(&self, kind: KnownPackage, packages: &[String]);
    fn set_installer_of_record(&self, package: &str, installer: &str);
    fn on_system_ready(&self);
}

/// Push notification of "an app op started or stopped running" (camera, microphone, location...): the source for
/// indicators that used to poll `getPackagesForOps`. Register with [`crate::PermService::add_active_ops_observer`].
///
/// Called on the thread that delivers the service's effects, AFTER the core's lock is released, on the same
/// transitions that `IAppOpsActiveCallback` reports (an op of a package starting to run, or its last client finishing,
/// a uid-state pause / resume), whether or not any binder watcher exists. It may call back into the service, but
/// should return quickly (set a flag, wake a thread): later effects wait behind it.
pub trait ActiveOpsObserver: Send + Sync {
    /// `op` (`AppOpsManager.OP_*`) of `package` (running as `uid`) became `active` or finished.
    fn op_active_changed(&self, op: i32, uid: i32, package: &str, attribution_tag: Option<&str>, active: bool);
}
