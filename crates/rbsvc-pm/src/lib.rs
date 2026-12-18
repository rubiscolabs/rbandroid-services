//! The binder face of the package manager (`rbpm`): the `package` service (`android.content.pm.IPackageManager`),
//! `IPackageInstaller` and its session binders, installer callbacks, observers and status receivers.
//!
//! * [`service`]: `Deps`, `Shared` (the locked `PackageManager` + queues), `PmService` (the embedder's handle).
//! * [`pm_binder`] / [`pm_handlers`]: `IPackageManager` (typed methods over the generated stub, hand written handlers for the rest).
//! * [`installer_binder`]: `IPackageInstaller` + `IPackageInstallerSession`.
//! * [`host`]: `rbpm::Host` over the seams of [`traits`] (installd, permissions, broadcasts, shell prompt, status senders).
//! * [`convert`]: rbpm infos <-> `rbabi-*` wire types. [`sender`]: the `fillIn` intents and `IIntentSender.send`.
//! * [`install`]: registration with the service manager and the boot helper. [`fakes`]: test doubles.
//!
//! Spec: `docs/svc/pm.md`, `docs/core/rbpm.md` section 6.

pub mod bridge;
pub mod bundle;
pub mod checksums;
pub mod cli;
pub mod client;
pub mod convert;
pub mod fakes;
pub mod host;
pub mod install;
pub mod installd;
pub mod installer_binder;
pub mod intercept;
pub mod pm_binder;
pub mod pm_handlers;
pub mod sender;
pub mod service;
pub mod stubs;
pub mod traits;

pub use install::{Handles, install, install_with_process_state};
pub use service::{Deps, PmService};
