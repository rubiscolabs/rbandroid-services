//! `android.os.PatternMatcher` (frameworks/base/core/java/android/os/PatternMatcher.java).
//!
//! Wire (`writeToParcel` :`writeString(pattern)`, `writeInt(type)`, `writeIntArray(parsedPattern)`;
//! `PatternMatcher(Parcel)` reads them back with `readString`, `readInt`, `createIntArray`):
//!
//! ```text
//!   String16 pattern (nullable), int32 type, int32[] parsed (N, -1 = null; only ADVANCED_GLOB has one)
//! ```
//!
//! Matching is a literal port of `matchPattern` / `matchGlobPattern` / `parseAndVerifyAdvancedPattern` /
//! `matchAdvancedPattern`, working on UTF-16 units like Java's `charAt`.

use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;
use crate::value::NamedParcelable;

pub const PATTERN_LITERAL: i32 = 0;
pub const PATTERN_PREFIX: i32 = 1;
pub const PATTERN_SIMPLE_GLOB: i32 = 2;
pub const PATTERN_ADVANCED_GLOB: i32 = 3;
pub const PATTERN_SUFFIX: i32 = 4;

const TOKEN_TYPE_LITERAL: i32 = 0;
const TOKEN_TYPE_ANY: i32 = 1;
const TOKEN_TYPE_SET: i32 = 2;
const TOKEN_TYPE_INVERSE_SET: i32 = 3;

const PARSED_TOKEN_CHAR_SET_START: i32 = -1;
const PARSED_TOKEN_CHAR_SET_INVERSE_START: i32 = -2;
const PARSED_TOKEN_CHAR_SET_STOP: i32 = -3;
const PARSED_TOKEN_CHAR_ANY: i32 = -4;
const PARSED_MODIFIER_RANGE_START: i32 = -5;
const PARSED_MODIFIER_RANGE_STOP: i32 = -6;
const PARSED_MODIFIER_ZERO_OR_MORE: i32 = -7;
const PARSED_MODIFIER_ONE_OR_MORE: i32 = -8;

const MAX_PATTERN_STORAGE: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternMatcher {
    pattern: Option<String>,
    ptype: i32,
    parsed: Option<Vec<i32>>,
}

impl PatternMatcher {
    /// `new PatternMatcher(pattern, type)`: an advanced glob is parsed and verified (an
    /// `IllegalArgumentException` in Java is an `Err` here).
    pub fn new(pattern: &str, ptype: i32) -> Result<Self, AbiError> {
        let parsed = if ptype == PATTERN_ADVANCED_GLOB {
            Some(parse_and_verify_advanced_pattern(pattern).map_err(AbiError::bad)?)
        } else {
            None
        };
        Ok(PatternMatcher { pattern: Some(pattern.to_string()), ptype, parsed })
    }

    pub fn path(&self) -> Option<&str> {
        self.pattern.as_deref()
    }
    pub fn pattern_type(&self) -> i32 {
        self.ptype
    }
    pub fn parsed_pattern(&self) -> Option<&[i32]> {
        self.parsed.as_deref()
    }

    /// `PatternMatcher.match(String)` (a null string never matches).
    pub fn matches(&self, s: Option<&str>) -> bool {
        let Some(m) = s else { return false };
        let Some(pattern) = self.pattern.as_deref() else { return false };
        match self.ptype {
            PATTERN_LITERAL => pattern == m,
            PATTERN_PREFIX => m.starts_with(pattern),
            PATTERN_SIMPLE_GLOB => {
                let (p, m): (Vec<u16>, Vec<u16>) = (pattern.encode_utf16().collect(), m.encode_utf16().collect());
                match_glob_pattern(&p, &m)
            }
            PATTERN_ADVANCED_GLOB => {
                let Some(parsed) = &self.parsed else { return false };
                let m: Vec<u16> = m.encode_utf16().collect();
                match_advanced_pattern(parsed, &m)
            }
            PATTERN_SUFFIX => m.ends_with(pattern),
            _ => false,
        }
    }

    /// `PatternMatcher.check()`: for an advanced glob, the parsed form is the one of the pattern.
    pub fn check(&self) -> bool {
        if self.ptype == PATTERN_ADVANCED_GLOB {
            return match (self.pattern.as_deref(), &self.parsed) {
                (Some(p), Some(parsed)) => parse_and_verify_advanced_pattern(p).map_or(false, |x| &x == parsed),
                _ => false,
            };
        }
        true
    }
}

impl Parcelable for PatternMatcher {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.pattern.as_deref());
        p.write_i32(self.ptype);
        p.write_i32_array(self.parsed.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let pattern = p.read_string16()?;
        let ptype = p.read_i32()?;
        let parsed = p.read_i32_array()?;
        Ok(PatternMatcher { pattern, ptype, parsed })
    }
}

impl NamedParcelable for PatternMatcher {
    const CLASS_NAME: &'static str = "android.os.PatternMatcher";
}

/// `PatternMatcher.matchGlobPattern` (PatternMatcher.java: `.` any char, `x*` zero or more of x, `.*`, `\` escape).
fn match_glob_pattern(pattern: &[u16], m: &[u16]) -> bool {
    let (np, nm) = (pattern.len(), m.len());
    if np == 0 {
        return nm == 0;
    }
    let at = |i: usize| -> u16 { pattern.get(i).copied().unwrap_or(0) };
    let (dot, star, bslash) = (b'.' as u16, b'*' as u16, b'\\' as u16);
    let (mut ip, mut im) = (0usize, 0usize);
    let mut next = pattern[0];
    while ip < np && im < nm {
        let mut c = next;
        ip += 1;
        next = at(ip);
        let escaped = c == bslash;
        if escaped {
            c = next;
            ip += 1;
            next = at(ip);
        }
        if next == star {
            if !escaped && c == dot {
                if ip + 1 >= np {
                    // at the end with a pattern match, so all is good without checking!
                    return true;
                }
                ip += 1;
                next = pattern[ip];
                // Consume everything until the next character in the pattern is found.
                if next == bslash {
                    ip += 1;
                    next = at(ip);
                }
                loop {
                    if m[im] == next {
                        break;
                    }
                    im += 1;
                    if im >= nm {
                        break;
                    }
                }
                if im == nm {
                    // the next character in the pattern didn't exist in the match
                    return false;
                }
                ip += 1;
                next = at(ip);
                im += 1;
            } else {
                // Consume only characters matching the one before '*'.
                loop {
                    if m[im] != c {
                        break;
                    }
                    im += 1;
                    if im >= nm {
                        break;
                    }
                }
                ip += 1;
                next = at(ip);
            }
        } else {
            if c != dot && m[im] != c {
                return false;
            }
            im += 1;
        }
    }
    if ip >= np && im >= nm {
        return true;
    }
    // finished the match string but still a '.*' at the end of the pattern
    np >= 2 && ip == np - 2 && pattern[ip] == dot && pattern[ip + 1] == star
}

fn is_parsed_modifier(c: i32) -> bool {
    matches!(
        c,
        PARSED_MODIFIER_ONE_OR_MORE | PARSED_MODIFIER_ZERO_OR_MORE | PARSED_MODIFIER_RANGE_STOP | PARSED_MODIFIER_RANGE_START
    )
}

/// `PatternMatcher.parseAndVerifyAdvancedPattern`; errors are the messages of its `IllegalArgumentException`s.
pub fn parse_and_verify_advanced_pattern(pattern: &str) -> Result<Vec<i32>, String> {
    let pat: Vec<u16> = pattern.encode_utf16().collect();
    let lp = pat.len();
    let mut out: Vec<i32> = Vec::new();
    let (mut in_set, mut in_range, mut in_char_class) = (false, false, false);
    let mut ip = 0usize;
    let ch = |i: usize| -> Result<u16, String> {
        pat.get(i).copied().ok_or_else(|| "String index out of range".to_string())
    };
    while ip < lp {
        if out.len() > MAX_PATTERN_STORAGE - 3 {
            return Err("Pattern is too large!".into());
        }
        let mut c = pat[ip];
        let mut add = false;
        match c as u8 as char {
            _ if c > 0xff => add = true,
            '[' => {
                if in_set {
                    add = true; // treat as literal or char class in set
                } else {
                    if ch(ip + 1)? == b'^' as u16 {
                        out.push(PARSED_TOKEN_CHAR_SET_INVERSE_START);
                        ip += 1; // skip over the '^'
                    } else {
                        out.push(PARSED_TOKEN_CHAR_SET_START);
                    }
                    ip += 1;
                    in_set = true;
                    continue;
                }
            }
            ']' => {
                if !in_set {
                    add = true; // treat as literal outside of set
                } else {
                    let last = *out.last().ok_or("empty")?;
                    if last == PARSED_TOKEN_CHAR_SET_START || last == PARSED_TOKEN_CHAR_SET_INVERSE_START {
                        return Err("You must define characters in a set.".into());
                    }
                    out.push(PARSED_TOKEN_CHAR_SET_STOP);
                    in_set = false;
                    in_char_class = false;
                }
            }
            '{' => {
                if !in_set {
                    if out.last().map_or(true, |l| is_parsed_modifier(*l)) {
                        return Err("Modifier must follow a token.".into());
                    }
                    out.push(PARSED_MODIFIER_RANGE_START);
                    ip += 1;
                    in_range = true;
                }
            }
            '}' => {
                if in_range {
                    out.push(PARSED_MODIFIER_RANGE_STOP);
                    in_range = false;
                }
            }
            '*' => {
                if !in_set {
                    if out.last().map_or(true, |l| is_parsed_modifier(*l)) {
                        return Err("Modifier must follow a token.".into());
                    }
                    out.push(PARSED_MODIFIER_ZERO_OR_MORE);
                }
            }
            '+' => {
                if !in_set {
                    if out.last().map_or(true, |l| is_parsed_modifier(*l)) {
                        return Err("Modifier must follow a token.".into());
                    }
                    out.push(PARSED_MODIFIER_ONE_OR_MORE);
                }
            }
            '.' => {
                if !in_set {
                    out.push(PARSED_TOKEN_CHAR_ANY);
                }
            }
            '\\' => {
                if ip + 1 >= lp {
                    return Err("Escape found at end of pattern!".into());
                }
                ip += 1;
                c = pat[ip];
                add = true;
            }
            _ => add = true,
        }
        if in_set {
            if in_char_class {
                out.push(c as i32);
                in_char_class = false;
            } else if ip + 2 < lp && pat[ip + 1] == b'-' as u16 && pat[ip + 2] != b']' as u16 {
                // look forward for a character class: first token is the lower end of the range
                in_char_class = true;
                out.push(c as i32);
                ip += 1; // advance past dash
            } else {
                out.push(c as i32); // literal: first and second token
                out.push(c as i32);
            }
        } else if in_range {
            let end_of_set = pat[ip..]
                .iter()
                .position(|u| *u == b'}' as u16)
                .map(|i| i + ip)
                .ok_or("Range not ended with '}'")?;
            let range_string = String::from_utf16_lossy(&pat[ip..end_of_set]);
            let bad = |_| "Range number format incorrect".to_string();
            let (min, max) = match range_string.find(',') {
                None => {
                    let v: i32 = range_string.parse().map_err(bad)?;
                    (v, v)
                }
                Some(comma) => {
                    let min: i32 = range_string[..comma].parse().map_err(bad)?;
                    let max: i32 = if comma == range_string.len() - 1 {
                        i32::MAX // {n,} (n or more)
                    } else {
                        range_string[comma + 1..].parse().map_err(bad)?
                    };
                    (min, max)
                }
            };
            if min > max {
                return Err("Range quantifier minimum is greater than maximum".into());
            }
            out.push(min);
            out.push(max);
            ip = end_of_set;
            continue; // don't increment ip
        } else if add {
            out.push(c as i32);
        }
        ip += 1;
    }
    if in_set {
        return Err("Set was not terminated!".into());
    }
    Ok(out)
}

fn match_advanced_pattern(parsed: &[i32], m: &[u16]) -> bool {
    let (lp, lm) = (parsed.len(), m.len());
    let (mut ip, mut im) = (0usize, 0usize);
    let (mut set_start, mut set_end) = (0usize, 0isize);
    while ip < lp {
        let pc = parsed[ip];
        let token_type;
        match pc {
            PARSED_TOKEN_CHAR_ANY => {
                token_type = TOKEN_TYPE_ANY;
                ip += 1;
            }
            PARSED_TOKEN_CHAR_SET_START | PARSED_TOKEN_CHAR_SET_INVERSE_START => {
                token_type = if pc == PARSED_TOKEN_CHAR_SET_START { TOKEN_TYPE_SET } else { TOKEN_TYPE_INVERSE_SET };
                set_start = ip + 1;
                loop {
                    ip += 1;
                    if !(ip < lp && parsed[ip] != PARSED_TOKEN_CHAR_SET_STOP) {
                        break;
                    }
                }
                set_end = ip as isize - 1;
                ip += 1;
            }
            _ => {
                set_start = ip;
                token_type = TOKEN_TYPE_LITERAL;
                ip += 1;
            }
        }
        let (min_rep, max_rep): (i64, i64);
        if ip >= lp {
            min_rep = 1;
            max_rep = 1;
        } else {
            match parsed[ip] {
                PARSED_MODIFIER_ZERO_OR_MORE => {
                    min_rep = 0;
                    max_rep = i32::MAX as i64;
                    ip += 1;
                }
                PARSED_MODIFIER_ONE_OR_MORE => {
                    min_rep = 1;
                    max_rep = i32::MAX as i64;
                    ip += 1;
                }
                PARSED_MODIFIER_RANGE_START => {
                    let (Some(a), Some(b)) = (parsed.get(ip + 1), parsed.get(ip + 2)) else { return false };
                    min_rep = *a as i64;
                    max_rep = *b as i64;
                    ip += 4; // step over RANGE_STOP and on to the next token
                }
                _ => {
                    min_rep = 1;
                    max_rep = 1;
                }
            }
        }
        if min_rep > max_rep {
            return false;
        }
        // attempt to match as many characters as possible
        let mut matched = 0i64;
        while matched < max_rep && match_char(m, im + matched as usize, lm, token_type, parsed, set_start, set_end) {
            matched += 1;
        }
        if matched < min_rep {
            return false;
        }
        im += matched as usize;
    }
    ip >= lp && im >= lm
}

fn match_char(m: &[u16], im: usize, lm: usize, token_type: i32, parsed: &[i32], start: usize, end: isize) -> bool {
    if im >= lm {
        return false;
    }
    let mc = m[im] as i32;
    let in_ranges = || {
        let mut i = start as isize;
        while i < end {
            let (Some(lo), Some(hi)) = (parsed.get(i as usize), parsed.get(i as usize + 1)) else { return false };
            if mc >= *lo && mc <= *hi {
                return true;
            }
            i += 2;
        }
        false
    };
    match token_type {
        TOKEN_TYPE_ANY => true,
        TOKEN_TYPE_SET => in_ranges(),
        TOKEN_TYPE_INVERSE_SET => !in_ranges(),
        TOKEN_TYPE_LITERAL => parsed.get(start).is_some_and(|p| *p == mc),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pm(p: &str, t: i32) -> PatternMatcher {
        PatternMatcher::new(p, t).unwrap()
    }

    #[test]
    fn literal_prefix_suffix() {
        assert!(pm("/a/b", PATTERN_LITERAL).matches(Some("/a/b")));
        assert!(!pm("/a/b", PATTERN_LITERAL).matches(Some("/a/bc")));
        assert!(pm("/a", PATTERN_PREFIX).matches(Some("/a/b")));
        assert!(pm(".png", PATTERN_SUFFIX).matches(Some("x.png")));
        assert!(!pm("/a", PATTERN_PREFIX).matches(None));
    }

    #[test]
    fn simple_glob() {
        let g = |p: &str, s: &str| pm(p, PATTERN_SIMPLE_GLOB).matches(Some(s));
        assert!(g("/a/.*", "/a/anything/at/all"));
        assert!(g("/a/.*", "/a/"));
        assert!(g("/a*b", "/aaab"));
        assert!(g("/a*b", "/b"));
        assert!(!g("/a*b", "/aaac"));
        assert!(g("a.c", "abc"));
        assert!(!g("a.c", "ac"));
        assert!(g(".*", ""));
        assert!(g("", ""));
        assert!(!g("", "x"));
        assert!(g("/x\\.y", "/x.y"));
        assert!(g("/p.*q", "/pzzzq"));
        assert!(!g("/p.*q", "/pzzz"));
    }

    #[test]
    fn advanced_glob_parse_golden() {
        // "a[0-9]{2,3}.+" -> a, SET_START, '0','9', SET_STOP, RANGE_START, 2, 3, RANGE_STOP, ANY, ONE_OR_MORE
        let p = parse_and_verify_advanced_pattern("a[0-9]{2,3}.+").unwrap();
        assert_eq!(p, vec![97, -1, 48, 57, -3, -5, 2, 3, -6, -4, -8]);
        // [^ab] -> INVERSE, a,a, b,b, STOP
        assert_eq!(parse_and_verify_advanced_pattern("[^ab]").unwrap(), vec![-2, 97, 97, 98, 98, -3]);
    }

    #[test]
    fn advanced_glob_match() {
        let g = |p: &str, s: &str| pm(p, PATTERN_ADVANCED_GLOB).matches(Some(s));
        assert!(g("a[0-9]{2,3}b", "a12b"));
        assert!(g("a[0-9]{2,3}b", "a123b"));
        assert!(!g("a[0-9]{2,3}b", "a1b"));
        assert!(!g("a[0-9]{2,3}b", "a1234b"));
        assert!(g("/item/.*", "/item/42"));
        assert!(g("[^x]+", "abc"));
        assert!(!g("[^x]+", "axc"));
        assert!(g("ab*c", "ac"));
        assert!(g("a\\*b", "a*b"));
        assert!(g("x{2,}", "xxxxx"));
    }

    #[test]
    fn advanced_glob_errors() {
        for (p, msg) in [
            ("[]", "You must define characters in a set."),
            ("*a", "Modifier must follow a token."),
            ("a**", "Modifier must follow a token."),
            ("a\\", "Escape found at end of pattern!"),
            ("[ab", "Set was not terminated!"),
            ("a{3,2}", "Range quantifier minimum is greater than maximum"),
            ("a{x}", "Range number format incorrect"),
            ("a{3", "Range not ended with '}'"),
        ] {
            assert_eq!(parse_and_verify_advanced_pattern(p).unwrap_err(), msg, "{p}");
        }
    }

    #[test]
    fn parcel_layout_and_roundtrip() {
        let mut p = Parcel::new();
        pm("/a", PATTERN_PREFIX).write_to_parcel(&mut p);
        // "/a": len 2, units 0x2f 0x61, NUL ; type 1 ; int[] null = -1
        assert_eq!(
            p.data(),
            &[2, 0, 0, 0, 0x2f, 0, 0x61, 0, 0, 0, 0, 0, 1, 0, 0, 0, 255, 255, 255, 255]
        );
        p.rewind();
        assert_eq!(PatternMatcher::read_from_parcel(&mut p).unwrap(), pm("/a", PATTERN_PREFIX));

        let adv = pm("a[0-9]+", PATTERN_ADVANCED_GLOB);
        let mut p = Parcel::new();
        adv.write_to_parcel(&mut p);
        p.rewind();
        let back = PatternMatcher::read_from_parcel(&mut p).unwrap();
        assert_eq!(back, adv);
        assert!(back.check());
        assert!(back.matches(Some("a77")));
    }
}
