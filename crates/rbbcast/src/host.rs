//! The seams between the functional core and the rest of the system server.
//!
//! * [`Host`]: read-only queries the core makes while deciding (permissions, appops, package and
//!   user state). Passed as `&dyn Host` to every input, so tests can change the answers between
//!   calls and the adapter can answer from live services.
//! * [`PackageInfoSource`]: the manifest `<receiver>` roster (what `queryIntentReceivers` reads).
//! * [`Effect`]: everything the core wants done in the world, returned from each input.

use crate::intent::{Bundle, ComponentName, Intent};
use crate::filter::Filter;
use std::sync::Arc;

pub type Pid = i32;
pub type BroadcastId = u64;
pub type UserId = i32;

/// Identity of a binder object (an `IApplicationThread`, an `IIntentReceiver`...). The adapter
/// chooses the numbering (e.g. the address of the proxy's handle); the core only compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BinderId(pub u64);

/// `AppOpsManager.MODE_*` as far as broadcasts care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpMode {
    Allowed,
    Ignored,
    Errored,
    Default,
}

/// What the core needs to know about a package for one user (`PackageStateInternal`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageState {
    /// Effective stopped state as `ComponentResolver.isFilterStopped` computes it (system apps are
    /// stopped only if scanned stopped): the adapter folds that rule in.
    pub stopped: bool,
    /// `IPackageManager.isPackageAvailable`.
    pub available: bool,
    /// Never launched since install (statistics only).
    pub not_launched: bool,
    /// `ApplicationInfo.isInstantApp()`.
    pub instant_app: bool,
    /// `PackageManagerInternal.isPermissionsReviewRequired`.
    pub permissions_review_required: bool,
}

impl Default for PackageState {
    fn default() -> Self {
        PackageState {
            stopped: false,
            available: true,
            not_launched: false,
            instant_app: false,
            permissions_review_required: false,
        }
    }
}

/// `UserController` state of one user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserState {
    /// `isUserRunning(user, 0)` / `isUserOrItsParentRunning`.
    pub running: bool,
    /// Credential-encrypted storage unlocked (decides direct-boot filtering of manifest receivers).
    pub unlocked: bool,
}

/// Read-only queries. Every method has a permissive default except the two that must be answered.
pub trait Host {
    /// `checkComponentPermission(permission, pid, uid, owningUid=-1, exported=true)` minus the
    /// root/system/isolated shortcuts, which the core applies itself:
    /// `PermissionManager.checkUidPermission(uid, permission) == GRANTED`.
    fn check_permission(&self, permission: &str, pid: Pid, uid: i32) -> bool;

    /// `IPackageManager.isProtectedBroadcast(action)` (`<protected-broadcast>` in framework manifests).
    fn is_protected_broadcast(&self, action: &str) -> bool;

    /// `PermissionManager.checkPermissionForPreflight` / `...ForDataDelivery` for the receiver side
    /// (`BroadcastSkipPolicy.hasPermission`). Default: `check_permission`.
    fn has_permission(
        &self,
        permission: &str,
        pid: Pid,
        uid: i32,
        _package: &str,
        _feature: Option<&str>,
        _preflight: bool,
    ) -> bool {
        self.check_permission(permission, pid, uid)
    }

    /// `AppOpsManager.permissionToOp(permission)`; default: no app op is attached to any permission.
    fn permission_to_op(&self, _permission: &str) -> Option<i32> {
        None
    }
    /// `AppOpsManager.checkOpNoThrow`.
    fn check_op(&self, _op: i32, _uid: i32, _package: &str, _feature: Option<&str>) -> OpMode {
        OpMode::Allowed
    }
    /// `AppOpsManager.noteOpNoThrow` (has the side effect of recording the access).
    fn note_op(&self, _op: i32, _uid: i32, _package: &str, _feature: Option<&str>, _msg: &str) -> OpMode {
        OpMode::Allowed
    }
    /// `AppOpsManager.isValidOp`.
    fn is_valid_op(&self, _op: i32) -> bool {
        true
    }
    /// `PackageManager.checkPermission(permission, package, user)` (excluded-permission rule).
    fn package_has_permission(&self, permission: &str, package: &str, user: UserId) -> bool;
    /// `BroadcastSkipPolicy.isSignaturePerm`: every permission is signature-only.
    fn is_signature_permission(&self, _permission: &str) -> bool {
        false
    }
    fn package_state(&self, _package: &str, _user: UserId) -> Option<PackageState> {
        Some(PackageState::default())
    }
    fn user_state(&self, _user: UserId) -> UserState {
        UserState { running: true, unlocked: true }
    }
    /// `UserController.getStartedUserArray` (what `USER_ALL` expands to).
    fn started_users(&self) -> Vec<UserId> {
        vec![0]
    }
    /// `UserController.getCurrentUserId` (what `USER_CURRENT` expands to).
    fn current_user(&self) -> UserId {
        0
    }
    /// `AppOpsManager.OP_RUN_IN_BACKGROUND` for a pre-O app (`appRestrictedInBackgroundLOSP`).
    fn run_in_background_mode(&self, _uid: i32, _package: &str) -> OpMode {
        OpMode::Allowed
    }
    /// `ActivityManagerService.isPendingTopUid(uid)` / temp allowlist: background check does not apply.
    fn is_uid_exempt_from_background_check(&self, _uid: i32) -> bool {
        false
    }
    /// `ActivityTaskManagerInternal.checkCanCloseSystemDialogs`.
    fn can_close_system_dialogs(&self, _pid: Pid, _uid: i32, _package: Option<&str>) -> bool {
        true
    }
    /// `IPackageManager.getApplicationInfo(package, ..) != null` (ACTION_PACKAGE_REPLACED check).
    fn package_exists(&self, _package: &str, _user: UserId) -> bool {
        true
    }
    /// `IntentFirewall.checkBroadcast`.
    fn firewall_allows(&self, _intent: &Intent, _caller_uid: i32, _caller_pid: Pid, _receiver_uid: i32) -> bool {
        true
    }
    /// `ActivityManagerService.validateAssociationAllowedLocked`.
    fn association_allowed(&self, _caller_package: Option<&str>, _caller_uid: i32, _target_package: &str, _target_uid: i32) -> bool {
        true
    }
}

/// One manifest `<receiver>` of an installed package, for one user (a `ResolveInfo` + `ActivityInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct ReceiverInfo {
    pub component: ComponentName,
    /// `android:process` resolved to the process name.
    pub process_name: String,
    /// `ApplicationInfo.uid` for the user the roster was requested for.
    pub uid: i32,
    /// `android:exported`.
    pub exported: bool,
    /// `android:permission` (sender must hold it).
    pub permission: Option<String>,
    /// Component and application enabled state (`PackageStateUtils.isEnabledAndMatches`).
    pub enabled: bool,
    /// `<intent-filter>`s in declaration order; each carries its own `priority`.
    pub filters: Vec<Filter>,
    /// `android:directBootAware`.
    pub direct_boot_aware: bool,
    /// Priority used when the receiver is targeted by component (no filter involved); 0 in
    /// `PackageManagerService.getReceiverInfo`.
    pub priority: i32,
    /// `ApplicationInfo.targetSdkVersion`.
    pub target_sdk: i32,
    /// `ApplicationInfo.isSystemApp()` (sort tie-break in `RESOLVE_PRIORITY_SORTER`).
    pub system_app: bool,
    /// `ActivityInfo.FLAG_SINGLE_USER`.
    pub single_user: bool,
    /// `ActivityInfo.FLAG_VISIBLE_TO_INSTANT_APP`.
    pub visible_to_instant_app: bool,
    /// `ApplicationInfo.isInstantApp()`.
    pub instant_app: bool,
    /// `ActivityInfo.attributionTags`.
    pub attribution_tags: Vec<String>,
    /// `LIMIT_PRIORITY_SCOPE` compat change state for this app (default enabled).
    pub limit_priority_scope: bool,
    /// `ApplicationInfo.longVersionCode` (reported through the delivery effect only).
    pub version_code: i64,
}

impl ReceiverInfo {
    pub fn new(package: &str, class: &str, uid: i32) -> ReceiverInfo {
        ReceiverInfo {
            component: ComponentName::new(package, class),
            process_name: package.to_string(),
            uid,
            exported: true,
            permission: None,
            enabled: true,
            filters: Vec::new(),
            direct_boot_aware: false,
            priority: 0,
            target_sdk: 36,
            system_app: false,
            single_user: false,
            visible_to_instant_app: false,
            instant_app: false,
            attribution_tags: Vec::new(),
            limit_priority_scope: true,
            version_code: 1,
        }
    }
    pub fn filter(mut self, f: Filter) -> Self {
        self.filters.push(f);
        self
    }
    pub fn process(mut self, p: &str) -> Self {
        self.process_name = p.to_string();
        self
    }
    pub fn exported(mut self, e: bool) -> Self {
        self.exported = e;
        self
    }
    pub fn permission(mut self, p: &str) -> Self {
        self.permission = Some(p.to_string());
        self
    }
    pub fn target_sdk(mut self, s: i32) -> Self {
        self.target_sdk = s;
        self
    }
    pub fn direct_boot_aware(mut self, b: bool) -> Self {
        self.direct_boot_aware = b;
        self
    }
    pub fn enabled(mut self, b: bool) -> Self {
        self.enabled = b;
        self
    }
    pub fn package(&self) -> &str {
        &self.component.package
    }
}

/// The manifest receiver roster. The core builds its own per-user index (by action and by
/// component) from `manifest_receivers` the first time it needs a user and after every
/// [`crate::Broadcaster::package_changed`].
pub trait PackageInfoSource {
    /// Every `<receiver>` of every installed package, with `uid` resolved for `user`.
    fn manifest_receivers(&self, user: UserId) -> Vec<ReceiverInfo>;

    /// A counter that changes whenever the roster of `manifest_receivers` may have changed (a package was installed, replaced with another uid,
    /// removed, a component enabled or disabled...). The index is rebuilt for a user as soon as the value differs from the one it was built
    /// at: Android's `BroadcastQueue` asks the package manager again for every broadcast, so a cache without this would resolve the receivers
    /// of the package set of whenever the first broadcast was sent (a package installed since is not found, a reinstalled one is found with
    /// its OLD uid and its broadcasts wait for a process that never comes). The default, a constant, never rebuilds (use
    /// [`crate::Broadcaster::package_changed`] then).
    fn manifest_generation(&self) -> u64 {
        0
    }
}

/// A [`PackageInfoSource`] over a plain vector (tests, and adapters that snapshot).
#[derive(Default, Clone)]
pub struct StaticPackages {
    pub receivers: Vec<ReceiverInfo>,
}

impl PackageInfoSource for StaticPackages {
    fn manifest_receivers(&self, _user: UserId) -> Vec<ReceiverInfo> {
        self.receivers.clone()
    }
}

/// How a receiver is described in effects and skip logs.
#[derive(Clone, Debug, PartialEq)]
pub enum ReceiverDesc {
    Registered { receiver: BinderId, package: String, uid: i32, pid: Pid },
    Manifest { component: ComponentName, uid: i32 },
}

/// `ProcessStartup`: the cold-start request (`ActivityManagerService.startProcessLocked` for a
/// `HostingRecord.HOSTING_TYPE_BROADCAST`). The adapter forks the process via the zygote and later
/// calls [`crate::Broadcaster::process_attached`] (or [`crate::Broadcaster::process_start_failed`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StartProcess {
    pub broadcast: BroadcastId,
    pub process_name: String,
    pub uid: i32,
    pub component: ComponentName,
    /// `intent.getFlags() | FLAG_FROM_BACKGROUND`.
    pub intent_flags: u32,
    pub intent_action: Option<String>,
    /// `FLAG_RECEIVER_BOOT_UPGRADE`: start even while the system is still booting.
    pub allow_while_booting: bool,
    /// `ZYGOTE_POLICY_FLAG_LATENCY_SENSITIVE` (temporary app allowlist present).
    pub latency_sensitive: bool,
    pub receiver: Arc<ReceiverInfo>,
}

/// Arguments of `IApplicationThread.scheduleRegisteredReceiver`.
#[derive(Clone, Debug, PartialEq)]
pub struct RegisteredDelivery {
    pub broadcast: BroadcastId,
    pub pid: Pid,
    pub app_thread: BinderId,
    /// The `IIntentReceiver` the app registered.
    pub receiver: BinderId,
    pub intent: Intent,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub result_extras: Option<Bundle>,
    pub ordered: bool,
    /// `r.initialSticky`: this is the replay of a sticky broadcast to a new registrant.
    pub sticky: bool,
    /// The app must not call `finishReceiver` (unordered, no resultTo).
    pub assume_delivered: bool,
    pub sending_user: i32,
    /// `app.getReportedProcState()`.
    pub process_state: i32,
    /// `r.shareIdentity ? r.callingUid : INVALID_UID`.
    pub sent_from_uid: i32,
    pub sent_from_package: Option<String>,
}

/// Arguments of `IApplicationThread.scheduleReceiver` (manifest receiver).
#[derive(Clone, Debug, PartialEq)]
pub struct ManifestDelivery {
    pub broadcast: BroadcastId,
    pub pid: Pid,
    pub app_thread: BinderId,
    /// The `ActivityInfo` of the receiver (`info`).
    pub receiver: Arc<ReceiverInfo>,
    /// The intent with `component` set to the receiver (`r.getReceiverIntent`).
    pub intent: Intent,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub result_extras: Option<Bundle>,
    pub ordered: bool,
    /// Always false for manifest receivers (they must `finishReceiver`).
    pub assume_delivered: bool,
    pub sending_user: i32,
    pub process_state: i32,
    pub sent_from_uid: i32,
    pub sent_from_package: Option<String>,
}

/// The final `resultTo` delivery of a broadcast (`scheduleRegisteredReceiver(resultTo, intent, ...)`
/// with `ordered=false`, `assumeDelivered=true`), or its cancellation.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedBroadcast {
    pub broadcast: Option<BroadcastId>,
    /// The process hosting `result_to`; None means system_server itself (the adapter calls its
    /// local `IIntentReceiver` directly: `resultToApp = getProcessRecordLocked("system", SYSTEM_UID)`).
    pub pid: Option<Pid>,
    pub app_thread: Option<BinderId>,
    pub result_to: BinderId,
    pub intent: Intent,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub result_extras: Option<Bundle>,
    /// `scheduleCanceledResultTo`: the broadcast was refused; `result_code` is `RESULT_CANCELED` (0).
    pub canceled: bool,
    pub sticky: bool,
    pub sending_user: i32,
    pub process_state: i32,
    pub sent_from_uid: i32,
    pub sent_from_package: Option<String>,
}

/// `AppNotResponding` for a broadcast receiver (`TimeoutRecord.forBroadcastReceiver`).
#[derive(Clone, Debug, PartialEq)]
pub struct Anr {
    pub broadcast: BroadcastId,
    pub pid: Pid,
    pub uid: i32,
    pub process_name: String,
    pub package: String,
    pub class_name: Option<String>,
    pub intent_action: Option<String>,
    pub timeout_ms: u64,
    pub foreground: bool,
}

/// A receiver the core decided not to deliver to (for `dumpsys activity broadcasts`-style logs).
#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub broadcast: BroadcastId,
    pub receiver: ReceiverDesc,
    pub reason: String,
}

/// Work that `broadcastIntentLocked` does for special actions before queueing (`switch (action)`):
/// the adapter's activity-manager side performs it (force-stop, cleanup, appop reset...).
#[derive(Clone, Debug, PartialEq)]
pub enum SideEffect {
    /// `ACTION_UID_REMOVED` (battery stats, appops `uidRemoved` or `resetAllModes` when replacing).
    UidRemoved { uid: i32, replacing: bool, package: Option<String> },
    /// `ACTION_PACKAGE_REMOVED`: force stop (when `kill_process`), uri permission/recents cleanup
    /// when `full_uninstall`, plus `sendPackageBroadcast(PACKAGE_REMOVED[_DONT_KILL])` to processes.
    PackageRemoved { package: String, uid: i32, user: UserId, replacing: bool, kill_process: bool, full_uninstall: bool },
    /// `ACTION_PACKAGE_CHANGED`: kill the package's processes when `kill_process`, cleanup disabled
    /// components, reschedule pending services.
    PackageChanged { package: String, uid: i32, user: UserId, replacing: bool, kill_process: bool, components: Vec<String> },
    PackageReplaced { package: String, user: UserId },
    PackageAdded { package: String, replacing: bool },
    PackageDataCleared { package: String, user: UserId },
    PackagesSuspendedChanged { packages: Vec<String>, suspended: bool, user: UserId },
    ExternalApplicationsUnavailable { packages: Vec<String>, user: UserId },
    ExternalApplicationsAvailable,
    TimeZoneChanged,
    TimeChanged { hour24_pref: Option<i32> },
    ClearDnsCache,
    ProxyChanged,
    TrustStoreChanged,
}

/// Everything the core asks the world to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    DeliverToRegistered(RegisteredDelivery),
    DeliverToManifest(ManifestDelivery),
    /// Final result delivery (or its cancellation) to the sender's `resultTo` receiver.
    FinishedBroadcast(FinishedBroadcast),
    StartProcess(StartProcess),
    Anr(Anr),
    Skipped(Skipped),
    SideEffect(SideEffect),
    /// Every receiver of the broadcast reached a terminal state (`notifyFinishBroadcast`).
    BroadcastCompleted { broadcast: BroadcastId, action: Option<String>, user: UserId },
    /// Temporary app allowlist requested by `BroadcastOptions.setTemporaryAppAllowlist` when a
    /// receiver is dispatched (`tempAllowlistUidLocked`).
    TempAllowlist { uid: i32, duration_ms: u64, reason: String },
    /// A pending cold start was abandoned (`PENDING_COLD_START_ABANDON_TIMEOUT_MILLIS`).
    ColdStartAbandoned { process_name: String, uid: i32 },
}
