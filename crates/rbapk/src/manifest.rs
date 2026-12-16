//! `AndroidManifest.xml` model and parser (what `PackageParser`/`ParsingPackageUtils`
//! extract, for Android 16 / API 36).
//!
//! The parser works on the binary-XML tree ([`XmlDocument`]). Every model struct keeps
//! the complete list of raw attributes (`attributes`), so attributes this crate does not
//! know about are preserved, never rejected. Attributes are matched by *name* in the
//! `android` namespace.
//!
//! Boolean/integer attributes that are resource references (`@bool/foo`) are resolved
//! when a resolver is supplied ([`ApkManifest::parse_with`]); without one they read as
//! "unset".

use crate::axml::{Attribute, Element, XmlDocument};
use crate::error::{Error, Result};
use crate::value::Value;
use std::ops::Deref;

/// `Build.VERSION_CODES.CUR_DEVELOPMENT`.
pub const CUR_DEVELOPMENT: i32 = 10000;
const S: i32 = 31;
const JELLY_BEAN_MR1: i32 = 17;

/// `ParsingUtils.buildClassName`: `.Foo` and `Foo` are relative to the package.
pub fn build_class_name(pkg: &str, cls: &str) -> Option<String> {
    if cls.is_empty() {
        return None;
    }
    if cls.starts_with('.') {
        return Some(format!("{pkg}{cls}"));
    }
    if !cls.contains('.') {
        return Some(format!("{pkg}.{cls}"));
    }
    Some(cls.to_string())
}

/// `ComponentParseUtils.buildProcessName` (without the separate-process debug option).
fn build_process_name(pkg: &str, def: Option<&str>, proc_: Option<&str>) -> Option<String> {
    match proc_ {
        None | Some("") => def.map(|s| s.to_string()),
        Some(p) if p.starts_with(':') && p.len() > 1 => Some(format!("{pkg}{p}")),
        Some(p) => Some(p.to_string()),
    }
}

// ---------------------------------------------------------------------------------------
// Attribute access helper

type Resolver<'a> = Option<&'a dyn Fn(&Value) -> Option<Value>>;

struct A<'a> {
    e: &'a Element,
    res: Resolver<'a>,
}

impl<'a> A<'a> {
    fn new(e: &'a Element, res: Resolver<'a>) -> Self {
        A { e, res }
    }
    fn attr(&self, name: &str) -> Option<&'a Attribute> {
        self.e.android(name)
    }
    fn has(&self, name: &str) -> bool {
        self.attr(name).is_some()
    }
    fn value(&self, name: &str) -> Option<Value> {
        self.attr(name).map(|a| a.value.clone())
    }
    /// Value with reference chains followed when a resolver is available.
    fn resolved(&self, name: &str) -> Option<Value> {
        let a = self.attr(name)?;
        match (&a.value, self.res) {
            (Value::Reference(_) | Value::DynamicReference(_), Some(r)) => r(&a.value),
            (Value::Null(_), _) => None,
            (v, _) => Some(v.clone()),
        }
    }
    fn string(&self, name: &str) -> Option<String> {
        let a = self.attr(name)?;
        match self.resolved(name) {
            Some(Value::String(s)) => Some(s),
            Some(Value::Null(_)) | None => match &a.value {
                Value::String(s) => Some(s.clone()),
                _ => None,
            },
            Some(other) => Some(other.to_string()),
        }
    }
    fn bool(&self, name: &str) -> Option<bool> {
        self.resolved(name).and_then(|v| v.as_bool())
    }
    fn int(&self, name: &str) -> Option<i32> {
        self.resolved(name).and_then(|v| v.as_i32())
    }
    fn float(&self, name: &str) -> Option<f32> {
        match self.resolved(name)? {
            Value::Float(f) => Some(f),
            Value::Int(i) => Some(i as f32),
            _ => None,
        }
    }
    /// Plain (no namespace) attribute, e.g. `package`.
    fn plain(&self, name: &str) -> Option<String> {
        self.e
            .plain(name)
            .and_then(|a| a.string().map(|s| s.to_string()))
    }
    fn plain_value(&self, name: &str) -> Option<Value> {
        self.e.plain(name).map(|a| a.value.clone())
    }
}

pub trait HasAttributes {
    fn attributes(&self) -> &[Attribute];
    /// Typed value of any attribute (`android:` namespace) by name.
    fn attr(&self, name: &str) -> Option<&Value> {
        self.attributes()
            .iter()
            .find(|a| a.is_android() && a.name == name)
            .map(|a| &a.value)
    }
    fn attr_bool(&self, name: &str) -> Option<bool> {
        self.attr(name).and_then(|v| v.as_bool())
    }
    fn attr_int(&self, name: &str) -> Option<i32> {
        self.attr(name).and_then(|v| v.as_i32())
    }
    fn attr_str(&self, name: &str) -> Option<&str> {
        self.attr(name).and_then(|v| v.as_str())
    }
}

macro_rules! has_attrs {
    ($($t:ty),*) => { $(impl HasAttributes for $t { fn attributes(&self) -> &[Attribute] { &self.attributes } })* };
}

// ---------------------------------------------------------------------------------------
// Model

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SdkVersion {
    /// Numeric level (when the attribute is an integer).
    pub version: Option<i32>,
    /// Codename (when the attribute is a string like "VanillaIceCream").
    pub codename: Option<String>,
}

impl SdkVersion {
    fn from_value(v: Option<&Value>) -> SdkVersion {
        match v {
            Some(Value::String(s)) => match s.trim().parse::<i32>() {
                Ok(n) => SdkVersion {
                    version: Some(n),
                    codename: None,
                },
                Err(_) => SdkVersion {
                    version: None,
                    codename: Some(s.clone()),
                },
            },
            Some(v) => SdkVersion {
                version: v.as_i32(),
                codename: None,
            },
            None => SdkVersion::default(),
        }
    }
    pub fn is_set(&self) -> bool {
        self.version.is_some() || self.codename.is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsesSdk {
    pub min: SdkVersion,
    pub target: SdkVersion,
    pub max: Option<i32>,
    pub attributes: Vec<Attribute>,
}

impl Default for UsesSdk {
    fn default() -> Self {
        UsesSdk {
            min: SdkVersion {
                version: Some(1),
                codename: None,
            },
            target: SdkVersion::default(),
            max: None,
            attributes: vec![],
        }
    }
}

impl UsesSdk {
    /// `computeMinSdkVersion`.
    pub fn min_sdk(
        &self,
        platform_sdk: i32,
        platform_codenames: &[&str],
    ) -> std::result::Result<i32, String> {
        match &self.min.codename {
            None => {
                let v = self.min.version.unwrap_or(1);
                if v <= platform_sdk {
                    Ok(v)
                } else {
                    Err(format!(
                        "Requires newer sdk version #{v} (current version is #{platform_sdk})"
                    ))
                }
            }
            Some(c) if platform_codenames.contains(&c.as_str()) => Ok(CUR_DEVELOPMENT),
            Some(c) => Err(format!("Requires development platform {c}")),
        }
    }
    /// `computeTargetSdkVersion` (target defaults to the minimum).
    pub fn target_sdk(&self, platform_codenames: &[&str]) -> std::result::Result<i32, String> {
        let t = if self.target.is_set() {
            &self.target
        } else {
            &self.min
        };
        match &t.codename {
            None => Ok(t.version.unwrap_or(1)),
            Some(c) if platform_codenames.contains(&c.as_str()) => Ok(CUR_DEVELOPMENT),
            Some(c) => Err(format!("Requires development platform {c}")),
        }
    }
    /// Target level assuming a released platform (codenames map to `CUR_DEVELOPMENT`).
    pub fn target_sdk_or_dev(&self) -> i32 {
        let t = if self.target.is_set() {
            &self.target
        } else {
            &self.min
        };
        t.version.unwrap_or(if t.codename.is_some() {
            CUR_DEVELOPMENT
        } else {
            1
        })
    }
    pub fn min_sdk_or_dev(&self) -> i32 {
        self.min.version.unwrap_or(if self.min.codename.is_some() {
            CUR_DEVELOPMENT
        } else {
            1
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsesPermission {
    /// The element it came from: "uses-permission", "uses-permission-sdk-23" or
    /// "uses-permission-sdk-m".
    pub element: String,
    pub name: String,
    pub min_sdk_version: Option<i32>,
    pub max_sdk_version: Option<i32>,
    pub required_features: Vec<String>,
    pub required_not_features: Vec<String>,
    /// `android:usesPermissionFlags` (bit 0 = neverForLocation).
    pub flags: i32,
    pub purposes: Vec<String>,
    pub attributes: Vec<Attribute>,
}

impl UsesPermission {
    pub const NEVER_FOR_LOCATION: i32 = 0x1;
    /// `uses-permission-sdk-23`/`-m` only apply to apps targeting API 23+.
    pub fn is_sdk23_only(&self) -> bool {
        self.element != "uses-permission"
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Permission {
    pub name: String,
    /// Raw `android:protectionLevel` (base in the low 4 bits, flags above).
    pub protection_level: i32,
    pub permission_group: Option<String>,
    pub label: Option<Value>,
    pub description: Option<Value>,
    pub icon: Option<Value>,
    pub round_icon: Option<Value>,
    pub logo: Option<Value>,
    pub banner: Option<Value>,
    /// `android:permissionFlags` (hidden = 1, removed = 2, ...).
    pub flags: i32,
    pub background_permission: Option<String>,
    pub attributes: Vec<Attribute>,
}

impl Permission {
    pub const PROTECTION_NORMAL: i32 = 0;
    pub const PROTECTION_DANGEROUS: i32 = 1;
    pub const PROTECTION_SIGNATURE: i32 = 2;
    pub const PROTECTION_SIGNATURE_OR_SYSTEM: i32 = 3;
    pub const PROTECTION_MASK_BASE: i32 = 0xf;
    pub fn protection_base(&self) -> i32 {
        self.protection_level & Self::PROTECTION_MASK_BASE
    }
    pub fn protection_flags(&self) -> i32 {
        self.protection_level & !Self::PROTECTION_MASK_BASE
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionGroup {
    pub name: String,
    pub label: Option<Value>,
    pub description: Option<Value>,
    pub icon: Option<Value>,
    pub round_icon: Option<Value>,
    pub logo: Option<Value>,
    pub banner: Option<Value>,
    pub priority: i32,
    pub request: Option<Value>,
    /// `android:requestDetail`, `backgroundRequest`, `backgroundRequestDetail` (resource references).
    pub request_detail: Option<Value>,
    pub background_request: Option<Value>,
    pub background_request_detail: Option<Value>,
    /// `android:permissionGroupFlags`.
    pub flags: i32,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionTree {
    pub name: String,
    pub label: Option<Value>,
    pub icon: Option<Value>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsesFeature {
    pub name: Option<String>,
    /// `android:glEsVersion` (major << 16 | minor).
    pub gl_es_version: Option<u32>,
    pub required: bool,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeatureGroup {
    pub features: Vec<UsesFeature>,
}

/// `<uses-library>`, `<uses-native-library>`, `<uses-sdk-library>`, `<uses-static-library>`,
/// `<uses-package>`.
#[derive(Debug, Clone, PartialEq)]
pub struct UsesLibrary {
    pub name: String,
    pub required: bool,
    /// uses-sdk-library / uses-static-library: `versionMajor` (or static `version`).
    pub version_major: Option<i64>,
    /// SHA-256 digests (lowercase hex, colons removed) of the allowed library certificates.
    pub cert_digests: Vec<String>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Queries {
    pub packages: Vec<String>,
    pub intents: Vec<IntentFilter>,
    /// Content provider authorities.
    pub providers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SupportsScreens {
    pub small_screens: Option<bool>,
    pub normal_screens: Option<bool>,
    pub large_screens: Option<bool>,
    pub xlarge_screens: Option<bool>,
    pub resizeable: Option<bool>,
    pub any_density: Option<bool>,
    pub requires_smallest_width_dp: Option<i32>,
    pub compatible_width_limit_dp: Option<i32>,
    pub largest_width_limit_dp: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsesConfiguration {
    pub req_touch_screen: Option<i32>,
    pub req_keyboard_type: Option<i32>,
    pub req_hard_keyboard: Option<bool>,
    pub req_navigation: Option<i32>,
    pub req_five_way_nav: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Instrumentation {
    pub name: String,
    pub target_package: Option<String>,
    pub target_processes: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
    pub label: Option<Value>,
    pub icon: Option<Value>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub target_package: Option<String>,
    pub target_name: Option<String>,
    pub category: Option<String>,
    pub priority: i32,
    pub is_static: bool,
    pub required_system_property_name: Option<String>,
    pub required_system_property_value: Option<String>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribution {
    pub tag: String,
    pub label: Option<Value>,
    pub inherit_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub value: Option<Value>,
    /// `android:resource` (a resource reference).
    pub resource: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetaData {
    pub name: String,
    pub value: Option<Value>,
    pub resource: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessDecl {
    pub process: Option<String>,
    pub deny_permissions: Vec<String>,
    pub allow_permissions: Vec<String>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct IntentData {
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub port: Option<String>,
    pub path: Option<String>,
    pub path_prefix: Option<String>,
    pub path_pattern: Option<String>,
    pub path_advanced_pattern: Option<String>,
    pub path_suffix: Option<String>,
    pub mime_type: Option<String>,
    pub mime_group: Option<String>,
    pub ssp: Option<String>,
    pub ssp_prefix: Option<String>,
    pub ssp_pattern: Option<String>,
    pub ssp_advanced_pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct IntentFilter {
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub data: Vec<IntentData>,
    pub priority: i32,
    pub order: i32,
    pub auto_verify: bool,
    pub label: Option<Value>,
    pub icon: Option<Value>,
    pub round_icon: Option<Value>,
    pub visible_to_instant_apps: bool,
    pub attributes: Vec<Attribute>,
}

impl IntentFilter {
    pub fn has_action(&self, a: &str) -> bool {
        self.actions.iter().any(|x| x == a)
    }
    pub fn has_category(&self, c: &str) -> bool {
        self.categories.iter().any(|x| x == c)
    }
    /// Is this a launcher entry (`MAIN` + `LAUNCHER`)?
    pub fn is_launcher(&self) -> bool {
        self.has_action("android.intent.action.MAIN")
            && self.has_category("android.intent.category.LAUNCHER")
    }
    pub fn is_home(&self) -> bool {
        self.has_action("android.intent.action.MAIN")
            && self.has_category("android.intent.category.HOME")
    }
}

has_attrs!(
    UsesSdk,
    UsesPermission,
    Permission,
    PermissionGroup,
    PermissionTree,
    UsesFeature,
    UsesLibrary,
    Instrumentation,
    Overlay,
    ProcessDecl,
    IntentFilter
);

/// Fields common to activities, services, receivers and providers.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    /// Fully qualified class name (`.Foo` / `Foo` resolved against the package).
    pub name: String,
    /// The name exactly as written.
    pub raw_name: String,
    /// `android:enabled` (default true).
    pub enabled: bool,
    /// `android:exported` if declared.
    pub exported_declared: Option<bool>,
    /// Effective `exported` per Android 16 rules (see [`ApkManifest::warnings`]).
    pub exported: bool,
    /// `android:process` as written.
    pub process: Option<String>,
    /// Effective process name (component process, else the application's, else the package).
    pub process_name: String,
    pub permission: Option<String>,
    pub label: Option<Value>,
    pub icon: Option<Value>,
    pub round_icon: Option<Value>,
    pub logo: Option<Value>,
    pub banner: Option<Value>,
    pub description: Option<Value>,
    pub direct_boot_aware: bool,
    pub split_name: Option<String>,
    pub intent_filters: Vec<IntentFilter>,
    pub meta_data: Vec<MetaData>,
    pub properties: Vec<Property>,
    pub attributes: Vec<Attribute>,
    /// Line of the element in the source XML (0 if unknown).
    pub line: u32,
}

impl HasAttributes for Component {
    fn attributes(&self) -> &[Attribute] {
        &self.attributes
    }
}

impl Component {
    pub fn meta(&self, name: &str) -> Option<&MetaData> {
        self.meta_data.iter().find(|m| m.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WindowLayout {
    pub default_width: Option<Value>,
    pub default_height: Option<Value>,
    pub gravity: i32,
    pub min_width: Option<i32>,
    pub min_height: Option<i32>,
    pub window_layout_affinity: Option<String>,
}

/// `<activity>`, `<activity-alias>` and `<receiver>` (Android models receivers as
/// activities too).
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub component: Component,
    pub is_alias: bool,
    pub is_receiver: bool,
    /// Alias only: the fully qualified target activity.
    pub target_activity: Option<String>,
    pub theme: Option<Value>,
    /// 0 standard, 1 singleTop, 2 singleTask, 3 singleInstance, 4 singleInstancePerTask.
    pub launch_mode: i32,
    /// Effective task affinity (None = explicitly empty).
    pub task_affinity: Option<String>,
    /// `SCREEN_ORIENTATION_*`; -1 = unspecified.
    pub screen_orientation: i32,
    /// `ActivityInfo.CONFIG_*` bit mask.
    pub config_changes: u32,
    pub window_soft_input_mode: i32,
    /// 0 none, 1 intoExisting, 2 always, 3 never.
    pub document_launch_mode: i32,
    pub allow_embedded: bool,
    pub resizeable_activity: Option<bool>,
    pub parent_activity_name: Option<String>,
    pub ui_options: Option<i32>,
    pub color_mode: i32,
    pub exclude_from_recents: bool,
    pub no_history: bool,
    pub multiprocess: bool,
    pub hardware_accelerated: Option<bool>,
    pub show_when_locked: bool,
    pub turn_screen_on: bool,
    pub supports_picture_in_picture: bool,
    pub immersive: bool,
    pub finish_on_task_launch: bool,
    pub clear_task_on_launch: bool,
    pub always_retain_task_state: bool,
    pub allow_task_reparenting: Option<bool>,
    pub state_not_needed: bool,
    pub show_for_all_users: bool,
    pub lock_task_mode: i32,
    pub persistable_mode: Option<i32>,
    pub max_recents: Option<i32>,
    pub min_aspect_ratio: Option<f32>,
    pub max_aspect_ratio: Option<f32>,
    pub enable_on_back_invoked_callback: Option<bool>,
    pub window_layout: Option<WindowLayout>,
}

impl Deref for Activity {
    type Target = Component;
    fn deref(&self) -> &Component {
        &self.component
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub component: Component,
    pub stop_with_task: bool,
    pub isolated_process: bool,
    pub external_service: bool,
    pub use_app_zygote: bool,
    pub allow_shared_isolated_process: bool,
    pub single_user: bool,
    /// `android:foregroundServiceType` bit mask (see [`foreground_service_type_names`]).
    pub foreground_service_type: u32,
}

impl Deref for Service {
    type Target = Component;
    fn deref(&self) -> &Component {
        &self.component
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UriPermissionPattern {
    pub path: Option<String>,
    pub path_prefix: Option<String>,
    pub path_pattern: Option<String>,
    pub path_advanced_pattern: Option<String>,
    pub path_suffix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PathPermission {
    pub pattern: UriPermissionPattern,
    pub permission: Option<String>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub component: Component,
    /// `android:authorities` split at ';'.
    pub authorities: Vec<String>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
    pub grant_uri_permissions: bool,
    pub force_uri_permissions: bool,
    pub multiprocess: bool,
    pub init_order: i32,
    pub syncable: bool,
    pub single_user: bool,
    pub grant_uri_permission_patterns: Vec<UriPermissionPattern>,
    pub path_permissions: Vec<PathPermission>,
}

impl Deref for Provider {
    type Target = Component;
    fn deref(&self) -> &Component {
        &self.component
    }
}

/// The `<application>` element.
#[derive(Debug, Clone, PartialEq)]
pub struct Application {
    /// Fully qualified `android:name` (the Application subclass), if any.
    pub name: Option<String>,
    pub label: Option<Value>,
    pub icon: Option<Value>,
    pub round_icon: Option<Value>,
    pub logo: Option<Value>,
    pub banner: Option<Value>,
    pub theme: Option<Value>,
    pub description: Option<Value>,
    /// `android:process` as written.
    pub process: Option<String>,
    /// Effective process name (defaults to the package).
    pub process_name: String,
    pub permission: Option<String>,
    /// Effective task affinity (defaults to the package; None = explicitly empty).
    pub task_affinity: Option<String>,
    pub enabled: bool,
    pub debuggable: bool,
    pub allow_backup: bool,
    pub persistent: bool,
    /// `android:forceQueryable` (honoured for system apps only).
    pub force_queryable: bool,
    /// `android:requiredForAllUsers`.
    pub required_for_all_users: bool,
    /// `android:hasCode` (default true).
    pub has_code: bool,
    pub uses_cleartext_traffic: Option<bool>,
    pub request_legacy_external_storage: Option<bool>,
    pub preserve_legacy_external_storage: bool,
    pub large_heap: bool,
    pub extract_native_libs: bool,
    pub app_component_factory: Option<String>,
    pub backup_agent: Option<String>,
    pub manage_space_activity: Option<String>,
    pub zygote_preload_name: Option<String>,
    pub network_security_config: Option<Value>,
    pub full_backup_content: Option<Value>,
    pub data_extraction_rules: Option<Value>,
    pub supports_rtl: bool,
    pub resizeable_activity: Option<bool>,
    pub allow_task_reparenting: bool,
    pub hardware_accelerated: bool,
    pub test_only: bool,
    pub is_game: bool,
    pub vm_safe_mode: bool,
    pub kill_after_restore: bool,
    pub restore_any_version: bool,
    pub full_backup_only: bool,
    pub direct_boot_aware: bool,
    pub default_to_device_protected_storage: bool,
    pub allow_clear_user_data: bool,
    pub uses_non_sdk_api: bool,
    pub enable_on_back_invoked_callback: Option<bool>,
    pub required_account_type: Option<String>,
    pub restricted_account_type: Option<String>,
    pub ui_options: i32,
    pub app_category: Option<i32>,
    pub class_loader: Option<String>,
    /// `<profileable>`
    pub profileable: bool,
    pub profileable_by_shell: bool,
    pub activities: Vec<Activity>,
    pub activity_aliases: Vec<Activity>,
    pub receivers: Vec<Activity>,
    pub services: Vec<Service>,
    pub providers: Vec<Provider>,
    pub meta_data: Vec<MetaData>,
    pub properties: Vec<Property>,
    pub processes: Vec<ProcessDecl>,
    pub attributes: Vec<Attribute>,
}

has_attrs!(Application);

impl Application {
    pub fn meta(&self, name: &str) -> Option<&MetaData> {
        self.meta_data.iter().find(|m| m.name == name)
    }
}

/// The parsed manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct ApkManifest {
    pub package: String,
    pub version_code: i32,
    pub version_code_major: i32,
    pub version_name: Option<Value>,
    pub shared_user_id: Option<String>,
    pub shared_user_label: Option<Value>,
    /// `android:sharedUserMaxSdkVersion`: the package leaves its shared user above this SDK.
    pub shared_user_max_sdk_version: Option<i32>,
    /// `android:installLocation`: 0 auto, 1 internalOnly, 2 preferExternal.
    pub install_location: Option<i32>,
    pub compile_sdk_version: Option<i32>,
    pub compile_sdk_version_codename: Option<String>,
    /// Plain `platformBuildVersionCode` / `platformBuildVersionName` (set by aapt).
    pub platform_build_version_code: Option<Value>,
    pub platform_build_version_name: Option<Value>,
    pub target_sandbox_version: Option<i32>,
    pub revision_code: Option<i32>,
    // splits
    pub split: Option<String>,
    pub config_for_split: Option<String>,
    pub is_feature_split: bool,
    pub is_split_required: bool,
    pub split_types: Option<String>,
    pub required_split_types: Option<String>,
    pub uses_splits: Vec<String>,
    pub uses_sdk: UsesSdk,
    pub uses_permissions: Vec<UsesPermission>,
    pub permissions: Vec<Permission>,
    pub permission_groups: Vec<PermissionGroup>,
    pub permission_trees: Vec<PermissionTree>,
    pub uses_features: Vec<UsesFeature>,
    pub feature_groups: Vec<FeatureGroup>,
    pub uses_libraries: Vec<UsesLibrary>,
    pub uses_native_libraries: Vec<UsesLibrary>,
    pub uses_static_libraries: Vec<UsesLibrary>,
    pub uses_sdk_libraries: Vec<UsesLibrary>,
    /// `<sdk-library>`/`<static-library>`/`<library>` declarations (provider side).
    pub declared_libraries: Vec<(String, UsesLibrary)>,
    pub queries: Vec<Queries>,
    pub supports_screens: Option<SupportsScreens>,
    pub compatible_screens: Vec<(Option<i32>, Option<i32>)>,
    pub uses_configurations: Vec<UsesConfiguration>,
    pub uses_gl_textures: Vec<String>,
    pub instrumentations: Vec<Instrumentation>,
    pub protected_broadcasts: Vec<String>,
    pub original_packages: Vec<String>,
    pub adopt_permissions: Vec<String>,
    pub overlay: Option<Overlay>,
    pub attributions: Vec<Attribution>,
    pub properties: Vec<Property>,
    pub restrict_update_hash: Option<String>,
    pub application: Application,
    /// All attributes of the `<manifest>` element.
    pub attributes: Vec<Attribute>,
    /// Elements this parser did not interpret (names).
    pub unknown_elements: Vec<String>,
    /// Non-fatal problems Android would flag (e.g. missing `android:exported` when
    /// targeting 31+, intent filters without actions).
    pub warnings: Vec<String>,
}

has_attrs!(ApkManifest);

impl ApkManifest {
    /// `versionCode | versionCodeMajor << 32`.
    pub fn long_version_code(&self) -> i64 {
        ((self.version_code_major as i64) << 32) | (self.version_code as u32 as i64)
    }
    pub fn version_name_str(&self) -> Option<&str> {
        self.version_name.as_ref().and_then(|v| v.as_str())
    }
    /// Target SDK level (codenames are `CUR_DEVELOPMENT`).
    pub fn target_sdk(&self) -> i32 {
        self.uses_sdk.target_sdk_or_dev()
    }
    pub fn min_sdk(&self) -> i32 {
        self.uses_sdk.min_sdk_or_dev()
    }
    /// All activities, aliases and receivers.
    pub fn all_activities(&self) -> impl Iterator<Item = &Activity> {
        let a = &self.application;
        a.activities
            .iter()
            .chain(a.activity_aliases.iter())
            .chain(a.receivers.iter())
    }
    /// Launcher activities and aliases (`MAIN`/`LAUNCHER` intent filter).
    pub fn launcher_activities(&self) -> Vec<&Activity> {
        let a = &self.application;
        a.activities
            .iter()
            .chain(a.activity_aliases.iter())
            .filter(|x| x.intent_filters.iter().any(|f| f.is_launcher()))
            .collect()
    }
    /// Permissions requested for a device running `platform_sdk`, applying the
    /// `maxSdkVersion`/`minSdkVersion` and `uses-permission-sdk-23` rules. Feature
    /// conditions are not evaluated.
    pub fn requested_permissions(&self, platform_sdk: i32) -> Vec<&UsesPermission> {
        let target = self.target_sdk();
        self.uses_permissions
            .iter()
            .filter(|p| !(p.is_sdk23_only() && target < 23))
            .filter(|p| p.min_sdk_version.is_none_or(|m| platform_sdk >= m))
            .filter(|p| p.max_sdk_version.is_none_or(|m| platform_sdk <= m))
            .collect()
    }
    /// Names of `<uses-library>` entries that are required / optional (rbpm keeps two lists).
    pub fn uses_libraries_required(&self) -> impl Iterator<Item = &str> {
        self.uses_libraries
            .iter()
            .filter(|l| l.required)
            .map(|l| l.name.as_str())
    }
    pub fn uses_libraries_optional(&self) -> impl Iterator<Item = &str> {
        self.uses_libraries
            .iter()
            .filter(|l| !l.required)
            .map(|l| l.name.as_str())
    }
    pub fn find_activity(&self, class: &str) -> Option<&Activity> {
        self.all_activities().find(|a| a.name == class)
    }

    /// Parse without resolving resource references in boolean/int attributes.
    pub fn parse(doc: &XmlDocument) -> Result<ApkManifest> {
        Self::parse_with(doc, None)
    }

    /// Parse; `resolve` maps a reference value to its final value (so that
    /// `android:enabled="@bool/x"` works).
    pub fn parse_with(doc: &XmlDocument, resolve: Resolver) -> Result<ApkManifest> {
        let root = &doc.root;
        if root.name != "manifest" || root.namespace.is_some() {
            return Err(Error::Manifest(format!(
                "root element is <{}>, expected <manifest>",
                root.name
            )));
        }
        let a = A::new(root, resolve);
        let package = a.plain("package").unwrap_or_default();
        if package.is_empty() {
            return Err(Error::Manifest(
                "<manifest> has no package attribute".into(),
            ));
        }
        let mut m = ApkManifest {
            package: package.clone(),
            version_code: a.int("versionCode").unwrap_or(0),
            version_code_major: a.int("versionCodeMajor").unwrap_or(0),
            version_name: a.resolved("versionName").or_else(|| a.value("versionName")),
            shared_user_id: a.string("sharedUserId"),
            shared_user_label: a.value("sharedUserLabel"),
            shared_user_max_sdk_version: a.int("sharedUserMaxSdkVersion"),
            install_location: a.int("installLocation"),
            compile_sdk_version: a.int("compileSdkVersion"),
            compile_sdk_version_codename: a.string("compileSdkVersionCodename"),
            platform_build_version_code: a.plain_value("platformBuildVersionCode"),
            platform_build_version_name: a.plain_value("platformBuildVersionName"),
            target_sandbox_version: a.int("targetSandboxVersion"),
            revision_code: a.int("revisionCode"),
            split: a.plain("split"),
            config_for_split: a.plain("configForSplit"),
            is_feature_split: a.bool("isFeatureSplit").unwrap_or(false),
            is_split_required: a.bool("isSplitRequired").unwrap_or(false),
            split_types: a.string("splitTypes"),
            required_split_types: a.string("requiredSplitTypes"),
            uses_splits: vec![],
            uses_sdk: UsesSdk::default(),
            uses_permissions: vec![],
            permissions: vec![],
            permission_groups: vec![],
            permission_trees: vec![],
            uses_features: vec![],
            feature_groups: vec![],
            uses_libraries: vec![],
            uses_native_libraries: vec![],
            uses_static_libraries: vec![],
            uses_sdk_libraries: vec![],
            declared_libraries: vec![],
            queries: vec![],
            supports_screens: None,
            compatible_screens: vec![],
            uses_configurations: vec![],
            uses_gl_textures: vec![],
            instrumentations: vec![],
            protected_broadcasts: vec![],
            original_packages: vec![],
            adopt_permissions: vec![],
            overlay: None,
            attributions: vec![],
            properties: vec![],
            restrict_update_hash: None,
            application: empty_application(&package),
            attributes: root.attributes.clone(),
            unknown_elements: vec![],
            warnings: vec![],
        };

        // uses-sdk first: the target level drives defaults elsewhere.
        if let Some(us) = root.first_child("uses-sdk") {
            m.uses_sdk = parse_uses_sdk(us, resolve);
        }
        let target = m.uses_sdk.target_sdk_or_dev();
        let mut app_seen = false;
        for e in root.elements() {
            let a = A::new(e, resolve);
            match e.name.as_str() {
                "uses-sdk" => {}
                "application" => {
                    if app_seen {
                        m.warnings
                            .push("<manifest> has more than one <application>".into());
                    }
                    app_seen = true;
                    parse_application(&mut m, e, target, resolve);
                }
                "uses-permission" | "uses-permission-sdk-23" | "uses-permission-sdk-m" => {
                    if let Some(p) = parse_uses_permission(e, resolve) {
                        m.uses_permissions.push(p);
                    }
                }
                "permission" => {
                    if let Some(name) = a.string("name") {
                        m.permissions.push(Permission {
                            name,
                            protection_level: a.int("protectionLevel").unwrap_or(0),
                            permission_group: a.string("permissionGroup"),
                            label: a.value("label"),
                            description: a.value("description"),
                            icon: a.value("icon"),
                            round_icon: a.value("roundIcon"),
                            logo: a.value("logo"),
                            banner: a.value("banner"),
                            flags: a.int("permissionFlags").unwrap_or(0),
                            background_permission: a.string("backgroundPermission"),
                            attributes: e.attributes.clone(),
                        });
                    }
                }
                "permission-group" => {
                    if let Some(name) = a.string("name") {
                        m.permission_groups.push(PermissionGroup {
                            name,
                            label: a.value("label"),
                            description: a.value("description"),
                            icon: a.value("icon"),
                            round_icon: a.value("roundIcon"),
                            logo: a.value("logo"),
                            banner: a.value("banner"),
                            priority: a.int("priority").unwrap_or(0),
                            request: a.value("request"),
                            request_detail: a.value("requestDetail"),
                            background_request: a.value("backgroundRequest"),
                            background_request_detail: a.value("backgroundRequestDetail"),
                            flags: a.int("permissionGroupFlags").unwrap_or(0),
                            attributes: e.attributes.clone(),
                        });
                    }
                }
                "permission-tree" => {
                    if let Some(name) = a.string("name") {
                        m.permission_trees.push(PermissionTree {
                            name,
                            label: a.value("label"),
                            icon: a.value("icon"),
                            attributes: e.attributes.clone(),
                        });
                    }
                }
                "uses-feature" => m.uses_features.push(parse_uses_feature(e, resolve)),
                "feature-group" => {
                    m.feature_groups.push(FeatureGroup {
                        features: e
                            .children_named("uses-feature")
                            .map(|f| parse_uses_feature(f, resolve))
                            .collect(),
                    });
                }
                "uses-configuration" => m.uses_configurations.push(UsesConfiguration {
                    req_touch_screen: a.int("reqTouchScreen"),
                    req_keyboard_type: a.int("reqKeyboardType"),
                    req_hard_keyboard: a.bool("reqHardKeyboard"),
                    req_navigation: a.int("reqNavigation"),
                    req_five_way_nav: a.bool("reqFiveWayNav"),
                }),
                "supports-screens" => {
                    m.supports_screens = Some(SupportsScreens {
                        small_screens: a.bool("smallScreens"),
                        normal_screens: a.bool("normalScreens"),
                        large_screens: a.bool("largeScreens"),
                        xlarge_screens: a.bool("xlargeScreens"),
                        resizeable: a.bool("resizeable"),
                        any_density: a.bool("anyDensity"),
                        requires_smallest_width_dp: a.int("requiresSmallestWidthDp"),
                        compatible_width_limit_dp: a.int("compatibleWidthLimitDp"),
                        largest_width_limit_dp: a.int("largestWidthLimitDp"),
                    });
                }
                "compatible-screens" => {
                    for s in e.children_named("screen") {
                        let sa = A::new(s, resolve);
                        m.compatible_screens
                            .push((sa.int("screenSize"), sa.int("screenDensity")));
                    }
                }
                "uses-gl-texture" => {
                    if let Some(n) = a.string("name") {
                        m.uses_gl_textures.push(n);
                    }
                }
                "instrumentation" => {
                    if let Some(name) = a.string("name") {
                        m.instrumentations.push(Instrumentation {
                            name: build_class_name(&package, &name).unwrap_or(name),
                            target_package: a.string("targetPackage"),
                            target_processes: a.string("targetProcesses"),
                            handle_profiling: a.bool("handleProfiling").unwrap_or(false),
                            functional_test: a.bool("functionalTest").unwrap_or(false),
                            label: a.value("label"),
                            icon: a.value("icon"),
                            attributes: e.attributes.clone(),
                        });
                    }
                }
                "protected-broadcast" => {
                    if let Some(n) = a.string("name") {
                        m.protected_broadcasts.push(n);
                    }
                }
                "original-package" => {
                    if let Some(n) = a.string("name") {
                        m.original_packages.push(n);
                    }
                }
                "adopt-permissions" => {
                    if let Some(n) = a.string("name") {
                        m.adopt_permissions.push(n);
                    }
                }
                "uses-split" => {
                    if let Some(n) = a.string("name") {
                        m.uses_splits.push(n);
                    }
                }
                "overlay" => {
                    m.overlay = Some(Overlay {
                        target_package: a.string("targetPackage"),
                        target_name: a.string("targetName"),
                        category: a.string("category"),
                        priority: a.int("priority").unwrap_or(0),
                        is_static: a.bool("isStatic").unwrap_or(false),
                        required_system_property_name: a.string("requiredSystemPropertyName"),
                        required_system_property_value: a.string("requiredSystemPropertyValue"),
                        attributes: e.attributes.clone(),
                    });
                }
                "queries" => m.queries.push(parse_queries(e, resolve)),
                "attribution" | "feature" => {
                    if let Some(tag) = a.string("tag") {
                        m.attributions.push(Attribution {
                            tag,
                            label: a.value("label"),
                            inherit_from: e
                                .children_named("inherit-from")
                                .filter_map(|c| A::new(c, resolve).string("tag"))
                                .collect(),
                        });
                    }
                }
                "property" => {
                    if let Some(p) = parse_property(e, resolve) {
                        m.properties.push(p);
                    }
                }
                "restrict-update" => m.restrict_update_hash = a.string("hash"),
                "eat-comment"
                | "key-sets"
                | "package-verifier"
                | "supports-input"
                | "install-constraints" => {}
                other => m.unknown_elements.push(other.to_string()),
            }
        }
        Ok(m)
    }
}

fn empty_application(pkg: &str) -> Application {
    Application {
        name: None,
        label: None,
        icon: None,
        round_icon: None,
        logo: None,
        banner: None,
        theme: None,
        description: None,
        process: None,
        process_name: pkg.to_string(),
        permission: None,
        task_affinity: Some(pkg.to_string()),
        enabled: true,
        debuggable: false,
        allow_backup: true,
        persistent: false,
        force_queryable: false,
        required_for_all_users: false,
        has_code: true,
        uses_cleartext_traffic: None,
        request_legacy_external_storage: None,
        preserve_legacy_external_storage: false,
        large_heap: false,
        extract_native_libs: true,
        app_component_factory: None,
        backup_agent: None,
        manage_space_activity: None,
        zygote_preload_name: None,
        network_security_config: None,
        full_backup_content: None,
        data_extraction_rules: None,
        supports_rtl: false,
        resizeable_activity: None,
        allow_task_reparenting: false,
        hardware_accelerated: false,
        test_only: false,
        is_game: false,
        vm_safe_mode: false,
        kill_after_restore: true,
        restore_any_version: false,
        full_backup_only: false,
        direct_boot_aware: false,
        default_to_device_protected_storage: false,
        allow_clear_user_data: true,
        uses_non_sdk_api: false,
        enable_on_back_invoked_callback: None,
        required_account_type: None,
        restricted_account_type: None,
        ui_options: 0,
        app_category: None,
        class_loader: None,
        profileable: false,
        profileable_by_shell: false,
        activities: vec![],
        activity_aliases: vec![],
        receivers: vec![],
        services: vec![],
        providers: vec![],
        meta_data: vec![],
        properties: vec![],
        processes: vec![],
        attributes: vec![],
    }
}

fn parse_uses_sdk(e: &Element, res: Resolver) -> UsesSdk {
    let a = A::new(e, res);
    let min = SdkVersion::from_value(e.android("minSdkVersion").map(|x| &x.value));
    let mut target = SdkVersion::from_value(e.android("targetSdkVersion").map(|x| &x.value));
    let min_set = if min.is_set() {
        min
    } else {
        SdkVersion {
            version: Some(1),
            codename: None,
        }
    };
    // `targetSdkVersion` of 0 (or absent) means "same as minSdkVersion".
    if target.codename.is_none() && target.version.unwrap_or(0) == 0 {
        target = SdkVersion::default();
    }
    UsesSdk {
        min: min_set,
        target,
        max: a.int("maxSdkVersion"),
        attributes: e.attributes.clone(),
    }
}

fn parse_uses_permission(e: &Element, res: Resolver) -> Option<UsesPermission> {
    let a = A::new(e, res);
    let name = a.string("name")?;
    let mut rf: Vec<String> = a.string("requiredFeature").into_iter().collect();
    let mut rnf: Vec<String> = a.string("requiredNotFeature").into_iter().collect();
    let mut purposes = vec![];
    for c in e.elements() {
        let ca = A::new(c, res);
        match c.name.as_str() {
            "required-feature" => rf.extend(ca.string("name")),
            "required-not-feature" => rnf.extend(ca.string("name")),
            "purpose" => purposes.extend(ca.string("name")),
            _ => {}
        }
    }
    Some(UsesPermission {
        element: e.name.clone(),
        name,
        min_sdk_version: a.int("minSdkVersion"),
        max_sdk_version: a.int("maxSdkVersion"),
        required_features: rf,
        required_not_features: rnf,
        flags: a.int("usesPermissionFlags").unwrap_or(0),
        purposes,
        attributes: e.attributes.clone(),
    })
}

fn parse_uses_feature(e: &Element, res: Resolver) -> UsesFeature {
    let a = A::new(e, res);
    UsesFeature {
        name: a.string("name"),
        gl_es_version: a.resolved("glEsVersion").and_then(|v| v.as_u32()),
        required: a.bool("required").unwrap_or(true),
        attributes: e.attributes.clone(),
    }
}

fn parse_property(e: &Element, res: Resolver) -> Option<Property> {
    let a = A::new(e, res);
    Some(Property {
        name: a.string("name")?,
        value: a.value("value"),
        resource: a.value("resource"),
    })
}

fn parse_meta(e: &Element, res: Resolver) -> Option<MetaData> {
    let a = A::new(e, res);
    Some(MetaData {
        name: a.string("name")?,
        value: a.value("value"),
        resource: a.value("resource"),
    })
}

fn parse_queries(e: &Element, res: Resolver) -> Queries {
    let mut q = Queries::default();
    for c in e.elements() {
        let a = A::new(c, res);
        match c.name.as_str() {
            "package" => q.packages.extend(a.string("name")),
            "provider" => {
                if let Some(auth) = a.string("authorities") {
                    q.providers.extend(auth.split(';').map(|s| s.to_string()));
                }
            }
            "intent" => q.intents.push(parse_intent_filter(c, res)),
            _ => {}
        }
    }
    q
}

fn parse_intent_filter(e: &Element, res: Resolver) -> IntentFilter {
    let a = A::new(e, res);
    let mut f = IntentFilter {
        priority: a.int("priority").unwrap_or(0),
        order: a.int("order").unwrap_or(0),
        auto_verify: a.bool("autoVerify").unwrap_or(false),
        label: a.value("label"),
        icon: a.value("icon"),
        round_icon: a.value("roundIcon"),
        visible_to_instant_apps: a.bool("visibleToInstantApps").unwrap_or(false),
        attributes: e.attributes.clone(),
        ..Default::default()
    };
    for c in e.elements() {
        let ca = A::new(c, res);
        match c.name.as_str() {
            "action" => f.actions.extend(ca.string("name")),
            "category" => f.categories.extend(ca.string("name")),
            "data" => f.data.push(IntentData {
                scheme: ca.string("scheme"),
                host: ca.string("host"),
                port: ca.string("port"),
                path: ca.string("path"),
                path_prefix: ca.string("pathPrefix"),
                path_pattern: ca.string("pathPattern"),
                path_advanced_pattern: ca.string("pathAdvancedPattern"),
                path_suffix: ca.string("pathSuffix"),
                mime_type: ca.string("mimeType"),
                mime_group: ca.string("mimeGroup"),
                ssp: ca.string("ssp"),
                ssp_prefix: ca.string("sspPrefix"),
                ssp_pattern: ca.string("sspPattern"),
                ssp_advanced_pattern: ca.string("sspAdvancedPattern"),
            }),
            _ => {}
        }
    }
    f
}

struct Ctx<'a> {
    pkg: &'a str,
    target: i32,
    app_process: &'a str,
    app_permission: Option<&'a str>,
    app_task_affinity: Option<&'a str>,
    app_hw_accel: bool,
    app_resizeable: Option<bool>,
    app_ui_options: i32,
    app_task_reparenting: bool,
    res: Resolver<'a>,
}

fn parse_component(ctx: &Ctx, e: &Element, warnings: &mut Vec<String>) -> Option<Component> {
    let a = A::new(e, ctx.res);
    let raw_name = a.string("name");
    let Some(raw_name) = raw_name else {
        warnings.push(format!(
            "<{}> without android:name (line {})",
            e.name, e.line
        ));
        return None;
    };
    let Some(name) = build_class_name(ctx.pkg, &raw_name) else {
        warnings.push(format!("<{}> with empty name", e.name));
        return None;
    };
    let process = a.string("process");
    let process_name = build_process_name(ctx.pkg, Some(ctx.app_process), process.as_deref())
        .unwrap_or_else(|| ctx.app_process.to_string());
    let mut c = Component {
        name,
        raw_name,
        enabled: a.bool("enabled").unwrap_or(true),
        exported_declared: a.bool("exported").filter(|_| a.has("exported")),
        exported: false,
        process,
        process_name,
        permission: a.string("permission"),
        label: a.value("label"),
        icon: a.value("icon"),
        round_icon: a.value("roundIcon"),
        logo: a.value("logo"),
        banner: a.value("banner"),
        description: a.value("description"),
        direct_boot_aware: a.bool("directBootAware").unwrap_or(false),
        split_name: a.string("splitName"),
        intent_filters: vec![],
        meta_data: vec![],
        properties: vec![],
        attributes: e.attributes.clone(),
        line: e.line,
    };
    let keep_empty_filters = e.name == "provider";
    for ch in e.elements() {
        match ch.name.as_str() {
            "intent-filter" => {
                let f = parse_intent_filter(ch, ctx.res);
                if f.actions.is_empty() && !keep_empty_filters {
                    warnings.push(format!(
                        "{}: intent-filter without actions ignored (line {})",
                        c.name, ch.line
                    ));
                } else {
                    c.intent_filters.push(f);
                }
            }
            "meta-data" => c.meta_data.extend(parse_meta(ch, ctx.res)),
            "property" => c.properties.extend(parse_property(ch, ctx.res)),
            _ => {}
        }
    }
    Some(c)
}

fn finish_exported(
    ctx: &Ctx,
    c: &mut Component,
    explicit_when_filters: bool,
    warnings: &mut Vec<String>,
) {
    match c.exported_declared {
        Some(b) => c.exported = b,
        None => {
            let has = !c.intent_filters.is_empty();
            if has && explicit_when_filters && ctx.target >= S {
                warnings.push(format!(
                    "{}: Targeting S+ (version {S} and above) requires that an explicit value for android:exported be defined when intent filters are present",
                    c.name
                ));
            }
            c.exported = has;
        }
    }
}

/// Parse `android:configChanges`/`recreateOnConfigChanges`-style flags that may arrive as
/// a pipe separated string in hand-built XML.
fn flags_value(v: Option<Value>, names: &[(&str, u32)]) -> u32 {
    match v {
        Some(Value::String(s)) => s
            .split('|')
            .filter_map(|p| names.iter().find(|(n, _)| *n == p.trim()).map(|(_, b)| *b))
            .fold(0, |a, b| a | b),
        Some(v) => v.as_u32().unwrap_or(0),
        None => 0,
    }
}

const CONFIG_NAMES: &[(&str, u32)] = &[
    ("mcc", 0x1),
    ("mnc", 0x2),
    ("locale", 0x4),
    ("touchscreen", 0x8),
    ("keyboard", 0x10),
    ("keyboardHidden", 0x20),
    ("navigation", 0x40),
    ("orientation", 0x80),
    ("screenLayout", 0x100),
    ("uiMode", 0x200),
    ("screenSize", 0x400),
    ("smallestScreenSize", 0x800),
    ("density", 0x1000),
    ("layoutDirection", 0x2000),
    ("colorMode", 0x4000),
    ("grammaticalGender", 0x8000),
    ("fontScale", 0x40000000),
    ("fontWeightAdjustment", 0x10000000),
    ("assetsPaths", 0x80000000),
];

/// `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` names and bits.
pub const FOREGROUND_SERVICE_TYPES: &[(&str, u32)] = &[
    ("dataSync", 0x1),
    ("mediaPlayback", 0x2),
    ("phoneCall", 0x4),
    ("location", 0x8),
    ("connectedDevice", 0x10),
    ("mediaProjection", 0x20),
    ("camera", 0x40),
    ("microphone", 0x80),
    ("health", 0x100),
    ("remoteMessaging", 0x200),
    ("systemExempted", 0x400),
    ("shortService", 0x800),
    ("fileManagement", 0x1000),
    ("mediaProcessing", 0x2000),
    ("specialUse", 0x40000000),
];

/// Names of the set bits of a `foregroundServiceType` mask.
pub fn foreground_service_type_names(mask: u32) -> Vec<&'static str> {
    FOREGROUND_SERVICE_TYPES
        .iter()
        .filter(|(_, b)| mask & b != 0)
        .map(|(n, _)| *n)
        .collect()
}

fn parse_activity(
    ctx: &Ctx,
    e: &Element,
    kind: &str,
    warnings: &mut Vec<String>,
) -> Option<Activity> {
    let mut comp = parse_component(ctx, e, warnings)?;
    let a = A::new(e, ctx.res);
    let is_alias = kind == "activity-alias";
    let is_receiver = kind == "receiver";
    let target_activity = if is_alias {
        match a
            .string("targetActivity")
            .and_then(|t| build_class_name(ctx.pkg, &t))
        {
            Some(t) => Some(t),
            None => {
                warnings.push(format!(
                    "{}: <activity-alias> does not specify android:targetActivity",
                    comp.name
                ));
                return None;
            }
        }
    } else {
        None
    };
    // An alias overrides the permission; others inherit the application's.
    if !is_alias && comp.permission.is_none() {
        comp.permission = ctx.app_permission.map(|s| s.to_string());
    }
    finish_exported(ctx, &mut comp, true, warnings);
    let task_affinity = match a.string("taskAffinity") {
        None => ctx.app_task_affinity.map(|s| s.to_string()),
        Some(s) if s.is_empty() => None,
        Some(s) if s.starts_with(':') && s.len() > 1 => Some(format!("{}{s}", ctx.pkg)),
        Some(s) => Some(s),
    };
    let mut act = Activity {
        component: comp,
        is_alias,
        is_receiver,
        target_activity,
        theme: a.value("theme"),
        launch_mode: if is_receiver {
            0
        } else {
            a.int("launchMode").unwrap_or(0)
        },
        task_affinity,
        screen_orientation: a.int("screenOrientation").unwrap_or(-1),
        config_changes: if is_receiver {
            0
        } else {
            flags_value(a.resolved("configChanges"), CONFIG_NAMES)
        },
        window_soft_input_mode: a.int("windowSoftInputMode").unwrap_or(0),
        document_launch_mode: a.int("documentLaunchMode").unwrap_or(0),
        allow_embedded: a.bool("allowEmbedded").unwrap_or(false),
        resizeable_activity: a.bool("resizeableActivity").or(ctx.app_resizeable),
        parent_activity_name: a
            .string("parentActivityName")
            .and_then(|p| build_class_name(ctx.pkg, &p)),
        ui_options: Some(a.int("uiOptions").unwrap_or(ctx.app_ui_options)),
        color_mode: a.int("colorMode").unwrap_or(0),
        exclude_from_recents: a.bool("excludeFromRecents").unwrap_or(false),
        no_history: a.bool("noHistory").unwrap_or(false),
        multiprocess: a.bool("multiprocess").unwrap_or(false),
        hardware_accelerated: a.bool("hardwareAccelerated").or(Some(ctx.app_hw_accel)),
        show_when_locked: a.bool("showWhenLocked").unwrap_or(false),
        turn_screen_on: a.bool("turnScreenOn").unwrap_or(false),
        supports_picture_in_picture: a.bool("supportsPictureInPicture").unwrap_or(false),
        immersive: a.bool("immersive").unwrap_or(false),
        finish_on_task_launch: a.bool("finishOnTaskLaunch").unwrap_or(false),
        clear_task_on_launch: a.bool("clearTaskOnLaunch").unwrap_or(false),
        always_retain_task_state: a.bool("alwaysRetainTaskState").unwrap_or(false),
        allow_task_reparenting: Some(
            a.bool("allowTaskReparenting")
                .unwrap_or(ctx.app_task_reparenting),
        ),
        state_not_needed: a.bool("stateNotNeeded").unwrap_or(false),
        show_for_all_users: a.bool("showForAllUsers").unwrap_or(false)
            || a.bool("showOnLockScreen").unwrap_or(false),
        lock_task_mode: a.int("lockTaskMode").unwrap_or(0),
        persistable_mode: a.int("persistableMode"),
        max_recents: a.int("maxRecents"),
        min_aspect_ratio: a.float("minAspectRatio"),
        max_aspect_ratio: a.float("maxAspectRatio"),
        enable_on_back_invoked_callback: a
            .bool("enableOnBackInvokedCallback")
            .filter(|_| a.has("enableOnBackInvokedCallback")),
        window_layout: None,
    };
    if !is_alias && !is_receiver {
        if let Some(l) = e.first_child("layout") {
            let la = A::new(l, ctx.res);
            act.window_layout = Some(WindowLayout {
                default_width: la.value("defaultWidth"),
                default_height: la.value("defaultHeight"),
                gravity: la.int("gravity").unwrap_or(0x11),
                min_width: la.int("minWidth"),
                min_height: la.int("minHeight"),
                window_layout_affinity: la.string("windowLayoutAffinity"),
            });
        }
        // `android.activity.launch_mode` metadata can request singleInstancePerTask.
        if act.launch_mode != 4 {
            if let Some(m) = act.component.meta("android.activity.launch_mode") {
                if m.value.as_ref().and_then(|v| v.as_str()) == Some("singleInstancePerTask") {
                    act.launch_mode = 4;
                }
            }
        }
    }
    Some(act)
}

fn parse_service(ctx: &Ctx, e: &Element, warnings: &mut Vec<String>) -> Option<Service> {
    let mut comp = parse_component(ctx, e, warnings)?;
    let a = A::new(e, ctx.res);
    if comp.permission.is_none() {
        comp.permission = ctx.app_permission.map(|s| s.to_string());
    }
    finish_exported(ctx, &mut comp, true, warnings);
    Some(Service {
        stop_with_task: a.bool("stopWithTask").unwrap_or(false),
        isolated_process: a.bool("isolatedProcess").unwrap_or(false),
        external_service: a.bool("externalService").unwrap_or(false),
        use_app_zygote: a.bool("useAppZygote").unwrap_or(false),
        allow_shared_isolated_process: a.bool("allowSharedIsolatedProcess").unwrap_or(false),
        single_user: a.bool("singleUser").unwrap_or(false),
        foreground_service_type: flags_value(
            a.resolved("foregroundServiceType"),
            FOREGROUND_SERVICE_TYPES,
        ),
        component: comp,
    })
}

fn uri_pattern(e: &Element, res: Resolver) -> UriPermissionPattern {
    let a = A::new(e, res);
    UriPermissionPattern {
        path: a.string("path"),
        path_prefix: a.string("pathPrefix"),
        path_pattern: a.string("pathPattern"),
        path_advanced_pattern: a.string("pathAdvancedPattern"),
        path_suffix: a.string("pathSuffix"),
    }
}

fn parse_provider(ctx: &Ctx, e: &Element, warnings: &mut Vec<String>) -> Option<Provider> {
    let mut comp = parse_component(ctx, e, warnings)?;
    let a = A::new(e, ctx.res);
    let authorities = match a.string("authorities") {
        Some(s) if !s.is_empty() => s.split(';').map(|x| x.to_string()).collect(),
        _ => {
            warnings.push(format!(
                "{}: <provider> does not include authorities attribute",
                comp.name
            ));
            return None;
        }
    };
    // Providers: exported defaults to true only for targetSdk < 17.
    comp.exported = a.bool("exported").unwrap_or(ctx.target < JELLY_BEAN_MR1);
    let permission = a.string("permission");
    let read = a
        .string("readPermission")
        .or_else(|| permission.clone())
        .or_else(|| ctx.app_permission.map(|s| s.to_string()));
    let write = a
        .string("writePermission")
        .or_else(|| permission.clone())
        .or_else(|| ctx.app_permission.map(|s| s.to_string()));
    comp.permission = permission;
    let mut p = Provider {
        authorities,
        read_permission: read,
        write_permission: write,
        grant_uri_permissions: a.bool("grantUriPermissions").unwrap_or(false),
        force_uri_permissions: a.bool("forceUriPermissions").unwrap_or(false),
        multiprocess: a.bool("multiprocess").unwrap_or(false),
        init_order: a.int("initOrder").unwrap_or(0),
        syncable: a.bool("syncable").unwrap_or(false),
        single_user: a.bool("singleUser").unwrap_or(false),
        grant_uri_permission_patterns: vec![],
        path_permissions: vec![],
        component: comp,
    };
    for c in e.elements() {
        match c.name.as_str() {
            "grant-uri-permission" => p
                .grant_uri_permission_patterns
                .push(uri_pattern(c, ctx.res)),
            "path-permission" => {
                let ca = A::new(c, ctx.res);
                p.path_permissions.push(PathPermission {
                    pattern: uri_pattern(c, ctx.res),
                    permission: ca.string("permission"),
                    read_permission: ca.string("readPermission"),
                    write_permission: ca.string("writePermission"),
                });
            }
            _ => {}
        }
    }
    Some(p)
}

fn parse_uses_library(e: &Element, res: Resolver) -> Option<UsesLibrary> {
    let a = A::new(e, res);
    let name = a.string("name")?;
    let major = a.int("versionMajor").map(|v| v as i64);
    let version = a.int("version").map(|v| v as i64);
    Some(UsesLibrary {
        name,
        required: a.bool("required").unwrap_or(true),
        version_major: match (major, version) {
            (Some(m), Some(v)) => Some((m << 32) | (v as u32 as i64)),
            (Some(m), None) => Some(m),
            (None, v) => v,
        },
        cert_digests: a
            .string("certDigest")
            .into_iter()
            .chain(
                e.children_named("additional-certificate")
                    .filter_map(|c| A::new(c, res).string("certDigest")),
            )
            .map(|d| d.replace(':', "").to_lowercase())
            .collect(),
        attributes: e.attributes.clone(),
    })
}

fn parse_application(m: &mut ApkManifest, e: &Element, target: i32, res: Resolver) {
    let a = A::new(e, res);
    let pkg = m.package.clone();
    let process = a.string("process");
    let process_name =
        build_process_name(&pkg, None, process.as_deref()).unwrap_or_else(|| pkg.clone());
    let task_affinity = match a.string("taskAffinity") {
        None => Some(pkg.clone()),
        Some(s) if s.is_empty() => None,
        Some(s) if s.starts_with(':') && s.len() > 1 => Some(format!("{pkg}{s}")),
        Some(s) => Some(s),
    };
    let class_name = |n: &str| a.string(n).and_then(|v| build_class_name(&pkg, &v));
    let app_hw = a.bool("hardwareAccelerated").unwrap_or(target >= 14);
    let mut app = Application {
        name: class_name("name"),
        label: a.value("label"),
        icon: a.value("icon"),
        round_icon: a.value("roundIcon"),
        logo: a.value("logo"),
        banner: a.value("banner"),
        theme: a.value("theme"),
        description: a.value("description"),
        process: process.clone(),
        process_name: process_name.clone(),
        permission: a.string("permission"),
        task_affinity: task_affinity.clone(),
        enabled: a.bool("enabled").unwrap_or(true),
        debuggable: a.bool("debuggable").unwrap_or(false),
        allow_backup: a.bool("allowBackup").unwrap_or(true),
        persistent: a.bool("persistent").unwrap_or(false),
        force_queryable: a.bool("forceQueryable").unwrap_or(false),
        required_for_all_users: a.bool("requiredForAllUsers").unwrap_or(false),
        has_code: a.bool("hasCode").unwrap_or(true),
        uses_cleartext_traffic: a.bool("usesCleartextTraffic"),
        request_legacy_external_storage: a.bool("requestLegacyExternalStorage"),
        preserve_legacy_external_storage: a.bool("preserveLegacyExternalStorage").unwrap_or(false),
        large_heap: a.bool("largeHeap").unwrap_or(false),
        extract_native_libs: a.bool("extractNativeLibs").unwrap_or(true),
        app_component_factory: class_name("appComponentFactory"),
        backup_agent: class_name("backupAgent"),
        manage_space_activity: class_name("manageSpaceActivity"),
        zygote_preload_name: class_name("zygotePreloadName"),
        network_security_config: a.value("networkSecurityConfig"),
        full_backup_content: a.value("fullBackupContent"),
        data_extraction_rules: a.value("dataExtractionRules"),
        supports_rtl: target >= 17 && a.bool("supportsRtl").unwrap_or(false),
        resizeable_activity: a
            .bool("resizeableActivity")
            .filter(|_| a.has("resizeableActivity")),
        allow_task_reparenting: a.bool("allowTaskReparenting").unwrap_or(false),
        hardware_accelerated: app_hw,
        test_only: a.bool("testOnly").unwrap_or(false),
        is_game: a.bool("isGame").unwrap_or(false),
        vm_safe_mode: a.bool("vmSafeMode").unwrap_or(false),
        kill_after_restore: a.bool("killAfterRestore").unwrap_or(true),
        restore_any_version: a.bool("restoreAnyVersion").unwrap_or(false),
        full_backup_only: a.bool("fullBackupOnly").unwrap_or(false),
        direct_boot_aware: a.bool("directBootAware").unwrap_or(false),
        default_to_device_protected_storage: a
            .bool("defaultToDeviceProtectedStorage")
            .unwrap_or(false),
        allow_clear_user_data: a.bool("allowClearUserData").unwrap_or(true),
        uses_non_sdk_api: a.bool("usesNonSdkApi").unwrap_or(false),
        enable_on_back_invoked_callback: a
            .bool("enableOnBackInvokedCallback")
            .filter(|_| a.has("enableOnBackInvokedCallback")),
        required_account_type: a.string("requiredAccountType"),
        restricted_account_type: a.string("restrictedAccountType"),
        ui_options: a.int("uiOptions").unwrap_or(0),
        app_category: a.int("appCategory"),
        class_loader: a.string("classLoader"),
        profileable: false,
        profileable_by_shell: false,
        activities: vec![],
        activity_aliases: vec![],
        receivers: vec![],
        services: vec![],
        providers: vec![],
        meta_data: vec![],
        properties: vec![],
        processes: vec![],
        attributes: e.attributes.clone(),
    };
    let ctx = Ctx {
        pkg: &pkg,
        target,
        app_process: &process_name,
        app_permission: app.permission.as_deref(),
        app_task_affinity: task_affinity.as_deref(),
        app_hw_accel: app_hw,
        app_resizeable: app.resizeable_activity,
        app_ui_options: app.ui_options,
        app_task_reparenting: app.allow_task_reparenting,
        res,
    };
    let mut warnings = Vec::new();
    let mut unknown = Vec::new();
    let mut aliases: Vec<&Element> = Vec::new();
    for c in e.elements() {
        match c.name.as_str() {
            "activity" => app
                .activities
                .extend(parse_activity(&ctx, c, "activity", &mut warnings)),
            "receiver" => app
                .receivers
                .extend(parse_activity(&ctx, c, "receiver", &mut warnings)),
            "service" => app.services.extend(parse_service(&ctx, c, &mut warnings)),
            "provider" => app.providers.extend(parse_provider(&ctx, c, &mut warnings)),
            "activity-alias" => aliases.push(c),
            "meta-data" => app.meta_data.extend(parse_meta(c, res)),
            "property" => app.properties.extend(parse_property(c, res)),
            "uses-library" => m.uses_libraries.extend(parse_uses_library(c, res)),
            "uses-native-library" => m.uses_native_libraries.extend(parse_uses_library(c, res)),
            "uses-static-library" => m.uses_static_libraries.extend(parse_uses_library(c, res)),
            "uses-sdk-library" => m.uses_sdk_libraries.extend(parse_uses_library(c, res)),
            "uses-package" => {}
            "sdk-library" | "static-library" | "library" => {
                if let Some(l) = parse_uses_library(c, res) {
                    m.declared_libraries.push((c.name.clone(), l));
                }
            }
            "profileable" => {
                let ca = A::new(c, res);
                app.profileable_by_shell =
                    app.profileable_by_shell || ca.bool("shell").unwrap_or(false);
                app.profileable = ca.bool("enabled").unwrap_or(true);
            }
            "processes" => {
                for p in c.children_named("process") {
                    let pa = A::new(p, res);
                    app.processes.push(ProcessDecl {
                        process: pa.string("process"),
                        deny_permissions: p
                            .children_named("deny-permission")
                            .filter_map(|x| A::new(x, res).string("name"))
                            .collect(),
                        allow_permissions: p
                            .children_named("allow-permission")
                            .filter_map(|x| A::new(x, res).string("name"))
                            .collect(),
                        attributes: p.attributes.clone(),
                    });
                }
            }
            "apex-system-service" | "eat-comment" => {}
            other => unknown.push(other.to_string()),
        }
    }
    // Aliases refer to activities by class name; parse after the activities exist.
    for c in aliases {
        if let Some(act) = parse_activity(&ctx, c, "activity-alias", &mut warnings) {
            let target_ok = app
                .activities
                .iter()
                .any(|x| Some(&x.name) == act.target_activity.as_ref());
            if !target_ok {
                warnings.push(format!(
                    "<activity-alias> {} target activity {} not found",
                    act.name,
                    act.target_activity.as_deref().unwrap_or("?")
                ));
            }
            app.activity_aliases.push(act);
        }
    }
    m.warnings.extend(warnings);
    m.unknown_elements.extend(unknown);
    // Application-level defaults of aliases for icon/label come from the target in
    // Android only when the alias leaves them unset; callers resolve that with
    // `Application`/`Activity` values, so nothing more to do here.
    m.application = app;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::axml::{ANDROID_NS, Node, NsDecl};

    fn at(name: &str, id: u32, v: Value) -> Attribute {
        Attribute {
            namespace: Some(ANDROID_NS.into()),
            name: name.into(),
            resource_id: id,
            raw: None,
            value: v,
        }
    }
    fn plain(name: &str, v: &str) -> Attribute {
        Attribute {
            namespace: None,
            name: name.into(),
            resource_id: 0,
            raw: Some(v.into()),
            value: Value::String(v.into()),
        }
    }
    fn s(v: &str) -> Value {
        Value::String(v.into())
    }
    fn el(name: &str, attrs: Vec<Attribute>, children: Vec<Element>) -> Element {
        let mut e = Element::new(name);
        e.attributes = attrs;
        e.children = children.into_iter().map(Node::Element).collect();
        e
    }

    fn doc(target: i32) -> XmlDocument {
        let filt = |a: &str| {
            el(
                "intent-filter",
                vec![],
                vec![el("action", vec![at("name", 0x01010003, s(a))], vec![])],
            )
        };
        let launcher = el(
            "intent-filter",
            vec![at("priority", 0, Value::Int(5))],
            vec![
                el(
                    "action",
                    vec![at("name", 0, s("android.intent.action.MAIN"))],
                    vec![],
                ),
                el(
                    "category",
                    vec![at("name", 0, s("android.intent.category.LAUNCHER"))],
                    vec![],
                ),
                el(
                    "data",
                    vec![
                        at("scheme", 0, s("https")),
                        at("host", 0, s("example.com")),
                        at("pathPrefix", 0, s("/x")),
                    ],
                    vec![],
                ),
            ],
        );
        let mut manifest = el(
            "manifest",
            vec![
                plain("package", "com.example.app"),
                at("versionCode", 0, Value::Int(-1)),
                at("versionCodeMajor", 0, Value::Int(2)),
                at("versionName", 0, s("1.2")),
                at("sharedUserId", 0, s("android.uid.system")),
                plain("split", "config.xxhdpi"),
                plain("configForSplit", ""),
                at("isFeatureSplit", 0, Value::Bool(true)),
            ],
            vec![
                el(
                    "uses-sdk",
                    vec![
                        at("minSdkVersion", 0, Value::Int(26)),
                        at("targetSdkVersion", 0, s("VanillaIceCream")),
                    ],
                    vec![],
                ),
                el(
                    "uses-permission",
                    vec![
                        at("name", 0, s("android.permission.CAMERA")),
                        at("maxSdkVersion", 0, Value::Int(30)),
                    ],
                    vec![],
                ),
                el(
                    "uses-permission-sdk-23",
                    vec![at("name", 0, s("android.permission.READ_CONTACTS"))],
                    vec![],
                ),
                el(
                    "permission",
                    vec![
                        at("name", 0, s("com.example.app.PERM")),
                        at("protectionLevel", 0, Value::Hex(0x12)),
                    ],
                    vec![],
                ),
                el(
                    "uses-feature",
                    vec![
                        at("glEsVersion", 0, Value::Hex(0x20000)),
                        at("required", 0, Value::Bool(false)),
                    ],
                    vec![],
                ),
                el(
                    "application",
                    vec![
                        at("name", 0, s(".App")),
                        at("label", 0x01010001, Value::Reference(0x7f010000)),
                        at("process", 0, s(":svc")),
                        at("hasCode", 0, Value::Bool(false)),
                        at("extractNativeLibs", 0, Value::Bool(false)),
                        at("permission", 0, s("com.example.app.PERM")),
                        at("somethingNew", 0, Value::Int(3)),
                    ],
                    vec![
                        el(
                            "activity",
                            vec![
                                at("name", 0, s(".Main")),
                                at("configChanges", 0, Value::Hex(0x4a0)),
                                at("taskAffinity", 0, s("")),
                            ],
                            vec![launcher],
                        ),
                        el(
                            "activity",
                            vec![at("name", 0, s("Plain"))],
                            vec![filt("a.b.C")],
                        ),
                        el(
                            "activity",
                            vec![
                                at("name", 0, s("com.other.X")),
                                at("exported", 0, Value::Bool(false)),
                            ],
                            vec![filt("a.b.C")],
                        ),
                        el(
                            "activity-alias",
                            vec![
                                at("name", 0, s(".Alias")),
                                at("targetActivity", 0, s(".Main")),
                            ],
                            vec![],
                        ),
                        el(
                            "service",
                            vec![
                                at("name", 0, s(".Svc")),
                                at("foregroundServiceType", 0, Value::Hex(0x48)),
                            ],
                            vec![el(
                                "meta-data",
                                vec![at("name", 0, s("k")), at("value", 0, Value::Int(4))],
                                vec![],
                            )],
                        ),
                        el(
                            "receiver",
                            vec![at("name", 0, s(".Rcv")), at("process", 0, s("other"))],
                            vec![],
                        ),
                        el(
                            "provider",
                            vec![
                                at("name", 0, s(".Prov")),
                                at("authorities", 0, s("a.one;a.two")),
                            ],
                            vec![el(
                                "grant-uri-permission",
                                vec![at("pathPrefix", 0, s("/p"))],
                                vec![],
                            )],
                        ),
                        el(
                            "uses-library",
                            vec![
                                at("name", 0, s("org.apache.http.legacy")),
                                at("required", 0, Value::Bool(false)),
                            ],
                            vec![],
                        ),
                        el("future-tag", vec![], vec![]),
                    ],
                ),
            ],
        );
        manifest.ns_decls.push(NsDecl {
            prefix: Some("android".into()),
            uri: ANDROID_NS.into(),
            line: 1,
        });
        let _ = target;
        XmlDocument {
            root: manifest,
            utf8: true,
        }
    }

    #[test]
    fn class_names() {
        assert_eq!(build_class_name("a.b", ".C").as_deref(), Some("a.b.C"));
        assert_eq!(build_class_name("a.b", "C").as_deref(), Some("a.b.C"));
        assert_eq!(build_class_name("a.b", "x.y.C").as_deref(), Some("x.y.C"));
        assert_eq!(build_class_name("a.b", ""), None);
    }

    #[test]
    fn parses_model() {
        let m = ApkManifest::parse(&doc(0)).unwrap();
        assert_eq!(m.package, "com.example.app");
        assert_eq!(m.version_code, -1);
        assert_eq!(m.long_version_code(), (2i64 << 32) | 0xffff_ffff);
        assert_eq!(m.shared_user_id.as_deref(), Some("android.uid.system"));
        assert_eq!(m.split.as_deref(), Some("config.xxhdpi"));
        assert!(m.is_feature_split);
        // sdk codename
        assert_eq!(m.uses_sdk.min.version, Some(26));
        assert_eq!(
            m.uses_sdk.target.codename.as_deref(),
            Some("VanillaIceCream")
        );
        assert_eq!(
            m.uses_sdk.target_sdk(&["VanillaIceCream"]),
            Ok(CUR_DEVELOPMENT)
        );
        assert!(m.uses_sdk.target_sdk(&[]).is_err());
        assert_eq!(m.uses_sdk.min_sdk(36, &[]), Ok(26));
        assert!(m.uses_sdk.min_sdk(21, &[]).is_err());
        // permissions
        assert_eq!(m.requested_permissions(30).len(), 2);
        assert_eq!(
            m.requested_permissions(33).len(),
            1,
            "maxSdkVersion 30 filtered out"
        );
        assert_eq!(m.permissions[0].protection_base(), 2);
        assert_eq!(m.permissions[0].protection_flags(), 0x10);
        assert_eq!(m.uses_features[0].gl_es_version, Some(0x20000));
        assert!(!m.uses_features[0].required);
        // application
        let app = &m.application;
        assert_eq!(app.name.as_deref(), Some("com.example.app.App"));
        assert_eq!(app.process_name, "com.example.app:svc");
        assert!(!app.has_code);
        assert!(!app.extract_native_libs);
        assert_eq!(
            app.attr_int("somethingNew"),
            Some(3),
            "unknown attribute preserved"
        );
        assert_eq!(app.label, Some(Value::Reference(0x7f010000)));
        assert_eq!(m.unknown_elements, vec!["future-tag".to_string()]);
        assert_eq!(m.uses_libraries[0].name, "org.apache.http.legacy");
        assert!(!m.uses_libraries[0].required);
        // activities
        let main = m.find_activity("com.example.app.Main").unwrap();
        assert!(main.exported, "has intent filters");
        assert_eq!(main.exported_declared, None);
        assert_eq!(main.config_changes, 0x4a0);
        assert_eq!(main.task_affinity, None, "empty taskAffinity");
        assert_eq!(main.process_name, "com.example.app:svc");
        assert_eq!(main.permission.as_deref(), Some("com.example.app.PERM"));
        let f = &main.intent_filters[0];
        assert!(f.is_launcher());
        assert_eq!(f.priority, 5);
        assert_eq!(f.data[0].scheme.as_deref(), Some("https"));
        assert_eq!(m.launcher_activities().len(), 1);
        assert_eq!(
            m.find_activity("com.example.app.Plain")
                .unwrap()
                .task_affinity
                .as_deref(),
            Some("com.example.app")
        );
        let x = m.find_activity("com.other.X").unwrap();
        assert!(!x.exported);
        let alias = m.find_activity("com.example.app.Alias").unwrap();
        assert_eq!(
            alias.target_activity.as_deref(),
            Some("com.example.app.Main")
        );
        assert_eq!(
            alias.permission, None,
            "alias does not inherit the permission"
        );
        // service
        let svc = &m.application.services[0];
        assert_eq!(svc.name, "com.example.app.Svc");
        assert_eq!(
            foreground_service_type_names(svc.foreground_service_type),
            vec!["location", "camera"]
        );
        assert_eq!(svc.meta("k").unwrap().value, Some(Value::Int(4)));
        assert!(!svc.exported);
        // receiver in another process
        assert_eq!(m.application.receivers[0].process_name, "other");
        // provider
        let p = &m.application.providers[0];
        assert_eq!(p.authorities, vec!["a.one", "a.two"]);
        assert!(!p.exported, "target >= 17 default");
        assert_eq!(p.read_permission.as_deref(), Some("com.example.app.PERM"));
        assert_eq!(
            p.grant_uri_permission_patterns[0].path_prefix.as_deref(),
            Some("/p")
        );
    }

    #[test]
    fn exported_rules() {
        let mut d = doc(0);
        // target 36 (codename resolved): intent filters without exported -> warning
        let m = ApkManifest::parse(&d).unwrap();
        assert_eq!(m.target_sdk(), CUR_DEVELOPMENT);
        assert!(
            m.warnings
                .iter()
                .any(|w| w.contains("Plain") && w.contains("android:exported")),
            "{:?}",
            m.warnings
        );
        // legacy target: no warning, implicit export
        for c in d.root.children.iter_mut() {
            if let Node::Element(e) = c {
                if e.name == "uses-sdk" {
                    e.attributes.retain(|a| a.name != "targetSdkVersion");
                    e.attributes.push(at("targetSdkVersion", 0, Value::Int(30)));
                }
            }
        }
        let m = ApkManifest::parse(&d).unwrap();
        assert!(!m.warnings.iter().any(|w| w.contains("exported")));
        assert!(m.find_activity("com.example.app.Plain").unwrap().exported);
        // old providers are exported by default
        for c in d.root.children.iter_mut() {
            if let Node::Element(e) = c {
                if e.name == "uses-sdk" {
                    e.attributes.retain(|a| a.name != "targetSdkVersion");
                    e.attributes.push(at("targetSdkVersion", 0, Value::Int(16)));
                }
            }
        }
        let m = ApkManifest::parse(&d).unwrap();
        assert!(m.application.providers[0].exported);
        assert!(!m.application.supports_rtl);
    }

    #[test]
    fn reference_bools_with_resolver() {
        let mut d = doc(0);
        for c in d.root.children.iter_mut() {
            if let Node::Element(e) = c {
                if e.name == "application" {
                    e.attributes.retain(|a| a.name != "hasCode");
                    e.attributes
                        .push(at("hasCode", 0, Value::Reference(0x7f050001)));
                }
            }
        }
        let m = ApkManifest::parse(&d).unwrap();
        assert!(
            m.application.has_code,
            "unresolved reference reads as unset -> default"
        );
        let r = |v: &Value| match v {
            Value::Reference(0x7f050001) => Some(Value::Bool(false)),
            _ => None,
        };
        let m = ApkManifest::parse_with(&d, Some(&r)).unwrap();
        assert!(!m.application.has_code);
    }

    #[test]
    fn rejects_non_manifest() {
        let d = XmlDocument {
            root: Element::new("resources"),
            utf8: true,
        };
        assert!(ApkManifest::parse(&d).is_err());
        let d = XmlDocument {
            root: Element::new("manifest"),
            utf8: true,
        };
        assert!(ApkManifest::parse(&d).is_err());
    }
}
