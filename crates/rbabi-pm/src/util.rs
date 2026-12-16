//! Small helpers shared by the types of this crate (all over the public `rbbinder::Parcel` API).

use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use rbabi_app::util::check_count;
pub use rbabi_app::util::{read_char_sequence, write_char_sequence};
pub use rbabi_app::ParcelExt;
pub use rbabi_intent::util::java_string_hash;

/// `android.os.UserHandle.USER_CURRENT`.
pub const USER_CURRENT: i32 = -2;

/// Java class names (`Class.getName()`) written by `Parcel.writeParcelable` / `ParceledListSlice`.
pub mod classes {
    pub const PACKAGE_INFO: &str = "android.content.pm.PackageInfo";
    pub const RESOLVE_INFO: &str = "android.content.pm.ResolveInfo";
    pub const APPLICATION_INFO: &str = "android.content.pm.ApplicationInfo";
    pub const ACTIVITY_INFO: &str = "android.content.pm.ActivityInfo";
    pub const SERVICE_INFO: &str = "android.content.pm.ServiceInfo";
    pub const PROVIDER_INFO: &str = "android.content.pm.ProviderInfo";
    pub const INSTRUMENTATION_INFO: &str = "android.content.pm.InstrumentationInfo";
    pub const FEATURE_INFO: &str = "android.content.pm.FeatureInfo";
    pub const SHARED_LIBRARY_INFO: &str = "android.content.pm.SharedLibraryInfo";
    pub const VERSIONED_PACKAGE: &str = "android.content.pm.VersionedPackage";
    pub const SIGNING_INFO: &str = "android.content.pm.SigningInfo";
    pub const INTENT_FILTER: &str = "android.content.IntentFilter";
    pub const SESSION_INFO: &str = "android.content.pm.PackageInstaller$SessionInfo";
    pub const SESSION_PARAMS: &str = "android.content.pm.PackageInstaller$SessionParams";
    pub const INSTANT_APP_INFO: &str = "android.content.pm.InstantAppInfo";
    pub const PROPERTY: &str = "android.content.pm.PackageManager$Property";
    pub const PERMISSION_INFO: &str = "android.content.pm.PermissionInfo";
}

/// `Parcel.writeString8Array` of a never-null-element array (`None` = null array).
pub fn write_s8_array(p: &mut Parcel, v: Option<&[String]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for s in v {
                p.write_string8(Some(s));
            }
        }
    }
}

/// `Parcel.createString8Array` (a null element reads as the empty string: Java never writes one here).
pub fn read_s8_array(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    Ok(p.read_string8_array()?.map(|v| v.into_iter().map(Option::unwrap_or_default).collect()))
}

/// `Parcel.writeStringList` / `writeStringArray` (String16 elements, `None` = -1).
pub fn write_s16_list(p: &mut Parcel, v: Option<&[String]>) {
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

/// `Parcel.createStringArrayList` / `createStringArray`.
pub fn read_s16_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    Ok(p.read_string16_list()?.map(|v| v.into_iter().map(Option::unwrap_or_default).collect()))
}

/// `Parcel.writeIntArray`.
pub fn write_int_array(p: &mut Parcel, v: Option<&[i32]>) {
    p.write_i32_array(v)
}

/// `Parcel.createIntArray`.
pub fn read_int_array(p: &mut Parcel) -> PResult<Option<Vec<i32>>> {
    p.read_i32_array()
}

/// `Parcel.writeTypedArray` / `writeTypedList`: int32 N (-1 null), each element `1` + data.
pub fn write_typed_array<T: Parcelable>(p: &mut Parcel, v: Option<&[T]>) {
    rbbinder::parcelable::write_typed_list(p, v)
}

/// `Parcel.createTypedArray(CREATOR)` / `createTypedArrayList`. A null element is an error.
pub fn read_typed_array<T: Parcelable>(p: &mut Parcel) -> PResult<Option<Vec<T>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 4)?;
    let mut out = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        if p.read_i32()? == 0 {
            return Err(UNEXPECTED_NULL);
        }
        out.push(T::read_from_parcel(p)?);
    }
    Ok(Some(out))
}

/// `Parcel.writeTypedObject`.
pub fn write_typed_object<T: Parcelable>(p: &mut Parcel, v: Option<&T>) {
    rbbinder::parcelable::write_typed_object(p, v)
}

/// `Parcel.readTypedObject`.
pub fn read_typed_object<T: Parcelable>(p: &mut Parcel) -> PResult<Option<T>> {
    rbbinder::parcelable::read_typed_object(p)
}

/// `writeInt(1)` + object, or `writeInt(0)` (the hand written "has" flag of `PackageInfo`).
pub fn write_has<T>(p: &mut Parcel, v: Option<&T>, w: impl FnOnce(&T, &mut Parcel)) {
    match v {
        Some(v) => {
            p.write_i32(1);
            w(v, p);
        }
        None => p.write_i32(0),
    }
}

/// `Parcel.writeParcelable` with a given class name (String16 name, then the data; null = null string).
pub fn write_parcelable<T: Parcelable>(p: &mut Parcel, class: &str, v: Option<&T>) {
    rbabi_app::util::write_parcelable(p, class, v)
}

/// `Parcel.readParcelable(loader, clazz)`: the class name must be `class`.
pub fn read_parcelable<T: Parcelable>(p: &mut Parcel, class: &str) -> PResult<Option<T>> {
    rbabi_app::util::read_parcelable(p, class)
}

/// `Parcel.writeByteArray` of a non-null array.
pub fn write_bytes(p: &mut Parcel, b: &[u8]) {
    p.write_byte_array(Some(b))
}

/// `Parcel.writeFloat`/`readFloat` are `write_f32`/`read_f32`; this is the `boolean` of `writeBoolean`.
pub fn bool_of(v: i32) -> bool {
    v != 0
}
