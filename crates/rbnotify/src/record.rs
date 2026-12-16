//! `NotificationRecord` + `StatusBarNotification` rolled into one internal struct.

use std::sync::Arc;

use crate::channel::NotificationChannel;
use crate::consts::*;
use crate::host::Alert;
use crate::types::{LightData, NotificationData, ShellNotification};

/// `config_defaultNotificationColor` / `_LedOn` / `_LedOff`.
pub(crate) const DEFAULT_LIGHT: LightData = LightData { argb: 0xFFFF_FFFFu32 as i32, on_ms: 500, off_ms: 2000 };

/// A posted (or about-to-be-posted) notification.
#[derive(Debug, Clone)]
pub(crate) struct Record {
    // --- StatusBarNotification
    pub key: String,
    pub pkg: String,
    pub op_pkg: String,
    pub uid: i32,
    pub initial_pid: i32,
    pub user_id: i32,
    pub id: i32,
    pub tag: Option<String>,
    pub post_time_ms: i64,
    pub override_group_key: Option<String>,
    pub data: NotificationData,
    // --- NotificationRecord
    pub target_sdk: i32,
    pub channel: NotificationChannel,
    pub pre_channels: bool,
    pub ranking_time_ms: i64,
    pub importance: i32,
    pub system_importance: i32,
    pub intercepted: bool,
    pub suppressed_visual_effects: i32,
    pub package_priority: i32,
    pub criticality: i32,
    pub contact_affinity: f32,
    pub is_update: bool,
    pub interruptive: bool,
    pub text_changed: bool,
    pub hidden: bool,
    pub seen: bool,
    pub last_audibly_alerted_ms: i64,
    pub post_silently: bool,
    pub global_sort_key: String,
    pub authoritative_rank: usize,
    /// `NotificationRecord.isCanceled` (removed; no longer valid).
    pub is_canceled: bool,
    /// `isCanceledAfterLifetimeExtension`.
    pub canceled_after_lifetime_extension: bool,
    /// Flags as first posted (`mOriginalFlags`).
    pub original_flags: i32,
    /// Wall time at which `timeout_after_ms` expires (`TimeToLiveHelper`).
    pub timeout_at_ms: Option<i64>,
}

impl Record {
    pub fn new(
        pkg: &str,
        op_pkg: &str,
        uid: i32,
        initial_pid: i32,
        user_id: i32,
        id: i32,
        tag: Option<&str>,
        data: NotificationData,
        target_sdk: i32,
        channel: NotificationChannel,
        post_time_ms: i64,
    ) -> Self {
        let key = format!("{}|{}|{}|{}|{}", user_id, pkg, id, tag.unwrap_or("null"), uid);
        let pre_channels = channel.id == DEFAULT_CHANNEL_ID && target_sdk < TARGET_SDK_O;
        let flags = data.flags;
        let mut r = Record {
            key,
            pkg: pkg.to_string(),
            op_pkg: op_pkg.to_string(),
            uid,
            initial_pid,
            user_id,
            id,
            tag: tag.map(str::to_string),
            post_time_ms,
            override_group_key: None,
            data,
            target_sdk,
            channel,
            pre_channels,
            ranking_time_ms: 0,
            importance: IMPORTANCE_UNSPECIFIED,
            system_importance: IMPORTANCE_UNSPECIFIED,
            intercepted: false,
            suppressed_visual_effects: 0,
            package_priority: PRIORITY_DEFAULT,
            criticality: 2,
            contact_affinity: 0.0,
            is_update: false,
            interruptive: false,
            text_changed: false,
            hidden: false,
            seen: false,
            last_audibly_alerted_ms: -1,
            post_silently: false,
            global_sort_key: String::new(),
            authoritative_rank: 0,
            is_canceled: false,
            canceled_after_lifetime_extension: false,
            original_flags: flags,
            timeout_at_ms: None,
        };
        r.ranking_time_ms = r.calculate_ranking_time_ms(0);
        r.importance = r.calculate_initial_importance();
        r
    }

    /// Build the key an autogroup summary gets: the override key is appended
    /// (`StatusBarNotification.key()` with `overrideGroupKey != null && isGroupSummary()`).
    pub fn autogroup_summary_key(user_id: i32, pkg: &str, id: i32, tag: &str, uid: i32, group: &str) -> String {
        format!("{user_id}|{pkg}|{id}|{tag}|{uid}|{group}")
    }

    /// `StatusBarNotification.getGroupKey()`.
    pub fn group_key(&self) -> String {
        // notification_force_grouping: the override is already the full group key
        if let Some(o) = &self.override_group_key {
            return o.clone();
        }
        match (&self.data.group, &self.data.sort_key) {
            (None, None) => self.key.clone(),
            (g, _) => format!(
                "{}|{}|{}",
                self.user_id,
                self.pkg,
                match g {
                    Some(g) => format!("g:{g}"),
                    None => format!("c:{}", self.data.channel_id.clone().unwrap_or_default()),
                }
            ),
        }
    }

    /// `StatusBarNotification.getGroup()`: the override, else the app's group.
    pub fn sbn_group(&self) -> Option<String> {
        self.override_group_key.clone().or_else(|| self.data.group.clone())
    }

    /// `StatusBarNotification.isAppGroup()`.
    pub fn is_app_group(&self) -> bool {
        self.data.group.is_some() || self.data.sort_key.is_some()
    }

    /// `StatusBarNotification.isGroup()`.
    pub fn is_group(&self) -> bool {
        self.override_group_key.is_some() || self.is_app_group()
    }

    pub fn is_group_summary(&self) -> bool {
        self.data.is_group_summary() || (self.override_group_key.is_some() && self.data.flags & FLAG_GROUP_SUMMARY != 0)
    }

    pub fn is_autogroup_summary(&self) -> bool {
        self.data.flags & FLAG_AUTOGROUP_SUMMARY != 0
    }

    pub fn is_clearable(&self) -> bool {
        self.data.flags & (FLAG_ONGOING_EVENT | FLAG_NO_CLEAR) == 0
    }

    /// Visible to listeners only when it has a small icon (`postNotification`: "Not posting
    /// notification without small icon").
    pub fn visible_to_listeners(&self) -> bool {
        self.data.small_icon.is_some()
    }

    pub fn is_conversation(&self) -> bool {
        // NotificationRecord.isConversation: messaging style with a valid shortcut/conversation channel
        // or an app-allowed conversation. Reduced: MessagingStyle + shortcut id present, or a
        // conversation channel.
        self.channel.is_conversation()
            || (matches!(self.data.style, crate::types::StyleKind::Messaging) && self.data.shortcut_id.is_some())
    }

    /// `NotificationRecord.canBubble` reduced: the channel explicitly allows bubbles and the app sent
    /// bubble metadata.
    pub fn can_bubble(&self) -> bool {
        self.channel.allow_bubbles == 1 && self.data.bubble.is_some()
    }

    pub fn can_show_badge(&self) -> bool {
        self.channel.show_badge
    }

    /// Channel/notification sound after the pre-channel rules (`NotificationRecord.calculateSound`).
    pub fn sound(&self) -> Option<String> {
        let mut sound = self.channel.sound.clone();
        if self.pre_channels && self.channel.user_locked_fields & USER_LOCKED_SOUND == 0 {
            if self.data.defaults & DEFAULT_SOUND != 0 {
                sound = Some(DEFAULT_NOTIFICATION_URI.to_string());
            } else {
                sound = self.data.sound.clone();
            }
        }
        sound.filter(|s| !s.is_empty())
    }

    /// `Some(None)`: default vibration effect; `Some(Some(p))`: waveform; `None`: no vibration.
    pub fn vibration(&self) -> Option<Option<Vec<i64>>> {
        if self.pre_channels && self.channel.user_locked_fields & USER_LOCKED_VIBRATION == 0 {
            if self.data.defaults & DEFAULT_VIBRATE != 0 {
                return Some(None);
            }
            return self.data.vibrate.clone().filter(|v| !v.is_empty()).map(Some);
        }
        if !self.channel.should_vibrate() {
            return None;
        }
        Some(self.channel.vibration_pattern.clone().filter(|p| !p.is_empty()))
    }

    /// `NotificationRecord.calculateLights`.
    pub fn light(&self) -> Option<LightData> {
        let channel_color = if self.channel.light_color != 0 { self.channel.light_color } else { DEFAULT_LIGHT.argb };
        let mut light = if self.channel.lights {
            Some(LightData { argb: channel_color, on_ms: DEFAULT_LIGHT.on_ms, off_ms: DEFAULT_LIGHT.off_ms })
        } else {
            None
        };
        if self.pre_channels && self.channel.user_locked_fields & USER_LOCKED_LIGHTS == 0 {
            if self.data.flags & FLAG_SHOW_LIGHTS != 0 {
                light = Some(self.data.lights.unwrap_or_default());
                if self.data.defaults & DEFAULT_LIGHTS != 0 {
                    light = Some(DEFAULT_LIGHT);
                }
            } else {
                light = None;
            }
        }
        light
    }

    /// `AudioAttributes` usage after the pre-channel rules (`calculateAttributes`).
    pub fn audio_usage(&self) -> i32 {
        let mut usage = self.channel.audio_usage;
        if self.pre_channels && self.channel.user_locked_fields & USER_LOCKED_SOUND == 0 && self.data.audio_usage != 0 {
            usage = self.data.audio_usage;
        }
        usage
    }

    /// `NotificationRecord.calculateInitialImportance`. Mutates `data.priority` like Android does
    /// (HIGH_PRIORITY flag migration + clamping).
    pub fn calculate_initial_importance(&mut self) -> i32 {
        let mut importance = self.channel.importance;
        if self.data.flags & FLAG_HIGH_PRIORITY != 0 {
            self.data.priority = PRIORITY_MAX;
        }
        self.data.priority = self.data.priority.clamp(PRIORITY_MIN, PRIORITY_MAX);
        let mut requested = match self.data.priority {
            PRIORITY_MIN => IMPORTANCE_MIN,
            PRIORITY_LOW => IMPORTANCE_LOW,
            PRIORITY_DEFAULT => IMPORTANCE_DEFAULT,
            _ => IMPORTANCE_HIGH,
        };
        let noisy = self.sound().is_some() || self.vibration().is_some();
        if self.pre_channels && (importance == IMPORTANCE_UNSPECIFIED || !self.channel.has_user_set_importance()) {
            if !noisy && requested > IMPORTANCE_LOW {
                requested = IMPORTANCE_LOW;
            }
            if noisy && requested < IMPORTANCE_DEFAULT {
                requested = IMPORTANCE_DEFAULT;
            }
            if self.data.full_screen_intent.is_some() {
                requested = IMPORTANCE_HIGH;
            }
            importance = requested;
        }
        importance
    }

    /// `NotificationRecord.calculateImportance`: initial importance, then the system override.
    pub fn recalculate_importance(&mut self) {
        let mut imp = self.calculate_initial_importance();
        if self.system_importance != IMPORTANCE_UNSPECIFIED {
            imp = self.system_importance;
        }
        self.importance = imp;
    }

    /// `NotificationRecord.setSystemImportance`.
    pub fn set_system_importance(&mut self, importance: i32) {
        self.system_importance = importance;
        self.recalculate_importance();
    }

    /// `NotificationRecord.updateNotificationChannel`.
    pub fn update_channel(&mut self, channel: NotificationChannel) {
        self.channel = channel;
        self.recalculate_importance();
    }

    /// `calculateRankingTimeMs`: app provided `when` (unless in the future), else the previous ranking
    /// time, else the post time.
    pub fn calculate_ranking_time_ms(&self, previous_ranking_time_ms: i64) -> i64 {
        if self.data.has_app_provided_when && self.data.when_ms <= self.post_time_ms {
            return self.data.when_ms;
        }
        if previous_ranking_time_ms > 0 {
            return previous_ranking_time_ms;
        }
        self.post_time_ms
    }

    /// `copyRankingInformation(previous)`.
    pub fn copy_ranking_information(&mut self, prev: &Record) {
        self.contact_affinity = prev.contact_affinity;
        self.package_priority = prev.package_priority;
        self.intercepted = prev.intercepted;
        self.hidden = prev.hidden;
        self.ranking_time_ms = self.calculate_ranking_time_ms(prev.ranking_time_ms);
        if prev.override_group_key.is_some() {
            self.override_group_key = prev.override_group_key.clone();
        }
    }

    /// `NotificationRecord.resetRankingTime`: a visually interruptive update moves to the top.
    pub fn reset_ranking_time(&mut self, now_ms: i64) {
        self.ranking_time_ms = now_ms;
    }

    /// Alert description for the shell (`NotificationAttentionHelper.buzzBeepBlink`).
    pub fn alert(&self, in_call: bool) -> Alert {
        Alert {
            key: self.key.clone(),
            package: self.pkg.clone(),
            user_id: self.user_id,
            sound: self.sound(),
            audio_usage: self.audio_usage(),
            vibrate: self.vibration(),
            volume: 1.0,
            insistent: self.data.flags & FLAG_INSISTENT != 0,
            light: self.light(),
            in_call,
        }
    }

    /// The view handed to the shell/listeners.
    pub fn to_shell(&self) -> Arc<ShellNotification> {
        Arc::new(ShellNotification {
            key: self.key.clone(),
            package: self.pkg.clone(),
            op_package: self.op_pkg.clone(),
            uid: self.uid,
            initial_pid: self.initial_pid,
            user_id: self.user_id,
            id: self.id,
            tag: self.tag.clone(),
            post_time_ms: self.post_time_ms,
            channel_id: self.channel.id.clone(),
            channel_name: self.channel.name.clone(),
            importance: self.importance,
            channel_importance: self.channel.importance,
            channel_group: self.channel.group.clone(),
            group_key: self.group_key(),
            override_group_key: self.override_group_key.clone(),
            is_group_summary: self.is_group_summary(),
            is_autogroup_summary: self.is_autogroup_summary(),
            sort_key: self.data.sort_key.clone(),
            when_ms: self.data.when_ms,
            flags: self.data.flags,
            clearable: self.is_clearable(),
            ongoing: self.data.flags & FLAG_ONGOING_EVENT != 0,
            is_foreground_service: self.data.is_foreground_service(),
            foreground_service_type: self.data.foreground_service_type,
            color: self.data.color,
            category: self.data.category.clone(),
            visibility: self.data.visibility,
            people: self.data.people.clone(),
            data: self.data.clone(),
        })
    }
}
