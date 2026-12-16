//! `com.android.internal.app.IAppOpsService` (service `appops`), 61 methods.
//!
//! The generated stub serves 38; the 23 whose types rbifaces cannot map (`SyncNotedAppOp`, `PackageOps`,
//! `AttributionSource[State]`, `AsyncNotedAppOp`, `PackageTagsList`, `IAppOpsCallback` (no `.aidl` in the checkout),
//! the raw `Map` of the batch, history / sampling parcelables) are answered by [`manual`]. History, sampling, the audio
//! restriction manager and virtual devices are answered "empty" as in docs/core/rbperm.md. Java reference:
//! `services/core/java/com/android/server/appop/AppOpsService.java`.

use std::sync::Arc;

use rbabi_perm::appops::read_noted_ops_batch;
use rbabi_perm::{
    AsyncNotedAppOp, AttributionSource, AttributionSourceState, MessageSamplingConfig, PackageOps, PackageTagsList,
    SyncNotedAppOp,
};
use rbbinder::parcelable::{read_typed_object, write_typed_list, write_typed_object};
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::{
    AppOpsServiceStub, DESCRIPTOR, IAppOpsService, transactions as t,
};
use rbperm::appops::{self as core_ops, AppOpsError, MODE_IGNORED};
use rbperm::uid;

use super::*;
use crate::registry::WatcherKind;
use crate::service::{appops_status, perm_status};

/// `AppOpsManager.OP_NONE` and `_NUM_OP` (the op table of Android 16: rbperm::ops_table, generated).
const OP_NONE: i32 = -1;
const NUM_OP: usize = 170;

pub(crate) fn binder(svc: &Arc<PermService>) -> SpIBinder {
    SpIBinder::Local(Arc::new(AppOpsFace { svc: svc.clone(), stub: AppOpsServiceStub::new(Ops(svc.clone())) }))
}

struct AppOpsFace {
    svc: Arc<PermService>,
    stub: AppOpsServiceStub<Ops>,
}

const MANUAL: &[u32] = &[
    t::NOTE_OPERATION,
    t::START_OPERATION,
    t::START_WATCHING_MODE,
    t::STOP_WATCHING_MODE,
    t::START_WATCHING_MODE_WITH_FLAGS,
    t::NOTE_PROXY_OPERATION,
    t::START_PROXY_OPERATION,
    t::FINISH_PROXY_OPERATION,
    t::COLLECT_RUNTIME_APP_OP_ACCESS_MESSAGE,
    t::REPORT_RUNTIME_APP_OP_ACCESS_MESSAGE_AND_GET_CONFIG,
    t::GET_PACKAGES_FOR_OPS,
    t::GET_OPS_FOR_PACKAGE,
    t::ADD_HISTORICAL_OPS,
    t::GET_UID_OPS,
    t::SET_USER_RESTRICTION,
    t::EXTRACT_ASYNC_OPS,
    t::NOTE_PROXY_OPERATION_WITH_STATE,
    t::START_PROXY_OPERATION_WITH_STATE,
    t::FINISH_PROXY_OPERATION_WITH_STATE,
    t::NOTE_OPERATION_FOR_DEVICE,
    t::START_OPERATION_FOR_DEVICE,
    t::GET_PACKAGES_FOR_OPS_FOR_DEVICE,
    t::NOTE_OPERATIONS_IN_BATCH,
];

impl Remotable for AppOpsFace {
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

/// `verifyIncomingOp` + `verifyIncomingUid` (AppOpsService.java:4694): an op code must exist, and noting / starting /
/// finishing for another uid needs `UPDATE_APP_OPS_STATS` (our own process is trusted). The core leaves this to the facade.
fn verify_incoming(svc: &PermService, c: rbperm::Caller, op: i32, uid_: i32) -> R<()> {
    if !svc.read_rbperm(|rb| rb.appops.table().is_valid_op(op)) {
        return Err(Status::illegal_argument(format!("Bad operation #{op}")));
    }
    if uid_ == c.uid || c.pid == svc.my_pid {
        return Ok(());
    }
    enforce_uid_permission(svc, c, "android.permission.UPDATE_APP_OPS_STATS")
}

fn write_sync_noted(reply: &mut Parcel, r: Result<core_ops::SyncNotedAppOp, AppOpsError>) -> R<()> {
    let s: SyncNotedAppOp = conv::sync_noted(&r.map_err(appops_status)?);
    reply.write_no_exception();
    write_typed_object(reply, Some(&s));
    Ok(())
}

fn write_package_ops_list(reply: &mut Parcel, v: Option<Vec<core_ops::PackageOps>>) {
    reply.write_no_exception();
    let w: Option<Vec<PackageOps>> = v.map(|v| v.iter().map(conv::package_ops).collect());
    write_typed_list(reply, w.as_deref());
}

/// An `AttributionSource` argument: the typed object, then what `AttributionSource(Parcel)` verifies about the caller.
fn read_attribution_source(data: &mut Parcel, c: rbperm::Caller) -> R<AttributionSourceState> {
    let st: AttributionSourceState = typed_nn(data, "attributionSource")?;
    let mut src = AttributionSource(st);
    src.enforce_unparceled(c.uid, c.pid).map_err(Status::security)?;
    Ok(src.0)
}

fn manual(svc: &Arc<PermService>, code: u32, data: &mut Parcel, reply: &mut Parcel) -> R<()> {
    let c = caller();
    match code {
        // SyncNotedAppOp noteOperation(int code, int uid, String packageName, @nullable String attributionTag,
        //     boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage)
        t::NOTE_OPERATION => {
            let (op, uid_) = (rd(data.read_i32())?, rd(data.read_i32())?);
            let pkg = rd(data.read_string16())?;
            let tag = rd(data.read_string16())?;
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            verify_incoming(svc, c, op, uid_)?;
            let r = svc.with_rbperm(|rb| {
                rb.appops.note_operation(&rb.perms, c, op, uid_, pkg.as_deref(), tag.as_deref(), collect_async, message.as_deref(), 1)
            });
            write_sync_noted(reply, r)
        }
        // SyncNotedAppOp noteOperationForDevice(int code, int uid, String packageName, @nullable String attributionTag,
        //     int virtualDeviceId, boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage)
        t::NOTE_OPERATION_FOR_DEVICE => {
            let (op, uid_) = (rd(data.read_i32())?, rd(data.read_i32())?);
            let pkg = rd(data.read_string16())?;
            let tag = rd(data.read_string16())?;
            let device = rd(data.read_i32())?;
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            verify_incoming(svc, c, op, uid_)?;
            let r = if device != 0 {
                // virtual devices are not modelled: nothing is allowed there and nothing is recorded
                Ok(core_ops::SyncNotedAppOp {
                    op_mode: MODE_IGNORED,
                    op,
                    attribution_tag: tag.clone(),
                    package_name: pkg.clone().unwrap_or_default(),
                })
            } else {
                svc.with_rbperm(|rb| {
                    rb.appops.note_operation(&rb.perms, c, op, uid_, pkg.as_deref(), tag.as_deref(), collect_async, message.as_deref(), 1)
                })
            };
            write_sync_noted(reply, r)
        }
        // oneway void noteOperationsInBatch(in Map batchedNoteOps)
        t::NOTE_OPERATIONS_IN_BATCH => {
            let batch = rd(read_noted_ops_batch(data))?;
            for (n, count) in batch {
                // an exception aborts the rest of the batch (the Java loop has no try/catch); oneway: nobody to tell
                if verify_incoming(svc, c, n.op, n.uid).is_err() {
                    break;
                }
                let _ = svc.with_rbperm(|rb| {
                    rb.appops.note_operation(
                        &rb.perms,
                        c,
                        n.op,
                        n.uid,
                        n.package_name.as_deref(),
                        n.attribution_tag.as_deref(),
                        n.should_collect_async_noted_op,
                        n.message.as_deref(),
                        count.max(1) as u32,
                    )
                });
            }
            Ok(())
        }
        // SyncNotedAppOp startOperation(IBinder clientId, int code, int uid, String packageName, @nullable String
        //     attributionTag, boolean startIfModeDefault, boolean shouldCollectAsyncNotedOp, String message,
        //     boolean shouldCollectMessage, int attributionFlags, int attributionChainId)
        t::START_OPERATION => {
            let client = binder_nn(data, "clientId")?;
            let (op, uid_) = (rd(data.read_i32())?, rd(data.read_i32())?);
            let pkg = rd(data.read_string16())?;
            let tag = rd(data.read_string16())?;
            let start_if_default = rd(data.read_bool())?;
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            let (attr_flags, chain_id) = (rd(data.read_i32())?, rd(data.read_i32())?);
            verify_incoming(svc, c, op, uid_)?;
            let client = svc.client_id(&client);
            let r = svc.with_rbperm(|rb| {
                rb.appops.start_operation(
                    &rb.perms,
                    c,
                    client,
                    op,
                    uid_,
                    pkg.as_deref(),
                    tag.as_deref(),
                    start_if_default,
                    collect_async,
                    message.as_deref(),
                    attr_flags,
                    chain_id,
                )
            });
            write_sync_noted(reply, r)
        }
        // SyncNotedAppOp startOperationForDevice(IBinder clientId, int code, int uid, String packageName, @nullable
        //     String attributionTag, int virtualDeviceId, boolean startIfModeDefault, boolean shouldCollectAsyncNotedOp,
        //     String message, boolean shouldCollectMessage, int attributionFlags, int attributionChainId)
        t::START_OPERATION_FOR_DEVICE => {
            let client = binder_nn(data, "clientId")?;
            let (op, uid_) = (rd(data.read_i32())?, rd(data.read_i32())?);
            let pkg = rd(data.read_string16())?;
            let tag = rd(data.read_string16())?;
            let device = rd(data.read_i32())?;
            let start_if_default = rd(data.read_bool())?;
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            let (attr_flags, chain_id) = (rd(data.read_i32())?, rd(data.read_i32())?);
            verify_incoming(svc, c, op, uid_)?;
            let r = if device != 0 {
                Ok(core_ops::SyncNotedAppOp {
                    op_mode: MODE_IGNORED,
                    op,
                    attribution_tag: tag.clone(),
                    package_name: pkg.clone().unwrap_or_default(),
                })
            } else {
                let client = svc.client_id(&client);
                svc.with_rbperm(|rb| {
                    rb.appops.start_operation(
                        &rb.perms,
                        c,
                        client,
                        op,
                        uid_,
                        pkg.as_deref(),
                        tag.as_deref(),
                        start_if_default,
                        collect_async,
                        message.as_deref(),
                        attr_flags,
                        chain_id,
                    )
                })
            };
            write_sync_noted(reply, r)
        }
        // SyncNotedAppOp noteProxyOperation(int code, in AttributionSource attributionSource, boolean
        //     shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage, boolean skipProxyOperation)
        // SyncNotedAppOp noteProxyOperationWithState(int code, in AttributionSourceState, ...same)
        t::NOTE_PROXY_OPERATION | t::NOTE_PROXY_OPERATION_WITH_STATE => {
            let op = rd(data.read_i32())?;
            let st = if code == t::NOTE_PROXY_OPERATION { read_attribution_source(data, c)? } else { typed_nn(data, "attributionSourceState")? };
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            let skip = rd(data.read_bool())?;
            let src = svc.core_source(&st);
            let r = svc.with_rbperm(|rb| {
                rb.appops.note_proxy_operation(&rb.perms, c, op, &src, collect_async, message.as_deref(), skip)
            });
            write_sync_noted(reply, r)
        }
        // SyncNotedAppOp startProxyOperation(IBinder clientId, int code, in AttributionSource attributionSource,
        //     boolean startIfModeDefault, boolean shouldCollectAsyncNotedOp, String message, boolean shouldCollectMessage,
        //     boolean skipProxyOperation, int proxyAttributionFlags, int proxiedAttributionFlags, int attributionChainId)
        t::START_PROXY_OPERATION | t::START_PROXY_OPERATION_WITH_STATE => {
            let client = binder_nn(data, "clientId")?;
            let op = rd(data.read_i32())?;
            let st = if code == t::START_PROXY_OPERATION { read_attribution_source(data, c)? } else { typed_nn(data, "attributionSourceState")? };
            let start_if_default = rd(data.read_bool())?;
            let collect_async = rd(data.read_bool())?;
            let message = rd(data.read_string16())?;
            let _collect_message = rd(data.read_bool())?;
            let skip = rd(data.read_bool())?;
            let (proxy_flags, proxied_flags, chain_id) = (rd(data.read_i32())?, rd(data.read_i32())?, rd(data.read_i32())?);
            let client = svc.client_id(&client);
            let src = svc.core_source(&st);
            let r = svc.with_rbperm(|rb| {
                rb.appops.start_proxy_operation(
                    &rb.perms,
                    c,
                    client,
                    op,
                    &src,
                    start_if_default,
                    collect_async,
                    message.as_deref(),
                    skip,
                    proxy_flags,
                    proxied_flags,
                    chain_id,
                )
            });
            write_sync_noted(reply, r)
        }
        // void finishProxyOperation(IBinder clientId, int code, in AttributionSource attributionSource, boolean skipProxyOperation)
        t::FINISH_PROXY_OPERATION | t::FINISH_PROXY_OPERATION_WITH_STATE => {
            let client = binder_nn(data, "clientId")?;
            let op = rd(data.read_i32())?;
            let st = if code == t::FINISH_PROXY_OPERATION { read_attribution_source(data, c)? } else { typed_nn(data, "attributionSourceState")? };
            let skip = rd(data.read_bool())?;
            let client = svc.client_id(&client);
            let src = svc.core_source(&st);
            svc.with_rbperm(|rb| rb.appops.finish_proxy_operation(&rb.perms, c, client, op, &src, skip)).map_err(appops_status)?;
            reply.write_no_exception();
            Ok(())
        }
        // void startWatchingMode(int op, String packageName, IAppOpsCallback callback)
        // void startWatchingModeWithFlags(int op, String packageName, int flags, IAppOpsCallback callback)
        t::START_WATCHING_MODE | t::START_WATCHING_MODE_WITH_FLAGS => {
            let op = rd(data.read_i32())?;
            let pkg = rd(data.read_string16())?;
            let flags = if code == t::START_WATCHING_MODE_WITH_FLAGS { rd(data.read_i32())? } else { 0 };
            let cb = rd(data.read_strong_binder())?;
            // a null callback is a no-op (AppOpsService.startWatchingModeWithFlags)
            if let Some(cb) = cb {
                if op != OP_NONE && !svc.read_rbperm(|rb| rb.appops.table().is_valid_op(op)) {
                    return Err(Status::illegal_argument(format!("Invalid op code: {op}")));
                }
                let id = svc.watcher_register(&cb, WatcherKind::Mode, "");
                svc.with_rbperm(|rb| rb.appops.start_watching_mode(c, id, op, pkg.as_deref(), flags)).map_err(appops_status)?;
            }
            reply.write_no_exception();
            Ok(())
        }
        // void stopWatchingMode(IAppOpsCallback callback)
        t::STOP_WATCHING_MODE => {
            if let Some(cb) = rd(data.read_strong_binder())? {
                if let Some(id) = svc.watcher_unregister(&cb, WatcherKind::Mode, "") {
                    svc.with_rbperm(|rb| rb.appops.stop_watching_mode(id));
                }
            }
            reply.write_no_exception();
            Ok(())
        }
        // List<PackageOps> getPackagesForOps(in int[] ops)
        t::GET_PACKAGES_FOR_OPS | t::GET_PACKAGES_FOR_OPS_FOR_DEVICE => {
            let ops = int_array(data)?;
            let device = if code == t::GET_PACKAGES_FOR_OPS_FOR_DEVICE { rd(data.read_string16())? } else { None };
            let list = if device.as_deref().is_some_and(|d| d != rbabi_perm::PERSISTENT_DEVICE_ID_DEFAULT) {
                Vec::new() // other devices have no ops
            } else {
                svc.read_rbperm(|rb| rb.appops.get_packages_for_ops(&rb.perms, c, ops.as_deref())).map_err(appops_status)?
            };
            let v = (!list.is_empty()).then_some(list);
            if code == t::GET_PACKAGES_FOR_OPS {
                write_package_ops_list(reply, v);
            } else {
                // ParceledListSlice<PackageOps>: null when empty (AppOpsService.getPackagesForOpsForDevice)
                reply.write_no_exception();
                match v {
                    None => reply.write_i32(0),
                    Some(v) => {
                        reply.write_i32(1);
                        let items: Vec<PackageOps> = v.iter().map(conv::package_ops).collect();
                        rbabi_intent::ParceledListSlice::from_items(items).write_inline(reply);
                    }
                }
            }
            Ok(())
        }
        // List<PackageOps> getOpsForPackage(int uid, String packageName, in int[] ops)
        t::GET_OPS_FOR_PACKAGE => {
            let uid_ = rd(data.read_i32())?;
            let pkg = rd(data.read_str16())?;
            let ops = int_array(data)?;
            let v = svc.read_rbperm(|rb| rb.appops.get_ops_for_package(&rb.perms, c, uid_, &pkg, ops.as_deref())).map_err(appops_status)?;
            write_package_ops_list(reply, v);
            Ok(())
        }
        // List<PackageOps> getUidOps(int uid, in int[] ops)
        t::GET_UID_OPS => {
            let uid_ = rd(data.read_i32())?;
            let ops = int_array(data)?;
            let v = svc.read_rbperm(|rb| rb.appops.get_uid_ops(&rb.perms, c, uid_, ops.as_deref())).map_err(appops_status)?;
            write_package_ops_list(reply, v);
            Ok(())
        }
        // void setUserRestriction(int code, boolean restricted, IBinder token, int userHandle, in PackageTagsList excluded)
        t::SET_USER_RESTRICTION => {
            let op = rd(data.read_i32())?;
            let restricted = rd(data.read_bool())?;
            let token = binder_nn(data, "token")?;
            let user = rd(data.read_i32())?;
            let excluded: Option<PackageTagsList> = rd(read_typed_object(data))?;
            if c.pid != svc.my_pid {
                enforce_uid_permission(svc, c, "android.permission.MANAGE_APP_OPS_RESTRICTIONS")?;
            }
            if user != uid::get_user_id(c.uid)
                && !svc.read_rbperm(|rb| {
                    rb.perms.check_calling_or_self_permission(c, "android.permission.INTERACT_ACROSS_USERS_FULL")
                        || rb.perms.check_calling_or_self_permission(c, "android.permission.INTERACT_ACROSS_USERS")
                })
            {
                return Err(Status::security("Need INTERACT_ACROSS_USERS_FULL or INTERACT_ACROSS_USERS to interact cross user "));
            }
            let client = svc.client_id(&token);
            let ex = excluded.as_ref().map(conv::package_tags);
            svc.with_rbperm(|rb| rb.appops.set_user_restriction(&rb.perms, op, restricted, client, user, ex)).map_err(appops_status)?;
            reply.write_no_exception();
            Ok(())
        }
        // List<AsyncNotedAppOp> extractAsyncOps(String packageName): null when nothing was kept
        t::EXTRACT_ASYNC_OPS => {
            let pkg = rd(data.read_str16())?;
            let v = svc.with_rbperm(|rb| rb.appops.extract_async_ops(c, &pkg));
            reply.write_no_exception();
            if v.is_empty() {
                write_typed_list::<AsyncNotedAppOp>(reply, None);
            } else {
                let w: Vec<AsyncNotedAppOp> = v.iter().map(conv::async_noted).collect();
                write_typed_list(reply, Some(&w));
            }
            Ok(())
        }
        // RuntimeAppOpAccessMessage collectRuntimeAppOpAccessMessage(): message sampling is off, there is never one
        t::COLLECT_RUNTIME_APP_OP_ACCESS_MESSAGE => {
            reply.write_no_exception();
            reply.write_i32(0);
            Ok(())
        }
        // MessageSamplingConfig reportRuntimeAppOpAccessMessageAndGetConfig(String packageName, in SyncNotedAppOp appOp,
        // String message): "not the sampled package": OP_NONE, valid for an hour (AppOpsService.java:7147)
        t::REPORT_RUNTIME_APP_OP_ACCESS_MESSAGE_AND_GET_CONFIG => {
            let _pkg = rd(data.read_str16())?;
            let cfg = MessageSamplingConfig {
                sampled_op_code: OP_NONE,
                acceptable_left_distance: 0,
                expiration_time_since_boot_millis: (svc.clock_now_ms() + 3_600_000) as i64,
            };
            reply.write_no_exception();
            write_typed_object(reply, Some(&cfg));
            Ok(())
        }
        // void addHistoricalOps(in HistoricalOps ops): history is not kept; the argument is not read
        t::ADD_HISTORICAL_OPS => {
            enforce_uid_permission(svc, c, "android.permission.MANAGE_APPOPS")?;
            reply.write_no_exception();
            Ok(())
        }
        _ => unreachable!("not a manual code"),
    }
}

// ---- the methods the generator could marshal ------------------------------------------------------------------------

struct Ops(Arc<PermService>);

impl Ops {
    fn mode_watch_all(&self, c: rbperm::Caller) -> bool {
        self.0.read_rbperm(|rb| rb.perms.check_calling_or_self_permission(c, "android.permission.WATCH_APPOPS"))
    }

    fn check(&self, code: i32, uid_: i32, pkg: &str, tag: Option<&str>, raw: bool, device: i32) -> R<i32> {
        if device != 0 {
            return Ok(MODE_IGNORED);
        }
        let c = caller();
        self.0.read_rbperm(|rb| rb.appops.check_operation(&rb.perms, c, code, uid_, conv::opt(pkg), tag, raw)).map_err(appops_status)
    }

    fn historical(&self, begin: i64, end: i64, callback: &rbabi_intent::RemoteCallback) -> R<()> {
        enforce_uid_permission(&self.0, caller(), "android.permission.GET_APP_OPS_STATS")?;
        if begin < 0 || end <= begin {
            return Err(Status::illegal_argument("Invalid historical ops request time range"));
        }
        // an empty answer: HistoricalOps(begin, end) without uids, in the result bundle under KEY_HISTORICAL_OPS
        let mut b = rbabi_intent::Bundle::new();
        let mut ho = Parcel::new();
        ho.write_i64(begin);
        ho.write_i64(end);
        ho.write_i32(-1);
        let pv = rbabi_intent::ParcelableValue::from_bytes("android.app.AppOpsManager$HistoricalOps", ho.data().to_vec())
            .map_err(|e| Status::illegal_state(e.to_string()))?;
        b.put_parcelable_value("historical_ops", pv);
        if let Some(binder) = &callback.binder {
            use rbifaces::r#gen::android::os::i_remote_callback::{IRemoteCallback, RemoteCallbackProxy};
            let _ = RemoteCallbackProxy::new(binder.clone()).send_result(&b);
        }
        Ok(())
    }

    fn enforce_manage_appops(&self) -> R<()> {
        enforce_uid_permission(&self.0, caller(), "android.permission.MANAGE_APPOPS")
    }

    fn check_system_uid(&self, what: &str) -> R<()> {
        if caller().uid != 1000 {
            return Err(Status::security(format!("{what} must by called by the system")));
        }
        Ok(())
    }
}

impl IAppOpsService for Ops {
    fn check_operation(&self, code: i32, uid_: i32, package_name: &str) -> R<i32> {
        self.check(code, uid_, package_name, None, false, 0)
    }

    fn check_operation_raw(&self, code: i32, uid_: i32, package_name: &str, attribution_tag: Option<&str>) -> R<i32> {
        self.check(code, uid_, package_name, attribution_tag, true, 0)
    }

    fn check_operation_for_device(&self, code: i32, uid_: i32, package_name: &str, attribution_tag: Option<&str>, virtual_device_id: i32) -> R<i32> {
        self.check(code, uid_, package_name, attribution_tag, false, virtual_device_id)
    }

    fn check_operation_raw_for_device(&self, code: i32, uid_: i32, package_name: &str, attribution_tag: Option<&str>, virtual_device_id: i32) -> R<i32> {
        self.check(code, uid_, package_name, attribution_tag, true, virtual_device_id)
    }

    fn finish_operation(&self, client_id: &SpIBinder, code: i32, uid_: i32, package_name: &str, attribution_tag: Option<&str>) -> R<()> {
        let c = caller();
        verify_incoming(&self.0, c, code, uid_)?;
        let client = self.0.client_id(client_id);
        self.0
            .with_rbperm(|rb| rb.appops.finish_operation(&rb.perms, c, client, code, uid_, conv::opt(package_name), attribution_tag))
            .map_err(appops_status)
    }

    fn finish_operation_for_device(
        &self,
        client_id: &SpIBinder,
        code: i32,
        uid_: i32,
        package_name: &str,
        attribution_tag: Option<&str>,
        virtual_device_id: i32,
    ) -> R<()> {
        if virtual_device_id != 0 {
            return Ok(());
        }
        self.finish_operation(client_id, code, uid_, package_name, attribution_tag)
    }

    fn permission_to_op_code(&self, permission: &str) -> R<i32> {
        if permission.is_empty() {
            return Ok(OP_NONE);
        }
        Ok(self.0.read_rbperm(|rb| rb.appops.table().permission_to_op_code(permission)))
    }

    /// No `AudioRestrictionManager`: the audio restriction is always "allowed", the answer is the plain op check.
    fn check_audio_operation(&self, code: i32, _usage: i32, uid_: i32, package_name: &str) -> R<i32> {
        self.check(code, uid_, package_name, None, false, 0)
    }

    fn should_collect_notes(&self, op_code: i32) -> R<bool> {
        if !self.0.read_rbperm(|rb| rb.appops.table().is_valid_op(op_code)) {
            return Err(Status::illegal_argument(format!("opCode was {op_code} but must be in the range [0, {}]", NUM_OP - 1)));
        }
        Ok(self.0.read_rbperm(|rb| rb.appops.should_collect_notes(&rb.perms, op_code)))
    }

    fn set_camera_audio_restriction(&self, _mode: i32) -> R<()> {
        self.0.read_rbperm(|rb| rb.appops.enforce_manage_app_ops_modes(&rb.perms, caller(), -1)).map_err(appops_status)
    }

    fn set_audio_restriction(&self, code: i32, _usages: &[i32], _mode: i32, _exception_packages: &[String]) -> R<()> {
        self.0.read_rbperm(|rb| rb.appops.enforce_manage_app_ops_modes(&rb.perms, caller(), -1)).map_err(appops_status)?;
        if !self.0.read_rbperm(|rb| rb.appops.table().is_valid_op(code)) {
            return Err(Status::illegal_argument(format!("Bad operation #{code}")));
        }
        Ok(())
    }

    fn check_package(&self, uid_: i32, package_name: &str) -> R<i32> {
        Ok(self.0.read_rbperm(|rb| rb.appops.check_package(&rb.perms, uid_, package_name)))
    }

    fn get_historical_ops(
        &self,
        _uid: i32,
        _package_name: &str,
        _attribution_tag: &str,
        _ops: &[String],
        _history_flags: i32,
        _filter: i32,
        begin_time_millis: i64,
        end_time_millis: i64,
        _flags: i32,
        callback: &rbabi_intent::RemoteCallback,
    ) -> R<()> {
        self.historical(begin_time_millis, end_time_millis, callback)
    }

    fn get_historical_ops_from_disk_raw(
        &self,
        _uid: i32,
        _package_name: &str,
        _attribution_tag: &str,
        _ops: &[String],
        _history_flags: i32,
        _filter: i32,
        begin_time_millis: i64,
        end_time_millis: i64,
        _flags: i32,
        callback: &rbabi_intent::RemoteCallback,
    ) -> R<()> {
        self.historical(begin_time_millis, end_time_millis, callback)
    }

    fn offset_history(&self, _duration: i64) -> R<()> {
        self.enforce_manage_appops()
    }
    fn set_history_parameters(&self, _mode: i32, _base_snapshot_interval: i64, _compression_step: i32) -> R<()> {
        self.enforce_manage_appops()
    }
    fn reset_history_parameters(&self) -> R<()> {
        self.enforce_manage_appops()
    }
    fn reset_package_ops_no_history(&self, _package_name: &str) -> R<()> {
        self.enforce_manage_appops()
    }
    fn clear_history(&self) -> R<()> {
        self.enforce_manage_appops()
    }
    fn reboot_history(&self, _offline_duration_millis: i64) -> R<()> {
        self.enforce_manage_appops()
    }
    fn reload_non_historical_state(&self) -> R<()> {
        self.enforce_manage_appops()
    }
    fn collect_note_op_calls_for_validation(&self, _stack_trace: &str, _op: i32, _package_name: &str, _version: i64) -> R<()> {
        Ok(())
    }

    fn set_uid_mode(&self, code: i32, uid_: i32, mode: i32) -> R<()> {
        let c = caller();
        self.0.with_rbperm(|rb| rb.set_uid_mode(c, code, uid_, mode)).map_err(perm_status)
    }

    fn set_mode(&self, code: i32, uid_: i32, package_name: &str, mode: i32) -> R<()> {
        let c = caller();
        self.0.with_rbperm(|rb| rb.set_mode(c, code, uid_, package_name, mode)).map_err(perm_status)
    }

    fn reset_all_modes(&self, req_user_id: i32, req_package_name: &str) -> R<()> {
        let c = caller();
        self.0.with_rbperm(|rb| rb.reset_all_modes(c, req_user_id, conv::opt(req_package_name))).map_err(perm_status)
    }

    fn set_user_restrictions(&self, restrictions: &rbabi_intent::Bundle, token: &SpIBinder, user_handle: i32) -> R<()> {
        self.check_system_uid("setUserRestrictions")?;
        let on: std::collections::BTreeSet<String> = restrictions
            .keys()
            .into_iter()
            .filter(|k| restrictions.get_bool_or(k, false))
            .collect();
        let client = self.0.client_id(token);
        self.0.with_rbperm(|rb| rb.appops.set_user_restrictions(&rb.perms, &on, client, user_handle));
        Ok(())
    }

    fn remove_user(&self, user_handle: i32) -> R<()> {
        self.check_system_uid("removeUser")?;
        self.0.with_rbperm(|rb| rb.appops.remove_user(user_handle));
        Ok(())
    }

    fn start_watching_active(&self, ops: &[i32], callback: &SpIBinder) -> R<()> {
        let c = caller();
        let all = self.mode_watch_all(c);
        let id = self.0.watcher_register(callback, WatcherKind::Active, "");
        let r = self.0.with_rbperm(|rb| rb.appops.start_watching_active(c, id, ops, all)).map_err(appops_status);
        if r.is_err() {
            self.0.watcher_unregister(callback, WatcherKind::Active, "");
        }
        r
    }

    fn stop_watching_active(&self, callback: &SpIBinder) -> R<()> {
        if let Some(id) = self.0.watcher_unregister(callback, WatcherKind::Active, "") {
            self.0.with_rbperm(|rb| rb.appops.stop_watching_active(id));
        }
        Ok(())
    }

    fn start_watching_started(&self, ops: &[i32], callback: &SpIBinder) -> R<()> {
        let c = caller();
        let all = self.mode_watch_all(c);
        let id = self.0.watcher_register(callback, WatcherKind::Started, "");
        let r = self.0.with_rbperm(|rb| rb.appops.start_watching_started(c, id, ops, all)).map_err(appops_status);
        if r.is_err() {
            self.0.watcher_unregister(callback, WatcherKind::Started, "");
        }
        r
    }

    fn stop_watching_started(&self, callback: &SpIBinder) -> R<()> {
        if let Some(id) = self.0.watcher_unregister(callback, WatcherKind::Started, "") {
            self.0.with_rbperm(|rb| rb.appops.stop_watching_started(id));
        }
        Ok(())
    }

    fn start_watching_noted(&self, ops: &[i32], callback: &SpIBinder) -> R<()> {
        let c = caller();
        let all = self.mode_watch_all(c);
        let id = self.0.watcher_register(callback, WatcherKind::Noted, "");
        let r = self.0.with_rbperm(|rb| rb.appops.start_watching_noted(c, id, ops, all)).map_err(appops_status);
        if r.is_err() {
            self.0.watcher_unregister(callback, WatcherKind::Noted, "");
        }
        r
    }

    fn stop_watching_noted(&self, callback: &SpIBinder) -> R<()> {
        if let Some(id) = self.0.watcher_unregister(callback, WatcherKind::Noted, "") {
            self.0.with_rbperm(|rb| rb.appops.stop_watching_noted(id));
        }
        Ok(())
    }

    fn start_watching_async_noted(&self, package_name: &str, callback: &SpIBinder) -> R<()> {
        let c = caller();
        let id = self.0.watcher_register(callback, WatcherKind::AsyncNoted, package_name);
        self.0.with_rbperm(|rb| rb.appops.start_watching_async_noted(c, id, package_name));
        Ok(())
    }

    fn stop_watching_async_noted(&self, package_name: &str, callback: &SpIBinder) -> R<()> {
        let c = caller();
        if let Some(id) = self.0.watcher_unregister(callback, WatcherKind::AsyncNoted, package_name) {
            self.0.with_rbperm(|rb| rb.appops.stop_watching_async_noted(c, id, package_name));
        }
        Ok(())
    }

    fn is_operation_active(&self, code: i32, uid_: i32, package_name: &str) -> R<bool> {
        let c = caller();
        let all = self.mode_watch_all(c);
        self.0
            .read_rbperm(|rb| rb.appops.is_operation_active(&rb.perms, c, code, uid_, conv::opt(package_name), all))
            .map_err(appops_status)
    }

    fn is_proxying(&self, op: i32, proxy_package_name: &str, proxy_attribution_tag: &str, proxied_uid: i32, proxied_package_name: &str) -> R<bool> {
        let c = caller();
        Ok(self.0.read_rbperm(|rb| {
            rb.appops.is_proxying(&rb.perms, c, op, proxy_package_name, conv::opt(proxy_attribution_tag), proxied_uid, proxied_package_name)
        }))
    }

    fn get_packages_with_non_default_uid_mode(&self, op: i32, mode: i32, user_id: i32) -> R<Vec<String>> {
        self.0.read_rbperm(|rb| rb.appops.get_packages_with_non_default_uid_mode(&rb.perms, op, mode, user_id)).map_err(appops_status)
    }
}
