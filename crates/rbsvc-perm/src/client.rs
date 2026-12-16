//! Hand-written client wrappers for the transactions rbifaces cannot generate (the same ones the faces answer by hand).
//! Used by the tests and by in-tree callers (the shell's permission screens); they write exactly what the Java proxy of
//! the AIDL interface writes.

use rbabi_perm::tables::permission_checker as chk;
use rbabi_perm::{
    AttributionSourceState, PackageOps, PermissionGroupInfo, PermissionInfo, PermissionState, SplitPermissionInfoParcelable,
    SyncNotedAppOp,
};
use rbbinder::parcelable::{read_typed_list, read_typed_object, write_typed_object};
use rbbinder::{Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::permission::i_permission_manager::{DESCRIPTOR as PM, transactions as pm};
use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::{DESCRIPTOR as AO, transactions as ao};
use rbabi_intent::ParceledListSlice;

type R<T> = rbbinder::Result<T>;

fn call(b: &SpIBinder, desc: &str, code: u32, flags: u32, f: impl FnOnce(&mut Parcel)) -> R<Parcel> {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    f(&mut d);
    let mut r = b.transact(code, &d, flags).map_err(Status::Transport)?;
    if flags & rbbinder::FLAG_ONEWAY == 0 {
        Status::read_header(&mut r)?;
    }
    Ok(r)
}

fn tr<T>(r: rbbinder::PResult<T>) -> R<T> {
    r.map_err(Status::Transport)
}

/// `IPermissionManager` methods the generated proxy lacks.
pub struct PermissionManagerClient(pub SpIBinder);

impl PermissionManagerClient {
    pub fn get_all_permission_groups(&self, flags: i32) -> R<Vec<PermissionGroupInfo>> {
        let mut r = call(&self.0, PM, pm::GET_ALL_PERMISSION_GROUPS, 0, |d| d.write_i32(flags))?;
        Ok(tr(read_typed_object::<ParceledListSlice<PermissionGroupInfo>>(&mut r))?.map(|s| s.items).unwrap_or_default())
    }
    pub fn get_permission_group_info(&self, name: &str, flags: i32) -> R<Option<PermissionGroupInfo>> {
        let mut r = call(&self.0, PM, pm::GET_PERMISSION_GROUP_INFO, 0, |d| {
            d.write_str16(name);
            d.write_i32(flags);
        })?;
        tr(read_typed_object(&mut r))
    }
    pub fn get_permission_info(&self, name: &str, package: &str, flags: i32) -> R<Option<PermissionInfo>> {
        let mut r = call(&self.0, PM, pm::GET_PERMISSION_INFO, 0, |d| {
            d.write_str16(name);
            d.write_str16(package);
            d.write_i32(flags);
        })?;
        tr(read_typed_object(&mut r))
    }
    pub fn query_permissions_by_group(&self, group: &str, flags: i32) -> R<Option<Vec<PermissionInfo>>> {
        let mut r = call(&self.0, PM, pm::QUERY_PERMISSIONS_BY_GROUP, 0, |d| {
            d.write_str16(group);
            d.write_i32(flags);
        })?;
        Ok(tr(read_typed_object::<ParceledListSlice<PermissionInfo>>(&mut r))?.map(|s| s.items))
    }
    pub fn add_permission(&self, info: &PermissionInfo, asynchronous: bool) -> R<bool> {
        let mut r = call(&self.0, PM, pm::ADD_PERMISSION, 0, |d| {
            write_typed_object(d, Some(info));
            d.write_bool(asynchronous);
        })?;
        tr(r.read_bool())
    }
    pub fn get_split_permissions(&self) -> R<Vec<SplitPermissionInfoParcelable>> {
        let mut r = call(&self.0, PM, pm::GET_SPLIT_PERMISSIONS, 0, |_| {})?;
        Ok(tr(read_typed_list::<SplitPermissionInfoParcelable>(&mut r))?.unwrap_or_default())
    }
    pub fn register_attribution_source(&self, source: &AttributionSourceState) -> R<Option<SpIBinder>> {
        let mut r = call(&self.0, PM, pm::REGISTER_ATTRIBUTION_SOURCE, 0, |d| write_typed_object(d, Some(source)))?;
        tr(r.read_strong_binder())
    }
    pub fn is_registered_attribution_source(&self, source: &AttributionSourceState) -> R<bool> {
        let mut r = call(&self.0, PM, pm::IS_REGISTERED_ATTRIBUTION_SOURCE, 0, |d| write_typed_object(d, Some(source)))?;
        tr(r.read_bool())
    }
    pub fn get_all_permission_states(&self, package: &str, device: &str, user: i32) -> R<Vec<(String, PermissionState)>> {
        let mut r = call(&self.0, PM, pm::GET_ALL_PERMISSION_STATES, 0, |d| {
            d.write_str16(package);
            d.write_str16(device);
            d.write_i32(user);
        })?;
        let n = tr(r.read_i32())?;
        let mut out = Vec::new();
        for _ in 0..n.max(0) {
            let k = tr(r.read_str16())?;
            let v = tr(read_typed_object::<PermissionState>(&mut r))?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))?;
            out.push((k, v));
        }
        Ok(out)
    }
}

/// `IPermissionChecker` (not generated at all).
pub struct PermissionCheckerClient(pub SpIBinder);

impl PermissionCheckerClient {
    #[allow(clippy::too_many_arguments)]
    pub fn check_permission(
        &self,
        permission: &str,
        source: &AttributionSourceState,
        message: Option<&str>,
        for_data_delivery: bool,
        start_data_delivery: bool,
        from_datasource: bool,
        attributed_op: i32,
    ) -> R<i32> {
        let mut r = call(&self.0, chk::DESCRIPTOR, chk::CHECK_PERMISSION, 0, |d| {
            d.write_str16(permission);
            write_typed_object(d, Some(source));
            d.write_string16(message);
            d.write_bool(for_data_delivery);
            d.write_bool(start_data_delivery);
            d.write_bool(from_datasource);
            d.write_i32(attributed_op);
        })?;
        tr(r.read_i32())
    }
    pub fn finish_data_delivery(&self, op: i32, source: &AttributionSourceState, from_datasource: bool) -> R<()> {
        call(&self.0, chk::DESCRIPTOR, chk::FINISH_DATA_DELIVERY, 0, |d| {
            d.write_i32(op);
            write_typed_object(d, Some(source));
            d.write_bool(from_datasource);
        })
        .map(|_| ())
    }
    pub fn check_op(
        &self,
        op: i32,
        source: &AttributionSourceState,
        message: &str,
        for_data_delivery: bool,
        start_data_delivery: bool,
    ) -> R<i32> {
        let mut r = call(&self.0, chk::DESCRIPTOR, chk::CHECK_OP, 0, |d| {
            d.write_i32(op);
            write_typed_object(d, Some(source));
            d.write_str16(message);
            d.write_bool(for_data_delivery);
            d.write_bool(start_data_delivery);
        })?;
        tr(r.read_i32())
    }
}

/// `IAppOpsService` methods the generated proxy lacks (the ones with `SyncNotedAppOp`, `PackageOps`, ...).
pub struct AppOpsClient(pub SpIBinder);

impl AppOpsClient {
    fn sync_noted(r: &mut Parcel) -> R<SyncNotedAppOp> {
        tr(read_typed_object(r))?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))
    }

    pub fn note_operation(
        &self,
        code: i32,
        uid: i32,
        package: &str,
        tag: Option<&str>,
        collect_async: bool,
        message: &str,
        collect_message: bool,
    ) -> R<SyncNotedAppOp> {
        let mut r = call(&self.0, AO, ao::NOTE_OPERATION, 0, |d| {
            d.write_i32(code);
            d.write_i32(uid);
            d.write_str16(package);
            d.write_string16(tag);
            d.write_bool(collect_async);
            d.write_str16(message);
            d.write_bool(collect_message);
        })?;
        Self::sync_noted(&mut r)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_operation(
        &self,
        client: &SpIBinder,
        code: i32,
        uid: i32,
        package: &str,
        tag: Option<&str>,
        start_if_mode_default: bool,
        collect_async: bool,
        message: &str,
        collect_message: bool,
        attribution_flags: i32,
        chain_id: i32,
    ) -> R<SyncNotedAppOp> {
        let mut r = call(&self.0, AO, ao::START_OPERATION, 0, |d| {
            d.write_strong_binder(Some(client));
            d.write_i32(code);
            d.write_i32(uid);
            d.write_str16(package);
            d.write_string16(tag);
            d.write_bool(start_if_mode_default);
            d.write_bool(collect_async);
            d.write_str16(message);
            d.write_bool(collect_message);
            d.write_i32(attribution_flags);
            d.write_i32(chain_id);
        })?;
        Self::sync_noted(&mut r)
    }

    pub fn note_proxy_operation_with_state(
        &self,
        code: i32,
        source: &AttributionSourceState,
        collect_async: bool,
        message: &str,
        collect_message: bool,
        skip_proxy: bool,
    ) -> R<SyncNotedAppOp> {
        let mut r = call(&self.0, AO, ao::NOTE_PROXY_OPERATION_WITH_STATE, 0, |d| {
            d.write_i32(code);
            write_typed_object(d, Some(source));
            d.write_bool(collect_async);
            d.write_str16(message);
            d.write_bool(collect_message);
            d.write_bool(skip_proxy);
        })?;
        Self::sync_noted(&mut r)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_proxy_operation_with_state(
        &self,
        client: &SpIBinder,
        code: i32,
        source: &AttributionSourceState,
        start_if_mode_default: bool,
        collect_async: bool,
        message: &str,
        collect_message: bool,
        skip_proxy: bool,
        proxy_flags: i32,
        proxied_flags: i32,
        chain_id: i32,
    ) -> R<SyncNotedAppOp> {
        let mut r = call(&self.0, AO, ao::START_PROXY_OPERATION_WITH_STATE, 0, |d| {
            d.write_strong_binder(Some(client));
            d.write_i32(code);
            write_typed_object(d, Some(source));
            d.write_bool(start_if_mode_default);
            d.write_bool(collect_async);
            d.write_str16(message);
            d.write_bool(collect_message);
            d.write_bool(skip_proxy);
            d.write_i32(proxy_flags);
            d.write_i32(proxied_flags);
            d.write_i32(chain_id);
        })?;
        Self::sync_noted(&mut r)
    }

    pub fn finish_proxy_operation_with_state(&self, client: &SpIBinder, code: i32, source: &AttributionSourceState, skip_proxy: bool) -> R<()> {
        call(&self.0, AO, ao::FINISH_PROXY_OPERATION_WITH_STATE, 0, |d| {
            d.write_strong_binder(Some(client));
            d.write_i32(code);
            write_typed_object(d, Some(source));
            d.write_bool(skip_proxy);
        })
        .map(|_| ())
    }

    pub fn start_watching_mode(&self, op: i32, package: Option<&str>, flags: Option<i32>, callback: &SpIBinder) -> R<()> {
        let code = if flags.is_some() { ao::START_WATCHING_MODE_WITH_FLAGS } else { ao::START_WATCHING_MODE };
        call(&self.0, AO, code, 0, |d| {
            d.write_i32(op);
            d.write_string16(package);
            if let Some(f) = flags {
                d.write_i32(f);
            }
            d.write_strong_binder(Some(callback));
        })
        .map(|_| ())
    }

    pub fn stop_watching_mode(&self, callback: &SpIBinder) -> R<()> {
        call(&self.0, AO, ao::STOP_WATCHING_MODE, 0, |d| d.write_strong_binder(Some(callback))).map(|_| ())
    }

    fn package_ops_list(r: &mut Parcel) -> R<Option<Vec<PackageOps>>> {
        tr(read_typed_list::<PackageOps>(r))
    }

    pub fn get_packages_for_ops(&self, ops: Option<&[i32]>) -> R<Option<Vec<PackageOps>>> {
        let mut r = call(&self.0, AO, ao::GET_PACKAGES_FOR_OPS, 0, |d| d.write_i32_array(ops))?;
        Self::package_ops_list(&mut r)
    }

    pub fn get_ops_for_package(&self, uid: i32, package: &str, ops: Option<&[i32]>) -> R<Option<Vec<PackageOps>>> {
        let mut r = call(&self.0, AO, ao::GET_OPS_FOR_PACKAGE, 0, |d| {
            d.write_i32(uid);
            d.write_str16(package);
            d.write_i32_array(ops);
        })?;
        Self::package_ops_list(&mut r)
    }

    pub fn get_uid_ops(&self, uid: i32, ops: Option<&[i32]>) -> R<Option<Vec<PackageOps>>> {
        let mut r = call(&self.0, AO, ao::GET_UID_OPS, 0, |d| {
            d.write_i32(uid);
            d.write_i32_array(ops);
        })?;
        Self::package_ops_list(&mut r)
    }

    pub fn get_packages_for_ops_for_device(&self, ops: Option<&[i32]>, device: &str) -> R<Option<Vec<PackageOps>>> {
        let mut r = call(&self.0, AO, ao::GET_PACKAGES_FOR_OPS_FOR_DEVICE, 0, |d| {
            d.write_i32_array(ops);
            d.write_str16(device);
        })?;
        Ok(tr(read_typed_object::<ParceledListSlice<PackageOps>>(&mut r))?.map(|s| s.items))
    }

    pub fn extract_async_ops(&self, package: &str) -> R<Option<Vec<rbabi_perm::AsyncNotedAppOp>>> {
        let mut r = call(&self.0, AO, ao::EXTRACT_ASYNC_OPS, 0, |d| d.write_str16(package))?;
        tr(read_typed_list(&mut r))
    }

    pub fn note_operations_in_batch(&self, batch: &[(rbabi_perm::NotedOp, i32)]) -> R<()> {
        call(&self.0, AO, ao::NOTE_OPERATIONS_IN_BATCH, rbbinder::FLAG_ONEWAY, |d| {
            rbabi_perm::appops::write_noted_ops_batch(d, batch)
        })
        .map(|_| ())
    }

    pub fn set_user_restriction(
        &self,
        code: i32,
        restricted: bool,
        token: &SpIBinder,
        user: i32,
        excluded: Option<&rbabi_perm::PackageTagsList>,
    ) -> R<()> {
        call(&self.0, AO, ao::SET_USER_RESTRICTION, 0, |d| {
            d.write_i32(code);
            d.write_bool(restricted);
            d.write_strong_binder(Some(token));
            d.write_i32(user);
            write_typed_object(d, excluded);
        })
        .map(|_| ())
    }

    pub fn report_runtime_app_op_access_message_and_get_config(&self, package: &str, op: &SyncNotedAppOp, message: &str) -> R<rbabi_perm::MessageSamplingConfig> {
        let mut r = call(&self.0, AO, ao::REPORT_RUNTIME_APP_OP_ACCESS_MESSAGE_AND_GET_CONFIG, 0, |d| {
            d.write_str16(package);
            write_typed_object(d, Some(op));
            d.write_str16(message);
        })?;
        tr(read_typed_object(&mut r))?.ok_or(Status::Transport(rbbinder::status::UNEXPECTED_NULL))
    }

    pub fn collect_runtime_app_op_access_message(&self) -> R<Option<rbabi_perm::RuntimeAppOpAccessMessage>> {
        let mut r = call(&self.0, AO, ao::COLLECT_RUNTIME_APP_OP_ACCESS_MESSAGE, 0, |_| {})?;
        tr(read_typed_object(&mut r))
    }
}
