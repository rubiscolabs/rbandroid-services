//! `UserHandle` / `Process` uid arithmetic (multi-user plumbing). Reference: `android.os.UserHandle`,
//! `android.os.Process`.

pub const PER_USER_RANGE: i32 = 100_000;
pub const USER_SYSTEM: i32 = 0;
pub const USER_ALL: i32 = -1;
pub const USER_CURRENT: i32 = -2;

pub const ROOT_UID: i32 = 0;
pub const SYSTEM_UID: i32 = 1000;
pub const PHONE_UID: i32 = 1001;
pub const BLUETOOTH_UID: i32 = 1002;
pub const MEDIA_UID: i32 = 1013;
pub const AUDIOSERVER_UID: i32 = 1041;
pub const CAMERASERVER_UID: i32 = 1047;
pub const NFC_UID: i32 = 1027;
pub const SHELL_UID: i32 = 2000;
pub const FIRST_APPLICATION_UID: i32 = 10_000;
pub const LAST_APPLICATION_UID: i32 = 19_999;
pub const FIRST_ISOLATED_UID: i32 = 99_000;
pub const LAST_ISOLATED_UID: i32 = 99_999;
pub const FIRST_APP_ZYGOTE_ISOLATED_UID: i32 = 90_000;
pub const LAST_APP_ZYGOTE_ISOLATED_UID: i32 = 98_999;
pub const FIRST_SDK_SANDBOX_UID: i32 = 20_000;
pub const LAST_SDK_SANDBOX_UID: i32 = 29_999;
pub const INVALID_UID: i32 = -1;
pub const INVALID_PID: i32 = -1;

pub fn get_user_id(uid: i32) -> i32 {
    uid / PER_USER_RANGE
}
pub fn get_app_id(uid: i32) -> i32 {
    uid % PER_USER_RANGE
}
pub fn get_uid(user_id: i32, app_id: i32) -> i32 {
    user_id * PER_USER_RANGE + app_id % PER_USER_RANGE
}
pub fn is_same_app(a: i32, b: i32) -> bool {
    get_app_id(a) == get_app_id(b)
}
/// `UserHandle.isIsolated` (app-zygote and ordinary isolated uids).
pub fn is_isolated(uid: i32) -> bool {
    if uid > 0 {
        let a = get_app_id(uid);
        (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&a)
            || (FIRST_APP_ZYGOTE_ISOLATED_UID..=LAST_APP_ZYGOTE_ISOLATED_UID).contains(&a)
    } else {
        false
    }
}
pub fn is_sdk_sandbox_uid(uid: i32) -> bool {
    (FIRST_SDK_SANDBOX_UID..=LAST_SDK_SANDBOX_UID).contains(&get_app_id(uid))
}
pub fn is_app(uid: i32) -> bool {
    uid > 0 && {
        let a = get_app_id(uid);
        (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&a)
    }
}
