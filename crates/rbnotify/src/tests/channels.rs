//! Channel / group rules (`PreferencesHelper`).

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn ch(s: &mut NotificationService, h: &mut FakeHost, id: &str) -> NotificationChannel {
    s.get_notification_channel(h, APP_A, "com.a", 0, "com.a", id).unwrap().unwrap_or_else(|| panic!("no channel {id}"))
}

#[test]
fn create_channel_defaults_and_listener_added_callback() {
    let (mut s, mut h) = setup();
    h.take();
    let mut c = NotificationChannel::new("new", "New channel", IMPORTANCE_HIGH);
    c.description = Some("desc".into());
    // things apps may not set: bypass dnd, lockscreen visibility, important conversation, locks
    c.bypass_dnd = true;
    c.lockscreen_visibility = VISIBILITY_PUBLIC;
    c.important_conversation = true;
    c.user_locked_fields = USER_LOCKED_SOUND;
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    let got = ch(&mut s, &mut h, "new");
    assert_eq!(got.name, "New channel");
    assert_eq!(got.importance, IMPORTANCE_HIGH);
    assert_eq!(got.original_importance, IMPORTANCE_HIGH);
    assert!(!got.bypass_dnd, "apps without DND access cannot bypass DND");
    assert_eq!(got.lockscreen_visibility, VISIBILITY_NO_OVERRIDE);
    assert!(!got.important_conversation);
    assert_eq!(got.user_locked_fields, 0);
    assert!(got.show_badge);
    let evs = h.listener_events(LISTENER);
    assert!(matches!(
        &evs[0],
        ListenerEvent::ChannelModification { package, modification_type: NOTIFICATION_CHANNEL_OR_GROUP_ADDED, channel, .. }
            if package == "com.a" && channel.id == "new"
    ));
    assert!(s.is_dirty());
}

#[test]
fn channel_creation_validation_errors() {
    let (mut s, mut h) = setup();
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("x", "", IMPORTANCE_LOW)]).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("x", "X", 9)]).unwrap_err();
    assert_eq!(e.message, "Invalid importance level");
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("miscellaneous", "M", IMPORTANCE_LOW)]).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "Reserved id");
    let mut grouped = NotificationChannel::new("g", "G", IMPORTANCE_LOW);
    grouped.group = Some("missing".into());
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![grouped]).unwrap_err();
    assert_eq!(e.message, "NotificationChannelGroup doesn't exist");
    let mut conv = NotificationChannel::new("c", "C", IMPORTANCE_LOW);
    conv.parent_channel_id = Some("nope".into());
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![conv]).unwrap_err();
    assert_eq!(e.message, "Tried to create a conversation channel without a preexisting parent");
}

#[test]
fn channels_can_only_be_created_for_the_callers_package() {
    let (mut s, mut h) = setup();
    let e = s.create_notification_channels(&mut h, APP_B, "com.a", vec![NotificationChannel::new("x", "X", IMPORTANCE_LOW)]).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Package com.a is not owned by uid 10002");
    // the system may create channels for a package
    s.create_notification_channels_for_package(&mut h, SYSTEM, "com.a", APP_A_UID, vec![NotificationChannel::new("x", "X", IMPORTANCE_LOW)]).unwrap();
    assert!(s.create_notification_channels_for_package(&mut h, APP_B, "com.a", APP_A_UID, vec![]).is_err());
}

#[test]
fn app_can_update_name_description_blockable_but_not_raise_importance() {
    let (mut s, mut h) = setup();
    let mut c = NotificationChannel::new("low", "Renamed", IMPORTANCE_HIGH);
    c.description = Some("new desc".into());
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    let got = ch(&mut s, &mut h, "low");
    assert_eq!(got.name, "Renamed");
    assert_eq!(got.description.as_deref(), Some("new desc"));
    assert_eq!(got.importance, IMPORTANCE_LOW, "an app cannot raise importance");
}

#[test]
fn app_can_downgrade_importance_until_the_user_touches_the_channel() {
    let (mut s, mut h) = setup();
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("default", "Default", IMPORTANCE_LOW)]).unwrap();
    assert_eq!(ch(&mut s, &mut h, "default").importance, IMPORTANCE_LOW, "no user lock yet: downgrade applies");
    // the user changes the sound: now locked, no more app changes of importance
    let mut user = ch(&mut s, &mut h, "default");
    user.set_sound(None, USAGE_NOTIFICATION);
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, user).unwrap();
    assert_ne!(ch(&mut s, &mut h, "default").user_locked_fields & USER_LOCKED_SOUND, 0);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("default", "Default", IMPORTANCE_MIN)]).unwrap();
    assert_eq!(ch(&mut s, &mut h, "default").importance, IMPORTANCE_LOW);
}

#[test]
fn user_updates_lock_the_changed_fields() {
    let (mut s, mut h) = setup();
    let mut c = ch(&mut s, &mut h, "default");
    c.importance = IMPORTANCE_HIGH;
    c.bypass_dnd = true;
    c.lockscreen_visibility = VISIBILITY_PRIVATE;
    c.lights = true;
    c.light_color = 5;
    c.set_vibration_pattern(Some(vec![1, 2]));
    c.show_badge = false;
    c.allow_bubbles = 1;
    c.set_sound(Some("content://other"), USAGE_NOTIFICATION);
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    let got = ch(&mut s, &mut h, "default");
    for f in [
        USER_LOCKED_IMPORTANCE,
        USER_LOCKED_PRIORITY,
        USER_LOCKED_VISIBILITY,
        USER_LOCKED_LIGHTS,
        USER_LOCKED_VIBRATION,
        USER_LOCKED_SHOW_BADGE,
        USER_LOCKED_ALLOW_BUBBLE,
        USER_LOCKED_SOUND,
    ] {
        assert_ne!(got.user_locked_fields & f, 0, "field {f:#x} not locked");
    }
    // an unchanged field of another channel is not locked
    assert_eq!(ch(&mut s, &mut h, "high").user_locked_fields, 0);
}

#[test]
fn update_of_missing_or_deleted_channel_fails() {
    let (mut s, mut h) = setup();
    let e = s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, NotificationChannel::new("zzz", "Z", IMPORTANCE_LOW)).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "Channel does not exist");
    s.delete_notification_channel(&mut h, APP_A, "com.a", "min").unwrap();
    let e = s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, NotificationChannel::new("min", "Min", IMPORTANCE_LOW)).unwrap_err();
    assert_eq!(e.message, "Channel does not exist");
}

#[test]
fn only_system_ui_may_update_channels_for_a_package() {
    let (mut s, mut h) = setup();
    let c = ch(&mut s, &mut h, "default");
    let e = s.update_notification_channel_for_package(&mut h, APP_A, "com.a", APP_A_UID, c).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Caller not system or sysui or shell: uid 10001 does not have android.permission.STATUS_BAR_SERVICE.");
}

#[test]
fn delete_channel_cancels_its_notifications_and_soft_deletes() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "h"));
    post(&mut s, &mut h, 2, notif("low", "l"));
    h.take();
    s.delete_notification_channel(&mut h, APP_A, "com.a", "high").unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(2)]);
    let removed: Vec<_> = h
        .listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| if let ListenerEvent::Removed { reason, notification, .. } = e { Some((notification.key.clone(), reason)) } else { None })
        .collect();
    assert_eq!(removed, vec![(key_of(1), REASON_CHANNEL_REMOVED)]);
    // listener told, channel is soft deleted, still known with includeDeleted
    assert!(h.listener_events(LISTENER).iter().any(|e| matches!(e, ListenerEvent::ChannelModification { modification_type: NOTIFICATION_CHANNEL_OR_GROUP_DELETED, .. })));
    assert!(s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "high").unwrap().is_none());
    assert_eq!(s.get_deleted_channel_count(&h, SHELL, "com.a", APP_A_UID).unwrap(), 1);
    let all = s.get_notification_channels_for_package(&mut h, SHELL, "com.a", APP_A_UID, true).unwrap();
    assert!(all.iter().any(|c| c.id == "high" && c.deleted && c.deleted_time_ms == h.wall));
    // posting to a deleted channel drops
    assert_eq!(post(&mut s, &mut h, 3, notif("high", "x")), EnqueueOutcome::Dropped(DropReason::NoChannel));
    // deleting twice is a no-op
    h.take();
    s.delete_notification_channel(&mut h, APP_A, "com.a", "high").unwrap();
    assert!(h.listener_events(LISTENER).is_empty());
}

#[test]
fn recreating_a_deleted_channel_brings_it_back_with_old_settings() {
    let (mut s, mut h) = setup();
    let mut c = ch(&mut s, &mut h, "default");
    c.set_sound(None, USAGE_NOTIFICATION); // user choice
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    s.delete_notification_channel(&mut h, APP_A, "com.a", "default").unwrap();
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("default", "Default", IMPORTANCE_DEFAULT)]).unwrap();
    let got = ch(&mut s, &mut h, "default");
    assert!(!got.deleted);
    assert_eq!(got.sound, None, "the user's choice survived the delete/recreate cycle");
    assert_eq!(s.get_deleted_channel_count(&h, SHELL, "com.a", APP_A_UID).unwrap(), 0);
}

#[test]
fn deleting_the_default_channel_or_a_fgs_channel_is_refused() {
    let (mut s, mut h) = setup();
    let e = s.delete_notification_channel(&mut h, APP_A, "com.a", "miscellaneous").unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "Cannot delete default channel");
    h.fgs_channels.insert(("com.a".into(), "low".into()));
    let e = s.delete_notification_channel(&mut h, APP_A, "com.a", "low").unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Not allowed to delete channel low with a foreground service");
    assert!(ch(&mut s, &mut h, "low").importance == IMPORTANCE_LOW);
    // reserved bundle channels: silently ignored
    s.delete_notification_channel(&mut h, APP_A, "com.a", "android.app.news").unwrap();
}

#[test]
fn blocking_a_channel_cancels_its_notifications_and_broadcasts() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "h"));
    post(&mut s, &mut h, 2, notif("low", "l"));
    h.take();
    let mut c = ch(&mut s, &mut h, "high");
    c.importance = IMPORTANCE_NONE;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(2)]);
    assert_eq!(s.removals().iter().map(|r| r.reason).collect::<Vec<_>>(), vec![REASON_CHANNEL_BANNED]);
    assert!(h.effects.contains(&Effect::Broadcast(Broadcast::ChannelBlockStateChanged {
        package: "com.a".into(),
        user_id: 0,
        channel_id: "high".into(),
        blocked: true
    })));
    assert_eq!(s.get_blocked_channel_count(&h, SHELL, "com.a", APP_A_UID).unwrap(), 1);
    // unblocking broadcasts the other direction
    let mut c = ch(&mut s, &mut h, "high");
    c.importance = IMPORTANCE_HIGH;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert!(h.effects.contains(&Effect::Broadcast(Broadcast::ChannelBlockStateChanged {
        package: "com.a".into(),
        user_id: 0,
        channel_id: "high".into(),
        blocked: false
    })));
}

#[test]
fn unlock_importance_lets_the_app_change_it_again() {
    let (mut s, mut h) = setup();
    let mut c = ch(&mut s, &mut h, "default");
    c.importance = IMPORTANCE_LOW;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert_ne!(ch(&mut s, &mut h, "default").user_locked_fields & USER_LOCKED_IMPORTANCE, 0);
    s.unlock_notification_channel(&mut h, SHELL, "com.a", APP_A_UID, "default").unwrap();
    assert_eq!(ch(&mut s, &mut h, "default").user_locked_fields & USER_LOCKED_IMPORTANCE, 0);
    let e = s.unlock_notification_channel(&mut h, SHELL, "com.a", APP_A_UID, "nope").unwrap_err();
    assert_eq!(e.message, "Channel does not exist");
    s.unlock_all_notification_channels(&mut h, SYSTEM).unwrap();
    assert_eq!(ch(&mut s, &mut h, "default").user_locked_fields, 0);
    assert!(s.unlock_all_notification_channels(&mut h, APP_A).is_err());
}

#[test]
fn groups_create_update_and_block_rules() {
    let (mut s, mut h) = setup();
    let mut g = NotificationChannelGroup::new("grp", "Group");
    g.blocked = true; // apps cannot block groups
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![g]).unwrap();
    let groups = s.get_notification_channel_groups_without_channels(&mut h, APP_A, "com.a").unwrap();
    assert_eq!(groups.len(), 1);
    assert!(!groups[0].blocked);
    // empty name rejected
    let e = s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![NotificationChannelGroup::new("g2", "")]).unwrap_err();
    assert_eq!(e.message, "group.getName() can't be empty");
    // the user blocks it: locked state, broadcast to the app
    h.take();
    let mut blocked = NotificationChannelGroup::new("grp", "Group");
    blocked.blocked = true;
    s.update_notification_channel_group_for_package(&mut h, SHELL, "com.a", APP_A_UID, blocked).unwrap();
    assert!(h.effects.contains(&Effect::Broadcast(Broadcast::ChannelGroupBlockStateChanged {
        package: "com.a".into(),
        user_id: 0,
        group_id: "grp".into(),
        blocked: true
    })));
    let groups = s.get_notification_channel_groups_without_channels(&mut h, APP_A, "com.a").unwrap();
    assert!(groups[0].blocked);
    assert_ne!(groups[0].user_locked_fields & GROUP_USER_LOCKED_BLOCKED_STATE, 0);
    // an app update (rename) keeps the blocked state
    let mut rename = NotificationChannelGroup::new("grp", "Renamed");
    rename.blocked = false;
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![rename]).unwrap();
    let groups = s.get_notification_channel_groups_without_channels(&mut h, APP_A, "com.a").unwrap();
    assert_eq!(groups[0].name, "Renamed");
    assert!(groups[0].blocked, "apps cannot unblock");
}

#[test]
fn deleting_a_group_deletes_its_channels_and_notifications() {
    let (mut s, mut h) = setup();
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![NotificationChannelGroup::new("grp", "Group")]).unwrap();
    let mut c1 = NotificationChannel::new("c1", "C1", IMPORTANCE_DEFAULT);
    c1.group = Some("grp".into());
    let mut c2 = NotificationChannel::new("c2", "C2", IMPORTANCE_DEFAULT);
    c2.group = Some("grp".into());
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c1, c2]).unwrap();
    post(&mut s, &mut h, 1, notif("c1", "x"));
    post(&mut s, &mut h, 2, notif("c2", "x"));
    post(&mut s, &mut h, 3, notif("default", "keep"));
    let populated = s.get_notification_channel_group(&mut h, APP_A, "com.a", "grp").unwrap().unwrap();
    assert_eq!(populated.channels.len(), 2);
    h.take();
    s.delete_notification_channel_group(&mut h, APP_A, "com.a", "grp").unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(3)]);
    assert!(s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "c1").unwrap().is_none());
    assert!(s.get_notification_channel_groups(&mut h, APP_A, "com.a").unwrap().is_empty());
    assert_eq!(s.get_deleted_channel_count(&h, SHELL, "com.a", APP_A_UID).unwrap(), 2);
    // deleting an unknown group is a no-op
    s.delete_notification_channel_group(&mut h, APP_A, "com.a", "nope").unwrap();
}

#[test]
fn group_deletion_is_refused_while_a_channel_serves_a_foreground_service() {
    let (mut s, mut h) = setup();
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![NotificationChannelGroup::new("grp", "G")]).unwrap();
    let mut c1 = NotificationChannel::new("c1", "C1", IMPORTANCE_LOW);
    c1.group = Some("grp".into());
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c1]).unwrap();
    h.fgs_channels.insert(("com.a".into(), "c1".into()));
    assert!(s.delete_notification_channel_group(&mut h, APP_A, "com.a", "grp").is_err());
    assert!(s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "c1").unwrap().is_some());
}

#[test]
fn pre_o_packages_get_the_default_channel_and_o_apps_do_not() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 24);
    let mut s = NotificationService::new(Config::default());
    let c = Caller::new(10003, 5);
    let chans = s.get_notification_channels_for_package(&mut h, SYSTEM, "com.old", 10003, false).unwrap();
    assert_eq!(chans.len(), 1);
    assert_eq!(chans[0].id, DEFAULT_CHANNEL_ID);
    assert!(s.only_has_default_channel(&h, SYSTEM, "com.old", 10003).unwrap());
    // modern app: nothing until it creates channels
    let chans = s.get_notification_channels_for_package(&mut h, SYSTEM, "com.a", APP_A_UID, false).unwrap();
    assert!(chans.is_empty());
    let _ = c;
}

#[test]
fn updating_the_only_default_channel_updates_package_level_settings() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 24);
    let mut s = NotificationService::new(Config::default());
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.L", USER_ALL).unwrap();
    let mut c = s.get_notification_channel_for_package(&mut h, SYSTEM, "com.old", 10003, DEFAULT_CHANNEL_ID, None, false).unwrap().unwrap();
    c.importance = IMPORTANCE_NONE;
    h.take();
    s.update_notification_channel_for_package(&mut h, SHELL, "com.old", 10003, c).unwrap();
    // with only the default channel, the package permission follows its importance
    assert!(h.effects.contains(&Effect::SetNotificationPermission { package: "com.old".into(), user_id: 0, granted: false, user_set: true }));
}

#[test]
fn channels_bypassing_dnd_are_tracked() {
    let (mut s, mut h) = setup();
    assert!(!s.are_channels_bypassing_dnd());
    let mut c = ch(&mut s, &mut h, "high");
    c.bypass_dnd = true;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert!(s.are_channels_bypassing_dnd());
    assert_eq!(s.get_notification_channels_bypassing_dnd(&h, SYSTEM, "com.a", APP_A_UID).unwrap().len(), 1);
    assert_eq!(s.get_packages_bypassing_dnd(SYSTEM, 0).unwrap(), vec![("com.a".to_string(), APP_A_UID)]);
    assert!(s.get_consolidated_notification_policy().state & crate::zen::STATE_HAS_PRIORITY_CHANNELS != 0);
    // a blocked priority channel no longer counts
    let mut c = ch(&mut s, &mut h, "high");
    c.importance = IMPORTANCE_NONE;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert!(!s.are_channels_bypassing_dnd());
}

#[test]
fn dnd_access_apps_can_create_bypassing_channels() {
    let (mut s, mut h) = setup();
    let mut c = NotificationChannel::new("urgent", "Urgent", IMPORTANCE_HIGH);
    c.bypass_dnd = true;
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c.clone()]).unwrap();
    assert!(!ch(&mut s, &mut h, "urgent").bypass_dnd);
    s.set_notification_policy_access_granted(&mut h, SHELL, "com.a", true).unwrap();
    c.id = "urgent2".into();
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    assert!(ch(&mut s, &mut h, "urgent2").bypass_dnd);
}

#[test]
fn channel_reads_are_permission_checked() {
    let (mut s, mut h) = setup();
    let e = s.get_notification_channel(&mut h, APP_B, "com.b", 0, "com.a", "default").unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Pkg com.b cannot read channels for com.a in 0");
    assert!(s.get_notification_channels(&mut h, APP_B, "com.b", "com.a", 0).is_err());
    assert_eq!(s.get_notification_channels(&mut h, SHELL, "rubisco.shell", "com.a", 0).unwrap().len(), 5);
    assert_eq!(s.get_num_notification_channels_for_package(&mut h, SHELL, "com.a", APP_A_UID, true).unwrap(), 5);
    assert!(s.get_num_notification_channels_for_package(&mut h, APP_A, "com.a", APP_A_UID, true).is_err());
}

#[test]
fn badge_and_bubble_package_settings() {
    let (mut s, mut h) = setup();
    assert!(s.can_show_badge(&h, SHELL, "com.a", APP_A_UID).unwrap());
    s.set_show_badge(&mut h, SHELL, "com.a", APP_A_UID, false).unwrap();
    assert!(!s.can_show_badge(&h, SHELL, "com.a", APP_A_UID).unwrap());
    // channels created afterwards inherit "no badge"
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("late", "Late", IMPORTANCE_LOW)]).unwrap();
    assert!(!ch(&mut s, &mut h, "late").show_badge);
    s.set_bubbles_allowed(&mut h, SHELL, "com.a", APP_A_UID, 1).unwrap();
    assert_eq!(s.get_bubble_preference_for_package(&h, "com.a", APP_A_UID), 1);
    assert!(s.set_show_badge(&mut h, APP_A, "com.a", APP_A_UID, true).is_err());
}

#[test]
fn channel_text_is_trimmed_and_vibration_pattern_capped() {
    let long: String = "x".repeat(2500);
    let mut c = NotificationChannel::new("id", &long, IMPORTANCE_LOW);
    assert_eq!(c.name.chars().count(), CHANNEL_MAX_TEXT_LENGTH);
    c.set_description(Some(&long));
    assert_eq!(c.description.as_ref().unwrap().chars().count(), CHANNEL_MAX_TEXT_LENGTH);
    c.set_vibration_pattern(Some(vec![1; 700]));
    assert_eq!(c.vibration_pattern.as_ref().unwrap().len(), CHANNEL_MAX_VIBRATION_LENGTH);
    assert!(c.should_vibrate());
    c.set_vibration_pattern(Some(vec![]));
    assert!(!c.should_vibrate());
}

#[test]
fn channel_limit_is_enforced() {
    let (mut s, mut h) = setup();
    let many: Vec<_> = (0..NOTIFICATION_CHANNEL_COUNT_LIMIT).map(|i| NotificationChannel::new(&format!("c{i}"), "C", IMPORTANCE_MIN)).collect();
    // 5 channels exist already from setup; fill up to the limit
    let room = NOTIFICATION_CHANNEL_COUNT_LIMIT - 5;
    s.create_notification_channels(&mut h, APP_A, "com.a", many[..room].to_vec()).unwrap();
    let e = s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("overflow", "O", IMPORTANCE_MIN)]).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalState);
    assert_eq!(e.message, "Limit exceed; cannot create more channels");
}

#[test]
fn conversation_channels_belong_to_their_parent() {
    let (mut s, mut h) = setup();
    let parent = ch(&mut s, &mut h, "high");
    s.create_conversation_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, parent, "alice").unwrap();
    let conv = s
        .get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "high", false, Some("alice"))
        .unwrap()
        .unwrap();
    // random_conversation_ids: not the legacy "parent : conversation" format, but unique
    assert_ne!(conv.id, "high : alice");
    assert!(!conv.id.is_empty() && conv.id != "high");
    assert_eq!(conv.conversation_id.as_deref(), Some("alice"));
    assert_eq!(conv.parent_channel_id.as_deref(), Some("high"));
    assert!(conv.is_conversation());
    // without a conversation channel and no parent fallback: none
    assert!(s.get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "high", false, Some("bob")).unwrap().is_none());
    // with fallback the parent comes back
    let fallback = s.get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "high", true, Some("bob")).unwrap().unwrap();
    assert_eq!(fallback.id, "high");
}

#[test]
fn channel_changes_re_rank_posted_notifications() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "l"));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().importance, IMPORTANCE_LOW);
    h.take();
    let mut c = ch(&mut s, &mut h, "low");
    c.importance = IMPORTANCE_HIGH;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    assert_eq!(s.get_notification(&key_of(1)).unwrap().importance, IMPORTANCE_HIGH);
    assert!(h.listener_events(LISTENER).iter().any(|e| matches!(e, ListenerEvent::RankingUpdate { .. })));
}
