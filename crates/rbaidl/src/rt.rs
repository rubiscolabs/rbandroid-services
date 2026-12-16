//! Runtime support for the generated code: wire helpers that operate on [`rbbinder::Parcel`]'s public API.
//!
//! Every function here mirrors one `android.os.Parcel` method the Java backend of the AIDL compiler calls
//! (`generate_java_binder.cpp` / `aidl_to_java.cpp`); the comment on each says which.

use std::collections::BTreeMap;
use std::os::fd::{AsFd, OwnedFd};

use rbbinder::status::{BAD_VALUE, NOT_ENOUGH_DATA, OK, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel, Parcelable, Status, StatusT};

/// One transaction of an interface (`METHODS` in a generated module).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodInfo {
    pub name: &'static str,
    pub code: u32,
    pub oneway: bool,
    /// False when its types can't be marshalled (an unmapped Java parcelable...): the stub answers
    /// `UnsupportedOperationException` and the proxy has no method for it.
    pub supported: bool,
}

/// Why reading the arguments of a transaction (or a reply) failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgErr {
    /// The parcel is malformed or too short.
    Status(StatusT),
    /// A null where the AIDL type is not `@nullable` (and no lenient default applies).
    Null(&'static str),
}

impl From<StatusT> for ArgErr {
    fn from(s: StatusT) -> Self {
        ArgErr::Status(s)
    }
}

impl From<ArgErr> for Status {
    fn from(e: ArgErr) -> Status {
        match e {
            ArgErr::Status(s) => Status::Transport(s),
            ArgErr::Null(_) => Status::Transport(UNEXPECTED_NULL),
        }
    }
}

/// A value that must not be null.
pub fn nn<T>(v: Option<T>, what: &'static str) -> std::result::Result<T, ArgErr> {
    v.ok_or(ArgErr::Null(what))
}

/// Stub side: the reply for arguments that could not be read. A null becomes a
/// `NullPointerException` in the reply (what the Java stub's implementation would throw); a bad parcel is a transport error.
pub fn arg_err(e: ArgErr, reply: &mut Parcel, oneway: bool) -> StatusT {
    match e {
        ArgErr::Status(s) => s,
        ArgErr::Null(what) => {
            if !oneway {
                Status::null_pointer(format!("{what} is null")).write_header(reply);
            }
            OK
        }
    }
}

/// Stub side: the reply for an error returned by the implementation. Exceptions go in the reply
/// (`Parcel.writeException`); a transport error is the status of the transaction.
pub fn stub_err(e: Status, reply: &mut Parcel, oneway: bool) -> StatusT {
    match e {
        Status::Transport(s) => s,
        other => {
            if !oneway {
                other.write_header(reply);
            }
            OK
        }
    }
}

/// Stub side: what `Binder.onTransact` does for a request addressed to another interface:
/// `Parcel.enforceInterface` throws `SecurityException`, which `Binder.execTransact` puts in the reply.
pub fn wrong_interface(reply: &mut Parcel, oneway: bool) -> StatusT {
    if !oneway {
        Status::security("Binder invocation to an incorrect interface").write_header(reply);
    }
    OK
}

/// Stub side: the reply for a method this build cannot marshal.
pub fn unsupported(what: &str, reply: &mut Parcel, oneway: bool) -> StatusT {
    if !oneway {
        Status::unsupported(what).write_header(reply);
    }
    OK
}

// ---- strings ------------------------------------------------------------------------

/// `Parcel.writeString`: a String16, `-1` for null.
pub fn write_string(p: &mut Parcel, s: Option<&str>) -> PResult<()> {
    p.write_string16(s);
    Ok(())
}

/// `Parcel.writeString8`: int32 byte length (`-1` null), the UTF-8 bytes, a NUL, padded to 4.
pub fn write_string8(p: &mut Parcel, s: Option<&str>) -> PResult<()> {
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
    Ok(())
}

/// `Parcel.readString8`.
pub fn read_string8(p: &mut Parcel) -> PResult<Option<String>> {
    let len = p.read_i32()?;
    if len < 0 {
        return Ok(None);
    }
    let len = len as usize;
    let padded = (len + 1 + 3) & !3;
    if padded > p.data_avail() {
        return Err(NOT_ENOUGH_DATA);
    }
    let pos = p.data_position();
    let s = String::from_utf8_lossy(&p.data()[pos..pos + len]).into_owned();
    p.set_data_position(pos + padded)?;
    Ok(Some(s))
}

/// `CharSequence` with the AIDL Java backend: `writeTypedObject`-style marker `1` (or `0` for null), then
/// `TextUtils.writeToParcel`: kind `1` (no spans) and a `writeString8`.
pub fn write_char_sequence(p: &mut Parcel, s: Option<&str>) -> PResult<()> {
    match s {
        None => p.write_i32(0),
        Some(s) => {
            p.write_i32(1);
            p.write_i32(1);
            write_string8(p, Some(s))?;
        }
    }
    Ok(())
}

/// Reads what `TextUtils.CHAR_SEQUENCE_CREATOR` reads. A styled text (kind `0`, followed by span data of
/// unknown layout) is refused with `BAD_VALUE`: only plain text is supported.
pub fn read_char_sequence(p: &mut Parcel) -> PResult<Option<String>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    let kind = p.read_i32()?;
    let s = read_string8(p)?;
    if s.is_some() && kind != 1 {
        return Err(BAD_VALUE);
    }
    Ok(s)
}

// ---- binder objects and descriptors ---------------------------------------------------

/// `Parcel.writeRawFileDescriptor` (a `FileDescriptor`): the descriptor as a binder object.
// UNVERIFIED: Parcel.java delegates to `nativeWriteFileDescriptor` (android_os_Parcel.cpp, not in the checkout); a plain
// fd object with no extra word is assumed, as `ParcelFileDescriptor.writeToParcel` relies on the same call.
pub fn write_raw_fd(p: &mut Parcel, fd: Option<&OwnedFd>) -> PResult<()> {
    let fd = fd.ok_or(BAD_VALUE)?;
    p.write_file_descriptor(fd.as_fd())
}

pub fn read_raw_fd(p: &mut Parcel) -> PResult<OwnedFd> {
    p.read_file_descriptor()
}

/// `ParcelFileDescriptor` through `Parcel.writeTypedObject`: marker `1`, then
/// `ParcelFileDescriptor.writeToParcel`: int32 "has comm channel" (`0`), the descriptor. Null is `0`.
pub fn write_pfd(p: &mut Parcel, fd: Option<&OwnedFd>) -> PResult<()> {
    match fd {
        None => p.write_i32(0),
        Some(fd) => {
            p.write_i32(1);
            p.write_i32(0);
            p.write_file_descriptor(fd.as_fd())?;
        }
    }
    Ok(())
}

// UNVERIFIED: a comm channel (written by `ParcelFileDescriptor.createReliablePipe`) is read and dropped, never written.
/// The reader of `ParcelFileDescriptor.CREATOR`: int32 comm flag, the descriptor, the comm channel
/// (dropped) when the flag is set.
pub fn read_pfd(p: &mut Parcel) -> PResult<Option<OwnedFd>> {
    if p.read_i32()? == 0 {
        return Ok(None);
    }
    let comm = p.read_i32()?;
    let fd = p.read_file_descriptor()?;
    if comm != 0 {
        let _ = p.read_file_descriptor()?;
    }
    Ok(Some(fd))
}

// ---- arrays, lists, maps ------------------------------------------------------------------

/// A list/array: int32 count (`-1` for null), then each element (`writeStringList`, `writeTypedList`,
/// `writeIntArray`, `writeBinderList`...).
pub fn write_list_with<T>(
    p: &mut Parcel,
    v: Option<&[T]>,
    mut f: impl FnMut(&mut Parcel, &T) -> PResult<()>,
) -> PResult<()> {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for e in v {
                f(p, e)?;
            }
        }
    }
    Ok(())
}

pub fn read_list_with<T>(
    p: &mut Parcel,
    mut f: impl FnMut(&mut Parcel) -> PResult<T>,
) -> PResult<Option<Vec<T>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    // every element takes at least one word
    if n as usize > p.data_avail() / 4 {
        return Err(NOT_ENOUGH_DATA);
    }
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        out.push(f(p)?);
    }
    Ok(Some(out))
}

/// A `byte[]`-backed enum array (`@Backing(type="byte") enum E`): written as `writeByteArray` (raw bytes).
pub fn write_byte_array_with<T>(p: &mut Parcel, v: Option<&[T]>, f: impl Fn(&T) -> u8) -> PResult<()> {
    let bytes: Option<Vec<u8>> = v.map(|v| v.iter().map(f).collect());
    p.write_byte_array(bytes.as_deref());
    Ok(())
}

pub fn read_byte_array_with<T>(p: &mut Parcel, f: impl Fn(u8) -> T) -> PResult<Option<Vec<T>>> {
    Ok(p.read_byte_array()?.map(|b| b.into_iter().map(f).collect()))
}

/// `Map<String, V>` as the Java backend writes it: int32 count (`-1` null), then per entry a String16 key and the value.
pub fn write_map<V>(
    p: &mut Parcel,
    v: Option<&BTreeMap<String, V>>,
    mut f: impl FnMut(&mut Parcel, &V) -> PResult<()>,
) -> PResult<()> {
    match v {
        None => p.write_i32(-1),
        Some(m) => {
            p.write_i32(m.len() as i32);
            for (k, e) in m {
                p.write_string16(Some(k));
                f(p, e)?;
            }
        }
    }
    Ok(())
}

pub fn read_map<V>(
    p: &mut Parcel,
    mut f: impl FnMut(&mut Parcel) -> PResult<V>,
) -> PResult<Option<BTreeMap<String, V>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if n as usize > p.data_avail() / 8 {
        return Err(NOT_ENOUGH_DATA);
    }
    let mut out = BTreeMap::new();
    for _ in 0..n {
        let k = p.read_string16()?.unwrap_or_default();
        out.insert(k, f(p)?);
    }
    Ok(Some(out))
}

/// The length the caller of an `out` array passes so the callee can size it (the stub reads
/// `int _arg_length = data.readInt()`; more than 1,000,000 is a `BadParcelableException`; `-1` is null).
// UNVERIFIED: an `out` array whose length arrives as -1 (a null in Java) is created empty and answered as an empty array.
pub fn read_out_len(p: &mut Parcel) -> PResult<Option<usize>> {
    let n = p.read_i32()?;
    if n > 1_000_000 {
        return Err(BAD_VALUE);
    }
    Ok(if n < 0 { None } else { Some(n as usize) })
}

/// A vector of `n` default values (the array a stub creates for an `out` parameter).
pub fn default_vec<T: Default>(n: Option<usize>) -> Vec<T> {
    (0..n.unwrap_or(0)).map(|_| T::default()).collect()
}

// ---- Bundle ------------------------------------------------------------------------

/// `android.os.Bundle` / `PersistableBundle` carried as raw bytes (the map inside is not interpreted).
/// Wire (`BaseBundle.writeToParcelInner`): int32 byte length of the payload (`0` = empty and nothing else), int32 magic
/// (`0x4C444E42` Java, `0x4C444E44` native), the payload, a boolean "has intent".
/// Binder objects and file descriptors inside the payload are not preserved.
// UNVERIFIED: a Bundle holding binders/fds loses them (the payload is copied as bytes, its object table is not).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bundle {
    pub magic: i32,
    pub data: Vec<u8>,
    pub has_intent: bool,
}

pub const BUNDLE_MAGIC: i32 = 0x4C44_4E42;
pub const BUNDLE_MAGIC_NATIVE: i32 = 0x4C44_4E44;

impl Parcelable for Bundle {
    fn write_to_parcel(&self, p: &mut Parcel) {
        if self.data.is_empty() {
            p.write_i32(0);
            return;
        }
        p.write_i32(self.data.len() as i32);
        p.write_i32(if self.magic == 0 { BUNDLE_MAGIC } else { self.magic });
        p.write_bytes_padded(&self.data);
        p.write_bool(self.has_intent);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let len = p.read_i32()?;
        if len < 0 || len % 4 != 0 {
            return Err(BAD_VALUE);
        }
        if len == 0 {
            return Ok(Bundle::default());
        }
        let magic = p.read_i32()?;
        if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
            return Err(BAD_VALUE);
        }
        let len = len as usize;
        if len > p.data_avail() {
            return Err(NOT_ENOUGH_DATA);
        }
        let pos = p.data_position();
        let data = p.data()[pos..pos + len].to_vec();
        p.set_data_position(pos + len)?;
        let has_intent = p.read_bool()?;
        Ok(Bundle { magic, data, has_intent })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::status::EX_NULL_POINTER;

    #[test]
    fn string8_layout() {
        let mut p = Parcel::new();
        write_string8(&mut p, Some("abc")).unwrap();
        write_string8(&mut p, None).unwrap();
        // len 3, 'a' 'b' 'c' NUL (4 bytes, already aligned), -1
        assert_eq!(p.data(), &[3, 0, 0, 0, b'a', b'b', b'c', 0, 0xff, 0xff, 0xff, 0xff]);
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("abc"));
        assert_eq!(read_string8(&mut p).unwrap(), None);
        let mut p = Parcel::new();
        write_string8(&mut p, Some("héllo")).unwrap();
        p.rewind();
        assert_eq!(read_string8(&mut p).unwrap().as_deref(), Some("héllo"));
    }

    #[test]
    fn char_sequence_layout() {
        let mut p = Parcel::new();
        write_char_sequence(&mut p, Some("hi")).unwrap();
        write_char_sequence(&mut p, None).unwrap();
        // marker 1, kind 1, len 2, 'h' 'i' NUL pad, marker 0
        assert_eq!(p.data(), &[1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, b'h', b'i', 0, 0, 0, 0, 0, 0]);
        p.rewind();
        assert_eq!(read_char_sequence(&mut p).unwrap().as_deref(), Some("hi"));
        assert_eq!(read_char_sequence(&mut p).unwrap(), None);
    }

    #[test]
    fn styled_char_sequence_is_refused() {
        let mut p = Parcel::new();
        p.write_i32(1); // marker
        p.write_i32(0); // kind: Spanned
        write_string8(&mut p, Some("x")).unwrap();
        p.rewind();
        assert_eq!(read_char_sequence(&mut p), Err(BAD_VALUE));
    }

    #[test]
    fn lists_maps_and_limits() {
        let mut p = Parcel::new();
        write_list_with(&mut p, Some(&[1i32, 2, 3]), |p, e| {
            p.write_i32(*e);
            Ok(())
        })
        .unwrap();
        write_list_with::<i32>(&mut p, None, |_, _| Ok(())).unwrap();
        let mut m = BTreeMap::new();
        m.insert("k".to_string(), 7i32);
        write_map(&mut p, Some(&m), |p, e| {
            p.write_i32(*e);
            Ok(())
        })
        .unwrap();
        p.rewind();
        assert_eq!(read_list_with(&mut p, |p| p.read_i32()).unwrap(), Some(vec![1, 2, 3]));
        assert_eq!(read_list_with(&mut p, |p| p.read_i32()).unwrap(), None);
        assert_eq!(read_map(&mut p, |p| p.read_i32()).unwrap(), Some(m));
        let mut p = Parcel::new();
        p.write_i32(1_000_000);
        p.rewind();
        assert!(read_list_with(&mut p, |p| p.read_i32()).is_err());
        let mut p = Parcel::new();
        p.write_i32(1_000_001);
        p.rewind();
        assert_eq!(read_out_len(&mut p), Err(BAD_VALUE));
    }

    #[test]
    fn byte_backed_enum_arrays_are_byte_arrays() {
        let mut p = Parcel::new();
        write_byte_array_with(&mut p, Some(&[1i8, 2, 3]), |e| *e as u8).unwrap();
        assert_eq!(p.data(), &[3, 0, 0, 0, 1, 2, 3, 0]);
        p.rewind();
        assert_eq!(read_byte_array_with(&mut p, |b| b as i8).unwrap(), Some(vec![1, 2, 3]));
    }

    #[test]
    fn bundle_roundtrip_and_empty() {
        let b = Bundle { magic: BUNDLE_MAGIC, data: vec![1, 2, 3, 4, 5, 6, 7, 8], has_intent: true };
        let mut p = Parcel::new();
        b.write_to_parcel(&mut p);
        Bundle::default().write_to_parcel(&mut p);
        assert_eq!(&p.data()[..8], &[8, 0, 0, 0, b'B', b'N', b'D', b'L']);
        p.rewind();
        assert_eq!(Bundle::read_from_parcel(&mut p).unwrap(), b);
        assert_eq!(Bundle::read_from_parcel(&mut p).unwrap(), Bundle::default());
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn arg_errors_become_replies() {
        let mut r = Parcel::new();
        assert_eq!(arg_err(ArgErr::Null("x"), &mut r, false), OK);
        r.rewind();
        let e = Status::read_header(&mut r).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_NULL_POINTER));
        let mut r = Parcel::new();
        assert_eq!(arg_err(ArgErr::Status(BAD_VALUE), &mut r, false), BAD_VALUE);
        let mut r = Parcel::new();
        assert_eq!(arg_err(ArgErr::Null("x"), &mut r, true), OK);
        assert_eq!(r.data_size(), 0, "no reply for a oneway call");
    }
}
