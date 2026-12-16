//! Sound / vibration / light decisions (`NotificationAttentionHelper`).

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

#[test]
fn default_importance_channel_alerts_with_channel_sound() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "ding"));
    let a = h.alerts();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].key, key_of(1));
    assert_eq!(a[0].sound.as_deref(), Some(DEFAULT_NOTIFICATION_URI));
    assert_eq!(a[0].audio_usage, USAGE_NOTIFICATION);
    assert_eq!(a[0].vibrate, None);
    assert!(!a[0].insistent);
}

#[test]
fn low_importance_and_silent_channels_do_not_alert() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "quiet"));
    post(&mut s, &mut h, 2, notif("min", "quieter"));
    post(&mut s, &mut h, 3, notif("silent", "no sound"));
    assert!(h.alerts().is_empty(), "{:?}", h.alerts());
}

#[test]
fn channel_vibration_and_lights() {
    let (mut s, mut h) = setup();
    let mut c = NotificationChannel::new("buzz", "Buzz", IMPORTANCE_HIGH);
    c.set_sound(None, USAGE_NOTIFICATION);
    c.set_vibration_pattern(Some(vec![0, 100, 50, 100]));
    c.lights = true;
    c.light_color = 0xff0000ffu32 as i32;
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    post(&mut s, &mut h, 1, notif("buzz", "bzz"));
    let a = h.alerts();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].sound, None);
    assert_eq!(a[0].vibrate, Some(Some(vec![0, 100, 50, 100])));
    assert_eq!(a[0].light.unwrap().argb, 0xff0000ffu32 as i32);
}

#[test]
fn only_alert_once_updates_are_silent() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "dl");
    n.flags = FLAG_ONLY_ALERT_ONCE;
    post(&mut s, &mut h, 1, n.clone());
    assert_eq!(h.alerts().len(), 1);
    h.take();
    h.advance(5_000);
    n.title = Some("dl 2".into());
    post(&mut s, &mut h, 1, n.clone());
    assert!(h.alerts().is_empty(), "update with ONLY_ALERT_ONCE does not alert again");
    // without the flag, an update alerts again
    h.advance(5_000);
    let mut plain = notif("default", "plain");
    post(&mut s, &mut h, 2, plain.clone());
    h.take();
    h.advance(5_000);
    plain.title = Some("changed".into());
    post(&mut s, &mut h, 2, plain);
    assert_eq!(h.alerts().len(), 1);
}

#[test]
fn alerts_are_rate_limited_per_package_to_one_per_second() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.advance(500);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert_eq!(h.alerts().len(), 1, "second alert within a second is muted");
    h.advance(600);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert_eq!(h.alerts().len(), 2);
}

#[test]
fn group_alert_behavior_suppresses_child_or_summary_alert() {
    let (mut s, mut h) = setup();
    // summary alerts only (children muted)
    let mut child = notif("default", "child");
    child.group = Some("g".into());
    child.group_alert_behavior = GROUP_ALERT_SUMMARY;
    post(&mut s, &mut h, 1, child);
    assert!(h.alerts().is_empty());
    h.advance(2000);
    let mut summary = notif("default", "summary");
    summary.group = Some("g".into());
    summary.flags = FLAG_GROUP_SUMMARY;
    summary.group_alert_behavior = GROUP_ALERT_SUMMARY;
    post(&mut s, &mut h, 2, summary);
    assert_eq!(h.alerts().len(), 1);
}

#[test]
fn listener_hint_disables_notification_effects() {
    let (mut s, mut h) = setup();
    s.request_hints_from_listener(&mut h, LISTENER, HINT_HOST_DISABLE_NOTIFICATION_EFFECTS).unwrap();
    h.take();
    post(&mut s, &mut h, 1, notif("default", "x"));
    assert!(h.alerts().is_empty());
    s.clear_requested_listener_hints(&mut h, LISTENER).unwrap();
    h.advance(2000);
    post(&mut s, &mut h, 2, notif("default", "y"));
    assert_eq!(h.alerts().len(), 1);
}

#[test]
fn hint_changes_are_announced_to_listeners_once() {
    let (mut s, mut h) = setup();
    h.take();
    s.request_hints_from_listener(&mut h, LISTENER, HINT_HOST_DISABLE_EFFECTS).unwrap();
    assert_eq!(h.listener_events(LISTENER), vec![ListenerEvent::HintsChanged { hints: HINT_HOST_DISABLE_EFFECTS }]);
    h.take();
    s.request_hints_from_listener(&mut h, LISTENER, HINT_HOST_DISABLE_EFFECTS).unwrap();
    assert!(h.listener_events(LISTENER).is_empty(), "no change, no callback");
    assert_eq!(s.get_hints_from_listener(LISTENER).unwrap(), HINT_HOST_DISABLE_EFFECTS);
    // unknown bits are masked
    s.request_hints_from_listener(&mut h, LISTENER, 0xff0).unwrap();
    assert_eq!(s.listener_hints(), 0);
}

#[test]
fn insistent_flag_and_in_call_handling() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "ring");
    n.flags = FLAG_INSISTENT;
    post(&mut s, &mut h, 1, n);
    assert!(h.alerts()[0].insistent);
    h.take();
    h.advance(2000);
    h.in_call = true;
    let mut c = NotificationChannel::new("vib", "Vib", IMPORTANCE_HIGH);
    c.set_vibration_pattern(Some(vec![0, 50]));
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    post(&mut s, &mut h, 2, notif("vib", "x"));
    let a = h.alerts();
    assert_eq!(a.len(), 1);
    assert!(a[0].in_call);
    assert_eq!(a[0].vibrate, None, "no vibration during a call");
}

#[test]
fn removing_the_alerting_notification_clears_the_alert() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(h.effects.contains(&Effect::ClearAlert { key: key_of(1) }));
    // a notification that never alerted produces no ClearAlert
    post(&mut s, &mut h, 2, notif("low", "quiet"));
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 2, 0).unwrap();
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::ClearAlert { .. })));
}

#[test]
fn update_that_drops_the_sound_stops_it() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    h.take();
    h.advance(2000);
    // the channel is turned silent by the user, the app updates the notification
    let mut ch = NotificationChannel::new("default", "Default", IMPORTANCE_DEFAULT);
    ch.set_sound(None, USAGE_NOTIFICATION);
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, ch).unwrap();
    h.take();
    post(&mut s, &mut h, 1, notif("default", "x2"));
    assert!(h.effects.contains(&Effect::ClearAlert { key: key_of(1) }));
    assert!(h.alerts().is_empty());
}

#[test]
fn pre_channel_defaults_flags_drive_the_alert() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 24);
    let mut s = NotificationService::new(Config::default());
    let c = Caller::new(10003, 5);
    let mut n = notif("", "legacy");
    n.channel_id = None;
    n.defaults = DEFAULT_SOUND | DEFAULT_VIBRATE | DEFAULT_LIGHTS;
    n.flags = FLAG_SHOW_LIGHTS;
    s.enqueue_notification_with_tag(&mut h, c, Some("com.old"), Some("com.old"), None, 1, Some(n), 0).unwrap();
    let a = h.alerts();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].sound.as_deref(), Some(DEFAULT_NOTIFICATION_URI));
    assert_eq!(a[0].vibrate, Some(None), "default vibration effect");
    assert_eq!(a[0].light.unwrap().on_ms, 500);
}

#[test]
fn dnd_none_mutes_alerts() {
    let (mut s, mut h) = setup();
    s.set_zen_mode(&mut h, SYSTEM, ZEN_MODE_NO_INTERRUPTIONS, "test", true).unwrap();
    h.take();
    post(&mut s, &mut h, 1, notif("default", "x"));
    assert!(h.alerts().is_empty());
    assert!(!s.ranking_for(LISTENER).unwrap().get(&key_of(1)).unwrap().matches_interruption_filter);
}
