//! Small helpers shared by the modules of this crate (everything is built on the public
//! `rbbinder::Parcel` API and the types of the other `rbabi-*` crates).

use rbabi_app::{ParcelExt, util::write_char_sequence};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

pub use rbabi_intent::BinderRef;

/// `Parcel.writeStrongBinder` / `writeStrongInterface` (a null interface is a null binder).
pub fn write_binder(p: &mut Parcel, b: Option<&BinderRef>) {
    p.write_strong_binder(b.map(|b| &b.0));
}

/// `Parcel.readStrongBinder`.
pub fn read_binder(p: &mut Parcel) -> PResult<Option<BinderRef>> {
    Ok(p.read_strong_binder()?.map(BinderRef))
}

/// Same, for a binder that Java's constructor refuses to be null (`requireNonNull`): a null binder
/// is `UNEXPECTED_NULL`.
pub fn read_binder_nn(p: &mut Parcel) -> PResult<BinderRef> {
    read_binder(p)?.ok_or(UNEXPECTED_NULL)
}

/// `Parcel.writeBinderList` (`int32 N` or -1, then N strong binders).
pub fn write_binder_list(p: &mut Parcel, v: &[BinderRef]) {
    p.write_i32(v.len() as i32);
    for b in v {
        write_binder(p, Some(b));
    }
}

/// `Parcel.readBinderList` (a null/negative count is an empty list).
pub fn read_binder_list(p: &mut Parcel) -> PResult<Vec<BinderRef>> {
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(Vec::new());
    }
    let n = rbabi_app::util::check_count(p, n, 24)?;
    let mut v = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        v.push(read_binder_nn(p)?);
    }
    Ok(v)
}

/// `ComponentName.writeToParcel(c, out)`: the static, nullable form (a single int32 -1 for null).
pub fn write_component_nullable(p: &mut Parcel, c: Option<&rbabi_intent::ComponentName>) {
    rbabi_intent::ComponentName::write_nullable(p, c)
}

/// `ComponentName.readFromParcel(in)`.
pub fn read_component_nullable(p: &mut Parcel) -> PResult<Option<rbabi_intent::ComponentName>> {
    rbabi_intent::ComponentName::read_nullable(p)
}

/// `Parcel.writeCharSequence` (`TextUtils.writeToParcel`, plain text only) as a nullable value
/// preceded by an explicit `int32 1/0` presence flag, which is how AIDL writes a `CharSequence`
/// parameter and how `PictureInPictureParams` writes its title.
pub fn write_flagged_char_sequence(p: &mut Parcel, s: Option<&str>) {
    match s {
        None => p.write_i32(0),
        Some(s) => {
            p.write_i32(1);
            write_char_sequence(p, Some(s));
        }
    }
}

/// Reads what [`write_flagged_char_sequence`] wrote.
pub fn read_flagged_char_sequence(p: &mut Parcel) -> PResult<Option<String>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    rbabi_app::util::read_char_sequence(p)
}

/// `Parcel.writeIntArray` (-1 = null).
pub fn write_ints(p: &mut Parcel, v: Option<&[i32]>) {
    p.write_i32_array(v);
}

/// `Parcel.writeStringArray` (String16 elements).
pub fn write_strings(p: &mut Parcel, v: Option<&[String]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for s in v {
                p.write_string16(Some(s));
            }
        }
    }
}

/// `Parcel.createStringArray`.
pub fn read_strings(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = rbabi_app::util::check_count(p, n, 4)?;
    let mut v = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        v.push(p.read_string16()?.unwrap_or_default());
    }
    Ok(Some(v))
}

/// Maps an `AbiError` of rbabi-intent to the bare status a `Parcelable` can return.
pub fn abi(e: rbabi_intent::AbiError) -> StatusT {
    e.status
}

/// Writes a `Parcelable` as `writeTypedObject` does (int32 1 + data, or int32 0).
pub fn typed<T: Parcelable>(p: &mut Parcel, v: Option<&T>) {
    rbbinder::parcelable::write_typed_object(p, v)
}

/// `readTypedObject`.
pub fn read_typed<T: Parcelable>(p: &mut Parcel) -> PResult<Option<T>> {
    rbbinder::parcelable::read_typed_object(p)
}

/// `readTypedObject` of something the Java code wraps in `requireNonNull`.
pub fn read_typed_nn<T: Parcelable>(p: &mut Parcel) -> PResult<T> {
    read_typed(p)?.ok_or(UNEXPECTED_NULL)
}

/// Reads a string list as `createStringArrayList` does (String16 elements, -1 = null).
pub fn read_string_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    Ok(p.read_string16_list()?.map(|v| v.into_iter().map(|s| s.unwrap_or_default()).collect()))
}

/// `writeStringList`.
pub fn write_string_list(p: &mut Parcel, v: Option<&[String]>) {
    let opt: Option<Vec<Option<String>>> = v.map(|v| v.iter().cloned().map(Some).collect());
    p.write_string16_list(opt.as_deref());
}
