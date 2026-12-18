//! `IAutoFillService` (the app's `AutofillService`, called by us) and the callbacks it answers on.
//!
//! `IAutoFillService` (all `oneway`): `onConnectedStateChanged` 1, `onFillRequest` 2, `onFillCredentialRequest` 3, `onSaveRequest` 4,
//! `onSavedPasswordCountRequest` 5, `onConvertCredentialRequest` 6, `onSessionDestroyed` 7. `IFillCallback` (oneway): `onCancellable` 1,
//! `onSuccess` 2, `onFailure` 3. `ISaveCallback`: `onSuccess` 1, `onFailure` 2.

use std::sync::Arc;

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, Remotable, SpIBinder, FIRST_CALL_TRANSACTION as F, FLAG_ONEWAY};
use rbsvc_ime::wire::read_text;

pub const DESCRIPTOR: &str = "android.service.autofill.IAutoFillService";
pub const FILL_CALLBACK: &str = "android.service.autofill.IFillCallback";
pub const SAVE_CALLBACK: &str = "android.service.autofill.ISaveCallback";
pub const SERVICE_ACTION: &str = "android.service.autofill.AutofillService";

pub struct ServiceProxy(pub SpIBinder);

impl ServiceProxy {
    fn parcel() -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(DESCRIPTOR);
        p
    }
    pub fn on_connected_state_changed(&self, connected: bool) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_bool(connected);
        self.0.transact(F, &p, FLAG_ONEWAY).map(|_| ())
    }
    /// `request` is the body of a `FillRequest` (`fill::write_fill_request`).
    pub fn on_fill_request(&self, request: &Parcel, callback: &SpIBinder) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(1);
        p.append_from(request, 0, request.data_size())?;
        p.write_strong_binder(Some(callback));
        self.0.transact(F + 1, &p, FLAG_ONEWAY).map(|_| ())
    }
    pub fn on_save_request(&self, request: &Parcel, callback: &SpIBinder) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(1);
        p.append_from(request, 0, request.data_size())?;
        p.write_strong_binder(Some(callback));
        self.0.transact(F + 3, &p, FLAG_ONEWAY).map(|_| ())
    }
    pub fn on_session_destroyed(&self) -> Result<(), i32> {
        let mut p = Self::parcel();
        p.write_i32(0); // FillEventHistory: null
        self.0.transact(F + 6, &p, FLAG_ONEWAY).map(|_| ())
    }
}

/// What a fill callback reports.
pub enum FillAnswer {
    /// `onSuccess(response)`: the parcel positioned after the typed marker (`None`: a null response).
    Success(Option<Parcel>),
    Failure(String),
}

/// `IFillCallback.Stub`: hands the answer (still a parcel: parsing needs the session's handle store) to `on_answer`.
pub struct FillCallbackStub {
    on_answer: Arc<dyn Fn(FillAnswer) + Send + Sync>,
}

impl FillCallbackStub {
    pub fn new(f: impl Fn(FillAnswer) + Send + Sync + 'static) -> SpIBinder {
        SpIBinder::new_local(FillCallbackStub { on_answer: Arc::new(f) })
    }
}

impl Remotable for FillCallbackStub {
    fn descriptor(&self) -> String {
        FILL_CALLBACK.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(FILL_CALLBACK) {
            return PERMISSION_DENIED;
        }
        match code {
            c if c == F => {} // onCancellable
            c if c == F + 1 => {
                // onSuccess(in FillResponse): typed object
                match data.read_i32() {
                    Ok(0) => (self.on_answer)(FillAnswer::Success(None)),
                    Ok(_) => {
                        let rest = data.data_size() - data.data_position();
                        let mut body = Parcel::new();
                        if body.append_from(data, data.data_position(), rest).is_ok() {
                            body.rewind();
                            (self.on_answer)(FillAnswer::Success(Some(body)));
                        } else {
                            (self.on_answer)(FillAnswer::Failure("unreadable response".into()));
                        }
                    }
                    Err(e) => return e,
                }
            }
            c if c == F + 2 => {
                let _request = data.read_i32();
                let msg = if data.read_i32().unwrap_or(0) != 0 { read_text(data).ok().flatten() } else { None };
                (self.on_answer)(FillAnswer::Failure(msg.unwrap_or_default()));
            }
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

/// What a save callback reports.
pub enum SaveAnswer {
    Success,
    Failure(String),
}

/// `ISaveCallback.Stub` (not oneway: the service waits for the reply).
pub struct SaveCallbackStub {
    on_answer: Arc<dyn Fn(SaveAnswer) + Send + Sync>,
}

impl SaveCallbackStub {
    pub fn new(f: impl Fn(SaveAnswer) + Send + Sync + 'static) -> SpIBinder {
        SpIBinder::new_local(SaveCallbackStub { on_answer: Arc::new(f) })
    }
}

impl Remotable for SaveCallbackStub {
    fn descriptor(&self) -> String {
        SAVE_CALLBACK.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        if !data.enforce_interface(SAVE_CALLBACK) {
            return PERMISSION_DENIED;
        }
        match code {
            c if c == F => (self.on_answer)(SaveAnswer::Success),
            c if c == F + 1 => {
                let msg = if data.read_i32().unwrap_or(0) != 0 { read_text(data).ok().flatten() } else { None };
                (self.on_answer)(SaveAnswer::Failure(msg.unwrap_or_default()));
            }
            _ => return UNKNOWN_TRANSACTION,
        }
        if flags & FLAG_ONEWAY == 0 {
            reply.write_no_exception();
        }
        OK
    }
}
