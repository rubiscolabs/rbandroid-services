//! `ComponentInfo` and its subclasses `ActivityInfo`, `ServiceInfo`, `ProviderInfo`;
//! `InstrumentationInfo`, `ProfilerInfo`, `ConfigurationInfo`, `FeatureInfo`, `PatternMatcher`,
//! `PathPermission`, `ProviderInfoList`.
//!
//! Sources (Android 16 QPR2, `frameworks/base/core/java/`): `android/content/pm/`
//! `ComponentInfo.java:234/246`, `ActivityInfo.java:2286/2413` (+ `WindowLayout` `:2576`/`:2484`),
//! `ServiceInfo.java:726/743`, `ProviderInfo.java:156/186`, `InstrumentationInfo.java:159/191`,
//! `ConfigurationInfo.java:108/126`, `FeatureInfo.java:110/140`, `ProviderInfoList.java:49`;
//! `android/app/ProfilerInfo.java:210/260`; `android/os/PatternMatcher.java:191`,
//! `android/content/pm/PathPermission.java:47`.
//!
//! `ComponentInfo.writeToParcel` writes its `applicationInfo` with a direct
//! `applicationInfo.writeToParcel` (no null marker, no class name): the squash marker, then the
//! body (ComponentInfo.java:236). Every class here is parcelled by
//! `Parcelable.writeToParcel`/`CREATOR`; places that wrap them (`writeTypedObject`,
//! `writeTypedList`) add their own markers, see the callers.

use rbbinder::parcelable::{read_typed_list, write_typed_list};
use rbbinder::{PResult, Parcel, Parcelable};

use crate::appinfo::*;
use crate::util::*;

// ---- ComponentInfo -------------------------------------------------------------------------

/// `android.content.pm.ComponentInfo` (extends [`PackageItemInfo`]). Wire (ComponentInfo.java:234):
/// PackageItemInfo, `ApplicationInfo` (squash marker + body), String8 processName, String8
/// splitName, String8[] attributionTags, int descriptionRes, int enabled, int exported, int
/// directBootAware.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentInfo {
    pub item: PackageItemInfo,
    pub application_info: ApplicationInfo,
    pub process_name: Option<String>,
    pub split_name: Option<String>,
    pub attribution_tags: String8Array,
    pub description_res: i32,
    pub enabled: bool,
    pub exported: bool,
    pub direct_boot_aware: bool,
}

impl Default for ComponentInfo {
    fn default() -> Self {
        ComponentInfo {
            item: PackageItemInfo { show_user_icon: -10000, ..Default::default() },
            application_info: ApplicationInfo::default(),
            process_name: None,
            split_name: None,
            attribution_tags: None,
            description_res: 0,
            enabled: true,
            exported: false,
            direct_boot_aware: false,
        }
    }
}

impl ComponentInfo {
    /// A component `class` of `application_info.packageName`, in the app's default process.
    pub fn new(application_info: ApplicationInfo, class: &str) -> Self {
        let mut c = ComponentInfo::default();
        c.item.name = Some(class.to_owned());
        c.item.package_name = application_info.item.package_name.clone();
        c.process_name = application_info.process_name.clone();
        c.application_info = application_info;
        c
    }

    fn write_with(&self, p: &mut Parcel, squash: Option<&mut SquashWriter>) {
        self.item.write(p);
        match squash {
            Some(s) => s.write_application_info(p, &self.application_info),
            None => self.application_info.write(p),
        }
        p.write_string8(self.process_name.as_deref());
        p.write_string8(self.split_name.as_deref());
        p.write_string8_array(self.attribution_tags.as_deref());
        p.write_i32(self.description_res);
        p.write_i32(self.enabled as i32);
        p.write_i32(self.exported as i32);
        p.write_i32(self.direct_boot_aware as i32);
    }

    pub fn write(&self, p: &mut Parcel) {
        self.write_with(p, None)
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(ComponentInfo {
            item: PackageItemInfo::read(p)?,
            application_info: ApplicationInfo::read(p)?,
            process_name: p.read_string8()?,
            split_name: p.read_string8()?,
            attribution_tags: p.read_string8_array()?,
            description_res: p.read_i32()?,
            enabled: p.read_i32()? != 0,
            exported: p.read_i32()? != 0,
            direct_boot_aware: p.read_i32()? != 0,
        })
    }
}

macro_rules! parcelable_via {
    ($t:ty) => {
        impl Parcelable for $t {
            fn write_to_parcel(&self, p: &mut Parcel) {
                self.write(p)
            }
            fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
                Self::read(p)
            }
        }
    };
}
parcelable_via!(ComponentInfo);

// ---- ActivityInfo --------------------------------------------------------------------------

/// `ActivityInfo.WindowLayout` (ActivityInfo.java:2576 write, :2484 read): int width, float
/// widthFraction, int height, float heightFraction, int gravity, int minWidth, int minHeight,
/// String8 windowLayoutAffinity.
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
    fn write(&self, p: &mut Parcel) {
        p.write_i32(self.width);
        p.write_f32(self.width_fraction);
        p.write_i32(self.height);
        p.write_f32(self.height_fraction);
        p.write_i32(self.gravity);
        p.write_i32(self.min_width);
        p.write_i32(self.min_height);
        p.write_string8(self.window_layout_affinity.as_deref());
    }
    fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(WindowLayout {
            width: p.read_i32()?,
            width_fraction: p.read_f32()?,
            height: p.read_i32()?,
            height_fraction: p.read_f32()?,
            gravity: p.read_i32()?,
            min_width: p.read_i32()?,
            min_height: p.read_i32()?,
            window_layout_affinity: p.read_string8()?,
        })
    }
}

/// `android.content.pm.ActivityInfo` (extends [`ComponentInfo`]). Wire (ActivityInfo.java:2286):
/// ComponentInfo, int theme, launchMode, documentLaunchMode, String8 permission, taskAffinity,
/// targetActivity, launchToken, int flags, privateFlags, screenOrientation, configChanges,
/// softInputMode, uiOptions, String8 parentActivityName, int persistableMode, maxRecents,
/// lockTaskLaunchMode, windowLayout (`int 1` + WindowLayout, or `int 0`), int resizeMode,
/// String8 requestedVrComponent, int rotationAnimation, colorMode, float maxAspectRatio,
/// minAspectRatio, boolean supportsSizeChanges, knownActivityEmbeddingCerts (string set),
/// String8 requiredDisplayCategory, int requireContentUriPermissionFromCaller.
///
/// (`ActivityInfo` has no `writeTypedObject` marker of its own: the caller adds one.)
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityInfo {
    pub component: ComponentInfo,
    pub theme: i32,
    pub launch_mode: i32,
    pub document_launch_mode: i32,
    pub permission: Option<String>,
    pub task_affinity: Option<String>,
    pub target_activity: Option<String>,
    pub launch_token: Option<String>,
    pub flags: i32,
    pub private_flags: i32,
    /// `SCREEN_ORIENTATION_UNSPECIFIED` = -1 (`UNSET` = -2).
    pub screen_orientation: i32,
    pub config_changes: i32,
    pub soft_input_mode: i32,
    pub ui_options: i32,
    pub parent_activity_name: Option<String>,
    pub persistable_mode: i32,
    pub max_recents: i32,
    pub lock_task_launch_mode: i32,
    pub window_layout: Option<WindowLayout>,
    /// `RESIZE_MODE_RESIZEABLE` = 2.
    pub resize_mode: i32,
    pub requested_vr_component: Option<String>,
    pub rotation_animation: i32,
    pub color_mode: i32,
    pub max_aspect_ratio: f32,
    pub min_aspect_ratio: f32,
    pub supports_size_changes: bool,
    pub known_activity_embedding_certs: Option<Vec<Option<String>>>,
    pub required_display_category: Option<String>,
    pub require_content_uri_permission_from_caller: i32,
}

impl ActivityInfo {
    pub const FLAG_HARDWARE_ACCELERATED: i32 = 0x0200;
    pub const FLAG_EXCLUDE_FROM_RECENTS: i32 = 0x0002;
    pub const SCREEN_ORIENTATION_UNSET: i32 = -2;
    pub const SCREEN_ORIENTATION_UNSPECIFIED: i32 = -1;
    pub const RESIZE_MODE_RESIZEABLE: i32 = 2;

    pub fn new(component: ComponentInfo) -> Self {
        ActivityInfo {
            component,
            theme: 0,
            launch_mode: 0,
            document_launch_mode: 0,
            permission: None,
            task_affinity: None,
            target_activity: None,
            launch_token: None,
            flags: 0,
            private_flags: 0,
            screen_orientation: Self::SCREEN_ORIENTATION_UNSPECIFIED,
            config_changes: 0,
            soft_input_mode: 0,
            ui_options: 0,
            parent_activity_name: None,
            persistable_mode: 0,
            max_recents: 0,
            lock_task_launch_mode: 0,
            window_layout: None,
            resize_mode: Self::RESIZE_MODE_RESIZEABLE,
            requested_vr_component: None,
            rotation_animation: -1,
            color_mode: 0,
            max_aspect_ratio: 0.0,
            min_aspect_ratio: 0.0,
            supports_size_changes: false,
            known_activity_embedding_certs: None,
            required_display_category: None,
            require_content_uri_permission_from_caller: 0,
        }
    }

    pub fn write(&self, p: &mut Parcel) {
        self.component.write(p);
        p.write_i32(self.theme);
        p.write_i32(self.launch_mode);
        p.write_i32(self.document_launch_mode);
        p.write_string8(self.permission.as_deref());
        p.write_string8(self.task_affinity.as_deref());
        p.write_string8(self.target_activity.as_deref());
        p.write_string8(self.launch_token.as_deref());
        p.write_i32(self.flags);
        p.write_i32(self.private_flags);
        p.write_i32(self.screen_orientation);
        p.write_i32(self.config_changes);
        p.write_i32(self.soft_input_mode);
        p.write_i32(self.ui_options);
        p.write_string8(self.parent_activity_name.as_deref());
        p.write_i32(self.persistable_mode);
        p.write_i32(self.max_recents);
        p.write_i32(self.lock_task_launch_mode);
        match &self.window_layout {
            Some(w) => {
                p.write_i32(1);
                w.write(p);
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.resize_mode);
        p.write_string8(self.requested_vr_component.as_deref());
        p.write_i32(self.rotation_animation);
        p.write_i32(self.color_mode);
        p.write_f32(self.max_aspect_ratio);
        p.write_f32(self.min_aspect_ratio);
        p.write_bool(self.supports_size_changes);
        write_string_set(p, self.known_activity_embedding_certs.as_deref());
        p.write_string8(self.required_display_category.as_deref());
        p.write_i32(self.require_content_uri_permission_from_caller);
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let component = ComponentInfo::read(p)?;
        Ok(ActivityInfo {
            component,
            theme: p.read_i32()?,
            launch_mode: p.read_i32()?,
            document_launch_mode: p.read_i32()?,
            permission: p.read_string8()?,
            task_affinity: p.read_string8()?,
            target_activity: p.read_string8()?,
            launch_token: p.read_string8()?,
            flags: p.read_i32()?,
            private_flags: p.read_i32()?,
            screen_orientation: p.read_i32()?,
            config_changes: p.read_i32()?,
            soft_input_mode: p.read_i32()?,
            ui_options: p.read_i32()?,
            parent_activity_name: p.read_string8()?,
            persistable_mode: p.read_i32()?,
            max_recents: p.read_i32()?,
            lock_task_launch_mode: p.read_i32()?,
            // `if (source.readInt() == 1)`
            window_layout: if p.read_i32()? == 1 { Some(WindowLayout::read(p)?) } else { None },
            resize_mode: p.read_i32()?,
            requested_vr_component: p.read_string8()?,
            rotation_animation: p.read_i32()?,
            color_mode: p.read_i32()?,
            max_aspect_ratio: p.read_f32()?,
            min_aspect_ratio: p.read_f32()?,
            supports_size_changes: p.read_bool()?,
            known_activity_embedding_certs: read_string_set(p)?,
            required_display_category: p.read_string8()?,
            require_content_uri_permission_from_caller: p.read_i32()?,
        })
    }
}
parcelable_via!(ActivityInfo);

// ---- ServiceInfo ---------------------------------------------------------------------------

/// `android.content.pm.ServiceInfo` (ServiceInfo.java:726): ComponentInfo, String8 permission,
/// int flags, int foregroundServiceType.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceInfo {
    pub component: ComponentInfo,
    pub permission: Option<String>,
    pub flags: i32,
    pub foreground_service_type: i32,
}

impl ServiceInfo {
    pub fn new(component: ComponentInfo) -> Self {
        ServiceInfo { component, permission: None, flags: 0, foreground_service_type: 0 }
    }
    pub fn write(&self, p: &mut Parcel) {
        self.component.write(p);
        p.write_string8(self.permission.as_deref());
        p.write_i32(self.flags);
        p.write_i32(self.foreground_service_type);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(ServiceInfo {
            component: ComponentInfo::read(p)?,
            permission: p.read_string8()?,
            flags: p.read_i32()?,
            foreground_service_type: p.read_i32()?,
        })
    }
}
parcelable_via!(ServiceInfo);

// ---- PatternMatcher / PathPermission -----------------------------------------------------

/// `android.os.PatternMatcher` (PatternMatcher.java:191): String16 pattern, int type,
/// int[] parsedPattern (null = int32 -1; only set for `PATTERN_ADVANCED_GLOB`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatternMatcher {
    pub pattern: Option<String>,
    pub pattern_type: i32,
    pub parsed_pattern: Option<Vec<i32>>,
}

impl PatternMatcher {
    pub const PATTERN_LITERAL: i32 = 0;
    pub const PATTERN_PREFIX: i32 = 1;
    pub const PATTERN_SIMPLE_GLOB: i32 = 2;
    pub const PATTERN_ADVANCED_GLOB: i32 = 3;
    pub const PATTERN_SUFFIX: i32 = 4;

    pub fn new(pattern: &str, pattern_type: i32) -> Self {
        PatternMatcher { pattern: Some(pattern.into()), pattern_type, parsed_pattern: None }
    }
}

impl Parcelable for PatternMatcher {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(self.pattern.as_deref());
        p.write_i32(self.pattern_type);
        p.write_i32_array(self.parsed_pattern.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PatternMatcher {
            pattern: p.read_string16()?,
            pattern_type: p.read_i32()?,
            parsed_pattern: p.read_i32_array()?,
        })
    }
}

/// `android.content.pm.PathPermission` (extends `PatternMatcher`, PathPermission.java:47):
/// the PatternMatcher, then String16 readPermission, String16 writePermission.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathPermission {
    pub matcher: PatternMatcher,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
}

impl Parcelable for PathPermission {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.matcher.write_to_parcel(p);
        p.write_string16(self.read_permission.as_deref());
        p.write_string16(self.write_permission.as_deref());
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(PathPermission {
            matcher: PatternMatcher::read_from_parcel(p)?,
            read_permission: p.read_string16()?,
            write_permission: p.read_string16()?,
        })
    }
}

// ---- ProviderInfo --------------------------------------------------------------------------

/// `android.content.pm.ProviderInfo` (ProviderInfo.java:156): ComponentInfo, String8 authority,
/// readPermission, writePermission, int grantUriPermissions, forceUriPermissions,
/// typedArray uriPermissionPatterns (PatternMatcher), typedArray pathPermissions
/// (PathPermission), int multiprocess, initOrder, flags, isSyncable.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderInfo {
    pub component: ComponentInfo,
    pub authority: Option<String>,
    pub read_permission: Option<String>,
    pub write_permission: Option<String>,
    pub grant_uri_permissions: bool,
    pub force_uri_permissions: bool,
    pub uri_permission_patterns: Option<Vec<PatternMatcher>>,
    pub path_permissions: Option<Vec<PathPermission>>,
    pub multiprocess: bool,
    pub init_order: i32,
    pub flags: i32,
    pub is_syncable: bool,
}

impl ProviderInfo {
    pub fn new(component: ComponentInfo, authority: &str) -> Self {
        ProviderInfo {
            component,
            authority: Some(authority.into()),
            read_permission: None,
            write_permission: None,
            grant_uri_permissions: false,
            force_uri_permissions: false,
            uri_permission_patterns: None,
            path_permissions: None,
            multiprocess: false,
            init_order: 0,
            flags: 0,
            is_syncable: false,
        }
    }

    fn write_with(&self, p: &mut Parcel, squash: Option<&mut SquashWriter>) {
        self.component.write_with(p, squash);
        p.write_string8(self.authority.as_deref());
        p.write_string8(self.read_permission.as_deref());
        p.write_string8(self.write_permission.as_deref());
        p.write_i32(self.grant_uri_permissions as i32);
        p.write_i32(self.force_uri_permissions as i32);
        write_typed_list(p, self.uri_permission_patterns.as_deref());
        write_typed_list(p, self.path_permissions.as_deref());
        p.write_i32(self.multiprocess as i32);
        p.write_i32(self.init_order);
        p.write_i32(self.flags);
        p.write_i32(self.is_syncable as i32);
    }

    pub fn write(&self, p: &mut Parcel) {
        self.write_with(p, None)
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(ProviderInfo {
            component: ComponentInfo::read(p)?,
            authority: p.read_string8()?,
            read_permission: p.read_string8()?,
            write_permission: p.read_string8()?,
            grant_uri_permissions: p.read_i32()? != 0,
            force_uri_permissions: p.read_i32()? != 0,
            uri_permission_patterns: read_typed_list(p)?,
            path_permissions: read_typed_list(p)?,
            multiprocess: p.read_i32()? != 0,
            init_order: p.read_i32()?,
            flags: p.read_i32()?,
            is_syncable: p.read_i32()? != 0,
        })
    }
}
parcelable_via!(ProviderInfo);

/// `android.content.pm.ProviderInfoList` (ProviderInfoList.java:49): `allowSquashing()`, then
/// `writeTypedList(list)` (int32 N, each element `int 1` + ProviderInfo), so equal
/// `ApplicationInfo`s after the first are written as back references. `write_to_parcel`
/// squashes like Java; [`ProviderInfoList::write_unsquashed`] repeats every body in full (also
/// valid for Java readers).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderInfoList(pub Vec<ProviderInfo>);

impl ProviderInfoList {
    pub fn write_unsquashed(&self, p: &mut Parcel) {
        write_typed_list(p, Some(&self.0));
    }
}

impl Parcelable for ProviderInfoList {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let mut sq = SquashWriter::new();
        p.write_i32(self.0.len() as i32);
        for pi in &self.0 {
            p.write_i32(1);
            pi.write_with(p, Some(&mut sq));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        // `readTypedList(list, CREATOR)`: -1 leaves the (empty) list as is.
        Ok(ProviderInfoList(read_typed_list(p)?.unwrap_or_default()))
    }
}

// ---- InstrumentationInfo -------------------------------------------------------------------

/// `android.content.pm.InstrumentationInfo` (extends `PackageItemInfo`;
/// InstrumentationInfo.java:159): PackageItemInfo, String8 targetPackage, targetProcesses,
/// sourceDir, publicSourceDir, String8[] splitNames, splitSourceDirs, splitPublicSourceDirs,
/// SparseArray splitDependencies, String8 dataDir, deviceProtectedDataDir,
/// credentialProtectedDataDir, primaryCpuAbi, secondaryCpuAbi, nativeLibraryDir,
/// secondaryNativeLibraryDir, int handleProfiling, int functionalTest.
///
/// (`splitDependencies` is read with the untyped `readSparseArray(null)`: values are accepted
/// whatever their `writeValue` type; only the `int[]`/null values `PackageParser` produces are
/// supported here.)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstrumentationInfo {
    pub item: PackageItemInfo,
    pub target_package: Option<String>,
    pub target_processes: Option<String>,
    pub source_dir: Option<String>,
    pub public_source_dir: Option<String>,
    pub split_names: String8Array,
    pub split_source_dirs: String8Array,
    pub split_public_source_dirs: String8Array,
    pub split_dependencies: SparseIntArrays,
    pub data_dir: Option<String>,
    pub device_protected_data_dir: Option<String>,
    pub credential_protected_data_dir: Option<String>,
    pub primary_cpu_abi: Option<String>,
    pub secondary_cpu_abi: Option<String>,
    pub native_library_dir: Option<String>,
    pub secondary_native_library_dir: Option<String>,
    pub handle_profiling: bool,
    pub functional_test: bool,
}

impl InstrumentationInfo {
    pub fn write(&self, p: &mut Parcel) {
        self.item.write(p);
        p.write_string8(self.target_package.as_deref());
        p.write_string8(self.target_processes.as_deref());
        p.write_string8(self.source_dir.as_deref());
        p.write_string8(self.public_source_dir.as_deref());
        p.write_string8_array(self.split_names.as_deref());
        p.write_string8_array(self.split_source_dirs.as_deref());
        p.write_string8_array(self.split_public_source_dirs.as_deref());
        write_sparse_int_arrays(p, &self.split_dependencies);
        p.write_string8(self.data_dir.as_deref());
        p.write_string8(self.device_protected_data_dir.as_deref());
        p.write_string8(self.credential_protected_data_dir.as_deref());
        p.write_string8(self.primary_cpu_abi.as_deref());
        p.write_string8(self.secondary_cpu_abi.as_deref());
        p.write_string8(self.native_library_dir.as_deref());
        p.write_string8(self.secondary_native_library_dir.as_deref());
        p.write_i32(self.handle_profiling as i32);
        p.write_i32(self.functional_test as i32);
    }
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(InstrumentationInfo {
            item: PackageItemInfo::read(p)?,
            target_package: p.read_string8()?,
            target_processes: p.read_string8()?,
            source_dir: p.read_string8()?,
            public_source_dir: p.read_string8()?,
            split_names: p.read_string8_array()?,
            split_source_dirs: p.read_string8_array()?,
            split_public_source_dirs: p.read_string8_array()?,
            split_dependencies: read_sparse_int_arrays(p)?,
            data_dir: p.read_string8()?,
            device_protected_data_dir: p.read_string8()?,
            credential_protected_data_dir: p.read_string8()?,
            primary_cpu_abi: p.read_string8()?,
            secondary_cpu_abi: p.read_string8()?,
            native_library_dir: p.read_string8()?,
            secondary_native_library_dir: p.read_string8()?,
            handle_profiling: p.read_i32()? != 0,
            functional_test: p.read_i32()? != 0,
        })
    }
}
parcelable_via!(InstrumentationInfo);

// ---- ConfigurationInfo / FeatureInfo -------------------------------------------------------

/// `android.content.pm.ConfigurationInfo` (ConfigurationInfo.java:108): five ints.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigurationInfo {
    pub req_touch_screen: i32,
    pub req_keyboard_type: i32,
    pub req_navigation: i32,
    pub req_input_features: i32,
    pub req_gl_es_version: i32,
}

impl Parcelable for ConfigurationInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.req_touch_screen);
        p.write_i32(self.req_keyboard_type);
        p.write_i32(self.req_navigation);
        p.write_i32(self.req_input_features);
        p.write_i32(self.req_gl_es_version);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(ConfigurationInfo {
            req_touch_screen: p.read_i32()?,
            req_keyboard_type: p.read_i32()?,
            req_navigation: p.read_i32()?,
            req_input_features: p.read_i32()?,
            req_gl_es_version: p.read_i32()?,
        })
    }
}

/// `android.content.pm.FeatureInfo` (FeatureInfo.java:110): String8 name, int version,
/// int reqGlEsVersion, int flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeatureInfo {
    pub name: Option<String>,
    pub version: i32,
    pub req_gl_es_version: i32,
    pub flags: i32,
}

impl Parcelable for FeatureInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string8(self.name.as_deref());
        p.write_i32(self.version);
        p.write_i32(self.req_gl_es_version);
        p.write_i32(self.flags);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(FeatureInfo {
            name: p.read_string8()?,
            version: p.read_i32()?,
            req_gl_es_version: p.read_i32()?,
            flags: p.read_i32()?,
        })
    }
}

// ---- ProfilerInfo --------------------------------------------------------------------------

/// The `ParcelFileDescriptor` of a `ProfilerInfo`: `int hasComm`, the fd, the comm fd if
/// `hasComm != 0` (ParcelFileDescriptor.java:1124/1150).
#[derive(Debug, Clone, PartialEq)]
pub struct ParcelFd {
    pub fd: FdHandle,
    pub comm: Option<FdHandle>,
}

/// `android.app.ProfilerInfo` (ProfilerInfo.java:210/260): String16 profileFile, `int hasFd` +
/// ParcelFileDescriptor, int samplingInterval, int autoStopProfiler, int streamingOutput,
/// String16 agent, boolean attachAgentDuringBind, int clockType, int profilerOutputVersion,
/// boolean profileLongRunningMethods, long durationMicros.
///
/// A parcel carrying file descriptors cannot be written infallibly: use [`ProfilerInfo::try_write`]
/// to get the dup error; the `Parcelable` impl panics if a descriptor cannot be duplicated.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProfilerInfo {
    pub profile_file: Option<String>,
    pub profile_fd: Option<ParcelFd>,
    pub sampling_interval: i32,
    pub auto_stop_profiler: bool,
    pub streaming_output: bool,
    pub agent: Option<String>,
    pub attach_agent_during_bind: bool,
    pub clock_type: i32,
    pub profiler_output_version: i32,
    pub profile_long_running_methods: bool,
    pub duration_micros: i64,
}

impl ProfilerInfo {
    pub fn try_write(&self, p: &mut Parcel) -> PResult<()> {
        p.write_string16(self.profile_file.as_deref());
        match &self.profile_fd {
            Some(f) => {
                p.write_i32(1);
                p.write_i32(f.comm.is_some() as i32);
                f.fd.write(p)?;
                if let Some(c) = &f.comm {
                    c.write(p)?;
                }
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.sampling_interval);
        p.write_i32(self.auto_stop_profiler as i32);
        p.write_i32(self.streaming_output as i32);
        p.write_string16(self.agent.as_deref());
        p.write_bool(self.attach_agent_during_bind);
        p.write_i32(self.clock_type);
        p.write_i32(self.profiler_output_version);
        p.write_bool(self.profile_long_running_methods);
        p.write_i64(self.duration_micros);
        Ok(())
    }
}

impl Parcelable for ProfilerInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.try_write(p).expect("duplicating the profiler file descriptor");
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let profile_file = p.read_string16()?;
        let profile_fd = if p.read_i32()? != 0 {
            let has_comm = p.read_i32()?;
            let fd = FdHandle::read(p)?;
            let comm = if has_comm != 0 { Some(FdHandle::read(p)?) } else { None };
            Some(ParcelFd { fd, comm })
        } else {
            None
        };
        Ok(ProfilerInfo {
            profile_file,
            profile_fd,
            sampling_interval: p.read_i32()?,
            auto_stop_profiler: p.read_i32()? != 0,
            streaming_output: p.read_i32()? != 0,
            agent: p.read_string16()?,
            attach_agent_during_bind: p.read_bool()?,
            clock_type: p.read_i32()?,
            profiler_output_version: p.read_i32()?,
            profile_long_running_methods: p.read_bool()?,
            duration_micros: p.read_i64()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;

    fn app() -> ApplicationInfo {
        ApplicationInfo::minimal("com.example", "/data/app/x/base.apk", "/data/user/0/com.example", 10001, 35)
    }

    fn roundtrip<T: Parcelable + PartialEq + std::fmt::Debug>(v: &T) -> Parcel {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        let size = p.data_size();
        p.rewind();
        assert_eq!(&T::read_from_parcel(&mut p).unwrap(), v);
        assert_eq!(p.data_position(), size, "reader consumed exactly what the writer wrote");
        p
    }

    #[test]
    fn component_info_layout() {
        let mut c = ComponentInfo::new(app(), "com.example.Thing");
        c.split_name = Some("feature".into());
        c.attribution_tags = some_strings(&["a", "b"]);
        c.description_res = 5;
        c.exported = true;
        let p = roundtrip(&c);
        // tail: processName String8 "com.example" ... the last four words are the 4 ints
        let n = p.data_size();
        let tail: Vec<i32> =
            (0..4).map(|i| i32::from_le_bytes(p.data()[n - 16 + i * 4..n - 12 + i * 4].try_into().unwrap())).collect();
        assert_eq!(tail, vec![5, 1, 1, 0]); // descriptionRes, enabled, exported, directBootAware
    }

    #[test]
    fn activity_info_roundtrip_with_window_layout() {
        let mut a = ActivityInfo::new(ComponentInfo::new(app(), "com.example.Main"));
        a.theme = 0x7f140002;
        a.launch_mode = 1;
        a.permission = Some("perm".into());
        a.task_affinity = Some("com.example".into());
        a.flags = ActivityInfo::FLAG_HARDWARE_ACCELERATED;
        a.config_changes = 0x40001da0;
        a.soft_input_mode = 0x10;
        a.window_layout = Some(WindowLayout {
            width: -1,
            width_fraction: 0.5,
            height: 300,
            height_fraction: 0.0,
            gravity: 17,
            min_width: 100,
            min_height: 200,
            window_layout_affinity: Some("aff".into()),
        });
        a.max_aspect_ratio = 2.4;
        a.supports_size_changes = true;
        a.known_activity_embedding_certs = Some(vec![Some("c1".into())]);
        a.required_display_category = Some("auto".into());
        roundtrip(&a);
        // No window layout, defaults.
        roundtrip(&ActivityInfo::new(ComponentInfo::new(app(), "com.example.Other")));
    }

    #[test]
    fn activity_info_tail_golden() {
        // The last words of a default ActivityInfo (ActivityInfo.java:2311-2320):
        // resizeMode=2 | requestedVrComponent=null | rotationAnimation=-1 | colorMode=0 |
        // maxAspectRatio=0f | minAspectRatio=0f | supportsSizeChanges=0 | certs=-1 |
        // requiredDisplayCategory=null | requireContentUriPermissionFromCaller=0
        let a = ActivityInfo::new(ComponentInfo::new(app(), "X"));
        let mut p = Parcel::new();
        a.write_to_parcel(&mut p);
        let exp: Vec<u8> = [2i32, -1, -1, 0, 0, 0, 0, -1, -1, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
        let n = p.data_size();
        assert_eq!(&p.data()[n - exp.len()..], &exp[..]);
        // and before them: `windowLayout == null` = int 0
        assert_eq!(&p.data()[n - exp.len() - 4..n - exp.len()], &[0, 0, 0, 0]);
    }

    #[test]
    fn service_and_provider_roundtrip() {
        let mut s = ServiceInfo::new(ComponentInfo::new(app(), "com.example.Svc"));
        s.permission = Some("android.permission.BIND_JOB_SERVICE".into());
        s.flags = 2;
        s.foreground_service_type = 8;
        roundtrip(&s);

        let mut pi = ProviderInfo::new(ComponentInfo::new(app(), "com.example.Prov"), "com.example.prov");
        pi.grant_uri_permissions = true;
        pi.uri_permission_patterns = Some(vec![
            PatternMatcher::new("/a", PatternMatcher::PATTERN_PREFIX),
            PatternMatcher {
                pattern: Some("/b/.*".into()),
                pattern_type: PatternMatcher::PATTERN_ADVANCED_GLOB,
                parsed_pattern: Some(vec![1, 2, 3]),
            },
        ]);
        pi.path_permissions = Some(vec![PathPermission {
            matcher: PatternMatcher::new("/p", PatternMatcher::PATTERN_LITERAL),
            read_permission: Some("r".into()),
            write_permission: None,
        }]);
        pi.init_order = 100;
        pi.multiprocess = true;
        roundtrip(&pi);
    }

    #[test]
    fn pattern_matcher_golden() {
        let mut p = Parcel::new();
        PatternMatcher::new("ab", 1).write_to_parcel(&mut p);
        // String16 "ab" | type 1 | parsedPattern = null (-1)
        assert_eq!(p.data(), &[2, 0, 0, 0, b'a', 0, b'b', 0, 0, 0, 0, 0, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn provider_info_list_squashes_the_application_info() {
        let a = app();
        let p1 = ProviderInfo::new(ComponentInfo::new(a.clone(), "P1"), "auth.one");
        let p2 = ProviderInfo::new(ComponentInfo::new(a.clone(), "P2"), "auth.two");
        let list = ProviderInfoList(vec![p1, p2]);
        let mut sq = Parcel::new();
        list.write_to_parcel(&mut sq);
        let mut full = Parcel::new();
        list.write_unsquashed(&mut full);
        // The second ApplicationInfo body is replaced by a back reference (marker kept).
        let mut one = Parcel::new();
        a.write(&mut one);
        assert_eq!(full.data_size() - sq.data_size(), one.data_size() - 4);
        sq.rewind();
        assert_eq!(ProviderInfoList::read_from_parcel(&mut sq).unwrap(), list);
        assert_eq!(sq.data_avail(), 0);
        full.rewind();
        assert_eq!(ProviderInfoList::read_from_parcel(&mut full).unwrap(), list);
    }

    #[test]
    fn instrumentation_info_roundtrip() {
        let mut i = InstrumentationInfo::default();
        i.item.name = Some("com.example.Instr".into());
        i.item.package_name = Some("com.example.test".into());
        i.target_package = Some("com.example".into());
        i.source_dir = Some("/data/app/t/base.apk".into());
        i.split_dependencies = Some(vec![(0, None)]);
        i.handle_profiling = true;
        roundtrip(&i);
    }

    #[test]
    fn config_and_feature_info_golden() {
        let mut p = Parcel::new();
        ConfigurationInfo { req_touch_screen: 3, req_keyboard_type: 1, req_navigation: 1, req_input_features: 0, req_gl_es_version: 0x30002 }
            .write_to_parcel(&mut p);
        assert_eq!(p.data().len(), 20);
        assert_eq!(&p.data()[16..20], &0x30002i32.to_le_bytes());
        let f = FeatureInfo { name: Some("android.hardware.touchscreen".into()), version: 0, req_gl_es_version: 0, flags: 1 };
        roundtrip(&f);
        roundtrip(&FeatureInfo { name: None, version: 1, req_gl_es_version: 0x20000, flags: 0 });
    }

    #[test]
    fn profiler_info_with_fd() {
        let f = std::fs::File::open("/dev/null").unwrap();
        let pi = ProfilerInfo {
            profile_file: Some("/data/local/tmp/prof".into()),
            profile_fd: Some(ParcelFd { fd: FdHandle::new(OwnedFd::from(f)), comm: None }),
            sampling_interval: 1000,
            auto_stop_profiler: true,
            streaming_output: false,
            agent: None,
            attach_agent_during_bind: false,
            clock_type: 2,
            profiler_output_version: 1,
            profile_long_running_methods: true,
            duration_micros: 5_000_000,
        };
        let p = roundtrip(&pi);
        assert!(p.has_file_descriptors());
        roundtrip(&ProfilerInfo::default());
    }
}
