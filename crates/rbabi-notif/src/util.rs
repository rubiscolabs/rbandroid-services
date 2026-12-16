//! Parcel idioms of `android.os.Parcel` used by every module of this crate
//! (frameworks/base/core/java/android/os/Parcel.java, Android 16 QPR2).

use rbbinder::status::*;
use rbbinder::{PResult, Parcel};

pub use rbabi_intent::{AbiError, AbiResult};
pub use rbabi_intent::{read_string8, write_string8};

use std::cell::RefCell;

thread_local! {
    static WRITE_ERROR: RefCell<Option<AbiError>> = const { RefCell::new(None) };
}

/// Writing a value that holds a file descriptor can fail (`dup`); `Parcelable::write_to_parcel` cannot
/// say so, so the error is parked here. The adapter calls this after writing a parcel it built.
pub fn take_write_error() -> Option<AbiError> {
    WRITE_ERROR.with(|e| e.borrow_mut().take())
}

pub(crate) fn note_write_error(e: AbiError) {
    WRITE_ERROR.with(|w| *w.borrow_mut() = Some(e));
}

/// `Parcel.readBoolean`: `readInt() != 0` (Parcel.java:5290).
pub fn read_bool(p: &mut Parcel) -> PResult<bool> {
    Ok(p.read_i32()? != 0)
}
/// `Parcel.writeBoolean`: int 1 / 0.
pub fn write_bool(p: &mut Parcel, v: bool) {
    p.write_i32(v as i32)
}
/// `Parcel.writeByte` writes an int; `readByte` is `(byte) readInt()`.
pub fn read_byte_flag(p: &mut Parcel) -> PResult<i32> {
    Ok(p.read_i32()? as i8 as i32)
}
pub fn write_byte_flag(p: &mut Parcel, v: bool) {
    p.write_i32(v as i32)
}

/// Guards a count read from a hostile parcel.
pub fn check_count(p: &Parcel, n: i32, min_elem: usize) -> PResult<usize> {
    if n < 0 {
        return Err(BAD_VALUE);
    }
    let n = n as usize;
    if n.checked_mul(min_elem).is_none_or(|b| b > p.data_avail()) {
        return Err(NOT_ENOUGH_DATA);
    }
    Ok(n)
}

pub(crate) fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// A nullable String16 field (`writeString` / `readString`).
pub fn read_str(p: &mut Parcel) -> PResult<Option<String>> {
    p.read_string16()
}
pub fn write_str(p: &mut Parcel, s: Option<&str>) {
    p.write_string16(s)
}

/// `Parcel.writeStringList` / `createStringArrayList`: int N (-1 null) then N String16.
pub fn write_string_list(p: &mut Parcel, v: Option<&[String]>) {
    rbabi_intent::util::write_string_list(p, v)
}
pub fn read_string_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    rbabi_intent::util::read_string_list(p)
}

/// `Parcel.writeLongArray` / `createLongArray`: int N (-1 null) then N longs.
pub fn write_long_array(p: &mut Parcel, v: Option<&[i64]>) {
    p.write_i64_array(v)
}
pub fn read_long_array(p: &mut Parcel) -> PResult<Option<Vec<i64>>> {
    p.read_i64_array()
}

/// `Parcel.writeIntArray` / `createIntArray`.
pub fn write_int_array(p: &mut Parcel, v: Option<&[i32]>) {
    p.write_i32_array(v)
}
pub fn read_int_array(p: &mut Parcel) -> PResult<Option<Vec<i32>>> {
    p.read_i32_array()
}

/// `Parcel.writeString8Array`-free helpers are not needed; this is `writeStringArray` / `readStringArray`
/// (String16 elements, each nullable).
pub fn write_string_array(p: &mut Parcel, v: Option<&[Option<String>]>) {
    p.write_string_array(v)
}
pub fn read_string_array(p: &mut Parcel) -> PResult<Option<Vec<Option<String>>>> {
    p.read_string_array()
}

/// Turns an `AbiResult` into the bare status `Parcelable::read_from_parcel` must return, remembering
/// the message (see `rbabi_intent::last_error`).
pub(crate) fn to_status(e: AbiError) -> StatusT {
    let st = e.status;
    LAST.with(|l| *l.borrow_mut() = Some(e));
    st
}

thread_local! {
    static LAST: RefCell<Option<AbiError>> = const { RefCell::new(None) };
}

/// The last error a `Parcelable::read_from_parcel` of this crate turned into a bare status.
pub fn last_error() -> Option<AbiError> {
    LAST.with(|l| l.borrow().clone())
}

pub(crate) fn status_to_abi(st: StatusT) -> AbiError {
    match last_error() {
        Some(e) if e.status == st => e,
        _ => AbiError::from(st),
    }
}

/// `Parcel.writeParcelableCreator` + data helper: a class-name-prefixed nullable parcelable
/// (`Parcel.writeParcelable`): `writeString(null)` for null, else the class name then the data.
pub fn write_parcelable_header(p: &mut Parcel, class_name: Option<&str>) {
    p.write_string16(class_name)
}

/// Implements `rbbinder::Parcelable` for a type that has inherent `read(&mut Parcel) -> AbiResult<Self>`
/// and `write(&self, &mut Parcel) -> AbiResult<()>`.
#[macro_export]
macro_rules! impl_parcelable {
    ($t:ty) => {
        impl ::rbbinder::Parcelable for $t {
            fn write_to_parcel(&self, p: &mut ::rbbinder::Parcel) {
                if let Err(e) = self.write(p) {
                    $crate::util::note_write_error_pub(e);
                }
            }
            fn read_from_parcel(p: &mut ::rbbinder::Parcel) -> ::rbbinder::PResult<Self> {
                Self::read(p).map_err($crate::util::to_status_pub)
            }
        }
    };
}

#[doc(hidden)]
pub fn note_write_error_pub(e: AbiError) {
    note_write_error(e)
}
#[doc(hidden)]
pub fn to_status_pub(e: AbiError) -> StatusT {
    to_status(e)
}
