//! `Intent`, `IntentFilter`, `Uri`, `PatternMatcher` and `ComponentName`: exactly the parts package
//! resolution needs, with the real matching semantics of
//! `core/java/android/content/IntentFilter.java` (`match`, `matchData`, `AuthorityEntry.match`) and
//! `core/java/android/os/PatternMatcher.java`. The binder adapter converts the wire `Intent`/`IntentFilter`
//! parcelables (rbabi-intent) to these.

use crate::json::Json;
use std::collections::BTreeSet;

pub const MATCH_CATEGORY_MASK: i32 = 0x0fff_0000;
pub const MATCH_ADJUSTMENT_MASK: i32 = 0x0000_ffff;
pub const MATCH_ADJUSTMENT_NORMAL: i32 = 0x8000;
pub const MATCH_CATEGORY_EMPTY: i32 = 0x0100_000;
pub const MATCH_CATEGORY_SCHEME: i32 = 0x0200_000;
pub const MATCH_CATEGORY_HOST: i32 = 0x0300_000;
pub const MATCH_CATEGORY_PORT: i32 = 0x0400_000;
pub const MATCH_CATEGORY_PATH: i32 = 0x0500_000;
pub const MATCH_CATEGORY_SCHEME_SPECIFIC_PART: i32 = 0x0580_000;
pub const MATCH_CATEGORY_TYPE: i32 = 0x0600_000;
pub const NO_MATCH_TYPE: i32 = -1;
pub const NO_MATCH_DATA: i32 = -2;
pub const NO_MATCH_ACTION: i32 = -3;
pub const NO_MATCH_CATEGORY: i32 = -4;

// ---------------------------------------------------------------------------------------------------

/// `android.content.ComponentName`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComponentName {
    pub package: String,
    pub class: String,
}

impl ComponentName {
    pub fn new(package: &str, class: &str) -> ComponentName {
        ComponentName { package: package.to_string(), class: class.to_string() }
    }
    /// `flattenToString`: `pkg/cls`.
    pub fn flatten(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }
    /// `flattenToShortString`: the class is shortened to `.Foo` when it lives in the package.
    pub fn flatten_short(&self) -> String {
        if self.class.starts_with(&self.package) && self.class[self.package.len()..].starts_with('.') {
            format!("{}/{}", self.package, &self.class[self.package.len()..])
        } else {
            self.flatten()
        }
    }
    /// `unflattenFromString`.
    pub fn unflatten(s: &str) -> Option<ComponentName> {
        let (p, c) = s.split_once('/')?;
        if p.is_empty() || c.is_empty() {
            return None;
        }
        let class = if c.starts_with('.') { format!("{p}{c}") } else { c.to_string() };
        Some(ComponentName { package: p.to_string(), class })
    }
}

// ---------------------------------------------------------------------------------------------------

/// A parsed `android.net.Uri` (hierarchical or opaque).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Uri {
    pub raw: String,
    pub scheme: Option<String>,
    /// scheme-specific part (decoded)
    pub ssp: String,
    pub host: Option<String>,
    pub port: i32,
    /// decoded path (hierarchical URIs only)
    pub path: Option<String>,
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Uri {
    /// `Uri.parse`. Never fails (like the Java one, garbage just yields odd parts).
    pub fn parse(s: &str) -> Uri {
        let mut u = Uri { raw: s.to_string(), port: -1, ..Default::default() };
        // scheme: chars before the first ':' provided no '/', '?' or '#' precedes it
        let colon = s.find(':');
        let first_delim = s.find(['/', '?', '#']);
        let (scheme, rest) = match colon {
            Some(c) if first_delim.is_none_or(|d| c < d) => (Some(&s[..c]), &s[c + 1..]),
            _ => (None, s),
        };
        u.scheme = scheme.map(|x| x.to_string());
        let no_frag = rest.split('#').next().unwrap_or("");
        u.ssp = percent_decode(no_frag);
        let hierarchical = scheme.is_none() || rest.starts_with('/');
        if hierarchical {
            let mut after = no_frag;
            if let Some(a) = after.strip_prefix("//") {
                let end = a.find(['/', '?']).unwrap_or(a.len());
                let auth = &a[..end];
                after = &a[end..];
                let hostport = auth.rsplit_once('@').map(|x| x.1).unwrap_or(auth);
                let (h, p) = match hostport.rfind(':') {
                    Some(i) if !hostport.ends_with(']') || hostport.rfind(']').is_some_and(|b| b < i) => (&hostport[..i], hostport[i + 1..].parse::<i32>().unwrap_or(-1)),
                    _ => (hostport, -1),
                };
                u.host = if h.is_empty() { None } else { Some(percent_decode(h)) };
                u.port = p;
            }
            let path = after.split('?').next().unwrap_or("");
            u.path = Some(percent_decode(path));
        }
        u
    }
    pub fn scheme(&self) -> Option<&str> {
        self.scheme.as_deref()
    }
}

// ---------------------------------------------------------------------------------------------------

/// `android.os.PatternMatcher`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternMatcher {
    pub pattern: String,
    /// 0 literal, 1 prefix, 2 simple glob, 3 advanced glob, 4 suffix
    pub kind: i32,
}

pub const PATTERN_LITERAL: i32 = 0;
pub const PATTERN_PREFIX: i32 = 1;
pub const PATTERN_SIMPLE_GLOB: i32 = 2;
pub const PATTERN_ADVANCED_GLOB: i32 = 3;
pub const PATTERN_SUFFIX: i32 = 4;

impl PatternMatcher {
    pub fn new(pattern: &str, kind: i32) -> PatternMatcher {
        PatternMatcher { pattern: pattern.to_string(), kind }
    }
    /// `PatternMatcher.match(String)`.
    pub fn matches(&self, s: &str) -> bool {
        match self.kind {
            PATTERN_LITERAL => self.pattern == s,
            PATTERN_PREFIX => s.starts_with(&self.pattern),
            PATTERN_SIMPLE_GLOB => match_glob(&self.pattern, s),
            PATTERN_ADVANCED_GLOB => match_advanced(&self.pattern, s),
            PATTERN_SUFFIX => s.ends_with(&self.pattern),
            _ => false,
        }
    }
}

/// Port of `PatternMatcher.matchGlobPattern`.
fn match_glob(pattern: &str, m: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = m.chars().collect();
    let np = p.len();
    let nm = s.len();
    if np == 0 {
        return nm == 0;
    }
    let at = |i: usize| if i < np { p[i] } else { '\0' };
    let (mut ip, mut im) = (0usize, 0usize);
    let mut next = p[0];
    while ip < np && im < nm {
        let mut c = next;
        ip += 1;
        next = at(ip);
        let escaped = c == '\\';
        if escaped {
            c = next;
            ip += 1;
            next = at(ip);
        }
        if next == '*' {
            if !escaped && c == '.' {
                if ip + 1 >= np {
                    return true;
                }
                ip += 1;
                next = at(ip);
                if next == '\\' {
                    ip += 1;
                    next = at(ip);
                }
                loop {
                    if s[im] == next {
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
                next = at(ip);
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
                next = at(ip);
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

/// `PATTERN_ADVANCED_GLOB`: `.`, sets `[a-z]`/`[^..]`, modifiers `*`, `+`, `{m,n}`. Android evaluates it
/// without backtracking; this implementation backtracks, so it accepts a (slightly) larger language.
fn match_advanced(pattern: &str, m: &str) -> bool {
    #[derive(Clone)]
    enum Atom {
        Any,
        Lit(char),
        Set(bool, Vec<(char, char)>),
    }
    let p: Vec<char> = pattern.chars().collect();
    let mut toks: Vec<(Atom, usize, usize)> = vec![];
    let mut i = 0;
    while i < p.len() {
        let atom = match p[i] {
            '.' => {
                i += 1;
                Atom::Any
            }
            '[' => {
                i += 1;
                let neg = p.get(i) == Some(&'^');
                if neg {
                    i += 1;
                }
                let mut ranges = vec![];
                while i < p.len() && p[i] != ']' {
                    let lo = p[i];
                    if p.get(i + 1) == Some(&'-') && p.get(i + 2).is_some_and(|c| *c != ']') {
                        ranges.push((lo, p[i + 2]));
                        i += 3;
                    } else {
                        ranges.push((lo, lo));
                        i += 1;
                    }
                }
                i += 1;
                Atom::Set(neg, ranges)
            }
            '\\' => {
                i += 1;
                let c = p.get(i).copied().unwrap_or('\\');
                i += 1;
                Atom::Lit(c)
            }
            c => {
                i += 1;
                Atom::Lit(c)
            }
        };
        let (mut lo, mut hi) = (1usize, 1usize);
        match p.get(i) {
            Some('*') => {
                lo = 0;
                hi = usize::MAX;
                i += 1;
            }
            Some('+') => {
                lo = 1;
                hi = usize::MAX;
                i += 1;
            }
            Some('{') => match p[i..].iter().position(|c| *c == '}') {
                Some(off) => {
                    let end = i + off;
                    let body: String = p[i + 1..end].iter().collect();
                    let (a, b) = body.split_once(',').map(|(a, b)| (a.to_string(), Some(b.to_string()))).unwrap_or((body.clone(), None));
                    lo = a.trim().parse().unwrap_or(0);
                    hi = match b {
                        None => lo,
                        Some(b) if b.trim().is_empty() => usize::MAX,
                        Some(b) => b.trim().parse().unwrap_or(usize::MAX),
                    };
                    i = end + 1;
                }
                None => {
                    // unterminated range: the rest of the pattern cannot match
                    return false;
                }
            },
            _ => {}
        }
        toks.push((atom, lo, hi));
    }
    let s: Vec<char> = m.chars().collect();
    fn ok(a: &Atom, c: char) -> bool {
        match a {
            Atom::Any => true,
            Atom::Lit(l) => *l == c,
            Atom::Set(neg, r) => r.iter().any(|(lo, hi)| *lo <= c && c <= *hi) != *neg,
        }
    }
    // a step budget keeps hostile patterns (`a*a*a*a*...b`) from taking exponential time
    fn rec(toks: &[(Atom, usize, usize)], s: &[char], budget: &std::cell::Cell<u32>) -> bool {
        if budget.get() == 0 {
            return false;
        }
        budget.set(budget.get() - 1);
        let Some(((a, lo, hi), rest)) = toks.split_first() else { return s.is_empty() };
        let mut n = 0;
        while n < s.len() && n < *hi && ok(a, s[n]) {
            n += 1;
        }
        loop {
            if n >= *lo && rec(rest, &s[n..], budget) {
                return true;
            }
            if n == 0 {
                return false;
            }
            n -= 1;
            if n < *lo {
                return false;
            }
        }
    }
    rec(&toks, &s, &std::cell::Cell::new(20_000))
}

// ---------------------------------------------------------------------------------------------------

/// `IntentFilter.AuthorityEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityEntry {
    pub host: String,
    pub wild: bool,
    pub port: i32,
}

impl AuthorityEntry {
    pub fn new(host: &str, port: Option<&str>) -> AuthorityEntry {
        let wild = host.starts_with('*');
        AuthorityEntry { host: if wild { host[1..].to_string() } else { host.to_string() }, wild, port: port.and_then(|p| p.parse().ok()).unwrap_or(-1) }
    }
    /// `AuthorityEntry.match(Uri)` (no wildcard support): `MATCH_CATEGORY_HOST`/`PORT` or `NO_MATCH_DATA`.
    pub fn matches(&self, data: &Uri) -> i32 {
        self.matches_wild(data, false)
    }
    /// `AuthorityEntry.match(Uri, wildcardSupported)`: with wildcard support a data host of `*` matches
    /// any entry and ports are ignored (`<queries>` matching).
    pub fn matches_wild(&self, data: &Uri, wild: bool) -> i32 {
        let Some(host) = &data.host else {
            return if wild && self.wild && self.host.is_empty() { MATCH_CATEGORY_HOST } else { NO_MATCH_DATA };
        };
        let mut host = host.as_str();
        if !wild || host != "*" {
            if self.wild {
                if host.len() < self.host.len() {
                    return NO_MATCH_DATA;
                }
                host = &host[host.len() - self.host.len()..];
            }
            if !host.eq_ignore_ascii_case(&self.host) {
                return NO_MATCH_DATA;
            }
        }
        if !wild && self.port >= 0 {
            if self.port != data.port {
                return NO_MATCH_DATA;
            }
            return MATCH_CATEGORY_PORT;
        }
        MATCH_CATEGORY_HOST
    }
}

/// `android.content.IntentFilter` (the matching-relevant state).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntentFilter {
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub schemes: Vec<String>,
    pub ssps: Vec<PatternMatcher>,
    pub authorities: Vec<AuthorityEntry>,
    pub paths: Vec<PatternMatcher>,
    pub types: Vec<String>,
    pub priority: i32,
    pub order: i32,
    pub auto_verify: bool,
    pub visible_to_instant_app: bool,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
}

impl IntentFilter {
    pub fn new() -> IntentFilter {
        IntentFilter::default()
    }
    pub fn action(mut self, a: &str) -> Self {
        if !self.actions.iter().any(|x| x == a) {
            self.actions.push(a.to_string());
        }
        self
    }
    pub fn category(mut self, c: &str) -> Self {
        if !self.categories.iter().any(|x| x == c) {
            self.categories.push(c.to_string());
        }
        self
    }
    pub fn scheme(mut self, s: &str) -> Self {
        self.schemes.push(s.to_string());
        self
    }
    pub fn authority(mut self, host: &str, port: Option<&str>) -> Self {
        self.authorities.push(AuthorityEntry::new(host, port));
        self
    }
    pub fn path(mut self, p: &str, kind: i32) -> Self {
        self.paths.push(PatternMatcher::new(p, kind));
        self
    }
    pub fn mime(mut self, t: &str) -> Self {
        self.types.push(t.to_string());
        self
    }
    pub fn priority(mut self, p: i32) -> Self {
        self.priority = p;
        self
    }
    pub fn has_action(&self, a: &str) -> bool {
        self.actions.iter().any(|x| x == a)
    }
    pub fn has_category(&self, c: &str) -> bool {
        self.categories.iter().any(|x| x == c)
    }
    pub fn has_data_scheme(&self, s: &str) -> bool {
        self.schemes.iter().any(|x| x == s)
    }
    /// `ParsedIntentInfo.isHasDefault()`: the filter declares `CATEGORY_DEFAULT`.
    pub fn has_default(&self) -> bool {
        self.has_category(crate::consts::CATEGORY_DEFAULT)
    }
    /// `IntentFilter.handleAllWebDataURI`: handles every http(s) URI (browser-like): schemes are exactly
    /// http/https (or a subset) with no authorities.
    pub fn handle_all_web_data_uri(&self) -> bool {
        self.has_category(crate::consts::CATEGORY_BROWSABLE) && self.has_action(crate::consts::ACTION_VIEW) && (self.has_data_scheme("http") || self.has_data_scheme("https")) && self.authorities.is_empty() && self.ssps.is_empty()
    }

    /// `IntentFilter.matchAction`.
    pub fn match_action(&self, action: &str) -> bool {
        self.has_action(action)
    }

    fn match_data_authority(&self, data: &Uri, wild: bool) -> i32 {
        for ae in &self.authorities {
            let m = ae.matches_wild(data, wild);
            if m >= 0 {
                return m;
            }
        }
        NO_MATCH_DATA
    }

    fn find_mime_type(&self, ty: Option<&str>) -> bool {
        let Some(ty) = ty else { return false };
        if self.types.iter().any(|t| t == ty) {
            return true;
        }
        let Some(slash) = ty.find('/') else { return false };
        if slash == 0 {
            return false;
        }
        let ty_base = &ty[..slash];
        for t in &self.types {
            // "*/*" in the filter, or "text/*" with the same base
            if t == "*/*" || t == "*" {
                return true;
            }
            if let Some(ts) = t.find('/') {
                if ts > 0 && &t[ts..] == "/*" && &t[..ts] == ty_base {
                    return true;
                }
            } else if t == ty_base {
                // a type without a slash behaves as "type/*"
                return true;
            }
        }
        // the intent type is a wildcard: "*/*" matches anything, "text/*" matches any text type
        if ty == "*/*" || ty == "*" {
            return !self.types.is_empty();
        }
        if ty.ends_with("/*") {
            return self.types.iter().any(|t| t.starts_with(&format!("{ty_base}/")));
        }
        false
    }

    fn has_data_path(&self, path: &str) -> bool {
        self.paths.iter().any(|p| p.matches(path))
    }

    /// `IntentFilter.matchData(type, scheme, data)`.
    pub fn match_data(&self, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>) -> i32 {
        self.match_data_wild(ty, scheme, data, false)
    }

    /// `matchData` with `wildcardSupported` (the `<queries>` flavour: `*` in scheme/host/path/type).
    pub fn match_data_wild(&self, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>, wild: bool) -> i32 {
        let types = !self.types.is_empty();
        let schemes = !self.schemes.is_empty();
        let mut m = MATCH_CATEGORY_EMPTY;
        if !types && !schemes {
            return if ty.is_none() && data.is_none() { MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL } else { NO_MATCH_DATA };
        }
        if schemes {
            if self.schemes.iter().any(|s| s == scheme.unwrap_or("")) || (wild && scheme == Some("*")) {
                m = MATCH_CATEGORY_SCHEME;
            } else {
                return NO_MATCH_DATA;
            }
            if !self.ssps.is_empty() {
                if let Some(d) = data {
                    m = if self.ssps.iter().any(|p| p.matches(&d.ssp)) { MATCH_CATEGORY_SCHEME_SPECIFIC_PART } else { NO_MATCH_DATA };
                }
            }
            if m != MATCH_CATEGORY_SCHEME_SPECIFIC_PART && !self.authorities.is_empty() {
                let auth = match data {
                    Some(d) => self.match_data_authority(d, wild),
                    None => NO_MATCH_DATA,
                };
                if auth >= 0 {
                    if self.paths.is_empty() {
                        m = auth;
                    } else if data.and_then(|d| d.path.as_deref()).is_some_and(|p| (wild && p == "*") || self.has_data_path(p)) {
                        m = MATCH_CATEGORY_PATH;
                    } else {
                        return NO_MATCH_DATA;
                    }
                } else {
                    return NO_MATCH_DATA;
                }
            }
            if m == NO_MATCH_DATA {
                return NO_MATCH_DATA;
            }
        } else {
            // Filter without schemes: matches an Intent without data or with content:/file:.
            if let Some(s) = scheme {
                if !s.is_empty() && s != "content" && s != "file" && !(wild && s == "*") {
                    return NO_MATCH_DATA;
                }
            }
        }
        if types {
            if self.find_mime_type(ty) || (wild && matches!(ty, Some("*") | Some("*/*")) ) {
                m = MATCH_CATEGORY_TYPE;
            } else {
                return NO_MATCH_TYPE;
            }
        } else if ty.is_some() {
            return NO_MATCH_TYPE;
        }
        m + MATCH_ADJUSTMENT_NORMAL
    }

    /// `IntentFilter.matchCategories`: `None` if all match, else the first mismatching category.
    pub fn match_categories<'a>(&self, cats: &'a [String]) -> Option<&'a str> {
        cats.iter().find(|c| !self.categories.contains(c)).map(|c| c.as_str())
    }

    /// `IntentFilter.match(action, type, scheme, data, categories, ...)`: the match quality
    /// (category|adjustment) or one of the `NO_MATCH_*` codes.
    pub fn matches(&self, action: Option<&str>, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>, categories: &[String]) -> i32 {
        self.matches_wild(action, ty, scheme, data, categories, false, &[])
    }

    /// The `supportWildcards`/`ignoreActions` variant used by `AppsFilter` (`<queries>` intents).
    #[allow(clippy::too_many_arguments)]
    pub fn matches_wild(&self, action: Option<&str>, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>, categories: &[String], wild: bool, ignore_actions: &[String]) -> i32 {
        if let Some(a) = action {
            let ok = if wild && a == "*" {
                self.actions.iter().any(|x| !ignore_actions.contains(x))
            } else {
                !ignore_actions.iter().any(|i| i == a) && self.match_action(a)
            };
            if !ok {
                return NO_MATCH_ACTION;
            }
        }
        let dm = self.match_data_wild(ty, scheme, data, wild);
        if dm < 0 {
            return dm;
        }
        if self.match_categories(categories).is_some() {
            return NO_MATCH_CATEGORY;
        }
        dm
    }

    // ---- persistence ----
    pub fn to_json(&self) -> Json {
        Json::obj()
            .with("act", &self.actions)
            .with("cat", &self.categories)
            .with("sch", &self.schemes)
            .with("ssp", self.ssps.iter().map(|p| Json::Arr(vec![Json::Str(p.pattern.clone()), Json::Int(p.kind as i64)])).collect::<Vec<_>>())
            .with("auth", self.authorities.iter().map(|a| Json::Arr(vec![Json::Str(format!("{}{}", if a.wild { "*" } else { "" }, a.host)), Json::Int(a.port as i64)])).collect::<Vec<_>>())
            .with("path", self.paths.iter().map(|p| Json::Arr(vec![Json::Str(p.pattern.clone()), Json::Int(p.kind as i64)])).collect::<Vec<_>>())
            .with("type", &self.types)
            .with("prio", self.priority)
            .with("order", self.order)
            .with("verify", self.auto_verify)
            .with("instant", self.visible_to_instant_app)
            .with("lbl", self.label_res)
            .with("nlbl", self.non_localized_label.clone())
            .with("icon", self.icon)
    }
    pub fn from_json(j: &Json) -> IntentFilter {
        let pm = |k: &str| -> Vec<PatternMatcher> { j.arr(k).iter().map(|p| PatternMatcher::new(p.as_arr().first().and_then(|x| x.as_str()).unwrap_or(""), p.as_arr().get(1).and_then(|x| x.as_i64()).unwrap_or(0) as i32)).collect() };
        IntentFilter {
            actions: j.strs("act"),
            categories: j.strs("cat"),
            schemes: j.strs("sch"),
            ssps: pm("ssp"),
            authorities: j
                .arr("auth")
                .iter()
                .map(|a| {
                    let h = a.as_arr().first().and_then(|x| x.as_str()).unwrap_or("");
                    let port = a.as_arr().get(1).and_then(|x| x.as_i64()).unwrap_or(-1) as i32;
                    let mut e = AuthorityEntry::new(h, None);
                    e.port = port;
                    e
                })
                .collect(),
            paths: pm("path"),
            types: j.strs("type"),
            priority: j.i("prio", 0) as i32,
            order: j.i("order", 0) as i32,
            auto_verify: j.b("verify", false),
            visible_to_instant_app: j.b("instant", false),
            label_res: j.i("lbl", 0) as i32,
            non_localized_label: j.s("nlbl"),
            icon: j.i("icon", 0) as i32,
        }
    }
}

// ---------------------------------------------------------------------------------------------------

/// `android.content.Intent`, reduced to what resolution reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Intent {
    pub action: Option<String>,
    pub data: Option<Uri>,
    /// `Intent.getType()` (the explicit type). The adapter resolves `resolvedType` for the call.
    pub type_: Option<String>,
    pub categories: BTreeSet<String>,
    pub component: Option<ComponentName>,
    pub package: Option<String>,
    pub flags: u32,
    pub selector: Option<Box<Intent>>,
}

impl Intent {
    pub fn new(action: &str) -> Intent {
        Intent { action: Some(action.to_string()), ..Default::default() }
    }
    pub fn explicit(c: ComponentName) -> Intent {
        Intent { component: Some(c), ..Default::default() }
    }
    pub fn with_category(mut self, c: &str) -> Self {
        self.categories.insert(c.to_string());
        self
    }
    pub fn with_package(mut self, p: &str) -> Self {
        self.package = Some(p.to_string());
        self
    }
    pub fn with_data(mut self, uri: &str) -> Self {
        self.data = Some(Uri::parse(uri));
        self
    }
    pub fn with_type(mut self, t: &str) -> Self {
        self.type_ = Some(t.to_string());
        self
    }
    pub fn with_data_and_type(mut self, uri: &str, t: &str) -> Self {
        self.data = Some(Uri::parse(uri));
        self.type_ = Some(t.to_string());
        self
    }
    pub fn scheme(&self) -> Option<&str> {
        self.data.as_ref().and_then(|d| d.scheme())
    }
    pub fn categories_vec(&self) -> Vec<String> {
        self.categories.iter().cloned().collect()
    }
    pub fn to_json(&self) -> Json {
        Json::obj()
            .with("act", self.action.clone())
            .with("data", self.data.as_ref().map(|d| d.raw.clone()))
            .with("type", self.type_.clone())
            .with("cat", self.categories.iter().cloned().collect::<Vec<_>>().as_slice())
            .with("comp", self.component.as_ref().map(|c| c.flatten()))
            .with("pkg", self.package.clone())
            .with("flags", self.flags)
    }
    pub fn from_json(j: &Json) -> Intent {
        Intent {
            action: j.s("act"),
            data: j.s("data").map(|d| Uri::parse(&d)),
            type_: j.s("type"),
            categories: j.strs("cat").into_iter().collect(),
            component: j.s("comp").and_then(|c| ComponentName::unflatten(&c)),
            package: j.s("pkg"),
            flags: j.i("flags", 0) as u32,
            selector: None,
        }
    }
    /// `Intent.isWebIntent`: VIEW + BROWSABLE + http(s) data.
    pub fn is_web_intent(&self) -> bool {
        self.action.as_deref() == Some(crate::consts::ACTION_VIEW) && self.categories.contains(crate::consts::CATEGORY_BROWSABLE) && matches!(self.scheme(), Some("http") | Some("https"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_parts() {
        let u = Uri::parse("https://user@Example.com:8080/a/b%20c?q=1#f");
        assert_eq!(u.scheme(), Some("https"));
        assert_eq!(u.host.as_deref(), Some("Example.com"));
        assert_eq!(u.port, 8080);
        assert_eq!(u.path.as_deref(), Some("/a/b c"));
        let m = Uri::parse("mailto:a@b.c");
        assert_eq!(m.scheme(), Some("mailto"));
        assert_eq!(m.ssp, "a@b.c");
        assert_eq!(m.path, None);
        let c = Uri::parse("content://com.x.provider/items/1");
        assert_eq!(c.host.as_deref(), Some("com.x.provider"));
        assert_eq!(Uri::parse("noscheme/path").scheme(), None);
    }

    #[test]
    fn glob_semantics() {
        assert!(PatternMatcher::new("/a.*", PATTERN_SIMPLE_GLOB).matches("/abc"));
        assert!(PatternMatcher::new("/a.*", PATTERN_SIMPLE_GLOB).matches("/a"));
        assert!(!PatternMatcher::new("/a.*c", PATTERN_SIMPLE_GLOB).matches("/abd"));
        assert!(PatternMatcher::new("/a.*c", PATTERN_SIMPLE_GLOB).matches("/abbbc"));
        assert!(PatternMatcher::new("/ab*c", PATTERN_SIMPLE_GLOB).matches("/abbbc"));
        assert!(PatternMatcher::new("/ab*c", PATTERN_SIMPLE_GLOB).matches("/ac"));
        assert!(!PatternMatcher::new("/ab", PATTERN_SIMPLE_GLOB).matches("/abc"));
        assert!(PatternMatcher::new("", PATTERN_SIMPLE_GLOB).matches(""));
        assert!(PatternMatcher::new("/x", PATTERN_PREFIX).matches("/xyz"));
        assert!(PatternMatcher::new(".png", PATTERN_SUFFIX).matches("a.png"));
        assert!(PatternMatcher::new("/[a-c]+/d{2}", PATTERN_ADVANCED_GLOB).matches("/abc/dd"));
        assert!(!PatternMatcher::new("/[a-c]+/d{2}", PATTERN_ADVANCED_GLOB).matches("/abd/dd"));
        // hostile pattern: terminates quickly
        let evil = PatternMatcher::new(&format!("{}b", "a*".repeat(30)), PATTERN_ADVANCED_GLOB);
        assert!(!evil.matches(&"a".repeat(40)));
    }

    #[test]
    fn filter_data_matching() {
        // filter without data matches only intents without data/type
        let f = IntentFilter::new().action("A");
        assert_eq!(f.matches(Some("A"), None, None, None, &[]), MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.matches(Some("A"), Some("text/plain"), None, None, &[]), NO_MATCH_DATA);
        assert_eq!(f.matches(Some("B"), None, None, None, &[]), NO_MATCH_ACTION);
        // category: the intent's categories must all be in the filter
        let f = IntentFilter::new().action("A").category("C1");
        assert_eq!(f.matches(Some("A"), None, None, None, &["C1".into()]) >= 0, true);
        assert_eq!(f.matches(Some("A"), None, None, None, &["C2".into()]), NO_MATCH_CATEGORY);
        // scheme+host+path
        let f = IntentFilter::new().action("V").scheme("http").authority("*.example.com", None).path("/p", PATTERN_PREFIX);
        let u = Uri::parse("http://www.example.com/p/q");
        assert_eq!(f.matches(Some("V"), None, Some("http"), Some(&u), &[]) & MATCH_CATEGORY_MASK, MATCH_CATEGORY_PATH);
        let u = Uri::parse("http://www.example.com/x");
        assert_eq!(f.matches(Some("V"), None, Some("http"), Some(&u), &[]), NO_MATCH_DATA);
        let u = Uri::parse("http://other.org/p");
        assert_eq!(f.matches(Some("V"), None, Some("http"), Some(&u), &[]), NO_MATCH_DATA);
        // port category
        let f = IntentFilter::new().scheme("http").authority("a.com", Some("81"));
        assert_eq!(f.matches(None, None, Some("http"), Some(&Uri::parse("http://a.com:81/")), &[]) & MATCH_CATEGORY_MASK, MATCH_CATEGORY_PORT);
        assert_eq!(f.matches(None, None, Some("http"), Some(&Uri::parse("http://a.com:82/")), &[]), NO_MATCH_DATA);
    }

    #[test]
    fn filter_mime_matching() {
        let f = IntentFilter::new().action("S").mime("image/*");
        assert!(f.matches(Some("S"), Some("image/png"), None, None, &[]) >= 0);
        assert_eq!(f.matches(Some("S"), Some("text/plain"), None, None, &[]), NO_MATCH_TYPE);
        assert_eq!(f.matches(Some("S"), None, None, None, &[]), NO_MATCH_TYPE);
        // no scheme in the filter: content: and file: are matched implicitly
        let u = Uri::parse("content://x/1");
        assert!(f.matches(Some("S"), Some("image/png"), Some("content"), Some(&u), &[]) >= 0);
        let u = Uri::parse("http://x/1");
        assert_eq!(f.matches(Some("S"), Some("image/png"), Some("http"), Some(&u), &[]), NO_MATCH_DATA);
        // wildcard intent type
        assert!(f.matches(Some("S"), Some("*/*"), None, None, &[]) >= 0);
        assert!(IntentFilter::new().mime("*/*").matches(None, Some("a/b"), None, None, &[]) >= 0);
        // the type match outranks the scheme match
        let t = IntentFilter::new().scheme("http").mime("a/b").matches(None, Some("a/b"), Some("http"), Some(&Uri::parse("http://h/")), &[]);
        assert_eq!(t & MATCH_CATEGORY_MASK, MATCH_CATEGORY_TYPE);
    }

    #[test]
    fn component_name() {
        let c = ComponentName::new("com.a", "com.a.Main");
        assert_eq!(c.flatten_short(), "com.a/.Main");
        assert_eq!(ComponentName::unflatten("com.a/.Main"), Some(c));
        assert_eq!(ComponentName::unflatten("nope"), None);
    }
}
