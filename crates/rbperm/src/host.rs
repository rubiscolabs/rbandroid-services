//! The seam to the rest of the system: the [`Host`] trait (queries about the outside world), the [`Effect`]s
//! the cores emit, [`Caller`] identity, errors, and a recording fake for tests.
//!
//! Design choice (CORE_DESIGN item 4): *queries* go through `Host` (synchronous, side-effect free, `&self`);
//! *effects* (things that must happen outside: notify a binder watcher, kill a uid, prompt the user) are queued
//! inside the cores and handed to the integrator by `drain_effects()`. Effects are therefore trivially assertable
//! in tests and the cores never call out while a state mutation is half-applied.

use std::fmt;
use std::sync::{Arc, Mutex};

/// Opaque id of a registered binder watcher/callback; the adapter maps it to the real `IBinder` and calls
/// `unwatch` on binder death. Allocated by the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WatcherId(pub u64);

/// Who is calling (`Binder.getCallingUid()/getCallingPid()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
}
impl Caller {
    pub fn new(uid: i32, pid: i32) -> Self {
        Caller { uid, pid }
    }
    /// The service itself (`Binder.getCallingPid() == Process.myPid()` cases): system uid, our pid.
    pub fn system(my_pid: i32) -> Self {
        Caller {
            uid: 1000,
            pid: my_pid,
        }
    }
}

/// Exceptions the binder adapter turns into `Status::exception`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermError {
    /// `SecurityException` (EX_SECURITY = -1).
    Security(String),
    /// `IllegalArgumentException` (EX_ILLEGAL_ARGUMENT = -3).
    IllegalArgument(String),
    /// `NullPointerException` (EX_NULL_POINTER = -4).
    NullPointer(String),
    /// `IllegalStateException` (EX_ILLEGAL_STATE = -5).
    IllegalState(String),
}
impl fmt::Display for PermError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PermError::Security(s) => write!(f, "SecurityException: {s}"),
            PermError::IllegalArgument(s) => write!(f, "IllegalArgumentException: {s}"),
            PermError::NullPointer(s) => write!(f, "NullPointerException: {s}"),
            PermError::IllegalState(s) => write!(f, "IllegalStateException: {s}"),
        }
    }
}
impl std::error::Error for PermError {}
pub type PermResult<T> = Result<T, PermError>;

/// Process/uid state the AppOps foreground logic needs (`AppOpsUidStateTracker` inputs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UidProcState {
    /// `AppOpsManager.UID_STATE_*` (already settled; see [`crate::uidstate::UidStateTracker`] for the
    /// ActivityManager-process-state -> uid-state mapping with the settle delay).
    pub uid_state: i32,
    /// `ActivityManager.PROCESS_CAPABILITY_*` bits of the uid.
    pub capability: u32,
    /// The uid has a visible app widget.
    pub app_widget_visible: bool,
    /// `ActivityManagerInternal.isPendingTopUid`.
    pub pending_top: bool,
    /// `ActivityManagerInternal.isTempAllowlistedForFgsWhileInUse`.
    pub temp_allowlisted_for_fgs_while_in_use: bool,
}
impl UidProcState {
    /// A uid with no process: `MIN_PRIORITY_UID_STATE` (cached).
    pub fn cached() -> Self {
        UidProcState {
            uid_state: crate::appops::UID_STATE_CACHED,
            capability: 0,
            app_widget_visible: false,
            pending_top: false,
            temp_allowlisted_for_fgs_while_in_use: false,
        }
    }
    pub fn with_state(uid_state: i32) -> Self {
        UidProcState {
            uid_state,
            ..Self::cached()
        }
    }
}

/// Queries about the outside world. Every method has a conservative default so a minimal host is tiny.
pub trait Host: Send + Sync {
    /// Wall clock in ms since the epoch (access/reject times in the op history).
    fn now_ms(&self) -> u64 {
        0
    }
    /// Monotonic clock in ms (op durations, uid-state settle times).
    fn elapsed_ms(&self) -> u64 {
        0
    }
    /// `AppOpsService.getUidStateTracker().getUidState/evalMode` inputs for `uid` (the shell tells us when
    /// processes change state; see `uid_state(uid)` in docs/core/rbperm.md).
    fn uid_state(&self, _uid: i32) -> UidProcState {
        UidProcState::cached()
    }
    /// `PackageManagerInternal.isPackageSuspended`.
    fn is_package_suspended(&self, _package: &str, _user_id: i32) -> bool {
        false
    }
    /// `UserManagerInternal.hasUserRestriction` (only `no_debugging_features` is asked, for the shell).
    fn has_user_restriction(&self, _restriction: &str, _user_id: i32) -> bool {
        false
    }
    /// `PlatformCompat.isChangeEnabledByPackageName` for the compat change ids the permission code asks
    /// (`"BACKGROUND_RATIONALE_CHANGE_ID"`).
    fn is_compat_change_enabled(&self, _change: &str, _package: &str, _user_id: i32) -> bool {
        false
    }
    /// `PermissionService.isAppBackupAndRestoreRunning(uid)` (suppresses the kill after notification revokes).
    fn is_app_backup_running(&self, _uid: i32) -> bool {
        false
    }
}

/// A `Host` that knows nothing (everything default). Handy in tests and tools.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullHost;
impl Host for NullHost {}

/// Everything that must happen outside the cores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    // ---- permission manager -------------------------------------------------------------------------------
    /// Ask the user (shell UI). Complete with `permission_request_result(request_id, ..)`.
    RequestPermissions {
        request_id: u64,
        package: String,
        user_id: i32,
        permissions: Vec<String>,
    },
    /// `IOnPermissionsChangeListener.onPermissionsChanged(uid, persistentDeviceId)` for one listener.
    PermissionsChanged {
        listener: WatcherId,
        uid: i32,
        device_id: String,
    },
    /// `killUid(uid, reason)`: runtime permission revoked / gids changed.
    KillUid { uid: i32, reason: String },
    // ---- appops --------------------------------------------------------------------------------------------
    /// `IAppOpsCallback.opChanged(op, uid, packageName, persistentDeviceId)`.
    NotifyOpChanged {
        watcher: WatcherId,
        op: i32,
        uid: i32,
        package: Option<String>,
        device_id: String,
    },
    /// `IAppOpsActiveCallback.opActiveChanged`.
    OpActiveChanged {
        watcher: WatcherId,
        op: i32,
        uid: i32,
        package: String,
        attribution_tag: Option<String>,
        active: bool,
        attribution_flags: i32,
        attribution_chain_id: i32,
    },
    /// An op of `package` started or stopped running (the same transitions `IAppOpsActiveCallback` reports), emitted
    /// whether or not any watcher is registered: the push source for observers outside binder (the privacy indicator).
    OpRunningChanged {
        op: i32,
        uid: i32,
        package: String,
        attribution_tag: Option<String>,
        active: bool,
    },
    /// `IAppOpsStartedCallback.opStarted`.
    OpStarted {
        watcher: WatcherId,
        op: i32,
        uid: i32,
        package: String,
        attribution_tag: Option<String>,
        flags: i32,
        mode: i32,
        started_type: i32,
        attribution_flags: i32,
        attribution_chain_id: i32,
    },
    /// `IAppOpsNotedCallback.opNoted`.
    OpNoted {
        watcher: WatcherId,
        op: i32,
        uid: i32,
        package: String,
        attribution_tag: Option<String>,
        flags: i32,
        mode: i32,
    },
    /// `IAppOpsAsyncNotedCallback.opNoted` (async noted op with a message, per (package, uid) watcher).
    AsyncNotedOp {
        watcher: WatcherId,
        op: i32,
        uid: i32,
        package: String,
        attribution_tag: Option<String>,
        message: String,
    },
}

/// Recording fake host for tests and examples; clone it to keep a handle after handing it to a core.
#[derive(Debug, Clone, Default)]
pub struct FakeHost {
    inner: Arc<Mutex<FakeHostState>>,
}

#[derive(Debug, Default)]
pub struct FakeHostState {
    pub now_ms: u64,
    pub elapsed_ms: u64,
    pub uid_states: std::collections::BTreeMap<i32, UidProcState>,
    pub suspended: std::collections::BTreeSet<(String, i32)>,
    pub user_restrictions: std::collections::BTreeSet<(String, i32)>,
    pub compat_changes: std::collections::BTreeSet<String>,
    pub backup_running: std::collections::BTreeSet<i32>,
}

impl FakeHost {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with<R>(&self, f: impl FnOnce(&mut FakeHostState) -> R) -> R {
        f(&mut self.inner.lock().unwrap())
    }
    pub fn advance(&self, ms: u64) {
        self.with(|s| {
            s.now_ms += ms;
            s.elapsed_ms += ms;
        });
    }
    pub fn set_uid_state(&self, uid: i32, st: UidProcState) {
        self.with(|s| {
            s.uid_states.insert(uid, st);
        });
    }
    pub fn set_foreground(&self, uid: i32) {
        self.set_uid_state(uid, UidProcState::with_state(crate::appops::UID_STATE_TOP));
    }
    pub fn set_background(&self, uid: i32) {
        self.set_uid_state(
            uid,
            UidProcState::with_state(crate::appops::UID_STATE_BACKGROUND),
        );
    }
    pub fn arc(&self) -> Arc<dyn Host> {
        Arc::new(self.clone())
    }
}

impl Host for FakeHost {
    fn now_ms(&self) -> u64 {
        self.with(|s| s.now_ms)
    }
    fn elapsed_ms(&self) -> u64 {
        self.with(|s| s.elapsed_ms)
    }
    fn uid_state(&self, uid: i32) -> UidProcState {
        self.with(|s| {
            s.uid_states
                .get(&uid)
                .copied()
                .unwrap_or_else(UidProcState::cached)
        })
    }
    fn is_package_suspended(&self, package: &str, user_id: i32) -> bool {
        self.with(|s| s.suspended.contains(&(package.to_string(), user_id)))
    }
    fn has_user_restriction(&self, r: &str, user_id: i32) -> bool {
        self.with(|s| s.user_restrictions.contains(&(r.to_string(), user_id)))
    }
    fn is_compat_change_enabled(&self, change: &str, _package: &str, _user_id: i32) -> bool {
        self.with(|s| s.compat_changes.contains(change))
    }
    fn is_app_backup_running(&self, uid: i32) -> bool {
        self.with(|s| s.backup_running.contains(&uid))
    }
}
