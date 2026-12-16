//! Android 16 QPR2 wire layouts for the app side of system_server's conversation with a process:
//! `Configuration`, `ApplicationInfo` and the component infos, `CompatibilityInfo`, the
//! `IApplicationThread.bindApplication` argument list, and the zygote spawn protocol.
//!
//! Specs: `docs/abi/android16/appinfo.md`, `docs/abi/android16/zygote.md`.

pub mod appinfo;
pub mod bindapp;
pub mod components;
pub mod configuration;
pub mod sdk_features;
pub mod util;
pub mod zygote;

pub use appinfo::*;
pub use bindapp::*;
pub use components::*;
pub use configuration::*;
pub use util::{ComponentName, FdHandle, ParcelExt, RawBundle};
