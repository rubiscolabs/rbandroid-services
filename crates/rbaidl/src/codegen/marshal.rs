//! The marshalling code, one function per Java-backend rule (`aidl_to_java.cpp`: `WriteToParcelFor`,
//! `CreateFromParcelFor`, `ReadFromParcelFor`).

use crate::config::NullPolicy;

use super::shape::*;
use super::Cx;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// A method argument or result: nulls follow the configured policy.
    Arg,
    /// A field of a parcelable: a null is always read as the default (Java leaves unset fields null and writes them so).
    Field,
}

const UNEXPECTED_NULL: &str = "::rbbinder::status::UNEXPECTED_NULL";

impl<'a> Cx<'a> {
    pub fn rt(&self) -> &str {
        &self.cfg.rt_path
    }

    fn prim_suffix(p: Prim) -> (&'static str, &'static str) {
        match p {
            Prim::Byte => ("write_i8", "read_i8"),
            Prim::Int => ("write_i32", "read_i32"),
            Prim::Long => ("write_i64", "read_i64"),
        }
    }

    /// A statement writing one value. `v` is the borrowed form of the value: by value for Copy types,
    /// else a reference, or an `Option` of one when `nullable`.
    pub fn elem_write_stmt(&self, e: &Elem, p: &str, v: &str, nullable: bool) -> String {
        let rt = self.rt();
        let w = if nullable { v.to_string() } else { format!("::std::option::Option::Some({v})") };
        match e {
            Elem::Bool => format!("{p}.write_bool({v});"),
            Elem::Byte => format!("{p}.write_i8({v});"),
            Elem::Char => format!("{p}.write_i32({v} as i32);"),
            Elem::Int => format!("{p}.write_i32({v});"),
            Elem::Long => format!("{p}.write_i64({v});"),
            Elem::Float => format!("{p}.write_f32({v});"),
            Elem::Double => format!("{p}.write_f64({v});"),
            Elem::Enum { prim, .. } => {
                let v = if v.starts_with('*') { format!("({v})") } else { v.to_string() };
                format!("{p}.{}({v}.0);", Self::prim_suffix(*prim).0)
            }
            Elem::Str => format!("{rt}::write_string({p}, {w})?;"),
            // UNVERIFIED: styled (Spanned) text is never written, only plain text; reading styled text fails.
            Elem::CharSeq => format!("{rt}::write_char_sequence({p}, {w})?;"),
            Elem::Binder => format!("{p}.write_strong_binder({w});"),
            Elem::RawFd => format!("{rt}::write_raw_fd({p}, {w})?;"),
            Elem::Pfd => format!("{rt}::write_pfd({p}, {w})?;"),
            Elem::Parcel { .. } => format!("::rbbinder::parcelable::write_typed_object({p}, {w});"),
        }
    }

    /// The borrowed form of the closure parameter `e: &Owned` of an element.
    fn closure_value(e: &Elem) -> &'static str {
        match e {
            e if e.is_copy() => "*e",
            Elem::Str | Elem::CharSeq => "e.as_str()",
            _ => "e",
        }
    }

    /// A statement writing a value of shape `s`; `v` is its borrowed form (the type of `borrowed_type`).
    pub fn write_stmt(&self, s: &Shape, p: &str, v: &str) -> String {
        let rt = self.rt();
        if s.wrap == Wrap::Scalar {
            return self.elem_write_stmt(&s.elem, p, v, s.nullable);
        }
        let w = if s.nullable { v.to_string() } else { format!("::std::option::Option::Some({v})") };
        let inner = format!("{} ::std::result::Result::Ok(())", self.elem_write_stmt(&s.elem, "p", Self::closure_value(&s.elem), false));
        match (s.wrap, &s.elem) {
            (Wrap::Array, Elem::Byte) => format!("{p}.write_byte_array({w});"),
            (Wrap::Array, Elem::Int) => format!("{p}.write_i32_array({w});"),
            (Wrap::Array, Elem::Long) => format!("{p}.write_i64_array({w});"),
            // an array of a byte-backed enum is a `byte[]` (the Java backend maps enums to their backing type)
            (Wrap::Array, Elem::Enum { prim: Prim::Byte, .. }) => {
                format!("{rt}::write_byte_array_with({p}, {w}, |e| e.0 as u8)?;")
            }
            (Wrap::Map, _) => format!("{rt}::write_map({p}, {w}, |p, e| {{ {inner} }})?;"),
            _ => format!("{rt}::write_list_with({p}, {w}, |p, e| {{ {inner} }})?;"),
        }
    }

    /// An expression reading one element that must not be null (inside lists, maps).
    pub fn elem_read_nonnull(&self, e: &Elem, p: &str) -> String {
        let rt = self.rt();
        match e {
            Elem::Bool => format!("{p}.read_bool()?"),
            Elem::Byte => format!("{p}.read_i32()? as u8"),
            Elem::Char => format!("{p}.read_i32()? as u16"),
            Elem::Int => format!("{p}.read_i32()?"),
            Elem::Long => format!("{p}.read_i64()?"),
            Elem::Float => format!("{p}.read_f32()?"),
            Elem::Double => format!("{p}.read_f64()?"),
            Elem::Enum { rust, prim, .. } => format!("{rust}({p}.{}()?)", Self::prim_suffix(*prim).1),
            Elem::Str => format!("{p}.read_string16()?.unwrap_or_default()"),
            Elem::CharSeq => format!("{rt}::read_char_sequence({p})?.unwrap_or_default()"),
            Elem::Binder => format!("{p}.read_strong_binder()?.ok_or({UNEXPECTED_NULL})?"),
            Elem::RawFd => format!("{rt}::read_raw_fd({p})?"),
            Elem::Pfd => format!("{rt}::read_pfd({p})?.ok_or({UNEXPECTED_NULL})?"),
            Elem::Parcel { rust, .. } => {
                format!("::rbbinder::parcelable::read_typed_object::<{rust}>({p})?.ok_or({UNEXPECTED_NULL})?")
            }
        }
    }

    /// `(expression, is an Option)` reading one value as a scalar.
    fn scalar_read(&self, e: &Elem, p: &str) -> (String, bool) {
        let rt = self.rt();
        match e {
            Elem::Str => (format!("{p}.read_string16()?"), true),
            Elem::CharSeq => (format!("{rt}::read_char_sequence({p})?"), true),
            Elem::Binder => (format!("{p}.read_strong_binder()?"), true),
            Elem::Pfd => (format!("{rt}::read_pfd({p})?"), true),
            Elem::Parcel { rust, .. } => (format!("::rbbinder::parcelable::read_typed_object::<{rust}>({p})?"), true),
            Elem::Byte => (format!("{p}.read_i8()?"), false),
            other => (self.elem_read_nonnull(other, p), false),
        }
    }

    /// An expression reading a value of shape `s`, of type `owned_type(s)`. In an `Arg` context a
    /// non-nullable null is read as empty (lenient policy, strings and collections only) or fails with
    /// `ArgErr::Null(label)`; the expression uses `?` and must sit in a function or closure whose error converts from
    /// `StatusT` and `ArgErr`.
    pub fn read_expr(&self, s: &Shape, p: &str, mode: ReadMode, label: &str) -> String {
        let rt = self.rt();
        let (core, optional) = match s.wrap {
            Wrap::Scalar => self.scalar_read(&s.elem, p),
            Wrap::Array | Wrap::List | Wrap::Map => {
                let c = match (s.wrap, &s.elem) {
                    (Wrap::Array, Elem::Byte) => format!("{p}.read_byte_array()?"),
                    (Wrap::Array, Elem::Int) => format!("{p}.read_i32_array()?"),
                    (Wrap::Array, Elem::Long) => format!("{p}.read_i64_array()?"),
                    (Wrap::Array, Elem::Enum { rust, prim: Prim::Byte, .. }) => {
                        format!("{rt}::read_byte_array_with({p}, |b| {rust}(b as i8))?")
                    }
                    (Wrap::Map, _) => format!(
                        "{rt}::read_map({p}, |p| ::std::result::Result::Ok({}))?",
                        self.elem_read_nonnull(&s.elem, "p")
                    ),
                    _ => format!(
                        "{rt}::read_list_with({p}, |p| ::std::result::Result::Ok({}))?",
                        self.elem_read_nonnull(&s.elem, "p")
                    ),
                };
                (c, true)
            }
        };
        if !optional || s.nullable {
            return core;
        }
        let lenient_type = s.wrap != Wrap::Scalar || matches!(s.elem, Elem::Str | Elem::CharSeq);
        let lenient = match mode {
            ReadMode::Field => true,
            ReadMode::Arg => lenient_type && self.cfg.null_policy == NullPolicy::Lenient,
        };
        if lenient {
            format!("{core}.unwrap_or_default()")
        } else {
            format!("{rt}::nn({core}, {})?", super::names::rust_str_lit(label))
        }
    }
}
