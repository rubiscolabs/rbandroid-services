//! Name/value legality and the typed-property check of init.
//!
//! `IsLegalPropertyName` / `IsLegalPropertyValue` are from `system/core/init/util.cpp`,
//! `CheckType` from `system/core/init/property_type.cpp`.

use crate::area::PROP_VALUE_MAX;

/// `IsLegalPropertyName`: alphanumerics plus `. - @ : _`, no leading/trailing/double dots.
pub fn is_legal_name(name: &str) -> bool {
    let b = name.as_bytes();
    if b.is_empty() || b[0] == b'.' || b[b.len() - 1] == b'.' {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if c == b'.' {
            if b[i - 1] == b'.' {
                return false;
            }
            continue;
        }
        if matches!(c, b'_' | b'-' | b'@' | b':') || c.is_ascii_alphanumeric() {
            continue;
        }
        return false;
    }
    true
}

/// `IsLegalPropertyValue`: shorter than `PROP_VALUE_MAX` unless `ro.*` (UTF-8 is guaranteed by
/// `&str`; the socket path validates raw bytes before getting here).
pub fn legal_value(name: &str, value: &str) -> Result<(), &'static str> {
    if value.len() >= PROP_VALUE_MAX && !name.starts_with("ro.") {
        return Err("Property value too long");
    }
    Ok(())
}

/// android-base `ParseInt` (as init uses it): optional sign, decimal or `0x` hex, whole string.
fn parse_i64(s: &str) -> Option<i64> {
    if s.is_empty() || s.as_bytes()[0].is_ascii_whitespace() {
        return None;
    }
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (digits, radix) = match rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        Some(h) => (h, 16),
        None => (rest, 10),
    };
    if digits.is_empty() || !digits.bytes().all(|c| (c as char).is_digit(radix)) {
        return None;
    }
    let v = i128::from_str_radix(digits, radix).ok()?;
    let v = if neg { -v } else { v };
    i64::try_from(v).ok()
}

fn parse_u64(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('-') || s.as_bytes()[0].is_ascii_whitespace() {
        return None;
    }
    let rest = s.strip_prefix('+').unwrap_or(s);
    let (digits, radix) = match rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        Some(h) => (h, 16),
        None => (rest, 10),
    };
    if digits.is_empty() || !digits.bytes().all(|c| (c as char).is_digit(radix)) {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// `CheckType`: does `value` match the property type string from the contexts file? An empty
/// value always passes (it clears the property). An absent type fails like in init.
pub fn check_type(type_string: Option<&str>, value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    let Some(ts) = type_string else { return false };
    let parts: Vec<&str> = ts.split(' ').collect();
    match parts[0] {
        "string" => true,
        "bool" => matches!(value, "true" | "false" | "1" | "0"),
        "int" => parse_i64(value).is_some(),
        "uint" => parse_u64(value).is_some(),
        "double" => !value.starts_with(|c: char| c.is_ascii_whitespace()) && value.parse::<f64>().is_ok(),
        "size" => {
            let digits = value.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && digits + 1 == value.len() && matches!(value.as_bytes()[digits], b'g' | b'k' | b'm')
        }
        "enum" => parts[1..].contains(&value),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "ro.build.id", "persist.sys.a-b_c@d:e", "A.B"] {
            assert!(is_legal_name(ok), "{ok}");
        }
        for bad in ["", ".a", "a.", "a..b", "a b", "a/b", "é", "a=b"] {
            assert!(!is_legal_name(bad), "{bad}");
        }
    }

    #[test]
    fn typed_values() {
        assert!(check_type(Some("bool"), "true") && check_type(Some("bool"), "0"));
        assert!(!check_type(Some("bool"), "yes"));
        assert!(check_type(Some("int"), "-5") && check_type(Some("int"), "0x1f"));
        assert!(!check_type(Some("int"), "5x") && !check_type(Some("int"), " 5"));
        assert!(check_type(Some("uint"), "5") && !check_type(Some("uint"), "-5"));
        assert!(check_type(Some("double"), "1.5") && !check_type(Some("double"), "abc"));
        assert!(check_type(Some("size"), "10m") && !check_type(Some("size"), "10") && !check_type(Some("size"), "10mb"));
        assert!(check_type(Some("enum a b c"), "b") && !check_type(Some("enum a b c"), "d"));
        assert!(check_type(Some("int"), ""), "empty clears");
        assert!(!check_type(None, "x"));
        assert!(check_type(Some("string"), "anything at all"));
    }

    #[test]
    fn values() {
        assert!(legal_value("a.b", &"x".repeat(91)).is_ok());
        assert!(legal_value("a.b", &"x".repeat(92)).is_err());
        assert!(legal_value("ro.a", &"x".repeat(5000)).is_ok());
    }
}
