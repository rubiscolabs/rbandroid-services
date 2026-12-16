//! `user`: the single-user model of `UserManagerService` (+ `UserInfo`, `UserManager` constants).
//!
//! Reference: `services/core/java/com/android/server/pm/UserManagerService.java`,
//! `UserTypeFactory.java` (`getDefaultTypeFullSystem`), `core/java/android/content/pm/UserInfo.java`,
//! `core/java/android/os/UserManager.java`, `IUserManager.aidl`.
//!
//! Android 16 on a normal (non-headless) device has exactly one user at first boot:
//! id 0, type `android.os.usertype.full.SYSTEM`, flags `SYSTEM|FULL|PRIMARY|ADMIN|MAIN|INITIALIZED`
//! (`UserTypeFactory.getDefaultTypeFullSystem` + `fallbackToSingleUserLP`), no stored name (the
//! visible name is `R.string.owner_name` = "Owner"), state `RUNNING_UNLOCKED` (no lock screen).
//!
//! Shipped aconfig (tools/android/aconfig.py): `android.multiuser.hsu_not_admin` = false (headless system
//! user keeps FLAG_ADMIN), `demote_main_user` = false, `create_initial_user` = false,
//! `consistent_max_users` = true / `decouple_max_users_from_profiles` = true (max users counts full users
//! only), `logout_user_api` = true, `allow_private_profile` / `enable_private_space_features` = true,
//! `support_communal_profile` = false, `user_filter_refactoring` = false.
//!
//! The registry is generic (it accepts `add_user` so `userId` parameters other than 0 are
//! well-defined, e.g. for managed-profile shaped tests) but Rubisco only ever has user 0.
//! The `userhandle` uid math lives in [`crate::common::userhandle`].

use crate::common::{perm, userhandle::*, BroadcastIntent, Caller, Exception, Extra, JResult, PermissionHost};
use std::collections::BTreeMap;

// ---- UserInfo ---------------------------------------------------------------------------------
pub const FLAG_PRIMARY: i32 = 0x0000_0001;
pub const FLAG_ADMIN: i32 = 0x0000_0002;
pub const FLAG_GUEST: i32 = 0x0000_0004;
pub const FLAG_RESTRICTED: i32 = 0x0000_0008;
pub const FLAG_INITIALIZED: i32 = 0x0000_0010;
pub const FLAG_MANAGED_PROFILE: i32 = 0x0000_0020;
pub const FLAG_DISABLED: i32 = 0x0000_0040;
pub const FLAG_QUIET_MODE: i32 = 0x0000_0080;
pub const FLAG_EPHEMERAL: i32 = 0x0000_0100;
pub const FLAG_DEMO: i32 = 0x0000_0200;
pub const FLAG_FULL: i32 = 0x0000_0400;
pub const FLAG_SYSTEM: i32 = 0x0000_0800;
pub const FLAG_PROFILE: i32 = 0x0000_1000;
pub const FLAG_EPHEMERAL_ON_CREATE: i32 = 0x0000_2000;
pub const FLAG_MAIN: i32 = 0x0000_4000;
pub const FLAG_FOR_TESTING: i32 = 0x0000_8000;
/// `UserInfo.NO_PROFILE_GROUP_ID` (= `UserHandle.USER_NULL`)
pub const NO_PROFILE_GROUP_ID: i32 = USER_NULL;

pub const USER_TYPE_FULL_SYSTEM: &str = "android.os.usertype.full.SYSTEM";
pub const USER_TYPE_FULL_SECONDARY: &str = "android.os.usertype.full.SECONDARY";
pub const USER_TYPE_FULL_GUEST: &str = "android.os.usertype.full.GUEST";
pub const USER_TYPE_FULL_DEMO: &str = "android.os.usertype.full.DEMO";
pub const USER_TYPE_FULL_RESTRICTED: &str = "android.os.usertype.full.RESTRICTED";
pub const USER_TYPE_PROFILE_MANAGED: &str = "android.os.usertype.profile.MANAGED";
pub const USER_TYPE_PROFILE_CLONE: &str = "android.os.usertype.profile.CLONE";
pub const USER_TYPE_PROFILE_PRIVATE: &str = "android.os.usertype.profile.PRIVATE";
pub const USER_TYPE_SYSTEM_HEADLESS: &str = "android.os.usertype.system.HEADLESS";

/// `UserManager.USER_OPERATION_*`
pub const USER_OPERATION_SUCCESS: i32 = 0;
pub const USER_OPERATION_ERROR_UNKNOWN: i32 = 1;
pub const USER_OPERATION_ERROR_MANAGED_PROFILE: i32 = 2;
pub const USER_OPERATION_ERROR_MAX_RUNNING_USERS: i32 = 3;
pub const USER_OPERATION_ERROR_CURRENT_USER: i32 = 4;
pub const USER_OPERATION_ERROR_LOW_STORAGE: i32 = 5;
pub const USER_OPERATION_ERROR_MAX_USERS: i32 = 6;
pub const USER_OPERATION_ERROR_USER_ACCOUNT_ALREADY_EXISTS: i32 = 7;
pub const USER_OPERATION_ERROR_DISABLED_USER: i32 = 8;
pub const USER_OPERATION_ERROR_FEATURE_UNSUPPORTED: i32 = 9;

/// `UserManager.SWITCHABILITY_STATUS_*`
pub const SWITCHABILITY_STATUS_OK: i32 = 0;
pub const SWITCHABILITY_STATUS_USER_IN_CALL: i32 = 1;
pub const SWITCHABILITY_STATUS_USER_SWITCH_DISALLOWED: i32 = 2;
pub const SWITCHABILITY_STATUS_SYSTEM_USER_LOCKED: i32 = 4;

/// `UserManager.LOGOUTABILITY_STATUS_*`
pub const LOGOUTABILITY_STATUS_OK: i32 = 0;
pub const LOGOUTABILITY_STATUS_CANNOT_LOGOUT_SYSTEM_USER: i32 = 1;
pub const LOGOUTABILITY_STATUS_CANNOT_SWITCH: i32 = 2;
pub const LOGOUTABILITY_STATUS_DEVICE_NOT_SUPPORTED: i32 = 3;

/// `UserManager.RESTRICTION_SOURCE_*`
pub const RESTRICTION_NOT_SET: i32 = 0;
pub const RESTRICTION_SOURCE_SYSTEM: i32 = 1;
pub const RESTRICTION_SOURCE_DEVICE_OWNER: i32 = 2;
pub const RESTRICTION_SOURCE_PROFILE_OWNER: i32 = 4;

/// Common `UserManager.DISALLOW_*` keys (the full list is in `UserManager.java`; any key the
/// service is given is accepted, like `UserRestrictionsUtils.isValidRestriction` for known keys).
pub mod restriction {
    pub const DISALLOW_MODIFY_ACCOUNTS: &str = "no_modify_accounts";
    pub const DISALLOW_CONFIG_WIFI: &str = "no_config_wifi";
    pub const DISALLOW_INSTALL_APPS: &str = "no_install_apps";
    pub const DISALLOW_UNINSTALL_APPS: &str = "no_uninstall_apps";
    pub const DISALLOW_SHARE_LOCATION: &str = "no_share_location";
    pub const DISALLOW_INSTALL_UNKNOWN_SOURCES: &str = "no_install_unknown_sources";
    pub const DISALLOW_CONFIG_BLUETOOTH: &str = "no_config_bluetooth";
    pub const DISALLOW_USB_FILE_TRANSFER: &str = "no_usb_file_transfer";
    pub const DISALLOW_REMOVE_USER: &str = "no_remove_user";
    pub const DISALLOW_DEBUGGING_FEATURES: &str = "no_debugging_features";
    pub const DISALLOW_CONFIG_VPN: &str = "no_config_vpn";
    pub const DISALLOW_CONFIG_LOCATION: &str = "no_config_location";
    pub const DISALLOW_FACTORY_RESET: &str = "no_factory_reset";
    pub const DISALLOW_ADD_USER: &str = "no_add_user";
    pub const DISALLOW_ADD_MANAGED_PROFILE: &str = "no_add_managed_profile";
    pub const DISALLOW_APPS_CONTROL: &str = "no_control_apps";
    pub const DISALLOW_ADJUST_VOLUME: &str = "no_adjust_volume";
    pub const DISALLOW_OUTGOING_CALLS: &str = "no_outgoing_calls";
    pub const DISALLOW_SMS: &str = "no_sms";
    pub const DISALLOW_CREATE_WINDOWS: &str = "no_create_windows";
    pub const DISALLOW_CROSS_PROFILE_COPY_PASTE: &str = "no_cross_profile_copy_paste";
    pub const DISALLOW_RECORD_AUDIO: &str = "no_record_audio";
    pub const DISALLOW_CAMERA: &str = "no_camera";
    pub const DISALLOW_RUN_IN_BACKGROUND: &str = "no_run_in_background";
    pub const DISALLOW_USER_SWITCH: &str = "no_user_switch";
    pub const DISALLOW_PRINTING: &str = "no_printing";
    pub const DISALLOW_AUTOFILL: &str = "no_autofill";
    pub const DISALLOW_CONTENT_CAPTURE: &str = "no_content_capture";
    pub const DISALLOW_SET_WALLPAPER: &str = "no_set_wallpaper";
    pub const DISALLOW_SHARE_INTO_MANAGED_PROFILE: &str = "no_sharing_into_profile";
    pub const DISALLOW_CONFIG_DATE_TIME: &str = "no_config_date_time";
    pub const DISALLOW_CONFIG_LOCALE: &str = "no_config_locale";
    pub const ENSURE_VERIFY_APPS: &str = "ensure_verify_apps";
}

/// `android.content.pm.UserInfo`
#[derive(Debug, Clone, PartialEq)]
pub struct UserInfo {
    pub id: i32,
    pub serial_number: i32,
    pub name: Option<String>,
    pub icon_path: Option<String>,
    pub flags: i32,
    pub user_type: String,
    pub creation_time: i64,
    pub last_logged_in_time: i64,
    pub last_logged_in_fingerprint: Option<String>,
    pub profile_group_id: i32,
    pub restricted_profile_parent_id: i32,
    pub partial: bool,
    pub guest_to_remove: bool,
    pub pre_created: bool,
    pub profile_badge: i32,
}

impl UserInfo {
    pub fn new(id: i32, name: Option<&str>, flags: i32, user_type: &str) -> Self {
        UserInfo {
            id,
            serial_number: id,
            name: name.map(str::to_string),
            icon_path: None,
            flags,
            user_type: user_type.to_string(),
            creation_time: 0,
            last_logged_in_time: 0,
            last_logged_in_fingerprint: None,
            profile_group_id: NO_PROFILE_GROUP_ID,
            restricted_profile_parent_id: NO_PROFILE_GROUP_ID,
            partial: false,
            guest_to_remove: false,
            pre_created: false,
            profile_badge: 0,
        }
    }
    pub fn is_primary(&self) -> bool { self.flags & FLAG_PRIMARY != 0 }
    pub fn is_admin(&self) -> bool { self.flags & FLAG_ADMIN != 0 }
    pub fn is_guest(&self) -> bool { self.flags & FLAG_GUEST != 0 }
    pub fn is_restricted(&self) -> bool { self.flags & FLAG_RESTRICTED != 0 }
    pub fn is_managed_profile(&self) -> bool { self.flags & FLAG_MANAGED_PROFILE != 0 }
    pub fn is_profile(&self) -> bool { self.flags & FLAG_PROFILE != 0 }
    pub fn is_enabled(&self) -> bool { self.flags & FLAG_DISABLED == 0 }
    pub fn is_quiet_mode_enabled(&self) -> bool { self.flags & FLAG_QUIET_MODE != 0 }
    pub fn is_ephemeral(&self) -> bool { self.flags & FLAG_EPHEMERAL != 0 }
    pub fn is_initialized(&self) -> bool { self.flags & FLAG_INITIALIZED != 0 }
    pub fn is_demo(&self) -> bool { self.flags & FLAG_DEMO != 0 }
    pub fn is_full(&self) -> bool { self.flags & FLAG_FULL != 0 }
    pub fn is_system(&self) -> bool { self.flags & FLAG_SYSTEM != 0 }
    pub fn is_main(&self) -> bool { self.flags & FLAG_MAIN != 0 }
    pub fn supports_switch_to(&self) -> bool {
        !self.partial && !self.guest_to_remove && self.is_enabled() && !self.is_profile()
    }
}

/// `UserState.STATE_*` of the activity-manager side (`com.android.server.am.UserState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UserRunState {
    Booting = 0,
    RunningLocked = 1,
    RunningUnlocking = 2,
    RunningUnlocked = 3,
    Stopping = 4,
    Shutdown = 5,
}

/// `Bundle` of boolean restrictions: key -> value (only `true` keys are "set").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserRestrictions(pub BTreeMap<String, bool>);

impl UserRestrictions {
    pub fn get(&self, key: &str) -> bool { self.0.get(key).copied().unwrap_or(false) }
    pub fn set(&mut self, key: &str, v: bool) { self.0.insert(key.to_string(), v); }
    /// Keys whose value is `true`, sorted.
    pub fn enabled_keys(&self) -> Vec<String> {
        self.0.iter().filter(|(_, v)| **v).map(|(k, _)| k.clone()).collect()
    }
    pub fn is_empty(&self) -> bool { self.0.values().all(|v| !*v) }
}

/// Effects of the user core.
#[derive(Debug, Clone, PartialEq)]
pub enum UserEffect {
    /// Broadcast for the broadcast core (`ACTION_USER_*`).
    Broadcast(BroadcastIntent),
    /// The set of users / user data changed and the host should persist it (`writeUserListLP`).
    PersistUsers,
}

/// Product configuration.
#[derive(Debug, Clone)]
pub struct UserConfig {
    /// `R.string.owner_name`
    pub owner_name: String,
    pub guest_name: String,
    pub unnamed_user_name: String,
    /// `UserManager.getMaxSupportedUsers`; Rubisco: 1 (no multi-user).
    pub max_users: i32,
    pub headless_system_user: bool,
    /// Creation time of user 0 (host wall clock at first boot).
    pub creation_time: i64,
}

impl Default for UserConfig {
    fn default() -> Self {
        UserConfig {
            owner_name: "Owner".into(),
            guest_name: "Guest".into(),
            unnamed_user_name: "New user".into(),
            max_users: 1,
            headless_system_user: false,
            creation_time: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct UserData {
    info: UserInfo,
    base_restrictions: UserRestrictions,
    account: Option<String>,
    start_realtime: i64,
    unlock_realtime: i64,
}

/// The `UserManagerService` core.
#[derive(Debug)]
pub struct UserManagerCore {
    cfg: UserConfig,
    users: BTreeMap<i32, UserData>,
    states: BTreeMap<i32, UserRunState>,
    current_user: i32,
    next_serial: i32,
    app_restrictions: BTreeMap<(i32, String), BTreeMap<String, String>>,
    default_guest_restrictions: UserRestrictions,
    effects: Vec<UserEffect>,
}

impl UserManagerCore {
    /// `fallbackToSingleUserLP`: create the system user.
    pub fn new(cfg: UserConfig) -> Self {
        let (ty, base) = if cfg.headless_system_user {
            (USER_TYPE_SYSTEM_HEADLESS, FLAG_SYSTEM | FLAG_PRIMARY | FLAG_ADMIN)
        } else {
            (USER_TYPE_FULL_SYSTEM, FLAG_SYSTEM | FLAG_FULL | FLAG_PRIMARY | FLAG_ADMIN | FLAG_MAIN)
        };
        let mut info = UserInfo::new(USER_SYSTEM, None, base | FLAG_INITIALIZED, ty);
        info.creation_time = cfg.creation_time;
        info.profile_group_id = USER_SYSTEM;
        let mut core = UserManagerCore {
            cfg,
            users: BTreeMap::new(),
            states: BTreeMap::new(),
            current_user: USER_SYSTEM,
            next_serial: 10, // MIN_USER_ID in UMS
            app_restrictions: BTreeMap::new(),
            default_guest_restrictions: {
                let mut r = UserRestrictions::default();
                r.set(restriction::DISALLOW_SMS, true);
                r.set(restriction::DISALLOW_INSTALL_UNKNOWN_SOURCES, true);
                r.set(restriction::DISALLOW_OUTGOING_CALLS, true);
                r.set(restriction::DISALLOW_UNINSTALL_APPS, true);
                r.set(restriction::DISALLOW_CONFIG_WIFI, false);
                r
            },
            effects: Vec::new(),
        };
        core.users.insert(
            USER_SYSTEM,
            UserData {
                info,
                base_restrictions: UserRestrictions::default(),
                account: None,
                start_realtime: 0,
                unlock_realtime: 0,
            },
        );
        core
    }

    pub fn take_effects(&mut self) -> Vec<UserEffect> {
        std::mem::take(&mut self.effects)
    }

    fn user_broadcast(action: &str, user_id: i32) -> UserEffect {
        UserEffect::Broadcast(
            BroadcastIntent::new(action, USER_ALL).extra("android.intent.extra.user_handle", Extra::Int(user_id)),
        )
    }

    // ---- boot / lifecycle ---------------------------------------------------------------------

    /// Start the system user as `ActivityManagerService.systemReady`/`UserController.startUser`
    /// does for user 0 with no credential: STARTED -> UNLOCKING -> UNLOCKED (RUNNING_UNLOCKED).
    /// Emits `ACTION_USER_STARTED`, `ACTION_USER_STARTING`, `ACTION_USER_UNLOCKED`.
    /// (`ACTION_USER_UNLOCKING` is an internal system_server-only callback, not a broadcast, and
    /// `LOCKED_BOOT_COMPLETED`/`BOOT_COMPLETED` belong to the activity core.)
    pub fn start_system_user(&mut self, now_realtime: i64) {
        self.set_user_running(USER_SYSTEM, now_realtime);
    }

    fn set_user_running(&mut self, user_id: i32, now_realtime: i64) {
        if !self.users.contains_key(&user_id) {
            return;
        }
        self.states.insert(user_id, UserRunState::Booting);
        if let Some(u) = self.users.get_mut(&user_id) {
            u.start_realtime = now_realtime;
        }
        self.effects.push(Self::user_broadcast("android.intent.action.USER_STARTED", user_id));
        self.effects.push(Self::user_broadcast("android.intent.action.USER_STARTING", user_id));
        // No credential => unlocks immediately (no lockscreen in Rubisco).
        self.states.insert(user_id, UserRunState::RunningUnlocking);
        self.states.insert(user_id, UserRunState::RunningUnlocked);
        if let Some(u) = self.users.get_mut(&user_id) {
            u.unlock_realtime = now_realtime;
        }
        self.effects.push(Self::user_broadcast("android.intent.action.USER_UNLOCKED", user_id));
    }

    pub fn user_state(&self, user_id: i32) -> Option<UserRunState> {
        self.states.get(&user_id).copied()
    }

    /// Host-driven shutdown (`UserController.shutdown`): STOPPING -> SHUTDOWN.
    pub fn shutdown(&mut self) {
        for (_, s) in self.states.iter_mut() {
            *s = UserRunState::Shutdown;
        }
    }

    pub fn current_user_id(&self) -> i32 { self.current_user }

    /// Add a user (host side, e.g. tests of profile-group logic). Returns the assigned serial.
    pub fn add_user(&mut self, mut info: UserInfo) -> i32 {
        if info.serial_number == info.id && info.id != USER_SYSTEM {
            info.serial_number = self.next_serial;
            self.next_serial += 1;
        }
        let id = info.id;
        let serial = info.serial_number;
        self.users.insert(
            id,
            UserData { info, base_restrictions: UserRestrictions::default(), account: None, start_realtime: 0, unlock_realtime: 0 },
        );
        self.effects.push(Self::user_broadcast("android.intent.action.USER_ADDED", id));
        self.effects.push(UserEffect::PersistUsers);
        serial
    }

    // ---- helpers ------------------------------------------------------------------------------
    fn same_profile_group(&self, a: i32, b: i32) -> bool {
        if a == b {
            return true;
        }
        match (self.users.get(&a), self.users.get(&b)) {
            (Some(x), Some(y)) => {
                x.info.profile_group_id != NO_PROFILE_GROUP_ID && x.info.profile_group_id == y.info.profile_group_id
            }
            _ => false,
        }
    }

    fn has_manage_users(h: &dyn PermissionHost, c: Caller) -> bool {
        c.uid == SYSTEM_UID || c.uid == ROOT_UID || h.has_permission(c.uid, c.pid, perm::MANAGE_USERS)
    }
    fn has_create_users(h: &dyn PermissionHost, c: Caller) -> bool {
        Self::has_manage_users(h, c) || h.has_permission(c.uid, c.pid, perm::CREATE_USERS)
    }
    fn has_query_or_create(h: &dyn PermissionHost, c: Caller) -> bool {
        Self::has_create_users(h, c) || h.has_permission(c.uid, c.pid, perm::QUERY_USERS)
    }

    /// `checkManageOrInteractPermissionIfCallerInOtherProfileGroup`
    fn check_manage_or_interact(&self, h: &dyn PermissionHost, c: Caller, user_id: i32, name: &str) -> JResult<()> {
        let cu = c.user_id();
        if cu == user_id || self.same_profile_group(cu, user_id) {
            return Ok(());
        }
        if Self::has_manage_users(h, c) || h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Ok(());
        }
        Err(Exception::security(format!(
            "You need INTERACT_ACROSS_USERS or MANAGE_USERS permission to: check {name}"
        )))
    }

    fn check_query_or_create(&self, h: &dyn PermissionHost, c: Caller, name: &str) -> JResult<()> {
        if Self::has_query_or_create(h, c) {
            Ok(())
        } else {
            Err(Exception::security(format!(
                "You need MANAGE_USERS, CREATE_USERS, or QUERY_USERS permission to: {name}"
            )))
        }
    }

    fn check_manage_users(&self, h: &dyn PermissionHost, c: Caller, name: &str) -> JResult<()> {
        if Self::has_manage_users(h, c) {
            Ok(())
        } else {
            Err(Exception::security(format!("You need MANAGE_USERS permission to: {name}")))
        }
    }

    fn with_name(&self, info: &UserInfo) -> UserInfo {
        let mut i = info.clone();
        if i.name.is_none() {
            if i.id == USER_SYSTEM {
                i.name = Some(self.cfg.owner_name.clone());
            } else if i.is_guest() {
                i.name = Some(self.cfg.guest_name.clone());
            }
        }
        i
    }

    // ---- IUserManager -------------------------------------------------------------------------

    /// `getUserInfo(userId)`: null when unknown; "Owner" fills in user 0's name.
    pub fn get_user_info(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<Option<UserInfo>> {
        self.check_query_or_create(h, c, "query user")?;
        Ok(self.users.get(&user_id).map(|u| self.with_name(&u.info)))
    }

    /// `getUserPropertiesInternal(userId) != null`: the user exists and is not partial (no permission check:
    /// the caller does `checkQueryOrInteractPermissionIfCallerInOtherProfileGroup`).
    pub fn user_exists(&self, user_id: i32) -> bool {
        self.users.get(&user_id).is_some_and(|u| !u.info.partial)
    }

    /// `getUsers(excludeDying)`: all non-partial users (names filled in).
    pub fn get_users(&self, h: &dyn PermissionHost, c: Caller, _exclude_dying: bool) -> JResult<Vec<UserInfo>> {
        self.check_query_or_create(h, c, "query users")?;
        Ok(self
            .users
            .values()
            .filter(|u| !u.info.partial && !u.info.guest_to_remove && !u.info.pre_created)
            .map(|u| self.with_name(&u.info))
            .collect())
    }

    /// `getProfiles(userId, enabledOnly)`: the users of the profile group of `userId`.
    pub fn get_profiles(&self, h: &dyn PermissionHost, c: Caller, user_id: i32, enabled_only: bool) -> JResult<Vec<UserInfo>> {
        if user_id != c.user_id() {
            self.check_query_or_create(h, c, &format!("getting profiles related to user {user_id}"))?;
        }
        Ok(self
            .profile_ids(user_id, enabled_only)
            .into_iter()
            .filter_map(|id| self.users.get(&id).map(|u| self.with_name(&u.info)))
            .collect())
    }

    /// `getProfileIds(userId, enabledOnly)`
    pub fn get_profile_ids(&self, h: &dyn PermissionHost, c: Caller, user_id: i32, enabled_only: bool) -> JResult<Vec<i32>> {
        if user_id != c.user_id() {
            self.check_query_or_create(h, c, &format!("getting profiles related to user {user_id}"))?;
        }
        Ok(self.profile_ids(user_id, enabled_only))
    }

    fn profile_ids(&self, user_id: i32, enabled_only: bool) -> Vec<i32> {
        let Some(me) = self.users.get(&user_id) else { return Vec::new() };
        if me.info.partial || me.info.guest_to_remove {
            return Vec::new();
        }
        self.users
            .values()
            .filter(|u| {
                (u.info.id == user_id || self.same_profile_group(user_id, u.info.id))
                    && !u.info.partial
                    && !u.info.guest_to_remove
                    && (!enabled_only || u.info.is_enabled())
            })
            .map(|u| u.info.id)
            .collect()
    }

    /// `getProfileParent(userId)`: null for non-profiles
    pub fn get_profile_parent(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<Option<UserInfo>> {
        if c.user_id() != user_id {
            self.check_manage_users(h, c, "get the profile parent")?;
        }
        let Some(u) = self.users.get(&user_id) else { return Ok(None) };
        if !u.info.is_profile() {
            return Ok(None);
        }
        let pg = u.info.profile_group_id;
        Ok(self.users.get(&pg).map(|p| self.with_name(&p.info)))
    }

    pub fn get_profile_parent_id(&self, user_id: i32) -> i32 {
        match self.users.get(&user_id) {
            Some(u) if u.info.is_profile() => u.info.profile_group_id,
            _ => user_id,
        }
    }

    /// `isSameProfileGroup`
    pub fn is_same_profile_group(&self, h: &dyn PermissionHost, c: Caller, a: i32, b: i32) -> JResult<bool> {
        if c.user_id() != a {
            self.check_manage_users(h, c, "check if in the same profile group")?;
        }
        Ok(self.same_profile_group(a, b))
    }

    pub fn is_headless_system_user_mode(&self) -> bool { self.cfg.headless_system_user }

    /// `isUserOfType(userId, userType)`
    pub fn is_user_of_type(&self, user_id: i32, user_type: &str) -> bool {
        self.users.get(&user_id).map(|u| u.info.user_type == user_type).unwrap_or(false)
    }

    pub fn get_profile_type(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<String> {
        if c.user_id() != user_id {
            self.check_query_or_create(h, c, "get the profile type")?;
        }
        Ok(self.users.get(&user_id).filter(|u| u.info.is_profile()).map(|u| u.info.user_type.clone()).unwrap_or_default())
    }

    /// `getUserName()` of the caller's user. `""` when unknown.
    pub fn get_user_name(&self, h: &dyn PermissionHost, c: Caller) -> JResult<String> {
        if !Self::has_query_or_create(h, c) && !h.has_permission(c.uid, c.pid, "android.permission.GET_ACCOUNTS_PRIVILEGED") {
            return Err(Exception::security(
                "You need MANAGE_USERS, CREATE_USERS, QUERY_USERS, or GET_ACCOUNTS_PRIVILEGED permissions to: get user name",
            ));
        }
        Ok(self
            .users
            .get(&c.user_id())
            .map(|u| self.with_name(&u.info).name.unwrap_or_default())
            .unwrap_or_default())
    }

    pub fn is_user_name_set(&self, user_id: i32) -> bool {
        self.users.get(&user_id).map(|u| u.info.name.is_some()).unwrap_or(false)
    }

    /// `setUserName`: MANAGE_USERS; unknown users are ignored; emits USER_INFO_CHANGED.
    pub fn set_user_name(&mut self, h: &dyn PermissionHost, c: Caller, user_id: i32, name: Option<&str>) -> JResult<()> {
        self.check_manage_users(h, c, "rename users")?;
        let Some(u) = self.users.get_mut(&user_id) else { return Ok(()) };
        if u.info.partial || u.info.name.as_deref() == name {
            return Ok(());
        }
        u.info.name = name.map(str::to_string);
        self.effects.push(Self::user_broadcast("android.intent.action.USER_INFO_CHANGED", user_id));
        self.effects.push(UserEffect::PersistUsers);
        Ok(())
    }

    pub fn get_user_serial_number(&self, user_id: i32) -> i32 {
        self.users.get(&user_id).map(|u| u.info.serial_number).unwrap_or(-1)
    }
    /// `getUserHandle(serial)`: -1 when unknown
    pub fn get_user_handle(&self, serial: i32) -> i32 {
        self.users.values().find(|u| u.info.serial_number == serial).map(|u| u.info.id).unwrap_or(-1)
    }
    pub fn get_user_creation_time(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<i64> {
        if c.user_id() != user_id {
            self.check_manage_users(h, c, "query user creation time")?;
        }
        Ok(self.users.get(&user_id).map(|u| u.info.creation_time).unwrap_or(0))
    }

    pub fn is_admin_user(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        if c.user_id() != user_id && !Self::has_manage_users(h, c) {
            return Err(Exception::security(format!("You need MANAGE_USERS permission to query if u={user_id} is an admin user")));
        }
        Ok(self.users.get(&user_id).map(|u| u.info.is_admin()).unwrap_or(false))
    }
    pub fn is_demo_user(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        if c.user_id() != user_id && !Self::has_manage_users(h, c) {
            return Err(Exception::security(format!("You need MANAGE_USERS permission to query if u={user_id} is a demo user")));
        }
        Ok(self.users.get(&user_id).map(|u| u.info.is_demo()).unwrap_or(false))
    }
    pub fn is_restricted(&self, user_id: i32) -> bool {
        self.users.get(&user_id).map(|u| u.info.is_restricted()).unwrap_or(false)
    }
    pub fn is_main_user(&self, user_id: i32) -> bool {
        self.users.get(&user_id).map(|u| u.info.is_main()).unwrap_or(false)
    }
    /// `getMainUserId`: the user with FLAG_MAIN, or `USER_NULL`.
    pub fn get_main_user_id(&self) -> i32 {
        self.users.values().find(|u| u.info.is_main() && !u.info.partial).map(|u| u.info.id).unwrap_or(USER_NULL)
    }
    /// `getPrimaryUser`
    pub fn get_primary_user(&self, h: &dyn PermissionHost, c: Caller) -> JResult<Option<UserInfo>> {
        self.check_manage_users(h, c, "query users")?;
        Ok(self.users.values().find(|u| u.info.is_primary() && !u.info.partial).map(|u| self.with_name(&u.info)))
    }

    /// `isQuietModeEnabled(userId)`: only profiles can be quiet.
    pub fn is_quiet_mode_enabled(&self, user_id: i32) -> bool {
        self.users.get(&user_id).map(|u| u.info.is_profile() && u.info.is_quiet_mode_enabled()).unwrap_or(false)
    }

    // -- state queries -----------------------------------------------------------------------

    pub fn is_user_running(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        self.check_manage_or_interact(h, c, user_id, "isUserRunning")?;
        Ok(match self.states.get(&user_id) {
            None | Some(UserRunState::Stopping) | Some(UserRunState::Shutdown) => false,
            Some(_) => true,
        })
    }
    pub fn is_user_unlocked(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        self.check_manage_or_interact(h, c, user_id, "isUserUnlocked")?;
        Ok(self.unlocked(user_id))
    }
    fn unlocked(&self, user_id: i32) -> bool {
        // StorageManager.isCeStorageUnlocked is true for stopping users: our CE storage is
        // never locked.
        match self.states.get(&user_id) {
            Some(UserRunState::RunningUnlocked) | Some(UserRunState::Stopping) | Some(UserRunState::Shutdown) => true,
            _ => false,
        }
    }
    pub fn is_user_unlocking_or_unlocked(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        self.check_manage_or_interact(h, c, user_id, "isUserUnlockingOrUnlocked")?;
        Ok(match self.states.get(&user_id) {
            Some(UserRunState::RunningUnlocking) | Some(UserRunState::RunningUnlocked) => true,
            Some(UserRunState::Stopping) | Some(UserRunState::Shutdown) => true,
            _ => false,
        })
    }
    /// `isUserForeground`: `userId == current`
    pub fn is_user_foreground(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        if c.user_id() != user_id && !Self::has_manage_users(h, c) && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Err(Exception::security(format!(
                "Caller from user {} needs MANAGE_USERS or INTERACT_ACROSS_USERS permission to check if another user ({user_id}) is running in the foreground",
                c.user_id()
            )));
        }
        Ok(user_id == self.current_user)
    }
    /// `isUserVisible`: the current user (and its profiles when running) is visible.
    pub fn is_user_visible(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        if c.user_id() != user_id && !Self::has_manage_users(h, c) && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Err(Exception::security(format!(
                "Caller from user {} needs MANAGE_USERS or INTERACT_ACROSS_USERS permission to check if another user ({user_id}) is visible",
                c.user_id()
            )));
        }
        Ok(self.visible(user_id))
    }
    fn visible(&self, user_id: i32) -> bool {
        self.users.contains_key(&user_id)
            && self.is_running_state(user_id)
            && (user_id == self.current_user || (self.same_profile_group(user_id, self.current_user) && !self.is_quiet_mode_enabled(user_id)))
    }
    fn is_running_state(&self, user_id: i32) -> bool {
        !matches!(self.states.get(&user_id), None | Some(UserRunState::Stopping) | Some(UserRunState::Shutdown))
    }
    pub fn get_visible_users(&self, h: &dyn PermissionHost, c: Caller) -> JResult<Vec<i32>> {
        if !Self::has_manage_users(h, c) && !h.has_permission(c.uid, c.pid, perm::INTERACT_ACROSS_USERS) {
            return Err(Exception::security("Caller needs MANAGE_USERS or INTERACT_ACROSS_USERS permission to get list of visible users"));
        }
        Ok(self.users.keys().copied().filter(|id| self.visible(*id)).collect())
    }
    pub fn is_foreground_user_admin(&self) -> bool {
        self.users.get(&self.current_user).map(|u| u.info.is_admin()).unwrap_or(false)
    }
    pub fn get_user_start_realtime(&self, c: Caller) -> i64 {
        self.users.get(&c.user_id()).map(|u| u.start_realtime).unwrap_or(0)
    }
    pub fn get_user_unlock_realtime(&self, c: Caller) -> i64 {
        self.users.get(&c.user_id()).map(|u| u.unlock_realtime).unwrap_or(0)
    }

    // -- switch / create / remove (single-user: refused) ---------------------------------------

    /// `getUserSwitchability`: OK flags only when more than one switchable user exists is
    /// meaningless for us; mirrors UMS: `SWITCHABILITY_STATUS_USER_SWITCH_DISALLOWED` when the
    /// restriction is set.
    pub fn get_user_switchability(&self, user_id: i32) -> i32 {
        let mut flags = SWITCHABILITY_STATUS_OK;
        if self.effective_restrictions(user_id).get(restriction::DISALLOW_USER_SWITCH) {
            flags |= SWITCHABILITY_STATUS_USER_SWITCH_DISALLOWED;
        }
        flags
    }
    /// `getUserLogoutability` (aconfig `android.multiuser.logout_user_api` = true): MANAGE_USERS;
    /// headless system user -> DEVICE_NOT_SUPPORTED (no switch-to-HSU support), user 0 ->
    /// CANNOT_LOGOUT_SYSTEM_USER, a user that cannot be switched to -> CANNOT_SWITCH.
    pub fn get_user_logoutability(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<i32> {
        self.check_manage_users(h, c, "getUserLogoutability")?;
        if self.cfg.headless_system_user {
            return Ok(LOGOUTABILITY_STATUS_DEVICE_NOT_SUPPORTED);
        }
        if user_id == USER_SYSTEM {
            return Ok(LOGOUTABILITY_STATUS_CANNOT_LOGOUT_SYSTEM_USER);
        }
        if self.get_user_switchability(user_id) != SWITCHABILITY_STATUS_OK {
            return Ok(LOGOUTABILITY_STATUS_CANNOT_SWITCH);
        }
        Ok(LOGOUTABILITY_STATUS_OK)
    }
    /// `isUserSwitcherEnabled`: needs `max_users > 1` and more than one switchable user.
    pub fn is_user_switcher_enabled(&self, _show_even_if_not_actionable: bool, user_id: i32) -> bool {
        if self.cfg.max_users <= 1 || self.effective_restrictions(user_id).get(restriction::DISALLOW_USER_SWITCH) {
            return false;
        }
        self.users.values().filter(|u| u.info.supports_switch_to()).count() > 1
    }
    /// `canAddMoreUsersOfType` / `getRemainingCreatableUserCount`
    pub fn remaining_creatable_user_count(&self, user_type: &str) -> i32 {
        if user_type == USER_TYPE_FULL_SYSTEM || user_type == USER_TYPE_SYSTEM_HEADLESS {
            return 0;
        }
        let used = self.users.values().filter(|u| !u.info.is_profile() && !u.info.partial).count() as i32;
        (self.cfg.max_users - used).max(0)
    }
    pub fn is_user_type_enabled(&self, user_type: &str) -> bool {
        matches!(user_type, USER_TYPE_FULL_SYSTEM | USER_TYPE_FULL_SECONDARY | USER_TYPE_FULL_GUEST | USER_TYPE_PROFILE_MANAGED | USER_TYPE_SYSTEM_HEADLESS)
    }
    /// `createUserWithThrow`: Rubisco has no multi-user; max users reached.
    pub fn create_user(&mut self, h: &dyn PermissionHost, c: Caller, _name: Option<&str>, user_type: &str, _flags: i32) -> JResult<UserInfo> {
        if !Self::has_create_users(h, c) {
            return Err(Exception::security("You need MANAGE_USERS or CREATE_USERS permission to: create users"));
        }
        if self.remaining_creatable_user_count(user_type) <= 0 {
            return Err(Exception::service_specific(USER_OPERATION_ERROR_MAX_USERS, "Cannot add user. Maximum user limit is reached."));
        }
        Err(Exception::service_specific(USER_OPERATION_ERROR_FEATURE_UNSUPPORTED, "multi-user is not supported on this device"))
    }
    /// `removeUser(userId)`: user 0 can never be removed -> false (UMS logs and returns false).
    pub fn remove_user(&mut self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<bool> {
        if !Self::has_create_users(h, c) {
            return Err(Exception::security("Only the system can remove users"));
        }
        if user_id == USER_SYSTEM || !self.users.contains_key(&user_id) || user_id == self.current_user {
            return Ok(false);
        }
        self.users.remove(&user_id);
        self.states.remove(&user_id);
        self.effects.push(Self::user_broadcast("android.intent.action.USER_REMOVED", user_id));
        self.effects.push(UserEffect::PersistUsers);
        Ok(true)
    }
    /// `switchUser` (IActivityManager, but modelled here): only to a running-capable user. Emits
    /// BACKGROUND/FOREGROUND/SWITCHED.
    pub fn switch_user(&mut self, target: i32) -> bool {
        match self.users.get(&target) {
            Some(u) if u.info.supports_switch_to() => {}
            _ => return false,
        }
        if target == self.current_user {
            return true;
        }
        let old = self.current_user;
        if !self.states.contains_key(&target) {
            self.set_user_running(target, 0);
        }
        self.current_user = target;
        self.effects.push(Self::user_broadcast("android.intent.action.USER_BACKGROUND", old));
        self.effects.push(Self::user_broadcast("android.intent.action.USER_FOREGROUND", target));
        self.effects.push(UserEffect::Broadcast(
            BroadcastIntent::new("android.intent.action.USER_SWITCHED", USER_ALL)
                .extra("android.intent.extra.user_handle", Extra::Int(target)),
        ));
        true
    }

    // -- restrictions --------------------------------------------------------------------------

    fn effective_restrictions(&self, user_id: i32) -> UserRestrictions {
        self.users.get(&user_id).map(|u| u.base_restrictions.clone()).unwrap_or_default()
    }

    /// `getUserRestrictions(userId)`: a clone of the effective bundle (empty when unknown).
    pub fn get_user_restrictions(&self, h: &dyn PermissionHost, c: Caller, user_id: i32) -> JResult<UserRestrictions> {
        self.check_manage_or_interact(h, c, user_id, "getUserRestrictions")?;
        Ok(self.effective_restrictions(user_id))
    }
    /// `hasUserRestriction(key, userId)`: false for unknown users.
    pub fn has_user_restriction(&self, h: &dyn PermissionHost, c: Caller, key: &str, user_id: i32) -> JResult<bool> {
        self.check_manage_or_interact(h, c, user_id, "hasUserRestriction")?;
        if !self.users.contains_key(&user_id) {
            return Ok(false);
        }
        Ok(self.effective_restrictions(user_id).get(key))
    }
    pub fn has_base_user_restriction(&self, h: &dyn PermissionHost, c: Caller, key: &str, user_id: i32) -> JResult<bool> {
        self.check_manage_users(h, c, "hasBaseUserRestriction")?;
        Ok(self.effective_restrictions(user_id).get(key))
    }
    pub fn has_user_restriction_on_any_user(&self, key: &str) -> bool {
        self.users.keys().any(|id| self.effective_restrictions(*id).get(key))
    }
    /// `getUserRestrictionSource`: system source when set (we have no device/profile owner).
    pub fn get_user_restriction_source(&self, h: &dyn PermissionHost, c: Caller, key: &str, user_id: i32) -> JResult<i32> {
        self.check_query_or_create(h, c, "call getUserRestrictionSources.")?;
        Ok(if self.effective_restrictions(user_id).get(key) { RESTRICTION_SOURCE_SYSTEM } else { RESTRICTION_NOT_SET })
    }
    /// `setUserRestriction`: MANAGE_USERS; unknown user ignored; emits `USER_INFO_CHANGED`-free
    /// (restriction changes are broadcast as `ACTION_USER_RESTRICTIONS_CHANGED` to registered
    /// receivers only).
    pub fn set_user_restriction(&mut self, h: &dyn PermissionHost, c: Caller, key: &str, value: bool, user_id: i32) -> JResult<()> {
        self.check_manage_users(h, c, "setUserRestriction")?;
        let Some(u) = self.users.get_mut(&user_id) else { return Ok(()) };
        let old = u.base_restrictions.get(key);
        u.base_restrictions.set(key, value);
        if old != value {
            let mut b = BroadcastIntent::new("android.os.action.USER_RESTRICTIONS_CHANGED", user_id);
            b.flags = crate::common::intent_flags::FLAG_RECEIVER_REGISTERED_ONLY;
            self.effects.push(UserEffect::Broadcast(b));
            self.effects.push(UserEffect::PersistUsers);
        }
        Ok(())
    }
    pub fn get_default_guest_restrictions(&self) -> UserRestrictions { self.default_guest_restrictions.clone() }
    pub fn set_default_guest_restrictions(&mut self, h: &dyn PermissionHost, c: Caller, r: UserRestrictions) -> JResult<()> {
        self.check_manage_users(h, c, "setDefaultGuestRestrictions")?;
        self.default_guest_restrictions = r;
        Ok(())
    }

    // -- application restrictions ---------------------------------------------------------------

    /// `getApplicationRestrictions(pkg)` for the caller's user (any package: UMS requires the
    /// caller to be that package or MANAGE_USERS/system -- `checkSystemOrRoot` unless same pkg;
    /// the adapter resolves "same package" and passes `caller_owns_package`).
    pub fn get_application_restrictions(&self, h: &dyn PermissionHost, c: Caller, caller_owns_package: bool, pkg: &str, user_id: i32) -> JResult<BTreeMap<String, String>> {
        if user_id != c.user_id() || !caller_owns_package {
            self.check_manage_users(h, c, "get application restrictions for other user/app")?;
        }
        Ok(self.app_restrictions.get(&(user_id, pkg.to_string())).cloned().unwrap_or_default())
    }
    pub fn set_application_restrictions(&mut self, h: &dyn PermissionHost, c: Caller, pkg: &str, r: BTreeMap<String, String>, user_id: i32) -> JResult<()> {
        self.check_manage_users(h, c, "set application restrictions")?;
        if r.is_empty() {
            self.app_restrictions.remove(&(user_id, pkg.to_string()));
        } else {
            self.app_restrictions.insert((user_id, pkg.to_string()), r);
        }
        self.effects.push(Self::user_broadcast("android.intent.action.APPLICATION_RESTRICTIONS_CHANGED", user_id));
        Ok(())
    }

    // -- account (seed) ------------------------------------------------------------------------
    pub fn get_user_account(&self, user_id: i32) -> Option<String> {
        self.users.get(&user_id).and_then(|u| u.account.clone())
    }
    pub fn set_user_account(&mut self, user_id: i32, account: Option<&str>) {
        if let Some(u) = self.users.get_mut(&user_id) {
            u.account = account.map(str::to_string);
        }
    }

    /// `R.string.owner_name` etc. for the adapter / tests.
    pub fn config(&self) -> &UserConfig { &self.cfg }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::AllowAll;

    /// A permission host that grants exactly the listed permissions.
    struct Perms(Vec<&'static str>);
    impl PermissionHost for Perms {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool { self.0.contains(&p) }
    }

    const APP: Caller = Caller::new(10_123, 4000);
    const SYS: Caller = Caller::new(1000, 100);

    fn core() -> UserManagerCore {
        let mut c = UserManagerCore::new(UserConfig::default());
        c.start_system_user(1234);
        c
    }

    #[test]
    fn user0_info_matches_android16_single_user_device() {
        let c = core();
        let u = c.get_user_info(&AllowAll, SYS, 0).unwrap().unwrap();
        assert_eq!(u.id, 0);
        assert_eq!(u.serial_number, 0);
        assert_eq!(u.name.as_deref(), Some("Owner"));
        assert_eq!(u.user_type, USER_TYPE_FULL_SYSTEM);
        assert_eq!(u.flags, 0x4c13);
        assert!(u.is_primary() && u.is_admin() && u.is_system() && u.is_full() && u.is_main() && u.is_initialized());
        assert!(!u.is_guest() && !u.is_restricted() && !u.is_managed_profile() && !u.is_profile() && !u.is_ephemeral());
        assert!(u.is_enabled());
        assert_eq!(u.profile_group_id, 0);
        assert_eq!(u.restricted_profile_parent_id, USER_NULL);
    }

    #[test]
    fn name_is_stored_unset_but_reported_as_owner() {
        let c = core();
        assert!(!c.is_user_name_set(0));
        assert_eq!(c.get_user_name(&AllowAll, SYS).unwrap(), "Owner");
    }

    #[test]
    fn get_user_name_needs_a_permission_for_plain_apps() {
        let c = core();
        let e = c.get_user_name(&Perms(vec![]), APP).unwrap_err();
        assert_eq!(e.kind, crate::common::ExceptionKind::Security);
        assert_eq!(c.get_user_name(&Perms(vec![perm::QUERY_USERS]), APP).unwrap(), "Owner");
        assert_eq!(c.get_user_name(&Perms(vec!["android.permission.GET_ACCOUNTS_PRIVILEGED"]), APP).unwrap(), "Owner");
    }

    #[test]
    fn get_users_returns_just_the_owner() {
        let c = core();
        let us = c.get_users(&AllowAll, SYS, true).unwrap();
        assert_eq!(us.len(), 1);
        assert_eq!(us[0].id, 0);
        assert!(c.get_users(&Perms(vec![]), APP, true).is_err());
    }

    #[test]
    fn get_profiles_is_only_user_zero() {
        let c = core();
        let ps = c.get_profiles(&AllowAll, Caller::new(10_005, 1), 0, false).unwrap();
        assert_eq!(ps.iter().map(|u| u.id).collect::<Vec<_>>(), vec![0]);
        assert_eq!(c.get_profile_ids(&AllowAll, APP, 0, true).unwrap(), vec![0]);
        // unknown user => empty
        assert!(c.get_profile_ids(&AllowAll, SYS, 55, false).unwrap().is_empty());
        // asking for another user than the caller's needs QUERY/CREATE/MANAGE
        assert!(c.get_profiles(&Perms(vec![]), Caller::new(1_010_001, 5), 0, false).is_err());
    }

    #[test]
    fn state_is_running_unlocked_always() {
        let c = core();
        assert_eq!(c.user_state(0), Some(UserRunState::RunningUnlocked));
        assert!(c.is_user_running(&AllowAll, APP, 0).unwrap());
        assert!(c.is_user_unlocked(&AllowAll, APP, 0).unwrap());
        assert!(c.is_user_unlocking_or_unlocked(&AllowAll, APP, 0).unwrap());
        assert!(c.is_user_foreground(&AllowAll, APP, 0).unwrap());
        assert!(c.is_user_visible(&AllowAll, APP, 0).unwrap());
        assert_eq!(c.get_visible_users(&AllowAll, SYS).unwrap(), vec![0]);
    }

    #[test]
    fn state_queries_for_other_users_need_permission() {
        let c = core();
        let user10_app = Caller::new(1_010_001, 8);
        assert!(c.is_user_running(&Perms(vec![]), user10_app, 0).is_err());
        assert!(c.is_user_unlocked(&Perms(vec![perm::INTERACT_ACROSS_USERS]), user10_app, 0).unwrap());
        assert!(c.is_user_unlocked(&Perms(vec![perm::MANAGE_USERS]), user10_app, 0).unwrap());
        // not running / unknown user
        assert!(!c.is_user_running(&AllowAll, SYS, 11).unwrap());
        assert!(!c.is_user_unlocked(&AllowAll, SYS, 11).unwrap());
    }

    #[test]
    fn before_start_the_user_is_not_running() {
        let c = UserManagerCore::new(UserConfig::default());
        assert!(!c.is_user_running(&AllowAll, SYS, 0).unwrap());
        assert!(!c.is_user_unlocked(&AllowAll, SYS, 0).unwrap());
    }

    #[test]
    fn start_system_user_emits_user_broadcasts_in_order() {
        let mut c = UserManagerCore::new(UserConfig::default());
        c.start_system_user(77);
        let acts: Vec<String> = c
            .take_effects()
            .into_iter()
            .filter_map(|e| match e { UserEffect::Broadcast(b) => Some(b.action), _ => None })
            .collect();
        assert_eq!(
            acts,
            vec![
                "android.intent.action.USER_STARTED",
                "android.intent.action.USER_STARTING",
                "android.intent.action.USER_UNLOCKED"
            ]
        );
        assert_eq!(c.get_user_start_realtime(SYS), 77);
        assert_eq!(c.get_user_unlock_realtime(SYS), 77);
    }

    #[test]
    fn broadcast_carries_user_handle_extra() {
        let mut c = UserManagerCore::new(UserConfig::default());
        c.start_system_user(0);
        let fx = c.take_effects();
        match &fx[0] {
            UserEffect::Broadcast(b) => assert_eq!(b.get("android.intent.extra.user_handle"), Some(&Extra::Int(0))),
            _ => panic!(),
        }
    }

    #[test]
    fn main_primary_admin() {
        let c = core();
        assert_eq!(c.get_main_user_id(), 0);
        assert!(c.is_main_user(0));
        assert!(c.is_admin_user(&AllowAll, SYS, 0).unwrap());
        assert!(!c.is_demo_user(&AllowAll, SYS, 0).unwrap());
        assert!(!c.is_restricted(0));
        assert!(c.is_foreground_user_admin());
        assert_eq!(c.get_primary_user(&AllowAll, SYS).unwrap().unwrap().id, 0);
        assert!(c.is_user_of_type(0, USER_TYPE_FULL_SYSTEM));
        assert!(!c.is_headless_system_user_mode());
    }

    #[test]
    fn is_admin_for_other_user_needs_manage_users() {
        let c = core();
        let user10 = Caller::new(1_010_001, 2);
        assert_eq!(c.is_admin_user(&Perms(vec![]), user10, 0).unwrap_err().kind, crate::common::ExceptionKind::Security);
    }

    #[test]
    fn quiet_mode_only_for_profiles() {
        let mut c = core();
        assert!(!c.is_quiet_mode_enabled(0));
        let mut p = UserInfo::new(10, Some("Work"), FLAG_PROFILE | FLAG_MANAGED_PROFILE | FLAG_QUIET_MODE | FLAG_INITIALIZED, USER_TYPE_PROFILE_MANAGED);
        p.profile_group_id = 0;
        c.add_user(p);
        assert!(c.is_quiet_mode_enabled(10));
        assert!(!c.is_quiet_mode_enabled(99));
    }

    #[test]
    fn profile_group_with_managed_profile() {
        let mut c = core();
        let mut p = UserInfo::new(10, Some("Work"), FLAG_PROFILE | FLAG_MANAGED_PROFILE | FLAG_INITIALIZED, USER_TYPE_PROFILE_MANAGED);
        p.profile_group_id = 0;
        c.add_user(p);
        assert_eq!(c.get_profile_ids(&AllowAll, SYS, 0, false).unwrap(), vec![0, 10]);
        assert_eq!(c.get_profile_ids(&AllowAll, SYS, 10, false).unwrap(), vec![0, 10]);
        assert_eq!(c.get_profile_parent(&AllowAll, SYS, 10).unwrap().unwrap().id, 0);
        assert!(c.get_profile_parent(&AllowAll, SYS, 0).unwrap().is_none());
        assert_eq!(c.get_profile_parent_id(10), 0);
        assert_eq!(c.get_profile_parent_id(0), 0);
        assert!(c.is_same_profile_group(&AllowAll, SYS, 0, 10).unwrap());
        // serial numbers are allocated from MIN_USER_ID=10
        assert_eq!(c.get_user_serial_number(10), 10);
        assert_eq!(c.get_user_handle(10), 10);
        assert_eq!(c.get_user_handle(77), -1);
        assert_eq!(c.get_user_serial_number(99), -1);
    }

    #[test]
    fn restrictions_default_empty_and_settable() {
        let mut c = core();
        assert!(c.get_user_restrictions(&AllowAll, APP, 0).unwrap().is_empty());
        assert!(!c.has_user_restriction(&AllowAll, APP, restriction::DISALLOW_INSTALL_APPS, 0).unwrap());
        c.set_user_restriction(&AllowAll, SYS, restriction::DISALLOW_INSTALL_APPS, true, 0).unwrap();
        assert!(c.has_user_restriction(&AllowAll, APP, restriction::DISALLOW_INSTALL_APPS, 0).unwrap());
        assert!(c.has_user_restriction_on_any_user(restriction::DISALLOW_INSTALL_APPS));
        assert_eq!(c.get_user_restrictions(&AllowAll, APP, 0).unwrap().enabled_keys(), vec!["no_install_apps".to_string()]);
        assert_eq!(c.get_user_restriction_source(&AllowAll, SYS, restriction::DISALLOW_INSTALL_APPS, 0).unwrap(), RESTRICTION_SOURCE_SYSTEM);
        c.set_user_restriction(&AllowAll, SYS, restriction::DISALLOW_INSTALL_APPS, false, 0).unwrap();
        assert!(!c.has_user_restriction(&AllowAll, APP, restriction::DISALLOW_INSTALL_APPS, 0).unwrap());
        assert_eq!(c.get_user_restriction_source(&AllowAll, SYS, restriction::DISALLOW_INSTALL_APPS, 0).unwrap(), RESTRICTION_NOT_SET);
    }

    #[test]
    fn set_restriction_requires_manage_users_and_ignores_unknown_user() {
        let mut c = core();
        let e = c.set_user_restriction(&Perms(vec![]), APP, "no_camera", true, 0).unwrap_err();
        assert_eq!(e.kind, crate::common::ExceptionKind::Security);
        // unknown user: silently ignored
        c.set_user_restriction(&AllowAll, SYS, "no_camera", true, 42).unwrap();
        assert!(!c.has_user_restriction(&AllowAll, SYS, "no_camera", 42).unwrap());
    }

    #[test]
    fn restriction_change_emits_broadcast_only_on_change() {
        let mut c = core();
        c.take_effects();
        c.set_user_restriction(&AllowAll, SYS, "no_camera", true, 0).unwrap();
        assert_eq!(c.take_effects().len(), 2);
        c.set_user_restriction(&AllowAll, SYS, "no_camera", true, 0).unwrap();
        assert!(c.take_effects().is_empty());
    }

    #[test]
    fn switchability_follows_restriction() {
        let mut c = core();
        assert_eq!(c.get_user_switchability(0), SWITCHABILITY_STATUS_OK);
        c.set_user_restriction(&AllowAll, SYS, restriction::DISALLOW_USER_SWITCH, true, 0).unwrap();
        assert_eq!(c.get_user_switchability(0), SWITCHABILITY_STATUS_USER_SWITCH_DISALLOWED);
        assert!(!c.is_user_switcher_enabled(true, 0));
    }

    #[test]
    fn cannot_create_or_remove_users() {
        let mut c = core();
        let e = c.create_user(&AllowAll, SYS, Some("x"), USER_TYPE_FULL_SECONDARY, 0).unwrap_err();
        assert_eq!(e.kind, crate::common::ExceptionKind::ServiceSpecific(USER_OPERATION_ERROR_MAX_USERS));
        assert!(!c.remove_user(&AllowAll, SYS, 0).unwrap());
        assert!(!c.remove_user(&AllowAll, SYS, 77).unwrap());
        assert!(c.create_user(&Perms(vec![]), APP, None, USER_TYPE_FULL_SECONDARY, 0).is_err());
        assert_eq!(c.remaining_creatable_user_count(USER_TYPE_FULL_SECONDARY), 0);
    }

    #[test]
    fn switch_and_remove_secondary_user_when_allowed() {
        let mut cfg = UserConfig::default();
        cfg.max_users = 4;
        let mut c = UserManagerCore::new(cfg);
        c.start_system_user(0);
        c.add_user(UserInfo::new(10, Some("Bob"), FLAG_FULL | FLAG_INITIALIZED, USER_TYPE_FULL_SECONDARY));
        assert!(c.is_user_switcher_enabled(true, 0));
        c.take_effects();
        assert!(c.switch_user(10));
        assert_eq!(c.current_user_id(), 10);
        assert!(c.is_user_foreground(&AllowAll, SYS, 10).unwrap());
        assert!(!c.is_user_foreground(&AllowAll, SYS, 0).unwrap());
        let acts: Vec<_> = c.take_effects().into_iter().filter_map(|e| match e { UserEffect::Broadcast(b) => Some(b.action), _ => None }).collect();
        assert!(acts.contains(&"android.intent.action.USER_SWITCHED".to_string()));
        assert!(acts.contains(&"android.intent.action.USER_BACKGROUND".to_string()));
        assert!(acts.contains(&"android.intent.action.USER_FOREGROUND".to_string()));
        // current user can't be removed
        assert!(!c.remove_user(&AllowAll, SYS, 10).unwrap());
        assert!(c.switch_user(0));
        assert!(c.remove_user(&AllowAll, SYS, 10).unwrap());
        assert!(c.get_user_info(&AllowAll, SYS, 10).unwrap().is_none());
        assert!(!c.switch_user(10));
    }

    #[test]
    fn set_user_name_rules() {
        let mut c = core();
        c.take_effects();
        assert!(c.set_user_name(&Perms(vec![]), APP, 0, Some("x")).is_err());
        c.set_user_name(&AllowAll, SYS, 0, Some("Eric")).unwrap();
        assert_eq!(c.get_user_name(&AllowAll, SYS).unwrap(), "Eric");
        assert!(c.is_user_name_set(0));
        assert_eq!(c.take_effects().len(), 2);
        c.set_user_name(&AllowAll, SYS, 0, Some("Eric")).unwrap(); // unchanged
        assert!(c.take_effects().is_empty());
        c.set_user_name(&AllowAll, SYS, 0, None).unwrap();
        assert_eq!(c.get_user_name(&AllowAll, SYS).unwrap(), "Owner");
        c.set_user_name(&AllowAll, SYS, 33, Some("ghost")).unwrap();
    }

    #[test]
    fn application_restrictions_roundtrip() {
        let mut c = core();
        let mut r = BTreeMap::new();
        r.insert("k".to_string(), "v".to_string());
        c.set_application_restrictions(&AllowAll, SYS, "com.x", r.clone(), 0).unwrap();
        assert_eq!(c.get_application_restrictions(&AllowAll, APP, true, "com.x", 0).unwrap(), r);
        // another package's restrictions need MANAGE_USERS
        assert!(c.get_application_restrictions(&Perms(vec![]), APP, false, "com.x", 0).is_err());
        c.set_application_restrictions(&AllowAll, SYS, "com.x", BTreeMap::new(), 0).unwrap();
        assert!(c.get_application_restrictions(&AllowAll, APP, true, "com.x", 0).unwrap().is_empty());
    }

    #[test]
    fn shutdown_marks_users_shutdown_but_keeps_ce_unlocked() {
        let mut c = core();
        c.shutdown();
        assert!(!c.is_user_running(&AllowAll, SYS, 0).unwrap());
        assert!(c.is_user_unlocked(&AllowAll, SYS, 0).unwrap());
    }

    #[test]
    fn logoutability_follows_logout_user_api() {
        let mut c = core();
        c.add_user(UserInfo::new(10, Some("Bob"), FLAG_FULL | FLAG_INITIALIZED, USER_TYPE_FULL_SECONDARY));
        assert_eq!(c.get_user_logoutability(&AllowAll, SYS, 0), Ok(LOGOUTABILITY_STATUS_CANNOT_LOGOUT_SYSTEM_USER));
        assert!(c.get_user_logoutability(&Perms(vec![]), APP, 0).is_err());
        assert_eq!(c.get_user_logoutability(&AllowAll, SYS, 10), Ok(LOGOUTABILITY_STATUS_OK));
        c.set_user_restriction(&AllowAll, SYS, restriction::DISALLOW_USER_SWITCH, true, 10).unwrap();
        assert_eq!(c.get_user_logoutability(&AllowAll, SYS, 10), Ok(LOGOUTABILITY_STATUS_CANNOT_SWITCH));
        let mut cfg = UserConfig::default();
        cfg.headless_system_user = true;
        let h = UserManagerCore::new(cfg);
        assert_eq!(h.get_user_logoutability(&AllowAll, SYS, 10), Ok(LOGOUTABILITY_STATUS_DEVICE_NOT_SUPPORTED));
    }

    #[test]
    fn headless_mode_flags() {
        let mut cfg = UserConfig::default();
        cfg.headless_system_user = true;
        let c = UserManagerCore::new(cfg);
        let u = c.get_user_info(&AllowAll, SYS, 0).unwrap().unwrap();
        assert_eq!(u.user_type, USER_TYPE_SYSTEM_HEADLESS);
        assert!(!u.is_full() && !u.is_main());
        assert!(c.is_headless_system_user_mode());
        assert_eq!(c.get_main_user_id(), USER_NULL);
    }
}
