//! The parsed-package model (`ParsedPackage`): what `ParsingPackageUtils` extracts from an APK's
//! `AndroidManifest.xml` and what the package manager keeps in memory (`AndroidPackage`). It is
//! deliberately independent of `rbapk`: the [`PackageSource`] trait produces it, and the integrator's adapter
//! converts `rbapk::manifest::ApkManifest` into it (see docs/core/rbpm.md). Everything is plain data with
//! a JSON codec (the parsed-package cache is a list of these).

use crate::consts::*;
use crate::intent::{ComponentName, Intent, IntentFilter};
use crate::json::Json;
use crate::signing::SigningDetails;

/// A `<meta-data>` value as the `Bundle` apps read: `android:value` of type string -> `getString`, boolean ->
/// `getBoolean`, integer/colour/reference -> `getInt`, float -> `getFloat`; `android:resource` -> `getInt(resId)`
/// (`ParsingUtils`/`ParsedComponentUtils.addMetaData`).
#[derive(Debug, Clone, PartialEq)]
pub enum MetaValue {
    Str(String),
    Int(i32),
    Bool(bool),
    Float(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetaData {
    pub name: String,
    pub value: MetaValue,
}

impl MetaData {
    pub fn new(name: &str, value: &str) -> MetaData {
        MetaData { name: name.to_string(), value: MetaValue::Str(value.to_string()) }
    }
    pub fn int(name: &str, v: i32) -> MetaData {
        MetaData { name: name.to_string(), value: MetaValue::Int(v) }
    }
    pub fn bool(name: &str, v: bool) -> MetaData {
        MetaData { name: name.to_string(), value: MetaValue::Bool(v) }
    }
    pub fn float(name: &str, v: f32) -> MetaData {
        MetaData { name: name.to_string(), value: MetaValue::Float(v) }
    }
    /// `android:resource="@xml/foo"`: the Bundle holds the resource id as an int.
    pub fn resource(name: &str, id: i32) -> MetaData {
        MetaData::int(name, id)
    }
    fn to_json(&self) -> Json {
        let j = Json::obj().with("n", self.name.as_str());
        match &self.value {
            MetaValue::Str(s) => j.with("t", "s").with("v", s.as_str()),
            MetaValue::Int(i) => j.with("t", "i").with("v", *i),
            MetaValue::Bool(b) => j.with("t", "b").with("v", *b),
            MetaValue::Float(f) => j.with("t", "f").with("v", f.to_bits()),
        }
    }
    fn from_json(j: &Json) -> MetaData {
        let value = match j.str_or("t", "s").as_str() {
            "i" => MetaValue::Int(j.i("v", 0) as i32),
            "b" => MetaValue::Bool(j.b("v", false)),
            "f" => MetaValue::Float(f32::from_bits(j.i("v", 0) as u32)),
            _ => MetaValue::Str(j.str_or("v", "")),
        };
        MetaData { name: j.str_or("n", ""), value }
    }
}

fn meta_to_json(v: &[MetaData]) -> Json {
    Json::from(v.iter().map(|m| m.to_json()).collect::<Vec<_>>())
}
fn meta_from_json(j: &Json, k: &str) -> Vec<MetaData> {
    j.arr(k).iter().map(MetaData::from_json).collect()
}

/// Fields common to activities, services, receivers, providers (`ParsedMainComponent`).
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    /// Fully qualified class name.
    pub name: String,
    pub enabled: bool,
    pub exported: bool,
    pub process_name: Option<String>,
    pub permission: Option<String>,
    pub direct_boot_aware: bool,
    pub split_name: Option<String>,
    /// Kind-specific flags (`ActivityInfo.flags`, `ServiceInfo.flags`, `ProviderInfo.flags`).
    pub flags: u32,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub description_res: i32,
    /// `android:attributionTags` (`ParsedMainComponentUtils`: the string split on `|`), kept joined.
    pub attribution_tags: Option<String>,
    pub intent_filters: Vec<IntentFilter>,
    pub meta_data: Vec<MetaData>,
}

impl Component {
    pub fn new(name: &str) -> Component {
        Component { name: name.to_string(), enabled: true, exported: false, process_name: None, permission: None, direct_boot_aware: false, split_name: None, flags: 0, label_res: 0, non_localized_label: None, icon: 0, logo: 0, banner: 0, description_res: 0, attribution_tags: None, intent_filters: vec![], meta_data: vec![] }
    }
    fn to_json(&self) -> Json {
        Json::obj()
            .with("name", self.name.as_str())
            .with("en", self.enabled)
            .with("exp", self.exported)
            .with("proc", self.process_name.clone())
            .with("perm", self.permission.clone())
            .with("dba", self.direct_boot_aware)
            .with("split", self.split_name.clone())
            .with("flags", self.flags)
            .with("lbl", self.label_res)
            .with("nlbl", self.non_localized_label.clone())
            .with("icon", self.icon)
            .with("logo", self.logo)
            .with("banner", self.banner)
            .with("desc", self.description_res)
            .with("atags", self.attribution_tags.clone())
            .with("filters", self.intent_filters.iter().map(|f| f.to_json()).collect::<Vec<_>>())
            .with("meta", meta_to_json(&self.meta_data))
    }
    fn from_json(j: &Json) -> Component {
        Component {
            name: j.str_or("name", ""),
            enabled: j.b("en", true),
            exported: j.b("exp", false),
            process_name: j.s("proc"),
            permission: j.s("perm"),
            direct_boot_aware: j.b("dba", false),
            split_name: j.s("split"),
            flags: j.i("flags", 0) as u32,
            label_res: j.i("lbl", 0) as i32,
            non_localized_label: j.s("nlbl"),
            icon: j.i("icon", 0) as i32,
            logo: j.i("logo", 0) as i32,
            banner: j.i("banner", 0) as i32,
            description_res: j.i("desc", 0) as i32,
            attribution_tags: j.s("atags"),
            intent_filters: j.arr("filters").iter().map(IntentFilter::from_json).collect(),
            meta_data: meta_from_json(j, "meta"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub c: Component,
    /// `<activity-alias android:targetActivity>`
    pub target_activity: Option<String>,
    pub theme: i32,
    pub launch_mode: i32,
    pub task_affinity: Option<String>,
    pub screen_orientation: i32,
    pub config_changes: i32,
    pub soft_input_mode: i32,
    pub resize_mode: i32,
    pub document_launch_mode: i32,
    pub max_recents: i32,
    pub parent_activity_name: Option<String>,
    pub ui_options: i32,
    pub persistable_mode: i32,
    pub lock_task_launch_mode: i32,
    pub window_layout: Option<WindowLayout>,
    /// `rotationAnimation` (-1 = unspecified).
    pub rotation_animation: i32,
    pub color_mode: i32,
    pub max_aspect_ratio: f32,
    pub min_aspect_ratio: f32,
    pub supports_size_changes: bool,
    pub requested_vr_component: Option<String>,
    pub required_display_category: Option<String>,
    /// `requireContentUriPermissionFromCaller` (0 none ... 4 readAndWrite).
    pub require_content_uri_permission_from_caller: i32,
    /// `ActivityInfo.privateFlags` (`PRIVATE_FLAG_ENABLE/DISABLE_ON_BACK_INVOKED_CALLBACK`).
    pub private_flags: i32,
}

/// `ActivityInfo.WindowLayout` (`<layout>`); sizes in pixels / fractions, -1 = unset.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowLayout {
    pub width: i32,
    pub width_fraction: f32,
    pub height: i32,
    pub height_fraction: f32,
    pub gravity: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub window_layout_affinity: Option<String>,
}

impl WindowLayout {
    fn to_json(&self) -> Json {
        Json::obj().with("w", self.width).with("wf", self.width_fraction.to_bits()).with("h", self.height).with("hf", self.height_fraction.to_bits()).with("g", self.gravity).with("mw", self.min_width).with("mh", self.min_height).with("aff", self.window_layout_affinity.clone())
    }
    fn from_json(j: &Json) -> WindowLayout {
        WindowLayout { width: j.i("w", -1) as i32, width_fraction: f32::from_bits(j.i("wf", 0) as u32), height: j.i("h", -1) as i32, height_fraction: f32::from_bits(j.i("hf", 0) as u32), gravity: j.i("g", 0) as i32, min_width: j.i("mw", -1) as i32, min_height: j.i("mh", -1) as i32, window_layout_affinity: j.s("aff") }
    }
}

impl Activity {
    pub fn new(name: &str) -> Activity {
        Activity { c: Component::new(name), target_activity: None, theme: 0, launch_mode: LAUNCH_MULTIPLE, task_affinity: None, screen_orientation: -1, config_changes: 0, soft_input_mode: 0, resize_mode: 2, document_launch_mode: 0, max_recents: 0, parent_activity_name: None, ui_options: 0, persistable_mode: 0, lock_task_launch_mode: 0, window_layout: None, rotation_animation: -1, color_mode: 0, max_aspect_ratio: 0.0, min_aspect_ratio: 0.0, supports_size_changes: false, requested_vr_component: None, required_display_category: None, require_content_uri_permission_from_caller: 0, private_flags: 0 }
    }
    fn to_json(&self) -> Json {
        self.c
            .to_json()
            .with("target", self.target_activity.clone())
            .with("theme", self.theme)
            .with("lm", self.launch_mode)
            .with("aff", self.task_affinity.clone())
            .with("orient", self.screen_orientation)
            .with("cfg", self.config_changes)
            .with("sim", self.soft_input_mode)
            .with("rm", self.resize_mode)
            .with("dlm", self.document_launch_mode)
            .with("maxrec", self.max_recents)
            .with("parent", self.parent_activity_name.clone())
            .with("uio", self.ui_options)
            .with("pm", self.persistable_mode)
            .with("ltl", self.lock_task_launch_mode)
            .with("wl", self.window_layout.as_ref().map(|w| w.to_json()).unwrap_or(Json::Null))
            .with("ra", self.rotation_animation)
            .with("cm", self.color_mode)
            .with("maxar", self.max_aspect_ratio.to_bits())
            .with("minar", self.min_aspect_ratio.to_bits())
            .with("ssc", self.supports_size_changes)
            .with("vr", self.requested_vr_component.clone())
            .with("rdc", self.required_display_category.clone())
            .with("rcup", self.require_content_uri_permission_from_caller)
            .with("apf", self.private_flags)
    }
    fn from_json(j: &Json) -> Activity {
        Activity {
            c: Component::from_json(j),
            target_activity: j.s("target"),
            theme: j.i("theme", 0) as i32,
            launch_mode: j.i("lm", 0) as i32,
            task_affinity: j.s("aff"),
            screen_orientation: j.i("orient", -1) as i32,
            config_changes: j.i("cfg", 0) as i32,
            soft_input_mode: j.i("sim", 0) as i32,
            resize_mode: j.i("rm", 2) as i32,
            document_launch_mode: j.i("dlm", 0) as i32,
            max_recents: j.i("maxrec", 0) as i32,
            parent_activity_name: j.s("parent"),
            ui_options: j.i("uio", 0) as i32,
            persistable_mode: j.i("pm", 0) as i32,
            lock_task_launch_mode: j.i("ltl", 0) as i32,
            window_layout: j.get("wl").map(WindowLayout::from_json),
            rotation_animation: j.i("ra", -1) as i32,
            color_mode: j.i("cm", 0) as i32,
            max_aspect_ratio: f32::from_bits(j.i("maxar", 0) as u32),
            min_aspect_ratio: f32::from_bits(j.i("minar", 0) as u32),
            supports_size_changes: j.b("ssc", false),
            requested_vr_component: j.s("vr"),
            required_display_category: j.s("rdc"),
            require_content_uri_permission_from_caller: j.i("rcup", 0) as i32,
            private_flags: j.i("apf", 0) as i32,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub c: Component,
    pub foreground_service_type: i32,
}

impl Service {
    pub fn new(name: &str) -> Service {
        Service { c: Component::new(name), foreground_service_type: 0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub c: Component,
    /// Authorities, already split at ';'.
    pub authorities: Vec<String>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
    pub grant_uri_permissions: bool,
    pub force_uri_permissions: bool,
    pub multiprocess: bool,
    pub init_order: i32,
    pub syncable: bool,
}

impl Provider {
    pub fn new(name: &str, authorities: &str) -> Provider {
        Provider { c: Component::new(name), authorities: authorities.split(';').filter(|a| !a.is_empty()).map(|a| a.to_string()).collect(), read_permission: None, write_permission: None, grant_uri_permissions: false, force_uri_permissions: false, multiprocess: false, init_order: 0, syncable: false }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Permission {
    pub name: String,
    pub protection_level: i32,
    pub group: Option<String>,
    pub flags: i32,
    pub label_res: i32,
    pub res: ItemRes,
}

/// The resource references and literal strings of a `<permission>` / `<permission-group>` (`PackageItemInfo` + description):
/// the permission controller draws its dialog from them (`GrantPermissionsViewHandlerImpl.updateDescription` loads the group icon).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ItemRes {
    pub icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub description_res: i32,
    /// `android:label` / `android:description` written as a literal string instead of a reference.
    pub label: Option<String>,
    pub description: Option<String>,
    /// Permission groups only: `request`, `requestDetail`, `backgroundRequest`, `backgroundRequestDetail`.
    pub request_res: i32,
    pub request_detail_res: i32,
    pub background_request_res: i32,
    pub background_request_detail_res: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionGroup {
    pub name: String,
    pub priority: i32,
    pub flags: i32,
    pub label_res: i32,
    pub res: ItemRes,
}

impl ItemRes {
    fn to_json(&self) -> Json {
        Json::obj()
            .with("ic", self.icon)
            .with("lo", self.logo)
            .with("bn", self.banner)
            .with("dr", self.description_res)
            .with("l", self.label.clone())
            .with("d", self.description.clone())
            .with("rq", self.request_res)
            .with("rd", self.request_detail_res)
            .with("br", self.background_request_res)
            .with("bd", self.background_request_detail_res)
    }
    fn from_json(j: &Json) -> ItemRes {
        ItemRes {
            icon: j.i("ic", 0) as i32,
            logo: j.i("lo", 0) as i32,
            banner: j.i("bn", 0) as i32,
            description_res: j.i("dr", 0) as i32,
            label: j.s("l"),
            description: j.s("d"),
            request_res: j.i("rq", 0) as i32,
            request_detail_res: j.i("rd", 0) as i32,
            background_request_res: j.i("br", 0) as i32,
            background_request_detail_res: j.i("bd", 0) as i32,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsesPermission {
    pub name: String,
    pub max_sdk_version: Option<i32>,
    pub flags: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsesFeature {
    pub name: Option<String>,
    pub gl_es_version: u32,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Instrumentation {
    pub name: String,
    pub target_package: String,
    pub target_processes: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
}

/// One `<uses-library>`-style dependency (`uses-library`, `uses-static-library`, `uses-sdk-library`).
#[derive(Debug, Clone, PartialEq)]
pub struct UsesLibrary {
    pub name: String,
    pub required: bool,
    /// For static / sdk libraries: the wanted version (major).
    pub version: i64,
    /// Allowed certificate digests (static libraries).
    pub cert_digests: Vec<String>,
}

/// A library a package *provides*: `<library>` (shared java library in an APK), `<static-library>`,
/// `<sdk-library>`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredLibrary {
    pub name: String,
    /// 0 = dynamic (`<library>`), 1 = static, 2 = sdk (`SharedLibraryInfo.TYPE_*` is builtin 0, dynamic 1,
    /// static 2, sdk 3; here only these three kinds exist).
    pub kind: i32,
    pub version: i64,
}

pub const LIB_DYNAMIC: i32 = 0;
pub const LIB_STATIC: i32 = 1;
pub const LIB_SDK: i32 = 2;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NativeLibEntry {
    /// ABI directory name ("arm64-v8a").
    pub abi: String,
    pub name: String,
    pub size: u64,
    /// stored uncompressed and page aligned in the APK (`extractNativeLibs=false` capable)
    pub stored: bool,
}

/// Application-level attributes (`<application>`).
#[derive(Debug, Clone, PartialEq)]
pub struct Application {
    pub class_name: Option<String>,
    pub process_name: String,
    pub enabled: bool,
    pub debuggable: bool,
    pub test_only: bool,
    pub persistent: bool,
    pub has_code: bool,
    pub extract_native_libs: bool,
    pub allow_backup: bool,
    pub large_heap: bool,
    pub multi_arch: bool,
    pub uses_cleartext_traffic: bool,
    pub hardware_accelerated: bool,
    pub supports_rtl: bool,
    pub allow_clear_user_data: bool,
    pub allow_task_reparenting: bool,
    pub is_game: bool,
    pub direct_boot_aware: bool,
    pub default_to_device_protected_storage: bool,
    pub isolated_split_loading: bool,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub round_icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub theme: i32,
    pub description_res: i32,
    pub permission: Option<String>,
    pub task_affinity: Option<String>,
    pub backup_agent: Option<String>,
    pub manage_space_activity: Option<String>,
    pub category: i32,
    pub meta_data: Vec<MetaData>,
    /// `android:classLoader` (`ApplicationInfo.classLoaderName`).
    pub class_loader_name: Option<String>,
    pub app_component_factory: Option<String>,
    pub zygote_preload_name: Option<String>,
    pub ui_options: i32,
    pub full_backup_content_res: i32,
    pub data_extraction_rules_res: i32,
    pub network_security_config_res: i32,
    pub locale_config_res: i32,
    pub cross_profile: bool,
    /// `gwpAsanMode` / `memtagMode` / `nativeHeapZeroInitialized`: -1 default.
    pub gwp_asan_mode: i32,
    pub memtag_mode: i32,
    pub native_heap_zero_initialized: i32,
    pub request_raw_external_storage_access: Option<bool>,
    /// `<supports-screens>` limits (0 = unset).
    pub requires_smallest_width_dp: i32,
    pub compatible_width_limit_dp: i32,
    pub largest_width_limit_dp: i32,
}

impl Default for Application {
    fn default() -> Self {
        Application {
            class_name: None,
            process_name: String::new(),
            enabled: true,
            debuggable: false,
            test_only: false,
            persistent: false,
            has_code: true,
            extract_native_libs: true,
            allow_backup: true,
            large_heap: false,
            multi_arch: false,
            uses_cleartext_traffic: true,
            hardware_accelerated: true,
            supports_rtl: false,
            allow_clear_user_data: true,
            allow_task_reparenting: false,
            is_game: false,
            direct_boot_aware: false,
            default_to_device_protected_storage: false,
            isolated_split_loading: false,
            label_res: 0,
            non_localized_label: None,
            icon: 0,
            round_icon: 0,
            logo: 0,
            banner: 0,
            theme: 0,
            description_res: 0,
            permission: None,
            task_affinity: None,
            backup_agent: None,
            manage_space_activity: None,
            category: -1,
            meta_data: vec![],
            class_loader_name: None,
            app_component_factory: None,
            zygote_preload_name: None,
            ui_options: 0,
            full_backup_content_res: 0,
            data_extraction_rules_res: 0,
            network_security_config_res: 0,
            locale_config_res: 0,
            cross_profile: false,
            gwp_asan_mode: -1,
            memtag_mode: -1,
            native_heap_zero_initialized: -1,
            request_raw_external_storage_access: None,
            requires_smallest_width_dp: 0,
            compatible_width_limit_dp: 0,
            largest_width_limit_dp: 0,
        }
    }
}

/// One APK of a package as the parser saw it (the base or a split): the `ApkLite` data.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApkLite {
    pub path: String,
    pub package_name: String,
    pub split_name: Option<String>,
    pub config_for_split: Option<String>,
    pub is_feature_split: bool,
    pub uses_split_name: Option<String>,
    pub is_split_required: bool,
    pub version_code: i64,
    pub revision_code: i32,
    pub install_location: i32,
    pub min_sdk: i32,
    pub target_sdk: i32,
    pub signing: SigningDetails,
    pub debuggable: bool,
    pub size: u64,
    /// `<application android:classLoader>` of this APK (`splitClassLoaderNames`).
    pub class_loader_name: Option<String>,
    /// `android:splitTypes` / `android:requiredSplitTypes` (comma separated in the manifest): what this APK provides / needs from other splits
    /// (`base__abi`: the ABI config split of an app bundle).
    pub split_types: Vec<String>,
    pub required_split_types: Vec<String>,
    /// `<application android:hasCode>` of this APK (a split without code is not dexopted and not on the class path).
    pub has_code: bool,
}

/// `<uses-configuration>` (`ConfigurationInfo`, GL ES version aside).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConfigPreference {
    pub req_touch_screen: i32,
    pub req_keyboard_type: i32,
    pub req_navigation: i32,
    pub req_input_features: i32,
}

/// `<attribution>`.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributionTag {
    pub tag: String,
    pub label_res: i32,
}

/// The parsed package (`ParsedPackage`/`AndroidPackage`).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedPackage {
    pub package_name: String,
    pub version_code: i64,
    pub version_name: Option<String>,
    pub base_revision_code: i32,
    pub shared_user_id: Option<String>,
    pub shared_user_label: i32,
    /// `android:sharedUserMaxSdkVersion`: the package leaves its shared user above this SDK.
    pub shared_user_max_sdk_version: Option<i32>,
    pub install_location: i32,
    pub min_sdk: i32,
    pub target_sdk: i32,
    pub signing: SigningDetails,
    pub application: Application,
    pub activities: Vec<Activity>,
    pub receivers: Vec<Activity>,
    pub services: Vec<Service>,
    pub providers: Vec<Provider>,
    pub permissions: Vec<Permission>,
    pub permission_groups: Vec<PermissionGroup>,
    pub uses_permissions: Vec<UsesPermission>,
    pub instrumentations: Vec<Instrumentation>,
    pub uses_features: Vec<UsesFeature>,
    pub uses_libraries: Vec<String>,
    pub uses_optional_libraries: Vec<String>,
    pub uses_native_libraries: Vec<String>,
    pub uses_static_libraries: Vec<UsesLibrary>,
    pub uses_sdk_libraries: Vec<UsesLibrary>,
    pub declared_libraries: Vec<DeclaredLibrary>,
    pub queries_packages: Vec<String>,
    pub queries_intents: Vec<Intent>,
    pub queries_providers: Vec<String>,
    pub protected_broadcasts: Vec<String>,
    pub original_packages: Vec<String>,
    pub adopt_permissions: Vec<String>,
    /// `android:forceQueryable` (honoured for system apps only).
    pub force_queryable: bool,
    pub overlay_target: Option<String>,
    pub required_for_all_users: bool,
    pub native_libs: Vec<NativeLibEntry>,
    /// Base APK first; then splits in install order.
    pub apks: Vec<ApkLite>,
    /// Total bytes of all APKs.
    pub total_size: u64,
    pub compile_sdk_version: i32,
    pub compile_sdk_version_codename: Option<String>,
    pub target_sandbox_version: i32,
    pub config_preferences: Vec<ConfigPreference>,
    /// `<feature-group>`: the features of each group.
    pub feature_groups: Vec<Vec<UsesFeature>>,
    pub attributions: Vec<AttributionTag>,
}

impl ParsedPackage {
    pub fn new(package_name: &str) -> ParsedPackage {
        ParsedPackage {
            package_name: package_name.to_string(),
            version_code: 1,
            version_name: None,
            base_revision_code: 0,
            shared_user_id: None,
            shared_user_label: 0,
            shared_user_max_sdk_version: None,
            install_location: INSTALL_LOCATION_AUTO,
            min_sdk: 1,
            target_sdk: 36,
            signing: SigningDetails::unknown(),
            application: Application { process_name: package_name.to_string(), ..Default::default() },
            activities: vec![],
            receivers: vec![],
            services: vec![],
            providers: vec![],
            permissions: vec![],
            permission_groups: vec![],
            uses_permissions: vec![],
            instrumentations: vec![],
            uses_features: vec![],
            uses_libraries: vec![],
            uses_optional_libraries: vec![],
            uses_native_libraries: vec![],
            uses_static_libraries: vec![],
            uses_sdk_libraries: vec![],
            declared_libraries: vec![],
            queries_packages: vec![],
            queries_intents: vec![],
            queries_providers: vec![],
            protected_broadcasts: vec![],
            original_packages: vec![],
            adopt_permissions: vec![],
            force_queryable: false,
            overlay_target: None,
            required_for_all_users: false,
            native_libs: vec![],
            apks: vec![],
            total_size: 0,
            compile_sdk_version: 0,
            compile_sdk_version_codename: None,
            target_sandbox_version: 1,
            config_preferences: vec![],
            feature_groups: vec![],
            attributions: vec![],
        }
    }

    /// `SplitDependencyLoader.createDependenciesFromPackage`: split index (0 = base, i+1 = i-th split) ->
    /// dependency indexes; only when the app uses isolated split loading and has splits (else empty).
    pub fn split_dependencies(&self) -> Vec<(i32, Vec<i32>)> {
        let splits: Vec<&ApkLite> = self.splits().collect();
        if !self.application.isolated_split_loading || splits.is_empty() {
            return vec![];
        }
        let idx = |name: &str| splits.iter().position(|s| s.split_name.as_deref() == Some(name)).map(|i| i as i32 + 1);
        let mut deps: Vec<(i32, Vec<i32>)> = vec![(0, vec![-1])];
        for (i, s) in splits.iter().enumerate() {
            if s.is_feature_split {
                let target = s.uses_split_name.as_deref().and_then(idx).unwrap_or(0);
                deps.push((i as i32 + 1, vec![target]));
            }
        }
        for (i, s) in splits.iter().enumerate() {
            if s.is_feature_split {
                continue;
            }
            let target = s.config_for_split.as_deref().and_then(idx).unwrap_or(0);
            let me = i as i32 + 1;
            match deps.iter_mut().find(|(k, _)| *k == target) {
                Some((_, v)) => v.push(me),
                None => deps.push((target, vec![me])),
            }
        }
        deps.sort_by_key(|(k, _)| *k);
        deps
    }

    pub fn base_apk(&self) -> Option<&ApkLite> {
        self.apks.first()
    }
    pub fn splits(&self) -> impl Iterator<Item = &ApkLite> {
        self.apks.iter().skip(1)
    }
    pub fn split_names(&self) -> Vec<String> {
        self.splits().filter_map(|s| s.split_name.clone()).collect()
    }
    pub fn is_static_shared_library(&self) -> bool {
        self.declared_libraries.iter().any(|l| l.kind == LIB_STATIC)
    }
    pub fn is_sdk_library(&self) -> bool {
        self.declared_libraries.iter().any(|l| l.kind == LIB_SDK)
    }
    pub fn requests_permission(&self, p: &str) -> bool {
        self.uses_permissions.iter().any(|u| u.name == p)
    }
    /// `AppsFilterUtils.requestsQueryAllPackages`.
    pub fn requests_query_all_packages(&self) -> bool {
        self.requests_permission("android.permission.QUERY_ALL_PACKAGES")
    }
    pub fn all_components(&self) -> impl Iterator<Item = &Component> {
        self.activities.iter().map(|a| &a.c).chain(self.receivers.iter().map(|a| &a.c)).chain(self.services.iter().map(|s| &s.c)).chain(self.providers.iter().map(|p| &p.c))
    }
    pub fn find_activity(&self, class: &str) -> Option<&Activity> {
        self.activities.iter().find(|a| a.c.name == class)
    }
    pub fn find_receiver(&self, class: &str) -> Option<&Activity> {
        self.receivers.iter().find(|a| a.c.name == class)
    }
    pub fn find_service(&self, class: &str) -> Option<&Service> {
        self.services.iter().find(|a| a.c.name == class)
    }
    pub fn find_provider(&self, class: &str) -> Option<&Provider> {
        self.providers.iter().find(|a| a.c.name == class)
    }
    /// Is `class` a component of any kind?
    pub fn has_component(&self, class: &str) -> bool {
        self.all_components().any(|c| c.name == class)
    }
    pub fn component_name(&self, class: &str) -> ComponentName {
        ComponentName::new(&self.package_name, class)
    }
    /// Native ABIs (directory names) the APK carries libraries for.
    pub fn native_abis(&self) -> Vec<String> {
        let mut v: Vec<String> = vec![];
        for l in &self.native_libs {
            if !v.contains(&l.abi) {
                v.push(l.abi.clone());
            }
        }
        v
    }
}

// ---- JSON codec ---------------------------------------------------------------------------------

fn apk_to_json(a: &ApkLite) -> Json {
    Json::obj()
        .with("path", a.path.as_str())
        .with("pkg", a.package_name.as_str())
        .with("split", a.split_name.clone())
        .with("cfg", a.config_for_split.clone())
        .with("feat", a.is_feature_split)
        .with("uses", a.uses_split_name.clone())
        .with("req", a.is_split_required)
        .with("ver", a.version_code)
        .with("rev", a.revision_code)
        .with("loc", a.install_location)
        .with("min", a.min_sdk)
        .with("tgt", a.target_sdk)
        .with("sig", a.signing.to_json())
        .with("dbg", a.debuggable)
        .with("size", a.size)
        .with("cl", a.class_loader_name.clone())
        .with("stypes", &a.split_types)
        .with("rtypes", &a.required_split_types)
        .with("code", a.has_code)
}
fn apk_from_json(j: &Json) -> ApkLite {
    ApkLite {
        path: j.str_or("path", ""),
        package_name: j.str_or("pkg", ""),
        split_name: j.s("split"),
        config_for_split: j.s("cfg"),
        is_feature_split: j.b("feat", false),
        uses_split_name: j.s("uses"),
        is_split_required: j.b("req", false),
        version_code: j.i("ver", 0),
        revision_code: j.i("rev", 0) as i32,
        install_location: j.i("loc", 0) as i32,
        min_sdk: j.i("min", 1) as i32,
        target_sdk: j.i("tgt", 1) as i32,
        signing: j.get("sig").map(SigningDetails::from_json).unwrap_or_default(),
        debuggable: j.b("dbg", false),
        size: j.i("size", 0) as u64,
        class_loader_name: j.s("cl"),
        split_types: j.strs("stypes"),
        required_split_types: j.strs("rtypes"),
        has_code: j.b("code", true),
    }
}

impl ParsedPackage {
    pub fn to_json(&self) -> Json {
        let a = &self.application;
        let app = Json::obj()
            .with("cls", a.class_name.clone())
            .with("proc", a.process_name.as_str())
            .with("en", a.enabled)
            .with("dbg", a.debuggable)
            .with("test", a.test_only)
            .with("pers", a.persistent)
            .with("code", a.has_code)
            .with("xnl", a.extract_native_libs)
            .with("bak", a.allow_backup)
            .with("heap", a.large_heap)
            .with("multi", a.multi_arch)
            .with("clear", a.uses_cleartext_traffic)
            .with("hw", a.hardware_accelerated)
            .with("rtl", a.supports_rtl)
            .with("acud", a.allow_clear_user_data)
            .with("atr", a.allow_task_reparenting)
            .with("game", a.is_game)
            .with("dba", a.direct_boot_aware)
            .with("dpsd", a.default_to_device_protected_storage)
            .with("isl", a.isolated_split_loading)
            .with("lbl", a.label_res)
            .with("nlbl", a.non_localized_label.clone())
            .with("icon", a.icon)
            .with("ricon", a.round_icon)
            .with("logo", a.logo)
            .with("banner", a.banner)
            .with("theme", a.theme)
            .with("desc", a.description_res)
            .with("perm", a.permission.clone())
            .with("aff", a.task_affinity.clone())
            .with("bagent", a.backup_agent.clone())
            .with("manage", a.manage_space_activity.clone())
            .with("cat", a.category)
            .with("meta", meta_to_json(&a.meta_data))
            .with("cl", a.class_loader_name.clone())
            .with("acf", a.app_component_factory.clone())
            .with("zp", a.zygote_preload_name.clone())
            .with("uio", a.ui_options)
            .with("fbc", a.full_backup_content_res)
            .with("der", a.data_extraction_rules_res)
            .with("nsc", a.network_security_config_res)
            .with("lc", a.locale_config_res)
            .with("xp", a.cross_profile)
            .with("gwp", a.gwp_asan_mode)
            .with("mt", a.memtag_mode)
            .with("nhz", a.native_heap_zero_initialized)
            .with("rrx", a.request_raw_external_storage_access.map(|b| Json::Bool(b)).unwrap_or(Json::Null))
            .with("rsw", a.requires_smallest_width_dp)
            .with("cwl", a.compatible_width_limit_dp)
            .with("lwl", a.largest_width_limit_dp);
        let lib = |l: &UsesLibrary| Json::obj().with("n", l.name.as_str()).with("r", l.required).with("v", l.version).with("d", &l.cert_digests);
        Json::obj()
            .with("name", self.package_name.as_str())
            .with("ver", self.version_code)
            .with("vname", self.version_name.clone())
            .with("brev", self.base_revision_code)
            .with("sui", self.shared_user_id.clone())
            .with("suil", self.shared_user_label)
            .with("sumax", self.shared_user_max_sdk_version.map(|v| v as i64).map(Json::Int).unwrap_or(Json::Null))
            .with("loc", self.install_location)
            .with("min", self.min_sdk)
            .with("tgt", self.target_sdk)
            .with("sig", self.signing.to_json())
            .with("app", app)
            .with("act", self.activities.iter().map(|a| a.to_json()).collect::<Vec<_>>())
            .with("rcv", self.receivers.iter().map(|a| a.to_json()).collect::<Vec<_>>())
            .with(
                "svc",
                self.services.iter().map(|s| s.c.to_json().with("fgst", s.foreground_service_type)).collect::<Vec<_>>(),
            )
            .with(
                "prv",
                self.providers
                    .iter()
                    .map(|p| {
                        p.c.to_json()
                            .with("auth", &p.authorities)
                            .with("rp", p.read_permission.clone())
                            .with("wp", p.write_permission.clone())
                            .with("gup", p.grant_uri_permissions)
                            .with("fup", p.force_uri_permissions)
                            .with("mp", p.multiprocess)
                            .with("io", p.init_order)
                            .with("sy", p.syncable)
                    })
                    .collect::<Vec<_>>(),
            )
            .with("perms", self.permissions.iter().map(|p| Json::obj().with("n", p.name.as_str()).with("pl", p.protection_level).with("g", p.group.clone()).with("f", p.flags).with("l", p.label_res).with("res", p.res.to_json())).collect::<Vec<_>>())
            .with("pgrp", self.permission_groups.iter().map(|p| Json::obj().with("n", p.name.as_str()).with("p", p.priority).with("f", p.flags).with("l", p.label_res).with("res", p.res.to_json())).collect::<Vec<_>>())
            .with("uperm", self.uses_permissions.iter().map(|p| Json::obj().with("n", p.name.as_str()).with("max", p.max_sdk_version.map(|v| Json::Int(v as i64)).unwrap_or(Json::Null)).with("f", p.flags)).collect::<Vec<_>>())
            .with("instr", self.instrumentations.iter().map(|p| Json::obj().with("n", p.name.as_str()).with("t", p.target_package.as_str()).with("tp", p.target_processes.clone()).with("hp", p.handle_profiling).with("ft", p.functional_test)).collect::<Vec<_>>())
            .with("feat", self.uses_features.iter().map(|p| Json::obj().with("n", p.name.clone()).with("gl", p.gl_es_version).with("r", p.required)).collect::<Vec<_>>())
            .with("ulib", &self.uses_libraries)
            .with("uolib", &self.uses_optional_libraries)
            .with("unlib", &self.uses_native_libraries)
            .with("uslib", self.uses_static_libraries.iter().map(lib).collect::<Vec<_>>())
            .with("usdk", self.uses_sdk_libraries.iter().map(lib).collect::<Vec<_>>())
            .with("dlib", self.declared_libraries.iter().map(|l| Json::obj().with("n", l.name.as_str()).with("k", l.kind).with("v", l.version)).collect::<Vec<_>>())
            .with("qpkg", &self.queries_packages)
            .with("qint", self.queries_intents.iter().map(|f| f.to_json()).collect::<Vec<_>>())
            .with("qprv", &self.queries_providers)
            .with("pbc", &self.protected_broadcasts)
            .with("orig", &self.original_packages)
            .with("adopt", &self.adopt_permissions)
            .with("fq", self.force_queryable)
            .with("ovl", self.overlay_target.clone())
            .with("rfau", self.required_for_all_users)
            .with("nat", self.native_libs.iter().map(|n| Json::obj().with("a", n.abi.as_str()).with("n", n.name.as_str()).with("s", n.size).with("st", n.stored)).collect::<Vec<_>>())
            .with("apks", self.apks.iter().map(apk_to_json).collect::<Vec<_>>())
            .with("size", self.total_size)
            .with("csdk", self.compile_sdk_version)
            .with("csdkn", self.compile_sdk_version_codename.clone())
            .with("sbx", self.target_sandbox_version)
            .with("cfgp", self.config_preferences.iter().map(|c| Json::obj().with("t", c.req_touch_screen).with("k", c.req_keyboard_type).with("n", c.req_navigation).with("i", c.req_input_features)).collect::<Vec<_>>())
            .with("fgrp", self.feature_groups.iter().map(|g| Json::Arr(g.iter().map(|f| Json::obj().with("n", f.name.clone()).with("gl", f.gl_es_version).with("r", f.required)).collect())).collect::<Vec<_>>())
            .with("attr", self.attributions.iter().map(|a| Json::obj().with("t", a.tag.as_str()).with("l", a.label_res)).collect::<Vec<_>>())
    }

    pub fn from_json(j: &Json) -> ParsedPackage {
        let mut p = ParsedPackage::new(&j.str_or("name", ""));
        p.version_code = j.i("ver", 0);
        p.version_name = j.s("vname");
        p.base_revision_code = j.i("brev", 0) as i32;
        p.shared_user_id = j.s("sui");
        p.shared_user_label = j.i("suil", 0) as i32;
        p.shared_user_max_sdk_version = j.get("sumax").and_then(|v| v.as_i64()).map(|v| v as i32);
        p.install_location = j.i("loc", 0) as i32;
        p.min_sdk = j.i("min", 1) as i32;
        p.target_sdk = j.i("tgt", 1) as i32;
        p.signing = j.get("sig").map(SigningDetails::from_json).unwrap_or_default();
        if let Some(a) = j.get("app") {
            p.application = Application {
                class_name: a.s("cls"),
                process_name: a.str_or("proc", &p.package_name),
                enabled: a.b("en", true),
                debuggable: a.b("dbg", false),
                test_only: a.b("test", false),
                persistent: a.b("pers", false),
                has_code: a.b("code", true),
                extract_native_libs: a.b("xnl", true),
                allow_backup: a.b("bak", true),
                large_heap: a.b("heap", false),
                multi_arch: a.b("multi", false),
                uses_cleartext_traffic: a.b("clear", true),
                hardware_accelerated: a.b("hw", true),
                supports_rtl: a.b("rtl", false),
                allow_clear_user_data: a.b("acud", true),
                allow_task_reparenting: a.b("atr", false),
                is_game: a.b("game", false),
                direct_boot_aware: a.b("dba", false),
                default_to_device_protected_storage: a.b("dpsd", false),
                isolated_split_loading: a.b("isl", false),
                label_res: a.i("lbl", 0) as i32,
                non_localized_label: a.s("nlbl"),
                icon: a.i("icon", 0) as i32,
                round_icon: a.i("ricon", 0) as i32,
                logo: a.i("logo", 0) as i32,
                banner: a.i("banner", 0) as i32,
                theme: a.i("theme", 0) as i32,
                description_res: a.i("desc", 0) as i32,
                permission: a.s("perm"),
                task_affinity: a.s("aff"),
                backup_agent: a.s("bagent"),
                manage_space_activity: a.s("manage"),
                category: a.i("cat", -1) as i32,
                meta_data: meta_from_json(a, "meta"),
                class_loader_name: a.s("cl"),
                app_component_factory: a.s("acf"),
                zygote_preload_name: a.s("zp"),
                ui_options: a.i("uio", 0) as i32,
                full_backup_content_res: a.i("fbc", 0) as i32,
                data_extraction_rules_res: a.i("der", 0) as i32,
                network_security_config_res: a.i("nsc", 0) as i32,
                locale_config_res: a.i("lc", 0) as i32,
                cross_profile: a.b("xp", false),
                gwp_asan_mode: a.i("gwp", -1) as i32,
                memtag_mode: a.i("mt", -1) as i32,
                native_heap_zero_initialized: a.i("nhz", -1) as i32,
                request_raw_external_storage_access: a.get("rrx").and_then(|v| v.as_bool()),
                requires_smallest_width_dp: a.i("rsw", 0) as i32,
                compatible_width_limit_dp: a.i("cwl", 0) as i32,
                largest_width_limit_dp: a.i("lwl", 0) as i32,
            };
        }
        p.activities = j.arr("act").iter().map(Activity::from_json).collect();
        p.receivers = j.arr("rcv").iter().map(Activity::from_json).collect();
        p.services = j.arr("svc").iter().map(|s| Service { c: Component::from_json(s), foreground_service_type: s.i("fgst", 0) as i32 }).collect();
        p.providers = j
            .arr("prv")
            .iter()
            .map(|s| Provider {
                c: Component::from_json(s),
                authorities: s.strs("auth"),
                read_permission: s.s("rp"),
                write_permission: s.s("wp"),
                grant_uri_permissions: s.b("gup", false),
                force_uri_permissions: s.b("fup", false),
                multiprocess: s.b("mp", false),
                init_order: s.i("io", 0) as i32,
                syncable: s.b("sy", false),
            })
            .collect();
        p.permissions = j.arr("perms").iter().map(|x| Permission { name: x.str_or("n", ""), protection_level: x.i("pl", 0) as i32, group: x.s("g"), flags: x.i("f", 0) as i32, label_res: x.i("l", 0) as i32, res: x.get("res").map(ItemRes::from_json).unwrap_or_default() }).collect();
        p.permission_groups = j.arr("pgrp").iter().map(|x| PermissionGroup { name: x.str_or("n", ""), priority: x.i("p", 0) as i32, flags: x.i("f", 0) as i32, label_res: x.i("l", 0) as i32, res: x.get("res").map(ItemRes::from_json).unwrap_or_default() }).collect();
        p.uses_permissions = j.arr("uperm").iter().map(|x| UsesPermission { name: x.str_or("n", ""), max_sdk_version: x.get("max").and_then(|v| v.as_i64()).map(|v| v as i32), flags: x.i("f", 0) as i32 }).collect();
        p.instrumentations = j.arr("instr").iter().map(|x| Instrumentation { name: x.str_or("n", ""), target_package: x.str_or("t", ""), target_processes: x.s("tp"), handle_profiling: x.b("hp", false), functional_test: x.b("ft", false) }).collect();
        p.uses_features = j.arr("feat").iter().map(|x| UsesFeature { name: x.s("n"), gl_es_version: x.i("gl", 0) as u32, required: x.b("r", true) }).collect();
        p.uses_libraries = j.strs("ulib");
        p.uses_optional_libraries = j.strs("uolib");
        p.uses_native_libraries = j.strs("unlib");
        let lib = |x: &Json| UsesLibrary { name: x.str_or("n", ""), required: x.b("r", true), version: x.i("v", -1), cert_digests: x.strs("d") };
        p.uses_static_libraries = j.arr("uslib").iter().map(lib).collect();
        p.uses_sdk_libraries = j.arr("usdk").iter().map(lib).collect();
        p.declared_libraries = j.arr("dlib").iter().map(|x| DeclaredLibrary { name: x.str_or("n", ""), kind: x.i("k", 0) as i32, version: x.i("v", -1) }).collect();
        p.queries_packages = j.strs("qpkg");
        p.queries_intents = j.arr("qint").iter().map(Intent::from_json).collect();
        p.queries_providers = j.strs("qprv");
        p.protected_broadcasts = j.strs("pbc");
        p.original_packages = j.strs("orig");
        p.adopt_permissions = j.strs("adopt");
        p.force_queryable = j.b("fq", false);
        p.overlay_target = j.s("ovl");
        p.required_for_all_users = j.b("rfau", false);
        p.native_libs = j.arr("nat").iter().map(|x| NativeLibEntry { abi: x.str_or("a", ""), name: x.str_or("n", ""), size: x.i("s", 0) as u64, stored: x.b("st", false) }).collect();
        p.apks = j.arr("apks").iter().map(apk_from_json).collect();
        p.total_size = j.i("size", 0) as u64;
        p.compile_sdk_version = j.i("csdk", 0) as i32;
        p.compile_sdk_version_codename = j.s("csdkn");
        p.target_sandbox_version = j.i("sbx", 1) as i32;
        p.config_preferences = j.arr("cfgp").iter().map(|c| ConfigPreference { req_touch_screen: c.i("t", 0) as i32, req_keyboard_type: c.i("k", 0) as i32, req_navigation: c.i("n", 0) as i32, req_input_features: c.i("i", 0) as i32 }).collect();
        p.feature_groups = j.arr("fgrp").iter().map(|g| g.as_arr().iter().map(|x| UsesFeature { name: x.s("n"), gl_es_version: x.i("gl", 0) as u32, required: x.b("r", true) }).collect()).collect();
        p.attributions = j.arr("attr").iter().map(|a| AttributionTag { tag: a.str_or("t", ""), label_res: a.i("l", 0) as i32 }).collect();
        p
    }
}

// ---- the source of parsed packages --------------------------------------------------------------

/// Why an APK could not be parsed: a `PackageManager.INSTALL_PARSE_FAILED_*` (or `INSTALL_FAILED_*`)
/// code plus a message (`PackageParserException`).
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub code: i32,
    pub message: String,
}

impl ParseError {
    pub fn new(code: i32, message: &str) -> ParseError {
        ParseError { code, message: message.to_string() }
    }
}

/// `skip_verify`-style parse flags.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ParseFlags {
    /// Skip signature verification (the boot scan of the system image does not verify).
    pub skip_verify: bool,
}

/// Where parsed packages come from. The production implementation is an adapter over `rbapk` (APK zip +
/// AXML + signature verification); tests use [`crate::testing::FakeSource`].
///
/// `parse_lite` is the cheap `ApkLite` read (manifest header + signing details only: used to validate
/// splits before the full parse); `parse_package` parses a package: either a single APK file or a
/// directory holding `base.apk` and `split_*.apk` (a "cluster", `ParsingPackageUtils.parseClusterPackage`).
pub trait PackageSource {
    fn parse_lite(&mut self, path: &str, flags: ParseFlags) -> Result<ApkLite, ParseError>;
    fn parse_package(&mut self, path: &str, flags: ParseFlags) -> Result<ParsedPackage, ParseError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::PkgBuilder;

    #[test]
    fn permission_group_resources_survive_the_parsed_package_cache() {
        let mut p = PkgBuilder::new("android").build();
        p.permission_groups.push(PermissionGroup {
            name: "android.permission-group.CAMERA".into(),
            priority: 1100,
            flags: 3,
            label_res: 0x0104_0001,
            res: ItemRes { icon: 0x0108_0002, description_res: 0x0104_0003, request_res: 0x0104_0004, request_detail_res: 5, background_request_res: 6, background_request_detail_res: 7, label: Some("Camera".into()), ..Default::default() },
        });
        p.permissions.push(Permission { name: "android.permission.CAMERA".into(), protection_level: 1, group: Some("android.permission-group.CAMERA".into()), flags: 0, label_res: 9, res: ItemRes { icon: 10, description_res: 11, ..Default::default() } });
        let back = ParsedPackage::from_json(&Json::parse(&p.to_json().to_string_pretty()).unwrap());
        assert_eq!(back.permission_groups, p.permission_groups);
        assert_eq!(back.permissions, p.permissions);
    }

    #[test]
    fn json_round_trip_full_package() {
        let p = PkgBuilder::new("com.example.full")
            .version(7)
            .shared_user("android.uid.foo")
            .signed_by(b"A")
            .launcher_activity("com.example.full.Main")
            .service("com.example.full.Svc", true, &[IntentFilter::new().action("com.x.BIND")])
            .provider("com.example.full.Prov", "auth.one;auth.two", true)
            .receiver("com.example.full.Rcv", true, &[IntentFilter::new().action("a.b.C").priority(5)])
            .uses_permission("android.permission.INTERNET")
            .permission("com.example.full.PERM", 2)
            .queries_package("com.other")
            .queries_intent(Intent::new(ACTION_VIEW).with_data("https://*"))
            .native_lib("arm64-v8a", "libx.so")
            .uses_library("org.apache.http.legacy", false)
            .build();
        let text = p.to_json().to_string_pretty();
        let back = ParsedPackage::from_json(&Json::parse(&text).unwrap());
        assert_eq!(back, p);
    }
}
