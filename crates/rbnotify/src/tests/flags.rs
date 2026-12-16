//! Behaviour behind shipped aconfig flags: lifetime extension, promoted ongoing notifications.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn posted_for(h: &FakeHost, l: ListenerId) -> Vec<(String, i32)> {
    h.listener_events(l)
        .into_iter()
        .filter_map(|e| if let ListenerEvent::Posted { notification, .. } = e { Some((notification.key.clone(), notification.flags)) } else { None })
        .collect()
}

#[test]
fn a_direct_reply_extends_the_lifetime_and_the_app_cannot_cancel_it() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "msg"));
    s.notification_direct_replied(&mut h, SHELL, &key_of(1)).unwrap();
    assert_ne!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY, 0);
    h.take();
    // the app answers the reply by cancelling: refused, system UI is told again (silently)
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    let p = posted_for(&h, LISTENER);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].0, key_of(1));
    assert!(h.alerts().is_empty());
    assert_eq!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_ONLY_ALERT_ONCE, 0, "the temporary flag is gone");
    // cancelling again does not notify again
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    s.cancel_all_notifications(&mut h, APP_A, "com.a", 0).unwrap();
    assert!(posted_for(&h, LISTENER).is_empty());
    assert_eq!(s.posted_keys().len(), 1);
}

#[test]
fn only_system_ui_hears_about_prevented_cancellations() {
    let (mut s, mut h) = setup();
    h.settings.insert("enabled_notification_listeners".into(), "com.b/.Nls".into());
    s.register_listener(&mut h, APP_B, ListenerId(9), "com.b/.Nls", 0).unwrap();
    post(&mut s, &mut h, 1, notif("default", "msg"));
    s.notification_direct_replied(&mut h, SHELL, &key_of(1)).unwrap();
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(posted_for(&h, LISTENER).len(), 1);
    assert!(posted_for(&h, ListenerId(9)).is_empty());
}

#[test]
fn lifetime_extended_notifications_resist_every_cancel_but_system_removal_and_click() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "msg"));
    s.notification_smart_reply_sent(&mut h, SHELL, &key_of(1)).unwrap();
    // listener cancel, listener cancel-all, timeouts: all refused
    s.cancel_notification_from_listener(&mut h, LISTENER, "com.a", None, 1).unwrap();
    s.cancel_notifications_from_listener(&mut h, LISTENER, None).unwrap();
    h.advance(NOTIFICATION_TTL_MS + 1);
    s.tick(&mut h);
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    // the user clicks it: gone, even without AUTO_CANCEL
    s.notification_clicked(&mut h, SHELL, &key_of(1)).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(s.removals().last().unwrap().reason, REASON_CLICK);
}

#[test]
fn clearing_by_the_user_still_works() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "msg"));
    s.notification_direct_replied(&mut h, SHELL, &key_of(1)).unwrap();
    s.notification_cleared(&mut h, SHELL, &key_of(1), false).unwrap();
    assert!(s.posted_keys().is_empty());
}

#[test]
fn an_action_click_cancels_after_200ms_unless_the_app_updated_meanwhile() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    post(&mut s, &mut h, 2, notif("default", "b"));
    for i in [1, 2] {
        s.notification_direct_replied(&mut h, SHELL, &key_of(i)).unwrap();
        s.notification_action_clicked(&mut h, SHELL, &key_of(i)).unwrap();
    }
    h.advance(100);
    s.tick(&mut h);
    assert_eq!(s.posted_keys().len(), 2);
    // the app posts the "sent" update for 2: the flag is gone and the pending cancel is void
    post(&mut s, &mut h, 2, notif("default", "b (sent)"));
    h.advance(100);
    s.tick(&mut h);
    assert_eq!(s.posted_keys(), vec![key_of(2)]);
    assert_eq!(s.removals().last().unwrap().reason, REASON_CLICK);
}

#[test]
fn apps_cannot_post_the_lifetime_flag() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "x");
    n.flags = FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY;
    post(&mut s, &mut h, 1, n);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY, 0);
}

#[test]
fn package_removal_and_clear_data_ignore_lifetime_extension() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.notification_direct_replied(&mut h, SHELL, &key_of(1)).unwrap();
    s.clear_data(&mut h, SYSTEM, "com.a", APP_A_UID).unwrap();
    assert!(s.posted_keys().is_empty());
}

fn promotable(title: &str) -> NotificationData {
    let mut n = notif("high", title);
    n.flags = FLAG_ONGOING_EVENT;
    n.request_promoted_ongoing = true;
    n
}

#[test]
fn promoted_ongoing_needs_request_ongoing_title_style_and_permission() {
    let (mut s, mut h) = setup();
    h.grant(APP_A_UID, PERM_POST_PROMOTED_NOTIFICATIONS);
    post(&mut s, &mut h, 1, promotable("Live"));
    assert_ne!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    // each missing characteristic
    let mut no_request = promotable("x");
    no_request.request_promoted_ongoing = false;
    let mut not_ongoing = promotable("x");
    not_ongoing.flags = 0;
    let mut no_title = promotable("x");
    no_title.title = None;
    let mut custom = promotable("x");
    custom.custom_views.content = true;
    let mut colorized = promotable("x");
    colorized.colorized_requested = true;
    let mut inbox = promotable("x");
    inbox.style = StyleKind::Inbox;
    let mut summary = promotable("x");
    summary.group = Some("g".into());
    summary.flags |= FLAG_GROUP_SUMMARY;
    for (i, n) in [no_request, not_ongoing, no_title, custom, colorized, inbox, summary].into_iter().enumerate() {
        post(&mut s, &mut h, 10 + i as i32, n);
        assert_eq!(s.get_notification(&key_of(10 + i as i32)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0, "case {i}");
    }
    // allowed styles
    for (i, st) in [StyleKind::BigText, StyleKind::Progress, StyleKind::Metric].into_iter().enumerate() {
        let mut n = promotable("styled");
        n.style = st;
        post(&mut s, &mut h, 30 + i as i32, n);
        assert_ne!(s.get_notification(&key_of(30 + i as i32)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    }
    // an ongoing call notification needs its person's name as title
    let mut call = promotable("ignored");
    call.title = None;
    call.style = StyleKind::Call;
    call.call = Some(CallData { call_type: CallType::Ongoing, person_name: Some("Bob".into()), ..Default::default() });
    call.flags |= FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 40, call);
    assert_ne!(s.get_notification(&key_of(40)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
}

#[test]
fn promotion_requires_the_permission_and_a_channel_above_min() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, promotable("no permission"));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    h.grant(APP_A_UID, PERM_POST_PROMOTED_NOTIFICATIONS);
    let mut min = promotable("min channel");
    min.channel_id = Some("min".into());
    post(&mut s, &mut h, 2, min);
    assert_eq!(s.get_notification(&key_of(2)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    // apps cannot set the flag themselves
    let mut forged = notif("high", "forged");
    forged.flags = FLAG_PROMOTED_ONGOING;
    post(&mut s, &mut h, 3, forged);
    assert_eq!(s.get_notification(&key_of(3)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    assert!(s.can_be_promoted(&h, "com.a", APP_A_UID));
}

#[test]
fn the_user_can_revoke_promotion_and_posted_notifications_follow() {
    let (mut s, mut h) = setup();
    h.grant(APP_A_UID, PERM_POST_PROMOTED_NOTIFICATIONS);
    post(&mut s, &mut h, 1, promotable("Live"));
    h.take();
    s.set_can_be_promoted(&mut h, SHELL, "com.a", APP_A_UID, false, true).unwrap();
    assert!(h.effects.contains(&Effect::SetPostPromotedNotificationsPermission { package: "com.a".into(), user_id: 0, granted: false }));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().flags & FLAG_PROMOTED_ONGOING, 0);
    assert_eq!(posted_for(&h, LISTENER).len(), 1, "listeners are told");
    // changes not from the user are ignored
    h.take();
    s.set_can_be_promoted(&mut h, SHELL, "com.a", APP_A_UID, true, false).unwrap();
    assert!(h.effects.is_empty());
    assert!(s.set_can_be_promoted(&mut h, APP_A, "com.a", APP_A_UID, true, true).is_err());
}

#[test]
fn promoted_children_stay_when_the_user_dismisses_the_group() {
    let (mut s, mut h) = setup();
    h.grant(APP_A_UID, PERM_POST_PROMOTED_NOTIFICATIONS);
    let mut sum = notif("high", "sum");
    sum.group = Some("g".into());
    sum.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 1, sum);
    let mut live = promotable("Live");
    live.group = Some("g".into());
    post(&mut s, &mut h, 2, live);
    let mut plain = notif("high", "plain");
    plain.group = Some("g".into());
    post(&mut s, &mut h, 3, plain);
    s.notification_cleared(&mut h, SHELL, &key_of(1), false).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(2)], "only the promoted ongoing child survives REASON_CANCEL of its summary");
}
