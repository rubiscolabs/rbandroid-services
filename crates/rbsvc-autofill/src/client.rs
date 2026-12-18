//! `IAutoFillManagerClient` (the `AutofillManager` of the app): the calls the service makes, all `oneway`.
//!
//! Codes are the declaration order of `IAutoFillManagerClient.aidl` (`setState` 1 ... `notifyFillDialogTriggerIds` 21).

use rbabi_intent::{ComponentName, Intent};
use rbautofill::model::*;
use rbbinder::{Parcel, Parcelable, SpIBinder, FIRST_CALL_TRANSACTION, FLAG_ONEWAY};

use crate::assist::*;

pub const DESCRIPTOR: &str = "android.view.autofill.IAutoFillManagerClient";

pub mod code {
    use super::FIRST_CALL_TRANSACTION as F;
    pub const SET_STATE: u32 = F;
    pub const AUTOFILL: u32 = F + 1;
    pub const AUTHENTICATE: u32 = F + 5;
    pub const SET_TRACKED_VIEWS: u32 = F + 6;
    pub const REQUEST_HIDE_FILL_UI: u32 = F + 8;
    pub const NOTIFY_NO_FILL_UI: u32 = F + 10;
    pub const SET_SAVE_UI_STATE: u32 = F + 15;
    pub const SET_SESSION_FINISHED: u32 = F + 16;
    pub const NOTIFY_DISABLE_AUTOFILL: u32 = F + 18;
}

pub struct ClientProxy(pub SpIBinder);

fn typed_ids(p: &mut Parcel, ids: &[AutofillId]) {
    p.write_i32(ids.len() as i32);
    for i in ids {
        p.write_i32(1);
        write_autofill_id(p, i);
    }
}

impl ClientProxy {
    fn send(&self, code: u32, p: &Parcel) -> Result<(), i32> {
        self.0.transact(code, p, FLAG_ONEWAY).map(|_| ())
    }
    fn parcel() -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(DESCRIPTOR);
        p
    }

    pub fn set_state(&self, flags: i32) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(flags);
        self.send(code::SET_STATE, &p)
    }

    pub fn autofill(&self, session: i32, ids: &[AutofillId], values: &[Value], hide_highlight: bool) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        typed_ids(&mut p, ids);
        p.write_i32(values.len() as i32);
        for v in values {
            p.write_i32(1);
            write_value(&mut p, v);
        }
        p.write_bool(hide_highlight);
        self.send(code::AUTOFILL, &p)
    }

    pub fn authenticate(&self, session: i32, auth_id: i32, sender: &SpIBinder, fill_in: &Intent, inline: bool) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        p.write_i32(auth_id);
        p.write_i32(1); // IntentSender: typed
        p.write_strong_binder(Some(sender));
        p.write_i32(1); // Intent: typed
        fill_in.write_to_parcel(&mut p);
        p.write_bool(inline);
        self.send(code::AUTHENTICATE, &p)
    }

    pub fn set_tracked_views(&self, session: i32, savable: Option<&[AutofillId]>, on_all_invisible: bool, on_finish: bool, fillable: Option<&[AutofillId]>, trigger: Option<&AutofillId>) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        match savable {
            None => p.write_i32(-1),
            Some(v) => typed_ids(&mut p, v),
        }
        p.write_bool(on_all_invisible);
        p.write_bool(on_finish);
        match fillable {
            None => p.write_i32(-1),
            Some(v) => typed_ids(&mut p, v),
        }
        write_autofill_id_typed(&mut p, trigger);
        p.write_bool(false); // shouldGrabViewFingerprints
        self.send(code::SET_TRACKED_VIEWS, &p)
    }

    pub fn request_hide_fill_ui(&self, session: i32, id: &AutofillId) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        write_autofill_id_typed(&mut p, Some(id));
        self.send(code::REQUEST_HIDE_FILL_UI, &p)
    }

    pub fn notify_no_fill_ui(&self, session: i32, id: &AutofillId, finished_state: i32) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        write_autofill_id_typed(&mut p, Some(id));
        p.write_i32(finished_state);
        self.send(code::NOTIFY_NO_FILL_UI, &p)
    }

    pub fn set_save_ui_state(&self, session: i32, shown: bool) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(session);
        p.write_bool(shown);
        self.send(code::SET_SAVE_UI_STATE, &p)
    }

    pub fn set_session_finished(&self, state: i32, ids: &[AutofillId]) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(state);
        typed_ids(&mut p, ids);
        self.send(code::SET_SESSION_FINISHED, &p)
    }

    pub fn notify_disable_autofill(&self, duration_ms: i64, component: Option<&(String, String)>) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i64(duration_ms);
        match component {
            None => p.write_i32(0),
            Some((a, b)) => {
                p.write_i32(1);
                ComponentName::new(a, b).write_to_parcel(&mut p);
            }
        }
        self.send(code::NOTIFY_DISABLE_AUTOFILL, &p)
    }
}
