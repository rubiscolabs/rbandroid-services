//! Small wire helpers shared by every type in this crate, built over the public
//! `rbbinder::Parcel` API only.
//!
//! * `String8` (UTF-8 strings): `Parcel.writeString8` / `readString8`, used by
//!   `Intent`, `Uri`, `ClipData` and `TextUtils.writeToParcel`.
//!   Wire: int32 byte length (-1 = null), the bytes, a NUL, zero padding to 4
//!   (frameworks/native/libs/binder/Parcel.cpp:1635 `writeString8`, :2481 `readString8Inplace`).
//!   From Java the bytes are JNI *modified* UTF-8 (core/jni/android_os_Parcel.cpp:288): NUL is `C0 80`
//!   and a supplementary character is two 3-byte surrogates; see [`encode_modified_utf8`].
//! * `java_string_hash`: `String.hashCode()`, needed because `ArrayMap`/`ArraySet`
//!   (which `Bundle`, `Intent.mCategories` and `IntentFilter.mActions` use) keep
//!   their entries sorted by it, and `Parcel.writeArrayMapInternal` writes them in
//!   that order.
//! * length-prefixed regions (`writeValue` for MAP/PARCELABLE/LIST/...).

use std::fmt;

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel};

/// An error with a human readable reason on top of the `status_t`.
///
/// `rbbinder::Parcelable` can only return a bare `StatusT`; the richer
/// `read_checked`-style functions of this crate return `AbiError` and the trait
/// implementations map it with [`AbiError::status`] and stash the message in
/// [`last_error`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiError {
    pub status: StatusT,
    pub message: String,
}

pub type AbiResult<T> = std::result::Result<T, AbiError>;

impl AbiError {
    pub fn new(status: StatusT, message: impl Into<String>) -> Self {
        AbiError { status, message: message.into() }
    }
    /// Malformed data (`BAD_VALUE`).
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(BAD_VALUE, message)
    }
    /// Valid data this crate cannot carry (a `Bitmap`, an unknown class in an
    /// un-prefixed position, a styled `CharSequence`, ...): `BAD_TYPE`.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(BAD_TYPE, message)
    }
}

impl fmt::Display for AbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (status {})", self.message, status_name(self.status))
    }
}
impl std::error::Error for AbiError {}

impl From<StatusT> for AbiError {
    fn from(status: StatusT) -> Self {
        AbiError { status, message: format!("parcel error {}", status_name(status)) }
    }
}

thread_local! {
    static LAST_ERROR: std::cell::RefCell<Option<AbiError>> = const { std::cell::RefCell::new(None) };
}

/// The last [`AbiError`] this thread turned into a bare `StatusT` through a
/// `Parcelable::read_from_parcel` implementation of this crate.
pub fn last_error() -> Option<AbiError> {
    LAST_ERROR.with(|l| l.borrow().clone())
}

/// Used by the `Parcelable` impls: remembers the message, returns the status.
pub(crate) fn to_status(e: AbiError) -> StatusT {
    let st = e.status;
    LAST_ERROR.with(|l| *l.borrow_mut() = Some(e));
    st
}

pub(crate) fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

// ---- String8 ------------------------------------------------------------------------

/// JNI "modified UTF-8" of a string, which is what `Parcel.writeString8` puts on the wire when called from
/// Java (`GetStringUTFLength` / `GetStringUTFRegion`, core/jni/android_os_Parcel.cpp:288): NUL as `C0 80`,
/// supplementary characters as two 3-byte surrogates (CESU-8), everything else as plain UTF-8.
pub fn encode_modified_utf8(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for u in s.encode_utf16() {
        match u {
            0 => out.extend_from_slice(&[0xC0, 0x80]),
            1..=0x7f => out.push(u as u8),
            0x80..=0x7ff => out.extend_from_slice(&[0xC0 | (u >> 6) as u8, 0x80 | (u & 0x3f) as u8]),
            _ => out.extend_from_slice(&[
                0xE0 | (u >> 12) as u8,
                0x80 | ((u >> 6) & 0x3f) as u8,
                0x80 | (u & 0x3f) as u8,
            ]),
        }
    }
    out
}

/// Inverse of [`encode_modified_utf8`]; also accepts a standard 4-byte UTF-8 sequence (what a native
/// `Parcel::writeString8` of a `String8` produces). Invalid sequences and lone surrogates become U+FFFD.
pub fn decode_modified_utf8(b: &[u8]) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 0;
    let cont = |j: usize| b.get(j).filter(|c| **c & 0xC0 == 0x80).map(|c| (*c & 0x3f) as u32);
    while i < b.len() {
        let c = b[i];
        if c < 0x80 {
            units.push(c as u16);
            i += 1;
        } else if c & 0xE0 == 0xC0 && cont(i + 1).is_some() {
            units.push((((c & 0x1f) as u32) << 6 | cont(i + 1).unwrap()) as u16);
            i += 2;
        } else if c & 0xF0 == 0xE0 && cont(i + 1).is_some() && cont(i + 2).is_some() {
            units.push((((c & 0x0f) as u32) << 12 | cont(i + 1).unwrap() << 6 | cont(i + 2).unwrap()) as u16);
            i += 3;
        } else if c & 0xF8 == 0xF0 && cont(i + 1).is_some() && cont(i + 2).is_some() && cont(i + 3).is_some() {
            let cp = ((c & 0x07) as u32) << 18 | cont(i + 1).unwrap() << 12 | cont(i + 2).unwrap() << 6 | cont(i + 3).unwrap();
            match char::from_u32(cp) {
                Some(ch) => {
                    let mut buf = [0u16; 2];
                    units.extend_from_slice(ch.encode_utf16(&mut buf));
                }
                None => units.push(0xFFFD),
            }
            i += 4;
        } else {
            units.push(0xFFFD);
            i += 1;
        }
    }
    String::from_utf16_lossy(&units)
}

/// `Parcel.writeString8` as Java writes it (modified UTF-8, see [`encode_modified_utf8`]).
pub fn write_string8(p: &mut Parcel, s: Option<&str>) {
    match s {
        None => p.write_i32(-1),
        Some(s) => {
            let mut b = encode_modified_utf8(s);
            p.write_i32(b.len() as i32);
            b.push(0);
            p.write_bytes_padded(&b);
        }
    }
}

/// `Parcel.readString8`: null is `None`.
pub fn read_string8(p: &mut Parcel) -> PResult<Option<String>> {
    let len = p.read_i32()?;
    if len < 0 {
        return Ok(None);
    }
    let len = len as usize;
    let pos = p.data_position();
    let padded = pad4(len.checked_add(1).ok_or(BAD_VALUE)?);
    let d = p.data();
    if pos.checked_add(padded).ok_or(BAD_VALUE)? > d.len() {
        return Err(NOT_ENOUGH_DATA);
    }
    if d[pos + len] != 0 {
        // Parcel.cpp:2489: "str[size] == '\0'" else the string is rejected.
        return Err(BAD_VALUE);
    }
    let s = decode_modified_utf8(&d[pos..pos + len]);
    p.set_data_position(pos + padded)?;
    Ok(Some(s))
}

/// A String8 that must not be null.
pub fn read_string8_nn(p: &mut Parcel) -> PResult<String> {
    read_string8(p)?.ok_or(UNEXPECTED_NULL)
}

/// A String16 that must not be null (`rbbinder`'s `read_str16` turns null into "").
pub fn read_string16_nn(p: &mut Parcel) -> PResult<String> {
    p.read_string16()?.ok_or(UNEXPECTED_NULL)
}

// ---- raw bytes -----------------------------------------------------------------------

/// Copies the next `n` bytes (a multiple of 4) out of the parcel.
pub(crate) fn read_raw(p: &mut Parcel, n: usize) -> PResult<Vec<u8>> {
    let pos = p.data_position();
    let end = pos.checked_add(n).ok_or(BAD_VALUE)?;
    if end > p.data().len() {
        return Err(NOT_ENOUGH_DATA);
    }
    let v = p.data()[pos..end].to_vec();
    p.set_data_position(end)?;
    Ok(v)
}

/// True if `bytes` may hold `flat_binder_object`s (binder, handle or fd) that a plain byte copy would
/// orphan: their offsets live in the parcel's side table, which the public `Parcel` API cannot copy.
///
/// Scans every 4-aligned word for a `BINDER_TYPE_*` tag. A *null* binder (`BINDER_TYPE_BINDER` /
/// `WEAK_BINDER` with `binder == 0 && cookie == 0`) is plain data in libbinder (it is not entered in the
/// object table, `Parcel::writeObject(.., nullMetaData=false)`), so it does not count.
pub(crate) fn may_contain_binder_objects(bytes: &[u8]) -> bool {
    use rbbinder::sys::*;
    let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let t = word(i);
        match t {
            BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER => {
                // flat_binder_object: type, flags, binder (u64), cookie (u64)
                if i + 24 <= bytes.len() && bytes[i + 8..i + 24].iter().all(|b| *b == 0) {
                    i += 4;
                    continue;
                }
                return true;
            }
            BINDER_TYPE_HANDLE | BINDER_TYPE_WEAK_HANDLE | BINDER_TYPE_FD | BINDER_TYPE_FDA | BINDER_TYPE_PTR => {
                return true;
            }
            _ => {}
        }
        i += 4;
    }
    false
}

/// Runs `f` and backpatches the byte count it wrote in front of it
/// (`Parcel.writeValue`: placeholder -1, body, `setDataPosition(length)`,
/// `writeInt(end - start)`, `setDataPosition(end)`; Parcel.java:2653-2664).
pub(crate) fn write_length_prefixed(p: &mut Parcel, f: impl FnOnce(&mut Parcel)) {
    let length_pos = p.data_position();
    p.write_i32(-1);
    let start = p.data_position();
    f(p);
    let end = p.data_position();
    p.set_data_position(length_pos).expect("position inside the parcel");
    p.write_i32((end - start) as i32);
    p.set_data_position(end).expect("position inside the parcel");
}

// ---- Java string hash / ArraySet order -------------------------------------------------

/// `String.hashCode()`: `s[0]*31^(n-1) + ... + s[n-1]` over UTF-16 units, wrapping i32.
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

/// An `android.util.ArraySet<String>`: a set whose iteration order (and so
/// `Parcel` order) is ascending `String.hashCode()`, entries with equal hashes
/// in insertion order. (`ArraySet.add`: `indexOf` returns `~end` of the run of
/// equal hashes for an absent key.)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JavaStringSet {
    items: Vec<String>,
}

impl JavaStringSet {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn contains(&self, s: &str) -> bool {
        self.items.iter().any(|x| x == s)
    }
    /// Returns true if it was not already there.
    pub fn insert(&mut self, s: &str) -> bool {
        if self.contains(s) {
            return false;
        }
        let h = java_string_hash(s);
        let at = self.items.partition_point(|x| java_string_hash(x) <= h);
        self.items.insert(at, s.to_string());
        true
    }
    pub fn remove(&mut self, s: &str) -> bool {
        match self.items.iter().position(|x| x == s) {
            Some(i) => {
                self.items.remove(i);
                true
            }
            None => false,
        }
    }
    /// In `ArraySet` order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|s| s.as_str())
    }
    pub fn as_slice(&self) -> &[String] {
        &self.items
    }
}

impl<S: AsRef<str>> FromIterator<S> for JavaStringSet {
    fn from_iter<T: IntoIterator<Item = S>>(iter: T) -> Self {
        let mut s = JavaStringSet::new();
        for x in iter {
            s.insert(x.as_ref());
        }
        s
    }
}

// ---- String lists (`writeStringList` / `createStringArrayList`) ---------------------------

/// `Parcel.writeStringList`: int32 N (-1 null), then N String16 (each nullable).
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

/// `Parcel.createStringArrayList` / `readStringList`. A null element reads as "" (Java keeps null).
pub fn read_string_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 4 {
        return Err(BAD_VALUE);
    }
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        out.push(p.read_string16()?.unwrap_or_default());
    }
    Ok(Some(out))
}

/// A do-nothing local binder for tests.
#[cfg(test)]
pub(crate) fn test_binder() -> rbbinder::SpIBinder {
    fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        0
    }
    rbbinder::SpIBinder::new_local(rbbinder::FnService { descriptor: "t.I".to_string(), f: noop })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string8_layout() {
        let mut p = Parcel::new();
        write_string8(&mut p, Some("ab"));
        write_string8(&mut p, None);
        write_string8(&mut p, Some(""));
        write_string8(&mut p, Some("abc")); // len 3 + NUL = 4: no padding
        // len=2 'a' 'b' NUL pad | -1 | 0 NUL pad.. | 3 'abc\0'
        assert_eq!(
            p.data(),
            &[2, 0, 0, 0, b'a', b'b', 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, b'a', b'b', b'c', 0]
        );
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("ab"));
        assert_eq!(read_string8(&mut p).unwrap(), None);
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some(""));
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("abc"));
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn string8_is_jni_modified_utf8() {
        let mut p = Parcel::new();
        write_string8(&mut p, Some("é😀\0"));
        // é = C3 A9; U+1F600 = surrogates D83D DE00 = ED A0 BD ED B8 80 (CESU-8); NUL = C0 80
        assert_eq!(&p.data()[..4], &10i32.to_le_bytes());
        assert_eq!(&p.data()[4..14], &[0xC3, 0xA9, 0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80, 0xC0, 0x80]);
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("é😀\0"));
        // a native writer's standard 4-byte UTF-8 is accepted too
        let mut q = Parcel::from_bytes(vec![4, 0, 0, 0, 0xF0, 0x9F, 0x98, 0x80, 0, 0, 0, 0]);
        assert_eq!(read_string8(&mut q).unwrap().as_deref(), Some("😀"));
    }

    #[test]
    fn string8_rejects_missing_nul_and_truncation() {
        let mut p = Parcel::from_bytes(vec![2, 0, 0, 0, b'a', b'b', b'c', 0]);
        assert_eq!(read_string8(&mut p), Err(BAD_VALUE));
        let mut p = Parcel::from_bytes(vec![9, 0, 0, 0, b'a']);
        assert_eq!(read_string8(&mut p), Err(NOT_ENOUGH_DATA));
    }

    #[test]
    fn java_hash_matches_known_values() {
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("a"), 97);
        assert_eq!(java_string_hash("hello"), 99162322);
        assert_eq!(java_string_hash("Aa"), java_string_hash("BB")); // classic collision
        // wraps like Java ints
        assert_eq!(java_string_hash("android.intent.action.MAIN"), -1173447682);
    }

    #[test]
    fn array_set_order_is_by_hash_then_insertion() {
        let mut s = JavaStringSet::new();
        for x in ["hello", "a", "BB", "Aa", "a"] {
            s.insert(x);
        }
        // hashes: a=97, Aa=BB=2112, hello=99162322
        assert_eq!(s.as_slice(), &["a", "BB", "Aa", "hello"]);
        assert!(!s.insert("a"));
        assert!(s.remove("BB"));
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn length_prefix_backpatches() {
        let mut p = Parcel::new();
        write_length_prefixed(&mut p, |p| {
            p.write_i32(7);
            p.write_i64(8);
        });
        assert_eq!(&p.data()[..4], &12i32.to_le_bytes());
        assert_eq!(p.data_size(), 16);
    }

    #[test]
    fn binder_tag_scan() {
        // a lone tag word with no room for a whole object counts
        assert!(may_contain_binder_objects(&0x7362_2a85u32.to_le_bytes()));
        assert!(!may_contain_binder_objects(&[1, 0, 0, 0, 2, 0, 0, 0]));
        // a null binder (BINDER type, binder = cookie = 0) is plain data
        let mut null = vec![0u8; 28];
        null[..4].copy_from_slice(&0x7362_2a85u32.to_le_bytes());
        assert!(!may_contain_binder_objects(&null));
        // a handle object (even handle 0) is real
        let mut handle = null.clone();
        handle[..4].copy_from_slice(&0x7368_2a85u32.to_le_bytes());
        assert!(may_contain_binder_objects(&handle));
        // a non-null binder is real
        let mut b = null.clone();
        b[8] = 1;
        assert!(may_contain_binder_objects(&b));
    }

}
