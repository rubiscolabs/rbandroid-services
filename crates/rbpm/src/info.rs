//! The result types of queries: `PackageInfo`, `ApplicationInfo`, `ActivityInfo`, `ServiceInfo`,
//! `ProviderInfo`, `ResolveInfo`, `InstallSourceInfo`, ... Field names follow the Android classes
//! (`android.content.pm.*`) so the adapter's conversion to the wire parcelables (rbabi-app) is mechanical.

use crate::intent::{ComponentName, IntentFilter};
use crate::model::{AttributionTag, ConfigPreference, MetaData, UsesFeature, WindowLayout};
use crate::signing::SigningDetails;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApplicationInfo {
    pub package_name: String,
    /// `ApplicationInfo.name` / `className`: the `Application` subclass.
    pub name: Option<String>,
    pub process_name: String,
    pub uid: i32,
    pub source_dir: String,
    pub public_source_dir: String,
    pub split_names: Vec<String>,
    pub split_source_dirs: Vec<String>,
    pub native_library_dir: Option<String>,
    pub primary_cpu_abi: Option<String>,
    pub secondary_cpu_abi: Option<String>,
    pub data_dir: Option<String>,
    pub credential_protected_data_dir: Option<String>,
    pub device_protected_data_dir: Option<String>,
    pub flags: u32,
    pub private_flags: u32,
    pub private_flags_ext: u32,
    pub target_sdk_version: i32,
    pub min_sdk_version: i32,
    pub version_code: i64,
    pub enabled: bool,
    pub enabled_setting: i32,
    pub theme: i32,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub description_res: i32,
    pub permission: Option<String>,
    pub task_affinity: Option<String>,
    pub backup_agent_name: Option<String>,
    pub manage_space_activity_name: Option<String>,
    pub category: i32,
    pub volume_uuid: Option<String>,
    pub se_info: String,
    pub se_info_user: String,
    /// Present only with `GET_SHARED_LIBRARY_FILES`.
    pub shared_library_files: Option<Vec<String>>,
    /// Present only with `GET_SHARED_LIBRARY_FILES`: the libraries the app loads (`ApplicationInfo.sharedLibraryInfos`; A16's `LoadedApk` builds one
    /// class loader per entry, `sharedLibraryFiles` only adds `.apk` paths).
    pub shared_library_infos: Option<Vec<SharedLibraryInfo>>,
    /// Present only with `GET_META_DATA`.
    pub meta_data: Option<Vec<MetaData>>,
    pub hidden_until_installed: bool,
    pub install_location: i32,
    pub round_icon: i32,
    pub ui_options: i32,
    pub class_loader_name: Option<String>,
    /// Parallel to `split_names` (`<application android:classLoader>` of each split).
    pub split_class_loader_names: Vec<Option<String>>,
    /// `splitDependencies`: split index (0 = base) -> dependency indexes (isolated split loading only).
    pub split_dependencies: Vec<(i32, Vec<i32>)>,
    pub full_backup_content_res: i32,
    pub data_extraction_rules_res: i32,
    pub network_security_config_res: i32,
    pub locale_config_res: i32,
    pub cross_profile: bool,
    pub target_sandbox_version: i32,
    pub compile_sdk_version: i32,
    pub compile_sdk_version_codename: Option<String>,
    pub app_component_factory: Option<String>,
    pub zygote_preload_name: Option<String>,
    pub gwp_asan_mode: i32,
    pub memtag_mode: i32,
    pub native_heap_zero_initialized: i32,
    pub request_raw_external_storage_access: Option<bool>,
    pub requires_smallest_width_dp: i32,
    pub compatible_width_limit_dp: i32,
    pub largest_width_limit_dp: i32,
}

impl ApplicationInfo {
    pub fn is_system_app(&self) -> bool {
        self.flags & crate::consts::FLAG_SYSTEM != 0
    }
    pub fn is_updated_system_app(&self) -> bool {
        self.flags & crate::consts::FLAG_UPDATED_SYSTEM_APP != 0
    }
    pub fn is_privileged_app(&self) -> bool {
        self.private_flags & crate::consts::PRIVATE_FLAG_PRIVILEGED != 0
    }
    pub fn is_instant_app(&self) -> bool {
        self.private_flags & crate::consts::PRIVATE_FLAG_INSTANT != 0
    }
}

/// Fields of `ComponentInfo` + `PackageItemInfo`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComponentInfoBase {
    pub name: String,
    pub package_name: String,
    pub application_info: ApplicationInfo,
    pub process_name: String,
    pub split_name: Option<String>,
    pub enabled: bool,
    pub exported: bool,
    pub direct_boot_aware: bool,
    pub flags: u32,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub logo: i32,
    pub banner: i32,
    pub description_res: i32,
    pub permission: Option<String>,
    /// `ComponentInfo.attributionTags`.
    pub attribution_tags: Option<Vec<String>>,
    /// Present only with `GET_META_DATA` (and non-empty).
    pub meta_data: Option<Vec<MetaData>>,
}

impl ComponentInfoBase {
    pub fn component_name(&self) -> ComponentName {
        ComponentName::new(&self.package_name, &self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActivityInfo {
    pub c: ComponentInfoBase,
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
    pub private_flags: i32,
    pub rotation_animation: i32,
    pub color_mode: i32,
    pub max_aspect_ratio: f32,
    pub min_aspect_ratio: f32,
    pub supports_size_changes: bool,
    pub requested_vr_component: Option<String>,
    pub required_display_category: Option<String>,
    pub require_content_uri_permission_from_caller: i32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServiceInfo {
    pub c: ComponentInfoBase,
    pub foreground_service_type: i32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderInfo {
    pub c: ComponentInfoBase,
    /// `;`-joined authorities.
    pub authority: Option<String>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
    pub grant_uri_permissions: bool,
    pub force_uri_permissions: bool,
    pub multiprocess: bool,
    pub init_order: i32,
    pub is_syncable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstrumentationInfo {
    pub name: String,
    pub package_name: String,
    pub target_package: String,
    pub target_processes: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
    pub source_dir: String,
    pub data_dir: Option<String>,
    pub meta_data: Option<Vec<MetaData>>,
    /// The rest of what `InstrumentationInfo.copyTo(ApplicationInfo)` copies back into the test app's ApplicationInfo in
    /// `ActivityThread.handleBindApplication` (`PackageInfoUtils.generateInstrumentationInfo` takes them from the package's ApplicationInfo):
    /// without them `LoadedApk.makePaths` NPE'd and no instrumentation could start (oracle workflow 4).
    pub public_source_dir: String,
    pub split_names: Vec<String>,
    pub split_source_dirs: Vec<String>,
    pub device_protected_data_dir: Option<String>,
    pub credential_protected_data_dir: Option<String>,
    pub primary_cpu_abi: Option<String>,
    pub secondary_cpu_abi: Option<String>,
    pub native_library_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionInfo {
    pub name: String,
    pub package_name: String,
    pub protection_level: i32,
    pub group: Option<String>,
    pub flags: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigurationFeature {
    pub name: Option<String>,
    pub gl_es_version: u32,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PackageInfo {
    pub package_name: String,
    pub split_names: Vec<String>,
    pub version_code: i64,
    pub version_name: Option<String>,
    pub base_revision_code: i32,
    pub split_revision_codes: Vec<i32>,
    pub shared_user_id: Option<String>,
    pub shared_user_label: i32,
    pub application_info: Option<ApplicationInfo>,
    pub first_install_time: i64,
    pub last_update_time: i64,
    pub gids: Option<Vec<i32>>,
    pub activities: Option<Vec<ActivityInfo>>,
    pub receivers: Option<Vec<ActivityInfo>>,
    pub services: Option<Vec<ServiceInfo>>,
    pub providers: Option<Vec<ProviderInfo>>,
    pub instrumentation: Option<Vec<InstrumentationInfo>>,
    pub permissions: Option<Vec<PermissionInfo>>,
    pub requested_permissions: Option<Vec<String>>,
    pub requested_permissions_flags: Option<Vec<i32>>,
    /// Deprecated `signatures` (with `GET_SIGNATURES`): DER certs.
    pub signatures: Option<Vec<Vec<u8>>>,
    /// `signingInfo` (with `GET_SIGNING_CERTIFICATES`).
    pub signing_info: Option<SigningDetails>,
    pub req_features: Option<Vec<ConfigurationFeature>>,
    pub install_location: i32,
    pub required_for_all_users: bool,
    pub overlay_target: Option<String>,
    pub is_stub: bool,
    pub core_app: bool,
    /// With `GET_CONFIGURATIONS`.
    pub config_preferences: Option<Vec<ConfigPreference>>,
    pub feature_groups: Option<Vec<Vec<UsesFeature>>>,
    /// With `GET_ATTRIBUTIONS_LONG`.
    pub attributions: Option<Vec<AttributionTag>>,
    pub compile_sdk_version: i32,
    pub compile_sdk_version_codename: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResolveInfo {
    pub activity_info: Option<ActivityInfo>,
    pub service_info: Option<ServiceInfo>,
    pub provider_info: Option<ProviderInfo>,
    /// With `GET_RESOLVED_FILTER`.
    pub filter: Option<IntentFilter>,
    pub priority: i32,
    pub preferred_order: i32,
    pub match_: i32,
    pub is_default: bool,
    pub system: bool,
    pub handle_all_web_data_uri: bool,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub resolve_package_name: Option<String>,
    pub user_id: i32,
    /// True for the chooser `ResolveInfo` returned for an ambiguous resolution (`ResolverActivity`).
    pub is_resolver: bool,
}

impl ResolveInfo {
    pub fn component_info(&self) -> Option<&ComponentInfoBase> {
        self.activity_info.as_ref().map(|a| &a.c).or(self.service_info.as_ref().map(|a| &a.c)).or(self.provider_info.as_ref().map(|a| &a.c))
    }
    pub fn package_name(&self) -> Option<&str> {
        self.component_info().map(|c| c.package_name.as_str())
    }
    pub fn component_name(&self) -> Option<ComponentName> {
        self.component_info().map(|c| c.component_name())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstallSourceInfo {
    pub initiating_package_name: Option<String>,
    pub initiating_package_signing_info: Option<SigningDetails>,
    pub originating_package_name: Option<String>,
    pub installing_package_name: Option<String>,
    pub update_owner_package_name: Option<String>,
    pub package_source: i32,
}

/// `SharedLibraryInfo` type: `TYPE_BUILTIN`=0, `TYPE_DYNAMIC`=1, `TYPE_STATIC`=2, `TYPE_SDK_PACKAGE`=3.
pub const SHARED_LIB_BUILTIN: i32 = 0;
pub const SHARED_LIB_DYNAMIC: i32 = 1;
pub const SHARED_LIB_STATIC: i32 = 2;
pub const SHARED_LIB_SDK: i32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct SharedLibraryInfo {
    pub name: String,
    pub version: i64,
    pub type_: i32,
    /// The package declaring it (None for builtin libraries).
    pub package_name: Option<String>,
    pub path: Option<String>,
    pub dependent_packages: Vec<String>,
}

/// `ChangedPackages`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangedPackages {
    pub sequence_number: i32,
    pub package_names: Vec<String>,
}
