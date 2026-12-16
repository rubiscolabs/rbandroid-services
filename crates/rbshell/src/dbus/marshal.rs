//! D-Bus wire marshalling: the type system (signatures), [`Value`], and the encoder / decoder.
//!
//! Spec: <https://dbus.freedesktop.org/doc/dbus-specification.html#message-protocol-marshaling>.
//! Everything is aligned relative to the start of the message; the header is padded to 8 so the body
//! can be encoded on its own starting at offset 0. We always *send* little endian and *accept* both.

use std::fmt;

/// Maximum nesting of arrays / structs / variants accepted (the spec limits both to 32; variants are
/// limited by recursion here).
const MAX_DEPTH: usize = 64;
/// Maximum array payload (spec: 64 MiB).
const MAX_ARRAY: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarshalError(pub String);

impl fmt::Display for MarshalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "dbus marshalling: {}", self.0)
    }
}
impl std::error::Error for MarshalError {}

fn err<T>(m: impl Into<String>) -> Result<T, MarshalError> {
    Err(MarshalError(m.into()))
}

/// A complete D-Bus type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Byte,
    Bool,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F64,
    Str,
    ObjectPath,
    Signature,
    UnixFd,
    Variant,
    Array(Box<Type>),
    Struct(Vec<Type>),
    DictEntry(Box<Type>, Box<Type>),
}

impl Type {
    pub fn align(&self) -> usize {
        match self {
            Type::Byte | Type::Signature | Type::Variant => 1,
            Type::I16 | Type::U16 => 2,
            Type::Bool | Type::I32 | Type::U32 | Type::Str | Type::ObjectPath | Type::UnixFd | Type::Array(_) => 4,
            Type::I64 | Type::U64 | Type::F64 | Type::Struct(_) | Type::DictEntry(..) => 8,
        }
    }

    pub fn write_sig(&self, out: &mut String) {
        match self {
            Type::Byte => out.push('y'),
            Type::Bool => out.push('b'),
            Type::I16 => out.push('n'),
            Type::U16 => out.push('q'),
            Type::I32 => out.push('i'),
            Type::U32 => out.push('u'),
            Type::I64 => out.push('x'),
            Type::U64 => out.push('t'),
            Type::F64 => out.push('d'),
            Type::Str => out.push('s'),
            Type::ObjectPath => out.push('o'),
            Type::Signature => out.push('g'),
            Type::UnixFd => out.push('h'),
            Type::Variant => out.push('v'),
            Type::Array(e) => {
                out.push('a');
                e.write_sig(out);
            }
            Type::Struct(fs) => {
                out.push('(');
                for f in fs {
                    f.write_sig(out);
                }
                out.push(')');
            }
            Type::DictEntry(k, v) => {
                out.push('{');
                k.write_sig(out);
                v.write_sig(out);
                out.push('}');
            }
        }
    }

    pub fn signature(&self) -> String {
        let mut s = String::new();
        self.write_sig(&mut s);
        s
    }

    /// Parses a signature of zero or more complete types (`"susssasa{sv}i"`).
    pub fn parse_all(sig: &str) -> Result<Vec<Type>, MarshalError> {
        let b = sig.as_bytes();
        let mut pos = 0;
        let mut out = vec![];
        while pos < b.len() {
            out.push(Self::parse_one(b, &mut pos, 0)?);
        }
        Ok(out)
    }

    fn parse_one(b: &[u8], pos: &mut usize, depth: usize) -> Result<Type, MarshalError> {
        if depth > 32 {
            return err("signature nested too deep");
        }
        let Some(&c) = b.get(*pos) else { return err("signature ends early") };
        *pos += 1;
        Ok(match c {
            b'y' => Type::Byte,
            b'b' => Type::Bool,
            b'n' => Type::I16,
            b'q' => Type::U16,
            b'i' => Type::I32,
            b'u' => Type::U32,
            b'x' => Type::I64,
            b't' => Type::U64,
            b'd' => Type::F64,
            b's' => Type::Str,
            b'o' => Type::ObjectPath,
            b'g' => Type::Signature,
            b'h' => Type::UnixFd,
            b'v' => Type::Variant,
            b'a' => {
                if b.get(*pos) == Some(&b'{') {
                    *pos += 1;
                    let k = Self::parse_one(b, pos, depth + 1)?;
                    if matches!(k, Type::Variant | Type::Array(_) | Type::Struct(_) | Type::DictEntry(..)) {
                        return err("dict entry key must be a basic type");
                    }
                    let v = Self::parse_one(b, pos, depth + 1)?;
                    if b.get(*pos) != Some(&b'}') {
                        return err("dict entry must have exactly two types");
                    }
                    *pos += 1;
                    Type::Array(Box::new(Type::DictEntry(Box::new(k), Box::new(v))))
                } else {
                    Type::Array(Box::new(Self::parse_one(b, pos, depth + 1)?))
                }
            }
            b'(' => {
                let mut fields = vec![];
                loop {
                    match b.get(*pos) {
                        Some(b')') => {
                            *pos += 1;
                            break;
                        }
                        Some(_) => fields.push(Self::parse_one(b, pos, depth + 1)?),
                        None => return err("unterminated struct"),
                    }
                }
                if fields.is_empty() {
                    return err("empty struct");
                }
                Type::Struct(fields)
            }
            other => return err(format!("unknown type code {:?}", other as char)),
        })
    }
}

/// A D-Bus value. Arrays remember their element type (an empty array still has one).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    UnixFd(u32),
    Variant(Box<Value>),
    Array(Type, Vec<Value>),
    /// An `ay`, stored compactly (pictures travel in these). Decoding always produces this form for `ay`.
    ByteArray(Vec<u8>),
    Struct(Vec<Value>),
    DictEntry(Box<Value>, Box<Value>),
}

impl Value {
    pub fn type_of(&self) -> Type {
        match self {
            Value::Byte(_) => Type::Byte,
            Value::Bool(_) => Type::Bool,
            Value::I16(_) => Type::I16,
            Value::U16(_) => Type::U16,
            Value::I32(_) => Type::I32,
            Value::U32(_) => Type::U32,
            Value::I64(_) => Type::I64,
            Value::U64(_) => Type::U64,
            Value::F64(_) => Type::F64,
            Value::Str(_) => Type::Str,
            Value::ObjectPath(_) => Type::ObjectPath,
            Value::Signature(_) => Type::Signature,
            Value::UnixFd(_) => Type::UnixFd,
            Value::Variant(_) => Type::Variant,
            Value::Array(t, _) => Type::Array(Box::new(t.clone())),
            Value::ByteArray(_) => Type::Array(Box::new(Type::Byte)),
            Value::Struct(f) => Type::Struct(f.iter().map(Value::type_of).collect()),
            Value::DictEntry(k, v) => Type::DictEntry(Box::new(k.type_of()), Box::new(v.type_of())),
        }
    }

    // ---- constructors -------------------------------------------------------------------------
    pub fn s(v: impl Into<String>) -> Value {
        Value::Str(v.into())
    }
    pub fn u(v: u32) -> Value {
        Value::U32(v)
    }
    pub fn i(v: i32) -> Value {
        Value::I32(v)
    }
    pub fn t(v: u64) -> Value {
        Value::U64(v)
    }
    pub fn x(v: i64) -> Value {
        Value::I64(v)
    }
    pub fn b(v: bool) -> Value {
        Value::Bool(v)
    }
    pub fn variant(v: Value) -> Value {
        Value::Variant(Box::new(v))
    }
    pub fn strings<I, S>(items: I) -> Value
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Value::Array(Type::Str, items.into_iter().map(|s| Value::Str(s.into())).collect())
    }
    pub fn bytes(data: &[u8]) -> Value {
        Value::ByteArray(data.to_vec())
    }
    /// `a{sv}` from pairs (the values are wrapped in variants for you).
    pub fn dict_sv<I, K>(items: I) -> Value
    where
        I: IntoIterator<Item = (K, Value)>,
        K: Into<String>,
    {
        Value::Array(
            Type::DictEntry(Box::new(Type::Str), Box::new(Type::Variant)),
            items.into_iter().map(|(k, v)| Value::DictEntry(Box::new(Value::Str(k.into())), Box::new(Value::variant(v)))).collect(),
        )
    }
    /// An empty `a{sv}`.
    pub fn empty_dict_sv() -> Value {
        Value::dict_sv(Vec::<(String, Value)>::new())
    }

    // ---- accessors ----------------------------------------------------------------------------
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::ObjectPath(s) | Value::Signature(s) => Some(s),
            Value::Variant(v) => v.as_str(),
            _ => None,
        }
    }
    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Value::U32(v) => Some(*v),
            Value::Variant(v) => v.as_u32(),
            _ => None,
        }
    }
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::I32(v) => Some(*v),
            Value::Variant(v) => v.as_i32(),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::U64(v) => Some(*v),
            Value::Variant(v) => v.as_u64(),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::I64(v) => Some(*v),
            Value::Variant(v) => v.as_i64(),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(v) => Some(*v),
            Value::Variant(v) => v.as_bool(),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::F64(v) => Some(*v),
            Value::Variant(v) => v.as_f64(),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(_, v) => Some(v),
            Value::Variant(v) => v.as_array(),
            _ => None,
        }
    }
    pub fn as_struct(&self) -> Option<&[Value]> {
        match self {
            Value::Struct(v) => Some(v),
            Value::Variant(v) => v.as_struct(),
            _ => None,
        }
    }
    pub fn as_string_array(&self) -> Option<Vec<String>> {
        self.as_array()?.iter().map(|v| v.as_str().map(str::to_string)).collect()
    }
    /// The bytes of an `ay`.
    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        match self {
            Value::ByteArray(b) => Some(b.clone()),
            Value::Variant(v) => v.as_bytes(),
            Value::Array(Type::Byte, items) => items.iter().map(|v| if let Value::Byte(b) = v { Some(*b) } else { None }).collect(),
            _ => None,
        }
    }
    /// The entries of an `a{s?}` as (key, value-with-variants-unwrapped).
    pub fn as_dict(&self) -> Option<Vec<(String, &Value)>> {
        let mut out = vec![];
        for e in self.as_array()? {
            if let Value::DictEntry(k, v) = e {
                let v: &Value = match &**v {
                    Value::Variant(inner) => inner,
                    other => other,
                };
                out.push((k.as_str()?.to_string(), v));
            } else {
                return None;
            }
        }
        Some(out)
    }
}

/// The signature of a list of values.
pub fn signature_of(values: &[Value]) -> String {
    let mut s = String::new();
    for v in values {
        v.type_of().write_sig(&mut s);
    }
    s
}

// =============================================================================================
// Encoder
// =============================================================================================

/// Appends values to a buffer, aligning relative to the start of the *message* (`base` is the offset
/// of `buf[0]` in the message; always 0 for a whole message, a multiple of 8 for a body).
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer { buf: Vec::new() }
    }
    pub fn pad(&mut self, align: usize) {
        while self.buf.len() % align != 0 {
            self.buf.push(0);
        }
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.pad(2);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.pad(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.pad(8);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn string(&mut self, s: &str) -> Result<(), MarshalError> {
        if s.as_bytes().contains(&0) {
            return err("string contains NUL");
        }
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        Ok(())
    }
    fn signature(&mut self, s: &str) -> Result<(), MarshalError> {
        if s.len() > 255 {
            return err("signature longer than 255");
        }
        self.u8(s.len() as u8);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    pub fn value(&mut self, v: &Value) -> Result<(), MarshalError> {
        self.value_depth(v, 0)
    }

    fn value_depth(&mut self, v: &Value, depth: usize) -> Result<(), MarshalError> {
        if depth > MAX_DEPTH {
            return err("value nested too deep");
        }
        match v {
            Value::Byte(x) => self.u8(*x),
            Value::Bool(x) => self.u32(*x as u32),
            Value::I16(x) => self.u16(*x as u16),
            Value::U16(x) => self.u16(*x),
            Value::I32(x) => self.u32(*x as u32),
            Value::U32(x) | Value::UnixFd(x) => self.u32(*x),
            Value::I64(x) => self.u64(*x as u64),
            Value::U64(x) => self.u64(*x),
            Value::F64(x) => self.u64(x.to_bits()),
            Value::Str(s) => self.string(s)?,
            Value::ObjectPath(s) => {
                if !valid_object_path(s) {
                    return err(format!("invalid object path {s:?}"));
                }
                self.string(s)?
            }
            Value::Signature(s) => {
                Type::parse_all(s)?;
                self.signature(s)?
            }
            Value::Variant(inner) => {
                let t = inner.type_of();
                self.signature(&t.signature())?;
                self.value_depth(inner, depth + 1)?;
            }
            Value::Array(elem, items) => {
                self.u32(0);
                let len_at = self.buf.len() - 4;
                // the data starts after padding to the element alignment, even when empty
                self.pad(elem.align());
                let start = self.buf.len();
                for it in items {
                    if it.type_of() != *elem {
                        return err(format!("array of {} holds a {}", elem.signature(), it.type_of().signature()));
                    }
                    self.value_depth(it, depth + 1)?;
                }
                let len = self.buf.len() - start;
                if len > MAX_ARRAY {
                    return err("array too long");
                }
                self.buf[len_at..len_at + 4].copy_from_slice(&(len as u32).to_le_bytes());
            }
            Value::ByteArray(b) => {
                if b.len() > MAX_ARRAY {
                    return err("array too long");
                }
                self.u32(b.len() as u32);
                self.buf.extend_from_slice(b);
            }
            Value::Struct(fields) => {
                self.pad(8);
                for f in fields {
                    self.value_depth(f, depth + 1)?;
                }
            }
            Value::DictEntry(k, val) => {
                self.pad(8);
                self.value_depth(k, depth + 1)?;
                self.value_depth(val, depth + 1)?;
            }
        }
        Ok(())
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

pub fn valid_object_path(s: &str) -> bool {
    if s == "/" {
        return true;
    }
    s.starts_with('/') && !s.ends_with('/') && s[1..].split('/').all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
}

// =============================================================================================
// Decoder
// =============================================================================================

pub struct Reader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    pub big: bool,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], pos: usize, big: bool) -> Reader<'a> {
        Reader { data, pos, big }
    }
    fn align(&mut self, a: usize) -> Result<(), MarshalError> {
        let p = self.pos.div_ceil(a) * a;
        if p > self.data.len() {
            return err("padding beyond the end");
        }
        // padding must be zero (the daemon rejects otherwise; we are lenient only on content)
        self.pos = p;
        Ok(())
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], MarshalError> {
        let end = self.pos.checked_add(n).ok_or_else(|| MarshalError("length overflow".into()))?;
        if end > self.data.len() {
            return err("data ends early");
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, MarshalError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, MarshalError> {
        self.align(2)?;
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(if self.big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
    }
    pub fn u32(&mut self) -> Result<u32, MarshalError> {
        self.align(4)?;
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(if self.big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }
    pub fn u64(&mut self) -> Result<u64, MarshalError> {
        self.align(8)?;
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(if self.big { u64::from_be_bytes(b) } else { u64::from_le_bytes(b) })
    }
    fn string(&mut self) -> Result<String, MarshalError> {
        let n = self.u32()? as usize;
        let b = self.take(n)?;
        if self.take(1)?[0] != 0 {
            return err("string not NUL terminated");
        }
        String::from_utf8(b.to_vec()).map_err(|_| MarshalError("string is not UTF-8".into()))
    }
    fn signature(&mut self) -> Result<String, MarshalError> {
        let n = self.u8()? as usize;
        let b = self.take(n)?;
        if self.take(1)?[0] != 0 {
            return err("signature not NUL terminated");
        }
        String::from_utf8(b.to_vec()).map_err(|_| MarshalError("signature is not UTF-8".into()))
    }

    pub fn value(&mut self, t: &Type) -> Result<Value, MarshalError> {
        self.value_depth(t, 0)
    }

    fn value_depth(&mut self, t: &Type, depth: usize) -> Result<Value, MarshalError> {
        if depth > MAX_DEPTH {
            return err("value nested too deep");
        }
        Ok(match t {
            Type::Byte => Value::Byte(self.u8()?),
            Type::Bool => match self.u32()? {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                _ => return err("boolean is neither 0 nor 1"),
            },
            Type::I16 => Value::I16(self.u16()? as i16),
            Type::U16 => Value::U16(self.u16()?),
            Type::I32 => Value::I32(self.u32()? as i32),
            Type::U32 => Value::U32(self.u32()?),
            Type::UnixFd => Value::UnixFd(self.u32()?),
            Type::I64 => Value::I64(self.u64()? as i64),
            Type::U64 => Value::U64(self.u64()?),
            Type::F64 => Value::F64(f64::from_bits(self.u64()?)),
            Type::Str => Value::Str(self.string()?),
            Type::ObjectPath => {
                let s = self.string()?;
                if !valid_object_path(&s) {
                    return err(format!("invalid object path {s:?}"));
                }
                Value::ObjectPath(s)
            }
            Type::Signature => {
                let s = self.signature()?;
                Type::parse_all(&s)?;
                Value::Signature(s)
            }
            Type::Variant => {
                let sig = self.signature()?;
                let mut ts = Type::parse_all(&sig)?;
                if ts.len() != 1 {
                    return err("variant signature must be one complete type");
                }
                let inner = self.value_depth(&ts.remove(0), depth + 1)?;
                Value::Variant(Box::new(inner))
            }
            Type::Array(elem) => {
                let n = self.u32()? as usize;
                if n > MAX_ARRAY {
                    return err("array too long");
                }
                if **elem == Type::Byte {
                    return Ok(Value::ByteArray(self.take(n)?.to_vec()));
                }
                self.align(elem.align())?;
                let end = self.pos.checked_add(n).ok_or_else(|| MarshalError("length overflow".into()))?;
                if end > self.data.len() {
                    return err("array runs past the end");
                }
                let mut items = vec![];
                while self.pos < end {
                    items.push(self.value_depth(elem, depth + 1)?);
                }
                if self.pos != end {
                    return err("array length does not match its elements");
                }
                Value::Array((**elem).clone(), items)
            }
            Type::Struct(fields) => {
                self.align(8)?;
                let mut vs = Vec::with_capacity(fields.len());
                for f in fields {
                    vs.push(self.value_depth(f, depth + 1)?);
                }
                Value::Struct(vs)
            }
            Type::DictEntry(k, v) => {
                self.align(8)?;
                let k = self.value_depth(k, depth + 1)?;
                let v = self.value_depth(v, depth + 1)?;
                Value::DictEntry(Box::new(k), Box::new(v))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(vs: &[Value]) -> Vec<u8> {
        let mut w = Writer::new();
        for v in vs {
            w.value(v).unwrap();
        }
        w.buf
    }

    fn dec(sig: &str, data: &[u8]) -> Vec<Value> {
        let ts = Type::parse_all(sig).unwrap();
        let mut r = Reader::new(data, 0, false);
        ts.iter().map(|t| r.value(t).unwrap()).collect()
    }

    #[test]
    fn signatures_parse_and_print() {
        for s in ["", "s", "susssasa{sv}i", "a(sss)", "a{sa{sv}}", "(ii(ss))", "aay", "vvv", "a{sv}"] {
            let ts = Type::parse_all(s).unwrap();
            let back: String = ts.iter().map(Type::signature).collect();
            assert_eq!(back, s);
        }
        for bad in ["a", "(", "()", "{sv}", "a{vs}", "a{s}", "a{sss}", "z", "(s", "ab{"] {
            assert!(Type::parse_all(bad).is_err(), "{bad}");
        }
    }

    // Hand-derived from the specification's alignment rules.
    #[test]
    fn golden_alignment() {
        // y then u: 1 byte, 3 pad, 4 bytes
        assert_eq!(enc(&[Value::Byte(1), Value::U32(0x01020304)]), vec![1, 0, 0, 0, 4, 3, 2, 1]);
        // "hi": u32 length 2, bytes, NUL
        assert_eq!(enc(&[Value::s("hi")]), vec![2, 0, 0, 0, b'h', b'i', 0]);
        // string then t: pad to 8
        assert_eq!(enc(&[Value::s("hi"), Value::U64(1)]), vec![2, 0, 0, 0, b'h', b'i', 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        // ai [1,2]: length 8 then 2 ints
        assert_eq!(enc(&[Value::Array(Type::I32, vec![Value::I32(1), Value::I32(2)])]), vec![8, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
        // empty a(ii): length 0, then padding to 8 (struct alignment) even when empty
        assert_eq!(
            enc(&[Value::Array(Type::Struct(vec![Type::I32, Type::I32]), vec![])]),
            vec![0, 0, 0, 0, 0, 0, 0, 0],
            "empty array of structs still pads to the element alignment"
        );
        // variant holding a byte: sig "y", NUL, data
        assert_eq!(enc(&[Value::variant(Value::Byte(7))]), vec![1, b'y', 0, 7]);
        // boolean is a u32
        assert_eq!(enc(&[Value::Bool(true)]), vec![1, 0, 0, 0]);
        // signature g: 1 length byte
        assert_eq!(enc(&[Value::Signature("as".into())]), vec![2, b'a', b's', 0]);
    }

    #[test]
    fn round_trips() {
        let vs = vec![
            Value::s("x"),
            Value::U32(7),
            Value::Struct(vec![Value::s("a"), Value::s("b"), Value::s("c")]),
            Value::Array(Type::Struct(vec![Type::Str, Type::Str, Type::Str]), vec![Value::Struct(vec![Value::s("1"), Value::s("2"), Value::s("3")])]),
            Value::dict_sv([("urgency", Value::Byte(1)), ("resident", Value::Bool(true)), ("image", Value::bytes(&[1, 2, 3])), ("name", Value::s("é€"))]),
            Value::F64(1.5),
            Value::I64(-5),
            Value::U16(9),
            Value::I16(-9),
            Value::ObjectPath("/a/b".into()),
            Value::variant(Value::variant(Value::U64(u64::MAX))),
            Value::strings(["a", "b"]),
            Value::Array(Type::Str, vec![]),
        ];
        let sig = signature_of(&vs);
        assert_eq!(dec(&sig, &enc(&vs)), vs);
    }

    #[test]
    fn decoding_big_endian() {
        // u32 0x01020304 big endian
        let ts = Type::parse_all("u").unwrap();
        let mut r = Reader::new(&[1, 2, 3, 4], 0, true);
        assert_eq!(r.value(&ts[0]).unwrap(), Value::U32(0x01020304));
    }

    #[test]
    fn rejects_malformed() {
        let u = Type::parse_all("s").unwrap();
        // string without NUL
        assert!(Reader::new(&[1, 0, 0, 0, b'a', b'b'], 0, false).value(&u[0]).is_err());
        // length beyond the data
        assert!(Reader::new(&[200, 0, 0, 0, b'a', 0], 0, false).value(&u[0]).is_err());
        // bad bool
        let b = Type::parse_all("b").unwrap();
        assert!(Reader::new(&[2, 0, 0, 0], 0, false).value(&b[0]).is_err());
        // an array whose length cuts an element in two
        let a = Type::parse_all("ai").unwrap();
        assert!(Reader::new(&[6, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0], 0, false).value(&a[0]).is_err());
        // NUL in a string we are asked to send
        assert!(Writer::new().value(&Value::s("a\0b")).is_err());
        // heterogeneous array
        assert!(Writer::new().value(&Value::Array(Type::I32, vec![Value::U32(1)])).is_err());
        // bad object path
        assert!(Writer::new().value(&Value::ObjectPath("nope".into())).is_err());
    }

    #[test]
    fn fuzz_decoder_never_panics() {
        // a tiny xorshift: random bytes against a few signatures must error or decode, never panic
        let mut x = 0x2545F4914F6CDD1Du64;
        let sigs = ["susssasa{sv}i", "a(sss)", "v", "a{sv}", "(yyyy)ayg"];
        for i in 0..4000 {
            let mut data = vec![0u8; 8 + (i % 120)];
            for b in &mut data {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            for s in sigs {
                let ts = Type::parse_all(s).unwrap();
                let mut r = Reader::new(&data, 0, i % 2 == 0);
                for t in &ts {
                    if r.value(t).is_err() {
                        break;
                    }
                }
            }
        }
    }
}
