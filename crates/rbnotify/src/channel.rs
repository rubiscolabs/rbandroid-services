//! `NotificationChannel` and `NotificationChannelGroup` (core/java/android/app/).

use crate::consts::*;

fn trim_text(s: &str) -> String {
    if s.chars().count() > CHANNEL_MAX_TEXT_LENGTH {
        s.chars().take(CHANNEL_MAX_TEXT_LENGTH).collect()
    } else {
        s.to_string()
    }
}

/// `android.app.NotificationChannel`. Field names follow the Java `m*` members.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationChannel {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub importance: i32,
    pub bypass_dnd: bool,
    pub lockscreen_visibility: i32,
    /// Sound uri (`None` = silent channel). New channels default to the notification sound.
    pub sound: Option<String>,
    /// `AudioAttributes.getUsage()` of the channel sound.
    pub audio_usage: i32,
    pub lights: bool,
    pub light_color: i32,
    pub vibration_enabled: bool,
    pub vibration_pattern: Option<Vec<i64>>,
    pub show_badge: bool,
    pub group: Option<String>,
    pub deleted: bool,
    pub deleted_time_ms: i64,
    pub blockable_system: bool,
    pub allow_bubbles: i32,
    pub user_locked_fields: i32,
    pub original_importance: i32,
    pub important_conversation: bool,
    pub parent_channel_id: Option<String>,
    pub conversation_id: Option<String>,
    pub demoted: bool,
    pub importance_locked_by_critical_device_function: bool,
    pub user_visible_task_shown: bool,
}

impl NotificationChannel {
    /// `new NotificationChannel(id, name, importance)`.
    pub fn new(id: &str, name: &str, importance: i32) -> Self {
        let mut c = Self {
            id: id.to_string(),
            name: trim_text(name),
            description: None,
            importance: IMPORTANCE_UNSPECIFIED,
            bypass_dnd: false,
            lockscreen_visibility: VISIBILITY_NO_OVERRIDE,
            sound: Some(DEFAULT_NOTIFICATION_URI.to_string()),
            audio_usage: USAGE_NOTIFICATION,
            lights: false,
            light_color: 0,
            vibration_enabled: false,
            vibration_pattern: None,
            show_badge: true,
            group: None,
            deleted: false,
            deleted_time_ms: -1,
            blockable_system: false,
            allow_bubbles: DEFAULT_ALLOW_BUBBLE,
            user_locked_fields: 0,
            original_importance: IMPORTANCE_UNSPECIFIED,
            important_conversation: false,
            parent_channel_id: None,
            conversation_id: None,
            demoted: false,
            importance_locked_by_critical_device_function: false,
            user_visible_task_shown: false,
        };
        c.importance = importance;
        c
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = trim_text(name);
    }
    pub fn set_description(&mut self, d: Option<&str>) {
        self.description = d.map(trim_text);
    }
    /// `setVibrationPattern`: a non-empty pattern enables vibration, `None`/empty disables it.
    pub fn set_vibration_pattern(&mut self, pattern: Option<Vec<i64>>) {
        let pattern = pattern.map(|mut p| {
            p.truncate(CHANNEL_MAX_VIBRATION_LENGTH);
            p
        });
        self.vibration_enabled = pattern.as_ref().is_some_and(|p| !p.is_empty());
        self.vibration_pattern = pattern;
    }
    pub fn enable_vibration(&mut self, on: bool) {
        self.vibration_enabled = on;
        if !on {
            self.vibration_pattern = None;
        }
    }
    pub fn set_sound(&mut self, sound: Option<&str>, usage: i32) {
        self.sound = sound.map(str::to_string);
        self.audio_usage = usage;
    }
    pub fn lock_fields(&mut self, fields: i32) {
        self.user_locked_fields |= fields;
    }
    pub fn unlock_fields(&mut self, fields: i32) {
        self.user_locked_fields &= !fields;
    }
    pub fn has_user_set_importance(&self) -> bool {
        self.user_locked_fields & USER_LOCKED_IMPORTANCE != 0
    }
    pub fn is_conversation(&self) -> bool {
        self.conversation_id.is_some()
    }
    pub fn is_important_conversation(&self) -> bool {
        self.important_conversation
    }
    pub fn is_blockable(&self) -> bool {
        self.blockable_system
    }
    /// `shouldVibrate()`.
    pub fn should_vibrate(&self) -> bool {
        self.vibration_enabled
    }
    /// Logical equality used by `PreferencesHelper` to decide whether anything changed
    /// (`NotificationChannel.equals` compares every persisted field).
    pub fn same_settings(&self, other: &NotificationChannel) -> bool {
        self == other
    }
}

/// `android.app.NotificationChannelGroup`.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationChannelGroup {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub blocked: bool,
    pub user_locked_fields: i32,
    /// Filled by the query APIs that return populated groups; not persisted.
    pub channels: Vec<NotificationChannel>,
}

impl NotificationChannelGroup {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_string(),
            name: trim_text(name),
            description: None,
            blocked: false,
            user_locked_fields: 0,
            channels: Vec::new(),
        }
    }
    pub fn lock_fields(&mut self, f: i32) {
        self.user_locked_fields |= f;
    }
    pub fn unlock_fields(&mut self, f: i32) {
        self.user_locked_fields &= !f;
    }
    /// Equality ignoring the (derived) `channels` list, like the persisted state.
    pub fn same_settings(&self, o: &NotificationChannelGroup) -> bool {
        self.id == o.id
            && self.name == o.name
            && self.description == o.description
            && self.blocked == o.blocked
            && self.user_locked_fields == o.user_locked_fields
    }
}

/// `NotificationChannel.SYSTEM_RESERVED_IDS` (bundle channels of the notification classification
/// feature). Apps cannot post to or delete these.
pub const SYSTEM_RESERVED_IDS: [&str; 4] =
    ["android.app.news", "android.app.social", "android.app.recs", "android.app.promotions"];

pub fn is_system_reserved_channel(id: &str) -> bool {
    SYSTEM_RESERVED_IDS.contains(&id)
}
