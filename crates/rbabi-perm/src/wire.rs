//! Small `Parcel` idioms shared by the types of this crate (all from `android/os/Parcel.java`, Android 16 QPR2).

use rbabi_app::util::check_count;
use rbbinder::status::*;
use rbbinder::{PResult, Parcel};

/// `VirtualDeviceManager.PERSISTENT_DEVICE_ID_DEFAULT` = `"default:" + Context.DEVICE_ID_DEFAULT`
/// (companion/virtual/VirtualDeviceManager.java:183, content/Context.java:163).
pub const PERSISTENT_DEVICE_ID_DEFAULT: &str = "default:0";

/// `Parcel.writeByte`: an int32 (Parcel.java `writeByte(byte val) { writeInt(val); }`).
pub(crate) fn write_byte(p: &mut Parcel, v: u8) {
    p.write_i32(v as i8 as i32);
}
/// `Parcel.readByte`: `(byte) readInt()`.
pub(crate) fn read_byte(p: &mut Parcel) -> PResult<u8> {
    Ok(p.read_i32()? as u8)
}

/// `Parcel.writeValue(String)`: `VAL_STRING (0)` then `writeString`; a null is `VAL_NULL (-1)` alone
/// (Parcel.java:2645-2680, `getValueType`, `writeValue(int, Object)`).
pub(crate) fn write_value_string(p: &mut Parcel, s: Option<&str>) {
    match s {
        None => p.write_i32(-1),
        Some(s) => {
            p.write_i32(0);
            p.write_str16(s);
        }
    }
}

/// `Parcel.readValue` for a key / value that must be a `String` or null.
pub(crate) fn read_value_string(p: &mut Parcel) -> PResult<Option<String>> {
    match p.read_i32()? {
        -1 => Ok(None),
        0 => p.read_string16(),
        _ => Err(BAD_TYPE),
    }
}

/// A count of elements that each take at least `min` bytes (hostile-parcel guard).
pub(crate) fn count(p: &Parcel, n: i32, min: usize) -> PResult<usize> {
    check_count(p, n, min)
}

/// `Parcel.writeStringList` (Parcel.java:2373): int32 N (-1 null), N x String16.
pub(crate) fn write_string_list(p: &mut Parcel, v: &[String]) {
    p.write_i32(v.len() as i32);
    for s in v {
        p.write_str16(s);
    }
}

/// `Parcel.readStringList` / `createStringArrayList` (null -> empty).
pub(crate) fn read_string_list(p: &mut Parcel) -> PResult<Vec<String>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(Vec::new());
    }
    let n = count(p, n, 4)?;
    let mut out = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        out.push(p.read_string16()?.unwrap_or_default());
    }
    Ok(out)
}

/// The `Option<String>` of a String16 field that Java writes with `writeString`.
pub(crate) fn rs(p: &mut Parcel) -> PResult<Option<String>> {
    p.read_string16()
}
