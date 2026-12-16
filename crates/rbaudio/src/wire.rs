//! The AIDL wire conventions used by the hand-written HAL types (NDK/C++/Java backends are identical).
//!
//! * A **structured parcelable**: `int32 size` (counted from the size word itself), then the fields in order.
//!   A reader that gets to `size` before all of its fields were read leaves the remaining ones at their
//!   defaults (an older writer); it skips what it does not know (a newer writer). See [`read_parcelable`].
//! * A **parcelable-typed field, array element or argument** is preceded by an `int32` non-null marker
//!   (`1`; a null `@nullable` one is just `0`): `AParcel_writeParcelable`, `Parcel::writeTypedObject`.
//! * A **union** is `int32 tag` followed by the value of that field (no size word), itself written like a field of
//!   its type. The union as a whole is a parcelable-typed value, so it also gets the marker where it is used.
//! * **Enums** are their backing type; `byte` is an `int32` on the wire, `boolean` too.
//! * **Arrays / lists**: `int32 length` (`-1` = null) then the elements; `byte[]` is raw bytes padded to 4.
//! * **Strings** (also `@utf8InCpp`): String16 (`int32` length in UTF-16 units, units, NUL, padding).
//!
//! Types implement [`Aidl`]: `write` writes the value *without* the non-null marker (for a structured
//! parcelable that includes the size word); [`write_obj`]/[`read_obj`] add/consume the marker.

use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel};

pub trait Aidl: Sized {
    fn write(&self, p: &mut Parcel);
    fn read(p: &mut Parcel) -> PResult<Self>;
}

/// Writes a structured parcelable body: size word, then `f` writes the fields.
pub fn write_parcelable(p: &mut Parcel, f: impl FnOnce(&mut Parcel)) {
    let start = p.begin_parcelable();
    f(p);
    p.end_parcelable(start);
}

/// Reads a structured parcelable body. `f` gets the parcel and a `more` predicate: `true` while the parcelable's
/// size says that there are still fields to read at the current position. Leftover bytes are skipped.
pub fn read_parcelable<T>(p: &mut Parcel, f: impl FnOnce(&mut Parcel, &dyn Fn(&Parcel) -> bool) -> PResult<T>) -> PResult<T> {
    let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
    let more = move |p: &Parcel| p.data_position() < end;
    let v = f(p, &more)?;
    if p.data_position() > end {
        return Err(BAD_VALUE);
    }
    p.skip_to(end)?;
    Ok(v)
}

/// A non-null parcelable-typed value: marker 1, then the value.
pub fn write_obj<T: Aidl>(p: &mut Parcel, v: &T) {
    p.write_i32(1);
    v.write(p);
}

pub fn read_obj<T: Aidl>(p: &mut Parcel) -> PResult<T> {
    if p.read_i32()? == 0 {
        return Err(UNEXPECTED_NULL);
    }
    T::read(p)
}

/// `@nullable` parcelable-typed value.
pub fn write_opt<T: Aidl>(p: &mut Parcel, v: &Option<T>) {
    match v {
        None => p.write_i32(0),
        Some(v) => write_obj(p, v),
    }
}

pub fn read_opt<T: Aidl>(p: &mut Parcel) -> PResult<Option<T>> {
    if p.read_i32()? == 0 { Ok(None) } else { T::read(p).map(Some) }
}

/// `T[]` of parcelables (non-null array, non-null elements).
pub fn write_vec<T: Aidl>(p: &mut Parcel, v: &[T]) {
    p.write_i32(v.len() as i32);
    for e in v {
        write_obj(p, e);
    }
}

pub fn read_vec<T: Aidl>(p: &mut Parcel) -> PResult<Vec<T>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(Vec::new());
    }
    if n as usize > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| read_obj::<T>(p)).collect()
}

/// `String[]` / `@utf8InCpp String[]`.
pub fn write_strs(p: &mut Parcel, v: &[String]) {
    p.write_i32(v.len() as i32);
    for s in v {
        p.write_str16(s);
    }
}

pub fn read_strs(p: &mut Parcel) -> PResult<Vec<String>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(Vec::new());
    }
    if n as usize > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| p.read_str16()).collect()
}

/// `int[]`.
pub fn write_ints(p: &mut Parcel, v: &[i32]) {
    p.write_i32_array(Some(v));
}

pub fn read_ints(p: &mut Parcel) -> PResult<Vec<i32>> {
    Ok(p.read_i32_array()?.unwrap_or_default())
}

/// `float[]`.
pub fn write_floats(p: &mut Parcel, v: &[f32]) {
    p.write_i32(v.len() as i32);
    for x in v {
        p.write_f32(*x);
    }
}

pub fn read_floats(p: &mut Parcel) -> PResult<Vec<f32>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(Vec::new());
    }
    if n as usize > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| p.read_f32()).collect()
}

/// `byte[]`.
pub fn write_bytes(p: &mut Parcel, v: &[u8]) {
    p.write_byte_array(Some(v));
}

pub fn read_bytes(p: &mut Parcel) -> PResult<Vec<u8>> {
    Ok(p.read_byte_array()?.unwrap_or_default())
}

impl Aidl for i32 {
    fn write(&self, p: &mut Parcel) {
        p.write_i32(*self)
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        p.read_i32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Default)]
    struct S {
        a: i32,
        b: String,
    }
    impl Aidl for S {
        fn write(&self, p: &mut Parcel) {
            write_parcelable(p, |p| {
                p.write_i32(self.a);
                p.write_str16(&self.b);
            })
        }
        fn read(p: &mut Parcel) -> PResult<Self> {
            read_parcelable(p, |p, more| {
                let mut s = S::default();
                if more(p) {
                    s.a = p.read_i32()?;
                }
                if more(p) {
                    s.b = p.read_str16()?;
                }
                Ok(s)
            })
        }
    }

    #[test]
    fn structured_parcelable_is_size_prefixed_and_forward_compatible() {
        let mut p = Parcel::new();
        write_obj(&mut p, &S { a: 7, b: "x".into() });
        // marker, size (4 + 4 + (4 + 4)), a, "x"
        assert_eq!(&p.data()[..8], &[1, 0, 0, 0, 16, 0, 0, 0]);
        p.rewind();
        assert_eq!(read_obj::<S>(&mut p).unwrap(), S { a: 7, b: "x".into() });
        // an older writer that only wrote `a`
        let mut p = Parcel::new();
        p.write_i32(1);
        p.write_i32(8);
        p.write_i32(5);
        p.rewind();
        assert_eq!(read_obj::<S>(&mut p).unwrap(), S { a: 5, b: String::new() });
        // a newer writer with an extra field we do not know
        let mut p = Parcel::new();
        p.write_i32(1);
        p.write_i32(4 + 4 + 8 + 4);
        p.write_i32(5);
        p.write_str16("");
        p.write_i32(99);
        p.write_i32(1234);
        p.rewind();
        assert_eq!(read_obj::<S>(&mut p).unwrap(), S { a: 5, b: String::new() });
        assert_eq!(p.read_i32().unwrap_or(-1), 1234);
    }

    #[test]
    fn null_and_arrays() {
        let mut p = Parcel::new();
        write_opt::<S>(&mut p, &None);
        write_vec(&mut p, &[S { a: 1, b: "".into() }, S { a: 2, b: "".into() }]);
        write_strs(&mut p, &["a".into(), "bc".into()]);
        p.rewind();
        assert_eq!(read_opt::<S>(&mut p).unwrap(), None);
        assert_eq!(read_vec::<S>(&mut p).unwrap().len(), 2);
        assert_eq!(read_strs(&mut p).unwrap(), vec!["a".to_string(), "bc".to_string()]);
        let mut p = Parcel::new();
        p.write_i32(0);
        p.rewind();
        assert!(read_obj::<S>(&mut p).is_err());
        let mut p = Parcel::new();
        p.write_i32(i32::MAX);
        p.rewind();
        assert!(read_vec::<S>(&mut p).is_err());
    }
}
