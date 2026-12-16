//! `android.content.IntentFilter` matching, reproduced from
//! `core/java/android/content/IntentFilter.java` (`match`, `matchData`, `matchDataAuthority`,
//! `matchCategories`, `findMimeType`, `AuthorityEntry.match`) and `core/java/android/os/PatternMatcher.java`.
//!
//! This is deliberately a small, self-contained module so the adapter can swap it for the
//! `rbabi-intent` filter type later: the rest of the crate only calls [`Filter::match_intent`],
//! [`Filter::match_parts`], [`Filter::has_action`], [`Filter::actions`] and [`Filter::priority`].
//!
//! Not modelled (UNVERIFIED / deliberately different): MIME groups, `UriRelativeFilterGroup`
//! (relative-reference filters flag), wildcard (`supportsWildcards`) matching and extras matching
//! (`matchExtras`); the broadcast paths in `BroadcastController` never enable them except for the
//! sticky replay, which passes `supportsWildcards=false` and extras that no static filter carries.

use crate::consts::filter_consts::*;
use crate::intent::{Intent, Uri};
use std::collections::BTreeSet;

/// `PatternMatcher` types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternType {
    Literal,
    Prefix,
    SimpleGlob,
    AdvancedGlob,
    Suffix,
}

/// `android.os.PatternMatcher`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternMatcher {
    pub pattern: String,
    pub ty: PatternType,
    parsed: Option<Vec<AdvToken>>,
}

impl PatternMatcher {
    pub fn new(pattern: &str, ty: PatternType) -> PatternMatcher {
        let parsed = if ty == PatternType::AdvancedGlob { parse_advanced(pattern) } else { None };
        PatternMatcher { pattern: pattern.to_string(), ty, parsed }
    }
    pub fn literal(p: &str) -> Self {
        Self::new(p, PatternType::Literal)
    }
    pub fn prefix(p: &str) -> Self {
        Self::new(p, PatternType::Prefix)
    }
    pub fn glob(p: &str) -> Self {
        Self::new(p, PatternType::SimpleGlob)
    }
    pub fn advanced(p: &str) -> Self {
        Self::new(p, PatternType::AdvancedGlob)
    }
    pub fn suffix(p: &str) -> Self {
        Self::new(p, PatternType::Suffix)
    }

    /// `PatternMatcher.matchPattern`.
    pub fn matches(&self, s: &str) -> bool {
        match self.ty {
            PatternType::Literal => self.pattern == s,
            PatternType::Prefix => s.starts_with(&self.pattern),
            PatternType::Suffix => s.ends_with(&self.pattern),
            PatternType::SimpleGlob => match_glob(&self.pattern, s),
            PatternType::AdvancedGlob => match &self.parsed {
                Some(t) => match_advanced(t, s),
                None => false,
            },
        }
    }
}

/// `PatternMatcher.matchGlobPattern` (PATTERN_SIMPLE_GLOB): `.` any char, `x*` zero or more `x`,
/// `.*` any run, `\` escapes. Operates on UTF-16 code units in Java; chars here (identical for BMP).
pub fn match_glob(pattern: &str, m: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = m.chars().collect();
    let np = p.len();
    let nm = s.len();
    if np == 0 {
        return nm == 0;
    }
    let (mut ip, mut im) = (0usize, 0usize);
    let mut next_char: char = p[0];
    while ip < np && im < nm {
        let mut c = next_char;
        ip += 1;
        next_char = if ip < np { p[ip] } else { '\0' };
        let escaped = c == '\\';
        if escaped {
            c = next_char;
            ip += 1;
            next_char = if ip < np { p[ip] } else { '\0' };
        }
        if next_char == '*' {
            if !escaped && c == '.' {
                if ip + 1 >= np {
                    return true;
                }
                ip += 1;
                next_char = p[ip];
                if next_char == '\\' {
                    ip += 1;
                    next_char = if ip < np { p[ip] } else { '\0' };
                }
                loop {
                    if s[im] == next_char {
                        break;
                    }
                    im += 1;
                    if im >= nm {
                        break;
                    }
                }
                if im == nm {
                    return false;
                }
                ip += 1;
                next_char = if ip < np { p[ip] } else { '\0' };
                im += 1;
            } else {
                loop {
                    if s[im] != c {
                        break;
                    }
                    im += 1;
                    if im >= nm {
                        break;
                    }
                }
                ip += 1;
                next_char = if ip < np { p[ip] } else { '\0' };
            }
        } else {
            if c != '.' && s[im] != c {
                return false;
            }
            im += 1;
        }
    }
    if ip >= np && im >= nm {
        return true;
    }
    ip + 2 == np && p[ip] == '.' && p[ip + 1] == '*'
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AdvKind {
    Literal(char),
    Any,
    Set(Vec<(char, char)>),
    InverseSet(Vec<(char, char)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AdvToken {
    kind: AdvKind,
    min: usize,
    max: usize,
}

/// Parses `PATTERN_ADVANCED_GLOB`: `.`, `[a-z]`, `[^..]`, `*`, `+`, `{n}`, `{n,m}`, `\` escapes.
/// Returns None on a malformed pattern (Java throws IllegalArgumentException at parse time).
fn parse_advanced(pattern: &str) -> Option<Vec<AdvToken>> {
    let p: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    let mut out: Vec<AdvToken> = Vec::new();
    while i < p.len() {
        let c = p[i];
        let kind = match c {
            '.' => {
                i += 1;
                AdvKind::Any
            }
            '[' => {
                i += 1;
                let inverse = i < p.len() && p[i] == '^';
                if inverse {
                    i += 1;
                }
                let mut ranges = Vec::new();
                loop {
                    if i >= p.len() {
                        return None;
                    }
                    if p[i] == ']' {
                        i += 1;
                        break;
                    }
                    let mut lo = p[i];
                    if lo == '\\' {
                        i += 1;
                        if i >= p.len() {
                            return None;
                        }
                        lo = p[i];
                    }
                    if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                        let mut hi = p[i + 2];
                        let mut adv = 3;
                        if hi == '\\' {
                            if i + 3 >= p.len() {
                                return None;
                            }
                            hi = p[i + 3];
                            adv = 4;
                        }
                        if hi < lo {
                            return None;
                        }
                        ranges.push((lo, hi));
                        i += adv;
                    } else {
                        ranges.push((lo, lo));
                        i += 1;
                    }
                }
                if ranges.is_empty() {
                    return None;
                }
                if inverse { AdvKind::InverseSet(ranges) } else { AdvKind::Set(ranges) }
            }
            '\\' => {
                i += 1;
                if i >= p.len() {
                    return None;
                }
                let l = p[i];
                i += 1;
                AdvKind::Literal(l)
            }
            '*' | '+' | '{' | '}' | ']' => return None,
            other => {
                i += 1;
                AdvKind::Literal(other)
            }
        };
        let (mut min, mut max) = (1usize, 1usize);
        if i < p.len() {
            match p[i] {
                '*' => {
                    min = 0;
                    max = usize::MAX;
                    i += 1;
                }
                '+' => {
                    min = 1;
                    max = usize::MAX;
                    i += 1;
                }
                '{' => {
                    i += 1;
                    let mut num = String::new();
                    let mut nums: Vec<usize> = Vec::new();
                    loop {
                        if i >= p.len() {
                            return None;
                        }
                        match p[i] {
                            '0'..='9' => num.push(p[i]),
                            ',' => {
                                nums.push(num.parse().ok()?);
                                num.clear();
                            }
                            '}' => {
                                nums.push(num.parse().ok()?);
                                i += 1;
                                break;
                            }
                            _ => return None,
                        }
                        i += 1;
                    }
                    match nums.len() {
                        1 => {
                            min = nums[0];
                            max = nums[0];
                        }
                        2 => {
                            min = nums[0];
                            max = nums[1];
                        }
                        _ => return None,
                    }
                }
                _ => {}
            }
        }
        out.push(AdvToken { kind, min, max });
    }
    Some(out)
}

/// `PatternMatcher.matchAdvancedPattern`: greedy, no backtracking (exactly like Java).
fn match_advanced(tokens: &[AdvToken], m: &str) -> bool {
    let s: Vec<char> = m.chars().collect();
    let mut im = 0usize;
    for t in tokens {
        if t.min > t.max {
            return false;
        }
        let mut matched = 0usize;
        while matched < t.max && im + matched < s.len() {
            let ch = s[im + matched];
            let ok = match &t.kind {
                AdvKind::Any => true,
                AdvKind::Literal(l) => ch == *l,
                AdvKind::Set(r) => r.iter().any(|(lo, hi)| ch >= *lo && ch <= *hi),
                AdvKind::InverseSet(r) => !r.iter().any(|(lo, hi)| ch >= *lo && ch <= *hi),
            };
            if !ok {
                break;
            }
            matched += 1;
        }
        if matched < t.min {
            return false;
        }
        im += matched;
    }
    im >= s.len()
}

/// `IntentFilter.AuthorityEntry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityEntry {
    host: String,
    wild: bool,
    port: i32,
}

impl AuthorityEntry {
    pub fn new(host: &str, port: Option<i32>) -> Self {
        let wild = host.starts_with('*');
        AuthorityEntry {
            host: if wild { host[1..].to_string() } else { host.to_string() },
            wild,
            port: port.unwrap_or(-1),
        }
    }

    /// `AuthorityEntry.match(Uri, wildcardSupported=false)`.
    pub fn match_uri(&self, data: &Uri) -> i32 {
        let Some(host) = data.host.as_deref() else {
            return NO_MATCH_DATA;
        };
        let h: String;
        let host_cmp: &str = if self.wild {
            if host.len() < self.host.len() {
                return NO_MATCH_DATA;
            }
            h = host[host.len() - self.host.len()..].to_string();
            &h
        } else {
            host
        };
        if !host_cmp.eq_ignore_ascii_case(&self.host) {
            return NO_MATCH_DATA;
        }
        if self.port >= 0 {
            if self.port != data.port {
                return NO_MATCH_DATA;
            }
            return MATCH_CATEGORY_PORT;
        }
        MATCH_CATEGORY_HOST
    }
}

/// `android.content.IntentFilter` (the matching-relevant fields).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Filter {
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub schemes: Vec<String>,
    pub scheme_specific_parts: Vec<PatternMatcher>,
    pub authorities: Vec<AuthorityEntry>,
    pub paths: Vec<PatternMatcher>,
    /// Stored exactly like `mDataTypes`: `image/*` is kept as `image` with `has_partial_types`.
    types: Vec<String>,
    has_partial_types: bool,
    pub priority: i32,
    pub auto_verify: bool,
}

impl Filter {
    pub fn new() -> Filter {
        Filter::default()
    }
    pub fn for_action(action: &str) -> Filter {
        Filter::new().action(action)
    }
    pub fn action(mut self, a: &str) -> Filter {
        if !self.actions.iter().any(|x| x == a) {
            self.actions.push(a.to_string());
        }
        self
    }
    pub fn category(mut self, c: &str) -> Filter {
        if !self.categories.iter().any(|x| x == c) {
            self.categories.push(c.to_string());
        }
        self
    }
    pub fn scheme(mut self, s: &str) -> Filter {
        if !self.schemes.iter().any(|x| x == s) {
            self.schemes.push(s.to_string());
        }
        self
    }
    pub fn ssp(mut self, p: PatternMatcher) -> Filter {
        self.scheme_specific_parts.push(p);
        self
    }
    pub fn authority(mut self, host: &str, port: Option<i32>) -> Filter {
        self.authorities.push(AuthorityEntry::new(host, port));
        self
    }
    pub fn path(mut self, p: PatternMatcher) -> Filter {
        self.paths.push(p);
        self
    }
    /// `IntentFilter.addDataType` (`processMimeType`: `a/*` becomes `a` + partial).
    pub fn data_type(mut self, t: &str) -> Filter {
        let slash = t.find('/');
        let (internal, partial) = match slash {
            Some(i) if i > 0 && t.len() == i + 2 && t.as_bytes()[i + 1] == b'*' => {
                (t[..i].to_string(), true)
            }
            _ => (t.to_string(), false),
        };
        if !self.types.contains(&internal) {
            self.types.push(internal);
            self.has_partial_types |= partial;
        }
        self
    }
    pub fn priority(mut self, p: i32) -> Filter {
        self.priority = p;
        self
    }

    pub fn has_action(&self, a: &str) -> bool {
        self.actions.iter().any(|x| x == a)
    }
    pub fn actions(&self) -> &[String] {
        &self.actions
    }
    pub fn get_priority(&self) -> i32 {
        self.priority
    }
    pub fn has_category(&self, c: &str) -> bool {
        self.categories.iter().any(|x| x == c)
    }
    pub fn count_data_types(&self) -> usize {
        self.types.len()
    }

    /// `IntentFilter.findMimeType`.
    fn find_mime_type(&self, ty: Option<&str>) -> bool {
        let Some(ty) = ty else { return false };
        let t = &self.types;
        if t.iter().any(|x| x == ty) {
            return true;
        }
        if ty == "*/*" {
            return !t.is_empty();
        }
        if self.has_partial_types && t.iter().any(|x| x == "*") {
            return true;
        }
        if let Some(slash) = ty.find('/') {
            if slash > 0 {
                if self.has_partial_types && t.iter().any(|x| x == &ty[..slash]) {
                    return true;
                }
                if ty.len() == slash + 2 && ty.as_bytes()[slash + 1] == b'*' {
                    let base = &ty[..slash + 1];
                    if t.iter().any(|v| v.starts_with(base)) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// `IntentFilter.matchDataAuthority(Uri)` (no wildcards).
    fn match_data_authority(&self, data: Option<&Uri>) -> i32 {
        let Some(data) = data else { return NO_MATCH_DATA };
        if self.authorities.is_empty() {
            return NO_MATCH_DATA;
        }
        for ae in &self.authorities {
            let m = ae.match_uri(data);
            if m >= 0 {
                return m;
            }
        }
        NO_MATCH_DATA
    }

    /// `IntentFilter.matchData(type, scheme, data)` with `wildcardSupported=false`.
    pub fn match_data(&self, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>) -> i32 {
        let has_types = !self.types.is_empty();
        let has_schemes = !self.schemes.is_empty();
        let mut m = MATCH_CATEGORY_EMPTY;
        if !has_types && !has_schemes {
            return if ty.is_none() && data.is_none() {
                MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL
            } else {
                NO_MATCH_DATA
            };
        }
        if has_schemes {
            let s = scheme.unwrap_or("");
            if self.schemes.iter().any(|x| x == s) {
                m = MATCH_CATEGORY_SCHEME;
            } else {
                return NO_MATCH_DATA;
            }
            if !self.scheme_specific_parts.is_empty() {
                if let Some(d) = data {
                    let ssp = d.ssp.as_deref().unwrap_or("");
                    m = if self.scheme_specific_parts.iter().any(|p| p.matches(ssp)) {
                        MATCH_CATEGORY_SCHEME_SPECIFIC_PART
                    } else {
                        NO_MATCH_DATA
                    };
                }
            }
            if m != MATCH_CATEGORY_SCHEME_SPECIFIC_PART {
                if !self.authorities.is_empty() {
                    let auth_match = self.match_data_authority(data);
                    if auth_match >= 0 {
                        if self.paths.is_empty() {
                            m = auth_match;
                        } else if data
                            .and_then(|d| d.path.as_deref())
                            .map(|p| self.paths.iter().any(|pm| pm.matches(p)))
                            .unwrap_or(false)
                        {
                            m = MATCH_CATEGORY_PATH;
                        } else {
                            return NO_MATCH_DATA;
                        }
                    } else {
                        return NO_MATCH_DATA;
                    }
                }
            }
            if m == NO_MATCH_DATA {
                return NO_MATCH_DATA;
            }
        } else {
            // Special case: no scheme in the filter matches an Intent with no data URI or a
            // content:/file: URI (IntentFilter.matchData comment).
            if let Some(s) = scheme {
                if !s.is_empty() && s != "content" && s != "file" {
                    return NO_MATCH_DATA;
                }
            }
        }
        if has_types {
            if self.find_mime_type(ty) {
                m = MATCH_CATEGORY_TYPE;
            } else {
                return NO_MATCH_TYPE;
            }
        } else if ty.is_some() {
            return NO_MATCH_TYPE;
        }
        m + MATCH_ADJUSTMENT_NORMAL
    }

    /// `IntentFilter.matchCategories`: the first category the filter lacks, or None.
    pub fn match_categories<'a>(&self, cats: &'a BTreeSet<String>) -> Option<&'a str> {
        for c in cats {
            if !self.categories.iter().any(|x| x == c) {
                return Some(c.as_str());
            }
        }
        None
    }

    /// `IntentFilter.match(action, type, scheme, data, categories, ...)`: returns a `MATCH_*`
    /// value (>= 0) or a `NO_MATCH_*` (< 0). A null action matches any filter action list.
    pub fn match_parts(
        &self,
        action: Option<&str>,
        ty: Option<&str>,
        scheme: Option<&str>,
        data: Option<&Uri>,
        categories: &BTreeSet<String>,
    ) -> i32 {
        if let Some(a) = action {
            if !self.has_action(a) {
                return NO_MATCH_ACTION;
            }
        }
        let dm = self.match_data(ty, scheme, data);
        if dm < 0 {
            return dm;
        }
        if self.match_categories(categories).is_some() {
            return NO_MATCH_CATEGORY;
        }
        dm
    }

    /// Matches an intent with its resolved type (`IntentResolver.intentMatchesFilter` shape).
    pub fn match_intent(&self, intent: &Intent, resolved_type: Option<&str>) -> i32 {
        self.match_parts(
            intent.action.as_deref(),
            resolved_type.or(intent.mime_type.as_deref()),
            intent.scheme(),
            intent.data.as_ref(),
            &intent.categories,
        )
    }

    /// `IntentFilter.filterEquals`: same actions, categories, schemes, types, authorities, paths.
    pub fn filter_equals(&self, other: &Filter) -> bool {
        fn same<T: PartialEq>(a: &[T], b: &[T]) -> bool {
            a.len() == b.len() && a.iter().all(|x| b.contains(x))
        }
        same(&self.actions, &other.actions)
            && same(&self.categories, &other.categories)
            && same(&self.schemes, &other.schemes)
            && same(&self.types, &other.types)
            && same(&self.scheme_specific_parts, &other.scheme_specific_parts)
            && same(&self.authorities, &other.authorities)
            && same(&self.paths, &other.paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cats(c: &[&str]) -> BTreeSet<String> {
        c.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn simple_glob_semantics() {
        assert!(match_glob("/a/.*", "/a/b/c"));
        assert!(match_glob("a*b", "aaab"));
        assert!(match_glob("a*b", "b"));
        assert!(!match_glob("a*b", "aac"));
        assert!(match_glob(".*", "anything"));
        assert!(match_glob(".*", ""));
        assert!(match_glob("a.c", "abc"));
        assert!(!match_glob("a.c", "ab"));
        assert!(match_glob("a\\.b", "a.b"));
        // AOSP quirk reproduced on purpose: after `\` the literal '.' is still compared with the
        // "any char" shortcut (`c != '.'`), so an escaped dot matches any character.
        assert!(match_glob("a\\.b", "axb"));
        assert!(match_glob("", ""));
        assert!(!match_glob("", "x"));
        assert!(match_glob("/foo.*bar", "/foo/xyz/bar"));
        assert!(!match_glob("/foo.*bar", "/foo/xyz/baz"));
    }

    #[test]
    fn advanced_glob_semantics() {
        let p = PatternMatcher::advanced("/[a-c]+x{2}");
        assert!(p.matches("/abxx"));
        assert!(!p.matches("/abx"));
        assert!(!p.matches("/dxx"));
        let q = PatternMatcher::advanced("[^0-9]{2}z");
        assert!(q.matches("abz"));
        assert!(!q.matches("a1z"));
        assert!(!q.matches("abcz"));
        let any = PatternMatcher::advanced(".*");
        assert!(any.matches("whatever"));
        // greedy, no backtracking: ".*a" never matches because .* eats the 'a'
        let g = PatternMatcher::advanced(".*a");
        assert!(!g.matches("bba"));
        assert!(parse_advanced("[abc").is_none());
        assert!(parse_advanced("a{x}").is_none());
    }

    #[test]
    fn pattern_types() {
        assert!(PatternMatcher::literal("/a").matches("/a"));
        assert!(!PatternMatcher::literal("/a").matches("/ab"));
        assert!(PatternMatcher::prefix("/a").matches("/abc"));
        assert!(PatternMatcher::suffix(".png").matches("x.png"));
        assert!(!PatternMatcher::suffix(".png").matches("x.jpg"));
    }

    #[test]
    fn action_only_filter() {
        let f = Filter::for_action("A");
        assert_eq!(f.match_intent(&Intent::new("A"), None), MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.match_intent(&Intent::new("B"), None), NO_MATCH_ACTION);
        // a null action matches a filter with data-less definition
        let null_action = Intent::default();
        assert!(f.match_intent(&null_action, None) >= 0);
    }

    #[test]
    fn category_rules() {
        let f = Filter::for_action("A").category("x");
        let ok = Intent::new("A").with_category("x");
        let bad = Intent::new("A").with_category("y");
        assert!(f.match_intent(&ok, None) >= 0);
        assert_eq!(f.match_intent(&bad, None), NO_MATCH_CATEGORY);
        // no categories on the intent always passes
        assert!(f.match_intent(&Intent::new("A"), None) >= 0);
        // filter with no categories rejects any intent category
        let g = Filter::for_action("A");
        assert_eq!(g.match_intent(&ok, None), NO_MATCH_CATEGORY);
    }

    #[test]
    fn data_scheme_only() {
        let f = Filter::for_action("A").scheme("package");
        let i = Intent::new("A").with_data("package:com.foo");
        assert_eq!(f.match_intent(&i, None), MATCH_CATEGORY_SCHEME + MATCH_ADJUSTMENT_NORMAL);
        let none = Intent::new("A");
        // filter has scheme, intent has none: scheme "" not in list
        assert_eq!(f.match_intent(&none, None), NO_MATCH_DATA);
        let other = Intent::new("A").with_data("http://x/");
        assert_eq!(f.match_intent(&other, None), NO_MATCH_DATA);
    }

    #[test]
    fn data_authority_port_and_path() {
        let f = Filter::for_action("A")
            .scheme("http")
            .authority("example.com", Some(80))
            .path(PatternMatcher::prefix("/p"));
        let hit = Intent::new("A").with_data("http://example.com:80/pq");
        assert_eq!(f.match_intent(&hit, None), MATCH_CATEGORY_PATH + MATCH_ADJUSTMENT_NORMAL);
        let wrong_port = Intent::new("A").with_data("http://example.com:81/pq");
        assert_eq!(f.match_intent(&wrong_port, None), NO_MATCH_DATA);
        let wrong_path = Intent::new("A").with_data("http://example.com:80/zz");
        assert_eq!(f.match_intent(&wrong_path, None), NO_MATCH_DATA);

        let host_only = Filter::for_action("A").scheme("http").authority("example.com", None);
        let i = Intent::new("A").with_data("http://EXAMPLE.com/x");
        assert_eq!(host_only.match_intent(&i, None), MATCH_CATEGORY_HOST + MATCH_ADJUSTMENT_NORMAL);
        let port_i = Intent::new("A").with_data("http://example.com:99/x");
        assert!(host_only.match_intent(&port_i, None) >= 0, "filter without port matches any port");
    }

    #[test]
    fn wildcard_host() {
        let f = Filter::for_action("A").scheme("https").authority("*.example.com", None);
        assert!(f.match_intent(&Intent::new("A").with_data("https://a.example.com/"), None) >= 0);
        assert_eq!(
            f.match_intent(&Intent::new("A").with_data("https://example.org/"), None),
            NO_MATCH_DATA
        );
        assert_eq!(
            f.match_intent(&Intent::new("A").with_data("https://com/"), None),
            NO_MATCH_DATA
        );
    }

    #[test]
    fn ssp_match() {
        let f = Filter::for_action("A").scheme("tel").ssp(PatternMatcher::prefix("555"));
        assert_eq!(
            f.match_intent(&Intent::new("A").with_data("tel:5551234"), None),
            MATCH_CATEGORY_SCHEME_SPECIFIC_PART + MATCH_ADJUSTMENT_NORMAL
        );
        assert_eq!(f.match_intent(&Intent::new("A").with_data("tel:911"), None), NO_MATCH_DATA);
    }

    #[test]
    fn mime_type_rules() {
        let f = Filter::for_action("A").data_type("image/*").data_type("text/plain");
        let png = Intent::new("A");
        assert_eq!(f.match_intent(&png, Some("image/png")), MATCH_CATEGORY_TYPE + MATCH_ADJUSTMENT_NORMAL);
        assert!(f.match_intent(&png, Some("text/plain")) >= 0);
        assert_eq!(f.match_intent(&png, Some("text/html")), NO_MATCH_TYPE);
        assert!(f.match_intent(&png, Some("*/*")) >= 0);
        assert!(f.match_intent(&png, Some("image/*")) >= 0);
        // typed filter, intent without type or data: the filter has types, no schemes: type missing
        assert_eq!(f.match_intent(&png, None), NO_MATCH_TYPE);
        // content: and file: URIs are accepted by scheme-less typed filters
        let content = Intent::new("A").with_data("content://media/1");
        assert!(f.match_intent(&content, Some("image/jpeg")) >= 0);
        let http = Intent::new("A").with_data("http://x/y");
        assert_eq!(f.match_intent(&http, Some("image/jpeg")), NO_MATCH_DATA);
        // a filter with no types rejects an intent with a type
        let g = Filter::for_action("A");
        assert_eq!(g.match_intent(&png, Some("image/png")), NO_MATCH_DATA);
    }

    #[test]
    fn match_with_resolved_type_over_intent_type() {
        let f = Filter::for_action("A").data_type("a/b");
        let mut i = Intent::new("A");
        i.mime_type = Some("x/y".into());
        assert!(f.match_intent(&i, Some("a/b")) >= 0);
        assert_eq!(f.match_intent(&i, None), NO_MATCH_TYPE);
    }

    #[test]
    fn filter_equals_is_order_insensitive() {
        let a = Filter::for_action("A").action("B").category("c");
        let b = Filter::for_action("B").action("A").category("c");
        assert!(a.filter_equals(&b));
        assert!(!a.filter_equals(&Filter::for_action("A")));
    }

    #[test]
    fn wildcard_text_is_only_for_partial() {
        let f = Filter::for_action("A").data_type("*/*");
        // "*/*" stored as "*" with partial
        assert!(f.match_intent(&Intent::new("A"), Some("video/mp4")) >= 0);
        let _ = cats(&[]);
    }
}
