//! Do Not Disturb: the zen state, `NotificationManager.Policy`, and the interception decision
//! (`ZenModeFiltering.shouldIntercept`), plus stored `AutomaticZenRule`s.
//!
//! Simplified relative to `ZenModeHelper`: one global config (no per user, no schedules or events, no
//! `ZenPolicy` rule policies), no condition providers. Modes, the consolidated policy, priority
//! channels, repeat callers, alarms/media/system categories are real.

use std::collections::HashMap;

use crate::consts::*;
use crate::host::Host;
use crate::record::Record;
use crate::textfmt::{Line, LineWriter};

/// `NotificationManager.Policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub priority_categories: i32,
    pub priority_call_senders: i32,
    pub priority_message_senders: i32,
    pub suppressed_visual_effects: i32,
    /// `STATE_HAS_PRIORITY_CHANNELS | STATE_PRIORITY_CHANNELS_BLOCKED` bits, or `STATE_UNSET` (-1).
    pub state: i32,
    pub priority_conversation_senders: i32,
}

pub const STATE_HAS_PRIORITY_CHANNELS: i32 = 1 << 0;
pub const STATE_PRIORITY_CHANNELS_BLOCKED: i32 = 1 << 1;
pub const STATE_UNSET: i32 = -1;

impl Default for Policy {
    /// `ZenModeConfig` defaults: alarms, media, calls (starred), messages (starred), repeat callers,
    /// conversations (important); suppressed effects 157.
    fn default() -> Self {
        Policy {
            priority_categories: PRIORITY_CATEGORY_ALARMS
                | PRIORITY_CATEGORY_MEDIA
                | PRIORITY_CATEGORY_CALLS
                | PRIORITY_CATEGORY_MESSAGES
                | PRIORITY_CATEGORY_REPEAT_CALLERS
                | PRIORITY_CATEGORY_CONVERSATIONS,
            priority_call_senders: PRIORITY_SENDERS_STARRED,
            priority_message_senders: PRIORITY_SENDERS_STARRED,
            suppressed_visual_effects: DEFAULT_SUPPRESSED_VISUAL_EFFECTS,
            state: STATE_UNSET,
            priority_conversation_senders: CONVERSATION_SENDERS_IMPORTANT,
        }
    }
}

impl Policy {
    fn has(&self, c: i32) -> bool {
        self.priority_categories & c != 0
    }
    pub fn allow_reminders(&self) -> bool {
        self.has(PRIORITY_CATEGORY_REMINDERS)
    }
    pub fn allow_events(&self) -> bool {
        self.has(PRIORITY_CATEGORY_EVENTS)
    }
    pub fn allow_messages(&self) -> bool {
        self.has(PRIORITY_CATEGORY_MESSAGES)
    }
    pub fn allow_calls(&self) -> bool {
        self.has(PRIORITY_CATEGORY_CALLS)
    }
    pub fn allow_repeat_callers(&self) -> bool {
        self.has(PRIORITY_CATEGORY_REPEAT_CALLERS)
    }
    pub fn allow_alarms(&self) -> bool {
        self.has(PRIORITY_CATEGORY_ALARMS)
    }
    pub fn allow_media(&self) -> bool {
        self.has(PRIORITY_CATEGORY_MEDIA)
    }
    pub fn allow_system(&self) -> bool {
        self.has(PRIORITY_CATEGORY_SYSTEM)
    }
    pub fn allow_conversations(&self) -> bool {
        self.has(PRIORITY_CATEGORY_CONVERSATIONS)
    }
    /// `allowPriorityChannels()`.
    pub fn allow_priority_channels(&self) -> bool {
        if self.state == STATE_UNSET {
            return true;
        }
        self.state & STATE_PRIORITY_CHANNELS_BLOCKED == 0
    }
}

/// `AutomaticZenRule` (stored only; no condition evaluation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomaticZenRule {
    pub name: String,
    pub owner: String,
    pub condition_id: Option<String>,
    pub interruption_filter: i32,
    pub enabled: bool,
    pub creation_time_ms: i64,
    /// `Condition.STATE_*` last reported through `setAutomaticZenRuleState` (0 false, 1 true, 2 unknown).
    pub condition_state: i32,
}

/// Zen state of the device.
#[derive(Debug, Clone)]
pub struct ZenState {
    /// `Settings.Global.ZEN_MODE`.
    pub mode: i32,
    /// The user-configured policy.
    pub policy: Policy,
    pub rules: Vec<(String, AutomaticZenRule)>,
    pub next_rule_seq: u32,
    /// Packages granted notification policy ("Do Not Disturb") access.
    pub policy_access: Vec<String>,
    /// repeat callers: person uri -> last call time
    pub repeat_callers: HashMap<String, i64>,
}

impl Default for ZenState {
    fn default() -> Self {
        ZenState {
            mode: ZEN_MODE_OFF,
            policy: Policy::default(),
            rules: Vec::new(),
            next_rule_seq: 1,
            policy_access: Vec::new(),
            repeat_callers: HashMap::new(),
        }
    }
}

/// `NotificationManager.zenModeToInterruptionFilter`.
pub fn zen_mode_to_interruption_filter(zen: i32) -> i32 {
    match zen {
        ZEN_MODE_OFF => INTERRUPTION_FILTER_ALL,
        ZEN_MODE_IMPORTANT_INTERRUPTIONS => INTERRUPTION_FILTER_PRIORITY,
        ZEN_MODE_ALARMS => INTERRUPTION_FILTER_ALARMS,
        ZEN_MODE_NO_INTERRUPTIONS => INTERRUPTION_FILTER_NONE,
        _ => INTERRUPTION_FILTER_UNKNOWN,
    }
}

/// `NotificationManager.zenModeFromInterruptionFilter(filter, default)`.
pub fn zen_mode_from_interruption_filter(filter: i32, default: i32) -> i32 {
    match filter {
        INTERRUPTION_FILTER_ALL => ZEN_MODE_OFF,
        INTERRUPTION_FILTER_PRIORITY => ZEN_MODE_IMPORTANT_INTERRUPTIONS,
        INTERRUPTION_FILTER_ALARMS => ZEN_MODE_ALARMS,
        INTERRUPTION_FILTER_NONE => ZEN_MODE_NO_INTERRUPTIONS,
        _ => default,
    }
}

// AudioAttributes.SUPPRESSIBLE_USAGES (UNVERIFIED: AudioAttributes.java is not in the checkout)
fn usage_is_media(u: i32) -> bool {
    matches!(u, 0 | 1 | 14) // UNKNOWN, MEDIA, GAME
}
fn usage_is_system(u: i32) -> bool {
    u == 13 // ASSISTANCE_SONIFICATION
}

fn is_alarm(r: &Record) -> bool {
    r.data.is_category(CATEGORY_ALARM) || r.audio_usage() == USAGE_ALARM
}

fn is_call(r: &Record, host: &dyn Host) -> bool {
    host.is_default_phone_app(&r.pkg) || r.data.is_category(CATEGORY_CALL)
}

fn audience_matches(source: i32, affinity: f32) -> bool {
    match source {
        PRIORITY_SENDERS_ANY => true,
        PRIORITY_SENDERS_CONTACTS => affinity >= VALID_CONTACT_AFFINITY,
        PRIORITY_SENDERS_STARRED => affinity >= STARRED_CONTACT_AFFINITY,
        _ => true,
    }
}

impl ZenState {
    /// Consolidated policy: the configured policy with the priority-channel state filled in
    /// (`ZenModeHelper.getConsolidatedNotificationPolicy`).
    pub fn consolidated_policy(&self, has_priority_channels: bool) -> Policy {
        let mut p = self.policy;
        let mut state = 0;
        if has_priority_channels {
            state |= STATE_HAS_PRIORITY_CHANNELS;
        }
        // `PRIORITY_CHANNELS_BLOCKED` is set by Android's config when channels may not bypass; we
        // keep the default "allowed" (no bit) unless the stored policy has it set.
        if self.policy.state != STATE_UNSET {
            state |= self.policy.state & STATE_PRIORITY_CHANNELS_BLOCKED;
        }
        p.state = state;
        p
    }

    /// Record the callers of a call notification for the repeat-caller rule.
    pub fn record_call(&mut self, people: &[String], now_ms: i64) {
        self.repeat_callers.retain(|_, t| now_ms - *t <= REPEAT_CALLERS_THRESHOLD_MS);
        for p in people {
            self.repeat_callers.insert(p.clone(), now_ms);
        }
    }

    fn is_repeat(&self, people: &[String], now_ms: i64) -> bool {
        people.iter().any(|p| self.repeat_callers.get(p).is_some_and(|t| now_ms - *t <= REPEAT_CALLERS_THRESHOLD_MS))
    }

    /// `ZenModeFiltering.shouldIntercept(zen, policy, record)`.
    ///
    /// `policy` must be the consolidated policy. Critical notifications (`criticality < NORMAL`)
    /// are never intercepted.
    pub(crate) fn should_intercept(&self, policy: &Policy, r: &Record, host: &dyn Host, now_ms: i64) -> bool {
        self.should_intercept_mode(self.mode, policy, r, host, now_ms)
    }

    pub(crate) fn should_intercept_mode(&self, zen: i32, policy: &Policy, r: &Record, host: &dyn Host, now_ms: i64) -> bool {
        if zen == ZEN_MODE_OFF {
            return false;
        }
        if r.criticality < 2 {
            return false; // zen mode is ignored for critical notifications
        }
        match zen {
            ZEN_MODE_NO_INTERRUPTIONS => true,
            ZEN_MODE_ALARMS => !is_alarm(r),
            ZEN_MODE_IMPORTANT_INTERRUPTIONS => {
                // user-prioritised packages (priority channels) go through
                if r.package_priority == PRIORITY_MAX && policy.allow_priority_channels() {
                    return false;
                }
                if is_alarm(r) {
                    return !policy.allow_alarms();
                }
                if r.data.is_category(CATEGORY_EVENT) {
                    return !policy.allow_events();
                }
                if r.data.is_category(CATEGORY_REMINDER) {
                    return !policy.allow_reminders();
                }
                if usage_is_media(r.audio_usage()) {
                    return !policy.allow_media();
                }
                if usage_is_system(r.audio_usage()) {
                    return !policy.allow_system();
                }
                if r.is_conversation() && policy.allow_conversations() {
                    if policy.priority_conversation_senders == CONVERSATION_SENDERS_ANYONE {
                        return false;
                    } else if policy.priority_conversation_senders == CONVERSATION_SENDERS_IMPORTANT
                        && r.channel.is_important_conversation()
                    {
                        return false;
                    }
                    // conversations not allowed here: a call or message rule below may still allow it
                }
                if is_call(r, host) {
                    if policy.allow_repeat_callers() && self.is_repeat(&r.data.people, now_ms) {
                        return false;
                    }
                    if !policy.allow_calls() {
                        return true;
                    }
                    return !audience_matches(policy.priority_call_senders, r.contact_affinity);
                }
                if r.data.is_messaging() {
                    if !policy.allow_messages() {
                        return true;
                    }
                    return !audience_matches(policy.priority_message_senders, r.contact_affinity);
                }
                true // !priority
            }
            _ => false,
        }
    }

    // ---- persistence --------------------------------------------------------------------------------

    pub fn write_text(&self, out: &mut String) {
        LineWriter::new("zen")
            .i("mode", self.mode as i64)
            .i("cats", self.policy.priority_categories as i64)
            .i("calls", self.policy.priority_call_senders as i64)
            .i("msgs", self.policy.priority_message_senders as i64)
            .i("convs", self.policy.priority_conversation_senders as i64)
            .i("suppressed", self.policy.suppressed_visual_effects as i64)
            .i("state", self.policy.state as i64)
            .i("nextrule", self.next_rule_seq as i64)
            .finish(out);
        for p in &self.policy_access {
            LineWriter::new("policyaccess").s("pkg", p).finish(out);
        }
        for (id, r) in &self.rules {
            LineWriter::new("zenrule")
                .s("id", id)
                .s("name", &r.name)
                .s("owner", &r.owner)
                .opt("cond", &r.condition_id)
                .i("filter", r.interruption_filter as i64)
                .b("enabled", r.enabled)
                .i("created", r.creation_time_ms)
                .i("state", r.condition_state as i64)
                .finish(out);
        }
    }

    pub fn read_line(&mut self, l: &Line) -> bool {
        match l.tag.as_str() {
            "zen" => {
                self.mode = l.i32("mode", ZEN_MODE_OFF);
                let d = Policy::default();
                self.policy = Policy {
                    priority_categories: l.i32("cats", d.priority_categories),
                    priority_call_senders: l.i32("calls", d.priority_call_senders),
                    priority_message_senders: l.i32("msgs", d.priority_message_senders),
                    priority_conversation_senders: l.i32("convs", d.priority_conversation_senders),
                    suppressed_visual_effects: l.i32("suppressed", d.suppressed_visual_effects),
                    state: l.i32("state", STATE_UNSET),
                };
                self.next_rule_seq = l.i32("nextrule", 1) as u32;
                true
            }
            "policyaccess" => {
                self.policy_access.push(l.s("pkg"));
                true
            }
            "zenrule" => {
                self.rules.push((
                    l.s("id"),
                    AutomaticZenRule {
                        name: l.s("name"),
                        owner: l.s("owner"),
                        condition_id: l.opt("cond"),
                        interruption_filter: l.i32("filter", INTERRUPTION_FILTER_ALL),
                        enabled: l.b("enabled", true),
                        creation_time_ms: l.i("created", 0),
                        condition_state: l.i32("state", 2),
                    },
                ));
                true
            }
            _ => false,
        }
    }
}
