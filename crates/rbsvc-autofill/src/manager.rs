//! `android.view.autofill.IAutoFillManager`: the `autofill` service the apps' `AutofillManager` talks to.
//!
//! The whole interface is `oneway`: there is no reply parcel, results go to the `IResultReceiver` the call carries
//! (`send(resultCode, Bundle?)`). Codes are the declaration order of the AIDL (`addClient` 1 ... `autofillRemoteApp` 30).
//! Security (`AutofillManagerService.AutoFillManagerServiceStub`): the caller's uid must own the package it names
//! (`enforceValidCallingPackage`), only the system may act for another user; a refused call is dropped (nothing can be thrown
//! from a `oneway`) and its receiver is answered with the "no session" / "disabled" value.

use std::sync::Arc;

use rbabi_intent::{Bundle, ComponentName};
use rbautofill::core::StartArgs;
use rbautofill::model::*;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{calling_uid, Parcel, Parcelable, Remotable, SpIBinder, FIRST_CALL_TRANSACTION as F, FLAG_ONEWAY};

use crate::assist::*;
use crate::svc::AutofillSvc;

pub const DESCRIPTOR: &str = "android.view.autofill.IAutoFillManager";
pub const SERVICE_NAME: &str = "autofill";
const RESULT_RECEIVER: &str = "com.android.internal.os.IResultReceiver";
/// `SyncResultReceiver.EXTRA_RESULT`.
const EXTRA_RESULT: &str = "EXTRA";

pub mod code {
    use super::F;
    pub const ADD_CLIENT: u32 = F;
    pub const REMOVE_CLIENT: u32 = F + 1;
    pub const START_SESSION: u32 = F + 2;
    pub const GET_FILL_EVENT_HISTORY: u32 = F + 3;
    pub const RESTORE_SESSION: u32 = F + 4;
    pub const UPDATE_SESSION: u32 = F + 5;
    pub const SET_AUTOFILL_FAILURE: u32 = F + 6;
    pub const SET_VIEW_AUTOFILLED: u32 = F + 7;
    pub const FINISH_SESSION: u32 = F + 8;
    pub const CANCEL_SESSION: u32 = F + 9;
    pub const SET_AUTHENTICATION_RESULT: u32 = F + 10;
    pub const SET_HAS_CALLBACK: u32 = F + 11;
    pub const DISABLE_OWNED_AUTOFILL_SERVICES: u32 = F + 12;
    pub const IS_SERVICE_SUPPORTED: u32 = F + 13;
    pub const IS_SERVICE_ENABLED: u32 = F + 14;
    pub const ON_PENDING_SAVE_UI: u32 = F + 15;
    pub const GET_USER_DATA: u32 = F + 16;
    pub const GET_USER_DATA_ID: u32 = F + 17;
    pub const SET_USER_DATA: u32 = F + 18;
    pub const IS_FIELD_CLASSIFICATION_ENABLED: u32 = F + 19;
    pub const GET_AUTOFILL_SERVICE_COMPONENT_NAME: u32 = F + 20;
    pub const GET_AVAILABLE_FIELD_CLASSIFICATION_ALGORITHMS: u32 = F + 21;
    pub const GET_DEFAULT_FIELD_CLASSIFICATION_ALGORITHM: u32 = F + 22;
    pub const SET_AUGMENTED_AUTOFILL_WHITELIST: u32 = F + 23;
    pub const NOTIFY_NOT_EXPIRING_RESPONSE_DURING_AUTH: u32 = F + 24;
    pub const NOTIFY_VIEW_ENTERED_IGNORED_DURING_AUTH_COUNT: u32 = F + 25;
    pub const SET_AUTOFILL_IDS_ATTEMPTED_FOR_REFILL: u32 = F + 26;
    pub const NOTIFY_IME_ANIMATION_START: u32 = F + 27;
    pub const NOTIFY_IME_ANIMATION_END: u32 = F + 28;
    pub const AUTOFILL_REMOTE_APP: u32 = F + 29;
}

/// `IResultReceiver.send(code, bundle)`.
pub fn send_result(receiver: &SpIBinder, code: i32, data: Option<&Bundle>) {
    let mut p = Parcel::new();
    p.write_interface_token(RESULT_RECEIVER);
    p.write_i32(code);
    match data {
        None => p.write_i32(0),
        Some(b) => {
            p.write_i32(1);
            b.write_to_parcel(&mut p);
        }
    }
    let _ = receiver.transact(F, &p, FLAG_ONEWAY);
}

fn user_of(u: i32) -> i32 {
    if u < 0 { 0 } else { u }
}

pub struct ManagerBinder {
    pub svc: Arc<AutofillSvc>,
}

impl AutofillSvc {
    /// The `autofill` binder service.
    pub fn binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::new_local(ManagerBinder { svc: self.clone() })
    }
}

fn read_component_typed(p: &mut Parcel) -> PResult<Option<(String, String)>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    let c = ComponentName::read_from_parcel(p)?;
    Ok(Some((c.package_name().to_string(), c.class_name().to_string())))
}

fn read_rect_typed(p: &mut Parcel) -> PResult<Rect> {
    if p.read_i32()? == 0 {
        return Ok(Rect::default());
    }
    let r = rbabi_base::Rect::read_from_parcel(p)?;
    Ok(Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

fn read_ids_typed(p: &mut Parcel) -> PResult<Vec<AutofillId>> {
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(Vec::new());
    }
    if n as usize > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::new();
    for _ in 0..n {
        if let Some(i) = read_autofill_id_typed(p)? {
            v.push(i);
        }
    }
    Ok(v)
}

use rbbinder::PResult;

impl ManagerBinder {
    fn handle(&self, code: u32, d: &mut Parcel) -> PResult<()> {
        let uid = calling_uid() as i32;
        let svc = &self.svc;
        match code {
            code::ADD_CLIENT => {
                let client = d.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                let component = read_component_typed(d)?;
                let user = user_of(d.read_i32()?);
                let result = d.read_strong_binder()?;
                let _credman = d.read_bool()?;
                let allowed = component.as_ref().map(|c| svc.hooks().pkg.package_uid(&c.0) == Some(uid) || uid == 0 || uid == 1000 || uid == 2000).unwrap_or(false);
                let flags = if allowed { svc.add_client(&client, component, user, uid) } else { 0 };
                if let Some(r) = result {
                    send_result(&r, flags, None);
                }
            }
            code::REMOVE_CLIENT => {
                if let Some(c) = d.read_strong_binder()? {
                    svc.remove_client(&c);
                }
            }
            code::START_SESSION => {
                let token = d.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                let callback = d.read_strong_binder()?;
                let id = read_autofill_id_typed(d)?.ok_or(UNEXPECTED_NULL)?;
                let bounds = read_rect_typed(d)?;
                let value = read_value_typed(d)?;
                let user = user_of(d.read_i32()?);
                let has_callback = d.read_bool()?;
                let flags = d.read_i32()?;
                let component = read_component_typed(d)?;
                let compat = d.read_bool()?;
                let result = d.read_strong_binder()?;
                // the client binder is the `appCallback`: `AutofillManager.mServiceClient.asBinder()`
                let session = match callback.clone() {
                    Some(client) => svc.start_session(
                        &client,
                        token,
                        None,
                        StartArgs { client: 0, activity_token: Handle(0), app_callback: None, id, bounds, value, user, uid, has_callback, flags, component, compat_mode: compat },
                    ),
                    None => NO_SESSION,
                };
                if let Some(r) = result {
                    send_result(&r, session, None);
                }
            }
            code::GET_FILL_EVENT_HISTORY | code::GET_USER_DATA | code::GET_USER_DATA_ID | code::GET_AVAILABLE_FIELD_CLASSIFICATION_ALGORITHMS | code::GET_DEFAULT_FIELD_CLASSIFICATION_ALGORITHM => {
                if let Some(r) = d.read_strong_binder()? {
                    send_result(&r, 0, None);
                }
            }
            code::RESTORE_SESSION => {
                let _session = d.read_i32()?;
                let _token = d.read_strong_binder()?;
                let _cb = d.read_strong_binder()?;
                if let Some(r) = d.read_strong_binder()? {
                    send_result(&r, 0, None); // not restored: the client starts a new session
                }
            }
            code::UPDATE_SESSION => {
                let session = d.read_i32()?;
                let id = read_autofill_id_typed(d)?.ok_or(UNEXPECTED_NULL)?;
                let bounds = read_rect_typed(d)?;
                let value = read_value_typed(d)?;
                let action = d.read_i32()?;
                let flags = d.read_i32()?;
                let _user = d.read_i32()?;
                svc.update_session(session, id, bounds, value, action, flags, uid);
            }
            code::SET_AUTOFILL_FAILURE => {
                let session = d.read_i32()?;
                let ids = read_ids_typed(d)?;
                svc.with_core(|c, _| c.set_autofill_failure(session, &ids));
            }
            code::SET_VIEW_AUTOFILLED => {
                let session = d.read_i32()?;
                if let Some(id) = read_autofill_id_typed(d)? {
                    svc.with_core(|c, _| c.set_view_autofilled(session, id));
                }
            }
            code::FINISH_SESSION => {
                let session = d.read_i32()?;
                let _user = d.read_i32()?;
                let reason = d.read_i32()?;
                if svc.owns(session, uid) {
                    svc.finish_session(session, reason);
                }
            }
            code::CANCEL_SESSION => {
                let session = d.read_i32()?;
                if svc.owns(session, uid) {
                    svc.cancel_session(session);
                }
            }
            code::SET_AUTHENTICATION_RESULT => {
                let data = if d.read_i32()? != 0 { Bundle::read_nullable(d).map_err(|_| BAD_VALUE)? } else { None };
                let session = d.read_i32()?;
                let auth_id = d.read_i32()?;
                if svc.owns(session, uid) {
                    svc.set_authentication_result(data, session, auth_id);
                }
            }
            code::SET_HAS_CALLBACK => {
                let session = d.read_i32()?;
                let _user = d.read_i32()?;
                let has = d.read_bool()?;
                if svc.owns(session, uid) {
                    svc.with_core(|c, _| c.set_has_callback(session, has));
                }
            }
            code::DISABLE_OWNED_AUTOFILL_SERVICES => {
                let _user = d.read_i32()?;
                if let Some(rbautofill::ProviderChoice::Android { package, .. }) = svc.provider() {
                    if svc.hooks().pkg.package_uid(&package) == Some(uid) {
                        let _ = svc.set_service(None);
                    }
                }
            }
            code::IS_SERVICE_SUPPORTED => {
                let _user = d.read_i32()?;
                if let Some(r) = d.read_strong_binder()? {
                    send_result(&r, 1, None);
                }
            }
            code::IS_SERVICE_ENABLED => {
                let _user = d.read_i32()?;
                let package = d.read_string16()?;
                if let Some(r) = d.read_strong_binder()? {
                    let on = match (svc.provider(), package) {
                        (Some(rbautofill::ProviderChoice::Android { package: p, .. }), Some(q)) => p == q,
                        (Some(rbautofill::ProviderChoice::Rubisco), Some(q)) => q == "com.rubisco.autofill",
                        _ => false,
                    };
                    send_result(&r, on as i32, None);
                }
            }
            code::ON_PENDING_SAVE_UI => {}
            code::SET_USER_DATA => {}
            code::IS_FIELD_CLASSIFICATION_ENABLED => {
                if let Some(r) = d.read_strong_binder()? {
                    send_result(&r, 0, None);
                }
            }
            code::GET_AUTOFILL_SERVICE_COMPONENT_NAME => {
                if let Some(r) = d.read_strong_binder()? {
                    let comp = match svc.provider() {
                        Some(rbautofill::ProviderChoice::Android { package, class }) => Some(ComponentName::new(package, class)),
                        Some(rbautofill::ProviderChoice::Rubisco) => Some(ComponentName::new("com.rubisco.autofill", "com.rubisco.autofill.Provider")),
                        None => None,
                    };
                    match comp {
                        Some(c) => {
                            let mut b = Bundle::new();
                            let _ = b.put_parcelable(EXTRA_RESULT, &c);
                            send_result(&r, 0, Some(&b));
                        }
                        None => send_result(&r, 0, None),
                    }
                }
            }
            code::SET_AUGMENTED_AUTOFILL_WHITELIST => {
                // (List<String>, List<ComponentName>, IResultReceiver): the augmented autofill service is not offered
                let n = d.read_i32()?;
                for _ in 0..n.max(0) {
                    d.read_string16()?;
                }
                let m = d.read_i32()?;
                for _ in 0..m.max(0) {
                    d.read_i32()?;
                    ComponentName::read_from_parcel(d)?;
                }
                if let Some(r) = d.read_strong_binder()? {
                    send_result(&r, -1, None); // RESULT_CODE_NOT_SERVICE
                }
            }
            code::NOTIFY_NOT_EXPIRING_RESPONSE_DURING_AUTH
            | code::NOTIFY_VIEW_ENTERED_IGNORED_DURING_AUTH_COUNT
            | code::SET_AUTOFILL_IDS_ATTEMPTED_FOR_REFILL
            | code::NOTIFY_IME_ANIMATION_START
            | code::NOTIFY_IME_ANIMATION_END
            | code::AUTOFILL_REMOTE_APP => {}
            _ => return Err(UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

impl AutofillSvc {
    /// Is `session` the caller's own? (`Session.mUid`; the system may touch any.)
    pub fn owns(&self, session: i32, uid: i32) -> bool {
        uid == 0 || uid == 1000 || self.with_core(|c, _| c.session_uid(session)) == Some(uid)
    }
}

impl Remotable for ManagerBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        match self.handle(code, data) {
            Ok(()) => OK,
            Err(UNKNOWN_TRANSACTION) => UNKNOWN_TRANSACTION,
            Err(_) => OK, // a malformed oneway call is dropped
        }
    }
}
