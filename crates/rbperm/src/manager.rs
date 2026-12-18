//! `PermissionManager`: the Android 16 permission state machine (registry + per-uid permission state).
//!
//! Faithful port of the *new* access-checking implementation that Android 16 ships (the legacy
//! `PermissionManagerServiceImpl` is gone from the tree):
//! `services/permission/java/com/android/server/permission/access/permission/{AppIdPermissionPolicy,
//! PermissionService,Permission,PermissionFlags}.kt` and `core/java/android/permission/PermissionManager.java`.
//!
//! The model: the *permission registry* (`permissions`, `permission_trees`, `permission_groups`, filled from the
//! manifests of the packages the integrator adds) and, per (user, appId), a map `permission -> u32 flags`
//! (see [`crate::protection::pf`]). Whether a permission is granted is a pure function of those flags
//! ([`pf::is_permission_granted`]); install-time decisions (normal / signature / privileged / appop / runtime
//! upgrades, split permissions, restricted permissions) are made by `evaluate_permission_state`, re-run for every
//! affected (package, user, permission) whenever a package is added, a permission definition changes, or a user is
//! added.
//!
//! Everything is synchronous and deterministic; observable consequences that must reach the outside world
//! (permission-change listeners, kill-uid after a revoke, "ask the user") are queued as [`Effect`]s and returned by
//! [`PermissionManager::drain_effects`].

use crate::host::{Caller, Effect, Host, PermError, PermResult, WatcherId};
use crate::pkg::{KnownPackage, PackageState, PackageUserState};
use crate::protection::*;
use crate::signing::cap;
use crate::sysconfig::{SplitPermissionInfo, SystemConfig};
use crate::uid;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const PLATFORM_PACKAGE_NAME: &str = "android";
/// `PermissionService.MAX_PERMISSION_TREE_FOOTPRINT`.
pub const MAX_PERMISSION_TREE_FOOTPRINT: usize = 32768;

/// `ro.control_privapp_permissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivappEnforcement {
    /// `disable`: privileged permissions are granted without checking the allowlist.
    Disable,
    /// `log`: a missing allowlist entry is logged, the permission is still granted.
    Log,
    /// `enforce` (user builds): a missing allowlist entry denies the grant and is recorded as a violation that
    /// makes [`PermissionManager::on_system_ready`] fail.
    Enforce,
}

/// Static configuration (build flags, properties, aconfig).
#[derive(Debug, Clone)]
pub struct PermissionConfig {
    /// `Process.myPid()`: calls from our own pid pass `checkPermission` unconditionally.
    pub my_pid: i32,
    /// `Flags.signaturePermissionAllowlistEnabled()` (fixed read-only aconfig flag; assumed on).
    pub signature_permission_allowlist_enabled: bool,
    /// `Build.isDebuggable()`: with a debuggable build a signature-allowlist miss is only logged.
    pub debuggable: bool,
    /// Test-only `isSignaturePermissionAllowlistForceEnforced`.
    pub signature_allowlist_force_enforced: bool,
    pub privapp_enforcement: PrivappEnforcement,
    /// Packages whose declared permissions are subject to the privileged allowlist (`"android"` only, plus the car
    /// service package on automotive).
    pub privileged_allowlist_source_packages: BTreeSet<String>,
    /// `Flags.purposeDeclarationEnabled()`: not modelled (see "Deliberately different").
    pub purpose_declaration_enabled: bool,
}

impl Default for PermissionConfig {
    fn default() -> Self {
        PermissionConfig {
            my_pid: 1,
            signature_permission_allowlist_enabled: true,
            debuggable: true,
            signature_allowlist_force_enforced: false,
            privapp_enforcement: PrivappEnforcement::Enforce,
            privileged_allowlist_source_packages: [PLATFORM_PACKAGE_NAME.to_string()].into(),
            purpose_declaration_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionType {
    /// Declared in an application manifest.
    Manifest,
    /// Added through `addPermission` under a permission tree.
    Dynamic,
}

/// `Permission.kt`: a registered permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub info: PermissionInfo,
    pub is_reconciled: bool,
    pub ty: PermissionType,
    /// appId of the declaring package (`0` after an adopt, until reconciled).
    pub app_id: i32,
    pub gids: Vec<i32>,
    pub gids_per_user: bool,
}

impl Permission {
    pub fn name(&self) -> &str {
        &self.info.name
    }
    pub fn package_name(&self) -> &str {
        &self.info.package_name
    }
    pub fn group_name(&self) -> Option<&str> {
        self.info.group.as_deref()
    }
    pub fn protection_level(&self) -> i32 {
        self.info.protection_level
    }
    pub fn protection(&self) -> i32 {
        self.info.protection()
    }
    pub fn protection_flags(&self) -> i32 {
        self.info.protection_flags()
    }
    pub fn is_dynamic(&self) -> bool {
        self.ty == PermissionType::Dynamic
    }
    pub fn is_internal(&self) -> bool {
        self.protection() == PROTECTION_INTERNAL
    }
    pub fn is_normal(&self) -> bool {
        self.protection() == PROTECTION_NORMAL
    }
    pub fn is_runtime(&self) -> bool {
        self.protection() == PROTECTION_DANGEROUS
    }
    pub fn is_signature(&self) -> bool {
        self.protection() == PROTECTION_SIGNATURE
    }
    fn has(&self, f: i32) -> bool {
        self.protection_flags() & f != 0
    }
    pub fn is_app_op(&self) -> bool {
        self.has(PROTECTION_FLAG_APPOP)
    }
    pub fn is_app_predictor(&self) -> bool {
        self.has(PROTECTION_FLAG_APP_PREDICTOR)
    }
    pub fn is_companion(&self) -> bool {
        self.has(PROTECTION_FLAG_COMPANION)
    }
    pub fn is_configurator(&self) -> bool {
        self.has(PROTECTION_FLAG_CONFIGURATOR)
    }
    pub fn is_development(&self) -> bool {
        self.has(PROTECTION_FLAG_DEVELOPMENT)
    }
    pub fn is_incident_report_approver(&self) -> bool {
        self.has(PROTECTION_FLAG_INCIDENT_REPORT_APPROVER)
    }
    pub fn is_installer(&self) -> bool {
        self.has(PROTECTION_FLAG_INSTALLER)
    }
    pub fn is_instant(&self) -> bool {
        self.has(PROTECTION_FLAG_INSTANT)
    }
    pub fn is_known_signer(&self) -> bool {
        self.has(PROTECTION_FLAG_KNOWN_SIGNER)
    }
    pub fn is_module(&self) -> bool {
        self.has(PROTECTION_FLAG_MODULE)
    }
    pub fn is_oem(&self) -> bool {
        self.has(PROTECTION_FLAG_OEM)
    }
    pub fn is_pre23(&self) -> bool {
        self.has(PROTECTION_FLAG_PRE23)
    }
    pub fn is_preinstalled(&self) -> bool {
        self.has(PROTECTION_FLAG_PREINSTALLED)
    }
    pub fn is_privileged(&self) -> bool {
        self.has(PROTECTION_FLAG_PRIVILEGED)
    }
    pub fn is_recents(&self) -> bool {
        self.has(PROTECTION_FLAG_RECENTS)
    }
    pub fn is_role(&self) -> bool {
        self.has(PROTECTION_FLAG_ROLE)
    }
    pub fn is_runtime_only(&self) -> bool {
        self.has(PROTECTION_FLAG_RUNTIME_ONLY)
    }
    pub fn is_setup(&self) -> bool {
        self.has(PROTECTION_FLAG_SETUP)
    }
    pub fn is_system_text_classifier(&self) -> bool {
        self.has(PROTECTION_FLAG_SYSTEM_TEXT_CLASSIFIER)
    }
    pub fn is_vendor_privileged(&self) -> bool {
        self.has(PROTECTION_FLAG_VENDOR_PRIVILEGED)
    }
    pub fn is_verifier(&self) -> bool {
        self.has(PROTECTION_FLAG_VERIFIER)
    }
    pub fn is_hard_restricted(&self) -> bool {
        self.info.is_hard_restricted()
    }
    pub fn is_soft_restricted(&self) -> bool {
        self.info.is_soft_restricted()
    }
    pub fn is_hard_or_soft_restricted(&self) -> bool {
        self.info.is_restricted()
    }
    pub fn is_removed(&self) -> bool {
        self.info.flags & FLAG_REMOVED != 0
    }
    pub fn is_immutably_restricted(&self) -> bool {
        self.info.flags & FLAG_IMMUTABLY_RESTRICTED != 0
    }
    /// `Permission.getGidsForUser`.
    pub fn gids_for_user(&self, user_id: i32) -> Vec<i32> {
        if self.gids_per_user {
            self.gids
                .iter()
                .map(|g| uid::get_uid(user_id, *g))
                .collect()
        } else {
            self.gids.clone()
        }
    }
    /// `Permission.footprint` = `name.length + permissionInfo.calculateFootprint()` (the name counts twice).
    fn footprint(&self) -> usize {
        self.info.name.len() + info_footprint(&self.info)
    }
}

/// Internal record of an added package: the input plus the implicit-permission closure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rec {
    pub pkg: PackageState,
    /// `AndroidPackage.getRequestedPermissions()`: manifest requests + implicit permissions.
    pub requested: BTreeSet<String>,
    /// `AndroidPackage.getImplicitPermissions()`.
    pub implicit: BTreeSet<String>,
}

pub(crate) type FlagMap = BTreeMap<i32, BTreeMap<i32, BTreeMap<String, u32>>>;

/// One flag change, the unit the AppOps side reacts to (`OnPermissionFlagsChangedListener`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagChange {
    pub app_id: i32,
    pub user_id: i32,
    pub permission: String,
    pub old_flags: u32,
    pub new_flags: u32,
}

/// `PackageInstaller.SessionParams` bits consumed at install: restricted-permission allowlist and requested
/// permission states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledParams {
    pub allowlisted_restricted_permissions: Vec<String>,
    /// `PERMISSION_STATE_GRANTED` (1) / `PERMISSION_STATE_DENIED` (2).
    pub permission_states: BTreeMap<String, i32>,
}
pub const PERMISSION_STATE_GRANTED: i32 = 1;
pub const PERMISSION_STATE_DENIED: i32 = 2;

/// `PermissionManager.PermissionState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionState {
    pub granted: bool,
    pub flags: i32,
}

/// `Context.PERMISSION_REQUEST_STATE_*` (android16-qpr2 `Context.java`: GRANTED 0, REQUESTABLE 1, UNREQUESTABLE 2). They were
/// 0/1/2 in the other order: a REQUESTABLE permission read as GRANTED, `Activity.requestPermissions` short-circuited with
/// `granted=true` and nothing was ever asked or granted (found by stage 8).
pub const PERMISSION_REQUEST_STATE_GRANTED: i32 = 0;
pub const PERMISSION_REQUEST_STATE_REQUESTABLE: i32 = 1;
pub const PERMISSION_REQUEST_STATE_UNREQUESTABLE: i32 = 2;

pub const PERMISSION_GRANTED: i32 = 0;
pub const PERMISSION_DENIED: i32 = -1;

/// What the default-grant policy hook asks for one package (`DefaultPermissionGrantPolicy.grantRuntimePermissions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultGrant {
    pub package: String,
    pub permissions: BTreeSet<String>,
    /// Grant `SYSTEM_FIXED` (the user cannot change it).
    pub system_fixed: bool,
    /// Also grant to updated system apps whose update requests more (`ignoreSystemPackage`).
    pub ignore_system_package: bool,
    /// Mark restricted permissions `SYSTEM_EXEMPT` while granting.
    pub whitelist_restricted_permissions: bool,
}

/// A permission the platform holds for one pinned app although the app's manifest does not request it (Rubisco's analogue
/// of what Google's Play services does for Google-signed apps: it answers their account queries without `GET_ACCOUNTS`).
/// The grant applies only while the installed package of that name is signed (currently or in its rotation lineage) by one
/// of `signer_digests` (the same digests [`SigningInfo`] carries: lower-case hex SHA-256), so an app that merely claims the
/// package name gets nothing. It is a pure check-time rule: nothing is written to the permission state, `pm revoke` has
/// nothing to revoke, and it ends when the policy is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedAppGrant {
    pub package: String,
    pub signer_digests: Vec<String>,
    pub permissions: Vec<String>,
}

/// Default grant policy hook (`DefaultPermissionGrantPolicy`). Rubisco's policy is [`NoDefaultGrants`]: nothing is
/// granted until the user (or the integrator) decides.
pub trait DefaultGrants {
    /// Which runtime permissions to pre-grant to `package` for `user`. Called for every installed package by
    /// [`PermissionManager::grant_default_permissions`].
    fn default_grants(&self, package: &PackageState, user_id: i32) -> Vec<DefaultGrant>;
}
/// Grants nothing by default.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDefaultGrants;
impl DefaultGrants for NoDefaultGrants {
    fn default_grants(&self, _p: &PackageState, _u: i32) -> Vec<DefaultGrant> {
        vec![]
    }
}

/// One pending `RequestPermissions` prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingRequest {
    package: String,
    user_id: i32,
    permissions: Vec<String>,
}

/// The user's answer to one permission in a prompt (`PermissionController` semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    /// "Allow" / "While using the app": grant and mark `USER_SET`.
    Grant,
    /// "Only this time": grant as one-time (`ONE_TIME|USER_SET`).
    GrantOneTime,
    /// "Don't allow": revoke, mark `USER_SET`; a second denial (already `USER_SET`) fixes it (`USER_FIXED`).
    Deny,
    /// "Don't allow & don't ask again": revoke, `USER_SET|USER_FIXED`.
    DenyAndDontAskAgain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OneTimeSession {
    package: String,
    user_id: i32,
    deadline_ms: u64,
    revoke_after_killed_delay_ms: u64,
    killed_at_ms: Option<u64>,
}

const UNREQUESTABLE_MASK: u32 =
    pf::RESTRICTION_REVOKED | pf::SYSTEM_FIXED | pf::POLICY_FIXED | pf::USER_FIXED;
const REVIEW_REQUIRED_FLAGS: u32 = pf::LEGACY_GRANTED | pf::IMPLICIT;
const USER_SETTABLE_MASK: u32 = pf::USER_SET
    | pf::USER_FIXED
    | pf::APP_OP_REVOKED
    | pf::ONE_TIME
    | pf::HIBERNATION
    | pf::USER_SELECTED;
const SYSTEM_OR_POLICY_FIXED_MASK: u32 = pf::SYSTEM_FIXED | pf::POLICY_FIXED;

const NO_IMPLICIT_FLAG_PERMISSIONS: &[&str] = &[
    "android.permission.ACCESS_MEDIA_LOCATION",
    "android.permission.ACTIVITY_RECOGNITION",
    "android.permission.READ_MEDIA_AUDIO",
    "android.permission.READ_MEDIA_IMAGES",
    "android.permission.READ_MEDIA_VIDEO",
    "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
];
const NEARBY_DEVICES_PERMISSIONS: &[&str] = &[
    "android.permission.BLUETOOTH_ADVERTISE",
    "android.permission.BLUETOOTH_CONNECT",
    "android.permission.BLUETOOTH_SCAN",
    "android.permission.NEARBY_WIFI_DEVICES",
];
const NOTIFICATIONS_PERMISSIONS: &[&str] = &["android.permission.POST_NOTIFICATIONS"];
const STORAGE_AND_MEDIA_PERMISSIONS: &[&str] = &[
    "android.permission.READ_EXTERNAL_STORAGE",
    "android.permission.WRITE_EXTERNAL_STORAGE",
    "android.permission.READ_MEDIA_AUDIO",
    "android.permission.READ_MEDIA_VIDEO",
    "android.permission.READ_MEDIA_IMAGES",
    "android.permission.ACCESS_MEDIA_LOCATION",
    "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
];
/// `CompatibilityPermissionInfo.COMPAT_PERMS` (order matters: the parser `break`s at the first one the package
/// already targets).
const COMPAT_PERMS: &[(&str, i32)] = &[
    ("android.permission.POST_NOTIFICATIONS", sdk::TIRAMISU),
    ("android.permission.WRITE_EXTERNAL_STORAGE", sdk::DONUT),
    ("android.permission.READ_PHONE_STATE", sdk::DONUT),
];
/// `PermissionService.FULLER_PERMISSIONS`.
pub const FULLER_PERMISSIONS: &[(&str, &str)] = &[
    (
        "android.permission.ACCESS_COARSE_LOCATION",
        "android.permission.ACCESS_FINE_LOCATION",
    ),
    (
        "android.permission.INTERACT_ACROSS_USERS",
        "android.permission.INTERACT_ACROSS_USERS_FULL",
    ),
];
pub fn fuller_permission(p: &str) -> Option<&'static str> {
    FULLER_PERMISSIONS
        .iter()
        .find(|(a, _)| *a == p)
        .map(|(_, b)| *b)
}

/// The permission core. See the module docs.
pub struct PermissionManager {
    cfg: PermissionConfig,
    sys: SystemConfig,
    host: Arc<dyn Host>,
    // ---- external state (what the package manager tells us) ----
    users: BTreeSet<i32>,
    packages: BTreeMap<String, Rec>,
    disabled_system: BTreeMap<String, Rec>,
    known_packages: BTreeMap<KnownPackage, BTreeSet<String>>,
    system_ready: bool,
    is_leanback: bool,
    /// implicit permission -> the source (split) permissions that grant it.
    implicit_to_source: BTreeMap<String, Vec<String>>,
    // ---- system state ----
    permissions: BTreeMap<String, Permission>,
    permission_trees: BTreeMap<String, Permission>,
    permission_groups: BTreeMap<String, PermissionGroupInfo>,
    // ---- user state ----
    flags: FlagMap,
    // ---- change tracking (OnPermissionFlagsChangedListener) ----
    changes: Vec<FlagChange>,
    runtime_changed_uids: BTreeSet<i32>,
    /// uid -> "only notification permissions were revoked"
    runtime_revoked_uids: BTreeMap<i32, bool>,
    gids_changed_uids: BTreeSet<i32>,
    skip_kill: bool,
    kill_reasons: Vec<String>,
    privapp_violations: std::cell::RefCell<BTreeSet<String>>,
    /// Snapshot of the flags before the event being processed (`oldState`), for `isNewPermission` rules.
    eval_old: Option<OldView>,
    installer_of_record: BTreeMap<String, String>,
    /// Permissions held by pinned apps without requesting them ([`PinnedAppGrant`]).
    pinned_app_grants: Vec<PinnedAppGrant>,
    // ---- misc ----
    effects: Vec<Effect>,
    listeners: BTreeSet<WatcherId>,
    next_request_id: u64,
    pending_requests: BTreeMap<u64, PendingRequest>,
    one_time_sessions: Vec<OneTimeSession>,
    auto_revoke_exempted: BTreeSet<(String, i32)>,
    attribution_sources: BTreeMap<u64, i32>,
    /// Diagnostics (`Slog.w`): why something was ignored.
    pub log: Vec<String>,
}

impl PermissionManager {
    pub fn new(sys: SystemConfig, cfg: PermissionConfig, host: Arc<dyn Host>) -> Self {
        let mut implicit_to_source: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for s in &sys.split_permissions {
            for n in &s.new_permissions {
                implicit_to_source
                    .entry(n.clone())
                    .or_default()
                    .push(s.split_permission.clone());
            }
        }
        let is_leanback = sys.has_system_feature("android.software.leanback", 0);
        PermissionManager {
            cfg,
            sys,
            host,
            users: [uid::USER_SYSTEM].into(),
            packages: BTreeMap::new(),
            disabled_system: BTreeMap::new(),
            known_packages: BTreeMap::new(),
            system_ready: false,
            is_leanback,
            implicit_to_source,
            permissions: BTreeMap::new(),
            permission_trees: BTreeMap::new(),
            permission_groups: BTreeMap::new(),
            flags: BTreeMap::new(),
            changes: vec![],
            runtime_changed_uids: BTreeSet::new(),
            runtime_revoked_uids: BTreeMap::new(),
            gids_changed_uids: BTreeSet::new(),
            skip_kill: false,
            kill_reasons: vec![],
            privapp_violations: std::cell::RefCell::new(BTreeSet::new()),
            eval_old: None,
            installer_of_record: BTreeMap::new(),
            pinned_app_grants: vec![],
            effects: vec![],
            listeners: BTreeSet::new(),
            next_request_id: 1,
            pending_requests: BTreeMap::new(),
            one_time_sessions: vec![],
            auto_revoke_exempted: BTreeSet::new(),
            attribution_sources: BTreeMap::new(),
            log: vec![],
        }
    }

    pub fn config(&self) -> &PermissionConfig {
        &self.cfg
    }
    pub fn system_config(&self) -> &SystemConfig {
        &self.sys
    }
    pub fn host(&self) -> &Arc<dyn Host> {
        &self.host
    }

    /// Queued effects, oldest first.
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
    /// Flag changes since the last call (consumed by the AppOps side to keep runtime-permission app op modes in
    /// sync; `Rbperm` does this automatically).
    pub fn take_flag_changes(&mut self) -> Vec<FlagChange> {
        std::mem::take(&mut self.changes)
    }

    // ======================================================================================================
    // external state: users, packages, known packages
    // ======================================================================================================

    pub fn users(&self) -> Vec<i32> {
        self.users.iter().copied().collect()
    }

    /// `onUserAdded`: evaluate every package for the new user and inherit implicit states.
    pub fn add_user(&mut self, user_id: i32) {
        if !self.users.insert(user_id) {
            return;
        }
        self.flags.entry(user_id).or_default();
        let recs: Vec<Rec> = self.packages.values().cloned().collect();
        for r in &recs {
            self.evaluate_all_for_package_and_user(r, user_id, None);
        }
        let app_ids: Vec<i32> = self.app_ids();
        for a in app_ids {
            self.inherit_implicit_permission_states(a, user_id, &OldView::default());
        }
        self.flush();
    }

    /// `onUserRemoved`.
    pub fn remove_user(&mut self, user_id: i32) {
        self.users.remove(&user_id);
        self.flags.remove(&user_id);
        self.flush();
    }

    pub fn set_known_packages(&mut self, kind: KnownPackage, names: &[&str]) {
        self.known_packages
            .insert(kind, names.iter().map(|s| s.to_string()).collect());
    }
    fn is_known(&self, kind: KnownPackage, name: &str) -> bool {
        self.known_packages
            .get(&kind)
            .is_some_and(|s| s.contains(name))
    }
    pub fn set_leanback(&mut self, leanback: bool) {
        self.is_leanback = leanback;
    }

    pub fn is_system_ready(&self) -> bool {
        self.system_ready
    }

    /// `onSystemReady`: fails when privileged permissions were granted to apps outside the allowlist while the
    /// device enforces it (`IllegalStateException`, like the system server crash on a bad image).
    pub fn on_system_ready(&mut self) -> PermResult<()> {
        self.system_ready = true;
        let v = self.privapp_violations.borrow();
        if !v.is_empty() {
            return Err(PermError::IllegalState(format!(
                "Signature|privileged permissions not in privileged permission allowlist: {v:?}"
            )));
        }
        Ok(())
    }
    pub fn privapp_violations(&self) -> BTreeSet<String> {
        self.privapp_violations.borrow().clone()
    }

    fn app_ids(&self) -> Vec<i32> {
        self.packages
            .values()
            .map(|r| r.pkg.app_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    fn recs_in_app(&self, app_id: i32) -> Vec<Rec> {
        self.packages
            .values()
            .filter(|r| r.pkg.app_id == app_id)
            .cloned()
            .collect()
    }
    fn app_id_known(&self, app_id: i32) -> bool {
        self.packages.values().any(|r| r.pkg.app_id == app_id)
    }

    /// Package names (all users) in the app id.
    pub fn packages_for_app_id(&self, app_id: i32) -> Vec<String> {
        self.packages
            .values()
            .filter(|r| r.pkg.app_id == app_id)
            .map(|r| r.pkg.package_name.clone())
            .collect()
    }
    pub fn package_state(&self, name: &str) -> Option<&PackageState> {
        self.packages.get(name).map(|r| &r.pkg)
    }
    pub fn package_names(&self) -> Vec<String> {
        self.packages.keys().cloned().collect()
    }
    /// Effective requested permissions (manifest + implicit) of an added package.
    pub fn requested_permissions(&self, name: &str) -> Vec<String> {
        self.packages
            .get(name)
            .map(|r| r.requested.iter().cloned().collect())
            .unwrap_or_default()
    }
    /// `AndroidPackage.getImplicitPermissions()`.
    pub fn implicit_permissions(&self, name: &str) -> Vec<String> {
        self.packages
            .get(name)
            .map(|r| r.implicit.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Record the *previous* version of an updated system app so privileged grants can fall back to what the
    /// system image granted (`disabledSystemPackageStates`).
    pub fn set_disabled_system_package(&mut self, pkg: PackageState) {
        let rec = self.make_rec(pkg);
        self.disabled_system
            .insert(rec.pkg.package_name.clone(), rec);
    }
    pub fn remove_disabled_system_package(&mut self, name: &str) {
        self.disabled_system.remove(name);
    }

    /// Change the per-user install state (installed / instant) of a package without rescanning.
    pub fn set_package_user_state(&mut self, name: &str, user_id: i32, st: PackageUserState) {
        if let Some(r) = self.packages.get_mut(name) {
            r.pkg.user_states.insert(user_id, st);
        }
    }

    /// Compute the implicit-permission closure like `ParsingPackageUtils.convertCompatPermissions` /
    /// `convertSplitPermissions`.
    fn make_rec(&self, pkg: PackageState) -> Rec {
        let mut requested: BTreeSet<String> = pkg.requested_permissions.iter().cloned().collect();
        let mut implicit = BTreeSet::new();
        for (name, sdk_v) in COMPAT_PERMS {
            if pkg.target_sdk_version >= *sdk_v {
                break;
            }
            if !requested.contains(*name) {
                implicit.insert(name.to_string());
            }
        }
        let manifest_requested: BTreeSet<String> = requested.clone();
        for s in &self.sys.split_permissions {
            if pkg.target_sdk_version >= s.target_sdk
                || !manifest_requested.contains(&s.split_permission)
            {
                continue;
            }
            for n in &s.new_permissions {
                if !manifest_requested.contains(n) {
                    implicit.insert(n.clone());
                }
            }
        }
        requested.extend(implicit.iter().cloned());
        Rec {
            pkg,
            requested,
            implicit,
        }
    }

    // ======================================================================================================
    // package events (AppIdPermissionPolicy.onPackageAdded / onPackageRemoved / onPackageUninstalled ...)
    // ======================================================================================================

    /// A package was added or updated (`onPackageAdded`): its permission declarations are registered, then every
    /// affected permission state is re-evaluated.
    pub fn add_package(&mut self, pkg: PackageState) {
        let app_id = pkg.app_id;
        let name = pkg.package_name.clone();
        let old = OldView {
            flags: self.flags.clone(),
            packages: self.recs_in_app(app_id),
            this_package: self.packages.get(&name).cloned(),
            had_app: self.app_id_known(app_id),
        };
        self.eval_old = Some(old.clone());
        let rec = self.make_rec(pkg);
        self.packages.insert(name.clone(), rec.clone());
        for u in self.users.clone() {
            self.flags.entry(u).or_default();
        }

        let mut changed = BTreeSet::new();
        self.adopt_permissions(&rec, &mut changed);
        self.add_permission_groups(&rec);
        self.add_permissions(&rec, &old, &mut changed);
        self.trim_permissions(&name, &mut changed);
        self.trim_permission_states(app_id);
        for p in &changed {
            self.evaluate_permission_state_for_all_packages(p, None);
        }
        self.evaluate_all_for_package(&rec, Some(&rec));
        for u in self.users.clone() {
            self.inherit_implicit_permission_states(app_id, u, &old);
        }
        self.revoke_permissions_on_package_update(app_id, &old);
        self.eval_old = None;
        self.flush();
    }

    /// The package was removed from the system (`onPackageRemoved`): its declared permissions are trimmed and the
    /// states that depended on them re-evaluated. Its uid's flags are kept only if other packages share the uid.
    pub fn remove_package(&mut self, name: &str) {
        let Some(rec) = self.packages.remove(name) else {
            return;
        };
        let app_id = rec.pkg.app_id;
        let mut changed = BTreeSet::new();
        self.trim_permissions(name, &mut changed);
        if self.app_id_known(app_id) {
            self.trim_permission_states(app_id);
        } else {
            // `onAppIdRemoved`
            for m in self.flags.values_mut() {
                m.remove(&app_id);
            }
        }
        for p in &changed {
            self.evaluate_permission_state_for_all_packages(p, None);
        }
        self.flush();
    }

    /// `onPackageUninstalled(package, user)` (uninstalled for one user but the package stays): runtime
    /// permissions are reset so a reinstall starts clean.
    pub fn uninstall_package_for_user(&mut self, name: &str, user_id: i32) {
        if let Some(r) = self.packages.get_mut(name) {
            r.pkg.user_states.insert(
                user_id,
                PackageUserState {
                    installed: false,
                    instant_app: false,
                },
            );
        }
        self.reset_runtime_permissions(name, user_id);
        self.flush();
    }

    /// `onPackageInstalled` (installed for a user): clears implicit restricted-permission exemptions, applies the
    /// installer's allowlist and requested permission states.
    pub fn package_installed(&mut self, name: &str, user_id: i32, params: &InstalledParams) {
        let Some(rec) = self.packages.get(name).cloned() else {
            return;
        };
        if let Some(r) = self.packages.get_mut(name) {
            r.pkg
                .user_states
                .insert(user_id, PackageUserState::default());
        }
        self.clear_restricted_permission_implicit_exemption(&rec, user_id);
        self.add_allowlisted_restricted_permissions_unchecked(
            &rec,
            &params.allowlisted_restricted_permissions,
            FLAG_PERMISSION_WHITELIST_INSTALLER,
            user_id,
        );
        self.set_requested_permission_states(&rec, user_id, &params.permission_states);
        self.flush();
    }

    // ---- registry maintenance ------------------------------------------------------------------------------

    /// `adoptPermissions`
    fn adopt_permissions(&mut self, rec: &Rec, changed: &mut BTreeSet<String>) {
        for original in &rec.pkg.adopt_permissions {
            // canAdoptPermissions: the original must exist as a system package that is gone (disabled system pkg)
            let can = match self.disabled_system.get(original) {
                Some(d) => d.pkg.is_system && !self.packages.contains_key(original),
                None => false,
            };
            if !can {
                self.log.push(format!(
                    "Unable to adopt permissions from {original} to {}: original not a gone system package",
                    rec.pkg.package_name
                ));
                continue;
            }
            let names: Vec<String> = self
                .permissions
                .iter()
                .filter(|(_, p)| p.package_name() == original)
                .map(|(n, _)| n.clone())
                .collect();
            for n in names {
                let old = self.permissions[&n].clone();
                let mut info = PermissionInfo::default();
                info.name = old.info.name.clone();
                info.package_name = rec.pkg.package_name.clone();
                info.protection_level = old.info.protection_level;
                let new = Permission {
                    info,
                    is_reconciled: false,
                    app_id: 0,
                    ..old
                };
                self.permissions.insert(n.clone(), new);
                changed.insert(n);
            }
        }
    }

    /// `addPermissionGroups`
    fn add_permission_groups(&mut self, rec: &Rec) {
        let is_instant =
            !rec.pkg.user_states.is_empty() && rec.pkg.user_states.values().all(|u| u.instant_app);
        if is_instant {
            self.log.push(format!(
                "Ignoring permission groups declared in instant app {}",
                rec.pkg.package_name
            ));
            return;
        }
        for g in &rec.pkg.permission_groups {
            let mut ng = g.clone();
            ng.package_name = rec.pkg.package_name.clone();
            if let Some(old) = self.permission_groups.get(&ng.name) {
                if old.package_name != ng.package_name {
                    if !rec.pkg.is_system {
                        self.log.push(format!(
                            "Ignoring permission group {} declared in package {}: already declared in {}",
                            ng.name, ng.package_name, old.package_name
                        ));
                        continue;
                    }
                    if self
                        .packages
                        .get(&old.package_name)
                        .is_some_and(|r| r.pkg.is_system)
                    {
                        self.log.push(format!(
                            "Ignoring permission group {} declared in system package {}: already declared in system package {}",
                            ng.name, ng.package_name, old.package_name
                        ));
                        continue;
                    }
                    self.log.push(format!(
                        "Overriding permission group {} with new declaration in system package",
                        ng.name
                    ));
                }
            }
            self.permission_groups.insert(ng.name.clone(), ng);
        }
    }

    /// `findPermissionTree`
    fn find_permission_tree(&self, perm: &str) -> Option<&Permission> {
        self.permission_trees
            .iter()
            .find(|(tn, _)| {
                perm.len() > tn.len()
                    && perm.starts_with(tn.as_str())
                    && perm.as_bytes()[tn.len()] == b'.'
            })
            .map(|(_, p)| p)
    }

    /// `addPermissions`
    fn add_permissions(&mut self, rec: &Rec, old: &OldView, changed: &mut BTreeSet<String>) {
        let is_signing_changed = old
            .this_package
            .as_ref()
            .is_some_and(|o| o.pkg.signing != rec.pkg.signing);
        for dp in &rec.pkg.declared_permissions {
            let mut new_info = dp.info.clone();
            new_info.package_name = rec.pkg.package_name.clone();
            new_info.protection_level = fix_protection_level(new_info.protection_level);
            let name = new_info.name.clone();
            let old_perm = if dp.is_tree {
                self.permission_trees.get(&name).cloned()
            } else {
                self.permissions.get(&name).cloned()
            };
            if let Some(tree) = self.find_permission_tree(&name).cloned() {
                if tree.package_name() != rec.pkg.package_name {
                    self.log.push(format!(
                        "Ignoring permission {name} declared in package {}: base permission tree {} is declared in another package {}",
                        rec.pkg.package_name,
                        tree.name(),
                        tree.package_name()
                    ));
                    continue;
                }
            }
            if let Some(op) = &old_perm {
                if op.package_name() != rec.pkg.package_name {
                    let old_pkg = op.package_name().to_string();
                    if !rec.pkg.is_system {
                        self.log.push(format!(
                            "Ignoring permission {name} declared in package {}: already declared in another package {old_pkg}",
                            rec.pkg.package_name
                        ));
                        continue;
                    }
                    if self.packages.get(&old_pkg).is_some_and(|r| r.pkg.is_system) {
                        self.log.push(format!(
                            "Ignoring permission {name} declared in system package {}: already declared in another system package {old_pkg}",
                            rec.pkg.package_name
                        ));
                        continue;
                    }
                    self.log.push(format!(
                        "Overriding permission {name} with new declaration in system package"
                    ));
                    // clear everyone's flags for it
                    self.clear_permission_flags_everywhere(&name);
                } else if op.is_reconciled {
                    let group_changed = new_info.is_runtime()
                        && new_info.group.is_some()
                        && new_info.group.as_deref() != op.group_name();
                    let protection_changed = (new_info.is_runtime() && !op.is_runtime())
                        || (new_info.protection() == PROTECTION_INTERNAL && !op.is_internal());
                    if group_changed || protection_changed {
                        self.clear_permission_flags_everywhere(&name);
                    }
                }
            }
            let mut gids = vec![];
            let mut per_user = false;
            if !dp.is_tree && rec.pkg.is_system {
                if let Some(e) = self.sys.permissions.get(&name) {
                    if !e.gids.is_empty() {
                        gids = e.gids.clone();
                        per_user = e.per_user;
                    }
                }
            }
            let new_perm = Permission {
                info: new_info,
                is_reconciled: true,
                ty: PermissionType::Manifest,
                app_id: rec.pkg.app_id,
                gids,
                gids_per_user: per_user,
            };
            if dp.is_tree {
                self.permission_trees.insert(name, new_perm);
            } else {
                let is_changed = match &old_perm {
                    None => true,
                    Some(op) => {
                        new_perm.package_name() != op.package_name()
                            || new_perm.protection_level() != op.protection_level()
                            || (op.is_reconciled
                                && ((new_perm.is_signature() && is_signing_changed)
                                    || (new_perm.is_known_signer()
                                        && new_perm.info.known_certs != op.info.known_certs)
                                    || (new_perm.is_runtime()
                                        && new_perm.group_name().is_some()
                                        && new_perm.group_name() != op.group_name())))
                    }
                };
                self.permissions.insert(name.clone(), new_perm);
                if is_changed {
                    changed.insert(name);
                }
            }
        }
    }

    fn clear_permission_flags_everywhere(&mut self, perm: &str) {
        let users = self.users();
        let app_ids = self.app_ids();
        for u in users {
            for a in &app_ids {
                self.set_flags(*a, u, perm, 0);
            }
        }
    }

    /// `trimPermissions`: drop permissions declared by `package_name` that its (new) manifest no longer declares.
    fn trim_permissions(&mut self, package_name: &str, changed: &mut BTreeSet<String>) {
        let rec = self.packages.get(package_name).cloned();
        // packageState != null && androidPackage == null cannot happen: we always have the package
        let disabled = self.disabled_system.get(package_name).cloned();
        let declared_in = |r: &Option<Rec>, name: &str, tree: bool| -> bool {
            r.as_ref().is_some_and(|r| {
                r.pkg
                    .declared_permissions
                    .iter()
                    .any(|d| d.is_tree == tree && d.info.name == name)
            })
        };
        let trees: Vec<String> = self.permission_trees.keys().cloned().collect();
        for tn in trees.into_iter().rev() {
            let owned = self.permission_trees[&tn].package_name() == package_name;
            if owned && !declared_in(&rec, &tn, true) && !declared_in(&disabled, &tn, true) {
                self.permission_trees.remove(&tn);
            }
        }
        let names: Vec<String> = self.permissions.keys().cloned().collect();
        for n in names.into_iter().rev() {
            let updated = self.update_permission_if_dynamic(&self.permissions[&n].clone());
            self.permissions.insert(n.clone(), updated.clone());
            if updated.package_name() == package_name
                && !declared_in(&rec, &n, false)
                && !declared_in(&disabled, &n, false)
            {
                self.clear_permission_flags_everywhere(&n);
                self.permissions.remove(&n);
                changed.insert(n);
            }
        }
    }

    /// `updatePermissionIfDynamic`: re-home a dynamic permission under its tree's package.
    fn update_permission_if_dynamic(&self, p: &Permission) -> Permission {
        if !p.is_dynamic() {
            return p.clone();
        }
        match self.find_permission_tree(p.name()) {
            None => p.clone(),
            Some(tree) => {
                let mut np = p.clone();
                np.info.package_name = tree.package_name().to_string();
                np.app_id = tree.app_id;
                np.is_reconciled = true;
                np
            }
        }
    }

    /// `trimPermissionStates`: forget flags for permissions no package of the uid requests any more.
    fn trim_permission_states(&mut self, app_id: i32) {
        let requested: BTreeSet<String> = self
            .recs_in_app(app_id)
            .iter()
            .flat_map(|r| r.requested.iter().cloned())
            .collect();
        let users = self.users();
        for u in users {
            let existing: Vec<String> = self
                .flags
                .get(&u)
                .and_then(|m| m.get(&app_id))
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            for p in existing.into_iter().rev() {
                if !requested.contains(&p) {
                    self.set_flags(app_id, u, &p, 0);
                }
            }
        }
    }

    // ---- evaluation -------------------------------------------------------------------------------------

    fn evaluate_permission_state_for_all_packages(&mut self, perm: &str, installed: Option<&Rec>) {
        for u in self.users() {
            for a in self.app_ids() {
                let requested = self
                    .recs_in_app(a)
                    .iter()
                    .any(|r| r.requested.contains(perm));
                if requested {
                    self.evaluate_permission_state(a, u, perm, installed);
                }
            }
        }
    }
    fn evaluate_all_for_package(&mut self, rec: &Rec, installed: Option<&Rec>) {
        for u in self.users() {
            self.evaluate_all_for_package_and_user(rec, u, installed);
        }
    }
    fn evaluate_all_for_package_and_user(
        &mut self,
        rec: &Rec,
        user_id: i32,
        installed: Option<&Rec>,
    ) {
        let perms: Vec<String> = rec.requested.iter().cloned().collect();
        for p in perms {
            self.evaluate_permission_state(rec.pkg.app_id, user_id, &p, installed);
        }
    }

    /// `evaluatePermissionState`: the heart of install-time grant decisions.
    fn evaluate_permission_state(
        &mut self,
        app_id: i32,
        user_id: i32,
        name: &str,
        installed: Option<&Rec>,
    ) {
        let recs = self.recs_in_app(app_id);
        let requesting: Vec<&Rec> = recs.iter().filter(|r| r.requested.contains(name)).collect();
        let permission = self.permissions.get(name).cloned();
        let old_flags = self.get_flags(app_id, user_id, name);
        let Some(permission) = permission else {
            if old_flags == 0 {
                self.set_flags(app_id, user_id, name, pf::INSTALL_REVOKED);
            }
            return;
        };

        if permission.is_normal() {
            let was_install_granted = old_flags & pf::INSTALL_GRANTED != 0;
            let was_install_revoked = old_flags & pf::INSTALL_REVOKED != 0;
            let mut new_flags = if was_install_granted || !was_install_revoked {
                pf::INSTALL_GRANTED
            } else {
                let requested_by_installed = installed.is_some_and(|i| i.requested.contains(name));
                let requested_by_system = requesting.iter().any(|r| r.pkg.is_system);
                let is_compat = requesting
                    .iter()
                    .any(|r| is_compatibility_permission_for_package(&r.pkg, name));
                if requested_by_installed || requested_by_system || is_compat {
                    pf::INSTALL_GRANTED
                } else {
                    pf::INSTALL_REVOKED
                }
            };
            if permission.is_app_op() {
                new_flags |= old_flags & (pf::ROLE | pf::USER_SET);
            }
            self.set_flags(app_id, user_id, name, new_flags);
        } else if permission.is_signature() || permission.is_internal() {
            let may_grant_by_privileged = !permission.is_privileged()
                || requesting
                    .iter()
                    .any(|r| self.check_privileged_allowlist_if_needed(&r.pkg, &permission));
            let by_signature = permission.is_signature()
                && requesting
                    .iter()
                    .any(|r| self.should_grant_permission_by_signature(&r.pkg, &permission));
            let by_flags = requesting
                .iter()
                .any(|r| self.should_grant_permission_by_protection_flags(&r.pkg, &permission));
            let mut new_flags = if may_grant_by_privileged && (by_signature || by_flags) {
                pf::PROTECTION_GRANTED
            } else {
                0
            };
            if permission.is_app_op() {
                new_flags |= old_flags & (pf::ROLE | pf::USER_SET);
            }
            if permission.is_development() {
                new_flags |= old_flags & pf::RUNTIME_GRANTED;
            }
            if permission.is_role() {
                new_flags |= old_flags & (pf::ROLE | pf::RUNTIME_GRANTED);
            }
            self.set_flags(app_id, user_id, name, new_flags);
        } else if permission.is_runtime() {
            let mut new_flags = old_flags & pf::MASK_RUNTIME;
            let was_revoked = new_flags != 0 && !pf::is_permission_granted(new_flags);
            let target_sdk = requesting
                .iter()
                .map(|r| r.pkg.target_sdk_version)
                .fold(sdk::CUR_DEVELOPMENT, i32::min);
            if target_sdk < sdk::M {
                if permission.is_runtime_only() {
                    new_flags &= pf::MASK_EXEMPT;
                } else {
                    new_flags |= pf::LEGACY_GRANTED;
                    if was_revoked {
                        new_flags |= pf::APP_OP_REVOKED;
                    }
                    let is_new = self.get_old_flags_for_evaluation(app_id, user_id, name) == 0;
                    if is_new {
                        new_flags |= pf::IMPLICIT;
                    }
                }
            } else {
                let was_granted_by_legacy = new_flags & pf::LEGACY_GRANTED != 0;
                let has_implicit_flag = new_flags & pf::IMPLICIT != 0;
                if was_granted_by_legacy {
                    new_flags &= !pf::LEGACY_GRANTED;
                    if !has_implicit_flag {
                        new_flags |= pf::RUNTIME_GRANTED;
                    }
                }
                let was_granted_by_implicit = new_flags & pf::IMPLICIT_GRANTED != 0;
                let leanback_notifications =
                    self.is_leanback && NOTIFICATIONS_PERMISSIONS.contains(&name);
                let is_implicit_permission = requesting.iter().any(|r| r.implicit.contains(name));
                let sources = self.implicit_to_source.get(name).cloned();
                let any_source_non_runtime = match &sources {
                    Some(s) => s.iter().any(|sn| match self.permissions.get(sn) {
                        Some(sp) => !sp.is_runtime(),
                        None => false, // Android: checkNotNull -> crash; we are lenient
                    }),
                    None => false,
                };
                let should_grant_by_implicit =
                    leanback_notifications || (is_implicit_permission && any_source_non_runtime);
                if should_grant_by_implicit {
                    new_flags |= pf::IMPLICIT_GRANTED;
                    if was_revoked {
                        new_flags |= pf::APP_OP_REVOKED;
                    }
                } else {
                    new_flags &= !pf::IMPLICIT_GRANTED;
                    if (was_granted_by_legacy || was_granted_by_implicit)
                        && new_flags & pf::APP_OP_REVOKED != 0
                    {
                        new_flags &= !(pf::RUNTIME_GRANTED | pf::APP_OP_REVOKED);
                    }
                }
                if !is_implicit_permission && has_implicit_flag {
                    new_flags &= !pf::IMPLICIT;
                    let mut retain_as_nearby = false;
                    if NEARBY_DEVICES_PERMISSIONS.contains(&name) {
                        let bg = self.get_flags(
                            app_id,
                            user_id,
                            "android.permission.ACCESS_BACKGROUND_LOCATION",
                        );
                        retain_as_nearby = pf::is_app_op_granted(bg) && bg & pf::IMPLICIT == 0;
                    }
                    let retain_by_mask = new_flags & SYSTEM_OR_POLICY_FIXED_MASK != 0;
                    if retain_as_nearby || retain_by_mask {
                        if was_granted_by_implicit {
                            new_flags |= pf::RUNTIME_GRANTED;
                        }
                    } else {
                        new_flags &= !(pf::RUNTIME_GRANTED | pf::USER_SET | pf::USER_FIXED);
                    }
                }
            }
            let was_exempt = new_flags & pf::MASK_EXEMPT != 0;
            let was_restricted = new_flags & pf::MASK_RESTRICTED != 0;
            let is_exempt =
                if permission.is_hard_or_soft_restricted() && !was_exempt && !was_restricted {
                    new_flags |= pf::UPGRADE_EXEMPT;
                    true
                } else {
                    was_exempt
                };
            if permission.is_hard_restricted() && !is_exempt {
                new_flags |= pf::RESTRICTION_REVOKED;
            } else {
                new_flags &= !pf::RESTRICTION_REVOKED;
            }
            if permission.is_soft_restricted()
                && !is_exempt
                && !requesting.iter().any(|r| {
                    is_soft_restricted_permission_exempt_for_package(target_sdk, name, &r.pkg)
                })
            {
                new_flags |= pf::SOFT_RESTRICTED;
            } else {
                new_flags &= !pf::SOFT_RESTRICTED;
            }
            self.set_flags(app_id, user_id, name, new_flags);
        } else {
            self.log.push(format!(
                "Unknown protection level {} for permission {name}",
                permission.protection_level()
            ));
        }
    }

    /// `getOldStatePermissionFlags`: the flags before the current event (for "is this permission new to the app").
    fn get_old_flags_for_evaluation(&self, app_id: i32, user_id: i32, name: &str) -> u32 {
        match &self.eval_old {
            Some(v) => v.flag(app_id, user_id, name),
            None => self.get_flags(app_id, user_id, name),
        }
    }

    /// `inheritImplicitPermissionStates`
    fn inherit_implicit_permission_states(&mut self, app_id: i32, user_id: i32, old: &OldView) {
        let recs = self.recs_in_app(app_id);
        let target_sdk = recs
            .iter()
            .map(|r| r.pkg.target_sdk_version)
            .fold(sdk::CUR_DEVELOPMENT, i32::min);
        let implicit: BTreeSet<String> = recs
            .iter()
            .flat_map(|r| r.implicit.iter().cloned())
            .collect();
        for ip in implicit {
            let Some(perm) = self.permissions.get(&ip).cloned() else {
                continue;
            };
            if !perm.is_runtime() {
                continue;
            }
            let old_flags = old.flag(app_id, user_id, &ip);
            if old_flags != 0 {
                continue; // not a new permission
            }
            let Some(sources) = self.implicit_to_source.get(&ip).cloned() else {
                continue;
            };
            let mut new_flags = self.get_flags(app_id, user_id, &ip);
            for sn in sources {
                if !self.permissions.contains_key(&sn) {
                    continue;
                }
                let source_flags = self.get_flags(app_id, user_id, &sn);
                let is_source_granted = pf::is_permission_granted(source_flags);
                let is_new_granted = pf::is_permission_granted(new_flags);
                let granting_new_from_revoke = is_source_granted && !is_new_granted;
                if is_source_granted == is_new_granted || granting_new_from_revoke {
                    if granting_new_from_revoke {
                        new_flags = 0;
                    }
                    new_flags |= source_flags & pf::MASK_RUNTIME;
                }
            }
            if target_sdk >= sdk::M && NO_IMPLICIT_FLAG_PERMISSIONS.contains(&ip.as_str()) {
                new_flags &= !pf::IMPLICIT;
            } else {
                new_flags |= pf::IMPLICIT;
            }
            self.set_flags(app_id, user_id, &ip, new_flags);
        }
    }

    /// `revokePermissionsOnPackageUpdate`
    fn revoke_permissions_on_package_update(&mut self, app_id: i32, old: &OldView) {
        self.revoke_storage_and_media_on_update(app_id, old);
        self.revoke_heart_rate_on_update(app_id);
    }

    fn revoke_storage_and_media_on_update(&mut self, app_id: i32, old: &OldView) {
        if !old.had_app || old.packages.is_empty() {
            return;
        }
        let min_target = |recs: &[Rec]| {
            recs.iter()
                .map(|r| r.pkg.target_sdk_version)
                .fold(sdk::CUR_DEVELOPMENT, i32::min)
        };
        let old_target = min_target(&old.packages);
        let new_recs = self.recs_in_app(app_id);
        let new_target = min_target(&new_recs);
        let downgraded = old_target >= sdk::Q && new_target < sdk::Q;
        let upgraded = old_target < sdk::Q && new_target >= sdk::Q;
        let old_legacy = old
            .packages
            .iter()
            .any(|r| r.pkg.is_request_legacy_external_storage);
        let new_legacy = new_recs
            .iter()
            .any(|r| r.pkg.is_request_legacy_external_storage);
        let newly_legacy = !upgraded && !old_legacy && new_legacy;
        if newly_legacy || downgraded {
            for u in self.users() {
                let perms: Vec<(String, u32)> = self
                    .flags
                    .get(&u)
                    .and_then(|m| m.get(&app_id))
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect())
                    .unwrap_or_default();
                for (p, f) in perms.into_iter().rev() {
                    if STORAGE_AND_MEDIA_PERMISSIONS.contains(&p.as_str())
                        && f & pf::RUNTIME_GRANTED != 0
                    {
                        self.revoke_runtime_permission_internal(app_id, u, &p);
                    }
                }
            }
        }
    }

    fn revoke_heart_rate_on_update(&mut self, app_id: i32) {
        const BODY_SENSORS: &str = "android.permission.BODY_SENSORS";
        const BODY_SENSORS_BG: &str = "android.permission.BODY_SENSORS_BACKGROUND";
        const READ_HEART_RATE: &str = "android.permission.health.READ_HEART_RATE";
        const READ_HEALTH_BG: &str = "android.permission.health.READ_HEALTH_DATA_IN_BACKGROUND";
        let recs = self.recs_in_app(app_id);
        let target_sdk = recs
            .iter()
            .map(|r| r.pkg.target_sdk_version)
            .fold(sdk::CUR_DEVELOPMENT, i32::min);
        if target_sdk >= sdk::BAKLAVA {
            return;
        }
        let req = |p: &str| recs.iter().any(|r| r.requested.contains(p));
        let (bs, hr, bsbg, hbg) = (
            req(BODY_SENSORS),
            req(READ_HEART_RATE),
            req(BODY_SENSORS_BG),
            req(READ_HEALTH_BG),
        );
        for u in self.users() {
            let granted = |s: &Self, p: &str| pf::is_app_op_granted(s.get_flags(app_id, u, p));
            let mut bs_granted = granted(self, BODY_SENSORS);
            if bs && hr {
                let hr_granted = granted(self, READ_HEART_RATE);
                if bs_granted != hr_granted {
                    if bs_granted
                        && self.revoke_runtime_permission_internal(app_id, u, BODY_SENSORS)
                    {
                        bs_granted = false;
                    }
                    if hr_granted {
                        self.revoke_runtime_permission_internal(app_id, u, READ_HEART_RATE);
                    }
                }
            }
            let mut bsbg_granted = granted(self, BODY_SENSORS_BG);
            if bsbg_granted
                && !bs_granted
                && self.revoke_runtime_permission_internal(app_id, u, BODY_SENSORS_BG)
            {
                bsbg_granted = false;
            }
            if bsbg && hbg {
                let hbg_granted = granted(self, READ_HEALTH_BG);
                if bsbg_granted != hbg_granted {
                    if bsbg_granted {
                        self.revoke_runtime_permission_internal(app_id, u, BODY_SENSORS_BG);
                    }
                    if hbg_granted {
                        self.revoke_runtime_permission_internal(app_id, u, READ_HEALTH_BG);
                    }
                }
            }
        }
    }

    /// `AppIdPermissionPolicy.revokeRuntimePermission` (no caller checks).
    fn revoke_runtime_permission_internal(
        &mut self,
        app_id: i32,
        user_id: i32,
        name: &str,
    ) -> bool {
        let mut f = self.get_flags(app_id, user_id, name);
        if f & SYSTEM_OR_POLICY_FIXED_MASK != 0 {
            return false;
        }
        f &= !(pf::RUNTIME_GRANTED | USER_SETTABLE_MASK | pf::PREGRANT | pf::ROLE);
        self.set_flags(app_id, user_id, name, f);
        true
    }

    /// `resetRuntimePermissions(packageName, userId)`
    fn reset_runtime_permissions(&mut self, package_name: &str, user_id: i32) {
        let Some(rec) = self.packages.get(package_name).cloned() else {
            return;
        };
        let app_id = rec.pkg.app_id;
        let recs = self.recs_in_app(app_id);
        for name in rec.requested.iter() {
            let Some(perm) = self.permissions.get(name) else {
                continue;
            };
            if !perm.is_runtime() || perm.is_removed() {
                continue;
            }
            let requested_by_others = recs
                .iter()
                .any(|r| r.pkg.package_name != package_name && r.requested.contains(name));
            if requested_by_others {
                continue;
            }
            let old = self.get_flags(app_id, user_id, name);
            if old & SYSTEM_OR_POLICY_FIXED_MASK != 0 {
                continue;
            }
            let is_system_or_installed = rec.pkg.is_system || rec.pkg.user_state(user_id).installed;
            let mut nf = old;
            nf = if is_system_or_installed && (nf & pf::ROLE != 0 || nf & pf::PREGRANT != 0) {
                nf | pf::RUNTIME_GRANTED
            } else {
                nf & !(pf::RUNTIME_GRANTED | pf::ROLE | pf::PREGRANT)
            };
            nf &= !USER_SETTABLE_MASK;
            if nf & pf::LEGACY_GRANTED != 0 {
                nf |= pf::IMPLICIT;
            }
            self.set_flags(app_id, user_id, name, nf);
        }
    }

    /// `PermissionService.resetRuntimePermissions(androidPackage, userId)`.
    pub fn reset_runtime_permissions_for_package(&mut self, package_name: &str, user_id: i32) {
        self.reset_runtime_permissions(package_name, user_id);
        self.flush();
    }

    /// `resetRuntimePermissionsForUser`.
    pub fn reset_runtime_permissions_for_user(&mut self, user_id: i32) {
        for n in self.package_names() {
            self.reset_runtime_permissions(&n, user_id);
        }
        self.flush();
    }

    fn clear_restricted_permission_implicit_exemption(&mut self, rec: &Rec, user_id: i32) {
        if rec.pkg.is_system {
            return;
        }
        let recs = self.recs_in_app(rec.pkg.app_id);
        for name in rec.requested.clone() {
            let Some(perm) = self.permissions.get(&name).cloned() else {
                continue;
            };
            if !perm.is_hard_or_soft_restricted() {
                continue;
            }
            let requested_by_system = recs
                .iter()
                .any(|r| r.pkg.is_system && r.requested.contains(&name));
            if requested_by_system {
                continue;
            }
            self.update_permission_exempt_flags(
                rec.pkg.app_id,
                user_id,
                &perm,
                pf::UPGRADE_EXEMPT,
                0,
            );
        }
    }

    /// `updatePermissionExemptFlags`
    fn update_permission_exempt_flags(
        &mut self,
        app_id: i32,
        user_id: i32,
        perm: &Permission,
        mask: u32,
        values: u32,
    ) {
        let name = perm.name().to_string();
        let old = self.get_flags(app_id, user_id, &name);
        let mut new = (old & !mask) | (values & mask);
        if old == new {
            return;
        }
        let is_exempt = new & pf::MASK_EXEMPT != 0;
        if perm.is_hard_restricted() && !is_exempt {
            new |= pf::RESTRICTION_REVOKED;
            if pf::is_permission_granted(old) {
                new &= !pf::POLICY_FIXED;
            }
        } else {
            new &= !pf::RESTRICTION_REVOKED;
        }
        let recs = self.recs_in_app(app_id);
        let target = recs
            .iter()
            .filter(|r| r.requested.contains(&name))
            .map(|r| r.pkg.target_sdk_version)
            .fold(sdk::CUR_DEVELOPMENT, i32::min);
        let is_soft = if perm.is_soft_restricted() && !is_exempt {
            !recs.iter().any(|r| {
                r.requested.contains(&name)
                    && is_soft_restricted_permission_exempt_for_package(target, &name, &r.pkg)
            })
        } else {
            false
        };
        if is_soft {
            new |= pf::SOFT_RESTRICTED;
        } else {
            new &= !pf::SOFT_RESTRICTED;
        }
        if old == new {
            return;
        }
        self.set_flags(app_id, user_id, &name, new);
    }

    // ---- grant decisions by protection ------------------------------------------------------------------

    fn recs_by_name(&self, name: &str) -> Option<&Rec> {
        self.packages.get(name)
    }

    /// `shouldGrantPermissionBySignature`
    fn should_grant_permission_by_signature(
        &self,
        pkg: &PackageState,
        permission: &Permission,
    ) -> bool {
        let pkg_sig = &pkg.signing;
        let source = self
            .recs_by_name(permission.package_name())
            .map(|r| &r.pkg.signing);
        let platform = self
            .recs_by_name(PLATFORM_PACKAGE_NAME)
            .map(|r| r.pkg.signing.clone())
            .unwrap_or_default();
        let has_common_signer = source
            .is_some_and(|s| s.has_common_signer_with_capability(pkg_sig, cap::PERMISSION))
            || pkg_sig.has_ancestor_or_self(&platform)
            || platform.check_capability(pkg_sig, cap::PERMISSION);
        if !self.cfg.signature_permission_allowlist_enabled {
            return has_common_signer;
        }
        if !has_common_signer {
            return false;
        }
        if permission.package_name() == PLATFORM_PACKAGE_NAME {
            let requested_by_factory_app = if pkg.is_system {
                if pkg.is_updated_system_app {
                    self.disabled_system
                        .get(&pkg.package_name)
                        .is_some_and(|d| d.requested.contains(permission.name()))
                } else {
                    true
                }
            } else {
                false
            };
            if !(requested_by_factory_app
                || self.signature_allowlist_state(pkg, permission.name()) == Some(true))
            {
                if !self.cfg.debuggable || self.cfg.signature_allowlist_force_enforced {
                    return false;
                }
            }
        }
        true
    }

    /// `getSignaturePermissionAllowlistState`
    fn signature_allowlist_state(&self, pkg: &PackageState, perm: &str) -> Option<bool> {
        let a = &self.sys.permission_allowlist;
        let n = pkg.package_name.as_str();
        if pkg.is_vendor || pkg.is_odm {
            a.vendor_signature_app_state(n, perm)
        } else if pkg.is_product {
            a.product_signature_app_state(n, perm)
        } else if pkg.is_system_ext {
            a.system_ext_signature_app_state(n, perm)
        } else {
            a.apex_signature_app_state(n, perm)
                .or_else(|| a.product_signature_app_state(n, perm))
                .or_else(|| a.vendor_signature_app_state(n, perm))
                .or_else(|| a.system_ext_signature_app_state(n, perm))
                .or_else(|| a.signature_app_state(n, perm))
        }
    }

    /// `getPrivilegedPermissionAllowlistState`
    fn privileged_allowlist_state(&self, pkg: &PackageState, perm: &str) -> Option<bool> {
        let a = &self.sys.permission_allowlist;
        let n = pkg.package_name.as_str();
        if pkg.is_vendor || pkg.is_odm {
            a.vendor_privileged_app_state(n, perm)
        } else if pkg.is_product {
            a.product_privileged_app_state(n, perm)
        } else if pkg.is_system_ext {
            a.system_ext_privileged_app_state(n, perm)
        } else if let Some(m) = &pkg.apex_module_name {
            let non_apex = a.privileged_app_state(n, perm);
            a.apex_privileged_app_state(m, n, perm).or(non_apex)
        } else {
            a.privileged_app_state(n, perm)
        }
    }

    /// `checkPrivilegedPermissionAllowlistIfNeeded`
    fn check_privileged_allowlist_if_needed(
        &self,
        pkg: &PackageState,
        permission: &Permission,
    ) -> bool {
        if self.cfg.privapp_enforcement == PrivappEnforcement::Disable {
            return true;
        }
        if pkg.package_name == PLATFORM_PACKAGE_NAME {
            return true;
        }
        if !(pkg.is_system && pkg.is_privileged) {
            return true;
        }
        if !self
            .cfg
            .privileged_allowlist_source_packages
            .contains(permission.package_name())
        {
            return true;
        }
        if let Some(s) = self.privileged_allowlist_state(pkg, permission.name()) {
            return s;
        }
        if pkg.is_updated_system_app {
            return true;
        }
        if !self.system_ready && !pkg.is_apk_in_updated_apex {
            // `Privileged permission ... not in privileged permission allowlist`
            if self.cfg.privapp_enforcement == PrivappEnforcement::Enforce {
                self.privapp_violations.borrow_mut().insert(format!(
                    "{} ({}): {}",
                    pkg.package_name,
                    pkg.path,
                    permission.name()
                ));
            }
        }
        self.cfg.privapp_enforcement != PrivappEnforcement::Enforce
    }

    /// `shouldGrantPermissionByProtectionFlags`
    fn should_grant_permission_by_protection_flags(
        &self,
        pkg: &PackageState,
        permission: &Permission,
    ) -> bool {
        let name = pkg.package_name.as_str();
        if (permission.is_privileged() || permission.is_oem()) && pkg.is_system {
            let should_grant = if pkg.is_updated_system_app {
                match self.disabled_system.get(name) {
                    Some(d) => {
                        d.requested.contains(permission.name())
                            && self.should_grant_privileged_or_oem(&d.pkg, permission)
                    }
                    None => false,
                }
            } else {
                self.should_grant_privileged_or_oem(pkg, permission)
            };
            if should_grant {
                return true;
            }
        }
        if permission.is_pre23() && pkg.target_sdk_version < sdk::M {
            return true;
        }
        if permission.is_installer()
            && (self.is_known(KnownPackage::Installer, name)
                || self.is_known(KnownPackage::PermissionController, name))
        {
            return true;
        }
        if permission.is_verifier() && self.is_known(KnownPackage::Verifier, name) {
            return true;
        }
        if permission.is_preinstalled() && pkg.is_system {
            return true;
        }
        if permission.is_known_signer()
            && pkg
                .signing
                .has_ancestor_or_self_with_digest(&permission.info.known_certs)
        {
            return true;
        }
        if permission.is_setup() && self.is_known(KnownPackage::SetupWizard, name) {
            return true;
        }
        if permission.is_system_text_classifier()
            && self.is_known(KnownPackage::SystemTextClassifier, name)
        {
            return true;
        }
        if permission.is_configurator() && self.is_known(KnownPackage::Configurator, name) {
            return true;
        }
        if permission.is_incident_report_approver()
            && self.is_known(KnownPackage::IncidentReportApprover, name)
        {
            return true;
        }
        if permission.is_app_predictor() && self.is_known(KnownPackage::AppPredictor, name) {
            return true;
        }
        if permission.is_companion() && self.is_known(KnownPackage::Companion, name) {
            return true;
        }
        if permission.is_recents() && self.is_known(KnownPackage::Recents, name) {
            return true;
        }
        // MANAGE_DOCUMENTS is `signature|role` (the role controller of a real system gives it to the file picker); this system has no role controller
        // and the image's picker (DocumentsUIGoogle) is signed with Google's own key, so the permission goes to the picker by name
        if permission.is_role() && permission.name() == "android.permission.MANAGE_DOCUMENTS" && self.is_known(KnownPackage::Documenter, name) {
            return true;
        }
        if permission.is_module() && pkg.apex_module_name.is_some() {
            return true;
        }
        false
    }

    /// `shouldGrantPrivilegedOrOemPermission`
    fn should_grant_privileged_or_oem(&self, pkg: &PackageState, permission: &Permission) -> bool {
        if permission.is_privileged() {
            if pkg.is_privileged {
                if (pkg.is_vendor || pkg.is_odm) && !permission.is_vendor_privileged() {
                    return false;
                }
                return true;
            }
        } else if permission.is_oem() && pkg.is_oem {
            // checkNotNull: an OEM permission requested by an oem app must be explicitly allowlisted either way
            return self
                .sys
                .permission_allowlist
                .oem_app_state(&pkg.package_name, permission.name())
                .unwrap_or(false);
        }
        false
    }

    // ======================================================================================================
    // flag storage
    // ======================================================================================================

    fn get_flags(&self, app_id: i32, user_id: i32, name: &str) -> u32 {
        self.flags
            .get(&user_id)
            .and_then(|m| m.get(&app_id))
            .and_then(|m| m.get(name))
            .copied()
            .unwrap_or(0)
    }

    /// `setPermissionFlags` / `updatePermissionFlags` core: returns whether anything changed.
    fn set_flags(&mut self, app_id: i32, user_id: i32, name: &str, flags: u32) -> bool {
        self.update_flags_masked(app_id, user_id, name, pf::MASK_ALL, flags)
    }

    fn update_flags_masked(
        &mut self,
        app_id: i32,
        user_id: i32,
        name: &str,
        mask: u32,
        values: u32,
    ) -> bool {
        if !self.users.contains(&user_id) {
            self.log.push(format!(
                "Unable to update permission flags for missing user {user_id}"
            ));
            return false;
        }
        let old = self.get_flags(app_id, user_id, name);
        let new = (old & !mask) | (values & mask);
        if old == new {
            return false;
        }
        let per_app = self
            .flags
            .entry(user_id)
            .or_default()
            .entry(app_id)
            .or_default();
        if new == 0 {
            per_app.remove(name);
            if per_app.is_empty() {
                self.flags.get_mut(&user_id).unwrap().remove(&app_id);
            }
        } else {
            per_app.insert(name.to_string(), new);
        }
        self.on_flags_changed(app_id, user_id, name, old, new);
        true
    }

    /// `PermissionService.OnPermissionFlagsChangedListener.onDevicePermissionFlagsChanged`.
    fn on_flags_changed(&mut self, app_id: i32, user_id: i32, name: &str, old: u32, new: u32) {
        self.changes.push(FlagChange {
            app_id,
            user_id,
            permission: name.to_string(),
            old_flags: old,
            new_flags: new,
        });
        let uid = uid::get_uid(user_id, app_id);
        let Some(perm) = self.permissions.get(name) else {
            return;
        };
        let was = pf::is_permission_granted(old);
        let is = pf::is_permission_granted(new);
        if perm.is_runtime() {
            if was && !is {
                let only_notifications = NOTIFICATIONS_PERMISSIONS.contains(&name)
                    && *self.runtime_revoked_uids.get(&uid).unwrap_or(&true);
                self.runtime_revoked_uids.insert(uid, only_notifications);
            }
            self.runtime_changed_uids.insert(uid);
        }
        if !perm.gids.is_empty() && was != is {
            self.gids_changed_uids.insert(uid);
        }
    }

    /// `onStateMutated`: turn the accumulated changes into effects.
    pub(crate) fn flush(&mut self) {
        let uids: Vec<i32> = std::mem::take(&mut self.runtime_changed_uids)
            .into_iter()
            .collect();
        for uid in uids {
            for l in self.listeners.clone() {
                self.effects.push(Effect::PermissionsChanged {
                    listener: l,
                    uid,
                    device_id: "default:0".into(),
                });
            }
        }
        let revoked = std::mem::take(&mut self.runtime_revoked_uids);
        if !self.skip_kill {
            let reason = if self.kill_reasons.is_empty() {
                "permissions revoked".to_string()
            } else {
                self.kill_reasons.join(", ")
            };
            for (uid, only_notif) in revoked {
                if only_notif && self.host.is_app_backup_running(uid) {
                    continue;
                }
                self.effects.push(Effect::KillUid {
                    uid,
                    reason: reason.clone(),
                });
            }
        }
        for uid in std::mem::take(&mut self.gids_changed_uids) {
            self.effects.push(Effect::KillUid {
                uid,
                reason: "permission grant or revoke changed gids".into(),
            });
        }
        self.skip_kill = false;
        self.kill_reasons.clear();
    }

    // ======================================================================================================
    // queries: registry
    // ======================================================================================================

    pub fn get_permission(&self, name: &str) -> Option<&Permission> {
        self.permissions.get(name)
    }
    pub fn get_all_permissions(&self) -> Vec<&Permission> {
        self.permissions.values().collect()
    }
    pub fn permission_trees(&self) -> Vec<&Permission> {
        self.permission_trees.values().collect()
    }

    fn generate_permission_info(&self, p: &Permission, target_sdk: i32) -> PermissionInfo {
        let mut i = p.info.clone();
        i.flags |= FLAG_INSTALLED;
        if target_sdk < 26 {
            let prot = p.protection();
            if prot != PROTECTION_SIGNATURE {
                i.protection_level = prot;
            }
        }
        i
    }

    /// `getPermissionInfo(name, flags, opPackageName)`: `target_sdk_of_caller` follows the real rule (root, system
    /// and shell see the current-development view; unknown callers too).
    pub fn get_permission_info(
        &self,
        name: &str,
        caller: Caller,
        op_package: Option<&str>,
    ) -> Option<PermissionInfo> {
        let p = self.permissions.get(name)?;
        let app = uid::get_app_id(caller.uid);
        let target = if app == uid::ROOT_UID || app == uid::SYSTEM_UID || app == uid::SHELL_UID {
            sdk::CUR_DEVELOPMENT
        } else {
            op_package
                .and_then(|n| self.packages.get(n))
                .map_or(sdk::CUR_DEVELOPMENT, |r| r.pkg.target_sdk_version)
        };
        Some(self.generate_permission_info(p, target))
    }

    pub fn get_all_permission_groups(&self) -> Vec<PermissionGroupInfo> {
        self.permission_groups.values().cloned().collect()
    }
    pub fn get_permission_group_info(&self, name: &str) -> Option<PermissionGroupInfo> {
        self.permission_groups.get(name).cloned()
    }
    /// `queryPermissionsByGroup`: `None` when `group` is given but unknown. With `group == None` returns the
    /// permissions without a group.
    pub fn query_permissions_by_group(&self, group: Option<&str>) -> Option<Vec<PermissionInfo>> {
        if let Some(g) = group {
            if !self.permission_groups.contains_key(g) {
                return None;
            }
        }
        Some(
            self.permissions
                .values()
                .filter(|p| p.group_name() == group)
                .map(|p| self.generate_permission_info(p, sdk::CUR_DEVELOPMENT))
                .collect(),
        )
    }
    pub fn get_all_permissions_with_protection(&self, protection: i32) -> Vec<PermissionInfo> {
        self.permissions
            .values()
            .filter(|p| p.protection() == protection)
            .map(|p| self.generate_permission_info(p, sdk::CUR_DEVELOPMENT))
            .collect()
    }
    pub fn get_all_permissions_with_protection_flags(&self, flags: i32) -> Vec<PermissionInfo> {
        self.permissions
            .values()
            .filter(|p| p.protection_flags() & flags == flags)
            .map(|p| self.generate_permission_info(p, sdk::CUR_DEVELOPMENT))
            .collect()
    }
    pub fn get_installed_permissions(&self, package: &str) -> BTreeSet<String> {
        self.permissions
            .values()
            .filter(|p| p.package_name() == package)
            .map(|p| p.name().to_string())
            .collect()
    }
    pub fn get_permission_gids(&self, name: &str, user_id: i32) -> Vec<i32> {
        self.permissions
            .get(name)
            .map(|p| p.gids_for_user(user_id))
            .unwrap_or_default()
    }
    /// `getSplitPermissions`.
    pub fn get_split_permissions(&self) -> Vec<SplitPermissionInfo> {
        self.sys.split_permissions.clone()
    }
    /// `getAppOpPermissionPackages`.
    pub fn get_app_op_permission_packages(&self, permission: &str) -> Vec<String> {
        match self.permissions.get(permission) {
            Some(p) if p.is_app_op() => self
                .packages
                .values()
                .filter(|r| r.requested.contains(permission))
                .map(|r| r.pkg.package_name.clone())
                .collect(),
            _ => vec![],
        }
    }
    pub fn get_all_app_op_permission_packages(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut m: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for r in self.packages.values() {
            for p in &r.requested {
                if self.permissions.get(p).is_some_and(|p| p.is_app_op()) {
                    m.entry(p.clone())
                        .or_default()
                        .insert(r.pkg.package_name.clone());
                }
            }
        }
        m
    }

    // ---- dynamic permissions ----------------------------------------------------------------------------

    fn caller_user_check(
        &self,
        caller: Caller,
        user_id: i32,
        full: bool,
        shell_restriction: bool,
        msg: &str,
    ) -> PermResult<()> {
        if user_id < 0 {
            return Err(PermError::IllegalArgument(format!(
                "userId {user_id} is invalid"
            )));
        }
        let cu = uid::get_user_id(caller.uid);
        if user_id != cu {
            let p = if full {
                "android.permission.INTERACT_ACROSS_USERS_FULL"
            } else {
                "android.permission.INTERACT_ACROSS_USERS"
            };
            if !self.check_calling_or_self_permission(caller, p) {
                return Err(PermError::Security(format!(
                    "{msg}: Neither user {} nor current process has {p} to access user {user_id}",
                    caller.uid
                )));
            }
        }
        if shell_restriction
            && uid::get_app_id(caller.uid) == uid::SHELL_UID
            && self
                .host
                .has_user_restriction("no_debugging_features", user_id)
        {
            return Err(PermError::Security(format!(
                "{msg}: Shell is disallowed to access user {user_id}"
            )));
        }
        Ok(())
    }

    fn enforce_any_permission(&self, caller: Caller, msg: &str, perms: &[&str]) -> PermResult<()> {
        if perms
            .iter()
            .any(|p| self.check_calling_or_self_permission(caller, p))
        {
            Ok(())
        } else {
            Err(PermError::Security(format!(
                "{msg}: Neither user {} nor current process has any of {}",
                caller.uid,
                perms.join(", ")
            )))
        }
    }

    fn get_and_enforce_permission_tree(
        &self,
        caller: Caller,
        name: &str,
    ) -> PermResult<Permission> {
        if let Some(t) = self.find_permission_tree(name) {
            if t.app_id == uid::get_app_id(caller.uid) {
                return Ok(t.clone());
            }
        }
        Err(PermError::Security(format!(
            "Calling UID {} is not allowed to add to or remove from the permission tree",
            caller.uid
        )))
    }

    /// `addPermission(info, async)`: add a dynamic permission under a tree owned by the caller. Returns `true`
    /// when the permission is new.
    pub fn add_permission(
        &mut self,
        caller: Caller,
        mut info: PermissionInfo,
        _async: bool,
    ) -> PermResult<bool> {
        if info.name.is_empty() {
            return Err(PermError::NullPointer(
                "permissionName cannot be null".into(),
            ));
        }
        if self.is_uid_instant_app(caller.uid) {
            return Err(PermError::Security(
                "Instant apps cannot add permissions".into(),
            ));
        }
        if info.label.is_none() {
            return Err(PermError::Security(
                "Label must be specified in permission".into(),
            ));
        }
        let tree = self.get_and_enforce_permission_tree(caller, &info.name)?;
        if tree.app_id != uid::SYSTEM_UID {
            let footprint: usize = self
                .permissions
                .values()
                .filter(|p| p.app_id == tree.app_id)
                .map(|p| p.footprint())
                .sum();
            if footprint + info_footprint(&info) > MAX_PERMISSION_TREE_FOOTPRINT {
                return Err(PermError::Security(
                    "Permission tree size cap exceeded".into(),
                ));
            }
        }
        let old = self.permissions.get(&info.name).cloned();
        if let Some(o) = &old {
            if !o.is_dynamic() {
                return Err(PermError::Security(format!(
                    "Not allowed to modify non-dynamic permission {}",
                    info.name
                )));
            }
        }
        info.package_name = tree.package_name().to_string();
        info.protection_level = fix_protection_level(info.protection_level);
        let name = info.name.clone();
        self.permissions.insert(
            name.clone(),
            Permission {
                info,
                is_reconciled: true,
                ty: PermissionType::Dynamic,
                app_id: tree.app_id,
                gids: vec![],
                gids_per_user: false,
            },
        );
        // a new/changed definition may change the evaluation of packages already requesting it
        self.evaluate_permission_state_for_all_packages(&name, None);
        self.flush();
        Ok(old.is_none())
    }

    /// `removePermission(name)`.
    pub fn remove_permission(&mut self, caller: Caller, name: &str) -> PermResult<()> {
        if self.is_uid_instant_app(caller.uid) {
            return Err(PermError::Security(
                "Instant applications don't have access to this method".into(),
            ));
        }
        self.get_and_enforce_permission_tree(caller, name)?;
        let Some(p) = self.permissions.get(name) else {
            return Ok(());
        };
        if !p.is_dynamic() {
            return Err(PermError::Security(format!(
                "Not allowed to modify non-dynamic permission {name}"
            )));
        }
        self.permissions.remove(name);
        self.evaluate_permission_state_for_all_packages(name, None);
        self.flush();
        Ok(())
    }

    fn is_uid_instant_app(&self, u: i32) -> bool {
        let app = uid::get_app_id(u);
        let user = uid::get_user_id(u);
        let recs = self.recs_in_app(app);
        !recs.is_empty() && recs.iter().all(|r| r.pkg.user_state(user).instant_app)
    }

    // ======================================================================================================
    // checks
    // ======================================================================================================

    fn is_single_permission_granted(
        &self,
        app_id: i32,
        user_id: i32,
        instant_app: bool,
        name: &str,
    ) -> bool {
        let f = self.get_flags(app_id, user_id, name);
        if !pf::is_permission_granted(f) {
            return false;
        }
        if instant_app {
            return self.permissions.get(name).is_some_and(|p| p.is_instant());
        }
        true
    }

    /// Replaces the [`PinnedAppGrant`] list (empty = none).
    pub fn set_pinned_app_grants(&mut self, grants: Vec<PinnedAppGrant>) {
        self.pinned_app_grants = grants;
    }

    fn is_pinned_app_grant(&self, pkg: &PackageState, name: &str) -> bool {
        self.pinned_app_grants.iter().any(|g| {
            g.package == pkg.package_name
                && g.permissions.iter().any(|p| p == name)
                && g.signer_digests.iter().any(|d| {
                    pkg.signing.signatures.contains(d) || pkg.signing.past_signing_certificates.iter().any(|(p, _)| p == d)
                })
        })
    }

    fn is_permission_granted_for(&self, pkg: &PackageState, user_id: i32, name: &str) -> bool {
        if self.is_pinned_app_grant(pkg, name) {
            return true;
        }
        let instant = pkg.user_state(user_id).instant_app;
        if self.is_single_permission_granted(pkg.app_id, user_id, instant, name) {
            return true;
        }
        if let Some(fuller) = fuller_permission(name) {
            if self.is_single_permission_granted(pkg.app_id, user_id, instant, fuller) {
                return true;
            }
        }
        false
    }

    /// `checkUidPermission(uid, permission)`: `PERMISSION_GRANTED` (0) or `PERMISSION_DENIED` (-1).
    pub fn check_uid_permission(&self, uid_: i32, name: &str) -> i32 {
        // `UiAutomation.adoptShellPermissionIdentity` (the shell's delegate): the delegate uid is judged as the shell for these permissions
        if shell_delegate::applies(uid_, name) {
            let r = self.check_uid_permission_plain(SHELL_UID, name);
            if r != PERMISSION_GRANTED {
                eprintln!("rbperm: shell delegate: uid {uid_} asked for {name}: the shell itself does not hold it");
            }
            return r;
        }
        self.check_uid_permission_plain(uid_, name)
    }

    fn check_uid_permission_plain(&self, uid_: i32, name: &str) -> i32 {
        let user = uid::get_user_id(uid_);
        if !self.users.contains(&user) {
            return PERMISSION_DENIED;
        }
        let app = uid::get_app_id(uid_);
        if let Some(r) = self.packages.values().find(|r| r.pkg.app_id == app) {
            return if self.is_permission_granted_for(&r.pkg, user, name) {
                PERMISSION_GRANTED
            } else {
                PERMISSION_DENIED
            };
        }
        // a uid without packages: `systemConfig.systemPermissions[uid]` (raw uid, as in Android)
        if let Some(set) = self.sys.system_permissions.get(&uid_) {
            if set.contains(name) || fuller_permission(name).is_some_and(|f| set.contains(f)) {
                return PERMISSION_GRANTED;
            }
        }
        PERMISSION_DENIED
    }

    /// `checkPermission(packageName, permission, userId)`.
    pub fn check_permission(&self, package: &str, name: &str, user_id: i32) -> i32 {
        if !self.users.contains(&user_id) {
            return PERMISSION_DENIED;
        }
        if let Some(r) = self.packages.get(package) {
            if shell_delegate::applies(user_id * 100_000 + r.pkg.app_id, name) {
                return self.check_uid_permission_plain(SHELL_UID, name);
            }
        }
        match self.packages.get(package) {
            Some(r) if self.is_permission_granted_for(&r.pkg, user_id, name) => PERMISSION_GRANTED,
            _ => PERMISSION_DENIED,
        }
    }

    /// `Context.checkPermission(permission, pid, uid)` -> `ActivityManager.checkComponentPermission`: root and system
    /// are granted everything, isolated processes nothing, our own pid everything; a `None` permission is granted.
    pub fn check_component_permission(&self, name: Option<&str>, pid: i32, uid_: i32) -> i32 {
        if pid == self.cfg.my_pid {
            return PERMISSION_GRANTED;
        }
        let app = uid::get_app_id(uid_);
        if app == uid::ROOT_UID || app == uid::SYSTEM_UID {
            return PERMISSION_GRANTED;
        }
        if uid::is_isolated(uid_) {
            return PERMISSION_DENIED;
        }
        match name {
            None => PERMISSION_GRANTED,
            Some(n) => self.check_uid_permission(uid_, n),
        }
    }

    /// `Context.checkCallingOrSelfPermission`.
    pub fn check_calling_or_self_permission(&self, caller: Caller, name: &str) -> bool {
        self.check_component_permission(Some(name), caller.pid, caller.uid) == PERMISSION_GRANTED
    }

    /// `getGrantedPermissions(package, user)`.
    pub fn get_granted_permissions(&self, package: &str, user_id: i32) -> BTreeSet<String> {
        let Some(r) = self.packages.get(package) else {
            return BTreeSet::new();
        };
        let Some(m) = self.flags.get(&user_id).and_then(|m| m.get(&r.pkg.app_id)) else {
            return BTreeSet::new();
        };
        m.keys()
            .filter(|p| self.is_permission_granted_for(&r.pkg, user_id, p))
            .cloned()
            .collect()
    }

    /// `getGidsForUid(uid)`: global gids plus the gids of every granted permission. Never empty-handed: a uid
    /// without state still gets the global gids.
    pub fn get_gids_for_uid(&self, uid_: i32) -> Vec<i32> {
        let app = uid::get_app_id(uid_);
        let user = uid::get_user_id(uid_);
        let mut gids = self.sys.global_gids.clone();
        let Some(m) = self.flags.get(&user).and_then(|m| m.get(&app)) else {
            return gids;
        };
        for (p, f) in m {
            if !pf::is_permission_granted(*f) {
                continue;
            }
            if let Some(perm) = self.permissions.get(p) {
                for g in perm.gids_for_user(user) {
                    if !gids.contains(&g) {
                        gids.push(g);
                    }
                }
            }
        }
        gids
    }

    /// `PackageManager.getPackageGids(package, user)`; empty when the package is unknown or not installed for the
    /// user.
    pub fn get_package_gids(&self, package: &str, user_id: i32) -> Vec<i32> {
        match self.packages.get(package) {
            Some(r) if r.pkg.user_state(user_id).installed => {
                self.get_gids_for_uid(uid::get_uid(user_id, r.pkg.app_id))
            }
            _ => vec![],
        }
    }

    /// `getPermissionFlags(package, permission, user)` as `FLAG_PERMISSION_*` API flags.
    pub fn get_permission_flags(
        &self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
    ) -> PermResult<i32> {
        if !self.users.contains(&user_id) {
            return Ok(0);
        }
        self.caller_user_check(caller, user_id, true, false, "getPermissionFlags")?;
        self.enforce_any_permission(
            caller,
            "getPermissionFlags",
            &[
                "android.permission.GRANT_RUNTIME_PERMISSIONS",
                "android.permission.REVOKE_RUNTIME_PERMISSIONS",
                "android.permission.GET_RUNTIME_PERMISSIONS",
            ],
        )?;
        let Some(r) = self.packages.get(package) else {
            return Ok(0);
        };
        if !self.permissions.contains_key(name) {
            return Ok(0);
        }
        Ok(pf::to_api_flags(self.get_flags(
            r.pkg.app_id,
            user_id,
            name,
        )))
    }

    /// `getAllPermissionStates(package, user)`.
    pub fn get_all_permission_states(
        &self,
        caller: Caller,
        package: &str,
        user_id: i32,
    ) -> PermResult<BTreeMap<String, PermissionState>> {
        if !self.users.contains(&user_id) {
            return Ok(BTreeMap::new());
        }
        self.caller_user_check(caller, user_id, true, false, "getAllPermissionStates")?;
        self.enforce_any_permission(
            caller,
            "getAllPermissionStates",
            &[
                "android.permission.GRANT_RUNTIME_PERMISSIONS",
                "android.permission.REVOKE_RUNTIME_PERMISSIONS",
                "android.permission.GET_RUNTIME_PERMISSIONS",
            ],
        )?;
        let Some(r) = self.packages.get(package) else {
            return Ok(BTreeMap::new());
        };
        let mut out = BTreeMap::new();
        if let Some(m) = self.flags.get(&user_id).and_then(|m| m.get(&r.pkg.app_id)) {
            for (p, f) in m {
                out.insert(
                    p.clone(),
                    PermissionState {
                        granted: self.is_permission_granted_for(&r.pkg, user_id, p),
                        flags: pf::to_api_flags(*f),
                    },
                );
            }
        }
        Ok(out)
    }

    /// `isPermissionRevokedByPolicy`.
    pub fn is_permission_revoked_by_policy(
        &self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
    ) -> PermResult<bool> {
        if !self.users.contains(&user_id) {
            return Ok(false);
        }
        self.caller_user_check(caller, user_id, true, false, "isPermissionRevokedByPolicy")?;
        let Some(r) = self.packages.get(package) else {
            return Ok(false);
        };
        if self.is_permission_granted_for(&r.pkg, user_id, name) {
            return Ok(false);
        }
        Ok(self.get_flags(r.pkg.app_id, user_id, name) & pf::POLICY_FIXED != 0)
    }

    /// `isPermissionsReviewRequired(package, user)`: a legacy app with a permission still under review.
    pub fn is_permissions_review_required(&self, package: &str, user_id: i32) -> bool {
        let Some(r) = self.packages.get(package) else {
            return false;
        };
        self.flags
            .get(&user_id)
            .and_then(|m| m.get(&r.pkg.app_id))
            .is_some_and(|m| {
                m.values().any(|f| {
                    f & REVIEW_REQUIRED_FLAGS == REVIEW_REQUIRED_FLAGS
                        || (f & pf::LEGACY_GRANTED != 0 && f & pf::IMPLICIT != 0)
                })
            })
    }

    /// `shouldShowRequestPermissionRationale`.
    pub fn should_show_request_permission_rationale(
        &self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
    ) -> PermResult<bool> {
        if !self.users.contains(&user_id) {
            return Ok(false);
        }
        self.caller_user_check(
            caller,
            user_id,
            true,
            false,
            "shouldShowRequestPermissionRationale",
        )?;
        let Some(r) = self.packages.get(package) else {
            return Ok(false);
        };
        if uid::get_app_id(caller.uid) != r.pkg.app_id {
            return Ok(false);
        }
        if self.is_permission_granted_for(&r.pkg, user_id, name) {
            return Ok(false);
        }
        let flags = self.get_flags(r.pkg.app_id, user_id, name);
        if flags & UNREQUESTABLE_MASK != 0 {
            return Ok(false);
        }
        if name == "android.permission.ACCESS_BACKGROUND_LOCATION"
            && self.host.is_compat_change_enabled(
                "BACKGROUND_RATIONALE_CHANGE_ID",
                package,
                user_id,
            )
        {
            return Ok(true);
        }
        Ok(flags & pf::USER_SET != 0)
    }

    /// `getPermissionRequestState(package, permission)`: whether the *calling* app could still be shown a prompt.
    pub fn get_permission_request_state(&self, caller: Caller, package: &str, name: &str) -> i32 {
        if self.check_component_permission(Some(name), caller.pid, caller.uid) == PERMISSION_GRANTED
        {
            return PERMISSION_REQUEST_STATE_GRANTED;
        }
        let app = uid::get_app_id(caller.uid);
        let user = uid::get_user_id(caller.uid);
        let Some(r) = self.packages.get(package) else {
            return PERMISSION_REQUEST_STATE_UNREQUESTABLE;
        };
        if app != r.pkg.app_id {
            return PERMISSION_REQUEST_STATE_UNREQUESTABLE;
        }
        match self.permissions.get(name) {
            Some(p) if p.is_runtime() => {}
            _ => return PERMISSION_REQUEST_STATE_UNREQUESTABLE,
        }
        if !r.requested.contains(name) {
            return PERMISSION_REQUEST_STATE_UNREQUESTABLE;
        }
        let flags = self.get_flags(app, user, name);
        let unrequestable = flags & UNREQUESTABLE_MASK != 0;
        // READ_MEDIA_IMAGES / VIDEO special case (photo picker): fixed but user-selected access granted
        if (name == "android.permission.READ_MEDIA_IMAGES"
            || name == "android.permission.READ_MEDIA_VIDEO")
            && unrequestable
        {
            let us = "android.permission.READ_MEDIA_VISUAL_USER_SELECTED";
            let granted = self.check_component_permission(Some(us), caller.pid, caller.uid)
                == PERMISSION_GRANTED;
            if granted && self.get_flags(app, user, us) & pf::USER_FIXED != 0 {
                return PERMISSION_REQUEST_STATE_REQUESTABLE;
            }
        }
        if unrequestable {
            PERMISSION_REQUEST_STATE_UNREQUESTABLE
        } else {
            PERMISSION_REQUEST_STATE_REQUESTABLE
        }
    }

    // ======================================================================================================
    // runtime permission entry points (grant / revoke / flags / allowlist)
    // ======================================================================================================

    /// `grantRuntimePermission(package, permission, deviceId, user)`.
    pub fn grant_runtime_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
    ) -> PermResult<()> {
        self.set_runtime_permission_granted_checked(
            caller, package, name, user_id, true, false, None,
        )
    }

    /// `revokeRuntimePermission(package, permission, deviceId, user, reason)`.
    pub fn revoke_runtime_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
        reason: Option<&str>,
    ) -> PermResult<()> {
        self.set_runtime_permission_granted_checked(
            caller, package, name, user_id, false, false, reason,
        )
    }

    /// `revokePostNotificationPermissionWithoutKillForTest`.
    pub fn revoke_post_notification_permission_without_kill_for_test(
        &mut self,
        caller: Caller,
        package: &str,
        user_id: i32,
    ) -> PermResult<()> {
        self.set_runtime_permission_granted_checked(
            caller,
            package,
            "android.permission.POST_NOTIFICATIONS",
            user_id,
            false,
            true,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn set_runtime_permission_granted_checked(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        user_id: i32,
        is_granted: bool,
        skip_kill: bool,
        reason: Option<&str>,
    ) -> PermResult<()> {
        let method = if is_granted {
            "grantRuntimePermission"
        } else {
            "revokeRuntimePermission"
        };
        if !self.users.contains(&user_id) {
            self.log.push(format!("{method}: Unknown user {user_id}"));
            return Ok(());
        }
        self.caller_user_check(caller, user_id, true, true, method)?;
        let required = if is_granted {
            "android.permission.GRANT_RUNTIME_PERMISSIONS"
        } else {
            "android.permission.REVOKE_RUNTIME_PERMISSIONS"
        };
        if !self.check_calling_or_self_permission(caller, required) {
            return Err(PermError::Security(format!(
                "{method}: uid {} does not have {required}",
                caller.uid
            )));
        }
        let Some(rec) = self.packages.get(package).cloned() else {
            self.log
                .push(format!("{method}: Unknown package {package}"));
            return Ok(());
        };
        let app = uid::get_app_id(caller.uid);
        let can_manage_role_permission = app == uid::ROOT_UID
            || app == uid::SYSTEM_UID
            || self
                .known_packages
                .get(&KnownPackage::PermissionController)
                .is_some_and(|s| {
                    s.iter()
                        .any(|n| self.packages.get(n).is_some_and(|r| r.pkg.app_id == app))
                });
        let override_policy_fixed = self.check_calling_or_self_permission(
            caller,
            "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY",
        );
        if skip_kill {
            self.skip_kill = true;
        }
        if let Some(r) = reason {
            self.kill_reasons.push(r.to_string());
        }
        let res = self.set_runtime_permission_granted(
            &rec,
            user_id,
            name,
            is_granted,
            can_manage_role_permission,
            override_policy_fixed,
            true,
            method,
        );
        self.flush();
        res
    }

    /// Shared internal implementation (`MutateStateScope.setRuntimePermissionGranted`).
    #[allow(clippy::too_many_arguments)]
    fn set_runtime_permission_granted(
        &mut self,
        rec: &Rec,
        user_id: i32,
        name: &str,
        is_granted: bool,
        can_manage_role_permission: bool,
        override_policy_fixed: bool,
        report_error: bool,
        method: &str,
    ) -> PermResult<()> {
        let Some(permission) = self.permissions.get(name).cloned() else {
            return if report_error {
                Err(PermError::IllegalArgument(format!(
                    "Unknown permission {name}"
                )))
            } else {
                Ok(())
            };
        };
        let pkg = &rec.pkg;
        if permission.is_development() {
            // allowed
        } else if permission.is_role() {
            if !can_manage_role_permission {
                return if report_error {
                    Err(PermError::Security(format!(
                        "Permission {name} is managed by role"
                    )))
                } else {
                    Ok(())
                };
            }
        } else if permission.is_runtime() {
            if pkg.target_sdk_version < sdk::M {
                return Ok(());
            }
            if is_granted && pkg.user_state(user_id).instant_app && !permission.is_instant() {
                return if report_error {
                    Err(PermError::Security(format!(
                        "Cannot grant non-instant permission {name} to package {}",
                        pkg.package_name
                    )))
                } else {
                    Ok(())
                };
            }
        } else {
            return if report_error {
                Err(PermError::Security(format!(
                    "Permission {name} requested by package {} is not a changeable permission type",
                    pkg.package_name
                )))
            } else {
                Ok(())
            };
        }
        let app_id = pkg.app_id;
        let old = self.get_flags(app_id, user_id, name);
        if !rec.requested.contains(name) && old == 0 {
            self.log.push(format!(
                "{method}: Permission {name} isn't requested by package {}",
                pkg.package_name
            ));
            return Ok(());
        }
        if old & pf::SYSTEM_FIXED != 0 {
            self.log.push(format!(
                "{method}: Cannot change system fixed permission {name} for package {}",
                pkg.package_name
            ));
            return Ok(());
        }
        if old & pf::POLICY_FIXED != 0 && !override_policy_fixed {
            self.log.push(format!(
                "{method}: Cannot change policy fixed permission {name} for package {}",
                pkg.package_name
            ));
            return Ok(());
        }
        if is_granted && old & pf::RESTRICTION_REVOKED != 0 {
            self.log.push(format!(
                "{method}: Cannot grant hard-restricted non-exempt permission {name} to {}",
                pkg.package_name
            ));
            return Ok(());
        }
        if is_granted && old & pf::SOFT_RESTRICTED != 0 {
            self.log.push(format!(
                "{method}: Cannot grant soft-restricted non-exempt permission {name} to {}",
                pkg.package_name
            ));
            return Ok(());
        }
        let new = if is_granted {
            old | pf::RUNTIME_GRANTED
        } else {
            old & !pf::RUNTIME_GRANTED
        };
        if old == new {
            return Ok(());
        }
        self.set_flags(app_id, user_id, name, new);
        Ok(())
    }

    /// `updatePermissionFlags(package, permission, mask, values, enforceAdjustPolicy, user)`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_permission_flags(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        flag_mask: i32,
        flag_values: i32,
        enforce_adjust_policy_permission: bool,
        user_id: i32,
    ) -> PermResult<()> {
        if !self.users.contains(&user_id) {
            return Ok(());
        }
        self.caller_user_check(caller, user_id, true, true, "updatePermissionFlags")?;
        self.enforce_any_permission(
            caller,
            "updatePermissionFlags",
            &[
                "android.permission.GRANT_RUNTIME_PERMISSIONS",
                "android.permission.REVOKE_RUNTIME_PERMISSIONS",
            ],
        )?;
        let app = uid::get_app_id(caller.uid);
        let root_or_system = app == uid::ROOT_UID || app == uid::SYSTEM_UID;
        if !root_or_system && flag_mask & FLAG_PERMISSION_POLICY_FIXED != 0 {
            if enforce_adjust_policy_permission {
                if !self.check_calling_or_self_permission(
                    caller,
                    "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY",
                ) {
                    return Err(PermError::Security(
                        "Need android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY to change policy flags".into(),
                    ));
                }
            } else {
                // `getUidTargetSdkVersion(callingUid) < Q` is required: legacy callers may change policy flags
                let t = self
                    .recs_in_app(app)
                    .iter()
                    .map(|r| r.pkg.target_sdk_version)
                    .fold(sdk::CUR_DEVELOPMENT, i32::min);
                if t >= sdk::Q {
                    return Err(PermError::IllegalArgument(
                        "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY needs to be checked for packages targeting 29 or later when changing policy flags".into(),
                    ));
                }
            }
        }
        let Some(rec) = self.packages.get(package).cloned() else {
            return Ok(());
        };
        let is_permission_requested = rec.requested.contains(name)
            || self
                .recs_in_app(rec.pkg.app_id)
                .iter()
                .any(|r| r.requested.contains(name));
        let res = self.update_permission_flags_internal(
            rec.pkg.app_id,
            user_id,
            name,
            flag_mask,
            flag_values,
            root_or_system,
            true,
            is_permission_requested,
            "updatePermissionFlags",
            package,
        );
        self.flush();
        res
    }

    /// `updatePermissionFlagsForAllApps(mask, values, user)`.
    pub fn update_permission_flags_for_all_apps(
        &mut self,
        caller: Caller,
        flag_mask: i32,
        flag_values: i32,
        user_id: i32,
    ) -> PermResult<()> {
        if !self.users.contains(&user_id) {
            return Ok(());
        }
        self.caller_user_check(
            caller,
            user_id,
            true,
            true,
            "updatePermissionFlagsForAllApps",
        )?;
        self.enforce_any_permission(
            caller,
            "updatePermissionFlagsForAllApps",
            &[
                "android.permission.GRANT_RUNTIME_PERMISSIONS",
                "android.permission.REVOKE_RUNTIME_PERMISSIONS",
            ],
        )?;
        let app = uid::get_app_id(caller.uid);
        let can_system = app == uid::ROOT_UID || app == uid::SYSTEM_UID;
        for r in self.packages.values().cloned().collect::<Vec<_>>() {
            for p in r.requested.iter() {
                let _ = self.update_permission_flags_internal(
                    r.pkg.app_id,
                    user_id,
                    p,
                    flag_mask,
                    flag_values,
                    can_system,
                    false,
                    true,
                    "updatePermissionFlagsForAllApps",
                    &r.pkg.package_name,
                );
            }
        }
        self.flush();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn update_permission_flags_internal(
        &mut self,
        app_id: i32,
        user_id: i32,
        name: &str,
        mut flag_mask: i32,
        mut flag_values: i32,
        can_update_system_flags: bool,
        report_error_unknown: bool,
        is_requested: bool,
        method: &str,
        package: &str,
    ) -> PermResult<()> {
        if !can_update_system_flags {
            let ignored = FLAG_PERMISSION_SYSTEM_FIXED
                | FLAG_PERMISSION_GRANTED_BY_DEFAULT
                | FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT
                | FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT
                | FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT
                | FLAG_PERMISSION_APPLY_RESTRICTION;
            flag_mask &= !ignored;
            flag_values &= !ignored;
        }
        let Some(permission) = self.permissions.get(name).cloned() else {
            return if report_error_unknown {
                Err(PermError::IllegalArgument(format!(
                    "Unknown permission {name}"
                )))
            } else {
                Ok(())
            };
        };
        let old = self.get_flags(app_id, user_id, name);
        if !is_requested && old == 0 {
            self.log.push(format!(
                "{method}: Permission {name} isn't requested by package {package}"
            ));
            return Ok(());
        }
        let new = update_flags_from_api(&permission, old, flag_mask, flag_values);
        self.set_flags(app_id, user_id, name, new);
        Ok(())
    }

    // ---- restricted permission allowlist --------------------------------------------------------------------

    fn enforce_restricted_permission(&self, caller: Caller, name: &str) -> PermResult<bool> {
        let Some(p) = self.permissions.get(name) else {
            self.log_note(format!("permission definition for {name} does not exist"));
            return Ok(false);
        };
        if !self.packages.contains_key(p.package_name()) {
            return Ok(false);
        }
        if p.is_hard_or_soft_restricted()
            && p.is_immutably_restricted()
            && !self.check_calling_or_self_permission(
                caller,
                "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
            )
        {
            return Err(PermError::Security(format!(
                "Cannot modify allowlist of an immutably restricted permission: {name}"
            )));
        }
        Ok(true)
    }
    fn log_note(&self, _s: String) {}

    /// Mask of the valid allowlist flags (`PERMISSION_ALLOWLIST_MASK`).
    pub const PERMISSION_ALLOWLIST_MASK: i32 = FLAG_PERMISSION_WHITELIST_SYSTEM
        | FLAG_PERMISSION_WHITELIST_INSTALLER
        | FLAG_PERMISSION_WHITELIST_UPGRADE;

    /// `getAllowlistedRestrictedPermissions(package, flags, user)` with the caller checks: `Ok(None)` when the
    /// package or user is unknown.
    pub fn get_allowlisted_restricted_permissions_checked(
        &self,
        caller: Caller,
        package: &str,
        allowlisted_flags: i32,
        user_id: i32,
    ) -> PermResult<Option<Vec<String>>> {
        if allowlisted_flags & !Self::PERMISSION_ALLOWLIST_MASK != 0 {
            return Err(PermError::IllegalArgument(format!(
                "Invalid flags: 0x{allowlisted_flags:x}"
            )));
        }
        if user_id < 0 {
            return Err(PermError::IllegalArgument("userId cannot be null".into()));
        }
        if !self.users.contains(&user_id) {
            return Ok(None);
        }
        self.caller_user_check(
            caller,
            user_id,
            false,
            false,
            "getAllowlistedRestrictedPermissions",
        )?;
        let Some(rec) = self.packages.get(package) else {
            return Ok(None);
        };
        let privileged = self.check_calling_or_self_permission(
            caller,
            "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
        );
        if allowlisted_flags & FLAG_PERMISSION_WHITELIST_SYSTEM != 0 && !privileged {
            return Err(PermError::Security("Querying system allowlist requires android.permission.WHITELIST_RESTRICTED_PERMISSIONS".into()));
        }
        if allowlisted_flags
            & (FLAG_PERMISSION_WHITELIST_UPGRADE | FLAG_PERMISSION_WHITELIST_INSTALLER)
            != 0
            && !privileged
            && !self.is_installer_of_record(rec, caller)
        {
            return Err(PermError::Security(
                "Querying upgrade or installer allowlist requires being installer on record or android.permission.WHITELIST_RESTRICTED_PERMISSIONS".into(),
            ));
        }
        Ok(self.get_allowlisted_restricted_permissions(package, allowlisted_flags, user_id))
    }

    fn is_installer_of_record(&self, rec: &Rec, caller: Caller) -> bool {
        self.installer_of_record
            .get(&rec.pkg.package_name)
            .is_some_and(|i| {
                self.packages
                    .get(i)
                    .is_some_and(|r| r.pkg.app_id == uid::get_app_id(caller.uid))
            })
    }

    /// `getAllowlistedRestrictedPermissionsUnchecked`: `None` when the uid has no state.
    pub fn get_allowlisted_restricted_permissions(
        &self,
        package: &str,
        allowlisted_flags: i32,
        user_id: i32,
    ) -> Option<Vec<String>> {
        let r = self.packages.get(package)?;
        let m = self
            .flags
            .get(&user_id)
            .and_then(|m| m.get(&r.pkg.app_id))?;
        let q = Self::exempt_mask_for(allowlisted_flags);
        Some(
            m.iter()
                .filter(|(_, f)| **f & q != 0)
                .map(|(p, _)| p.clone())
                .collect(),
        )
    }

    /// `addAllowlistedRestrictedPermission`.
    pub fn add_allowlisted_restricted_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        allowlisted_flags: i32,
        user_id: i32,
    ) -> PermResult<bool> {
        if !self.enforce_restricted_permission(caller, name)? {
            return Ok(false);
        }
        let mut cur = self
            .get_allowlisted_restricted_permissions_checked(
                caller,
                package,
                allowlisted_flags,
                user_id,
            )?
            .unwrap_or_default();
        if cur.iter().any(|p| p == name) {
            return Ok(false);
        }
        cur.push(name.to_string());
        self.set_allowlisted_restricted_permissions(
            caller,
            package,
            &cur,
            allowlisted_flags,
            user_id,
            true,
        )
    }

    /// `removeAllowlistedRestrictedPermission`.
    pub fn remove_allowlisted_restricted_permission(
        &mut self,
        caller: Caller,
        package: &str,
        name: &str,
        allowlisted_flags: i32,
        user_id: i32,
    ) -> PermResult<bool> {
        if !self.enforce_restricted_permission(caller, name)? {
            return Ok(false);
        }
        let Some(mut cur) = self.get_allowlisted_restricted_permissions_checked(
            caller,
            package,
            allowlisted_flags,
            user_id,
        )?
        else {
            return Ok(false);
        };
        if !cur.iter().any(|p| p == name) {
            return Ok(false);
        }
        cur.retain(|p| p != name);
        self.set_allowlisted_restricted_permissions(
            caller,
            package,
            &cur,
            allowlisted_flags,
            user_id,
            false,
        )
    }

    fn set_allowlisted_restricted_permissions(
        &mut self,
        caller: Caller,
        package: &str,
        names: &[String],
        flags: i32,
        user_id: i32,
        adding: bool,
    ) -> PermResult<bool> {
        if flags.count_ones() != 1 {
            return Err(PermError::IllegalArgument(
                "exactly one allowlist flag expected".into(),
            ));
        }
        let privileged = self.check_calling_or_self_permission(
            caller,
            "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
        );
        let Some(rec) = self.packages.get(package).cloned() else {
            return Ok(false);
        };
        let installer_on_record = self.is_installer_of_record(&rec, caller);
        if flags & FLAG_PERMISSION_WHITELIST_UPGRADE != 0 {
            if !privileged && !installer_on_record {
                return Err(PermError::Security(
                    "Modifying upgrade allowlist requires being installer on record or android.permission.WHITELIST_RESTRICTED_PERMISSIONS".into(),
                ));
            }
            if adding && !privileged {
                return Err(PermError::Security(
                    "Adding to upgrade allowlist requiresandroid.permission.WHITELIST_RESTRICTED_PERMISSIONS".into(),
                ));
            }
        }
        self.set_allowlisted_restricted_permissions_unchecked(&rec, names, flags, user_id);
        self.flush();
        Ok(true)
    }

    /// Record which package installed `package` (`isCallerInstallerOfRecord`).
    pub fn set_installer_of_record(&mut self, package: &str, installer: &str) {
        self.installer_of_record
            .insert(package.to_string(), installer.to_string());
    }

    fn exempt_mask_for(flags: i32) -> u32 {
        let mut m = 0;
        if flags & FLAG_PERMISSION_WHITELIST_SYSTEM != 0 {
            m |= pf::SYSTEM_EXEMPT;
        }
        if flags & FLAG_PERMISSION_WHITELIST_UPGRADE != 0 {
            m |= pf::UPGRADE_EXEMPT;
        }
        if flags & FLAG_PERMISSION_WHITELIST_INSTALLER != 0 {
            m |= pf::INSTALLER_EXEMPT;
        }
        m
    }

    fn set_allowlisted_restricted_permissions_unchecked(
        &mut self,
        rec: &Rec,
        names: &[String],
        flags: i32,
        user_id: i32,
    ) {
        let mask = Self::exempt_mask_for(flags);
        for rp in rec.requested.clone() {
            let Some(perm) = self.permissions.get(&rp).cloned() else {
                continue;
            };
            if !perm.is_hard_or_soft_restricted() {
                continue;
            }
            let values = if names.iter().any(|n| *n == rp) {
                mask
            } else {
                0
            };
            self.update_permission_exempt_flags(rec.pkg.app_id, user_id, &perm, mask, values);
        }
    }

    fn add_allowlisted_restricted_permissions_unchecked(
        &mut self,
        rec: &Rec,
        names: &[String],
        flags: i32,
        user_id: i32,
    ) {
        if names.is_empty() {
            return;
        }
        let mut cur = self
            .get_allowlisted_restricted_permissions(&rec.pkg.package_name, flags, user_id)
            .unwrap_or_default();
        for n in names {
            if !cur.contains(n) {
                cur.push(n.clone());
            }
        }
        self.set_allowlisted_restricted_permissions_unchecked(rec, &cur, flags, user_id);
    }

    /// `setRequestedPermissionStates` (install session permission states).
    fn set_requested_permission_states(
        &mut self,
        rec: &Rec,
        user_id: i32,
        states: &BTreeMap<String, i32>,
    ) {
        for (name, st) in states {
            if *st != PERMISSION_STATE_GRANTED && *st != PERMISSION_STATE_DENIED {
                continue;
            }
            if !rec.requested.contains(name) {
                continue;
            }
            let Some(perm) = self.permissions.get(name).cloned() else {
                continue;
            };
            if perm.is_development() || perm.is_runtime() {
                if *st == PERMISSION_STATE_GRANTED {
                    let _ = self.set_runtime_permission_granted(
                        rec,
                        user_id,
                        name,
                        true,
                        false,
                        false,
                        false,
                        "setRequestedPermissionStates",
                    );
                    let _ = self.update_permission_flags_internal(
                        rec.pkg.app_id,
                        user_id,
                        name,
                        FLAG_PERMISSION_REVIEW_REQUIRED | FLAG_PERMISSION_REVOKED_COMPAT,
                        0,
                        false,
                        false,
                        true,
                        "setRequestedPermissionStates",
                        &rec.pkg.package_name,
                    );
                }
            }
        }
    }

    // ======================================================================================================
    // default grants
    // ======================================================================================================

    /// `DefaultPermissionGrantPolicy.grantDefaultPermissions(user)`: ask the policy what to pre-grant and apply it
    /// with `GRANTED_BY_DEFAULT` (+`SYSTEM_FIXED`). With [`NoDefaultGrants`] nothing happens.
    pub fn grant_default_permissions(&mut self, user_id: i32, policy: &dyn DefaultGrants) {
        let recs: Vec<Rec> = self.packages.values().cloned().collect();
        for r in recs {
            for g in policy.default_grants(&r.pkg, user_id) {
                self.grant_default_runtime_permissions(&g, user_id);
            }
        }
        self.flush();
    }

    /// `DefaultPermissionGrantPolicy.grantRuntimePermissions(...)` for one request.
    pub fn grant_default_runtime_permissions(&mut self, g: &DefaultGrant, user_id: i32) {
        let Some(rec) = self.packages.get(&g.package).cloned() else {
            return;
        };
        let mut permissions: BTreeSet<String> = g.permissions.clone();
        let mut new_base = FLAG_PERMISSION_GRANTED_BY_DEFAULT;
        if g.system_fixed {
            new_base |= FLAG_PERMISSION_SYSTEM_FIXED;
        }
        for s in &self.sys.split_permissions {
            if rec.pkg.target_sdk_version < s.target_sdk
                && g.permissions.contains(&s.split_permission)
            {
                permissions.extend(s.new_permissions.iter().cloned());
            }
        }
        let mut requested: Vec<String> = rec.requested.iter().cloned().collect();
        let mut grantable: Option<BTreeSet<String>> = None;
        if !g.ignore_system_package && rec.pkg.is_updated_system_app {
            if let Some(d) = self.disabled_system.get(&g.package) {
                if d.requested.is_empty() {
                    return;
                }
                let dreq: Vec<String> = d.requested.iter().cloned().collect();
                if dreq != requested {
                    grantable = Some(requested.iter().cloned().collect());
                    requested = dreq;
                }
            }
        }
        // foreground permissions (those with a background permission) are granted first
        let mut ordered: Vec<String> = vec![];
        let (fg, other): (Vec<String>, Vec<String>) = requested.into_iter().partition(|p| {
            self.permissions
                .get(p)
                .is_some_and(|pp| pp.info.background_permission.is_some())
        });
        ordered.extend(fg);
        ordered.extend(other.into_iter().rev());
        for p in ordered {
            if let Some(gr) = &grantable {
                if !gr.contains(&p) {
                    continue;
                }
            }
            if !permissions.contains(&p) {
                continue;
            }
            let Some(perm) = self.permissions.get(&p).cloned() else {
                continue;
            };
            let flags = pf::to_api_flags(self.get_flags(rec.pkg.app_id, user_id, &p));
            let changing_grant_for_system_fixed =
                g.system_fixed && flags & FLAG_PERMISSION_SYSTEM_FIXED != 0;
            let fixed_or_user_set = flags
                & (FLAG_PERMISSION_USER_SET
                    | FLAG_PERMISSION_USER_FIXED
                    | FLAG_PERMISSION_POLICY_FIXED
                    | FLAG_PERMISSION_SYSTEM_FIXED)
                != 0;
            if !fixed_or_user_set || g.ignore_system_package || changing_grant_for_system_fixed {
                if flags & FLAG_PERMISSION_POLICY_FIXED != 0 {
                    continue;
                }
                let mut nf = new_base | (flags & FLAGS_PERMISSION_RESTRICTION_ANY_EXEMPT);
                if g.whitelist_restricted_permissions && perm.is_hard_or_soft_restricted() {
                    let _ = self.update_permission_flags_internal(
                        rec.pkg.app_id,
                        user_id,
                        &p,
                        FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT,
                        FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT,
                        true,
                        false,
                        true,
                        "grantDefault",
                        &g.package,
                    );
                }
                if changing_grant_for_system_fixed {
                    let _ = self.update_permission_flags_internal(
                        rec.pkg.app_id,
                        user_id,
                        &p,
                        flags,
                        flags & !FLAG_PERMISSION_SYSTEM_FIXED,
                        true,
                        false,
                        true,
                        "grantDefault",
                        &g.package,
                    );
                }
                let granted =
                    pf::is_permission_granted(self.get_flags(rec.pkg.app_id, user_id, &p));
                if !granted {
                    let _ = self.set_runtime_permission_granted(
                        &rec,
                        user_id,
                        &p,
                        true,
                        true,
                        true,
                        false,
                        "grantDefault",
                    );
                }
                nf &= MASK_PERMISSION_FLAGS_ALL;
                let mask = nf | FLAG_PERMISSION_REVIEW_REQUIRED;
                let _ = self.update_permission_flags_internal(
                    rec.pkg.app_id,
                    user_id,
                    &p,
                    mask,
                    nf,
                    true,
                    false,
                    true,
                    "grantDefault",
                    &g.package,
                );
            }
            if flags & FLAG_PERMISSION_GRANTED_BY_DEFAULT != 0
                && flags & FLAG_PERMISSION_SYSTEM_FIXED != 0
                && !g.system_fixed
            {
                let _ = self.update_permission_flags_internal(
                    rec.pkg.app_id,
                    user_id,
                    &p,
                    FLAG_PERMISSION_SYSTEM_FIXED,
                    0,
                    true,
                    false,
                    true,
                    "grantDefault",
                    &g.package,
                );
            }
        }
    }

    // ======================================================================================================
    // listeners, prompts, one-time sessions, misc binder-facing state
    // ======================================================================================================

    /// `addOnPermissionsChangeListener`.
    pub fn add_on_permissions_change_listener(&mut self, l: WatcherId) {
        self.listeners.insert(l);
    }
    pub fn remove_on_permissions_change_listener(&mut self, l: WatcherId) {
        self.listeners.remove(&l);
    }
    /// Drop everything a dead watcher owned.
    pub fn watcher_died(&mut self, l: WatcherId) {
        self.listeners.remove(&l);
    }

    /// `Activity.requestPermissions` -> `PackageManager.buildRequestPermissionsIntent` -> PermissionController:
    /// decide which of `permissions` actually need a prompt and queue [`Effect::RequestPermissions`] for them.
    /// Returns `(request_id, to_prompt)`; `request_id` is `None` when nothing needs asking (already granted or
    /// unrequestable permissions are skipped). Permissions the app did not request in its manifest are skipped.
    pub fn request_permissions(
        &mut self,
        caller: Caller,
        package: &str,
        permissions: &[String],
    ) -> PermResult<Option<(u64, Vec<String>)>> {
        let user = uid::get_user_id(caller.uid);
        let Some(rec) = self.packages.get(package).cloned() else {
            return Err(PermError::IllegalArgument(format!(
                "Unknown package {package}"
            )));
        };
        if rec.pkg.app_id != uid::get_app_id(caller.uid) {
            return Err(PermError::Security(format!(
                "Uid {} does not own package {package}",
                caller.uid
            )));
        }
        let mut to_prompt = vec![];
        for p in permissions {
            if !rec.requested.contains(p) {
                continue;
            }
            match self.permissions.get(p) {
                Some(perm) if perm.is_runtime() => {}
                _ => continue,
            }
            if self.is_permission_granted_for(&rec.pkg, user, p) {
                continue;
            }
            if self.get_flags(rec.pkg.app_id, user, p) & UNREQUESTABLE_MASK != 0 {
                continue;
            }
            if !to_prompt.contains(p) {
                to_prompt.push(p.clone());
            }
        }
        if to_prompt.is_empty() {
            return Ok(None);
        }
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.pending_requests.insert(
            id,
            PendingRequest {
                package: package.into(),
                user_id: user,
                permissions: to_prompt.clone(),
            },
        );
        self.effects.push(Effect::RequestPermissions {
            request_id: id,
            package: package.into(),
            user_id: user,
            permissions: to_prompt.clone(),
        });
        Ok(Some((id, to_prompt)))
    }

    /// The shell's answer to a [`Effect::RequestPermissions`] prompt (`permission_request_result`): applies the
    /// decisions with the flags `PermissionController` would set and returns the `(permission, granted)` results in
    /// request order (what the app receives in `onRequestPermissionsResult`). Unknown ids are ignored.
    pub fn permission_request_result(
        &mut self,
        request_id: u64,
        decisions: &[(String, PermissionDecision)],
    ) -> Vec<(String, bool)> {
        let Some(req) = self.pending_requests.remove(&request_id) else {
            return vec![];
        };
        let Some(rec) = self.packages.get(&req.package).cloned() else {
            return vec![];
        };
        let u = req.user_id;
        let app_id = rec.pkg.app_id;
        for (p, d) in decisions {
            if !req.permissions.contains(p) {
                continue;
            }
            let old = self.get_flags(app_id, u, p);
            if old & (pf::SYSTEM_FIXED | pf::POLICY_FIXED) != 0 {
                continue;
            }
            match d {
                PermissionDecision::Grant | PermissionDecision::GrantOneTime => {
                    if old & pf::RESTRICTION_REVOKED != 0 || old & pf::SOFT_RESTRICTED != 0 {
                        continue;
                    }
                    let mut nf = (old | pf::RUNTIME_GRANTED | pf::USER_SET)
                        & !(pf::USER_FIXED | pf::APP_OP_REVOKED | pf::HIBERNATION);
                    if *d == PermissionDecision::GrantOneTime {
                        nf |= pf::ONE_TIME;
                    } else {
                        nf &= !pf::ONE_TIME;
                    }
                    // a request resolves the legacy/implicit "review required" marker
                    if nf & pf::LEGACY_GRANTED != 0 || nf & pf::IMPLICIT != 0 {
                        nf &= !pf::IMPLICIT;
                    }
                    self.set_flags(app_id, u, p, nf);
                }
                PermissionDecision::Deny | PermissionDecision::DenyAndDontAskAgain => {
                    let mut nf = (old & !(pf::RUNTIME_GRANTED | pf::ONE_TIME)) | pf::USER_SET;
                    if *d == PermissionDecision::DenyAndDontAskAgain || old & pf::USER_SET != 0 {
                        nf |= pf::USER_FIXED;
                    }
                    if nf & pf::LEGACY_GRANTED != 0 || nf & pf::IMPLICIT != 0 {
                        nf &= !pf::IMPLICIT;
                    }
                    self.set_flags(app_id, u, p, nf);
                }
            }
        }
        self.flush();
        req.permissions
            .iter()
            .map(|p| (p.clone(), self.is_permission_granted_for(&rec.pkg, u, p)))
            .collect()
    }

    /// The shell cancelled a prompt (user dismissed it): the result is "denied" without changing any state.
    pub fn cancel_permission_request(&mut self, request_id: u64) -> Vec<(String, bool)> {
        let Some(req) = self.pending_requests.remove(&request_id) else {
            return vec![];
        };
        let Some(rec) = self.packages.get(&req.package).cloned() else {
            return vec![];
        };
        req.permissions
            .iter()
            .map(|p| {
                (
                    p.clone(),
                    self.is_permission_granted_for(&rec.pkg, req.user_id, p),
                )
            })
            .collect()
    }

    /// `startOneTimePermissionSession`.
    pub fn start_one_time_permission_session(
        &mut self,
        package: &str,
        user_id: i32,
        timeout_ms: u64,
        revoke_after_killed_delay_ms: u64,
    ) {
        let now = self.host.elapsed_ms();
        self.one_time_sessions
            .retain(|s| !(s.package == package && s.user_id == user_id));
        self.one_time_sessions.push(OneTimeSession {
            package: package.into(),
            user_id,
            deadline_ms: now.saturating_add(timeout_ms),
            revoke_after_killed_delay_ms,
            killed_at_ms: None,
        });
    }
    /// `stopOneTimePermissionSession`.
    pub fn stop_one_time_permission_session(&mut self, package: &str, user_id: i32) {
        self.one_time_sessions
            .retain(|s| !(s.package == package && s.user_id == user_id));
    }
    /// Tell the sessions that the app's process is gone (`revokeAfterKilledDelay` starts counting).
    pub fn one_time_uid_killed(&mut self, uid_: i32) {
        let now = self.host.elapsed_ms();
        let (app, user) = (uid::get_app_id(uid_), uid::get_user_id(uid_));
        for s in &mut self.one_time_sessions {
            if s.user_id == user
                && self
                    .packages
                    .get(&s.package)
                    .is_some_and(|r| r.pkg.app_id == app)
            {
                s.killed_at_ms = Some(now);
            }
        }
    }
    /// Tell the sessions the app is running again (cancels the killed countdown).
    pub fn one_time_uid_started(&mut self, uid_: i32) {
        let (app, user) = (uid::get_app_id(uid_), uid::get_user_id(uid_));
        for s in &mut self.one_time_sessions {
            if s.user_id == user
                && self
                    .packages
                    .get(&s.package)
                    .is_some_and(|r| r.pkg.app_id == app)
            {
                s.killed_at_ms = None;
            }
        }
    }
    /// Advance the one-time session timers: revoke `ONE_TIME` permissions of expired sessions. Call whenever the
    /// host clock moved (cheap).
    pub fn tick(&mut self) {
        let now = self.host.elapsed_ms();
        let mut expired = vec![];
        self.one_time_sessions.retain(|s| {
            let dead = now >= s.deadline_ms
                || s.killed_at_ms
                    .is_some_and(|k| now >= k.saturating_add(s.revoke_after_killed_delay_ms));
            if dead {
                expired.push((s.package.clone(), s.user_id));
            }
            !dead
        });
        for (pkg, u) in expired {
            self.revoke_one_time_permissions(&pkg, u);
        }
        self.flush();
    }
    fn revoke_one_time_permissions(&mut self, package: &str, user_id: i32) {
        let Some(rec) = self.packages.get(package).cloned() else {
            return;
        };
        let list: Vec<String> = self
            .flags
            .get(&user_id)
            .and_then(|m| m.get(&rec.pkg.app_id))
            .map(|m| {
                m.iter()
                    .filter(|(_, f)| **f & pf::ONE_TIME != 0)
                    .map(|(p, _)| p.clone())
                    .collect()
            })
            .unwrap_or_default();
        for p in list {
            self.revoke_runtime_permission_internal(rec.pkg.app_id, user_id, &p);
            // ONE_TIME flags (and the user decision around it) are not persisted past the revoke
        }
    }

    /// Auto-revoke (hibernation) exemption bookkeeping (`setAutoRevokeExempted` / `isAutoRevokeExempted`).
    pub fn set_auto_revoke_exempted(
        &mut self,
        package: &str,
        exempted: bool,
        user_id: i32,
    ) -> bool {
        if !self.packages.contains_key(package) {
            return false;
        }
        if exempted {
            self.auto_revoke_exempted.insert((package.into(), user_id));
        } else {
            self.auto_revoke_exempted
                .remove(&(package.to_string(), user_id));
        }
        true
    }
    pub fn is_auto_revoke_exempted(&self, package: &str, user_id: i32) -> bool {
        self.auto_revoke_exempted
            .contains(&(package.to_string(), user_id))
    }
    /// `getAutoRevokeExemptionRequestedPackages`: packages that requested the exemption permission.
    pub fn get_auto_revoke_exemption_requested_packages(&self, user_id: i32) -> Vec<String> {
        self.packages
            .values()
            .filter(|r| {
                r.pkg.user_state(user_id).installed
                    && r.requested
                        .contains("android.permission.AUTO_REVOKE_PERMISSIONS_EXEMPT_REQUEST")
            })
            .map(|r| r.pkg.package_name.clone())
            .collect()
    }
    pub fn get_auto_revoke_exemption_granted_packages(&self, user_id: i32) -> Vec<String> {
        self.auto_revoke_exempted
            .iter()
            .filter(|(_, u)| *u == user_id)
            .map(|(p, _)| p.clone())
            .collect()
    }
    /// `registerAttributionSource(source)`: remember that `token` was handed out for an attribution source of
    /// `uid`; such sources are *trusted* (`AttributionSource.isTrusted`).
    pub fn register_attribution_source(&mut self, token: u64, uid_: i32) {
        self.attribution_sources.insert(token, uid_);
    }
    pub fn unregister_attribution_source(&mut self, token: u64) {
        self.attribution_sources.remove(&token);
    }
    /// `isRegisteredAttributionSource`.
    pub fn is_registered_attribution_source(&self, token: u64, uid_: i32) -> bool {
        self.attribution_sources.get(&token) == Some(&uid_)
    }
    /// `getRegisteredAttributionSourceCount(uid)`.
    pub fn registered_attribution_source_count(&self, uid_: i32) -> usize {
        self.attribution_sources
            .values()
            .filter(|u| **u == uid_)
            .count()
    }

    // ======================================================================================================
    // persistence of the permission state
    // ======================================================================================================

    /// Serialize the permission state that cannot be re-derived from manifests: per-uid flags and dynamic
    /// permissions. Line-oriented, `%`-escaped. See [`crate::persist`].
    pub fn serialize_state(&self) -> String {
        crate::persist::serialize_permission_state(&self.flags, &self.permissions)
    }

    /// Restore state saved by [`serialize_state`](Self::serialize_state). Call before adding packages (like
    /// `AccessCheckingService.initialize()` reading the persisted state before the first scan).
    pub fn restore_state(&mut self, text: &str) -> Result<(), String> {
        let (flags, dynamic) = crate::persist::parse_permission_state(text)?;
        for (u, m) in &flags {
            self.users.insert(*u);
            self.flags.insert(*u, m.clone());
        }
        for p in dynamic {
            self.permissions.insert(p.name().to_string(), p);
        }
        Ok(())
    }

    /// Debug dump of one app's flags (`dumpsys permissions`-like).
    pub fn dump_app(&self, app_id: i32, user_id: i32) -> Vec<(String, String)> {
        self.flags
            .get(&user_id)
            .and_then(|m| m.get(&app_id))
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), pf::to_string(*v)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Raw internal flags (see [`pf`]) of an app's permission.
    pub fn raw_flags(&self, app_id: i32, user_id: i32, name: &str) -> u32 {
        self.get_flags(app_id, user_id, name)
    }
}

/// State of the world before an event, for the rules that compare old and new (`oldState`).
#[derive(Debug, Clone, Default)]
pub(crate) struct OldView {
    /// Every flag of the system before the event.
    pub flags: FlagMap,
    pub packages: Vec<Rec>,
    pub this_package: Option<Rec>,
    pub had_app: bool,
}
impl OldView {
    fn flag(&self, app_id: i32, user_id: i32, name: &str) -> u32 {
        self.flags
            .get(&user_id)
            .and_then(|m| m.get(&app_id))
            .and_then(|m| m.get(name))
            .copied()
            .unwrap_or(0)
    }
}

/// `PermissionInfo.calculateFootprint`.
fn info_footprint(i: &PermissionInfo) -> usize {
    i.name.len() + i.label.as_ref().map_or(0, |l| l.len())
}

/// `isCompatibilityPermissionForPackage`
fn is_compatibility_permission_for_package(pkg: &PackageState, name: &str) -> bool {
    COMPAT_PERMS
        .iter()
        .any(|(n, v)| *n == name && pkg.target_sdk_version < *v)
}

/// `isSoftRestrictedPermissionExemptForPackage`
fn is_soft_restricted_permission_exempt_for_package(
    app_id_target_sdk: i32,
    name: &str,
    _pkg: &PackageState,
) -> bool {
    match name {
        "android.permission.READ_EXTERNAL_STORAGE"
        | "android.permission.WRITE_EXTERNAL_STORAGE" => app_id_target_sdk >= sdk::Q,
        _ => false,
    }
}

/// `PermissionFlags.updateFlags` + `fromApiFlags`.
fn update_flags_from_api(
    permission: &Permission,
    flags: u32,
    api_mask: i32,
    api_values: i32,
) -> u32 {
    let old_api = pf::to_api_flags(flags);
    let new_api = (old_api & !api_mask) | (api_values & api_mask);
    let has = |f: i32| new_api & f != 0;
    let mut n = 0u32;
    n |= flags & pf::INSTALL_GRANTED;
    n |= flags & pf::INSTALL_REVOKED;
    n |= flags & pf::PROTECTION_GRANTED;
    if has(FLAG_PERMISSION_GRANTED_BY_ROLE) {
        n |= pf::ROLE;
    }
    n |= flags & pf::RUNTIME_GRANTED;
    if has(FLAG_PERMISSION_USER_SET) {
        n |= pf::USER_SET;
    }
    if has(FLAG_PERMISSION_USER_FIXED) {
        n |= pf::USER_FIXED;
    }
    if has(FLAG_PERMISSION_POLICY_FIXED) {
        n |= pf::POLICY_FIXED;
    }
    if has(FLAG_PERMISSION_SYSTEM_FIXED) {
        n |= pf::SYSTEM_FIXED;
    }
    if has(FLAG_PERMISSION_GRANTED_BY_DEFAULT) {
        n |= pf::PREGRANT;
    }
    n |= flags & pf::LEGACY_GRANTED;
    n |= flags & pf::IMPLICIT_GRANTED;
    if has(FLAG_PERMISSION_REVIEW_REQUIRED) || has(FLAG_PERMISSION_REVOKE_WHEN_REQUESTED) {
        n |= pf::IMPLICIT;
    }
    if has(FLAG_PERMISSION_USER_SENSITIVE_WHEN_GRANTED) {
        n |= pf::USER_SENSITIVE_WHEN_GRANTED;
    }
    if has(FLAG_PERMISSION_USER_SENSITIVE_WHEN_DENIED) {
        n |= pf::USER_SENSITIVE_WHEN_REVOKED;
    }
    if has(FLAG_PERMISSION_RESTRICTION_INSTALLER_EXEMPT) {
        n |= pf::INSTALLER_EXEMPT;
    }
    if has(FLAG_PERMISSION_RESTRICTION_SYSTEM_EXEMPT) {
        n |= pf::SYSTEM_EXEMPT;
    }
    if has(FLAG_PERMISSION_RESTRICTION_UPGRADE_EXEMPT) {
        n |= pf::UPGRADE_EXEMPT;
    }
    if has(FLAG_PERMISSION_APPLY_RESTRICTION) {
        if permission.is_hard_restricted() {
            n |= pf::RESTRICTION_REVOKED;
        }
        if permission.is_soft_restricted() {
            n |= pf::SOFT_RESTRICTED;
        }
    }
    if has(FLAG_PERMISSION_REVOKED_COMPAT) {
        n |= pf::APP_OP_REVOKED;
    }
    if has(FLAG_PERMISSION_ONE_TIME) {
        n |= pf::ONE_TIME;
    }
    if has(FLAG_PERMISSION_AUTO_REVOKED) {
        n |= pf::HIBERNATION;
    }
    if has(FLAG_PERMISSION_SELECTED_LOCATION_ACCURACY) {
        n |= pf::USER_SELECTED;
    }
    n |= flags & pf::PURPOSE_REVOKED;
    n
}


const SHELL_UID: i32 = 2000;

/// `ActivityManagerService.startDelegateShellPermissionIdentity` (what `UiAutomation.adoptShellPermissionIdentity` calls through the shell's
/// `IUiAutomationConnection`): for the delegate uid, permission checks are answered as the shell uid, for the listed permissions (`None` = all).
/// Process-wide, like `ActivityManagerService.mShellPermissionDelegate`.
pub mod shell_delegate {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static DELEGATES: Mutex<Option<HashMap<i32, (i32, Option<Vec<String>>)>>> = Mutex::new(None);

    /// `delegator` (the shell) lets `delegate` act as itself for `permissions` (empty list = every permission).
    pub fn start(delegator: i32, delegate: i32, permissions: &[String]) {
        eprintln!("rbperm: shell delegate: uid {delegate} acts as shell {delegator} for {} permission(s)", permissions.len());
        let mut g = DELEGATES.lock().unwrap();
        g.get_or_insert_with(HashMap::new).insert(delegate, (delegator, if permissions.is_empty() { None } else { Some(permissions.to_vec()) }));
    }

    /// `stopDelegateShellPermissionIdentity`: every delegation made by `delegator`.
    pub fn stop(delegator: i32) {
        if let Some(m) = DELEGATES.lock().unwrap().as_mut() {
            m.retain(|_, (d, _)| *d != delegator);
        }
    }

    pub fn applies(uid: i32, permission: &str) -> bool {
        match DELEGATES.lock().unwrap().as_ref().and_then(|m| m.get(&uid)) {
            Some((_, None)) => true,
            Some((_, Some(l))) => l.iter().any(|p| p == permission),
            None => false,
        }
    }

    static INSTRUMENTED: Mutex<Option<HashMap<i32, i32>>> = Mutex::new(None);

    /// A running instrumentation of `app_uid` that `source_uid` (the shell) started.
    pub fn instrumentation_start(app_uid: i32, source_uid: i32) {
        INSTRUMENTED.lock().unwrap().get_or_insert_with(HashMap::new).insert(app_uid, source_uid);
    }
    pub fn instrumentation_stop(app_uid: i32) {
        if let Some(m) = INSTRUMENTED.lock().unwrap().as_mut() {
            m.remove(&app_uid);
        }
    }
    /// `WindowProcessController.getInstrumentationSourceUid` of the (instrumented) app uid.
    pub fn instrumentation_source(app_uid: i32) -> Option<i32> {
        INSTRUMENTED.lock().unwrap().as_ref().and_then(|m| m.get(&app_uid).copied())
    }

    pub fn adopted(uid: i32) -> Vec<String> {
        DELEGATES.lock().unwrap().as_ref().and_then(|m| m.get(&uid)).and_then(|(_, l)| l.clone()).unwrap_or_default()
    }
}
