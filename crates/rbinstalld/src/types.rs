//! Constants and plain argument/result types of `android.os.IInstalld`.
//!
//! Flag values come from `IInstalld.aidl` and `installd_constants.h` (android16-qpr2-release);
//! `StorageManager.FLAG_STORAGE_*` are defined as the same numbers
//! (`StorageManager.java: FLAG_STORAGE_DE = IInstalld.FLAG_STORAGE_DE`...).

// IInstalld.aidl constants
pub const FLAG_STORAGE_DE: i32 = 0x1;
pub const FLAG_STORAGE_CE: i32 = 0x2;
pub const FLAG_STORAGE_EXTERNAL: i32 = 0x4;
pub const FLAG_STORAGE_SDK: i32 = 0x8;
pub const FLAG_CLEAR_CACHE_ONLY: i32 = 0x10;
pub const FLAG_CLEAR_CODE_CACHE_ONLY: i32 = 0x20;
pub const FLAG_FREE_CACHE_V2: i32 = 0x100;
pub const FLAG_FREE_CACHE_V2_DEFY_QUOTA: i32 = 0x200;
pub const FLAG_FREE_CACHE_NOOP: i32 = 0x400;
pub const FLAG_FREE_CACHE_DEFY_TARGET_FREE_BYTES: i32 = 0x800;
pub const FLAG_USE_QUOTA: i32 = 0x1000;
pub const FLAG_FORCE: i32 = 0x2000;
pub const FLAG_CLEAR_APP_DATA_KEEP_ART_PROFILES: i32 = 0x20000;

// installd_constants.h: dexopt flags, passed from Installer.java / the ART service
pub const DEXOPT_PUBLIC: i32 = 1 << 1;
pub const DEXOPT_DEBUGGABLE: i32 = 1 << 2;
pub const DEXOPT_BOOTCOMPLETE: i32 = 1 << 3;
pub const DEXOPT_PROFILE_GUIDED: i32 = 1 << 4;
pub const DEXOPT_SECONDARY_DEX: i32 = 1 << 5;
pub const DEXOPT_FORCE: i32 = 1 << 6;
pub const DEXOPT_STORAGE_CE: i32 = 1 << 7;
pub const DEXOPT_STORAGE_DE: i32 = 1 << 8;
pub const DEXOPT_IDLE_BACKGROUND_JOB: i32 = 1 << 9;
pub const DEXOPT_ENABLE_HIDDEN_API_CHECKS: i32 = 1 << 10;
pub const DEXOPT_GENERATE_COMPACT_DEX: i32 = 1 << 11;
pub const DEXOPT_GENERATE_APP_IMAGE: i32 = 1 << 12;
pub const DEXOPT_FOR_RESTORE: i32 = 1 << 13;
/// All known dexopt flags.
pub const DEXOPT_MASK: i32 = DEXOPT_PUBLIC
    | DEXOPT_DEBUGGABLE
    | DEXOPT_BOOTCOMPLETE
    | DEXOPT_PROFILE_GUIDED
    | DEXOPT_SECONDARY_DEX
    | DEXOPT_FORCE
    | DEXOPT_STORAGE_CE
    | DEXOPT_STORAGE_DE
    | DEXOPT_IDLE_BACKGROUND_JOB
    | DEXOPT_ENABLE_HIDDEN_API_CHECKS
    | DEXOPT_GENERATE_COMPACT_DEX
    | DEXOPT_GENERATE_APP_IMAGE
    | DEXOPT_FOR_RESTORE;

// dexopt.h: `dexopt_needed` as in dalvik.system.DexFile (negative = from the odex)
pub const NO_DEXOPT_NEEDED: i32 = 0;
pub const DEX2OAT_FROM_SCRATCH: i32 = 1;
pub const DEX2OAT_FOR_BOOT_IMAGE: i32 = 2;
pub const DEX2OAT_FOR_FILTER: i32 = 3;

// installd_constants.h
pub const PROFILES_ANALYSIS_OPTIMIZE: i32 = 1;
pub const PROFILES_ANALYSIS_DONT_OPTIMIZE_SMALL_DELTA: i32 = 2;
pub const PROFILES_ANALYSIS_DONT_OPTIMIZE_EMPTY_PROFILES: i32 = 3;
pub const ODEX_NOT_FOUND: i32 = 0;
pub const ODEX_IS_PUBLIC: i32 = 1;
pub const ODEX_IS_PRIVATE: i32 = 2;

/// `android.os.CreateAppDataArgs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateAppDataArgs {
    pub uuid: Option<String>,
    pub package_name: String,
    pub user_id: i32,
    pub flags: i32,
    pub app_id: i32,
    pub previous_app_id: i32,
    pub se_info: String,
    pub target_sdk_version: i32,
}

/// `android.os.CreateAppDataResult`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateAppDataResult {
    pub ce_data_inode: i64,
    pub de_data_inode: i64,
    /// `binder::Status::exceptionCode()` of the creation: 0 ok, -8 for a service specific error.
    pub exception_code: i32,
    pub exception_message: String,
}

/// `android.os.ReconcileSdkDataArgs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileSdkDataArgs {
    pub uuid: Option<String>,
    pub package_name: String,
    pub sub_dir_names: Vec<String>,
    pub user_id: i32,
    pub app_id: i32,
    pub previous_app_id: i32,
    pub se_info: String,
    pub flags: i32,
}

/// The arguments of `IInstalld.dexopt` (`sharedLibraries` is installd's `classLoaderContext`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DexoptArgs {
    pub apk_path: String,
    pub uid: i32,
    pub package_name: String,
    pub instruction_set: String,
    pub dexopt_needed: i32,
    pub output_path: Option<String>,
    pub dex_flags: i32,
    pub compiler_filter: String,
    pub uuid: Option<String>,
    pub class_loader_context: Option<String>,
    pub se_info: Option<String>,
    pub downgrade: bool,
    pub target_sdk_version: i32,
    pub profile_name: Option<String>,
    pub dex_metadata_path: Option<String>,
    pub compilation_reason: Option<String>,
}

/// The six numbers of `getAppSize` / `getUserSize`: code, data, cache, then the same for the
/// external storage.
pub type SizeStats = [i64; 6];
