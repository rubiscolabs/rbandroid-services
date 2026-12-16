//! Constants copied from the Android 16 QPR2 sources (each group cites its file).

/// `android.content.Intent` flags (core/java/android/content/Intent.java).
pub mod flags {
    pub const FLAG_FROM_BACKGROUND: u32 = 0x0000_0004;
    pub const FLAG_DEBUG_LOG_RESOLUTION: u32 = 0x0000_0008;
    pub const FLAG_EXCLUDE_STOPPED_PACKAGES: u32 = 0x0000_0010;
    pub const FLAG_INCLUDE_STOPPED_PACKAGES: u32 = 0x0000_0020;
    pub const FLAG_RECEIVER_OFFLOAD_FOREGROUND: u32 = 0x0000_0800;
    pub const FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS: u32 = 0x0020_0000;
    pub const FLAG_RECEIVER_FROM_SHELL: u32 = 0x0040_0000;
    pub const FLAG_RECEIVER_EXCLUDE_BACKGROUND: u32 = 0x0080_0000;
    pub const FLAG_RECEIVER_INCLUDE_BACKGROUND: u32 = 0x0100_0000;
    pub const FLAG_RECEIVER_BOOT_UPGRADE: u32 = 0x0200_0000;
    pub const FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT: u32 = 0x0400_0000;
    pub const FLAG_RECEIVER_NO_ABORT: u32 = 0x0800_0000;
    pub const FLAG_RECEIVER_FOREGROUND: u32 = 0x1000_0000;
    pub const FLAG_RECEIVER_REPLACE_PENDING: u32 = 0x2000_0000;
    pub const FLAG_RECEIVER_REGISTERED_ONLY: u32 = 0x4000_0000;
    pub const FLAG_RECEIVER_OFFLOAD: u32 = 0x8000_0000;
}

/// `Context.registerReceiver` flags (core/java/android/content/Context.java).
pub mod receiver_flags {
    pub const RECEIVER_VISIBLE_TO_INSTANT_APPS: i32 = 0x1;
    pub const RECEIVER_EXPORTED: i32 = 0x2;
    pub const RECEIVER_NOT_EXPORTED: i32 = 0x4;
}

/// `android.os.UserHandle` / `android.os.Process` (core/java/android/os).
pub mod user {
    pub const USER_ALL: i32 = -1;
    pub const USER_CURRENT: i32 = -2;
    pub const USER_CURRENT_OR_SELF: i32 = -3;
    pub const USER_NULL: i32 = -10000;
    pub const USER_SYSTEM: i32 = 0;
    pub const PER_USER_RANGE: i32 = 100_000;
    pub const ROOT_UID: i32 = 0;
    pub const SYSTEM_UID: i32 = 1000;
    pub const PHONE_UID: i32 = 1001;
    pub const BLUETOOTH_UID: i32 = 1002;
    pub const NFC_UID: i32 = 1027;
    pub const SE_UID: i32 = 1068;
    pub const NETWORK_STACK_UID: i32 = 1073;
    pub const SHELL_UID: i32 = 2000;
    pub const FIRST_APPLICATION_UID: i32 = 10000;
    pub const FIRST_ISOLATED_UID: i32 = 99000;
    pub const LAST_ISOLATED_UID: i32 = 99999;
    pub const INVALID_UID: i32 = -1;

    pub fn user_id(uid: i32) -> i32 {
        uid / PER_USER_RANGE
    }
    pub fn app_id(uid: i32) -> i32 {
        uid % PER_USER_RANGE
    }
    pub fn uid_for(user: i32, app_id: i32) -> i32 {
        user * PER_USER_RANGE + app_id % PER_USER_RANGE
    }
    /// `UserHandle.isCore`.
    pub fn is_core(uid: i32) -> bool {
        uid >= 0 && app_id(uid) < FIRST_APPLICATION_UID
    }
    pub fn is_same_app(a: i32, b: i32) -> bool {
        app_id(a) == app_id(b)
    }
    pub fn is_isolated(uid: i32) -> bool {
        let a = app_id(uid);
        (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&a)
    }
    /// `ActivityManager.canAccessUnexportedComponents`: root or system.
    pub fn can_access_unexported(uid: i32) -> bool {
        let a = app_id(uid);
        a == ROOT_UID || a == SYSTEM_UID
    }
}

/// `ActivityManager` return codes of `broadcastIntent` (core/java/android/app/ActivityManager.java).
pub mod ret {
    pub const BROADCAST_SUCCESS: i32 = 0;
    pub const BROADCAST_STICKY_CANT_HAVE_PERMISSION: i32 = -1;
    pub const BROADCAST_FAILED_USER_STOPPED: i32 = -2;
    /// FIRST_START_FATAL_ERROR_CODE (100) + 4.
    pub const START_CANCELED: i32 = 104;
}

/// Intent actions used by the helpers and the special cases (Intent.java).
pub mod actions {
    pub const BOOT_COMPLETED: &str = "android.intent.action.BOOT_COMPLETED";
    pub const LOCKED_BOOT_COMPLETED: &str = "android.intent.action.LOCKED_BOOT_COMPLETED";
    pub const PRE_BOOT_COMPLETED: &str = "android.intent.action.PRE_BOOT_COMPLETED";
    pub const SHUTDOWN: &str = "android.intent.action.ACTION_SHUTDOWN";
    pub const USER_INITIALIZE: &str = "android.intent.action.USER_INITIALIZE";
    pub const USER_FOREGROUND: &str = "android.intent.action.USER_FOREGROUND";
    pub const USER_BACKGROUND: &str = "android.intent.action.USER_BACKGROUND";
    pub const USER_ADDED: &str = "android.intent.action.USER_ADDED";
    pub const USER_STARTED: &str = "android.intent.action.USER_STARTED";
    pub const USER_STARTING: &str = "android.intent.action.USER_STARTING";
    pub const USER_STOPPING: &str = "android.intent.action.USER_STOPPING";
    pub const USER_STOPPED: &str = "android.intent.action.USER_STOPPED";
    pub const USER_REMOVED: &str = "android.intent.action.USER_REMOVED";
    pub const USER_SWITCHED: &str = "android.intent.action.USER_SWITCHED";
    pub const USER_UNLOCKED: &str = "android.intent.action.USER_UNLOCKED";
    pub const PACKAGE_ADDED: &str = "android.intent.action.PACKAGE_ADDED";
    pub const PACKAGE_REPLACED: &str = "android.intent.action.PACKAGE_REPLACED";
    pub const MY_PACKAGE_REPLACED: &str = "android.intent.action.MY_PACKAGE_REPLACED";
    pub const PACKAGE_REMOVED: &str = "android.intent.action.PACKAGE_REMOVED";
    pub const PACKAGE_REMOVED_INTERNAL: &str = "android.intent.action.PACKAGE_REMOVED_INTERNAL";
    pub const PACKAGE_FULLY_REMOVED: &str = "android.intent.action.PACKAGE_FULLY_REMOVED";
    pub const PACKAGE_CHANGED: &str = "android.intent.action.PACKAGE_CHANGED";
    pub const PACKAGE_RESTARTED: &str = "android.intent.action.PACKAGE_RESTARTED";
    pub const PACKAGE_DATA_CLEARED: &str = "android.intent.action.PACKAGE_DATA_CLEARED";
    pub const PACKAGES_SUSPENDED: &str = "android.intent.action.PACKAGES_SUSPENDED";
    pub const PACKAGES_UNSUSPENDED: &str = "android.intent.action.PACKAGES_UNSUSPENDED";
    pub const UID_REMOVED: &str = "android.intent.action.UID_REMOVED";
    pub const EXTERNAL_APPLICATIONS_AVAILABLE: &str =
        "android.intent.action.EXTERNAL_APPLICATIONS_AVAILABLE";
    pub const EXTERNAL_APPLICATIONS_UNAVAILABLE: &str =
        "android.intent.action.EXTERNAL_APPLICATIONS_UNAVAILABLE";
    pub const MEDIA_SCANNER_SCAN_FILE: &str = "android.intent.action.MEDIA_SCANNER_SCAN_FILE";
    pub const TIMEZONE_CHANGED: &str = "android.intent.action.TIMEZONE_CHANGED";
    pub const TIME_CHANGED: &str = "android.intent.action.TIME_SET";
    pub const CLOSE_SYSTEM_DIALOGS: &str = "android.intent.action.CLOSE_SYSTEM_DIALOGS";
    pub const APPWIDGET_UPDATE: &str = "android.appwidget.action.APPWIDGET_UPDATE";
    pub const APPWIDGET_CONFIGURE: &str = "android.appwidget.action.APPWIDGET_CONFIGURE";
    pub const CAMERA_NEW_PICTURE: &str = "android.hardware.action.NEW_PICTURE";
    pub const CAMERA_NEW_VIDEO: &str = "android.hardware.action.NEW_VIDEO";
    pub const INSTALL_SHORTCUT: &str = "com.android.launcher.action.INSTALL_SHORTCUT";
}

/// Intent extras names (Intent.java).
pub mod extras {
    pub const EXTRA_UID: &str = "android.intent.extra.UID";
    pub const EXTRA_USER_HANDLE: &str = "android.intent.extra.user_handle";
    pub const EXTRA_REPLACING: &str = "android.intent.extra.REPLACING";
    pub const EXTRA_DONT_KILL_APP: &str = "android.intent.extra.DONT_KILL_APP";
    pub const EXTRA_DATA_REMOVED: &str = "android.intent.extra.DATA_REMOVED";
    pub const EXTRA_REMOVED_FOR_ALL_USERS: &str = "android.intent.extra.REMOVED_FOR_ALL_USERS";
    pub const EXTRA_SYSTEM_UPDATE_UNINSTALL: &str = "android.intent.extra.SYSTEM_UPDATE_UNINSTALL";
    pub const EXTRA_USER_INITIATED: &str = "android.intent.extra.USER_INITIATED";
    pub const EXTRA_ARCHIVAL: &str = "android.intent.extra.ARCHIVAL";
    pub const EXTRA_CHANGED_COMPONENT_NAME_LIST: &str =
        "android.intent.extra.changed_component_name_list";
    pub const EXTRA_CHANGED_PACKAGE_LIST: &str = "android.intent.extra.changed_package_list";
    pub const EXTRA_CHANGED_UID_LIST: &str = "android.intent.extra.changed_uid_list";
    pub const EXTRA_PACKAGE_NAME: &str = "android.intent.extra.PACKAGE_NAME";
}

/// Permission names (Manifest.permission).
pub mod perm {
    pub const BROADCAST_STICKY: &str = "android.permission.BROADCAST_STICKY";
    pub const BROADCAST_PACKAGE_REMOVED: &str = "android.permission.BROADCAST_PACKAGE_REMOVED";
    pub const RECEIVE_BOOT_COMPLETED: &str = "android.permission.RECEIVE_BOOT_COMPLETED";
    pub const INTERACT_ACROSS_USERS: &str = "android.permission.INTERACT_ACROSS_USERS";
    pub const INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
    pub const MANAGE_USERS: &str = "android.permission.MANAGE_USERS";
    pub const BROADCAST_OPTION_INTERACTIVE: &str =
        "android.permission.BROADCAST_OPTION_INTERACTIVE";
    pub const CHANGE_DEVICE_IDLE_TEMP_WHITELIST: &str =
        "android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST";
    pub const START_ACTIVITIES_FROM_BACKGROUND: &str =
        "android.permission.START_ACTIVITIES_FROM_BACKGROUND";
    pub const START_FOREGROUND_SERVICES_FROM_BACKGROUND: &str =
        "android.permission.START_FOREGROUND_SERVICES_FROM_BACKGROUND";
}

/// `Build.VERSION_CODES` used by compat gates.
pub mod sdk {
    pub const O: i32 = 26;
    pub const TIRAMISU: i32 = 33;
    pub const UPSIDE_DOWN_CAKE: i32 = 34;
    pub const CUR_DEVELOPMENT: i32 = 10_000;
}

/// `IntentFilter` constants (core/java/android/content/IntentFilter.java).
pub mod filter_consts {
    pub const SYSTEM_HIGH_PRIORITY: i32 = 1000;
    pub const SYSTEM_LOW_PRIORITY: i32 = -1000;
    pub const MATCH_CATEGORY_MASK: i32 = 0xfff0000;
    pub const MATCH_ADJUSTMENT_MASK: i32 = 0x000ffff;
    pub const MATCH_ADJUSTMENT_NORMAL: i32 = 0x8000;
    pub const MATCH_CATEGORY_EMPTY: i32 = 0x0100000;
    pub const MATCH_CATEGORY_SCHEME: i32 = 0x0200000;
    pub const MATCH_CATEGORY_HOST: i32 = 0x0300000;
    pub const MATCH_CATEGORY_PORT: i32 = 0x0400000;
    pub const MATCH_CATEGORY_PATH: i32 = 0x0500000;
    pub const MATCH_CATEGORY_SCHEME_SPECIFIC_PART: i32 = 0x0580000;
    pub const MATCH_CATEGORY_TYPE: i32 = 0x0600000;
    pub const NO_MATCH_TYPE: i32 = -1;
    pub const NO_MATCH_DATA: i32 = -2;
    pub const NO_MATCH_ACTION: i32 = -3;
    pub const NO_MATCH_CATEGORY: i32 = -4;
    pub const NO_MATCH_EXTRAS: i32 = -5;
}

/// `BroadcastOptions` policy constants (core/java/android/app/BroadcastOptions.java).
pub mod options {
    pub const DELIVERY_GROUP_POLICY_ALL: i32 = 0;
    pub const DELIVERY_GROUP_POLICY_MOST_RECENT: i32 = 1;
    pub const DELIVERY_GROUP_POLICY_MERGED: i32 = 2;
    pub const DEFERRAL_POLICY_DEFAULT: i32 = 0;
    pub const DEFERRAL_POLICY_NONE: i32 = 1;
    pub const DEFERRAL_POLICY_UNTIL_ACTIVE: i32 = 2;
}
