//! Numeric constants copied from the Android 16 QPR2 sources.
//!
//! Every group names the Java file it comes from. The values are part of the wire/ABI
//! contract with app processes (`IApplicationThread`, `IUidObserver`, lmkd), so they are
//! spelled exactly as in Android.

// ---- android/app/ProcessStateEnum.aidl (ActivityManager.PROCESS_STATE_*) --------------
pub const PROCESS_STATE_UNKNOWN: i32 = -1;
pub const PROCESS_STATE_PERSISTENT: i32 = 0;
pub const PROCESS_STATE_PERSISTENT_UI: i32 = 1;
pub const PROCESS_STATE_TOP: i32 = 2;
pub const PROCESS_STATE_BOUND_TOP: i32 = 3;
pub const PROCESS_STATE_FOREGROUND_SERVICE: i32 = 4;
pub const PROCESS_STATE_BOUND_FOREGROUND_SERVICE: i32 = 5;
pub const PROCESS_STATE_IMPORTANT_FOREGROUND: i32 = 6;
pub const PROCESS_STATE_IMPORTANT_BACKGROUND: i32 = 7;
pub const PROCESS_STATE_TRANSIENT_BACKGROUND: i32 = 8;
pub const PROCESS_STATE_BACKUP: i32 = 9;
pub const PROCESS_STATE_SERVICE: i32 = 10;
pub const PROCESS_STATE_RECEIVER: i32 = 11;
pub const PROCESS_STATE_TOP_SLEEPING: i32 = 12;
pub const PROCESS_STATE_HEAVY_WEIGHT: i32 = 13;
pub const PROCESS_STATE_HOME: i32 = 14;
pub const PROCESS_STATE_LAST_ACTIVITY: i32 = 15;
pub const PROCESS_STATE_CACHED_ACTIVITY: i32 = 16;
pub const PROCESS_STATE_CACHED_ACTIVITY_CLIENT: i32 = 17;
pub const PROCESS_STATE_CACHED_RECENT: i32 = 18;
pub const PROCESS_STATE_CACHED_EMPTY: i32 = 19;
pub const PROCESS_STATE_NONEXISTENT: i32 = 20;

/// `ActivityManager.isProcStateBackground`: `procState >= PROCESS_STATE_TRANSIENT_BACKGROUND`.
pub fn is_proc_state_background(proc_state: i32) -> bool {
    proc_state >= PROCESS_STATE_TRANSIENT_BACKGROUND
}

/// `ProcessList.makeProcStateString`.
pub fn proc_state_name(s: i32) -> &'static str {
    match s {
        -1 => "unknown",
        0 => "PER",
        1 => "PERU",
        2 => "TOP",
        3 => "BTOP",
        4 => "FGS",
        5 => "BFGS",
        6 => "IMPF",
        7 => "IMPB",
        8 => "TRNB",
        9 => "BKUP",
        10 => "SVC",
        11 => "RCVR",
        12 => "TPSL",
        13 => "HVY",
        14 => "HOME",
        15 => "LAST",
        16 => "CAC",
        17 => "CACC",
        18 => "CRE",
        19 => "CEM",
        20 => "NONE",
        _ => "??",
    }
}

// ---- ProcessList.java oom_adj levels --------------------------------------------------
pub const INVALID_ADJ: i32 = -10000;
pub const UNKNOWN_ADJ: i32 = 1001;
pub const CACHED_APP_MAX_ADJ: i32 = 999;
pub const CACHED_APP_MIN_ADJ: i32 = 900;
pub const CACHED_APP_LMK_FIRST_ADJ: i32 = 950;
pub const CACHED_APP_IMPORTANCE_LEVELS: i32 = 5;
pub const SERVICE_B_ADJ: i32 = 800;
pub const PREVIOUS_APP_ADJ: i32 = 700;
/// `PREVIOUS_APP_MAX_ADJ` with `oomadjuster_prev_laddering` off (checked-in default): 700.
pub const PREVIOUS_APP_MAX_ADJ: i32 = 700;
pub const HOME_APP_ADJ: i32 = 600;
pub const SERVICE_ADJ: i32 = 500;
pub const HEAVY_WEIGHT_APP_ADJ: i32 = 400;
pub const BACKUP_APP_ADJ: i32 = 300;
pub const PERCEPTIBLE_LOW_APP_ADJ: i32 = 250;
pub const PERCEPTIBLE_MEDIUM_APP_ADJ: i32 = 225;
pub const PERCEPTIBLE_APP_ADJ: i32 = 200;
pub const VISIBLE_APP_ADJ: i32 = 100;
/// `VISIBLE_APP_MAX_ADJ` with `oomadjuster_vis_laddering` off: 100 (task layers are added in the
/// compute step, `applyLruAdjust` only re-slots processes whose adj is exactly `VISIBLE_APP_ADJ`).
pub const VISIBLE_APP_MAX_ADJ: i32 = VISIBLE_APP_ADJ;
pub const VISIBLE_APP_LAYER_MAX: i32 = PERCEPTIBLE_APP_ADJ - VISIBLE_APP_ADJ - 1;
pub const PERCEPTIBLE_RECENT_FOREGROUND_APP_ADJ: i32 = 50;
pub const FOREGROUND_APP_ADJ: i32 = 0;
pub const PERSISTENT_SERVICE_ADJ: i32 = -700;
pub const PERSISTENT_PROC_ADJ: i32 = -800;
pub const SYSTEM_ADJ: i32 = -900;
pub const NATIVE_ADJ: i32 = -1000;
/// `OomAdjuster.CACHING_UI_SERVICE_CLIENT_ADJ_THRESHOLD`.
pub const CACHING_UI_SERVICE_CLIENT_ADJ_THRESHOLD: i32 = SERVICE_ADJ;

// ---- ProcessList.java scheduling groups -----------------------------------------------
pub const SCHED_GROUP_UNDEFINED: i32 = i32::MIN;
pub const SCHED_GROUP_BACKGROUND: i32 = 0;
pub const SCHED_GROUP_RESTRICTED: i32 = 1;
pub const SCHED_GROUP_DEFAULT: i32 = 2;
pub const SCHED_GROUP_TOP_APP: i32 = 3;
pub const SCHED_GROUP_TOP_APP_BOUND: i32 = 4;
pub const SCHED_GROUP_FOREGROUND_WINDOW: i32 = 5;

// ---- ActivityManager.PROCESS_CAPABILITY_* ---------------------------------------------
pub const PROCESS_CAPABILITY_NONE: i32 = 0;
pub const PROCESS_CAPABILITY_FOREGROUND_LOCATION: i32 = 1 << 0;
pub const PROCESS_CAPABILITY_FOREGROUND_CAMERA: i32 = 1 << 1;
pub const PROCESS_CAPABILITY_FOREGROUND_MICROPHONE: i32 = 1 << 2;
pub const PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK: i32 = 1 << 3;
/// "Background FGS start allowed" (BFSL).
pub const PROCESS_CAPABILITY_BFSL: i32 = 1 << 4;
pub const PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK: i32 = 1 << 5;
pub const PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL: i32 = 1 << 6;
pub const PROCESS_CAPABILITY_CPU_TIME: i32 = 1 << 7;
pub const PROCESS_CAPABILITY_IMPLICIT_CPU_TIME: i32 = 1 << 8;
pub const PROCESS_CAPABILITY_ALL_IMPLICIT: i32 = PROCESS_CAPABILITY_FOREGROUND_CAMERA
    | PROCESS_CAPABILITY_FOREGROUND_MICROPHONE
    | PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL;
pub const PROCESS_CAPABILITY_ALL: i32 = PROCESS_CAPABILITY_FOREGROUND_LOCATION
    | PROCESS_CAPABILITY_FOREGROUND_CAMERA
    | PROCESS_CAPABILITY_FOREGROUND_MICROPHONE
    | PROCESS_CAPABILITY_POWER_RESTRICTED_NETWORK
    | PROCESS_CAPABILITY_BFSL
    | PROCESS_CAPABILITY_USER_RESTRICTED_NETWORK
    | PROCESS_CAPABILITY_FOREGROUND_AUDIO_CONTROL
    | PROCESS_CAPABILITY_CPU_TIME
    | PROCESS_CAPABILITY_IMPLICIT_CPU_TIME;
/// `OomAdjuster.ALL_CPU_TIME_CAPABILITIES`.
pub const ALL_CPU_TIME_CAPABILITIES: i32 = PROCESS_CAPABILITY_CPU_TIME | PROCESS_CAPABILITY_IMPLICIT_CPU_TIME;
/// `OomAdjuster.CPU_TIME_REASON_*` (also used for the implicit reasons).
pub const CPU_TIME_REASON_NONE: u32 = 0;
pub const CPU_TIME_REASON_OTHER: u32 = 0x1;
pub const CPU_TIME_REASON_TRANSMITTED: u32 = 0x2;
pub const CPU_TIME_REASON_TRANSMITTED_LEGACY: u32 = 0x4;

// ---- Context.BIND_* (android/content/Context.java) ------------------------------------
pub const BIND_AUTO_CREATE: u64 = 0x0001;
pub const BIND_DEBUG_UNBIND: u64 = 0x0002;
pub const BIND_NOT_FOREGROUND: u64 = 0x0004;
pub const BIND_ABOVE_CLIENT: u64 = 0x0008;
pub const BIND_ALLOW_OOM_MANAGEMENT: u64 = 0x0010;
pub const BIND_WAIVE_PRIORITY: u64 = 0x0020;
pub const BIND_IMPORTANT: u64 = 0x0040;
pub const BIND_ADJUST_WITH_ACTIVITY: u64 = 0x0080;
pub const BIND_NOT_PERCEPTIBLE: u64 = 0x0000_0100;
pub const BIND_ALLOW_ACTIVITY_STARTS: u64 = 0x0000_0200;
pub const BIND_INCLUDE_CAPABILITIES: u64 = 0x0000_1000;
pub const BIND_SHARED_ISOLATED_PROCESS: u64 = 0x0000_2000;
pub const BIND_PACKAGE_ISOLATED_PROCESS: u64 = 1 << 14;
pub const BIND_NOT_APP_COMPONENT_USAGE: u64 = 0x0000_8000;
pub const BIND_ALMOST_PERCEPTIBLE: u64 = 0x0001_0000;
pub const BIND_BYPASS_POWER_NETWORK_RESTRICTIONS: u64 = 0x0002_0000;
pub const BIND_ALLOW_FOREGROUND_SERVICE_STARTS_FROM_BACKGROUND: u64 = 0x0004_0000;
pub const BIND_SCHEDULE_LIKE_TOP_APP: u64 = 0x0008_0000;
pub const BIND_ALLOW_BACKGROUND_ACTIVITY_STARTS: u64 = 0x0010_0000;
pub const BIND_RESTRICT_ASSOCIATIONS: u64 = 0x0020_0000;
pub const BIND_ALLOW_INSTANT: u64 = 0x0040_0000;
pub const BIND_IMPORTANT_BACKGROUND: u64 = 0x0080_0000;
pub const BIND_ALLOW_WHITELIST_MANAGEMENT: u64 = 0x0100_0000;
pub const BIND_FOREGROUND_SERVICE_WHILE_AWAKE: u64 = 0x0200_0000;
pub const BIND_FOREGROUND_SERVICE: u64 = 0x0400_0000;
pub const BIND_TREAT_LIKE_ACTIVITY: u64 = 0x0800_0000;
pub const BIND_TREAT_LIKE_VISIBLE_FOREGROUND_SERVICE: u64 = 0x1000_0000;
pub const BIND_SHOWING_UI: u64 = 0x2000_0000;
pub const BIND_NOT_VISIBLE: u64 = 0x4000_0000;
pub const BIND_EXTERNAL_SERVICE: u64 = 0x8000_0000;
pub const BIND_BYPASS_USER_NETWORK_RESTRICTIONS: u64 = 0x1_0000_0000;
pub const BIND_MATCH_QUARANTINED_COMPONENTS: u64 = 0x2_0000_0000;
pub const BIND_ALLOW_FREEZE: u64 = 0x4_0000_0000;
pub const BIND_SIMULATE_ALLOW_FREEZE: u64 = 0x8_0000_0000;
pub const BIND_EXTERNAL_SERVICE_LONG: u64 = 1 << 62;

// ---- android/app/Service.java ---------------------------------------------------------
pub const START_STICKY_COMPATIBILITY: i32 = 0;
pub const START_STICKY: i32 = 1;
pub const START_NOT_STICKY: i32 = 2;
pub const START_REDELIVER_INTENT: i32 = 3;
pub const START_TASK_REMOVED_COMPLETE: i32 = 1000;
pub const START_FLAG_REDELIVERY: i32 = 0x1;
pub const START_FLAG_RETRY: i32 = 0x2;
pub const STOP_FOREGROUND_REMOVE: i32 = 1;
pub const STOP_FOREGROUND_DETACH: i32 = 2;

// ---- ActivityThread.SERVICE_DONE_EXECUTING_* ------------------------------------------
pub const SERVICE_DONE_EXECUTING_ANON: i32 = 0;
pub const SERVICE_DONE_EXECUTING_START: i32 = 1;
pub const SERVICE_DONE_EXECUTING_STOP: i32 = 2;

// ---- ActivityManager.APP_START_MODE_* -------------------------------------------------
pub const APP_START_MODE_NORMAL: i32 = 0;
pub const APP_START_MODE_DELAYED: i32 = 1;
pub const APP_START_MODE_DELAYED_RIGID: i32 = 2;
pub const APP_START_MODE_DISABLED: i32 = 3;

// ---- UidRecord.CHANGE_* (IUidObserver) ------------------------------------------------
pub const UID_CHANGE_GONE: u32 = 1 << 0;
pub const UID_CHANGE_IDLE: u32 = 1 << 1;
pub const UID_CHANGE_ACTIVE: u32 = 1 << 2;
pub const UID_CHANGE_CACHED: u32 = 1 << 3;
pub const UID_CHANGE_UNCACHED: u32 = 1 << 4;
pub const UID_CHANGE_CAPABILITY: u32 = 1 << 5;
pub const UID_CHANGE_PROCADJ: u32 = 1 << 6;
pub const UID_CHANGE_PROCSTATE: u32 = 1 << 31;

// ---- ServiceInfo.* --------------------------------------------------------------------
pub const SERVICE_FLAG_STOP_WITH_TASK: i32 = 1;
pub const SERVICE_FLAG_ISOLATED_PROCESS: i32 = 2;
pub const SERVICE_FLAG_EXTERNAL_SERVICE: i32 = 4;
pub const SERVICE_FLAG_USE_APP_ZYGOTE: i32 = 8;
pub const SERVICE_FLAG_SINGLE_USER: i32 = 0x4000_0000;

pub const FOREGROUND_SERVICE_TYPE_NONE: i32 = 0;
pub const FOREGROUND_SERVICE_TYPE_DATA_SYNC: i32 = 1 << 0;
pub const FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK: i32 = 1 << 1;
pub const FOREGROUND_SERVICE_TYPE_PHONE_CALL: i32 = 1 << 2;
pub const FOREGROUND_SERVICE_TYPE_LOCATION: i32 = 1 << 3;
pub const FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE: i32 = 1 << 4;
pub const FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION: i32 = 1 << 5;
pub const FOREGROUND_SERVICE_TYPE_CAMERA: i32 = 1 << 6;
pub const FOREGROUND_SERVICE_TYPE_MICROPHONE: i32 = 1 << 7;
pub const FOREGROUND_SERVICE_TYPE_HEALTH: i32 = 1 << 8;
pub const FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING: i32 = 1 << 9;
pub const FOREGROUND_SERVICE_TYPE_SYSTEM_EXEMPTED: i32 = 1 << 10;
pub const FOREGROUND_SERVICE_TYPE_SHORT_SERVICE: i32 = 1 << 11;
pub const FOREGROUND_SERVICE_TYPE_FILE_MANAGEMENT: i32 = 1 << 12;
pub const FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING: i32 = 1 << 13;
pub const FOREGROUND_SERVICE_TYPE_SPECIAL_USE: i32 = 1 << 30;
/// `startForeground(.., FOREGROUND_SERVICE_TYPE_MANIFEST)`: use the manifest value.
pub const FOREGROUND_SERVICE_TYPE_MANIFEST: i32 = -1;

// ---- ProviderInfo.* -------------------------------------------------------------------
pub const PROVIDER_FLAG_SINGLE_USER: i32 = 0x4000_0000;

// ---- ApplicationInfo.FLAG_* -----------------------------------------------------------
pub const APP_FLAG_SYSTEM: i32 = 1 << 0;
pub const APP_FLAG_DEBUGGABLE: i32 = 1 << 1;
pub const APP_FLAG_VM_SAFE_MODE: i32 = 1 << 14;
pub const APP_FLAG_PERSISTENT: i32 = 1 << 3;

// ---- Build.VERSION_CODES --------------------------------------------------------------
pub const SDK_LOLLIPOP: i32 = 21;
pub const SDK_O: i32 = 26;
pub const SDK_P: i32 = 28;
pub const SDK_S: i32 = 31;
pub const SDK_U: i32 = 34;

// ---- Process.java uid ranges ----------------------------------------------------------
pub const ROOT_UID: i32 = 0;
pub const SYSTEM_UID: i32 = 1000;
pub const PER_USER_RANGE: i32 = 100_000;
pub const FIRST_APPLICATION_UID: i32 = 10_000;
pub const LAST_APPLICATION_UID: i32 = 19_999;
pub const FIRST_APP_ZYGOTE_ISOLATED_UID: i32 = 90_000;
pub const LAST_APP_ZYGOTE_ISOLATED_UID: i32 = 98_999;
pub const FIRST_ISOLATED_UID: i32 = 99_000;
pub const LAST_ISOLATED_UID: i32 = 99_999;
pub const SHARED_USER_GID: i32 = 9997;
pub const FIRST_SHARED_APPLICATION_GID: i32 = 50000;
pub const FIRST_APPLICATION_CACHE_GID: i32 = 20000;
pub const SDCARD_RW_GID: i32 = 1015;
pub const EXT_DATA_RW_GID: i32 = 1078;
pub const EXT_OBB_RW_GID: i32 = 1079;
pub const MEDIA_RW_GID: i32 = 1023;
pub const EXTERNAL_STORAGE_GID: i32 = 1077;
pub const USER_SYSTEM: i32 = 0;

// ---- Zygote.java runtime flags and mount modes ----------------------------------------
pub const ZYGOTE_DEBUG_ENABLE_JDWP: i32 = 1;
pub const ZYGOTE_DEBUG_ENABLE_CHECKJNI: i32 = 1 << 1;
pub const ZYGOTE_DEBUG_ENABLE_SAFEMODE: i32 = 1 << 3;
pub const ZYGOTE_DEBUG_GENERATE_DEBUG_INFO: i32 = 1 << 5;
pub const ZYGOTE_DEBUG_JAVA_DEBUGGABLE: i32 = 1 << 8;
pub const ZYGOTE_DISABLE_VERIFIER: i32 = 1 << 9;
pub const ZYGOTE_ONLY_USE_SYSTEM_OAT_FILES: i32 = 1 << 10;
pub const ZYGOTE_API_ENFORCEMENT_POLICY_SHIFT: i32 = 12;
pub const ZYGOTE_DISABLE_TEST_API_ENFORCEMENT_POLICY: i32 = 1 << 18;
pub const ZYGOTE_PROFILE_FROM_SHELL: i32 = 1 << 15;
pub const ZYGOTE_USE_APP_IMAGE_STARTUP_CACHE: i32 = 1 << 16;
pub const ZYGOTE_PROFILEABLE: i32 = 1 << 24;
pub const ZYGOTE_DEBUG_ENABLE_PTRACE: i32 = 1 << 25;
pub const MOUNT_EXTERNAL_NONE: i32 = 0;
pub const MOUNT_EXTERNAL_DEFAULT: i32 = 1;
pub const MOUNT_EXTERNAL_INSTALLER: i32 = 2;
pub const MOUNT_EXTERNAL_PASS_THROUGH: i32 = 3;
pub const MOUNT_EXTERNAL_ANDROID_WRITABLE: i32 = 4;

// ---- ApplicationExitInfo (reasons carried by KillProcess) -----------------------------
pub const EXIT_REASON_UNKNOWN: i32 = 0;
pub const EXIT_REASON_EXIT_SELF: i32 = 1;
pub const EXIT_REASON_SIGNALED: i32 = 2;
pub const EXIT_REASON_LOW_MEMORY: i32 = 3;
pub const EXIT_REASON_CRASH: i32 = 4;
pub const EXIT_REASON_CRASH_NATIVE: i32 = 5;
pub const EXIT_REASON_ANR: i32 = 6;
pub const EXIT_REASON_INITIALIZATION_FAILURE: i32 = 7;
pub const EXIT_REASON_PERMISSION_CHANGE: i32 = 8;
pub const EXIT_REASON_EXCESSIVE_RESOURCE_USAGE: i32 = 9;
pub const EXIT_REASON_USER_REQUESTED: i32 = 10;
pub const EXIT_REASON_USER_STOPPED: i32 = 11;
pub const EXIT_REASON_DEPENDENCY_DIED: i32 = 12;
pub const EXIT_REASON_OTHER: i32 = 13;
pub const EXIT_REASON_FREEZER: i32 = 14;

// ---- RemoteServiceException type ids --------------------------------------------------
/// `RemoteServiceException.ForegroundServiceDidNotStartInTimeException.TYPE_ID`.
pub const CRASH_TYPE_FOREGROUND_SERVICE_DID_NOT_START_IN_TIME: i32 = 1;

// ---- FGS start allow reasons (PowerExemptionManager subset we model) -------------------
// (see `types::FgsAllowReason`)

/// `Process.isIsolated(uid)` including app-zygote isolated uids.
pub fn is_isolated_uid(uid: i32) -> bool {
    let app = uid % PER_USER_RANGE;
    (FIRST_ISOLATED_UID..=LAST_ISOLATED_UID).contains(&app)
        || (FIRST_APP_ZYGOTE_ISOLATED_UID..=LAST_APP_ZYGOTE_ISOLATED_UID).contains(&app)
}
pub fn user_id_of(uid: i32) -> i32 {
    uid / PER_USER_RANGE
}
pub fn app_id_of(uid: i32) -> i32 {
    uid % PER_USER_RANGE
}
pub fn make_uid(user: i32, app_id: i32) -> i32 {
    user * PER_USER_RANGE + app_id
}

// ---- ActivityManager.RunningAppProcessInfo.IMPORTANCE_* --------------------------------
pub const IMPORTANCE_FOREGROUND: i32 = 100;
pub const IMPORTANCE_FOREGROUND_SERVICE: i32 = 125;
pub const IMPORTANCE_VISIBLE: i32 = 200;
pub const IMPORTANCE_PERCEPTIBLE: i32 = 230;
pub const IMPORTANCE_SERVICE: i32 = 300;
pub const IMPORTANCE_TOP_SLEEPING: i32 = 325;
pub const IMPORTANCE_CANT_SAVE_STATE: i32 = 350;
pub const IMPORTANCE_CACHED: i32 = 400;
pub const IMPORTANCE_GONE: i32 = 1000;

/// `RunningAppProcessInfo.procStateToImportance`.
pub fn proc_state_to_importance(proc_state: i32) -> i32 {
    if proc_state == PROCESS_STATE_NONEXISTENT {
        IMPORTANCE_GONE
    } else if proc_state >= PROCESS_STATE_HOME {
        IMPORTANCE_CACHED
    } else if proc_state == PROCESS_STATE_HEAVY_WEIGHT {
        IMPORTANCE_CANT_SAVE_STATE
    } else if proc_state >= PROCESS_STATE_TOP_SLEEPING {
        IMPORTANCE_TOP_SLEEPING
    } else if proc_state >= PROCESS_STATE_SERVICE {
        IMPORTANCE_SERVICE
    } else if proc_state >= PROCESS_STATE_TRANSIENT_BACKGROUND {
        IMPORTANCE_PERCEPTIBLE
    } else if proc_state >= PROCESS_STATE_IMPORTANT_FOREGROUND {
        IMPORTANCE_VISIBLE
    } else if proc_state >= PROCESS_STATE_FOREGROUND_SERVICE {
        IMPORTANCE_FOREGROUND_SERVICE
    } else {
        IMPORTANCE_FOREGROUND
    }
}
