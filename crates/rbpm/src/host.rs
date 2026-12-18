//! The seam between the pure package-manager core and the rest of the world.
//!
//! Everything the core cannot do itself (touch a file, ask installd to create an app's data directory,
//! run dexopt, send a broadcast, kill a process, ask the user) is a method of [`Host`]. The core calls
//! them synchronously, in the order Android's `PackageManagerService` performs the corresponding
//! steps, and *fallible* effects return a [`HostError`] that the install flow maps to the right
//! `INSTALL_FAILED_*` code. The test fake ([`crate::testing::RecordingHost`]) records each call as an
//! [`Effect`] and can inject failures.
//!
//! Why methods and not a returned `Vec<Effect>`: an install is a transaction (copy, extract, dexopt, then
//! commit to the database); later steps depend on the result of earlier effects (a failed copy aborts the
//! install and must roll back), and a `Vec<Effect>` computed up front cannot express that. Pure
//! transitions (state changes without I/O: component enabling, hiding, suspending...) emit only
//! notifications, which are fire-and-forget.

use crate::intent::{ComponentName, Intent};
use crate::model::ParsedPackage;
use std::collections::BTreeMap;

/// Typed intent extra (the subset PMS broadcasts use).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extra {
    Bool(bool),
    Int(i32),
    Str(String),
    StrList(Vec<String>),
    IntList(Vec<i32>),
}

/// A broadcast the package manager asks the host (the activity manager) to deliver.
/// `PackageManager.sendPackageBroadcast`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broadcast {
    pub action: String,
    /// Intent data `package:<name>` (None for e.g. `UID_REMOVED`).
    pub data_package: Option<String>,
    pub extras: BTreeMap<String, Extra>,
    /// `Intent.setPackage`: deliver only to this package (e.g. `MY_PACKAGE_REPLACED`).
    pub target_package: Option<String>,
    /// Receivers must hold this permission.
    pub required_permission: Option<String>,
    /// Target user (`USER_ALL` = -1).
    pub user_id: i32,
    /// Only deliver to registered receivers (`FLAG_RECEIVER_REGISTERED_ONLY`), i.e. not to manifest
    /// receivers of stopped packages.
    pub registered_only: bool,
}

impl Broadcast {
    pub fn new(action: &str, user_id: i32) -> Broadcast {
        Broadcast { action: action.to_string(), data_package: None, extras: BTreeMap::new(), target_package: None, required_permission: None, user_id, registered_only: false }
    }
    pub fn pkg(mut self, p: &str) -> Self {
        self.data_package = Some(p.to_string());
        self
    }
    pub fn extra(mut self, k: &str, v: Extra) -> Self {
        self.extras.insert(k.to_string(), v);
        self
    }
    pub fn to(mut self, p: &str) -> Self {
        self.target_package = Some(p.to_string());
        self
    }
    pub fn int(&self, k: &str) -> Option<i32> {
        match self.extras.get(k) {
            Some(Extra::Int(i)) => Some(*i),
            _ => None,
        }
    }
    pub fn flag(&self, k: &str) -> bool {
        matches!(self.extras.get(k), Some(Extra::Bool(true)))
    }
}

/// An error from a fallible effect; `code` is the `INSTALL_FAILED_*` the install flow reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    pub code: i32,
    pub message: String,
}

impl HostError {
    pub fn new(code: i32, message: &str) -> HostError {
        HostError { code, message: message.to_string() }
    }
}

pub type HostResult<T = ()> = Result<T, HostError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub size: u64,
    /// Modification time, milliseconds.
    pub mtime_ms: i64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// `installd.createAppData` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateAppDataRequest {
    pub package: String,
    pub user_id: i32,
    /// `StorageManager.FLAG_STORAGE_DE | FLAG_STORAGE_CE` (1 | 2).
    pub flags: i32,
    pub app_id: i32,
    pub se_info: String,
    pub target_sdk: i32,
    pub volume_uuid: Option<String>,
}

/// `installd.dexopt` request (one per ABI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DexoptRequest {
    pub package: String,
    /// The app's uid for the target user (`UserHandle.getUid(userId, appId)`), also for a package being installed
    /// for the first time (its app id is chosen before dexopt).
    pub uid: i32,
    /// The package's `targetSdkVersion` (`-Xtarget-sdk-version`).
    pub target_sdk: i32,
    /// base + splits code paths.
    pub code_paths: Vec<String>,
    /// Instruction set ("arm64", "arm", "x86_64").
    pub isa: String,
    /// "speed-profile", "verify", "everything", ... (`DexoptOptions`).
    pub compiler_filter: String,
    /// "install", "boot-after-ota", "bg-dexopt", ...
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractLibsRequest {
    pub apk_paths: Vec<String>,
    pub lib_dir: String,
    /// The ABI selected for the package (`primaryCpuAbi`).
    pub abi: String,
    pub package: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantPermissionsRequest {
    pub package: String,
    pub app_id: i32,
    pub user_ids: Vec<i32>,
    /// `INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS`
    pub grant_all_requested: bool,
    pub whitelisted_restricted: Vec<String>,
    pub is_update: bool,
    pub is_system: bool,
    /// The package's permission declarations / requests (rbperm reads them from here).
    pub package_info: ParsedPackageRef,
}

/// A cheap handle on the parsed package for the permission manager: its name plus the data it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPackageRef {
    pub package_name: String,
    pub declared_permissions: Vec<String>,
    pub requested_permissions: Vec<String>,
    pub shared_user_id: Option<String>,
    pub target_sdk: i32,
}

impl ParsedPackageRef {
    pub fn of(p: &ParsedPackage) -> ParsedPackageRef {
        ParsedPackageRef {
            package_name: p.package_name.clone(),
            declared_permissions: p.permissions.iter().map(|x| x.name.clone()).collect(),
            requested_permissions: p.uses_permissions.iter().map(|x| x.name.clone()).collect(),
            shared_user_id: p.shared_user_id.clone(),
            target_sdk: p.target_sdk,
        }
    }
}

/// Opaque id of an `IntentSender` the adapter registered (`commit(statusReceiver)`, `uninstall(...)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IntentSenderId(pub u64);

/// The status intent `PackageInstallerSession`/`PackageInstallerService` fire into the status receiver
/// (`PackageInstaller.EXTRA_STATUS`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusIntent {
    pub status: i32,
    pub message: Option<String>,
    pub package_name: Option<String>,
    pub session_id: i32,
    /// `EXTRA_LEGACY_STATUS`: the `PackageManager.INSTALL_*` / `DELETE_*` code.
    pub legacy_status: i32,
    pub other_package_name: Option<String>,
    /// `Intent.EXTRA_INTENT`: the user-confirmation activity for `STATUS_PENDING_USER_ACTION`.
    pub confirm_intent: Option<Intent>,
    /// `PackageInstaller.EXTRA_PRE_APPROVAL`: the status answers `requestUserPreapproval`, not `commit`.
    pub pre_approval: bool,
}

/// What the Rubisco shell is asked to confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmationKind {
    /// `pre_approval`: the user is asked BEFORE the app is downloaded (`Session.requestUserPreapproval`); the answer still goes through
    /// `set_permissions_result` and later lets the commit install without a second dialog.
    Install { package_name: Option<String>, app_label: Option<String>, is_update: bool, requester_package: String, requester_uid: i32, pre_approval: bool, apk_path: Option<String> },
    // (`apk_path`: the staged base APK of the session, when there is one: the shell reads the app's own label and icon from it when the installer gave none)
    Uninstall { package_name: String, requester_package: String, all_users: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationRequest {
    pub session_id: i32,
    pub kind: ConfirmationKind,
}

/// `IPackageInstallerCallback`.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    Created(i32),
    BadgingChanged(i32),
    ActiveChanged(i32, bool),
    ProgressChanged(i32, f32),
    Finished(i32, bool),
}

/// Who holds a role: `RoleManager.getRoleHoldersAsUser` (`android.app.role.HOME`, `BROWSER`, `DIALER`...).
pub trait RoleSource {
    fn role_holders(&self, _role: &str, _user_id: i32) -> Vec<String> {
        vec![]
    }
}

pub const ROLE_HOME: &str = "android.app.role.HOME";
pub const ROLE_BROWSER: &str = "android.app.role.BROWSER";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureInfo {
    pub name: Option<String>,
    pub version: i32,
    pub gl_es_version: u32,
}

/// The host environment. Methods with default bodies are optional notifications.
pub trait Host: RoleSource {
    // ---- clock and device facts -------------------------------------------------------------
    /// Wall-clock milliseconds (install/update times). The core never reads a clock itself.
    fn now_ms(&self) -> i64;
    /// `SystemConfig.getAvailableFeatures` (`hasSystemFeature`, `getSystemAvailableFeatures`).
    fn system_features(&self) -> Vec<FeatureInfo> {
        vec![]
    }
    /// GIDs of an app (`PermissionManagerService.getGidsForUid`, rbperm).
    fn gids_for_uid(&self, _uid: i32) -> Vec<i32> {
        vec![]
    }
    /// Runtime/install permissions currently granted to a package for a user
    /// (`PermissionManager.getGrantedPermissions`, rbperm): `getPackageInfo(GET_PERMISSIONS)` marks them.
    fn granted_permissions(&self, _package: &str, _user_id: i32) -> Vec<String> {
        vec![]
    }
    /// `Context.checkPermission(perm, pid, uid)` for the permissions the package manager enforces
    /// (`INSTALL_PACKAGES`, `DELETE_PACKAGES`, `CHANGE_COMPONENT_ENABLED_STATE`, `SUSPEND_APPS`,
    /// `MANAGE_USERS`, `INTERACT_ACROSS_USERS`, ...). System/root/shell are always allowed by the core.
    fn check_uid_permission(&self, _uid: i32, _permission: &str) -> bool {
        false
    }
    /// `OP_REQUEST_INSTALL_PACKAGES` ("install unknown apps") for a package, as the AppOps service has it.
    fn is_install_from_unknown_sources_allowed(&self, _package: &str, _uid: i32, _user_id: i32) -> bool {
        true
    }

    // ---- file system (all paths absolute) ---------------------------------------------------
    fn file_meta(&self, path: &str) -> Option<FileMeta>;
    fn list_dir(&self, path: &str) -> Vec<DirEntry>;
    fn mkdirs(&mut self, path: &str) -> HostResult;
    fn copy_file(&mut self, from: &str, to: &str) -> HostResult;
    fn rename(&mut self, from: &str, to: &str) -> HostResult;
    fn remove_all(&mut self, path: &str) -> HostResult;

    // ---- installd ---------------------------------------------------------------------------
    fn create_app_data(&mut self, req: &CreateAppDataRequest) -> HostResult;
    fn destroy_app_data(&mut self, package: &str, user_id: i32, flags: i32) -> HostResult;
    /// Delete user data (or only the cache when `cache_only`).
    fn clear_app_data(&mut self, package: &str, user_id: i32, cache_only: bool) -> HostResult;
    fn extract_native_libs(&mut self, req: &ExtractLibsRequest) -> HostResult;
    fn dexopt(&mut self, req: &DexoptRequest) -> HostResult;

    // ---- other services ---------------------------------------------------------------------
    fn grant_permissions(&mut self, req: &GrantPermissionsRequest);
    /// The package (all its users) is gone: drop its permission state and the permissions it defined.
    fn remove_permissions(&mut self, package: &str, app_id: i32, user_ids: &[i32]);
    fn broadcast(&mut self, b: Broadcast);
    /// `ActivityManager.forceStopPackage`/`killApplication`.
    fn kill_app(&mut self, package: &str, uid: i32, user_id: i32, reason: &str);
    fn send_status(&mut self, sender: IntentSenderId, status: &StatusIntent);
    /// Ask the user (the Rubisco shell) to confirm an install/uninstall; the answer comes back through
    /// `PackageManager::set_permissions_result` / `confirm_uninstall`.
    fn request_user_confirmation(&mut self, req: &ConfirmationRequest);
    fn session_event(&mut self, _e: SessionEvent) {}
}

/// Build-time / policy knobs (not effects).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `Build.VERSION.SDK_INT` (36 for Android 16).
    pub sdk_int: i32,
    /// `ro.product.cpu.abilist` in preference order.
    pub cpu_abis: Vec<String>,
    /// `MIN_INSTALLABLE_TARGET_SDK` (24: `min_target_sdk_24` is on in Android 16 releases).
    pub min_installable_target_sdk: i32,
    /// `Build.IS_DEBUGGABLE`.
    pub debuggable_build: bool,
    /// Existing users (`UserManager`); only user 0 is created by default.
    pub users: Vec<i32>,
    /// The Rubisco shell package: the one home/launcher (`getHomeActivities`).
    pub home_package: Option<String>,
    /// The chooser (`ResolverActivity`) returned when a resolution stays ambiguous.
    pub resolver_component: Option<ComponentName>,
    /// Packages that may install other packages without user confirmation (`INSTALL_PACKAGES`):
    /// uids of `adb`/shell and the system get it implicitly.
    pub privileged_installers: Vec<String>,
    /// `config_forceQueryablePackages`
    pub force_queryable_packages: Vec<String>,
    /// `ro.package.system_apps_queryable`-style switch (`mSystemAppsQueryable`).
    pub system_apps_queryable: bool,
    /// `AppsFilter` feature flag (`FILTER_APPLICATION_QUERY`): when false nothing is filtered.
    pub filtering_enabled: bool,
    /// Safe mode: only system components resolve.
    pub safe_mode: bool,
    /// Treat every install / update / uninstall that would need the user's confirmation as already confirmed (`rbandroid-show.sh
    /// --confirm accept`, desktop windows without a shell prompt): no `STATUS_PENDING_USER_ACTION`, no dialog; the request is logged.
    pub auto_confirm_user_actions: bool,
    /// Root of staged installs and installed code.
    pub app_dir: String,
    /// Cache directory for the parsed-package cache invalidation (framework mtime).
    pub data_dir: String,
    /// Packages the platform designates by role (`getPermissionControllerPackageName`, `getSetupWizardPackageName`,
    /// `getWellbeingPackageName`, ...): key -> package. Keys: `permission_controller`, `setup_wizard`,
    /// `wellbeing`, `text_classifier`, `attention`, `rotation_resolver`, `app_prediction`, `system_captions`,
    /// `incident_report_approver`, `sdk_sandbox`, `package_installer` (the confirmation UI package: the Rubisco shell).
    pub well_known_packages: std::collections::BTreeMap<String, String>,
    /// `Build.FINGERPRINT`: a different value than the persisted one means "device upgrading" (OTA).
    pub fingerprint: String,
    /// Built-in shared libraries (`SystemConfig.getSharedLibraries`): (name, jar path).
    pub builtin_libraries: Vec<(String, String)>,
    /// `on-bootclasspath-before/since` of the built-in libraries (`PackageBackwardCompatibility`'s apex updater).
    pub builtin_library_bcp: Vec<crate::libcompat::BcpLibrary>,
    /// Rubisco: system packages of the image that are not run (docs/GOOGLE.md, `rbserver --google`).
    pub system_policy: crate::policy::SystemPackagePolicy,
    /// Rubisco: restricted signature spoofing for exactly the allowlisted packages (docs/GOOGLE.md section 3).
    pub signature_spoof: Vec<crate::policy::SpoofRule>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            sdk_int: 36,
            cpu_abis: vec!["arm64-v8a".into(), "armeabi-v7a".into(), "armeabi".into()],
            min_installable_target_sdk: 24,
            debuggable_build: false,
            users: vec![0],
            home_package: None,
            resolver_component: Some(ComponentName::new("android", "com.android.internal.app.ResolverActivity")),
            privileged_installers: vec![],
            force_queryable_packages: vec![],
            system_apps_queryable: false,
            filtering_enabled: true,
            safe_mode: false,
            auto_confirm_user_actions: false,
            app_dir: "/data/app".into(),
            data_dir: "/data".into(),
            well_known_packages: std::collections::BTreeMap::new(),
            fingerprint: "rubisco/test".into(),
            builtin_libraries: vec![],
            builtin_library_bcp: vec![],
            system_policy: Default::default(),
            signature_spoof: vec![],
        }
    }
}
