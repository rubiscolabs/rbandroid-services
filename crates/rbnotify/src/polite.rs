//! Polite notifications (cooldown): `NotificationAttentionHelper.PolitenessStrategy`,
//! `StrategyPerApp` and `StrategyAvalanche` with `polite_notifications`, `cross_app_polite_notifications`
//! and `polite_notifications_attn_update` ON (shipped values).
//!
//! Alerting notifications of one channel (or of one app, "apply to all") that follow each other
//! quickly are played quieter (POLITE, 30 % volume) and then muted; after a boot / airplane-mode-off /
//! user-switch "avalanche" all apps share one cooldown for two minutes. Parameters are the
//! `SystemUiSystemPropertiesFlags` defaults: T1 60 s, T2 10 s, volumes 30 % / 0 %, counter reset 10,
//! avalanche timeout 120 s.

use std::collections::HashMap;

use crate::consts::*;
use crate::host::Host;
use crate::record::Record;
use crate::types::StyleKind;

pub(crate) const POLITE_STATE_DEFAULT: u8 = 0;
pub(crate) const POLITE_STATE_POLITE: u8 = 1;
pub(crate) const POLITE_STATE_MUTED: u8 = 2;

const TIMEOUT_POLITE_MS: i64 = 60_000;
const TIMEOUT_MUTED_MS: i64 = 10_000;
const VOLUME_POLITE: f32 = 0.30;
const VOLUME_MUTED: f32 = 0.0;
const COUNTER_RESET: u32 = 10;
const AVALANCHE_TIMEOUT_MS: i64 = 120_000;
const COMMON_KEY: &str = "cross_app_common_key";
const PERM_RECEIVE_EMERGENCY_BROADCAST: &str = "android.permission.RECEIVE_EMERGENCY_BROADCAST";

#[derive(Debug, Default)]
struct Base {
    states: HashMap<String, u8>,
    last_by_pkg: HashMap<String, i64>,
}

/// All politeness state.
#[derive(Debug, Default)]
pub(crate) struct Polite {
    app: Base,
    num_posted: HashMap<String, u32>,
    avalanche: Base,
    last_notification_ts: i64,
    last_trigger_ms: i64,
    /// `NotificationChannel.lastNotificationUpdateTimeMs`, per (user, pkg, channel).
    chan_last: HashMap<(i32, String, String), i64>,
    /// "apply cooldown to all" (per-package keys), mirrored from the setting.
    apply_per_package: bool,
}

fn norm_user(u: i32) -> i32 {
    if u == USER_ALL { USER_SYSTEM } else { u }
}

fn chan_key(r: &Record) -> (i32, String, String) {
    (norm_user(r.user_id), r.pkg.clone(), r.channel.id.clone())
}

impl Polite {
    pub fn new() -> Self {
        Polite { apply_per_package: true, ..Default::default() }
    }

    /// `isPoliteNotificationFeatureEnabled` (user settings `notification_cooldown_*`, defaults 1/1).
    pub fn enabled_for(&mut self, host: &dyn Host, r: &Record) -> bool {
        let enabled = host.setting("notification_cooldown_enabled").map_or(true, |v| v != "0");
        if !enabled {
            return false;
        }
        let all = host.setting("notification_cooldown_all").map_or(true, |v| v != "0");
        self.apply_per_package = all;
        if !all && !r.is_conversation() {
            return false;
        }
        true
    }

    /// The avalanche window is open (`StrategyAvalanche.isAvalancheActive`).
    pub fn avalanche_active(&self, now_wall: i64) -> bool {
        now_wall - self.last_trigger_ms < AVALANCHE_TIMEOUT_MS
    }

    /// `setTriggerTimeMs`: boot completed, airplane mode off, user switched, managed profile available.
    pub fn trigger_avalanche(&mut self, now_wall: i64) {
        self.last_trigger_ms = now_wall;
    }

    fn exempted(host: &dyn Host, r: &Record) -> bool {
        let c = r.data.category.as_deref();
        if c == Some(CATEGORY_ALARM) || c == Some(CATEGORY_CAR_EMERGENCY) || c == Some(CATEGORY_CAR_WARNING) {
            return true;
        }
        host.has_permission(PERM_RECEIVE_EMERGENCY_BROADCAST, r.uid)
    }

    fn exempted_full_volume(host: &dyn Host, r: &Record) -> bool {
        if r.is_conversation() && r.channel.is_important_conversation() {
            return true;
        }
        if matches!(r.data.style, StyleKind::Call) {
            return true;
        }
        let c = r.data.category.as_deref();
        if c == Some(CATEGORY_REMINDER) || c == Some(CATEGORY_EVENT) {
            return true;
        }
        Self::exempted(host, r)
    }

    fn is_conversation_message(r: &Record) -> bool {
        r.data.is_category(CATEGORY_MESSAGE) && !r.channel.demoted && r.data.shortcut_id.is_some()
    }

    fn avalanche_exempted(&self, host: &dyn Host, r: &Record) -> bool {
        if Self::exempted_full_volume(host, r) {
            return true;
        }
        if (r.is_conversation() || Self::is_conversation_message(r)) && r.data.when_ms > self.last_trigger_ms {
            return true;
        }
        if r.data.full_screen_intent.is_some() {
            return true;
        }
        // Notification.isColorized()
        r.data.colorized_requested
            && (r.data.flags & FLAG_CAN_COLORIZE != 0 || r.data.is_fgs_or_uij() || r.data.is_promoted_ongoing())
    }

    fn key_of(&self, r: &Record) -> String {
        let conv = r.channel.conversation_id.clone();
        let mut channel_id = conv.unwrap_or_else(|| r.channel.id.clone());
        if self.apply_per_package && r.channel.user_locked_fields & USER_LOCKED_SOUND == 0 {
            channel_id.clear();
        }
        format!("{}:{}:{}", norm_user(r.user_id), r.pkg, channel_id)
    }

    fn avalanche_key(&self, host: &dyn Host, r: &Record, now: i64) -> String {
        if self.avalanche_active(now) {
            if self.avalanche_exempted(host, r) {
                self.key_of(r)
            } else {
                format!("{}:{}", norm_user(r.user_id), COMMON_KEY)
            }
        } else {
            self.key_of(r)
        }
    }

    fn base_last(&self, base: &Base, r: &Record) -> i64 {
        if r.channel.user_locked_fields & USER_LOCKED_SOUND != 0 || !self.apply_per_package {
            self.chan_last.get(&chan_key(r)).copied().unwrap_or(0)
        } else {
            base.last_by_pkg.get(&r.pkg).copied().unwrap_or(0)
        }
    }

    fn last_time(&self, host: &dyn Host, r: &Record, now: i64) -> i64 {
        if self.avalanche_active(now) {
            if self.avalanche_exempted(host, r) {
                self.base_last(&self.avalanche, r)
            } else {
                self.last_notification_ts
            }
        } else {
            self.base_last(&self.app, r)
        }
    }

    /// `PolitenessStrategy.setLastNotificationUpdateTimeMs` (the Avalanche override).
    pub fn set_last(&mut self, host: &dyn Host, r: &Record, ts: i64) {
        if self.avalanche_exempted(host, r) {
            self.chan_last.insert(chan_key(r), ts);
            self.avalanche.last_by_pkg.insert(r.pkg.clone(), ts);
        }
        self.last_notification_ts = ts;
        self.chan_last.insert(chan_key(r), ts);
        self.app.last_by_pkg.insert(r.pkg.clone(), ts);
    }

    fn next_state(curr: u8, since: i64) -> u8 {
        match curr {
            POLITE_STATE_DEFAULT if since < TIMEOUT_POLITE_MS => POLITE_STATE_POLITE,
            POLITE_STATE_POLITE => {
                if since < TIMEOUT_MUTED_MS {
                    POLITE_STATE_MUTED
                } else if since > TIMEOUT_POLITE_MS {
                    POLITE_STATE_DEFAULT
                } else {
                    POLITE_STATE_POLITE
                }
            }
            POLITE_STATE_MUTED if since > TIMEOUT_MUTED_MS => POLITE_STATE_POLITE,
            s => s,
        }
    }

    /// Current state of the record's channel (`getPolitenessState`).
    pub fn state(&self, host: &dyn Host, r: &Record, now: i64) -> u8 {
        if self.avalanche_active(now) {
            let k = self.avalanche_key(host, r, now);
            self.avalanche.states.get(&k).copied().unwrap_or(POLITE_STATE_DEFAULT)
        } else {
            self.app.states.get(&self.key_of(r)).copied().unwrap_or(POLITE_STATE_DEFAULT)
        }
    }

    /// Volume factor for the sound and the vibration (`getSoundVolume`).
    pub fn volume(&self, host: &dyn Host, r: &Record, now: i64) -> f32 {
        match self.state(host, r, now) {
            POLITE_STATE_POLITE => VOLUME_POLITE,
            POLITE_STATE_MUTED => VOLUME_MUTED,
            _ => 1.0,
        }
    }

    /// `onNotificationPosted`: an alerting notification is about to play.
    pub fn on_posted(&mut self, host: &dyn Host, r: &Record, now: i64) {
        if self.avalanche_active(now) {
            let since = now - self.last_time(host, r, now);
            let key = self.avalanche_key(host, r, now);
            let curr = self.avalanche.states.get(&key).copied().unwrap_or(POLITE_STATE_DEFAULT);
            let next = if !self.avalanche_exempted(host, r) {
                POLITE_STATE_MUTED
            } else if Self::exempted_full_volume(host, r) {
                POLITE_STATE_DEFAULT
            } else {
                Self::next_state(curr, since)
            };
            self.avalanche.states.insert(key, next);
        }
        // StrategyPerApp
        let since = now - self.base_last(&self.app, r);
        let key = self.key_of(r);
        let curr = self.app.states.get(&key).copied().unwrap_or(POLITE_STATE_DEFAULT);
        let mut next = if Self::exempted(host, r) { POLITE_STATE_DEFAULT } else { Self::next_state(curr, since) };
        let n = self.num_posted.get(&key).copied().unwrap_or(0) + 1;
        self.num_posted.insert(key.clone(), n);
        if curr == POLITE_STATE_MUTED && n >= COUNTER_RESET {
            next = POLITE_STATE_DEFAULT;
            self.num_posted.insert(key.clone(), 0);
        }
        self.app.states.insert(key, next);
    }

    /// `onUserInteraction`: the user touched a notification: its channel is loud again.
    pub fn on_user_interaction(&mut self, host: &dyn Host, r: &Record, now: i64) {
        // Avalanche: reset its own key, then the app strategy's
        let k = self.avalanche_key(host, r, now);
        self.avalanche.states.insert(k, POLITE_STATE_DEFAULT);
        self.set_last(host, r, 0);
        let k = self.key_of(r);
        self.app.states.insert(k.clone(), POLITE_STATE_DEFAULT);
        self.num_posted.insert(k, 0);
    }
}
