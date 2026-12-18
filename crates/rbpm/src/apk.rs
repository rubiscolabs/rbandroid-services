//! `RbapkSource`: the production [`PackageSource`], parsing real APKs with the `rbapk` crate and converting its
//! `ApkManifest` into the core's [`ParsedPackage`]. Signature verification is `rbapk::sign` (v1/v2/v3/v3.1);
//! a package that fails verification is rejected with `INSTALL_PARSE_FAILED_NO_CERTIFICATES` (unless the scan is
//! of a system partition, `ParseFlags::skip_verify`, where the certificates are taken as they are).

use crate::consts::*;
use crate::intent::{AuthorityEntry, Intent, IntentFilter, PatternMatcher, Uri};
use crate::model::*;
use crate::signing::{scheme, Cert, SigningDetails};
use rbapk::manifest as mf;
use rbapk::{Apk, ApkManifest, Config as ResConfig, ResourceSet, Scheme, Value};
use std::path::Path;

/// Parses APK files from the real file system.
#[derive(Debug, Clone, Default)]
pub struct RbapkSource;

impl RbapkSource {
    pub fn new() -> RbapkSource {
        RbapkSource
    }
}

fn perr(code: i32, e: impl std::fmt::Display) -> ParseError {
    ParseError::new(code, &e.to_string())
}

fn res_id(v: &Option<Value>) -> i32 {
    v.as_ref().and_then(|v| v.as_reference()).unwrap_or(0) as i32
}

fn literal(v: &Option<Value>) -> Option<String> {
    v.as_ref().and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// Final value of a manifest attribute: references resolved through `resources.arsc` (`TypedArray` does the same).
fn resolve(apk: &Apk, cfg: &ResConfig, v: &Value) -> Value {
    if v.is_reference() {
        if let Ok(Some(t)) = apk.resources() {
            if let Some(r) = ResourceSet::single(t).resolve_value(v, cfg, 0) {
                return r;
            }
        }
    }
    v.clone()
}

/// `ParsingPackageUtils.parseMetaData` -> `Bundle` entry: `android:resource` -> the resource id as an int;
/// `android:value` string / boolean / int-like (int, hex, colour) / float; anything else is dropped.
fn convert_meta(m: &mf::MetaData, apk: &Apk, cfg: &ResConfig) -> Option<MetaData> {
    if let Some(id) = m.resource.as_ref().and_then(|v| v.as_reference()) {
        return Some(MetaData::int(&m.name, id as i32));
    }
    let v = resolve(apk, cfg, m.value.as_ref()?);
    let value = match v {
        Value::String(s) => MetaValue::Str(s),
        Value::Bool(b) => MetaValue::Bool(b),
        Value::Int(i) => MetaValue::Int(i),
        Value::Hex(h) => MetaValue::Int(h as i32),
        Value::Color(_, c) => MetaValue::Int(c as i32),
        Value::Float(f) => MetaValue::Float(f),
        _ => return None,
    };
    Some(MetaData { name: m.name.clone(), value })
}

fn attr_res<T: mf::HasAttributes>(o: &T, name: &str) -> i32 {
    o.attr(name).and_then(|v| v.as_reference()).unwrap_or(0) as i32
}

fn signing_of(apk: &Apk, skip_verify: bool) -> Result<SigningDetails, ParseError> {
    let info = apk.signatures();
    if info.signers.is_empty() {
        return Ok(SigningDetails::unknown());
    }
    if !skip_verify && !info.verified {
        return Err(ParseError::new(INSTALL_PARSE_FAILED_NO_CERTIFICATES, &format!("Failed to collect certificates: {}", info.errors.join("; "))));
    }
    let signatures: Vec<Vec<u8>> = info.signers.iter().filter_map(|c| c.first().cloned()).collect();
    let newest = info.schemes.iter().copied().max();
    let scheme_version = match newest {
        Some(Scheme::V1) => scheme::JAR,
        Some(Scheme::V2) => scheme::SIGNING_BLOCK_V2,
        Some(Scheme::V3) => scheme::SIGNING_BLOCK_V3,
        Some(Scheme::V31) => scheme::SIGNING_BLOCK_V31,
        None => scheme::UNKNOWN,
    };
    // proof of rotation: only single-signer packages can have a lineage
    let mut past = vec![];
    if signatures.len() == 1 {
        for r in info.results.iter().rev() {
            if let Some(s) = r.signers.first() {
                if s.lineage.len() >= 2 {
                    for (i, c) in s.lineage.iter().enumerate() {
                        past.push(Cert { der: c.clone(), flags: s.lineage_flags.get(i).copied().unwrap_or(crate::signing::cap::ALL as u32) as i32 });
                    }
                    break;
                }
            }
        }
    }
    Ok(SigningDetails { signatures, scheme_version, past })
}

fn convert_filter(f: &mf::IntentFilter) -> IntentFilter {
    let mut o = IntentFilter::new();
    for a in &f.actions {
        o = o.action(a);
    }
    for c in &f.categories {
        o = o.category(c);
    }
    for d in &f.data {
        if let Some(s) = &d.scheme {
            if !o.schemes.contains(s) {
                o.schemes.push(s.clone());
            }
        }
        if let Some(h) = &d.host {
            let ae = AuthorityEntry::new(h, d.port.as_deref());
            if !o.authorities.contains(&ae) {
                o.authorities.push(ae);
            }
        }
        let mut path = |p: &Option<String>, kind: i32| {
            if let Some(p) = p {
                o.paths.push(PatternMatcher::new(p, kind));
            }
        };
        path(&d.path, crate::intent::PATTERN_LITERAL);
        path(&d.path_prefix, crate::intent::PATTERN_PREFIX);
        path(&d.path_pattern, crate::intent::PATTERN_SIMPLE_GLOB);
        path(&d.path_advanced_pattern, crate::intent::PATTERN_ADVANCED_GLOB);
        path(&d.path_suffix, crate::intent::PATTERN_SUFFIX);
        let mut ssp = |p: &Option<String>, kind: i32| {
            if let Some(p) = p {
                o.ssps.push(PatternMatcher::new(p, kind));
            }
        };
        ssp(&d.ssp, crate::intent::PATTERN_LITERAL);
        ssp(&d.ssp_prefix, crate::intent::PATTERN_PREFIX);
        ssp(&d.ssp_pattern, crate::intent::PATTERN_SIMPLE_GLOB);
        ssp(&d.ssp_advanced_pattern, crate::intent::PATTERN_ADVANCED_GLOB);
        if let Some(t) = &d.mime_type {
            if !o.types.contains(t) {
                o.types.push(t.clone());
            }
        }
    }
    o.priority = f.priority;
    o.order = f.order;
    o.auto_verify = f.auto_verify;
    o.visible_to_instant_app = f.visible_to_instant_apps;
    if let Some(Value::String(s)) = &f.label {
        o.non_localized_label = Some(s.clone());
    }
    o.label_res = res_id(&f.label);
    o.icon = res_id(&f.icon);
    o
}

/// A `<queries><intent>` element as an `Intent` (`ParsedIntentInfoUtils` for queries).
fn convert_query_intent(f: &mf::IntentFilter) -> Intent {
    let mut i = Intent { action: f.actions.first().cloned(), ..Default::default() };
    for c in &f.categories {
        i.categories.insert(c.clone());
    }
    if let Some(d) = f.data.first() {
        if let Some(s) = &d.scheme {
            let host = d.host.clone().unwrap_or_default();
            let port = d.port.as_ref().map(|p| format!(":{p}")).unwrap_or_default();
            let path = d.path.clone().or(d.path_prefix.clone()).or(d.path_pattern.clone()).or(d.path_advanced_pattern.clone()).unwrap_or_default();
            let raw = if host.is_empty() { format!("{s}:") } else { format!("{s}://{host}{port}{path}") };
            i.data = Some(Uri::parse(&raw));
        }
        i.type_ = d.mime_type.clone();
    }
    i
}

fn convert_component(c: &mf::Component, app_process: &str, extra_flags: u32, apk: &Apk, cfg: &ResConfig) -> Component {
    let mut o = Component::new(&c.name);
    o.enabled = c.enabled;
    o.exported = c.exported;
    o.process_name = if c.process_name == app_process { None } else { Some(c.process_name.clone()) };
    o.permission = c.permission.clone();
    o.direct_boot_aware = c.direct_boot_aware;
    o.split_name = c.split_name.clone();
    o.flags = extra_flags;
    o.non_localized_label = literal(&c.label);
    o.label_res = res_id(&c.label);
    o.icon = res_id(&c.icon);
    o.logo = res_id(&c.logo);
    o.banner = res_id(&c.banner);
    o.description_res = res_id(&c.description);
    o.attribution_tags = mf::HasAttributes::attr_str(c, "attributionTags").map(String::from);
    o.intent_filters = c.intent_filters.iter().map(convert_filter).collect();
    o.meta_data = c.meta_data.iter().filter_map(|m| convert_meta(m, apk, cfg)).collect();
    o
}

fn activity_flags(a: &mf::Activity) -> u32 {
    let b = |c: bool, f: u32| if c { f } else { 0 };
    b(a.multiprocess, ACTIVITY_FLAG_MULTIPROCESS)
        | b(a.finish_on_task_launch, ACTIVITY_FLAG_FINISH_ON_TASK_LAUNCH)
        | b(a.clear_task_on_launch, ACTIVITY_FLAG_CLEAR_TASK_ON_LAUNCH)
        | b(a.always_retain_task_state, ACTIVITY_FLAG_ALWAYS_RETAIN_TASK_STATE)
        | b(a.state_not_needed, ACTIVITY_FLAG_STATE_NOT_NEEDED)
        | b(a.exclude_from_recents, ACTIVITY_FLAG_EXCLUDE_FROM_RECENTS)
        | b(a.allow_task_reparenting.unwrap_or(false), ACTIVITY_FLAG_ALLOW_TASK_REPARENTING)
        | b(a.no_history, ACTIVITY_FLAG_NO_HISTORY)
        | b(a.hardware_accelerated.unwrap_or(true), ACTIVITY_FLAG_HARDWARE_ACCELERATED)
        | b(a.show_for_all_users, ACTIVITY_FLAG_SHOW_FOR_ALL_USERS)
        | b(a.immersive, ACTIVITY_FLAG_IMMERSIVE)
        | b(a.supports_picture_in_picture, ACTIVITY_FLAG_SUPPORTS_PICTURE_IN_PICTURE)
        | b(a.show_when_locked, ACTIVITY_FLAG_SHOW_WHEN_LOCKED)
        | b(a.turn_screen_on, ACTIVITY_FLAG_TURN_SCREEN_ON)
        | b(a.allow_embedded, ACTIVITY_FLAG_ALLOW_EMBEDDED)
}

/// `ParsedActivityUtils.getActivityResizeMode`.
fn resize_mode(m: &ApkManifest, a: &mf::Activity) -> i32 {
    if let Some(b) = a.resizeable_activity.or(m.application.resizeable_activity) {
        return if b { 2 } else { 0 };
    }
    if m.target_sdk() >= SDK_N {
        return 1; // RESIZE_MODE_RESIZEABLE_VIA_SDK_VERSION
    }
    match a.screen_orientation {
        1 | 7 | 9 | 12 => 6,
        0 | 6 | 8 | 11 => 5,
        14 => 7,
        _ => 4,
    }
}

/// `<layout>`: dimensions are converted to pixels with `density` dpi, fractions stay fractions.
fn convert_window_layout(l: &mf::WindowLayout, density: i32) -> WindowLayout {
    let dim = |v: &Option<Value>| -> (i32, f32) {
        match v {
            Some(v @ Value::Fraction(_)) => (-1, v.complex_value().unwrap_or(-1.0)),
            Some(v @ Value::Dimension(d)) => {
                let x = v.complex_value().unwrap_or(0.0);
                let px = match d & 0xf {
                    0 => x,
                    1 | 2 => x * density as f32 / 160.0,
                    3 => x * density as f32 / 72.0,
                    4 => x * density as f32,
                    5 => x * density as f32 / 25.4,
                    _ => x,
                };
                (px.round() as i32, -1.0)
            }
            _ => (-1, -1.0),
        }
    };
    let (width, width_fraction) = dim(&l.default_width);
    let (height, height_fraction) = dim(&l.default_height);
    WindowLayout { width, width_fraction, height, height_fraction, gravity: l.gravity, min_width: l.min_width.unwrap_or(-1), min_height: l.min_height.unwrap_or(-1), window_layout_affinity: l.window_layout_affinity.clone() }
}

fn convert_activity(a: &mf::Activity, m: &ApkManifest, app_process: &str, apk: &Apk, cfg: &ResConfig, density: i32) -> Activity {
    let mut o = Activity::new(&a.name);
    o.c = convert_component(&a.component, app_process, activity_flags(a), apk, cfg);
    o.target_activity = a.target_activity.clone();
    o.theme = res_id(&a.theme);
    o.launch_mode = a.launch_mode;
    o.task_affinity = a.task_affinity.clone();
    o.screen_orientation = a.screen_orientation;
    o.config_changes = a.config_changes as i32;
    o.soft_input_mode = a.window_soft_input_mode;
    o.resize_mode = resize_mode(m, a);
    o.document_launch_mode = a.document_launch_mode;
    o.max_recents = a.max_recents.unwrap_or(0);
    o.parent_activity_name = a.parent_activity_name.clone();
    o.ui_options = a.ui_options.unwrap_or(0);
    o.persistable_mode = a.persistable_mode.unwrap_or(0);
    o.lock_task_launch_mode = a.lock_task_mode;
    o.window_layout = a.window_layout.as_ref().map(|l| convert_window_layout(l, density));
    o.color_mode = a.color_mode;
    // `setMaxAspectRatio(resizeMode, ratio)`: resizeable activities take any aspect ratio; ratios < 1 are ignored
    let ratio = |r: Option<f32>| match r {
        Some(r) if o.resize_mode != 1 && o.resize_mode != 2 && !(r < 1.0 && r != 0.0) => r,
        _ => 0.0,
    };
    o.max_aspect_ratio = ratio(a.max_aspect_ratio);
    o.min_aspect_ratio = ratio(a.min_aspect_ratio);
    use mf::HasAttributes;
    let c = &a.component;
    o.rotation_animation = c.attr_int("rotationAnimation").unwrap_or(-1);
    o.supports_size_changes = c.attr_bool("supportsSizeChanges").unwrap_or(false);
    o.requested_vr_component = c.attr_str("enableVrMode").map(|s| s.to_string());
    o.required_display_category = c.attr_str("requiredDisplayCategory").map(|s| s.to_string());
    o.require_content_uri_permission_from_caller = c.attr_int("requireContentUriPermissionFromCaller").unwrap_or(0);
    // PRIVATE_FLAG_ENABLE_ON_BACK_INVOKED_CALLBACK = 1, PRIVATE_FLAG_DISABLE_ON_BACK_INVOKED_CALLBACK = 2
    o.private_flags = match a.enable_on_back_invoked_callback {
        Some(true) => 1,
        Some(false) => 2,
        None => 0,
    };
    o
}

/// `ApkManifest` -> `ParsedPackage` (one APK: the base; splits are added by [`RbapkSource::parse_package`]).
pub fn convert_manifest(m: &ApkManifest, apk: &Apk, cfg: &ResConfig) -> ParsedPackage {
    let density = cfg.density as i32;
    let mut p = ParsedPackage::new(&m.package);
    p.version_code = m.long_version_code();
    p.version_name = m.version_name.as_ref().and_then(|v| apk.string(v, cfg));
    p.base_revision_code = m.revision_code.unwrap_or(0);
    p.shared_user_id = m.shared_user_id.clone();
    p.shared_user_label = res_id(&m.shared_user_label);
    use mf::HasAttributes;
    p.shared_user_max_sdk_version = m.attr_int("sharedUserMaxSdkVersion");
    p.install_location = m.install_location.unwrap_or(INSTALL_LOCATION_UNSPECIFIED);
    p.min_sdk = m.min_sdk();
    p.target_sdk = m.target_sdk();
    let a = &m.application;
    let ap = &mut p.application;
    ap.class_name = a.name.clone();
    ap.process_name = a.process_name.clone();
    ap.enabled = a.enabled;
    ap.debuggable = a.debuggable;
    ap.test_only = a.test_only;
    ap.persistent = a.persistent;
    ap.has_code = a.has_code;
    ap.extract_native_libs = a.extract_native_libs;
    ap.allow_backup = a.allow_backup;
    ap.large_heap = a.large_heap;
    ap.multi_arch = a.attr_bool("multiArch").unwrap_or(false);
    ap.uses_cleartext_traffic = a.uses_cleartext_traffic.unwrap_or(m.target_sdk() < 28);
    ap.hardware_accelerated = a.hardware_accelerated;
    ap.supports_rtl = a.supports_rtl;
    ap.allow_clear_user_data = a.allow_clear_user_data;
    ap.allow_task_reparenting = a.allow_task_reparenting;
    ap.is_game = a.is_game;
    ap.direct_boot_aware = a.direct_boot_aware;
    ap.default_to_device_protected_storage = a.default_to_device_protected_storage;
    ap.label_res = res_id(&a.label);
    ap.non_localized_label = literal(&a.label);
    ap.icon = res_id(&a.icon);
    ap.round_icon = res_id(&a.round_icon);
    ap.logo = res_id(&a.logo);
    ap.banner = res_id(&a.banner);
    ap.theme = res_id(&a.theme);
    ap.description_res = res_id(&a.description);
    ap.permission = a.permission.clone();
    ap.task_affinity = a.task_affinity.clone();
    ap.backup_agent = a.backup_agent.clone();
    ap.manage_space_activity = a.manage_space_activity.clone();
    ap.category = a.app_category.unwrap_or(-1);
    ap.meta_data = a.meta_data.iter().filter_map(|m| convert_meta(m, apk, cfg)).collect();
    ap.class_loader_name = a.class_loader.clone();
    ap.app_component_factory = a.app_component_factory.clone();
    ap.zygote_preload_name = a.zygote_preload_name.clone();
    ap.ui_options = a.ui_options;
    ap.round_icon = res_id(&a.round_icon);
    ap.full_backup_content_res = res_id(&a.full_backup_content);
    ap.data_extraction_rules_res = res_id(&a.data_extraction_rules);
    ap.network_security_config_res = res_id(&a.network_security_config);
    ap.locale_config_res = attr_res(a, "localeConfig");
    ap.cross_profile = a.attr_bool("crossProfile").unwrap_or(false);
    ap.gwp_asan_mode = a.attr_int("gwpAsanMode").unwrap_or(-1);
    ap.memtag_mode = a.attr_int("memtagMode").unwrap_or(-1);
    ap.native_heap_zero_initialized = a.attr_int("nativeHeapZeroInitialized").unwrap_or(-1);
    ap.request_raw_external_storage_access = a.attr_bool("requestRawExternalStorageAccess");
    ap.isolated_split_loading = a.attr_bool("isolatedSplits").unwrap_or(false);
    if let Some(ss) = &m.supports_screens {
        ap.requires_smallest_width_dp = ss.requires_smallest_width_dp.unwrap_or(0);
        ap.compatible_width_limit_dp = ss.compatible_width_limit_dp.unwrap_or(0);
        ap.largest_width_limit_dp = ss.largest_width_limit_dp.unwrap_or(0);
    }
    let proc_ = ap.process_name.clone();
    p.activities = a.activities.iter().chain(a.activity_aliases.iter()).map(|x| convert_activity(x, m, &proc_, apk, cfg, density)).collect();
    // `<activity-alias>` takes everything but its own name/label/icon/exported/permission/filters from its target
    // (`ParsedActivityImpl.makeAlias`): without it a launcher alias has no theme and the app dies with "You need to use a
    // Theme.AppCompat theme" (found by the rbserver stage 7, Calendar and Play Store)
    let targets: Vec<Activity> = p.activities.iter().filter(|x| x.target_activity.is_none()).cloned().collect();
    for al in p.activities.iter_mut() {
        let Some(t) = al.target_activity.as_ref().and_then(|n| targets.iter().find(|x| &x.c.name == n)) else { continue };
        al.theme = t.theme;
        al.launch_mode = t.launch_mode;
        al.task_affinity = t.task_affinity.clone();
        al.screen_orientation = t.screen_orientation;
        al.config_changes = t.config_changes;
        al.soft_input_mode = t.soft_input_mode;
        al.resize_mode = t.resize_mode;
        al.document_launch_mode = t.document_launch_mode;
        al.max_recents = t.max_recents;
        al.parent_activity_name = t.parent_activity_name.clone();
        al.ui_options = t.ui_options;
        al.persistable_mode = t.persistable_mode;
        al.lock_task_launch_mode = t.lock_task_launch_mode;
        al.window_layout = t.window_layout.clone();
        al.color_mode = t.color_mode;
        al.max_aspect_ratio = t.max_aspect_ratio;
        al.min_aspect_ratio = t.min_aspect_ratio;
        al.private_flags = t.private_flags;
        al.supports_size_changes = t.supports_size_changes;
        al.c.process_name = t.c.process_name.clone();
        al.c.flags = t.c.flags;
    }
    p.receivers = a.receivers.iter().map(|x| convert_activity(x, m, &proc_, apk, cfg, density)).collect();
    p.services = a
        .services
        .iter()
        .map(|s| {
            let b = |c: bool, f: u32| if c { f } else { 0 };
            let flags = b(s.stop_with_task, SERVICE_FLAG_STOP_WITH_TASK) | b(s.isolated_process, SERVICE_FLAG_ISOLATED_PROCESS) | b(s.external_service, SERVICE_FLAG_EXTERNAL_SERVICE) | b(s.use_app_zygote, SERVICE_FLAG_USE_APP_ZYGOTE) | b(s.allow_shared_isolated_process, 0x10) | b(s.single_user, SERVICE_FLAG_SINGLE_USER);
            Service { c: convert_component(&s.component, &proc_, flags, apk, cfg), foreground_service_type: s.foreground_service_type as i32 }
        })
        .collect();
    p.providers = a
        .providers
        .iter()
        .map(|pr| {
            let flags = if pr.single_user { PROVIDER_FLAG_SINGLE_USER } else { 0 };
            Provider {
                c: convert_component(&pr.component, &proc_, flags, apk, cfg),
                authorities: pr.authorities.clone(),
                read_permission: pr.read_permission.clone(),
                write_permission: pr.write_permission.clone(),
                grant_uri_permissions: pr.grant_uri_permissions,
                force_uri_permissions: pr.force_uri_permissions,
                multiprocess: pr.multiprocess,
                init_order: pr.init_order,
                syncable: pr.syncable,
            }
        })
        .collect();
    p.permissions = m
        .permissions
        .iter()
        .map(|x| Permission {
            name: x.name.clone(),
            protection_level: x.protection_level,
            group: x.permission_group.clone(),
            flags: x.flags,
            label_res: res_id(&x.label),
            res: ItemRes { icon: res_id(&x.icon), logo: res_id(&x.logo), banner: res_id(&x.banner), description_res: res_id(&x.description), label: literal(&x.label), description: literal(&x.description), ..Default::default() },
        })
        .collect();
    p.permission_groups = m
        .permission_groups
        .iter()
        .map(|x| PermissionGroup {
            name: x.name.clone(),
            priority: x.priority,
            flags: x.flags,
            label_res: res_id(&x.label),
            res: ItemRes {
                icon: res_id(&x.icon),
                logo: res_id(&x.logo),
                banner: res_id(&x.banner),
                description_res: res_id(&x.description),
                label: literal(&x.label),
                description: literal(&x.description),
                request_res: res_id(&x.request),
                request_detail_res: res_id(&x.request_detail),
                background_request_res: res_id(&x.background_request),
                background_request_detail_res: res_id(&x.background_request_detail),
            },
        })
        .collect();
    let sdk = 36;
    p.uses_permissions = m.requested_permissions(sdk).iter().map(|u| UsesPermission { name: u.name.clone(), max_sdk_version: u.max_sdk_version, flags: u.flags }).collect();
    p.instrumentations = m.instrumentations.iter().map(|i| Instrumentation { name: i.name.clone(), target_package: i.target_package.clone().unwrap_or_else(|| m.package.clone()), target_processes: i.target_processes.clone(), handle_profiling: i.handle_profiling, functional_test: i.functional_test }).collect();
    p.uses_features = m.uses_features.iter().map(|f| UsesFeature { name: f.name.clone(), gl_es_version: f.gl_es_version.unwrap_or(0), required: f.required }).collect();
    for l in &m.uses_libraries {
        if l.required { p.uses_libraries.push(l.name.clone()) } else { p.uses_optional_libraries.push(l.name.clone()) }
    }
    p.uses_native_libraries = m.uses_native_libraries.iter().map(|l| l.name.clone()).collect();
    let conv = |l: &mf::UsesLibrary| UsesLibrary { name: l.name.clone(), required: l.required, version: l.version_major.unwrap_or(-1), cert_digests: l.cert_digests.clone() };
    p.uses_static_libraries = m.uses_static_libraries.iter().map(conv).collect();
    p.uses_sdk_libraries = m.uses_sdk_libraries.iter().map(conv).collect();
    p.declared_libraries = m
        .declared_libraries
        .iter()
        .map(|(kind, l)| DeclaredLibrary { name: l.name.clone(), kind: match kind.as_str() { "static-library" => LIB_STATIC, "sdk-library" => LIB_SDK, _ => LIB_DYNAMIC }, version: l.version_major.unwrap_or(-1) })
        .collect();
    for q in &m.queries {
        p.queries_packages.extend(q.packages.iter().cloned());
        p.queries_intents.extend(q.intents.iter().map(convert_query_intent));
        p.queries_providers.extend(q.providers.iter().cloned());
    }
    p.protected_broadcasts = m.protected_broadcasts.clone();
    p.original_packages = m.original_packages.clone();
    p.adopt_permissions = m.adopt_permissions.clone();
    p.force_queryable = a.force_queryable;
    p.overlay_target = m.overlay.as_ref().and_then(|o| o.target_package.clone());
    p.required_for_all_users = a.required_for_all_users;
    p.compile_sdk_version = m.compile_sdk_version.unwrap_or(0);
    p.compile_sdk_version_codename = m.compile_sdk_version_codename.clone();
    p.target_sandbox_version = m.target_sandbox_version.unwrap_or(1);
    p.config_preferences = m
        .uses_configurations
        .iter()
        .map(|c| ConfigPreference {
            req_touch_screen: c.req_touch_screen.unwrap_or(1),
            req_keyboard_type: c.req_keyboard_type.unwrap_or(1),
            req_navigation: c.req_navigation.unwrap_or(1),
            // ConfigurationInfo.INPUT_FEATURE_HARD_KEYBOARD = 1, INPUT_FEATURE_FIVE_WAY_NAV = 2
            req_input_features: (c.req_hard_keyboard.unwrap_or(false) as i32) | ((c.req_five_way_nav.unwrap_or(false) as i32) << 1),
        })
        .collect();
    p.feature_groups = m.feature_groups.iter().map(|g| g.features.iter().map(|f| UsesFeature { name: f.name.clone(), gl_es_version: f.gl_es_version.unwrap_or(0), required: f.required }).collect()).collect();
    p.attributions = m.attributions.iter().map(|a| AttributionTag { tag: a.tag.clone(), label_res: res_id(&a.label) }).collect();
    p
}

fn lite_of(m: &ApkManifest, signing: SigningDetails, path: &str, size: u64) -> ApkLite {
    ApkLite {
        path: path.to_string(),
        package_name: m.package.clone(),
        split_name: m.split.clone().filter(|s| !s.is_empty()),
        config_for_split: m.config_for_split.clone().filter(|s| !s.is_empty()),
        is_feature_split: m.is_feature_split,
        uses_split_name: m.uses_splits.first().cloned(),
        is_split_required: m.is_split_required,
        version_code: m.long_version_code(),
        revision_code: m.revision_code.unwrap_or(0),
        install_location: m.install_location.unwrap_or(INSTALL_LOCATION_UNSPECIFIED),
        min_sdk: m.min_sdk(),
        target_sdk: m.target_sdk(),
        signing,
        debuggable: m.application.debuggable,
        size,
        class_loader_name: m.application.class_loader.clone(),
        split_types: csv(m.split_types.as_deref()),
        required_split_types: csv(m.required_split_types.as_deref()),
        has_code: m.application.has_code,
    }
}

fn csv(v: Option<&str>) -> Vec<String> {
    v.map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default()
}

fn open(path: &str) -> Result<(Apk, ApkManifest, u64), ParseError> {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let apk = Apk::open(path).map_err(|e| perr(INSTALL_PARSE_FAILED_NOT_APK, e))?;
    let m = apk.manifest().map_err(|e| perr(INSTALL_PARSE_FAILED_BAD_MANIFEST, e))?;
    Ok((apk, m, size))
}

impl PackageSource for RbapkSource {
    fn parse_lite(&mut self, path: &str, flags: ParseFlags) -> Result<ApkLite, ParseError> {
        let (apk, m, size) = open(path)?;
        let signing = signing_of(&apk, flags.skip_verify)?;
        Ok(lite_of(&m, signing, path, size))
    }

    fn parse_package(&mut self, path: &str, flags: ParseFlags) -> Result<ParsedPackage, ParseError> {
        let p = Path::new(path);
        let mut files: Vec<String> = vec![];
        if p.is_dir() {
            let rd = std::fs::read_dir(p).map_err(|e| perr(INSTALL_PARSE_FAILED_NOT_APK, e))?;
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.ends_with(".apk") && e.path().is_file() {
                    files.push(e.path().to_string_lossy().to_string());
                }
            }
            files.sort();
        } else {
            files.push(path.to_string());
        }
        if files.is_empty() {
            return Err(ParseError::new(INSTALL_PARSE_FAILED_NOT_APK, &format!("No APKs found in {path}")));
        }
        let cfg = ResConfig::phone(480, 36);
        let mut base: Option<(ParsedPackage, ApkLite)> = None;
        let mut splits: Vec<ApkLite> = vec![];
        let mut split_libs: Vec<NativeLibEntry> = vec![];
        for f in &files {
            let (apk, m, size) = open(f)?;
            let signing = signing_of(&apk, flags.skip_verify)?;
            let lite = lite_of(&m, signing.clone(), f, size);
            if lite.split_name.is_none() {
                if base.is_some() {
                    return Err(ParseError::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, &format!("Multiple base APKs in {path}")));
                }
                let mut pkg = convert_manifest(&m, &apk, &cfg);
                pkg.signing = signing;
                if let Ok(libs) = apk.native_libs() {
                    pkg.native_libs = libs.libs.iter().map(|l| NativeLibEntry { abi: l.abi.clone(), name: l.name.clone(), size: l.size, stored: l.stored }).collect();
                }
                base = Some((pkg, lite));
            } else {
                // `NativeLibraryHelper` looks at every code path: an ABI config split (`config.x86_64`) carries the libraries of the package
                if let Ok(libs) = apk.native_libs() {
                    split_libs.extend(libs.libs.iter().map(|l| NativeLibEntry { abi: l.abi.clone(), name: l.name.clone(), size: l.size, stored: l.stored }));
                }
                splits.push(lite);
            }
        }
        let Some((mut pkg, base_lite)) = base else {
            return Err(ParseError::new(INSTALL_PARSE_FAILED_BAD_MANIFEST, &format!("Missing base APK in {path}")));
        };
        pkg.native_libs.extend(split_libs);
        splits.sort_by(|a, b| a.split_name.cmp(&b.split_name));
        pkg.total_size = base_lite.size + splits.iter().map(|s| s.size).sum::<u64>();
        pkg.apks = std::iter::once(base_lite).chain(splits).collect();
        Ok(pkg)
    }
}
