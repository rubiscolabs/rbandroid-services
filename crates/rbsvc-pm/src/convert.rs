//! Conversions between the core's plain types (`rbpm::info`, `rbpm::intent`, `rbpm::installer`) and the wire
//! parcelables (`rbabi-app`, `rbabi-intent`, `rbabi-pm`). Field names on both sides follow `android.content.pm.*`, so
//! most of this is a rename; the places where Android computes something are commented.

use rbabi_app::appinfo::SharedLibraryInfo as WireSharedLib;
use rbabi_app::{
    ActivityInfo as WActivity, ApplicationInfo as WApp, ComponentInfo as WComponent, FeatureInfo as WFeature, InstrumentationInfo as WInstr,
    PackageItemInfo, ProviderInfo as WProvider, RawBundle, ServiceInfo as WService, VersionedPackage,
};
use rbabi_app::util::some_strings;
use rbabi_intent::{AuthorityEntry as WAuthority, Bundle, ComponentName as WComp, IntentFilter as WFilter, PatternMatcher as WPattern, Uri};
use rbabi_pm::installer as wi;
use rbabi_pm::{
    Attribution, FeatureGroupInfo, InstallSourceInfo as WInstallSource, PackageInfo as WPackage, PermissionInfo as WPermission, ResolveInfo as WResolve,
    SessionInfo as WSessionInfo, SessionParams as WSessionParams, Signature, SigningDetails as WSigning, SigningInfo as WSigningInfo,
};
use rbbinder::Parcel;

use rbpm::info as ci;
use rbpm::installer as ri;
use rbpm::intent as rint;
use rbpm::model::{MetaData, MetaValue};

// ---- names and intents ------------------------------------------------------------------------------------------

pub fn comp_to_wire(c: &rint::ComponentName) -> WComp {
    WComp::new(c.package.clone(), c.class.clone())
}

pub fn comp_from_wire(c: &WComp) -> rint::ComponentName {
    rint::ComponentName::new(c.package_name(), c.class_name())
}

/// The wire intent to the resolution view of it (`extras`, `clipData`... are not read by resolution).
pub fn intent_from_wire(i: &rbabi_intent::Intent) -> rint::Intent {
    rint::Intent {
        action: i.action.clone(),
        data: i.data.as_ref().map(|u| rint::Uri::parse(&u.to_string())),
        type_: i.mime_type.clone(),
        categories: i.categories().iter().map(|s| s.to_string()).collect(),
        component: i.component.as_ref().map(comp_from_wire),
        package: i.package.clone(),
        flags: i.flags as u32,
        selector: i.selector.as_ref().map(|s| Box::new(intent_from_wire(s))),
    }
}

/// `Intent.resolveTypeIfNeeded` on the server: the caller normally passes `resolvedType`; when it did not, the explicit type
/// is the answer (a `content:` URI's provider type would need a call into the provider, `file:` guesses by extension).
pub fn resolved_type(intent: &rbabi_intent::Intent, resolved: Option<&str>) -> Option<String> {
    if let Some(r) = resolved {
        if !r.is_empty() {
            return Some(r.to_string());
        }
    }
    if let Some(t) = &intent.mime_type {
        return Some(t.clone());
    }
    let data = intent.data.as_ref()?;
    if data.scheme().as_deref() == Some("file") {
        let path = data.path()?;
        let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
        let t = match ext.as_str() {
            "apk" => "application/vnd.android.package-archive",
            "txt" => "text/plain",
            "html" | "htm" => "text/html",
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "mp3" => "audio/mpeg",
            "mp4" => "video/mp4",
            "zip" => "application/zip",
            _ => return None,
        };
        return Some(t.to_string());
    }
    None
}

pub fn filter_from_wire(f: &WFilter) -> rint::IntentFilter {
    let mut o = rint::IntentFilter::new();
    o.actions = f.actions().map(|s| s.to_string()).collect();
    o.categories = f.categories().to_vec();
    o.schemes = f.data_schemes().to_vec();
    o.ssps = f.data_scheme_specific_parts().iter().map(|p| rint::PatternMatcher::new(p.path().unwrap_or(""), p.pattern_type())).collect();
    o.authorities = f
        .data_authorities()
        .iter()
        .map(|a| {
            let port = if a.port() < 0 { None } else { Some(a.port().to_string()) };
            rint::AuthorityEntry::new(a.host(), port.as_deref())
        })
        .collect();
    o.paths = f.data_paths().iter().map(|p| rint::PatternMatcher::new(p.path().unwrap_or(""), p.pattern_type())).collect();
    // `IntentFilter.addDataType("text/*")` stores the partial type as `text` (and sets hasPartialTypes): back to the full form
    o.types = f
        .data_types()
        .map(|t| t.iter().map(|x| if x.contains('/') { x.clone() } else { format!("{x}/*") }).collect())
        .unwrap_or_default();
    o.priority = f.priority();
    o.order = f.order();
    o.auto_verify = f.auto_verify();
    o
}

pub fn filter_to_wire(f: &rint::IntentFilter) -> WFilter {
    let mut o = WFilter::new();
    for a in &f.actions {
        o.add_action(a);
    }
    for c in &f.categories {
        o.add_category(c);
    }
    for s in &f.schemes {
        o.add_data_scheme(s);
    }
    for p in &f.ssps {
        if let Ok(m) = WPattern::new(&p.pattern, p.kind) {
            o.add_data_scheme_specific_part(m);
        }
    }
    for a in &f.authorities {
        let host = if a.wild { format!("*{}", a.host) } else { a.host.clone() };
        let port = if a.port < 0 { None } else { Some(a.port.to_string()) };
        if let Ok(e) = WAuthority::new(&host, port.as_deref()) {
            o.add_data_authority_entry(e);
        }
    }
    for p in &f.paths {
        if let Ok(m) = WPattern::new(&p.pattern, p.kind) {
            o.add_data_path_matcher(m);
        }
    }
    for t in &f.types {
        let _ = o.add_data_type(t);
    }
    o.set_priority(f.priority);
    o.set_order(f.order);
    o.set_auto_verify(f.auto_verify);
    o
}

// ---- infos ---------------------------------------------------------------------------------------------------------

/// `PackageItemInfo.metaData`: the manifest `<meta-data>` entries as a Bundle, typed like
/// `ParsingPackageUtils.parseMetaData` (string -> `getString`, boolean, int, float; `android:resource` -> the
/// resource id as an int).
pub fn meta_data_bundle(md: &[MetaData]) -> RawBundle {
    let mut b = Bundle::new();
    for m in md {
        match &m.value {
            MetaValue::Str(v) => b.put_string(m.name.clone(), v.clone()),
            MetaValue::Int(v) => b.put_int(m.name.clone(), *v),
            MetaValue::Bool(v) => b.put_bool(m.name.clone(), *v),
            MetaValue::Float(v) => b.put_float(m.name.clone(), *v),
        };
    }
    let mut p = Parcel::new();
    Bundle::write_nullable(&mut p, Some(&b));
    RawBundle(p.data().to_vec())
}

fn item(name: &str, package: &str, label_res: i32, label: &Option<String>, icon: i32, logo: i32, banner: i32, meta: &Option<Vec<MetaData>>) -> PackageItemInfo {
    PackageItemInfo {
        name: Some(name.to_string()),
        package_name: Some(package.to_string()),
        label_res,
        non_localized_label: label.clone(),
        icon,
        logo,
        meta_data: meta.as_deref().map(meta_data_bundle),
        banner,
        show_user_icon: -10000,
        is_archived: false,
    }
}

fn opt_strings(v: &[String]) -> Option<Vec<Option<String>>> {
    if v.is_empty() { None } else { some_strings(v) }
}

pub fn app_info(a: &ci::ApplicationInfo) -> WApp {
    let mut w = WApp::default();
    w.item = PackageItemInfo {
        name: a.name.clone(),
        package_name: Some(a.package_name.clone()),
        label_res: a.label_res,
        non_localized_label: a.non_localized_label.clone(),
        icon: a.icon,
        logo: a.logo,
        meta_data: a.meta_data.as_deref().map(meta_data_bundle),
        banner: a.banner,
        show_user_icon: -10000,
        is_archived: false,
    };
    w.task_affinity = a.task_affinity.clone();
    w.permission = a.permission.clone();
    w.process_name = Some(a.process_name.clone());
    w.class_name = a.name.clone();
    w.theme = a.theme;
    w.flags = a.flags as i32;
    w.private_flags = a.private_flags as i32;
    w.private_flags_ext = a.private_flags_ext as i32;
    w.scan_source_dir = Some(a.source_dir.clone());
    w.scan_public_source_dir = Some(a.public_source_dir.clone());
    w.source_dir = Some(a.source_dir.clone());
    w.public_source_dir = Some(a.public_source_dir.clone());
    w.split_names = opt_strings(&a.split_names);
    w.split_source_dirs = opt_strings(&a.split_source_dirs);
    w.split_public_source_dirs = opt_strings(&a.split_source_dirs);
    w.native_library_dir = a.native_library_dir.clone();
    // `PackageParser` gives every app a native library directory (`<code dir>/lib/<isa>`) even without native code: the app
    // dies in `DexPathList.addNativePath(null)` otherwise (found by the rbserver bring-up, docs/SYSTEM.md F5)
    if w.native_library_dir.is_none() {
        let dir = a.source_dir.rsplit_once('/').map(|x| x.0).unwrap_or("");
        let isa = match a.primary_cpu_abi.as_deref() {
            Some("arm64-v8a") => "arm64",
            Some("armeabi-v7a") | Some("armeabi") => "arm",
            Some(x) => x,
            None if cfg!(target_arch = "x86_64") => "x86_64",
            None => "arm64",
        };
        w.native_library_dir = Some(format!("{dir}/lib/{isa}"));
    }
    // `nativeLibraryRootDir` is the directory above `lib/<isa>`
    w.native_library_root_dir = a.native_library_dir.as_deref().and_then(|d| d.rsplit_once('/')).map(|x| x.0.to_string());
    w.native_library_root_requires_isa = a.native_library_dir.is_some();
    w.primary_cpu_abi = a.primary_cpu_abi.clone();
    w.secondary_cpu_abi = a.secondary_cpu_abi.clone();
    w.se_info = Some(a.se_info.clone());
    w.se_info_user = Some(a.se_info_user.clone());
    w.shared_library_files = a.shared_library_files.as_deref().and_then(opt_strings);
    // A16's LoadedApk makes one class loader per entry (builtin `<library>` jars included); `sharedLibraryFiles` only adds `.apk` paths
    w.shared_library_infos = a.shared_library_infos.as_ref().map(|v| {
        v.iter()
            .map(|l| {
                let mut w = shared_library_info(l, &|_| 0);
                if l.package_name.is_none() {
                    // `SharedLibrariesImpl.addBuiltInSharedLibraryLPw`: declared by the platform package
                    w.declaring_package = Some(VersionedPackage { package_name: Some("android".into()), version_code: 0 });
                }
                w
            })
            .collect()
    });
    // `PackageManagerService`: `ai.storageUuid = StorageManager.convert(volumeUuid)`: the internal volume is `StorageManager.UUID_DEFAULT`
    // (41217664-9172-527a-b3d5-edabb50a7d69); null made `Environment.getDataDePackageDirectoryForUser(ai.storageUuid, ..)` an NPE (CTS EnvironmentTest)
    if a.volume_uuid.is_none() {
        w.storage_uuid = Some((0x4121_7664_9172_527au64 as i64, 0xb3d5_edab_b50a_7d69u64 as i64));
    }
    w.data_dir = a.data_dir.clone();
    w.device_protected_data_dir = a.device_protected_data_dir.clone();
    w.credential_protected_data_dir = a.credential_protected_data_dir.clone();
    w.uid = a.uid;
    w.min_sdk_version = a.min_sdk_version;
    w.target_sdk_version = a.target_sdk_version;
    w.long_version_code = a.version_code;
    // `ApplicationInfo.isAllowedToUseHiddenApis` for system apps (the real SettingsProvider calls `Bundle.forPair`)
    if a.flags & 1 != 0 {
        w.hidden_api_policy = 0;
    }
    w.enabled = a.enabled;
    w.enabled_setting = a.enabled_setting;
    w.manage_space_activity_name = a.manage_space_activity_name.clone();
    w.backup_agent_name = a.backup_agent_name.clone();
    w.description_res = a.description_res;
    w.category = a.category;
    w.icon_res = a.icon;
    w.hidden_until_installed = a.hidden_until_installed;
    w.install_location = a.install_location;
    w.ui_options = a.ui_options;
    w.round_icon_res = a.round_icon;
    w.class_loader_name = a.class_loader_name.clone();
    w.split_class_loader_names = if a.split_class_loader_names.is_empty() { None } else { Some(a.split_class_loader_names.clone()) };
    w.split_dependencies = if a.split_dependencies.is_empty() { None } else { Some(a.split_dependencies.iter().map(|(k, v)| (*k, Some(v.clone()))).collect()) };
    w.full_backup_content = a.full_backup_content_res;
    w.data_extraction_rules_res = a.data_extraction_rules_res;
    w.network_security_config_res = a.network_security_config_res;
    w.locale_config_res = a.locale_config_res;
    w.cross_profile = a.cross_profile;
    w.target_sandbox_version = a.target_sandbox_version;
    w.compile_sdk_version = a.compile_sdk_version;
    w.compile_sdk_version_codename = a.compile_sdk_version_codename.clone();
    w.app_component_factory = a.app_component_factory.clone();
    w.zygote_preload_name = a.zygote_preload_name.clone();
    w.gwp_asan_mode = a.gwp_asan_mode;
    w.memtag_mode = a.memtag_mode;
    w.native_heap_zero_initialized = a.native_heap_zero_initialized;
    w.request_raw_external_storage_access = a.request_raw_external_storage_access;
    w.requires_smallest_width_dp = a.requires_smallest_width_dp;
    w.compatible_width_limit_dp = a.compatible_width_limit_dp;
    w.largest_width_limit_dp = a.largest_width_limit_dp;
    w
}

fn component(c: &ci::ComponentInfoBase) -> WComponent {
    let app = app_info(&c.application_info);
    let mut w = WComponent::new(app, &c.name);
    w.item = item(&c.name, &c.package_name, c.label_res, &c.non_localized_label, c.icon, c.logo, c.banner, &c.meta_data);
    w.process_name = Some(c.process_name.clone());
    w.split_name = c.split_name.clone();
    w.description_res = c.description_res;
    w.attribution_tags = c.attribution_tags.as_ref().map(|v| v.iter().cloned().map(Some).collect());
    w.enabled = c.enabled;
    w.exported = c.exported;
    w.direct_boot_aware = c.direct_boot_aware;
    w
}

pub fn activity_info(a: &ci::ActivityInfo) -> WActivity {
    let mut w = WActivity::new(component(&a.c));
    w.permission = a.c.permission.clone();
    w.flags = a.c.flags as i32;
    w.target_activity = a.target_activity.clone();
    w.theme = a.theme;
    w.launch_mode = a.launch_mode;
    w.task_affinity = a.task_affinity.clone();
    w.screen_orientation = a.screen_orientation;
    w.config_changes = a.config_changes;
    w.soft_input_mode = a.soft_input_mode;
    w.resize_mode = a.resize_mode;
    w.document_launch_mode = a.document_launch_mode;
    w.max_recents = a.max_recents;
    w.parent_activity_name = a.parent_activity_name.clone();
    w.ui_options = a.ui_options;
    w.persistable_mode = a.persistable_mode;
    w.lock_task_launch_mode = a.lock_task_launch_mode;
    w.private_flags = a.private_flags;
    w.rotation_animation = a.rotation_animation;
    w.color_mode = a.color_mode;
    w.max_aspect_ratio = a.max_aspect_ratio;
    w.min_aspect_ratio = a.min_aspect_ratio;
    w.supports_size_changes = a.supports_size_changes;
    w.requested_vr_component = a.requested_vr_component.clone();
    w.required_display_category = a.required_display_category.clone();
    w.require_content_uri_permission_from_caller = a.require_content_uri_permission_from_caller;
    w.window_layout = a.window_layout.as_ref().map(|l| rbabi_app::WindowLayout {
        width: l.width,
        width_fraction: l.width_fraction,
        height: l.height,
        height_fraction: l.height_fraction,
        gravity: l.gravity,
        min_width: l.min_width,
        min_height: l.min_height,
        window_layout_affinity: l.window_layout_affinity.clone(),
    });
    w
}

pub fn service_info(s: &ci::ServiceInfo) -> WService {
    let mut w = WService::new(component(&s.c));
    w.permission = s.c.permission.clone();
    w.flags = s.c.flags as i32;
    w.foreground_service_type = s.foreground_service_type;
    w
}

pub fn provider_info(p: &ci::ProviderInfo) -> WProvider {
    let mut w = WProvider::new(component(&p.c), "");
    w.authority = p.authority.clone();
    w.read_permission = p.read_permission.clone();
    w.write_permission = p.write_permission.clone();
    w.grant_uri_permissions = p.grant_uri_permissions;
    w.force_uri_permissions = p.force_uri_permissions;
    w.multiprocess = p.multiprocess;
    w.init_order = p.init_order;
    w.flags = p.c.flags as i32;
    w.is_syncable = p.is_syncable;
    w
}

pub fn instrumentation_info(i: &ci::InstrumentationInfo) -> WInstr {
    let mut w = WInstr::default();
    w.item = item(&i.name, &i.package_name, 0, &None, 0, 0, 0, &i.meta_data);
    w.target_package = Some(i.target_package.clone());
    w.target_processes = i.target_processes.clone();
    w.source_dir = Some(i.source_dir.clone());
    w.public_source_dir = Some(if i.public_source_dir.is_empty() { i.source_dir.clone() } else { i.public_source_dir.clone() });
    w.data_dir = i.data_dir.clone();
    w.device_protected_data_dir = i.device_protected_data_dir.clone();
    w.credential_protected_data_dir = i.credential_protected_data_dir.clone();
    w.primary_cpu_abi = i.primary_cpu_abi.clone();
    w.secondary_cpu_abi = i.secondary_cpu_abi.clone();
    w.native_library_dir = i.native_library_dir.clone();
    if !i.split_names.is_empty() {
        w.split_names = Some(i.split_names.iter().cloned().map(Some).collect());
        w.split_source_dirs = Some(i.split_source_dirs.iter().cloned().map(Some).collect());
        w.split_public_source_dirs = Some(i.split_source_dirs.iter().cloned().map(Some).collect());
    }
    w.handle_profiling = i.handle_profiling;
    w.functional_test = i.functional_test;
    w
}

pub fn permission_info(p: &ci::PermissionInfo) -> WPermission {
    let mut w = WPermission::default();
    w.item.name = Some(p.name.clone());
    w.item.package_name = Some(p.package_name.clone());
    w.protection_level = p.protection_level;
    w.group = p.group.clone();
    w.flags = p.flags;
    w
}

pub fn signing_details(d: &rbpm::signing::SigningDetails) -> WSigning {
    if d.is_unknown() {
        return WSigning::unknown();
    }
    let past: Option<Vec<Vec<u8>>> = if d.past.is_empty() { None } else { Some(d.past.iter().map(|c| c.der.clone()).collect()) };
    WSigning::new(&d.signatures, d.scheme_version, past.as_deref())
}

pub fn feature_info_wire(f: &rbpm::host::FeatureInfo) -> WFeature {
    WFeature { name: f.name.clone(), version: f.version, req_gl_es_version: f.gl_es_version as i32, flags: 0 }
}

pub fn package_info(p: &ci::PackageInfo) -> WPackage {
    let mut w = WPackage::default();
    w.package_name = Some(p.package_name.clone());
    w.split_names = if p.split_names.is_empty() { None } else { Some(p.split_names.clone()) };
    w.set_long_version_code(p.version_code);
    w.version_name = p.version_name.clone();
    w.base_revision_code = p.base_revision_code;
    w.split_revision_codes = if p.split_revision_codes.is_empty() { None } else { Some(p.split_revision_codes.clone()) };
    w.shared_user_id = p.shared_user_id.clone();
    w.shared_user_label = p.shared_user_label;
    w.application_info = p.application_info.as_ref().map(app_info);
    w.first_install_time = p.first_install_time;
    w.last_update_time = p.last_update_time;
    w.gids = p.gids.clone();
    w.activities = p.activities.as_ref().map(|v| v.iter().map(activity_info).collect());
    w.receivers = p.receivers.as_ref().map(|v| v.iter().map(activity_info).collect());
    w.services = p.services.as_ref().map(|v| v.iter().map(service_info).collect());
    w.providers = p.providers.as_ref().map(|v| v.iter().map(provider_info).collect());
    w.instrumentation = p.instrumentation.as_ref().map(|v| v.iter().map(instrumentation_info).collect());
    w.permissions = p.permissions.as_ref().map(|v| v.iter().map(permission_info).collect());
    w.requested_permissions = p.requested_permissions.clone();
    w.requested_permissions_flags = p.requested_permissions_flags.clone();
    w.signatures = p.signatures.as_ref().map(|v| v.iter().cloned().map(Signature).collect());
    w.req_features = p.req_features.as_ref().map(|v| {
        v.iter().map(|f| WFeature { name: f.name.clone(), version: 0, req_gl_es_version: f.gl_es_version as i32, flags: if f.required { 1 } else { 0 } }).collect()
    });
    w.config_preferences = p.config_preferences.as_ref().map(|v| v.iter().map(|c| rbabi_app::ConfigurationInfo { req_touch_screen: c.req_touch_screen, req_keyboard_type: c.req_keyboard_type, req_navigation: c.req_navigation, req_input_features: c.req_input_features, req_gl_es_version: 0 }).collect());
    w.feature_groups = p.feature_groups.as_ref().map(|gs| {
        gs.iter()
            .map(|g| FeatureGroupInfo { features: Some(g.iter().map(|f| WFeature { name: f.name.clone(), version: 0, req_gl_es_version: f.gl_es_version as i32, flags: if f.required { 1 } else { 0 } }).collect()) })
            .collect::<Vec<FeatureGroupInfo>>()
    });
    w.attributions = p.attributions.as_ref().map(|v| v.iter().map(|a| Attribution { tag: a.tag.clone(), label: a.label_res }).collect::<Vec<Attribution>>());
    w.compile_sdk_version = p.compile_sdk_version;
    w.compile_sdk_version_codename = p.compile_sdk_version_codename.clone();
    w.install_location = p.install_location;
    w.is_stub = p.is_stub;
    w.core_app = p.core_app;
    w.required_for_all_users = p.required_for_all_users;
    w.overlay_target = p.overlay_target.clone();
    w.signing_info = p.signing_info.as_ref().map(|d| WSigningInfo(signing_details(d)));
    w
}

pub fn resolve_info(r: &ci::ResolveInfo) -> WResolve {
    use rbabi_pm::ComponentRef;
    let component = if let Some(a) = &r.activity_info {
        ComponentRef::Activity(activity_info(a))
    } else if let Some(s) = &r.service_info {
        ComponentRef::Service(service_info(s))
    } else if let Some(p) = &r.provider_info {
        ComponentRef::Provider(provider_info(p))
    } else {
        ComponentRef::None
    };
    WResolve {
        component,
        filter: r.filter.as_ref().map(filter_to_wire),
        priority: r.priority,
        preferred_order: r.preferred_order,
        match_: r.match_,
        specific_index: -1,
        label_res: r.label_res,
        non_localized_label: r.non_localized_label.clone(),
        icon: r.icon,
        resolve_package_name: r.resolve_package_name.clone(),
        target_user_id: -2,
        system: r.system,
        no_resource_id: false,
        // `ActivityIntentResolver.newResult`: `res.iconResourceId = info.getIcon()` and `res.userHandle = UserHandle.of(userId)` (activities and
        // receivers only: services and providers leave both unset). The framework's ResolverListController DROPS a `ResolveInfo` with no
        // userHandle ("Skipping ResolveInfo with no userHandle"): the chooser then said "No apps can perform this action."
        icon_resource_id: r.activity_info.as_ref().map_or(0, |a| a.c.icon),
        handle_all_web_data_uri: r.handle_all_web_data_uri,
        auto_resolution_allowed: false,
        is_instant_app_available: false,
        user_handle: if r.activity_info.is_some() && r.user_id >= 0 { r.user_id } else { -2 },
    }
}

pub fn install_source_info(i: &ci::InstallSourceInfo) -> WInstallSource {
    WInstallSource {
        initiating_package_name: i.initiating_package_name.clone(),
        initiating_package_signing_info: i.initiating_package_signing_info.as_ref().map(|d| WSigningInfo(signing_details(d))),
        originating_package_name: i.originating_package_name.clone(),
        installing_package_name: i.installing_package_name.clone(),
        update_owner_package_name: i.update_owner_package_name.clone(),
        package_source: i.package_source,
    }
}

pub fn shared_library_info(l: &ci::SharedLibraryInfo, dependent_versions: &dyn Fn(&str) -> i64) -> WireSharedLib {
    WireSharedLib {
        path: l.path.clone(),
        package_name: l.package_name.clone(),
        code_paths: l.path.as_ref().map(|p| vec![Some(p.clone())]),
        name: Some(l.name.clone()),
        version: l.version,
        library_type: l.type_,
        declaring_package: l.package_name.as_ref().map(|n| VersionedPackage { package_name: Some(n.clone()), version_code: dependent_versions(n) }),
        dependent_packages: Some(l.dependent_packages.iter().map(|n| VersionedPackage { package_name: Some(n.clone()), version_code: dependent_versions(n) }).collect()),
        dependencies: None,
        is_native: false,
        optional_dependent_packages: Some(vec![]),
        cert_digests: None,
    }
}

// ---- installer sessions ---------------------------------------------------------------------------------------------

pub fn session_params_from_wire(p: &WSessionParams) -> ri::SessionParams {
    let mut o = ri::SessionParams::new(p.mode);
    o.install_flags = p.install_flags;
    o.install_location = p.install_location;
    o.install_reason = p.install_reason;
    o.install_scenario = p.install_scenario;
    o.size_bytes = p.size_bytes;
    o.app_package_name = p.app_package_name.clone();
    o.app_label = p.app_label.clone();
    o.originating_uri = p.originating_uri.as_ref().map(|u| u.to_string());
    o.originating_uid = p.originating_uid;
    o.referrer_uri = p.referrer_uri.as_ref().map(|u| u.to_string());
    o.abi_override = p.abi_override.clone();
    o.volume_uuid = p.volume_uuid.clone();
    o.whitelisted_restricted_permissions = p.whitelisted_restricted_permissions.clone().unwrap_or_default();
    o.installer_package_name = p.installer_package_name.clone();
    o.is_multi_package = p.is_multi_package;
    o.is_staged = p.is_staged;
    o.package_source = p.package_source;
    o.required_installed_version_code = p.required_installed_version_code;
    o.require_user_action = p.require_user_action;
    o.force_queryable_override = p.force_queryable_override;
    o.application_enabled_setting_persistent = p.application_enabled_setting_persistent;
    o
}

pub fn session_info(s: &ri::SessionInfo) -> WSessionInfo {
    WSessionInfo {
        session_id: s.session_id,
        user_id: s.user_id,
        installer_package_name: s.installer_package_name.clone(),
        installer_attribution_tag: None,
        resolved_base_code_path: s.resolved_base_path.clone(),
        progress: s.progress,
        sealed: s.sealed,
        active: s.active,
        mode: s.mode,
        install_reason: s.install_reason,
        install_scenario: s.install_scenario,
        size_bytes: s.size_bytes,
        app_package_name: s.app_package_name.clone(),
        app_label: s.app_label.clone(),
        install_location: s.install_location,
        originating_uri: s.originating_uri.as_deref().map(Uri::parse),
        originating_uid: s.originating_uid,
        referrer_uri: s.referrer_uri.as_deref().map(Uri::parse),
        granted_runtime_permissions: None,
        whitelisted_restricted_permissions: if s.whitelisted_restricted_permissions.is_empty() { None } else { Some(s.whitelisted_restricted_permissions.clone()) },
        auto_revoke_permissions_mode: wi::MODE_DEFAULT,
        install_flags: s.install_flags,
        is_multi_package: s.is_multi_package,
        is_staged: s.is_staged,
        force_queryable: false,
        parent_session_id: s.parent_session_id,
        child_session_ids: s.child_session_ids.clone(),
        is_session_applied: false,
        is_session_ready: false,
        is_session_failed: false,
        session_error_code: 0,
        session_error_message: None,
        is_committed: s.is_committed,
        is_preapproval_requested: s.is_preapproval_requested,
        rollback_data_policy: 0,
        rollback_lifetime_millis: 0,
        rollback_impact_level: 0,
        created_millis: s.created_millis,
        require_user_action: s.require_user_action,
        installer_uid: s.installer_uid,
        package_source: s.package_source,
        application_enabled_setting_persistent: false,
        pending_user_action_reason: 0,
        is_auto_installing_dependencies_enabled: false,
    }
}

/// `Uri` of the data of an intent, used by tests.
pub fn uri(s: &str) -> Uri {
    Uri::parse(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::Parcelable;

    #[test]
    fn activity_resolve_infos_carry_their_user_handle_and_icon_resource() {
        // the framework's ResolverListController skips a ResolveInfo whose userHandle is null (-2 on the wire)
        let mut r = ci::ResolveInfo { user_id: 0, ..Default::default() };
        let mut a = ci::ActivityInfo::default();
        a.c.icon = 0x7f08_0001;
        r.activity_info = Some(a);
        let w = resolve_info(&r);
        assert_eq!(w.user_handle, 0);
        assert_eq!(w.icon_resource_id, 0x7f08_0001);
        // a service's ResolveInfo has no userHandle (ComponentResolver sets it for activities only)
        let s = ci::ResolveInfo { user_id: 0, service_info: Some(ci::ServiceInfo::default()), ..Default::default() };
        assert_eq!(resolve_info(&s).user_handle, -2);
    }

    #[test]
    fn filters_survive_the_trip_through_the_wire_type() {
        let f = rint::IntentFilter::new()
            .action("android.intent.action.VIEW")
            .category("android.intent.category.DEFAULT")
            .category("android.intent.category.BROWSABLE")
            .scheme("https")
            .authority("*.example.com", Some("8443"))
            .authority("example.org", None)
            .path("/docs", rint::PATTERN_PREFIX)
            .mime("text/*")
            .priority(7);
        let w = filter_to_wire(&f);
        // through a parcel and back, as the framework would see it
        let mut p = Parcel::new();
        w.write_to_parcel(&mut p);
        p.rewind();
        let w2 = rbabi_intent::IntentFilter::read_from_parcel(&mut p).unwrap();
        let back = filter_from_wire(&w2);
        let mut a = f.clone();
        let mut b = back.clone();
        a.categories.sort();
        b.categories.sort();
        assert_eq!(a.actions, b.actions);
        assert_eq!(a.categories, b.categories);
        assert_eq!(a.schemes, b.schemes);
        assert_eq!(a.authorities, b.authorities);
        assert_eq!(a.paths, b.paths);
        assert_eq!(a.types, b.types);
        assert_eq!(a.priority, b.priority);
        assert!(back.authorities[0].wild && back.authorities[0].port == 8443);
    }

    #[test]
    fn a_wire_intent_becomes_the_resolution_view() {
        let mut i = rbabi_intent::Intent::with_action("android.intent.action.VIEW");
        i.set_data_and_type(Some(Uri::parse("https://example.com/docs/a")), Some("text/html"));
        i.add_category("android.intent.category.BROWSABLE");
        i.set_package(Some("a.b"));
        i.set_component(Some(WComp::new("a.b", "a.b.C")));
        i.add_flags(0x10);
        let r = intent_from_wire(&i);
        assert_eq!(r.action.as_deref(), Some("android.intent.action.VIEW"));
        assert_eq!(r.data.as_ref().unwrap().host.as_deref(), Some("example.com"));
        assert_eq!(r.type_.as_deref(), Some("text/html"));
        assert!(r.categories.contains("android.intent.category.BROWSABLE"));
        assert_eq!(r.component, Some(rint::ComponentName::new("a.b", "a.b.C")));
        assert_eq!(r.flags, 0x10);
        assert_eq!(comp_to_wire(&r.component.unwrap()), WComp::new("a.b", "a.b.C"));
    }

    #[test]
    fn resolved_type_prefers_the_caller_then_the_explicit_type_then_the_file_extension() {
        let mut i = rbabi_intent::Intent::with_action("android.intent.action.VIEW");
        i.set_data(Some(Uri::parse("file:///sdcard/a.apk")));
        assert_eq!(resolved_type(&i, Some("x/y")).as_deref(), Some("x/y"));
        assert_eq!(resolved_type(&i, None).as_deref(), Some("application/vnd.android.package-archive"));
        i.set_type(Some("text/plain"));
        assert_eq!(resolved_type(&i, Some("")).as_deref(), Some("text/plain"));
        let mut j = rbabi_intent::Intent::with_action("a");
        j.set_data(Some(Uri::parse("content://x/1")));
        assert_eq!(resolved_type(&j, None), None);
    }

    #[test]
    fn application_info_maps_and_round_trips_on_the_wire() {
        let a = ci::ApplicationInfo {
            package_name: "a.b".into(),
            name: Some("a.b.App".into()),
            process_name: "a.b".into(),
            uid: 10042,
            source_dir: "/data/app/~~x==/a.b-y==/base.apk".into(),
            public_source_dir: "/data/app/~~x==/a.b-y==/base.apk".into(),
            split_names: vec!["config.en".into()],
            split_source_dirs: vec!["/data/app/~~x==/a.b-y==/split_config.en.apk".into()],
            native_library_dir: Some("/data/app/~~x==/a.b-y==/lib/arm64".into()),
            primary_cpu_abi: Some("arm64-v8a".into()),
            data_dir: Some("/data/user/0/a.b".into()),
            flags: rbpm::consts::FLAG_HAS_CODE | rbpm::consts::FLAG_INSTALLED,
            target_sdk_version: 34,
            min_sdk_version: 26,
            version_code: (3i64 << 32) | 9,
            enabled: true,
            label_res: 0x7f010000,
            non_localized_label: Some("A".into()),
            meta_data: Some(vec![MetaData::new("k", "v"), MetaData::resource("r", 0x7f020000), MetaData::bool("b", true), MetaData::float("f", 2.5)]),
            se_info: "default:targetSdkVersion=34:complete".into(),
            ..Default::default()
        };
        let w = app_info(&a);
        assert_eq!(w.native_library_root_dir.as_deref(), Some("/data/app/~~x==/a.b-y==/lib"));
        assert_eq!(w.long_version_code, a.version_code);
        assert_eq!(w.flags, (rbpm::consts::FLAG_HAS_CODE | rbpm::consts::FLAG_INSTALLED) as i32);
        let mut p = Parcel::new();
        w.write_to_parcel(&mut p);
        p.rewind();
        let r = WApp::read_from_parcel(&mut p).unwrap();
        assert_eq!(r, w);
        // the meta data bundle decodes with Java's rules
        let b = rbabi_intent::Bundle::read_nullable(&mut Parcel::from_bytes(r.item.meta_data.as_ref().unwrap().0.clone())).unwrap().unwrap();
        assert_eq!(b.get_char_sequence("k"), Some("v"));
        assert_eq!(b.get_int("r"), 0x7f020000);
        assert!(b.get_bool("b"));
        assert_eq!(b.get_float("f"), 2.5);
    }

    #[test]
    fn session_params_and_info_map_both_ways() {
        let mut w = WSessionParams::new(1);
        w.app_package_name = Some("a.b".into());
        w.whitelisted_restricted_permissions = Some(vec!["p".into()]);
        w.require_user_action = 2;
        let c = session_params_from_wire(&w);
        assert_eq!((c.mode, c.require_user_action), (1, 2));
        assert_eq!(c.app_package_name.as_deref(), Some("a.b"));
        assert_eq!(c.whitelisted_restricted_permissions, vec!["p".to_string()]);
        let info = ri::SessionInfo {
            session_id: 3,
            user_id: 0,
            installer_package_name: Some("i".into()),
            installer_uid: 10001,
            resolved_base_path: None,
            progress: 0.25,
            sealed: true,
            active: false,
            mode: 1,
            install_reason: 0,
            install_scenario: 0,
            size_bytes: 10,
            app_package_name: None,
            app_label: None,
            is_preapproval_requested: false,
            install_location: 1,
            install_flags: 0x400000,
            is_multi_package: false,
            is_staged: false,
            parent_session_id: -1,
            child_session_ids: vec![],
            is_committed: true,
            created_millis: 5,
            updated_millis: 6,
            require_user_action: 0,
            package_source: 0,
            whitelisted_restricted_permissions: vec![],
            originating_uri: Some("content://o/1".into()),
            originating_uid: 10002,
            referrer_uri: Some("https://r.example/".into()),
        };
        let wi = session_info(&info);
        assert_eq!(wi.originating_uid, 10002);
        assert!(wi.originating_uri.is_some() && wi.referrer_uri.is_some());
        assert_eq!((wi.session_id, wi.installer_uid, wi.sealed, wi.is_committed, wi.created_millis), (3, 10001, true, true, 5));
        let mut p = Parcel::new();
        wi.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(WSessionInfo::read_from_parcel(&mut p).unwrap(), wi);
    }
}
