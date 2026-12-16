//! Android 16 QPR2 wire layouts for `ActivityManagerService`'s binder surface (`IActivityManager`,
//! and the calls system_server makes on `IApplicationThread` / `IIntentReceiver`) that
//! `rbifaces` cannot generate: hand-written, bit-exact to the Java `writeToParcel` / `CREATOR`
//! of `android16-qpr2-release`, with the file and line cited next to each layout and golden-byte
//! tests derived from that source. Spec: `docs/abi/android16/am.md`.
//!
//! * [`holder`]: `ContentProviderHolder`.
//! * [`servicestart`]: `ServiceStartArgs` and `ParceledListSlice<ServiceStartArgs>`.
//! * [`bcastopts`]: `BroadcastOptions` as the `Bundle` the framework sends.
//! * [`procinfo`]: `RunningAppProcessInfo`, `RunningServiceInfo`, `ProcessErrorStateInfo`,
//!   `ActivityManager.MemoryInfo`, `Debug.MemoryInfo`, `WaitResult`.
//! * [`crash`]: `ApplicationErrorReport` and `CrashInfo` / `ParcelableCrashInfo`.
//! * [`exceptions`]: Parcelable exceptions (`ForegroundServiceStartNotAllowedException`, ...) written
//!   the way `Parcel.writeException` does, and the `ComponentName` return conventions of `startService`.
//! * [`appthread`]: the oneway calls system_server makes on an app that the AIDL generator cannot
//!   marshal (`bindApplication`, `scheduleServiceArgs`, `notifyContentProviderPublishStatus`) and the
//!   ones where a null `String` must stay null (`scheduleReceiver`, `scheduleRegisteredReceiver`,
//!   `IIntentReceiver.performReceive`).
//! * [`calls`]: decoders for the `IActivityManager` requests the generated stub cannot (or must
//!   not, because Java peers pass `null` where the AIDL says nothing about it) decode.

pub mod appthread;
pub mod bcastopts;
pub mod calls;
pub mod crash;
pub mod exceptions;
pub mod holder;
pub mod procinfo;
pub mod servicestart;

#[cfg(test)]
pub(crate) mod testutil {
    use rbbinder::{FnService, Parcel, SpIBinder};
    fn noop(_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> i32 {
        0
    }
    pub fn dummy_binder() -> SpIBinder {
        SpIBinder::new_local(FnService { descriptor: "x".to_string(), f: noop })
    }
}

pub use appthread::*;
pub use bcastopts::BroadcastOptionsBundle;
pub use crash::{AnrInfo, ApplicationErrorReport, BatteryInfo, CrashInfo, ErrorReportKind, ErrorRunningServiceInfo};
pub use exceptions::*;
pub use holder::ContentProviderHolder;
pub use procinfo::*;
pub use servicestart::{ServiceStartArgs, write_service_args_slice};

/// `IActivityManager`'s interface descriptor.
pub const ACTIVITY_MANAGER_DESCRIPTOR: &str = "android.app.IActivityManager";
