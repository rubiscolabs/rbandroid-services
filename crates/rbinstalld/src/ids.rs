//! Android uid/gid ranges and the multiuser math (`cutils/multiuser.h`).
//!
//! Source: `system/core/libcutils/multiuser.cpp` and
//! `libcutils/include/private/android_filesystem_config.h` (android16-qpr2-release).
//! Everything here is a pure function with golden tests.
//!
//! Note: the brief for this crate said `AID_ISOLATED_START 99000`; the Android 16 source
//! says `90000` (`AID_ISOLATED_END 99999`). The source wins.

pub const AID_ROOT: u32 = 0;
pub const AID_SYSTEM: u32 = 1000;
pub const AID_INSTALL: u32 = 1012;
pub const AID_MEDIA_RW: u32 = 1023;
pub const AID_SDK_SANDBOX: u32 = 1090;
pub const AID_SHELL: u32 = 2000;
pub const AID_EVERYBODY: u32 = 9997;
pub const AID_MISC: u32 = 9998;
pub const AID_NOBODY: u32 = 9999;

pub const AID_APP_START: u32 = 10000;
pub const AID_APP_END: u32 = 19999;
pub const AID_CACHE_GID_START: u32 = 20000;
pub const AID_CACHE_GID_END: u32 = 29999;
pub const AID_EXT_GID_START: u32 = 30000;
pub const AID_EXT_GID_END: u32 = 39999;
pub const AID_EXT_CACHE_GID_START: u32 = 40000;
pub const AID_EXT_CACHE_GID_END: u32 = 49999;
pub const AID_SHARED_GID_START: u32 = 50000;
pub const AID_SHARED_GID_END: u32 = 59999;
pub const AID_SDK_SANDBOX_PROCESS_START: u32 = 20000;
pub const AID_SDK_SANDBOX_PROCESS_END: u32 = 29999;
pub const AID_ISOLATED_START: u32 = 90000;
pub const AID_ISOLATED_END: u32 = 99999;
pub const AID_USER_OFFSET: u32 = 100000;

/// `installd`'s `FIRST_APPLICATION_UID` / `LAST_APPLICATION_UID` (checkArgumentAppId).
pub const FIRST_APPLICATION_UID: i32 = 10000;
pub const LAST_APPLICATION_UID: i32 = 19999;

/// `UserHandle.USER_NULL` / `USER_SYSTEM` (installd_constants.h).
pub const USER_NULL: i32 = -10000;
pub const USER_SYSTEM: i32 = 0;

pub fn multiuser_get_user_id(uid: u32) -> u32 {
    uid / AID_USER_OFFSET
}

pub fn multiuser_get_app_id(uid: u32) -> u32 {
    uid % AID_USER_OFFSET
}

/// `(user_id * AID_USER_OFFSET) + (app_id % AID_USER_OFFSET)` (wrapping like the C `uid_t`).
pub fn multiuser_get_uid(user_id: u32, app_id: u32) -> u32 {
    user_id.wrapping_mul(AID_USER_OFFSET).wrapping_add(app_id % AID_USER_OFFSET)
}

/// The uid of the SDK sandbox process of an app (`None`: not an app id).
pub fn multiuser_get_sdk_sandbox_uid(user_id: u32, app_id: u32) -> Option<u32> {
    let offset = AID_SDK_SANDBOX_PROCESS_START - AID_APP_START;
    if (AID_APP_START..=AID_APP_END).contains(&app_id) {
        Some(user_id.wrapping_mul(AID_USER_OFFSET).wrapping_add(app_id % AID_USER_OFFSET).wrapping_add(offset))
    } else {
        None
    }
}

/// `multiuser_convert_sdk_sandbox_to_app_uid`: `None` when `uid` is not a sandbox uid.
pub fn multiuser_convert_sdk_sandbox_to_app_uid(uid: u32) -> Option<u32> {
    let app_id = multiuser_get_app_id(uid);
    let offset = AID_SDK_SANDBOX_PROCESS_START - AID_APP_START;
    if (AID_SDK_SANDBOX_PROCESS_START..=AID_SDK_SANDBOX_PROCESS_END).contains(&app_id) {
        Some(uid - offset)
    } else {
        None
    }
}

fn app_range_gid(user_id: u32, app_id: u32, base: u32) -> Option<u32> {
    if (AID_APP_START..=AID_APP_END).contains(&app_id) {
        Some(multiuser_get_uid(user_id, (app_id - AID_APP_START) + base))
    } else {
        None
    }
}

/// `cache_gid` = `uid + AID_CACHE_GID_START - AID_APP_START` (the user's `uN_aM_cache`).
pub fn multiuser_get_cache_gid(user_id: u32, app_id: u32) -> Option<u32> {
    app_range_gid(user_id, app_id, AID_CACHE_GID_START)
}

pub fn multiuser_get_ext_gid(user_id: u32, app_id: u32) -> Option<u32> {
    app_range_gid(user_id, app_id, AID_EXT_GID_START)
}

pub fn multiuser_get_ext_cache_gid(user_id: u32, app_id: u32) -> Option<u32> {
    app_range_gid(user_id, app_id, AID_EXT_CACHE_GID_START)
}

/// The gid shared by all users' instances of an app (`all_aM`), user independent.
pub fn multiuser_get_shared_gid(_user_id: u32, app_id: u32) -> Option<u32> {
    if (AID_APP_START..=AID_APP_END).contains(&app_id) {
        Some((app_id - AID_APP_START) + AID_SHARED_GID_START)
    } else if app_id <= AID_APP_START {
        Some(app_id)
    } else {
        None
    }
}

pub fn multiuser_get_shared_app_gid(uid: u32) -> Option<u32> {
    multiuser_get_shared_gid(multiuser_get_user_id(uid), multiuser_get_app_id(uid))
}

/// `get_cache_gid(uid)` of `InstalldNativeService.cpp`: the cache gid or the uid itself.
pub fn cache_gid_or_uid(uid: u32) -> u32 {
    multiuser_get_cache_gid(multiuser_get_user_id(uid), multiuser_get_app_id(uid)).unwrap_or(uid)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Golden values computed by hand from multiuser.cpp.
    #[test]
    fn uid_math() {
        assert_eq!(multiuser_get_uid(0, 10123), 10123);
        assert_eq!(multiuser_get_uid(10, 10123), 1_010_123);
        assert_eq!(multiuser_get_uid(10, 1_110_123), 1_010_123); // app id taken mod 100000
        assert_eq!(multiuser_get_user_id(1_010_123), 10);
        assert_eq!(multiuser_get_app_id(1_010_123), 10123);
        assert_eq!(multiuser_get_user_id(AID_ISOLATED_START), 0);
    }

    #[test]
    fn cache_gid_is_uid_plus_10000() {
        assert_eq!(multiuser_get_cache_gid(0, 10123), Some(20123));
        assert_eq!(multiuser_get_cache_gid(10, 10123), Some(1_020_123));
        assert_eq!(multiuser_get_cache_gid(0, 9999), None);
        assert_eq!(multiuser_get_cache_gid(0, 20000), None);
        assert_eq!(multiuser_get_cache_gid(0, AID_APP_END), Some(29999));
    }

    #[test]
    fn ext_and_shared_gids() {
        assert_eq!(multiuser_get_ext_gid(0, 10005), Some(30005));
        assert_eq!(multiuser_get_ext_cache_gid(0, 10005), Some(40005));
        assert_eq!(multiuser_get_shared_gid(7, 10005), Some(50005));
        // system ids share their own id
        assert_eq!(multiuser_get_shared_gid(0, AID_SYSTEM), Some(1000));
        assert_eq!(multiuser_get_shared_gid(0, 0), Some(0));
        assert_eq!(multiuser_get_shared_gid(0, AID_APP_START), Some(50000));
        assert_eq!(multiuser_get_shared_gid(0, 25000), None);
        assert_eq!(multiuser_get_shared_app_gid(1_010_005), Some(50005));
    }

    #[test]
    fn sdk_sandbox_uids() {
        // sandbox offset = 20000 - 10000
        assert_eq!(multiuser_get_sdk_sandbox_uid(0, 10005), Some(20005));
        assert_eq!(multiuser_get_sdk_sandbox_uid(10, 10005), Some(1_020_005));
        assert_eq!(multiuser_get_sdk_sandbox_uid(0, 1000), None);
        assert_eq!(multiuser_convert_sdk_sandbox_to_app_uid(20005), Some(10005));
        assert_eq!(multiuser_convert_sdk_sandbox_to_app_uid(1_020_005), Some(1_010_005));
        assert_eq!(multiuser_convert_sdk_sandbox_to_app_uid(10005), None);
    }

    #[test]
    fn cache_gid_or_uid_falls_back() {
        assert_eq!(cache_gid_or_uid(10123), 20123);
        assert_eq!(cache_gid_or_uid(1000), 1000);
    }
}
