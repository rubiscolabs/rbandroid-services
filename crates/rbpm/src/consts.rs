//! Constants copied from `android.content.pm.*` (Android 16 QPR2). Every group cites the Java file it
//! comes from; values are the exact ones of the source.

// ---- PackageManager.java: GET_* / MATCH_* flags (long-valued in the API since Android 13) -----------
pub const GET_ACTIVITIES: i64 = 0x0000_0001;
pub const GET_RECEIVERS: i64 = 0x0000_0002;
pub const GET_SERVICES: i64 = 0x0000_0004;
pub const GET_PROVIDERS: i64 = 0x0000_0008;
pub const GET_INSTRUMENTATION: i64 = 0x0000_0010;
pub const GET_INTENT_FILTERS: i64 = 0x0000_0020;
pub const GET_SIGNATURES: i64 = 0x0000_0040;
pub const GET_RESOLVED_FILTER: i64 = 0x0000_0040;
pub const GET_META_DATA: i64 = 0x0000_0080;
pub const GET_GIDS: i64 = 0x0000_0100;
pub const GET_DISABLED_COMPONENTS: i64 = 0x0000_0200;
pub const MATCH_DISABLED_COMPONENTS: i64 = 0x0000_0200;
pub const GET_SHARED_LIBRARY_FILES: i64 = 0x0000_0400;
pub const GET_URI_PERMISSION_PATTERNS: i64 = 0x0000_0800;
pub const GET_PERMISSIONS: i64 = 0x0000_1000;
pub const GET_UNINSTALLED_PACKAGES: i64 = 0x0000_2000;
pub const MATCH_UNINSTALLED_PACKAGES: i64 = 0x0000_2000;
pub const GET_CONFIGURATIONS: i64 = 0x0000_4000;
pub const GET_DISABLED_UNTIL_USED_COMPONENTS: i64 = 0x0000_8000;
pub const MATCH_DISABLED_UNTIL_USED_COMPONENTS: i64 = 0x0000_8000;
pub const MATCH_DEFAULT_ONLY: i64 = 0x0001_0000;
pub const MATCH_ALL: i64 = 0x0002_0000;
pub const MATCH_DIRECT_BOOT_UNAWARE: i64 = 0x0004_0000;
pub const MATCH_DIRECT_BOOT_AWARE: i64 = 0x0008_0000;
pub const MATCH_SYSTEM_ONLY: i64 = 0x0010_0000;
pub const MATCH_FACTORY_ONLY: i64 = 0x0020_0000;
pub const MATCH_ANY_USER: i64 = 0x0040_0000;
pub const MATCH_KNOWN_PACKAGES: i64 = MATCH_UNINSTALLED_PACKAGES | MATCH_ANY_USER;
pub const MATCH_INSTANT: i64 = 0x0080_0000;
pub const MATCH_VISIBLE_TO_INSTANT_APP_ONLY: i64 = 0x0100_0000;
pub const MATCH_EXPLICITLY_VISIBLE_ONLY: i64 = 0x0200_0000;
pub const MATCH_STATIC_SHARED_AND_SDK_LIBRARIES: i64 = 0x0400_0000;
pub const GET_SIGNING_CERTIFICATES: i64 = 0x0800_0000;
pub const MATCH_DIRECT_BOOT_AUTO: i64 = 0x1000_0000;
pub const MATCH_HIDDEN_UNTIL_INSTALLED_COMPONENTS: i64 = 0x2000_0000;
pub const MATCH_CLONE_PROFILE: i64 = 0x2000_0000;
pub const MATCH_APEX: i64 = 0x4000_0000;
/// `GET_ATTRIBUTIONS_LONG` (the int `GET_ATTRIBUTIONS` is `0x80000000`).
pub const GET_ATTRIBUTIONS_LONG: i64 = 0x8000_0000;
pub const MATCH_ARCHIVED_PACKAGES: i64 = 1 << 32;
pub const MATCH_QUARANTINED_COMPONENTS: i64 = 1 << 33;
pub const MATCH_CLONE_PROFILE_LONG: i64 = 1 << 34;

/// `PackageManager.VERSION_CODE_HIGHEST`.
pub const VERSION_CODE_HIGHEST: i64 = -1;

// ---- PackageManager.java: component enabled state -------------------------------------------------
pub const COMPONENT_ENABLED_STATE_DEFAULT: i32 = 0;
pub const COMPONENT_ENABLED_STATE_ENABLED: i32 = 1;
pub const COMPONENT_ENABLED_STATE_DISABLED: i32 = 2;
pub const COMPONENT_ENABLED_STATE_DISABLED_USER: i32 = 3;
pub const COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED: i32 = 4;
pub const DONT_KILL_APP: i32 = 0x1;
pub const SYNCHRONOUS: i32 = 0x2;

// ---- PackageManager.java: signature compare results ----------------------------------------------
pub const SIGNATURE_MATCH: i32 = 0;
pub const SIGNATURE_NEITHER_SIGNED: i32 = 1;
pub const SIGNATURE_FIRST_NOT_SIGNED: i32 = -1;
pub const SIGNATURE_SECOND_NOT_SIGNED: i32 = -2;
pub const SIGNATURE_NO_MATCH: i32 = -3;
pub const SIGNATURE_UNKNOWN_PACKAGE: i32 = -4;

// ---- PackageManager.java: install flags ----------------------------------------------------------
pub const INSTALL_REPLACE_EXISTING: i32 = 0x0000_0002;
pub const INSTALL_ALLOW_TEST: i32 = 0x0000_0004;
pub const INSTALL_INTERNAL: i32 = 0x0000_0010;
pub const INSTALL_FROM_ADB: i32 = 0x0000_0020;
pub const INSTALL_ALL_USERS: i32 = 0x0000_0040;
pub const INSTALL_REQUEST_DOWNGRADE: i32 = 0x0000_0080;
pub const INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS: i32 = 0x0000_0100;
pub const INSTALL_FORCE_VOLUME_UUID: i32 = 0x0000_0200;
pub const INSTALL_FORCE_PERMISSION_PROMPT: i32 = 0x0000_0400;
pub const INSTALL_INSTANT_APP: i32 = 0x0000_0800;
pub const INSTALL_DONT_KILL_APP: i32 = 0x0000_1000;
pub const INSTALL_FULL_APP: i32 = 0x0000_4000;
pub const INSTALL_ALLOCATE_AGGRESSIVE: i32 = 0x0000_8000;
pub const INSTALL_VIRTUAL_PRELOAD: i32 = 0x0001_0000;
pub const INSTALL_APEX: i32 = 0x0002_0000;
pub const INSTALL_ENABLE_ROLLBACK: i32 = 0x0004_0000;
pub const INSTALL_DISABLE_VERIFICATION: i32 = 0x0008_0000;
pub const INSTALL_ALLOW_DOWNGRADE: i32 = 0x0010_0000;
pub const INSTALL_STAGED: i32 = 0x0020_0000;
pub const INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS: i32 = 0x0040_0000;
pub const INSTALL_BYPASS_LOW_TARGET_SDK_BLOCK: i32 = 0x0100_0000;
pub const INSTALL_REQUEST_UPDATE_OWNERSHIP: i32 = 1 << 25;
pub const INSTALL_ARCHIVED: i32 = 1 << 27;

// ---- PackageManager.java: install reasons / scenarios --------------------------------------------
pub const INSTALL_REASON_UNKNOWN: i32 = 0;
pub const INSTALL_REASON_POLICY: i32 = 1;
pub const INSTALL_REASON_DEVICE_RESTORE: i32 = 2;
pub const INSTALL_REASON_DEVICE_SETUP: i32 = 3;
pub const INSTALL_REASON_USER: i32 = 4;
pub const INSTALL_REASON_ROLLBACK: i32 = 5;
pub const UNINSTALL_REASON_UNKNOWN: i32 = 0;
pub const UNINSTALL_REASON_USER_TYPE: i32 = 1;
pub const INSTALL_SCENARIO_DEFAULT: i32 = 0;

// ---- PackageManager.java: install return codes (exact values) ------------------------------------
pub const INSTALL_UNKNOWN: i32 = 0;
pub const INSTALL_SUCCEEDED: i32 = 1;
pub const INSTALL_FAILED_ALREADY_EXISTS: i32 = -1;
pub const INSTALL_FAILED_INVALID_APK: i32 = -2;
pub const INSTALL_FAILED_INVALID_URI: i32 = -3;
pub const INSTALL_FAILED_INSUFFICIENT_STORAGE: i32 = -4;
pub const INSTALL_FAILED_DUPLICATE_PACKAGE: i32 = -5;
pub const INSTALL_FAILED_NO_SHARED_USER: i32 = -6;
pub const INSTALL_FAILED_UPDATE_INCOMPATIBLE: i32 = -7;
pub const INSTALL_FAILED_SHARED_USER_INCOMPATIBLE: i32 = -8;
pub const INSTALL_FAILED_MISSING_SHARED_LIBRARY: i32 = -9;
pub const INSTALL_FAILED_REPLACE_COULDNT_DELETE: i32 = -10;
pub const INSTALL_FAILED_DEXOPT: i32 = -11;
pub const INSTALL_FAILED_OLDER_SDK: i32 = -12;
pub const INSTALL_FAILED_CONFLICTING_PROVIDER: i32 = -13;
pub const INSTALL_FAILED_NEWER_SDK: i32 = -14;
pub const INSTALL_FAILED_TEST_ONLY: i32 = -15;
pub const INSTALL_FAILED_CPU_ABI_INCOMPATIBLE: i32 = -16;
pub const INSTALL_FAILED_MISSING_FEATURE: i32 = -17;
pub const INSTALL_FAILED_CONTAINER_ERROR: i32 = -18;
pub const INSTALL_FAILED_INVALID_INSTALL_LOCATION: i32 = -19;
pub const INSTALL_FAILED_MEDIA_UNAVAILABLE: i32 = -20;
pub const INSTALL_FAILED_VERIFICATION_TIMEOUT: i32 = -21;
pub const INSTALL_FAILED_VERIFICATION_FAILURE: i32 = -22;
pub const INSTALL_FAILED_PACKAGE_CHANGED: i32 = -23;
pub const INSTALL_FAILED_UID_CHANGED: i32 = -24;
pub const INSTALL_FAILED_VERSION_DOWNGRADE: i32 = -25;
pub const INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE: i32 = -26;
pub const INSTALL_FAILED_SANDBOX_VERSION_DOWNGRADE: i32 = -27;
pub const INSTALL_FAILED_MISSING_SPLIT: i32 = -28;
pub const INSTALL_FAILED_DEPRECATED_SDK_VERSION: i32 = -29;
pub const INSTALL_PARSE_FAILED_NOT_APK: i32 = -100;
pub const INSTALL_PARSE_FAILED_BAD_MANIFEST: i32 = -101;
pub const INSTALL_PARSE_FAILED_UNEXPECTED_EXCEPTION: i32 = -102;
pub const INSTALL_PARSE_FAILED_NO_CERTIFICATES: i32 = -103;
pub const INSTALL_PARSE_FAILED_INCONSISTENT_CERTIFICATES: i32 = -104;
pub const INSTALL_PARSE_FAILED_CERTIFICATE_ENCODING: i32 = -105;
pub const INSTALL_PARSE_FAILED_BAD_PACKAGE_NAME: i32 = -106;
pub const INSTALL_PARSE_FAILED_BAD_SHARED_USER_ID: i32 = -107;
pub const INSTALL_PARSE_FAILED_MANIFEST_MALFORMED: i32 = -108;
pub const INSTALL_PARSE_FAILED_MANIFEST_EMPTY: i32 = -109;
pub const INSTALL_FAILED_INTERNAL_ERROR: i32 = -110;
pub const INSTALL_FAILED_USER_RESTRICTED: i32 = -111;
pub const INSTALL_FAILED_DUPLICATE_PERMISSION: i32 = -112;
pub const INSTALL_FAILED_NO_MATCHING_ABIS: i32 = -113;
pub const NO_NATIVE_LIBRARIES: i32 = -114;
pub const INSTALL_FAILED_ABORTED: i32 = -115;
pub const INSTALL_FAILED_SESSION_INVALID: i32 = -116;
pub const INSTALL_FAILED_BAD_DEX_METADATA: i32 = -117;
pub const INSTALL_FAILED_BAD_SIGNATURE: i32 = -118;
pub const INSTALL_FAILED_OTHER_STAGED_SESSION_IN_PROGRESS: i32 = -119;
pub const INSTALL_FAILED_MULTIPACKAGE_INCONSISTENCY: i32 = -120;
pub const INSTALL_FAILED_WRONG_INSTALLED_VERSION: i32 = -121;
pub const INSTALL_FAILED_PROCESS_NOT_DEFINED: i32 = -122;
pub const INSTALL_PARSE_FAILED_RESOURCES_ARSC_COMPRESSED: i32 = -124;
pub const INSTALL_PARSE_FAILED_SKIPPED: i32 = -125;
pub const INSTALL_FAILED_DUPLICATE_PERMISSION_GROUP: i32 = -126;
pub const INSTALL_FAILED_BAD_PERMISSION_GROUP: i32 = -127;
pub const INSTALL_ACTIVATION_FAILED: i32 = -128;
pub const INSTALL_FAILED_PRE_APPROVAL_NOT_AVAILABLE: i32 = -129;
pub const INSTALL_FAILED_SHARED_LIBRARY_BAD_CERTIFICATE_DIGEST: i32 = -130;
pub const INSTALL_FAILED_MULTI_ARCH_NOT_MATCH_ALL_NATIVE_ABIS: i32 = -131;

// ---- PackageManager.java: delete flags / results -------------------------------------------------
pub const DELETE_KEEP_DATA: i32 = 0x0000_0001;
pub const DELETE_ALL_USERS: i32 = 0x0000_0002;
pub const DELETE_SYSTEM_APP: i32 = 0x0000_0004;
pub const DELETE_DONT_KILL_APP: i32 = 0x0000_0008;
pub const DELETE_ARCHIVE: i32 = 0x0000_0010;
pub const DELETE_SUCCEEDED: i32 = 1;
pub const DELETE_FAILED_INTERNAL_ERROR: i32 = -1;
pub const DELETE_FAILED_DEVICE_POLICY_MANAGER: i32 = -2;
pub const DELETE_FAILED_USER_RESTRICTED: i32 = -3;
pub const DELETE_FAILED_OWNER_BLOCKED: i32 = -4;
pub const DELETE_FAILED_ABORTED: i32 = -5;
pub const DELETE_FAILED_USED_SHARED_LIBRARY: i32 = -6;
pub const DELETE_FAILED_APP_PINNED: i32 = -7;

// ---- PackageInstaller.java: statuses and extras --------------------------------------------------
pub const STATUS_PENDING_STREAMING: i32 = -2;
pub const STATUS_PENDING_USER_ACTION: i32 = -1;
pub const STATUS_SUCCESS: i32 = 0;
pub const STATUS_FAILURE: i32 = 1;
pub const STATUS_FAILURE_BLOCKED: i32 = 2;
pub const STATUS_FAILURE_ABORTED: i32 = 3;
pub const STATUS_FAILURE_INVALID: i32 = 4;
pub const STATUS_FAILURE_CONFLICT: i32 = 5;
pub const STATUS_FAILURE_STORAGE: i32 = 6;
pub const STATUS_FAILURE_INCOMPATIBLE: i32 = 7;
pub const STATUS_FAILURE_TIMEOUT: i32 = 8;
pub const MODE_INVALID: i32 = -1;
pub const MODE_FULL_INSTALL: i32 = 1;
pub const MODE_INHERIT_EXISTING: i32 = 2;
pub const USER_ACTION_UNSPECIFIED: i32 = 0;
pub const USER_ACTION_REQUIRED: i32 = 1;
pub const USER_ACTION_NOT_REQUIRED: i32 = 2;
pub const PACKAGE_SOURCE_UNSPECIFIED: i32 = 0;
pub const PACKAGE_SOURCE_OTHER: i32 = 1;
pub const PACKAGE_SOURCE_STORE: i32 = 2;
pub const PACKAGE_SOURCE_LOCAL_FILE: i32 = 3;
pub const PACKAGE_SOURCE_DOWNLOADED_FILE: i32 = 4;
pub const INSTALL_LOCATION_UNSPECIFIED: i32 = -1;
pub const INSTALL_LOCATION_AUTO: i32 = 0;
pub const INSTALL_LOCATION_INTERNAL_ONLY: i32 = 1;
pub const INSTALL_LOCATION_PREFER_EXTERNAL: i32 = 2;
pub const EXTRA_STATUS: &str = "android.content.pm.extra.STATUS";
pub const EXTRA_STATUS_MESSAGE: &str = "android.content.pm.extra.STATUS_MESSAGE";
pub const EXTRA_PACKAGE_NAME: &str = "android.content.pm.extra.PACKAGE_NAME";
pub const EXTRA_SESSION_ID: &str = "android.content.pm.extra.SESSION_ID";
pub const EXTRA_OTHER_PACKAGE_NAME: &str = "android.content.pm.extra.OTHER_PACKAGE_NAME";
pub const EXTRA_LEGACY_STATUS: &str = "android.content.pm.extra.LEGACY_STATUS";
pub const ACTION_CONFIRM_INSTALL: &str = "android.content.pm.action.CONFIRM_INSTALL";
pub const ACTION_CONFIRM_PRE_APPROVAL: &str = "android.content.pm.action.CONFIRM_PRE_APPROVAL";

// ---- ApplicationInfo.java: flags -----------------------------------------------------------------
pub const FLAG_SYSTEM: u32 = 1 << 0;
pub const FLAG_DEBUGGABLE: u32 = 1 << 1;
pub const FLAG_HAS_CODE: u32 = 1 << 2;
pub const FLAG_PERSISTENT: u32 = 1 << 3;
pub const FLAG_FACTORY_TEST: u32 = 1 << 4;
pub const FLAG_ALLOW_TASK_REPARENTING: u32 = 1 << 5;
pub const FLAG_ALLOW_CLEAR_USER_DATA: u32 = 1 << 6;
pub const FLAG_UPDATED_SYSTEM_APP: u32 = 1 << 7;
pub const FLAG_TEST_ONLY: u32 = 1 << 8;
pub const FLAG_SUPPORTS_SMALL_SCREENS: u32 = 1 << 9;
pub const FLAG_SUPPORTS_NORMAL_SCREENS: u32 = 1 << 10;
pub const FLAG_SUPPORTS_LARGE_SCREENS: u32 = 1 << 11;
pub const FLAG_RESIZEABLE_FOR_SCREENS: u32 = 1 << 12;
pub const FLAG_SUPPORTS_SCREEN_DENSITIES: u32 = 1 << 13;
pub const FLAG_VM_SAFE_MODE: u32 = 1 << 14;
pub const FLAG_ALLOW_BACKUP: u32 = 1 << 15;
pub const FLAG_KILL_AFTER_RESTORE: u32 = 1 << 16;
pub const FLAG_RESTORE_ANY_VERSION: u32 = 1 << 17;
pub const FLAG_EXTERNAL_STORAGE: u32 = 1 << 18;
pub const FLAG_SUPPORTS_XLARGE_SCREENS: u32 = 1 << 19;
pub const FLAG_LARGE_HEAP: u32 = 1 << 20;
pub const FLAG_STOPPED: u32 = 1 << 21;
pub const FLAG_SUPPORTS_RTL: u32 = 1 << 22;
pub const FLAG_INSTALLED: u32 = 1 << 23;
pub const FLAG_IS_DATA_ONLY: u32 = 1 << 24;
pub const FLAG_IS_GAME: u32 = 1 << 25;
pub const FLAG_FULL_BACKUP_ONLY: u32 = 1 << 26;
pub const FLAG_USES_CLEARTEXT_TRAFFIC: u32 = 1 << 27;
pub const FLAG_EXTRACT_NATIVE_LIBS: u32 = 1 << 28;
pub const FLAG_HARDWARE_ACCELERATED: u32 = 1 << 29;
pub const FLAG_SUSPENDED: u32 = 1 << 30;
pub const FLAG_MULTIARCH: u32 = 1 << 31;

pub const PRIVATE_FLAG_HIDDEN: u32 = 1 << 0;
pub const PRIVATE_FLAG_CANT_SAVE_STATE: u32 = 1 << 1;
pub const PRIVATE_FLAG_PRIVILEGED: u32 = 1 << 3;
pub const PRIVATE_FLAG_HAS_DOMAIN_URLS: u32 = 1 << 4;
pub const PRIVATE_FLAG_DEFAULT_TO_DEVICE_PROTECTED_STORAGE: u32 = 1 << 5;
pub const PRIVATE_FLAG_DIRECT_BOOT_AWARE: u32 = 1 << 6;
pub const PRIVATE_FLAG_INSTANT: u32 = 1 << 7;
pub const PRIVATE_FLAG_PARTIALLY_DIRECT_BOOT_AWARE: u32 = 1 << 8;
pub const PRIVATE_FLAG_REQUIRED_FOR_SYSTEM_USER: u32 = 1 << 9;
pub const PRIVATE_FLAG_STATIC_SHARED_LIBRARY: u32 = 1 << 14;
pub const PRIVATE_FLAG_ISOLATED_SPLIT_LOADING: u32 = 1 << 15;
pub const PRIVATE_FLAG_VIRTUAL_PRELOAD: u32 = 1 << 16;
pub const PRIVATE_FLAG_OEM: u32 = 1 << 17;
pub const PRIVATE_FLAG_VENDOR: u32 = 1 << 18;
pub const PRIVATE_FLAG_PRODUCT: u32 = 1 << 19;
pub const PRIVATE_FLAG_SIGNED_WITH_PLATFORM_KEY: u32 = 1 << 20;
pub const PRIVATE_FLAG_SYSTEM_EXT: u32 = 1 << 21;
pub const PRIVATE_FLAG_IS_RESOURCE_OVERLAY: u32 = 1 << 28;
pub const PRIVATE_FLAG_ODM: u32 = 1 << 30;
pub const PRIVATE_FLAG_EXT_NOT_LAUNCHED: u32 = 1 << 6;
pub const PRIVATE_FLAG_EXT_CPU_OVERRIDE: u32 = 1 << 5;

// ---- ActivityInfo.java / ServiceInfo.java / ProviderInfo.java: component flags --------------------
pub const ACTIVITY_FLAG_MULTIPROCESS: u32 = 0x0001;
pub const ACTIVITY_FLAG_FINISH_ON_TASK_LAUNCH: u32 = 0x0002;
pub const ACTIVITY_FLAG_CLEAR_TASK_ON_LAUNCH: u32 = 0x0004;
pub const ACTIVITY_FLAG_ALWAYS_RETAIN_TASK_STATE: u32 = 0x0008;
pub const ACTIVITY_FLAG_STATE_NOT_NEEDED: u32 = 0x0010;
pub const ACTIVITY_FLAG_EXCLUDE_FROM_RECENTS: u32 = 0x0020;
pub const ACTIVITY_FLAG_ALLOW_TASK_REPARENTING: u32 = 0x0040;
pub const ACTIVITY_FLAG_NO_HISTORY: u32 = 0x0080;
pub const ACTIVITY_FLAG_HARDWARE_ACCELERATED: u32 = 0x0200;
pub const ACTIVITY_FLAG_SHOW_FOR_ALL_USERS: u32 = 0x0400;
pub const ACTIVITY_FLAG_IMMERSIVE: u32 = 0x0800;
pub const ACTIVITY_FLAG_VISIBLE_TO_INSTANT_APP: u32 = 0x0010_0000;
pub const ACTIVITY_FLAG_IMPLICITLY_VISIBLE_TO_INSTANT_APP: u32 = 0x0020_0000;
pub const ACTIVITY_FLAG_SUPPORTS_PICTURE_IN_PICTURE: u32 = 0x0040_0000;
pub const ACTIVITY_FLAG_SHOW_WHEN_LOCKED: u32 = 0x0080_0000;
pub const ACTIVITY_FLAG_TURN_SCREEN_ON: u32 = 0x0100_0000;
pub const ACTIVITY_FLAG_SYSTEM_USER_ONLY: u32 = 0x2000_0000;
pub const ACTIVITY_FLAG_SINGLE_USER: u32 = 0x4000_0000;
pub const ACTIVITY_FLAG_ALLOW_EMBEDDED: u32 = 0x8000_0000;
pub const LAUNCH_MULTIPLE: i32 = 0;
pub const LAUNCH_SINGLE_TOP: i32 = 1;
pub const LAUNCH_SINGLE_TASK: i32 = 2;
pub const LAUNCH_SINGLE_INSTANCE: i32 = 3;
pub const LAUNCH_SINGLE_INSTANCE_PER_TASK: i32 = 4;
pub const SERVICE_FLAG_STOP_WITH_TASK: u32 = 0x0001;
pub const SERVICE_FLAG_ISOLATED_PROCESS: u32 = 0x0002;
pub const SERVICE_FLAG_EXTERNAL_SERVICE: u32 = 0x0004;
pub const SERVICE_FLAG_USE_APP_ZYGOTE: u32 = 0x0008;
pub const SERVICE_FLAG_SINGLE_USER: u32 = 0x4000_0000;
pub const PROVIDER_FLAG_SINGLE_USER: u32 = 0x4000_0000;

// ---- PackageInfo.java ----------------------------------------------------------------------------
pub const REQUESTED_PERMISSION_REQUIRED: i32 = 0x1;
pub const REQUESTED_PERMISSION_GRANTED: i32 = 0x2;
pub const REQUESTED_PERMISSION_IMPLICIT: i32 = 0x4;
pub const REQUESTED_PERMISSION_NEVER_FOR_LOCATION: i32 = 0x1_0000;

// ---- Intent.java (the few strings the core needs) ------------------------------------------------
pub const ACTION_MAIN: &str = "android.intent.action.MAIN";
pub const ACTION_VIEW: &str = "android.intent.action.VIEW";
pub const ACTION_PACKAGE_ADDED: &str = "android.intent.action.PACKAGE_ADDED";
pub const ACTION_PACKAGE_REMOVED: &str = "android.intent.action.PACKAGE_REMOVED";
pub const ACTION_PACKAGE_FULLY_REMOVED: &str = "android.intent.action.PACKAGE_FULLY_REMOVED";
pub const ACTION_PACKAGE_REPLACED: &str = "android.intent.action.PACKAGE_REPLACED";
pub const ACTION_MY_PACKAGE_REPLACED: &str = "android.intent.action.MY_PACKAGE_REPLACED";
pub const ACTION_PACKAGE_CHANGED: &str = "android.intent.action.PACKAGE_CHANGED";
pub const ACTION_PACKAGE_DATA_CLEARED: &str = "android.intent.action.PACKAGE_DATA_CLEARED";
pub const ACTION_PACKAGE_RESTARTED: &str = "android.intent.action.PACKAGE_RESTARTED";
pub const ACTION_PACKAGE_FIRST_LAUNCH: &str = "android.intent.action.PACKAGE_FIRST_LAUNCH";
pub const ACTION_PACKAGE_NEEDS_VERIFICATION: &str = "android.intent.action.PACKAGE_NEEDS_VERIFICATION";
pub const ACTION_UID_REMOVED: &str = "android.intent.action.UID_REMOVED";
pub const ACTION_PACKAGES_SUSPENDED: &str = "android.intent.action.PACKAGES_SUSPENDED";
pub const ACTION_PACKAGES_UNSUSPENDED: &str = "android.intent.action.PACKAGES_UNSUSPENDED";
pub const CATEGORY_DEFAULT: &str = "android.intent.category.DEFAULT";
pub const CATEGORY_BROWSABLE: &str = "android.intent.category.BROWSABLE";
pub const CATEGORY_LAUNCHER: &str = "android.intent.category.LAUNCHER";
pub const CATEGORY_HOME: &str = "android.intent.category.HOME";
pub const CATEGORY_INFO: &str = "android.intent.category.INFO";
pub const EXTRA_UID: &str = "android.intent.extra.UID";
pub const EXTRA_REPLACING: &str = "android.intent.extra.REPLACING";
pub const EXTRA_DATA_REMOVED: &str = "android.intent.extra.DATA_REMOVED";
pub const EXTRA_REMOVED_FOR_ALL_USERS: &str = "android.intent.extra.REMOVED_FOR_ALL_USERS";
pub const EXTRA_USER_HANDLE: &str = "android.intent.extra.user_handle";
pub const EXTRA_CHANGED_COMPONENT_NAME_LIST: &str = "android.intent.extra.changed_component_name_list";
pub const EXTRA_CHANGED_PACKAGE_LIST: &str = "android.intent.extra.changed_package_list";
pub const EXTRA_CHANGED_UID_LIST: &str = "android.intent.extra.changed_uid_list";
pub const EXTRA_DONT_KILL_APP: &str = "android.intent.extra.DONT_KILL_APP";
pub const EXTRA_ARCHIVAL: &str = "android.intent.extra.ARCHIVAL";
pub const FLAG_ACTIVITY_NEW_TASK: u32 = 0x1000_0000;

// ---- android.os.Process / UserHandle ------------------------------------------------------------
pub const ROOT_UID: i32 = 0;
pub const SYSTEM_UID: i32 = 1000;
pub const PHONE_UID: i32 = 1001;
pub const BLUETOOTH_UID: i32 = 1002;
pub const LOG_UID: i32 = 1007;
pub const NFC_UID: i32 = 1027;
pub const SE_UID: i32 = 1068;
pub const NETWORK_STACK_UID: i32 = 1073;
pub const UWB_UID: i32 = 1083;
pub const SHELL_UID: i32 = 2000;
pub const NOBODY_UID: i32 = 9999;
pub const FIRST_APPLICATION_UID: i32 = 10000;
pub const LAST_APPLICATION_UID: i32 = 19999;
/// `UserHandle.PER_USER_RANGE`.
pub const PER_USER_RANGE: i32 = 100000;
pub const USER_SYSTEM: i32 = 0;
pub const USER_ALL: i32 = -1;
pub const USER_CURRENT: i32 = -2;
pub const USER_NULL: i32 = -10000;
pub const INVALID_UID: i32 = -1;

/// `Build.VERSION_CODES.*` the core refers to.
pub const SDK_LOLLIPOP_MR1: i32 = 22;
pub const SDK_M: i32 = 23;
pub const SDK_N: i32 = 24;
pub const SDK_O: i32 = 26;
pub const SDK_R: i32 = 30;
pub const SDK_CUR_DEVELOPMENT: i32 = 10000;

/// `UserHandle.getUserId(uid)`.
pub fn user_id(uid: i32) -> i32 {
    uid / PER_USER_RANGE
}
/// `UserHandle.getAppId(uid)`.
pub fn app_id(uid: i32) -> i32 {
    uid % PER_USER_RANGE
}
/// `UserHandle.getUid(userId, appId)`.
pub fn make_uid(user_id: i32, app_id: i32) -> i32 {
    user_id * PER_USER_RANGE + app_id % PER_USER_RANGE
}
/// `UserHandle.isApp(uid)`.
pub fn is_app(uid: i32) -> bool {
    let a = app_id(uid);
    (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&a)
}

/// Software UI policy (docs/SYSTEM.md "GL in the VM"): when the environment variable `RB_PM_SOFTWARE_UI=1` is set for the
/// process that hosts the package manager, `ApplicationInfo.flags` / `ActivityInfo.flags` are reported WITHOUT
/// `FLAG_HARDWARE_ACCELERATED`, so every window of every app draws with Skia's CPU canvas (`Surface.lockCanvas`) and no
/// `RenderThread` / EGL / Vulkan is started. For hosts with no GPU driver (the rootless VM); the phone leaves it unset.
/// The packages' manifests and the parsed-package cache are untouched (the policy is applied when infos are generated).
pub fn software_ui_forced() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("RB_PM_SOFTWARE_UI").is_ok_and(|v| v == "1"))
}

/// `ActivityInfo.flags` as reported under the software UI policy (`forced`): the hardware-acceleration bit removed, the rest intact.
pub fn component_flags_for_policy(flags: u32, forced: bool) -> u32 {
    if forced {
        flags & !ACTIVITY_FLAG_HARDWARE_ACCELERATED
    } else {
        flags
    }
}

#[cfg(test)]
mod software_ui_tests {
    use super::*;

    #[test]
    fn policy_strips_only_the_hw_accel_bit() {
        let f = ACTIVITY_FLAG_HARDWARE_ACCELERATED | ACTIVITY_FLAG_IMMERSIVE | ACTIVITY_FLAG_SHOW_WHEN_LOCKED | ACTIVITY_FLAG_MULTIPROCESS;
        assert_eq!(component_flags_for_policy(f, true), ACTIVITY_FLAG_IMMERSIVE | ACTIVITY_FLAG_SHOW_WHEN_LOCKED | ACTIVITY_FLAG_MULTIPROCESS);
        assert_eq!(component_flags_for_policy(f, false), f);
        assert_eq!(component_flags_for_policy(0, true), 0);
    }
}
