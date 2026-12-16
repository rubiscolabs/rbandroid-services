//! The `IActivityManager` methods of the PendingIntent controller, on the wire, installed into `rbsvc-am` as a
//! [`CodeHandler`].
//!
//! The generated stub cannot be used for these: it turns a `null` binder or parcelable of a parameter the AIDL does not mark
//! `@nullable` into a `NullPointerException` reply, and apps pass `null` for the `token` of every `getActivity`/`getBroadcast`,
//! for the `intent` of a plain `PendingIntent.send()`, for `finishedReceiver`, `whitelistToken` and `options`
//! (`docs/svc/am.md`, "Exact changes wanted"). Layouts follow the Java backend of the AIDL compiler.
//!
//! | code | method | request (after the interface token) | reply |
//! |---|---|---|---|
//! | 70 | `getIntentSender` | `int type, String pkg, IBinder token, String who, int code, Intent[] intents, String[] types, int flags, Bundle opts, int user` | binder or null |
//! | 71 | `getIntentSenderWithFeature` | same with `String featureId` after `pkg` | binder or null |
//! | 72 | `cancelIntentSender` | `IIntentSender` | void |
//! | 73 | `getInfoForIntentSender` | `IIntentSender` | `PendingIntentInfo` (typed object) |
//! | 74 | `registerIntentSenderCancelListenerEx` | `IIntentSender, IResultReceiver` | boolean |
//! | 75 | `unregisterIntentSenderCancelListener` | `IIntentSender, IResultReceiver` | void |
//! | 129 | `isIntentSenderTargetedToPackage` | `IIntentSender` | boolean |
//! | 144 | `isIntentSenderAnActivity` | `IIntentSender` | boolean |
//! | 166 | `getIntentForIntentSender` | `IIntentSender` | `Intent` or null |
//! | 180 | `getTagForIntentSender` | `IIntentSender, String prefix` | `String` or null |
//! | 213 | `sendIntentSender` | `IApplicationThread caller, IIntentSender target, IBinder token, int code, Intent intent, String type, IIntentReceiver finished, String perm, Bundle opts` | int |
//! | 247 | `queryIntentComponentsForIntentSender` | `IIntentSender, int matchFlags` | empty `ParceledListSlice` |
//! | 272 | `refreshIntentCreatorToken` | `Intent` | binder or null |

use std::sync::Arc;

use rbabi_intent::{Bundle, Intent};
use rbbinder::parcelable::{read_typed_list, read_typed_object, write_typed_object};
use rbbinder::status::{OK, UNKNOWN_TRANSACTION};
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder, Status, StatusT};
use rbsvc_am::CodeHandler;

use super::pending::*;
use crate::core::pi::PiError;
use crate::core::*;

/// `IActivityManager` transaction codes (`rbifaces` generated table).
pub mod code {
    pub const GET_INTENT_SENDER: u32 = 70;
    pub const GET_INTENT_SENDER_WITH_FEATURE: u32 = 71;
    pub const CANCEL_INTENT_SENDER: u32 = 72;
    pub const GET_INFO_FOR_INTENT_SENDER: u32 = 73;
    pub const REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX: u32 = 74;
    pub const UNREGISTER_INTENT_SENDER_CANCEL_LISTENER: u32 = 75;
    pub const IS_INTENT_SENDER_TARGETED_TO_PACKAGE: u32 = 129;
    pub const IS_INTENT_SENDER_AN_ACTIVITY: u32 = 144;
    pub const GET_INTENT_FOR_INTENT_SENDER: u32 = 166;
    pub const GET_TAG_FOR_INTENT_SENDER: u32 = 180;
    pub const SEND_INTENT_SENDER: u32 = 213;
    pub const QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER: u32 = 247;
    pub const REFRESH_INTENT_CREATOR_TOKEN: u32 = 272;
}

const PI_CODES: &[u32] = &[
    code::GET_INTENT_SENDER,
    code::GET_INTENT_SENDER_WITH_FEATURE,
    code::CANCEL_INTENT_SENDER,
    code::GET_INFO_FOR_INTENT_SENDER,
    code::REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX,
    code::UNREGISTER_INTENT_SENDER_CANCEL_LISTENER,
    code::IS_INTENT_SENDER_TARGETED_TO_PACKAGE,
    code::IS_INTENT_SENDER_AN_ACTIVITY,
    code::GET_INTENT_FOR_INTENT_SENDER,
    code::GET_TAG_FOR_INTENT_SENDER,
    code::SEND_INTENT_SENDER,
    code::QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER,
    code::REFRESH_INTENT_CREATOR_TOKEN,
];

/// `ActivityManager.PendingIntentInfo`.
struct WireInfo(PendingIntentInfo);

impl Parcelable for WireInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.0.creator_package.as_deref());
        p.write_i32(self.0.creator_uid);
        p.write_bool(self.0.immutable);
        p.write_i32(self.0.kind);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(WireInfo(PendingIntentInfo { creator_package: p.read_string16()?, creator_uid: p.read_i32()?, immutable: p.read_bool()?, kind: p.read_i32()? }))
    }
}

/// Writes a Java exception reply for a controller error.
pub fn write_pi_error(reply: &mut Parcel, e: &PiError) {
    let s = match e {
        PiError::Security(m) => Status::security(m.clone()),
        PiError::IllegalArgument(m) => Status::illegal_argument(m.clone()),
        PiError::IllegalState(m) => Status::illegal_state(m.clone()),
        PiError::NullPointer(m) => Status::null_pointer(m.clone()),
    };
    s.write_header(reply);
}

fn enforce_permission(svc: &PendingIntentService, perm: &str, who: CallerId, what: &str) -> Result<(), PiError> {
    if who.uid == ROOT_UID || who.uid == SYSTEM_UID || svc.env().check_permission(perm, who.pid, who.uid) {
        Ok(())
    } else {
        Err(PiError::Security(format!("Permission Denial: {what} from pid={}, uid={} requires {perm}", who.pid, who.uid)))
    }
}

fn read_intents(p: &mut Parcel) -> PResult<Option<Vec<Intent>>> {
    // `in Intent[]`: writeTypedArray: int N (-1 null) then writeTypedObject per element
    match read_typed_list::<Intent>(p)? {
        None => Ok(None),
        Some(v) => Ok(Some(v)),
    }
}

fn read_get_args(p: &mut Parcel, with_feature: bool) -> PResult<GetArgs> {
    let kind = p.read_i32()?;
    let package = p.read_string16()?.unwrap_or_default();
    let feature = if with_feature { p.read_string16()? } else { None };
    let token = p.read_strong_binder()?;
    let result_who = p.read_string16()?;
    let request_code = p.read_i32()?;
    let intents = read_intents(p)?;
    let resolved_types = p.read_string_array()?;
    let flags = p.read_i32()?;
    let options = read_typed_object::<Bundle>(p)?;
    let user_id = p.read_i32()?;
    Ok(GetArgs {
        kind,
        package,
        feature,
        token,
        result_who,
        request_code,
        intents,
        resolved_types,
        flags,
        options,
        user_id,
        intents_have_fds: p.has_file_descriptors(),
        options_have_fds: false,
    })
}

/// The handler installed into `rbsvc-am`.
pub struct PiAmHandler {
    pub svc: PendingIntentService,
}

impl PiAmHandler {
    pub fn new(svc: PendingIntentService) -> Arc<PiAmHandler> {
        Arc::new(PiAmHandler { svc })
    }

    fn run(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> PResult<()> {
        let who = CallerId::binder();
        let svc = &self.svc;
        let fail = |reply: &mut Parcel, e: PiError| {
            write_pi_error(reply, &e);
            Ok(())
        };
        match code {
            code::GET_INTENT_SENDER | code::GET_INTENT_SENDER_WITH_FEATURE => {
                let a = read_get_args(d, code == code::GET_INTENT_SENDER_WITH_FEATURE)?;
                match svc.get_intent_sender(who, a) {
                    Ok(b) => {
                        reply.write_no_exception();
                        reply.write_strong_binder(b.as_ref());
                    }
                    Err(e) => return fail(reply, e),
                }
            }
            code::CANCEL_INTENT_SENDER => {
                let t = d.read_strong_binder()?;
                match t.as_ref().map_or(Ok(()), |t| svc.cancel_intent_sender(who, t)) {
                    Ok(()) => reply.write_no_exception(),
                    Err(e) => return fail(reply, e),
                }
            }
            code::GET_INFO_FOR_INTENT_SENDER => {
                let t = d.read_strong_binder()?;
                let info = match t {
                    Some(t) => svc.info_for(&t),
                    None => PendingIntentInfo { creator_package: None, creator_uid: INVALID_UID, immutable: false, kind: INTENT_SENDER_UNKNOWN },
                };
                reply.write_no_exception();
                write_typed_object(reply, Some(&WireInfo(info)));
            }
            code::REGISTER_INTENT_SENDER_CANCEL_LISTENER_EX => {
                let t = d.read_strong_binder()?;
                let r = d.read_strong_binder()?;
                let ok = match (t, r) {
                    (Some(t), Some(r)) => svc.register_cancel_listener(&t, &r),
                    _ => true,
                };
                reply.write_no_exception();
                reply.write_bool(ok);
            }
            code::UNREGISTER_INTENT_SENDER_CANCEL_LISTENER => {
                let t = d.read_strong_binder()?;
                let r = d.read_strong_binder()?;
                if let (Some(t), Some(r)) = (t, r) {
                    svc.unregister_cancel_listener(&t, &r);
                }
                reply.write_no_exception();
            }
            code::IS_INTENT_SENDER_TARGETED_TO_PACKAGE | code::IS_INTENT_SENDER_AN_ACTIVITY => {
                let t = d.read_strong_binder()?;
                let v = t.is_some_and(|t| if code == code::IS_INTENT_SENDER_AN_ACTIVITY { svc.is_activity(&t) } else { svc.is_targeted_to_package(&t) });
                reply.write_no_exception();
                reply.write_bool(v);
            }
            code::GET_INTENT_FOR_INTENT_SENDER => {
                let t = d.read_strong_binder()?;
                if let Err(e) = enforce_permission(svc, PERM_GET_INTENT_SENDER_INTENT, who, "getIntentForIntentSender()") {
                    return fail(reply, e);
                }
                let i = t.and_then(|t| svc.intent_for(&t));
                reply.write_no_exception();
                write_typed_object(reply, i.as_ref());
            }
            code::GET_TAG_FOR_INTENT_SENDER => {
                let t = d.read_strong_binder()?;
                let prefix = d.read_string16()?;
                let tag = t.and_then(|t| svc.tag_for(&t, prefix.as_deref()));
                reply.write_no_exception();
                reply.write_string16(tag.as_deref());
            }
            code::SEND_INTENT_SENDER => {
                let caller_thread = d.read_strong_binder()?;
                let target = d.read_strong_binder()?;
                let allowlist_token = d.read_strong_binder()?;
                let code_ = d.read_i32()?;
                let intent = read_typed_object::<Intent>(d)?;
                let resolved_type = d.read_string16()?;
                let finished_receiver = d.read_strong_binder()?;
                let required_permission = d.read_string16()?;
                let options = read_typed_object::<Bundle>(d)?;
                let args = SendArgs { caller_thread, code: code_, intent, resolved_type, allowlist_token, finished_receiver, required_permission, options, ..Default::default() };
                let Some(target) = target else {
                    return fail(reply, PiError::NullPointer("target".into()));
                };
                match svc.send_intent_sender(who, &target, args) {
                    Ok(r) => {
                        reply.write_no_exception();
                        reply.write_i32(r);
                    }
                    Err(e) => return fail(reply, e),
                }
            }
            code::QUERY_INTENT_COMPONENTS_FOR_INTENT_SENDER => {
                let _t = d.read_strong_binder()?;
                let _flags = d.read_i32()?;
                if let Err(e) = enforce_permission(svc, PERM_GET_INTENT_SENDER_INTENT, who, "queryIntentComponentsForIntentSender()") {
                    return fail(reply, e);
                }
                // Package resolution belongs to the package manager adapter: an empty list (`docs/svc/pi.md`)
                rbabi_am::calls::write_empty_slice_reply(reply);
            }
            code::REFRESH_INTENT_CREATOR_TOKEN => {
                let i = read_typed_object::<Intent>(d)?;
                if let Err(e) = enforce_permission(svc, PERM_INTERACT_ACROSS_USERS_FULL, who, "refreshIntentCreatorToken()") {
                    return fail(reply, e);
                }
                let tok = i.and_then(|i| svc.refresh_creator_token(&i));
                reply.write_no_exception();
                reply.write_strong_binder(tok.as_ref());
            }
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl CodeHandler for PiAmHandler {
    fn codes(&self) -> &[u32] {
        PI_CODES
    }

    fn transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        match self.run(code, data, reply) {
            Ok(()) => OK,
            Err(s) => s,
        }
    }

    fn package_force_stopped(&self, package: &str, user_id: i32) {
        self.svc.package_force_stopped(package, user_id);
    }
}

/// `SpIBinder` convenience for tests and adapters: the binder of `IIntentSender`.
pub fn is_intent_sender(b: &SpIBinder) -> bool {
    b.interface_descriptor().is_ok_and(|d| d == INTENT_SENDER_DESCRIPTOR)
}
