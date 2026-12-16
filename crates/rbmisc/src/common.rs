//! Shared vocabulary of all `rbmisc` modules: Java exception mapping, caller identity,
//! permission queries and the `UserHandle` / `Process` uid arithmetic.
//!
//! Everything here is plain data + pure functions (CORE_DESIGN rule 1).

use std::fmt;

/// Milliseconds (uptime / elapsed realtime / RTC, depending on the call). Signed like Java `long`.
pub type Ms = i64;

/// The Java exception a binder reply must carry (what `Parcel.writeException` maps to).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExceptionKind {
    /// `java.lang.SecurityException` (EX_SECURITY, -1)
    Security,
    /// `java.lang.IllegalArgumentException` (EX_ILLEGAL_ARGUMENT, -3)
    IllegalArgument,
    /// `java.lang.NullPointerException` (EX_NULL_POINTER, -4)
    NullPointer,
    /// `java.lang.IllegalStateException` (EX_ILLEGAL_STATE, -5)
    IllegalState,
    /// `java.lang.UnsupportedOperationException` (EX_UNSUPPORTED_OPERATION, -7)
    UnsupportedOperation,
    /// `android.os.ServiceSpecificException(code)` (EX_SERVICE_SPECIFIC, -8)
    ServiceSpecific(i32),
}

/// A Java exception to be thrown to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub kind: ExceptionKind,
    pub message: String,
}

impl Exception {
    pub fn new(kind: ExceptionKind, message: impl Into<String>) -> Self {
        Exception { kind, message: message.into() }
    }
    pub fn security(m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::Security, m)
    }
    pub fn illegal_argument(m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::IllegalArgument, m)
    }
    pub fn illegal_state(m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::IllegalState, m)
    }
    pub fn null_pointer(m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::NullPointer, m)
    }
    pub fn unsupported(m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::UnsupportedOperation, m)
    }
    pub fn service_specific(code: i32, m: impl Into<String>) -> Self {
        Self::new(ExceptionKind::ServiceSpecific(code), m)
    }
}

impl fmt::Display for Exception {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}
impl std::error::Error for Exception {}

/// Result of a binder method: `Ok(value)` or a Java exception.
pub type JResult<T> = Result<T, Exception>;

/// Who is calling (`Binder.getCallingUid()/getCallingPid()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
}

impl Caller {
    pub const fn new(uid: i32, pid: i32) -> Self {
        Caller { uid, pid }
    }
    pub fn user_id(&self) -> i32 {
        userhandle::get_user_id(self.uid)
    }
    pub fn app_id(&self) -> i32 {
        userhandle::get_app_id(self.uid)
    }
}

/// Permission query seam (`Context.checkCallingOrSelfPermission` / `PermissionChecker`).
/// Every module host trait extends this.
pub trait PermissionHost {
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool;

    /// `Context.enforceCallingOrSelfPermission`: SecurityException when missing.
    fn enforce(&self, caller: Caller, permission: &str, what: &str) -> JResult<()> {
        if self.has_permission(caller.uid, caller.pid, permission) {
            Ok(())
        } else {
            Err(Exception::security(format!(
                "Neither user {} nor current process has {}.{}",
                caller.uid,
                permission,
                if what.is_empty() { String::new() } else { format!(" ({what})") }
            )))
        }
    }
}

/// A permission host that grants everything (handy for the system process itself and for tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAll;
impl PermissionHost for AllowAll {
    fn has_permission(&self, _: i32, _: i32, _: &str) -> bool {
        true
    }
}

/// Android permission names used by the cores (string constants so adapters/tests agree).
pub mod perm {
    pub const WAKE_LOCK: &str = "android.permission.WAKE_LOCK";
    pub const DEVICE_POWER: &str = "android.permission.DEVICE_POWER";
    pub const USER_ACTIVITY: &str = "android.permission.USER_ACTIVITY";
    pub const UPDATE_DEVICE_STATS: &str = "android.permission.UPDATE_DEVICE_STATS";
    pub const REBOOT: &str = "android.permission.REBOOT";
    pub const SCREEN_TIMEOUT_OVERRIDE: &str = "android.permission.SCREEN_TIMEOUT_OVERRIDE";
    pub const ACQUIRE_SLEEP_LOCK: &str = "android.permission.ACQUIRE_SLEEP_LOCK";
    pub const SET_TIME: &str = "android.permission.SET_TIME";
    pub const SET_TIME_ZONE: &str = "android.permission.SET_TIME_ZONE";
    pub const SCHEDULE_EXACT_ALARM: &str = "android.permission.SCHEDULE_EXACT_ALARM";
    pub const USE_EXACT_ALARM: &str = "android.permission.USE_EXACT_ALARM";
    pub const SCHEDULE_PRIORITIZED_ALARM: &str = "android.permission.SCHEDULE_PRIORITIZED_ALARM";
    pub const INTERACT_ACROSS_USERS: &str = "android.permission.INTERACT_ACROSS_USERS";
    pub const INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
    pub const MANAGE_USERS: &str = "android.permission.MANAGE_USERS";
    pub const CREATE_USERS: &str = "android.permission.CREATE_USERS";
    pub const QUERY_USERS: &str = "android.permission.QUERY_USERS";
    pub const READ_CLIPBOARD_IN_BACKGROUND: &str = "android.permission.READ_CLIPBOARD_IN_BACKGROUND";
    pub const SET_CLIP_SOURCE: &str = "android.permission.SET_CLIP_SOURCE";
    pub const SUPPRESS_CLIPBOARD_ACCESS_NOTIFICATION: &str =
        "android.permission.SUPPRESS_CLIPBOARD_ACCESS_NOTIFICATION";
    pub const MANAGE_CLIPBOARD_ACCESS_NOTIFICATION: &str =
        "android.permission.MANAGE_CLIPBOARD_ACCESS_NOTIFICATION";
    pub const MODIFY_DAY_NIGHT_MODE: &str = "android.permission.MODIFY_DAY_NIGHT_MODE";
    pub const CONNECTIVITY_INTERNAL: &str = "android.permission.CONNECTIVITY_INTERNAL";
    pub const ACCESS_NETWORK_STATE: &str = "android.permission.ACCESS_NETWORK_STATE";
    pub const RECEIVE_BOOT_COMPLETED: &str = "android.permission.RECEIVE_BOOT_COMPLETED";
    pub const RUN_USER_INITIATED_JOBS: &str = "android.permission.RUN_USER_INITIATED_JOBS";
    pub const MANAGE_ROLE_HOLDERS: &str = "android.permission.MANAGE_ROLE_HOLDERS";
    pub const GET_ROLE_HOLDERS: &str = "android.permission.GET_ROLE_HOLDERS";
    pub const OBSERVE_ROLE_HOLDERS: &str = "android.permission.OBSERVE_ROLE_HOLDERS";
    pub const BYPASS_ROLE_QUALIFICATION: &str = "android.permission.BYPASS_ROLE_QUALIFICATION";
    pub const MANAGE_DEVICE_IDLE: &str = "android.permission.DEVICE_POWER";
    pub const CHANGE_APP_LAUNCH_TIME_ESTIMATE: &str =
        "android.permission.CHANGE_APP_LAUNCH_TIME_ESTIMATE";
    pub const STATUS_BAR: &str = "android.permission.STATUS_BAR";
    pub const EXPAND_STATUS_BAR: &str = "android.permission.EXPAND_STATUS_BAR";
}

/// `android.os.UserHandle` + `android.os.Process` uid arithmetic (used by every other module).
/// Reference: `core/java/android/os/UserHandle.java`, `core/java/android/os/Process.java`.
pub mod userhandle {
    /// `UserHandle.PER_USER_RANGE`
    pub const PER_USER_RANGE: i32 = 100_000;
    pub const USER_ALL: i32 = -1;
    pub const USER_CURRENT: i32 = -2;
    pub const USER_CURRENT_OR_SELF: i32 = -3;
    pub const USER_NULL: i32 = -10_000;
    pub const USER_OWNER: i32 = 0;
    pub const USER_SYSTEM: i32 = 0;
    pub const USER_SERIAL_SYSTEM: i32 = 0;
    pub const MIN_SECONDARY_USER_ID: i32 = 10;
    pub const MAX_SECONDARY_USER_ID: i32 = i32::MAX / PER_USER_RANGE - 1;
    pub const ERR_GID: i32 = -1;

    pub const ROOT_UID: i32 = 0;
    pub const SYSTEM_UID: i32 = 1000;
    pub const PHONE_UID: i32 = 1001;
    pub const SHELL_UID: i32 = 2000;
    pub const NOBODY_UID: i32 = 9999;
    pub const FIRST_APPLICATION_UID: i32 = 10_000;
    pub const LAST_APPLICATION_UID: i32 = 19_999;
    pub const FIRST_SDK_SANDBOX_UID: i32 = 20_000;
    pub const LAST_SDK_SANDBOX_UID: i32 = 29_999;
    pub const FIRST_APP_ZYGOTE_ISOLATED_UID: i32 = 90_000;
    pub const LAST_APP_ZYGOTE_ISOLATED_UID: i32 = 98_999;
    pub const FIRST_ISOLATED_UID: i32 = 99_000;
    pub const LAST_ISOLATED_UID: i32 = 99_999;
    pub const SHARED_USER_GID: i32 = 9997;
    pub const FIRST_SHARED_APPLICATION_GID: i32 = 50_000;
    pub const LAST_SHARED_APPLICATION_GID: i32 = 59_999;
    pub const FIRST_APPLICATION_CACHE_GID: i32 = 20_000;

    /// `UserHandle.getUserId(uid)`
    pub fn get_user_id(uid: i32) -> i32 {
        uid / PER_USER_RANGE
    }
    /// `UserHandle.getAppId(uid)`
    pub fn get_app_id(uid: i32) -> i32 {
        uid % PER_USER_RANGE
    }
    /// `UserHandle.getUid(userId, appId)`: `appId < 0` is returned as is.
    pub fn get_uid(user_id: i32, app_id: i32) -> i32 {
        if app_id >= 0 {
            user_id.wrapping_mul(PER_USER_RANGE) + (app_id % PER_USER_RANGE)
        } else {
            app_id
        }
    }
    pub fn is_same_user(a: i32, b: i32) -> bool {
        get_user_id(a) == get_user_id(b)
    }
    pub fn is_same_app(a: i32, b: i32) -> bool {
        get_app_id(a) == get_app_id(b)
    }
    /// `Process.isIsolatedUid`
    pub fn is_isolated_uid(uid: i32) -> bool {
        let a = get_app_id(uid);
        (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&a)
            || (FIRST_APP_ZYGOTE_ISOLATED_UID..=LAST_APP_ZYGOTE_ISOLATED_UID).contains(&a)
    }
    /// `UserHandle.isIsolated`: `uid > 0 && Process.isIsolated(uid)`
    pub fn is_isolated(uid: i32) -> bool {
        uid > 0 && is_isolated_uid(uid)
    }
    /// `Process.isSdkSandboxUid`
    pub fn is_sdk_sandbox_uid(uid: i32) -> bool {
        (FIRST_SDK_SANDBOX_UID..=LAST_SDK_SANDBOX_UID).contains(&get_app_id(uid))
    }
    /// `UserHandle.isApp`: appId in [10000, 19999] (uid must be > 0).
    pub fn is_app(uid: i32) -> bool {
        if uid > 0 {
            let a = get_app_id(uid);
            (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&a)
        } else {
            false
        }
    }
    /// `UserHandle.isCore`: uid >= 0 and appId below the first application uid.
    pub fn is_core(uid: i32) -> bool {
        uid >= 0 && get_app_id(uid) < FIRST_APPLICATION_UID
    }
    /// `UserHandle.getUserGid`
    pub fn get_user_gid(user_id: i32) -> i32 {
        get_uid(user_id, SHARED_USER_GID)
    }
    /// `UserHandle.getSharedAppGid(uid)`
    pub fn get_shared_app_gid(uid: i32) -> i32 {
        get_shared_app_gid_for(get_user_id(uid), get_app_id(uid))
    }
    pub fn get_shared_app_gid_for(_user_id: i32, app_id: i32) -> i32 {
        if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
            (app_id - FIRST_APPLICATION_UID) + FIRST_SHARED_APPLICATION_GID
        } else if (ROOT_UID..=FIRST_APPLICATION_UID).contains(&app_id) {
            app_id
        } else {
            -1
        }
    }
    /// `UserHandle.getAppIdFromSharedAppGid`
    pub fn get_app_id_from_shared_app_gid(gid: i32) -> i32 {
        let app_id = get_app_id(gid) + FIRST_APPLICATION_UID - FIRST_SHARED_APPLICATION_GID;
        if app_id < 0 || app_id >= FIRST_SHARED_APPLICATION_GID {
            -1
        } else {
            app_id
        }
    }
    pub fn is_shared_app_gid(uid: i32) -> bool {
        get_app_id_from_shared_app_gid(uid) != -1
    }
    /// `UserHandle.getCacheAppGid`
    pub fn get_cache_app_gid(uid: i32) -> i32 {
        get_cache_app_gid_for(get_user_id(uid), get_app_id(uid))
    }
    pub fn get_cache_app_gid_for(user_id: i32, app_id: i32) -> i32 {
        if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
            get_uid(user_id, (app_id - FIRST_APPLICATION_UID) + FIRST_APPLICATION_CACHE_GID)
        } else {
            -1
        }
    }
    /// `Process.getAppUidForSdkSandboxUid`
    pub fn app_uid_for_sdk_sandbox_uid(uid: i32) -> Option<i32> {
        is_sdk_sandbox_uid(uid).then(|| uid - (FIRST_SDK_SANDBOX_UID - FIRST_APPLICATION_UID))
    }
    /// `Process.toSdkSandboxUid`
    pub fn sdk_sandbox_uid_for_app_uid(uid: i32) -> Option<i32> {
        is_app(uid).then(|| uid + (FIRST_SDK_SANDBOX_UID - FIRST_APPLICATION_UID))
    }
    /// `UserHandle.formatUid` ("1000", "u0a123", "u10i5", "u0ai2", "u0s5").
    pub fn format_uid(uid: i32) -> String {
        if uid < FIRST_APPLICATION_UID {
            return uid.to_string();
        }
        let mut s = format!("u{}", get_user_id(uid));
        let app_id = get_app_id(uid);
        if is_isolated_uid(app_id) {
            if app_id > FIRST_ISOLATED_UID {
                s.push_str(&format!("i{}", app_id - FIRST_ISOLATED_UID));
            } else {
                s.push_str(&format!("ai{}", app_id - FIRST_APP_ZYGOTE_ISOLATED_UID));
            }
        } else if app_id >= FIRST_APPLICATION_UID {
            s.push_str(&format!("a{}", app_id - FIRST_APPLICATION_UID));
        } else {
            s.push_str(&format!("s{app_id}"));
        }
        s
    }
    /// `UserHandle.parseUserArg`: "all", "current"/"cur", or a number.
    pub fn parse_user_arg(arg: &str) -> Result<i32, String> {
        match arg {
            "all" => Ok(USER_ALL),
            "current" | "cur" => Ok(USER_CURRENT),
            _ => arg.parse::<i32>().map_err(|_| format!("Bad user number: {arg}")),
        }
    }
}

/// `ActivityManager.PROCESS_STATE_*` (values of `ProcessStateEnum`), shared by power / alarm / job.
pub mod procstate {
    pub const UNKNOWN: i32 = -1;
    pub const PERSISTENT: i32 = 0;
    pub const PERSISTENT_UI: i32 = 1;
    pub const TOP: i32 = 2;
    pub const BOUND_TOP: i32 = 3;
    pub const FOREGROUND_SERVICE: i32 = 4;
    pub const BOUND_FOREGROUND_SERVICE: i32 = 5;
    pub const IMPORTANT_FOREGROUND: i32 = 6;
    pub const IMPORTANT_BACKGROUND: i32 = 7;
    pub const TRANSIENT_BACKGROUND: i32 = 8;
    pub const BACKUP: i32 = 9;
    pub const SERVICE: i32 = 10;
    pub const RECEIVER: i32 = 11;
    pub const TOP_SLEEPING: i32 = 12;
    pub const HEAVY_WEIGHT: i32 = 13;
    pub const HOME: i32 = 14;
    pub const LAST_ACTIVITY: i32 = 15;
    pub const CACHED_ACTIVITY: i32 = 16;
    pub const CACHED_ACTIVITY_CLIENT: i32 = 17;
    pub const CACHED_RECENT: i32 = 18;
    pub const CACHED_EMPTY: i32 = 19;
    pub const NONEXISTENT: i32 = 20;
}

/// A broadcast the adapter must hand to the broadcast core (`rbbcast`).
/// Extras are typed so the adapter can build the `Bundle` without guessing.
#[derive(Debug, Clone, PartialEq)]
pub struct BroadcastIntent {
    pub action: String,
    /// `UserHandle` to send as (`USER_ALL` = -1 for global broadcasts).
    pub user_id: i32,
    /// Sticky broadcast (`ActivityManager.broadcastStickyIntent`).
    pub sticky: bool,
    /// `Intent.FLAG_*` bits to set.
    pub flags: u32,
    /// Receiver permission (None = no permission).
    pub required_permission: Option<String>,
    pub extras: Vec<(String, Extra)>,
}

impl BroadcastIntent {
    pub fn new(action: &str, user_id: i32) -> Self {
        BroadcastIntent {
            action: action.to_string(),
            user_id,
            sticky: false,
            flags: 0,
            required_permission: None,
            extras: Vec::new(),
        }
    }
    pub fn extra(mut self, key: &str, v: Extra) -> Self {
        self.extras.push((key.to_string(), v));
        self
    }
    pub fn get(&self, key: &str) -> Option<&Extra> {
        self.extras.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

/// `Intent.FLAG_*` values used by the broadcasts the cores generate.
pub mod intent_flags {
    // Intent.java: FLAG_RECEIVER_REGISTERED_ONLY = 0x40000000, ..._REPLACE_PENDING = 0x20000000,
    // ..._FOREGROUND = 0x10000000, ..._REGISTERED_ONLY_BEFORE_BOOT = 0x04000000
    pub const FLAG_RECEIVER_REGISTERED_ONLY: u32 = 0x4000_0000;
    pub const FLAG_RECEIVER_REPLACE_PENDING: u32 = 0x2000_0000;
    pub const FLAG_RECEIVER_FOREGROUND: u32 = 0x1000_0000;
    pub const FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT: u32 = 0x0400_0000;
}

/// A typed `Bundle` value.
#[derive(Debug, Clone, PartialEq)]
pub enum Extra {
    Int(i32),
    Long(i64),
    Bool(bool),
    Str(String),
    IntArray(Vec<i32>),
    /// `ArrayList<Bundle>` (e.g. `BatteryManager.EXTRA_EVENTS`)
    BundleList(Vec<Vec<(String, Extra)>>),
}

impl Extra {
    pub fn as_int(&self) -> Option<i32> {
        if let Extra::Int(i) = self { Some(*i) } else { None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Extra::Bool(b) = self { Some(*b) } else { None }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Extra::Str(s) = self { Some(s) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::userhandle::*;

    #[test]
    fn uid_math() {
        assert_eq!(get_user_id(1_010_123), 10);
        assert_eq!(get_app_id(1_010_123), 10_123);
        assert_eq!(get_uid(10, 10_123), 1_010_123);
        assert_eq!(get_uid(0, -1), -1);
        assert_eq!(get_uid(5, 100_001), 500_001);
    }
    #[test]
    fn core_and_app() {
        assert!(is_core(0) && is_core(1000) && is_core(9999) && !is_core(10_000) && !is_core(-1));
        assert!(is_core(1_001_000));
        assert!(is_app(10_000) && is_app(19_999) && !is_app(20_000) && !is_app(0) && !is_app(-5));
        assert!(is_app(1_010_001));
    }
    #[test]
    fn isolated_and_sandbox() {
        assert!(is_isolated(99_000) && is_isolated(99_999) && is_isolated(90_000));
        assert!(!is_isolated(0) && !is_isolated(10_000) && !is_isolated(100_000));
        assert!(is_sdk_sandbox_uid(20_000) && !is_sdk_sandbox_uid(19_999));
        assert_eq!(app_uid_for_sdk_sandbox_uid(20_005), Some(10_005));
        assert_eq!(sdk_sandbox_uid_for_app_uid(10_005), Some(20_005));
        assert_eq!(sdk_sandbox_uid_for_app_uid(1000), None);
    }
    #[test]
    fn gids() {
        assert_eq!(get_shared_app_gid(10_123), 50_123);
        assert_eq!(get_shared_app_gid(1_010_123), 50_123);
        assert_eq!(get_shared_app_gid(1000), 1000);
        assert_eq!(get_shared_app_gid(25_000), -1);
        assert_eq!(get_app_id_from_shared_app_gid(50_123), 10_123);
        assert_eq!(get_app_id_from_shared_app_gid(1), -1); // negative result
        assert_eq!(get_app_id_from_shared_app_gid(60_000), 20_000); // Java quirk: no upper clamp below 50000
        assert!(is_shared_app_gid(50_000));
        assert_eq!(get_cache_app_gid(10_123), 20_123);
        assert_eq!(get_cache_app_gid(1_010_123), 1_020_123);
        assert_eq!(get_cache_app_gid(1000), -1);
        assert_eq!(get_user_gid(0), 9997);
        assert_eq!(get_user_gid(10), 1_009_997);
    }
    #[test]
    fn formatting() {
        assert_eq!(format_uid(1000), "1000");
        assert_eq!(format_uid(10_123), "u0a123");
        assert_eq!(format_uid(1_010_123), "u10a123");
        assert_eq!(format_uid(99_005), "u0i5");
        assert_eq!(format_uid(90_003), "u0ai3");
        assert_eq!(parse_user_arg("all"), Ok(-1));
        assert_eq!(parse_user_arg("cur"), Ok(-2));
        assert_eq!(parse_user_arg("12"), Ok(12));
        assert!(parse_user_arg("x").is_err());
    }
}
