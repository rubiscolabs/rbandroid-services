//! Polite notifications (cooldown) and the avalanche strategy.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn setup_polite() -> (NotificationService, FakeHost) {
    let (s, mut h) = setup();
    h.settings.insert("notification_cooldown_enabled".into(), "1".into());
    (s, h)
}

fn last_alert(h: &FakeHost) -> Option<Alert> {
    h.alerts().last().cloned()
}

#[test]
fn consecutive_alerts_of_a_channel_get_quieter_then_muted() {
    let (mut s, mut h) = setup_polite();
    post(&mut s, &mut h, 1, notif("default", "a"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0, "first alert at full volume");
    h.take();
    h.advance(2_000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert_eq!(last_alert(&h).unwrap().volume, 0.30, "within 60 s: polite");
    h.take();
    h.advance(2_000);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert!(h.alerts().is_empty(), "within 10 s of the previous alert: muted");
    assert!(!s.ranking_for(LISTENER).unwrap().get(&key_of(3)).unwrap().last_audibly_alerted_ms.is_positive());
    h.advance(12_000);
    post(&mut s, &mut h, 4, notif("default", "d"));
    assert_eq!(last_alert(&h).unwrap().volume, 0.30, "muted -> polite after the 10 s timeout");
}

#[test]
fn a_quiet_minute_makes_the_channel_loud_again() {
    let (mut s, mut h) = setup_polite();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.advance(2_000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert_eq!(last_alert(&h).unwrap().volume, 0.30);
    h.take();
    h.advance(61_000);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0);
}

#[test]
fn cooldown_is_shared_by_the_channels_of_an_app() {
    let (mut s, mut h) = setup_polite();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.advance(2_000);
    post(&mut s, &mut h, 2, notif("high", "b"));
    assert_eq!(last_alert(&h).unwrap().volume, 0.30, "apply-to-all: per package");
    // a channel where the user chose a sound keeps its own cooldown
    let mut c = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "default").unwrap().unwrap();
    c.set_sound(Some("content://mine"), USAGE_NOTIFICATION);
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    h.take();
    h.advance(61_000);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0);
}

#[test]
fn user_interaction_resets_the_cooldown() {
    let (mut s, mut h) = setup_polite();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.advance(2_000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert_eq!(last_alert(&h).unwrap().volume, 0.30);
    s.notification_clicked(&mut h, SHELL, &key_of(2)).unwrap();
    h.take();
    h.advance(2_000);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0, "clicking brought it back to default");
}

#[test]
fn alarms_and_emergency_apps_are_exempt() {
    let (mut s, mut h) = setup_polite();
    for i in 1..=3 {
        let mut n = notif("high", "alarm");
        n.category = Some(CATEGORY_ALARM.into());
        post(&mut s, &mut h, i, n);
        h.advance(1_500);
    }
    assert_eq!(h.alerts().len(), 3);
    assert!(h.alerts().iter().all(|a| a.volume == 1.0));
}

#[test]
fn the_cooldown_can_be_switched_off_or_limited_to_conversations() {
    let (mut s, mut h) = setup_polite();
    h.settings.insert("notification_cooldown_enabled".into(), "0".into());
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.advance(2_000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert!(h.alerts().iter().all(|a| a.volume == 1.0));
    // enabled but "apply to all" off: only conversations are polite, this one is not
    h.settings.insert("notification_cooldown_enabled".into(), "1".into());
    h.settings.insert("notification_cooldown_all".into(), "0".into());
    h.take();
    h.advance(2_000);
    post(&mut s, &mut h, 3, notif("default", "c"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0);
}

#[test]
fn avalanche_after_a_trigger_mutes_non_exempt_alerts_of_all_apps_for_two_minutes() {
    let (mut s, mut h) = setup_polite();
    create_channels(&mut s, &mut h, APP_B, "com.b");
    s.on_avalanche_trigger(&h);
    h.advance(1_000);
    post(&mut s, &mut h, 1, notif("default", "a"));
    assert!(h.alerts().is_empty(), "first alert after boot is muted");
    // reminders / calls / full screen intents are exempt and play at full volume
    let mut rem = notif("high", "reminder");
    rem.category = Some(CATEGORY_REMINDER.into());
    h.advance(2_000);
    post(&mut s, &mut h, 2, rem);
    assert_eq!(last_alert(&h).unwrap().volume, 1.0);
    // another app is muted too
    h.take();
    h.advance(2_000);
    s.enqueue_notification_with_tag(&mut h, APP_B, Some("com.b"), Some("com.b"), None, 1, Some(notif("default", "b")), 0).unwrap();
    assert!(h.alerts().is_empty());
    // after two minutes the avalanche is over and the normal per-app cooldown applies
    h.advance(121_000);
    post(&mut s, &mut h, 3, notif("default", "later"));
    assert_eq!(last_alert(&h).unwrap().volume, 1.0);
}
