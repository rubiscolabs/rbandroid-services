//! Conversions between the core's plain types (`rbnotify`) and the wire parcelables (`rbabi-notif`).

use rbabi_intent::Uri;
use rbabi_notif::channel as wc;
use rbabi_notif::media::AudioAttributes;
use rbabi_notif::ranking as wr;
use rbabi_notif::text::CharSeq;
use rbabi_notif::zen as wz;
use rbnotify as core;

fn uri_opt(s: &Option<String>) -> Option<Uri> {
    s.as_deref().map(Uri::parse)
}

pub fn channel_to_core(c: &wc::NotificationChannel) -> core::NotificationChannel {
    core::NotificationChannel {
        id: c.id.clone().unwrap_or_default(),
        name: c.name.clone().unwrap_or_default(),
        description: c.description.clone(),
        importance: c.importance,
        bypass_dnd: c.bypass_dnd,
        lockscreen_visibility: c.lockscreen_visibility,
        sound: c.sound.as_ref().map(|u| u.to_string()),
        audio_usage: c.audio_attributes.as_ref().map(|a| a.usage).unwrap_or(0),
        lights: c.lights,
        light_color: c.light_color,
        vibration_enabled: c.vibration_enabled,
        vibration_pattern: c.vibration_pattern.clone(),
        show_badge: c.show_badge,
        group: c.group.clone(),
        deleted: c.deleted,
        deleted_time_ms: c.deleted_time,
        blockable_system: c.blockable_system,
        allow_bubbles: c.allow_bubbles,
        user_locked_fields: c.user_locked_fields,
        original_importance: c.original_importance,
        important_conversation: c.important_conversation,
        parent_channel_id: c.parent_id.clone(),
        conversation_id: c.conversation_id.clone(),
        demoted: c.demoted,
        importance_locked_by_critical_device_function: c.importance_locked_default_app,
        user_visible_task_shown: c.user_visible_task_shown,
    }
}

pub fn channel_to_wire(c: &core::NotificationChannel) -> wc::NotificationChannel {
    wc::NotificationChannel {
        id: Some(c.id.clone()),
        name: Some(c.name.clone()),
        description: c.description.clone(),
        importance: c.importance,
        bypass_dnd: c.bypass_dnd,
        lockscreen_visibility: c.lockscreen_visibility,
        sound: uri_opt(&c.sound),
        lights: c.lights,
        user_locked_fields: c.user_locked_fields,
        user_visible_task_shown: c.user_visible_task_shown,
        vibration_enabled: c.vibration_enabled,
        show_badge: c.show_badge,
        deleted: c.deleted,
        group: c.group.clone(),
        audio_attributes: c.sound.as_ref().map(|_| AudioAttributes::simple(c.audio_usage, 4)),
        light_color: c.light_color,
        blockable_system: c.blockable_system,
        allow_bubbles: c.allow_bubbles,
        original_importance: c.original_importance,
        parent_id: c.parent_channel_id.clone(),
        conversation_id: c.conversation_id.clone(),
        demoted: c.demoted,
        important_conversation: c.important_conversation,
        deleted_time: c.deleted_time_ms,
        importance_locked_default_app: c.importance_locked_by_critical_device_function,
        vibration_pattern: c.vibration_pattern.clone(),
        vibration_effect: None,
    }
}

pub fn group_to_core(g: &wc::NotificationChannelGroup) -> core::NotificationChannelGroup {
    core::NotificationChannelGroup {
        id: g.id.clone().unwrap_or_default(),
        name: g.name.clone().unwrap_or_default(),
        description: g.description.clone(),
        blocked: g.blocked,
        user_locked_fields: g.user_locked_fields,
        channels: g.channels.iter().flatten().map(channel_to_core).collect(),
    }
}

pub fn group_to_wire(g: &core::NotificationChannelGroup) -> wc::NotificationChannelGroup {
    wc::NotificationChannelGroup {
        id: Some(g.id.clone()),
        name: Some(g.name.clone()),
        description: g.description.clone(),
        channels: Some(g.channels.iter().map(channel_to_wire).collect()),
        blocked: g.blocked,
        user_locked_fields: g.user_locked_fields,
    }
}

pub fn policy_to_core(p: &wz::Policy) -> core::Policy {
    core::Policy {
        priority_categories: p.priority_categories,
        priority_call_senders: p.priority_call_senders,
        priority_message_senders: p.priority_message_senders,
        suppressed_visual_effects: p.suppressed_visual_effects,
        state: p.state,
        priority_conversation_senders: p.priority_conversation_senders,
    }
}
pub fn policy_to_wire(p: &core::Policy) -> wz::Policy {
    wz::Policy {
        priority_categories: p.priority_categories,
        priority_call_senders: p.priority_call_senders,
        priority_message_senders: p.priority_message_senders,
        suppressed_visual_effects: p.suppressed_visual_effects,
        state: p.state,
        priority_conversation_senders: p.priority_conversation_senders,
    }
}

pub fn zen_rule_to_core(r: &wz::AutomaticZenRule) -> core::AutomaticZenRule {
    core::AutomaticZenRule {
        name: r.name.clone().unwrap_or_default(),
        owner: r.owner.as_ref().map(|c| c.package_name().to_string()).unwrap_or_default(),
        condition_id: r.condition_id.as_ref().map(|u| u.to_string()),
        interruption_filter: r.interruption_filter,
        enabled: r.enabled,
        creation_time_ms: r.creation_time,
        condition_state: 2,
    }
}
pub fn zen_rule_to_wire(r: &core::AutomaticZenRule) -> wz::AutomaticZenRule {
    wz::AutomaticZenRule {
        enabled: r.enabled,
        name: Some(r.name.clone()),
        interruption_filter: r.interruption_filter,
        condition_id: r.condition_id.as_deref().map(Uri::parse),
        owner: None,
        configuration_activity: None,
        creation_time: r.creation_time_ms,
        zen_policy: None,
        pkg: Some(r.owner.clone()),
        device_effects: None,
        allow_manual_invocation: false,
        icon_res_id: 0,
        trigger_description: None,
        rule_type: 0,
    }
}

pub fn ranking_to_wire(r: &core::Ranking, rank_score: f32) -> wr::Ranking {
    wr::Ranking {
        key: Some(r.key.clone()),
        rank: r.rank,
        is_ambient: r.is_ambient(),
        matches_interruption_filter: r.matches_interruption_filter,
        visibility_override: r.visibility_override,
        suppressed_visual_effects: r.suppressed_visual_effects,
        importance: r.importance,
        importance_explanation: r.importance_explanation.as_deref().map(CharSeq::plain),
        ranking_score: rank_score,
        override_group_key: r.override_group_key.clone(),
        channel: Some(channel_to_wire(&r.channel)),
        override_people: Some(r.override_people.clone()),
        snooze_criteria: Some(vec![]),
        show_badge: r.can_show_badge,
        user_sentiment: r.user_sentiment,
        hidden: r.is_suspended,
        last_audibly_alerted_ms: r.last_audibly_alerted_ms,
        noisy: r.is_noisy,
        smart_actions: Some(vec![]),
        smart_replies: Some(vec![]),
        can_bubble: r.can_bubble,
        is_text_changed: r.is_text_changed,
        is_conversation: r.is_conversation,
        shortcut_info: None,
        ranking_adjustment: 0,
        is_bubble: r.is_bubble,
        proposed_importance: r.proposed_importance,
        sensitive_content: r.has_sensitive_content,
        summarization: r.summarization.clone(),
    }
}

/// `RankingMap` of a core update (`rankingScore` is 0 like an unadjusted notification).
pub fn ranking_update_to_wire(u: &core::RankingUpdate) -> wr::RankingUpdate {
    wr::RankingUpdate { rankings: u.rankings.iter().map(|r| ranking_to_wire(r, 0.0)).collect() }
}
