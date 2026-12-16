//! Shared parcel helpers: `Parcel.writeParcelable`/`readParcelable` (class name + data), string lists, int arrays.

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};
use rbabi_intent::NamedParcelable;

/// `Parcel.writeParcelable(p, flags)`: `writeString(class name)` then the data; `null` is `writeString(null)`.
pub fn write_parcelable<T: NamedParcelable>(p: &mut Parcel, v: Option<&T>) {
    match v {
        None => p.write_string16(None),
        Some(v) => {
            p.write_string16(Some(T::CLASS_NAME));
            v.write_to_parcel(p);
        }
    }
}

/// `Parcel.readParcelable(null)` for a class known to be `T` (any other class name is a `BAD_VALUE`).
pub fn read_parcelable<T: NamedParcelable>(p: &mut Parcel) -> PResult<Option<T>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(n) if n == T::CLASS_NAME => Ok(Some(T::read_from_parcel(p)?)),
        Some(_) => Err(BAD_VALUE),
    }
}

/// `Parcel.writeStringList`: int count (-1 null) then `writeString` each.
pub fn write_string_list(p: &mut Parcel, v: Option<&[String]>) {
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

/// `Parcel.createStringArrayList`.
pub fn read_string_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if n as usize > p.data_avail() / 4 + 1 {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        v.push(p.read_string16()?.unwrap_or_default());
    }
    Ok(Some(v))
}

/// `Parcel.writeTypedList` / `writeTypedArray`: int count (-1 null) then, per element, a typed object (`1` + data).
pub fn write_typed_seq<T: Parcelable>(p: &mut Parcel, v: Option<&[T]>) {
    rbbinder::parcelable::write_typed_list(p, v)
}

pub fn read_typed_seq<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<T>>> {
    rbbinder::parcelable::read_typed_list(p)
}

/// `Parcel.writeIntArray` of `v` (never null here).
pub fn write_ints(p: &mut Parcel, v: &[i32]) {
    p.write_i32_array(Some(v));
}

pub fn read_ints(p: &mut Parcel) -> PResult<Vec<i32>> {
    Ok(p.read_i32_array()?.unwrap_or_default())
}

#[cfg(test)]
pub(crate) mod testutil {
    /// Little-endian byte builder for golden vectors (independent of `Parcel`).
    #[derive(Default)]
    pub struct B(pub Vec<u8>);
    impl B {
        pub fn i(mut self, v: i32) -> Self {
            self.0.extend(v.to_le_bytes());
            self
        }
        pub fn l(mut self, v: i64) -> Self {
            self.0.extend(v.to_le_bytes());
            self
        }
        pub fn d(mut self, v: f64) -> Self {
            self.0.extend(v.to_le_bytes());
            self
        }
        /// `writeString`: int char count, UTF-16LE units, NUL unit, padded to 4; `None` = -1.
        pub fn s(mut self, v: Option<&str>) -> Self {
            match v {
                None => self.0.extend((-1i32).to_le_bytes()),
                Some(s) => {
                    let u: Vec<u16> = s.encode_utf16().collect();
                    self.0.extend((u.len() as i32).to_le_bytes());
                    for c in &u {
                        self.0.extend(c.to_le_bytes());
                    }
                    self.0.extend([0, 0]);
                    while self.0.len() % 4 != 0 {
                        self.0.push(0);
                    }
                }
            }
            self
        }
        /// `writeByteArray`: int length (-1 null), bytes, padded.
        pub fn ba(mut self, v: Option<&[u8]>) -> Self {
            match v {
                None => self.0.extend((-1i32).to_le_bytes()),
                Some(b) => {
                    self.0.extend((b.len() as i32).to_le_bytes());
                    self.0.extend(b);
                    while self.0.len() % 4 != 0 {
                        self.0.push(0);
                    }
                }
            }
            self
        }
        pub fn raw(mut self, v: &[u8]) -> Self {
            self.0.extend(v);
            self
        }
        pub fn done(self) -> Vec<u8> {
            self.0
        }
    }
}
