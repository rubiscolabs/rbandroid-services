//! `android.os.IPermissionController` (service `permission`): what native daemons ask through libbinder's
//! `PermissionCache` / `checkPermission(pid, uid)`. Java reference: `ActivityManagerService.PermissionController`.

use std::sync::Arc;

use rbbinder::SpIBinder;
use rbifaces::r#gen::android::os::i_permission_controller::{IPermissionController, PermissionControllerStub};
use rbperm::appops::AppOpsError;
use rbperm::protection::{PROTECTION_DANGEROUS, PROTECTION_MASK_BASE};
use rbperm::{manager::PERMISSION_GRANTED, uid};

use super::*;
use crate::service::appops_status;

pub(crate) fn binder(svc: &Arc<PermService>) -> SpIBinder {
    PermissionControllerStub::new(Controller(svc.clone())).into_binder()
}

struct Controller(Arc<PermService>);

impl IPermissionController for Controller {
    /// `ActivityManagerService.checkPermission(permission, pid, uid) == PERMISSION_GRANTED`.
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> R<bool> {
        Ok(self.0.read_rbperm(|rb| rb.perms.check_component_permission(Some(permission), pid, uid)) == PERMISSION_GRANTED)
    }

    /// `AppOpsService.noteOperation(strOpToOp(op), uid, packageName, null, false, "", false).getOpMode()`.
    fn note_op(&self, op: &str, uid: i32, package_name: &str) -> R<i32> {
        let c = caller();
        let r = self.0.with_rbperm(|rb| {
            let code = rb
                .appops
                .table()
                .str_op_to_op(op)
                .ok_or_else(|| AppOpsError::IllegalArgument(format!("Unknown operation string: {op}")))?;
            rb.appops.note_operation(&rb.perms, c, code, uid, conv::opt(package_name), None, false, Some(""), 1)
        });
        r.map(|s| s.op_mode).map_err(appops_status)
    }

    /// `PackageManager.getPackagesForUid(uid)`; null for an unknown uid.
    fn get_packages_for_uid(&self, uid: i32) -> R<Vec<String>> {
        Ok(self.0.read_rbperm(|rb| rb.perms.packages_for_app_id(uid::get_app_id(uid))))
    }

    fn is_runtime_permission(&self, permission: &str) -> R<bool> {
        Ok(self
            .0
            .read_rbperm(|rb| rb.perms.get_permission(permission).map(|p| p.info.protection_level))
            .is_some_and(|l| l & PROTECTION_MASK_BASE == PROTECTION_DANGEROUS))
    }

    /// `PackageManager.getPackageUid(packageName, flags)` of the system user; -1 when unknown.
    fn get_package_uid(&self, package_name: &str, _flags: i32) -> R<i32> {
        Ok(self
            .0
            .read_rbperm(|rb| rb.perms.package_state(package_name).map(|p| uid::get_uid(0, p.app_id)))
            .unwrap_or(-1))
    }
}
