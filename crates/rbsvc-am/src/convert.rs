//! Conversions between the wire parcelables (`rbabi-*`) and the reduced types the cores (`rbproc`, `rbbcast`)
//! model. The cores carry `handle`s / `cookie`s where the full parcelable is needed again; the stores that resolve
//! them are in [`crate::stores`].

use std::collections::BTreeSet;

use rbabi_app::{ActivityInfo, ApplicationInfo, ProviderInfo, ServiceInfo};
use rbabi_intent::{Bundle, ComponentName, Intent, IntentFilter, Uri, Value};
use rbbcast as bc;
use rbproc as pm;

/// FNV-1a over `parts`, separated: stable keys for the info stores.
pub fn key_of(kind: u8, parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    eat(kind);
    for p in parts {
        for b in p.bytes() {
            eat(b);
        }
        eat(0xff);
    }
    // keep clear of 0 (handles of 0 mean "none" in the cores' fixtures)
    h | 1
}

pub fn user_of(uid: i32) -> i32 {
    uid / 100_000
}

/// `ApplicationInfo` -> `rbproc::AppInfo` (`handle` = key of the full parcelable in the store).
pub fn app_info(a: &ApplicationInfo, handle: u64) -> pm::AppInfo {
    let package = a.item.package_name.clone().unwrap_or_default();
    let mut c = pm::AppInfo::new(&package, a.uid);
    c.process_name = a.process_name.clone().unwrap_or_else(|| package.clone());
    c.target_sdk_version = a.target_sdk_version;
    c.flags = a.flags;
    if let Some(d) = &a.data_dir {
        c.data_dir = d.clone();
    }
    if let Some(s) = &a.se_info {
        c.se_info = s.clone();
    }
    c.primary_cpu_abi = a.primary_cpu_abi.clone();
    c.native_library_dir = a.native_library_dir.clone().unwrap_or_default();
    c.long_version_code = a.long_version_code;
    // ApplicationInfo.PRIVATE_FLAG_EXT_PROFILEABLE = 1 << 0? (not set by us): left false unless the PM says so.
    if a.hidden_api_policy >= 0 {
        c.hidden_api_policy = a.hidden_api_policy;
    }
    c.handle = handle;
    c
}

pub fn service_info(s: &ServiceInfo, app: pm::AppInfo, handle: u64) -> pm::ServiceInfo {
    let item = &s.component.item;
    let package = item.package_name.clone().unwrap_or_else(|| app.package_name.clone());
    let class = item.name.clone().unwrap_or_default();
    pm::ServiceInfo {
        name: pm::ComponentName::new(&package, &class),
        process_name: s.component.process_name.clone().unwrap_or_else(|| app.process_name.clone()),
        app,
        flags: s.flags,
        exported: s.component.exported,
        permission: s.permission.clone(),
        foreground_service_type: s.foreground_service_type,
        handle,
    }
}

pub fn provider_info(p: &ProviderInfo, app: pm::AppInfo, handle: u64) -> pm::ProviderInfo {
    let item = &p.component.item;
    let package = item.package_name.clone().unwrap_or_else(|| app.package_name.clone());
    let class = item.name.clone().unwrap_or_default();
    pm::ProviderInfo {
        name: pm::ComponentName::new(&package, &class),
        process_name: p.component.process_name.clone().unwrap_or_else(|| app.process_name.clone()),
        app,
        authority: p.authority.clone().unwrap_or_default(),
        multiprocess: p.multiprocess,
        exported: p.component.exported,
        init_order: p.init_order,
        flags: p.flags,
        handle,
    }
}

// ---- ComponentName ---------------------------------------------------------------------------------

pub fn comp_to_wire(c: &pm::ComponentName) -> ComponentName {
    ComponentName::new(c.package.clone(), c.class.clone())
}

pub fn comp_from_wire(c: &ComponentName) -> pm::ComponentName {
    pm::ComponentName::new(c.package_name(), c.class_name())
}

pub fn bc_comp_from_wire(c: &ComponentName) -> bc::ComponentName {
    bc::ComponentName::new(c.package_name(), c.class_name())
}

pub fn bc_comp_to_wire(c: &bc::ComponentName) -> ComponentName {
    ComponentName::new(c.package.clone(), c.class.clone())
}

// ---- Intent ------------------------------------------------------------------------------------------

/// `Intent.FilterComparison` identity: action, data, type, identifier, package, component, categories.
pub fn filter_key(i: &Intent, resolved_type: Option<&str>) -> String {
    let mut cats: Vec<&str> = i.categories().iter().collect();
    cats.sort_unstable();
    format!(
        "{}|{}|{}|{}|{}|{}|{}",
        i.action.as_deref().unwrap_or(""),
        i.data.as_ref().map(|d| d.to_string()).unwrap_or_default(),
        i.mime_type.as_deref().or(resolved_type).unwrap_or(""),
        i.identifier.as_deref().unwrap_or(""),
        i.package.as_deref().unwrap_or(""),
        i.component.as_ref().map(|c| c.flatten_to_string()).unwrap_or_default(),
        cats.join(",")
    )
}

fn value_to_bc(v: &Value) -> Option<bc::Value> {
    Some(match v {
        Value::Boolean(b) => bc::Value::Bool(*b),
        Value::Int(i) => bc::Value::Int(*i),
        Value::Long(l) => bc::Value::Long(*l),
        Value::String(s) | Value::CharSequence(s) => bc::Value::Str(s.clone()),
        Value::StringArray(a) => bc::Value::StrArray(a.iter().map(|s| s.clone().unwrap_or_default()).collect()),
        Value::IntArray(a) => bc::Value::IntArray(a.clone()),
        Value::ByteArray(b) => bc::Value::Bytes(b.clone()),
        _ => return None,
    })
}

/// The part of an Intent the broadcast core reads (the full Intent travels by `cookie`).
pub fn intent_to_bc(i: &Intent, cookie: u64) -> bc::Intent {
    let mut out = bc::Intent {
        action: i.action.clone(),
        data: i.data.as_ref().map(|u| bc::Uri::parse(&u.to_string())),
        mime_type: i.mime_type.clone(),
        categories: i.categories().iter().map(String::from).collect::<BTreeSet<_>>(),
        component: i.component.as_ref().map(bc_comp_from_wire),
        package: i.package.clone(),
        identifier: i.identifier.clone(),
        flags: i.flags as u32,
        extras: bc::Bundle::new(),
        cookie,
    };
    if let Some(ex) = &i.extras {
        for k in ex.keys() {
            if let Some(v) = ex.get(&k).and_then(value_to_bc) {
                out.extras.insert(k, v);
            }
        }
    }
    out
}

/// The wire Intent a delivery carries: the original (by cookie) with the fields the core may have changed
/// (flags, component, package) applied.
pub fn intent_apply_core(orig: &Intent, core: &bc::Intent) -> Intent {
    let mut i = orig.clone();
    i.flags = core.flags as i32;
    i.component = core.component.as_ref().map(bc_comp_to_wire);
    if core.package != i.package {
        i.package = core.package.clone();
    }
    i
}

/// A wire Intent rebuilt from the core's view alone (used when the original is gone from the store).
pub fn intent_from_bc(c: &bc::Intent) -> Intent {
    let mut i = Intent::new();
    i.action = c.action.clone();
    if let Some(d) = &c.data {
        i.data = Some(Uri::parse(&d.raw));
    }
    i.mime_type = c.mime_type.clone();
    i.identifier = c.identifier.clone();
    i.package = c.package.clone();
    i.component = c.component.as_ref().map(bc_comp_to_wire);
    i.flags = c.flags as i32;
    for cat in &c.categories {
        i.add_category(cat);
    }
    let ex = i.extras_mut();
    for (k, v) in &c.extras {
        match v {
            bc::Value::Bool(b) => ex.put(k.clone(), Value::Boolean(*b)),
            bc::Value::Int(n) => ex.put(k.clone(), Value::Int(*n)),
            bc::Value::Long(n) => ex.put(k.clone(), Value::Long(*n)),
            bc::Value::Str(s) => ex.put(k.clone(), Value::String(s.clone())),
            bc::Value::StrArray(a) => ex.put(k.clone(), Value::StringArray(a.iter().cloned().map(Some).collect())),
            bc::Value::IntArray(a) => ex.put(k.clone(), Value::IntArray(a.clone())),
            bc::Value::Bytes(b) => ex.put(k.clone(), Value::ByteArray(b.clone())),
            bc::Value::Opaque(_) => ex,
        };
    }
    i
}

// ---- IntentFilter -----------------------------------------------------------------------------------------

fn pattern_to_bc(p: &rbabi_intent::PatternMatcher) -> bc::PatternMatcher {
    let s = p.path().unwrap_or("");
    match p.pattern_type() {
        0 => bc::PatternMatcher::literal(s),
        1 => bc::PatternMatcher::prefix(s),
        2 => bc::PatternMatcher::glob(s),
        3 => bc::PatternMatcher::advanced(s),
        _ => bc::PatternMatcher::suffix(s),
    }
}

pub fn filter_to_bc(f: &IntentFilter) -> bc::Filter {
    let mut o = bc::Filter::new();
    for a in f.actions() {
        o = o.action(a);
    }
    for c in f.categories() {
        o = o.category(c);
    }
    for s in f.data_schemes() {
        o = o.scheme(s);
    }
    for p in f.data_scheme_specific_parts() {
        o = o.ssp(pattern_to_bc(p));
    }
    for a in f.data_authorities() {
        let port = a.port();
        let host = if a.is_wild() { format!("*{}", a.host()) } else { a.host().to_string() };
        o = o.authority(&host, if port >= 0 { Some(port) } else { None });
    }
    for p in f.data_paths() {
        o = o.path(pattern_to_bc(p));
    }
    if let Some(ts) = f.data_types() {
        for t in ts {
            o = o.data_type(t);
        }
    }
    o = o.priority(f.priority());
    o.auto_verify = f.auto_verify();
    o
}

fn pattern_from_bc(p: &bc::PatternMatcher) -> Option<rbabi_intent::PatternMatcher> {
    let ty = match p.ty {
        bc::PatternType::Literal => 0,
        bc::PatternType::Prefix => 1,
        bc::PatternType::SimpleGlob => 2,
        bc::PatternType::AdvancedGlob => 3,
        bc::PatternType::Suffix => 4,
    };
    rbabi_intent::PatternMatcher::new(&p.pattern, ty).ok()
}

/// A wire `IntentFilter` from the core's (for `getRegisteredIntentFilters`, when the original is not kept).
pub fn filter_from_bc(f: &bc::Filter) -> IntentFilter {
    let mut o = IntentFilter::new();
    for a in &f.actions {
        o.add_action(a);
    }
    for c in &f.categories {
        o.add_category(c);
    }
    for s in &f.schemes {
        o.add_data_scheme(s);
    }
    for p in &f.scheme_specific_parts {
        if let Some(p) = pattern_from_bc(p) {
            o.add_data_scheme_specific_part(p);
        }
    }
    for p in &f.paths {
        if let Some(p) = pattern_from_bc(p) {
            o.add_data_path_matcher(p);
        }
    }
    o.set_priority(f.priority);
    o
}

// ---- Bundle (result extras) -----------------------------------------------------------------------------------

/// Key under which a wire `Bundle` rides inside a core `Bundle`: `Opaque(handle)`.
pub const BUNDLE_KEY: &str = "\u{0}rb.bundle";

pub fn bundle_to_bc(handle: Option<u64>) -> Option<bc::Bundle> {
    handle.map(|h| {
        let mut b = bc::Bundle::new();
        b.insert(BUNDLE_KEY.to_string(), bc::Value::Opaque(h));
        b
    })
}

pub fn bundle_handle(b: &Option<bc::Bundle>) -> Option<u64> {
    match b.as_ref()?.get(BUNDLE_KEY)? {
        bc::Value::Opaque(h) => Some(*h),
        _ => None,
    }
}

// ---- manifest receivers ------------------------------------------------------------------------------------------

/// `ActivityInfo.FLAG_SINGLE_USER`, `FLAG_VISIBLE_TO_INSTANT_APP`.
const ACTIVITY_FLAG_SINGLE_USER: i32 = 0x4000_0000;
const ACTIVITY_FLAG_VISIBLE_TO_INSTANT_APP: i32 = 0x0010_0000;

pub fn receiver_info(a: &ActivityInfo, filters: &[IntentFilter], user: i32) -> bc::ReceiverInfo {
    let item = &a.component.item;
    let app = &a.component.application_info;
    let package = item.package_name.clone().or_else(|| app.item.package_name.clone()).unwrap_or_default();
    let class = item.name.clone().unwrap_or_default();
    let mut r = bc::ReceiverInfo::new(&package, &class, if a.component.application_info.uid != 0 { app.uid } else { user * 100_000 });
    r.process_name = a.component.process_name.clone().or_else(|| app.process_name.clone()).unwrap_or_else(|| package.clone());
    r.exported = a.component.exported;
    r.permission = a.permission.clone();
    r.enabled = a.component.enabled && app.enabled;
    r.direct_boot_aware = a.component.direct_boot_aware;
    r.target_sdk = app.target_sdk_version;
    r.system_app = app.flags & pm::APP_FLAG_SYSTEM != 0;
    r.single_user = a.flags & ACTIVITY_FLAG_SINGLE_USER != 0;
    r.visible_to_instant_app = a.flags & ACTIVITY_FLAG_VISIBLE_TO_INSTANT_APP != 0;
    r.attribution_tags = a
        .component
        .attribution_tags
        .as_ref()
        .map(|t| t.iter().flatten().cloned().collect())
        .unwrap_or_default();
    r.version_code = app.long_version_code;
    r.filters = filters.iter().map(filter_to_bc).collect();
    r
}

/// Bundle helper for tests and delivery: `Bundle` with one string.
pub fn bundle_with(k: &str, v: &str) -> Bundle {
    let mut b = Bundle::new();
    b.put(k, Value::String(v.to_string()));
    b
}
