//! `Parcel.writeValue` / `Parcel.readValue`: the self-describing, type-tagged
//! value encoding every `Bundle`, `Map`, `List` and `SparseArray` is made of.
//!
//! Spec: frameworks/base/core/java/android/os/Parcel.java
//!
//! * type tags `VAL_*`: Parcel.java:318-351
//! * `writeValue(Object)`: :2645 (type int, then for *length-prefixed* types an
//!   int32 byte length backpatched after the body, :2653-2664)
//! * `writeValue(int type, Object)` (the body per type): :2762-2865
//! * `readValue`: :4736 (reads the length and verifies the body consumed exactly
//!   that many bytes, :4740-4754) and the per-type body reader :4987-5151
//! * which types are length-prefixed: `isLengthPrefixed` :5153-5170 -- MAP,
//!   PARCELABLE, LIST, SPARSEARRAY, PARCELABLEARRAY, OBJECTARRAY, SERIALIZABLE.
//!   (Bundle/PersistableBundle are *not*: they carry their own blob length.)
//!
//! The consequence the brief did not know: a `VAL_PARCELABLE` *does* have a
//! length prefix, so an unknown Parcelable class can always be carried as raw
//! bytes ([`ParcelableValue`]); a class registry (see `registry`) is needed only
//! for `VAL_PARCELABLEARRAY`, whose elements are `writeParcelable` records
//! *without* individual lengths.

use rbabi_base::{Size, SizeF};
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, Parcelable, SpIBinder};

use crate::bundle::{Bundle, PersistableBundle};
use crate::registry::{ClassKind, ClassRegistry};
use crate::util::*;

pub const VAL_NULL: i32 = -1;
pub const VAL_STRING: i32 = 0;
pub const VAL_INTEGER: i32 = 1;
pub const VAL_MAP: i32 = 2;
pub const VAL_BUNDLE: i32 = 3;
pub const VAL_PARCELABLE: i32 = 4;
pub const VAL_SHORT: i32 = 5;
pub const VAL_LONG: i32 = 6;
pub const VAL_FLOAT: i32 = 7;
pub const VAL_DOUBLE: i32 = 8;
pub const VAL_BOOLEAN: i32 = 9;
pub const VAL_CHARSEQUENCE: i32 = 10;
pub const VAL_LIST: i32 = 11;
pub const VAL_SPARSEARRAY: i32 = 12;
pub const VAL_BYTEARRAY: i32 = 13;
pub const VAL_STRINGARRAY: i32 = 14;
pub const VAL_IBINDER: i32 = 15;
pub const VAL_PARCELABLEARRAY: i32 = 16;
pub const VAL_OBJECTARRAY: i32 = 17;
pub const VAL_INTARRAY: i32 = 18;
pub const VAL_LONGARRAY: i32 = 19;
pub const VAL_BYTE: i32 = 20;
pub const VAL_SERIALIZABLE: i32 = 21;
pub const VAL_SPARSEBOOLEANARRAY: i32 = 22;
pub const VAL_BOOLEANARRAY: i32 = 23;
pub const VAL_CHARSEQUENCEARRAY: i32 = 24;
pub const VAL_PERSISTABLEBUNDLE: i32 = 25;
pub const VAL_SIZE: i32 = 26;
pub const VAL_SIZEF: i32 = 27;
pub const VAL_DOUBLEARRAY: i32 = 28;
pub const VAL_CHAR: i32 = 29;
pub const VAL_SHORTARRAY: i32 = 30;
pub const VAL_CHARARRAY: i32 = 31;
pub const VAL_FLOATARRAY: i32 = 32;

/// Nesting limit when reading (a hostile parcel could otherwise overflow the stack).
const MAX_DEPTH: usize = 64;

/// A Java class with a `Parcelable.CREATOR`, by its `Class.getName()`.
/// `Parcel.writeParcelable` writes this name in front of the data.
pub trait NamedParcelable: Parcelable {
    const CLASS_NAME: &'static str;
}

/// An `IBinder` that compares by identity.
#[derive(Clone, Debug)]
pub struct BinderRef(pub SpIBinder);

impl PartialEq for BinderRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// The data of a Parcelable after its class name.
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    /// The exact bytes `writeToParcel` produced (a multiple of 4; carries no
    /// binder or file descriptor objects, those cannot be copied as bytes).
    Bytes(Vec<u8>),
    /// A class whose whole parcel form is one strong binder (`PendingIntent`,
    /// `IntentSender`, `Messenger`, `ResultReceiver`, `RemoteCallback`).
    Binder(Option<BinderRef>),
    /// Plain words, then one strong binder at the end (`AssistStructure`: task, component, flag, channel). Write only: a
    /// reader cannot know where the words end, so decoding keeps such a class opaque (`rbsvc-autofill` writes these).
    BytesThenBinder(Vec<u8>, Option<BinderRef>),
    /// An app-defined class (androidx.test's `ParcelableIBinder`, any Parcelable that holds a binder or fd) that we cannot interpret but must
    /// forward: its bytes WITH their object table, kept in a parcel of their own and re-emitted with `Parcel::appendFrom` semantics (the
    /// binder objects are translated again by the driver on the way out). Oracle workflow 4: every CTS runner died on
    /// `sendBroadcast` of an Intent whose extras held such a class.
    Slice(ParcelBox),
}

/// A parcel kept as a value (see [`Payload::Slice`]); equality is identity.
#[derive(Clone)]
pub struct ParcelBox(pub std::sync::Arc<Parcel>);

impl std::fmt::Debug for ParcelBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ParcelBox({} bytes, {} object(s))", self.0.data_size(), self.0.object_count())
    }
}

impl PartialEq for ParcelBox {
    fn eq(&self, o: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &o.0)
    }
}

/// A Parcelable the Bundle carries: its class name and its data, uninterpreted.
/// Wire (`Parcel.writeParcelable`, Parcel.java:2875): `writeString(class name)`
/// then `writeToParcel`.
#[derive(Clone, Debug, PartialEq)]
pub struct ParcelableValue {
    pub class_name: String,
    pub payload: Payload,
}

impl ParcelableValue {
    /// Raw `writeToParcel` bytes of `class_name`.
    pub fn from_bytes(class_name: impl Into<String>, bytes: Vec<u8>) -> AbiResult<Self> {
        if bytes.len() % 4 != 0 {
            return Err(AbiError::bad("parcelable payload is not 4-byte aligned"));
        }
        if may_contain_binder_objects(&bytes) {
            return Err(AbiError::unsupported(
                "parcelable payload looks like it holds binder/fd objects, which cannot be carried as bytes",
            ));
        }
        Ok(ParcelableValue { class_name: class_name.into(), payload: Payload::Bytes(bytes) })
    }

    /// A single-binder class (`android.app.PendingIntent`, ...).
    pub fn from_binder(class_name: impl Into<String>, binder: Option<SpIBinder>) -> Self {
        ParcelableValue { class_name: class_name.into(), payload: Payload::Binder(binder.map(BinderRef)) }
    }

    /// Encodes a Parcelable of ours (`writeParcelable`'s body).
    pub fn encode<T: NamedParcelable>(v: &T) -> AbiResult<Self> {
        let mut tmp = Parcel::new();
        v.write_to_parcel(&mut tmp);
        Self::from_bytes(T::CLASS_NAME, tmp.data().to_vec())
    }

    /// Decodes the payload as a `T` (the class name is not checked: see
    /// [`ParcelableValue::is`]); the whole payload must be consumed.
    pub fn decode<T: Parcelable>(&self) -> AbiResult<T> {
        let Payload::Bytes(b) = &self.payload else {
            return Err(AbiError::unsupported("payload is a binder, not bytes"));
        };
        let mut p = Parcel::from_bytes(b.clone());
        let v = T::read_from_parcel(&mut p).map_err(status_to_abi)?;
        if p.data_avail() != 0 {
            return Err(AbiError::bad(format!(
                "{}: {} trailing bytes after decoding",
                self.class_name,
                p.data_avail()
            )));
        }
        Ok(v)
    }

    pub fn is<T: NamedParcelable>(&self) -> bool {
        self.class_name == T::CLASS_NAME
    }

    /// `Parcel.writeParcelable`.
    pub fn write(&self, p: &mut Parcel) {
        p.write_string16(Some(&self.class_name));
        self.write_payload(p);
    }

    fn write_payload(&self, p: &mut Parcel) {
        match &self.payload {
            Payload::Bytes(b) => p.write_bytes_padded(b),
            Payload::Binder(b) => p.write_strong_binder(b.as_ref().map(|b| &b.0)),
            Payload::BytesThenBinder(b, binder) => {
                p.write_bytes_padded(b);
                p.write_strong_binder(binder.as_ref().map(|b| &b.0));
            }
            Payload::Slice(b) => {
                let _ = p.append_from(&b.0, 0, b.0.data_size());
            }
        }
    }
}

/// Turns a bare status into an [`AbiError`], using the message the last
/// `Parcelable` impl of this crate left, if it is for that status.
pub fn status_to_abi(st: StatusT) -> AbiError {
    match last_error() {
        Some(e) if e.status == st => e,
        _ => AbiError::from(st),
    }
}

/// A value of a Bundle / `Map` / `List`: everything `Parcel.writeValue` takes.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `null` (`VAL_NULL`). Also what a null `String`, array or `Bundle` reads as.
    Null,
    String(String),
    Int(i32),
    /// `Map` (HashMap on read): key/value pairs in written order, keys are values too.
    Map(Vec<(Value, Value)>),
    Bundle(Box<Bundle>),
    PersistableBundle(Box<PersistableBundle>),
    Parcelable(ParcelableValue),
    Short(i16),
    Long(i64),
    Float(f32),
    Double(f64),
    Boolean(bool),
    /// A plain `CharSequence` (written as `TextUtils.writeToParcel` kind 1, UTF-8).
    CharSequence(String),
    List(Vec<Value>),
    /// `SparseArray<?>`: (key, value) in ascending key order as written.
    SparseArray(Vec<(i32, Value)>),
    ByteArray(Vec<u8>),
    StringArray(Vec<Option<String>>),
    IBinder(Option<BinderRef>),
    /// `Parcelable[]`: each element is `writeParcelable` (class name + data).
    ParcelableArray(Vec<Option<ParcelableValue>>),
    ObjectArray(Vec<Value>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
    Byte(i8),
    /// A `Serializable`: class name and the `ObjectOutputStream` bytes, opaque.
    Serializable { class_name: String, data: Vec<u8> },
    SparseBooleanArray(Vec<(i32, bool)>),
    BooleanArray(Vec<bool>),
    CharSequenceArray(Vec<Option<String>>),
    Size(Size),
    SizeF(SizeF),
    DoubleArray(Vec<f64>),
    Char(u16),
    ShortArray(Vec<i16>),
    CharArray(Vec<u16>),
    FloatArray(Vec<f32>),
}

macro_rules! from_impl {
    ($($t:ty => $v:ident),* $(,)?) => {$(
        impl From<$t> for Value { fn from(x: $t) -> Value { Value::$v(x) } }
    )*};
}
from_impl!(i32 => Int, i64 => Long, f32 => Float, f64 => Double, bool => Boolean, String => String,
    i16 => Short, i8 => Byte);
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::String(s.to_string())
    }
}

impl Value {
    /// The `VAL_*` tag `Parcel.getValueType` picks for this value.
    pub fn type_tag(&self) -> i32 {
        match self {
            Value::Null => VAL_NULL,
            Value::String(_) => VAL_STRING,
            Value::Int(_) => VAL_INTEGER,
            Value::Map(_) => VAL_MAP,
            Value::Bundle(_) => VAL_BUNDLE,
            Value::PersistableBundle(_) => VAL_PERSISTABLEBUNDLE,
            Value::Parcelable(_) => VAL_PARCELABLE,
            Value::Short(_) => VAL_SHORT,
            Value::Long(_) => VAL_LONG,
            Value::Float(_) => VAL_FLOAT,
            Value::Double(_) => VAL_DOUBLE,
            Value::Boolean(_) => VAL_BOOLEAN,
            Value::CharSequence(_) => VAL_CHARSEQUENCE,
            Value::List(_) => VAL_LIST,
            Value::SparseArray(_) => VAL_SPARSEARRAY,
            Value::ByteArray(_) => VAL_BYTEARRAY,
            Value::StringArray(_) => VAL_STRINGARRAY,
            Value::IBinder(_) => VAL_IBINDER,
            Value::ParcelableArray(_) => VAL_PARCELABLEARRAY,
            Value::ObjectArray(_) => VAL_OBJECTARRAY,
            Value::IntArray(_) => VAL_INTARRAY,
            Value::LongArray(_) => VAL_LONGARRAY,
            Value::Byte(_) => VAL_BYTE,
            Value::Serializable { .. } => VAL_SERIALIZABLE,
            Value::SparseBooleanArray(_) => VAL_SPARSEBOOLEANARRAY,
            Value::BooleanArray(_) => VAL_BOOLEANARRAY,
            Value::CharSequenceArray(_) => VAL_CHARSEQUENCEARRAY,
            Value::Size(_) => VAL_SIZE,
            Value::SizeF(_) => VAL_SIZEF,
            Value::DoubleArray(_) => VAL_DOUBLEARRAY,
            Value::Char(_) => VAL_CHAR,
            Value::ShortArray(_) => VAL_SHORTARRAY,
            Value::CharArray(_) => VAL_CHARARRAY,
            Value::FloatArray(_) => VAL_FLOATARRAY,
        }
    }

    /// `isLengthPrefixed` (Parcel.java:5153).
    pub fn is_length_prefixed(tag: i32) -> bool {
        matches!(
            tag,
            VAL_MAP | VAL_PARCELABLE | VAL_LIST | VAL_SPARSEARRAY | VAL_PARCELABLEARRAY | VAL_OBJECTARRAY | VAL_SERIALIZABLE
        )
    }

    /// True if writing this value puts a binder object in the parcel (so its
    /// bytes cannot be detached from the parcel they are written to).
    pub fn contains_binder(&self) -> bool {
        match self {
            Value::IBinder(_) => true,
            Value::Parcelable(ParcelableValue { payload: Payload::Binder(_) | Payload::BytesThenBinder(..) | Payload::Slice(_), .. }) => true,
            Value::ParcelableArray(v) => v.iter().flatten().any(|p| matches!(p.payload, Payload::Binder(_) | Payload::BytesThenBinder(..) | Payload::Slice(_))),
            Value::Map(m) => m.iter().any(|(k, v)| k.contains_binder() || v.contains_binder()),
            Value::List(v) | Value::ObjectArray(v) => v.iter().any(Value::contains_binder),
            Value::SparseArray(v) => v.iter().any(|(_, v)| v.contains_binder()),
            Value::Bundle(b) => b.contains_binder(),
            Value::PersistableBundle(b) => b.contains_binder(),
            _ => false,
        }
    }

    /// A Parcelable of ours as a bundle value (`Bundle.putParcelable`).
    pub fn parcelable<T: NamedParcelable>(v: &T) -> AbiResult<Value> {
        Ok(Value::Parcelable(ParcelableValue::encode(v)?))
    }

    // ---- writing ----------------------------------------------------------------------

    /// `Parcel.writeValue(Object)`: tag, then (length-prefixed types) the byte
    /// length and the body.
    pub fn write(&self, p: &mut Parcel) {
        let tag = self.type_tag();
        p.write_i32(tag);
        if Self::is_length_prefixed(tag) {
            write_length_prefixed(p, |p| self.write_body(p));
        } else {
            self.write_body(p);
        }
    }

    /// `Parcel.writeValue(int type, Object)`: the body, no tag.
    pub fn write_body(&self, p: &mut Parcel) {
        match self {
            Value::Null => {}
            Value::String(s) => p.write_string16(Some(s)),
            Value::Int(i) => p.write_i32(*i),
            Value::Map(m) => {
                // writeMapInternal :1463
                p.write_i32(m.len() as i32);
                for (k, v) in m {
                    k.write(p);
                    v.write(p);
                }
            }
            Value::Bundle(b) => b.write_to_parcel(p),
            Value::PersistableBundle(b) => b.write_to_parcel(p),
            Value::Parcelable(pv) => pv.write(p),
            Value::Short(s) => p.write_i32(*s as i32),
            Value::Long(l) => p.write_i64(*l),
            Value::Float(f) => p.write_f32(*f),
            Value::Double(d) => p.write_f64(*d),
            Value::Boolean(b) => p.write_i32(*b as i32),
            Value::CharSequence(s) => write_char_sequence(p, Some(s)),
            Value::List(l) | Value::ObjectArray(l) => {
                // writeList :1613 / writeArray :1632
                p.write_i32(l.len() as i32);
                for v in l {
                    v.write(p);
                }
            }
            Value::SparseArray(s) => {
                // writeSparseArray :1652
                p.write_i32(s.len() as i32);
                for (k, v) in s {
                    p.write_i32(*k);
                    v.write(p);
                }
            }
            Value::ByteArray(b) => p.write_byte_array(Some(b)),
            Value::StringArray(a) => p.write_string_array(Some(a)),
            Value::IBinder(b) => p.write_strong_binder(b.as_ref().map(|b| &b.0)),
            Value::ParcelableArray(a) => {
                // writeParcelableArray :4708
                p.write_i32(a.len() as i32);
                for e in a {
                    match e {
                        None => p.write_string16(None),
                        Some(pv) => pv.write(p),
                    }
                }
            }
            Value::IntArray(a) => p.write_i32_array(Some(a)),
            Value::LongArray(a) => p.write_i64_array(Some(a)),
            Value::Byte(b) => p.write_i32(*b as i32),
            Value::Serializable { class_name, data } => {
                // writeSerializable :3078
                p.write_string16(Some(class_name));
                p.write_byte_array(Some(data));
            }
            Value::SparseBooleanArray(a) => {
                // writeSparseBooleanArray :1667 (the value goes through writeByte = writeInt)
                p.write_i32(a.len() as i32);
                for (k, v) in a {
                    p.write_i32(*k);
                    p.write_i32(*v as i32);
                }
            }
            Value::BooleanArray(a) => {
                p.write_i32(a.len() as i32);
                for b in a {
                    p.write_i32(*b as i32);
                }
            }
            Value::CharSequenceArray(a) => {
                // writeCharSequenceArray :2188
                p.write_i32(a.len() as i32);
                for s in a {
                    write_char_sequence(p, s.as_deref());
                }
            }
            Value::Size(s) => {
                p.write_i32(s.width);
                p.write_i32(s.height);
            }
            Value::SizeF(s) => {
                p.write_f32(s.width);
                p.write_f32(s.height);
            }
            Value::DoubleArray(a) => {
                p.write_i32(a.len() as i32);
                for d in a {
                    p.write_f64(*d);
                }
            }
            Value::Char(c) => p.write_i32(*c as i32),
            Value::ShortArray(a) => {
                p.write_i32(a.len() as i32);
                for s in a {
                    p.write_i32(*s as i32);
                }
            }
            Value::CharArray(a) => {
                p.write_i32(a.len() as i32);
                for c in a {
                    p.write_i32(*c as i32);
                }
            }
            Value::FloatArray(a) => {
                p.write_i32(a.len() as i32);
                for f in a {
                    p.write_f32(*f);
                }
            }
        }
    }

    // ---- reading ----------------------------------------------------------------------

    /// `Parcel.readValue(loader)` with the process-wide class registry.
    pub fn read(p: &mut Parcel) -> AbiResult<Value> {
        let reg = ClassRegistry::global();
        Value::read_with(p, &reg)
    }

    pub fn read_with(p: &mut Parcel, reg: &ClassRegistry) -> AbiResult<Value> {
        Self::read_depth(p, reg, 0)
    }

    pub(crate) fn read_depth(p: &mut Parcel, reg: &ClassRegistry, depth: usize) -> AbiResult<Value> {
        if depth > MAX_DEPTH {
            return Err(AbiError::bad("value nesting too deep"));
        }
        let tag = p.read_i32()?;
        if Self::is_length_prefixed(tag) {
            let len = p.read_i32()?;
            let start = p.data_position();
            if len < 0 || start.saturating_add(len as usize) > p.data().len() {
                return Err(AbiError::bad(format!("bad length {len} for value type {tag}")));
            }
            let end = start + len as usize;
            let v = Self::read_body(p, tag, Some(end), reg, depth)?;
            // Parcel.java:4744: a body that does not consume exactly `length` is an error.
            if p.data_position() != end {
                return Err(AbiError::bad(format!(
                    "value type {tag} consumed {} bytes but {len} were expected",
                    p.data_position() - start
                )));
            }
            Ok(v)
        } else {
            Self::read_body(p, tag, None, reg, depth)
        }
    }

    /// Reads a body of type `tag` (`readValue(int type, ...)`). `end` is the
    /// end of the length-prefixed region for the types that have one.
    fn read_body(p: &mut Parcel, tag: i32, end: Option<usize>, reg: &ClassRegistry, depth: usize) -> AbiResult<Value> {
        fn count(p: &mut Parcel, elem: usize) -> AbiResult<Option<usize>> {
            let n = p.read_i32()?;
            if n < 0 {
                return Ok(None);
            }
            let n = n as usize;
            if n.checked_mul(elem).map_or(true, |t| t > p.data_avail()) {
                return Err(AbiError::bad(format!("array length {n} exceeds the parcel")));
            }
            Ok(Some(n))
        }
        Ok(match tag {
            VAL_NULL => Value::Null,
            VAL_STRING => p.read_string16()?.map_or(Value::Null, Value::String),
            VAL_INTEGER => Value::Int(p.read_i32()?),
            VAL_MAP => match count(p, 8)? {
                None => Value::Null,
                Some(n) => {
                    let mut m = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        let k = Self::read_depth(p, reg, depth + 1)?;
                        let v = Self::read_depth(p, reg, depth + 1)?;
                        m.push((k, v));
                    }
                    Value::Map(m)
                }
            },
            VAL_BUNDLE => {
                Bundle::read_nullable_with(p, reg)?.map_or(Value::Null, |b| Value::Bundle(Box::new(b)))
            }
            VAL_PERSISTABLEBUNDLE => PersistableBundle::read_nullable_with(p, reg)?
                .map_or(Value::Null, |b| Value::PersistableBundle(Box::new(b))),
            VAL_PARCELABLE => {
                let end = end.ok_or_else(|| AbiError::bad("VAL_PARCELABLE without a length"))?;
                match p.read_string16()? {
                    None => Value::Null,
                    Some(name) => {
                        let payload = match reg.get(&name) {
                            Some(ClassKind::SingleBinder) => Payload::Binder(p.read_strong_binder()?.map(BinderRef)),
                            _ => {
                                let pos = p.data_position();
                                let bytes = read_raw(p, end.saturating_sub(pos))?;
                                if may_contain_binder_objects(&bytes) {
                                    // keep the bytes together with their binder/fd objects (see Payload::Slice)
                                    let mut snap = Parcel::new();
                                    snap.append_from(p, pos, bytes.len()).map_err(|st| AbiError::bad(format!("cannot copy parcelable {name}: status {st}")))?;
                                    Payload::Slice(ParcelBox(std::sync::Arc::new(snap)))
                                } else {
                                    Payload::Bytes(bytes)
                                }
                            }
                        };
                        Value::Parcelable(ParcelableValue { class_name: name, payload })
                    }
                }
            }
            VAL_SHORT => Value::Short(p.read_i32()? as i16),
            VAL_LONG => Value::Long(p.read_i64()?),
            VAL_FLOAT => Value::Float(p.read_f32()?),
            VAL_DOUBLE => Value::Double(p.read_f64()?),
            // Parcel.java:5032 `readInt() == 1`
            VAL_BOOLEAN => Value::Boolean(p.read_i32()? == 1),
            VAL_CHARSEQUENCE => read_char_sequence(p)?.map_or(Value::Null, Value::CharSequence),
            VAL_LIST => match count(p, 4)? {
                None => Value::Null,
                Some(n) => {
                    let mut l = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        l.push(Self::read_depth(p, reg, depth + 1)?);
                    }
                    Value::List(l)
                }
            },
            VAL_OBJECTARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => {
                    let mut l = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        l.push(Self::read_depth(p, reg, depth + 1)?);
                    }
                    Value::ObjectArray(l)
                }
            },
            VAL_SPARSEARRAY => match count(p, 8)? {
                None => Value::Null,
                Some(n) => {
                    let mut l = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        let k = p.read_i32()?;
                        l.push((k, Self::read_depth(p, reg, depth + 1)?));
                    }
                    Value::SparseArray(l)
                }
            },
            VAL_SPARSEBOOLEANARRAY => match count(p, 8)? {
                None => Value::Null,
                Some(n) => {
                    let mut l = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        let k = p.read_i32()?;
                        // readSparseBooleanArrayInternal :5896 `readByte() == 1`
                        l.push((k, (p.read_i32()? as i8) == 1));
                    }
                    Value::SparseBooleanArray(l)
                }
            },
            VAL_BOOLEANARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => Value::BooleanArray((0..n).map(|_| Ok(p.read_i32()? != 0)).collect::<AbiResult<_>>()?),
            },
            VAL_BYTEARRAY => p.read_byte_array()?.map_or(Value::Null, Value::ByteArray),
            VAL_STRINGARRAY => p.read_string_array()?.map_or(Value::Null, Value::StringArray),
            VAL_CHARSEQUENCEARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => {
                    Value::CharSequenceArray((0..n).map(|_| read_char_sequence(p)).collect::<AbiResult<Vec<_>>>()?)
                }
            },
            VAL_IBINDER => Value::IBinder(p.read_strong_binder()?.map(BinderRef)),
            VAL_PARCELABLEARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => {
                    let mut l = Vec::with_capacity(n.min(256));
                    for _ in 0..n {
                        l.push(read_parcelable_record(p, reg)?);
                    }
                    Value::ParcelableArray(l)
                }
            },
            VAL_INTARRAY => p.read_i32_array()?.map_or(Value::Null, Value::IntArray),
            VAL_LONGARRAY => p.read_i64_array()?.map_or(Value::Null, Value::LongArray),
            VAL_BYTE => Value::Byte(p.read_i32()? as i8),
            VAL_SERIALIZABLE => match p.read_string16()? {
                None => Value::Null,
                Some(class_name) => {
                    let data = p.read_byte_array()?.unwrap_or_default();
                    Value::Serializable { class_name, data }
                }
            },
            VAL_SIZE => Value::Size(Size { width: p.read_i32()?, height: p.read_i32()? }),
            VAL_SIZEF => Value::SizeF(SizeF { width: p.read_f32()?, height: p.read_f32()? }),
            VAL_DOUBLEARRAY => match count(p, 8)? {
                None => Value::Null,
                Some(n) => Value::DoubleArray((0..n).map(|_| Ok(p.read_f64()?)).collect::<AbiResult<_>>()?),
            },
            VAL_CHAR => Value::Char(p.read_i32()? as u16),
            VAL_SHORTARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => Value::ShortArray((0..n).map(|_| Ok(p.read_i32()? as i16)).collect::<AbiResult<_>>()?),
            },
            VAL_CHARARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => Value::CharArray((0..n).map(|_| Ok(p.read_i32()? as u16)).collect::<AbiResult<_>>()?),
            },
            VAL_FLOATARRAY => match count(p, 4)? {
                None => Value::Null,
                Some(n) => Value::FloatArray((0..n).map(|_| Ok(p.read_f32()?)).collect::<AbiResult<_>>()?),
            },
            other => {
                return Err(AbiError::bad(format!(
                    "Unmarshalling unknown type code {other} at offset {}",
                    p.data_position().saturating_sub(4)
                )));
            }
        })
    }

    // ---- accessors --------------------------------------------------------------------

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Long(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Boolean(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_bundle(&self) -> Option<&Bundle> {
        match self {
            Value::Bundle(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_parcelable(&self) -> Option<&ParcelableValue> {
        match self {
            Value::Parcelable(p) => Some(p),
            _ => None,
        }
    }
}

impl Parcelable for Value {
    /// `Parcel.writeValue`.
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.write(p)
    }
    /// `Parcel.readValue`.
    fn read_from_parcel(p: &mut Parcel) -> rbbinder::PResult<Self> {
        Value::read(p).map_err(to_status)
    }
}

/// One `writeParcelable` record without a length (an element of a `Parcelable[]`):
/// the class name, then the data. Only known classes can be skipped.
fn read_parcelable_record(p: &mut Parcel, reg: &ClassRegistry) -> AbiResult<Option<ParcelableValue>> {
    let Some(name) = p.read_string16()? else { return Ok(None) };
    match reg.get(&name) {
        None => Err(AbiError::unsupported(format!(
            "unknown parcelable class {name} inside a Parcelable[]: its elements carry no length, so it \
             cannot be skipped (register a skipper with ClassRegistry::register)"
        ))),
        Some(ClassKind::SingleBinder) => Ok(Some(ParcelableValue {
            class_name: name,
            payload: Payload::Binder(p.read_strong_binder()?.map(BinderRef)),
        })),
        Some(ClassKind::Skipper(skip)) => {
            let start = p.data_position();
            skip(p).map_err(|st| {
                let mut e = status_to_abi(st);
                e.message = format!("while skipping {name} in a Parcelable[]: {}", e.message);
                e
            })?;
            let end = p.data_position();
            let bytes = p.data()[start..end].to_vec();
            if may_contain_binder_objects(&bytes) {
                return Err(AbiError::unsupported(format!(
                    "{name} holds binder/fd objects: cannot carry it as bytes"
                )));
            }
            Ok(Some(ParcelableValue { class_name: name, payload: Payload::Bytes(bytes) }))
        }
    }
}

/// `TextUtils.writeToParcel` for a plain (unstyled) `CharSequence`:
/// `writeInt(1)` then `writeString8` (TextUtils.java:842-849). `None` writes the
/// string as null (`1, -1`).
pub fn write_char_sequence(p: &mut Parcel, s: Option<&str>) {
    p.write_i32(1);
    write_string8(p, s);
}

/// `TextUtils.CHAR_SEQUENCE_CREATOR.createFromParcel` (TextUtils.java:864): int
/// kind, String8; kind 1 is a plain string; anything else is a `Spanned` whose
/// span records cannot be skipped without decoding each span class: an error.
pub fn read_char_sequence(p: &mut Parcel) -> AbiResult<Option<String>> {
    let kind = p.read_i32()?;
    match read_string8(p)? {
        None => Ok(None),
        Some(s) if kind == 1 => Ok(Some(s)),
        Some(_) => Err(AbiError::unsupported("styled CharSequence (Spanned with spans) is not supported")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(v: &Value) -> Value {
        let mut p = Parcel::new();
        v.write(&mut p);
        p.rewind();
        let out = Value::read(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0, "{v:?} left bytes");
        out
    }

    fn bytes(v: &Value) -> Vec<u8> {
        let mut p = Parcel::new();
        v.write(&mut p);
        p.data().to_vec()
    }

    fn w(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn tag_values_match_parcel_java() {
        // Parcel.java:318-351
        assert_eq!(
            [VAL_NULL, VAL_STRING, VAL_INTEGER, VAL_MAP, VAL_BUNDLE, VAL_PARCELABLE, VAL_SHORT, VAL_LONG, VAL_FLOAT],
            [-1, 0, 1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(VAL_PERSISTABLEBUNDLE, 25);
        assert_eq!(VAL_FLOATARRAY, 32);
        assert_eq!(VAL_SPARSEBOOLEANARRAY, 22);
    }

    #[test]
    fn scalar_golden_bytes() {
        assert_eq!(bytes(&Value::Null), w(&[-1]));
        assert_eq!(bytes(&Value::Int(7)), w(&[1, 7]));
        assert_eq!(bytes(&Value::Boolean(true)), w(&[9, 1]));
        assert_eq!(bytes(&Value::Short(-2)), w(&[5, -2]));
        assert_eq!(bytes(&Value::Byte(-1)), w(&[20, -1]));
        assert_eq!(bytes(&Value::Char(0x41)), w(&[29, 0x41]));
        assert_eq!(bytes(&Value::Long(1)), w(&[6, 1, 0]));
        assert_eq!(bytes(&Value::Float(1.0)), w(&[7, 0x3f80_0000]));
        // VAL_STRING "a": 0, len 1, 'a' 0, NUL 0 (String16 + pad)
        // VAL_STRING "a": 0, len 1, then the UTF-16 unit 'a' and the NUL unit = one word 0x61
        assert_eq!(bytes(&Value::String("a".into())), w(&[0, 1, 0x61]));
    }

    #[test]
    fn length_prefixed_list_golden() {
        // writeValue(ArrayList{1, null}): tag 11, length = bytes after the length word,
        // then N=2, [1,1], [-1]  => 4 + 8 + 4 = 16 bytes
        let v = Value::List(vec![Value::Int(1), Value::Null]);
        assert_eq!(bytes(&v), w(&[11, 16, 2, 1, 1, -1]));
        assert_eq!(roundtrip(&v), v);
    }

    #[test]
    fn parcelable_value_is_length_prefixed_and_carried_raw() {
        // writeValue(ComponentName("a","b")): tag 4, length, "android.content.ComponentName", "a", "b"
        let cn = Value::Parcelable(ParcelableValue::from_bytes("x.Y", w(&[1, 0x61, 1, 0x62])).unwrap());
        let b = bytes(&cn);
        assert_eq!(&b[..4], &4i32.to_le_bytes());
        // class "x.Y": len 3 -> (3+1)*2 = 8 bytes; payload 16 bytes; total = 4 + 8 + 16 = 28
        assert_eq!(&b[4..8], &28i32.to_le_bytes());
        assert_eq!(roundtrip(&cn), cn);
    }

    #[test]
    fn unknown_parcelable_class_is_carried_losslessly() {
        let pv = ParcelableValue::from_bytes("com.example.Weird", w(&[1, 2, 3, 4, 5])).unwrap();
        let v = Value::List(vec![Value::Parcelable(pv.clone()), Value::Int(9)]);
        assert_eq!(roundtrip(&v), v);
    }

    #[test]
    fn every_scalar_and_array_roundtrips() {
        let vals = vec![
            Value::Null,
            Value::String("héllo 😀".into()),
            Value::Int(-5),
            Value::Short(300),
            Value::Long(i64::MIN),
            Value::Float(1.5),
            Value::Double(-2.25),
            Value::Boolean(false),
            Value::Byte(-128),
            Value::Char(0xD83D),
            Value::CharSequence("seq".into()),
            Value::ByteArray(vec![1, 2, 3]),
            Value::StringArray(vec![Some("a".into()), None, Some("".into())]),
            Value::IntArray(vec![1, -2]),
            Value::LongArray(vec![1, -2]),
            Value::BooleanArray(vec![true, false, true]),
            Value::DoubleArray(vec![0.5]),
            Value::FloatArray(vec![0.25, 8.0]),
            Value::ShortArray(vec![-1, 2]),
            Value::CharArray(vec![65, 66]),
            Value::CharSequenceArray(vec![Some("x".into()), None]),
            Value::Size(Size { width: 3, height: 4 }),
            Value::SizeF(SizeF { width: 1.5, height: 2.5 }),
            Value::SparseBooleanArray(vec![(1, true), (5, false)]),
            Value::SparseArray(vec![(2, Value::Int(1)), (9, Value::String("z".into()))]),
            Value::Map(vec![(Value::String("k".into()), Value::Int(1)), (Value::Int(2), Value::Null)]),
            Value::ObjectArray(vec![Value::Int(1), Value::String("s".into())]),
            Value::Serializable { class_name: "java.lang.Foo".into(), data: vec![0xAC, 0xED, 0, 5] },
        ];
        for v in &vals {
            assert_eq!(&roundtrip(v), v, "{v:?}");
        }
    }

    #[test]
    fn null_array_and_string_read_as_null() {
        // VAL_STRING with a null string / VAL_BYTEARRAY with -1 length
        let mut p = Parcel::from_bytes(w(&[VAL_STRING, -1, VAL_BYTEARRAY, -1, VAL_INTARRAY, -1]));
        assert_eq!(Value::read(&mut p).unwrap(), Value::Null);
        assert_eq!(Value::read(&mut p).unwrap(), Value::Null);
        assert_eq!(Value::read(&mut p).unwrap(), Value::Null);
    }

    #[test]
    fn boolean_reads_only_one_as_true() {
        // Parcel.java:5032 `readInt() == 1`
        let mut p = Parcel::from_bytes(w(&[VAL_BOOLEAN, 2]));
        assert_eq!(Value::read(&mut p).unwrap(), Value::Boolean(false));
    }

    #[test]
    fn wrong_length_prefix_is_rejected() {
        // a list claiming 100 bytes but holding 12
        let mut p = Parcel::from_bytes(w(&[VAL_LIST, 12, 1, VAL_INTEGER, 5]));
        assert!(Value::read(&mut p).is_ok());
        let mut p = Parcel::from_bytes(w(&[VAL_LIST, 8, 1, VAL_INTEGER, 5]));
        assert!(Value::read(&mut p).is_err(), "body overran the declared length");
        let mut p = Parcel::from_bytes(w(&[VAL_LIST, 100, 0]));
        assert!(Value::read(&mut p).is_err());
    }

    #[test]
    fn unknown_tag_and_hostile_counts_error_cleanly() {
        let mut p = Parcel::from_bytes(w(&[99]));
        let e = Value::read(&mut p).unwrap_err();
        assert!(e.message.contains("unknown type code 99"), "{e}");
        let mut p = Parcel::from_bytes(w(&[VAL_INTARRAY, i32::MAX]));
        assert!(Value::read(&mut p).is_err());
        let mut p = Parcel::from_bytes(w(&[VAL_STRINGARRAY, 0x7fff_ffff]));
        assert!(Value::read(&mut p).is_err());
    }

    #[test]
    fn deep_nesting_is_bounded() {
        // 200 nested single-element lists
        let mut v = Value::Int(1);
        for _ in 0..200 {
            v = Value::List(vec![v]);
        }
        let mut p = Parcel::new();
        v.write(&mut p);
        p.rewind();
        assert!(Value::read(&mut p).is_err());
    }

    #[test]
    fn styled_charsequence_is_an_error_not_corruption() {
        // kind 0 ("Spanned") + "x" + span id 5 ...
        let mut p = Parcel::new();
        p.write_i32(VAL_CHARSEQUENCE);
        p.write_i32(0);
        write_string8(&mut p, Some("x"));
        p.write_i32(0);
        p.rewind();
        let e = Value::read(&mut p).unwrap_err();
        assert_eq!(e.status, BAD_TYPE);
    }

    #[test]
    fn parcelable_array_of_unknown_class_is_an_error() {
        let mut p = Parcel::new();
        p.write_i32(VAL_PARCELABLEARRAY);
        write_length_prefixed(&mut p, |p| {
            p.write_i32(1);
            p.write_string16(Some("com.example.Unknown"));
            p.write_i32(42);
        });
        p.rewind();
        let e = Value::read(&mut p).unwrap_err();
        assert!(e.message.contains("com.example.Unknown"), "{e}");
    }

    #[test]
    fn parcelable_array_of_known_classes() {
        let a = Value::ParcelableArray(vec![
            Some(
                ParcelableValue::from_bytes(
                    "android.graphics.Rect",
                    w(&[1, 2, 3, 4]),
                )
                .unwrap(),
            ),
            None,
        ]);
        assert_eq!(roundtrip(&a), a);
    }

    #[test]
    fn binder_value_roundtrips_inside_a_parcel() {
        let svc = crate::util::test_binder();
        let v = Value::List(vec![Value::IBinder(Some(BinderRef(svc.clone()))), Value::Int(3)]);
        let mut p = Parcel::new();
        v.write(&mut p);
        p.rewind();
        let back = Value::read(&mut p).unwrap();
        assert_eq!(back, v);
        assert!(v.contains_binder());
    }
}
