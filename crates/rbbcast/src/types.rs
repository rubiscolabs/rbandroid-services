//! Public argument and configuration types of the core.

use crate::host::{BinderId, Pid, UserId};
use crate::intent::{Bundle, Intent};
use crate::filter::Filter;
use std::collections::HashSet;

/// The Java exception the binder adapter must raise for a refused call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BcastError {
    /// `java.lang.SecurityException`.
    Security(String),
    /// `java.lang.IllegalArgumentException`.
    IllegalArgument(String),
    /// `java.lang.IllegalStateException`.
    IllegalState(String),
}

impl BcastError {
    /// The exception class name to put in the binder reply (`Status` exception code mapping:
    /// Security -> EX_SECURITY, IllegalArgument -> EX_ILLEGAL_ARGUMENT, IllegalState -> EX_ILLEGAL_STATE).
    pub fn exception(&self) -> &'static str {
        match self {
            BcastError::Security(_) => "java.lang.SecurityException",
            BcastError::IllegalArgument(_) => "java.lang.IllegalArgumentException",
            BcastError::IllegalState(_) => "java.lang.IllegalStateException",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            BcastError::Security(m) | BcastError::IllegalArgument(m) | BcastError::IllegalState(m) => m,
        }
    }
    pub fn is_security(&self) -> bool {
        matches!(self, BcastError::Security(_))
    }
}

impl std::fmt::Display for BcastError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.exception(), self.message())
    }
}
impl std::error::Error for BcastError {}

/// Tunables (BroadcastConstants.java defaults, non-low-RAM device) and system-wide switches.
#[derive(Clone, Debug)]
pub struct Config {
    /// `BROADCAST_FG_TIMEOUT` (ActivityManagerService.java:596).
    pub fg_timeout_ms: u64,
    /// `BROADCAST_BG_TIMEOUT` (ActivityManagerService.java:597).
    pub bg_timeout_ms: u64,
    pub max_running_process_queues: usize,
    pub extra_running_urgent_process_queues: usize,
    pub max_consecutive_urgent_dispatches: usize,
    pub max_consecutive_normal_dispatches: usize,
    pub max_running_active_broadcasts: usize,
    pub max_core_running_blocking_broadcasts: usize,
    pub max_core_running_non_blocking_broadcasts: usize,
    pub max_pending_broadcasts: usize,
    pub delay_normal_ms: i64,
    pub delay_cached_ms: i64,
    pub delay_urgent_ms: i64,
    pub delay_foreground_proc_ms: i64,
    pub delay_persistent_proc_ms: i64,
    /// `CORE_DEFER_UNTIL_ACTIVE`.
    pub core_defer_until_active: bool,
    pub pending_cold_start_abandon_ms: u64,
    /// `MAX_RECEIVERS_ALLOWED_PER_APP`.
    pub max_receivers_per_app: usize,
    /// `SystemConfig.getAllowImplicitBroadcasts()` (`<allow-implicit-broadcast>` in sysconfig).
    pub allow_implicit_broadcasts: HashSet<String>,
    /// `mProcessesReady` (set by `systemReady`); before it, broadcasts without
    /// `FLAG_RECEIVER_REGISTERED_ONLY[_BEFORE_BOOT]` are refused and receivers do not start processes.
    pub processes_ready: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            fg_timeout_ms: 10_000,
            bg_timeout_ms: 60_000,
            max_running_process_queues: 4,
            extra_running_urgent_process_queues: 1,
            max_consecutive_urgent_dispatches: 3,
            max_consecutive_normal_dispatches: 10,
            max_running_active_broadcasts: 16,
            max_core_running_blocking_broadcasts: 16,
            max_core_running_non_blocking_broadcasts: 64,
            max_pending_broadcasts: 256,
            delay_normal_ms: 500,
            delay_cached_ms: 120_000,
            delay_urgent_ms: -120_000,
            delay_foreground_proc_ms: -120_000,
            delay_persistent_proc_ms: -120_000,
            core_defer_until_active: true,
            pending_cold_start_abandon_ms: 5 * 60 * 1000,
            max_receivers_per_app: 1000,
            allow_implicit_broadcasts: default_allow_implicit_broadcasts(),
            processes_ready: true,
        }
    }
}

/// `framework-sysconfig.xml` of the Android 16 system image (`<allow-implicit-broadcast>` entries).
pub fn default_allow_implicit_broadcasts() -> HashSet<String> {
    [
        "android.intent.action.ACTION_DEFAULT_DATA_SUBSCRIPTION_CHANGED",
        "android.intent.action.ACTION_DEFAULT_VOICE_SUBSCRIPTION_CHANGED",
        "android.intent.action.DATA_SMS_RECEIVED",
        "android.intent.action.MEDIA_SCANNER_SCAN_FILE",
        "android.intent.action.PACKAGE_CHANGED",
        "android.intent.action.SIM_STATE_CHANGED",
        "android.media.action.CLOSE_AUDIO_EFFECT_CONTROL_SESSION",
        "android.media.action.OPEN_AUDIO_EFFECT_CONTROL_SESSION",
        "android.provider.Telephony.SECRET_CODE",
        "android.provider.Telephony.SMS_CB_RECEIVED",
        "android.provider.Telephony.SMS_DELIVER",
        "android.provider.Telephony.SMS_RECEIVED",
        "android.provider.Telephony.SMS_REJECTED",
        "android.provider.Telephony.WAP_PUSH_DELIVER",
        "android.provider.Telephony.WAP_PUSH_RECEIVED",
        "android.telephony.action.CARRIER_CONFIG_CHANGED",
        "android.telephony.action.DEFAULT_SMS_SUBSCRIPTION_CHANGED",
        "android.telephony.action.DEFAULT_SUBSCRIPTION_CHANGED",
        "android.telephony.action.MULTI_SIM_CONFIG_CHANGED",
        "android.telephony.action.SECRET_CODE",
        "android.telephony.action.SIM_APPLICATION_STATE_CHANGED",
        "android.telephony.action.SIM_CARD_STATE_CHANGED",
        "android.telephony.action.SIM_SLOT_STATUS_CHANGED",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// What the core knows about a running app process (a `ProcessRecord`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessInfo {
    pub pid: Pid,
    pub uid: i32,
    pub process_name: String,
    /// The process's `IApplicationThread`; also the `who` token apps pass to `finishReceiver`.
    pub app_thread: BinderId,
    /// Packages running in the process (`ProcessRecord.getPkgList`), used for the
    /// "caller package is not running in process" check.
    pub packages: Vec<String>,
    pub target_sdk: i32,
    /// `ProcessRecord.isPersistent()` (counts as a system caller for protected broadcasts).
    pub persistent: bool,
    /// `ApplicationInfo.isInstantApp()`.
    pub instant_app: bool,
}

impl ProcessInfo {
    pub fn new(pid: Pid, uid: i32, process_name: &str, app_thread: u64) -> ProcessInfo {
        ProcessInfo {
            pid,
            uid,
            process_name: process_name.to_string(),
            app_thread: BinderId(app_thread),
            packages: vec![process_name.to_string()],
            target_sdk: 36,
            persistent: false,
            instant_app: false,
        }
    }
}

/// Live state of a process that steers scheduling (`ProcessRecord` / `UidRecord` as read by
/// `BroadcastProcessQueue.setProcessAndUidState`). The adapter pushes changes with
/// [`crate::Broadcaster::set_process_state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessState {
    /// The uid is in a foreground state (`mUidForeground`).
    pub uid_foreground: bool,
    /// Cached / pending freeze / frozen (`isProcessFreezable`).
    pub freezable: bool,
    /// Has active instrumentation.
    pub instrumented: bool,
    /// `ProcessRecord.isPersistent()`.
    pub persistent: bool,
    /// `getSetProcState() == PROCESS_STATE_TOP`.
    pub top: bool,
    /// `app.isDebugging()`: no ANR is raised.
    pub debugging: bool,
    /// `mErrorState.isCrashing()`: receivers are skipped.
    pub crashing: bool,
    /// `app.isKilled()`.
    pub killed: bool,
    /// `app.isInFullBackup()`.
    pub in_full_backup: bool,
    /// `getReportedProcState()`, passed to the app as `processState`.
    pub reported_proc_state: i32,
}

impl Default for ProcessState {
    fn default() -> Self {
        ProcessState {
            uid_foreground: false,
            freezable: false,
            instrumented: false,
            persistent: false,
            top: false,
            debugging: false,
            crashing: false,
            killed: false,
            in_full_backup: false,
            reported_proc_state: 18, // PROCESS_STATE_UNKNOWN is -1; 18 = CACHED_EMPTY in practice
        }
    }
}

/// `android.app.BroadcastOptions` (the parts the core reads).
#[derive(Clone, Debug, PartialEq)]
pub struct BroadcastOptions {
    pub temporary_app_allowlist_duration_ms: u64,
    pub temporary_app_allowlist_reason: i32,
    /// `DEFERRAL_POLICY_*`.
    pub deferral_policy: i32,
    /// `DELIVERY_GROUP_POLICY_*` (`MERGED` is not implemented: treated as `ALL`).
    pub delivery_group_policy: i32,
    pub delivery_group_namespace: Option<String>,
    pub delivery_group_key: Option<String>,
    pub interactive: bool,
    pub alarm: bool,
    pub allows_background_activity_starts: bool,
    pub share_identity: bool,
    pub min_manifest_receiver_api_level: i32,
    pub max_manifest_receiver_api_level: i32,
    /// `getIncludedPackages` (restricts receivers to these packages).
    pub included_packages: Option<Vec<String>>,
}

impl Default for BroadcastOptions {
    fn default() -> Self {
        BroadcastOptions {
            temporary_app_allowlist_duration_ms: 0,
            temporary_app_allowlist_reason: 0,
            deferral_policy: 0,
            delivery_group_policy: 0,
            delivery_group_namespace: None,
            delivery_group_key: None,
            interactive: false,
            alarm: false,
            allows_background_activity_starts: false,
            share_identity: false,
            min_manifest_receiver_api_level: 0,
            max_manifest_receiver_api_level: crate::consts::sdk::CUR_DEVELOPMENT,
            included_packages: None,
        }
    }
}

/// `resultTo`: the sender's `IIntentReceiver` for the final result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResultTo {
    pub receiver: BinderId,
    /// The process hosting the receiver. `None` with no caller app means system_server itself
    /// (the adapter then calls its local receiver instead of an `IApplicationThread`).
    pub app: Option<Pid>,
}

/// Arguments of `IActivityManager.broadcastIntentWithFeature` (and of the in-process
/// `broadcastIntentInPackage`/`broadcastIntent` the system uses).
#[derive(Clone, Debug)]
pub struct BroadcastArgs {
    /// The caller's `IApplicationThread`, or None for a call that does not come from an app.
    pub caller: Option<BinderId>,
    pub calling_pid: Pid,
    pub calling_uid: i32,
    pub real_calling_pid: Pid,
    pub real_calling_uid: i32,
    /// `callerApp.info.packageName`, or the package a system caller sends as.
    pub caller_package: Option<String>,
    pub feature: Option<String>,
    pub intent: Intent,
    pub resolved_type: Option<String>,
    pub result_to: Option<ResultTo>,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub result_extras: Option<Bundle>,
    pub required_permissions: Vec<String>,
    pub excluded_permissions: Vec<String>,
    pub excluded_packages: Vec<String>,
    pub app_op: i32,
    pub options: Option<BroadcastOptions>,
    /// `serialized` (sendOrderedBroadcast).
    pub ordered: bool,
    pub sticky: bool,
    pub user_id: UserId,
}

impl BroadcastArgs {
    /// A plain `Context.sendBroadcast(intent)` from `uid`/`pid` as user `user_id`.
    pub fn new(intent: Intent, calling_uid: i32, calling_pid: Pid) -> BroadcastArgs {
        BroadcastArgs {
            caller: None,
            calling_pid,
            calling_uid,
            real_calling_pid: calling_pid,
            real_calling_uid: calling_uid,
            caller_package: None,
            feature: None,
            intent,
            resolved_type: None,
            result_to: None,
            result_code: -1, // Activity.RESULT_OK
            result_data: None,
            result_extras: None,
            required_permissions: Vec::new(),
            excluded_permissions: Vec::new(),
            excluded_packages: Vec::new(),
            app_op: -1, // AppOpsManager.OP_NONE
            options: None,
            ordered: false,
            sticky: false,
            user_id: crate::consts::user::user_id(calling_uid),
        }
    }
    pub fn from_app(mut self, app_thread: u64, package: &str) -> Self {
        self.caller = Some(BinderId(app_thread));
        self.caller_package = Some(package.to_string());
        self
    }
    pub fn ordered(mut self) -> Self {
        self.ordered = true;
        self
    }
    pub fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }
    pub fn user(mut self, u: UserId) -> Self {
        self.user_id = u;
        self
    }
    pub fn require(mut self, perm: &str) -> Self {
        self.required_permissions.push(perm.to_string());
        self
    }
    pub fn exclude_permission(mut self, perm: &str) -> Self {
        self.excluded_permissions.push(perm.to_string());
        self
    }
    pub fn exclude_package(mut self, pkg: &str) -> Self {
        self.excluded_packages.push(pkg.to_string());
        self
    }
    pub fn result_to(mut self, receiver: u64, app: Option<Pid>) -> Self {
        self.result_to = Some(ResultTo { receiver: BinderId(receiver), app });
        self
    }
    pub fn options(mut self, o: BroadcastOptions) -> Self {
        self.options = Some(o);
        self
    }
    pub fn resolved_type(mut self, t: &str) -> Self {
        self.resolved_type = Some(t.to_string());
        self
    }
}

/// Arguments of `IActivityManager.registerReceiverWithFeature`.
#[derive(Clone, Debug)]
pub struct RegisterArgs {
    /// `caller`: the registering process's `IApplicationThread`.
    pub caller: BinderId,
    pub caller_package: String,
    pub feature: Option<String>,
    /// `receiverId` (debugging name).
    pub receiver_id: Option<String>,
    /// The app's `IIntentReceiver`, or None to only fetch the sticky intent.
    pub receiver: Option<BinderId>,
    pub filter: Filter,
    /// `requiredPermission`: senders must hold it.
    pub permission: Option<String>,
    pub user_id: UserId,
    /// `Context.RECEIVER_*` flags.
    pub flags: i32,
}

impl RegisterArgs {
    pub fn new(caller: u64, package: &str, receiver: u64, filter: Filter) -> RegisterArgs {
        RegisterArgs {
            caller: BinderId(caller),
            caller_package: package.to_string(),
            feature: None,
            receiver_id: None,
            receiver: Some(BinderId(receiver)),
            filter,
            permission: None,
            user_id: 0,
            flags: crate::consts::receiver_flags::RECEIVER_EXPORTED,
        }
    }
    pub fn flags(mut self, f: i32) -> Self {
        self.flags = f;
        self
    }
    pub fn permission(mut self, p: &str) -> Self {
        self.permission = Some(p.to_string());
        self
    }
    pub fn user(mut self, u: UserId) -> Self {
        self.user_id = u;
        self
    }
}

/// How `handleIncomingUser` was called (`UserController.ALLOW_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowMode {
    NonFull,
    FullOnly,
}
