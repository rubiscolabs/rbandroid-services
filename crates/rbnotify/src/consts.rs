//! Constants lifted from the Android 16 QPR2 sources (values and the file they come from are noted).

// ---- users / uids (android.os.UserHandle, android.os.Process) --------------------------------

/// `UserHandle.USER_ALL`.
pub const USER_ALL: i32 = -1;
/// `UserHandle.USER_CURRENT`.
pub const USER_CURRENT: i32 = -2;
/// `UserHandle.USER_SYSTEM` (the one and only real user on Rubisco).
pub const USER_SYSTEM: i32 = 0;
/// `UserHandle.PER_USER_RANGE`.
pub const PER_USER_RANGE: i32 = 100_000;
/// `Process.ROOT_UID`.
pub const ROOT_UID: i32 = 0;
/// `Process.SYSTEM_UID`.
pub const SYSTEM_UID: i32 = 1000;
/// `Process.PHONE_UID`.
pub const PHONE_UID: i32 = 1001;
/// `Process.SHELL_UID`.
pub const SHELL_UID: i32 = 2000;
/// `Process.INVALID_UID`.
pub const INVALID_UID: i32 = -1;
/// The package name Android uses for "the system" (`PackageManagerService.PLATFORM_PACKAGE_NAME`).
pub const PLATFORM_PACKAGE_NAME: &str = "android";
/// `NotificationManagerService.ROOT_PKG`.
pub const ROOT_PKG: &str = "root";

/// `UserHandle.getUserId(uid)`.
pub fn user_id_of_uid(uid: i32) -> i32 {
    uid / PER_USER_RANGE
}

/// `UserHandle.getAppId(uid)`.
pub fn app_id_of_uid(uid: i32) -> i32 {
    uid % PER_USER_RANGE
}

/// `UserHandle.isSameApp`.
pub fn is_same_app(a: i32, b: i32) -> bool {
    app_id_of_uid(a) == app_id_of_uid(b)
}

// ---- permissions -------------------------------------------------------------------------------

pub const PERM_POST_NOTIFICATIONS: &str = "android.permission.POST_NOTIFICATIONS";
pub const PERM_MANAGE_NOTIFICATIONS: &str = "android.permission.MANAGE_NOTIFICATIONS";
pub const PERM_STATUS_BAR_SERVICE: &str = "android.permission.STATUS_BAR_SERVICE";
pub const PERM_ACCESS_NOTIFICATIONS: &str = "android.permission.ACCESS_NOTIFICATIONS";
pub const PERM_UNLIMITED_TOASTS: &str = "android.permission.UNLIMITED_TOASTS";
pub const PERM_USE_FULL_SCREEN_INTENT: &str = "android.permission.USE_FULL_SCREEN_INTENT";
pub const PERM_INTERACT_ACROSS_USERS: &str = "android.permission.INTERACT_ACROSS_USERS";
pub const PERM_INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
pub const PERM_POST_PROMOTED_NOTIFICATIONS: &str = "android.permission.POST_PROMOTED_NOTIFICATIONS";
pub const PERM_MEDIA_CONTENT_CONTROL: &str = "android.permission.MEDIA_CONTENT_CONTROL";

/// Android 13: apps targeting below this get `POST_NOTIFICATIONS` implicitly
/// (`Build.VERSION_CODES.TIRAMISU`).
pub const TARGET_SDK_TIRAMISU: i32 = 33;
/// `Build.VERSION_CODES.O` (notification channels).
pub const TARGET_SDK_O: i32 = 26;
/// `Build.VERSION_CODES.LOLLIPOP_MR1`; `NotificationManager.fixNotification` requires a small icon above this.
pub const TARGET_SDK_LOLLIPOP_MR1: i32 = 22;
/// `Build.VERSION_CODES.R`: `CHANGE_BACKGROUND_CUSTOM_TOAST_BLOCK` is gated on it.
pub const TARGET_SDK_R: i32 = 30;

// ---- Notification.flags (core/java/android/app/Notification.java) ---------------------------------

pub const FLAG_SHOW_LIGHTS: i32 = 0x0000_0001;
pub const FLAG_ONGOING_EVENT: i32 = 0x0000_0002;
pub const FLAG_INSISTENT: i32 = 0x0000_0004;
pub const FLAG_ONLY_ALERT_ONCE: i32 = 0x0000_0008;
pub const FLAG_AUTO_CANCEL: i32 = 0x0000_0010;
pub const FLAG_NO_CLEAR: i32 = 0x0000_0020;
pub const FLAG_FOREGROUND_SERVICE: i32 = 0x0000_0040;
pub const FLAG_HIGH_PRIORITY: i32 = 0x0000_0080;
pub const FLAG_LOCAL_ONLY: i32 = 0x0000_0100;
pub const FLAG_GROUP_SUMMARY: i32 = 0x0000_0200;
pub const FLAG_AUTOGROUP_SUMMARY: i32 = 0x0000_0400;
pub const FLAG_CAN_COLORIZE: i32 = 0x0000_0800;
pub const FLAG_BUBBLE: i32 = 0x0000_1000;
pub const FLAG_NO_DISMISS: i32 = 0x0000_2000;
pub const FLAG_FSI_REQUESTED_BUT_DENIED: i32 = 0x0000_4000;
pub const FLAG_USER_INITIATED_JOB: i32 = 0x0000_8000;
pub const FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY: i32 = 0x0001_0000;
pub const FLAG_SILENT: i32 = 1 << 17;
pub const FLAG_PROMOTED_ONGOING: i32 = 0x0004_0000;

// Notification.defaults
pub const DEFAULT_SOUND: i32 = 1;
pub const DEFAULT_VIBRATE: i32 = 2;
pub const DEFAULT_LIGHTS: i32 = 4;

// Notification.priority
pub const PRIORITY_MIN: i32 = -2;
pub const PRIORITY_LOW: i32 = -1;
pub const PRIORITY_DEFAULT: i32 = 0;
pub const PRIORITY_HIGH: i32 = 1;
pub const PRIORITY_MAX: i32 = 2;

// Notification.visibility
pub const VISIBILITY_SECRET: i32 = -1;
pub const VISIBILITY_PRIVATE: i32 = 0;
pub const VISIBILITY_PUBLIC: i32 = 1;
/// `NotificationManager.VISIBILITY_NO_OVERRIDE`.
pub const VISIBILITY_NO_OVERRIDE: i32 = -1000;

// Notification group alert behaviour
pub const GROUP_ALERT_ALL: i32 = 0;
pub const GROUP_ALERT_SUMMARY: i32 = 1;
pub const GROUP_ALERT_CHILDREN: i32 = 2;

pub const COLOR_DEFAULT: i32 = 0;
pub const COLOR_INVALID: i32 = 1;

// Notification categories used by the service
pub const CATEGORY_CALL: &str = "call";
pub const CATEGORY_MESSAGE: &str = "msg";
pub const CATEGORY_ALARM: &str = "alarm";
pub const CATEGORY_REMINDER: &str = "reminder";
pub const CATEGORY_EVENT: &str = "event";
pub const CATEGORY_TRANSPORT: &str = "transport";
pub const CATEGORY_PROGRESS: &str = "progress";
pub const CATEGORY_CAR_EMERGENCY: &str = "car_emergency";
pub const CATEGORY_CAR_WARNING: &str = "car_warning";

/// `Notification.getTimeoutAfter` default applied by `fixNotification`:
/// `NotificationManagerService.NOTIFICATION_TTL` = 3 days.
pub const NOTIFICATION_TTL_MS: i64 = 3 * 24 * 60 * 60 * 1000;
/// `NotificationManagerService.NOTIFICATION_MAX_AGE_AT_POST` = 14 days.
pub const NOTIFICATION_MAX_AGE_AT_POST_MS: i64 = 14 * 24 * 60 * 60 * 1000;

// ---- importance (NotificationManager) -------------------------------------------------------------

pub const IMPORTANCE_UNSPECIFIED: i32 = -1000;
pub const IMPORTANCE_NONE: i32 = 0;
pub const IMPORTANCE_MIN: i32 = 1;
pub const IMPORTANCE_LOW: i32 = 2;
pub const IMPORTANCE_DEFAULT: i32 = 3;
pub const IMPORTANCE_HIGH: i32 = 4;
pub const IMPORTANCE_MAX: i32 = 5;

// ---- cancel reasons (NotificationListenerService.REASON_*) ------------------------------------------

pub const REASON_CLICK: i32 = 1;
pub const REASON_CANCEL: i32 = 2;
pub const REASON_CANCEL_ALL: i32 = 3;
pub const REASON_ERROR: i32 = 4;
pub const REASON_PACKAGE_CHANGED: i32 = 5;
pub const REASON_USER_STOPPED: i32 = 6;
pub const REASON_PACKAGE_BANNED: i32 = 7;
pub const REASON_APP_CANCEL: i32 = 8;
pub const REASON_APP_CANCEL_ALL: i32 = 9;
pub const REASON_LISTENER_CANCEL: i32 = 10;
pub const REASON_LISTENER_CANCEL_ALL: i32 = 11;
pub const REASON_GROUP_SUMMARY_CANCELED: i32 = 12;
pub const REASON_GROUP_OPTIMIZATION: i32 = 13;
pub const REASON_PACKAGE_SUSPENDED: i32 = 14;
pub const REASON_PROFILE_TURNED_OFF: i32 = 15;
pub const REASON_UNAUTOBUNDLED: i32 = 16;
pub const REASON_CHANNEL_BANNED: i32 = 17;
pub const REASON_SNOOZED: i32 = 18;
pub const REASON_TIMEOUT: i32 = 19;
pub const REASON_CHANNEL_REMOVED: i32 = 20;
pub const REASON_CLEAR_DATA: i32 = 21;
pub const REASON_ASSISTANT_CANCEL: i32 = 22;
pub const REASON_LOCKDOWN: i32 = 23;
pub const REASON_BUNDLE_DISMISSED: i32 = 24;

// ---- interruption filters / zen (NotificationManager, Settings.Global) -------------------------------

pub const INTERRUPTION_FILTER_UNKNOWN: i32 = 0;
pub const INTERRUPTION_FILTER_ALL: i32 = 1;
pub const INTERRUPTION_FILTER_PRIORITY: i32 = 2;
pub const INTERRUPTION_FILTER_NONE: i32 = 3;
pub const INTERRUPTION_FILTER_ALARMS: i32 = 4;

pub const ZEN_MODE_OFF: i32 = 0;
pub const ZEN_MODE_IMPORTANT_INTERRUPTIONS: i32 = 1;
pub const ZEN_MODE_NO_INTERRUPTIONS: i32 = 2;
pub const ZEN_MODE_ALARMS: i32 = 3;

// NotificationManager.Policy
pub const PRIORITY_CATEGORY_REMINDERS: i32 = 1 << 0;
pub const PRIORITY_CATEGORY_EVENTS: i32 = 1 << 1;
pub const PRIORITY_CATEGORY_MESSAGES: i32 = 1 << 2;
pub const PRIORITY_CATEGORY_CALLS: i32 = 1 << 3;
pub const PRIORITY_CATEGORY_REPEAT_CALLERS: i32 = 1 << 4;
pub const PRIORITY_CATEGORY_ALARMS: i32 = 1 << 5;
pub const PRIORITY_CATEGORY_MEDIA: i32 = 1 << 6;
pub const PRIORITY_CATEGORY_SYSTEM: i32 = 1 << 7;
pub const PRIORITY_CATEGORY_CONVERSATIONS: i32 = 1 << 8;

pub const PRIORITY_SENDERS_ANY: i32 = 0;
pub const PRIORITY_SENDERS_CONTACTS: i32 = 1;
pub const PRIORITY_SENDERS_STARRED: i32 = 2;

pub const CONVERSATION_SENDERS_UNSET: i32 = -1;
pub const CONVERSATION_SENDERS_NONE: i32 = 3;
pub const CONVERSATION_SENDERS_ANYONE: i32 = 1;
pub const CONVERSATION_SENDERS_IMPORTANT: i32 = 2;

pub const SUPPRESSED_EFFECT_SCREEN_OFF: i32 = 1 << 0;
pub const SUPPRESSED_EFFECT_SCREEN_ON: i32 = 1 << 1;
pub const SUPPRESSED_EFFECT_FULL_SCREEN_INTENT: i32 = 1 << 2;
pub const SUPPRESSED_EFFECT_LIGHTS: i32 = 1 << 3;
pub const SUPPRESSED_EFFECT_PEEK: i32 = 1 << 4;
pub const SUPPRESSED_EFFECT_STATUS_BAR: i32 = 1 << 5;
pub const SUPPRESSED_EFFECT_BADGE: i32 = 1 << 6;
pub const SUPPRESSED_EFFECT_AMBIENT: i32 = 1 << 7;
pub const SUPPRESSED_EFFECT_NOTIFICATION_LIST: i32 = 1 << 8;

/// `ZenModeConfig.DEFAULT_SUPPRESSED_VISUAL_EFFECTS` = 157.
pub const DEFAULT_SUPPRESSED_VISUAL_EFFECTS: i32 = SUPPRESSED_EFFECT_SCREEN_OFF
    | SUPPRESSED_EFFECT_FULL_SCREEN_INTENT
    | SUPPRESSED_EFFECT_LIGHTS
    | SUPPRESSED_EFFECT_PEEK
    | SUPPRESSED_EFFECT_AMBIENT;

/// `ValidateNotificationPeople.VALID_CONTACT` / `STARRED_CONTACT` affinity levels.
pub const VALID_CONTACT_AFFINITY: f32 = 0.5;
pub const STARRED_CONTACT_AFFINITY: f32 = 1.0;

// ---- listener hints (NotificationListenerService) ------------------------------------------------------

pub const HINT_HOST_DISABLE_EFFECTS: i32 = 1;
pub const HINT_HOST_DISABLE_NOTIFICATION_EFFECTS: i32 = 1 << 1;
pub const HINT_HOST_DISABLE_CALL_EFFECTS: i32 = 1 << 2;

/// `NotificationListenerService.NOTIFICATION_CHANNEL_OR_GROUP_ADDED` / `_UPDATED` / `_DELETED`.
pub const NOTIFICATION_CHANNEL_OR_GROUP_ADDED: i32 = 1;
pub const NOTIFICATION_CHANNEL_OR_GROUP_UPDATED: i32 = 2;
pub const NOTIFICATION_CHANNEL_OR_GROUP_DELETED: i32 = 3;

// ---- channels (NotificationChannel / PreferencesHelper) -------------------------------------------------

pub const DEFAULT_CHANNEL_ID: &str = "miscellaneous";
/// `NotificationChannel.MAX_TEXT_LENGTH`.
pub const CHANNEL_MAX_TEXT_LENGTH: usize = 1000;
/// `NotificationChannel.MAX_VIBRATION_LENGTH`.
pub const CHANNEL_MAX_VIBRATION_LENGTH: usize = 500;
pub const USER_LOCKED_PRIORITY: i32 = 0x01;
pub const USER_LOCKED_VISIBILITY: i32 = 0x02;
pub const USER_LOCKED_IMPORTANCE: i32 = 0x04;
pub const USER_LOCKED_LIGHTS: i32 = 0x08;
pub const USER_LOCKED_VIBRATION: i32 = 0x10;
pub const USER_LOCKED_SOUND: i32 = 0x20;
pub const USER_LOCKED_SHOW_BADGE: i32 = 0x80;
pub const USER_LOCKED_ALLOW_BUBBLE: i32 = 0x100;
/// `NotificationChannelGroup.USER_LOCKED_BLOCKED_STATE`.
pub const GROUP_USER_LOCKED_BLOCKED_STATE: i32 = 0x01;
/// `NotificationChannel.DEFAULT_ALLOW_BUBBLE`.
pub const DEFAULT_ALLOW_BUBBLE: i32 = -1;
/// `PreferencesHelper.NOTIFICATION_CHANNEL_COUNT_LIMIT` / `_GROUP_COUNT_LIMIT`.
pub const NOTIFICATION_CHANNEL_COUNT_LIMIT: usize = 5000;
pub const NOTIFICATION_CHANNEL_GROUP_COUNT_LIMIT: usize = 6000;
/// `Settings.System.DEFAULT_NOTIFICATION_URI`.
pub const DEFAULT_NOTIFICATION_URI: &str = "content://settings/system/notification_sound";
/// `AudioAttributes.USAGE_NOTIFICATION`, `USAGE_ALARM`, `USAGE_NOTIFICATION_RINGTONE`, `USAGE_MEDIA`.
pub const USAGE_UNKNOWN: i32 = 0;
pub const USAGE_MEDIA: i32 = 1;
pub const USAGE_ALARM: i32 = 4;
pub const USAGE_NOTIFICATION: i32 = 5;
pub const USAGE_NOTIFICATION_RINGTONE: i32 = 6;
/// Conversation channel id format used by `createConversationNotificationChannelForPackage`
/// (`NotificationChannel.OLD_CONVERSATION_CHANNEL_ID_FORMAT`, the flag `random_conversation_ids` off).
pub fn conversation_channel_id(parent_id: &str, conversation_id: &str) -> String {
    format!("{parent_id} : {conversation_id}")
}

// ---- service limits (NotificationManagerService) ---------------------------------------------------------

/// `NotificationManagerService.MAX_PACKAGE_NOTIFICATIONS`.
pub const MAX_PACKAGE_NOTIFICATIONS: usize = 50;
/// `NotificationManagerService.DEFAULT_MAX_NOTIFICATION_ENQUEUE_RATE` (per second).
pub const DEFAULT_MAX_NOTIFICATION_ENQUEUE_RATE: f32 = 5.0;
/// `NotificationManagerService.MAX_PACKAGE_TOASTS`.
pub const MAX_PACKAGE_TOASTS: usize = 5;
/// `NotificationManagerService.LONG_DELAY` (3.5 s) and `SHORT_DELAY` (2 s).
pub const TOAST_LONG_DELAY_MS: i64 = 3500;
pub const TOAST_SHORT_DELAY_MS: i64 = 2000;
/// `Toast.LENGTH_SHORT` / `LENGTH_LONG`.
pub const TOAST_LENGTH_SHORT: i32 = 0;
pub const TOAST_LENGTH_LONG: i32 = 1;
/// `NotificationManagerService.FINISH_TOKEN_TIMEOUT`.
pub const FINISH_TOKEN_TIMEOUT_MS: i64 = 11_000;
/// Extra delay for a text toast's "in" animation / the previous text toast's "out" animation
/// (`scheduleDurationReachedLocked`).
pub const TOAST_IN_ANIMATION_MS: i64 = 333;
pub const TOAST_OUT_ANIMATION_MS: i64 = 250;
/// `NotificationManagerService.TOAST_RATE_LIMITS`: (events, window ms).
pub const TOAST_RATE_LIMITS: [(usize, i64); 3] = [(3, 20_000), (5, 42_000), (6, 68_000)];
/// `SnoozeHelper.CONCURRENT_SNOOZE_LIMIT`.
pub const MAX_SNOOZED: usize = 500;
/// `AlertRateLimiter.ALLOWED_ALERT_INTERVAL`.
pub const ALLOWED_ALERT_INTERVAL_MS: i64 = 1000;
/// `config_autoGroupAtCount` (AOSP `config.xml` value 2; the pre-forced-grouping value was 4).
pub const DEFAULT_AUTOGROUP_AT_COUNT: usize = 2;
/// `config_notificationServiceArchiveSize`.
pub const ARCHIVE_SIZE: usize = 100;
/// Repeat-caller threshold, minutes (`ZenModeConfig.DEFAULT_REPEAT_CALLERS_THRESHOLD`, 15).
pub const REPEAT_CALLERS_THRESHOLD_MS: i64 = 15 * 60 * 1000;
