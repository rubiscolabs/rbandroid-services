//! `rbinstalld`: Android's `installd` in Rust.
//!
//! installd is the native daemon the package manager calls to create and remove app data
//! directories, compile dex files with `dex2oat`, manage ART profiles, measure and trim caches. This
//! crate reproduces `frameworks/native/cmds/installd` of Android 16 QPR2
//! (`android16-qpr2-release`) behind the same binder interface, `android.os.IInstalld`,
//! registered as the service `installd`.
//!
//! Layers (functional core first):
//!
//! * [`ids`], [`layout`], [`validate`]: uid/gid math, every path and mode, argument checks: pure
//!   functions with golden tests.
//! * [`fs`], [`fsutil`]: the [`fs::Fs`] seam (real libc impl, in-memory impl) and the `fts`-style
//!   algorithms on it.
//! * [`exec`], [`props`], [`rfile`]: the process seam ([`exec::Spawner`], the
//!   `DexoptRunner`/`ProfmanRunner` of the design), system properties, files handed to children.
//! * [`ops`], [`sizes`], [`cache`], [`dexopt`], [`profiles`], [`secondary`]: the operations,
//!   `impl Installd`.
//! * [`service`]: the binder adapter (`Remotable` for `IInstalld`, parcelables, transaction table).

pub mod cache;
pub mod client;
pub mod daemon;
pub mod dexopt;
pub mod exec;
pub mod fs;
pub mod fsutil;
pub mod ids;
pub mod layout;
pub mod ops;
pub mod profiles;
pub mod props;
pub mod rfile;
pub mod secondary;
pub mod service;
pub mod sha256;
pub mod sizes;
pub mod types;
pub mod validate;
pub mod zipscan;

pub use ops::Installd;
pub use service::InstalldService;
