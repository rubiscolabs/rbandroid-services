//! Identifier mangling for the generated Rust.

const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if", "impl",
    "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
    "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "async", "await", "dyn",
    "abstract", "become", "box", "do", "final", "macro", "override", "priv", "typeof", "unsized", "virtual",
    "yield", "try", "gen", "union", "_",
];

pub fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

/// `getUIDForPackage` -> `get_uid_for_package`, `IServiceManager` -> `i_service_manager`.
pub fn snake(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &ch) in c.iter().enumerate() {
        if ch == '.' || ch == '-' {
            out.push('_');
            continue;
        }
        if ch.is_uppercase() {
            if i > 0 {
                let prev = c[i - 1];
                let next = c.get(i + 1).copied();
                let boundary = prev.is_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_uppercase() && next.is_some_and(|n| n.is_lowercase()));
                if boundary && !out.ends_with('_') {
                    out.push('_');
                }
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// A value-level identifier (function, argument, field, module): snake case, keywords get a trailing `_`.
pub fn ident(s: &str) -> String {
    let mut n = snake(s);
    if n.is_empty() || n.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        n.insert(0, '_');
    }
    if is_keyword(&n) {
        n.push('_');
    }
    n
}

/// `SHOUTY_SNAKE` for transaction constants.
pub fn shouty(s: &str) -> String {
    let mut n = snake(s).to_uppercase();
    if n.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        n.insert(0, '_');
    }
    n
}

/// A type-level identifier taken from the AIDL name as is (made valid).
pub fn type_ident(s: &str) -> String {
    let mut n: String = s.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if n.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        n.insert(0, '_');
    }
    if is_keyword(&n) {
        n.push('_');
    }
    n
}

/// `IServiceManager` -> `ServiceManager` (the prefix for `...Stub` / `...Proxy`).
pub fn base_name(iface: &str) -> String {
    let b = iface.as_bytes();
    if b.len() > 1 && b[0] == b'I' && (b[1] as char).is_ascii_uppercase() {
        iface[1..].to_string()
    } else {
        iface.to_string()
    }
}

/// `intValue` -> `IntValue` (union variants).
pub fn variant(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => {
            let mut n: String = f.to_uppercase().collect();
            n.push_str(c.as_str());
            type_ident(&n)
        }
        None => "_".into(),
    }
}

pub fn rust_str_lit(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\0' => o.push_str("\\0"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => o.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_cases() {
        assert_eq!(snake("getUIDForPackage"), "get_uid_for_package");
        assert_eq!(snake("IServiceManager"), "i_service_manager");
        assert_eq!(snake("getService2"), "get_service2");
        assert_eq!(snake("onTaskMovedToFront"), "on_task_moved_to_front");
        assert_eq!(snake("already_snake"), "already_snake");
        assert_eq!(snake("M.Info"), "m_info");
        assert_eq!(snake("A2DP"), "a2_dp");
    }

    #[test]
    fn identifiers_avoid_keywords() {
        assert_eq!(ident("type"), "type_");
        assert_eq!(ident("ref"), "ref_");
        assert_eq!(ident("match"), "match_");
        assert_eq!(ident("2fa"), "_2fa");
        assert_eq!(shouty("getService2"), "GET_SERVICE2");
        assert_eq!(base_name("IFoo"), "Foo");
        assert_eq!(base_name("Info"), "Info");
        assert_eq!(base_name("IBinderX"), "BinderX");
        assert_eq!(variant("intValue"), "IntValue");
        assert_eq!(rust_str_lit("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
