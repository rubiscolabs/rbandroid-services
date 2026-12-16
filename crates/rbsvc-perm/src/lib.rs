//! The binder faces of `rbperm`: Android 16's permission system and AppOps as binder services.
//!
//! Services (names as `ServiceManager.addService` registers them in `system_server`):
//!
//! | name | interface | face |
//! |---|---|---|
//! | `permissionmgr` | `android.permission.IPermissionManager` | [`faces`] `permission_manager` |
//! | `appops` | `com.android.internal.app.IAppOpsService` | `appops` |
//! | `permission_checker` | `android.permission.IPermissionChecker` | `checker` |
//! | `legacy_permission` | `android.permission.ILegacyPermissionManager` | `legacy` |
//! | `permission` | `android.os.IPermissionController` | `controller` |
//!
//! (`Context.PERMISSION_SERVICE` = `"permission"` is the *client side* name of `PermissionManager`; the binder service
//! of that name is the native-facing `IPermissionController` that `ActivityManagerService` registers.)
//!
//! Shape: [`PermService`] owns the core behind one mutex and the binder bookkeeping; the faces wrap generated stubs from
//! `rbifaces` and answer by hand the transactions the generator could not marshal. See `docs/svc/perm.md`.

pub mod callbacks;
pub mod client;
mod conv;
pub mod faces;
pub mod host;
mod registry;
pub mod service;
pub mod store;
pub mod traits;

pub use faces::Faces;
pub use host::ServiceHost;
pub use service::{Deps, LogKiller, NoPrompt, PermService};
pub use store::FileStore;
pub use traits::{
    ActiveOpsObserver, Clock, PackageEvents, PermissionPrompt, ProcessKiller, Scheduler, SystemClock, ThreadScheduler, UidStateEvents,
};

use std::sync::Arc;

use rbbinder::{SpIBinder, Status};
use rbifaces::r#gen::android::os::i_service_manager::{IServiceManager, ServiceManagerProxy};

/// `dumpsys` priority flags `DUMP_FLAG_PRIORITY_DEFAULT` of `ServiceManager.addService(name, service)`.
pub const DUMP_FLAG_PRIORITY_DEFAULT: i32 = 1 << 3;

/// Registers the five services with the service manager behind `cm` (the context manager of the device) and returns the
/// binders, so the activity manager adapter can put `permissionmgr` and `appops` in the `bindApplication` service cache
/// (`ActivityManagerService.getCommonServicesLocked`). `allow_isolated = false` as in `system_server`.
pub fn install(cm: &SpIBinder, svc: &Arc<PermService>) -> Result<Faces, Status> {
    let faces = Faces::new(svc);
    let sm = ServiceManagerProxy::new(cm.clone());
    for (name, binder) in faces.named() {
        sm.add_service(name, binder, false, DUMP_FLAG_PRIORITY_DEFAULT)?;
    }
    Ok(faces)
}
