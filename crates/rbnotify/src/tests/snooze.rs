//! Snooze by time / context, unsnooze, interaction with updates and cancels.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

#[test]
fn snooze_until_time_removes_then_tick_reposts_silently() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    h.take();
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 60_000).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(s.snoozed_keys(), vec![key_of(1)]);
    let evs = h.listener_events(LISTENER);
    assert!(matches!(&evs[0], ListenerEvent::Removed { reason: REASON_SNOOZED, .. }));
    assert_eq!(s.removals()[0].reason, REASON_SNOOZED);
    // the snoozed notification is listed for the listener
    assert_eq!(arc_keys(&s.get_snoozed_notifications_from_listener(LISTENER).unwrap()), vec![key_of(1)]);
    h.take();
    h.advance(59_999);
    s.tick(&mut h);
    assert!(s.posted_keys().is_empty());
    h.advance(1);
    s.tick(&mut h);
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    assert!(s.snoozed_keys().is_empty());
    let posted = h.listener_events(LISTENER).into_iter().filter(|e| matches!(e, ListenerEvent::Posted { .. })).count();
    assert_eq!(posted, 1);
    assert_eq!(s.lives_started(&key_of(1)), 2, "snooze ended one life, the repost started another");
    s.check_invariants().unwrap();
}

#[test]
fn snooze_with_non_positive_duration_or_unknown_key_is_ignored() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 0).unwrap();
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), -5).unwrap();
    s.snooze_notification_until_from_listener(&mut h, LISTENER, "nope", 1000).unwrap();
    assert_eq!(s.posted_keys().len(), 1);
}

#[test]
fn updates_to_a_snoozed_notification_stay_snoozed_but_are_remembered() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "before"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 10_000).unwrap();
    h.take();
    let o = post(&mut s, &mut h, 1, notif("default", "after"));
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::Snoozed));
    assert!(s.posted_keys().is_empty());
    assert!(h.listener_events(LISTENER).is_empty());
    h.advance(10_000);
    s.tick(&mut h);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().title(), Some("after"));
}

#[test]
fn app_cancel_while_snoozed_forgets_it() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 10_000).unwrap();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(s.snoozed_keys().is_empty());
    h.advance(20_000);
    s.tick(&mut h);
    assert!(s.posted_keys().is_empty());
}

#[test]
fn snooze_until_context_waits_for_unsnooze() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.snooze_notification_until_context_from_listener(&mut h, LISTENER, &key_of(1), "home").unwrap();
    assert_eq!(s.snoozed_context(&key_of(1)).as_deref(), Some("home"));
    h.advance(10 * 24 * 3600 * 1000);
    s.tick(&mut h);
    assert!(s.posted_keys().is_empty(), "context snoozes never time out");
    h.take();
    s.unsnooze_notification_from_listener(&mut h, LISTENER, &key_of(1)).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    assert!(h.alerts().is_empty(), "an unsnoozed notification returns silently");
}

#[test]
fn time_snooze_return_may_alert_again() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 5_000).unwrap();
    h.take();
    h.advance(5_000);
    s.tick(&mut h);
    assert_eq!(h.alerts().len(), 1);
}

#[test]
fn snoozing_a_summary_snoozes_its_children() {
    let (mut s, mut h) = setup();
    let mut sum = notif("low", "sum");
    sum.group = Some("g".into());
    sum.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 1, sum);
    for i in 2..=3 {
        let mut c = notif("low", "c");
        c.group = Some("g".into());
        post(&mut s, &mut h, i, c);
    }
    post(&mut s, &mut h, 4, notif("low", "other"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 5_000).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(4)]);
    assert_eq!(s.snoozed_keys().len(), 3);
    h.advance(5_000);
    s.tick(&mut h);
    assert_eq!(s.posted_keys().len(), 4);
    s.check_invariants().unwrap();
}

#[test]
fn snoozing_the_only_child_snoozes_the_summary_too() {
    let (mut s, mut h) = setup();
    let mut sum = notif("low", "sum");
    sum.group = Some("g".into());
    sum.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 1, sum);
    let mut c = notif("low", "c");
    c.group = Some("g".into());
    post(&mut s, &mut h, 2, c);
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(2), 5_000).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(s.snoozed_keys().len(), 2);
}

#[test]
fn reposting_a_child_unsnoozes_its_snoozed_summary() {
    let (mut s, mut h) = setup();
    let mut sum = notif("low", "sum");
    sum.group = Some("g".into());
    sum.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 1, sum);
    let mut c = notif("low", "c");
    c.group = Some("g".into());
    post(&mut s, &mut h, 2, c.clone());
    // snooze only the summary key via the group rule (summary snoozes children too), then the app posts a new child
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 600_000).unwrap();
    assert!(s.posted_keys().is_empty());
    let mut c3 = c;
    c3.title = Some("fresh".into());
    post(&mut s, &mut h, 3, c3);
    // the new child is posted and the snoozed summary came back with it
    assert!(s.get_notification(&key_of(3)).is_some());
    assert!(s.get_notification(&key_of(1)).is_some());
    s.check_invariants().unwrap();
}

#[test]
fn snoozing_is_limited() {
    let (mut s, mut h) = setup();
    h.add_app("rubisco.shell", SHELL.uid, 34);
    // 500 concurrent snoozed notifications at most
    let sh = Caller::new(SHELL.uid, 2);
    s.create_notification_channels(&mut h, sh, "rubisco.shell", vec![NotificationChannel::new("c", "C", IMPORTANCE_LOW)]).unwrap();
    for i in 0..(MAX_SNOOZED as i32 + 5) {
        let mut n = notif("c", "x");
        n.group = Some(format!("g{i}")); // each in its own app group: no autogrouping in the way
        s.enqueue_notification_with_tag(&mut h, sh, Some("rubisco.shell"), Some("rubisco.shell"), None, i, Some(n), 0).unwrap();
        s.snooze_notification_until_from_listener(&mut h, LISTENER, &format!("0|rubisco.shell|{i}|null|{}", SHELL.uid), 600_000).unwrap();
    }
    assert_eq!(s.snoozed_keys().len(), MAX_SNOOZED);
    assert_eq!(s.posted_keys().len(), 5, "the excess stays posted");
}

#[test]
fn clear_all_from_the_shell_also_forgets_snoozed_notifications_of_the_user() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "x"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 10_000).unwrap();
    s.clear_all(&mut h, SHELL, 0).unwrap();
    assert!(s.snoozed_keys().is_empty());
}

#[test]
fn channel_deletion_and_banning_forget_snoozed_notifications_of_the_package() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "x"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(1), 10_000).unwrap();
    s.on_package_removed(&mut h, "com.a", APP_A_UID, 0);
    assert!(s.snoozed_keys().is_empty());
}

#[test]
fn next_deadline_reports_timeouts_snoozes_and_toasts() {
    let (mut s, mut h) = setup();
    assert_eq!(s.next_deadline_ms(h.wall - h.elapsed), None);
    let mut n = notif("low", "x");
    n.timeout_after_ms = 30_000;
    post(&mut s, &mut h, 1, n);
    assert_eq!(s.next_deadline_ms(h.wall - h.elapsed), Some(h.elapsed + 30_000));
    post(&mut s, &mut h, 2, notif("low", "y"));
    s.snooze_notification_until_from_listener(&mut h, LISTENER, &key_of(2), 10_000).unwrap();
    assert_eq!(s.next_deadline_ms(h.wall - h.elapsed), Some(h.elapsed + 10_000));
}
