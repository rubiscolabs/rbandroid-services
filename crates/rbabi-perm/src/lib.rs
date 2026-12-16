//! Android 16 QPR2 wire layouts for the permission and AppOps binder interfaces
//! (`android.permission.IPermissionManager`, `com.android.internal.app.IAppOpsService`,
//! `android.permission.IPermissionChecker`, and the callbacks around them).
//!
//! Everything here is bit-exact to the hand-written Java `writeToParcel` of the framework (read from
//! `android/src/frameworks_base`, file and line cited in the comments of each type), to the
//! `@DataClass` generated parcelling code, or to what the AIDL Java backend produces for a structured
//! parcelable. Golden byte tests are derived from that source (see `docs/abi/android16/perm.md`).
//!
//! * [`perm`]: `PermissionInfo`, `PermissionGroupInfo`, `ValidPurposeInfo`, `SplitPermissionInfoParcelable`
//!   (= `PermissionManager.SplitPermissionInfo`), `PermissionManager.PermissionState`,
//!   `RuntimePermissionPresentationInfo` (both copies of the class).
//! * [`attribution`]: `AttributionSourceState` (the AIDL structured parcelable) and `AttributionSource`
//!   (its Java wrapper: same bytes, plus the caller verification Java performs on unparcelling).
//! * [`appops`]: `AppOpsManager.PackageOps / OpEntry / AttributedOpEntry / NoteOpEvent / OpEventProxyInfo`
//!   (and the `Map` / `LongSparseArray` encodings they use), `SyncNotedAppOp`, `AsyncNotedAppOp`,
//!   `PackageTagsList`, `MessageSamplingConfig`, `RuntimeAppOpAccessMessage`.
//! * [`tables`]: descriptors and transaction codes of the interfaces rbifaces does not generate
//!   (`IPermissionChecker`, the `IAppOps*Callback` family: their `.aidl` files are not in the checkout).

pub mod appops;
pub mod attribution;
pub mod perm;
pub mod tables;
mod wire;

pub use appops::{NotedOp, 
    AsyncNotedAppOp, AttributedOpEntry, MessageSamplingConfig, NoteOpEvent, OpEntry, OpEventProxyInfo,
    PackageOps, PackageTagsList, RuntimeAppOpAccessMessage, SyncNotedAppOp,
};
pub use attribution::{AttributionSource, AttributionSourceState};
pub use perm::{
    PermissionGroupInfo, PermissionInfo, PermissionState, RuntimePermissionPresentationInfo,
    SplitPermissionInfoParcelable, ValidPurposeInfo,
};
pub use wire::PERSISTENT_DEVICE_ID_DEFAULT;
