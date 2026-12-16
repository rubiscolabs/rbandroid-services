//! The binder faces: one `Remotable` per service name. Each wraps the stub rbifaces generated for what it could marshal
//! and answers the rest (methods whose types the generator could not map) from hand-written handlers that follow the AIDL
//! Java backend's wire rules (docs/AIDL.md).

use std::sync::Arc;

use rbbinder::{PResult, Parcel, Parcelable, SpIBinder, Status, StatusT};
use rbperm::Caller;

use crate::conv;
use crate::service::PermService;

pub(crate) mod appops;
pub(crate) mod checker;
pub(crate) mod controller;
pub(crate) mod legacy;
pub(crate) mod permission_manager;

pub(crate) type R<T> = rbbinder::Result<T>;

/// A read of the request parcel: a short parcel is a transport error (what the stub's `readX` throws).
pub(crate) fn rd<T>(r: PResult<T>) -> R<T> {
    r.map_err(Status::Transport)
}

/// The caller of the transaction being served: `Binder.getCallingUid()/getCallingPid()`.
pub(crate) fn caller() -> Caller {
    Caller::new(rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

/// `readTypedObject` of an `in` parcelable that must not be null.
pub(crate) fn typed_nn<T: Parcelable>(p: &mut Parcel, what: &str) -> R<T> {
    match rd(rbbinder::parcelable::read_typed_object::<T>(p))? {
        Some(v) => Ok(v),
        None => Err(Status::null_pointer(format!("{what} is null"))),
    }
}

pub(crate) fn binder_nn(p: &mut Parcel, what: &str) -> R<SpIBinder> {
    rd(p.read_strong_binder())?.ok_or_else(|| Status::null_pointer(format!("{what} is null")))
}

/// `in int[]` nullable.
pub(crate) fn int_array(p: &mut Parcel) -> R<Option<Vec<i32>>> {
    rd(p.read_i32_array())
}

pub(crate) fn finish(r: R<()>, reply: &mut Parcel, oneway: bool) -> StatusT {
    match r {
        Ok(()) => rbbinder::status::OK,
        Err(e) => rbaidl::rt::stub_err(e, reply, oneway),
    }
}

/// `Binder.enforceCallingOrSelfPermission`: the message of `ContextImpl.enforce` for `selfToo`.
pub(crate) fn enforce_calling_or_self(svc: &PermService, c: Caller, perm: &str, message: &str) -> R<()> {
    if svc.read_rbperm(|rb| rb.perms.check_calling_or_self_permission(c, perm)) {
        return Ok(());
    }
    let m = if message.is_empty() { String::new() } else { format!("{message}: ") };
    Err(Status::security(format!("{m}Neither user {} nor current process has {perm}.", c.uid)))
}

/// `Context.enforcePermission(perm, pid, uid)`: no "self" pass.
pub(crate) fn enforce_uid_permission(svc: &PermService, c: Caller, perm: &str) -> R<()> {
    if svc.read_rbperm(|rb| rb.perms.check_component_permission(Some(perm), c.pid, c.uid)) == rbperm::manager::PERMISSION_GRANTED {
        return Ok(());
    }
    Err(Status::security(format!("uid {} does not have {perm}.", c.uid)))
}

/// `Context.enforceCallingPermission`: denied when the caller is our own process.
pub(crate) fn enforce_calling(svc: &PermService, c: Caller, perm: &str, message: &str) -> R<()> {
    if c.pid != svc.my_pid
        && svc.read_rbperm(|rb| rb.perms.check_component_permission(Some(perm), c.pid, c.uid)) == rbperm::manager::PERMISSION_GRANTED
    {
        return Ok(());
    }
    let m = if message.is_empty() { String::new() } else { format!("{message}: ") };
    Err(Status::security(format!("{m}uid {} does not have {perm}.", c.uid)))
}

/// The faces of one `PermService`, ready for [`crate::install`].
pub struct Faces {
    /// `android.permission.IPermissionManager` (service `permissionmgr`).
    pub permissionmgr: SpIBinder,
    /// `com.android.internal.app.IAppOpsService` (service `appops`).
    pub appops: SpIBinder,
    /// `android.permission.IPermissionChecker` (service `permission_checker`).
    pub permission_checker: SpIBinder,
    /// `android.permission.ILegacyPermissionManager` (service `legacy_permission`).
    pub legacy_permission: SpIBinder,
    /// `android.os.IPermissionController` (service `permission`).
    pub permission: SpIBinder,
}

impl Faces {
    pub fn new(svc: &Arc<PermService>) -> Faces {
        Faces {
            permissionmgr: permission_manager::binder(svc),
            appops: appops::binder(svc),
            permission_checker: checker::binder(svc),
            legacy_permission: legacy::binder(svc),
            permission: controller::binder(svc),
        }
    }

    /// `(service name, binder)` as registered with the service manager.
    pub fn named(&self) -> Vec<(&'static str, &SpIBinder)> {
        vec![
            ("permissionmgr", &self.permissionmgr),
            ("appops", &self.appops),
            ("permission_checker", &self.permission_checker),
            ("legacy_permission", &self.legacy_permission),
            ("permission", &self.permission),
        ]
    }
}
