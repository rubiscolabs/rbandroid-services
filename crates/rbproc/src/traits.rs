//! The two read-only seams to the rest of the system: package data and permission/policy data.
//! Both are consulted synchronously while a call is being processed and must not call back
//! into the `ProcessManager`.

use crate::types::*;

/// `PackageManagerInternal`/`IPackageManager` answers AMS needs while managing processes.
pub trait PackageInfoSource: Send {
    /// `PackageManager.resolveService(intent, ...)` (`ActiveServices.retrieveServiceLocked`).
    /// Returns `None` if no such service (-> `startService` returns null, `bindService` 0).
    fn resolve_service(&self, intent: &IntentRef, user: UserId) -> Option<ServiceInfo>;

    /// `PackageManager.resolveContentProvider(authority, flags, user)`.
    fn resolve_provider(&self, authority: &str, user: UserId) -> Option<ProviderInfo>;

    /// `ContentProviderHelper.generateApplicationProvidersLocked`: the providers declared for
    /// process `process_name` of uid `uid`, in `initOrder` order (highest first), as
    /// `PackageManagerInternal.queryContentProviders` returns them.
    fn providers_for_process(&self, process_name: &str, uid: Uid) -> Vec<ProviderInfo>;

    /// `IPackageManager.checkPackageStartable` (false: package is suspended/frozen/stopped
    /// for a user that cannot start it; the start request is refused).
    fn is_package_startable(&self, package: &str, user: UserId) -> bool {
        let _ = (package, user);
        true
    }

    /// `PackageManagerInternal.isPackagePersistent`.
    fn is_package_persistent(&self, package: &str) -> bool {
        let _ = package;
        false
    }
}

/// Permission and policy answers (`PermissionManagerServiceInternal`, `AppOps`, `StorageManager`,
/// the device-idle allowlists...). Everything is a plain function of its arguments.
pub trait PermissionSource: Send {
    /// `IPackageManager.getPackageGids(package, MATCH_DIRECT_BOOT_AUTO, user)`: the supplementary
    /// gids granted by the package's permissions.
    fn package_gids(&self, package: &str, user: UserId) -> Vec<i32>;

    /// `StorageManagerInternal.getExternalStorageMountMode` (`MOUNT_EXTERNAL_*`).
    fn mount_external(&self, uid: Uid, package: &str) -> i32 {
        let _ = (uid, package);
        crate::consts::MOUNT_EXTERNAL_DEFAULT
    }

    /// `StorageManagerInternal.hasExternalStorageAccess` (MANAGE_EXTERNAL_STORAGE).
    fn has_external_storage_access(&self, uid: Uid, package: &str) -> bool {
        let _ = (uid, package);
        false
    }

    /// `ActivityManagerService.checkPermission(permission, pid, uid) == PERMISSION_GRANTED`.
    fn check_permission(&self, permission: &str, pid: Pid, uid: Uid) -> bool;

    /// `ActivityManagerService.uidOnBackgroundAllowlistLOSP` or the device-idle allowlist
    /// (`isOnDeviceIdleAllowlistLOSP`): uids exempt from the O+ background service check.
    fn background_check_exempt(&self, uid: Uid, package: &str) -> bool {
        let _ = (uid, package);
        false
    }

    /// `AppOps OP_RUN_IN_BACKGROUND` mode for legacy (pre-O) apps:
    /// 0 = MODE_ALLOWED, 1 = MODE_IGNORED, anything else = MODE_ERRORED/DEFAULT (treated as RIGID).
    fn run_in_background_mode(&self, uid: Uid, package: &str) -> i32 {
        let _ = (uid, package);
        0
    }

    /// `appRestrictedAnyInBackground` (user turned background usage off / RESTRICTED bucket).
    fn background_restricted(&self, uid: Uid, package: &str) -> bool {
        let _ = (uid, package);
        false
    }

    /// `AppOps OP_START_FOREGROUND`: 0 = allowed/default, 1 = ignored, 2 = errored.
    fn start_foreground_op_mode(&self, uid: Uid, package: &str) -> i32 {
        let _ = (uid, package);
        0
    }

    /// Whether `uid` is on a power-exemption allowlist that lets it start foreground services
    /// from the background (`FgsTempAllowList`, device-idle allowlist, `REASON_*` exemptions).
    fn fgs_start_allowlisted(&self, uid: Uid, package: &str) -> bool {
        let _ = (uid, package);
        false
    }

    /// `PackageManagerInternal.isPackageEphemeral` (instant app).
    fn is_package_ephemeral(&self, user: UserId, package: &str) -> bool {
        let _ = (user, package);
        false
    }

    /// Whether the user is started (`UserController.hasStartedUserState`). Single-user devices
    /// answer `true` for user 0.
    fn is_user_running(&self, user: UserId) -> bool {
        user == 0
    }
}
