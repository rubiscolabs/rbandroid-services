//! Constants of `PendingIntent`, `ActivityManager`, `Process`, `UserHandle` and `Build.VERSION_CODES` the cores need.

// ---- PendingIntent flags (PendingIntent.java:127-190) ----
pub const FLAG_ONE_SHOT: i32 = 1 << 30;
pub const FLAG_NO_CREATE: i32 = 1 << 29;
pub const FLAG_CANCEL_CURRENT: i32 = 1 << 28;
pub const FLAG_UPDATE_CURRENT: i32 = 1 << 27;
pub const FLAG_IMMUTABLE: i32 = 1 << 26;
pub const FLAG_MUTABLE: i32 = 1 << 25;
pub const FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT: i32 = 1 << 24;

// ---- ActivityManager.INTENT_SENDER_* (ActivityManager.java:659-695) ----
pub const INTENT_SENDER_UNKNOWN: i32 = 0;
pub const INTENT_SENDER_BROADCAST: i32 = 1;
pub const INTENT_SENDER_ACTIVITY: i32 = 2;
pub const INTENT_SENDER_ACTIVITY_RESULT: i32 = 3;
pub const INTENT_SENDER_SERVICE: i32 = 4;
pub const INTENT_SENDER_FOREGROUND_SERVICE: i32 = 5;

// ---- ActivityManager results ----
/// `FIRST_START_FATAL_ERROR_CODE (-100) + 4`.
pub const START_CANCELED: i32 = -96;
pub const START_SUCCESS: i32 = 0;
pub const BROADCAST_SUCCESS: i32 = 0;

// ---- PendingIntentRecord.CANCEL_REASON_* ----
pub const CANCEL_REASON_NULL: i32 = 0;
pub const CANCEL_REASON_USER_STOPPED: i32 = 1 << 0;
pub const CANCEL_REASON_OWNER_UNINSTALLED: i32 = 1 << 1;
pub const CANCEL_REASON_OWNER_FORCE_STOPPED: i32 = 1 << 2;
pub const CANCEL_REASON_OWNER_CANCELED: i32 = 1 << 3;
pub const CANCEL_REASON_HOSTING_ACTIVITY_DESTROYED: i32 = 1 << 4;
pub const CANCEL_REASON_SUPERSEDED: i32 = 1 << 5;
pub const CANCEL_REASON_ONE_SHOT_SENT: i32 = 1 << 6;

// ---- Process / UserHandle ----
pub const ROOT_UID: i32 = 0;
pub const SYSTEM_UID: i32 = 1000;
pub const SHELL_UID: i32 = 2000;
pub const FIRST_APPLICATION_UID: i32 = 10000;
pub const FIRST_ISOLATED_UID: i32 = 99000;
pub const LAST_ISOLATED_UID: i32 = 99999;
pub const PER_USER_RANGE: i32 = 100000;
pub const USER_ALL: i32 = -1;
pub const USER_CURRENT: i32 = -2;
pub const USER_CURRENT_OR_SELF: i32 = -3;
pub const USER_NULL: i32 = -10000;
pub const INVALID_UID: i32 = -1;
pub const INVALID_PID: i32 = -1;

// ---- Build.VERSION_CODES ----
pub const SDK_R: i32 = 30;
pub const SDK_S: i32 = 31;
pub const SDK_TIRAMISU: i32 = 33;
pub const SDK_UPSIDE_DOWN_CAKE: i32 = 34;

// ---- ActivityOptions / ComponentOptions ----
pub const MODE_BACKGROUND_ACTIVITY_START_SYSTEM_DEFINED: i32 = 0;
pub const MODE_BACKGROUND_ACTIVITY_START_ALLOWED: i32 = 1;
pub const MODE_BACKGROUND_ACTIVITY_START_DENIED: i32 = 2;
pub const MODE_BACKGROUND_ACTIVITY_START_ALLOW_ALWAYS: i32 = 3;
pub const MODE_BACKGROUND_ACTIVITY_START_ALLOW_IF_VISIBLE: i32 = 4;
pub const MODE_BACKGROUND_ACTIVITY_START_COMPAT: i32 = -1;
/// `ComponentOptions.KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED`.
pub const KEY_PENDING_INTENT_BACKGROUND_ACTIVITY_ALLOWED: &str = "android.pendingIntent.backgroundActivityAllowed";
/// `ActivityOptions.KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE`.
pub const KEY_PENDING_INTENT_CREATOR_BACKGROUND_ACTIVITY_START_MODE: &str = "android.activity.pendingIntentCreatorBackgroundActivityStartMode";
/// `ActivityOptions.KEY_PENDING_INTENT_LAUNCH_FLAGS`.
pub const KEY_PENDING_INTENT_LAUNCH_FLAGS: &str = "android.activity.pendingIntentLaunchFlags";
/// `ActivityOptions.KEY_LAUNCH_DISPLAY_ID`.
pub const KEY_LAUNCH_DISPLAY_ID: &str = "android.activity.launchDisplayId";
/// `Display.INVALID_DISPLAY`.
pub const INVALID_DISPLAY: i32 = -1;

// ---- PowerExemptionManager temp allowlist types ----
pub const TEMPORARY_ALLOW_LIST_TYPE_NONE: i32 = -1;
pub const TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_ALLOWED: i32 = 0;
pub const TEMPORARY_ALLOW_LIST_TYPE_FOREGROUND_SERVICE_NOT_ALLOWED: i32 = 1;

// ---- Permissions used by these paths ----
pub const PERM_GET_INTENT_SENDER_INTENT: &str = "android.permission.GET_INTENT_SENDER_INTENT";
pub const PERM_BROADCAST_OPTION_INTERACTIVE: &str = "android.permission.BROADCAST_OPTION_INTERACTIVE";
pub const PERM_CHANGE_DEVICE_IDLE_TEMP_WHITELIST: &str = "android.permission.CHANGE_DEVICE_IDLE_TEMP_WHITELIST";
pub const PERM_START_ACTIVITIES_FROM_BACKGROUND: &str = "android.permission.START_ACTIVITIES_FROM_BACKGROUND";
pub const PERM_START_FOREGROUND_SERVICES_FROM_BACKGROUND: &str = "android.permission.START_FOREGROUND_SERVICES_FROM_BACKGROUND";
pub const PERM_INTERACT_ACROSS_USERS: &str = "android.permission.INTERACT_ACROSS_USERS";
pub const PERM_INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
pub const PERM_FORCE_PERSISTABLE_URI_PERMISSIONS: &str = "android.permission.FORCE_PERSISTABLE_URI_PERMISSIONS";
pub const PERM_GET_APP_GRANTED_URI_PERMISSIONS: &str = "android.permission.GET_APP_GRANTED_URI_PERMISSIONS";
pub const PERM_CLEAR_APP_GRANTED_URI_PERMISSIONS: &str = "android.permission.CLEAR_APP_GRANTED_URI_PERMISSIONS";
pub const PERM_MANAGE_DOCUMENTS: &str = "android.permission.MANAGE_DOCUMENTS";

// ---- aconfig flags (values read with `tools/android/aconfig.py get android/rootfs <flag>`) ----
/// `android.security.prevent_intent_redirect`: true (READ_ONLY, FIXED).
pub const FLAG_PREVENT_INTENT_REDIRECT: bool = true;
/// `android.security.prevent_intent_redirect_collect_nested_keys_on_server_if_not_collected`: true.
pub const FLAG_COLLECT_NESTED_KEYS_ON_SERVER: bool = true;
/// `android.security.prevent_intent_redirect_throw_exception_if_nested_keys_not_collected`: false (code constant).
pub const FLAG_THROW_IF_NESTED_KEYS_NOT_COLLECTED: bool = false;
/// `android.security.content_uri_permission_apis`: true.
pub const FLAG_CONTENT_URI_PERMISSION_APIS: bool = true;
/// `com.android.window.flags.bal_check_broadcast_when_dispatched`: true.
pub const FLAG_BAL_CHECK_BROADCAST_WHEN_DISPATCHED: bool = true;

// ---- helpers on uids ----
pub fn app_id(uid: i32) -> i32 {
    uid % PER_USER_RANGE
}
pub fn user_id_of(uid: i32) -> i32 {
    uid / PER_USER_RANGE
}
pub fn is_isolated(uid: i32) -> bool {
    let a = app_id(uid);
    (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&a)
}
/// `UserHandle.isSameApp`.
pub fn is_same_app(a: i32, b: i32) -> bool {
    app_id(a) == app_id(b)
}

/// `UserHandle.formatUid` (UserHandle.java:471): `1000`, `u0a123`, `u0i5`.
pub fn format_uid(uid: i32) -> String {
    if uid < FIRST_APPLICATION_UID {
        return uid.to_string();
    }
    let a = app_id(uid);
    let mut s = format!("u{}", user_id_of(uid));
    if (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&a) {
        s.push_str(&format!("i{}", a - FIRST_ISOLATED_UID));
    } else if a >= FIRST_APPLICATION_UID {
        s.push_str(&format!("a{}", a - FIRST_APPLICATION_UID));
    } else {
        s.push_str(&format!("s{a}"));
    }
    s
}

/// `Intent.isAccessUriMode`.
pub fn is_access_uri_mode(mode: i32) -> bool {
    mode & (rbabi_intent::consts::FLAG_GRANT_READ_URI_PERMISSION | rbabi_intent::consts::FLAG_GRANT_WRITE_URI_PERMISSION) != 0
}
