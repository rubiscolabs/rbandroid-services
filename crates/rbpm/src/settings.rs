//! The package database: `Settings`, `PackageSetting`, `SharedUserSetting`, `PackageUserState`, the app-id
//! map (`AppIdSettingMap`) and the JSON persistence (the equivalent of `packages.xml` /
//! `packages-backup.xml` / `packages.list`).
//!
//! References: `services/core/java/com/android/server/pm/{Settings,PackageSetting,SharedUserSetting,
//! AppIdSettingMap,PackageSignatures}.java`, `pkg/PackageUserStateImpl.java`.

use crate::consts::*;
use crate::intent::{ComponentName, IntentFilter};
use crate::json::Json;
use crate::model::ParsedPackage;
use crate::signing::SigningDetails;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `InstallSource`: who installed a package (`getInstallSourceInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallSource {
    pub initiating_package_name: Option<String>,
    pub originating_package_name: Option<String>,
    pub installer_package_name: Option<String>,
    pub update_owner_package_name: Option<String>,
    pub installer_attribution_tag: Option<String>,
    pub package_source: i32,
    pub is_orphaned: bool,
    pub is_initiating_package_uninstalled: bool,
}

impl InstallSource {
    fn to_json(&self) -> Json {
        Json::obj()
            .with("init", self.initiating_package_name.clone())
            .with("orig", self.originating_package_name.clone())
            .with("inst", self.installer_package_name.clone())
            .with("owner", self.update_owner_package_name.clone())
            .with("tag", self.installer_attribution_tag.clone())
            .with("src", self.package_source)
            .with("orphan", self.is_orphaned)
            .with("initgone", self.is_initiating_package_uninstalled)
    }
    fn from_json(j: &Json) -> InstallSource {
        InstallSource {
            initiating_package_name: j.s("init"),
            originating_package_name: j.s("orig"),
            installer_package_name: j.s("inst"),
            update_owner_package_name: j.s("owner"),
            installer_attribution_tag: j.s("tag"),
            package_source: j.i("src", 0) as i32,
            is_orphaned: j.b("orphan", false),
            is_initiating_package_uninstalled: j.b("initgone", false),
        }
    }
}

/// `SuspendParams` (reduced): who suspended the package and the dialog text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendParams {
    pub suspending_package: String,
    pub dialog_message: Option<String>,
}

/// `PackageUserStateImpl`: everything that is per (package, user).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageUserState {
    pub installed: bool,
    pub stopped: bool,
    pub not_launched: bool,
    pub hidden: bool,
    pub instant_app: bool,
    pub virtual_preload: bool,
    pub quarantined: bool,
    /// Suspension records keyed by the suspending package.
    pub suspended_by: Vec<SuspendParams>,
    pub distraction_flags: i32,
    pub enabled_state: i32,
    pub install_reason: i32,
    pub uninstall_reason: i32,
    pub disabled_components: BTreeSet<String>,
    pub enabled_components: BTreeSet<String>,
    pub harmful_app_warning: Option<String>,
    pub last_disable_app_caller: Option<String>,
    pub first_install_time: i64,
    /// `dataExists()` (`ceDataInode > 0 || deDataInode > 0`): true once `createAppData` ran.
    pub data_exists: bool,
    pub splash_screen_theme: Option<String>,
    pub min_aspect_ratio: i32,
    /// `overrideLabelAndIcon`: component (flattened) -> (label, icon).
    pub label_icon_overrides: BTreeMap<String, (Option<String>, i32)>,
    /// `Settings.mBlockUninstallPackages`
    pub block_uninstall: bool,
}

impl Default for PackageUserState {
    /// `PackageUserStateDefault`: installed, data exists, everything else off.
    fn default() -> Self {
        PackageUserState {
            installed: true,
            stopped: false,
            not_launched: false,
            hidden: false,
            instant_app: false,
            virtual_preload: false,
            quarantined: false,
            suspended_by: vec![],
            distraction_flags: 0,
            enabled_state: COMPONENT_ENABLED_STATE_DEFAULT,
            install_reason: INSTALL_REASON_UNKNOWN,
            uninstall_reason: UNINSTALL_REASON_UNKNOWN,
            disabled_components: BTreeSet::new(),
            enabled_components: BTreeSet::new(),
            harmful_app_warning: None,
            last_disable_app_caller: None,
            first_install_time: 0,
            data_exists: true,
            splash_screen_theme: None,
            min_aspect_ratio: 0,
            label_icon_overrides: BTreeMap::new(),
            block_uninstall: false,
        }
    }
}

impl PackageUserState {
    /// The state of a package that was never installed for the user (what `Settings` creates when a
    /// package setting is added: not installed, no data).
    pub fn uninstalled() -> PackageUserState {
        PackageUserState { installed: false, data_exists: false, not_launched: true, stopped: true, ..Default::default() }
    }
    pub fn is_suspended(&self) -> bool {
        !self.suspended_by.is_empty()
    }
    pub fn is_component_enabled(&self, name: &str) -> bool {
        self.enabled_components.contains(name)
    }
    pub fn is_component_disabled(&self, name: &str) -> bool {
        self.disabled_components.contains(name)
    }
    fn to_json(&self) -> Json {
        let d = PackageUserState::default();
        let mut j = Json::obj().with("inst", self.installed);
        macro_rules! diff {
            ($k:expr, $f:ident) => {
                if self.$f != d.$f {
                    j = j.with($k, self.$f);
                }
            };
        }
        diff!("stop", stopped);
        diff!("nl", not_launched);
        diff!("hid", hidden);
        diff!("inst_app", instant_app);
        diff!("vp", virtual_preload);
        diff!("quar", quarantined);
        diff!("dist", distraction_flags);
        diff!("en", enabled_state);
        diff!("ir", install_reason);
        diff!("ur", uninstall_reason);
        diff!("fit", first_install_time);
        diff!("data", data_exists);
        diff!("mar", min_aspect_ratio);
        diff!("bu", block_uninstall);
        let set = |s: &BTreeSet<String>| Json::from(s.iter().cloned().map(Json::Str).collect::<Vec<_>>());
        j = j.with("dis", set(&self.disabled_components)).with("ena", set(&self.enabled_components));
        j = j.with("harm", self.harmful_app_warning.clone()).with("ldac", self.last_disable_app_caller.clone()).with("splash", self.splash_screen_theme.clone());
        j = j.with("susp", self.suspended_by.iter().map(|s| Json::obj().with("p", s.suspending_package.as_str()).with("m", s.dialog_message.clone())).collect::<Vec<_>>());
        j = j.with("lio", self.label_icon_overrides.iter().map(|(k, (l, i))| Json::obj().with("c", k.as_str()).with("l", l.clone()).with("i", *i)).collect::<Vec<_>>());
        j
    }
    fn from_json(j: &Json) -> PackageUserState {
        let d = PackageUserState::default();
        PackageUserState {
            installed: j.b("inst", d.installed),
            stopped: j.b("stop", d.stopped),
            not_launched: j.b("nl", d.not_launched),
            hidden: j.b("hid", d.hidden),
            instant_app: j.b("inst_app", false),
            virtual_preload: j.b("vp", false),
            quarantined: j.b("quar", false),
            suspended_by: j.arr("susp").iter().map(|s| SuspendParams { suspending_package: s.str_or("p", ""), dialog_message: s.s("m") }).collect(),
            distraction_flags: j.i("dist", 0) as i32,
            enabled_state: j.i("en", 0) as i32,
            install_reason: j.i("ir", 0) as i32,
            uninstall_reason: j.i("ur", 0) as i32,
            disabled_components: j.strs("dis").into_iter().collect(),
            enabled_components: j.strs("ena").into_iter().collect(),
            harmful_app_warning: j.s("harm"),
            last_disable_app_caller: j.s("ldac"),
            first_install_time: j.i("fit", 0),
            data_exists: j.b("data", d.data_exists),
            splash_screen_theme: j.s("splash"),
            min_aspect_ratio: j.i("mar", 0) as i32,
            label_icon_overrides: j.arr("lio").iter().map(|o| (o.str_or("c", ""), (o.s("l"), o.i("i", 0) as i32))).collect(),
            block_uninstall: j.b("bu", false),
        }
    }
}

/// `PackageSetting`.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageSetting {
    pub name: String,
    pub real_name: Option<String>,
    pub app_id: i32,
    /// Name of the shared user this package belongs to (the `SharedUserSetting` holds the app id).
    pub shared_user: Option<String>,
    /// `ApplicationInfo.flags` bits stored in the setting (`FLAG_SYSTEM`, `FLAG_DEBUGGABLE`...).
    pub flags: u32,
    /// `ApplicationInfo.privateFlags` bits (`PRIVILEGED`, `VENDOR`, `PRODUCT`, `OEM`, `ODM`, `SYSTEM_EXT`).
    pub private_flags: u32,
    pub code_path: String,
    pub legacy_native_library_path: Option<String>,
    pub primary_cpu_abi: Option<String>,
    pub secondary_cpu_abi: Option<String>,
    pub cpu_abi_override: Option<String>,
    pub version_code: i64,
    pub target_sdk_version: i32,
    pub base_revision_code: i32,
    pub split_names: Vec<String>,
    pub split_revision_codes: Vec<i32>,
    pub signing: SigningDetails,
    pub last_update_time: i64,
    pub last_modified_time: i64,
    pub install_source: InstallSource,
    /// `pkgState.updatedSystemApp`.
    pub updated_system_app: bool,
    pub leaving_shared_user: bool,
    pub force_queryable_override: bool,
    pub update_available: bool,
    pub hidden_until_installed: bool,
    pub volume_uuid: Option<String>,
    pub category_override: i32,
    pub se_info: String,
    pub debuggable: bool,
    pub users: BTreeMap<i32, PackageUserState>,
    /// Transient: the parsed package (`PackageSetting.getPkg()`), `None` for a package that was
    /// uninstalled with `DELETE_KEEP_DATA` or whose code is missing.
    pub pkg: Option<Arc<ParsedPackage>>,
}

impl PackageSetting {
    pub fn new(name: &str, code_path: &str, flags: u32, private_flags: u32) -> PackageSetting {
        PackageSetting {
            name: name.to_string(),
            real_name: None,
            app_id: 0,
            shared_user: None,
            flags,
            private_flags,
            code_path: code_path.to_string(),
            legacy_native_library_path: None,
            primary_cpu_abi: None,
            secondary_cpu_abi: None,
            cpu_abi_override: None,
            version_code: 0,
            target_sdk_version: 0,
            base_revision_code: 0,
            split_names: vec![],
            split_revision_codes: vec![],
            signing: SigningDetails::unknown(),
            last_update_time: 0,
            last_modified_time: 0,
            install_source: InstallSource::default(),
            updated_system_app: false,
            leaving_shared_user: false,
            force_queryable_override: false,
            update_available: false,
            hidden_until_installed: false,
            volume_uuid: None,
            category_override: -1,
            se_info: "default:targetSdkVersion=0".into(),
            debuggable: false,
            users: BTreeMap::new(),
            pkg: None,
        }
    }
    pub fn is_system(&self) -> bool {
        self.flags & FLAG_SYSTEM != 0
    }
    pub fn is_privileged(&self) -> bool {
        self.private_flags & PRIVATE_FLAG_PRIVILEGED != 0
    }
    pub fn is_vendor(&self) -> bool {
        self.private_flags & PRIVATE_FLAG_VENDOR != 0
    }
    pub fn is_product(&self) -> bool {
        self.private_flags & PRIVATE_FLAG_PRODUCT != 0
    }
    pub fn is_system_ext(&self) -> bool {
        self.private_flags & PRIVATE_FLAG_SYSTEM_EXT != 0
    }
    pub fn is_updated_system_app(&self) -> bool {
        self.updated_system_app
    }
    pub fn has_shared_user(&self) -> bool {
        self.shared_user.is_some()
    }
    /// `getUserStateOrDefault`.
    pub fn user_state(&self, user_id: i32) -> PackageUserState {
        self.users.get(&user_id).cloned().unwrap_or_default()
    }
    pub fn user_state_ref(&self, user_id: i32) -> Option<&PackageUserState> {
        self.users.get(&user_id)
    }
    /// Mutable per-user state, created (as "not installed") if absent.
    pub fn modify_user_state(&mut self, user_id: i32) -> &mut PackageUserState {
        self.users.entry(user_id).or_insert_with(PackageUserState::uninstalled)
    }
    pub fn installed_for(&self, user_id: i32) -> bool {
        self.users.get(&user_id).map(|u| u.installed).unwrap_or(true)
    }
    pub fn is_installed_for_any_of(&self, users: &[i32]) -> bool {
        users.iter().any(|u| self.installed_for(*u))
    }
    /// `queryInstalledUsers(users, installed)`.
    pub fn query_installed_users(&self, users: &[i32], installed: bool) -> Vec<i32> {
        users.iter().copied().filter(|u| self.installed_for(*u) == installed).collect()
    }
    pub fn first_install_time(&self) -> i64 {
        self.users.values().filter(|u| u.installed && u.first_install_time > 0).map(|u| u.first_install_time).min().unwrap_or(0)
    }
    pub fn is_hidden_until_installed(&self) -> bool {
        self.hidden_until_installed
    }

    fn to_json(&self) -> Json {
        Json::obj()
            .with("name", self.name.as_str())
            .with("real", self.real_name.clone())
            .with("appid", self.app_id)
            .with("su", self.shared_user.clone())
            .with("flags", self.flags)
            .with("pflags", self.private_flags)
            .with("code", self.code_path.as_str())
            .with("lnlp", self.legacy_native_library_path.clone())
            .with("abi1", self.primary_cpu_abi.clone())
            .with("abi2", self.secondary_cpu_abi.clone())
            .with("abio", self.cpu_abi_override.clone())
            .with("ver", self.version_code)
            .with("tsdk", self.target_sdk_version)
            .with("brev", self.base_revision_code)
            .with("splits", &self.split_names)
            .with("srev", self.split_revision_codes.iter().map(|r| Json::Int(*r as i64)).collect::<Vec<_>>())
            .with("sig", self.signing.to_json())
            .with("ut", self.last_update_time)
            .with("ft", self.last_modified_time)
            .with("src", self.install_source.to_json())
            .with("usa", self.updated_system_app)
            .with("lsu", self.leaving_shared_user)
            .with("fqo", self.force_queryable_override)
            .with("upd", self.update_available)
            .with("hui", self.hidden_until_installed)
            .with("vol", self.volume_uuid.clone())
            .with("cat", self.category_override)
            .with("se", self.se_info.as_str())
            .with("dbg", self.debuggable)
            .with("users", Json::Obj(self.users.iter().map(|(u, s)| (u.to_string(), s.to_json())).collect()))
    }

    fn from_json(j: &Json) -> PackageSetting {
        let mut ps = PackageSetting::new(&j.str_or("name", ""), &j.str_or("code", ""), j.i("flags", 0) as u32, j.i("pflags", 0) as u32);
        ps.real_name = j.s("real");
        ps.app_id = j.i("appid", 0) as i32;
        ps.shared_user = j.s("su");
        ps.legacy_native_library_path = j.s("lnlp");
        ps.primary_cpu_abi = j.s("abi1");
        ps.secondary_cpu_abi = j.s("abi2");
        ps.cpu_abi_override = j.s("abio");
        ps.version_code = j.i("ver", 0);
        ps.target_sdk_version = j.i("tsdk", 0) as i32;
        ps.base_revision_code = j.i("brev", 0) as i32;
        ps.split_names = j.strs("splits");
        ps.split_revision_codes = j.arr("srev").iter().filter_map(|x| x.as_i64()).map(|x| x as i32).collect();
        ps.signing = j.get("sig").map(SigningDetails::from_json).unwrap_or_default();
        ps.last_update_time = j.i("ut", 0);
        ps.last_modified_time = j.i("ft", 0);
        ps.install_source = j.get("src").map(InstallSource::from_json).unwrap_or_default();
        ps.updated_system_app = j.b("usa", false);
        ps.leaving_shared_user = j.b("lsu", false);
        ps.force_queryable_override = j.b("fqo", false);
        ps.update_available = j.b("upd", false);
        ps.hidden_until_installed = j.b("hui", false);
        ps.volume_uuid = j.s("vol");
        ps.category_override = j.i("cat", -1) as i32;
        ps.se_info = j.str_or("se", "default:targetSdkVersion=0");
        ps.debuggable = j.b("dbg", false);
        if let Some(Json::Obj(m)) = j.get("users") {
            for (k, v) in m {
                if let Ok(u) = k.parse::<i32>() {
                    ps.users.insert(u, PackageUserState::from_json(v));
                }
            }
        }
        ps
    }
}

/// `SharedUserSetting`.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedUserSetting {
    pub name: String,
    pub app_id: i32,
    pub flags: u32,
    pub private_flags: u32,
    /// Member packages (name-sorted).
    pub packages: BTreeSet<String>,
    /// Members that are disabled (shadowed) system packages.
    pub disabled_packages: BTreeSet<String>,
    /// `signatures.mSigningDetails`: the merged lineage of all members.
    pub signing: SigningDetails,
}

impl SharedUserSetting {
    pub fn new(name: &str, flags: u32, private_flags: u32) -> SharedUserSetting {
        SharedUserSetting { name: name.to_string(), app_id: 0, flags, private_flags, packages: BTreeSet::new(), disabled_packages: BTreeSet::new(), signing: SigningDetails::unknown() }
    }
    fn to_json(&self) -> Json {
        Json::obj().with("name", self.name.as_str()).with("appid", self.app_id).with("flags", self.flags).with("pflags", self.private_flags).with("sig", self.signing.to_json())
    }
    fn from_json(j: &Json) -> SharedUserSetting {
        let mut s = SharedUserSetting::new(&j.str_or("name", ""), j.i("flags", 0) as u32, j.i("pflags", 0) as u32);
        s.app_id = j.i("appid", 0) as i32;
        s.signing = j.get("sig").map(SigningDetails::from_json).unwrap_or_default();
        s
    }
}

/// A slot of the app-id table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdOwner {
    Package(String),
    SharedUser(String),
}

/// `AppIdSettingMap`: dense table of app ids >= 10000, sparse map below. `first_available` only moves
/// forward within a boot so a just-freed uid is not handed out again before the next restart (exactly
/// `AppIdSettingMap.setFirstAvailableAppId`).
#[derive(Debug, Clone, Default)]
pub struct AppIdMap {
    non_system: Vec<Option<IdOwner>>,
    system: BTreeMap<i32, IdOwner>,
    first_available: i32,
}

impl AppIdMap {
    pub fn new() -> AppIdMap {
        AppIdMap { non_system: vec![], system: BTreeMap::new(), first_available: FIRST_APPLICATION_UID }
    }
    /// `registerExistingAppId`: false if the id is taken.
    pub fn register_existing(&mut self, app_id: i32, owner: IdOwner) -> bool {
        if app_id >= FIRST_APPLICATION_UID {
            let idx = (app_id - FIRST_APPLICATION_UID) as usize;
            while self.non_system.len() <= idx {
                self.non_system.push(None);
            }
            if self.non_system[idx].is_some() {
                return false;
            }
            self.non_system[idx] = Some(owner);
        } else {
            if self.system.contains_key(&app_id) {
                return false;
            }
            self.system.insert(app_id, owner);
        }
        true
    }
    pub fn get(&self, app_id: i32) -> Option<&IdOwner> {
        if app_id >= FIRST_APPLICATION_UID {
            self.non_system.get((app_id - FIRST_APPLICATION_UID) as usize).and_then(|o| o.as_ref())
        } else {
            self.system.get(&app_id)
        }
    }
    pub fn remove(&mut self, app_id: i32) {
        if app_id >= FIRST_APPLICATION_UID {
            let idx = (app_id - FIRST_APPLICATION_UID) as usize;
            if idx < self.non_system.len() {
                self.non_system[idx] = None;
            }
        } else {
            self.system.remove(&app_id);
        }
        if app_id + 1 > self.first_available {
            self.first_available = app_id + 1;
        }
    }
    /// `acquireAndRegisterNewAppId`: `None` when the range is exhausted (`LAST_APPLICATION_UID`).
    pub fn acquire_new(&mut self, owner: IdOwner) -> Option<i32> {
        let start = (self.first_available - FIRST_APPLICATION_UID).max(0) as usize;
        for i in start..self.non_system.len() {
            if self.non_system[i].is_none() {
                self.non_system[i] = Some(owner);
                return Some(FIRST_APPLICATION_UID + i as i32);
            }
        }
        if self.non_system.len() as i32 > LAST_APPLICATION_UID - FIRST_APPLICATION_UID {
            return None;
        }
        self.non_system.push(Some(owner));
        Some(FIRST_APPLICATION_UID + self.non_system.len() as i32 - 1)
    }
    /// The id `acquire_new` would hand out next, without taking it.
    pub fn peek_new(&self) -> Option<i32> {
        let start = (self.first_available - FIRST_APPLICATION_UID).max(0) as usize;
        for i in start..self.non_system.len() {
            if self.non_system[i].is_none() {
                return Some(FIRST_APPLICATION_UID + i as i32);
            }
        }
        if self.non_system.len() as i32 > LAST_APPLICATION_UID - FIRST_APPLICATION_UID {
            return None;
        }
        Some(FIRST_APPLICATION_UID + self.non_system.len() as i32)
    }
    pub fn used_count(&self) -> usize {
        self.non_system.iter().filter(|o| o.is_some()).count() + self.system.len()
    }
}

/// A saved preferred activity (`PreferredActivity`): "for intents matching `filter`, use `activity`".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferredActivity {
    pub filter: IntentFilter,
    /// The match quality saved (`IntentFilter.match` result category of the chosen entry).
    pub match_: i32,
    /// The components that were in the chooser when the choice was made.
    pub set: Vec<ComponentName>,
    pub activity: ComponentName,
    pub user_id: i32,
    /// persistent (set by device policy / system: survives `clearPackagePreferredActivities`)
    pub persistent: bool,
}

/// `Settings`: all the package-manager state that is persisted.
#[derive(Debug, Clone)]
pub struct Settings {
    pub packages: BTreeMap<String, PackageSetting>,
    pub disabled_sys_packages: BTreeMap<String, PackageSetting>,
    pub shared_users: BTreeMap<String, SharedUserSetting>,
    pub app_ids: AppIdMap,
    /// new name -> original name (`<renamed-package>`)
    pub renamed_packages: BTreeMap<String, String>,
    pub preferred: Vec<PreferredActivity>,
    /// `android.settings` default browser per user (`DefaultAppProvider`).
    pub default_browser: BTreeMap<i32, String>,
    pub installed_fingerprint: Option<String>,
    pub runtime_permissions_version: BTreeMap<i32, i32>,
    /// `ChangedPackagesTracker`: (sequence, user, package) in sequence order.
    pub changed: Vec<(i32, i32, String)>,
    pub change_sequence: i32,
    /// `Settings.Global.DEFAULT_INSTALL_LOCATION` (`getInstallLocation`/`setInstallLocation`).
    pub default_install_location: i32,
}

pub const SETTINGS_FILE: &str = "packages.json";
pub const PACKAGE_LIST_FILE: &str = "packages.list";
pub const SETTINGS_VERSION: i64 = 1;

impl Default for Settings {
    fn default() -> Self {
        Settings::new()
    }
}

impl Settings {
    pub fn new() -> Settings {
        Settings {
            packages: BTreeMap::new(),
            disabled_sys_packages: BTreeMap::new(),
            shared_users: BTreeMap::new(),
            app_ids: AppIdMap::new(),
            renamed_packages: BTreeMap::new(),
            preferred: vec![],
            default_browser: BTreeMap::new(),
            installed_fingerprint: None,
            runtime_permissions_version: BTreeMap::new(),
            changed: vec![],
            change_sequence: 1,
            default_install_location: 0,
        }
    }

    /// `PackageManagerService` constructor's `addSharedUserLPw` calls: the well-known system shared users.
    pub fn add_default_shared_users(&mut self) {
        for (name, uid) in [
            ("android.uid.system", SYSTEM_UID),
            ("android.uid.phone", PHONE_UID),
            ("android.uid.log", LOG_UID),
            ("android.uid.nfc", NFC_UID),
            ("android.uid.bluetooth", BLUETOOTH_UID),
            ("android.uid.shell", SHELL_UID),
            ("android.uid.se", SE_UID),
            ("android.uid.networkstack", NETWORK_STACK_UID),
            ("android.uid.uwb", UWB_UID),
        ] {
            self.add_shared_user(name, uid, FLAG_SYSTEM, PRIVATE_FLAG_PRIVILEGED);
        }
    }

    /// `addSharedUserLPw`: register a shared user with a fixed uid. `None` if the name or uid clashes
    /// (a repeat with the same uid returns the existing one).
    pub fn add_shared_user(&mut self, name: &str, uid: i32, flags: u32, pflags: u32) -> Option<&mut SharedUserSetting> {
        if let Some(s) = self.shared_users.get(name) {
            if s.app_id == uid {
                return self.shared_users.get_mut(name);
            }
            return None;
        }
        if !self.app_ids.register_existing(uid, IdOwner::SharedUser(name.to_string())) {
            return None;
        }
        let mut s = SharedUserSetting::new(name, flags, pflags);
        s.app_id = uid;
        self.shared_users.insert(name.to_string(), s);
        self.shared_users.get_mut(name)
    }

    /// `getSharedUserLPw(name, flags, privateFlags, create)`. `Err(())` = ran out of uids.
    pub fn get_or_create_shared_user(&mut self, name: &str, flags: u32, pflags: u32, create: bool) -> Result<Option<&mut SharedUserSetting>, ()> {
        if !self.shared_users.contains_key(name) {
            if !create {
                return Ok(None);
            }
            let id = self.app_ids.acquire_new(IdOwner::SharedUser(name.to_string())).ok_or(())?;
            let mut s = SharedUserSetting::new(name, flags, pflags);
            s.app_id = id;
            self.shared_users.insert(name.to_string(), s);
        }
        Ok(self.shared_users.get_mut(name))
    }

    pub fn shared_user_of(&self, ps: &PackageSetting) -> Option<&SharedUserSetting> {
        ps.shared_user.as_ref().and_then(|n| self.shared_users.get(n))
    }

    /// The setting (package or shared user) that owns an app id (`getSettingBase`).
    pub fn owner_of_app_id(&self, app_id: i32) -> Option<&IdOwner> {
        self.app_ids.get(app_id)
    }

    /// `getPackagesForUid` source: all member package names of the id's owner.
    pub fn packages_for_app_id(&self, app_id: i32) -> Vec<String> {
        match self.app_ids.get(app_id) {
            Some(IdOwner::Package(p)) => vec![p.clone()],
            Some(IdOwner::SharedUser(s)) => self.shared_users.get(s).map(|s| s.packages.iter().cloned().collect()).unwrap_or_default(),
            None => vec![],
        }
    }

    /// Remove a package setting and release its id (`removePackageLPw`): the shared user keeps its id
    /// until it is empty (`checkAndPruneSharedUserLPw`).
    pub fn remove_package(&mut self, name: &str) -> Option<PackageSetting> {
        let ps = self.packages.remove(name)?;
        if let Some(su) = ps.shared_user.clone() {
            if let Some(s) = self.shared_users.get_mut(&su) {
                s.packages.remove(name);
            }
            self.prune_shared_user(&su);
        } else {
            self.app_ids.remove(ps.app_id);
        }
        self.renamed_packages.retain(|new, orig| new != name && orig != name);
        Some(ps)
    }

    /// `checkAndPruneSharedUserLPw`: drop a shared user with no members (and release its uid) unless it is
    /// a fixed system one.
    pub fn prune_shared_user(&mut self, su: &str) -> bool {
        let Some(s) = self.shared_users.get(su) else { return false };
        if s.packages.is_empty() && s.disabled_packages.is_empty() && s.app_id >= FIRST_APPLICATION_UID {
            let id = s.app_id;
            self.shared_users.remove(su);
            self.app_ids.remove(id);
            return true;
        }
        false
    }

    pub fn record_changed(&mut self, user_id: i32, package: &str) {
        self.change_sequence += 1;
        let seq = self.change_sequence;
        self.changed.retain(|(_, u, p)| !(*u == user_id && p == package));
        self.changed.push((seq, user_id, package.to_string()));
        if self.changed.len() > 1000 {
            self.changed.remove(0);
        }
    }

    // ---- persistence -----------------------------------------------------------------------

    pub fn to_json(&self) -> Json {
        Json::obj()
            .with("version", SETTINGS_VERSION)
            .with("fingerprint", self.installed_fingerprint.clone())
            .with("install_location", self.default_install_location)
            .with("packages", self.packages.values().map(|p| p.to_json()).collect::<Vec<_>>())
            .with("disabled", self.disabled_sys_packages.values().map(|p| p.to_json()).collect::<Vec<_>>())
            .with("shared_users", self.shared_users.values().map(|s| s.to_json()).collect::<Vec<_>>())
            .with("renamed", Json::Obj(self.renamed_packages.iter().map(|(k, v)| (k.clone(), Json::Str(v.clone()))).collect()))
            .with(
                "preferred",
                self.preferred
                    .iter()
                    .map(|p| {
                        Json::obj()
                            .with("filter", p.filter.to_json())
                            .with("match", p.match_)
                            .with("set", p.set.iter().map(|c| Json::Str(c.flatten())).collect::<Vec<_>>())
                            .with("activity", p.activity.flatten())
                            .with("user", p.user_id)
                            .with("persistent", p.persistent)
                    })
                    .collect::<Vec<_>>(),
            )
            .with("default_browser", Json::Obj(self.default_browser.iter().map(|(u, p)| (u.to_string(), Json::Str(p.clone()))).collect()))
            .with("rt_perm_version", Json::Obj(self.runtime_permissions_version.iter().map(|(u, v)| (u.to_string(), Json::Int(*v as i64))).collect()))
    }

    /// Parse persisted settings. The uid table is rebuilt from the entries (a duplicate id is dropped like
    /// `addPackageLPw`'s "Adding duplicate package, keeping first").
    pub fn from_json(j: &Json) -> Settings {
        let mut s = Settings::new();
        s.add_default_shared_users();
        s.installed_fingerprint = j.s("fingerprint");
        s.default_install_location = j.i("install_location", 0) as i32;
        for su in j.arr("shared_users") {
            let sus = SharedUserSetting::from_json(su);
            if let Some(existing) = s.shared_users.get_mut(&sus.name) {
                // a fixed system user: keep the persisted merged signature
                if existing.app_id == sus.app_id {
                    existing.signing = sus.signing;
                }
                continue;
            }
            if s.app_ids.register_existing(sus.app_id, IdOwner::SharedUser(sus.name.clone())) {
                s.shared_users.insert(sus.name.clone(), sus);
            }
        }
        for p in j.arr("packages") {
            let ps = PackageSetting::from_json(p);
            if ps.shared_user.is_none() && !s.app_ids.register_existing(ps.app_id, IdOwner::Package(ps.name.clone())) {
                continue;
            }
            if let Some(su) = &ps.shared_user {
                match s.shared_users.get_mut(su) {
                    Some(sus) => {
                        sus.packages.insert(ps.name.clone());
                    }
                    None => continue,
                }
            }
            s.packages.insert(ps.name.clone(), ps);
        }
        for p in j.arr("disabled") {
            let ps = PackageSetting::from_json(p);
            if let Some(su) = &ps.shared_user {
                if let Some(sus) = s.shared_users.get_mut(su) {
                    sus.disabled_packages.insert(ps.name.clone());
                }
            }
            s.disabled_sys_packages.insert(ps.name.clone(), ps);
        }
        if let Some(Json::Obj(m)) = j.get("renamed") {
            for (k, v) in m {
                if let Some(v) = v.as_str() {
                    s.renamed_packages.insert(k.clone(), v.to_string());
                }
            }
        }
        for p in j.arr("preferred") {
            let (Some(act), Some(filter)) = (p.s("activity").and_then(|a| ComponentName::unflatten(&a)), p.get("filter")) else { continue };
            s.preferred.push(PreferredActivity {
                filter: IntentFilter::from_json(filter),
                match_: p.i("match", 0) as i32,
                set: p.strs("set").iter().filter_map(|c| ComponentName::unflatten(c)).collect(),
                activity: act,
                user_id: p.i("user", 0) as i32,
                persistent: p.b("persistent", false),
            });
        }
        if let Some(Json::Obj(m)) = j.get("default_browser") {
            for (k, v) in m {
                if let (Ok(u), Some(v)) = (k.parse::<i32>(), v.as_str()) {
                    s.default_browser.insert(u, v.to_string());
                }
            }
        }
        if let Some(Json::Obj(m)) = j.get("rt_perm_version") {
            for (k, v) in m {
                if let (Ok(u), Some(v)) = (k.parse::<i32>(), v.as_i64()) {
                    s.runtime_permissions_version.insert(u, v as i32);
                }
            }
        }
        s
    }

    /// `writePackageListLPr`: the text file native daemons parse.
    pub fn package_list(&self, gids_for: &dyn Fn(i32) -> Vec<i32>, users: &[i32]) -> String {
        let mut out = String::new();
        for ps in self.packages.values() {
            let Some(pkg) = &ps.pkg else { continue };
            let data_path = format!("/data/user/0/{}", ps.name);
            if data_path.contains(' ') {
                continue;
            }
            let mut gids: Vec<i32> = vec![];
            for u in users {
                for g in gids_for(make_uid(*u, ps.app_id)) {
                    if !gids.contains(&g) {
                        gids.push(g);
                    }
                }
            }
            let gids_s = if gids.is_empty() { "none".to_string() } else { gids.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(",") };
            let installer = if ps.is_system() {
                "@system".to_string()
            } else if ps.is_product() {
                "@product".to_string()
            } else {
                match &ps.install_source.installer_package_name {
                    Some(i) if !i.is_empty() => i.clone(),
                    _ => "@null".to_string(),
                }
            };
            out.push_str(&format!("{} {} {} {} {} {} 0 {} 0 {}\n", pkg.package_name, ps.app_id, pkg.application.debuggable as i32, data_path, ps.se_info, gids_s, pkg.version_code, installer));
        }
        out
    }
}

/// Java's `String.hashCode()`; `ArrayMap` (the container of `mPackages`) iterates in ascending hash
/// order, which is the order apps see from `getInstalledPackages`.
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_hash_matches_jvm() {
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("a"), 97);
        assert_eq!(java_string_hash("hello"), 99162322);
        assert_eq!(java_string_hash("android"), -861391249);
    }

    #[test]
    fn app_id_allocation_never_reuses_freed_id_within_a_boot() {
        let mut m = AppIdMap::new();
        let a = m.acquire_new(IdOwner::Package("a".into())).unwrap();
        let b = m.acquire_new(IdOwner::Package("b".into())).unwrap();
        let c = m.acquire_new(IdOwner::Package("c".into())).unwrap();
        assert_eq!((a, b, c), (10000, 10001, 10002));
        m.remove(b);
        // 10001 is a hole but first_available moved past it
        assert_eq!(m.acquire_new(IdOwner::Package("d".into())), Some(10003));
        // after a "reboot" (rebuild from persisted entries) holes are reused
        let mut m2 = AppIdMap::new();
        m2.register_existing(10000, IdOwner::Package("a".into()));
        m2.register_existing(10002, IdOwner::Package("c".into()));
        assert_eq!(m2.acquire_new(IdOwner::Package("e".into())), Some(10001));
    }

    #[test]
    fn app_id_range_is_bounded() {
        let mut m = AppIdMap::new();
        for _ in 0..10000 {
            assert!(m.acquire_new(IdOwner::Package("x".into())).is_some());
        }
        assert_eq!(m.acquire_new(IdOwner::Package("overflow".into())), None);
    }

    #[test]
    fn duplicate_register_rejected() {
        let mut m = AppIdMap::new();
        assert!(m.register_existing(1000, IdOwner::SharedUser("android.uid.system".into())));
        assert!(!m.register_existing(1000, IdOwner::SharedUser("x".into())));
        assert!(m.register_existing(10005, IdOwner::Package("p".into())));
        assert!(!m.register_existing(10005, IdOwner::Package("q".into())));
    }

    #[test]
    fn settings_json_round_trip() {
        let mut s = Settings::new();
        s.add_default_shared_users();
        let su = s.get_or_create_shared_user("com.foo.uid", 0, 0, true).unwrap().unwrap();
        su.signing = SigningDetails::single(b"A");
        let su_id = su.app_id;
        let mut ps = PackageSetting::new("com.foo.a", "/data/app/~~x/com.foo.a-y", 0, 0);
        ps.app_id = su_id;
        ps.shared_user = Some("com.foo.uid".into());
        ps.version_code = 5;
        ps.users.insert(0, PackageUserState { installed: true, first_install_time: 77, hidden: true, ..PackageUserState::default() });
        ps.users.get_mut(&0).unwrap().disabled_components.insert("com.foo.a.X".into());
        s.shared_users.get_mut("com.foo.uid").unwrap().packages.insert("com.foo.a".into());
        s.packages.insert(ps.name.clone(), ps);
        s.default_browser.insert(0, "org.browser".into());
        let text = s.to_json().to_string_pretty();
        let back = Settings::from_json(&Json::parse(&text).unwrap());
        assert_eq!(back.packages["com.foo.a"].users[&0].first_install_time, 77);
        assert!(back.packages["com.foo.a"].users[&0].hidden);
        assert!(back.packages["com.foo.a"].users[&0].disabled_components.contains("com.foo.a.X"));
        assert_eq!(back.shared_users["com.foo.uid"].app_id, su_id);
        assert_eq!(back.shared_users["com.foo.uid"].signing, SigningDetails::single(b"A"));
        assert!(back.shared_users["com.foo.uid"].packages.contains("com.foo.a"));
        assert_eq!(back.default_browser[&0], "org.browser");
        assert_eq!(back.to_json(), s.to_json());
    }
}
