//! Helpers over the public `Parcel` API for the primitives `rbbinder` does not have
//! (`writeString8`, nullable-element typed arrays, `writeValue` length prefixes, float
//! arrays, AIDL structured-parcelable framing, `Parcel.writeParcelable`'s class name).
//!
//! Every function names the Java/C++ method it mirrors.

use rbbinder::status::{BAD_VALUE, NOT_ENOUGH_DATA, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel, Parcelable};

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// `Parcel.writeString8(String)` / `android::Parcel::writeString8`: UTF-8. int32 length in
/// *bytes* (-1 for null), the bytes, a NUL byte, zero padding to 4.
/// (frameworks/native/libs/binder/Parcel.cpp `writeString8`: `writeInt32(len)`, then
/// `writeInplace(len + 1)`.)
pub fn write_string8(p: &mut Parcel, s: Option<&str>) {
    match s {
        None => p.write_i32(-1),
        Some(s) => {
            p.write_i32(s.len() as i32);
            let mut b = Vec::with_capacity(s.len() + 1);
            b.extend_from_slice(s.as_bytes());
            b.push(0);
            p.write_bytes_padded(&b);
        }
    }
}

/// `Parcel.readString8()`.
pub fn read_string8(p: &mut Parcel) -> PResult<Option<String>> {
    let len = p.read_i32()?;
    if len < 0 {
        return Ok(None);
    }
    let len = len as usize;
    let raw = take_raw(p, len + 1)?;
    if raw[len] != 0 {
        return Err(BAD_VALUE);
    }
    String::from_utf8(raw[..len].to_vec()).map(Some).map_err(|_| BAD_VALUE)
}

/// Reads `n` raw bytes and skips the padding to 4 (the mirror of `write_bytes_padded`).
pub fn take_raw(p: &mut Parcel, n: usize) -> PResult<Vec<u8>> {
    let pos = p.data_position();
    let padded = pad4(n);
    if p.data_avail() < padded {
        return Err(NOT_ENOUGH_DATA);
    }
    let v = p.data()[pos..pos + n].to_vec();
    p.set_data_position(pos + padded)?;
    Ok(v)
}

/// `Parcel.writeFloatArray`: int32 length (-1 null), then each float as 4 bytes.
pub fn write_f32_array(p: &mut Parcel, v: Option<&[f32]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for x in v {
                p.write_f32(*x);
            }
        }
    }
}

/// `Parcel.createFloatArray`.
pub fn read_f32_array(p: &mut Parcel) -> PResult<Option<Vec<f32>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(NOT_ENOUGH_DATA);
    }
    (0..n).map(|_| p.read_f32()).collect::<PResult<Vec<_>>>().map(Some)
}

/// `Parcel.writeTypedArray(T[])` where an element may be null: int32 length (-1 for a null
/// array), then per element `writeTypedObject` (0 for null, else 1 + `writeToParcel`).
pub fn write_typed_array<T: Parcelable>(p: &mut Parcel, v: Option<&[Option<T>]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                rbbinder::parcelable::write_typed_object(p, e.as_ref());
            }
        }
    }
}

/// `Parcel.createTypedArray(CREATOR)` (elements may be null).
pub fn read_typed_array<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<Option<T>>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(NOT_ENOUGH_DATA);
    }
    let mut out = Vec::with_capacity((n as usize).min(1024));
    for _ in 0..n {
        out.push(rbbinder::parcelable::read_typed_object::<T>(p)?);
    }
    Ok(Some(out))
}

/// Like `write_typed_array` for a non-null array of non-null elements.
pub fn write_typed_array_nn<T: Parcelable>(p: &mut Parcel, v: Option<&[T]>) {
    rbbinder::parcelable::write_typed_list(p, v)
}

/// Like `read_typed_array`, failing on a null element.
pub fn read_typed_array_nn<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<T>>> {
    rbbinder::parcelable::read_typed_list(p)
}

/// `Parcel.writeValue(v)` for a `VAL_PARCELABLE` (= 4, length prefixed): the type int, an int32
/// byte length (excluding itself), then `writeParcelable` = class name String16 + data.
/// (frameworks/base/core/java/android/os/Parcel.java `writeValue`, `isLengthPrefixed`.)
pub const VAL_PARCELABLE: i32 = 4;
pub const VAL_INTEGER: i32 = 1;
pub const VAL_NULL: i32 = -1;

/// Backpatched int32 length prefix: `body` writes the payload; the byte count of the payload
/// (not counting the length word) is patched in front of it.
pub fn write_length_prefixed(p: &mut Parcel, body: impl FnOnce(&mut Parcel)) {
    let len_pos = p.data_position();
    p.write_i32(-1);
    let start = p.data_position();
    body(p);
    let end = p.data_position();
    p.set_data_position(len_pos).expect("patch position is inside the parcel");
    p.write_i32((end - start) as i32);
    p.set_data_position(end).expect("end is inside the parcel");
}

/// Reads a length prefix written by `write_length_prefixed`; returns the end position of
/// the payload.
pub fn read_length_prefix(p: &mut Parcel) -> PResult<usize> {
    let n = p.read_i32()?;
    if n < 0 {
        return Err(BAD_VALUE);
    }
    let end = p.data_position().checked_add(n as usize).ok_or(BAD_VALUE)?;
    if end > p.data().len() {
        return Err(NOT_ENOUGH_DATA);
    }
    Ok(end)
}

/// `Parcel.writeParcelable(p, flags)`: null -> String16 null; else the class name as a String16
/// followed by `p.writeToParcel`.
pub fn write_parcelable_named(p: &mut Parcel, class: Option<&str>, body: impl FnOnce(&mut Parcel)) {
    match class {
        None => p.write_string16(None),
        Some(c) => {
            p.write_str16(c);
            body(p);
        }
    }
}

/// Reads the class name `writeParcelable` wrote; `None` for a null parcelable.
pub fn read_parcelable_class(p: &mut Parcel) -> PResult<Option<String>> {
    p.read_string16()
}

/// An AIDL *structured parcelable* (any Java/C++/Rust AIDL backend): int32 total size counted
/// from the size word itself, then the fields. `fill` writes the fields.
pub fn write_aidl_struct(p: &mut Parcel, fill: impl FnOnce(&mut Parcel)) {
    let s = p.begin_parcelable();
    fill(p);
    p.end_parcelable(s);
}

/// Reads an AIDL structured parcelable: calls `body(p, end)` with the position where the
/// parcelable ends (fields at or after `end` must not be read: they are absent and take their
/// default), then skips whatever the writer added after the fields the reader knows.
pub fn read_aidl_struct<T>(
    p: &mut Parcel,
    body: impl FnOnce(&mut Parcel, usize) -> PResult<T>,
) -> PResult<T> {
    let end = p.read_parcelable_end()?.ok_or(UNEXPECTED_NULL)?;
    let v = body(p, end)?;
    p.skip_to(end)?;
    Ok(v)
}

/// `true` while the position is before `end` (an AIDL field is present).
pub fn has_more(p: &Parcel, end: usize) -> bool {
    p.data_position() < end
}

/// A nullable AIDL parcelable member / `writeNullableParcelable` / `writeTypedObject`: an
/// int32 1 or 0 followed by the data.
pub fn write_opt<T>(p: &mut Parcel, v: Option<&T>, write: impl FnOnce(&T, &mut Parcel)) {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            write(v, p);
        }
    }
}

pub fn read_opt<T>(p: &mut Parcel, read: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<Option<T>> {
    if p.read_i32()? == 0 { Ok(None) } else { read(p).map(Some) }
}

/// Test support: a local binder with the given descriptor.
pub fn test_binder(name: &str) -> rbbinder::SpIBinder {
    fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        0
    }
    rbbinder::SpIBinder::new_local(rbbinder::binder::FnService {
        descriptor: name.to_string(),
        f: noop as fn(u32, &mut Parcel, &mut Parcel, u32) -> i32,
    })
}

/// Test support: how many 4-byte words one strong binder occupies in this `rbbinder` (24 bytes
/// of `flat_binder_object` = 6 words, plus, in real libbinder, one more int32 for the
/// stability level written by `Parcel::finishFlattenBinder`; see docs/abi/android16/window.md
/// "Binder objects"). Probed, so the golden tests keep passing when rbbinder gets that int.
pub fn binder_words() -> usize {
    let mut p = Parcel::new();
    p.write_strong_binder(None);
    p.data_size() / 4
}

/// Test support: the words of one null strong binder.
pub fn null_binder() -> Vec<i32> {
    let mut p = Parcel::new();
    p.write_strong_binder(None);
    words(&p)
}

/// Test support: the parcel's payload as little-endian int32 words (the golden vectors below
/// are written as word lists straight from reading the Java/C++ source).
pub fn words(p: &Parcel) -> Vec<i32> {
    p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// Test support: `w` as a Parcel positioned at 0.
pub fn parcel_of(w: &[i32]) -> Parcel {
    let mut b = Vec::new();
    for x in w {
        b.extend_from_slice(&x.to_le_bytes());
    }
    Parcel::from_bytes(b)
}

/// Test support: the words of the UTF-16 String16 encoding of `s` (length, code units, NUL, pad).
pub fn s16(s: &str) -> Vec<i32> {
    let mut p = Parcel::new();
    p.write_str16(s);
    words(&p)
}

/// Test support: the words of the UTF-8 String8 encoding of `s`.
pub fn s8(s: &str) -> Vec<i32> {
    let mut p = Parcel::new();
    write_string8(&mut p, Some(s));
    words(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string8_layout() {
        // "ab": len 2, bytes 61 62 00 + 1 pad byte
        let mut p = Parcel::new();
        write_string8(&mut p, Some("ab"));
        assert_eq!(p.data(), &[2, 0, 0, 0, b'a', b'b', 0, 0]);
        // len 3: "abc\0" is exactly 4 bytes
        let mut p = Parcel::new();
        write_string8(&mut p, Some("abc"));
        assert_eq!(p.data(), &[3, 0, 0, 0, b'a', b'b', b'c', 0]);
        // len 4: "abcd\0" pads to 8
        let mut p = Parcel::new();
        write_string8(&mut p, Some("abcd"));
        assert_eq!(p.data_size(), 4 + 8);
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("abcd"));
        let mut p = Parcel::new();
        write_string8(&mut p, None);
        write_string8(&mut p, Some(""));
        assert_eq!(words(&p), vec![-1, 0, 0]);
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap(), None);
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some(""));
        // multibyte: length is in bytes
        let mut p = Parcel::new();
        write_string8(&mut p, Some("é"));
        assert_eq!(words(&p)[0], 2);
    }

    #[test]
    fn length_prefix_is_backpatched() {
        let mut p = Parcel::new();
        write_length_prefixed(&mut p, |p| {
            p.write_i32(7);
            p.write_i64(8);
        });
        p.write_i32(99);
        assert_eq!(words(&p), vec![12, 7, 8, 0, 99]);
        p.rewind();
        let end = read_length_prefix(&mut p).unwrap();
        assert_eq!(end, 4 + 12);
        p.set_data_position(end).unwrap();
        assert_eq!(p.read_i32().unwrap(), 99);
    }

    #[test]
    fn aidl_struct_skips_unknown_trailing_fields() {
        let mut p = Parcel::new();
        write_aidl_struct(&mut p, |p| {
            p.write_i32(1);
            p.write_i32(2); // a field this reader does not know
        });
        p.write_i32(55);
        p.rewind();
        let a = read_aidl_struct(&mut p, |p, _| p.read_i32()).unwrap();
        assert_eq!(a, 1);
        assert_eq!(p.read_i32().unwrap(), 55);
    }

    #[test]
    fn typed_array_with_null_elements() {
        let mut p = Parcel::new();
        write_typed_array::<i32>(&mut p, Some(&[Some(5), None]));
        write_typed_array::<i32>(&mut p, None);
        assert_eq!(words(&p), vec![2, 1, 5, 0, -1]);
        p.rewind();
        assert_eq!(read_typed_array::<i32>(&mut p).unwrap(), Some(vec![Some(5), None]));
        assert_eq!(read_typed_array::<i32>(&mut p).unwrap(), None);
    }
}

#[cfg(test)]
mod binder_wire_tests {
    use super::*;

    /// libbinder writes a 24-byte flat_binder_object followed by an int32 stability level
    /// (`Parcel::finishFlattenBinder`; null = 0, a local system binder = 12). Every golden vector in
    /// this crate that contains a binder is built with `binder_words()` so it tracks this.
    #[test]
    fn strong_binder_is_object_plus_stability_word() {
        assert_eq!(binder_words(), 7);
        let w = null_binder();
        assert_eq!(w[0], 0x7362_2a85);
        assert_eq!(w[6], 0, "null binder stability = UNDECLARED");
        let mut p = Parcel::new();
        p.write_strong_binder(Some(&test_binder("x")));
        assert_eq!(words(&p)[6], 12, "local binder stability = SYSTEM");
    }
}
