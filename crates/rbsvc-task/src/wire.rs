//! Helpers for the transactions this crate decodes by hand (the generated stubs either cannot carry their
//! types or reject a `null` that the Java peer legitimately sends: `resultTo`, `options`, `profilerInfo`,
//! `Intent data`... all non-`@nullable` in the AIDL files but null in practice, which the generated code answers
//! with a `NullPointerException`).

use rbabi_app::{Configuration, ProfilerInfo};
use rbabi_intent::{Bundle, Intent};
use rbbinder::parcelable::read_typed_object;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder, Status, StatusT};
use rbbinder::status::*;
use std::result::Result;

/// Reads arguments with Java's null semantics.
pub struct Args<'a>(pub &'a mut Parcel);

impl<'a> Args<'a> {
    pub fn binder(&mut self) -> PResult<Option<SpIBinder>> {
        self.0.read_strong_binder()
    }
    /// A `String` (null and absent both give `None`).
    pub fn string(&mut self) -> PResult<Option<String>> {
        self.0.read_string16()
    }
    /// A `String` where `""` and null are the same (calling packages, resolved types).
    pub fn string_or_empty(&mut self) -> PResult<String> {
        Ok(self.0.read_string16()?.unwrap_or_default())
    }
    pub fn int(&mut self) -> PResult<i32> {
        self.0.read_i32()
    }
    pub fn boolean(&mut self) -> PResult<bool> {
        self.0.read_bool()
    }
    pub fn typed<T: Parcelable>(&mut self) -> PResult<Option<T>> {
        read_typed_object::<T>(self.0)
    }
    pub fn intent(&mut self) -> PResult<Option<Intent>> {
        self.typed::<Intent>()
    }
    pub fn bundle(&mut self) -> PResult<Option<Bundle>> {
        self.typed::<Bundle>()
    }
    pub fn profiler_info(&mut self) -> PResult<Option<ProfilerInfo>> {
        self.typed::<ProfilerInfo>()
    }
    pub fn configuration(&mut self) -> PResult<Option<Configuration>> {
        self.typed::<Configuration>()
    }
    /// `Intent[]` (`writeTypedArray`): count (-1 null), then typed objects.
    pub fn intent_array(&mut self) -> PResult<Vec<Intent>> {
        let n = self.0.read_i32()?;
        if n <= 0 {
            return Ok(Vec::new());
        }
        let n = rbabi_app::util::check_count(self.0, n, 4)?;
        let mut v = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            v.push(self.typed::<Intent>()?.ok_or(UNEXPECTED_NULL)?);
        }
        Ok(v)
    }
    /// `String[]`.
    pub fn string_array(&mut self) -> PResult<Vec<String>> {
        Ok(self.0.read_string_array()?.unwrap_or_default().into_iter().map(|s| s.unwrap_or_default()).collect())
    }
}

/// `Some("")` is how a `String` argument that was null reads: treat empty as absent.
pub fn nonempty(s: &str) -> Option<&str> {
    if s.is_empty() { None } else { Some(s) }
}

/// Writes the reply of a call that returned `r`: the exception header on error, else the no-exception
/// header and the value. A `oneway` call writes nothing.
pub fn reply_with<T>(r: Result<T, Status>, reply: &mut Parcel, oneway: bool, write: impl FnOnce(&mut Parcel, T)) -> StatusT {
    match r {
        Err(e) => rbaidl::rt::stub_err(e, reply, oneway),
        Ok(v) => {
            if !oneway {
                Status::write_ok(reply);
                write(reply, v);
            }
            OK
        }
    }
}

/// A bad parcel (a short read, a malformed parcelable): the transaction fails with that status.
pub fn bad_args(e: StatusT) -> StatusT {
    e
}
