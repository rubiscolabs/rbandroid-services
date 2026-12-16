//! Typed values (`Res_value` of ResourceTypes.h) and the pretty printing shared by the
//! AXML and resources.arsc code.

use std::fmt;

/// `Res_value::dataType` constants.
pub mod ty {
    pub const NULL: u8 = 0x00;
    pub const REFERENCE: u8 = 0x01;
    pub const ATTRIBUTE: u8 = 0x02;
    pub const STRING: u8 = 0x03;
    pub const FLOAT: u8 = 0x04;
    pub const DIMENSION: u8 = 0x05;
    pub const FRACTION: u8 = 0x06;
    pub const DYNAMIC_REFERENCE: u8 = 0x07;
    pub const DYNAMIC_ATTRIBUTE: u8 = 0x08;
    pub const INT_DEC: u8 = 0x10;
    pub const INT_HEX: u8 = 0x11;
    pub const INT_BOOLEAN: u8 = 0x12;
    pub const INT_COLOR_ARGB8: u8 = 0x1c;
    pub const INT_COLOR_RGB8: u8 = 0x1d;
    pub const INT_COLOR_ARGB4: u8 = 0x1e;
    pub const INT_COLOR_RGB4: u8 = 0x1f;
}

/// A raw `Res_value`: a type tag and 32 bits of data (string pool index for
/// `ty::STRING`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResValue {
    pub data_type: u8,
    pub data: u32,
}

/// A decoded value. Strings are materialised; references keep the raw resource id.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `TYPE_NULL`; data 0 is "undefined", 1 is "empty" (`@empty`).
    Null(u32),
    /// `@0xPPTTEEEE`
    Reference(u32),
    /// `?0xPPTTEEEE` (theme attribute)
    Attribute(u32),
    /// Reference whose package id must still be mapped through the shared-library table.
    DynamicReference(u32),
    DynamicAttribute(u32),
    String(String),
    Float(f32),
    /// Complex dimension (`TYPE_DIMENSION`), raw encoded data.
    Dimension(u32),
    /// Complex fraction (`TYPE_FRACTION`), raw encoded data.
    Fraction(u32),
    /// `TYPE_INT_DEC`
    Int(i32),
    /// `TYPE_INT_HEX`
    Hex(u32),
    Bool(bool),
    /// Color with its exact data type (one of the four `INT_COLOR_*`).
    Color(u8, u32),
    /// Any other type tag.
    Unknown(u8, u32),
}

impl Value {
    /// Decode from the raw form; `string` supplies the string for `ty::STRING`.
    pub fn from_raw(rv: ResValue, string: impl FnOnce(u32) -> Option<String>) -> Value {
        let d = rv.data;
        match rv.data_type {
            ty::NULL => Value::Null(d),
            ty::REFERENCE => Value::Reference(d),
            ty::ATTRIBUTE => Value::Attribute(d),
            ty::STRING => match string(d) {
                Some(s) => Value::String(s),
                None => Value::Null(0),
            },
            ty::FLOAT => Value::Float(f32::from_bits(d)),
            ty::DIMENSION => Value::Dimension(d),
            ty::FRACTION => Value::Fraction(d),
            ty::DYNAMIC_REFERENCE => Value::DynamicReference(d),
            ty::DYNAMIC_ATTRIBUTE => Value::DynamicAttribute(d),
            ty::INT_DEC => Value::Int(d as i32),
            ty::INT_HEX => Value::Hex(d),
            ty::INT_BOOLEAN => Value::Bool(d != 0),
            t @ (ty::INT_COLOR_ARGB8
            | ty::INT_COLOR_RGB8
            | ty::INT_COLOR_ARGB4
            | ty::INT_COLOR_RGB4) => Value::Color(t, d),
            t => Value::Unknown(t, d),
        }
    }

    pub fn data_type(&self) -> u8 {
        match self {
            Value::Null(_) => ty::NULL,
            Value::Reference(_) => ty::REFERENCE,
            Value::Attribute(_) => ty::ATTRIBUTE,
            Value::DynamicReference(_) => ty::DYNAMIC_REFERENCE,
            Value::DynamicAttribute(_) => ty::DYNAMIC_ATTRIBUTE,
            Value::String(_) => ty::STRING,
            Value::Float(_) => ty::FLOAT,
            Value::Dimension(_) => ty::DIMENSION,
            Value::Fraction(_) => ty::FRACTION,
            Value::Int(_) => ty::INT_DEC,
            Value::Hex(_) => ty::INT_HEX,
            Value::Bool(_) => ty::INT_BOOLEAN,
            Value::Color(t, _) => *t,
            Value::Unknown(t, _) => *t,
        }
    }

    /// The 32 bit data word (string index for strings is not retained: 0).
    pub fn data(&self) -> u32 {
        match self {
            Value::Null(d)
            | Value::Reference(d)
            | Value::Attribute(d)
            | Value::DynamicReference(d)
            | Value::DynamicAttribute(d)
            | Value::Dimension(d)
            | Value::Fraction(d)
            | Value::Hex(d)
            | Value::Color(_, d)
            | Value::Unknown(_, d) => *d,
            Value::Int(i) => *i as u32,
            Value::Bool(b) => {
                if *b {
                    0xffff_ffff
                } else {
                    0
                }
            }
            Value::Float(f) => f.to_bits(),
            Value::String(_) => 0,
        }
    }

    /// The resource id if this value is a reference (plain or dynamic).
    pub fn as_reference(&self) -> Option<u32> {
        match self {
            Value::Reference(r) | Value::DynamicReference(r) => Some(*r),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    /// Integer view (int, hex, bool, color, enum/flag attributes).
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Hex(h) => Some(*h as i32),
            Value::Bool(b) => Some(*b as i32),
            Value::Color(_, c) => Some(*c as i32),
            _ => None,
        }
    }
    pub fn as_u32(&self) -> Option<u32> {
        self.as_i32().map(|i| i as u32)
    }
    /// Boolean view, with Android's lenient rules (`TypedArray.getBoolean`): any
    /// non-zero int is true; the strings "true"/"false" are accepted too.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Int(_) | Value::Hex(_) => self.as_i32().map(|i| i != 0),
            Value::String(s) => match s.as_str() {
                "true" | "TRUE" | "True" => Some(true),
                "false" | "FALSE" | "False" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
    pub fn is_reference(&self) -> bool {
        matches!(self, Value::Reference(_) | Value::DynamicReference(_))
    }

    /// Floating point value of a `Dimension`/`Fraction` (`complexToFloat`).
    pub fn complex_value(&self) -> Option<f32> {
        match self {
            Value::Dimension(d) | Value::Fraction(d) => Some(complex_to_float(*d)),
            _ => None,
        }
    }
}

/// `Res_value::complexToFloat`.
pub fn complex_to_float(complex: u32) -> f32 {
    const MANTISSA_MULT: f32 = 1.0 / (1 << 8) as f32;
    let radix = [
        1.0 * MANTISSA_MULT,
        1.0 / (1 << 7) as f32 * MANTISSA_MULT,
        1.0 / (1 << 15) as f32 * MANTISSA_MULT,
        1.0 / (1 << 23) as f32 * MANTISSA_MULT,
    ];
    ((complex & 0xffff_ff00) as i32) as f32 * radix[((complex >> 4) & 3) as usize]
}

/// C `%g` formatting (6 significant digits), with the `%e` form for zero like aapt2.
fn fmt_g(f: f32) -> String {
    let x = f as f64;
    if x == 0.0 {
        return "0.000000e+00".to_string();
    }
    if !x.is_finite() {
        return format!("{x}");
    }
    let exp = x.abs().log10().floor() as i32;
    let (mant, exp) = {
        // round to 6 significant digits, which may carry into the next decade
        let s = format!("{:.5e}", x);
        let (m, e) = s.split_once('e').unwrap();
        (m.to_string(), e.parse::<i32>().unwrap_or(exp))
    };
    if !(-4..6).contains(&exp) {
        let m = mant.trim_end_matches('0').trim_end_matches('.').to_string();
        return format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    let s = format!("{:.*}", decimals, x);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

impl fmt::Display for Value {
    /// Human readable form similar to `aapt dump xmltree`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null(1) => f.write_str("@empty"),
            Value::Null(_) => f.write_str("@null"),
            Value::Reference(r) => {
                if *r == 0 {
                    f.write_str("@null")
                } else {
                    write!(f, "@0x{r:08x}")
                }
            }
            Value::DynamicReference(r) => write!(f, "@0x{r:08x}"),
            Value::Attribute(r) => write!(f, "?0x{r:08x}"),
            Value::DynamicAttribute(r) => write!(f, "?0x{r:08x}"),
            Value::String(s) => write!(f, "{s}"),
            Value::Float(x) => f.write_str(&fmt_g(*x)),
            Value::Dimension(d) => {
                let unit = match d & 0xf {
                    0 => "px",
                    1 => "dp",
                    2 => "sp",
                    3 => "pt",
                    4 => "in",
                    5 => "mm",
                    _ => "?",
                };
                write!(f, "{:.6}{unit}", complex_to_float(*d))
            }
            Value::Fraction(d) => {
                let unit = if d & 0xf == 1 { "%p" } else { "%" };
                write!(f, "{:.6}{unit}", complex_to_float(*d))
            }
            Value::Int(i) => write!(f, "{i}"),
            Value::Hex(h) => write!(f, "0x{h:08x}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Color(_, c) => write!(f, "#{c:08x}"),
            Value::Unknown(t, d) => write!(f, "(type 0x{t:x})0x{d:x}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension() {
        // 16dip: mantissa 16 radix 23p0 (0): data = 16<<8 | unit 1
        assert_eq!(Value::Dimension((16 << 8) | 1).to_string(), "16.000000dp");
        assert_eq!(
            Value::Dimension((0x80 << 8) | 0x10 | 2).to_string(),
            "1.000000sp"
        );
    }

    #[test]
    fn floats_like_printf_g() {
        assert_eq!(Value::Float(1.0).to_string(), "1");
        assert_eq!(Value::Float(0.6).to_string(), "0.6");
        assert_eq!(Value::Float(24.0).to_string(), "24");
        assert_eq!(Value::Float(0.0).to_string(), "0.000000e+00");
        assert_eq!(Value::Float(1234567.0).to_string(), "1.23457e+06");
        assert_eq!(Value::Float(0.00001).to_string(), "1e-05");
        assert_eq!(Value::Float(-2.5).to_string(), "-2.5");
        assert_eq!(Value::Float(100.0).to_string(), "100");
    }

    #[test]
    fn bools() {
        assert_eq!(Value::Hex(0xffff_ffff).as_bool(), Some(true));
        assert_eq!(Value::String("false".into()).as_bool(), Some(false));
        assert_eq!(Value::Reference(1).as_bool(), None);
    }
}
