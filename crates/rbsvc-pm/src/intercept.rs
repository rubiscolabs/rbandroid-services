//! A `Remotable` that answers some transaction codes itself and hands every other one to a generated stub.
//!
//! Why: the generated stubs refuse a method whose AIDL types have no mapping in `rbifaces/map.cfg` (`PackageInfo`,
//! `ResolveInfo`, `ParceledListSlice`, `PackageInstaller.SessionParams`, ...: they answer
//! `UnsupportedOperationException` without reading the arguments) and cannot return `null` for a parcelable or a
//! `String` (Java's `PackageManagerService` returns `null` for "not found" and the framework relies on it). For those
//! codes this wrapper runs a hand written handler over `rbabi-pm` / `rbabi-intent`, after enforcing the interface token
//! exactly as the generated stub does.
//!
//! Handlers return `Result<R, Status>` with `R: Reply`; the wrapper writes the reply header (or the exception) and the
//! value. Arguments are read through [`Args`], which turns a malformed parcel into a `BadParcelableException`-style reply.

use std::collections::HashMap;
use std::sync::Arc;

use rbbinder::status::{EX_BAD_PARCELABLE, OK, status_name};
use rbbinder::{FIRST_CALL_TRANSACTION, FLAG_ONEWAY, Parcel, Parcelable, Remotable, SpIBinder, Status, StatusT};

use rbabi_intent::{ComponentName, Intent};

/// `handler(data, reply, oneway)`: `data` is positioned after the interface token. Returns the transport status.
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

    pub fn on(&mut self, code: u32, h: Handler) -> &mut Self {
        self.handlers.insert(code, h);
        self
    }

    /// Registers `f` for `code`: its `Ok` value is written after the "no exception" header, its `Err` as the exception.
    pub fn handle<R: Reply>(&mut self, code: u32, f: impl Fn(&mut Parcel) -> Result<R, Status> + Send + Sync + 'static) -> &mut Self {
        self.on(
            code,
            Box::new(move |d, reply, oneway| match f(d) {
                Ok(r) => {
                    if !oneway {
                        Status::write_ok(reply);
                        r.write(reply);
                    }
                    OK
                }
                Err(Status::Transport(t)) => t,
                Err(st) => {
                    if !oneway {
                        st.write_header(reply);
                    }
                    OK
                }
            }),
        )
    }

    /// The codes this wrapper answers itself.
    pub fn codes(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.handlers.keys().copied().collect();
        v.sort_unstable();
        v
    }

    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::new_local(self)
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

// ---- replies ---------------------------------------------------------------------------------------------------

/// What follows the "no exception" header of a reply.
pub trait Reply {
    fn write(&self, p: &mut Parcel);
}

impl Reply for () {
    fn write(&self, _: &mut Parcel) {}
}
impl Reply for bool {
    fn write(&self, p: &mut Parcel) {
        p.write_bool(*self)
    }
}
impl Reply for i32 {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(*self)
    }
}
impl Reply for i64 {
    fn write(&self, p: &mut Parcel) {
        p.write_i64(*self)
    }
}
/// A `String` result (`None` = null = -1).
impl Reply for Option<String> {
    fn write(&self, p: &mut Parcel) {
        p.write_string16(self.as_deref())
    }
}
impl Reply for String {
    fn write(&self, p: &mut Parcel) {
        p.write_str16(self)
    }
}
/// A `String[]` / `List<String>` result (`None` = null).
pub struct Strings(pub Option<Vec<String>>);
impl Reply for Strings {
    fn write(&self, p: &mut Parcel) {
        match &self.0 {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for s in v {
                    p.write_string16(Some(s));
                }
            }
        }
    }
}
/// A `String[]` whose elements may be null.
pub struct NullableStrings(pub Vec<Option<String>>);
impl Reply for NullableStrings {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.0.len() as i32);
        for s in &self.0 {
            p.write_string16(s.as_deref());
        }
    }
}
pub struct Ints(pub Option<Vec<i32>>);
impl Reply for Ints {
    fn write(&self, p: &mut Parcel) {
        p.write_i32_array(self.0.as_deref())
    }
}
/// A parcelable result written with `writeTypedObject` (null = 0).
pub struct Typed<T: Parcelable>(pub Option<T>);
impl<T: Parcelable> Reply for Typed<T> {
    fn write(&self, p: &mut Parcel) {
        rbbinder::parcelable::write_typed_object(p, self.0.as_ref())
    }
}
/// A `ParceledListSlice<T>` result.
pub struct Slice<T: Parcelable + Clone + Send + Sync + 'static> {
    pub class: &'static str,
    pub items: Vec<T>,
}
impl<T: Parcelable + Clone + Send + Sync + 'static> Reply for Slice<T> {
    fn write(&self, p: &mut Parcel) {
        rbabi_pm::slice::write_slice(p, self.class, &self.items)
    }
}
/// A `ParceledListSlice` of strings (`StringParceledListSlice`).
pub struct StringSlice(pub Vec<String>);
impl Reply for StringSlice {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(1);
        rbabi_intent::StringParceledListSlice::new(self.0.clone()).write_to_parcel(p);
    }
}
/// A `Map<String, String>` result.
pub struct StringMap(pub Vec<(String, String)>);
impl Reply for StringMap {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.0.len() as i32);
        for (k, v) in &self.0 {
            p.write_str16(k);
            p.write_str16(v);
        }
    }
}
/// A binder result.
impl Reply for Option<SpIBinder> {
    fn write(&self, p: &mut Parcel) {
        p.write_strong_binder(self.as_ref())
    }
}
/// Several replies one after the other (a result followed by `out` parameters).
impl<A: Reply, B: Reply> Reply for (A, B) {
    fn write(&self, p: &mut Parcel) {
        self.0.write(p);
        self.1.write(p);
    }
}
/// An `out List<T>` of typed parcelables (`writeTypedList`).
pub struct TypedList<T: Parcelable>(pub Vec<T>);
impl<T: Parcelable> Reply for TypedList<T> {
    fn write(&self, p: &mut Parcel) {
        rbbinder::parcelable::write_typed_list(p, Some(&self.0))
    }
}

// ---- arguments -------------------------------------------------------------------------------------------------------

fn bad(e: StatusT) -> Status {
    Status::Exception { code: EX_BAD_PARCELABLE, message: format!("malformed request ({})", status_name(e)) }
}

/// Reading the arguments of a request (AIDL Java conventions; a null `String` that is not `@nullable` reads as empty
/// like `rbaidl`'s `lenient` policy).
pub trait Args {
    fn a_str(&mut self) -> Result<String, Status>;
    fn a_nstr(&mut self) -> Result<Option<String>, Status>;
    fn a_i32(&mut self) -> Result<i32, Status>;
    fn a_i64(&mut self) -> Result<i64, Status>;
    fn a_bool(&mut self) -> Result<bool, Status>;
    fn a_strs(&mut self) -> Result<Vec<String>, Status>;
    fn a_ints(&mut self) -> Result<Vec<i32>, Status>;
    fn a_binder(&mut self) -> Result<Option<SpIBinder>, Status>;
    /// `in ComponentName` (a typed object).
    fn a_comp(&mut self) -> Result<ComponentName, Status>;
    /// `in Intent` (a typed object).
    fn a_intent(&mut self) -> Result<Intent, Status>;
    /// `in T` for any parcelable (a typed object that must not be null).
    fn a_parcelable<T: Parcelable>(&mut self) -> Result<T, Status>;
    fn a_nparcelable<T: Parcelable>(&mut self) -> Result<Option<T>, Status>;
}

impl Args for Parcel {
    fn a_str(&mut self) -> Result<String, Status> {
        Ok(self.read_string16().map_err(bad)?.unwrap_or_default())
    }
    fn a_nstr(&mut self) -> Result<Option<String>, Status> {
        self.read_string16().map_err(bad)
    }
    fn a_i32(&mut self) -> Result<i32, Status> {
        self.read_i32().map_err(bad)
    }
    fn a_i64(&mut self) -> Result<i64, Status> {
        self.read_i64().map_err(bad)
    }
    fn a_bool(&mut self) -> Result<bool, Status> {
        self.read_bool().map_err(bad)
    }
    fn a_strs(&mut self) -> Result<Vec<String>, Status> {
        Ok(self.read_string_array().map_err(bad)?.unwrap_or_default().into_iter().map(Option::unwrap_or_default).collect())
    }
    fn a_ints(&mut self) -> Result<Vec<i32>, Status> {
        Ok(self.read_i32_array().map_err(bad)?.unwrap_or_default())
    }
    fn a_binder(&mut self) -> Result<Option<SpIBinder>, Status> {
        self.read_strong_binder().map_err(bad)
    }
    fn a_comp(&mut self) -> Result<ComponentName, Status> {
        self.a_nparcelable::<ComponentName>()?.ok_or_else(|| Status::null_pointer("ComponentName is null"))
    }
    fn a_intent(&mut self) -> Result<Intent, Status> {
        self.a_nparcelable::<Intent>()?.ok_or_else(|| Status::null_pointer("Intent is null"))
    }
    fn a_parcelable<T: Parcelable>(&mut self) -> Result<T, Status> {
        self.a_nparcelable::<T>()?.ok_or_else(|| Status::null_pointer("parcelable is null"))
    }
    fn a_nparcelable<T: Parcelable>(&mut self) -> Result<Option<T>, Status> {
        if self.read_i32().map_err(bad)? == 0 {
            return Ok(None);
        }
        T::read_from_parcel(self).map(Some).map_err(bad)
    }
}

/// `null` for an empty string (Java passes `null` for "none" where the AIDL says plain `String`).
pub fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}
