//! The seams of the `activity` service: everything it needs from the rest of the system, as small traits,
//! plus the sinks other adapters (rbsvc-task, rbsvc-notify, rbsvc-perm) use to follow what it does.
//!
//! Real implementations arrive with the rbpm / rbperm / rbtask / rbnotify adapters; [`crate::fakes`] has in-memory
//! ones for tests.

use std::sync::{Arc, Weak};

use rbabi_app::{
    ActivityInfo, ApplicationInfo, AutofillOptions, CompatibilityInfo, Configuration, ContentCaptureOptions, FdHandle,
    ProviderInfo, ServiceInfo,
};
use rbabi_intent::{Intent, IntentFilter};
use rbbinder::SpIBinder;

pub use rbproc::{KillRequest, ProcessStartRequest};

/// Uptime clock (`SystemClock.uptimeMillis`): monotonic, milliseconds.
pub trait Clock: Send + Sync {
    fn uptime_ms(&self) -> u64;
}

/// `CLOCK_BOOTTIME`-based real clock.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn uptime_ms(&self) -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid out pointer for clock_gettime.
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
    }
}

/// Called by a [`Scheduler`] when the time it was asked for has come.
pub trait Ticker: Send + Sync {
    /// Runs `rbproc::ProcessManager::tick` and `rbbcast::Broadcaster::tick` at the current uptime.
    fn tick(&self);
}

/// Timer facility driving the cores' deadlines (`next_deadline` / `next_wakeup`).
pub trait Scheduler: Send + Sync {
    /// Calls `ticker.tick()` once uptime reaches `at_ms` (replacing an earlier request); `None` cancels.
    /// The core calls it after every operation with the earliest deadline of both cores.
    fn arm(&self, at_ms: Option<u64>);
    /// Told once by [`crate::ActivityManager::new`]; weak so that the scheduler thread does not keep the core alive.
    fn set_ticker(&self, ticker: Weak<dyn Ticker>);
}

/// What `PackageManager` knows that the cores need, as full wire parcelables (the service keeps the parcelables and
/// hands the cores the reduced types they model).
pub trait PackageQuery: Send + Sync {
    /// `PackageManagerInternal.addIsolatedUid(isolatedUid, ownerUid)`: an isolated process (WebView renderer, app-zygote
    /// child, ...) is about to be forked; its package queries are answered as its owner's (`mIsolatedOwners`).
    fn add_isolated_uid(&self, _isolated_uid: i32, _owner_uid: i32) {}
    /// `PackageManagerInternal.removeIsolatedUid`: the isolated process is gone.
    fn remove_isolated_uid(&self, _isolated_uid: i32) {}
    /// `PackageManager.resolveService(intent, resolvedType, flags, user)` (`ActiveServices.retrieveServiceLocked`).
    fn resolve_service(&self, intent: &Intent, resolved_type: Option<&str>, user: i32) -> Option<ServiceInfo>;
    /// `resolveContentProvider(authority, flags, user)`.
    fn resolve_provider(&self, authority: &str, user: i32) -> Option<ProviderInfo>;
    /// `queryContentProviders(processName, uid, ...)`, highest `initOrder` first.
    fn providers_for_process(&self, process_name: &str, uid: i32) -> Vec<ProviderInfo>;
    /// `getApplicationInfo(package, flags, user)`.
    fn application_info(&self, package: &str, user: i32) -> Option<ApplicationInfo>;
    /// Every manifest `<receiver>` of every package for `user` (`ComponentResolver` roster).
    fn manifest_receivers(&self, user: i32) -> Vec<ReceiverRecord>;
    /// Changes whenever the roster above may have changed (`rbpm::PackageManager::generation`); the broadcast engine rebuilds its receiver
    /// index when it differs from the value it built at. A constant means "never changes" (fakes).
    fn package_generation(&self) -> u64 {
        0
    }
    fn is_package_startable(&self, _package: &str, _user: i32) -> bool {
        true
    }
    fn is_package_persistent(&self, _package: &str) -> bool {
        false
    }
    /// `IPackageManager.isProtectedBroadcast`.
    fn is_protected_broadcast(&self, action: &str) -> bool;
    fn package_state(&self, _package: &str, _user: i32) -> Option<PackageStateInfo> {
        Some(PackageStateInfo::default())
    }
    /// Packages running as `uid` (`getPackagesForUid`).
    fn packages_for_uid(&self, _uid: i32) -> Vec<String> {
        Vec::new()
    }
    /// `PackageManager.getInstrumentationInfo(name, flags)` (what `startInstrumentation` resolves its component with).
    fn instrumentation(&self, _class: &rbabi_intent::ComponentName, _user: i32) -> Option<InstrumentationRec> {
        None
    }
}

/// The parts of `InstrumentationInfo` the activity manager needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentationRec {
    pub package: String,
    pub class: String,
    pub target_package: String,
    pub target_processes: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageStateInfo {
    pub stopped: bool,
    pub available: bool,
    pub instant_app: bool,
    pub permissions_review_required: bool,
}

impl Default for PackageStateInfo {
    fn default() -> Self {
        PackageStateInfo { stopped: false, available: true, instant_app: false, permissions_review_required: false }
    }
}

/// One manifest `<receiver>`: its `ActivityInfo` and intent filters (declaration order).
#[derive(Debug, Clone)]
pub struct ReceiverRecord {
    pub info: ActivityInfo,
    pub filters: Vec<IntentFilter>,
}

/// Permission and policy answers (`rbperm`: `PermissionManagerService`, `AppOpsService`, `StorageManager`,
/// device idle...). Everything but the first three has a permissive default.
pub trait PermissionQuery: Send + Sync {
    /// `ActivityManagerService.checkPermission(permission, pid, uid) == PERMISSION_GRANTED` (the root/system shortcuts
    /// are applied by the callers).
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool;
    /// `PackageManager.checkPermission(permission, package, user)`.
    fn package_has_permission(&self, permission: &str, package: &str, user: i32) -> bool;
    /// `getPackageGids(package, user)`.
    fn package_gids(&self, package: &str, user: i32) -> Vec<i32>;
    fn mount_external(&self, _uid: i32, _package: &str) -> i32 {
        rbproc::MOUNT_EXTERNAL_DEFAULT
    }
    fn has_external_storage_access(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    fn background_check_exempt(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    fn run_in_background_mode(&self, _uid: i32, _package: &str) -> i32 {
        0
    }
    fn background_restricted(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    fn start_foreground_op_mode(&self, _uid: i32, _package: &str) -> i32 {
        0
    }
    fn fgs_start_allowlisted(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    fn is_package_ephemeral(&self, _user: i32, _package: &str) -> bool {
        false
    }
    /// `startDelegateShellPermissionIdentity`: from now on `delegate` is judged as the shell for `permissions` (empty = all).
    fn start_shell_delegate(&self, _delegator: i32, _delegate: i32, _permissions: &[String]) {}
    /// An instrumentation of `app_uid` started by `source_uid` is running / has ended (`ActivityTaskManagerService.instrumentationSourceHasPermission`).
    fn instrumentation_started(&self, _app_uid: i32, _source_uid: i32) {}
    fn instrumentation_finished(&self, _app_uid: i32) {}
    /// `stopDelegateShellPermissionIdentity`: ends every delegation `delegator` started.
    fn stop_shell_delegate(&self, _delegator: i32) {}
    fn is_user_running(&self, user: i32) -> bool {
        user == 0
    }
    /// Whether `uid` may use the AM calls that need `INTERACT_ACROSS_USERS_FULL`.
    fn can_interact_across_users(&self, _pid: i32, _uid: i32) -> bool {
        false
    }
}

/// Starts app processes. The real one is [`crate::zygote::ZygoteProcessStarter`].
pub trait ProcessStarter: Send + Sync {
    /// Forks the process; returns its pid.
    fn start(&self, req: &ProcessStartRequest) -> Result<i32, String>;
}

/// Kernel-side process control. The real one is [`crate::kernel::LinuxKernelOps`]; lmkd may replace `set_oom_adj` later.
pub trait KernelOps: Send + Sync {
    /// `Process.killProcessQuiet` + `killProcessGroup`.
    fn kill(&self, pid: i32, uid: i32, reason: &str);
    /// lmkd `LMK_PROCPRIO` (`/proc/<pid>/oom_score_adj`).
    fn set_oom_adj(&self, pid: i32, uid: i32, adj: i32);
    /// `setProcessGroup` (`SCHED_GROUP_*`).
    fn set_sched_group(&self, pid: i32, uid: i32, group: i32);
    /// cgroup freezer. `Err` makes the service call `freeze_failed`.
    fn freeze(&self, pid: i32, uid: i32, freeze: bool) -> Result<(), String>;
}

/// Everything `bindApplication` needs that is not process state (`attachApplicationLocked`).
pub trait BootInfo: Send + Sync {
    /// The global configuration (`mAtmInternal.getConfiguration()`).
    fn configuration(&self) -> Configuration;
    /// `compatibilityInfoForPackage` / `mAtmInternal.compatibilityInfoForPackage(app)`.
    fn compat_info(&self, _app: &ApplicationInfo) -> CompatibilityInfo {
        let c = self.configuration();
        CompatibilityInfo::default_info(c.density_dpi, c.density_dpi)
    }
    /// `CoreSettingsObserver.getCoreSettings()`: a `Bundle` blob as `Parcel.writeBundle` wrote it (empty = `[0,0,0,0]`...
    /// see `rbabi_app::RawBundle`).
    fn core_settings(&self) -> rbabi_app::RawBundle {
        // Android 16 reads the device-aware `{"0": Bundle}` form: an empty bundle makes `handleSetCoreSettings` NPE
        rbabi_app::RawBundle::core_settings_default_device()
    }
    /// `applicationSharedMemoryFd`: a fd of the (read-only) shared-memory region; must not be null.
    fn application_shared_memory_fd(&self) -> FdHandle;
    /// `serializedSystemFontMap`.
    fn font_map(&self) -> Option<rbabi_app::SharedMemory> {
        None
    }
    /// `buildSerial` (`Build.UNKNOWN` unless the target is below P and not instant).
    fn build_serial(&self, _app: &ApplicationInfo) -> Option<String> {
        Some("unknown".into())
    }
    fn autofill_options(&self, _uid: i32) -> Option<AutofillOptions> {
        None
    }
    fn content_capture_options(&self, _uid: i32) -> Option<ContentCaptureOptions> {
        None
    }
    /// `getCommonServicesLocked(isolated)`: `ServiceManager.getService(name)` of the AMS list.
    fn common_services(&self, isolated: bool) -> Vec<(String, Option<SpIBinder>)>;
}

/// The framework services `getCommonServicesLocked` seeds into every app (`ActivityManagerService.java:2826-2870`).
pub const COMMON_SERVICE_NAMES: &[&str] = &[
    "package",
    "permissionmgr",
    "window",
    "alarm",
    "display",
    "network_management",
    "connectivity",
    "accessibility",
    "input_method",
    "input",
    "graphicsstats",
    "appops",
    "content",
    "jobscheduler",
    "notification",
    "vibrator",
    "account",
    "power",
    "user",
    "mount",
    "platform_compat",
    "content_capture",
];
/// Services an isolated process gets (`ActivityManagerService.java:2833-2834`).
pub const ISOLATED_SERVICE_NAMES: &[&str] = &["package", "permissionmgr"];

/// A foreground-service `Notification` as the request carried it: the bytes after the typed-object marker.
/// (`Notification` is not a type this service models: the notification service parses it.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationBlob(pub Vec<u8>, pub Option<ParcelRef>);

/// The request parcel of `setServiceForeground` (from the class name on), objects included: a `Notification` holds binders
/// (its allowlist token, `PendingIntent`s) that live in the parcel's object table, not in the bytes.
#[derive(Clone)]
pub struct ParcelRef(pub std::sync::Arc<std::sync::Mutex<rbbinder::Parcel>>);

impl std::fmt::Debug for ParcelRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ParcelRef")
    }
}
impl PartialEq for ParcelRef {
    fn eq(&self, o: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &o.0)
    }
}
impl Eq for ParcelRef {}

/// What rbsvc-task / rbsvc-notify / rbsvc-perm need to be told. Every method defaults to doing nothing. Called outside
/// the service's locks, in the order the core produced the events, on the thread that drained them.
pub trait ProcessEventsSink: Send + Sync {
    /// `bindApplication` was sent (`attachApplication` accepted).
    fn process_attached(&self, _proc: ProcessInfoRef<'_>) {}
    /// `finishAttachApplication` arrived: start pending activities (`ActivityTaskManagerInternal.attachApplication`).
    fn process_ready(&self, _proc: ProcessInfoRef<'_>) {}
    fn process_start_failed(&self, _process_name: &str, _uid: i32, _reason: &str) {}
    fn process_died(&self, _died: &rbproc::ProcessDied) {}
    fn uid_changed(&self, _change: &rbproc::UidChange) {}
    fn foreground_activities_changed(&self, _pid: i32, _uid: i32, _foreground: bool) {}
    /// A foreground-service notification must be posted (`blob` = the request's `Notification`) or cancelled.
    fn foreground_notification(&self, _post: bool, _package: &str, _uid: i32, _user: i32, _id: i32, _blob: Option<&NotificationBlob>) {}
    /// An ANR (service/bind/provider timeouts of rbproc, broadcast timeouts of rbbcast).
    fn anr(&self, _pid: i32, _uid: i32, _process_name: &str, _what: &str) {}
    /// A system action `broadcastIntentLocked` leaves to the activity manager (`SideEffect`), beyond the force-stop
    /// the service performs itself.
    fn broadcast_side_effect(&self, _effect: &rbbcast::SideEffect) {}
}

/// Identity of a process as handed to a [`ProcessEventsSink`].
#[derive(Debug, Clone, Copy)]
pub struct ProcessInfoRef<'a> {
    pub proc: rbproc::ProcId,
    pub pid: i32,
    pub uid: i32,
    pub process_name: &'a str,
}

/// A snapshot of an attached process for [`ProcessDirectory`].
#[derive(Debug, Clone)]
pub struct ProcessSnapshot {
    pub proc: rbproc::ProcId,
    pub pid: i32,
    pub uid: i32,
    pub process_name: String,
    pub packages: Vec<String>,
    /// The app's `IApplicationThread` (the same binder it passed to `attachApplication`).
    pub thread: SpIBinder,
    pub ready: bool,
}

/// What rbsvc-task (and other system-side callers) use to look processes up and to feed rbproc: the activity
/// manager side of `ActivityTaskManagerInternal`. All methods are safe to call from any thread, outside binder calls.
pub trait ProcessDirectory: Send + Sync {
    fn process_by_pid(&self, pid: i32) -> Option<ProcessSnapshot>;
    /// `getProcessRecord(name, uid)`.
    fn find_process(&self, process_name: &str, uid: i32) -> Option<ProcessSnapshot>;
    /// The `IApplicationThread` of an attached process by its `ProcId`.
    fn application_thread(&self, proc: rbproc::ProcId) -> Option<SpIBinder>;
    /// `startProcessAsync` for an activity: the core of rbtask's `StartProcess` effect.
    fn start_process(&self, req: rbproc::StartRequest) -> rbproc::StartOutcome;
    fn set_top_app(&self, top: Option<rbproc::ProcId>);
    fn set_activity_state(&self, proc: rbproc::ProcId, state: rbproc::ActivityState);
    fn set_pending_top_uid(&self, uid: i32, pending: bool);
    fn set_awake(&self, awake: bool);
    fn touch(&self, proc: rbproc::ProcId);
    /// Runs `f` with exclusive access to the process manager and applies the effects it queued (any `rbproc`
    /// input not listed above).
    fn with_process_manager(&self, f: &mut dyn FnMut(&mut rbproc::ProcessManager, u64));
}

/// Convenience alias used throughout.
pub type Shared<T> = Arc<T>;
