//! `Parcelable`: a type with a wire format in a Parcel, plus the helpers the
//! AIDL generated code and hand-written framework types use.
//!
//! Two conventions exist in Android 16:
//!
//! * **Java-style** (`Parcelable.writeToParcel`): fields in order, no size prefix.
//!   A nullable one is written with `writeTypedObject`: int32 1 + the data, or int32 0.
//! * **AIDL structured parcelables**: an int32 total size (counted from the size
//!   word itself) then the fields; a reader may skip trailing fields it doesn't
//!   know. Implement with `begin_parcelable`/`end_parcelable` and
//!   `read_parcelable_end`/`skip_to`. A null one is an int32 0 in place of the
//!   size... via `Option<T>` helpers below (`write_nullable_structured`).

use crate::parcel::{PResult, Parcel};
use crate::status::*;

pub trait Parcelable: Sized {
    /// Writes the value (no null marker, no size prefix unless the type's own format has one).
    fn write_to_parcel(&self, p: &mut Parcel);
    /// Reads a value written by `write_to_parcel`.
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self>;
}

// ---- Java-style nullable object (`writeTypedObject`) -------------------------------

pub fn write_typed_object<T: Parcelable>(p: &mut Parcel, v: Option<&T>) {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            v.write_to_parcel(p);
        }
    }
}

pub fn read_typed_object<T: Parcelable>(p: &mut Parcel) -> PResult<Option<T>> {
    if p.read_i32()? == 0 {
        Ok(None)
    } else {
        T::read_from_parcel(p).map(Some)
    }
}

// ---- lists / arrays of parcelables (`writeTypedList`, `writeTypedArray`) -------------

/// `writeTypedList` / `writeTypedArray`: int32 length (-1 null), then each element as
/// a typed object (marker 1 + data).
pub fn write_typed_list<T: Parcelable>(p: &mut Parcel, v: Option<&[T]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                p.write_i32(1);
                e.write_to_parcel(p);
            }
        }
    }
}

pub fn read_typed_list<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<T>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    // each element is at least 4 bytes (the marker)
    if (n as usize) > p.data_avail() / 4 + 1 {
        return Err(BAD_VALUE);
    }
    let mut out = Vec::with_capacity((n as usize).min(1024));
    for _ in 0..n {
        out.push(read_typed_object::<T>(p)?.ok_or(UNEXPECTED_NULL)?);
    }
    Ok(Some(out))
}

// ---- AIDL structured parcelable, nullable ------------------------------------------

/// A nullable AIDL structured parcelable: the parcelable's own size word is the
/// null marker (0 = null... AIDL writes a plain int32 0 for a null in the C++/Java
/// backends: `if (v == null) writeInt(0) else { writeInt(1); v.writeToParcel }`).
pub fn write_nullable<T: Parcelable>(p: &mut Parcel, v: Option<&T>) {
    write_typed_object(p, v)
}
pub fn read_nullable<T: Parcelable>(p: &mut Parcel) -> PResult<Option<T>> {
    read_typed_object(p)
}

// ---- primitives -------------------------------------------------------------------

macro_rules! prim {
    ($t:ty, $w:ident, $r:ident) => {
        impl Parcelable for $t {
            fn write_to_parcel(&self, p: &mut Parcel) {
                p.$w(*self)
            }
            fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
                p.$r()
            }
        }
    };
}
prim!(i32, write_i32, read_i32);
prim!(u32, write_u32, read_u32);
prim!(i64, write_i64, read_i64);
prim!(u64, write_u64, read_u64);
prim!(f32, write_f32, read_f32);
prim!(f64, write_f64, read_f64);
prim!(bool, write_bool, read_bool);
prim!(i8, write_i8, read_i8);

impl Parcelable for String {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(self)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        p.read_str16()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Pt(i32, i32);
    impl Parcelable for Pt {
        fn write_to_parcel(&self, p: &mut Parcel) {
            p.write_i32(self.0);
            p.write_i32(self.1);
        }
        fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
            Ok(Pt(p.read_i32()?, p.read_i32()?))
        }
    }

    #[test]
    fn typed_object_and_list() {
        let mut p = Parcel::new();
        write_typed_object(&mut p, Some(&Pt(1, 2)));
        write_typed_object::<Pt>(&mut p, None);
        write_typed_list(&mut p, Some(&[Pt(3, 4), Pt(5, 6)]));
        write_typed_list::<Pt>(&mut p, None);
        assert_eq!(&p.data()[..12], &[1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
        p.rewind();
        assert_eq!(read_typed_object::<Pt>(&mut p).unwrap(), Some(Pt(1, 2)));
        assert_eq!(read_typed_object::<Pt>(&mut p).unwrap(), None);
        assert_eq!(read_typed_list::<Pt>(&mut p).unwrap(), Some(vec![Pt(3, 4), Pt(5, 6)]));
        assert_eq!(read_typed_list::<Pt>(&mut p).unwrap(), None);
    }

    #[test]
    fn hostile_list_length_is_rejected() {
        let mut p = Parcel::new();
        p.write_i32(i32::MAX);
        p.rewind();
        assert!(read_typed_list::<Pt>(&mut p).is_err());
    }
}
