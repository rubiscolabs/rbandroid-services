//! Listener registration, sync on connect, ranking updates, listener side cancel/hints.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn ranking_updates(h: &FakeHost, l: ListenerId) -> usize {
    h.listener_events(l).iter().filter(|e| matches!(e, ListenerEvent::RankingUpdate { .. })).count()
}

#[test]
fn connect_sends_ranking_and_listener_pulls_active_notifications() {
    let mut h = FakeHost::new();
    let mut s = NotificationService::new(Config::default());
    create_channels(&mut s, &mut h, APP_A, "com.a");
    post(&mut s, &mut h, 1, notif("high", "a"));
    post(&mut s, &mut h, 2, notif("low", "b"));
    h.take();
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.Listener", USER_ALL).unwrap();
    let evs = h.listener_events(LISTENER);
    assert_eq!(evs.len(), 1);
    match &evs[0] {
        ListenerEvent::Connected { ranking } => assert_eq!(ranking.keys(), vec![key_of(1), key_of(2)]),
        e => panic!("{e:?}"),
    }
    let active = s.get_active_notifications_from_listener(LISTENER, None).unwrap();
    assert_eq!(arc_keys(&active), vec![key_of(1), key_of(2)], "natural (ranked) order");
    let some = s.get_active_notifications_from_listener(LISTENER, Some(&[key_of(2), "nope".to_string()])).unwrap();
    assert_eq!(arc_keys(&some), vec![key_of(2)]);
}

#[test]
fn unknown_listener_token_is_a_security_exception() {
    let (mut s, mut h) = setup();
    let e = s.get_active_notifications_from_listener(ListenerId(99), None).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert!(e.message.starts_with("Disallowed call from unknown notification listener"));
    assert!(s.cancel_notifications_from_listener(&mut h, ListenerId(99), None).is_err());
    assert!(s.request_hints_from_listener(&mut h, ListenerId(99), 1).is_err());
    assert!(s.snooze_notification_until_from_listener(&mut h, ListenerId(99), "k", 5).is_err());
}

#[test]
fn only_system_ui_or_enabled_components_may_register() {
    let (mut s, mut h) = setup();
    let e = s.register_listener(&mut h, APP_B, ListenerId(5), "com.b/.Nls", 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "INotificationManager.registerListener: uid 10002 does not have android.permission.STATUS_BAR_SERVICE.");
    h.settings.insert(SETTING.into(), "com.b/.Nls".into());
    s.register_listener(&mut h, APP_B, ListenerId(5), "com.b/.Nls", 0).unwrap();
    // the component must belong to the registering uid
    h.settings.insert(SETTING.into(), "com.b/.Nls:com.a/.Nls".into());
    let e = s.register_listener(&mut h, APP_B, ListenerId(6), "com.a/.Nls", 0).unwrap_err();
    assert_eq!(e.message, "Package com.a is not owned by uid 10002");
}

const SETTING: &str = "enabled_notification_listeners";

#[test]
fn enabled_listener_setting_is_parsed_with_short_class_names() {
    let (s, mut h) = setup();
    h.settings.insert(SETTING.into(), "com.b/.Nls:com.a/com.a.Other".into());
    assert_eq!(s.get_enabled_notification_listeners(&h), vec!["com.b/com.b.Nls".to_string(), "com.a/com.a.Other".to_string()]);
    assert!(s.is_notification_listener_access_granted(&h, "com.b/com.b.Nls"));
    assert!(s.is_notification_listener_access_granted(&h, "com.b/.Nls"));
    assert!(!s.is_notification_listener_access_granted(&h, "com.c/.Nls"));
    assert_eq!(s.get_enabled_notification_listener_packages(&h), vec!["com.b".to_string(), "com.a".to_string()]);
    assert!(s.has_enabled_notification_listener(&h, "com.a"));
}

#[test]
fn granting_and_revoking_listener_access_binds_and_disconnects() {
    let (mut s, mut h) = setup();
    h.take();
    s.set_notification_listener_access_granted(&mut h, SHELL, "com.b/.Nls", true, true).unwrap();
    assert!(h.effects.contains(&Effect::WriteSetting { key: SETTING.into(), value: "com.b/com.b.Nls".into() }));
    assert!(h.effects.contains(&Effect::BindListener { component: "com.b/com.b.Nls".into(), user_id: 0 }));
    h.settings.insert(SETTING.into(), "com.b/com.b.Nls".into());
    s.register_listener(&mut h, APP_B, ListenerId(5), "com.b/.Nls", 0).unwrap();
    h.take();
    s.set_notification_listener_access_granted(&mut h, SHELL, "com.b/.Nls", false, true).unwrap();
    assert!(h.effects.contains(&Effect::Listener { listener: ListenerId(5), event: ListenerEvent::Disconnected }));
    assert!(h.effects.contains(&Effect::UnbindListener { component: "com.b/com.b.Nls".into(), user_id: 0 }));
    assert!(s.ranking_for(ListenerId(5)).is_err(), "disconnected");
    assert!(s.set_notification_listener_access_granted(&mut h, APP_A, "com.a/.X", true, true).is_err());
}

#[test]
fn ranking_update_is_sent_only_when_something_changed() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    post(&mut s, &mut h, 2, notif("low", "b"));
    h.take();
    // a no-op re-sort sends nothing
    s.handle_ranking_sort(&mut h);
    s.handle_ranking_sort(&mut h);
    assert_eq!(ranking_updates(&h, LISTENER), 0);
    // a channel change that changes importance reorders: one update
    let mut c = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "low").unwrap().unwrap();
    c.importance = IMPORTANCE_HIGH;
    h.take();
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert_eq!(ranking_updates(&h, LISTENER), 1);
    let r = s.ranking_for(LISTENER).unwrap();
    assert_eq!(r.keys(), vec![key_of(2), key_of(1)]);
    // repeating the same update changes nothing
    h.take();
    s.handle_ranking_sort(&mut h);
    assert_eq!(ranking_updates(&h, LISTENER), 0);
}

#[test]
fn removing_a_notification_sends_removal_with_the_new_ranking() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "a"));
    post(&mut s, &mut h, 2, notif("low", "b"));
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    let evs = h.listener_events(LISTENER);
    assert_eq!(evs.len(), 1);
    match &evs[0] {
        ListenerEvent::Removed { notification, ranking, reason } => {
            assert_eq!(notification.key, key_of(1));
            assert_eq!(*reason, REASON_APP_CANCEL);
            assert_eq!(ranking.keys(), vec![key_of(2)]);
            assert_eq!(ranking.rankings[0].rank, 0);
        }
        e => panic!("{e:?}"),
    }
}

#[test]
fn unregistered_listener_gets_nothing_more() {
    let (mut s, mut h) = setup();
    s.unregister_listener(&mut h, LISTENER, USER_ALL);
    h.take();
    post(&mut s, &mut h, 1, notif("default", "a"));
    assert!(h.listener_events(LISTENER).is_empty());
    assert!(s.get_active_notifications_from_listener(LISTENER, None).is_err());
}

#[test]
fn reregistration_replaces_the_connection() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.take();
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.Listener", USER_ALL).unwrap();
    assert_eq!(h.listener_events(LISTENER).len(), 1);
    post(&mut s, &mut h, 2, notif("default", "b"));
    let posts = h.listener_events(LISTENER).iter().filter(|e| matches!(e, ListenerEvent::Posted { .. })).count();
    assert_eq!(posts, 1, "one connection, one callback");
}

#[test]
fn listener_cancel_refuses_ongoing_and_sends_delete_intent() {
    let (mut s, mut h) = setup();
    let mut ongoing = notif("default", "ongoing");
    ongoing.flags = FLAG_ONGOING_EVENT;
    post(&mut s, &mut h, 1, ongoing);
    let mut dismissable = notif("default", "x");
    dismissable.delete_intent = Some(PendingIntentRef { handle: 5, immutable: true });
    post(&mut s, &mut h, 2, dismissable);
    h.take();
    s.cancel_notification_from_listener(&mut h, LISTENER, "com.a", None, 1).unwrap();
    assert_eq!(s.posted_keys().len(), 2, "ongoing refused");
    s.cancel_notification_from_listener(&mut h, LISTENER, "com.a", None, 2).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    assert!(h.effects.iter().any(|e| matches!(e, Effect::SendPendingIntent { kind: IntentKind::Delete, .. })));
    assert_eq!(s.removals()[0].reason, REASON_LISTENER_CANCEL);
    // by key, and "all" skips ongoing/no-clear
    post(&mut s, &mut h, 3, notif("default", "y"));
    s.cancel_notifications_from_listener(&mut h, LISTENER, Some(&[key_of(3)])).unwrap();
    post(&mut s, &mut h, 4, notif("default", "z"));
    s.cancel_notifications_from_listener(&mut h, LISTENER, None).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    assert_eq!(s.removals().last().unwrap().reason, REASON_LISTENER_CANCEL_ALL);
}

#[test]
fn listener_registered_for_a_user_does_not_see_or_cancel_other_users() {
    let (mut s, mut h) = setup();
    // user 10 listener
    s.register_listener(&mut h, SHELL, ListenerId(7), "rubisco.shell/.Other", 10).unwrap();
    post(&mut s, &mut h, 1, notif("default", "a"));
    assert!(s.get_active_notifications_from_listener(ListenerId(7), None).unwrap().is_empty());
    s.cancel_notification_from_listener(&mut h, ListenerId(7), "com.a", None, 1).unwrap();
    assert_eq!(s.posted_keys().len(), 1);
    assert!(!h.listener_events(ListenerId(7)).iter().any(|e| matches!(e, ListenerEvent::Posted { .. })));
}

#[test]
fn set_notifications_shown_marks_seen() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    s.set_notifications_shown_from_listener(LISTENER, &[key_of(1), "missing".into()]).unwrap();
    assert!(s.posted[0].seen);
    s.set_on_notification_posted_trim_from_listener(LISTENER, 1).unwrap();
    assert_eq!(s.listeners[0].trim, 1);
}

#[test]
fn historical_notifications_keep_recent_removals_newest_first() {
    let (mut s, mut h) = setup();
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
        s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, i, 0).unwrap();
    }
    let hist = s.get_historical_notifications(2, true);
    assert_eq!(arc_keys(&hist), vec![key_of(3), key_of(2)]);
    // deleting a channel removes its entries from the archive
    s.delete_notification_channel(&mut h, APP_A, "com.a", "low").unwrap();
    assert!(s.get_historical_notifications(10, true).is_empty());
}

#[test]
fn archive_is_bounded() {
    let mut h = FakeHost::new();
    let mut s = NotificationService::new(Config { archive_size: 3, ..Config::default() });
    create_channels(&mut s, &mut h, APP_A, "com.a");
    for i in 1..=6 {
        h.advance(2000);
        post(&mut s, &mut h, i, notif("low", "x"));
        s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, i, 0).unwrap();
    }
    assert_eq!(s.get_historical_notifications(10, true).len(), 3);
}

#[test]
fn channel_changes_are_forwarded_to_listeners() {
    let (mut s, mut h) = setup();
    h.take();
    let mut c = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "low").unwrap().unwrap();
    c.name = "Renamed by user".into();
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    let mods: Vec<_> = h
        .listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| if let ListenerEvent::ChannelModification { channel, modification_type, .. } = e { Some((channel.name, modification_type)) } else { None })
        .collect();
    assert_eq!(mods, vec![("Renamed by user".to_string(), NOTIFICATION_CHANNEL_OR_GROUP_UPDATED)]);
}

#[test]
fn listener_death_unregisters() {
    let (mut s, mut h) = setup();
    s.request_hints_from_listener(&mut h, LISTENER, HINT_HOST_DISABLE_EFFECTS).unwrap();
    assert_eq!(s.listener_hints(), HINT_HOST_DISABLE_EFFECTS);
    s.on_listener_died(&mut h, LISTENER);
    assert_eq!(s.listener_hints(), 0, "its hints die with it");
    assert!(s.ranking_for(LISTENER).is_err());
}

#[test]
fn package_suspension_hides_and_flags_ranking() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    h.take();
    s.on_package_suspension_changed(&mut h, "com.a", 0, true);
    assert!(s.ranking_for(LISTENER).unwrap().get(&key_of(1)).unwrap().is_suspended);
    assert_eq!(ranking_updates(&h, LISTENER), 1);
    // new posts of a suspended package are hidden (no alert)
    h.suspended.insert("com.a".into());
    h.take();
    h.advance(3000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    assert!(h.alerts().is_empty());
    assert!(s.ranking_for(LISTENER).unwrap().get(&key_of(2)).unwrap().is_suspended);
}

#[test]
fn hide_silent_status_icons_is_announced_and_persisted() {
    let (mut s, mut h) = setup();
    assert!(s.should_hide_silent_status_icons());
    h.take();
    s.set_hide_silent_status_icons(&mut h, SHELL, false).unwrap();
    assert_eq!(h.listener_events(LISTENER), vec![ListenerEvent::StatusBarIconsBehaviorChanged { hide_silent_status_icons: false }]);
    h.take();
    s.set_hide_silent_status_icons(&mut h, SHELL, false).unwrap();
    assert!(h.effects.iter().all(|e| !matches!(e, Effect::Listener { .. })));
    let mut store = MemoryStore::default();
    s.save(&mut store).unwrap();
    let mut s2 = NotificationService::new(Config::default());
    s2.load(&mut store).unwrap();
    assert!(!s2.should_hide_silent_status_icons());
    assert!(s.set_hide_silent_status_icons(&mut h, APP_A, true).is_err());
}
