//! A `Remotable` that answers some transaction codes itself and hands every other one to a
//! generated stub.
//!
//! Why: the generated stubs refuse a method whose AIDL types have no mapping in
//! `rbifaces/map.cfg` (`finishDrawing`, `grantInputChannel`, `setOnBackInvokedCallbackInfo`,
//! `getOverlaySupport`, ...) and treat every `in` parcelable as non-null (but the real
//! `ViewRootImpl` sends `null` attrs in `relayout`). For those codes this wrapper runs a
//! handler that parses/writes the parcel directly with rbabi-window / rbbinder, after enforcing
//! the interface token exactly as the generated stub does.

use std::collections::HashMap;
use std::sync::Arc;

use rbbinder::status::OK;
use rbbinder::{Parcel, Remotable, Status, StatusT, FIRST_CALL_TRANSACTION, FLAG_ONEWAY};

/// `handler(data, reply, oneway)`: `data` is positioned after the interface token. Returns the
/// transport status (`OK` after writing a reply or an exception header).
pub type Handler = Box<dyn Fn(&mut Parcel, &mut Parcel, bool) -> StatusT + Send + Sync>;

pub struct Intercept {
    descriptor: &'static str,
    inner: Arc<dyn Remotable>,
    handlers: HashMap<u32, Handler>,
}

impl Intercept {
    pub fn new(descriptor: &'static str, inner: Arc<dyn Remotable>) -> Self {
        Intercept { descriptor, inner, handlers: HashMap::new() }
    }

    pub fn on(mut self, code: u32, h: Handler) -> Self {
        self.handlers.insert(code, h);
        self
    }

    /// The codes this wrapper answers itself (documentation and tests).
    pub fn codes(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.handlers.keys().copied().collect();
        v.sort_unstable();
        v
    }
}

impl Remotable for Intercept {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let Some(h) = self.handlers.get(&code) else {
            return self.inner.on_transact(code, data, reply, flags);
        };
        let oneway = flags & FLAG_ONEWAY != 0;
        if (FIRST_CALL_TRANSACTION..=rbbinder::binder::LAST_CALL_TRANSACTION).contains(&code) && !data.enforce_interface(self.descriptor) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        h(data, reply, oneway)
    }
}

// ---- ready-made handlers for "answer without reading the arguments" ---------------------------

/// `void` method: an empty reply (nothing for a oneway call).
pub fn ack() -> Handler {
    Box::new(|_d, reply, oneway| {
        if !oneway {
            Status::write_ok(reply);
        }
        OK
    })
}

/// `boolean` method.
pub fn reply_bool(v: bool) -> Handler {
    Box::new(move |_d, reply, oneway| {
        if !oneway {
            Status::write_ok(reply);
            reply.write_bool(v);
        }
        OK
    })
}

/// A `@nullable` parcelable / binder return, answered with null (`writeTypedObject(null)`).
pub fn reply_null_typed() -> Handler {
    Box::new(|_d, reply, oneway| {
        if !oneway {
            Status::write_ok(reply);
            reply.write_i32(0);
        }
        OK
    })
}

/// A permission-gated method the caller does not hold.
pub fn deny(msg: &'static str) -> Handler {
    Box::new(move |_d, reply, oneway| {
        if !oneway {
            Status::security(msg).write_header(reply);
        }
        OK
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::binder::FnService;

    fn noop(_: u32, _: &mut Parcel, reply: &mut Parcel, _: u32) -> i32 {
        reply.write_i32(77);
        OK
    }

    fn inner() -> Arc<dyn Remotable> {
        Arc::new(FnService { descriptor: "x.IFoo".to_string(), f: noop as fn(u32, &mut Parcel, &mut Parcel, u32) -> i32 })
    }

    fn request(code_token: &str) -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token(code_token);
        p.rewind();
        p
    }

    #[test]
    fn intercepted_codes_are_answered_and_others_delegated() {
        let i = Intercept::new("x.IFoo", inner()).on(3, reply_bool(true)).on(4, ack()).on(5, deny("nope")).on(6, reply_null_typed());
        assert_eq!(i.codes(), vec![3, 4, 5, 6]);
        let mut d = request("x.IFoo");
        let mut r = Parcel::new();
        assert_eq!(i.on_transact(3, &mut d, &mut r, 0), OK);
        r.rewind();
        Status::read_header(&mut r).unwrap();
        assert!(r.read_bool().unwrap());
        // delegated
        let mut d = request("x.IFoo");
        let mut r = Parcel::new();
        i.on_transact(1, &mut d, &mut r, 0);
        r.rewind();
        assert_eq!(r.read_i32().unwrap(), 77);
        // denied
        let mut d = request("x.IFoo");
        let mut r = Parcel::new();
        i.on_transact(5, &mut d, &mut r, 0);
        r.rewind();
        assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(rbbinder::status::EX_SECURITY));
        // oneway writes nothing
        let mut d = request("x.IFoo");
        let mut r = Parcel::new();
        i.on_transact(4, &mut d, &mut r, FLAG_ONEWAY);
        assert_eq!(r.data_size(), 0);
        // wrong token is a SecurityException
        let mut d = request("y.IBar");
        let mut r = Parcel::new();
        i.on_transact(3, &mut d, &mut r, 0);
        r.rewind();
        assert_eq!(Status::read_header(&mut r).unwrap_err().exception_code(), Some(rbbinder::status::EX_SECURITY));
    }
}
