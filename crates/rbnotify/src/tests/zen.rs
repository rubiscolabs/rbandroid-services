//! Do Not Disturb: interruption filter, policy, interception decisions, automatic rules.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::zen::*;
use crate::*;

fn intercepted(s: &NotificationService, id: i32) -> bool {
    !s.ranking_for(LISTENER).unwrap().get(&key_of(id)).unwrap().matches_interruption_filter
}

fn with_category(cat: &str) -> NotificationData {
    let mut n = notif("high", "x");
    n.category = Some(cat.into());
    n
}

fn set_mode(s: &mut NotificationService, h: &mut FakeHost, mode: i32) {
    s.set_zen_mode(h, SYSTEM, mode, "test", true).unwrap();
}

fn grant_policy_access(s: &mut NotificationService, h: &mut FakeHost) {
    s.set_notification_policy_access_granted(h, SHELL, "com.a", true).unwrap();
}

#[test]
fn off_intercepts_nothing() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, with_category(CATEGORY_EVENT));
    assert!(!intercepted(&s, 1));
    assert_eq!(s.get_current_interruption_filter(), INTERRUPTION_FILTER_ALL);
}

#[test]
fn total_silence_intercepts_everything_even_alarms() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, with_category(CATEGORY_ALARM));
    post(&mut s, &mut h, 2, with_category(CATEGORY_CALL));
    set_mode(&mut s, &mut h, ZEN_MODE_NO_INTERRUPTIONS);
    assert!(intercepted(&s, 1) && intercepted(&s, 2));
    assert_eq!(s.get_current_interruption_filter(), INTERRUPTION_FILTER_NONE);
}

#[test]
fn alarms_only_lets_alarms_through() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, with_category(CATEGORY_ALARM));
    post(&mut s, &mut h, 2, notif("high", "plain"));
    let mut usage_alarm = notif("high", "by usage");
    usage_alarm.audio_usage = USAGE_ALARM;
    // pre-channel only: a channel based app uses its channel's attributes
    post(&mut s, &mut h, 3, usage_alarm);
    set_mode(&mut s, &mut h, ZEN_MODE_ALARMS);
    assert!(!intercepted(&s, 1));
    assert!(intercepted(&s, 2));
    assert!(intercepted(&s, 3), "channel based app: usage comes from the channel (notification), not the notification");
    assert_eq!(s.get_current_interruption_filter(), INTERRUPTION_FILTER_ALARMS);
}

#[test]
fn priority_mode_follows_the_policy_categories() {
    let (mut s, mut h) = setup();
    let cats = [
        (1, CATEGORY_ALARM, PRIORITY_CATEGORY_ALARMS),
        (2, CATEGORY_EVENT, PRIORITY_CATEGORY_EVENTS),
        (3, CATEGORY_REMINDER, PRIORITY_CATEGORY_REMINDERS),
    ];
    for (id, c, _) in cats {
        post(&mut s, &mut h, id, with_category(c));
    }
    post(&mut s, &mut h, 4, notif("high", "uncategorised"));
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    // default policy: alarms allowed, events/reminders not, anything else intercepted
    assert!(!intercepted(&s, 1));
    assert!(intercepted(&s, 2));
    assert!(intercepted(&s, 3));
    assert!(intercepted(&s, 4));
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.priority_categories |= PRIORITY_CATEGORY_EVENTS | PRIORITY_CATEGORY_REMINDERS;
    p.priority_categories &= !PRIORITY_CATEGORY_ALARMS;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 1), "alarms no longer allowed");
    assert!(!intercepted(&s, 2));
    assert!(!intercepted(&s, 3));
    assert!(intercepted(&s, 4));
}

#[test]
fn priority_mode_calls_and_messages_use_contact_affinity() {
    let (mut s, mut h) = setup();
    h.affinity = 0.5; // a regular (non starred) contact
    let mut call = with_category(CATEGORY_CALL);
    call.people = vec!["tel:123".into()];
    post(&mut s, &mut h, 1, call);
    let mut msg = with_category(CATEGORY_MESSAGE);
    msg.people = vec!["mailto:a@b".into()];
    post(&mut s, &mut h, 2, msg);
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    // default: calls and messages from starred contacts only
    assert!(intercepted(&s, 1));
    assert!(intercepted(&s, 2));
    h.affinity = 1.0;
    s.handle_ranking_sort(&mut h);
    assert!(!intercepted(&s, 1));
    assert!(!intercepted(&s, 2));
    // "any contact" for messages, nothing for calls
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.priority_categories &= !PRIORITY_CATEGORY_CALLS;
    p.priority_message_senders = PRIORITY_SENDERS_ANY;
    h.affinity = 0.0;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 1), "calls not allowed");
    assert!(!intercepted(&s, 2), "messages from anyone allowed");
    // messaging style counts as a message too
    let mut styled = notif("high", "chat");
    styled.style = StyleKind::Messaging;
    post(&mut s, &mut h, 3, styled);
    assert!(!intercepted(&s, 3));
    p.priority_categories &= !PRIORITY_CATEGORY_MESSAGES;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 3));
}

#[test]
fn repeat_callers_get_through() {
    let (mut s, mut h) = setup();
    let mut call = with_category(CATEGORY_CALL);
    call.people = vec!["tel:555".into()];
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.priority_categories &= !PRIORITY_CATEGORY_CALLS;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    post(&mut s, &mut h, 1, call.clone());
    assert!(intercepted(&s, 1), "the first call is intercepted");
    // the call ends: the caller is remembered
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    h.advance(5 * 60 * 1000);
    post(&mut s, &mut h, 2, call.clone());
    assert!(!intercepted(&s, 2), "second call from the same person within 15 minutes rings");
    assert!(s.matches_call_filter(&h, &["tel:555".to_string()], h.wall));
    assert!(!s.matches_call_filter(&h, &["tel:999".to_string()], h.wall));
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 2, 0).unwrap();
    h.advance(10 * 60 * 1000);
    post(&mut s, &mut h, 3, call.clone());
    assert!(!intercepted(&s, 3), "the call at +5 min refreshed the 15 minute window");
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 3, 0).unwrap();
    h.advance(16 * 60 * 1000);
    post(&mut s, &mut h, 4, call);
    assert!(intercepted(&s, 4), "the window expired");
}

#[test]
fn priority_channels_bypass_priority_mode_unless_blocked_by_policy() {
    let (mut s, mut h) = setup();
    let mut c = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "high").unwrap().unwrap();
    c.bypass_dnd = true;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    post(&mut s, &mut h, 1, notif("high", "priority channel"));
    post(&mut s, &mut h, 2, notif("default", "normal"));
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    assert!(!intercepted(&s, 1));
    assert!(intercepted(&s, 2));
    // total silence still intercepts it
    set_mode(&mut s, &mut h, ZEN_MODE_NO_INTERRUPTIONS);
    assert!(intercepted(&s, 1));
    // policy forbids priority channels
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.state = STATE_PRIORITY_CHANNELS_BLOCKED;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 1));
}

#[test]
fn media_and_system_sounds_follow_their_categories() {
    let (mut s, mut h) = setup();
    let mut c = NotificationChannel::new("media", "Media", IMPORTANCE_DEFAULT);
    c.set_sound(Some("content://x"), USAGE_MEDIA);
    let mut sys = NotificationChannel::new("sys", "System", IMPORTANCE_DEFAULT);
    sys.set_sound(Some("content://y"), 13);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c, sys]).unwrap();
    post(&mut s, &mut h, 1, notif("media", "m"));
    post(&mut s, &mut h, 2, notif("sys", "s"));
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    assert!(!intercepted(&s, 1), "media allowed by default");
    assert!(intercepted(&s, 2), "system sounds not allowed by default");
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.priority_categories = (p.priority_categories | PRIORITY_CATEGORY_SYSTEM) & !PRIORITY_CATEGORY_MEDIA;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 1));
    assert!(!intercepted(&s, 2));
}

#[test]
fn conversations_by_sender_setting() {
    let (mut s, mut h) = setup();
    let parent = NotificationChannel::new("msgs", "Messages", IMPORTANCE_HIGH);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![parent.clone()]).unwrap();
    s.create_conversation_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, parent, "bob").unwrap();
    let mut n = notif("msgs", "hi");
    n.shortcut_id = Some("bob".into());
    n.style = StyleKind::Messaging;
    post(&mut s, &mut h, 1, n);
    let conv_id = s
        .get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "msgs", false, Some("bob"))
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(s.get_notification(&key_of(1)).unwrap().channel_id, conv_id);
    set_mode(&mut s, &mut h, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    grant_policy_access(&mut s, &mut h);
    let mut p = s.get_notification_policy();
    p.priority_categories &= !PRIORITY_CATEGORY_MESSAGES;
    p.priority_conversation_senders = CONVERSATION_SENDERS_ANYONE;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(!intercepted(&s, 1), "any conversation allowed");
    p.priority_conversation_senders = CONVERSATION_SENDERS_IMPORTANT;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    assert!(intercepted(&s, 1), "only important conversations");
    let mut conv = s
        .get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "msgs", false, Some("bob"))
        .unwrap()
        .unwrap();
    conv.important_conversation = true;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, conv).unwrap();
    assert!(!intercepted(&s, 1));
}

#[test]
fn intercepted_notifications_carry_the_suppressed_visual_effects() {
    let (mut s, mut h) = setup();
    set_mode(&mut s, &mut h, ZEN_MODE_NO_INTERRUPTIONS);
    post(&mut s, &mut h, 1, notif("high", "x"));
    let r = s.ranking_for(LISTENER).unwrap();
    assert_eq!(r.get(&key_of(1)).unwrap().suppressed_visual_effects, DEFAULT_SUPPRESSED_VISUAL_EFFECTS);
    assert_eq!(DEFAULT_SUPPRESSED_VISUAL_EFFECTS, 157);
    set_mode(&mut s, &mut h, ZEN_MODE_OFF);
    assert_eq!(s.ranking_for(LISTENER).unwrap().get(&key_of(1)).unwrap().suppressed_visual_effects, 0);
}

#[test]
fn mode_change_notifies_listeners_broadcasts_and_updates_the_ranking_once() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "x"));
    h.take();
    set_mode(&mut s, &mut h, ZEN_MODE_NO_INTERRUPTIONS);
    let evs = h.listener_events(LISTENER);
    assert!(evs.contains(&ListenerEvent::InterruptionFilterChanged { filter: INTERRUPTION_FILTER_NONE }));
    assert_eq!(evs.iter().filter(|e| matches!(e, ListenerEvent::RankingUpdate { .. })).count(), 1);
    assert!(h.effects.contains(&Effect::Broadcast(Broadcast::InterruptionFilterChanged { filter: INTERRUPTION_FILTER_NONE })));
    // setting the same mode again does nothing
    h.take();
    set_mode(&mut s, &mut h, ZEN_MODE_NO_INTERRUPTIONS);
    assert!(h.effects.is_empty());
    assert_eq!(s.get_zen_mode(), ZEN_MODE_NO_INTERRUPTIONS);
}

#[test]
fn interruption_filter_requires_policy_access() {
    let (mut s, mut h) = setup();
    let e = s.set_interruption_filter(&mut h, APP_A, "com.a", INTERRUPTION_FILTER_NONE, true).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Notification policy access denied");
    // another app's package name is not an escape hatch
    let e = s.set_interruption_filter(&mut h, APP_B, "com.a", INTERRUPTION_FILTER_NONE, true).unwrap_err();
    assert_eq!(e.message, "Package com.a is not owned by uid 10002");
    assert!(!s.is_notification_policy_access_granted(&h, "com.a"));
    grant_policy_access(&mut s, &mut h);
    assert!(s.is_notification_policy_access_granted(&h, "com.a"));
    s.set_interruption_filter(&mut h, APP_A, "com.a", INTERRUPTION_FILTER_PRIORITY, true).unwrap();
    assert_eq!(s.get_zen_mode(), ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    let e = s.set_interruption_filter(&mut h, APP_A, "com.a", 77, true).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "Invalid filter: 77");
    let e = s.set_interruption_filter(&mut h, APP_A, "com.a", INTERRUPTION_FILTER_UNKNOWN, true).unwrap_err();
    assert_eq!(e.message, "Invalid filter: 0");
    // revoking access
    s.set_notification_policy_access_granted(&mut h, SHELL, "com.a", false).unwrap();
    assert!(s.set_interruption_filter(&mut h, APP_A, "com.a", INTERRUPTION_FILTER_ALL, true).is_err());
    // only system/shell may grant
    assert!(s.set_notification_policy_access_granted(&mut h, APP_A, "com.a", true).is_err());
}

#[test]
fn filter_mode_mapping_roundtrip() {
    for (filter, mode) in [
        (INTERRUPTION_FILTER_ALL, ZEN_MODE_OFF),
        (INTERRUPTION_FILTER_PRIORITY, ZEN_MODE_IMPORTANT_INTERRUPTIONS),
        (INTERRUPTION_FILTER_NONE, ZEN_MODE_NO_INTERRUPTIONS),
        (INTERRUPTION_FILTER_ALARMS, ZEN_MODE_ALARMS),
    ] {
        assert_eq!(zen_mode_from_interruption_filter(filter, -1), mode);
        assert_eq!(zen_mode_to_interruption_filter(mode), filter);
    }
    assert_eq!(zen_mode_from_interruption_filter(INTERRUPTION_FILTER_UNKNOWN, 42), 42);
    assert_eq!(zen_mode_to_interruption_filter(9), INTERRUPTION_FILTER_UNKNOWN);
}

#[test]
fn listener_can_request_an_interruption_filter() {
    let (mut s, mut h) = setup();
    s.request_interruption_filter_from_listener(&mut h, LISTENER, INTERRUPTION_FILTER_ALARMS).unwrap();
    assert_eq!(s.get_interruption_filter_from_listener(LISTENER).unwrap(), INTERRUPTION_FILTER_ALARMS);
    s.request_interruption_filter_from_listener(&mut h, LISTENER, 55).unwrap();
    assert_eq!(s.get_zen_mode(), ZEN_MODE_ALARMS, "invalid requests are ignored");
}

#[test]
fn set_zen_mode_is_system_only() {
    let (mut s, mut h) = setup();
    let e = s.set_zen_mode(&mut h, APP_A, ZEN_MODE_ALARMS, "x", true).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Disallowed call for uid 10001");
}

#[test]
fn consolidated_policy_reports_priority_channel_state_and_defaults() {
    let (s, _h) = setup();
    let p = s.get_notification_policy();
    assert_eq!(p, Policy::default());
    assert_eq!(p.suppressed_visual_effects, 157);
    assert!(p.allow_alarms() && p.allow_media() && p.allow_calls() && p.allow_messages() && p.allow_repeat_callers() && p.allow_conversations());
    assert!(!p.allow_system() && !p.allow_events() && !p.allow_reminders());
    assert!(p.allow_priority_channels());
    assert_eq!(s.get_consolidated_notification_policy().state, 0);
}

#[test]
fn automatic_zen_rules_are_stored_not_evaluated() {
    let (mut s, mut h) = setup();
    let rule = AutomaticZenRule {
        name: "Bedtime".into(),
        owner: String::new(),
        condition_id: Some("condition://bedtime".into()),
        interruption_filter: INTERRUPTION_FILTER_NONE,
        enabled: true,
        creation_time_ms: 0,
        condition_state: 2,
    };
    // needs policy access
    assert!(s.add_automatic_zen_rule(&mut h, APP_A, rule.clone(), "com.a", false).is_err());
    grant_policy_access(&mut s, &mut h);
    let id = s.add_automatic_zen_rule(&mut h, APP_A, rule.clone(), "com.a", false).unwrap();
    assert_eq!(s.get_rule_instance_count("com.a"), 1);
    let got = s.get_automatic_zen_rule(&id).unwrap();
    assert_eq!(got.name, "Bedtime");
    assert_eq!(got.owner, "com.a");
    assert_eq!(got.creation_time_ms, h.wall);
    // state changes do not change the mode
    s.set_automatic_zen_rule_state(&mut h, &id, 1);
    assert_eq!(s.get_automatic_zen_rule(&id).unwrap().condition_state, 1);
    assert_eq!(s.get_zen_mode(), ZEN_MODE_OFF);
    // update / remove
    let mut upd = rule.clone();
    upd.name = "Sleep".into();
    assert!(s.update_automatic_zen_rule(&mut h, APP_A, &id, upd, false).unwrap());
    assert_eq!(s.get_automatic_zen_rule(&id).unwrap().name, "Sleep");
    assert!(!s.update_automatic_zen_rule(&mut h, APP_A, "nope", rule.clone(), false).unwrap());
    assert!(s.remove_automatic_zen_rule(&mut h, APP_A, &id, false).unwrap());
    assert!(!s.remove_automatic_zen_rule(&mut h, APP_A, &id, false).unwrap());
    // validation and removal by package
    let mut nameless = rule.clone();
    nameless.name.clear();
    let e = s.add_automatic_zen_rule(&mut h, APP_A, nameless, "com.a", false).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    s.add_automatic_zen_rule(&mut h, APP_A, rule.clone(), "com.a", false).unwrap();
    s.add_automatic_zen_rule(&mut h, APP_A, rule, "com.a", false).unwrap();
    assert_eq!(s.get_automatic_zen_rules().len(), 2);
    assert!(s.remove_automatic_zen_rules(&mut h, SYSTEM, "com.a", false).unwrap());
    assert!(s.get_automatic_zen_rules().is_empty());
}

#[test]
fn rule_limit_per_package() {
    let (mut s, mut h) = setup();
    grant_policy_access(&mut s, &mut h);
    let rule = AutomaticZenRule {
        name: "r".into(),
        owner: String::new(),
        condition_id: None,
        interruption_filter: INTERRUPTION_FILTER_ALL,
        enabled: false,
        creation_time_ms: 0,
        condition_state: 2,
    };
    for _ in 0..100 {
        s.add_automatic_zen_rule(&mut h, APP_A, rule.clone(), "com.a", false).unwrap();
    }
    let e = s.add_automatic_zen_rule(&mut h, APP_A, rule, "com.a", false).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "Rule instance limit exceeded");
}
