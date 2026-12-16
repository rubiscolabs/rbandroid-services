//! `AndroidFuture` and `ResultReceiver` over binder, the two ways the app answers an `IRemoteInputConnection`
//! request.
//!
//! * **`AndroidFuture`** (`com.android.internal.infra.AndroidFuture`, `IAndroidFuture`): the sender writes a *not
//!   done* future (`AndroidFuture.writeToParcel`, AndroidFuture.java:513: `boolean done = false`, then a strong
//!   binder of an `IAndroidFuture.Stub`); the receiver completes it by calling `IAndroidFuture.complete(AndroidFuture
//!   resultContainer)` (oneway, code 1) with a *done* future: `boolean done = true`, `boolean failed`, then
//!   `Parcel.writeValue(result)` or `writeThrowable` (:555).
//! * **`ResultReceiver`**: a strong binder of `IResultReceiver` (`oneway void send(int resultCode, in Bundle)`).
//!
//! [`FutureStub`] and [`ResultReceiverStub`] are the binder objects this service hands out; [`complete_future`] /
//! [`send_result`] are what the app does (used by the tests' fake app and by the IImeTracker stub).

use std::sync::Arc;

use rbabi_intent::{Bundle, ParcelableValue, Value};
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Remotable, SpIBinder, FLAG_ONEWAY};
use rbime::{ExtractedText, IcReply, SurroundingText};

use crate::parcelables::*;
use crate::wire::*;

pub const FUTURE_DESCRIPTOR: &str = "com.android.internal.infra.IAndroidFuture";
pub const RESULT_RECEIVER_DESCRIPTOR: &str = "com.android.internal.os.IResultReceiver";
/// `IAndroidFuture.complete` / `IResultReceiver.send`: the only transaction of each.
pub const COMPLETE: u32 = 1;

const VAL_NULL: i32 = -1;
const VAL_STRING: i32 = 0;
const VAL_INTEGER: i32 = 1;
const VAL_PARCELABLE: i32 = 4;
const VAL_BOOLEAN: i32 = 9;
const VAL_CHARSEQUENCE: i32 = 10;

pub const CLASS_EXTRACTED_TEXT: &str = "android.view.inputmethod.ExtractedText";
pub const CLASS_SURROUNDING_TEXT: &str = "android.view.inputmethod.SurroundingText";

/// The value inside a completed `AndroidFuture` (what `IcCall`s answer with).
#[derive(Debug, Clone, PartialEq)]
pub enum FutureValue {
    Null,
    Text(String),
    Int(i32),
    Bool(bool),
    ExtractedText(ExtractedText),
    SurroundingText(SurroundingText),
}

/// What type a request's answer should be, to read the `writeValue` of the right class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Text,
    Int,
    Bool,
    ExtractedText,
    SurroundingText,
    /// `AndroidFuture<Void>` (the value is ignored).
    Any,
}

impl FutureValue {
    /// The answer in the vocabulary of the core.
    pub fn into_reply(self, expect: Expect) -> Result<IcReply, String> {
        Ok(match (expect, self) {
            (Expect::Text, FutureValue::Text(s)) => IcReply::Text(Some(s)),
            (Expect::Text, FutureValue::Null) => IcReply::Text(None),
            (Expect::Int, FutureValue::Int(i)) => IcReply::Int(i),
            (Expect::Bool, FutureValue::Bool(b)) => IcReply::Bool(b),
            (Expect::ExtractedText, FutureValue::ExtractedText(t)) => IcReply::ExtractedText(Some(t)),
            (Expect::ExtractedText, FutureValue::Null) => IcReply::ExtractedText(None),
            (Expect::SurroundingText, FutureValue::SurroundingText(t)) => IcReply::SurroundingText(Some(t)),
            (Expect::SurroundingText, FutureValue::Null) => IcReply::SurroundingText(None),
            (e, v) => return Err(format!("unexpected future value {v:?} for {e:?}")),
        })
    }
}

/// Which answer an [`rbime::IcCall`] gets.
pub fn expect_of(call: &rbime::IcCall) -> Expect {
    use rbime::IcCall::*;
    match call {
        GetTextBeforeCursor { .. } | GetTextAfterCursor { .. } | GetSelectedText { .. } => Expect::Text,
        GetCursorCapsMode { .. } => Expect::Int,
        GetExtractedText { .. } => Expect::ExtractedText,
        GetSurroundingText { .. } => Expect::SurroundingText,
        RequestCursorUpdates { .. } | CommitContent { .. } => Expect::Bool,
        _ => Expect::Any,
    }
}

// ---- the AndroidFuture argument of a request -------------------------------------------------------

/// Writes an `in AndroidFuture` argument that is *not done* and completes through `binder`
/// (`None`: a null object).
pub fn write_pending_future(p: &mut Parcel, binder: Option<&SpIBinder>) {
    match binder {
        None => p.write_i32(0),
        Some(b) => {
            p.write_i32(1); // typed object
            p.write_bool(false); // done
            p.write_strong_binder(Some(b));
        }
    }
}

/// Reads an `in AndroidFuture` argument: the completion binder, or `None` for a null / already completed one.
pub fn read_future_arg(p: &mut Parcel) -> PResult<Option<SpIBinder>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    if p.read_bool()? {
        // done: the value or throwable follows; the caller does not need it
        return Ok(None);
    }
    p.read_strong_binder()
}

fn write_value(p: &mut Parcel, v: &FutureValue) -> PResult<()> {
    match v {
        FutureValue::Null => p.write_i32(VAL_NULL),
        FutureValue::Text(s) => {
            p.write_i32(VAL_STRING);
            p.write_string16(Some(s));
        }
        FutureValue::Int(i) => {
            p.write_i32(VAL_INTEGER);
            p.write_i32(*i);
        }
        FutureValue::Bool(b) => {
            p.write_i32(VAL_BOOLEAN);
            p.write_bool(*b);
        }
        FutureValue::ExtractedText(t) => {
            let mut b = Parcel::new();
            write_extracted_text(&mut b, t);
            let pv = ParcelableValue::from_bytes(CLASS_EXTRACTED_TEXT, b.data().to_vec()).map_err(|e| e.status)?;
            Value::Parcelable(pv).write(p);
        }
        FutureValue::SurroundingText(t) => {
            let mut b = Parcel::new();
            write_surrounding_text(&mut b, t);
            let pv = ParcelableValue::from_bytes(CLASS_SURROUNDING_TEXT, b.data().to_vec()).map_err(|e| e.status)?;
            Value::Parcelable(pv).write(p);
        }
    }
    Ok(())
}

/// `Parcel.readValue` for the five value kinds a request answers with (plus null).
fn read_value(p: &mut Parcel) -> PResult<FutureValue> {
    let tag = p.read_i32()?;
    Ok(match tag {
        VAL_NULL => FutureValue::Null,
        VAL_STRING => match p.read_string16()? {
            Some(s) => FutureValue::Text(s),
            None => FutureValue::Null,
        },
        VAL_CHARSEQUENCE => match read_text(p)? {
            Some(s) => FutureValue::Text(s),
            None => FutureValue::Null,
        },
        VAL_INTEGER => FutureValue::Int(p.read_i32()?),
        VAL_BOOLEAN => FutureValue::Bool(p.read_i32()? != 0),
        VAL_PARCELABLE => {
            // Android 16 `writeValue` length-prefixes parcelables (Parcel.java:2653)
            let len = p.read_i32()?;
            if len < 0 {
                return Err(BAD_VALUE);
            }
            let start = p.data_position();
            let class = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
            let v = match class.as_str() {
                CLASS_EXTRACTED_TEXT => FutureValue::ExtractedText(read_extracted_text(p)?),
                CLASS_SURROUNDING_TEXT => FutureValue::SurroundingText(read_surrounding_text(p)?),
                _ => return Err(BAD_TYPE),
            };
            p.set_data_position(start + len as usize)?;
            v
        }
        _ => return Err(BAD_TYPE),
    })
}

/// Reads the body of `IAndroidFuture.complete(in AndroidFuture)` (after the interface token): the value, or
/// `Err("class: message")` for `completeExceptionally`.
pub fn read_completion(p: &mut Parcel) -> PResult<Result<FutureValue, String>> {
    if p.read_i32()? == 0 {
        return Err(UNEXPECTED_NULL);
    }
    if !p.read_bool()? {
        return Err(BAD_VALUE); // not done: nothing to complete with
    }
    if !p.read_bool()? {
        return Ok(Ok(read_value(p)?));
    }
    // readThrowable (:600)
    if !p.read_bool()? {
        return Ok(Err("unknown failure".to_string()));
    }
    if p.read_bool()? {
        return Ok(Err("framework parcelable throwable".to_string()));
    }
    let class = p.read_string16()?.unwrap_or_default();
    let message = p.read_string16()?.unwrap_or_default();
    Ok(Err(format!("{class}: {message}")))
}

/// What the app does to answer: `IAndroidFuture.complete(done future holding value)` on `future`.
pub fn complete_future(future: &SpIBinder, result: Result<FutureValue, (&str, &str)>) -> PResult<()> {
    let mut p = Parcel::new();
    p.write_interface_token(FUTURE_DESCRIPTOR);
    p.write_i32(1);
    p.write_bool(true); // done
    match result {
        Ok(v) => {
            p.write_bool(false);
            write_value(&mut p, &v)?;
        }
        Err((class, message)) => {
            p.write_bool(true);
            p.write_bool(true); // hasThrowable
            p.write_bool(false); // isFrameworkParcelable
            p.write_string16(Some(class));
            p.write_string16(Some(message));
            p.write_string16(Some(""));
            p.write_bool(false); // no cause
        }
    }
    future.transact(COMPLETE, &p, FLAG_ONEWAY)?;
    Ok(())
}

/// `ResultReceiver.send` from the app side: `IResultReceiver.send(code, bundle)` on `receiver`.
pub fn send_result(receiver: &SpIBinder, code: i32, data: Option<&Bundle>) -> PResult<()> {
    use rbbinder::Parcelable;
    let mut p = Parcel::new();
    p.write_interface_token(RESULT_RECEIVER_DESCRIPTOR);
    p.write_i32(code);
    match data {
        None => p.write_i32(0),
        Some(b) => {
            p.write_i32(1);
            b.write_to_parcel(&mut p);
        }
    }
    receiver.transact(COMPLETE, &p, FLAG_ONEWAY)?;
    Ok(())
}

// ---- the binder objects we hand out ---------------------------------------------------------------

type FutureCb = dyn Fn(Result<FutureValue, String>) + Send + Sync;

/// `IAndroidFuture.Stub`: forwards the completion to `cb` (at most meaningful once; later ones are passed on too,
/// the receiver of the callback ignores answers it no longer waits for).
pub struct FutureStub {
    cb: Arc<FutureCb>,
}

impl FutureStub {
    pub fn new(cb: impl Fn(Result<FutureValue, String>) + Send + Sync + 'static) -> SpIBinder {
        SpIBinder::new_local(FutureStub { cb: Arc::new(cb) })
    }
}

impl Remotable for FutureStub {
    fn descriptor(&self) -> String {
        FUTURE_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != COMPLETE {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(FUTURE_DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        match read_completion(data) {
            Ok(r) => (self.cb)(r),
            Err(_) => (self.cb)(Err("malformed AndroidFuture completion".to_string())),
        }
        OK
    }
}

type ReceiverCb = dyn Fn(i32, Option<Bundle>) + Send + Sync;

/// `IResultReceiver.Stub`.
pub struct ResultReceiverStub {
    cb: Arc<ReceiverCb>,
}

impl ResultReceiverStub {
    pub fn new(cb: impl Fn(i32, Option<Bundle>) + Send + Sync + 'static) -> SpIBinder {
        SpIBinder::new_local(ResultReceiverStub { cb: Arc::new(cb) })
    }
}

impl Remotable for ResultReceiverStub {
    fn descriptor(&self) -> String {
        RESULT_RECEIVER_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> StatusT {
        use rbbinder::Parcelable;
        if code != COMPLETE {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(RESULT_RECEIVER_DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        let r = (|| -> PResult<(i32, Option<Bundle>)> {
            let code = data.read_i32()?;
            let b = if data.read_i32()? != 0 { Some(Bundle::read_from_parcel(data)?) } else { None };
            Ok((code, b))
        })();
        match r {
            Ok((c, b)) => {
                (self.cb)(c, b);
                OK
            }
            Err(e) => e,
        }
    }
}
