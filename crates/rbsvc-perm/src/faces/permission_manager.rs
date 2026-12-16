//! `android.permission.IPermissionManager` (service `permissionmgr`).
//!
//! The generated stub serves 24 of the 33 methods; the 9 whose types rbifaces cannot map (`PermissionInfo`,
//! `PermissionGroupInfo`, `ParceledListSlice`, `SplitPermissionInfoParcelable`, `AttributionSourceState`,
//! `PermissionManager.PermissionState`) are answered by [`manual`] (the table of docs/core/rbperm.md).
//! Java reference: `PermissionManagerService.java` (the `IPermissionManager.Stub`) and `PermissionService.kt`.

use std::collections::BTreeMap;
use std::sync::Arc;

use rbabi_intent::ParceledListSlice;
use rbabi_perm::{AttributionSourceState, PermissionGroupInfo, PermissionInfo, PermissionState};
use rbbinder::parcelable::{write_typed_list, write_typed_object};
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::permission::i_permission_manager::{
    DESCRIPTOR, IPermissionManager, PermissionManagerStub, transactions as t,
};
use rbperm::uid;

use super::*;
use crate::conv;
use crate::registry::WatcherKind;
use crate::service::{TokenBinder, perm_status};

pub(crate) fn binder(svc: &Arc<PermService>) -> SpIBinder {
    SpIBinder::Local(Arc::new(PermissionManagerFace { svc: svc.clone(), stub: PermissionManagerStub::new(Pm(svc.clone())) }))
}

struct PermissionManagerFace {
    svc: Arc<PermService>,
    stub: PermissionManagerStub<Pm>,
}

/// The codes this module answers itself. They win over the generated stub even once rbifaces can marshal them (the
/// stub would call trait methods this file does not implement for them).
const MANUAL: &[u32] = &[
    t::GET_ALL_PERMISSION_GROUPS,
    t::GET_PERMISSION_GROUP_INFO,
    t::GET_PERMISSION_INFO,
    t::QUERY_PERMISSIONS_BY_GROUP,
    t::ADD_PERMISSION,
    t::GET_SPLIT_PERMISSIONS,
    t::REGISTER_ATTRIBUTION_SOURCE,
    t::IS_REGISTERED_ATTRIBUTION_SOURCE,
    t::GET_ALL_PERMISSION_STATES,
];

impl Remotable for PermissionManagerFace {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if MANUAL.contains(&code) {
            let oneway = flags & rbbinder::FLAG_ONEWAY != 0;
            if !data.enforce_interface(DESCRIPTOR) {
                return rbaidl::rt::wrong_interface(reply, oneway);
            }
            return finish(manual(&self.svc, code, data, reply), reply, oneway);
        }
        self.stub.on_transact(code, data, reply, flags)
    }
}

fn manual(svc: &Arc<PermService>, code: u32, data: &mut Parcel, reply: &mut Parcel) -> R<()> {
    let c = caller();
    match code {
        // ParceledListSlice getAllPermissionGroups(int flags)
        t::GET_ALL_PERMISSION_GROUPS => {
            let _flags = rd(data.read_i32())?;
            let groups: Vec<PermissionGroupInfo> =
                svc.read_rbperm(|rb| rb.perms.get_all_permission_groups()).iter().map(conv::permission_group_info).collect();
            reply.write_no_exception();
            reply.write_i32(1);
            ParceledListSlice::from_items(groups).write_inline(reply);
            Ok(())
        }
        // PermissionGroupInfo getPermissionGroupInfo(String groupName, int flags)
        t::GET_PERMISSION_GROUP_INFO => {
            let name = rd(data.read_str16())?;
            let _flags = rd(data.read_i32())?;
            let g = svc.read_rbperm(|rb| rb.perms.get_permission_group_info(&name)).map(|g| conv::permission_group_info(&g));
            reply.write_no_exception();
            write_typed_object(reply, g.as_ref());
            Ok(())
        }
        // PermissionInfo getPermissionInfo(String permissionName, String packageName, int flags)
        t::GET_PERMISSION_INFO => {
            let name = rd(data.read_str16())?;
            let op_package = rd(data.read_string16())?;
            let _flags = rd(data.read_i32())?;
            let info = svc.read_rbperm(|rb| rb.perms.get_permission_info(&name, c, op_package.as_deref()));
            let wire = info.map(|i| overlay_dynamic(svc, conv::permission_info(&i)));
            reply.write_no_exception();
            write_typed_object(reply, wire.as_ref());
            Ok(())
        }
        // ParceledListSlice queryPermissionsByGroup(String groupName, int flags): null = unknown group
        t::QUERY_PERMISSIONS_BY_GROUP => {
            let group = rd(data.read_string16())?;
            let _flags = rd(data.read_i32())?;
            let list = svc.read_rbperm(|rb| rb.perms.query_permissions_by_group(group.as_deref()));
            let wire: Option<Vec<PermissionInfo>> =
                list.map(|v| v.iter().map(|i| overlay_dynamic(svc, conv::permission_info(i))).collect());
            reply.write_no_exception();
            match wire {
                None => reply.write_i32(0),
                Some(items) => {
                    reply.write_i32(1);
                    ParceledListSlice::from_items(items).write_inline(reply);
                }
            }
            Ok(())
        }
        // boolean addPermission(in PermissionInfo permissionInfo, boolean async)
        t::ADD_PERMISSION => {
            let info: PermissionInfo = typed_nn(data, "permissionInfo")?;
            let asynchronous = rd(data.read_bool())?;
            if info.item.name.is_none() {
                return Err(Status::illegal_argument("permissionName cannot be null"));
            }
            let core = conv::core_permission_info(&info);
            let name = core.name.clone();
            let ok = svc.with_rbperm(|rb| rb.perms.add_permission(c, core, asynchronous)).map_err(perm_status)?;
            if ok {
                svc.dynamic.lock().unwrap().insert(name, info);
            }
            reply.write_no_exception();
            reply.write_bool(ok);
            Ok(())
        }
        // List<SplitPermissionInfoParcelable> getSplitPermissions()
        t::GET_SPLIT_PERMISSIONS => {
            let v: Vec<_> = svc.read_rbperm(|rb| rb.perms.get_split_permissions()).iter().map(conv::split_permission).collect();
            reply.write_no_exception();
            write_typed_list(reply, Some(&v));
            Ok(())
        }
        // IBinder registerAttributionSource(in AttributionSourceState source)
        t::REGISTER_ATTRIBUTION_SOURCE => {
            let src: AttributionSourceState = typed_nn(data, "source")?;
            let token = register_attribution_source(svc, c, src)?;
            reply.write_no_exception();
            reply.write_strong_binder(Some(&token));
            Ok(())
        }
        // boolean isRegisteredAttributionSource(in AttributionSourceState source)
        t::IS_REGISTERED_ATTRIBUTION_SOURCE => {
            let src: AttributionSourceState = typed_nn(data, "source")?;
            let r = is_registered_attribution_source(svc, &src);
            reply.write_no_exception();
            reply.write_bool(r);
            Ok(())
        }
        // Map<String, PermissionState> getAllPermissionStates(String packageName, String persistentDeviceId, int userId)
        t::GET_ALL_PERMISSION_STATES => {
            let pkg = rd(data.read_str16())?;
            let _device = rd(data.read_string16())?;
            let user = rd(data.read_i32())?;
            let m = svc.read_rbperm(|rb| rb.perms.get_all_permission_states(c, &pkg, user)).map_err(perm_status)?;
            let states: BTreeMap<String, PermissionState> =
                m.into_iter().map(|(k, v)| (k, PermissionState { granted: v.granted, flags: v.flags })).collect();
            reply.write_no_exception();
            reply.write_i32(states.len() as i32);
            for (k, v) in &states {
                reply.write_str16(k);
                write_typed_object(reply, Some(v));
            }
            Ok(())
        }
        _ => unreachable!("not a manual code"),
    }
}

/// `getPermissionInfo` of a dynamic permission: the resource ids the owner supplied come back (the core keeps none).
fn overlay_dynamic(svc: &PermService, mut wire: PermissionInfo) -> PermissionInfo {
    let name = wire.item.name.clone().unwrap_or_default();
    if let Some(orig) = svc.dynamic.lock().unwrap().get(&name) {
        let (prot, flags, group, bg) = (wire.protection_level, wire.flags, wire.group.clone(), wire.background_permission.clone());
        wire = orig.clone();
        wire.protection_level = prot;
        wire.flags = flags;
        wire.group = group;
        wire.background_permission = bg;
    }
    wire
}

/// `PermissionManagerService.AttributionSourceRegistry.registerAttributionSource`.
fn register_attribution_source(svc: &Arc<PermService>, c: rbperm::Caller, src: AttributionSourceState) -> R<SpIBinder> {
    let calling_uid = c.uid;
    let source_uid = src.uid;
    if source_uid != calling_uid
        && svc.read_rbperm(|rb| rb.perms.check_component_permission(Some("android.permission.UPDATE_APP_OPS_STATS"), -1, calling_uid))
            != rbperm::manager::PERMISSION_GRANTED
    {
        return Err(Status::security(format!("Cannot register attribution source for uid:{source_uid} from uid:{calling_uid}")));
    }
    // a package must belong to the uid the source claims (user of the caller; the system may register for any user)
    let user = uid::get_user_id(if uid::get_app_id(calling_uid) == 1000 { source_uid } else { calling_uid });
    let package_uid = src.package_name.as_deref().and_then(|p| {
        svc.read_rbperm(|rb| rb.perms.package_state(p).map(|ps| uid::get_uid(user, ps.app_id)))
    });
    if package_uid != Some(source_uid) {
        return Err(Status::security(format!(
            "Cannot register attribution source for package:{} from uid:{calling_uid}",
            src.package_name.as_deref().unwrap_or("null")
        )));
    }
    if let Some(next) = src.next_source() {
        if next.next_source().is_some() && !is_registered_attribution_source(svc, next) {
            return Err(Status::security(format!("Cannot register forged attribution source:{src:?}")));
        }
    }
    svc.prune_attribution_sources();
    let token = SpIBinder::Local(Arc::new(TokenBinder));
    let id = svc.token_id_quiet(&token);
    svc.reg.lock().unwrap().register_source(id, &token, src);
    svc.with_rbperm(|rb| rb.perms.register_attribution_source(id, source_uid));
    Ok(token)
}

/// `isRegisteredAttributionSource`: the token is one we handed out and the source equals the registered one except for
/// its own token.
pub(crate) fn is_registered_attribution_source(svc: &PermService, src: &AttributionSourceState) -> bool {
    let Some(tok) = &src.token else { return false };
    let reg = svc.reg.lock().unwrap();
    let Some(id) = reg.token_id_if_known(tok) else { return false };
    reg.registered(id).is_some_and(|reg_state| reg_state.equals_except_token(src))
}

// ---- the methods the generator could marshal ------------------------------------------------------------------------

struct Pm(Arc<PermService>);

impl IPermissionManager for Pm {
    fn remove_permission(&self, permission_name: &str) -> R<()> {
        let c = caller();
        self.0.with_rbperm(|rb| rb.perms.remove_permission(c, permission_name)).map_err(perm_status)?;
        self.0.dynamic.lock().unwrap().remove(permission_name);
        Ok(())
    }

    fn get_permission_flags(&self, package_name: &str, permission_name: &str, _persistent_device_id: &str, user_id: i32) -> R<i32> {
        let c = caller();
        self.0.read_rbperm(|rb| rb.perms.get_permission_flags(c, package_name, permission_name, user_id)).map_err(perm_status)
    }

    fn update_permission_flags(
        &self,
        package_name: &str,
        permission_name: &str,
        flag_mask: i32,
        flag_values: i32,
        check_adjust_policy_flag_permission: bool,
        _persistent_device_id: &str,
        user_id: i32,
    ) -> R<()> {
        let c = caller();
        self.0
            .with_rbperm(|rb| {
                rb.update_permission_flags(c, package_name, permission_name, flag_mask, flag_values, check_adjust_policy_flag_permission, user_id)
            })
            .map_err(perm_status)
    }

    fn update_permission_flags_for_all_apps(&self, flag_mask: i32, flag_values: i32, user_id: i32) -> R<()> {
        let c = caller();
        self.0
            .with_rbperm(|rb| rb.perms.update_permission_flags_for_all_apps(c, flag_mask, flag_values, user_id))
            .map_err(perm_status)
    }

    fn add_on_permissions_change_listener(&self, listener: &SpIBinder) -> R<()> {
        enforce_calling_or_self(&self.0, caller(), "android.permission.OBSERVE_GRANT_REVOKE_PERMISSIONS", "addOnPermissionsChangeListener")?;
        let id = self.0.watcher_register(listener, WatcherKind::PermissionsChange, "");
        self.0.with_rbperm(|rb| rb.perms.add_on_permissions_change_listener(id));
        Ok(())
    }

    fn remove_on_permissions_change_listener(&self, listener: &SpIBinder) -> R<()> {
        enforce_calling_or_self(&self.0, caller(), "android.permission.OBSERVE_GRANT_REVOKE_PERMISSIONS", "removeOnPermissionsChangeListener")?;
        if let Some(id) = self.0.watcher_unregister(listener, WatcherKind::PermissionsChange, "") {
            self.0.with_rbperm(|rb| rb.perms.remove_on_permissions_change_listener(id));
        }
        Ok(())
    }

    fn get_allowlisted_restricted_permissions(&self, package_name: &str, flags: i32, user_id: i32) -> R<Vec<String>> {
        let c = caller();
        let r = self
            .0
            .read_rbperm(|rb| rb.perms.get_allowlisted_restricted_permissions_checked(c, package_name, flags, user_id))
            .map_err(perm_status)?;
        Ok(r.unwrap_or_default())
    }

    fn add_allowlisted_restricted_permission(&self, package_name: &str, permission_name: &str, flags: i32, user_id: i32) -> R<bool> {
        let c = caller();
        self.0
            .with_rbperm(|rb| rb.perms.add_allowlisted_restricted_permission(c, package_name, permission_name, flags, user_id))
            .map_err(perm_status)
    }

    fn remove_allowlisted_restricted_permission(&self, package_name: &str, permission_name: &str, flags: i32, user_id: i32) -> R<bool> {
        let c = caller();
        self.0
            .with_rbperm(|rb| rb.perms.remove_allowlisted_restricted_permission(c, package_name, permission_name, flags, user_id))
            .map_err(perm_status)
    }

    fn grant_runtime_permission(&self, package_name: &str, permission_name: &str, _persistent_device_id: &str, user_id: i32) -> R<()> {
        let c = caller();
        self.0.with_rbperm(|rb| rb.grant_runtime_permission(c, package_name, permission_name, user_id)).map_err(perm_status)
    }

    fn revoke_runtime_permission(
        &self,
        package_name: &str,
        permission_name: &str,
        _persistent_device_id: &str,
        user_id: i32,
        reason: &str,
    ) -> R<()> {
        let c = caller();
        self.0
            .with_rbperm(|rb| rb.revoke_runtime_permission(c, package_name, permission_name, user_id, conv::opt(reason)))
            .map_err(perm_status)
    }

    fn revoke_post_notification_permission_without_kill_for_test(&self, package_name: &str, user_id: i32) -> R<()> {
        let c = caller();
        self.0
            .with_rbperm(|rb| rb.perms.revoke_post_notification_permission_without_kill_for_test(c, package_name, user_id))
            .map_err(perm_status)
    }

    fn should_show_request_permission_rationale(&self, package_name: &str, permission_name: &str, _device_id: i32, user_id: i32) -> R<bool> {
        let c = caller();
        self.0
            .read_rbperm(|rb| rb.perms.should_show_request_permission_rationale(c, package_name, permission_name, user_id))
            .map_err(perm_status)
    }

    fn is_permission_revoked_by_policy(&self, package_name: &str, permission_name: &str, _device_id: i32, user_id: i32) -> R<bool> {
        let c = caller();
        self.0
            .read_rbperm(|rb| rb.perms.is_permission_revoked_by_policy(c, package_name, permission_name, user_id))
            .map_err(perm_status)
    }

    fn start_one_time_permission_session(
        &self,
        package_name: &str,
        _device_id: i32,
        user_id: i32,
        timeout: i64,
        revoke_after_killed_delay: i64,
    ) -> R<()> {
        enforce_calling_or_self(&self.0, caller(), "android.permission.MANAGE_ONE_TIME_PERMISSION_SESSIONS", "startOneTimePermissionSession")?;
        let (timeout, delay) = (timeout.max(0) as u64, revoke_after_killed_delay.max(0) as u64);
        self.0.with_rbperm(|rb| rb.perms.start_one_time_permission_session(package_name, user_id, timeout, delay));
        self.0.note_killed_delay(delay);
        let now = self.0.host().clock().elapsed_ms();
        // the timer must run until the session can expire (timeout) or the killed countdown can finish
        self.0.arm_tick(timeout.min(1000).max(1), now.saturating_add(timeout).saturating_add(delay));
        Ok(())
    }

    fn stop_one_time_permission_session(&self, package_name: &str, user_id: i32) -> R<()> {
        enforce_calling_or_self(&self.0, caller(), "android.permission.MANAGE_ONE_TIME_PERMISSION_SESSIONS", "stopOneTimePermissionSession")?;
        self.0.with_rbperm(|rb| rb.perms.stop_one_time_permission_session(package_name, user_id));
        Ok(())
    }

    fn get_auto_revoke_exemption_requested_packages(&self, user_id: i32) -> R<Vec<String>> {
        enforce_calling(&self.0, caller(), "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY", "Must hold android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY")?;
        Ok(self.0.read_rbperm(|rb| rb.perms.get_auto_revoke_exemption_requested_packages(user_id)))
    }

    fn get_auto_revoke_exemption_granted_packages(&self, user_id: i32) -> R<Vec<String>> {
        enforce_calling(&self.0, caller(), "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY", "Must hold android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY")?;
        Ok(self.0.read_rbperm(|rb| rb.perms.get_auto_revoke_exemption_granted_packages(user_id)))
    }

    fn set_auto_revoke_exempted(&self, package_name: &str, exempted: bool, user_id: i32) -> R<bool> {
        self.auto_revoke_access()?;
        Ok(self.0.with_rbperm(|rb| rb.perms.set_auto_revoke_exempted(package_name, exempted, user_id)))
    }

    fn is_auto_revoke_exempted(&self, package_name: &str, user_id: i32) -> R<bool> {
        self.auto_revoke_access()?;
        Ok(self.0.read_rbperm(|rb| rb.perms.is_auto_revoke_exempted(package_name, user_id)))
    }

    fn get_registered_attribution_source_count(&self, uid: i32) -> R<i32> {
        enforce_calling_or_self(
            &self.0,
            caller(),
            "android.permission.UPDATE_APP_OPS_STATS",
            "getting the number of registered AttributionSources requires UPDATE_APP_OPS_STATS",
        )?;
        self.0.prune_attribution_sources();
        Ok(self.0.reg.lock().unwrap().registered_count(uid) as i32)
    }

    fn check_permission(&self, package_name: &str, permission_name: &str, _persistent_device_id: &str, user_id: i32) -> R<i32> {
        Ok(self.0.read_rbperm(|rb| rb.perms.check_permission(package_name, permission_name, user_id)))
    }

    fn check_uid_permission(&self, uid: i32, permission_name: &str, _device_id: i32) -> R<i32> {
        Ok(self.0.read_rbperm(|rb| rb.perms.check_uid_permission(uid, permission_name)))
    }

    fn get_permission_request_state(&self, package_name: &str, permission_name: &str, _device_id: i32) -> R<i32> {
        let c = caller();
        Ok(self.0.read_rbperm(|rb| rb.perms.get_permission_request_state(c, package_name, permission_name)))
    }
}

impl Pm {
    /// `checkAutoRevokeAccess`: the caller holds `WHITELIST_AUTO_REVOKE_PERMISSIONS` (the "installer of record" branch
    /// of Android is not available: rbperm keeps the installer of record private).
    fn auto_revoke_access(&self) -> R<()> {
        if self.0.read_rbperm(|rb| rb.perms.check_calling_or_self_permission(caller(), "android.permission.WHITELIST_AUTO_REVOKE_PERMISSIONS")) {
            Ok(())
        } else {
            Err(Status::security("Caller must either hold android.permission.WHITELIST_AUTO_REVOKE_PERMISSIONS or be the installer on record"))
        }
    }
}
