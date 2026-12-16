//! Low-level wire helpers shared by the hand-written parcelables and the transaction codecs.
//!
//! Everything here mirrors one `android.os.Parcel` / `android.text.TextUtils` call (the source is cited on
//! each item). The AIDL Java backend wraps non-primitive `in` arguments in a typed-object marker
//! (`int 1` + data, or `int 0`); [`typed`] / [`read_typed`] are that marker.

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel};

/// `Parcel.writeTypedObject(parcelable, 0)`: `1` then the body, or `0` for null.
pub fn write_typed<T>(p: &mut Parcel, v: Option<&T>, w: impl FnOnce(&T, &mut Parcel)) {
    match v {
        None => p.write_i32(0),
        Some(v) => {
            p.write_i32(1);
            w(v, p);
        }
    }
}

/// `Parcel.readTypedObject(CREATOR)`.
pub fn read_typed<T>(p: &mut Parcel, r: impl FnOnce(&mut Parcel) -> PResult<T>) -> PResult<Option<T>> {
    if p.read_i32()? == 0 { Ok(None) } else { r(p).map(Some) }
}

/// `Parcel.writeTypedList`: count (`-1` null), then every element as a typed object.
pub fn write_typed_list<T>(p: &mut Parcel, v: Option<&[T]>, w: impl Fn(&T, &mut Parcel)) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                p.write_i32(1);
                w(e, p);
            }
        }
    }
}

/// `Parcel.createTypedArrayList` / `createTypedArray`.
pub fn read_typed_list<T>(p: &mut Parcel, r: impl Fn(&mut Parcel) -> PResult<T>) -> PResult<Option<Vec<T>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 + 1 {
        return Err(BAD_VALUE);
    }
    let mut out = Vec::with_capacity((n as usize).min(256));
    for _ in 0..n {
        // A null element is read as the "empty" parcelable by Java; we refuse it.
        out.push(read_typed(p, &r)?.ok_or(UNEXPECTED_NULL)?);
    }
    Ok(Some(out))
}

/// `Parcel.writeFloatArray`: count (`-1` null) then the floats.
pub fn write_f32_array(p: &mut Parcel, v: Option<&[f32]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for f in v {
                p.write_f32(*f);
            }
        }
    }
}

pub fn read_f32_array(p: &mut Parcel) -> PResult<Option<Vec<f32>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| p.read_f32()).collect::<PResult<Vec<_>>>().map(Some)
}

/// `TextUtils.writeToParcel` for an unstyled `CharSequence`: `int 1`, `writeString8` (`null` = `-1`).
/// TextUtils.java:842-849.
pub fn write_text(p: &mut Parcel, s: Option<&str>) {
    p.write_i32(1);
    p.write_string8(s);
}

/// `TextUtils.CHAR_SEQUENCE_CREATOR.createFromParcel`, including styled text: the span records are
/// parsed only to be skipped (the shell keyboard does not use styles). Kinds whose record layout is
/// not implemented fail with `BAD_VALUE`. TextUtils.java:864-1000.
pub fn read_text(p: &mut Parcel) -> PResult<Option<String>> {
    let kind = p.read_i32()?;
    let Some(s) = p.read_string8()? else { return Ok(None) };
    if kind == 1 {
        return Ok(Some(s));
    }
    loop {
        let k = p.read_i32()?;
        if k == 0 {
            break;
        }
        skip_span(p, k)?;
        // readSpan: start, end, flags
        p.read_i32()?;
        p.read_i32()?;
        p.read_i32()?;
    }
    Ok(Some(s))
}

/// Skips the `writeToParcelInternal` body of `ParcelableSpan` kind `kind` (layouts from
/// `android/text/style/*Span.java`). UNVERIFIED against a real peer.
fn skip_span(p: &mut Parcel, kind: i32) -> PResult<()> {
    let ints = |p: &mut Parcel, n: usize| -> PResult<()> {
        for _ in 0..n {
            p.read_i32()?;
        }
        Ok(())
    };
    match kind {
        1 | 11 => {
            p.read_string16()?; // AlignmentSpan.Standard (enum name), URLSpan
        }
        2 | 3 | 4 | 12 | 20 | 21 | 27 | 28 => ints(p, 1)?, // colors, proportions, SpellCheckSpan, ...
        5 | 6 | 14 | 15 | 31 => {}                         // no payload
        7 | 10 | 16 => ints(p, 2)?,                         // StyleSpan, LeadingMargin.Standard, AbsoluteSize
        8 => ints(p, 4)?,                                   // BulletSpan
        9 => ints(p, 3)?,                                   // QuoteSpan
        19 => {
            // SuggestionSpan
            p.read_string_array()?;
            p.read_i32()?; // flags
            p.read_string16()?; // locale string
            p.read_string16()?; // language tag
            p.read_i32()?; // hash
            for _ in 0..4 {
                p.read_i32()?; // colour
                p.read_f32()?; // thickness
            }
        }
        23 => {
            p.read_string8()?; // LocaleSpan: LocaleList representation
        }
        _ => return Err(BAD_VALUE),
    }
    Ok(())
}

/// `writeStringList`: count then String16 each (`-1` null).
pub fn write_string_list(p: &mut Parcel, v: Option<&[String]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for s in v {
                p.write_str16(s);
            }
        }
    }
}

pub fn read_string_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| Ok(p.read_string16()?.unwrap_or_default())).collect::<PResult<Vec<_>>>().map(Some)
}

/// `Parcel.writeStringArray` (String16 elements, `null` array = `-1`).
pub fn write_string_array(p: &mut Parcel, v: Option<&[String]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            let o: Vec<Option<String>> = v.iter().cloned().map(Some).collect();
            p.write_string_array(Some(&o));
        }
    }
}

pub fn read_string_array(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    Ok(p.read_string_array()?.map(|v| v.into_iter().map(|s| s.unwrap_or_default()).collect()))
}

/// `Parcel.writeBlob` (in-place variant, the only one used below 16 KiB): length, `BLOB_INPLACE` (0),
/// the bytes padded to 4. Parcel.cpp `writeBlob`. Fails for blobs that Android would put in ashmem.
pub fn write_blob(p: &mut Parcel, b: &[u8]) -> PResult<()> {
    if b.len() > 16 * 1024 {
        return Err(BAD_VALUE); // BLOB_INPLACE_LIMIT: larger blobs need an ashmem fd
    }
    p.write_i32(b.len() as i32);
    p.write_i32(0);
    p.write_bytes_padded(b);
    Ok(())
}

/// `Parcel.readBlob` for the in-place variant (`-1` = null).
pub fn read_blob(p: &mut Parcel) -> PResult<Option<Vec<u8>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let kind = p.read_i32()?;
    if kind != 0 {
        return Err(BAD_TYPE); // ashmem blob
    }
    let n = n as usize;
    let padded = (n + 3) & !3;
    if padded > p.data_avail() {
        return Err(NOT_ENOUGH_DATA);
    }
    let pos = p.data_position();
    let v = p.data()[pos..pos + n].to_vec();
    p.set_data_position(pos + padded)?;
    Ok(Some(v))
}

/// Java `String.hashCode()`.
pub fn java_hash(s: &str) -> i32 {
    rbabi_intent::java_string_hash(s)
}

/// `Arrays.hashCode(float[])`.
pub fn float_array_hash(v: &[f32]) -> i32 {
    let mut h: i32 = 1;
    for f in v {
        // Float.floatToIntBits canonicalises NaN
        let bits = if f.is_nan() { 0x7fc0_0000u32 as i32 } else { f.to_bits() as i32 };
        h = h.wrapping_mul(31).wrapping_add(bits);
    }
    h
}
