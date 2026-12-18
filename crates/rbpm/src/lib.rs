//! `rbpm`: the functional core of Android's `PackageManagerService` (Android 16 QPR2) for Rubisco's
//! `system_server` replacement. No binder, no threads, no clock, no file system: everything outside goes
//! through [`host::Host`], [`model::PackageSource`] and [`store::Store`].
//!
//! Start at [`pm::PackageManager`]; the behaviour is split in modules named after the Android class they port.

pub mod apk;
pub mod consts;
pub mod delete;
pub mod filter;
pub mod host;
pub mod info;
pub mod infogen;
pub mod install;
pub mod integrator;
pub mod installer;
pub mod intent;
pub mod json;
pub mod libcompat;
pub mod misc;
pub mod model;
pub mod pm;
pub mod policy;
pub mod query;
pub mod resolve;
pub mod scan;
pub mod settings;
pub mod signing;
pub mod status;
pub mod store;
pub mod testing;

pub use host::{Config, Host};
pub use pm::{Caller, PackageManager, PmError, PmResult};
