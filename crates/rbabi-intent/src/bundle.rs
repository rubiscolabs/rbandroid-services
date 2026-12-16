//! `Bundle`, `BaseBundle` and `PersistableBundle` on the wire.
//!
//! Spec: frameworks/base/core/java/android/os/BaseBundle.java
//!
//! `BaseBundle.writeToParcelInner` (BaseBundle.java:1853-1902):
//!
//! ```text
//!   empty bundle (no entries / EMPTY_PARCEL):   int32 0                      (:1877, :1865)
//!   otherwise:  int32 length                    bytes of `body`, magic excluded
//!               int32 magic                     0x4C444E42 'BNDL' (Java) or
//!                                               0x4C444E44 'BNDN' (written by native code)
//!               body                            writeArrayMapInternal: int32 N,
//!                                               N x { String16 key, writeValue(value) }
//!               int32 mHasIntent                writeBoolean(mHasIntent)   (:1872, :1896)
//!   null (Parcel.writeBundle(null), Parcel.java:1568):  int32 -1
//! ```
//!
//! `mHasIntent` (a boolean after the blob) is new in Android 16 and is not
//! written for an empty bundle. `readFromParcelInner` (:1904-1960) checks
//! `length % 4 == 0` and the magic, then reads the boolean (not after length 0).
//!
//! Entries are written in `ArrayMap` order, i.e. sorted by `String.hashCode()`
//! of the key (ties in insertion order); the reader appends them and falls back
//! to `put` (with a warning) when a producer wrote another order, so other
//! orders are accepted on read and we write the canonical one.
//!
//! Two representations that write the same bytes:
//! * typed: [`BundleMap`] of [`Value`]s, fully decoded;
//! * raw: the complete wire form, uninterpreted (Android's own "parcelled"
//!   lazy state), decoded on demand.

use std::sync::OnceLock;

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::registry::ClassRegistry;
use crate::util::*;
use crate::value::*;

pub const BUNDLE_MAGIC: i32 = 0x4C44_4E42; // BaseBundle.java:61
pub const BUNDLE_MAGIC_NATIVE: i32 = 0x4C44_4E44; // BaseBundle.java:62

/// The entries of a bundle: key -> value, in insertion order. (`ArrayMap`
/// order is applied when writing.)
#[derive(Debug, Clone, Default)]
pub struct BundleMap {
    entries: Vec<(String, Value)>,
}

impl PartialEq for BundleMap {
    /// Order-insensitive, like `ArrayMap.equals`.
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self.entries.iter().all(|(k, v)| other.get(k).is_some_and(|o| o == v))
    }
}

impl BundleMap {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    /// Inserts or replaces; returns the old value.
    pub fn put(&mut self, key: impl Into<String>, value: Value) -> Option<Value> {
        let key = key.into();
        match self.entries.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => Some(std::mem::replace(v, value)),
            None => {
                self.entries.push((key, value));
                None
            }
        }
    }
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let i = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(i).1)
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Entries in `ArrayMap` order: ascending key hash, ties in insertion order.
    fn in_wire_order(&self) -> Vec<&(String, Value)> {
        let mut v: Vec<&(String, Value)> = self.entries.iter().collect();
        v.sort_by_key(|(k, _)| java_string_hash(k)); // stable
        v
    }

    /// `Parcel.writeArrayMapInternal` (Parcel.java:1488): int32 N, then per entry String16 key + value.
    pub fn write_array_map(&self, p: &mut Parcel) {
        p.write_i32(self.entries.len() as i32);
        for (k, v) in self.in_wire_order() {
            p.write_string16(Some(k));
            v.write(p);
        }
    }

    /// `Parcel.readArrayMap` / `readArrayMapInternal` (:5727); duplicate keys are an error
    /// (`ArrayMap.validate`, ArrayMap.java:673).
    pub fn read_array_map(p: &mut Parcel, reg: &ClassRegistry) -> AbiResult<BundleMap> {
        let n = p.read_i32()?;
        if n < 0 {
            return Err(AbiError::bad(format!("negative map size {n}")));
        }
        // a key (>= 4 bytes) and a value tag (4 bytes) per entry
        if (n as usize) > p.data_avail() / 8 {
            return Err(AbiError::bad(format!("map of {n} entries exceeds the parcel")));
        }
        let mut m = BundleMap { entries: Vec::with_capacity((n as usize).min(256)) };
        for _ in 0..n {
            let key = p.read_string16()?.ok_or_else(|| AbiError::bad("null key in a Bundle"))?;
            let v = Value::read_with(p, reg)?;
            if m.entries.iter().any(|(k, _)| *k == key) {
                return Err(AbiError::bad(format!("Duplicate key in ArrayMap: {key}")));
            }
            m.entries.push((key, v));
        }
        Ok(m)
    }

    pub fn contains_binder(&self) -> bool {
        self.entries.iter().any(|(_, v)| v.contains_binder())
    }
}

#[derive(Debug)]
struct RawBundle {
    wire: Vec<u8>,
    parsed: OnceLock<Result<(BundleMap, bool), AbiError>>,
}

impl Clone for RawBundle {
    fn clone(&self) -> Self {
        let parsed = OnceLock::new();
        if let Some(p) = self.parsed.get() {
            let _ = parsed.set(p.clone());
        }
        RawBundle { wire: self.wire.clone(), parsed }
    }
}

#[derive(Debug, Clone)]
enum Inner {
    Typed { map: BundleMap, has_intent: bool },
    Raw(RawBundle),
}

/// `android.os.Bundle`.
///
/// Use the typed accessors (`get_*` / `put_*`) or [`Bundle::map`]; a bundle
/// read off a parcel stays a lossless raw blob until something asks for its
/// contents or modifies it. [`Bundle::to_wire`] and `write_to_parcel` produce
/// identical bytes for both forms.
#[derive(Debug, Clone)]
pub struct Bundle {
    inner: Inner,
}

impl Default for Bundle {
    fn default() -> Self {
        Bundle::new()
    }
}

impl PartialEq for Bundle {
    fn eq(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (Inner::Raw(a), Inner::Raw(b)) if a.wire == b.wire => true,
            _ => match (self.parsed(), other.parsed()) {
                (Ok((a, ai)), Ok((b, bi))) => a == b && ai == bi,
                _ => false,
            },
        }
    }
}

macro_rules! getter {
    ($(#[$m:meta])* $name:ident, $variant:ident, $ret:ty, |$v:ident| $conv:expr) => {
        $(#[$m])*
        pub fn $name(&self, key: &str) -> Option<$ret> {
            match self.get(key)? {
                Value::$variant($v) => Some($conv),
                _ => None,
            }
        }
    };
}

macro_rules! putter {
    ($(#[$m:meta])* $name:ident, $variant:ident, $t:ty) => {
        $(#[$m])*
        pub fn $name(&mut self, key: impl Into<String>, v: $t) -> &mut Self {
            self.put(key, Value::$variant(v))
        }
    };
}

impl Bundle {
    /// An empty bundle.
    pub fn new() -> Self {
        Bundle { inner: Inner::Typed { map: BundleMap::new(), has_intent: false } }
    }

    pub fn from_map(map: BundleMap) -> Self {
        Bundle { inner: Inner::Typed { map, has_intent: false } }
    }

    /// Wraps the complete wire form (`int32 length, magic, body, mHasIntent`, or
    /// the single word 0 for an empty bundle) without decoding it. Only the
    /// header is checked. Refused if the bytes look like they hold binder/fd
    /// objects (those cannot be copied as bytes).
    pub fn from_wire(wire: Vec<u8>) -> AbiResult<Bundle> {
        check_wire_header(&wire)?;
        if may_contain_binder_objects(&wire) {
            return Err(AbiError::unsupported("bundle bytes contain binder/fd objects: decode it from its parcel instead"));
        }
        Ok(Bundle { inner: Inner::Raw(RawBundle { wire, parsed: OnceLock::new() }) })
    }

    /// True while this bundle is an undecoded blob.
    pub fn is_raw(&self) -> bool {
        matches!(self.inner, Inner::Raw(_))
    }

    /// The wire bytes of a raw bundle.
    pub fn raw_wire(&self) -> Option<&[u8]> {
        match &self.inner {
            Inner::Raw(r) => Some(&r.wire),
            Inner::Typed { .. } => None,
        }
    }

    fn parsed(&self) -> Result<(&BundleMap, bool), AbiError> {
        match &self.inner {
            Inner::Typed { map, has_intent } => Ok((map, *has_intent)),
            Inner::Raw(r) => r
                .parsed
                .get_or_init(|| parse_wire(&r.wire, &ClassRegistry::global()))
                .as_ref()
                .map(|(m, h)| (m, *h))
                .map_err(|e| e.clone()),
        }
    }

    /// The decoded entries (decoding a raw bundle once).
    pub fn map(&self) -> AbiResult<&BundleMap> {
        self.parsed().map(|(m, _)| m)
    }

    /// Decodes a raw bundle in place and returns its entries for modification.
    /// A raw blob that does not parse is replaced by an empty bundle (the
    /// effect of `BaseBundle`'s "defuse" on a `BadParcelableException`), and the
    /// error is returned.
    pub fn map_mut(&mut self) -> AbiResult<&mut BundleMap> {
        if let Inner::Raw(r) = &self.inner {
            let converted = match r.parsed.get() {
                Some(Ok((m, h))) => Ok((m.clone(), *h)),
                Some(Err(e)) => Err(e.clone()),
                None => parse_wire(&r.wire, &ClassRegistry::global()),
            };
            self.inner = match converted {
                Ok((map, has_intent)) => Inner::Typed { map, has_intent },
                Err(e) => {
                    self.inner = Inner::Typed { map: BundleMap::new(), has_intent: false };
                    return Err(e);
                }
            };
        }
        match &mut self.inner {
            Inner::Typed { map, .. } => Ok(map),
            Inner::Raw(_) => unreachable!(),
        }
    }

    /// `Bundle.hasIntent` (`BaseBundle.mHasIntent`, the boolean after the blob).
    pub fn has_intent(&self) -> bool {
        self.parsed().map(|(_, h)| h).unwrap_or(false)
    }
    pub fn set_has_intent(&mut self, v: bool) {
        let _ = self.map_mut();
        if let Inner::Typed { has_intent, .. } = &mut self.inner {
            *has_intent = v;
        }
    }

    pub fn contains_binder(&self) -> bool {
        match &self.inner {
            Inner::Typed { map, .. } => map.contains_binder(),
            Inner::Raw(_) => false, // from_wire/read refuse binder-looking bytes
        }
    }

    // ---- generic access ------------------------------------------------------------------

    pub fn len(&self) -> usize {
        self.map().map(|m| m.len()).unwrap_or(0)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    /// A value; `None` if absent or if a raw blob does not decode (see [`Bundle::map`] for the error).
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.map().ok()?.get(key)
    }
    pub fn keys(&self) -> Vec<String> {
        self.map().map(|m| m.keys().map(String::from).collect()).unwrap_or_default()
    }
    pub fn put(&mut self, key: impl Into<String>, v: Value) -> &mut Self {
        let _ = self.map_mut();
        if let Inner::Typed { map, .. } = &mut self.inner {
            map.put(key, v);
        }
        self
    }
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.map_mut().ok()?.remove(key)
    }
    pub fn clear(&mut self) {
        self.inner = Inner::Typed { map: BundleMap::new(), has_intent: false };
    }
    /// `Bundle.putAll`.
    pub fn put_all(&mut self, other: &Bundle) {
        if let Ok(m) = other.map() {
            for (k, v) in m.iter() {
                self.put(k, v.clone());
            }
        }
        // Bundle.putAll: setHasIntent(hasIntent() || bundle.hasIntent())  (Bundle.java:411)
        if other.has_intent() {
            self.set_has_intent(true);
        }
    }

    // ---- typed getters (null / wrong type -> None, like Bundle.getX returning null) ------

    getter!(get_string, String, &str, |v| v.as_str());
    getter!(get_int_opt, Int, i32, |v| *v);
    getter!(get_long_opt, Long, i64, |v| *v);
    getter!(get_bool_opt, Boolean, bool, |v| *v);
    getter!(get_float_opt, Float, f32, |v| *v);
    getter!(get_double_opt, Double, f64, |v| *v);
    getter!(get_short_opt, Short, i16, |v| *v);
    getter!(get_byte_opt, Byte, i8, |v| *v);
    getter!(get_char_opt, Char, u16, |v| *v);
    getter!(get_bundle, Bundle, &Bundle, |v| v.as_ref());
    getter!(get_persistable_bundle, PersistableBundle, &PersistableBundle, |v| v.as_ref());
    getter!(get_parcelable, Parcelable, &ParcelableValue, |v| v);
    getter!(get_byte_array, ByteArray, &[u8], |v| v.as_slice());
    getter!(get_int_array, IntArray, &[i32], |v| v.as_slice());
    getter!(get_long_array, LongArray, &[i64], |v| v.as_slice());
    getter!(get_bool_array, BooleanArray, &[bool], |v| v.as_slice());
    getter!(get_float_array, FloatArray, &[f32], |v| v.as_slice());
    getter!(get_double_array, DoubleArray, &[f64], |v| v.as_slice());
    getter!(get_string_array, StringArray, &[Option<String>], |v| v.as_slice());
    getter!(get_list, List, &[Value], |v| v.as_slice());

    /// `Bundle.getCharSequence`: a `String` or a plain `CharSequence`.
    pub fn get_char_sequence(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::String(s) | Value::CharSequence(s) => Some(s),
            _ => None,
        }
    }
    /// `Bundle.getInt(key)`: 0 if absent or of another type.
    pub fn get_int(&self, key: &str) -> i32 {
        self.get_int_opt(key).unwrap_or(0)
    }
    pub fn get_int_or(&self, key: &str, default: i32) -> i32 {
        self.get_int_opt(key).unwrap_or(default)
    }
    pub fn get_long(&self, key: &str) -> i64 {
        self.get_long_opt(key).unwrap_or(0)
    }
    pub fn get_bool(&self, key: &str) -> bool {
        self.get_bool_opt(key).unwrap_or(false)
    }
    pub fn get_bool_or(&self, key: &str, default: bool) -> bool {
        self.get_bool_opt(key).unwrap_or(default)
    }
    pub fn get_float(&self, key: &str) -> f32 {
        self.get_float_opt(key).unwrap_or(0.0)
    }
    pub fn get_double(&self, key: &str) -> f64 {
        self.get_double_opt(key).unwrap_or(0.0)
    }
    /// `Bundle.getBinder`.
    pub fn get_binder(&self, key: &str) -> Option<SpIBinder> {
        match self.get(key)? {
            Value::IBinder(Some(b)) => Some(b.0.clone()),
            _ => None,
        }
    }
    /// `putStringArrayList` / `getStringArrayList`: an `ArrayList<String>` is a `VAL_LIST` of strings.
    pub fn get_string_list(&self, key: &str) -> Option<Vec<String>> {
        match self.get(key)? {
            Value::List(l) => l.iter().map(|v| v.as_str().map(String::from)).collect(),
            _ => None,
        }
    }
    pub fn get_int_list(&self, key: &str) -> Option<Vec<i32>> {
        match self.get(key)? {
            Value::List(l) => l.iter().map(Value::as_i32).collect(),
            _ => None,
        }
    }
    /// Decodes a Parcelable value as a `T` (`Bundle.getParcelable(key, T.class)`); `None` on absent / other class.
    pub fn get_parcelable_as<T: NamedParcelable>(&self, key: &str) -> Option<T> {
        let pv = self.get_parcelable(key)?;
        if !pv.is::<T>() {
            return None;
        }
        pv.decode::<T>().ok()
    }

    // ---- typed putters ---------------------------------------------------------------------

    putter!(put_int, Int, i32);
    putter!(put_long, Long, i64);
    putter!(put_bool, Boolean, bool);
    putter!(put_float, Float, f32);
    putter!(put_double, Double, f64);
    putter!(put_short, Short, i16);
    putter!(put_byte, Byte, i8);
    putter!(put_char, Char, u16);
    putter!(put_byte_array, ByteArray, Vec<u8>);
    putter!(put_int_array, IntArray, Vec<i32>);
    putter!(put_long_array, LongArray, Vec<i64>);
    putter!(put_bool_array, BooleanArray, Vec<bool>);
    putter!(put_float_array, FloatArray, Vec<f32>);
    putter!(put_double_array, DoubleArray, Vec<f64>);
    putter!(put_string_array, StringArray, Vec<Option<String>>);

    pub fn put_string(&mut self, key: impl Into<String>, v: impl Into<String>) -> &mut Self {
        self.put(key, Value::String(v.into()))
    }
    pub fn put_char_sequence(&mut self, key: impl Into<String>, v: impl Into<String>) -> &mut Self {
        self.put(key, Value::CharSequence(v.into()))
    }
    pub fn put_null(&mut self, key: impl Into<String>) -> &mut Self {
        self.put(key, Value::Null)
    }
    pub fn put_bundle(&mut self, key: impl Into<String>, v: Bundle) -> &mut Self {
        self.put(key, Value::Bundle(Box::new(v)))
    }
    pub fn put_binder(&mut self, key: impl Into<String>, v: Option<SpIBinder>) -> &mut Self {
        self.put(key, Value::IBinder(v.map(BinderRef)))
    }
    pub fn put_string_list(&mut self, key: impl Into<String>, v: &[&str]) -> &mut Self {
        self.put(key, Value::List(v.iter().map(|s| Value::String(s.to_string())).collect()))
    }
    pub fn put_parcelable_value(&mut self, key: impl Into<String>, v: ParcelableValue) -> &mut Self {
        // Bundle.putParcelable: an Intent value sets mHasIntent (Bundle.java:604)
        if v.class_name == "android.content.Intent" {
            self.set_has_intent(true);
        }
        self.put(key, Value::Parcelable(v))
    }
    /// `putParcelable` with a Parcelable of ours.
    pub fn put_parcelable<T: NamedParcelable>(&mut self, key: impl Into<String>, v: &T) -> AbiResult<&mut Self> {
        let pv = ParcelableValue::encode(v)?;
        Ok(self.put_parcelable_value(key, pv))
    }

    // ---- wire ---------------------------------------------------------------------------

    /// The bytes `writeToParcel` emits (without any binder objects: errors if the
    /// bundle holds some).
    pub fn to_wire(&self) -> AbiResult<Vec<u8>> {
        if self.contains_binder() {
            return Err(AbiError::unsupported("bundle holds binder objects: write it into a Parcel instead"));
        }
        let mut p = Parcel::new();
        self.write_to_parcel(&mut p);
        Ok(p.data().to_vec())
    }

    /// `Parcel.writeBundle(null)` / `writeToParcel`.
    pub fn write_nullable(p: &mut Parcel, b: Option<&Bundle>) {
        match b {
            None => p.write_i32(-1),
            Some(b) => b.write_to_parcel(p),
        }
    }

    /// `Parcel.readBundle()`: `None` for the null marker (length -1).
    pub fn read_nullable(p: &mut Parcel) -> AbiResult<Option<Bundle>> {
        Self::read_nullable_with(p, &ClassRegistry::global())
    }

    pub fn read_nullable_with(p: &mut Parcel, reg: &ClassRegistry) -> AbiResult<Option<Bundle>> {
        let start = p.data_position();
        let len = p.read_i32()?;
        if len < 0 {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(Bundle::new()));
        }
        if len % 4 != 0 {
            return Err(AbiError::bad(format!("Bundle length is not aligned by 4: {len}")));
        }
        let total = 8usize
            .checked_add(len as usize)
            .and_then(|t| t.checked_add(4))
            .ok_or_else(|| AbiError::bad("bundle length overflow"))?;
        if start + total > p.data().len() {
            return Err(AbiError::from(NOT_ENOUGH_DATA));
        }
        let magic = i32::from_le_bytes(p.data()[start + 4..start + 8].try_into().unwrap());
        if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
            return Err(AbiError::bad(format!("Bad magic number for Bundle: 0x{magic:x}")));
        }
        if !may_contain_binder_objects(&p.data()[start..start + total]) {
            // The common case: keep the blob, undecoded.
            p.set_data_position(start)?;
            let wire = read_raw(p, total)?;
            return Ok(Some(Bundle { inner: Inner::Raw(RawBundle { wire, parsed: OnceLock::new() }) }));
        }
        // Binder objects inside: decode in place so they stay registered with the parcel.
        p.set_data_position(start + 8)?;
        let map = BundleMap::read_array_map(p, reg)?;
        if p.data_position() != start + 8 + len as usize {
            return Err(AbiError::bad("bundle body does not match its length"));
        }
        let has_intent = p.read_i32()? != 0;
        Ok(Some(Bundle { inner: Inner::Typed { map, has_intent } }))
    }
}

impl Parcelable for Bundle {
    /// `Bundle.writeToParcel` (the non-null form).
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.inner {
            Inner::Raw(r) => p.write_bytes_padded(&r.wire),
            Inner::Typed { map, has_intent } => {
                if map.is_empty() {
                    p.write_i32(0); // BaseBundle.java:1877
                    return;
                }
                let length_pos = p.data_position();
                p.write_i32(-1); // placeholder
                p.write_i32(BUNDLE_MAGIC);
                let start = p.data_position();
                map.write_array_map(p);
                let end = p.data_position();
                p.set_data_position(length_pos).expect("inside the parcel");
                p.write_i32((end - start) as i32);
                p.set_data_position(end).expect("inside the parcel");
                p.write_bool(*has_intent);
            }
        }
    }

    /// `Parcel.readBundle()`; a null (-1) is `UNEXPECTED_NULL`: use [`Bundle::read_nullable`].
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        match Bundle::read_nullable(p) {
            Ok(Some(b)) => Ok(b),
            Ok(None) => Err(UNEXPECTED_NULL),
            Err(e) => Err(to_status(e)),
        }
    }
}

impl NamedParcelable for Bundle {
    const CLASS_NAME: &'static str = "android.os.Bundle";
}

fn check_wire_header(wire: &[u8]) -> AbiResult<()> {
    if wire.len() < 4 || wire.len() % 4 != 0 {
        return Err(AbiError::bad("bundle wire form is not a whole number of words"));
    }
    let len = i32::from_le_bytes(wire[..4].try_into().unwrap());
    if len < 0 {
        return Err(AbiError::bad("a null bundle has no wire form"));
    }
    if len == 0 {
        return if wire.len() == 4 { Ok(()) } else { Err(AbiError::bad("trailing bytes after an empty bundle")) };
    }
    if len % 4 != 0 {
        return Err(AbiError::bad(format!("Bundle length is not aligned by 4: {len}")));
    }
    if wire.len() != 8 + len as usize + 4 {
        return Err(AbiError::bad("bundle length does not match its wire form"));
    }
    let magic = i32::from_le_bytes(wire[4..8].try_into().unwrap());
    if magic != BUNDLE_MAGIC && magic != BUNDLE_MAGIC_NATIVE {
        return Err(AbiError::bad(format!("Bad magic number for Bundle: 0x{magic:x}")));
    }
    Ok(())
}

fn parse_wire(wire: &[u8], reg: &ClassRegistry) -> AbiResult<(BundleMap, bool)> {
    check_wire_header(wire)?;
    let len = i32::from_le_bytes(wire[..4].try_into().unwrap());
    if len == 0 {
        return Ok((BundleMap::new(), false));
    }
    let body = wire[8..8 + len as usize].to_vec();
    let mut p = Parcel::from_bytes(body);
    let map = BundleMap::read_array_map(&mut p, reg)?;
    if p.data_avail() != 0 {
        return Err(AbiError::bad("trailing bytes in the bundle body"));
    }
    let has_intent = i32::from_le_bytes(wire[8 + len as usize..].try_into().unwrap()) != 0;
    Ok((map, has_intent))
}

/// `android.os.PersistableBundle`: same wire form as [`Bundle`], restricted values
/// (`PersistableBundle.isValidType`, PersistableBundle.java:68) and a nested bundle is a
/// `PersistableBundle` (`VAL_PERSISTABLEBUNDLE`).
///
/// `writeToParcel` (PersistableBundle.java:361) differs from `Bundle`'s only in
/// disallowing file descriptors.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersistableBundle(Bundle);

impl std::ops::Deref for PersistableBundle {
    type Target = Bundle;
    fn deref(&self) -> &Bundle {
        &self.0
    }
}

impl PersistableBundle {
    pub fn new() -> Self {
        Self::default()
    }
    /// `PersistableBundle.isValidType`.
    pub fn is_valid_type(v: &Value) -> bool {
        matches!(
            v,
            Value::Int(_)
                | Value::Long(_)
                | Value::Double(_)
                | Value::String(_)
                | Value::IntArray(_)
                | Value::LongArray(_)
                | Value::DoubleArray(_)
                | Value::StringArray(_)
                | Value::PersistableBundle(_)
                | Value::Null
                | Value::Boolean(_)
                | Value::BooleanArray(_)
        )
    }
    pub fn put(&mut self, key: impl Into<String>, v: Value) -> AbiResult<&mut Self> {
        if !Self::is_valid_type(&v) {
            return Err(AbiError::bad(format!("Bad value in PersistableBundle: type {}", v.type_tag())));
        }
        self.0.put(key, v);
        Ok(self)
    }
    pub fn put_int(&mut self, key: impl Into<String>, v: i32) -> &mut Self {
        self.0.put_int(key, v);
        self
    }
    pub fn put_long(&mut self, key: impl Into<String>, v: i64) -> &mut Self {
        self.0.put_long(key, v);
        self
    }
    pub fn put_double(&mut self, key: impl Into<String>, v: f64) -> &mut Self {
        self.0.put_double(key, v);
        self
    }
    pub fn put_bool(&mut self, key: impl Into<String>, v: bool) -> &mut Self {
        self.0.put_bool(key, v);
        self
    }
    pub fn put_string(&mut self, key: impl Into<String>, v: impl Into<String>) -> &mut Self {
        self.0.put_string(key, v);
        self
    }
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key)
    }
    pub fn as_bundle(&self) -> &Bundle {
        &self.0
    }

    pub fn from_wire(wire: Vec<u8>) -> AbiResult<Self> {
        Bundle::from_wire(wire).map(PersistableBundle)
    }
    pub fn write_nullable(p: &mut Parcel, b: Option<&PersistableBundle>) {
        Bundle::write_nullable(p, b.map(|b| &b.0))
    }
    pub fn read_nullable(p: &mut Parcel) -> AbiResult<Option<PersistableBundle>> {
        Ok(Bundle::read_nullable(p)?.map(PersistableBundle))
    }
    pub fn read_nullable_with(p: &mut Parcel, reg: &ClassRegistry) -> AbiResult<Option<PersistableBundle>> {
        Ok(Bundle::read_nullable_with(p, reg)?.map(PersistableBundle))
    }
}

impl Parcelable for PersistableBundle {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.0.write_to_parcel(p)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Bundle::read_from_parcel(p).map(PersistableBundle)
    }
}

impl NamedParcelable for PersistableBundle {
    const CLASS_NAME: &'static str = "android.os.PersistableBundle";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn wire(b: &Bundle) -> Vec<u8> {
        let mut p = Parcel::new();
        b.write_to_parcel(&mut p);
        p.data().to_vec()
    }

    #[test]
    fn empty_bundle_is_a_single_zero_word() {
        // BaseBundle.java:1877 `parcel.writeInt(0)`: no magic, no mHasIntent boolean.
        assert_eq!(wire(&Bundle::new()), w(&[0]));
        let mut p = Parcel::from_bytes(w(&[0, 77]));
        let b = Bundle::read_from_parcel(&mut p).unwrap();
        assert!(b.is_empty());
        assert_eq!(p.read_i32().unwrap(), 77, "no trailing boolean after an empty bundle");
    }

    #[test]
    fn single_int_golden() {
        // Bundle{"a": 7}: key String16 "a" = [1][0x61]; value VAL_INTEGER=1, 7
        // body words: N=1, 1, 0x61, 1, 7  => 5 words = 20 bytes
        // wire: [20][BNDL][1][1][0x61][1][7][mHasIntent=0]
        let mut b = Bundle::new();
        b.put_int("a", 7);
        assert_eq!(wire(&b), w(&[20, 0x4C44_4E42, 1, 1, 0x61, 1, 7, 0]));
        // magic bytes spell BNDL little endian
        assert_eq!(&wire(&b)[4..8], b"BNDL");
    }

    #[test]
    fn has_intent_boolean_follows_the_blob() {
        let mut b = Bundle::new();
        b.put_int("a", 7);
        b.set_has_intent(true);
        let w_ = wire(&b);
        assert_eq!(&w_[w_.len() - 4..], &1i32.to_le_bytes());
        let mut p = Parcel::from_bytes(w_);
        let back = Bundle::read_from_parcel(&mut p).unwrap();
        assert!(back.is_raw());
        assert!(back.has_intent());
        assert_eq!(back.get_int("a"), 7);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn entries_are_written_in_java_hash_order() {
        // hash("b")=98 < hash("a")=97? No: a=97, b=98, c=99 -> a, b, c. Use hashed-out-of-insertion order.
        let mut b = Bundle::new();
        b.put_int("c", 3).put_int("a", 1).put_int("b", 2);
        let w_ = wire(&b);
        // after len, magic, N: key 'a' first
        assert_eq!(&w_[12..16], &1i32.to_le_bytes());
        assert_eq!(&w_[16..20], &0x61i32.to_le_bytes());
        let m = b.map().unwrap();
        assert_eq!(m.len(), 3);
        // a bundle read back sees the sorted order
        let mut p = Parcel::from_bytes(w_);
        let back = Bundle::read_from_parcel(&mut p).unwrap();
        assert_eq!(back.keys(), vec!["a", "b", "c"]);
    }

    #[test]
    fn raw_and_typed_write_the_same_bytes() {
        let mut b = Bundle::new();
        b.put_string("name", "rubisco").put_long("n", 1 << 40).put_bool("f", true);
        let typed = wire(&b);
        let raw = Bundle::from_wire(typed.clone()).unwrap();
        assert!(raw.is_raw());
        assert_eq!(wire(&raw), typed);
        assert_eq!(raw, b);
        // reading from a parcel yields a raw bundle that still writes the same bytes
        let mut p = Parcel::from_bytes(typed.clone());
        let read = Bundle::read_from_parcel(&mut p).unwrap();
        assert!(read.is_raw());
        assert_eq!(wire(&read), typed);
        // modifying a raw bundle decodes it
        let mut m = read.clone();
        m.put_int("extra", 1);
        assert!(!m.is_raw());
        assert_eq!(m.get_string("name"), Some("rubisco"));
        assert_eq!(m.len(), 4);
    }

    #[test]
    fn native_magic_is_accepted_and_preserved_in_raw_form() {
        let mut b = Bundle::new();
        b.put_int("a", 7);
        let mut bytes = wire(&b);
        bytes[4..8].copy_from_slice(&BUNDLE_MAGIC_NATIVE.to_le_bytes());
        let raw = Bundle::from_wire(bytes.clone()).unwrap();
        assert_eq!(raw.get_int("a"), 7);
        assert_eq!(wire(&raw), bytes, "raw pass-through keeps the native magic");
    }

    #[test]
    fn bad_headers_are_rejected() {
        let mut b = Bundle::new();
        b.put_int("a", 7);
        let good = wire(&b);
        let mut bad_magic = good.clone();
        bad_magic[4] ^= 0xff;
        assert!(Bundle::from_wire(bad_magic.clone()).is_err());
        assert!(Bundle::read_from_parcel(&mut Parcel::from_bytes(bad_magic)).is_err());
        // length not a multiple of 4
        let mut bad_len = good.clone();
        bad_len[..4].copy_from_slice(&21i32.to_le_bytes());
        assert!(Bundle::from_wire(bad_len).is_err());
        // truncated
        assert!(Bundle::read_from_parcel(&mut Parcel::from_bytes(good[..10].to_vec())).is_err());
    }

    #[test]
    fn null_bundle_marker() {
        let mut p = Parcel::new();
        Bundle::write_nullable(&mut p, None);
        assert_eq!(p.data(), &w(&[-1])[..]);
        p.rewind();
        assert_eq!(Bundle::read_nullable(&mut p).unwrap(), None);
    }

    #[test]
    fn nested_bundles_and_lists() {
        let mut inner = Bundle::new();
        inner.put_string("k", "v");
        let mut b = Bundle::new();
        b.put_bundle("inner", inner.clone()).put_string_list("l", &["x", "y"]).put_int_array("ia", vec![1, 2]);
        let mut p = Parcel::new();
        b.write_to_parcel(&mut p);
        p.rewind();
        let back = Bundle::read_from_parcel(&mut p).unwrap();
        assert_eq!(back, b);
        assert_eq!(back.get_bundle("inner").unwrap().get_string("k"), Some("v"));
        assert_eq!(back.get_string_list("l"), Some(vec!["x".to_string(), "y".to_string()]));
        assert_eq!(back.get_int_array("ia"), Some(&[1, 2][..]));
    }

    #[test]
    fn unknown_parcelable_in_bundle_survives_unchanged() {
        let mut b = Bundle::new();
        let pv = ParcelableValue::from_bytes("com.example.Thing", w(&[10, 20, 30])).unwrap();
        b.put_parcelable_value("t", pv.clone());
        let bytes = wire(&b);
        let mut m = Bundle::read_from_parcel(&mut Parcel::from_bytes(bytes.clone())).unwrap();
        m.put_int("other", 1); // forces a decode and re-encode
        let again = wire(&m);
        let back = Bundle::read_from_parcel(&mut Parcel::from_bytes(again)).unwrap();
        assert_eq!(back.get_parcelable("t"), Some(&pv));
        // and the unmodified decoded form re-encodes to the original bytes
        let mut unmodified = Bundle::from_wire(bytes.clone()).unwrap();
        unmodified.map_mut().unwrap();
        assert_eq!(wire(&unmodified), bytes);
    }

    #[test]
    fn duplicate_keys_in_a_blob_are_an_error() {
        // [N=2]['a'->1]['a'->2]
        let body = w(&[2, 1, 0x61, 1, 1, 1, 0x61, 1, 2]);
        let mut wire_ = w(&[body.len() as i32, BUNDLE_MAGIC]);
        wire_.extend_from_slice(&body);
        wire_.extend_from_slice(&w(&[0]));
        let b = Bundle::from_wire(wire_).unwrap();
        assert!(b.map().is_err());
        assert_eq!(b.get("a"), None);
    }

    #[test]
    fn malformed_raw_is_defused_on_modification() {
        let body = w(&[1, 1, 0x61, 99]); // unknown value tag 99
        let mut wire_ = w(&[body.len() as i32, BUNDLE_MAGIC]);
        wire_.extend_from_slice(&body);
        wire_.extend_from_slice(&w(&[0]));
        let mut b = Bundle::from_wire(wire_).unwrap();
        assert!(b.map_mut().is_err());
        assert!(b.is_empty());
        b.put_int("x", 1);
        assert_eq!(b.get_int("x"), 1);
    }

    #[test]
    fn binder_in_bundle_roundtrips_through_a_parcel() {
        let svc = crate::util::test_binder();
        let mut b = Bundle::new();
        b.put_binder("b", Some(svc.clone())).put_int("i", 5);
        assert!(b.to_wire().is_err());
        let mut p = Parcel::new();
        b.write_to_parcel(&mut p);
        p.rewind();
        let back = Bundle::read_from_parcel(&mut p).unwrap();
        assert!(!back.is_raw(), "binder bundles are decoded in place");
        assert!(back.get_binder("b").unwrap().ptr_eq(&svc));
        assert_eq!(back.get_int("i"), 5);
    }

    #[test]
    fn persistable_bundle_wire_equals_bundle_wire() {
        let mut pb = PersistableBundle::new();
        pb.put_int("a", 7);
        let mut b = Bundle::new();
        b.put_int("a", 7);
        let mut p1 = Parcel::new();
        pb.write_to_parcel(&mut p1);
        assert_eq!(p1.data(), &wire(&b)[..]);
        assert!(pb.put("x", Value::Float(1.0)).is_err(), "float is not a PersistableBundle type");
    }

    #[test]
    fn value_nested_persistable_uses_tag_25() {
        let mut pb = PersistableBundle::new();
        pb.put_string("s", "v");
        let v = Value::PersistableBundle(Box::new(pb));
        let mut p = Parcel::new();
        v.write(&mut p);
        assert_eq!(&p.data()[..4], &25i32.to_le_bytes());
        p.rewind();
        assert_eq!(Value::read(&mut p).unwrap(), v);
    }

    #[test]
    fn getters_follow_java_null_semantics() {
        let mut b = Bundle::new();
        b.put_int("i", 5).put_string("s", "x");
        assert_eq!(b.get_int("missing"), 0);
        assert_eq!(b.get_int_or("missing", 9), 9);
        assert_eq!(b.get_string("i"), None, "wrong type");
        assert_eq!(b.get_int_opt("s"), None);
        assert_eq!(b.get_char_sequence("s"), Some("x"));
    }
}

#[cfg(test)]
mod has_intent_tests {
    use super::*;
    use crate::intent::Intent;

    #[test]
    fn putting_an_intent_sets_has_intent_like_java() {
        let mut b = Bundle::new();
        b.put_parcelable("i", &Intent::with_action("a")).unwrap();
        assert!(b.has_intent());
        let mut c = Bundle::new();
        c.put_int("x", 1);
        assert!(!c.has_intent());
        c.put_all(&b);
        assert!(c.has_intent());
        let w = c.to_wire().unwrap();
        assert_eq!(&w[w.len() - 4..], &1i32.to_le_bytes());
        let back = Bundle::from_wire(w).unwrap();
        assert!(back.has_intent());
        let i: Intent = back.get_parcelable_as("i").unwrap();
        assert_eq!(i.action.as_deref(), Some("a"));
    }
}
