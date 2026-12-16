//! Parcel idioms of `android.os.Parcel` that `rbbinder::Parcel` does not have, plus the small
//! carried-through values shared by the framework classes in this crate.
//!
//! Everything here is derived from `frameworks/base/core/java/android/os/Parcel.java`
//! (Android 16 QPR2); the line numbers cited are in that file.

use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

/// `Parcel.VAL_*` type tags of `writeValue` (Parcel.java:313-345). Only those used here.
pub mod val {
    pub const NULL: i32 = -1;
    pub const STRING: i32 = 0;
    pub const BUNDLE: i32 = 3;
    pub const PARCELABLE: i32 = 4;
    pub const IBINDER: i32 = 15;
    pub const INTARRAY: i32 = 18;
}

/// `Bundle`'s `BUNDLE_MAGIC` ('BNDL', BaseBundle.java:61).
pub const BUNDLE_MAGIC: i32 = 0x4C44_4E42;
/// `BUNDLE_MAGIC_NATIVE` ('BNDN', BaseBundle.java:62).
pub const BUNDLE_MAGIC_NATIVE: i32 = 0x4C44_4E44;

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// Guards a count read from a hostile parcel: `n` elements of at least `min_elem` bytes each
/// must still fit in what is left (`Parcel.ensureWithinMemoryLimit` is the Java analogue).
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

/// Methods of `android.os.Parcel` that `rbbinder::Parcel` lacks.
pub trait ParcelExt {
    /// `Parcel.writeString8` (Parcel.java:1325): int32 byte length (-1 = null), UTF-8 bytes,
    /// NUL, padded to 4. This is NOT the String16 of `writeString`.
    fn write_string8(&mut self, s: Option<&str>);
    /// `Parcel.readString8`.
    fn read_string8(&mut self) -> PResult<Option<String>>;
    /// `Parcel.writeString8Array` (Parcel.java:2050): int32 N (-1 null) then N String8.
    fn write_string8_array(&mut self, v: Option<&[Option<String>]>);
    /// `Parcel.createString8Array` (Parcel.java:2064).
    fn read_string8_array(&mut self) -> PResult<Option<Vec<Option<String>>>>;
    /// `Parcel.writeStringList` (Parcel.java:2373): int32 N (-1 null) then N String16.
    fn write_string16_list(&mut self, v: Option<&[Option<String>]>);
    /// `Parcel.createStringArrayList` (Parcel.java:4102).
    fn read_string16_list(&mut self) -> PResult<Option<Vec<Option<String>>>>;
    /// Raw bytes, zero padded to 4.
    fn write_raw(&mut self, b: &[u8]);
    /// `n` raw bytes (the padding up to 4 is consumed too).
    fn read_raw(&mut self, n: usize) -> PResult<Vec<u8>>;
    /// Overwrites the int32 at `pos` and restores the write position.
    fn patch_i32(&mut self, pos: usize, v: i32);
}

impl ParcelExt for Parcel {
    fn write_string8(&mut self, s: Option<&str>) {
        match s {
            None => self.write_i32(-1),
            Some(s) => {
                self.write_i32(s.len() as i32);
                let mut b = Vec::with_capacity(s.len() + 1);
                b.extend_from_slice(s.as_bytes());
                b.push(0);
                self.write_bytes_padded(&b);
            }
        }
    }

    fn read_string8(&mut self) -> PResult<Option<String>> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        let len = len as usize;
        let n = len.checked_add(1).ok_or(BAD_VALUE)?;
        if pad4(n) > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        let raw = self.read_raw(n)?;
        if raw[len] != 0 {
            return Err(BAD_VALUE);
        }
        Ok(Some(String::from_utf8_lossy(&raw[..len]).into_owned()))
    }

    fn write_string8_array(&mut self, v: Option<&[Option<String>]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for s in v {
                    self.write_string8(s.as_deref());
                }
            }
        }
    }

    fn read_string8_array(&mut self) -> PResult<Option<Vec<Option<String>>>> {
        let n = self.read_i32()?;
        if n < 0 {
            return Ok(None);
        }
        let n = check_count(self, n, 4)?;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(self.read_string8()?);
        }
        Ok(Some(out))
    }

    fn write_string16_list(&mut self, v: Option<&[Option<String>]>) {
        match v {
            None => self.write_i32(-1),
            Some(v) => {
                self.write_i32(v.len() as i32);
                for s in v {
                    self.write_string16(s.as_deref());
                }
            }
        }
    }

    fn read_string16_list(&mut self) -> PResult<Option<Vec<Option<String>>>> {
        let n = self.read_i32()?;
        if n < 0 {
            return Ok(None);
        }
        let n = check_count(self, n, 4)?;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(self.read_string16()?);
        }
        Ok(Some(out))
    }

    fn write_raw(&mut self, b: &[u8]) {
        self.write_bytes_padded(b);
    }

    fn read_raw(&mut self, n: usize) -> PResult<Vec<u8>> {
        let padded = pad4(n);
        if padded > self.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        let pos = self.data_position();
        let v = self.data()[pos..pos + n].to_vec();
        self.set_data_position(pos + padded)?;
        Ok(v)
    }

    fn patch_i32(&mut self, pos: usize, v: i32) {
        let end = self.data_position();
        self.set_data_position(pos).expect("patch position inside the parcel");
        self.write_i32(v);
        self.set_data_position(end).expect("restore position");
    }
}

pub type String8Array = Option<Vec<Option<String>>>;

pub fn some_strings<S: AsRef<str>>(v: &[S]) -> String8Array {
    Some(v.iter().map(|s| Some(s.as_ref().to_owned())).collect())
}

// ---- Bundle (opaque) -------------------------------------------------------------------------

/// A `Bundle` carried through unparsed: exactly the bytes `Parcel.writeBundle` produced for a
/// non-null bundle, i.e. (BaseBundle.java:1853-1897, 1904-1960)
///
/// * empty bundle: `int32 0`;
/// * otherwise `int32 length`, `int32 magic` ('BNDL' or 'BNDN'), `length` bytes of the
///   key/value stream, then `int32 hasIntent` (a boolean; new in Android 16).
///
/// A null bundle is `Option::<RawBundle>::None` (`int32 -1`). **Binder objects and file
/// descriptors inside a bundle are NOT carried** (they live in the parcel's object table, not in
/// its data bytes); a bundle that has any cannot be forwarded with this type.
/// TODO: replace with `rbabi_intent::Bundle` when that crate defines one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBundle(pub Vec<u8>);

impl RawBundle {
    /// `new Bundle()` as written by `writeBundle`: a single zero int32.
    pub fn empty() -> Self {
        RawBundle(vec![0; 4])
    }
    pub fn is_empty(&self) -> bool {
        self.0.len() == 4
    }

    /// `{ "0": {} }`: what `bindApplication`'s `coreSettings` must be on Android 16. Core settings
    /// are device aware (`ActivityThread.getCoreSettingsForDeviceLocked`, flag
    /// `deviceAwareSettingsOverride`): the top-level bundle maps `String.valueOf(deviceId)` to that
    /// device's settings bundle, and an empty top-level bundle NPEs
    /// (`mCoreSettings.getBundle("0")` is null). Bytes: length 20, 'BNDL', N=1, String16 "0",
    /// `VAL_BUNDLE`(3), nested empty bundle (int 0), `mHasIntent` 0.
    pub fn core_settings_default_device() -> Self {
        let words: [i32; 9] = [
            20,
            BUNDLE_MAGIC,
            1,         // one entry
            1,         // String16 "0": length 1
            0x30,      // '0', NUL
            val::BUNDLE,
            0,         // nested empty Bundle
            0,         // mHasIntent
            0,         // (unused, trimmed below)
        ];
        let mut b = Vec::new();
        for w in &words[..8] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        RawBundle(b)
    }

    /// `Parcel.writeBundle(Bundle)`.
    pub fn write_nullable(v: Option<&RawBundle>, p: &mut Parcel) {
        match v {
            None => p.write_i32(-1),
            Some(b) => p.write_raw(&b.0),
        }
    }

    /// `Parcel.readBundle()` (Parcel.java:3677).
    pub fn read_nullable(p: &mut Parcel) -> PResult<Option<RawBundle>> {
        let start = p.data_position();
        let len = p.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(RawBundle::empty()));
        }
        if len % 4 != 0 {
            return Err(BAD_VALUE); // "Bundle length is not aligned by 4"
        }
        let magic = p.read_i32()?;
        if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
            return Err(BAD_VALUE); // "Bad magic number for Bundle"
        }
        p.read_raw(len as usize)?;
        p.read_i32()?; // mHasIntent
        let end = p.data_position();
        Ok(Some(RawBundle(p.data()[start..end].to_vec())))
    }
}

// ---- CharSequence ----------------------------------------------------------------------------

/// `TextUtils.writeToParcel(CharSequence)` for a plain (non-`Spanned`) string
/// (TextUtils.java:804-849): `int32 1`, then a String8 (null allowed).
pub fn write_char_sequence(p: &mut Parcel, s: Option<&str>) {
    p.write_i32(1);
    p.write_string8(s);
}

/// `TextUtils.CHAR_SEQUENCE_CREATOR.createFromParcel` (TextUtils.java:864). A `Spanned` text
/// (kind 0, followed by span records) is not supported and yields `BAD_VALUE`.
pub fn read_char_sequence(p: &mut Parcel) -> PResult<Option<String>> {
    let kind = p.read_i32()?;
    let s = p.read_string8()?;
    match (kind, s) {
        (_, None) => Ok(None),
        (1, Some(s)) => Ok(Some(s)),
        _ => Err(BAD_VALUE),
    }
}

// ---- file descriptors ------------------------------------------------------------------------

/// A shared, comparable handle to a file descriptor carried in a parcel
/// (`Parcel.writeFileDescriptor` / `readRawFileDescriptor`: a `flat_binder_object` of type FD).
#[derive(Debug, Clone)]
pub struct FdHandle(pub Arc<OwnedFd>);

impl FdHandle {
    pub fn new(fd: OwnedFd) -> Self {
        FdHandle(Arc::new(fd))
    }
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.0.as_fd()
    }
    /// (st_dev, st_ino) of what the descriptor refers to.
    fn identity(&self) -> Option<(u64, u64)> {
        // SAFETY: `st` is plain-old-data fully written by a successful fstat on a descriptor
        // we own.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(self.0.as_raw_fd(), &mut st) == 0 {
                Some((st.st_dev as u64, st.st_ino as u64))
            } else {
                None
            }
        }
    }
    pub fn write(&self, p: &mut Parcel) -> PResult<()> {
        p.write_file_descriptor(self.as_fd())
    }
    pub fn read(p: &mut Parcel) -> PResult<FdHandle> {
        p.read_file_descriptor().map(FdHandle::new)
    }
}

impl PartialEq for FdHandle {
    /// Two handles are equal when they name the same open file (a parcel round trip dups).
    fn eq(&self, other: &Self) -> bool {
        match (self.identity(), other.identity()) {
            (Some(a), Some(b)) => a == b,
            _ => self.0.as_raw_fd() == other.0.as_raw_fd(),
        }
    }
}

// ---- writeValue helpers ---------------------------------------------------------------------

/// Writes `Parcel.writeValue(parcelable)`: `int32 VAL_PARCELABLE(4)`, `int32 length` (bytes of
/// what follows), `String16 class name`, then the object's own `writeToParcel`
/// (Parcel.java:2645-2668, 2790-2792; `isLengthPrefixed` at 5153).
pub fn write_value_parcelable(p: &mut Parcel, class: &str, body: impl FnOnce(&mut Parcel)) {
    p.write_i32(val::PARCELABLE);
    let len_pos = p.data_position();
    p.write_i32(-1);
    let start = p.data_position();
    p.write_str16(class);
    body(p);
    let end = p.data_position();
    p.patch_i32(len_pos, (end - start) as i32);
}

/// Reads what `write_value_parcelable` wrote; the class name must be `class`.
pub fn read_value_parcelable<T>(
    p: &mut Parcel,
    class: &str,
    body: impl FnOnce(&mut Parcel) -> PResult<T>,
) -> PResult<T> {
    if p.read_i32()? != val::PARCELABLE {
        return Err(BAD_TYPE);
    }
    let len = p.read_i32()?;
    let start = p.data_position();
    if len < 0 || start + len as usize > p.data_size() {
        return Err(BAD_VALUE);
    }
    let name = p.read_string16()?;
    if name.as_deref() != Some(class) {
        return Err(BAD_TYPE);
    }
    let v = body(p)?;
    if p.data_position() - start != len as usize {
        return Err(BAD_VALUE); // BadParcelableException "Parcelable ... consumed ... bytes"
    }
    Ok(v)
}

/// `Parcel.writeParcelable(p, 0)`: String16 class name (null parcelable = null string), then
/// the data (Parcel.java:2875).
pub fn write_parcelable<T: Parcelable>(p: &mut Parcel, class: &str, v: Option<&T>) {
    match v {
        None => p.write_string16(None),
        Some(v) => {
            p.write_str16(class);
            v.write_to_parcel(p);
        }
    }
}

/// `Parcel.readParcelable`: the class name is checked against `class`.
pub fn read_parcelable<T: Parcelable>(p: &mut Parcel, class: &str) -> PResult<Option<T>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(n) if n == class => T::read_from_parcel(p).map(Some),
        Some(_) => Err(BAD_TYPE),
    }
}

// ---- ComponentName (stand-in) --------------------------------------------------------------

/// TODO: replace with `rbabi_intent::ComponentName`. `android.content.ComponentName`
/// (ComponentName.java:346): `writeString(pkg)`, `writeString(cls)` (String16).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComponentName {
    pub package: String,
    pub class: String,
}

impl ComponentName {
    pub const CLASS_NAME: &'static str = "android.content.ComponentName";
    pub fn new(package: &str, class: &str) -> Self {
        ComponentName { package: package.into(), class: class.into() }
    }
}

impl Parcelable for ComponentName {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_str16(&self.package);
        p.write_str16(&self.class);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let package = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        let class = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        Ok(ComponentName { package, class })
    }
}

/// `Parcel.writeArraySet(ArraySet<ComponentName>)` (Parcel.java:1556): int32 N (-1 null), then
/// each element through `writeValue`.
pub fn write_component_set(p: &mut Parcel, set: Option<&[ComponentName]>) {
    match set {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for c in v {
                write_value_parcelable(p, ComponentName::CLASS_NAME, |p| c.write_to_parcel(p));
            }
        }
    }
}

/// `Parcel.readArraySet` of ComponentNames (Parcel.java:5770).
pub fn read_component_set(p: &mut Parcel) -> PResult<Option<Vec<ComponentName>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        out.push(read_value_parcelable(p, ComponentName::CLASS_NAME, ComponentName::read_from_parcel)?);
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string8_layout_is_utf8_len_nul_padded() {
        let mut p = Parcel::new();
        p.write_string8(Some("ab"));
        p.write_string8(None);
        p.write_string8(Some(""));
        p.write_string8(Some("é")); // 2 UTF-8 bytes
        // 2,'a','b',0 | -1 | 0,0,0,0 | 2,0xc3,0xa9,0
        assert_eq!(
            p.data(),
            &[
                2, 0, 0, 0, b'a', b'b', 0, 0, //
                0xff, 0xff, 0xff, 0xff, //
                0, 0, 0, 0, 0, 0, 0, 0, //
                2, 0, 0, 0, 0xc3, 0xa9, 0, 0
            ]
        );
        p.rewind();
        assert_eq!(p.read_string8().unwrap().as_deref(), Some("ab"));
        assert_eq!(p.read_string8().unwrap(), None);
        assert_eq!(p.read_string8().unwrap().as_deref(), Some(""));
        assert_eq!(p.read_string8().unwrap().as_deref(), Some("é"));
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn string8_rejects_missing_nul_and_truncation() {
        let mut p = Parcel::from_bytes(vec![2, 0, 0, 0, b'a', b'b', b'c', 0]);
        assert_eq!(p.read_string8(), Err(BAD_VALUE));
        let mut p = Parcel::from_bytes(vec![9, 0, 0, 0, b'a', 0, 0, 0]);
        assert_eq!(p.read_string8(), Err(NOT_ENOUGH_DATA));
    }

    #[test]
    fn string8_array_roundtrip() {
        let v = vec![Some("x".to_string()), None];
        let mut p = Parcel::new();
        p.write_string8_array(Some(&v));
        p.write_string8_array(None);
        assert_eq!(&p.data()[..4], &[2, 0, 0, 0]);
        p.rewind();
        assert_eq!(p.read_string8_array().unwrap(), Some(v));
        assert_eq!(p.read_string8_array().unwrap(), None);
    }

    #[test]
    fn bundle_blob_roundtrip() {
        // A 'BNDL' bundle with an 8 byte payload and hasIntent = 0.
        let mut raw = Vec::new();
        for w in [8i32, BUNDLE_MAGIC, 1, 2, 0] {
            raw.extend_from_slice(&w.to_le_bytes());
        }
        let mut p = Parcel::new();
        RawBundle::write_nullable(Some(&RawBundle(raw.clone())), &mut p);
        RawBundle::write_nullable(None, &mut p);
        RawBundle::write_nullable(Some(&RawBundle::empty()), &mut p);
        p.write_i32(77);
        p.rewind();
        assert_eq!(RawBundle::read_nullable(&mut p).unwrap(), Some(RawBundle(raw)));
        assert_eq!(RawBundle::read_nullable(&mut p).unwrap(), None);
        assert_eq!(RawBundle::read_nullable(&mut p).unwrap(), Some(RawBundle::empty()));
        assert_eq!(p.read_i32().unwrap(), 77);
    }

    #[test]
    fn bundle_bad_magic_is_rejected() {
        let mut p = Parcel::new();
        p.write_i32(4);
        p.write_i32(0x1234);
        p.write_i32(0);
        p.write_i32(0);
        p.rewind();
        assert_eq!(RawBundle::read_nullable(&mut p), Err(BAD_VALUE));
    }

    #[test]
    fn char_sequence_plain() {
        let mut p = Parcel::new();
        write_char_sequence(&mut p, Some("Hi"));
        write_char_sequence(&mut p, None);
        assert_eq!(&p.data()[..8], &[1, 0, 0, 0, 2, 0, 0, 0]);
        p.rewind();
        assert_eq!(read_char_sequence(&mut p).unwrap().as_deref(), Some("Hi"));
        assert_eq!(read_char_sequence(&mut p).unwrap(), None);
    }

    #[test]
    fn value_parcelable_is_length_prefixed_with_class_name() {
        let mut p = Parcel::new();
        write_component_set(&mut p, Some(&[ComponentName::new("a", "b")]));
        // N=1, type=4, len, "android.content.ComponentName"(29 chars), "a", "b"
        assert_eq!(&p.data()[..4], &[1, 0, 0, 0]);
        assert_eq!(&p.data()[4..8], &[4, 0, 0, 0]);
        let len = i32::from_le_bytes(p.data()[8..12].try_into().unwrap()) as usize;
        assert_eq!(len, p.data_size() - 12);
        p.rewind();
        let got = read_component_set(&mut p).unwrap().unwrap();
        assert_eq!(got, vec![ComponentName::new("a", "b")]);
        assert_eq!(p.data_avail(), 0);
    }
}
