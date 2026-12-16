//! Descriptors and transaction codes of the interfaces whose `.aidl` files are not in the checkout (so rbifaces cannot
//! generate them). Sources: `frameworks/native/libs/permission/aidl/...` of android16-qpr2-release, fetched singly
//! (`IPermissionChecker.aidl`, `IAppOpsCallback.aidl`) and `frameworks/base/core/java/com/android/internal/app/*.aidl`
//! (`IAppOps{Active,Started,Noted,AsyncNoted}Callback.aidl`, in the checkout). AIDL numbers methods in declaration order
//! from `FIRST_CALL_TRANSACTION` (1).

/// `android.permission.IPermissionChecker` (IPermissionChecker.aidl):
/// `int checkPermission(String permission, in AttributionSourceState attributionSource, @nullable String message,
/// boolean forDataDelivery, boolean startDataDelivery, boolean fromDatasource, int attributedOp)`,
/// `void finishDataDelivery(int op, in AttributionSourceState attributionSource, boolean fromDatasource)`,
/// `int checkOp(int op, in AttributionSourceState attributionSource, String message, boolean forDataDelivery,
/// boolean startDataDelivery)`.
pub mod permission_checker {
    pub const DESCRIPTOR: &str = "android.permission.IPermissionChecker";
    pub const CHECK_PERMISSION: u32 = 1;
    pub const FINISH_DATA_DELIVERY: u32 = 2;
    pub const CHECK_OP: u32 = 3;
    /// The AIDL constants `PERMISSION_GRANTED` / `PERMISSION_SOFT_DENIED` / `PERMISSION_HARD_DENIED`.
    pub const PERMISSION_GRANTED: i32 = 0;
    pub const PERMISSION_SOFT_DENIED: i32 = 1;
    pub const PERMISSION_HARD_DENIED: i32 = 2;
}

/// `com.android.internal.app.IAppOpsCallback`: `oneway void opChanged(int op, int uid, String packageName,
/// String persistentDeviceId)`.
pub mod app_ops_callback {
    pub const DESCRIPTOR: &str = "com.android.internal.app.IAppOpsCallback";
    pub const OP_CHANGED: u32 = 1;
}

/// `IAppOpsActiveCallback`: `oneway void opActiveChanged(int op, int uid, String packageName, String attributionTag,
/// int virtualDeviceId, boolean active, int attributionFlags, int attributionChainId)`.
pub mod app_ops_active_callback {
    pub const DESCRIPTOR: &str = "com.android.internal.app.IAppOpsActiveCallback";
    pub const OP_ACTIVE_CHANGED: u32 = 1;
}

/// `IAppOpsStartedCallback`: `oneway void opStarted(int op, int uid, String packageName, String attributionTag,
/// int virtualDeviceId, int flags, int mode, int startedType, int attributionFlags, int attributionChainId)`.
pub mod app_ops_started_callback {
    pub const DESCRIPTOR: &str = "com.android.internal.app.IAppOpsStartedCallback";
    pub const OP_STARTED: u32 = 1;
}

/// `IAppOpsNotedCallback`: `oneway void opNoted(int op, int uid, String packageName, String attributionTag,
/// int virtualDeviceId, int flags, int mode)`.
pub mod app_ops_noted_callback {
    pub const DESCRIPTOR: &str = "com.android.internal.app.IAppOpsNotedCallback";
    pub const OP_NOTED: u32 = 1;
}

/// `IAppOpsAsyncNotedCallback`: `oneway void opNoted(in AsyncNotedAppOp op)`.
pub mod app_ops_async_noted_callback {
    pub const DESCRIPTOR: &str = "com.android.internal.app.IAppOpsAsyncNotedCallback";
    pub const OP_NOTED: u32 = 1;
}
