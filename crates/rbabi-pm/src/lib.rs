//! Android 16 QPR2 wire layouts of the package-manager parcelables, hand written from the Java
//! `writeToParcel` / `CREATOR` of `frameworks/base/core/java/android/content/pm` (file and line cited
//! in each module, golden-byte tests derived from them). Spec: `docs/abi/android16/pm.md`.
//!
//! * [`pkginfo`]: `PackageInfo`, `Attribution`, `FeatureGroupInfo` (components share one squashed
//!   `ApplicationInfo`, like Java's `allowSquashing`).
//! * [`resolve`]: `ResolveInfo`.
//! * [`sign`]: `Signature`, `SigningDetails`, `SigningInfo`.
//! * [`perm`]: `PermissionInfo`, `PermissionGroupInfo`.
//! * [`installer`]: `PackageInstaller.SessionParams` / `SessionInfo`, `InstallSourceInfo`, the status extras.
//! * [`misc`]: `ChangedPackages`, `ModuleInfo`, `InstantAppInfo`, `PackageManager.Property`,
//!   `PackageManager.ComponentEnabledSetting`, `KeySet`, `PackageStats`, `StorageStats`, `LauncherActivityInfoInternal`,
//!   `IncrementalStatesInfo`, `SuspendDialogInfo`, `VerifierDeviceIdentity`.
//! * [`slice`]: `ParceledListSlice` as a method result / argument (typed-object marker + the
//!   `rbabi_intent` slice, chunked with a retriever binder when large).
//!
//! Re-exported for convenience: the component infos of `rbabi-app`, `FeatureInfo`, `VersionedPackage`,
//! `IntentFilter`.
//!
//! No aconfig/`@FlaggedApi` branch exists in any `writeToParcel` / constructor of these classes (checked
//! in the Android 16 QPR2 source: the flagged members are API surface, their fields are always on the wire).

pub mod installer;
pub mod misc;
pub mod perm;
pub mod pkginfo;
pub mod resolve;
pub mod sign;
pub mod slice;
pub mod squash;
pub mod util;

pub use installer::{InstallSourceInfo, SessionInfo, SessionParams};
pub use misc::{
    ChangedPackages, ComponentEnabledSetting, IncrementalStatesInfo, InstantAppInfo, KeySet, LauncherActivityInfoInternal,
    ModuleInfo, PackageStats, Property, StorageStats, SuspendDialogInfo, VerifierDeviceIdentity,
};
pub use perm::{PermissionGroupInfo, PermissionInfo};
pub use pkginfo::{Attribution, FeatureGroupInfo, PackageInfo};
pub use resolve::{ComponentRef, ResolveInfo};
pub use sign::{Signature, SigningDetails, SigningInfo};

pub use rbabi_app::{
    ActivityInfo, ApplicationInfo, ConfigurationInfo, FeatureInfo, InstrumentationInfo, PackageItemInfo, ProviderInfo, ServiceInfo,
    VersionedPackage,
};
pub use rbabi_intent::IntentFilter;
