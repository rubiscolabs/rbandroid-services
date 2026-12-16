//! `AppOpsService`: app operations (modes, notes, starts, restrictions, watchers) as a pure state machine.
//!
//! Reference: `services/core/java/com/android/server/appop/{AppOpsService,AttributedOp,AppOpsUidStateTrackerImpl,
//! AppOpsRestrictionsImpl}.java`, the mode store of `services/permission/.../appop/AppOpService.kt` and the op
//! table of `core/java/android/app/AppOpsManager.java` (generated into `ops_table.rs` by `tools/gen-appops.py`).
//!
//! Division of labour (as in Android 16): the *mode store* (`uid_modes` per uid, `package_modes` per package) lives
//! here, except for the app ops of **runtime permissions**, whose uid mode is *derived* from the permission state
//! (`ALLOWED` / `FOREGROUND` (background permission missing) / `IGNORED`) and can only be changed by changing the
//! permission. Everything that needs the package list, signatures or permission state takes a `&PermissionManager`.

use crate::host::{Caller, Effect, Host, WatcherId};
use crate::manager::PermissionManager;
use crate::uid;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use crate::ops_table::*;

// ---- modes, uid states, flags (AppOpsManager) -----------------------------------------------------------------
pub const MODE_ALLOWED: i32 = 0;
pub const MODE_IGNORED: i32 = 1;
pub const MODE_ERRORED: i32 = 2;
pub const MODE_DEFAULT: i32 = 3;
pub const MODE_FOREGROUND: i32 = 4;
pub const MODE_NAMES: [&str; 5] = ["allow", "ignore", "deny", "default", "foreground"];

pub const UID_STATE_PERSISTENT: i32 = 100;
pub const UID_STATE_TOP: i32 = 200;
pub const UID_STATE_FOREGROUND_SERVICE_LOCATION: i32 = 300;
pub const UID_STATE_FOREGROUND_SERVICE: i32 = 400;
pub const UID_STATE_FOREGROUND: i32 = 500;
pub const UID_STATE_MAX_LAST_NON_RESTRICTED: i32 = UID_STATE_FOREGROUND;
pub const UID_STATE_BACKGROUND: i32 = 600;
pub const UID_STATE_CACHED: i32 = 700;
pub const MAX_PRIORITY_UID_STATE: i32 = UID_STATE_PERSISTENT;
pub const MIN_PRIORITY_UID_STATE: i32 = UID_STATE_CACHED;
pub const UID_STATE_NONEXISTENT: i32 = i32::MAX;

pub const OP_FLAG_SELF: i32 = 0x1;
pub const OP_FLAG_TRUSTED_PROXY: i32 = 0x2;
pub const OP_FLAG_UNTRUSTED_PROXY: i32 = 0x4;
pub const OP_FLAG_TRUSTED_PROXIED: i32 = 0x8;
pub const OP_FLAG_UNTRUSTED_PROXIED: i32 = 0x10;
pub const OP_FLAGS_ALL: i32 = 0x1f;
pub const OP_FLAGS_ALL_TRUSTED: i32 =
    OP_FLAG_SELF | OP_FLAG_TRUSTED_PROXY | OP_FLAG_TRUSTED_PROXIED;

pub const ATTRIBUTION_FLAGS_NONE: i32 = 0;
pub const ATTRIBUTION_FLAG_ACCESSOR: i32 = 0x1;
pub const ATTRIBUTION_FLAG_INTERMEDIARY: i32 = 0x2;
pub const ATTRIBUTION_FLAG_RECEIVER: i32 = 0x4;
pub const ATTRIBUTION_FLAG_TRUSTED: i32 = 0x8;
pub const ATTRIBUTION_CHAIN_ID_NONE: i32 = -1;

pub const WATCH_FOREGROUND_CHANGES: i32 = 1 << 0;
pub const CALL_BACK_ON_SWITCHED_OP: i32 = 1 << 1;
/// `AppOpsService.ALL_OPS` (watch every op) and `UID_ANY`.
pub const ALL_OPS: i32 = -2;
pub const UID_ANY: i32 = -2;

pub const START_TYPE_FAILED: i32 = 0;
pub const START_TYPE_STARTED: i32 = 1;
pub const START_TYPE_RESUMED: i32 = 2;

pub const PROCESS_CAPABILITY_FOREGROUND_LOCATION: u32 = 1 << 0;
pub const PROCESS_CAPABILITY_FOREGROUND_CAMERA: u32 = 1 << 1;
pub const PROCESS_CAPABILITY_FOREGROUND_MICROPHONE: u32 = 1 << 2;
pub const PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL: u32 = 1 << 6;

/// `OPS_RESTRICTED_ON_SUSPEND`.
const OPS_RESTRICTED_ON_SUSPEND: [i32; 4] = [OP_PLAY_AUDIO, OP_RECORD_AUDIO, OP_CAMERA, OP_VIBRATE];

pub fn mode_to_name(mode: i32) -> String {
    MODE_NAMES
        .get(mode as usize)
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("mode={mode}"))
}

/// `AppOpsManager.RestrictionBypass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestrictionBypass {
    pub is_system_uid: bool,
    pub is_privileged: bool,
    pub is_record_audio_restriction_except: bool,
}
impl RestrictionBypass {
    /// `RestrictionBypass.UNRESTRICTED`.
    pub const UNRESTRICTED: RestrictionBypass = RestrictionBypass {
        is_system_uid: false,
        is_privileged: true,
        is_record_audio_restriction_except: true,
    };
}

/// Which permission-driven mechanism, if any, an op participates in (`RUNTIME_PERMISSION_OPS`,
/// `APP_OP_PERMISSION_PACKAGE_OPS`, `APP_OP_PERMISSION_UID_OPS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpPermKind {
    None,
    Runtime,
    AppOpPackage,
    AppOpUid,
}

/// One row of `AppOpsManager.sAppOpInfos`.
#[derive(Debug, Clone, Copy)]
pub struct OpInfo {
    pub code: i32,
    pub switch_code: i32,
    /// `android:coarse_location`.
    pub name: &'static str,
    /// `COARSE_LOCATION`.
    pub simple_name: &'static str,
    pub permission: Option<&'static str>,
    /// aconfig flag that must be on for `permission` to be set.
    pub permission_flag: Option<&'static str>,
    pub restriction: Option<&'static str>,
    pub bypass: Option<RestrictionBypass>,
    pub default_mode: i32,
    pub disable_reset: bool,
    pub restrict_read: bool,
    pub force_collect_notes: bool,
    pub perm_kind: OpPermKind,
    pub perm_kind_flag: Option<&'static str>,
}

/// aconfig flags that gate parts of the op table. Defaults come from `ops_table::FLAG_DEFAULTS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureFlags(pub BTreeMap<String, bool>);
impl Default for FeatureFlags {
    fn default() -> Self {
        FeatureFlags(
            FLAG_DEFAULTS
                .iter()
                .map(|(k, v)| (k.to_string(), *v))
                .collect(),
        )
    }
}
impl FeatureFlags {
    pub fn enabled(&self, name: &str) -> bool {
        self.0.get(name).copied().unwrap_or(false)
    }
    pub fn set(&mut self, name: &str, v: bool) {
        self.0.insert(name.to_string(), v);
    }
}

/// `AppOpsManager`'s static lookups, evaluated for a flag set.
#[derive(Debug, Clone)]
pub struct OpTable {
    flags: FeatureFlags,
    perm_to_op: BTreeMap<&'static str, i32>,
    name_to_op: BTreeMap<&'static str, i32>,
    /// `mSwitchedOps`: switch code -> all ops switched by it.
    switched_ops: BTreeMap<i32, Vec<i32>>,
}

impl Default for OpTable {
    fn default() -> Self {
        Self::new(FeatureFlags::default())
    }
}

impl OpTable {
    pub fn new(flags: FeatureFlags) -> Self {
        let mut perm_to_op = BTreeMap::new();
        let mut name_to_op = BTreeMap::new();
        let mut switched_ops: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
        for (i, o) in OPS.iter().enumerate() {
            if !o.name.is_empty() {
                name_to_op.insert(o.name, i as i32);
            }
            switched_ops
                .entry(o.switch_code)
                .or_default()
                .push(i as i32);
        }
        // sPermToOp: only the three op lists, in that order (later lists win on duplicates)
        for kind in [
            OpPermKind::Runtime,
            OpPermKind::AppOpPackage,
            OpPermKind::AppOpUid,
        ] {
            for o in OPS.iter().filter(|o| o.perm_kind == kind) {
                if o.perm_kind_flag.is_some_and(|f| !flags.enabled(f)) {
                    continue;
                }
                if o.permission_flag.is_some_and(|f| !flags.enabled(f)) {
                    continue;
                }
                if let Some(p) = o.permission {
                    perm_to_op.insert(p, o.code);
                }
            }
        }
        OpTable {
            flags,
            perm_to_op,
            name_to_op,
            switched_ops,
        }
    }
    pub fn flags(&self) -> &FeatureFlags {
        &self.flags
    }
    pub fn is_valid_op(&self, op: i32) -> bool {
        op >= 0 && (op as usize) < NUM_OP
    }
    pub fn info(&self, op: i32) -> Option<&'static OpInfo> {
        if self.is_valid_op(op) {
            Some(&OPS[op as usize])
        } else {
            None
        }
    }
    /// `opToSwitch`.
    pub fn op_to_switch(&self, op: i32) -> i32 {
        self.info(op).map_or(op, |i| i.switch_code)
    }
    /// All ops switched by `switch_code` (`mSwitchedOps`).
    pub fn switched_ops(&self, switch_code: i32) -> &[i32] {
        self.switched_ops
            .get(&switch_code)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
    /// `opToName`: `android:coarse_location` (the public name).
    pub fn op_to_public_name(&self, op: i32) -> String {
        match self.info(op) {
            Some(i) => i.name.to_string(),
            None => format!("Unknown({op})"),
        }
    }
    /// `opToName(op)` (simple name for debugging).
    pub fn op_to_simple_name(&self, op: i32) -> String {
        match self.info(op) {
            Some(i) => i.simple_name.to_string(),
            None => format!("Unknown({op})"),
        }
    }
    /// `strOpToOp`. Accepts the public name; unknown names are `None` (Android throws `IllegalArgumentException`).
    pub fn str_op_to_op(&self, name: &str) -> Option<i32> {
        self.name_to_op.get(name).copied()
    }
    /// `opToPermission`.
    pub fn op_to_permission(&self, op: i32) -> Option<&'static str> {
        let i = self.info(op)?;
        if i.permission_flag.is_some_and(|f| !self.flags.enabled(f)) {
            return None;
        }
        i.permission
    }
    /// `permissionToOpCode`: `-1` ( `OP_NONE` ) when no op is tied to the permission.
    pub fn permission_to_op_code(&self, permission: &str) -> i32 {
        self.perm_to_op.get(permission).copied().unwrap_or(OP_NONE)
    }
    /// `opToDefaultMode`.
    pub fn op_to_default_mode(&self, op: i32) -> i32 {
        self.info(op).map_or(MODE_DEFAULT, |i| i.default_mode)
    }
    /// `opToRestriction`: the user restriction that disables the op.
    pub fn op_to_restriction(&self, op: i32) -> Option<&'static str> {
        self.info(op).and_then(|i| i.restriction)
    }
    pub fn op_allow_system_bypass_restriction(&self, op: i32) -> Option<RestrictionBypass> {
        self.info(op).and_then(|i| i.bypass)
    }
    pub fn op_restricts_read(&self, op: i32) -> bool {
        self.info(op).is_some_and(|i| i.restrict_read)
    }
    pub fn op_allows_reset(&self, op: i32) -> bool {
        self.info(op).is_some_and(|i| !i.disable_reset)
    }
    pub fn should_force_collect_note(&self, op: i32) -> bool {
        self.info(op).is_some_and(|i| i.force_collect_notes)
    }
    /// `opIsPackageAppOpPermission` / `opIsUidAppOpPermission`.
    pub fn op_is_package_app_op_permission(&self, op: i32) -> bool {
        self.info(op)
            .is_some_and(|i| i.perm_kind == OpPermKind::AppOpPackage && self.kind_enabled(i))
    }
    pub fn op_is_uid_app_op_permission(&self, op: i32) -> bool {
        self.info(op)
            .is_some_and(|i| i.perm_kind == OpPermKind::AppOpUid && self.kind_enabled(i))
    }
    fn kind_enabled(&self, i: &OpInfo) -> bool {
        i.perm_kind_flag.is_none_or(|f| self.flags.enabled(f))
    }
    /// `resolvePackageName(uid, packageName)`: the fixed names of non-app uids.
    pub fn resolve_package_name(uid_: i32, package: Option<&str>) -> Option<String> {
        match uid_ {
            uid::ROOT_UID => Some("root".into()),
            uid::SHELL_UID => Some("com.android.shell".into()),
            uid::MEDIA_UID => Some("media".into()),
            uid::AUDIOSERVER_UID => Some("audioserver".into()),
            uid::CAMERASERVER_UID => Some("cameraserver".into()),
            uid::SYSTEM_UID if package.is_none() => Some("android".into()),
            _ => package.map(str::to_string),
        }
    }
    /// `resolveNonAppUid(packageName)`.
    pub fn resolve_non_app_uid(package: Option<&str>) -> i32 {
        match package {
            Some("root") => uid::ROOT_UID,
            Some("shell") | Some("dumpstate") => uid::SHELL_UID,
            Some("media") => uid::MEDIA_UID,
            Some("audioserver") => uid::AUDIOSERVER_UID,
            Some("cameraserver") => uid::CAMERASERVER_UID,
            _ => uid::INVALID_UID,
        }
    }
    /// The runtime permission whose app op is `op`, if `op` is the *primary* op of a runtime permission
    /// (`createPermissionAppOpMapping`).
    pub fn runtime_permission_of_op(
        &self,
        perms: &PermissionManager,
        op: i32,
    ) -> Option<&'static str> {
        let p = self.op_to_permission(op)?;
        if self.permission_to_op_code(p) != op {
            return None;
        }
        perms
            .get_permission(p)
            .filter(|pp| pp.is_runtime())
            .map(|_| p)
    }
}

// ---- API result structs ---------------------------------------------------------------------------------------

/// `SyncNotedAppOp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNotedAppOp {
    pub op_mode: i32,
    pub op: i32,
    pub attribution_tag: Option<String>,
    pub package_name: String,
}

/// Identity of a binder token used as a client id (`startOp` tokens, restriction tokens).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(pub u64);

/// `AttributionSource` (a chain: this source accesses on behalf of `next`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttributionSource {
    pub uid: i32,
    pub pid: i32,
    pub package_name: Option<String>,
    pub attribution_tag: Option<String>,
    /// Non-zero when the source was registered with the permission manager (`registerAttributionSource`).
    pub token: Option<u64>,
    pub renounced_permissions: BTreeSet<String>,
    pub device_id: i32,
    pub next: Option<Box<AttributionSource>>,
}
impl AttributionSource {
    pub fn new(uid: i32, package: &str, tag: Option<&str>) -> Self {
        AttributionSource {
            uid,
            pid: -1,
            package_name: Some(package.to_string()),
            attribution_tag: tag.map(str::to_string),
            ..Default::default()
        }
    }
    pub fn with_next(mut self, next: AttributionSource) -> Self {
        self.next = Some(Box::new(next));
        self
    }
    pub fn next_uid(&self) -> i32 {
        self.next.as_ref().map_or(uid::INVALID_UID, |n| n.uid)
    }
    pub fn next_package_name(&self) -> Option<&str> {
        self.next.as_ref().and_then(|n| n.package_name.as_deref())
    }
    pub fn next_attribution_tag(&self) -> Option<&str> {
        self.next
            .as_ref()
            .and_then(|n| n.attribution_tag.as_deref())
    }
    /// `AttributionSource.isTrusted`.
    pub fn is_trusted(&self, perms: &PermissionManager) -> bool {
        self.token
            .is_some_and(|t| perms.is_registered_attribution_source(t, self.uid))
    }
    pub fn with_package_name(&self, pkg: &str) -> AttributionSource {
        let mut c = self.clone();
        c.package_name = Some(pkg.to_string());
        c
    }
    /// The `n`-th element of the chain (0 = self).
    pub fn nth(&self, n: usize) -> Option<&AttributionSource> {
        let mut c = Some(self);
        for _ in 0..n {
            c = c?.next.as_deref();
        }
        c
    }
    pub fn chain_len(&self) -> usize {
        1 + self.next.as_ref().map_or(0, |n| n.chain_len())
    }
}

/// `AppOpsManager.OpEventProxyInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpEventProxyInfo {
    pub uid: i32,
    pub package_name: Option<String>,
    pub attribution_tag: Option<String>,
}

/// `AppOpsManager.NoteOpEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteOpEvent {
    /// Wall clock ms of the event.
    pub time: u64,
    /// ms or `-1` for a note / reject / still running.
    pub duration: i64,
    pub proxy: Option<OpEventProxyInfo>,
}

/// One attribution tag's slice of an op (`AttributedOpEntry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributedOpEntry {
    pub tag: Option<String>,
    pub is_running: bool,
    /// `(uid_state, op flags)` -> last access (a finished start counts with its duration).
    pub accesses: BTreeMap<(i32, i32), NoteOpEvent>,
    pub rejects: BTreeMap<(i32, i32), NoteOpEvent>,
}
impl AttributedOpEntry {
    fn last_time(
        map: &BTreeMap<(i32, i32), NoteOpEvent>,
        from: i32,
        to: i32,
        flags: i32,
    ) -> Option<u64> {
        map.iter()
            .filter(|((st, fl), _)| *st >= from && *st <= to && fl & flags != 0)
            .map(|(_, e)| e.time)
            .max()
    }
    /// `getLastAccessTime(fromUidState, toUidState, flags)`.
    pub fn last_access_time(
        &self,
        from_uid_state: i32,
        to_uid_state: i32,
        flags: i32,
    ) -> Option<u64> {
        Self::last_time(&self.accesses, from_uid_state, to_uid_state, flags)
    }
    pub fn last_reject_time(
        &self,
        from_uid_state: i32,
        to_uid_state: i32,
        flags: i32,
    ) -> Option<u64> {
        Self::last_time(&self.rejects, from_uid_state, to_uid_state, flags)
    }
}

/// `AppOpsManager.OpEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpEntry {
    pub op: i32,
    pub mode: i32,
    pub attributed: Vec<AttributedOpEntry>,
}
impl OpEntry {
    pub fn is_running(&self) -> bool {
        self.attributed.iter().any(|a| a.is_running)
    }
    /// `getLastAccessTime(flags)`: over every uid state and attribution tag.
    pub fn last_access_time(&self, flags: i32) -> Option<u64> {
        self.attributed
            .iter()
            .filter_map(|a| {
                a.last_access_time(MAX_PRIORITY_UID_STATE, MIN_PRIORITY_UID_STATE, flags)
            })
            .max()
    }
    pub fn last_reject_time(&self, flags: i32) -> Option<u64> {
        self.attributed
            .iter()
            .filter_map(|a| {
                a.last_reject_time(MAX_PRIORITY_UID_STATE, MIN_PRIORITY_UID_STATE, flags)
            })
            .max()
    }
    /// `getLastForegroundAccessTime`.
    pub fn last_foreground_access_time(&self, flags: i32) -> Option<u64> {
        self.attributed
            .iter()
            .filter_map(|a| {
                a.last_access_time(
                    MAX_PRIORITY_UID_STATE,
                    UID_STATE_MAX_LAST_NON_RESTRICTED,
                    flags,
                )
            })
            .max()
    }
    /// `getLastBackgroundAccessTime`.
    pub fn last_background_access_time(&self, flags: i32) -> Option<u64> {
        self.attributed
            .iter()
            .filter_map(|a| a.last_access_time(UID_STATE_BACKGROUND, MIN_PRIORITY_UID_STATE, flags))
            .max()
    }
    /// The last proxy of an access (`getLastProxyInfo`).
    pub fn last_proxy_info(&self, flags: i32) -> Option<OpEventProxyInfo> {
        let mut best: Option<(u64, OpEventProxyInfo)> = None;
        for a in &self.attributed {
            for ((_, fl), e) in &a.accesses {
                if fl & flags != 0 {
                    if let Some(p) = &e.proxy {
                        if best.as_ref().is_none_or(|(t, _)| e.time >= *t) {
                            best = Some((e.time, p.clone()));
                        }
                    }
                }
            }
        }
        best.map(|(_, p)| p)
    }
}

/// `AppOpsManager.PackageOps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageOps {
    pub package_name: String,
    pub uid: i32,
    pub ops: Vec<OpEntry>,
}

// ---- internal state -------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct InProgress {
    start_time: u64,
    start_elapsed: u64,
    virtual_device_id: i32,
    proxy: Option<OpEventProxyInfo>,
    uid_state: i32,
    flags: i32,
    attribution_flags: i32,
    chain_id: i32,
    num_unfinished_starts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AttributedOp {
    access: BTreeMap<(i32, i32), NoteOpEvent>,
    reject: BTreeMap<(i32, i32), NoteOpEvent>,
    in_progress: BTreeMap<ClientId, InProgress>,
    paused: BTreeMap<ClientId, InProgress>,
}
impl AttributedOp {
    fn is_running(&self) -> bool {
        !self.in_progress.is_empty()
    }
    fn is_paused(&self) -> bool {
        !self.paused.is_empty()
    }
    fn has_any_time(&self) -> bool {
        !self.access.is_empty() || !self.reject.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct OpRec {
    /// attribution tag -> state
    tags: BTreeMap<Option<String>, AttributedOp>,
}
impl OpRec {
    fn is_running(&self) -> bool {
        self.tags.values().any(|a| a.is_running())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PkgOps {
    ops: BTreeMap<i32, OpRec>,
    bypass: Option<RestrictionBypass>,
    known_tags: BTreeSet<String>,
    valid_tags: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModeWatcher {
    watched_op: i32,
    flags: i32,
    watching_uid: i32,
    calling_pid: i32,
    calling_uid: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UidWatcher {
    ops: BTreeSet<i32>,
    watching_uid: i32,
    calling_pid: i32,
    calling_uid: i32,
}

/// `android.os.PackageTagsList`: package -> attribution tags (empty set = every tag).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageTagsList(pub BTreeMap<String, BTreeSet<Option<String>>>);
impl PackageTagsList {
    pub fn add_package(&mut self, package: &str) {
        self.0.insert(package.to_string(), BTreeSet::new());
    }
    pub fn add(&mut self, package: &str, tag: Option<&str>) {
        let e = self.0.entry(package.to_string()).or_default();
        e.insert(tag.map(str::to_string));
    }
    pub fn contains_package(&self, package: &str) -> bool {
        self.0.contains_key(package)
    }
    pub fn contains(&self, package: &str, tag: Option<&str>) -> bool {
        match self.0.get(package) {
            None => false,
            Some(t) => t.is_empty() || t.contains(&tag.map(str::to_string)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ClientRestrictions {
    per_user: BTreeMap<i32, BTreeSet<i32>>,
    excluded: BTreeMap<i32, PackageTagsList>,
    global: BTreeSet<i32>,
}

/// Static config of the service.
#[derive(Debug, Clone)]
pub struct AppOpsConfig {
    pub my_pid: i32,
    pub flags: FeatureFlags,
    /// `KEY_TOP_STATE_SETTLE_TIME` ... (ms), consumed by [`crate::uidstate::UidStateTracker`].
    pub top_state_settle_time_ms: u64,
    pub fg_service_state_settle_time_ms: u64,
    pub bg_state_settle_time_ms: u64,
    /// `Flags.finishRunningOpsForKilledPackages()`.
    pub finish_running_ops_for_killed_packages: bool,
    /// Packages with `AppOpsManager.OP_*` modes the device-provisioning protection forbids Shell to change.
    pub device_provisioning_packages: BTreeSet<String>,
}
impl Default for AppOpsConfig {
    fn default() -> Self {
        AppOpsConfig {
            my_pid: 1,
            flags: FeatureFlags::default(),
            top_state_settle_time_ms: 5_000,
            fg_service_state_settle_time_ms: 5_000,
            bg_state_settle_time_ms: 1_000,
            finish_running_ops_for_killed_packages: true,
            device_provisioning_packages: BTreeSet::new(),
        }
    }
}

struct Pvr {
    bypass: Option<RestrictionBypass>,
    attribution_tag_valid: bool,
}

/// The AppOps core. See the module documentation.
pub struct AppOpsService {
    pub(crate) host: Arc<dyn Host>,
    cfg: AppOpsConfig,
    table: OpTable,
    /// uid (with user) -> op(switch code) -> non-default mode (`AppIdAppOpPolicy` state)
    uid_modes: BTreeMap<i32, BTreeMap<i32, i32>>,
    /// (user, package) -> op -> non-default mode (`PackageAppOpPolicy` state)
    package_modes: BTreeMap<(i32, String), BTreeMap<i32, i32>>,
    /// `mUidStates`: uid -> package -> ops
    uid_states: BTreeMap<i32, BTreeMap<String, PkgOps>>,
    user_restrictions: BTreeMap<ClientId, ClientRestrictions>,
    mode_watchers: BTreeMap<WatcherId, ModeWatcher>,
    /// `mOpModeWatchers` / `mPackageModeWatchers`: every (switch op, package) a watcher registered for.
    watch_registrations: BTreeMap<WatcherId, Vec<(i32, Option<String>)>>,
    active_watchers: BTreeMap<WatcherId, UidWatcher>,
    started_watchers: BTreeMap<WatcherId, UidWatcher>,
    noted_watchers: BTreeMap<WatcherId, UidWatcher>,
    /// (package, uid) -> async noted watchers
    async_watchers: BTreeMap<(String, i32), BTreeSet<WatcherId>>,
    /// async noted ops nobody was there to receive (bounded, `MAX_UNFORWARDED_OPS`).
    unforwarded_async: BTreeMap<(String, i32), Vec<AsyncNotedAppOp>>,
    effects: Vec<Effect>,
    /// the watcher whose own change must not be reported back (`mIgnoredCallback`)
    ignored_watcher: Option<WatcherId>,
    /// The persisted-notes dirty flag (`scheduleWriteLocked`).
    pub dirty: bool,
    profile_owners: BTreeMap<i32, i32>,
    pub log: Vec<String>,
}

/// `AsyncNotedAppOp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncNotedAppOp {
    pub op: i32,
    pub notting_uid: i32,
    pub attribution_tag: Option<String>,
    pub message: String,
    pub time: u64,
}

const MAX_UNFORWARDED_OPS: usize = 10;

/// Errors of the AppOps API (`SecurityException`, `IllegalArgumentException`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppOpsError {
    Security(String),
    IllegalArgument(String),
}
impl std::fmt::Display for AppOpsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppOpsError::Security(s) => write!(f, "SecurityException: {s}"),
            AppOpsError::IllegalArgument(s) => write!(f, "IllegalArgumentException: {s}"),
        }
    }
}
impl std::error::Error for AppOpsError {}
impl From<AppOpsError> for crate::host::PermError {
    fn from(e: AppOpsError) -> Self {
        match e {
            AppOpsError::Security(s) => crate::host::PermError::Security(s),
            AppOpsError::IllegalArgument(s) => crate::host::PermError::IllegalArgument(s),
        }
    }
}

impl AppOpsService {
    pub fn new(cfg: AppOpsConfig, host: Arc<dyn Host>) -> Self {
        let table = OpTable::new(cfg.flags.clone());
        AppOpsService {
            host,
            cfg,
            table,
            uid_modes: BTreeMap::new(),
            package_modes: BTreeMap::new(),
            uid_states: BTreeMap::new(),
            user_restrictions: BTreeMap::new(),
            mode_watchers: BTreeMap::new(),
            watch_registrations: BTreeMap::new(),
            active_watchers: BTreeMap::new(),
            started_watchers: BTreeMap::new(),
            noted_watchers: BTreeMap::new(),
            async_watchers: BTreeMap::new(),
            unforwarded_async: BTreeMap::new(),
            effects: vec![],
            ignored_watcher: None,
            dirty: false,
            profile_owners: BTreeMap::new(),
            log: vec![],
        }
    }

    pub fn table(&self) -> &OpTable {
        &self.table
    }
    pub fn config(&self) -> &AppOpsConfig {
        &self.cfg
    }
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    // ===================================================================================================
    // modes
    // ===================================================================================================

    fn default_mode(&self, op: i32) -> i32 {
        self.table.op_to_default_mode(op)
    }

    /// `AppOpService.getUidMode`: derived from the permission state for runtime-permission ops.
    pub fn get_uid_mode(&self, perms: &PermissionManager, uid_: i32, op: i32) -> i32 {
        if let Some(p) = self.table.runtime_permission_of_op(perms, op) {
            return self.uid_mode_from_permission_state(perms, uid_, p);
        }
        self.uid_modes
            .get(&uid_)
            .and_then(|m| m.get(&op))
            .copied()
            .unwrap_or_else(|| self.default_mode(op))
    }

    fn uid_mode_from_permission_state(
        &self,
        perms: &PermissionManager,
        uid_: i32,
        permission: &str,
    ) -> i32 {
        let app = uid::get_app_id(uid_);
        let user = uid::get_user_id(uid_);
        let fg = perms.raw_flags(app, user, permission);
        let bg_flags = match perms
            .get_permission(permission)
            .and_then(|p| p.info.background_permission.clone())
        {
            Some(bg) => perms.raw_flags(app, user, &bg),
            None => crate::protection::pf::RUNTIME_GRANTED,
        };
        let r = eval_mode_from_permission_flags(fg, bg_flags);
        if r != MODE_IGNORED {
            return r;
        }
        match crate::manager::fuller_permission(permission) {
            Some(f) => self.uid_mode_from_permission_state(perms, uid_, f),
            None => r,
        }
    }

    pub fn get_package_mode(&self, package: &str, op: i32, user: i32) -> i32 {
        self.package_modes
            .get(&(user, package.to_string()))
            .and_then(|m| m.get(&op))
            .copied()
            .unwrap_or_else(|| self.default_mode(op))
    }

    fn set_package_mode_raw(&mut self, package: &str, op: i32, mode: i32, user: i32) -> bool {
        let old = self.get_package_mode(package, op, user);
        if old == mode {
            return false;
        }
        let def = self.default_mode(op);
        let key = (user, package.to_string());
        let m = self.package_modes.entry(key.clone()).or_default();
        if mode == def {
            m.remove(&op);
            if m.is_empty() {
                self.package_modes.remove(&key);
            }
        } else {
            m.insert(op, mode);
        }
        self.dirty = true;
        true
    }

    fn set_uid_mode_raw(&mut self, uid_: i32, op: i32, mode: i32) -> bool {
        let old = self
            .uid_modes
            .get(&uid_)
            .and_then(|m| m.get(&op))
            .copied()
            .unwrap_or_else(|| self.default_mode(op));
        if old == mode {
            return false;
        }
        let def = self.default_mode(op);
        let m = self.uid_modes.entry(uid_).or_default();
        if mode == def {
            m.remove(&op);
            if m.is_empty() {
                self.uid_modes.remove(&uid_);
            }
        } else {
            m.insert(op, mode);
        }
        self.dirty = true;
        true
    }

    /// `AppOpsUidStateTrackerImpl.evalMode` (the `MODE_FOREGROUND` resolution).
    pub fn eval_mode(&self, uid_: i32, op: i32, mode: i32) -> i32 {
        if mode != MODE_FOREGROUND {
            return mode;
        }
        let st = self.host.uid_state(uid_);
        if st.app_widget_visible || st.pending_top || st.temp_allowlisted_for_fgs_while_in_use {
            return MODE_ALLOWED;
        }
        let cap = match op {
            OP_FINE_LOCATION
            | OP_COARSE_LOCATION
            | OP_MONITOR_LOCATION
            | OP_MONITOR_HIGH_POWER_LOCATION => PROCESS_CAPABILITY_FOREGROUND_LOCATION,
            OP_CAMERA => PROCESS_CAPABILITY_FOREGROUND_CAMERA,
            OP_RECORD_AUDIO | OP_RECEIVE_EXPLICIT_USER_INTERACTION_AUDIO => {
                PROCESS_CAPABILITY_FOREGROUND_MICROPHONE
            }
            OP_CONTROL_AUDIO => PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL,
            _ => 0,
        };
        if cap != 0 {
            return if st.capability & cap == 0 {
                MODE_IGNORED
            } else {
                MODE_ALLOWED
            };
        }
        if st.uid_state > UID_STATE_MAX_LAST_NON_RESTRICTED {
            MODE_IGNORED
        } else {
            MODE_ALLOWED
        }
    }

    /// `AppOpsUidStateTracker.isUidInForeground`.
    pub fn is_uid_in_foreground(&self, uid_: i32) -> bool {
        self.eval_mode(uid_, OP_NONE, MODE_FOREGROUND) == MODE_ALLOWED
    }

    fn uid_state_of(&self, uid_: i32) -> i32 {
        self.host.uid_state(uid_).uid_state
    }

    fn is_op_allowed_for_uid(uid_: i32) -> bool {
        let a = uid::get_app_id(uid_);
        a == uid::ROOT_UID || a == uid::SYSTEM_UID
    }

    // ===================================================================================================
    // validation (verifyIncomingOp / isIncomingPackageValid / verifyAndGetBypass)
    // ===================================================================================================

    fn verify_incoming_op(&self, op: i32) -> Result<(), AppOpsError> {
        if self.table.is_valid_op(op) {
            Ok(())
        } else {
            Err(AppOpsError::IllegalArgument(format!("Bad operation #{op}")))
        }
    }

    fn is_special_package(calling_uid: i32, package: Option<&str>) -> bool {
        let resolved = OpTable::resolve_package_name(calling_uid, package);
        calling_uid == uid::SYSTEM_UID
            || OpTable::resolve_non_app_uid(resolved.as_deref()) != uid::INVALID_UID
    }

    fn is_incoming_package_valid(
        perms: &PermissionManager,
        calling_uid: i32,
        package: Option<&str>,
    ) -> bool {
        match package {
            None => true,
            Some(p) => {
                Self::is_special_package(calling_uid, Some(p)) || perms.package_state(p).is_some()
            }
        }
    }

    /// `validateOpRequest`: returns the resolved package name or `None` (-> `MODE_IGNORED`).
    fn validate_op_request(
        &self,
        perms: &PermissionManager,
        caller_uid: i32,
        op: i32,
        uid_: i32,
        package: Option<&str>,
    ) -> Result<Option<String>, AppOpsError> {
        self.verify_incoming_op(op)?;
        if !Self::is_incoming_package_valid(perms, caller_uid, package) {
            return Ok(None);
        }
        Ok(OpTable::resolve_package_name(uid_, package))
    }

    fn verify_and_get_bypass(
        &self,
        perms: &PermissionManager,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        proxy_package: Option<&str>,
    ) -> Result<Pvr, AppOpsError> {
        if uid_ == uid::ROOT_UID {
            return Ok(Pvr {
                bypass: None,
                attribution_tag_valid: true,
            });
        }
        if let Some(po) = self.uid_states.get(&uid_).and_then(|m| m.get(package)) {
            if tag.is_none_or(|t| po.known_tags.contains(t)) && po.bypass.is_some() {
                return Ok(Pvr {
                    bypass: po.bypass,
                    attribution_tag_valid: tag.is_some_and(|t| po.valid_tags.contains(t)),
                });
            }
        }
        let non_app = if package == "com.android.shell" {
            uid::SHELL_UID
        } else {
            OpTable::resolve_non_app_uid(Some(package))
        };
        if non_app != uid::INVALID_UID {
            if non_app != uid::get_app_id(uid_) {
                return Err(AppOpsError::Security(format!(
                    "Specified package \"{package}\" under uid {} but it is really {non_app}",
                    uid::get_app_id(uid_)
                )));
            }
            return Ok(Pvr {
                bypass: Some(RestrictionBypass::UNRESTRICTED),
                attribution_tag_valid: true,
            });
        }
        let mut bypass = None;
        let mut tag_valid = false;
        let mut pkg_uid = uid::INVALID_UID;
        if let Some(ps) = perms.package_state(package) {
            tag_valid = tag.is_none_or(|t| ps.attribution_tags.contains(t));
            pkg_uid = uid::get_uid(uid::get_user_id(uid_), ps.app_id);
            bypass = Some(RestrictionBypass {
                is_system_uid: ps.app_id == uid::SYSTEM_UID,
                is_privileged: ps.is_privileged,
                // `mContext.checkPermission(EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS, -1, packageState.getAppId())`:
                // the *app id* is passed as a uid, i.e. user 0's state is consulted (as in Android)
                is_record_audio_restriction_except: perms.check_component_permission(
                    Some("android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS"),
                    uid::INVALID_PID,
                    ps.app_id,
                ) == crate::manager::PERMISSION_GRANTED,
            });
            if !tag_valid {
                tag_valid = proxy_package
                    .and_then(|pp| perms.package_state(pp))
                    .is_some_and(|pp| tag.is_none_or(|t| pp.attribution_tags.contains(t)));
            }
        }
        if pkg_uid != uid_ {
            return Err(AppOpsError::Security(format!(
                "Specified package \"{package}\" under uid {uid_} does not match"
            )));
        }
        Ok(Pvr {
            bypass,
            attribution_tag_valid: tag_valid,
        })
    }

    // ===================================================================================================
    // restrictions
    // ===================================================================================================

    fn is_op_restricted_due_to_suspend(&self, code: i32, package: &str, uid_: i32) -> bool {
        OPS_RESTRICTED_ON_SUSPEND.contains(&code)
            && self
                .host
                .is_package_suspended(package, uid::get_user_id(uid_))
    }

    fn is_op_restricted(
        &self,
        uid_: i32,
        code: i32,
        package: &str,
        tag: Option<&str>,
        app_bypass: Option<RestrictionBypass>,
        is_check_op: bool,
    ) -> bool {
        if self
            .user_restrictions
            .values()
            .any(|r| r.global.contains(&code))
        {
            return true;
        }
        let user = uid::get_user_id(uid_);
        for r in self.user_restrictions.values() {
            let restricted = r.per_user.get(&user).is_some_and(|s| s.contains(&code));
            if !restricted {
                continue;
            }
            let excluded = match r.excluded.get(&user) {
                None => false,
                Some(ex) => {
                    if is_check_op {
                        ex.contains_package(package)
                    } else {
                        ex.contains(package, tag)
                    }
                }
            };
            if excluded {
                continue;
            }
            if let Some(ob) = self.table.op_allow_system_bypass_restriction(code) {
                if let Some(ab) = app_bypass {
                    if (ob.is_system_uid && ab.is_system_uid)
                        || (ob.is_privileged && ab.is_privileged)
                        || (ob.is_record_audio_restriction_except
                            && ab.is_record_audio_restriction_except)
                    {
                        return false;
                    }
                }
            }
            return true;
        }
        false
    }

    /// `setUserRestriction(code, restricted, token, userHandle, excludedPackageTags)` without the permission
    /// check (the facade enforces `MANAGE_APP_OPS_RESTRICTIONS`).
    pub fn set_user_restriction(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        restricted: bool,
        token: ClientId,
        user_handle: i32,
        excluded: Option<PackageTagsList>,
    ) -> Result<(), AppOpsError> {
        self.verify_incoming_op(code)?;
        self.set_user_restriction_no_check(perms, code, restricted, token, user_handle, excluded);
        Ok(())
    }

    fn set_user_restriction_no_check(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        restricted: bool,
        token: ClientId,
        user_handle: i32,
        excluded: Option<PackageTagsList>,
    ) {
        let users: Vec<i32> = if user_handle == uid::USER_ALL {
            perms.users()
        } else {
            vec![user_handle]
        };
        let entry = self.user_restrictions.entry(token).or_default();
        let mut changed = false;
        for u in users {
            if restricted {
                changed |= entry.per_user.entry(u).or_default().insert(code);
            } else if let Some(s) = entry.per_user.get_mut(&u) {
                changed |= s.remove(&code);
                if s.is_empty() {
                    entry.per_user.remove(&u);
                }
            }
            // putUserRestrictionExclusions
            match &excluded {
                Some(ex) => {
                    if entry.excluded.get(&u) != Some(ex) {
                        entry.excluded.insert(u, ex.clone());
                        changed = true;
                    }
                }
                None => {
                    if entry.excluded.remove(&u).is_some() {
                        changed = true;
                    }
                }
            }
        }
        if entry.per_user.is_empty() && entry.global.is_empty() {
            self.user_restrictions.remove(&token);
        }
        if changed {
            self.notify_watchers_on_default_device(code, UID_ANY);
            self.update_started_op_mode_for_user(perms, code, restricted, user_handle);
        }
    }

    /// `setUserRestrictions(Bundle, token, userHandle)`: replace the whole restriction set of a token: for every
    /// op that has a user restriction string, set/clear it according to `restrictions`.
    pub fn set_user_restrictions(
        &mut self,
        perms: &PermissionManager,
        restrictions: &BTreeSet<String>,
        token: ClientId,
        user_handle: i32,
    ) {
        for op in 0..NUM_OP as i32 {
            if let Some(r) = self.table.op_to_restriction(op) {
                self.set_user_restriction_no_check(
                    perms,
                    op,
                    restrictions.contains(r),
                    token,
                    user_handle,
                    None,
                );
            }
        }
    }

    /// `setGlobalRestriction` (used by `AppOpsManagerInternal.setGlobalRestriction`).
    pub fn set_global_restriction(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        restricted: bool,
        token: ClientId,
    ) {
        let e = self.user_restrictions.entry(token).or_default();
        let changed = if restricted {
            e.global.insert(code)
        } else {
            e.global.remove(&code)
        };
        if e.per_user.is_empty() && e.global.is_empty() {
            self.user_restrictions.remove(&token);
        }
        if changed {
            self.notify_watchers_on_default_device(code, UID_ANY);
            self.update_started_op_mode_for_user(perms, code, restricted, uid::USER_ALL);
        }
    }

    /// A restriction client died (`ClientUserRestrictionState.binderDied`).
    pub fn client_died(&mut self, perms: &PermissionManager, token: ClientId) {
        if let Some(r) = self.user_restrictions.remove(&token) {
            let mut ops: BTreeSet<i32> = r.global.clone();
            for s in r.per_user.values() {
                ops.extend(s.iter().copied());
            }
            for op in ops {
                self.notify_watchers_on_default_device(op, UID_ANY);
                self.update_started_op_mode_for_user(perms, op, false, uid::USER_ALL);
            }
        }
        // running ops of the dead client are finished
        self.finish_ops_of_client(token);
    }

    /// `removeUser(userHandle)`: drop the user's restrictions.
    pub fn remove_user(&mut self, user_handle: i32) {
        for r in self.user_restrictions.values_mut() {
            r.per_user.remove(&user_handle);
            r.excluded.remove(&user_handle);
        }
        self.user_restrictions
            .retain(|_, r| !(r.per_user.is_empty() && r.global.is_empty()));
    }

    // ===================================================================================================
    // check / note / start / finish
    // ===================================================================================================

    /// `checkOperation(code, uid, packageName)` (+ `raw` for `checkOperationRaw`: no foreground resolution).
    pub fn check_operation(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        uid_: i32,
        package: Option<&str>,
        attribution_tag: Option<&str>,
        raw: bool,
    ) -> Result<i32, AppOpsError> {
        let Some(resolved) = self.validate_op_request(perms, caller.uid, code, uid_, package)?
        else {
            return Ok(MODE_IGNORED);
        };
        Ok(self.get_app_op_mode(perms, code, uid_, &resolved, attribution_tag, raw, true))
    }

    fn get_app_op_mode(
        &self,
        perms: &PermissionManager,
        code: i32,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        raw: bool,
        is_check_op: bool,
    ) -> i32 {
        let Ok(pvr) = self.verify_and_get_bypass(perms, uid_, package, tag, None) else {
            return MODE_IGNORED;
        };
        if self.is_op_restricted_due_to_suspend(code, package, uid_) {
            return MODE_IGNORED;
        }
        if self.is_op_restricted(uid_, code, package, tag, pvr.bypass, is_check_op) {
            return MODE_IGNORED;
        }
        if Self::is_op_allowed_for_uid(uid_) {
            return MODE_ALLOWED;
        }
        let switch = self.table.op_to_switch(code);
        let raw_uid_mode = self.get_uid_mode(perms, uid_, switch);
        if raw_uid_mode != self.default_mode(switch) {
            return if raw {
                raw_uid_mode
            } else {
                self.eval_mode(uid_, switch, raw_uid_mode)
            };
        }
        let raw_pkg = self.get_package_mode(package, switch, uid::get_user_id(uid_));
        if raw {
            raw_pkg
        } else {
            self.eval_mode(uid_, switch, raw_pkg)
        }
    }

    /// `checkPackage(uid, packageName)`: `MODE_ALLOWED` when the package belongs to the uid.
    pub fn check_package(&self, perms: &PermissionManager, uid_: i32, package: &str) -> i32 {
        match self.verify_and_get_bypass(perms, uid_, package, None, None) {
            Ok(_) => {
                if OpTable::resolve_non_app_uid(Some(package)) == uid_
                    || perms.package_state(package).is_some()
                {
                    MODE_ALLOWED
                } else {
                    MODE_ERRORED
                }
            }
            Err(_) => MODE_ERRORED,
        }
    }

    fn ensure_ops(
        &mut self,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        tag_valid: bool,
        bypass: Option<RestrictionBypass>,
    ) {
        let po = self
            .uid_states
            .entry(uid_)
            .or_default()
            .entry(package.to_string())
            .or_default();
        if bypass.is_some() {
            po.bypass = bypass;
        }
        if let Some(t) = tag {
            po.known_tags.insert(t.to_string());
            if tag_valid {
                po.valid_tags.insert(t.to_string());
            } else {
                po.valid_tags.remove(t);
            }
        }
    }

    fn op_rec(&mut self, uid_: i32, package: &str, code: i32) -> &mut OpRec {
        self.dirty = true;
        self.uid_states
            .entry(uid_)
            .or_default()
            .entry(package.to_string())
            .or_default()
            .ops
            .entry(code)
            .or_default()
    }
    fn attributed(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
    ) -> &mut AttributedOp {
        self.op_rec(uid_, package, code)
            .tags
            .entry(tag.map(str::to_string))
            .or_default()
    }

    /// `noteOperation(code, uid, packageName, attributionTag, shouldCollectAsyncNotedOp, message,
    /// shouldCollectMessage)`; `notedCount` > 1 for batched notes.
    #[allow(clippy::too_many_arguments)]
    pub fn note_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        uid_: i32,
        package: Option<&str>,
        attribution_tag: Option<&str>,
        should_collect_async: bool,
        message: Option<&str>,
        noted_count: u32,
    ) -> Result<SyncNotedAppOp, AppOpsError> {
        self.verify_incoming_op(code)?;
        let Some(resolved) = self.validate_op_request(perms, caller.uid, code, uid_, package)?
        else {
            return Ok(SyncNotedAppOp {
                op_mode: MODE_IGNORED,
                op: code,
                attribution_tag: attribution_tag.map(str::to_string),
                package_name: package.unwrap_or("").to_string(),
            });
        };
        Ok(self.note_operation_unchecked(
            perms,
            code,
            uid_,
            &resolved,
            attribution_tag,
            uid::INVALID_UID,
            None,
            None,
            OP_FLAG_SELF,
            should_collect_async,
            message,
            noted_count,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn note_operation_unchecked(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        uid_: i32,
        package: &str,
        attribution_tag: Option<&str>,
        proxy_uid: i32,
        proxy_package: Option<&str>,
        proxy_tag: Option<&str>,
        flags: i32,
        should_collect_async: bool,
        message: Option<&str>,
        noted_count: u32,
    ) -> SyncNotedAppOp {
        let mut tag = attribution_tag.map(str::to_string);
        let pvr = match self.verify_and_get_bypass(
            perms,
            uid_,
            package,
            attribution_tag,
            proxy_package,
        ) {
            Ok(p) => {
                if !p.attribution_tag_valid {
                    tag = None;
                }
                p
            }
            Err(e) => {
                self.log.push(format!("noteOperation: {e}"));
                return SyncNotedAppOp {
                    op_mode: MODE_ERRORED,
                    op: code,
                    attribution_tag: tag,
                    package_name: package.into(),
                };
            }
        };
        // a proxy tag that isn't declared anywhere is dropped
        let proxy_tag = proxy_tag
            .filter(|t| self.is_attribution_tag_defined(perms, package, proxy_package, t))
            .map(str::to_string);
        self.ensure_ops(
            uid_,
            package,
            tag.as_deref(),
            pvr.attribution_tag_valid,
            pvr.bypass,
        );
        self.attributed(uid_, package, code, tag.as_deref());
        let switch = self.table.op_to_switch(code);
        let uid_state = self.uid_state_of(uid_);
        let result = |mode: i32| SyncNotedAppOp {
            op_mode: mode,
            op: code,
            attribution_tag: tag.clone(),
            package_name: package.to_string(),
        };
        if self.is_op_restricted(uid_, code, package, tag.as_deref(), pvr.bypass, false) {
            self.rejected(uid_, package, code, tag.as_deref(), uid_state, flags);
            self.schedule_op_noted(code, uid_, package, tag.as_deref(), flags, MODE_IGNORED);
            return result(MODE_IGNORED);
        }
        if Self::is_op_allowed_for_uid(uid_) {
            // root/system: always allowed
        } else if self.get_uid_mode(perms, uid_, switch) != self.default_mode(switch) {
            let uid_mode = self.eval_mode(uid_, code, self.get_uid_mode(perms, uid_, switch));
            if uid_mode != MODE_ALLOWED {
                self.rejected(uid_, package, code, tag.as_deref(), uid_state, flags);
                self.schedule_op_noted(code, uid_, package, tag.as_deref(), flags, uid_mode);
                return result(uid_mode);
            }
        } else {
            if switch != code {
                self.op_rec(uid_, package, switch); // getOpLocked(ops, switchCode, uid, edit=true)
            }
            let raw_pkg = self.get_package_mode(package, switch, uid::get_user_id(uid_));
            let mode = self.eval_mode(uid_, switch, raw_pkg);
            if mode != MODE_ALLOWED {
                self.rejected(uid_, package, code, tag.as_deref(), uid_state, flags);
                self.schedule_op_noted(code, uid_, package, tag.as_deref(), flags, mode);
                return result(mode);
            }
        }
        self.schedule_op_noted(code, uid_, package, tag.as_deref(), flags, MODE_ALLOWED);
        let proxy = (proxy_uid != uid::INVALID_UID).then(|| OpEventProxyInfo {
            uid: proxy_uid,
            package_name: proxy_package.map(str::to_string),
            attribution_tag: proxy_tag,
        });
        let now = self.host.now_ms();
        let ao = self.attributed(uid_, package, code, tag.as_deref());
        ao.access.insert(
            (uid_state, flags),
            NoteOpEvent {
                time: now,
                duration: -1,
                proxy,
            },
        );
        let _ = noted_count;
        if should_collect_async {
            self.collect_async_noted_op(
                uid_,
                package,
                code,
                tag.as_deref(),
                flags,
                message.unwrap_or(""),
                noted_count,
            );
        }
        result(MODE_ALLOWED)
    }

    fn rejected(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
        uid_state: i32,
        flags: i32,
    ) {
        let now = self.host.now_ms();
        let ao = self.attributed(uid_, package, code, tag);
        ao.reject.insert(
            (uid_state, flags),
            NoteOpEvent {
                time: now,
                duration: -1,
                proxy: None,
            },
        );
    }

    fn is_attribution_tag_defined(
        &self,
        perms: &PermissionManager,
        package: &str,
        proxy_package: Option<&str>,
        tag: &str,
    ) -> bool {
        if let Some(pp) = proxy_package.and_then(|p| perms.package_state(p)) {
            if pp.attribution_tags.contains(tag) {
                return true;
            }
        }
        perms
            .package_state(package)
            .is_some_and(|p| p.attribution_tags.contains(tag))
    }

    /// `noteProxyOperation`: `source` is the proxy; `source.next` the proxied app.
    #[allow(clippy::too_many_arguments)]
    pub fn note_proxy_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        source: &AttributionSource,
        should_collect_async: bool,
        message: Option<&str>,
        skip_proxy_operation: bool,
    ) -> Result<SyncNotedAppOp, AppOpsError> {
        let proxy_uid = source.uid;
        let proxy_pkg = source.package_name.clone();
        let proxied = source
            .next
            .as_deref()
            .ok_or_else(|| AppOpsError::IllegalArgument("no proxied attribution source".into()))?;
        let (proxied_uid, proxied_pkg, proxied_tag) = (
            proxied.uid,
            proxied.package_name.clone(),
            proxied.attribution_tag.clone(),
        );
        self.verify_incoming_proxy_uid(perms, caller, source)?;
        self.verify_incoming_op(code)?;
        let mk = |mode: i32| SyncNotedAppOp {
            op_mode: mode,
            op: code,
            attribution_tag: proxied_tag.clone(),
            package_name: proxied_pkg.clone().unwrap_or_default(),
        };
        if !Self::is_incoming_package_valid(perms, caller.uid, proxied_pkg.as_deref())
            || !Self::is_incoming_package_valid(perms, caller.uid, proxy_pkg.as_deref())
        {
            return Ok(mk(MODE_ERRORED));
        }
        let skip =
            skip_proxy_operation && self.is_caller_and_attribution_trusted(perms, caller, source);
        let Some(resolved_proxy) = OpTable::resolve_package_name(proxy_uid, proxy_pkg.as_deref())
        else {
            return Ok(mk(MODE_IGNORED));
        };
        let is_self_blame = caller.uid == proxied_uid;
        let is_proxy_trusted = perms.check_component_permission(
            Some("android.permission.UPDATE_APP_OPS_STATS"),
            uid::INVALID_PID,
            proxy_uid,
        ) == crate::manager::PERMISSION_GRANTED
            || is_self_blame;
        if !skip {
            let proxy_flags = if is_proxy_trusted {
                OP_FLAG_TRUSTED_PROXY
            } else {
                OP_FLAG_UNTRUSTED_PROXY
            };
            let r = self.note_operation_unchecked(
                perms,
                code,
                proxy_uid,
                &resolved_proxy,
                source.attribution_tag.as_deref(),
                uid::INVALID_UID,
                None,
                None,
                proxy_flags,
                !is_proxy_trusted,
                Some(&format!("proxy {}", message.unwrap_or(""))),
                1,
            );
            if r.op_mode != MODE_ALLOWED {
                return Ok(mk(r.op_mode));
            }
        }
        let Some(resolved_proxied) =
            OpTable::resolve_package_name(proxied_uid, proxied_pkg.as_deref())
        else {
            return Ok(mk(MODE_IGNORED));
        };
        let proxied_flags = if is_proxy_trusted {
            OP_FLAG_TRUSTED_PROXIED
        } else {
            OP_FLAG_UNTRUSTED_PROXIED
        };
        Ok(self.note_operation_unchecked(
            perms,
            code,
            proxied_uid,
            &resolved_proxied,
            proxied_tag.as_deref(),
            proxy_uid,
            Some(&resolved_proxy),
            source.attribution_tag.as_deref(),
            proxied_flags,
            should_collect_async,
            message,
            1,
        ))
    }

    fn verify_incoming_proxy_uid(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        s: &AttributionSource,
    ) -> Result<(), AppOpsError> {
        if s.uid == caller.uid || caller.pid == self.cfg.my_pid || s.is_trusted(perms) {
            return Ok(());
        }
        self.enforce_permission(perms, caller, "android.permission.UPDATE_APP_OPS_STATS")
    }

    fn enforce_permission(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        p: &str,
    ) -> Result<(), AppOpsError> {
        if perms.check_component_permission(Some(p), caller.pid, caller.uid)
            == crate::manager::PERMISSION_GRANTED
        {
            Ok(())
        } else {
            Err(AppOpsError::Security(format!(
                "Neither user {} nor current process has {p}",
                caller.uid
            )))
        }
    }

    fn is_caller_and_attribution_trusted(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        s: &AttributionSource,
    ) -> bool {
        if s.uid != caller.uid
            && s.is_trusted(perms)
            && s.next.as_ref().is_none_or(|n| n.is_trusted(perms))
        {
            return true;
        }
        perms.check_component_permission(
            Some("android.permission.UPDATE_APP_OPS_STATS"),
            caller.pid,
            caller.uid,
        ) == crate::manager::PERMISSION_GRANTED
    }

    /// `startOperation(clientId, code, uid, packageName, attributionTag, startIfModeDefault, ...)`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        client: ClientId,
        code: i32,
        uid_: i32,
        package: Option<&str>,
        attribution_tag: Option<&str>,
        start_if_mode_default: bool,
        should_collect_async: bool,
        message: Option<&str>,
        attribution_flags: i32,
        attribution_chain_id: i32,
    ) -> Result<SyncNotedAppOp, AppOpsError> {
        self.verify_incoming_op(code)?;
        let Some(resolved) = self.validate_op_request(perms, caller.uid, code, uid_, package)?
        else {
            return Ok(SyncNotedAppOp {
                op_mode: MODE_IGNORED,
                op: code,
                attribution_tag: attribution_tag.map(str::to_string),
                package_name: package.unwrap_or("").to_string(),
            });
        };
        // sandboxed audio/camera ops also require the base op
        let base = match code {
            OP_RECORD_AUDIO_HOTWORD
            | OP_RECEIVE_AMBIENT_TRIGGER_AUDIO
            | OP_RECORD_AUDIO_SANDBOXED => Some(OP_RECORD_AUDIO),
            OP_CAMERA_SANDBOXED => Some(OP_CAMERA),
            _ => None,
        };
        if let Some(b) = base {
            let r = self.check_operation(perms, caller, b, uid_, package, None, false)?;
            if r != MODE_ALLOWED {
                return Ok(SyncNotedAppOp {
                    op_mode: r,
                    op: code,
                    attribution_tag: attribution_tag.map(str::to_string),
                    package_name: package.unwrap_or("").to_string(),
                });
            }
        }
        Ok(self.start_operation_unchecked(
            perms,
            client,
            code,
            uid_,
            &resolved,
            attribution_tag,
            uid::INVALID_UID,
            None,
            None,
            OP_FLAG_SELF,
            start_if_mode_default,
            should_collect_async,
            message,
            attribution_flags,
            attribution_chain_id,
        ))
    }

    fn should_start_for_mode(mode: i32, start_if_mode_default: bool) -> bool {
        mode == MODE_ALLOWED || (mode == MODE_DEFAULT && start_if_mode_default)
    }

    /// The mode checks shared by start and its dry run; returns `Err(mode)` when the start is refused.
    #[allow(clippy::too_many_arguments)]
    fn start_mode_check(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        uid_: i32,
        package: &str,
        start_if_mode_default: bool,
        create_switch_op: bool,
    ) -> Result<(), i32> {
        let switch = self.table.op_to_switch(code);
        if Self::is_op_allowed_for_uid(uid_) {
            return Ok(());
        }
        let raw_uid = self.get_uid_mode(perms, uid_, switch);
        if raw_uid != self.default_mode(switch) {
            let m = self.eval_mode(uid_, code, raw_uid);
            if !Self::should_start_for_mode(m, start_if_mode_default) {
                return Err(m);
            }
        } else {
            if create_switch_op && switch != code {
                self.op_rec(uid_, package, switch);
            }
            let raw_pkg = self.get_package_mode(package, switch, uid::get_user_id(uid_));
            let m = self.eval_mode(uid_, switch, raw_pkg);
            if m != MODE_ALLOWED && (!start_if_mode_default || m != MODE_DEFAULT) {
                return Err(m);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_operation_unchecked(
        &mut self,
        perms: &PermissionManager,
        client: ClientId,
        code: i32,
        uid_: i32,
        package: &str,
        attribution_tag: Option<&str>,
        proxy_uid: i32,
        proxy_package: Option<&str>,
        proxy_tag: Option<&str>,
        flags: i32,
        start_if_mode_default: bool,
        should_collect_async: bool,
        message: Option<&str>,
        attribution_flags: i32,
        chain_id: i32,
    ) -> SyncNotedAppOp {
        let mut tag = attribution_tag.map(str::to_string);
        let pvr = match self.verify_and_get_bypass(
            perms,
            uid_,
            package,
            attribution_tag,
            proxy_package,
        ) {
            Ok(p) => {
                if !p.attribution_tag_valid {
                    tag = None;
                }
                p
            }
            Err(e) => {
                self.log.push(format!("startOperation: {e}"));
                return SyncNotedAppOp {
                    op_mode: MODE_ERRORED,
                    op: code,
                    attribution_tag: tag,
                    package_name: package.into(),
                };
            }
        };
        let proxy_tag = proxy_tag
            .filter(|t| self.is_attribution_tag_defined(perms, package, proxy_package, t))
            .map(str::to_string);
        self.ensure_ops(
            uid_,
            package,
            tag.as_deref(),
            pvr.attribution_tag_valid,
            pvr.bypass,
        );
        self.attributed(uid_, package, code, tag.as_deref());
        let uid_state = self.uid_state_of(uid_);
        let is_restricted =
            self.is_op_restricted(uid_, code, package, tag.as_deref(), pvr.bypass, false);
        let res = |mode: i32, tag: &Option<String>| SyncNotedAppOp {
            op_mode: mode,
            op: code,
            attribution_tag: tag.clone(),
            package_name: package.to_string(),
        };
        if let Err(mode) =
            self.start_mode_check(perms, code, uid_, package, start_if_mode_default, true)
        {
            self.rejected(uid_, package, code, tag.as_deref(), uid_state, flags);
            self.schedule_op_started(
                code,
                uid_,
                package,
                tag.as_deref(),
                flags,
                mode,
                START_TYPE_FAILED,
                attribution_flags,
                chain_id,
            );
            return res(mode, &tag);
        }
        let proxy = (proxy_uid != uid::INVALID_UID).then(|| OpEventProxyInfo {
            uid: proxy_uid,
            package_name: proxy_package.map(str::to_string),
            attribution_tag: proxy_tag,
        });
        let mut start_type = START_TYPE_FAILED;
        if is_restricted {
            self.started_or_paused(
                uid_,
                package,
                code,
                tag.as_deref(),
                client,
                proxy,
                uid_state,
                flags,
                attribution_flags,
                chain_id,
                false,
                false,
            );
        } else {
            self.started_or_paused(
                uid_,
                package,
                code,
                tag.as_deref(),
                client,
                proxy,
                uid_state,
                flags,
                attribution_flags,
                chain_id,
                false,
                true,
            );
            start_type = START_TYPE_STARTED;
        }
        self.schedule_op_started(
            code,
            uid_,
            package,
            tag.as_deref(),
            flags,
            if is_restricted {
                MODE_IGNORED
            } else {
                MODE_ALLOWED
            },
            start_type,
            attribution_flags,
            chain_id,
        );
        if should_collect_async && !is_restricted {
            self.collect_async_noted_op(
                uid_,
                package,
                code,
                tag.as_deref(),
                OP_FLAG_SELF,
                message.unwrap_or(""),
                1,
            );
        }
        res(
            if is_restricted {
                MODE_IGNORED
            } else {
                MODE_ALLOWED
            },
            &tag,
        )
    }

    /// `startOperationDryRun`: the mode a start would give, without recording anything.
    #[allow(clippy::too_many_arguments)]
    fn start_operation_dry_run(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        uid_: i32,
        package: &str,
        attribution_tag: Option<&str>,
        proxy_package: Option<&str>,
        start_if_mode_default: bool,
    ) -> SyncNotedAppOp {
        let mut tag = attribution_tag.map(str::to_string);
        let pvr = match self.verify_and_get_bypass(
            perms,
            uid_,
            package,
            attribution_tag,
            proxy_package,
        ) {
            Ok(p) => {
                if !p.attribution_tag_valid {
                    tag = None;
                }
                p
            }
            Err(_) => {
                return SyncNotedAppOp {
                    op_mode: MODE_ERRORED,
                    op: code,
                    attribution_tag: tag,
                    package_name: package.into(),
                };
            }
        };
        let is_restricted =
            self.is_op_restricted(uid_, code, package, tag.as_deref(), pvr.bypass, false);
        let mode =
            match self.start_mode_check(perms, code, uid_, package, start_if_mode_default, false) {
                Err(m) => m,
                Ok(()) => {
                    if is_restricted {
                        MODE_IGNORED
                    } else {
                        MODE_ALLOWED
                    }
                }
            };
        SyncNotedAppOp {
            op_mode: mode,
            op: code,
            attribution_tag: tag,
            package_name: package.into(),
        }
    }

    /// `startProxyOperation`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_proxy_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        client: ClientId,
        code: i32,
        source: &AttributionSource,
        start_if_mode_default: bool,
        should_collect_async: bool,
        message: Option<&str>,
        skip_proxy_operation: bool,
        proxy_attribution_flags: i32,
        proxied_attribution_flags: i32,
        attribution_chain_id: i32,
    ) -> Result<SyncNotedAppOp, AppOpsError> {
        let proxy_uid = source.uid;
        let proxy_pkg = source.package_name.clone();
        let proxied = source
            .next
            .as_deref()
            .ok_or_else(|| AppOpsError::IllegalArgument("no proxied attribution source".into()))?;
        let (proxied_uid, proxied_pkg, proxied_tag) = (
            proxied.uid,
            proxied.package_name.clone(),
            proxied.attribution_tag.clone(),
        );
        self.verify_incoming_proxy_uid(perms, caller, source)?;
        self.verify_incoming_op(code)?;
        let mk = |mode: i32| SyncNotedAppOp {
            op_mode: mode,
            op: code,
            attribution_tag: proxied_tag.clone(),
            package_name: proxied_pkg.clone().unwrap_or_default(),
        };
        if !Self::is_incoming_package_valid(perms, caller.uid, proxy_pkg.as_deref())
            || !Self::is_incoming_package_valid(perms, caller.uid, proxied_pkg.as_deref())
        {
            return Ok(mk(MODE_ERRORED));
        }
        let is_caller_trusted = self.is_caller_and_attribution_trusted(perms, caller, source);
        let skip = is_caller_trusted && skip_proxy_operation;
        let Some(resolved_proxy) = OpTable::resolve_package_name(proxy_uid, proxy_pkg.as_deref())
        else {
            return Ok(mk(MODE_IGNORED));
        };
        let is_chain_trusted = is_caller_trusted
            && attribution_chain_id != ATTRIBUTION_CHAIN_ID_NONE
            && (proxy_attribution_flags & ATTRIBUTION_FLAG_TRUSTED != 0
                || proxied_attribution_flags & ATTRIBUTION_FLAG_TRUSTED != 0);
        let is_self_blame = caller.uid == proxied_uid;
        let is_proxy_trusted = perms.check_component_permission(
            Some("android.permission.UPDATE_APP_OPS_STATS"),
            uid::INVALID_PID,
            proxy_uid,
        ) == crate::manager::PERMISSION_GRANTED
            || is_self_blame
            || is_chain_trusted;
        let Some(resolved_proxied) =
            OpTable::resolve_package_name(proxied_uid, proxied_pkg.as_deref())
        else {
            return Ok(mk(MODE_IGNORED));
        };
        let proxied_flags = if is_proxy_trusted {
            OP_FLAG_TRUSTED_PROXIED
        } else {
            OP_FLAG_UNTRUSTED_PROXIED
        };
        if !skip {
            let test = self.start_operation_dry_run(
                perms,
                code,
                proxied_uid,
                &resolved_proxied,
                proxied_tag.as_deref(),
                Some(&resolved_proxy),
                start_if_mode_default,
            );
            if !Self::should_start_for_mode(test.op_mode, start_if_mode_default) {
                return Ok(test);
            }
            let proxy_flags = if is_proxy_trusted {
                OP_FLAG_TRUSTED_PROXY
            } else {
                OP_FLAG_UNTRUSTED_PROXY
            };
            let r = self.start_operation_unchecked(
                perms,
                client,
                code,
                proxy_uid,
                &resolved_proxy,
                source.attribution_tag.as_deref(),
                uid::INVALID_UID,
                None,
                None,
                proxy_flags,
                start_if_mode_default,
                !is_proxy_trusted,
                Some(&format!("proxy {}", message.unwrap_or(""))),
                proxy_attribution_flags,
                attribution_chain_id,
            );
            if !Self::should_start_for_mode(r.op_mode, start_if_mode_default) {
                return Ok(r);
            }
        }
        Ok(self.start_operation_unchecked(
            perms,
            client,
            code,
            proxied_uid,
            &resolved_proxied,
            proxied_tag.as_deref(),
            proxy_uid,
            Some(&resolved_proxy),
            source.attribution_tag.as_deref(),
            proxied_flags,
            start_if_mode_default,
            should_collect_async,
            message,
            proxied_attribution_flags,
            attribution_chain_id,
        ))
    }

    /// `finishOperation(clientId, code, uid, packageName, attributionTag)`.
    pub fn finish_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        client: ClientId,
        code: i32,
        uid_: i32,
        package: Option<&str>,
        attribution_tag: Option<&str>,
    ) -> Result<(), AppOpsError> {
        self.verify_incoming_op(code)?;
        if !Self::is_incoming_package_valid(perms, caller.uid, package) {
            return Ok(());
        }
        let Some(resolved) = OpTable::resolve_package_name(uid_, package) else {
            return Ok(());
        };
        self.finish_operation_unchecked(perms, client, code, uid_, &resolved, attribution_tag);
        Ok(())
    }

    fn finish_operation_unchecked(
        &mut self,
        perms: &PermissionManager,
        client: ClientId,
        code: i32,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
    ) {
        let pvr = match self.verify_and_get_bypass(perms, uid_, package, tag, None) {
            Ok(p) => p,
            Err(e) => {
                self.log.push(format!("finishOperation: {e}"));
                return;
            }
        };
        let tag = if pvr.attribution_tag_valid { tag } else { None };
        self.ensure_ops(uid_, package, tag, pvr.attribution_tag_valid, pvr.bypass);
        let has = self
            .uid_states
            .get(&uid_)
            .and_then(|m| m.get(package))
            .and_then(|p| p.ops.get(&code))
            .and_then(|o| o.tags.get(&tag.map(str::to_string)))
            .is_some_and(|a| a.is_running() || a.is_paused());
        if !has {
            self.log.push(format!(
                "Operation not found: uid={uid_} pkg={package} op={code}"
            ));
            return;
        }
        self.finish_or_pause(uid_, package, code, tag, client, false, false);
    }

    /// `finishProxyOperation`.
    pub fn finish_proxy_operation(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        client: ClientId,
        code: i32,
        source: &AttributionSource,
        skip_proxy_operation: bool,
    ) -> Result<(), AppOpsError> {
        self.verify_incoming_proxy_uid(perms, caller, source)?;
        self.verify_incoming_op(code)?;
        let proxy_uid = source.uid;
        let proxy_pkg = source.package_name.clone();
        let Some(proxied) = source.next.as_deref() else {
            return Ok(());
        };
        let skip =
            skip_proxy_operation && self.is_caller_and_attribution_trusted(perms, caller, source);
        if !Self::is_incoming_package_valid(perms, caller.uid, proxy_pkg.as_deref())
            || !Self::is_incoming_package_valid(perms, caller.uid, proxied.package_name.as_deref())
        {
            return Ok(());
        }
        let Some(rp) = OpTable::resolve_package_name(proxy_uid, proxy_pkg.as_deref()) else {
            return Ok(());
        };
        if !skip {
            self.finish_operation_unchecked(
                perms,
                client,
                code,
                proxy_uid,
                &rp,
                source.attribution_tag.as_deref(),
            );
        }
        let Some(rpd) = OpTable::resolve_package_name(proxied.uid, proxied.package_name.as_deref())
        else {
            return Ok(());
        };
        self.finish_operation_unchecked(
            perms,
            client,
            code,
            proxied.uid,
            &rpd,
            proxied.attribution_tag.as_deref(),
        );
        Ok(())
    }

    // ---- AttributedOp state machine --------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn started_or_paused(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
        client: ClientId,
        proxy: Option<OpEventProxyInfo>,
        uid_state: i32,
        flags: i32,
        attribution_flags: i32,
        chain_id: i32,
        triggered_by_uid_state_change: bool,
        is_started: bool,
    ) {
        let parent_running = self.op_rec(uid_, package, code).is_running();
        if !triggered_by_uid_state_change && !parent_running && is_started {
            self.schedule_op_active_changed(
                code,
                uid_,
                package,
                tag,
                true,
                attribution_flags,
                chain_id,
            );
        }
        let now = self.host.now_ms();
        let elapsed = self.host.elapsed_ms();
        let ao = self.attributed(uid_, package, code, tag);
        let events = if is_started {
            &mut ao.in_progress
        } else {
            &mut ao.paused
        };
        let mut state_changed_to = None;
        match events.get_mut(&client) {
            None => {
                events.insert(
                    client,
                    InProgress {
                        start_time: now,
                        start_elapsed: elapsed,
                        virtual_device_id: 0,
                        proxy,
                        uid_state,
                        flags,
                        attribution_flags,
                        chain_id,
                        num_unfinished_starts: 0,
                    },
                );
            }
            Some(e) => {
                if e.uid_state != uid_state {
                    state_changed_to = Some(uid_state);
                }
            }
        }
        if let Some(st) = state_changed_to {
            self.attributed_on_uid_state_changed(uid_, package, code, tag, st);
        }
        let ao = self.attributed(uid_, package, code, tag);
        let events = if is_started {
            &mut ao.in_progress
        } else {
            &mut ao.paused
        };
        if let Some(e) = events.get_mut(&client) {
            e.num_unfinished_starts += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_or_pause(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
        client: ClientId,
        triggered_by_uid_state_change: bool,
        is_pausing: bool,
    ) {
        let elapsed = self.host.elapsed_ms();
        let ao = self.attributed(uid_, package, code, tag);
        if !ao.in_progress.contains_key(&client) {
            // finishPossiblyPaused
            if is_pausing {
                return;
            }
            if let Some(e) = ao.paused.get_mut(&client) {
                e.num_unfinished_starts -= 1;
                if e.num_unfinished_starts == 0 {
                    ao.paused.remove(&client);
                }
            }
            return;
        }
        let e = ao.in_progress.get_mut(&client).unwrap();
        if !is_pausing {
            e.num_unfinished_starts -= 1;
        }
        if e.num_unfinished_starts == 0 || is_pausing {
            let ev = e.clone();
            let finished = NoteOpEvent {
                time: ev.start_time,
                duration: elapsed.saturating_sub(ev.start_elapsed) as i64,
                proxy: ev.proxy.clone(),
            };
            ao.access.insert((ev.uid_state, ev.flags), finished);
            if !is_pausing {
                ao.in_progress.remove(&client);
                let attributed_idle = !ao.is_running();
                if attributed_idle
                    && !triggered_by_uid_state_change
                    && !self.op_rec(uid_, package, code).is_running()
                {
                    self.schedule_op_active_changed(
                        code,
                        uid_,
                        package,
                        tag,
                        false,
                        ev.attribution_flags,
                        ev.chain_id,
                    );
                }
            }
        }
    }

    fn attributed_on_uid_state_changed(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
        new_state: i32,
    ) {
        let ao = self.attributed(uid_, package, code, tag);
        if !ao.is_paused() && !ao.is_running() {
            return;
        }
        let running = ao.is_running();
        let clients: Vec<ClientId> = if running {
            ao.in_progress.keys().copied().collect()
        } else {
            ao.paused.keys().copied().collect()
        };
        for c in clients {
            let ao = self.attributed(uid_, package, code, tag);
            let evs = if running {
                &mut ao.in_progress
            } else {
                &mut ao.paused
            };
            let Some(ev) = evs.get_mut(&c) else { continue };
            if ev.uid_state == new_state {
                continue;
            }
            let previous = ev.num_unfinished_starts;
            ev.num_unfinished_starts = 1;
            let snap = ev.clone();
            // finish the old-state event (records its duration) and restart in the new state
            self.finish_or_pause(uid_, package, code, tag, c, true, false);
            self.started_or_paused(
                uid_,
                package,
                code,
                tag,
                c,
                snap.proxy.clone(),
                new_state,
                snap.flags,
                snap.attribution_flags,
                snap.chain_id,
                true,
                running,
            );
            let ao = self.attributed(uid_, package, code, tag);
            let evs = if running {
                &mut ao.in_progress
            } else {
                &mut ao.paused
            };
            if let Some(e) = evs.get_mut(&c) {
                e.num_unfinished_starts += previous.saturating_sub(1);
            }
        }
    }

    fn pause_attributed(&mut self, uid_: i32, package: &str, code: i32, tag: Option<&str>) {
        let ao = self.attributed(uid_, package, code, tag);
        if !ao.is_running() {
            return;
        }
        let evs: Vec<(ClientId, InProgress)> = ao
            .in_progress
            .iter()
            .map(|(c, e)| (*c, e.clone()))
            .collect();
        let elapsed = self.host.elapsed_ms();
        for (c, e) in &evs {
            let ao = self.attributed(uid_, package, code, tag);
            ao.paused.insert(*c, e.clone());
            ao.access.insert(
                (e.uid_state, e.flags),
                NoteOpEvent {
                    time: e.start_time,
                    duration: elapsed.saturating_sub(e.start_elapsed) as i64,
                    proxy: e.proxy.clone(),
                },
            );
        }
        let ao = self.attributed(uid_, package, code, tag);
        ao.in_progress.clear();
        for (_, e) in evs {
            self.schedule_op_active_changed(
                code,
                uid_,
                package,
                tag,
                false,
                e.attribution_flags,
                e.chain_id,
            );
        }
    }

    fn resume_attributed(&mut self, uid_: i32, package: &str, code: i32, tag: Option<&str>) {
        let ao = self.attributed(uid_, package, code, tag);
        if !ao.is_paused() {
            return;
        }
        let should_send_active = !ao.is_running();
        let evs: Vec<(ClientId, InProgress)> =
            ao.paused.iter().map(|(c, e)| (*c, e.clone())).collect();
        let now = self.host.now_ms();
        let elapsed = self.host.elapsed_ms();
        for (c, mut e) in evs.clone() {
            e.start_time = now;
            e.start_elapsed = elapsed;
            let ao = self.attributed(uid_, package, code, tag);
            ao.in_progress.insert(c, e.clone());
            if should_send_active {
                self.schedule_op_active_changed(
                    code,
                    uid_,
                    package,
                    tag,
                    true,
                    e.attribution_flags,
                    e.chain_id,
                );
            }
            self.schedule_op_started(
                code,
                uid_,
                package,
                tag,
                e.flags,
                MODE_ALLOWED,
                START_TYPE_RESUMED,
                e.attribution_flags,
                e.chain_id,
            );
        }
        self.attributed(uid_, package, code, tag).paused.clear();
    }

    fn finish_ops_of_client(&mut self, client: ClientId) {
        // collect every (uid, pkg, op, tag) that has the client in progress / paused
        let mut todo = vec![];
        for (u, pk) in &self.uid_states {
            for (p, po) in pk {
                for (c, or) in &po.ops {
                    for (t, ao) in &or.tags {
                        if ao.in_progress.contains_key(&client) || ao.paused.contains_key(&client) {
                            todo.push((*u, p.clone(), *c, t.clone()));
                        }
                    }
                }
            }
        }
        for (u, p, c, t) in todo {
            // onClientDeath: force a single outstanding start, then finish
            {
                let ao = self.attributed(u, &p, c, t.as_deref());
                if let Some(e) = ao.in_progress.get_mut(&client) {
                    e.num_unfinished_starts = 1;
                }
                if let Some(e) = ao.paused.get_mut(&client) {
                    e.num_unfinished_starts = 1;
                }
            }
            self.finish_or_pause(u, &p, c, t.as_deref(), client, false, false);
        }
    }

    /// The client (binder token holder) died: finish everything it started (`binderDied` -> `onClientDeath`).
    pub fn client_token_died(&mut self, client: ClientId) {
        self.finish_ops_of_client(client);
    }

    /// `updateStartedOpModeForUidForDefaultDeviceLocked(code, restricted, uid)`.
    fn update_started_op_mode_for_uid(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        restricted: bool,
        uid_: i32,
    ) {
        let Some(pks) = self.uid_states.get(&uid_) else {
            return;
        };
        let list: Vec<(String, Vec<Option<String>>)> = pks
            .iter()
            .filter_map(|(p, po)| {
                po.ops
                    .get(&code)
                    .map(|o| (p.clone(), o.tags.keys().cloned().collect()))
            })
            .collect();
        for (pkg, tags) in list {
            let mode = self.get_package_mode(&pkg, code, uid::get_user_id(uid_));
            if mode != MODE_ALLOWED && mode != MODE_FOREGROUND {
                continue;
            }
            for tag in tags {
                let (running, paused) = {
                    let ao = self.attributed(uid_, &pkg, code, tag.as_deref());
                    (ao.is_running(), ao.is_paused())
                };
                if restricted && running {
                    self.pause_attributed(uid_, &pkg, code, tag.as_deref());
                } else if paused {
                    let bypass = self
                        .uid_states
                        .get(&uid_)
                        .and_then(|m| m.get(&pkg))
                        .and_then(|p| p.bypass);
                    if !self.is_op_restricted(uid_, code, &pkg, tag.as_deref(), bypass, false) {
                        self.resume_attributed(uid_, &pkg, code, tag.as_deref());
                    }
                }
            }
        }
        let _ = perms;
    }

    fn update_started_op_mode_for_user(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        restricted: bool,
        user_id: i32,
    ) {
        let uids: Vec<i32> = self.uid_states.keys().copied().collect();
        for u in uids {
            if user_id != uid::USER_ALL && uid::get_user_id(u) != user_id {
                continue;
            }
            self.update_started_op_mode_for_uid(perms, code, restricted, u);
        }
    }

    /// A uid changed process state (`AppOpsUidStateTracker` callback, `onUidStateChanged`): re-key running ops
    /// and tell watchers whose `MODE_FOREGROUND` op may now resolve differently.
    pub fn on_uid_state_changed(
        &mut self,
        perms: &PermissionManager,
        uid_: i32,
        foreground_mode_may_change: bool,
    ) {
        let state = self.uid_state_of(uid_);
        let has_fg_watchers = self.mode_watchers.values().any(|w| {
            is_watching_uid(w.watching_uid, uid_) && w.flags & WATCH_FOREGROUND_CHANGES != 0
        });
        if foreground_mode_may_change && has_fg_watchers {
            // every op whose uid or package mode is MODE_FOREGROUND (plus runtime ops with a background permission)
            let user = uid::get_user_id(uid_);
            let packages: Vec<String> = perms.packages_for_app_id(uid::get_app_id(uid_));
            let mut fg_ops: BTreeSet<i32> = BTreeSet::new();
            if let Some(m) = self.uid_modes.get(&uid_) {
                fg_ops.extend(
                    m.iter()
                        .filter(|(_, v)| **v == MODE_FOREGROUND)
                        .map(|(k, _)| *k),
                );
            }
            // `foregroundableOps`: ops whose default mode is FOREGROUND and runtime ops with a background permission
            for op in 0..NUM_OP as i32 {
                let foregroundable = self.default_mode(op) == MODE_FOREGROUND
                    || self
                        .table
                        .runtime_permission_of_op(perms, op)
                        .and_then(|p| perms.get_permission(p))
                        .is_some_and(|pp| pp.info.background_permission.is_some());
                if foregroundable && self.get_uid_mode(perms, uid_, op) == MODE_FOREGROUND {
                    fg_ops.insert(op);
                }
                if foregroundable
                    && packages
                        .iter()
                        .any(|p| self.get_package_mode(p, op, user) == MODE_FOREGROUND)
                {
                    fg_ops.insert(op);
                }
            }
            for p in &packages {
                if let Some(m) = self.package_modes.get(&(user, p.clone())) {
                    fg_ops.extend(
                        m.iter()
                            .filter(|(_, v)| **v == MODE_FOREGROUND)
                            .map(|(k, _)| *k),
                    );
                }
            }
            for code in fg_ops {
                let uid_mode = self.get_uid_mode(perms, uid_, code);
                if uid_mode != self.default_mode(code) && uid_mode == MODE_FOREGROUND {
                    self.notify_op_changed_for_all_pkgs_in_uid(perms, code, uid_, true);
                } else {
                    let ws: Vec<WatcherId> = self
                        .mode_watchers
                        .iter()
                        .filter(|(_, w)| {
                            w.flags & WATCH_FOREGROUND_CHANGES != 0
                                && is_watching_uid(w.watching_uid, uid_)
                                && self.watcher_watches_switch(w, code)
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    for w in ws {
                        for p in &packages {
                            let has_op = self
                                .uid_states
                                .get(&uid_)
                                .and_then(|m| m.get(p))
                                .is_some_and(|po| po.ops.contains_key(&code));
                            if has_op && self.get_package_mode(p, code, user) == MODE_FOREGROUND {
                                self.notify_op_changed_one(w, code, uid_, Some(p.clone()));
                            }
                        }
                    }
                }
            }
        }
        // attributed ops follow the new state
        let targets: Vec<(String, i32, Option<String>)> = self
            .uid_states
            .get(&uid_)
            .map(|m| {
                m.iter()
                    .flat_map(|(p, po)| {
                        po.ops.iter().flat_map(move |(c, o)| {
                            o.tags.keys().map(move |t| (p.clone(), *c, t.clone()))
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (p, c, t) in targets {
            self.attributed_on_uid_state_changed(uid_, &p, c, t.as_deref(), state);
        }
    }

    fn watcher_watches_switch(&self, w: &ModeWatcher, code: i32) -> bool {
        let switch = self.table.op_to_switch(code);
        match w.watched_op {
            ALL_OPS => true,
            OP_NONE => true,
            x => x == switch || x == code,
        }
    }

    /// The process of `uid` died: finish every op still running for it (`onUidProcessDeath`).
    pub fn on_uid_process_death(&mut self, perms: &PermissionManager, uid_: i32) {
        let _ = perms;
        if !self.cfg.finish_running_ops_for_killed_packages {
            return;
        }
        let mut todo = vec![];
        if let Some(m) = self.uid_states.get(&uid_) {
            for (p, po) in m {
                for (c, or) in &po.ops {
                    for (t, ao) in &or.tags {
                        for cl in ao.in_progress.keys().chain(ao.paused.keys()) {
                            todo.push((p.clone(), *c, t.clone(), *cl));
                        }
                    }
                }
            }
        }
        for (p, c, t, cl) in todo {
            let ao = self.attributed(uid_, &p, c, t.as_deref());
            if let Some(e) = ao.in_progress.get_mut(&cl) {
                e.num_unfinished_starts = 1;
            }
            if let Some(e) = ao.paused.get_mut(&cl) {
                e.num_unfinished_starts = 1;
            }
            self.finish_or_pause(uid_, &p, c, t.as_deref(), cl, false, false);
        }
    }

    // ===================================================================================================
    // setMode / setUidMode / reset
    // ===================================================================================================

    /// `enforceManageAppOpsModes`.
    pub fn enforce_manage_app_ops_modes(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        target_uid: i32,
    ) -> Result<(), AppOpsError> {
        if caller.pid == self.cfg.my_pid {
            return Ok(());
        }
        let cu = uid::get_user_id(caller.uid);
        if self.profile_owners.get(&cu) == Some(&caller.uid)
            && target_uid >= 0
            && cu == uid::get_user_id(target_uid)
        {
            return Ok(());
        }
        self.enforce_permission(perms, caller, "android.permission.MANAGE_APP_OPS_MODES")
    }

    /// `AppOpsManagerInternal.setDeviceAndProfileOwners`: uid per user.
    pub fn set_device_and_profile_owners(&mut self, owners: BTreeMap<i32, i32>) {
        self.profile_owners = owners;
    }

    fn is_device_provisioning_package(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        uid_: i32,
        package: Option<&str>,
    ) -> bool {
        if uid::get_app_id(caller.uid) != uid::SHELL_UID {
            return false;
        }
        if let Some(p) = package {
            return self.cfg.device_provisioning_packages.contains(p);
        }
        perms
            .packages_for_app_id(uid::get_app_id(uid_))
            .iter()
            .any(|p| self.cfg.device_provisioning_packages.contains(p))
    }

    /// `setUidMode(code, uid, mode)`. The switch op is changed. Runtime-permission ops cannot be set (the mode comes
    /// from the permission): the call is ignored, as `AppOpService.setUidMode` does.
    pub fn set_uid_mode(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        uid_: i32,
        mode: i32,
    ) -> Result<(), AppOpsError> {
        self.enforce_manage_app_ops_modes(perms, caller, uid_)?;
        self.verify_incoming_op(code)?;
        if self.is_device_provisioning_package(perms, caller, uid_, None) {
            return Ok(());
        }
        let code = self.table.op_to_switch(code);
        if self.table.runtime_permission_of_op(perms, code).is_some() {
            self.log.push(format!(
                "Blocked setUidMode call for runtime permission app op {}",
                self.table.op_to_simple_name(code)
            ));
            return Ok(());
        }
        let previous = {
            let cur = self
                .uid_modes
                .get(&uid_)
                .and_then(|m| m.get(&code))
                .copied();
            cur.unwrap_or(MODE_DEFAULT)
        };
        if !self.set_uid_mode_raw(uid_, code, mode) {
            return Ok(());
        }
        if mode != MODE_ERRORED && mode != previous {
            self.update_started_op_mode_for_uid(perms, code, mode == MODE_IGNORED, uid_);
        }
        self.notify_op_changed_for_all_pkgs_in_uid(perms, code, uid_, false);
        Ok(())
    }

    /// `setMode(code, uid, packageName, mode)`.
    pub fn set_mode(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        uid_: i32,
        package: &str,
        mode: i32,
    ) -> Result<(), AppOpsError> {
        self.enforce_manage_app_ops_modes(perms, caller, uid_)?;
        self.verify_incoming_op(code)?;
        if !Self::is_incoming_package_valid(perms, caller.uid, Some(package)) {
            return Ok(());
        }
        if self.is_device_provisioning_package(perms, caller, uid_, Some(package)) {
            self.log
                .push("Cannot set op mode for device provisioning app by Shell".into());
            return Ok(());
        }
        let code = self.table.op_to_switch(code);
        let Ok(pvr) = self.verify_and_get_bypass(perms, uid_, package, None, None) else {
            return Ok(());
        };
        self.ensure_ops(uid_, package, None, false, pvr.bypass);
        self.op_rec(uid_, package, code);
        if self.table.runtime_permission_of_op(perms, code).is_some() {
            self.log.push(format!(
                "setMode for runtime op {} should not be set directly",
                self.table.op_to_simple_name(code)
            ));
            return Ok(());
        }
        let user = uid::get_user_id(uid_);
        let prev = self.get_package_mode(package, code, user);
        if prev == mode {
            return Ok(());
        }
        self.set_package_mode_raw(package, code, mode, user);
        self.notify_op_changed_for_pkg(perms, package, code, mode, user, uid_);
        Ok(())
    }

    /// `resetAllModes(userId, packageName)`: reset to defaults every op that allows reset.
    pub fn reset_all_modes(
        &mut self,
        perms: &PermissionManager,
        caller: Caller,
        req_user_id: i32,
        req_package: Option<&str>,
    ) -> Result<(), AppOpsError> {
        self.enforce_manage_app_ops_modes(perms, caller, uid::INVALID_UID)?;
        let req_user = if req_user_id == uid::USER_CURRENT {
            uid::get_user_id(caller.uid)
        } else {
            req_user_id
        };
        let mut req_uid: i32 = -1;
        if let Some(p) = req_package {
            match perms.package_state(p) {
                Some(ps) => {
                    req_uid = uid::get_uid(
                        if req_user == uid::USER_ALL {
                            0
                        } else {
                            req_user
                        },
                        ps.app_id,
                    )
                }
                None => return Ok(()),
            }
        }
        let mut changes: Vec<(i32, i32, Option<String>)> = vec![]; // (op, uid, package)
        // uid modes
        let uids: Vec<i32> = self.uid_modes.keys().copied().collect();
        for u in uids {
            if !(req_uid == -1 || u == req_uid) {
                continue;
            }
            if req_user != uid::USER_ALL && uid::get_user_id(u) != req_user {
                continue;
            }
            let ops: Vec<i32> = self.uid_modes[&u].keys().copied().collect();
            for op in ops {
                if self.table.op_allows_reset(op) {
                    self.set_uid_mode_raw(u, op, self.default_mode(op));
                    changes.push((op, u, None));
                }
            }
        }
        // package modes
        let keys: Vec<(i32, String)> = self.package_modes.keys().cloned().collect();
        for (user, pkg) in keys {
            if req_user != uid::USER_ALL && user != req_user {
                continue;
            }
            if req_package.is_some_and(|p| p != pkg) {
                continue;
            }
            let ops: Vec<i32> = self.package_modes[&(user, pkg.clone())]
                .keys()
                .copied()
                .collect();
            let app = perms.package_state(&pkg).map(|p| p.app_id);
            for op in ops {
                if self.table.op_allows_reset(op) {
                    self.set_package_mode_raw(&pkg, op, self.default_mode(op), user);
                    if let Some(a) = app {
                        changes.push((op, uid::get_uid(user, a), Some(pkg.clone())));
                    }
                }
            }
        }
        for (op, u, pkg) in changes {
            match pkg {
                Some(p) => self.notify_op_changed_for_pkg(
                    perms,
                    &p,
                    op,
                    self.default_mode(op),
                    uid::get_user_id(u),
                    u,
                ),
                None => self.notify_op_changed_for_all_pkgs_in_uid(perms, op, u, false),
            }
        }
        Ok(())
    }

    /// `packageRemoved(uid, packageName)`: forget the package's modes and ops.
    pub fn package_removed(&mut self, uid_: i32, package: &str) {
        let user = uid::get_user_id(uid_);
        self.package_modes.remove(&(user, package.to_string()));
        if let Some(m) = self.uid_states.get_mut(&uid_) {
            if let Some(po) = m.remove(package) {
                // finish anything still running
                let _ = po;
            }
            if m.is_empty() {
                self.uid_states.remove(&uid_);
            }
        }
        self.dirty = true;
    }

    /// `uidRemoved(uid)`: forget the uid's modes and ops.
    pub fn uid_removed(&mut self, uid_: i32) {
        self.uid_modes.remove(&uid_);
        self.uid_states.remove(&uid_);
        self.dirty = true;
    }

    // ===================================================================================================
    // watchers & notifications
    // ===================================================================================================

    /// `startWatchingModeWithFlags(op, packageName, flags, callback)`.
    pub fn start_watching_mode(
        &mut self,
        caller: Caller,
        watcher: WatcherId,
        op: i32,
        package: Option<&str>,
        flags: i32,
    ) -> Result<(), AppOpsError> {
        if op < OP_NONE || op >= NUM_OP as i32 {
            return Err(AppOpsError::IllegalArgument(format!(
                "Invalid op code: {op}"
            )));
        }
        let switch_op = if op != OP_NONE {
            self.table.op_to_switch(op)
        } else {
            op
        };
        let notified = if flags & CALL_BACK_ON_SWITCHED_OP == 0 {
            if op == OP_NONE { ALL_OPS } else { op }
        } else {
            switch_op
        };
        // like Android, the first registration of a callback fixes its flags and notified op
        self.mode_watchers.entry(watcher).or_insert(ModeWatcher {
            watched_op: notified,
            flags,
            watching_uid: -1,
            calling_pid: caller.pid,
            calling_uid: caller.uid,
        });
        self.watch_registrations
            .entry(watcher)
            .or_default()
            .push((switch_op, package.map(str::to_string)));
        Ok(())
    }

    /// `stopWatchingMode(callback)`.
    pub fn stop_watching_mode(&mut self, watcher: WatcherId) {
        self.mode_watchers.remove(&watcher);
        self.watch_registrations.remove(&watcher);
    }

    /// `startWatchingActive(ops, callback)`; `can_watch_all` = caller holds `WATCH_APPOPS` (otherwise only its own
    /// uid's events are delivered).
    pub fn start_watching_active(
        &mut self,
        caller: Caller,
        watcher: WatcherId,
        ops: &[i32],
        can_watch_all: bool,
    ) -> Result<(), AppOpsError> {
        for o in ops {
            if !self.table.is_valid_op(*o) {
                return Err(AppOpsError::IllegalArgument(format!(
                    "Invalid op code in: {ops:?}"
                )));
            }
        }
        let w = self.active_watchers.entry(watcher).or_default();
        w.ops.extend(ops.iter().copied());
        w.watching_uid = if can_watch_all {
            uid::INVALID_UID
        } else {
            caller.uid
        };
        w.calling_pid = caller.pid;
        w.calling_uid = caller.uid;
        Ok(())
    }
    pub fn stop_watching_active(&mut self, watcher: WatcherId) {
        self.active_watchers.remove(&watcher);
    }
    /// `startWatchingStarted`.
    pub fn start_watching_started(
        &mut self,
        caller: Caller,
        watcher: WatcherId,
        ops: &[i32],
        can_watch_all: bool,
    ) -> Result<(), AppOpsError> {
        if ops.is_empty() {
            return Err(AppOpsError::IllegalArgument(
                "Ops cannot be null or empty".into(),
            ));
        }
        for o in ops {
            if !self.table.is_valid_op(*o) {
                return Err(AppOpsError::IllegalArgument(format!(
                    "Invalid op code in: {ops:?}"
                )));
            }
        }
        let w = self.started_watchers.entry(watcher).or_default();
        w.ops.extend(ops.iter().copied());
        w.watching_uid = if can_watch_all {
            uid::INVALID_UID
        } else {
            caller.uid
        };
        w.calling_pid = caller.pid;
        w.calling_uid = caller.uid;
        Ok(())
    }
    pub fn stop_watching_started(&mut self, watcher: WatcherId) {
        self.started_watchers.remove(&watcher);
    }
    /// `startWatchingNoted`.
    pub fn start_watching_noted(
        &mut self,
        caller: Caller,
        watcher: WatcherId,
        ops: &[i32],
        can_watch_all: bool,
    ) -> Result<(), AppOpsError> {
        if ops.is_empty() {
            return Err(AppOpsError::IllegalArgument(
                "Ops cannot be null or empty".into(),
            ));
        }
        for o in ops {
            if !self.table.is_valid_op(*o) {
                return Err(AppOpsError::IllegalArgument(format!(
                    "Invalid op code in: {ops:?}"
                )));
            }
        }
        let w = self.noted_watchers.entry(watcher).or_default();
        w.ops.extend(ops.iter().copied());
        w.watching_uid = if can_watch_all {
            uid::INVALID_UID
        } else {
            caller.uid
        };
        w.calling_pid = caller.pid;
        w.calling_uid = caller.uid;
        Ok(())
    }
    pub fn stop_watching_noted(&mut self, watcher: WatcherId) {
        self.noted_watchers.remove(&watcher);
    }
    /// `startWatchingAsyncNoted(packageName, callback)` for the calling uid; pending unforwarded notes are
    /// delivered immediately as effects.
    pub fn start_watching_async_noted(
        &mut self,
        caller: Caller,
        watcher: WatcherId,
        package: &str,
    ) {
        let key = (package.to_string(), caller.uid);
        self.async_watchers
            .entry(key.clone())
            .or_default()
            .insert(watcher);
        if let Some(pending) = self.unforwarded_async.remove(&key) {
            for a in pending {
                self.effects.push(Effect::AsyncNotedOp {
                    watcher,
                    op: a.op,
                    uid: a.notting_uid,
                    package: package.to_string(),
                    attribution_tag: a.attribution_tag.clone(),
                    message: a.message.clone(),
                });
            }
        }
    }
    pub fn stop_watching_async_noted(&mut self, caller: Caller, watcher: WatcherId, package: &str) {
        let key = (package.to_string(), caller.uid);
        if let Some(s) = self.async_watchers.get_mut(&key) {
            s.remove(&watcher);
            if s.is_empty() {
                self.async_watchers.remove(&key);
            }
        }
    }
    /// `extractAsyncOps(packageName)`: take the notes nobody received.
    pub fn extract_async_ops(&mut self, caller: Caller, package: &str) -> Vec<AsyncNotedAppOp> {
        self.unforwarded_async
            .remove(&(package.to_string(), caller.uid))
            .unwrap_or_default()
    }

    /// Every registration of a dead watcher is dropped.
    pub fn watcher_died(&mut self, watcher: WatcherId) {
        self.stop_watching_mode(watcher);
        self.active_watchers.remove(&watcher);
        self.started_watchers.remove(&watcher);
        self.noted_watchers.remove(&watcher);
        for s in self.async_watchers.values_mut() {
            s.remove(&watcher);
        }
        self.async_watchers.retain(|_, s| !s.is_empty());
    }

    fn should_ignore_callback(
        &self,
        perms: Option<&PermissionManager>,
        op: i32,
        pid: i32,
        uid_: i32,
    ) -> bool {
        self.table.op_restricts_read(op)
            && perms.is_none_or(|p| {
                p.check_component_permission(Some("android.permission.MANAGE_APPOPS"), pid, uid_)
                    != crate::manager::PERMISSION_GRANTED
            })
    }

    fn notify_op_changed_one(
        &mut self,
        w: WatcherId,
        code: i32,
        uid_: i32,
        package: Option<String>,
    ) {
        let Some(mw) = self.mode_watchers.get(&w).cloned() else {
            return;
        };
        if uid_ != UID_ANY && mw.watching_uid >= 0 && mw.watching_uid != uid_ {
            return;
        }
        let codes: Vec<i32> = match mw.watched_op {
            ALL_OPS => self.table.switched_ops(code).to_vec(),
            OP_NONE => vec![code],
            x => vec![x],
        };
        for sc in codes {
            if self.should_ignore_callback(None, sc, mw.calling_pid, mw.calling_uid) {
                continue;
            }
            self.effects.push(Effect::NotifyOpChanged {
                watcher: w,
                op: sc,
                uid: uid_,
                package: package.clone(),
                device_id: "default:0".into(),
            });
        }
    }

    /// Watchers that registered for the switch op `code` (by op) or for a package.
    fn watchers_for(&self, code: i32, packages: &[String]) -> Vec<(WatcherId, BTreeSet<String>)> {
        let mut out: BTreeMap<WatcherId, BTreeSet<String>> = BTreeMap::new();
        for (w, regs) in &self.watch_registrations {
            for (op, pkg) in regs {
                if *op == code {
                    out.entry(*w).or_default();
                }
                if let Some(p) = pkg {
                    if packages.contains(p) {
                        out.entry(*w).or_default().insert(p.clone());
                    }
                }
            }
        }
        out.into_iter().collect()
    }

    /// `notifyOpChangedForAllPkgsInUid`.
    fn notify_op_changed_for_all_pkgs_in_uid(
        &mut self,
        perms: &PermissionManager,
        code: i32,
        uid_: i32,
        only_foreground: bool,
    ) {
        let packages: Vec<String> = perms.packages_for_app_id(uid::get_app_id(uid_));
        let user = uid::get_user_id(uid_);
        let packages: Vec<String> = packages
            .into_iter()
            .filter(|p| {
                perms
                    .package_state(p)
                    .is_some_and(|ps| ps.user_state(user).installed)
            })
            .collect();
        for (w, pkgs) in self.watchers_for(code, &packages) {
            let Some(mw) = self.mode_watchers.get(&w).cloned() else {
                continue;
            };
            if Some(w) == self.ignored_watcher {
                continue;
            }
            if only_foreground && mw.flags & WATCH_FOREGROUND_CHANGES == 0 {
                continue;
            }
            let by_op = self
                .watch_registrations
                .get(&w)
                .is_some_and(|r| r.iter().any(|(op, _)| *op == code));
            if by_op && is_watching_uid(mw.watching_uid, uid_) {
                // all packages of the uid
                for p in &packages {
                    self.notify_op_changed_one(w, code, uid_, Some(p.clone()));
                }
                if packages.is_empty() {
                    self.notify_op_changed_one(w, code, uid_, None);
                }
            } else {
                for p in pkgs {
                    self.notify_op_changed_one(w, code, uid_, Some(p));
                }
            }
        }
    }

    /// `notifyOpChangedForPkg`.
    fn notify_op_changed_for_pkg(
        &mut self,
        perms: &PermissionManager,
        package: &str,
        code: i32,
        mode: i32,
        user: i32,
        uid_: i32,
    ) {
        let ws = self.watchers_for(code, &[package.to_string()]);
        // prune a default-mode op record
        if mode == self.default_mode(code) {
            self.prune_op(uid_, package, code);
        }
        if mode != MODE_ERRORED {
            self.update_started_op_mode_for_uid(perms, code, mode == MODE_IGNORED, uid_);
        }
        let _ = user;
        for (w, _) in ws {
            if Some(w) == self.ignored_watcher {
                continue;
            }
            self.notify_op_changed_one(w, code, uid_, Some(package.to_string()));
        }
    }

    fn prune_op(&mut self, uid_: i32, package: &str, code: i32) {
        if let Some(po) = self
            .uid_states
            .get_mut(&uid_)
            .and_then(|m| m.get_mut(package))
        {
            if let Some(or) = po.ops.get_mut(&code) {
                or.tags
                    .retain(|_, a| a.has_any_time() || a.is_running() || a.is_paused());
                if or.tags.is_empty() {
                    po.ops.remove(&code);
                }
            }
        }
    }

    /// `notifyWatchersOnDefaultDevice(code, uid)`: tell every watcher of `code`'s switch.
    fn notify_watchers_on_default_device(&mut self, code: i32, uid_: i32) {
        let switch = self.table.op_to_switch(code);
        let ws: Vec<WatcherId> = self
            .watch_registrations
            .iter()
            .filter(|(_, regs)| regs.iter().any(|(op, _)| *op == switch))
            .map(|(w, _)| *w)
            .collect();
        for w in ws {
            self.notify_op_changed_one(w, code, uid_, None);
        }
    }

    /// The facade calls this when permission flags changed so the app op modes derived from runtime permissions
    /// notify their watchers (`AppOpService.OnPermissionFlagsChangedListener`).
    pub fn on_permission_flags_changed(
        &mut self,
        perms: &PermissionManager,
        app_id: i32,
        user_id: i32,
        permission: &str,
        old_flags: u32,
        new_flags: u32,
    ) {
        let uid_ = uid::get_uid(user_id, app_id);
        // foreground permission or a permission with no background pair
        let mut codes: Vec<i32> = vec![];
        // the permission is a background permission of some foreground runtime permissions
        for op in 0..NUM_OP as i32 {
            if let Some(p) = self.table.runtime_permission_of_op(perms, op) {
                let bg = perms
                    .get_permission(p)
                    .and_then(|pp| pp.info.background_permission.clone());
                if p == permission || bg.as_deref() == Some(permission) {
                    codes.push(op);
                }
            }
        }
        for op in codes {
            let p = self.table.runtime_permission_of_op(perms, op).unwrap();
            let bg = perms
                .get_permission(p)
                .and_then(|pp| pp.info.background_permission.clone());
            let (of, ob, nf, nb) = if p == permission {
                let bgf = bg
                    .as_ref()
                    .map_or(crate::protection::pf::RUNTIME_GRANTED, |b| {
                        perms.raw_flags(app_id, user_id, b)
                    });
                (old_flags, bgf, new_flags, bgf)
            } else {
                let fgf = perms.raw_flags(app_id, user_id, p);
                (fgf, old_flags, fgf, new_flags)
            };
            let old_mode = eval_mode_from_permission_flags(of, ob);
            let new_mode = eval_mode_from_permission_flags(nf, nb);
            if old_mode != new_mode {
                self.notify_op_changed_for_all_pkgs_in_uid(perms, op, uid_, false);
                self.update_started_op_mode_for_uid(perms, op, new_mode == MODE_IGNORED, uid_);
            }
        }
    }

    fn schedule_op_noted(
        &mut self,
        code: i32,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        flags: i32,
        result: i32,
    ) {
        let ws: Vec<WatcherId> = self
            .noted_watchers
            .iter()
            .filter(|(_, w)| {
                w.ops.contains(&code) && (w.watching_uid < 0 || w.watching_uid == uid_)
            })
            .map(|(id, _)| *id)
            .collect();
        for w in ws {
            self.effects.push(Effect::OpNoted {
                watcher: w,
                op: code,
                uid: uid_,
                package: package.into(),
                attribution_tag: tag.map(str::to_string),
                flags,
                mode: result,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_op_started(
        &mut self,
        code: i32,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        flags: i32,
        result: i32,
        started_type: i32,
        attribution_flags: i32,
        chain_id: i32,
    ) {
        let ws: Vec<WatcherId> = self
            .started_watchers
            .iter()
            .filter(|(_, w)| {
                w.ops.contains(&code) && (w.watching_uid < 0 || w.watching_uid == uid_)
            })
            .map(|(id, _)| *id)
            .collect();
        for w in ws {
            self.effects.push(Effect::OpStarted {
                watcher: w,
                op: code,
                uid: uid_,
                package: package.into(),
                attribution_tag: tag.map(str::to_string),
                flags,
                mode: result,
                started_type,
                attribution_flags,
                attribution_chain_id: chain_id,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_op_active_changed(
        &mut self,
        code: i32,
        uid_: i32,
        package: &str,
        tag: Option<&str>,
        active: bool,
        attribution_flags: i32,
        chain_id: i32,
    ) {
        self.effects.push(Effect::OpRunningChanged {
            op: code,
            uid: uid_,
            package: package.into(),
            attribution_tag: tag.map(str::to_string),
            active,
        });
        let ws: Vec<WatcherId> = self
            .active_watchers
            .iter()
            .filter(|(_, w)| {
                w.ops.contains(&code) && (w.watching_uid < 0 || w.watching_uid == uid_)
            })
            .map(|(id, _)| *id)
            .collect();
        for w in ws {
            if self.should_ignore_callback(None, code, 0, 0) {
                continue;
            }
            self.effects.push(Effect::OpActiveChanged {
                watcher: w,
                op: code,
                uid: uid_,
                package: package.into(),
                attribution_tag: tag.map(str::to_string),
                active,
                attribution_flags,
                attribution_chain_id: chain_id,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_async_noted_op(
        &mut self,
        uid_: i32,
        package: &str,
        code: i32,
        tag: Option<&str>,
        _flags: i32,
        message: &str,
        noted_count: u32,
    ) {
        let key = (package.to_string(), uid_);
        let now = self.host.now_ms();
        let _ = noted_count;
        let note = AsyncNotedAppOp {
            op: code,
            notting_uid: uid_,
            attribution_tag: tag.map(str::to_string),
            message: message.to_string(),
            time: now,
        };
        match self.async_watchers.get(&key) {
            Some(ws) if !ws.is_empty() => {
                for w in ws.clone() {
                    self.effects.push(Effect::AsyncNotedOp {
                        watcher: w,
                        op: code,
                        uid: uid_,
                        package: package.to_string(),
                        attribution_tag: tag.map(str::to_string),
                        message: message.to_string(),
                    });
                }
            }
            _ => {
                let q = self.unforwarded_async.entry(key).or_default();
                q.push(note);
                if q.len() > MAX_UNFORWARDED_OPS {
                    q.remove(0);
                }
            }
        }
    }

    // ===================================================================================================
    // queries
    // ===================================================================================================

    fn collect_ops(
        &self,
        perms: &PermissionManager,
        uid_: i32,
        package: &str,
        po: &PkgOps,
        filter: Option<&[i32]>,
    ) -> Vec<OpEntry> {
        let user = uid::get_user_id(uid_);
        let want = |op: i32| filter.is_none_or(|f| f.contains(&op));
        let mut out = vec![];
        for (code, or) in &po.ops {
            if !want(*code) || self.table.op_restricts_read(*code) {
                continue;
            }
            let attributed = or
                .tags
                .iter()
                .map(|(t, a)| {
                    let mut accesses = a.access.clone();
                    // a running start is reported as an access with duration -1 at its start time
                    for e in a.in_progress.values() {
                        accesses.insert(
                            (e.uid_state, e.flags),
                            NoteOpEvent {
                                time: e.start_time,
                                duration: -1,
                                proxy: e.proxy.clone(),
                            },
                        );
                    }
                    AttributedOpEntry {
                        tag: t.clone(),
                        is_running: a.is_running(),
                        accesses,
                        rejects: a.reject.clone(),
                    }
                })
                .collect();
            out.push(OpEntry {
                op: *code,
                mode: self.get_package_mode(package, *code, user),
                attributed,
            });
        }
        let _ = perms;
        out
    }

    /// `getOpsForPackage(uid, packageName, ops)`: `None` when nothing is recorded.
    pub fn get_ops_for_package(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        uid_: i32,
        package: &str,
        ops: Option<&[i32]>,
    ) -> Result<Option<Vec<PackageOps>>, AppOpsError> {
        // enforceGetAppOpsStatsPermissionIfNeeded
        if caller.pid != self.cfg.my_pid
            && !(uid_ == caller.uid && self.check_package(perms, uid_, package) == MODE_ALLOWED)
        {
            self.enforce_permission(perms, caller, "android.permission.GET_APP_OPS_STATS")?;
        }
        let Some(resolved) = OpTable::resolve_package_name(uid_, Some(package)) else {
            return Ok(Some(vec![]));
        };
        let Some(po) = self.uid_states.get(&uid_).and_then(|m| m.get(&resolved)) else {
            return Ok(None);
        };
        let entries = self.collect_ops(perms, uid_, &resolved, po, ops);
        if entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(vec![PackageOps {
            package_name: resolved,
            uid: uid_,
            ops: entries,
        }]))
    }

    /// `getPackagesForOps(ops)`: every package with a record of one of the ops.
    pub fn get_packages_for_ops(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        ops: Option<&[i32]>,
    ) -> Result<Vec<PackageOps>, AppOpsError> {
        let has_all = caller.pid == self.cfg.my_pid
            || perms.check_component_permission(
                Some("android.permission.GET_APP_OPS_STATS"),
                caller.pid,
                caller.uid,
            ) == crate::manager::PERMISSION_GRANTED;
        let mut out = vec![];
        for (u, pk) in &self.uid_states {
            if !has_all && caller.uid != *u {
                continue;
            }
            for (p, po) in pk {
                let e = self.collect_ops(perms, *u, p, po, ops);
                if !e.is_empty() {
                    out.push(PackageOps {
                        package_name: p.clone(),
                        uid: *u,
                        ops: e,
                    });
                }
            }
        }
        Ok(out)
    }

    /// `getUidOps(uid, ops)`: ops whose *uid* mode is not the default.
    pub fn get_uid_ops(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        uid_: i32,
        ops: Option<&[i32]>,
    ) -> Result<Option<Vec<PackageOps>>, AppOpsError> {
        if caller.pid != self.cfg.my_pid {
            self.enforce_permission(perms, caller, "android.permission.GET_APP_OPS_STATS")?;
        }
        let mut entries = vec![];
        let mut codes: BTreeSet<i32> = self
            .uid_modes
            .get(&uid_)
            .map(|m| m.keys().copied().collect())
            .unwrap_or_default();
        for op in 0..NUM_OP as i32 {
            if self.table.runtime_permission_of_op(perms, op).is_some()
                && self.get_uid_mode(perms, uid_, op) != self.default_mode(op)
            {
                codes.insert(op);
            }
        }
        for c in codes {
            if ops.is_none_or(|f| f.contains(&c)) {
                entries.push(OpEntry {
                    op: c,
                    mode: self.get_uid_mode(perms, uid_, c),
                    attributed: vec![],
                });
            }
        }
        if entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(vec![PackageOps {
            package_name: String::new(),
            uid: uid_,
            ops: entries,
        }]))
    }

    /// `isOperationActive(code, uid, packageName)`.
    pub fn is_operation_active(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        code: i32,
        uid_: i32,
        package: Option<&str>,
        can_watch_all: bool,
    ) -> Result<bool, AppOpsError> {
        if caller.uid != uid_ && !can_watch_all {
            return Ok(false);
        }
        self.verify_incoming_op(code)?;
        if !Self::is_incoming_package_valid(perms, caller.uid, package) {
            return Ok(false);
        }
        let Some(resolved) = OpTable::resolve_package_name(uid_, package) else {
            return Ok(false);
        };
        Ok(self
            .uid_states
            .get(&uid_)
            .and_then(|m| m.get(&resolved))
            .and_then(|po| po.ops.get(&code))
            .is_some_and(|o| o.is_running()))
    }

    /// `isProxying(op, proxyPackageName, proxyAttributionTag, proxiedUid, proxiedPackageName)`.
    pub fn is_proxying(
        &self,
        perms: &PermissionManager,
        caller: Caller,
        op: i32,
        proxy_package: &str,
        proxy_tag: Option<&str>,
        proxied_uid: i32,
        proxied_package: &str,
    ) -> bool {
        let Some(Some(pk)) = self
            .get_ops_for_package(
                perms,
                Caller::system(self.cfg.my_pid),
                proxied_uid,
                proxied_package,
                Some(&[op]),
            )
            .ok()
        else {
            return false;
        };
        let Some(entry) = pk.first().and_then(|p| p.ops.first()) else {
            return false;
        };
        if !entry.is_running() {
            return false;
        }
        match entry.last_proxy_info(OP_FLAG_TRUSTED_PROXIED | OP_FLAG_UNTRUSTED_PROXIED) {
            Some(pi) => {
                pi.uid == caller.uid
                    && pi.package_name.as_deref() == Some(proxy_package)
                    && pi.attribution_tag.as_deref() == proxy_tag
            }
            None => false,
        }
    }

    /// `getPackagesWithNonDefaultUidMode(op, mode, userId)`.
    pub fn get_packages_with_non_default_uid_mode(
        &self,
        perms: &PermissionManager,
        op: i32,
        mode: i32,
        user_id: i32,
    ) -> Result<Vec<String>, AppOpsError> {
        if self.default_mode(op) == mode {
            return Err(AppOpsError::IllegalArgument(format!(
                "Mode {mode} is the default mode for op {}.",
                self.table.op_to_public_name(op)
            )));
        }
        let mut out = vec![];
        for (u, m) in &self.uid_modes {
            if uid::get_user_id(*u) == user_id && m.get(&op) == Some(&mode) {
                if let Some(pk) = self.uid_states.get(u) {
                    out.extend(pk.keys().cloned());
                } else {
                    out.extend(perms.packages_for_app_id(uid::get_app_id(*u)));
                }
            }
        }
        Ok(out)
    }

    /// `shouldCollectNotes(opCode)` (`AppOpsManager.shouldCollectNotes`): only ops with a runtime permission or
    /// with `forceCollectNotes` are collected.
    pub fn should_collect_notes(&self, perms: &PermissionManager, op: i32) -> bool {
        if !self.table.is_valid_op(op) {
            return false;
        }
        self.table.should_force_collect_note(op)
            || self.table.runtime_permission_of_op(perms, op).is_some()
    }

    /// Non-default modes of a uid, for dumps and backups (`getNonDefaultUidModes`).
    pub fn non_default_uid_modes(
        &self,
        perms: &PermissionManager,
        uid_: i32,
    ) -> BTreeMap<i32, i32> {
        let mut m: BTreeMap<i32, i32> = self.uid_modes.get(&uid_).cloned().unwrap_or_default();
        for op in 0..NUM_OP as i32 {
            if self.table.runtime_permission_of_op(perms, op).is_some() {
                let mode = self.get_uid_mode(perms, uid_, op);
                if mode != self.default_mode(op) {
                    m.insert(op, mode);
                }
            }
        }
        m
    }
    pub fn non_default_package_modes(&self, package: &str, user: i32) -> BTreeMap<i32, i32> {
        self.package_modes
            .get(&(user, package.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// Debug: the in-progress client ids of an op (tests).
    pub fn running_clients(&self, uid_: i32, package: &str, code: i32) -> Vec<ClientId> {
        self.uid_states
            .get(&uid_)
            .and_then(|m| m.get(package))
            .and_then(|po| po.ops.get(&code))
            .map(|o| {
                o.tags
                    .values()
                    .flat_map(|a| a.in_progress.keys().copied())
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn paused_clients(&self, uid_: i32, package: &str, code: i32) -> Vec<ClientId> {
        self.uid_states
            .get(&uid_)
            .and_then(|m| m.get(package))
            .and_then(|po| po.ops.get(&code))
            .map(|o| {
                o.tags
                    .values()
                    .flat_map(|a| a.paused.keys().copied())
                    .collect()
            })
            .unwrap_or_default()
    }

    // ===================================================================================================
    // persistence
    // ===================================================================================================

    /// Serialize modes and recent accesses ([`crate::persist`] text format).
    pub fn serialize(&self) -> String {
        crate::appops_persist::serialize(self)
    }
    /// Restore a [`serialize`](Self::serialize)d state (replaces the current modes and recent accesses; running
    /// ops are never persisted).
    pub fn restore(&mut self, text: &str) -> Result<(), String> {
        crate::appops_persist::restore(self, text)
    }
    pub(crate) fn raw_state(&self) -> RawState<'_> {
        RawState {
            uid_modes: &self.uid_modes,
            package_modes: &self.package_modes,
            uid_states: &self.uid_states,
        }
    }
}

fn is_watching_uid(watching: i32, uid_: i32) -> bool {
    uid_ == UID_ANY || watching < 0 || watching == uid_
}

/// `AppOpService.evaluateModeFromPermissionFlags`.
pub fn eval_mode_from_permission_flags(fg_flags: u32, bg_flags: u32) -> i32 {
    use crate::protection::pf::is_app_op_granted;
    if is_app_op_granted(fg_flags) {
        if is_app_op_granted(bg_flags) {
            MODE_ALLOWED
        } else {
            MODE_FOREGROUND
        }
    } else {
        MODE_IGNORED
    }
}

pub(crate) struct RawState<'a> {
    pub uid_modes: &'a BTreeMap<i32, BTreeMap<i32, i32>>,
    pub package_modes: &'a BTreeMap<(i32, String), BTreeMap<i32, i32>>,
    pub uid_states: &'a BTreeMap<i32, BTreeMap<String, PkgOps>>,
}

// Persistence support: friend access to the private records.
impl AppOpsService {
    pub(crate) fn restore_parts(
        &mut self,
        uid_modes: BTreeMap<i32, BTreeMap<i32, i32>>,
        package_modes: BTreeMap<(i32, String), BTreeMap<i32, i32>>,
        accesses: Vec<PersistedAccess>,
    ) {
        self.uid_modes = uid_modes;
        self.package_modes = package_modes;
        self.uid_states.clear();
        for a in accesses {
            let ao = self.attributed(a.uid, &a.package, a.op, a.tag.as_deref());
            let map = if a.reject {
                &mut ao.reject
            } else {
                &mut ao.access
            };
            map.insert(
                (a.uid_state, a.flags),
                NoteOpEvent {
                    time: a.time,
                    duration: a.duration,
                    proxy: a.proxy,
                },
            );
        }
        self.dirty = false;
    }
}

/// One persisted access/reject event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PersistedAccess {
    pub uid: i32,
    pub package: String,
    pub op: i32,
    pub tag: Option<String>,
    pub uid_state: i32,
    pub flags: i32,
    pub time: u64,
    pub duration: i64,
    pub reject: bool,
    pub proxy: Option<OpEventProxyInfo>,
}

impl RawState<'_> {
    pub(crate) fn accesses(&self) -> Vec<PersistedAccess> {
        let mut out = vec![];
        for (u, pk) in self.uid_states {
            for (p, po) in pk {
                for (op, or) in &po.ops {
                    for (t, ao) in &or.tags {
                        for ((st, fl), e) in &ao.access {
                            out.push(PersistedAccess {
                                uid: *u,
                                package: p.clone(),
                                op: *op,
                                tag: t.clone(),
                                uid_state: *st,
                                flags: *fl,
                                time: e.time,
                                duration: e.duration,
                                reject: false,
                                proxy: e.proxy.clone(),
                            });
                        }
                        for ((st, fl), e) in &ao.reject {
                            out.push(PersistedAccess {
                                uid: *u,
                                package: p.clone(),
                                op: *op,
                                tag: t.clone(),
                                uid_state: *st,
                                flags: *fl,
                                time: e.time,
                                duration: -1,
                                reject: true,
                                proxy: None,
                            });
                        }
                    }
                }
            }
        }
        out
    }
}
