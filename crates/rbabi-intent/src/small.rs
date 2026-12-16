//! Small shared Parcelables and parcel helpers apps send everywhere.
//!
//! * `UserHandle` (os/UserHandle.java:631-690): a single int32.
//! * `ParcelUuid` (os/ParcelUuid.java): most- then least-significant bits, two int64.
//! * The single-binder classes: `Messenger` (os/Messenger.java:96), `ResultReceiver`
//!   (os/ResultReceiver.java:114), `RemoteCallback` (os/RemoteCallback.java:99),
//!   `IntentSender` (content/IntentSender.java:423), `PendingIntent`
//!   (app/PendingIntent.java:1493): `writeStrongBinder(target.asBinder())` and nothing else.
//!   Their `CREATOR`s read a strong binder; `Messenger`/`IntentSender`/`PendingIntent` return a
//!   null *object* for a null binder, `ResultReceiver`/`RemoteCallback` build an object around it.
//! * `SparseArray<Value>`, `SparseBooleanArray`, `SparseIntArray`, `ArrayMap<String,Value>`
//!   helpers (Parcel.java:1652, :1667, :1685, :1488).
//!
//! `PendingIntent`'s `OnMarshaledListener`s (PendingIntent.java:1495) are in-process hooks that
//! may append data after the binder; none is installed by default and none is modelled.

use rbabi_base::Rect;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::bundle::BundleMap;
use crate::registry::ClassRegistry;
use crate::util::*;
use crate::value::{NamedParcelable, Value};

// ---- UserHandle -----------------------------------------------------------------------------

/// `android.os.UserHandle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UserHandle(pub i32);

impl UserHandle {
    pub const PER_USER_RANGE: i32 = 100_000; // UserHandle.java:49
    pub const USER_ALL: i32 = -1;
    pub const USER_CURRENT: i32 = -2;
    pub const USER_CURRENT_OR_SELF: i32 = -3;
    pub const USER_NULL: i32 = -10000;
    pub const USER_SYSTEM: i32 = 0;
    pub const MIN_SECONDARY_USER_ID: i32 = 10;

    pub const SYSTEM: UserHandle = UserHandle(0);
    pub const ALL: UserHandle = UserHandle(-1);
    pub const CURRENT: UserHandle = UserHandle(-2);

    pub fn of(user_id: i32) -> Self {
        UserHandle(user_id)
    }
    pub fn identifier(self) -> i32 {
        self.0
    }
    /// `UserHandle.getUserId(uid)`.
    pub fn user_id_of_uid(uid: i32) -> i32 {
        uid / Self::PER_USER_RANGE
    }
    /// `UserHandle.getAppId(uid)`.
    pub fn app_id(uid: i32) -> i32 {
        uid % Self::PER_USER_RANGE
    }
    /// `UserHandle.getUid(userId, appId)`.
    pub fn uid(user_id: i32, app_id: i32) -> i32 {
        user_id * Self::PER_USER_RANGE + (app_id % Self::PER_USER_RANGE)
    }

    /// `UserHandle.writeToParcel(h, out)`: null is `USER_NULL`.
    pub fn write_nullable(p: &mut Parcel, h: Option<UserHandle>) {
        p.write_i32(h.map_or(Self::USER_NULL, |h| h.0));
    }
    /// `UserHandle.readFromParcel(in)`.
    pub fn read_nullable(p: &mut Parcel) -> PResult<Option<UserHandle>> {
        let h = p.read_i32()?;
        Ok((h != Self::USER_NULL).then_some(UserHandle(h)))
    }
}

impl Parcelable for UserHandle {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.0);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(UserHandle(p.read_i32()?))
    }
}
impl NamedParcelable for UserHandle {
    const CLASS_NAME: &'static str = "android.os.UserHandle";
}

// ---- ParcelUuid -----------------------------------------------------------------------------

/// `android.os.ParcelUuid` (wraps a `java.util.UUID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParcelUuid {
    pub most_significant_bits: i64,
    pub least_significant_bits: i64,
}

impl ParcelUuid {
    pub fn new(most: i64, least: i64) -> Self {
        ParcelUuid { most_significant_bits: most, least_significant_bits: least }
    }
    /// `UUID.fromString("8-4-4-4-12")`.
    pub fn from_string(s: &str) -> Option<Self> {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() != 5 {
            return None;
        }
        let h = |x: &str| u64::from_str_radix(x, 16).ok();
        let (a, b, c, d, e) = (h(parts[0])?, h(parts[1])?, h(parts[2])?, h(parts[3])?, h(parts[4])?);
        let most = (a << 32) | ((b & 0xffff) << 16) | (c & 0xffff);
        let least = ((d & 0xffff) << 48) | (e & 0xffff_ffff_ffff);
        Some(ParcelUuid::new(most as i64, least as i64))
    }
}

impl std::fmt::Display for ParcelUuid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (m, l) = (self.most_significant_bits as u64, self.least_significant_bits as u64);
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            m >> 32,
            (m >> 16) & 0xffff,
            m & 0xffff,
            l >> 48,
            l & 0xffff_ffff_ffff
        )
    }
}

impl Parcelable for ParcelUuid {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.most_significant_bits);
        p.write_i64(self.least_significant_bits);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ParcelUuid { most_significant_bits: p.read_i64()?, least_significant_bits: p.read_i64()? })
    }
}
impl NamedParcelable for ParcelUuid {
    const CLASS_NAME: &'static str = "android.os.ParcelUuid";
}

// ---- Rect is `rbabi_base::Rect`; give it its Java class name ----------------------------------

impl NamedParcelable for Rect {
    const CLASS_NAME: &'static str = "android.graphics.Rect";
}

// ---- single-binder classes ----------------------------------------------------------------------

macro_rules! binder_parcelable {
    ($(#[$m:meta])* $name:ident, $class:literal, null_object = $null_obj:literal) => {
        $(#[$m])*
        #[derive(Debug, Clone)]
        pub struct $name {
            /// The target binder (`None` only for a `ResultReceiver`/`RemoteCallback` read from a null binder).
            pub binder: Option<SpIBinder>,
        }

        impl $name {
            pub fn new(binder: SpIBinder) -> Self {
                $name { binder: Some(binder) }
            }
            /// The "...OrNullToParcel" static: the binder, or a null binder for `None`.
            pub fn write_nullable(p: &mut Parcel, v: Option<&$name>) {
                p.write_strong_binder(v.and_then(|v| v.binder.as_ref()));
            }
            /// The "...OrNullFromParcel" / `CREATOR` read: `None` for a null binder (for the classes whose
            /// `CREATOR` yields a null object); `ResultReceiver`/`RemoteCallback` always yield an object.
            pub fn read_nullable(p: &mut Parcel) -> PResult<Option<$name>> {
                let b = p.read_strong_binder()?;
                if b.is_none() && $null_obj {
                    return Ok(None);
                }
                Ok(Some($name { binder: b }))
            }
        }

        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                match (&self.binder, &other.binder) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.ptr_eq(b),
                    _ => false,
                }
            }
        }

        impl Parcelable for $name {
            fn write_to_parcel(&self, p: &mut Parcel) {
                p.write_strong_binder(self.binder.as_ref());
            }
            fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
                Self::read_nullable(p)?.ok_or(UNEXPECTED_NULL)
            }
        }

        impl NamedParcelable for $name {
            const CLASS_NAME: &'static str = $class;
        }
    };
}

binder_parcelable!(
    /// `android.os.Messenger` (wraps an `IMessenger` binder).
    Messenger, "android.os.Messenger", null_object = true);
binder_parcelable!(
    /// `android.content.IntentSender` (wraps an `IIntentSender` binder).
    IntentSender, "android.content.IntentSender", null_object = true);
binder_parcelable!(
    /// `android.app.PendingIntent` (wraps an `IIntentSender` binder; `CREATOR` returns null for a null binder).
    PendingIntent, "android.app.PendingIntent", null_object = true);
binder_parcelable!(
    /// `android.os.ResultReceiver` (`ResultReceiver(Parcel)` wraps whatever binder it reads, even null).
    ResultReceiver, "android.os.ResultReceiver", null_object = false);
binder_parcelable!(
    /// `android.os.RemoteCallback` (wraps an `IRemoteCallback` binder).
    RemoteCallback, "android.os.RemoteCallback", null_object = false);

// ---- sparse arrays and array maps -------------------------------------------------------------------

/// `Parcel.writeSparseArray` (Parcel.java:1652): int32 N (-1 null), then (int32 key, writeValue(value)).
pub fn write_sparse_array(p: &mut Parcel, v: Option<&[(i32, Value)]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for (k, val) in v {
                p.write_i32(*k);
                val.write(p);
            }
        }
    }
}

/// `Parcel.readSparseArray`.
pub fn read_sparse_array(p: &mut Parcel) -> AbiResult<Option<Vec<(i32, Value)>>> {
    let reg = ClassRegistry::global();
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 8 {
        return Err(AbiError::bad("sparse array length exceeds the parcel"));
    }
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let k = p.read_i32()?;
        out.push((k, Value::read_with(p, &reg)?));
    }
    Ok(Some(out))
}

/// `Parcel.writeSparseBooleanArray` (:1667): N, then (key, boolean as int).
pub fn write_sparse_boolean_array(p: &mut Parcel, v: Option<&[(i32, bool)]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for (k, b) in v {
                p.write_i32(*k);
                p.write_i32(*b as i32);
            }
        }
    }
}

pub fn read_sparse_boolean_array(p: &mut Parcel) -> PResult<Option<Vec<(i32, bool)>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 8 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| Ok((p.read_i32()?, (p.read_i32()? as i8) == 1))).collect::<PResult<Vec<_>>>().map(Some)
}

/// `Parcel.writeSparseIntArray` (:1685): N, then (key, value).
pub fn write_sparse_int_array(p: &mut Parcel, v: Option<&[(i32, i32)]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for (k, x) in v {
                p.write_i32(*k);
                p.write_i32(*x);
            }
        }
    }
}

pub fn read_sparse_int_array(p: &mut Parcel) -> PResult<Option<Vec<(i32, i32)>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 8 {
        return Err(BAD_VALUE);
    }
    (0..n).map(|_| Ok((p.read_i32()?, p.read_i32()?))).collect::<PResult<Vec<_>>>().map(Some)
}

/// `Parcel.writeArrayMap` / `writeArrayMapInternal`: int32 N (-1 null), (String16 key, writeValue(value)) in
/// `ArrayMap` (hash) order.
pub fn write_array_map(p: &mut Parcel, m: Option<&BundleMap>) {
    match m {
        None => p.write_i32(-1),
        Some(m) => m.write_array_map(p),
    }
}

/// `Parcel.readArrayMap`: `None` for N < 0.
pub fn read_array_map(p: &mut Parcel) -> AbiResult<Option<BundleMap>> {
    let save = p.data_position();
    if p.read_i32()? < 0 {
        return Ok(None);
    }
    p.set_data_position(save)?;
    BundleMap::read_array_map(p, &ClassRegistry::global()).map(Some)
}

/// `Parcel.writeTypedArrayMap` (:1534): N (-1 null), then (String16 key, writeTypedObject(value)).
pub fn write_typed_array_map<T: Parcelable>(p: &mut Parcel, m: Option<&[(String, Option<T>)]>) {
    match m {
        None => p.write_i32(-1),
        Some(m) => {
            p.write_i32(m.len() as i32);
            for (k, v) in m {
                p.write_string16(Some(k));
                rbbinder::parcelable::write_typed_object(p, v.as_ref());
            }
        }
    }
}

pub fn read_typed_array_map<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<(String, Option<T>)>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / 8 {
        return Err(BAD_VALUE);
    }
    (0..n)
        .map(|_| {
            let k = p.read_string16()?.unwrap_or_default();
            Ok((k, rbbinder::parcelable::read_typed_object::<T>(p)?))
        })
        .collect::<PResult<Vec<_>>>()
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc() -> SpIBinder {
        crate::util::test_binder()
    }

    #[test]
    fn user_handle_layout_and_null() {
        let mut p = Parcel::new();
        UserHandle(10).write_to_parcel(&mut p);
        UserHandle::write_nullable(&mut p, None);
        UserHandle::write_nullable(&mut p, Some(UserHandle::ALL));
        assert_eq!(p.data(), &[10, 0, 0, 0, 0xf0, 0xd8, 0xff, 0xff, 255, 255, 255, 255]); // -10000 = 0xffffd8f0
        p.rewind();
        assert_eq!(UserHandle::read_from_parcel(&mut p).unwrap(), UserHandle(10));
        assert_eq!(UserHandle::read_nullable(&mut p).unwrap(), None);
        assert_eq!(UserHandle::read_nullable(&mut p).unwrap(), Some(UserHandle::ALL));
        assert_eq!(UserHandle::uid(10, 1234), 1_001_234);
        assert_eq!(UserHandle::user_id_of_uid(1_001_234), 10);
        assert_eq!(UserHandle::app_id(1_001_234), 1234);
    }

    #[test]
    fn parcel_uuid_two_longs() {
        let u = ParcelUuid::from_string("0000110b-0000-1000-8000-00805f9b34fb").unwrap();
        assert_eq!(u.to_string(), "0000110b-0000-1000-8000-00805f9b34fb");
        assert_eq!(u.most_significant_bits, 0x0000110b_0000_1000);
        assert_eq!(u.least_significant_bits as u64, 0x8000_00805f9b34fb);
        let mut p = Parcel::new();
        u.write_to_parcel(&mut p);
        assert_eq!(p.data_size(), 16);
        p.rewind();
        assert_eq!(ParcelUuid::read_from_parcel(&mut p).unwrap(), u);
        assert_eq!(ParcelUuid::from_string("nope"), None);
    }

    #[test]
    fn binder_classes_write_one_binder() {
        let b = svc();
        let mut p = Parcel::new();
        Messenger::new(b.clone()).write_to_parcel(&mut p);
        assert_eq!(p.data_size(), 28, "one flat_binder_object (24) + the int32 stability word libbinder writes after it");
        p.rewind();
        assert!(Messenger::read_from_parcel(&mut p).unwrap().binder.unwrap().ptr_eq(&b));
    }

    #[test]
    fn null_binder_semantics_differ_per_class() {
        let mut p = Parcel::new();
        Messenger::write_nullable(&mut p, None);
        PendingIntent::write_nullable(&mut p, None);
        ResultReceiver::write_nullable(&mut p, None);
        p.rewind();
        assert_eq!(Messenger::read_nullable(&mut p).unwrap(), None);
        assert_eq!(PendingIntent::read_nullable(&mut p).unwrap(), None);
        // ResultReceiver(Parcel) wraps asInterface(null) = null but is still an object
        assert_eq!(ResultReceiver::read_nullable(&mut p).unwrap(), Some(ResultReceiver { binder: None }));
    }

    #[test]
    fn sparse_helpers_roundtrip() {
        let mut p = Parcel::new();
        write_sparse_array(&mut p, Some(&[(1, Value::Int(5)), (9, Value::Null)]));
        write_sparse_boolean_array(&mut p, Some(&[(2, true), (3, false)]));
        write_sparse_int_array(&mut p, Some(&[(4, -1)]));
        write_sparse_array(&mut p, None);
        p.rewind();
        assert_eq!(read_sparse_array(&mut p).unwrap(), Some(vec![(1, Value::Int(5)), (9, Value::Null)]));
        assert_eq!(read_sparse_boolean_array(&mut p).unwrap(), Some(vec![(2, true), (3, false)]));
        assert_eq!(read_sparse_int_array(&mut p).unwrap(), Some(vec![(4, -1)]));
        assert_eq!(read_sparse_array(&mut p).unwrap(), None);
    }

    #[test]
    fn array_map_and_typed_array_map() {
        let mut m = BundleMap::new();
        m.put("b", Value::Int(2));
        m.put("a", Value::Int(1));
        let mut p = Parcel::new();
        write_array_map(&mut p, Some(&m));
        write_array_map(&mut p, None);
        write_typed_array_map(&mut p, Some(&[("u".to_string(), Some(UserHandle(3))), ("n".to_string(), None)]));
        p.rewind();
        let back = read_array_map(&mut p).unwrap().unwrap();
        assert_eq!(back.keys().collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(read_array_map(&mut p).unwrap(), None);
        assert_eq!(
            read_typed_array_map::<UserHandle>(&mut p).unwrap(),
            Some(vec![("u".to_string(), Some(UserHandle(3))), ("n".to_string(), None)])
        );
    }
}
