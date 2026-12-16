//! The seams of the binder face. Everything the package manager needs from the rest of the system is one of these
//! small traits (the rest of the world is `rbpm`'s own `Host`, implemented in [`crate::host`] over them):
//!
//! | trait | what | real implementation | test double |
//! |---|---|---|---|
//! | [`InstalldApi`] | app data, dexopt, native libs | [`crate::installd::BinderInstalld`] (over `rbinstalld::client`) | [`crate::fakes::FakeInstalld`] |
//! | [`PermissionHost`] | grants, gids, permission checks | the rbperm adapter (later) | [`crate::fakes::FakePermissions`] |
//! | [`BroadcastSink`] | package broadcasts, killing apps | the activity manager (later) | [`crate::fakes::RecordingBroadcasts`] |
//! | [`ShellPrompt`] | install/uninstall confirmation | the Rubisco shell | [`crate::fakes::RecordingPrompt`] |
//! | [`PendingIntentSender`] | `IntentSender.sendIntent` of a status receiver | [`crate::sender::BinderIntentSender`] (`IIntentSender.send`) | [`crate::fakes::RecordingSender`] |
//! | `rbpm::host::RoleSource` | role holders | RoleManager (later) | `rbpm::host::RoleSource` default |
//!
//! None of them is called with the package manager lock held except [`InstalldApi`] and [`PermissionHost`] (their
//! results are needed inside an install); `BroadcastSink`, `ShellPrompt`, `PendingIntentSender` and the
//! installer callbacks are queued by the host and delivered after the lock is released (see [`crate::host`]).

use rbbinder::{SpIBinder, Status};

use rbpm::host::{Broadcast, CreateAppDataRequest, DexoptRequest, ExtractLibsRequest, GrantPermissionsRequest, HostResult};

/// `PermissionManager.PERMISSION_GRANTED` / `PERMISSION_DENIED`.
pub const PERMISSION_GRANTED: i32 = 0;
pub const PERMISSION_DENIED: i32 = -1;

/// The installd side of the package manager (`com.android.server.pm.Installer`).
pub trait InstalldApi: Send + Sync {
    fn create_app_data(&self, req: &CreateAppDataRequest) -> HostResult;
    fn destroy_app_data(&self, package: &str, user_id: i32, flags: i32) -> HostResult;
    /// Clear user data (or only the cache when `cache_only`).
    fn clear_app_data(&self, package: &str, user_id: i32, cache_only: bool) -> HostResult;
    /// One `dexopt` per `req.code_paths` entry for `req.isa`.
    fn dexopt(&self, req: &DexoptRequest) -> HostResult;
    /// Copy `lib/<abi>/*.so` of the APKs into `req.lib_dir` (done in the server process, like
    /// `NativeLibraryHelper.copyNativeBinaries`).
    fn extract_native_libs(&self, req: &ExtractLibsRequest) -> HostResult;
    /// `getAppSize`: `[code, data, cache, external code, external data, external cache]` bytes, if known
    /// (`getPackageSizeInfo`). `app_id` is the uid without the user part.
    fn app_size(&self, _package: &str, _user_id: i32, _app_id: i32, _code_paths: &[String]) -> Option<[i64; 6]> {
        None
    }
}

/// The permission manager (rbperm).
pub trait PermissionHost: Send + Sync {
    fn grant_permissions(&self, _req: &GrantPermissionsRequest) {}
    fn remove_permissions(&self, _package: &str, _app_id: i32, _user_ids: &[i32]) {}
    fn gids_for_uid(&self, _uid: i32) -> Vec<i32> {
        vec![]
    }
    fn granted_permissions(&self, _package: &str, _user_id: i32) -> Vec<String> {
        vec![]
    }
    /// `Context.checkPermission(permission, pid, uid)` as a boolean.
    fn check_uid_permission(&self, _uid: i32, _permission: &str) -> bool {
        false
    }
    fn is_install_from_unknown_sources_allowed(&self, _package: &str, _uid: i32, _user_id: i32) -> bool {
        true
    }
    /// `IPackageManager.checkPermission(permName, pkgName, userId)`.
    fn check_permission(&self, _permission: &str, _package: &str, _user_id: i32) -> i32 {
        PERMISSION_DENIED
    }
    /// `IPackageManager.grantRuntimePermission(packageName, permissionName, userId)`.
    fn grant_runtime_permission(&self, _package: &str, _permission: &str, _user_id: i32) -> Result<(), Status> {
        Err(Status::unsupported("grantRuntimePermission"))
    }
    /// `getAppOpPermissionPackages(permissionName, userId)`.
    fn app_op_permission_packages(&self, _permission: &str, _user_id: i32) -> Vec<String> {
        vec![]
    }
    /// `isAutoRevokeWhitelisted`.
    fn is_auto_revoke_whitelisted(&self, _package: &str) -> bool {
        false
    }
    /// `addPermission(PermissionInfo)` (dynamic permission trees); `false` = refused.
    fn add_permission(&self, _info: &rbabi_pm::PermissionInfo) -> Result<bool, Status> {
        Err(Status::unsupported("addPermission"))
    }
    /// `removePermission(name)`.
    fn remove_permission(&self, _name: &str) -> Result<(), Status> {
        Err(Status::unsupported("removePermission"))
    }
    /// `getPermissionGroupInfo(name, flags)`.
    fn permission_group_info(&self, _name: &str, _flags: i32) -> Option<rbabi_pm::PermissionGroupInfo> {
        None
    }
}

/// The activity manager as the package manager sees it.
pub trait BroadcastSink: Send + Sync {
    /// Deliver a `PACKAGE_*` broadcast.
    fn broadcast(&self, b: &Broadcast);
    /// `forceStopPackage`-style kill.
    fn kill_app(&self, package: &str, uid: i32, user_id: i32, reason: &str);
    /// `sendDeviceCustomizationReadyBroadcast`.
    fn send_device_customization_ready(&self) {}
    /// `getLaunchIntentSenderForPackage`: an `IIntentSender` that starts `package`'s launcher activity.
    fn launch_intent_sender(&self, _package: &str, _calling_package: &str, _user_id: i32) -> Option<SpIBinder> {
        None
    }
}

pub use rbshell_api::ShellPrompt;

/// `IntentSender.sendIntent(context, 0, fillIn, null, options, null, null)` on the status receiver the app gave.
pub trait PendingIntentSender: Send + Sync {
    /// `target` is the `IIntentSender` binder inside the app's `IntentSender`.
    fn send(&self, target: &SpIBinder, fill_in: &rbabi_intent::Intent) -> Result<(), Status>;
}
