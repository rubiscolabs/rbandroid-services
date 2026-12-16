//! `android.content.IntentFilter` and its parts, with the matching the package manager needs.
//!
//! Spec: frameworks/base/core/java/android/content/IntentFilter.java (Android 16 QPR2)
//!
//! `writeToParcel` (:2952-3033), in order:
//!
//! ```text
//!   writeStringArray(mActions)                int32 N, N x String16   (ArraySet order = hash order)
//!   categories, dataSchemes, staticDataTypes, dataTypes, mimeGroups:
//!                                             each  int32 1 + writeStringList(...)   or int32 0
//!   mDataSchemeSpecificParts                  int32 N, N x PatternMatcher
//!   mDataAuthorities                          int32 N, N x AuthorityEntry (String16 origHost, String16 host,
//!                                             int32 wild, int32 port)
//!   mDataPaths                                int32 N, N x PatternMatcher
//!   int32 priority, hasStaticPartialTypes, hasDynamicPartialTypes, autoVerify (0/1),
//!         instantAppVisibility, order
//!   mExtras                                   int32 1 + PersistableBundle, or int32 0
//!   mUriRelativeFilterGroups                  int32 N (0 if none), N x { int32 action, int32 n,
//!                                             n x { int32 part, int32 patternType, String16 filter } }
//! ```
//!
//! The trailing relative-reference groups are gated by `Flags.relativeReferenceIntentFilters()`;
//! `UriRelativeFilterGroup` is in the public `android.jar` of API 36 and 36.1, so the flag is on in the
//! release build and the groups are always written/read here (UNVERIFIED for the emulator image itself).
//! `mVerifyState` other than the auto-verify bit does not travel.

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::bundle::{Bundle, PersistableBundle};
use crate::pattern::*;
use crate::uri::Uri;
use crate::util::*;
use crate::value::NamedParcelable;

pub const SYSTEM_HIGH_PRIORITY: i32 = 1000;
pub const SYSTEM_LOW_PRIORITY: i32 = -1000;
pub const MATCH_CATEGORY_MASK: i32 = 0xfff0000;
pub const MATCH_ADJUSTMENT_MASK: i32 = 0x000ffff;
pub const MATCH_ADJUSTMENT_NORMAL: i32 = 0x8000;
pub const MATCH_CATEGORY_EMPTY: i32 = 0x0100000;
pub const MATCH_CATEGORY_SCHEME: i32 = 0x0200000;
pub const MATCH_CATEGORY_HOST: i32 = 0x0300000;
pub const MATCH_CATEGORY_PORT: i32 = 0x0400000;
pub const MATCH_CATEGORY_PATH: i32 = 0x0500000;
pub const MATCH_CATEGORY_SCHEME_SPECIFIC_PART: i32 = 0x0580000;
pub const MATCH_CATEGORY_TYPE: i32 = 0x0600000;
pub const NO_MATCH_TYPE: i32 = -1;
pub const NO_MATCH_DATA: i32 = -2;
pub const NO_MATCH_ACTION: i32 = -3;
pub const NO_MATCH_CATEGORY: i32 = -4;
pub const NO_MATCH_EXTRAS: i32 = -5;

pub const VISIBILITY_NONE: i32 = 0;
pub const VISIBILITY_EXPLICIT: i32 = 1;
pub const VISIBILITY_IMPLICIT: i32 = 2;

const STATE_VERIFY_AUTO: i32 = 0x1;
const STATE_NEED_VERIFY: i32 = 0x10;
const STATE_NEED_VERIFY_CHECKED: i32 = 0x100;
const STATE_VERIFIED: i32 = 0x1000;

pub const WILDCARD: &str = "*";
pub const WILDCARD_PATH: &str = "/*";
pub const SCHEME_HTTP: &str = "http";
pub const SCHEME_HTTPS: &str = "https";

/// `String.compareToIgnoreCase(a, b) == 0` on UTF-16 units (per unit: equal, or equal upper-cased, or
/// equal lower-cased after upper-casing, as `String.regionMatches(true, ...)` does).
fn eq_ignore_case_units(a: &[u16], b: &[u16]) -> bool {
    fn up(u: u16) -> u16 {
        char::from_u32(u as u32).map_or(u, |c| {
            let mut it = c.to_uppercase();
            match (it.next(), it.next()) {
                (Some(x), None) if (x as u32) <= 0xffff => x as u16,
                _ => u,
            }
        })
    }
    fn low(u: u16) -> u16 {
        char::from_u32(u as u32).map_or(u, |c| {
            let mut it = c.to_lowercase();
            match (it.next(), it.next()) {
                (Some(x), None) if (x as u32) <= 0xffff => x as u16,
                _ => u,
            }
        })
    }
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y || up(*x) == up(*y) || low(up(*x)) == low(up(*y)))
}

/// `IntentFilter.AuthorityEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityEntry {
    orig_host: String,
    host: String,
    wild: bool,
    port: i32,
}

impl AuthorityEntry {
    /// `new AuthorityEntry(host, port)`: a leading `*` makes it a wildcard host; `port` is parsed as an int.
    pub fn new(host: &str, port: Option<&str>) -> Result<Self, AbiError> {
        let wild = host.starts_with('*');
        Ok(AuthorityEntry {
            orig_host: host.to_string(),
            host: if wild { host[1..].to_string() } else { host.to_string() },
            wild,
            port: match port {
                Some(p) => p.parse().map_err(|_| AbiError::bad(format!("bad port {p:?}")))?,
                None => -1,
            },
        })
    }
    /// `getHost()`: the host as originally written (with the `*`).
    pub fn host(&self) -> &str {
        &self.orig_host
    }
    pub fn port(&self) -> i32 {
        self.port
    }
    pub fn is_wild(&self) -> bool {
        self.wild
    }

    /// `AuthorityEntry.match(AuthorityEntry)`.
    pub fn matches_entry(&self, other: &AuthorityEntry) -> bool {
        self.wild == other.wild && self.host == other.host && self.port == other.port
    }

    /// `AuthorityEntry.match(Uri, wildcardSupported)` (:1263): `MATCH_CATEGORY_HOST`,
    /// `MATCH_CATEGORY_PORT` or `NO_MATCH_DATA`.
    pub fn match_uri(&self, data: &Uri, wildcard_supported: bool) -> i32 {
        let Some(host) = data.host() else {
            return if wildcard_supported && self.wild && self.host.is_empty() { MATCH_CATEGORY_HOST } else { NO_MATCH_DATA };
        };
        if !wildcard_supported || host != WILDCARD {
            let mut hu: Vec<u16> = host.encode_utf16().collect();
            let mu: Vec<u16> = self.host.encode_utf16().collect();
            if self.wild {
                if hu.len() < mu.len() {
                    return NO_MATCH_DATA;
                }
                hu = hu[hu.len() - mu.len()..].to_vec();
            }
            if !eq_ignore_case_units(&hu, &mu) {
                return NO_MATCH_DATA;
            }
        }
        // if we're dealing with wildcard support, we ignore ports
        if !wildcard_supported && self.port >= 0 {
            if self.port != data.port() {
                return NO_MATCH_DATA;
            }
            return MATCH_CATEGORY_PORT;
        }
        MATCH_CATEGORY_HOST
    }

    fn write(&self, p: &mut Parcel) {
        p.write_string16(Some(&self.orig_host));
        p.write_string16(Some(&self.host));
        p.write_i32(self.wild as i32);
        p.write_i32(self.port);
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(AuthorityEntry {
            orig_host: p.read_string16()?.unwrap_or_default(),
            host: p.read_string16()?.unwrap_or_default(),
            wild: p.read_i32()? != 0,
            port: p.read_i32()?,
        })
    }
}

/// `android.content.UriRelativeFilter`: matches one part of a Uri with a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UriRelativeFilter {
    pub uri_part: i32,
    pub pattern_type: i32,
    pub filter: String,
}

impl UriRelativeFilter {
    pub const PATH: i32 = 0;
    pub const QUERY: i32 = 1;
    pub const FRAGMENT: i32 = 2;

    /// `UriRelativeFilter.matchData` (UriRelativeFilter.java).
    pub fn match_data(&self, data: &Uri) -> bool {
        let Ok(pe) = PatternMatcher::new(&self.filter, self.pattern_type) else { return false };
        match self.uri_part {
            Self::PATH => pe.matches(data.path().as_deref()),
            Self::QUERY => match data.query() {
                None => false,
                Some(q) => {
                    let mut params: Vec<&str> = q.split('&').collect();
                    if params.len() == 1 {
                        params = q.split(';').collect();
                    }
                    params.iter().any(|p| pe.matches(Some(p)))
                }
            },
            Self::FRAGMENT => pe.matches(data.fragment().as_deref()),
            _ => false,
        }
    }
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.uri_part);
        p.write_i32(self.pattern_type);
        p.write_string16(Some(&self.filter));
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(UriRelativeFilter {
            uri_part: p.read_i32()?,
            pattern_type: p.read_i32()?,
            filter: p.read_string16()?.ok_or(UNEXPECTED_NULL)?,
        })
    }
}

/// `android.content.UriRelativeFilterGroup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UriRelativeFilterGroup {
    pub action: i32,
    filters: Vec<UriRelativeFilter>,
}

impl UriRelativeFilterGroup {
    pub const ACTION_ALLOW: i32 = 0;
    pub const ACTION_BLOCK: i32 = 1;

    pub fn new(action: i32) -> Self {
        UriRelativeFilterGroup { action, filters: Vec::new() }
    }
    /// `addUriRelativeFilter` (the Java collection is a set: duplicates are ignored).
    pub fn add_filter(&mut self, f: UriRelativeFilter) {
        if !self.filters.contains(&f) {
            self.filters.push(f);
        }
    }
    pub fn filters(&self) -> &[UriRelativeFilter] {
        &self.filters
    }
    /// All filters must match; an empty group matches nothing.
    pub fn match_data(&self, data: &Uri) -> bool {
        !self.filters.is_empty() && self.filters.iter().all(|f| f.match_data(data))
    }
    /// `matchGroupsToUri`: the first matching group decides (allow or block); no match is false.
    pub fn match_groups_to_uri(groups: &[UriRelativeFilterGroup], data: &Uri) -> bool {
        for g in groups {
            if g.match_data(data) {
                return g.action == Self::ACTION_ALLOW;
            }
        }
        false
    }
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.action);
        p.write_i32(self.filters.len() as i32);
        for f in &self.filters {
            f.write(p);
        }
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        let action = p.read_i32()?;
        let n = p.read_i32()?;
        if n < 0 || (n as usize) > p.data_avail() / 12 {
            return Err(BAD_VALUE);
        }
        let mut filters = Vec::new();
        for _ in 0..n {
            let f = UriRelativeFilter::read(p)?;
            if !filters.contains(&f) {
                filters.push(f);
            }
        }
        Ok(UriRelativeFilterGroup { action, filters })
    }
}

/// `android.content.IntentFilter`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IntentFilter {
    priority: i32,
    order: i32,
    actions: JavaStringSet,
    categories: Option<Vec<String>>,
    data_schemes: Option<Vec<String>>,
    data_scheme_specific_parts: Option<Vec<PatternMatcher>>,
    data_authorities: Option<Vec<AuthorityEntry>>,
    data_paths: Option<Vec<PatternMatcher>>,
    uri_relative_filter_groups: Option<Vec<UriRelativeFilterGroup>>,
    static_data_types: Option<Vec<String>>,
    data_types: Option<Vec<String>>,
    mime_groups: Option<Vec<String>>,
    has_static_partial_types: bool,
    has_dynamic_partial_types: bool,
    extras: Option<PersistableBundle>,
    verify_state: i32,
    instant_app_visibility: i32,
}

/// `IntentFilter.MalformedMimeTypeException`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MalformedMimeType(pub String);

fn push_unique(v: &mut Option<Vec<String>>, s: &str) {
    let v = v.get_or_insert_with(Vec::new);
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

impl IntentFilter {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_action(action: &str) -> Self {
        let mut f = Self::new();
        f.add_action(action);
        f
    }

    // ---- priority / order / verification ------------------------------------------------------

    pub fn set_priority(&mut self, p: i32) {
        self.priority = p;
    }
    pub fn priority(&self) -> i32 {
        self.priority
    }
    pub fn set_order(&mut self, o: i32) {
        self.order = o;
    }
    pub fn order(&self) -> i32 {
        self.order
    }
    pub fn set_auto_verify(&mut self, v: bool) {
        self.verify_state &= !STATE_VERIFY_AUTO;
        if v {
            self.verify_state |= STATE_VERIFY_AUTO;
        }
    }
    pub fn auto_verify(&self) -> bool {
        self.verify_state & STATE_VERIFY_AUTO == STATE_VERIFY_AUTO
    }
    /// `needsVerification`.
    pub fn needs_verification(&self) -> bool {
        self.auto_verify() && self.handles_web_uris(true)
    }
    /// `isVerified` (reproduces Java: it tests `STATE_NEED_VERIFY`, not `STATE_VERIFIED`).
    pub fn is_verified(&self) -> bool {
        if self.verify_state & STATE_NEED_VERIFY_CHECKED == STATE_NEED_VERIFY_CHECKED {
            return self.verify_state & STATE_NEED_VERIFY == STATE_NEED_VERIFY;
        }
        false
    }
    pub fn set_verified(&mut self, verified: bool) {
        self.verify_state |= STATE_NEED_VERIFY_CHECKED;
        self.verify_state &= !STATE_VERIFIED;
        if verified {
            self.verify_state |= STATE_VERIFIED;
        }
    }
    pub fn set_visibility_to_instant_app(&mut self, v: i32) {
        self.instant_app_visibility = v;
    }
    pub fn visibility_to_instant_app(&self) -> i32 {
        self.instant_app_visibility
    }

    /// `handlesWebUris(onlyWebSchemes)` (:`ACTION_VIEW`, `CATEGORY_BROWSABLE`, and http/https scheme rules).
    pub fn handles_web_uris(&self, only_web_schemes: bool) -> bool {
        let schemes = match &self.data_schemes {
            Some(s) if !s.is_empty() => s,
            _ => return false,
        };
        if !self.has_action(crate::consts::ACTION_VIEW) || !self.has_category(crate::consts::CATEGORY_BROWSABLE) {
            return false;
        }
        for s in schemes {
            let web = s == SCHEME_HTTP || s == SCHEME_HTTPS;
            if only_web_schemes {
                if !web {
                    return false;
                }
            } else if web {
                return true;
            }
        }
        only_web_schemes
    }
    /// `handleAllWebDataURI`.
    pub fn handle_all_web_data_uri(&self) -> bool {
        self.has_category(crate::consts::CATEGORY_APP_BROWSER)
            || (self.handles_web_uris(false) && self.count_data_authorities() == 0)
    }

    // ---- actions / categories ------------------------------------------------------------------

    pub fn add_action(&mut self, action: &str) {
        self.actions.insert(action);
    }
    pub fn count_actions(&self) -> usize {
        self.actions.len()
    }
    /// In `ArraySet` order.
    pub fn actions(&self) -> impl Iterator<Item = &str> {
        self.actions.iter()
    }
    pub fn has_action(&self, action: &str) -> bool {
        self.actions.contains(action)
    }
    pub fn add_category(&mut self, c: &str) {
        push_unique(&mut self.categories, c);
    }
    pub fn count_categories(&self) -> usize {
        self.categories.as_ref().map_or(0, Vec::len)
    }
    pub fn categories(&self) -> &[String] {
        self.categories.as_deref().unwrap_or(&[])
    }
    pub fn has_category(&self, c: &str) -> bool {
        self.categories().iter().any(|x| x == c)
    }

    // ---- data types ----------------------------------------------------------------------------

    fn process_mime_type(ty: &str) -> Result<(String, bool), MalformedMimeType> {
        let slash = ty.find('/');
        let typelen = ty.len();
        match slash {
            Some(s) if s > 0 && typelen >= s + 2 => {
                if typelen == s + 2 && ty.as_bytes()[s + 1] == b'*' {
                    Ok((ty[..s].to_string(), true))
                } else {
                    Ok((ty.to_string(), false))
                }
            }
            _ => Err(MalformedMimeType(ty.to_string())),
        }
    }
    /// `addDataType`: also a static type.
    pub fn add_data_type(&mut self, ty: &str) -> Result<(), MalformedMimeType> {
        let (internal, partial) = Self::process_mime_type(ty)?;
        if self.data_types.as_ref().is_some_and(|t| t.contains(&internal)) {
            self.data_types.get_or_insert_with(Vec::new);
            self.static_data_types.get_or_insert_with(Vec::new);
            return Ok(());
        }
        self.data_types.get_or_insert_with(Vec::new).push(internal.clone());
        self.static_data_types.get_or_insert_with(Vec::new).push(internal);
        self.has_static_partial_types = self.has_static_partial_types || partial;
        Ok(())
    }
    /// `addDynamicDataType`.
    pub fn add_dynamic_data_type(&mut self, ty: &str) -> Result<(), MalformedMimeType> {
        let (internal, partial) = Self::process_mime_type(ty)?;
        let t = self.data_types.get_or_insert_with(Vec::new);
        if !t.contains(&internal) {
            t.push(internal);
            self.has_dynamic_partial_types = self.has_dynamic_partial_types || partial;
        }
        Ok(())
    }
    /// `clearDynamicDataTypes`.
    pub fn clear_dynamic_data_types(&mut self) {
        if self.data_types.is_none() {
            return;
        }
        match &self.static_data_types {
            Some(s) => self.data_types = Some(s.clone()),
            None => self.data_types = None,
        }
        self.has_dynamic_partial_types = false;
    }
    pub fn count_data_types(&self) -> usize {
        self.data_types.as_ref().map_or(0, Vec::len)
    }
    pub fn data_types(&self) -> Option<&[String]> {
        self.data_types.as_deref()
    }
    pub fn has_exact_data_type(&self, t: &str) -> bool {
        self.data_types.as_ref().is_some_and(|v| v.iter().any(|x| x == t))
    }
    pub fn has_data_type(&self, t: &str) -> bool {
        self.data_types.is_some() && self.find_mime_type(Some(t))
    }
    pub fn add_mime_group(&mut self, name: &str) {
        push_unique(&mut self.mime_groups, name);
    }
    pub fn count_mime_groups(&self) -> usize {
        self.mime_groups.as_ref().map_or(0, Vec::len)
    }
    fn has_partial_types(&self) -> bool {
        self.has_static_partial_types || self.has_dynamic_partial_types
    }

    /// `findMimeType` (IntentFilter.java:3150).
    fn find_mime_type(&self, ty: Option<&str>) -> bool {
        let Some(ty) = ty else { return false };
        let Some(t) = &self.data_types else { return false };
        if t.iter().any(|x| x == ty) {
            return true;
        }
        // an Intent wanting to match every type in the IntentFilter
        if ty == "*/*" {
            return !t.is_empty();
        }
        // this IntentFilter wanting to match every Intent type
        if self.has_partial_types() && t.iter().any(|x| x == "*") {
            return true;
        }
        if let Some(slash) = ty.find('/').filter(|s| *s > 0) {
            if self.has_partial_types() && t.iter().any(|x| x == &ty[..slash]) {
                return true;
            }
            if ty.len() == slash + 2 && ty.as_bytes()[slash + 1] == b'*' {
                // look through all types for one that matches our base
                let base = &ty[..=slash];
                return t.iter().any(|v| v.starts_with(base));
            }
        }
        false
    }

    // ---- data schemes / ssp / authorities / paths ---------------------------------------------------

    pub fn add_data_scheme(&mut self, scheme: &str) {
        push_unique(&mut self.data_schemes, scheme);
    }
    pub fn count_data_schemes(&self) -> usize {
        self.data_schemes.as_ref().map_or(0, Vec::len)
    }
    pub fn data_schemes(&self) -> &[String] {
        self.data_schemes.as_deref().unwrap_or(&[])
    }
    pub fn has_data_scheme(&self, s: &str) -> bool {
        self.data_schemes().iter().any(|x| x == s)
    }
    pub fn add_data_scheme_specific_part(&mut self, ssp: PatternMatcher) {
        self.data_scheme_specific_parts.get_or_insert_with(Vec::new).push(ssp);
    }
    pub fn count_data_scheme_specific_parts(&self) -> usize {
        self.data_scheme_specific_parts.as_ref().map_or(0, Vec::len)
    }
    pub fn data_scheme_specific_parts(&self) -> &[PatternMatcher] {
        self.data_scheme_specific_parts.as_deref().unwrap_or(&[])
    }
    fn has_data_scheme_specific_part_str(&self, data: Option<&str>, support_wildcards: bool) -> bool {
        let Some(parts) = &self.data_scheme_specific_parts else { return false };
        if support_wildcards && data == Some(WILDCARD) && !parts.is_empty() {
            return true;
        }
        parts.iter().any(|pe| pe.matches(data))
    }
    pub fn has_data_scheme_specific_part(&self, data: &str) -> bool {
        self.has_data_scheme_specific_part_str(Some(data), false)
    }

    pub fn add_data_authority(&mut self, host: &str, port: Option<&str>) -> Result<(), AbiError> {
        let ent = AuthorityEntry::new(host, port)?;
        self.data_authorities.get_or_insert_with(Vec::new).push(ent);
        Ok(())
    }
    pub fn add_data_authority_entry(&mut self, e: AuthorityEntry) {
        self.data_authorities.get_or_insert_with(Vec::new).push(e);
    }
    pub fn count_data_authorities(&self) -> usize {
        self.data_authorities.as_ref().map_or(0, Vec::len)
    }
    pub fn data_authorities(&self) -> &[AuthorityEntry] {
        self.data_authorities.as_deref().unwrap_or(&[])
    }
    pub fn has_data_authority_entry(&self, a: &AuthorityEntry) -> bool {
        self.data_authorities().iter().any(|x| x.matches_entry(a))
    }
    pub fn has_data_authority(&self, data: &Uri) -> bool {
        self.match_data_authority(Some(data), false) >= 0
    }

    pub fn add_data_path(&mut self, path: &str, ptype: i32) -> Result<(), AbiError> {
        let pm = PatternMatcher::new(path, ptype)?;
        self.data_paths.get_or_insert_with(Vec::new).push(pm);
        Ok(())
    }
    pub fn add_data_path_matcher(&mut self, pm: PatternMatcher) {
        self.data_paths.get_or_insert_with(Vec::new).push(pm);
    }
    pub fn count_data_paths(&self) -> usize {
        self.data_paths.as_ref().map_or(0, Vec::len)
    }
    pub fn data_paths(&self) -> &[PatternMatcher] {
        self.data_paths.as_deref().unwrap_or(&[])
    }
    fn has_data_path_str(&self, data: Option<&str>, wildcard_supported: bool) -> bool {
        let Some(paths) = &self.data_paths else { return false };
        if wildcard_supported && data == Some(WILDCARD_PATH) {
            return true;
        }
        paths.iter().any(|pe| pe.matches(data))
    }
    pub fn has_data_path(&self, data: &str) -> bool {
        self.has_data_path_str(Some(data), false)
    }
    pub fn has_data_path_matcher(&self, path: &PatternMatcher) -> bool {
        self.data_paths()
            .iter()
            .any(|pe| pe.pattern_type() == path.pattern_type() && pe.path() == path.path())
    }
    pub fn add_uri_relative_filter_group(&mut self, g: UriRelativeFilterGroup) {
        self.uri_relative_filter_groups.get_or_insert_with(Vec::new).push(g);
    }
    pub fn count_uri_relative_filter_groups(&self) -> usize {
        self.uri_relative_filter_groups.as_ref().map_or(0, Vec::len)
    }
    pub fn clear_uri_relative_filter_groups(&mut self) {
        self.uri_relative_filter_groups = None;
    }

    // ---- extras ----------------------------------------------------------------------------------

    pub fn add_extra_int(&mut self, name: &str, value: i32) {
        self.extras.get_or_insert_with(PersistableBundle::new).put_int(name, value);
    }
    pub fn extras(&self) -> Option<&PersistableBundle> {
        self.extras.as_ref()
    }
    pub fn set_extras(&mut self, e: Option<PersistableBundle>) {
        self.extras = e;
    }

    // ---- matching --------------------------------------------------------------------------------

    /// `matchAction(action)`: true if the filter lists `action`.
    pub fn match_action(&self, action: &str) -> bool {
        self.match_action_ex(Some(action), false, None)
    }

    /// The private overload (:872): wildcard action and an ignore list.
    fn match_action_ex(&self, action: Option<&str>, wildcard_supported: bool, ignore: Option<&[String]>) -> bool {
        if wildcard_supported && action == Some(WILDCARD) {
            return match ignore {
                None => !self.actions.is_empty(),
                Some(ignore) => {
                    if self.actions.len() > ignore.len() {
                        return true; // some actions are definitely not ignored
                    }
                    self.actions.iter().any(|a| !ignore.iter().any(|i| i == a))
                }
            };
        }
        if let (Some(ignore), Some(a)) = (ignore, action) {
            if ignore.iter().any(|i| i == a) {
                return false;
            }
        }
        action.is_some_and(|a| self.actions.contains(a))
    }

    /// `matchDataAuthority(data, wildcardSupported)`.
    pub fn match_data_authority(&self, data: Option<&Uri>, wildcard_supported: bool) -> i32 {
        let (Some(data), Some(auths)) = (data, &self.data_authorities) else { return NO_MATCH_DATA };
        for ae in auths {
            let m = ae.match_uri(data, wildcard_supported);
            if m >= 0 {
                return m;
            }
        }
        NO_MATCH_DATA
    }

    /// `matchData(type, scheme, data)`: a `MATCH_CATEGORY_*` + `MATCH_ADJUSTMENT_NORMAL`, or `NO_MATCH_TYPE` /
    /// `NO_MATCH_DATA`.
    pub fn match_data(&self, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>) -> i32 {
        self.match_data_ex(ty, scheme, data, false)
    }

    fn match_data_ex(&self, ty: Option<&str>, scheme: Option<&str>, data: Option<&Uri>, wildcard_supported: bool) -> i32 {
        let wildcard_with_mimegroups = wildcard_supported && self.count_mime_groups() != 0;
        let types = &self.data_types;
        let schemes = &self.data_schemes;
        let mut mtch = MATCH_CATEGORY_EMPTY;

        if !wildcard_with_mimegroups && types.is_none() && schemes.is_none() {
            return if ty.is_none() && data.is_none() { MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL } else { NO_MATCH_DATA };
        }

        if let Some(schemes) = schemes {
            let s = scheme.unwrap_or("");
            if schemes.iter().any(|x| x == s) || (wildcard_supported && scheme == Some(WILDCARD)) {
                mtch = MATCH_CATEGORY_SCHEME;
            } else {
                return NO_MATCH_DATA;
            }
            if self.data_scheme_specific_parts.is_some() {
                if let Some(d) = data {
                    mtch = if self.has_data_scheme_specific_part_str(d.scheme_specific_part().as_deref(), wildcard_supported) {
                        MATCH_CATEGORY_SCHEME_SPECIFIC_PART
                    } else {
                        NO_MATCH_DATA
                    };
                }
            }
            if mtch != MATCH_CATEGORY_SCHEME_SPECIFIC_PART {
                // If there isn't any matching ssp, we need to match an authority.
                if self.data_authorities.is_some() {
                    let auth_match = self.match_data_authority(data, wildcard_supported);
                    if auth_match >= 0 {
                        // Flags.relativeReferenceIntentFilters() on (see the module docs)
                        if self.data_paths.is_none() && self.uri_relative_filter_groups.is_none() {
                            mtch = auth_match;
                        } else if self.has_data_path_str(data.and_then(|d| d.path()).as_deref(), wildcard_supported)
                            || self.match_rel_ref_groups(data)
                        {
                            mtch = MATCH_CATEGORY_PATH;
                        } else {
                            return NO_MATCH_DATA;
                        }
                    } else {
                        return NO_MATCH_DATA;
                    }
                }
            }
            // If neither an ssp nor an authority matched, we're done.
            if mtch == NO_MATCH_DATA {
                return NO_MATCH_DATA;
            }
        } else {
            // Special case: match either an Intent with no data URI, or with a scheme: URI. This is a
            // convenience for the common case of data in a content provider, which is done by type.
            if let Some(s) = scheme {
                if !s.is_empty() && s != "content" && s != "file" && !(wildcard_supported && s == WILDCARD) {
                    return NO_MATCH_DATA;
                }
            }
        }

        if wildcard_with_mimegroups {
            return MATCH_CATEGORY_TYPE;
        } else if types.is_some() {
            if self.find_mime_type(ty) {
                mtch = MATCH_CATEGORY_TYPE;
            } else {
                return NO_MATCH_TYPE;
            }
        } else if ty.is_some() {
            // If no MIME types are specified, then we will only match against an Intent that does not have a MIME type.
            return NO_MATCH_TYPE;
        }
        mtch + MATCH_ADJUSTMENT_NORMAL
    }

    fn match_rel_ref_groups(&self, data: Option<&Uri>) -> bool {
        match (&self.uri_relative_filter_groups, data) {
            (Some(g), Some(d)) => UriRelativeFilterGroup::match_groups_to_uri(g, d),
            _ => false,
        }
    }

    /// `matchCategories(categories)`: `None` if every given category is in the filter, else the first one that is not.
    pub fn match_categories(&self, categories: Option<&[&str]>) -> Option<String> {
        let cats = categories?;
        match &self.categories {
            None => cats.first().map(|s| s.to_string()),
            Some(mine) => cats.iter().find(|c| !mine.iter().any(|m| m == *c)).map(|s| s.to_string()),
        }
    }

    /// `matchExtras` (:1941): the first key of the filter's extras that the intent's extras do not have
    /// with an equal value of the same type.
    fn match_extras(&self, extras: Option<&Bundle>) -> Option<String> {
        let mine = self.extras.as_ref()?;
        for key in mine.keys() {
            let Some(extras) = extras else { return Some(key) };
            let value = mine.get(&key);
            match (value, extras.get(&key)) {
                (Some(v), Some(o)) if !matches!(o, crate::value::Value::Null) && v == o => {}
                _ => return Some(key),
            }
        }
        None
    }

    /// The general `match(...)` (:2452): `NO_MATCH_ACTION`, a data/type error code, `NO_MATCH_CATEGORY`,
    /// `NO_MATCH_EXTRAS`, or the data match value (>= 0).
    #[allow(clippy::too_many_arguments)]
    pub fn match_all(
        &self,
        action: Option<&str>,
        ty: Option<&str>,
        scheme: Option<&str>,
        data: Option<&Uri>,
        categories: Option<&[&str]>,
        support_wildcards: bool,
        ignore_actions: Option<&[String]>,
        extras: Option<&Bundle>,
    ) -> i32 {
        if action.is_some() && !self.match_action_ex(action, support_wildcards, ignore_actions) {
            return NO_MATCH_ACTION;
        }
        let data_match = self.match_data_ex(ty, scheme, data, support_wildcards);
        if data_match < 0 {
            return data_match;
        }
        if self.match_categories(categories).is_some() {
            return NO_MATCH_CATEGORY;
        }
        if self.match_extras(extras).is_some() {
            return NO_MATCH_EXTRAS;
        }
        data_match
    }

    /// `match(action, type, scheme, data, categories, logTag)`.
    pub fn match_(
        &self,
        action: Option<&str>,
        ty: Option<&str>,
        scheme: Option<&str>,
        data: Option<&Uri>,
        categories: Option<&[&str]>,
    ) -> i32 {
        self.match_all(action, ty, scheme, data, categories, false, None, None)
    }

    /// `match(resolver, intent, resolve=false, tag)`: matches an intent by its own type.
    pub fn match_intent(&self, intent: &crate::intent::Intent) -> i32 {
        let cats: Vec<&str> = intent.categories().iter().collect();
        let scheme = intent.scheme();
        self.match_all(
            intent.action.as_deref(),
            intent.mime_type.as_deref(),
            scheme.as_deref(),
            intent.data.as_ref(),
            Some(&cats),
            false,
            None,
            intent.extras.as_ref(),
        )
    }

    /// `IntentFilter.filterEquals`.
    pub fn filter_equals(f1: &IntentFilter, f2: &IntentFilter) -> bool {
        f1.count_actions() == f2.count_actions()
            && f1.actions().all(|a| f2.has_action(a))
            && f1.count_categories() == f2.count_categories()
            && f1.categories().iter().all(|c| f2.has_category(c))
            && f1.count_data_types() == f2.count_data_types()
            && f1.data_types().unwrap_or(&[]).iter().all(|t| f2.has_exact_data_type(t))
            && f1.count_data_schemes() == f2.count_data_schemes()
            && f1.data_schemes().iter().all(|s| f2.has_data_scheme(s))
            && f1.count_data_authorities() == f2.count_data_authorities()
            && f1.data_authorities().iter().all(|a| f2.has_data_authority_entry(a))
            && f1.count_data_paths() == f2.count_data_paths()
            && f1.data_paths().iter().all(|p| f2.has_data_path_matcher(p))
            && f1.count_data_scheme_specific_parts() == f2.count_data_scheme_specific_parts()
            && f1.data_scheme_specific_parts().iter().all(|p| {
                // hasDataSchemeSpecificPart(PatternMatcher): same type and same pattern text
                f2.data_scheme_specific_parts()
                    .iter()
                    .any(|q| q.pattern_type() == p.pattern_type() && q.path() == p.path())
            })
    }
}

fn write_opt_list(p: &mut Parcel, l: &Option<Vec<String>>) {
    match l {
        Some(l) => {
            p.write_i32(1);
            write_string_list(p, Some(l));
        }
        None => p.write_i32(0),
    }
}

fn read_opt_list(p: &mut Parcel) -> PResult<Option<Vec<String>>> {
    if p.read_i32()? != 0 { Ok(Some(read_string_list(p)?.unwrap_or_default())) } else { Ok(None) }
}

fn write_list<T>(p: &mut Parcel, l: &Option<Vec<T>>, w: impl Fn(&T, &mut Parcel)) {
    match l {
        Some(l) => {
            p.write_i32(l.len() as i32);
            for x in l {
                w(x, p);
            }
        }
        None => p.write_i32(0),
    }
}

fn read_list<T>(p: &mut Parcel, min_size: usize, r: impl Fn(&mut Parcel) -> PResult<T>) -> PResult<Option<Vec<T>>> {
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(None);
    }
    if (n as usize) > p.data_avail() / min_size.max(4) {
        return Err(BAD_VALUE);
    }
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        v.push(r(p)?);
    }
    Ok(Some(v))
}

impl Parcelable for IntentFilter {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let actions: Vec<Option<String>> = self.actions.iter().map(|s| Some(s.to_string())).collect();
        p.write_string_array(Some(&actions));
        write_opt_list(p, &self.categories);
        write_opt_list(p, &self.data_schemes);
        write_opt_list(p, &self.static_data_types);
        write_opt_list(p, &self.data_types);
        write_opt_list(p, &self.mime_groups);
        write_list(p, &self.data_scheme_specific_parts, |x, p| x.write_to_parcel(p));
        write_list(p, &self.data_authorities, |x, p| x.write(p));
        write_list(p, &self.data_paths, |x, p| x.write_to_parcel(p));
        p.write_i32(self.priority);
        p.write_i32(self.has_static_partial_types as i32);
        p.write_i32(self.has_dynamic_partial_types as i32);
        p.write_i32(self.auto_verify() as i32);
        p.write_i32(self.instant_app_visibility);
        p.write_i32(self.order);
        match &self.extras {
            Some(e) => {
                p.write_i32(1);
                e.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        write_list(p, &self.uri_relative_filter_groups, |x, p| x.write(p));
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut f = IntentFilter::new();
        for a in read_string_list(p)?.unwrap_or_default() {
            f.actions.insert(&a);
        }
        f.categories = read_opt_list(p)?;
        f.data_schemes = read_opt_list(p)?;
        f.static_data_types = read_opt_list(p)?;
        f.data_types = read_opt_list(p)?;
        f.mime_groups = read_opt_list(p)?;
        f.data_scheme_specific_parts = read_list(p, 12, PatternMatcher::read_from_parcel)?;
        f.data_authorities = read_list(p, 16, AuthorityEntry::read)?;
        f.data_paths = read_list(p, 12, PatternMatcher::read_from_parcel)?;
        f.priority = p.read_i32()?;
        f.has_static_partial_types = p.read_i32()? > 0;
        f.has_dynamic_partial_types = p.read_i32()? > 0;
        f.set_auto_verify(p.read_i32()? > 0);
        f.instant_app_visibility = p.read_i32()?;
        f.order = p.read_i32()?;
        if p.read_i32()? != 0 {
            f.extras = Some(PersistableBundle::read_nullable(p).map_err(to_status)?.ok_or(UNEXPECTED_NULL)?);
        }
        f.uri_relative_filter_groups = read_list(p, 8, UriRelativeFilterGroup::read)?;
        Ok(f)
    }
}

impl NamedParcelable for IntentFilter {
    const CLASS_NAME: &'static str = "android.content.IntentFilter";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::*;

    fn roundtrip(f: &IntentFilter) -> IntentFilter {
        let mut p = Parcel::new();
        f.write_to_parcel(&mut p);
        p.rewind();
        let back = IntentFilter::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        back
    }

    fn w(words: &[i32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn empty_filter_golden() {
        // 1 (actions N=0) + 5 absent lists + ssp N + authorities N + paths N + 6 ints
        // (priority, static partial, dynamic partial, autoVerify, visibility, order) + extras flag + groups N = 17 words, all 0
        let mut p = Parcel::new();
        IntentFilter::new().write_to_parcel(&mut p);
        assert_eq!(p.data(), &w(&[0; 17])[..]);
        assert_eq!(p.data_size(), 17 * 4);
    }

    #[test]
    fn main_launcher_filter_golden() {
        let mut f = IntentFilter::with_action(ACTION_MAIN);
        f.add_category(CATEGORY_LAUNCHER);
        f.set_priority(5);
        let mut p = Parcel::new();
        f.write_to_parcel(&mut p);
        let d = p.data();
        assert_eq!(&d[..4], &1i32.to_le_bytes()); // one action
        // the action string "android.intent.action.MAIN" (26 units) -> 4 + (26+1)*2 padded to 56
        assert_eq!(&d[4..8], &26i32.to_le_bytes());
        let off = 8 + 56;
        assert_eq!(&d[off..off + 4], &1i32.to_le_bytes()); // categories present
        assert_eq!(&d[off + 4..off + 8], &1i32.to_le_bytes()); // list of one
        assert_eq!(roundtrip(&f), f);
    }

    #[test]
    fn full_roundtrip_with_all_parts() {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_action(ACTION_SEND);
        f.add_category(CATEGORY_DEFAULT);
        f.add_category(CATEGORY_BROWSABLE);
        f.add_data_scheme("https");
        f.add_data_scheme("http");
        f.add_data_authority("*.example.com", Some("8443")).unwrap();
        f.add_data_path("/docs/.*", PATTERN_ADVANCED_GLOB).unwrap();
        f.add_data_scheme_specific_part(PatternMatcher::new("ssp", PATTERN_PREFIX).unwrap());
        f.add_data_type("image/*").unwrap();
        f.add_data_type("text/plain").unwrap();
        f.add_dynamic_data_type("video/mp4").unwrap();
        f.add_mime_group("grp");
        f.set_priority(-3);
        f.set_order(7);
        f.set_auto_verify(true);
        f.set_visibility_to_instant_app(VISIBILITY_EXPLICIT);
        f.add_extra_int("e", 9);
        let mut g = UriRelativeFilterGroup::new(UriRelativeFilterGroup::ACTION_ALLOW);
        g.add_filter(UriRelativeFilter { uri_part: UriRelativeFilter::QUERY, pattern_type: PATTERN_PREFIX, filter: "a=".into() });
        f.add_uri_relative_filter_group(g);
        let back = roundtrip(&f);
        assert_eq!(back, f);
        assert!(back.auto_verify());
        assert_eq!(back.priority(), -3);
        assert_eq!(back.count_data_types(), 3);
    }

    #[test]
    fn actions_are_written_in_arrayset_hash_order() {
        let mut f = IntentFilter::new();
        f.add_action("zzz");
        f.add_action("a");
        f.add_action("mm");
        // hashes: a = 97, mm = 3504, zzz = 121146
        assert_eq!(f.actions().collect::<Vec<_>>(), vec!["a", "mm", "zzz"]);
        let mut p = Parcel::new();
        f.write_to_parcel(&mut p);
        assert_eq!(&p.data()[4..8], &1i32.to_le_bytes()); // "a" first
    }

    #[test]
    fn only_the_auto_verify_bit_travels() {
        let mut f = IntentFilter::new();
        f.set_verified(true);
        f.set_auto_verify(true);
        let back = roundtrip(&f);
        assert!(back.auto_verify());
        assert!(!back.is_verified());
    }

    // ---- matching ----------------------------------------------------------------------------

    fn view_http_filter() -> IntentFilter {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_category(CATEGORY_DEFAULT);
        f.add_category(CATEGORY_BROWSABLE);
        f.add_data_scheme("http");
        f.add_data_scheme("https");
        f.add_data_authority("example.com", None).unwrap();
        f
    }

    #[test]
    fn data_match_scheme_host_and_adjustment() {
        let f = view_http_filter();
        let u = Uri::parse("https://example.com/x");
        let m = f.match_data(None, Some("https"), Some(&u));
        assert_eq!(m, MATCH_CATEGORY_HOST + MATCH_ADJUSTMENT_NORMAL);
        let other = Uri::parse("https://other.org/x");
        assert_eq!(f.match_data(None, Some("https"), Some(&other)), NO_MATCH_DATA);
        assert_eq!(f.match_data(None, Some("ftp"), Some(&u)), NO_MATCH_DATA);
        assert_eq!(f.match_data(Some("text/plain"), Some("https"), Some(&u)), NO_MATCH_TYPE);
    }

    #[test]
    fn host_match_ignores_case_and_wildcards() {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_data_scheme("http");
        f.add_data_authority("*.Example.com", None).unwrap();
        let ok = Uri::parse("http://www.example.COM/");
        assert_eq!(f.match_data(None, Some("http"), Some(&ok)), MATCH_CATEGORY_HOST + MATCH_ADJUSTMENT_NORMAL);
        let bad = Uri::parse("http://example.org/");
        assert_eq!(f.match_data(None, Some("http"), Some(&bad)), NO_MATCH_DATA);
    }

    #[test]
    fn port_and_path_categories() {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_data_scheme("http");
        f.add_data_authority("h", Some("8080")).unwrap();
        let u = Uri::parse("http://h:8080/p");
        assert_eq!(f.match_data(None, Some("http"), Some(&u)), MATCH_CATEGORY_PORT + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.match_data(None, Some("http"), Some(&Uri::parse("http://h:81/p"))), NO_MATCH_DATA);
        f.add_data_path("/p", PATTERN_LITERAL).unwrap();
        assert_eq!(f.match_data(None, Some("http"), Some(&u)), MATCH_CATEGORY_PATH + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.match_data(None, Some("http"), Some(&Uri::parse("http://h:8080/q"))), NO_MATCH_DATA);
    }

    #[test]
    fn scheme_specific_part_match() {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_data_scheme("tel");
        f.add_data_scheme_specific_part(PatternMatcher::new("+1", PATTERN_PREFIX).unwrap());
        assert_eq!(
            f.match_data(None, Some("tel"), Some(&Uri::parse("tel:+1555"))),
            MATCH_CATEGORY_SCHEME_SPECIFIC_PART + MATCH_ADJUSTMENT_NORMAL
        );
        assert_eq!(f.match_data(None, Some("tel"), Some(&Uri::parse("tel:+4455"))), NO_MATCH_DATA);
    }

    #[test]
    fn no_data_filter_matches_only_dataless_intents_and_content_file() {
        let f = IntentFilter::with_action(ACTION_MAIN);
        assert_eq!(f.match_data(None, None, None), MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL);
        let u = Uri::parse("http://x/");
        assert_eq!(f.match_data(None, Some("http"), Some(&u)), NO_MATCH_DATA);
        assert_eq!(f.match_data(Some("a/b"), None, None), NO_MATCH_DATA);
        // a type-only filter also accepts content: and file: URIs (the "convenience" special case)
        let mut t = IntentFilter::with_action(ACTION_VIEW);
        t.add_data_type("image/png").unwrap();
        let c = Uri::parse("content://x/1");
        assert_eq!(t.match_data(Some("image/png"), Some("content"), Some(&c)), MATCH_CATEGORY_TYPE + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(t.match_data(Some("image/png"), Some("http"), Some(&u)), NO_MATCH_DATA);
    }

    #[test]
    fn mime_type_matching_rules() {
        let mut f = IntentFilter::with_action(ACTION_SEND);
        f.add_data_type("image/*").unwrap(); // stored as the partial type "image"
        assert_eq!(f.data_types().unwrap(), &["image".to_string()]);
        assert!(f.has_data_type("image/png"));
        assert!(f.has_data_type("image/*"));
        assert!(f.has_data_type("*/*"));
        assert!(!f.has_data_type("text/plain"));
        let mut g = IntentFilter::with_action(ACTION_SEND);
        g.add_data_type("text/plain").unwrap();
        assert!(g.has_data_type("text/*")); // an intent's partial type matches a filter's exact types
        assert!(!g.has_data_type("image/*"));
        assert!(g.add_data_type("bogus").is_err());
        assert!(g.add_data_type("/x").is_err());
    }

    #[test]
    fn match_all_reports_the_first_failure() {
        let f = view_http_filter();
        let u = Uri::parse("https://example.com/");
        let cats = ["android.intent.category.DEFAULT"];
        assert!(f.match_(Some(ACTION_VIEW), None, Some("https"), Some(&u), Some(&cats)) >= 0);
        assert_eq!(f.match_(Some(ACTION_SEND), None, Some("https"), Some(&u), Some(&cats)), NO_MATCH_ACTION);
        assert_eq!(f.match_(Some(ACTION_VIEW), None, Some("ftp"), Some(&u), Some(&cats)), NO_MATCH_DATA);
        let bad_cat = ["x.y.CAT"];
        assert_eq!(f.match_(Some(ACTION_VIEW), None, Some("https"), Some(&u), Some(&bad_cat)), NO_MATCH_CATEGORY);
        // action null matches any action
        assert!(f.match_(None, None, Some("https"), Some(&u), None) >= 0);
    }

    #[test]
    fn match_categories_semantics() {
        let mut f = IntentFilter::with_action(ACTION_MAIN);
        assert_eq!(f.match_categories(None), None);
        assert_eq!(f.match_categories(Some(&["a"])), Some("a".to_string()), "a filter with no categories rejects any");
        assert_eq!(f.match_categories(Some(&[])), None);
        f.add_category("a");
        assert_eq!(f.match_categories(Some(&["a"])), None);
        assert_eq!(f.match_categories(Some(&["a", "b"])), Some("b".to_string()));
    }

    #[test]
    fn extras_must_match() {
        let mut f = IntentFilter::with_action(ACTION_MAIN);
        f.add_extra_int("k", 3);
        let mut ok = Bundle::new();
        ok.put_int("k", 3);
        let mut wrong_type = Bundle::new();
        wrong_type.put_long("k", 3);
        assert_eq!(f.match_all(Some(ACTION_MAIN), None, None, None, None, false, None, Some(&ok)), MATCH_CATEGORY_EMPTY + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.match_all(Some(ACTION_MAIN), None, None, None, None, false, None, Some(&wrong_type)), NO_MATCH_EXTRAS);
        assert_eq!(f.match_all(Some(ACTION_MAIN), None, None, None, None, false, None, None), NO_MATCH_EXTRAS);
    }

    #[test]
    fn wildcard_actions_and_ignore_list() {
        let f = IntentFilter::with_action(ACTION_VIEW);
        assert!(f.match_all(Some("*"), None, None, None, None, true, None, None) >= 0);
        let ignore = vec![ACTION_VIEW.to_string()];
        assert_eq!(f.match_all(Some("*"), None, None, None, None, true, Some(&ignore), None), NO_MATCH_ACTION);
        assert_eq!(f.match_all(Some(ACTION_VIEW), None, None, None, None, false, Some(&ignore), None), NO_MATCH_ACTION);
    }

    #[test]
    fn relative_reference_groups_decide_path_matching() {
        let mut f = IntentFilter::with_action(ACTION_VIEW);
        f.add_data_scheme("https");
        f.add_data_authority("h", None).unwrap();
        let mut g = UriRelativeFilterGroup::new(UriRelativeFilterGroup::ACTION_ALLOW);
        g.add_filter(UriRelativeFilter { uri_part: UriRelativeFilter::PATH, pattern_type: PATTERN_PREFIX, filter: "/a".into() });
        g.add_filter(UriRelativeFilter { uri_part: UriRelativeFilter::QUERY, pattern_type: PATTERN_LITERAL, filter: "x=1".into() });
        f.add_uri_relative_filter_group(g);
        let yes = Uri::parse("https://h/a/b?y=2&x=1");
        let no = Uri::parse("https://h/a/b?y=2");
        assert_eq!(f.match_data(None, Some("https"), Some(&yes)), MATCH_CATEGORY_PATH + MATCH_ADJUSTMENT_NORMAL);
        assert_eq!(f.match_data(None, Some("https"), Some(&no)), NO_MATCH_DATA);
    }

    #[test]
    fn handles_web_uris_rules() {
        let f = view_http_filter();
        assert!(f.handles_web_uris(true));
        assert!(f.handles_web_uris(false));
        let mut g = view_http_filter();
        g.add_data_scheme("myapp");
        assert!(!g.handles_web_uris(true));
        assert!(g.handles_web_uris(false));
        assert!(!IntentFilter::with_action(ACTION_VIEW).handles_web_uris(false));
    }

    #[test]
    fn filter_equals_ignores_order() {
        let mut a = IntentFilter::with_action(ACTION_VIEW);
        a.add_category("x");
        a.add_category("y");
        let mut b = IntentFilter::with_action(ACTION_VIEW);
        b.add_category("y");
        b.add_category("x");
        assert!(IntentFilter::filter_equals(&a, &b));
        b.add_category("z");
        assert!(!IntentFilter::filter_equals(&a, &b));
    }
}
