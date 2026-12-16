//! `android.permission.ILegacyPermissionManager` (service `legacy_permission`): device identifier and phone number
//! access checks (`READ_DEVICE_IDENTIFIERS`, `READ_PHONE_NUMBERS`...) and the telephony default-grant calls. Java
//! reference: `LegacyPermissionManagerService.java`.
//!
//! Deliberately different: there is no telephony stack and no `DevicePolicyManager`, so the `hasDeviceIdentifierAccess`
//! branch is false; the default-grant calls (carrier apps, IMS, LUI) are accepted for the system and shell and do
//! nothing (nobody holds those roles on Rubisco).

use std::sync::Arc;

use rbbinder::{SpIBinder, Status};
use rbifaces::r#gen::android::permission::i_legacy_permission_manager::{ILegacyPermissionManager, LegacyPermissionManagerStub};
use rbperm::manager::{PERMISSION_DENIED, PERMISSION_GRANTED};
use rbperm::uid;

use super::*;

pub(crate) fn binder(svc: &Arc<PermService>) -> SpIBinder {
    LegacyPermissionManagerStub::new(Legacy(svc.clone())).into_binder()
}

struct Legacy(Arc<PermService>);

const FIRST_APPLICATION_UID: i32 = 10000;
const SYSTEM_UID: i32 = 1000;
const ROOT_UID: i32 = 0;
const SHELL_UID: i32 = 2000;
const READ_PRIVILEGED_PHONE_STATE: &str = "android.permission.READ_PRIVILEGED_PHONE_STATE";

impl Legacy {
    /// `verifyCallerCanCheckAccess`.
    fn verify_caller_can_check_access(&self, package: Option<&str>, message: &str, pid: i32, uid_: i32) -> R<()> {
        let c = caller();
        let mut report = false;
        if uid::get_app_id(c.uid) >= FIRST_APPLICATION_UID && (c.uid != uid_ || c.pid != pid) {
            report = true;
        }
        if let Some(p) = package {
            if uid::get_app_id(uid_) >= FIRST_APPLICATION_UID {
                let user = uid::get_user_id(uid_);
                let package_uid = self.0.read_rbperm(|rb| rb.perms.package_state(p).map(|ps| uid::get_uid(user, ps.app_id)));
                if package_uid != Some(uid_) {
                    report = true;
                }
            }
        }
        if report {
            return Err(Status::security(format!(
                "Calling uid {}, pid {} cannot access for package {} (uid={}, pid={}): {}",
                c.uid,
                c.pid,
                package.unwrap_or("null"),
                uid_,
                pid,
                message
            )));
        }
        Ok(())
    }

    fn has_permission(&self, perm: &str, pid: i32, uid_: i32) -> bool {
        self.0.read_rbperm(|rb| rb.perms.check_component_permission(Some(perm), pid, uid_)) == PERMISSION_GRANTED
    }

    /// `noteOpNoThrow(op, uid, package, tag, message) == MODE_ALLOWED` as the system.
    fn note_allowed(&self, op: &str, uid_: i32, package: &str, tag: Option<&str>, message: &str) -> bool {
        let sys = self.0.system_caller();
        self.0.with_rbperm(|rb| {
            rb.appops
                .table()
                .str_op_to_op(op)
                .and_then(|code| rb.appops.note_operation(&rb.perms, sys, code, uid_, Some(package), tag, false, Some(message), 1).ok())
                .is_some_and(|r| r.op_mode == rbperm::appops::MODE_ALLOWED)
        })
    }

    /// `checkPermissionAndAppop`: the permission (if any) is granted and the op is allowed.
    fn permission_and_appop(&self, package: &str, perm: Option<&str>, op: &str, tag: Option<&str>, message: &str, pid: i32, uid_: i32) -> i32 {
        if let Some(p) = perm {
            if !self.has_permission(p, pid, uid_) {
                return PERMISSION_DENIED;
            }
        }
        if self.note_allowed(op, uid_, package, tag, message) { PERMISSION_GRANTED } else { PERMISSION_DENIED }
    }

    fn enforce_system_or_shell(&self, what: &str) -> R<()> {
        let c = caller();
        let app = uid::get_app_id(c.uid);
        if c.pid == self.0.my_pid || app == SYSTEM_UID || app == ROOT_UID || app == SHELL_UID {
            Ok(())
        } else {
            Err(Status::security(format!("{what} requires system or shell, uid {}", c.uid)))
        }
    }
}

impl ILegacyPermissionManager for Legacy {
    fn check_device_identifier_access(&self, package_name: &str, message: &str, calling_feature_id: &str, pid: i32, uid_: i32) -> R<i32> {
        let package = conv::opt(package_name);
        self.verify_caller_can_check_access(package, message, pid, uid_)?;
        let app = uid::get_app_id(uid_);
        if app == SYSTEM_UID || app == ROOT_UID {
            return Ok(PERMISSION_GRANTED);
        }
        if self.has_permission(READ_PRIVILEGED_PHONE_STATE, pid, uid_) {
            return Ok(PERMISSION_GRANTED);
        }
        if let Some(p) = package {
            if self.note_allowed("android:read_device_identifiers", uid_, p, conv::opt(calling_feature_id), message) {
                return Ok(PERMISSION_GRANTED);
            }
        }
        Ok(PERMISSION_DENIED)
    }

    fn check_phone_number_access(&self, package_name: &str, message: &str, calling_feature_id: &str, pid: i32, uid_: i32) -> R<i32> {
        let package = conv::opt(package_name);
        self.verify_caller_can_check_access(package, message, pid, uid_)?;
        if self.has_permission(READ_PRIVILEGED_PHONE_STATE, pid, uid_) {
            return Ok(PERMISSION_GRANTED);
        }
        let Some(package) = package else { return Ok(PERMISSION_DENIED) };
        let tag = conv::opt(calling_feature_id);
        let pre_r = self
            .0
            .read_rbperm(|rb| rb.perms.package_state(package).map(|p| p.target_sdk_version))
            .is_some_and(|t| t <= rbperm::protection::sdk::Q);
        let mut result = PERMISSION_DENIED;
        if pre_r {
            result = self.permission_and_appop(package, Some("android.permission.READ_PHONE_STATE"), "android:read_phone_state", tag, message, pid, uid_);
            if result == PERMISSION_GRANTED {
                return Ok(result);
            }
        }
        for (perm, op) in [
            (None, "android:write_sms"),
            (Some("android.permission.READ_PHONE_NUMBERS"), "android:read_phone_numbers"),
            (Some("android.permission.READ_SMS"), "android:read_sms"),
        ] {
            if self.permission_and_appop(package, perm, op, tag, message, pid, uid_) == PERMISSION_GRANTED {
                return Ok(PERMISSION_GRANTED);
            }
        }
        Ok(result)
    }

    fn grant_default_permissions_to_enabled_carrier_apps(&self, _package_names: &[String], _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("grantDefaultPermissionsToEnabledCarrierApps")
    }
    fn grant_default_permissions_to_enabled_ims_services(&self, _package_names: &[String], _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("grantDefaultPermissionsToEnabledImsServices")
    }
    fn grant_default_permissions_to_enabled_telephony_data_services(&self, _package_names: &[String], _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("grantDefaultPermissionsToEnabledTelephonyDataServices")
    }
    fn revoke_default_permissions_from_disabled_telephony_data_services(&self, _package_names: &[String], _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("revokeDefaultPermissionsFromDisabledTelephonyDataServices")
    }
    fn grant_default_permissions_to_active_lui_app(&self, _package_name: &str, _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("grantDefaultPermissionsToActiveLuiApp")
    }
    fn revoke_default_permissions_from_lui_apps(&self, _package_names: &[String], _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("revokeDefaultPermissionsFromLuiApps")
    }
    fn grant_default_permissions_to_carrier_service_app(&self, _package_name: &str, _user_id: i32) -> R<()> {
        self.enforce_system_or_shell("grantDefaultPermissionsToCarrierServiceApp")
    }
}
