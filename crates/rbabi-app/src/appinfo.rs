//! `android.content.pm.PackageItemInfo`, `ApplicationInfo`, `SharedLibraryInfo`,
//! `VersionedPackage`, `com.android.internal.content.LibraryAlignmentInfo`.
//!
//! Sources (Android 16 QPR2, `frameworks/base/core/java/`):
//! `android/content/pm/PackageItemInfo.java:460` (`writeToParcel`) / `:492` (ctor),
//! `ApplicationInfo.java:2155-2252` (`writeToParcel`) / `:2266-2354` (ctor),
//! `SharedLibraryInfo.java:491` / `:194`, `VersionedPackage.java:119`,
//! `com/android/internal/content/LibraryAlignmentInfo.aidl`,
//! `android/os/Parcel.java:2995` (`maybeWriteSquashed`) / `:3045` (`readSquashed`).
//!
//! There are no `@FlaggedApi`/aconfig branches inside any of these parcel methods: every field
//! below is always written and always read (`PackageItemInfo.isArchived` is a flagged *API* but
//! its parcel slot is unconditional, PackageItemInfo.java:469).

use rbbinder::parcelable::{read_typed_list, write_typed_list};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

// ---- PackageItemInfo -----------------------------------------------------------------------

/// `android.content.pm.PackageItemInfo`. Wire order (PackageItemInfo.java:460-470):
/// String8 name, String8 packageName, int labelRes, CharSequence nonLocalizedLabel
/// (`TextUtils.writeToParcel`: int32 1 + String8), int icon, int logo, Bundle metaData
/// (`writeBundle`), int banner, int showUserIcon, boolean isArchived.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PackageItemInfo {
    pub name: Option<String>,
    pub package_name: Option<String>,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub logo: i32,
    /// Carried opaquely, see [`RawBundle`].
    pub meta_data: Option<RawBundle>,
    pub banner: i32,
    /// `showUserIcon`; `UserHandle.USER_NULL` (-10000) when unset in a parsed package.
    pub show_user_icon: i32,
    pub is_archived: bool,
}

impl PackageItemInfo {
    pub fn write(&self, p: &mut Parcel) {
        p.write_string8(self.name.as_deref());
        p.write_string8(self.package_name.as_deref());
        p.write_i32(self.label_res);
        write_char_sequence(p, self.non_localized_label.as_deref());
        p.write_i32(self.icon);
        p.write_i32(self.logo);
        RawBundle::write_nullable(self.meta_data.as_ref(), p);
        p.write_i32(self.banner);
        p.write_i32(self.show_user_icon);
        p.write_bool(self.is_archived);
    }

    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(PackageItemInfo {
            name: p.read_string8()?,
            package_name: p.read_string8()?,
            label_res: p.read_i32()?,
            non_localized_label: read_char_sequence(p)?,
            icon: p.read_i32()?,
            logo: p.read_i32()?,
            meta_data: RawBundle::read_nullable(p)?,
            banner: p.read_i32()?,
            show_user_icon: p.read_i32()?,
            is_archived: p.read_bool()?,
        })
    }
}

// ---- VersionedPackage ----------------------------------------------------------------------

/// `android.content.pm.VersionedPackage` (VersionedPackage.java:119): String8 packageName,
/// long versionCode.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VersionedPackage {
    pub package_name: Option<String>,
    pub version_code: i64,
}

impl VersionedPackage {
    pub const CLASS_NAME: &'static str = "android.content.pm.VersionedPackage";
}

impl Parcelable for VersionedPackage {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string8(self.package_name.as_deref());
        p.write_i64(self.version_code);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(VersionedPackage { package_name: p.read_string8()?, version_code: p.read_i64()? })
    }
}

// ---- LibraryAlignmentInfo (AIDL structured parcelable) ------------------------------------

/// `com.android.internal.content.LibraryAlignmentInfo`: an AIDL `parcelable` with
/// `String libraryName; int errorCode;`. AIDL-generated wire: int32 total size (counted from
/// the size word), String16 libraryName, int32 errorCode; a reader skips unknown trailing
/// fields and tolerates missing ones.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LibraryAlignmentInfo {
    pub library_name: Option<String>,
    pub error_code: i32,
}

impl Parcelable for LibraryAlignmentInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let start = p.begin_parcelable();
        p.write_string16(self.library_name.as_deref());
        p.write_i32(self.error_code);
        p.end_parcelable(start);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.data_position();
        let end = p.read_parcelable_end()?.ok_or(BAD_VALUE)?; // size < 4 => BadParcelable
        let mut v = LibraryAlignmentInfo::default();
        if p.data_position() < end {
            v.library_name = p.read_string16()?;
        }
        if p.data_position() < end {
            v.error_code = p.read_i32()?;
        }
        let _ = start;
        p.skip_to(end)?;
        Ok(v)
    }
}

// ---- SharedLibraryInfo ---------------------------------------------------------------------

/// `android.content.pm.SharedLibraryInfo` (SharedLibraryInfo.java:491-509, ctor :194).
///
/// Wire: String8 path, String8 packageName, `int hasCodePaths` + String8[] (only if 1),
/// String8 name, long version, int type, `writeParcelable(declaringPackage)` (String16 class
/// name or null, then the object), `writeList(dependentPackages)` (generic values:
/// each `VAL_PARCELABLE`), `writeTypedList(dependencies)`, boolean isNative,
/// `writeParcelableList(optionalDependentPackages)` (each with its class name), and
/// `writeStringList(certDigests)` (String16!).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SharedLibraryInfo {
    pub path: Option<String>,
    pub package_name: Option<String>,
    pub code_paths: Option<Vec<Option<String>>>,
    pub name: Option<String>,
    pub version: i64,
    pub library_type: i32,
    pub declaring_package: Option<VersionedPackage>,
    pub dependent_packages: Option<Vec<VersionedPackage>>,
    pub dependencies: Option<Vec<SharedLibraryInfo>>,
    pub is_native: bool,
    /// Java never holds null here after a read (-1 reads as an empty list); `None` writes -1.
    pub optional_dependent_packages: Option<Vec<VersionedPackage>>,
    pub cert_digests: Option<Vec<Option<String>>>,
}

impl SharedLibraryInfo {
    pub const TYPE_BUILTIN: i32 = 0;
    pub const TYPE_DYNAMIC: i32 = 1;
    pub const TYPE_STATIC: i32 = 2;
}

impl Parcelable for SharedLibraryInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string8(self.path.as_deref());
        p.write_string8(self.package_name.as_deref());
        match &self.code_paths {
            Some(cp) => {
                p.write_i32(1);
                p.write_string8_array(Some(cp));
            }
            None => p.write_i32(0),
        }
        p.write_string8(self.name.as_deref());
        p.write_i64(self.version);
        p.write_i32(self.library_type);
        write_parcelable(p, VersionedPackage::CLASS_NAME, self.declaring_package.as_ref());
        match &self.dependent_packages {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for d in v {
                    write_value_parcelable(p, VersionedPackage::CLASS_NAME, |p| d.write_to_parcel(p));
                }
            }
        }
        write_typed_list(p, self.dependencies.as_deref());
        p.write_bool(self.is_native);
        match &self.optional_dependent_packages {
            None => p.write_i32(-1),
            Some(v) => {
                p.write_i32(v.len() as i32);
                for d in v {
                    write_parcelable(p, VersionedPackage::CLASS_NAME, Some(d));
                }
            }
        }
        p.write_string16_list(self.cert_digests.as_deref());
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let path = p.read_string8()?;
        let package_name = p.read_string8()?;
        let code_paths = if p.read_i32()? != 0 { p.read_string8_array()? } else { None };
        let name = p.read_string8()?;
        let version = p.read_i64()?;
        let library_type = p.read_i32()?;
        let declaring_package = read_parcelable(p, VersionedPackage::CLASS_NAME)?;
        let n = p.read_i32()?;
        let dependent_packages = if n < 0 {
            None
        } else {
            let n = check_count(p, n, 8)?;
            let mut v = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                v.push(read_value_parcelable(
                    p,
                    VersionedPackage::CLASS_NAME,
                    VersionedPackage::read_from_parcel,
                )?);
            }
            Some(v)
        };
        let dependencies = read_typed_list(p)?;
        let is_native = p.read_bool()?;
        let n = p.read_i32()?;
        let optional_dependent_packages = if n < 0 {
            None
        } else {
            let n = check_count(p, n, 4)?;
            let mut v = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                v.push(
                    read_parcelable::<VersionedPackage>(p, VersionedPackage::CLASS_NAME)?
                        .ok_or(UNEXPECTED_NULL)?,
                );
            }
            Some(v)
        };
        let cert_digests = p.read_string16_list()?;
        Ok(SharedLibraryInfo {
            path,
            package_name,
            code_paths,
            name,
            version,
            library_type,
            declaring_package,
            dependent_packages,
            dependencies,
            is_native,
            optional_dependent_packages,
            cert_digests,
        })
    }
}

// ---- ApplicationInfo -----------------------------------------------------------------------

/// `UUID storageUuid`: written as `int 1, long msb, long lsb` (or `int 0`).
pub type StorageUuid = (i64, i64);

/// `SparseArray<int[]> splitDependencies` (`writeSparseArray`, Parcel.java:1652): int32 N
/// (-1 null), then N x (int32 key, `writeValue(int[])` = int32 `VAL_INTARRAY`(18) + int
/// array, or int32 `VAL_NULL`(-1) for a null value).
pub type SparseIntArrays = Option<Vec<(i32, Option<Vec<i32>>)>>;

pub fn write_sparse_int_arrays(p: &mut Parcel, v: &SparseIntArrays) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for (k, a) in v {
                p.write_i32(*k);
                match a {
                    None => p.write_i32(val::NULL),
                    Some(a) => {
                        p.write_i32(val::INTARRAY);
                        p.write_i32_array(Some(a));
                    }
                }
            }
        }
    }
}

pub fn read_sparse_int_arrays(p: &mut Parcel) -> PResult<SparseIntArrays> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let k = p.read_i32()?;
        let a = match p.read_i32()? {
            val::NULL => None,
            val::INTARRAY => p.read_i32_array()?,
            _ => return Err(BAD_TYPE),
        };
        out.push((k, a));
    }
    Ok(Some(out))
}

/// `Parcelling.BuiltIn.ForBoolean` (Parcelling.java:254): null = int 1, false = 0, true = -1.
fn write_parcelling_boolean(p: &mut Parcel, v: Option<bool>) {
    p.write_i32(match v {
        None => 1,
        Some(false) => 0,
        Some(true) => -1,
    });
}
fn read_parcelling_boolean(p: &mut Parcel) -> PResult<Option<bool>> {
    match p.read_i32()? {
        1 => Ok(None),
        0 => Ok(Some(false)),
        -1 => Ok(Some(true)),
        _ => Err(BAD_VALUE), // IllegalStateException("Malformed Parcel reading Boolean")
    }
}

/// `Parcelling.BuiltIn.ForStringSet` (Parcelling.java:173): int N (-1 for null), N String16.
/// A null/-1 reads back as an empty set which `ApplicationInfo`/`ActivityInfo` normalise to
/// null, so `Some(vec![])` and `None` are the same thing to Java; reading yields `None` for
/// both -1 and 0.
pub fn write_string_set(p: &mut Parcel, v: Option<&[Option<String>]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for s in v {
                p.write_string16(s.as_deref());
            }
        }
    }
}
pub fn read_string_set(p: &mut Parcel) -> PResult<Option<Vec<Option<String>>>> {
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 4)?;
    let mut v = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        v.push(p.read_string16()?);
    }
    Ok(Some(v))
}

/// `android.content.pm.ApplicationInfo` (extends [`PackageItemInfo`]).
///
/// Wire order (ApplicationInfo.java:2155-2251), after the squash marker (see below) and the
/// PackageItemInfo fields:
///
/// String8 taskAffinity, permission, processName, className; int theme, flags, privateFlags,
/// privateFlagsExt, requiresSmallestWidthDp, compatibleWidthLimitDp, largestWidthLimitDp;
/// storageUuid (int 0 | int 1 + long + long); String8 scanSourceDir, scanPublicSourceDir,
/// sourceDir, publicSourceDir; String8[] splitNames, splitSourceDirs, splitPublicSourceDirs;
/// SparseArray splitDependencies; String8 nativeLibraryDir, secondaryNativeLibraryDir,
/// nativeLibraryRootDir; int nativeLibraryRootRequiresIsa; String8 primaryCpuAbi,
/// secondaryCpuAbi; String8[] resourceDirs, overlayPaths; String8 seInfo, seInfoUser;
/// String8[] sharedLibraryFiles; typedList sharedLibraryInfos, optionalSharedLibraryInfos;
/// String8 dataDir, deviceProtectedDataDir, credentialProtectedDataDir; int uid, minSdkVersion,
/// targetSdkVersion; long longVersionCode; int enabled, enabledSetting, installLocation;
/// String8 manageSpaceActivityName, backupAgentName; int descriptionRes, uiOptions,
/// fullBackupContent, dataExtractionRulesRes; boolean crossProfile; int
/// networkSecurityConfigRes, category, targetSandboxVersion; String8 classLoaderName;
/// String8[] splitClassLoaderNames; int compileSdkVersion; String8 compileSdkVersionCodename,
/// appComponentFactory; int iconRes, roundIconRes, hiddenApiPolicy, hiddenUntilInstalled;
/// String8 zygotePreloadName; int gwpAsanMode, memtagMode, nativeHeapZeroInitialized;
/// Parcelling-Boolean requestRawExternalStorageAccess; long createTimestamp; appClassNamesByProcess
/// (int N, N x (String16, String16)); int localeConfigRes, allowCrossUidActivitySwitchFromBelow,
/// pageSizeAppCompatFlags; typedArray unalignedNativeLibraries; knownActivityEmbeddingCerts
/// (string set).
///
/// **Squash marker.** `ApplicationInfo.writeToParcel` starts with `Parcel.maybeWriteSquashed`
/// (Parcel.java:2995): an int32 that is 0 for "the body follows" (always the case unless the
/// enclosing parcelable called `Parcel.allowSquashing`, as `ProviderInfoList` does) or, for a
/// repeat of an earlier identical object, the byte distance back to the body of that earlier
/// one (`pos_after_marker - first_body_pos`). [`ApplicationInfo::read_from_parcel`] resolves
/// such back references by re-parsing the earlier body; [`ApplicationInfo::write_to_parcel`]
/// always writes marker 0 and the body; [`SquashWriter`] writes real back references.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplicationInfo {
    pub item: PackageItemInfo,
    pub task_affinity: Option<String>,
    pub permission: Option<String>,
    pub process_name: Option<String>,
    pub class_name: Option<String>,
    pub theme: i32,
    pub flags: i32,
    pub private_flags: i32,
    pub private_flags_ext: i32,
    pub requires_smallest_width_dp: i32,
    pub compatible_width_limit_dp: i32,
    pub largest_width_limit_dp: i32,
    pub storage_uuid: Option<StorageUuid>,
    pub scan_source_dir: Option<String>,
    pub scan_public_source_dir: Option<String>,
    pub source_dir: Option<String>,
    pub public_source_dir: Option<String>,
    pub split_names: String8Array,
    pub split_source_dirs: String8Array,
    pub split_public_source_dirs: String8Array,
    pub split_dependencies: SparseIntArrays,
    pub native_library_dir: Option<String>,
    pub secondary_native_library_dir: Option<String>,
    pub native_library_root_dir: Option<String>,
    pub native_library_root_requires_isa: bool,
    pub primary_cpu_abi: Option<String>,
    pub secondary_cpu_abi: Option<String>,
    pub resource_dirs: String8Array,
    pub overlay_paths: String8Array,
    pub se_info: Option<String>,
    pub se_info_user: Option<String>,
    pub shared_library_files: String8Array,
    pub shared_library_infos: Option<Vec<SharedLibraryInfo>>,
    pub optional_shared_library_infos: Option<Vec<SharedLibraryInfo>>,
    pub data_dir: Option<String>,
    pub device_protected_data_dir: Option<String>,
    pub credential_protected_data_dir: Option<String>,
    pub uid: i32,
    pub min_sdk_version: i32,
    pub target_sdk_version: i32,
    pub long_version_code: i64,
    pub enabled: bool,
    pub enabled_setting: i32,
    pub install_location: i32,
    pub manage_space_activity_name: Option<String>,
    pub backup_agent_name: Option<String>,
    pub description_res: i32,
    pub ui_options: i32,
    pub full_backup_content: i32,
    pub data_extraction_rules_res: i32,
    pub cross_profile: bool,
    pub network_security_config_res: i32,
    pub category: i32,
    pub target_sandbox_version: i32,
    pub class_loader_name: Option<String>,
    pub split_class_loader_names: String8Array,
    pub compile_sdk_version: i32,
    pub compile_sdk_version_codename: Option<String>,
    pub app_component_factory: Option<String>,
    pub icon_res: i32,
    pub round_icon_res: i32,
    /// `mHiddenApiPolicy`: -1 default, 0 disabled, 1 just warn, 2 enabled.
    pub hidden_api_policy: i32,
    pub hidden_until_installed: bool,
    pub zygote_preload_name: Option<String>,
    pub gwp_asan_mode: i32,
    pub memtag_mode: i32,
    pub native_heap_zero_initialized: i32,
    pub request_raw_external_storage_access: Option<bool>,
    pub create_timestamp: i64,
    /// `mAppClassNamesByProcess` (process name -> Application class name). Java only creates the
    /// map when N > 0, so an empty map and `None` are the same on the wire (N = 0).
    pub app_class_names_by_process: Option<Vec<(Option<String>, Option<String>)>>,
    pub locale_config_res: i32,
    pub allow_cross_uid_activity_switch_from_below: bool,
    pub page_size_app_compat_flags: i32,
    pub unaligned_native_libraries: Option<Vec<LibraryAlignmentInfo>>,
    pub known_activity_embedding_certs: Option<Vec<Option<String>>>,
}

impl Default for ApplicationInfo {
    /// Java field initialisers (`new ApplicationInfo()`): enabled, install location
    /// unspecified (-1), category undefined (-1), gwpAsan/memtag/zeroInit/hiddenApi default (-1),
    /// `allowCrossUidActivitySwitchFromBelow` true, everything else zero/null.
    fn default() -> Self {
        ApplicationInfo {
            item: PackageItemInfo { show_user_icon: -10000, ..Default::default() },
            task_affinity: None,
            permission: None,
            process_name: None,
            class_name: None,
            theme: 0,
            flags: 0,
            private_flags: 0,
            private_flags_ext: 0,
            requires_smallest_width_dp: 0,
            compatible_width_limit_dp: 0,
            largest_width_limit_dp: 0,
            storage_uuid: None,
            scan_source_dir: None,
            scan_public_source_dir: None,
            source_dir: None,
            public_source_dir: None,
            split_names: None,
            split_source_dirs: None,
            split_public_source_dirs: None,
            split_dependencies: None,
            native_library_dir: None,
            secondary_native_library_dir: None,
            native_library_root_dir: None,
            native_library_root_requires_isa: false,
            primary_cpu_abi: None,
            secondary_cpu_abi: None,
            resource_dirs: None,
            overlay_paths: None,
            se_info: None,
            se_info_user: None,
            shared_library_files: None,
            shared_library_infos: None,
            optional_shared_library_infos: None,
            data_dir: None,
            device_protected_data_dir: None,
            credential_protected_data_dir: None,
            uid: 0,
            min_sdk_version: 0,
            target_sdk_version: 0,
            long_version_code: 0,
            enabled: true,
            enabled_setting: 0,
            install_location: -1,
            manage_space_activity_name: None,
            backup_agent_name: None,
            description_res: 0,
            ui_options: 0,
            full_backup_content: 0,
            data_extraction_rules_res: 0,
            cross_profile: false,
            network_security_config_res: 0,
            category: -1,
            target_sandbox_version: 0,
            class_loader_name: None,
            split_class_loader_names: None,
            compile_sdk_version: 0,
            compile_sdk_version_codename: None,
            app_component_factory: None,
            icon_res: 0,
            round_icon_res: 0,
            hidden_api_policy: -1,
            hidden_until_installed: false,
            zygote_preload_name: None,
            gwp_asan_mode: -1,
            memtag_mode: -1,
            native_heap_zero_initialized: -1,
            request_raw_external_storage_access: None,
            create_timestamp: 0,
            app_class_names_by_process: None,
            locale_config_res: 0,
            allow_cross_uid_activity_switch_from_below: true,
            page_size_app_compat_flags: 0,
            unaligned_native_libraries: None,
            known_activity_embedding_certs: None,
        }
    }
}

impl ApplicationInfo {
    /// `ApplicationInfo.FLAG_*` (ApplicationInfo.java): the ones a minimal app needs.
    pub const FLAG_SYSTEM: i32 = 1 << 0;
    pub const FLAG_DEBUGGABLE: i32 = 1 << 1;
    pub const FLAG_HAS_CODE: i32 = 1 << 2;
    pub const FLAG_PERSISTENT: i32 = 1 << 3;
    pub const FLAG_ALLOW_CLEAR_USER_DATA: i32 = 1 << 6;
    pub const FLAG_INSTALLED: i32 = 1 << 23;

    /// A minimal installed, enabled, non-system app: what a parsed `base.apk` with code yields.
    pub fn minimal(package: &str, source_dir: &str, data_dir: &str, uid: i32, target_sdk: i32) -> Self {
        let mut a = ApplicationInfo::default();
        a.item.package_name = Some(package.to_owned());
        a.process_name = Some(package.to_owned());
        a.source_dir = Some(source_dir.to_owned());
        a.public_source_dir = Some(source_dir.to_owned());
        a.data_dir = Some(data_dir.to_owned());
        a.uid = uid;
        a.min_sdk_version = 1;
        a.target_sdk_version = target_sdk;
        a.flags = Self::FLAG_HAS_CODE | Self::FLAG_ALLOW_CLEAR_USER_DATA | Self::FLAG_INSTALLED;
        a.long_version_code = 1;
        a.enabled = true;
        a
    }

    /// Writes the squash marker 0 then the body (the same bytes as Java without
    /// `allowSquashing`).
    pub fn write(&self, p: &mut Parcel) {
        p.write_i32(0);
        self.write_body(p);
    }

    fn write_body(&self, p: &mut Parcel) {
        self.item.write(p);
        p.write_string8(self.task_affinity.as_deref());
        p.write_string8(self.permission.as_deref());
        p.write_string8(self.process_name.as_deref());
        p.write_string8(self.class_name.as_deref());
        p.write_i32(self.theme);
        p.write_i32(self.flags);
        p.write_i32(self.private_flags);
        p.write_i32(self.private_flags_ext);
        p.write_i32(self.requires_smallest_width_dp);
        p.write_i32(self.compatible_width_limit_dp);
        p.write_i32(self.largest_width_limit_dp);
        match self.storage_uuid {
            Some((msb, lsb)) => {
                p.write_i32(1);
                p.write_i64(msb);
                p.write_i64(lsb);
            }
            None => p.write_i32(0),
        }
        p.write_string8(self.scan_source_dir.as_deref());
        p.write_string8(self.scan_public_source_dir.as_deref());
        p.write_string8(self.source_dir.as_deref());
        p.write_string8(self.public_source_dir.as_deref());
        p.write_string8_array(self.split_names.as_deref());
        p.write_string8_array(self.split_source_dirs.as_deref());
        p.write_string8_array(self.split_public_source_dirs.as_deref());
        write_sparse_int_arrays(p, &self.split_dependencies);
        p.write_string8(self.native_library_dir.as_deref());
        p.write_string8(self.secondary_native_library_dir.as_deref());
        p.write_string8(self.native_library_root_dir.as_deref());
        p.write_bool(self.native_library_root_requires_isa);
        p.write_string8(self.primary_cpu_abi.as_deref());
        p.write_string8(self.secondary_cpu_abi.as_deref());
        p.write_string8_array(self.resource_dirs.as_deref());
        p.write_string8_array(self.overlay_paths.as_deref());
        p.write_string8(self.se_info.as_deref());
        p.write_string8(self.se_info_user.as_deref());
        p.write_string8_array(self.shared_library_files.as_deref());
        write_typed_list(p, self.shared_library_infos.as_deref());
        write_typed_list(p, self.optional_shared_library_infos.as_deref());
        p.write_string8(self.data_dir.as_deref());
        p.write_string8(self.device_protected_data_dir.as_deref());
        p.write_string8(self.credential_protected_data_dir.as_deref());
        p.write_i32(self.uid);
        p.write_i32(self.min_sdk_version);
        p.write_i32(self.target_sdk_version);
        p.write_i64(self.long_version_code);
        p.write_bool(self.enabled);
        p.write_i32(self.enabled_setting);
        p.write_i32(self.install_location);
        p.write_string8(self.manage_space_activity_name.as_deref());
        p.write_string8(self.backup_agent_name.as_deref());
        p.write_i32(self.description_res);
        p.write_i32(self.ui_options);
        p.write_i32(self.full_backup_content);
        p.write_i32(self.data_extraction_rules_res);
        p.write_bool(self.cross_profile);
        p.write_i32(self.network_security_config_res);
        p.write_i32(self.category);
        p.write_i32(self.target_sandbox_version);
        p.write_string8(self.class_loader_name.as_deref());
        p.write_string8_array(self.split_class_loader_names.as_deref());
        p.write_i32(self.compile_sdk_version);
        p.write_string8(self.compile_sdk_version_codename.as_deref());
        p.write_string8(self.app_component_factory.as_deref());
        p.write_i32(self.icon_res);
        p.write_i32(self.round_icon_res);
        p.write_i32(self.hidden_api_policy);
        p.write_bool(self.hidden_until_installed);
        p.write_string8(self.zygote_preload_name.as_deref());
        p.write_i32(self.gwp_asan_mode);
        p.write_i32(self.memtag_mode);
        p.write_i32(self.native_heap_zero_initialized);
        write_parcelling_boolean(p, self.request_raw_external_storage_access);
        p.write_i64(self.create_timestamp);
        match &self.app_class_names_by_process {
            None => p.write_i32(0),
            Some(m) => {
                p.write_i32(m.len() as i32);
                for (k, v) in m {
                    p.write_string16(k.as_deref());
                    p.write_string16(v.as_deref());
                }
            }
        }
        p.write_i32(self.locale_config_res);
        p.write_bool(self.allow_cross_uid_activity_switch_from_below);
        p.write_i32(self.page_size_app_compat_flags);
        write_typed_list(p, self.unaligned_native_libraries.as_deref());
        write_string_set(p, self.known_activity_embedding_certs.as_deref());
    }

    fn read_body(p: &mut Parcel) -> PResult<Self> {
        let item = PackageItemInfo::read(p)?;
        let task_affinity = p.read_string8()?;
        let permission = p.read_string8()?;
        let process_name = p.read_string8()?;
        let class_name = p.read_string8()?;
        let theme = p.read_i32()?;
        let flags = p.read_i32()?;
        let private_flags = p.read_i32()?;
        let private_flags_ext = p.read_i32()?;
        let requires_smallest_width_dp = p.read_i32()?;
        let compatible_width_limit_dp = p.read_i32()?;
        let largest_width_limit_dp = p.read_i32()?;
        let storage_uuid = if p.read_i32()? != 0 { Some((p.read_i64()?, p.read_i64()?)) } else { None };
        let scan_source_dir = p.read_string8()?;
        let scan_public_source_dir = p.read_string8()?;
        let source_dir = p.read_string8()?;
        let public_source_dir = p.read_string8()?;
        let split_names = p.read_string8_array()?;
        let split_source_dirs = p.read_string8_array()?;
        let split_public_source_dirs = p.read_string8_array()?;
        let split_dependencies = read_sparse_int_arrays(p)?;
        let native_library_dir = p.read_string8()?;
        let secondary_native_library_dir = p.read_string8()?;
        let native_library_root_dir = p.read_string8()?;
        let native_library_root_requires_isa = p.read_i32()? != 0;
        let primary_cpu_abi = p.read_string8()?;
        let secondary_cpu_abi = p.read_string8()?;
        let resource_dirs = p.read_string8_array()?;
        let overlay_paths = p.read_string8_array()?;
        let se_info = p.read_string8()?;
        let se_info_user = p.read_string8()?;
        let shared_library_files = p.read_string8_array()?;
        let shared_library_infos = read_typed_list(p)?;
        let optional_shared_library_infos = read_typed_list(p)?;
        let data_dir = p.read_string8()?;
        let device_protected_data_dir = p.read_string8()?;
        let credential_protected_data_dir = p.read_string8()?;
        let uid = p.read_i32()?;
        let min_sdk_version = p.read_i32()?;
        let target_sdk_version = p.read_i32()?;
        let long_version_code = p.read_i64()?;
        let enabled = p.read_i32()? != 0;
        let enabled_setting = p.read_i32()?;
        let install_location = p.read_i32()?;
        let manage_space_activity_name = p.read_string8()?;
        let backup_agent_name = p.read_string8()?;
        let description_res = p.read_i32()?;
        let ui_options = p.read_i32()?;
        let full_backup_content = p.read_i32()?;
        let data_extraction_rules_res = p.read_i32()?;
        let cross_profile = p.read_bool()?;
        let network_security_config_res = p.read_i32()?;
        let category = p.read_i32()?;
        let target_sandbox_version = p.read_i32()?;
        let class_loader_name = p.read_string8()?;
        let split_class_loader_names = p.read_string8_array()?;
        let compile_sdk_version = p.read_i32()?;
        let compile_sdk_version_codename = p.read_string8()?;
        let app_component_factory = p.read_string8()?;
        let icon_res = p.read_i32()?;
        let round_icon_res = p.read_i32()?;
        let hidden_api_policy = p.read_i32()?;
        let hidden_until_installed = p.read_i32()? != 0;
        let zygote_preload_name = p.read_string8()?;
        let gwp_asan_mode = p.read_i32()?;
        let memtag_mode = p.read_i32()?;
        let native_heap_zero_initialized = p.read_i32()?;
        let request_raw_external_storage_access = read_parcelling_boolean(p)?;
        let create_timestamp = p.read_i64()?;
        let n = p.read_i32()?;
        let app_class_names_by_process = if n > 0 {
            let n = check_count(p, n, 8)?;
            let mut m = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                m.push((p.read_string16()?, p.read_string16()?));
            }
            Some(m)
        } else {
            None
        };
        let locale_config_res = p.read_i32()?;
        let allow_cross_uid_activity_switch_from_below = p.read_i32()? != 0;
        let page_size_app_compat_flags = p.read_i32()?;
        let unaligned_native_libraries = read_typed_list(p)?;
        let known_activity_embedding_certs = read_string_set(p)?;
        Ok(ApplicationInfo {
            item,
            task_affinity,
            permission,
            process_name,
            class_name,
            theme,
            flags,
            private_flags,
            private_flags_ext,
            requires_smallest_width_dp,
            compatible_width_limit_dp,
            largest_width_limit_dp,
            storage_uuid,
            scan_source_dir,
            scan_public_source_dir,
            source_dir,
            public_source_dir,
            split_names,
            split_source_dirs,
            split_public_source_dirs,
            split_dependencies,
            native_library_dir,
            secondary_native_library_dir,
            native_library_root_dir,
            native_library_root_requires_isa,
            primary_cpu_abi,
            secondary_cpu_abi,
            resource_dirs,
            overlay_paths,
            se_info,
            se_info_user,
            shared_library_files,
            shared_library_infos,
            optional_shared_library_infos,
            data_dir,
            device_protected_data_dir,
            credential_protected_data_dir,
            uid,
            min_sdk_version,
            target_sdk_version,
            long_version_code,
            enabled,
            enabled_setting,
            install_location,
            manage_space_activity_name,
            backup_agent_name,
            description_res,
            ui_options,
            full_backup_content,
            data_extraction_rules_res,
            cross_profile,
            network_security_config_res,
            category,
            target_sandbox_version,
            class_loader_name,
            split_class_loader_names,
            compile_sdk_version,
            compile_sdk_version_codename,
            app_component_factory,
            icon_res,
            round_icon_res,
            hidden_api_policy,
            hidden_until_installed,
            zygote_preload_name,
            gwp_asan_mode,
            memtag_mode,
            native_heap_zero_initialized,
            request_raw_external_storage_access,
            create_timestamp,
            app_class_names_by_process,
            locale_config_res,
            allow_cross_uid_activity_switch_from_below,
            page_size_app_compat_flags,
            unaligned_native_libraries,
            known_activity_embedding_certs,
        })
    }

    /// `ApplicationInfo.CREATOR.createFromParcel` including squash back references.
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        let marker = p.read_i32()?;
        let pos = p.data_position();
        if marker == 0 {
            return Self::read_body(p);
        }
        // `readSquashed`: the first object's body started `marker` bytes before `pos`, right
        // after its own zero marker.
        let target = pos.checked_sub(marker as usize).filter(|_| marker > 0).ok_or(BAD_VALUE)?;
        if target < 4 || p.data()[target - 4..target] != [0, 0, 0, 0] {
            return Err(BAD_VALUE);
        }
        p.set_data_position(target)?;
        let r = Self::read_body(p);
        p.set_data_position(pos)?;
        r
    }
}

impl Parcelable for ApplicationInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        self.write(p)
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Self::read(p)
    }
}

/// Emulates `Parcel.allowSquashing()` + `maybeWriteSquashed`: the first occurrence of an
/// `ApplicationInfo` is written in full, equal repeats become a back reference. (Java squashes
/// by object identity; equal-by-value is a superset that reads back identically.)
#[derive(Default)]
pub struct SquashWriter {
    seen: Vec<(ApplicationInfo, usize)>,
}

impl SquashWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn write_application_info(&mut self, p: &mut Parcel, a: &ApplicationInfo) {
        if let Some((_, first)) = self.seen.iter().find(|(s, _)| s == a) {
            let pos = p.data_position();
            p.write_i32((pos - first + 4) as i32);
            return;
        }
        p.write_i32(0);
        self.seen.push((a.clone(), p.data_position()));
        a.write_body(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rich() -> ApplicationInfo {
        let mut a = ApplicationInfo::minimal(
            "org.fdroid.fdroid",
            "/data/app/~~x==/org.fdroid.fdroid-y==/base.apk",
            "/data/user/0/org.fdroid.fdroid",
            10123,
            35,
        );
        a.item.name = Some("org.fdroid.fdroid.FDroidApp".into());
        a.item.label_res = 0x7f130001;
        a.item.non_localized_label = Some("F-Droid".into());
        a.item.icon = 0x7f0e0000;
        a.item.show_user_icon = -10000;
        a.item.meta_data = Some(RawBundle::empty());
        a.task_affinity = Some("org.fdroid.fdroid".into());
        a.class_name = Some("org.fdroid.fdroid.FDroidApp".into());
        a.theme = 0x7f140001;
        a.storage_uuid = Some((0x1122334455667788, -2));
        a.split_names = some_strings(&["config.xxhdpi"]);
        a.split_source_dirs = some_strings(&["/data/app/x/split_config.xxhdpi.apk"]);
        a.split_public_source_dirs = a.split_source_dirs.clone();
        a.split_dependencies = Some(vec![(1, Some(vec![0])), (2, None)]);
        a.native_library_dir = Some("/data/app/x/lib/x86_64".into());
        a.native_library_root_dir = Some("/data/app/x/lib".into());
        a.primary_cpu_abi = Some("x86_64".into());
        a.resource_dirs = some_strings(&["/vendor/overlay/Foo.apk"]);
        a.se_info = Some("default:targetSdkVersion=35:complete".into());
        a.se_info_user = Some("default:targetSdkVersion=35:complete:partition=system".into());
        a.shared_library_files = some_strings(&["/system/framework/org.apache.http.legacy.jar"]);
        a.shared_library_infos = Some(vec![SharedLibraryInfo {
            path: Some("/system/framework/lib.jar".into()),
            package_name: None,
            code_paths: Some(vec![Some("/system/framework/lib.jar".into())]),
            name: Some("lib".into()),
            version: -1,
            library_type: SharedLibraryInfo::TYPE_BUILTIN,
            declaring_package: Some(VersionedPackage { package_name: Some("android".into()), version_code: 36 }),
            dependent_packages: Some(vec![VersionedPackage { package_name: Some("a.b".into()), version_code: 7 }]),
            dependencies: Some(vec![SharedLibraryInfo { name: Some("dep".into()), ..Default::default() }]),
            is_native: false,
            optional_dependent_packages: Some(vec![VersionedPackage::default()]),
            cert_digests: Some(vec![Some("AB:CD".into())]),
        }]);
        a.device_protected_data_dir = Some("/data/user_de/0/org.fdroid.fdroid".into());
        a.credential_protected_data_dir = Some("/data/user/0/org.fdroid.fdroid".into());
        a.long_version_code = 1_020_001;
        a.compile_sdk_version = 35;
        a.compile_sdk_version_codename = Some("15".into());
        a.app_component_factory = Some("androidx.core.app.CoreComponentFactory".into());
        a.request_raw_external_storage_access = Some(true);
        a.create_timestamp = 123456;
        a.app_class_names_by_process = Some(vec![(Some("p".into()), Some("C".into()))]);
        a.unaligned_native_libraries =
            Some(vec![LibraryAlignmentInfo { library_name: Some("libx.so".into()), error_code: 3 }]);
        a.known_activity_embedding_certs = Some(vec![Some("cert".into())]);
        a
    }

    #[test]
    fn application_info_roundtrip_is_lossless() {
        let a = rich();
        let mut p = Parcel::new();
        a.write_to_parcel(&mut p);
        p.rewind();
        let b = ApplicationInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(a, b);
        assert_eq!(p.data_avail(), 0, "the whole parcel is consumed");
    }

    #[test]
    fn default_application_info_golden_prefix() {
        // new ApplicationInfo() with packageName set; check the leading bytes by hand.
        let mut a = ApplicationInfo::default();
        a.item.package_name = Some("a.b".into());
        let mut p = Parcel::new();
        a.write_to_parcel(&mut p);
        let d = p.data();
        // squash marker 0 | name=null(-1) | packageName "a.b" = len 3 + "a.b\0"
        assert_eq!(&d[0..4], &[0, 0, 0, 0]);
        assert_eq!(&d[4..8], &[0xff; 4]);
        assert_eq!(&d[8..12], &[3, 0, 0, 0]);
        assert_eq!(&d[12..16], b"a.b\0");
        // labelRes 0 | nonLocalizedLabel: kind 1, String8 null | icon 0 | logo 0 | metaData -1
        assert_eq!(&d[16..20], &[0, 0, 0, 0]);
        assert_eq!(&d[20..24], &[1, 0, 0, 0]);
        assert_eq!(&d[24..28], &[0xff; 4]);
        assert_eq!(&d[28..36], &[0; 8]);
        assert_eq!(&d[36..40], &[0xff; 4]);
        // banner 0 | showUserIcon -10000 | isArchived 0
        assert_eq!(&d[40..44], &[0; 4]);
        assert_eq!(&d[44..48], &(-10000i32).to_le_bytes());
        assert_eq!(&d[48..52], &[0; 4]);
        // taskAffinity, permission, processName, className = null
        assert_eq!(&d[52..68], &[0xff; 16]);
        // theme flags privateFlags privateFlagsExt, 3 width limits = 0 ; storageUuid = 0
        assert_eq!(&d[68..100], &[0; 32]);
        // total size is stable: pin it so layout drift is noticed.
        // 1 marker + 12 PackageItemInfo words + 76 ApplicationInfo words, counted by hand from
        // ApplicationInfo.java:2155-2251.
        assert_eq!(p.data_size(), (1 + 12 + 76) * 4);
    }

    #[test]
    fn squashed_repeat_reads_back_as_equal() {
        let a = rich();
        let mut p = Parcel::new();
        let mut sw = SquashWriter::new();
        sw.write_application_info(&mut p, &a);
        let first_len = p.data_size();
        sw.write_application_info(&mut p, &a);
        // the repeat is a single int32 back reference
        assert_eq!(p.data_size(), first_len + 4);
        let marker = i32::from_le_bytes(p.data()[first_len..first_len + 4].try_into().unwrap());
        // distance from after the repeat's marker back to the first body (which starts at 4)
        assert_eq!(marker as usize, first_len + 4 - 4);
        p.rewind();
        assert_eq!(ApplicationInfo::read(&mut p).unwrap(), a);
        assert_eq!(ApplicationInfo::read(&mut p).unwrap(), a);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn bad_squash_reference_is_rejected() {
        let mut p = Parcel::new();
        p.write_i32(9999);
        p.rewind();
        assert_eq!(ApplicationInfo::read(&mut p), Err(BAD_VALUE));
        let mut p = Parcel::new();
        p.write_i32(-4);
        p.rewind();
        assert_eq!(ApplicationInfo::read(&mut p), Err(BAD_VALUE));
    }

    #[test]
    fn library_alignment_info_is_size_prefixed() {
        let l = LibraryAlignmentInfo { library_name: Some("lib".into()), error_code: 5 };
        let mut p = Parcel::new();
        l.write_to_parcel(&mut p);
        // size = 4 (self) + String16 "lib" (4 + 8) + int 4 = 20
        assert_eq!(&p.data()[0..4], &20i32.to_le_bytes());
        assert_eq!(p.data_size(), 20);
        p.rewind();
        assert_eq!(LibraryAlignmentInfo::read_from_parcel(&mut p).unwrap(), l);
    }

    #[test]
    fn library_alignment_info_skips_unknown_trailing_fields() {
        let mut p = Parcel::new();
        let s = p.begin_parcelable();
        p.write_string16(Some("x"));
        p.write_i32(1);
        p.write_i32(0x7777); // a field a newer version added
        p.end_parcelable(s);
        p.write_i32(42);
        p.rewind();
        assert_eq!(
            LibraryAlignmentInfo::read_from_parcel(&mut p).unwrap(),
            LibraryAlignmentInfo { library_name: Some("x".into()), error_code: 1 }
        );
        assert_eq!(p.read_i32().unwrap(), 42);
    }

    #[test]
    fn shared_library_info_dependent_packages_are_parcelable_values() {
        let s = SharedLibraryInfo {
            dependent_packages: Some(vec![VersionedPackage { package_name: Some("p".into()), version_code: 2 }]),
            ..Default::default()
        };
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        // find VAL_PARCELABLE(4) followed by a length and the class name
        let mut found = false;
        for off in (0..p.data_size() - 8).step_by(4) {
            if p.data()[off..off + 4] == [4, 0, 0, 0] && p.data()[off + 8..off + 12] == [35, 0, 0, 0] {
                found = true; // class name length 35: "android.content.pm.VersionedPackage"
            }
        }
        assert!(found);
        p.rewind();
        assert_eq!(SharedLibraryInfo::read_from_parcel(&mut p).unwrap(), s);
    }

    #[test]
    fn parcelling_boolean_encodings() {
        let mut p = Parcel::new();
        write_parcelling_boolean(&mut p, None);
        write_parcelling_boolean(&mut p, Some(false));
        write_parcelling_boolean(&mut p, Some(true));
        assert_eq!(p.data(), &[1, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        p.rewind();
        assert_eq!(read_parcelling_boolean(&mut p).unwrap(), None);
        assert_eq!(read_parcelling_boolean(&mut p).unwrap(), Some(false));
        assert_eq!(read_parcelling_boolean(&mut p).unwrap(), Some(true));
        let mut p = Parcel::new();
        p.write_i32(5);
        p.rewind();
        assert!(read_parcelling_boolean(&mut p).is_err());
    }

    #[test]
    fn sparse_array_wire() {
        let mut p = Parcel::new();
        write_sparse_int_arrays(&mut p, &Some(vec![(3, Some(vec![1, 2])), (4, None)]));
        // N=2 | key 3, VAL_INTARRAY 18, len 2, 1, 2 | key 4, VAL_NULL -1
        let exp: Vec<u8> = [2i32, 3, 18, 2, 1, 2, 4, -1].iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(p.data(), &exp[..]);
    }
}
