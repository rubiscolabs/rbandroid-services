//! Request decoders for `IActivityManager` transactions that the generated stub does not decode.
//!
//! Two reasons, both found by reading `rbifaces/src/gen/android/app/i_activity_manager.rs`:
//!
//! 1. 27 methods are *unsupported* in the generated stub (their `UnsupportedOperationException` is answered without
//!    reading the arguments): `getRunningAppProcesses`, `handleApplicationCrash`, `getContentProvider`,
//!    `publishContentProviders`, `setServiceForeground`, `getMemoryInfo`, ... (see `docs/svc/am.md`).
//! 2. The generated stub turns a `null` binder or parcelable in a parameter the AIDL does not mark `@nullable` into a
//!    `NullPointerException` reply, but the Java backend does not check: real apps pass `null` there on the hot paths
//!    (`resultTo`, `map`, `options` of every plain `sendBroadcast`; the `token` of `bindService` from a Service
//!    context; the `service` binder of `publishService` when `onBind` returns null; the `map` of an unordered
//!    `finishReceiver`; the `receiver` of the sticky-broadcast cache read in `registerReceiverWithFeature`).
//!    The decoders here read these leniently (`None`).
//!
//! Every reader starts **after** the interface token (call `data.enforce_interface(ACTIVITY_MANAGER_DESCRIPTOR)`
//! first) and follows the AIDL parameter order of `IActivityManager.aidl`. Types: `in String` = String16 (null kept),
//! `in X[]` = `writeXArray`, `in Parcelable` = typed object (marker 1/0), `in List<Parcelable>` = `writeTypedList`.

use rbbinder::parcelable::{read_typed_list, read_typed_object};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter};

use crate::crash::CrashInfo;
use crate::holder::ContentProviderHolder;

/// `IActivityManager` transaction codes of the methods handled by hand (the numbers in the generated
/// `i_activity_manager::transactions`; `rbsvc-am` has a test that they agree).
pub mod code {
    pub const REGISTER_RECEIVER: u32 = 21;
    pub const REGISTER_RECEIVER_WITH_FEATURE: u32 = 22;
    pub const BROADCAST_INTENT: u32 = 25;
    pub const BROADCAST_INTENT_WITH_FEATURE: u32 = 26;
    pub const FINISH_RECEIVER: u32 = 28;
    pub const GET_RUNNING_APP_PROCESSES: u32 = 15;
    pub const HANDLE_APPLICATION_CRASH: u32 = 16;
    pub const GET_TASKS: u32 = 32;
    pub const GET_CONTENT_PROVIDER: u32 = 35;
    pub const PUBLISH_CONTENT_PROVIDERS: u32 = 36;
    pub const GET_RUNNING_SERVICE_CONNECTIONS: u32 = 39;
    pub const START_SERVICE: u32 = 40;
    pub const STOP_SERVICE: u32 = 41;
    pub const BIND_SERVICE: u32 = 42;
    pub const BIND_SERVICE_INSTANCE: u32 = 43;
    pub const PUBLISH_SERVICE: u32 = 47;
    pub const GET_RECENT_TASKS: u32 = 68;
    pub const GET_INFO_FOR_INTENT_SENDER: u32 = 73;
    pub const NOTE_WAKEUP_ALARM: u32 = 77;
    pub const SET_SERVICE_FOREGROUND: u32 = 82;
    pub const GET_MEMORY_INFO: u32 = 85;
    pub const GET_PROCESSES_IN_ERROR_STATE: u32 = 86;
    pub const GET_SERVICES: u32 = 93;
    pub const GET_PROCESS_MEMORY_INFO: u32 = 106;
    pub const HANDLE_APPLICATION_WTF: u32 = 108;
    pub const HANDLE_APPLICATION_STRICT_MODE_VIOLATION: u32 = 113;
    pub const GET_CONTENT_PROVIDER_EXTERNAL: u32 = 135;
    pub const GET_MY_MEMORY_STATE: u32 = 138;
    pub const GET_CURRENT_USER: u32 = 140;
    pub const GET_ALL_ROOT_TASK_INFOS: u32 = 171;
    pub const GET_FOCUSED_ROOT_TASK_INFO: u32 = 174;
    pub const NOTE_ALARM_START: u32 = 197;
    pub const NOTE_ALARM_FINISH: u32 = 198;
    pub const GET_HISTORICAL_PROCESS_START_REASONS: u32 = 229;
    pub const GET_HISTORICAL_PROCESS_EXIT_REASONS: u32 = 234;
    pub const SET_ACTIVITY_LOCUS_CONTEXT: u32 = 236;
    pub const QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER: u32 = 247;
}

fn strings(p: &mut Parcel) -> PResult<Vec<String>> {
    Ok(p.read_string_array()?.unwrap_or_default().into_iter().map(|s| s.unwrap_or_default()).collect())
}

fn opt_bundle(p: &mut Parcel) -> PResult<Option<Bundle>> {
    read_typed_object::<Bundle>(p)
}

// ---- broadcasts ----------------------------------------------------------------------------------

/// `broadcastIntent` (25, deprecated) and `broadcastIntentWithFeature` (26).
#[derive(Debug, Clone)]
pub struct BroadcastIntentCall {
    pub caller: Option<SpIBinder>,
    pub calling_feature_id: Option<String>,
    pub intent: Option<Intent>,
    pub resolved_type: Option<String>,
    pub result_to: Option<SpIBinder>,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub map: Option<Bundle>,
    pub required_permissions: Vec<String>,
    pub exclude_permissions: Vec<String>,
    pub exclude_packages: Vec<String>,
    pub app_op: i32,
    pub options: Option<Bundle>,
    pub serialized: bool,
    pub sticky: bool,
    pub user_id: i32,
}

/// `int broadcastIntentWithFeature(in IApplicationThread caller, in String callingFeatureId, in Intent intent,
/// in String resolvedType, in IIntentReceiver resultTo, int resultCode, in String resultData, in Bundle map,
/// in String[] requiredPermissions, in String[] excludePermissions, in String[] excludePackages, int appOp,
/// in Bundle options, boolean serialized, boolean sticky, int userId)`.
pub fn read_broadcast_intent_with_feature(p: &mut Parcel) -> PResult<BroadcastIntentCall> {
    Ok(BroadcastIntentCall {
        caller: p.read_strong_binder()?,
        calling_feature_id: p.read_string16()?,
        intent: read_typed_object(p)?,
        resolved_type: p.read_string16()?,
        result_to: p.read_strong_binder()?,
        result_code: p.read_i32()?,
        result_data: p.read_string16()?,
        map: opt_bundle(p)?,
        required_permissions: strings(p)?,
        exclude_permissions: strings(p)?,
        exclude_packages: strings(p)?,
        app_op: p.read_i32()?,
        options: opt_bundle(p)?,
        serialized: p.read_bool()?,
        sticky: p.read_bool()?,
        user_id: p.read_i32()?,
    })
}

/// `int broadcastIntent(in IApplicationThread caller, in Intent intent, in String resolvedType, in IIntentReceiver
/// resultTo, int resultCode, in String resultData, in Bundle map, in String[] requiredPermissions, int appOp,
/// in Bundle options, boolean serialized, boolean sticky, int userId)`.
pub fn read_broadcast_intent(p: &mut Parcel) -> PResult<BroadcastIntentCall> {
    Ok(BroadcastIntentCall {
        caller: p.read_strong_binder()?,
        calling_feature_id: None,
        intent: read_typed_object(p)?,
        resolved_type: p.read_string16()?,
        result_to: p.read_strong_binder()?,
        result_code: p.read_i32()?,
        result_data: p.read_string16()?,
        map: opt_bundle(p)?,
        required_permissions: strings(p)?,
        exclude_permissions: Vec::new(),
        exclude_packages: Vec::new(),
        app_op: p.read_i32()?,
        options: opt_bundle(p)?,
        serialized: p.read_bool()?,
        sticky: p.read_bool()?,
        user_id: p.read_i32()?,
    })
}

/// `registerReceiver` (21, maxTargetSdk 29) / `registerReceiverWithFeature` (22).
#[derive(Debug, Clone)]
pub struct RegisterReceiverCall {
    pub caller: Option<SpIBinder>,
    pub caller_package: Option<String>,
    pub calling_feature_id: Option<String>,
    pub receiver_id: Option<String>,
    pub receiver: Option<SpIBinder>,
    pub filter: Option<IntentFilter>,
    pub required_permission: Option<String>,
    pub user_id: i32,
    pub flags: i32,
}

/// `Intent registerReceiverWithFeature(in IApplicationThread caller, in String callerPackage, in String
/// callingFeatureId, in String receiverId, in IIntentReceiver receiver, in IntentFilter filter, in String
/// requiredPermission, int userId, int flags)`.
pub fn read_register_receiver_with_feature(p: &mut Parcel) -> PResult<RegisterReceiverCall> {
    Ok(RegisterReceiverCall {
        caller: p.read_strong_binder()?,
        caller_package: p.read_string16()?,
        calling_feature_id: p.read_string16()?,
        receiver_id: p.read_string16()?,
        receiver: p.read_strong_binder()?,
        filter: read_typed_object(p)?,
        required_permission: p.read_string16()?,
        user_id: p.read_i32()?,
        flags: p.read_i32()?,
    })
}

/// `Intent registerReceiver(in IApplicationThread caller, in String callerPackage, in IIntentReceiver receiver,
/// in IntentFilter filter, in String requiredPermission, int userId, int flags)`.
pub fn read_register_receiver(p: &mut Parcel) -> PResult<RegisterReceiverCall> {
    Ok(RegisterReceiverCall {
        caller: p.read_strong_binder()?,
        caller_package: p.read_string16()?,
        calling_feature_id: None,
        receiver_id: None,
        receiver: p.read_strong_binder()?,
        filter: read_typed_object(p)?,
        required_permission: p.read_string16()?,
        user_id: p.read_i32()?,
        flags: p.read_i32()?,
    })
}

/// `oneway void finishReceiver(in IBinder who, int resultCode, in String resultData, in Bundle map, boolean
/// abortBroadcast, int flags)`.
#[derive(Debug, Clone)]
pub struct FinishReceiverCall {
    pub who: Option<SpIBinder>,
    pub result_code: i32,
    pub result_data: Option<String>,
    pub map: Option<Bundle>,
    pub abort_broadcast: bool,
    pub flags: i32,
}

pub fn read_finish_receiver(p: &mut Parcel) -> PResult<FinishReceiverCall> {
    Ok(FinishReceiverCall {
        who: p.read_strong_binder()?,
        result_code: p.read_i32()?,
        result_data: p.read_string16()?,
        map: opt_bundle(p)?,
        abort_broadcast: p.read_bool()?,
        flags: p.read_i32()?,
    })
}

// ---- services --------------------------------------------------------------------------------------

/// `ComponentName startService(in IApplicationThread caller, in Intent service, in String resolvedType, boolean
/// requireForeground, in String callingPackage, in String callingFeatureId, int userId)`.
#[derive(Debug, Clone)]
pub struct StartServiceCall {
    pub caller: Option<SpIBinder>,
    pub service: Option<Intent>,
    pub resolved_type: Option<String>,
    pub require_foreground: bool,
    pub calling_package: Option<String>,
    pub calling_feature_id: Option<String>,
    pub user_id: i32,
}

pub fn read_start_service(p: &mut Parcel) -> PResult<StartServiceCall> {
    Ok(StartServiceCall {
        caller: p.read_strong_binder()?,
        service: read_typed_object(p)?,
        resolved_type: p.read_string16()?,
        require_foreground: p.read_bool()?,
        calling_package: p.read_string16()?,
        calling_feature_id: p.read_string16()?,
        user_id: p.read_i32()?,
    })
}

/// `int stopService(in IApplicationThread caller, in Intent service, in String resolvedType, int userId)`
/// (the shell passes a null `caller`).
pub fn read_stop_service(p: &mut Parcel) -> PResult<(Option<SpIBinder>, Option<Intent>, Option<String>, i32)> {
    Ok((p.read_strong_binder()?, read_typed_object(p)?, p.read_string16()?, p.read_i32()?))
}

/// `bindService` (42) and `bindServiceInstance` (43).
#[derive(Debug, Clone)]
pub struct BindServiceCall {
    pub caller: Option<SpIBinder>,
    pub token: Option<SpIBinder>,
    pub service: Option<Intent>,
    pub resolved_type: Option<String>,
    pub connection: Option<SpIBinder>,
    pub flags: i64,
    pub instance_name: Option<String>,
    pub calling_package: Option<String>,
    pub user_id: i32,
}

/// `int bindService(in IApplicationThread caller, in IBinder token, in Intent service, in String resolvedType,
/// in IServiceConnection connection, long flags, in String callingPackage, int userId)`.
pub fn read_bind_service(p: &mut Parcel) -> PResult<BindServiceCall> {
    Ok(BindServiceCall {
        caller: p.read_strong_binder()?,
        token: p.read_strong_binder()?,
        service: read_typed_object(p)?,
        resolved_type: p.read_string16()?,
        connection: p.read_strong_binder()?,
        flags: p.read_i64()?,
        instance_name: None,
        calling_package: p.read_string16()?,
        user_id: p.read_i32()?,
    })
}

/// `bindServiceInstance(..., long flags, in String instanceName, in String callingPackage, int userId)`.
pub fn read_bind_service_instance(p: &mut Parcel) -> PResult<BindServiceCall> {
    Ok(BindServiceCall {
        caller: p.read_strong_binder()?,
        token: p.read_strong_binder()?,
        service: read_typed_object(p)?,
        resolved_type: p.read_string16()?,
        connection: p.read_strong_binder()?,
        flags: p.read_i64()?,
        instance_name: p.read_string16()?,
        calling_package: p.read_string16()?,
        user_id: p.read_i32()?,
    })
}

/// `void publishService(in IBinder token, in IBinder bindToken, in IBinder service)`: `service` is null when
/// `onBind` returned null.
pub fn read_publish_service(p: &mut Parcel) -> PResult<(Option<SpIBinder>, Option<SpIBinder>, Option<SpIBinder>)> {
    Ok((p.read_strong_binder()?, p.read_strong_binder()?, p.read_strong_binder()?))
}

/// `void setServiceForeground(in ComponentName className, in IBinder token, int id, in Notification notification,
/// int flags, int foregroundServiceType)`.
///
/// `Notification` has no length prefix and is not modelled here, but it sits between `id` and the last two ints,
/// so `flags` and `foregroundServiceType` are the last 8 bytes of the request and the notification is the byte
/// range in between (`notification_bytes`; binders/fds inside it, e.g. `PendingIntent`s, are not in that range:
/// they live in the parcel's object table, so a consumer that needs them must use the request parcel itself).
#[derive(Debug, Clone)]
pub struct SetServiceForegroundCall {
    pub class_name: Option<ComponentName>,
    pub token: Option<SpIBinder>,
    pub id: i32,
    /// The bytes after the typed-object marker, `None` for a null notification.
    pub notification_bytes: Option<Vec<u8>>,
    pub flags: i32,
    pub foreground_service_type: i32,
}

pub fn read_set_service_foreground(p: &mut Parcel) -> PResult<SetServiceForegroundCall> {
    let class_name = read_typed_object::<ComponentName>(p)?;
    let token = p.read_strong_binder()?;
    let id = p.read_i32()?;
    let marker = p.read_i32()?;
    let total = p.data_size();
    let here = p.data_position();
    if total < here + 8 {
        return Err(NOT_ENOUGH_DATA);
    }
    let bytes = p.data();
    let tail = |off: usize| i32::from_le_bytes(bytes[total - off..total - off + 4].try_into().unwrap());
    let flags = tail(8);
    let foreground_service_type = tail(4);
    let notification_bytes = if marker != 0 { Some(bytes[here..total - 8].to_vec()) } else { None };
    p.set_data_position(total)?;
    Ok(SetServiceForegroundCall { class_name, token, id, notification_bytes, flags, foreground_service_type })
}

// ---- content providers -------------------------------------------------------------------------------

/// `ContentProviderHolder getContentProvider(in IApplicationThread caller, in String callingPackage, in String
/// name, int userId, boolean stable)`.
#[derive(Debug, Clone)]
pub struct GetContentProviderCall {
    pub caller: Option<SpIBinder>,
    pub calling_package: Option<String>,
    pub name: Option<String>,
    pub user_id: i32,
    pub stable: bool,
}

pub fn read_get_content_provider(p: &mut Parcel) -> PResult<GetContentProviderCall> {
    Ok(GetContentProviderCall {
        caller: p.read_strong_binder()?,
        calling_package: p.read_string16()?,
        name: p.read_string16()?,
        user_id: p.read_i32()?,
        stable: p.read_bool()?,
    })
}

/// `void publishContentProviders(in IApplicationThread caller, in List<ContentProviderHolder> providers)`.
pub fn read_publish_content_providers(p: &mut Parcel) -> PResult<(Option<SpIBinder>, Vec<ContentProviderHolder>)> {
    let caller = p.read_strong_binder()?;
    let list = read_typed_list::<ContentProviderHolder>(p)?.unwrap_or_default();
    Ok((caller, list))
}

/// `ContentProviderHolder getContentProviderExternal(in String name, int userId, in IBinder token, String tag)`.
pub fn read_get_content_provider_external(p: &mut Parcel) -> PResult<(Option<String>, i32, Option<SpIBinder>, Option<String>)> {
    Ok((p.read_string16()?, p.read_i32()?, p.read_strong_binder()?, p.read_string16()?))
}

/// Writes a `ContentProviderHolder` return value (`null` = marker 0).
pub fn write_holder_reply(reply: &mut Parcel, holder: Option<&ContentProviderHolder>) {
    reply.write_no_exception();
    rbbinder::parcelable::write_typed_object(reply, holder);
}

// ---- crashes -------------------------------------------------------------------------------------------

/// `void handleApplicationCrash(in IBinder app, in ApplicationErrorReport.ParcelableCrashInfo crashInfo)`.
pub fn read_handle_application_crash(p: &mut Parcel) -> PResult<(Option<SpIBinder>, Option<CrashInfo>)> {
    Ok((p.read_strong_binder()?, read_typed_object::<CrashInfo>(p)?))
}

/// `boolean handleApplicationWtf(in IBinder app, in String tag, boolean system, in ParcelableCrashInfo crashInfo,
/// int immediateCallerPid)`.
pub fn read_handle_application_wtf(p: &mut Parcel) -> PResult<(Option<SpIBinder>, Option<String>, bool, Option<CrashInfo>, i32)> {
    Ok((p.read_strong_binder()?, p.read_string16()?, p.read_bool()?, read_typed_object::<CrashInfo>(p)?, p.read_i32()?))
}

/// `handleApplicationStrictModeViolation(in IBinder app, int penaltyMask, in StrictMode.ViolationInfo)`: the
/// `ViolationInfo` body is not parsed (AMS only logs it); returns `(app, penaltyMask)`.
pub fn read_handle_strict_mode_violation(p: &mut Parcel) -> PResult<(Option<SpIBinder>, i32)> {
    Ok((p.read_strong_binder()?, p.read_i32()?))
}

// ---- queries -----------------------------------------------------------------------------------------------

/// `List<ActivityManager.RunningServiceInfo> getServices(int maxNum, int flags)`.
pub fn read_get_services(p: &mut Parcel) -> PResult<(i32, i32)> {
    Ok((p.read_i32()?, p.read_i32()?))
}

/// `Debug.MemoryInfo[] getProcessMemoryInfo(in int[] pids)`.
pub fn read_get_process_memory_info(p: &mut Parcel) -> PResult<Vec<i32>> {
    Ok(p.read_i32_array()?.unwrap_or_default())
}

/// Writes `List<Parcelable>` / `Parcelable[]` return values.
pub fn write_list_reply<T: Parcelable>(reply: &mut Parcel, items: &[T]) {
    reply.write_no_exception();
    rbbinder::parcelable::write_typed_list(reply, Some(items));
}

/// Writes an `out` parcelable after the (void) return: `int32 1` + body.
pub fn write_out_reply<T: Parcelable>(reply: &mut Parcel, v: &T) {
    reply.write_no_exception();
    reply.write_i32(1);
    v.write_to_parcel(reply);
}

/// An empty `ParceledListSlice` return value (`getRecentTasks`, `queryIntentComponentsForIntentSender`, ...).
pub fn write_empty_slice_reply(reply: &mut Parcel) {
    reply.write_no_exception();
    reply.write_i32(1); // typed-object marker of the (non-null) ParceledListSlice
    reply.write_i32(0); // N = 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::parcelable::write_typed_object;

    fn token() -> SpIBinder {
        crate::testutil::dummy_binder()
    }

    fn start() -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(crate::ACTIVITY_MANAGER_DESCRIPTOR);
        p
    }

    fn open(mut p: Parcel) -> Parcel {
        p.rewind();
        assert!(p.enforce_interface(crate::ACTIVITY_MANAGER_DESCRIPTOR));
        p
    }

    #[test]
    fn plain_send_broadcast_with_all_the_nulls() {
        // What ContextImpl.sendBroadcast sends: resultTo null, resultData null, map null, options null.
        let t = token();
        let mut p = start();
        p.write_strong_binder(Some(&t));
        p.write_string16(Some("feat"));
        write_typed_object(&mut p, Some(&Intent::with_action("a.B")));
        p.write_string16(None);
        p.write_strong_binder(None);
        p.write_i32(-1);
        p.write_string16(None);
        p.write_i32(0); // Bundle map == null
        p.write_string_array(None);
        p.write_string_array(None);
        p.write_string_array(None);
        p.write_i32(-1);
        p.write_i32(0); // options null
        p.write_bool(false);
        p.write_bool(false);
        p.write_i32(0);
        let c = read_broadcast_intent_with_feature(&mut open(p)).unwrap();
        assert!(c.caller.is_some() && c.result_to.is_none());
        assert_eq!(c.calling_feature_id.as_deref(), Some("feat"));
        assert_eq!(c.intent.unwrap().action.as_deref(), Some("a.B"));
        assert_eq!(c.result_data, None);
        assert!(c.map.is_none() && c.options.is_none());
        assert!(c.required_permissions.is_empty());
        assert_eq!(c.app_op, -1);
    }

    #[test]
    fn bind_service_from_a_service_context_has_a_null_token() {
        let t = token();
        let mut p = start();
        p.write_strong_binder(Some(&t));
        p.write_strong_binder(None); // token
        write_typed_object(&mut p, Some(&Intent::with_action("svc")));
        p.write_string16(None);
        p.write_strong_binder(Some(&t));
        p.write_i64(0x1_0000_0001);
        p.write_str16("pkg");
        p.write_i32(0);
        let c = read_bind_service(&mut open(p)).unwrap();
        assert!(c.token.is_none() && c.connection.is_some());
        assert_eq!(c.flags, 0x1_0000_0001);
        assert_eq!(c.calling_package.as_deref(), Some("pkg"));
    }

    #[test]
    fn set_service_foreground_tail_trick() {
        let t = token();
        let mut p = start();
        write_typed_object(&mut p, Some(&ComponentName::new("a", "a.S")));
        p.write_strong_binder(Some(&t));
        p.write_i32(7);
        p.write_i32(1); // notification present
        p.write_i32(0xAAAA); // fake notification bytes
        p.write_i32(0xBBBB);
        p.write_i32(2); // flags
        p.write_i32(8); // foregroundServiceType
        let c = read_set_service_foreground(&mut open(p)).unwrap();
        assert_eq!(c.id, 7);
        assert_eq!((c.flags, c.foreground_service_type), (2, 8));
        assert_eq!(c.notification_bytes.unwrap().len(), 8);
        assert_eq!(c.class_name.unwrap().class_name(), "a.S");

        let mut p = start();
        write_typed_object(&mut p, Some(&ComponentName::new("a", "a.S")));
        p.write_strong_binder(Some(&t));
        p.write_i32(0);
        p.write_i32(0); // null notification (stopForeground)
        p.write_i32(1);
        p.write_i32(0);
        let c = read_set_service_foreground(&mut open(p)).unwrap();
        assert!(c.notification_bytes.is_none());
        assert_eq!((c.id, c.flags), (0, 1));
    }

    #[test]
    fn get_and_publish_providers() {
        let t = token();
        let mut p = start();
        p.write_strong_binder(Some(&t));
        p.write_str16("pkg");
        p.write_str16("com.x.provider");
        p.write_i32(0);
        p.write_bool(true);
        let c = read_get_content_provider(&mut open(p)).unwrap();
        assert_eq!(c.name.as_deref(), Some("com.x.provider"));
        assert!(c.stable);

        let info = rbabi_app::ProviderInfo::new(
            rbabi_app::ComponentInfo::default(),
            "com.x.provider",
        );
        let mut h = ContentProviderHolder::new(info);
        h.provider = Some(t.clone());
        let mut p = start();
        p.write_strong_binder(Some(&t));
        rbbinder::parcelable::write_typed_list(&mut p, Some(&[h.clone()]));
        let (caller, list) = read_publish_content_providers(&mut open(p)).unwrap();
        assert!(caller.is_some());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].info.authority.as_deref(), Some("com.x.provider"));
        assert!(list[0].provider.is_some());
    }

    #[test]
    fn replies() {
        let mut r = Parcel::new();
        write_empty_slice_reply(&mut r);
        assert_eq!(r.data_size(), 12);
        let mut r = Parcel::new();
        write_holder_reply(&mut r, None);
        r.rewind();
        rbbinder::Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
    }
}
