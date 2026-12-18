//! Enqueue / update / cancel flows, validation errors, limits, flags.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn removed_events(h: &FakeHost) -> Vec<(String, i32)> {
    h.listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| match e {
            ListenerEvent::Removed { notification, reason, .. } => Some((notification.key.clone(), reason)),
            _ => None,
        })
        .collect()
}

fn posted_events(h: &FakeHost) -> Vec<String> {
    h.listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| match e {
            ListenerEvent::Posted { notification, .. } => Some(notification.key.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn new_post_notifies_listener_with_ranking() {
    let (mut s, mut h) = setup();
    let o = post(&mut s, &mut h, 1, notif("default", "hello"));
    assert_eq!(o, EnqueueOutcome::Posted { key: key_of(1), updated: false, visible: true });
    let evs = h.listener_events(LISTENER);
    assert_eq!(evs.len(), 1);
    match &evs[0] {
        ListenerEvent::Posted { notification, ranking } => {
            assert_eq!(notification.key, key_of(1));
            assert_eq!(notification.package, "com.a");
            assert_eq!(notification.channel_id, "default");
            assert_eq!(notification.channel_name, "Default");
            assert_eq!(notification.title(), Some("hello"));
            assert_eq!(ranking.keys(), vec![key_of(1).as_str()]);
            assert_eq!(ranking.rankings[0].rank, 0);
            assert!(ranking.rankings[0].matches_interruption_filter);
        }
        e => panic!("unexpected {e:?}"),
    }
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    s.check_invariants().unwrap();
}

#[test]
fn update_replaces_record_and_reposts() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "one"));
    h.take();
    let o = post(&mut s, &mut h, 1, notif("default", "two"));
    assert_eq!(o, EnqueueOutcome::Posted { key: key_of(1), updated: true, visible: true });
    assert_eq!(s.posted_keys().len(), 1);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().title(), Some("two"));
    assert_eq!(posted_events(&h), vec![key_of(1)]);
    assert_eq!(s.package_counters("com.a").num_updated_by_app, 1);
}

#[test]
fn tag_distinguishes_notifications() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "a"));
    post_tag(&mut s, &mut h, "t", 1, notif("default", "b"));
    assert_eq!(s.posted_keys().len(), 2);
    assert!(s.get_notification("0|com.a|1|t|10001").is_some());
}

#[test]
fn null_pkg_or_notification_is_illegal_argument() {
    let (mut s, mut h) = setup();
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, None, None, None, 5, Some(notif("default", "x")), 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, "null not allowed: pkg=null id=5 notification=null");
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 5, None, 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert!(e.message.starts_with("null not allowed: pkg=com.a id=5"));
}

#[test]
fn posting_for_another_package_is_security_exception() {
    let (mut s, mut h) = setup();
    let e = s
        .enqueue_notification_with_tag(&mut h, APP_B, Some("com.a"), Some("com.b"), None, 1, Some(notif("default", "x")), 0)
        .unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Caller com.b:10002 cannot post for pkg com.a in user 0");
}

#[test]
fn posting_for_unknown_package_is_security_exception() {
    let (mut s, mut h) = setup();
    let e = s
        .enqueue_notification_with_tag(&mut h, APP_B, Some("com.nope"), Some("com.b"), None, 1, Some(notif("default", "x")), 0)
        .unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Caller com.b:10002 trying to post for invalid pkg com.nope in user 0");
}

#[test]
fn delegate_can_post_for_package_after_grant() {
    let (mut s, mut h) = setup();
    // app A delegates to app B
    s.set_notification_delegate(&mut h, APP_A, "com.a", Some("com.b")).unwrap();
    assert_eq!(s.get_notification_delegate(&h, APP_A, "com.a").unwrap(), Some("com.b".to_string()));
    let o = s
        .enqueue_notification_with_tag(&mut h, APP_B, Some("com.a"), Some("com.b"), None, 9, Some(notif("default", "via b")), 0)
        .unwrap();
    // the notification belongs to app A (uid of the target package), posted by com.b
    assert_eq!(assert_posted(&o), key_of(9));
    let n = s.get_notification(&key_of(9)).unwrap();
    assert_eq!(n.op_package, "com.b");
    // app B cannot cancel something it did not post as a delegate of someone else
    s.set_notification_delegate(&mut h, APP_A, "com.a", None).unwrap();
    let e = s
        .enqueue_notification_with_tag(&mut h, APP_B, Some("com.a"), Some("com.b"), None, 10, Some(notif("default", "x")), 0)
        .unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
}

#[test]
fn only_the_posting_delegate_can_cancel_for_the_package() {
    let (mut s, mut h) = setup();
    s.set_notification_delegate(&mut h, APP_A, "com.a", Some("com.b")).unwrap();
    s.enqueue_notification_with_tag(&mut h, APP_B, Some("com.a"), Some("com.b"), None, 9, Some(notif("default", "via b")), 0).unwrap();
    post(&mut s, &mut h, 10, notif("default", "own"));
    // the delegate cancelling the notification the owner posted itself: refused
    let e = s.cancel_notification_with_tag(&mut h, APP_B, "com.a", "com.b", None, 10, 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "com.b does not have permission to cancel a notification they did not post null 10");
    s.cancel_notification_with_tag(&mut h, APP_B, "com.a", "com.b", None, 9, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(10)]);
}

#[test]
fn missing_small_icon_is_illegal_argument_for_modern_apps() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "x");
    n.small_icon = None;
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(n), 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert!(e.message.starts_with("Invalid notification (no valid small icon): Notification(channel=default"), "{}", e.message);
    assert!(s.posted_keys().is_empty());
}

#[test]
fn missing_small_icon_old_app_is_kept_but_never_shown() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 21);
    let mut s = NotificationService::new(Config::default());
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.L", USER_ALL).unwrap();
    h.take();
    let mut n = notif("miscellaneous", "x");
    n.small_icon = None;
    n.channel_id = None;
    let o = s
        .enqueue_notification_with_tag(&mut h, Caller::new(10003, 5), Some("com.old"), Some("com.old"), None, 1, Some(n), 0)
        .unwrap();
    assert!(matches!(o, EnqueueOutcome::Posted { visible: false, .. }));
    assert!(h.listener_events(LISTENER).is_empty(), "listeners never see it");
    // removal does not notify either, but is still accounted for
    s.cancel_notification_with_tag(&mut h, Caller::new(10003, 5), "com.old", "com.old", None, 1, 0).unwrap();
    assert!(h.listener_events(LISTENER).is_empty());
    assert_eq!(s.removals().len(), 1);
    assert_eq!(s.removals()[0].reason, REASON_APP_CANCEL);
}

#[test]
fn missing_channel_is_dropped_with_developer_warning() {
    let (mut s, mut h) = setup();
    h.settings.insert("show_notification_channel_warnings".into(), "1".into());
    let o = post(&mut s, &mut h, 1, notif("nonexistent", "x"));
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::NoChannel));
    assert!(s.posted_keys().is_empty());
    let w: Vec<_> = h.effects.iter().filter(|e| matches!(e, Effect::DeveloperWarning { .. })).collect();
    assert_eq!(w.len(), 1);
    match w[0] {
        Effect::DeveloperWarning { uid, text } => {
            assert_eq!(*uid, APP_A_UID);
            assert!(text.contains("Failed to post notification on channel \"nonexistent\""));
            assert!(text.starts_with("Developer warning for package \"com.a\""));
        }
        _ => unreachable!(),
    }
}

#[test]
fn no_developer_warning_when_app_notifications_are_off() {
    let (mut s, mut h) = setup();
    h.settings.insert("show_notification_channel_warnings".into(), "1".into());
    h.post_perm.insert(APP_A_UID, PermissionState::DeniedByUser);
    let o = post(&mut s, &mut h, 1, notif("nonexistent", "x"));
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::NoChannel));
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::DeveloperWarning { .. })));
}

#[test]
fn reserved_bundle_channels_cannot_be_posted_to() {
    let (mut s, mut h) = setup();
    let o = post(&mut s, &mut h, 1, notif("android.app.news", "x"));
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::NoChannel));
}

#[test]
fn pre_o_app_posts_to_auto_created_default_channel() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 24);
    let mut s = NotificationService::new(Config::default());
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.L", USER_ALL).unwrap();
    let mut n = notif("", "legacy");
    n.channel_id = None;
    n.priority = PRIORITY_HIGH;
    n.sound = Some("content://legacy".into());
    let caller = Caller::new(10003, 5);
    let o = s.enqueue_notification_with_tag(&mut h, caller, Some("com.old"), Some("com.old"), None, 1, Some(n), 0).unwrap();
    assert!(matches!(o, EnqueueOutcome::Posted { .. }));
    let n = s.get_notification("0|com.old|1|null|10003").unwrap();
    assert_eq!(n.channel_id, "miscellaneous");
    // pre-channel notification with a sound and HIGH priority: importance HIGH
    assert_eq!(n.importance, IMPORTANCE_HIGH);
    // the sound of the notification, not the channel's, is used
    let alerts = h.alerts();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].sound.as_deref(), Some("content://legacy"));
}

#[test]
fn pre_o_silent_notification_is_demoted_to_low() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 24);
    let mut s = NotificationService::new(Config::default());
    let mut n = notif("", "legacy");
    n.channel_id = None;
    n.priority = PRIORITY_HIGH; // no sound, no vibration: capped at LOW
    s.enqueue_notification_with_tag(&mut h, Caller::new(10003, 5), Some("com.old"), Some("com.old"), None, 1, Some(n), 0).unwrap();
    assert_eq!(s.get_notification("0|com.old|1|null|10003").unwrap().importance, IMPORTANCE_LOW);
}

#[test]
fn permission_blocks_modern_apps_unless_granted() {
    let (mut s, mut h) = setup();
    h.revoke(APP_A_UID, PERM_POST_NOTIFICATIONS);
    // target 34, never decided: not granted -> blocked
    assert_eq!(post(&mut s, &mut h, 1, notif("default", "x")), EnqueueOutcome::Dropped(DropReason::Blocked));
    assert_eq!(s.package_counters("com.a").num_blocked, 1);
    h.grant(APP_A_UID, PERM_POST_NOTIFICATIONS);
    assert!(matches!(post(&mut s, &mut h, 1, notif("default", "x")), EnqueueOutcome::Posted { .. }));
}

#[test]
fn pre_tiramisu_apps_are_implicitly_allowed_unless_user_blocked() {
    let mut h = FakeHost::new();
    h.add_app("com.old", 10003, 30);
    h.revoke(10003, PERM_POST_NOTIFICATIONS); // never granted: DeniedDefault
    let mut s = NotificationService::new(Config::default());
    let c = Caller::new(10003, 5);
    s.create_notification_channels(&mut h, c, "com.old", vec![NotificationChannel::new("c", "C", IMPORTANCE_DEFAULT)]).unwrap();
    let mut n = notif("c", "x");
    n.channel_id = Some("c".into());
    let o = s.enqueue_notification_with_tag(&mut h, c, Some("com.old"), Some("com.old"), None, 1, Some(n.clone()), 0).unwrap();
    assert!(matches!(o, EnqueueOutcome::Posted { .. }));
    h.post_perm.insert(10003, PermissionState::DeniedByUser);
    let o = s.enqueue_notification_with_tag(&mut h, c, Some("com.old"), Some("com.old"), None, 2, Some(n), 0).unwrap();
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::Blocked));
}

#[test]
fn blocked_channel_and_blocked_group_drop() {
    let (mut s, mut h) = setup();
    let mut ch = NotificationChannel::new("default", "Default", IMPORTANCE_NONE);
    ch.lock_fields(USER_LOCKED_IMPORTANCE);
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, ch).unwrap();
    assert_eq!(post(&mut s, &mut h, 1, notif("default", "x")), EnqueueOutcome::Dropped(DropReason::Blocked));
    // group blocked by the user
    let g = NotificationChannelGroup::new("grp", "Group");
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![g.clone()]).unwrap();
    let mut grouped = NotificationChannel::new("g1", "G1", IMPORTANCE_DEFAULT);
    grouped.group = Some("grp".into());
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![grouped]).unwrap();
    assert!(matches!(post(&mut s, &mut h, 2, notif("g1", "x")), EnqueueOutcome::Posted { .. }));
    let mut blocked = g;
    blocked.blocked = true;
    s.update_notification_channel_group_for_package(&mut h, SHELL, "com.a", APP_A_UID, blocked).unwrap();
    assert_eq!(post(&mut s, &mut h, 3, notif("g1", "x")), EnqueueOutcome::Dropped(DropReason::Blocked));
}

#[test]
fn media_notification_posts_even_when_blocked() {
    let (mut s, mut h) = setup();
    h.post_perm.insert(APP_A_UID, PermissionState::DeniedByUser);
    let mut n = notif("default", "song");
    n.style = StyleKind::Media;
    n.media = Some(MediaData { session_token: Some(BlobRef(3)), compact_view_actions: vec![0, 1] });
    assert!(matches!(post(&mut s, &mut h, 1, n.clone()), EnqueueOutcome::Posted { .. }));
    // media style without a session token is an ordinary (blocked) notification
    n.media = None;
    assert_eq!(post(&mut s, &mut h, 2, n), EnqueueOutcome::Dropped(DropReason::Blocked));
}

#[test]
fn per_package_count_limit_of_50() {
    let (mut s, mut h) = setup();
    for i in 0..50 {
        let mut n = notif("default", "x");
        n.group = Some(format!("g{i}")); // keep the autogroup summary out of the count
        assert!(matches!(post(&mut s, &mut h, i, n), EnqueueOutcome::Posted { .. }), "post {i}");
    }
    let mut over = notif("default", "x");
    over.group = Some("g50".into());
    assert_eq!(post(&mut s, &mut h, 50, over), EnqueueOutcome::Dropped(DropReason::OverCountQuota));
    assert_eq!(s.package_counters("com.a").num_quota_violations_count, 1);
    // updating an existing one is still fine
    h.advance(10_000);
    let mut again = notif("default", "again");
    again.group = Some("g3".into());
    assert!(matches!(post(&mut s, &mut h, 3, again), EnqueueOutcome::Posted { updated: true, .. }));
    // foreground service notifications are exempt from the count
    let mut fgs = notif("default", "fgs");
    fgs.flags |= FLAG_FOREGROUND_SERVICE;
    assert!(matches!(post(&mut s, &mut h, 77, fgs), EnqueueOutcome::Posted { .. }));
    // the limit is per package: another package is not affected
    assert_eq!(s.posted_keys().len(), 51);
}

#[test]
fn update_rate_limit_sheds_excess_updates() {
    let (mut s, mut h) = setup();
    let mut dropped = 0;
    for i in 0..60 {
        h.advance(10); // 100 updates per second
        let mut n = notif("default", "t");
        n.title = Some(format!("{i}"));
        if post(&mut s, &mut h, 1, n) == EnqueueOutcome::Dropped(DropReason::RateLimited) {
            dropped += 1;
        }
    }
    // the estimator needs a couple of dozen posts before the average inter-arrival time drops below 0.2 s
    assert!(dropped > 25, "dropped {dropped}");
    assert!(s.package_counters("com.a").num_quota_violations_rate as usize == dropped);
    // slowing down lets updates through again
    h.advance(60_000);
    assert!(matches!(post(&mut s, &mut h, 1, notif("default", "calm")), EnqueueOutcome::Posted { updated: true, .. }));
}

#[test]
fn new_notifications_are_not_rate_limited_only_updates() {
    let (mut s, mut h) = setup();
    for i in 0..40 {
        h.advance(1);
        assert!(matches!(post(&mut s, &mut h, i, notif("default", "x")), EnqueueOutcome::Posted { .. }));
    }
}

#[test]
fn completed_progress_update_passes_the_rate_limiter() {
    let (mut s, mut h) = setup();
    let mut n = notif("low", "dl");
    n.progress = Some(Progress { max: 100, value: 0, indeterminate: false });
    post(&mut s, &mut h, 1, n.clone());
    for v in 1..40 {
        h.advance(5);
        n.progress = Some(Progress { max: 100, value: v, indeterminate: false });
        post(&mut s, &mut h, 1, n.clone());
    }
    // the progress is "complete" now: state changes ONGOING -> COMPLETE, so it is not shed
    h.advance(5);
    n.progress = Some(Progress { max: 100, value: 100, indeterminate: false });
    assert!(matches!(post(&mut s, &mut h, 1, n.clone()), EnqueueOutcome::Posted { .. }));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().data.progress.unwrap().value, 100);
}

#[test]
fn old_when_is_dropped() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "old");
    n.has_app_provided_when = true;
    n.when_ms = h.wall - NOTIFICATION_MAX_AGE_AT_POST_MS - 1;
    assert_eq!(post(&mut s, &mut h, 1, n.clone()), EnqueueOutcome::Dropped(DropReason::TooOld));
    n.when_ms = h.wall - NOTIFICATION_MAX_AGE_AT_POST_MS + 1000;
    assert!(matches!(post(&mut s, &mut h, 1, n), EnqueueOutcome::Posted { .. }));
}

#[test]
fn immutable_pending_intent_with_remote_input_is_rejected() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "reply");
    n.actions.push(ActionData {
        title: "Reply".into(),
        intent: Some(PendingIntentRef { handle: 5, immutable: true }),
        remote_inputs: vec![RemoteInputData { result_key: "r".into(), allow_free_form: true, ..Default::default() }],
        ..Default::default()
    });
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(n.clone()), 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(e.message, format!("{} Not posted. PendingIntents attached to actions with remote inputs must be mutable", key_of(1)));
    // a mutable one is fine, and an immutable action without remote input too
    n.actions[0].intent = Some(PendingIntentRef { handle: 5, immutable: false });
    assert!(matches!(post(&mut s, &mut h, 1, n), EnqueueOutcome::Posted { .. }));
    let mut plain = notif("default", "plain");
    plain.actions.push(ActionData { title: "Open".into(), intent: Some(PendingIntentRef { handle: 6, immutable: true }), ..Default::default() });
    assert!(matches!(post(&mut s, &mut h, 2, plain), EnqueueOutcome::Posted { .. }));
}

#[test]
fn immutable_bubble_intent_is_rejected() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "bubble");
    n.bubble = Some(BubbleData { intent: Some(PendingIntentRef { handle: 1, immutable: true }), flags: 0, shortcut_id: None });
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(n), 0).unwrap_err();
    assert_eq!(e.message, format!("{} Not posted. PendingIntents attached to bubbles must be mutable", key_of(1)));
}

#[test]
fn call_style_requires_fgs_or_full_screen_intent() {
    let (mut s, mut h) = setup();
    let mut n = notif("high", "call");
    n.style = StyleKind::Call;
    n.call = Some(CallData { call_type: CallType::Incoming, person_name: Some("Bob".into()), ..Default::default() });
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(n.clone()), 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    assert_eq!(
        e.message,
        format!("{} Not posted. CallStyle notifications must be for a foreground service or user initated job or use a fullScreenIntent.", key_of(1))
    );
    // with a full screen intent (and the permission) it posts
    h.grant(APP_A_UID, PERM_USE_FULL_SCREEN_INTENT);
    n.full_screen_intent = Some(PendingIntentRef { handle: 9, immutable: false });
    assert!(matches!(post(&mut s, &mut h, 1, n.clone()), EnqueueOutcome::Posted { .. }));
    // or as a foreground service
    let mut fgs = notif("high", "call2");
    fgs.style = StyleKind::Call;
    fgs.flags |= FLAG_FOREGROUND_SERVICE;
    assert!(matches!(post(&mut s, &mut h, 2, fgs), EnqueueOutcome::Posted { .. }));
}

#[test]
fn full_screen_intent_without_permission_becomes_content_intent() {
    let (mut s, mut h) = setup();
    h.requested_perms.insert(("com.a".into(), PERM_USE_FULL_SCREEN_INTENT.into()));
    let mut n = notif("high", "alarm");
    n.full_screen_intent = Some(PendingIntentRef { handle: 9, immutable: false });
    post(&mut s, &mut h, 1, n);
    let shell = s.get_notification(&key_of(1)).unwrap();
    assert!(shell.data.full_screen_intent.is_none());
    assert_eq!(shell.data.content_intent, Some(PendingIntentRef { handle: 9, immutable: false }));
    assert_ne!(shell.flags & FLAG_FSI_REQUESTED_BUT_DENIED, 0);
    // with the permission it is kept
    h.grant(APP_A_UID, PERM_USE_FULL_SCREEN_INTENT);
    let mut n2 = notif("high", "alarm2");
    n2.full_screen_intent = Some(PendingIntentRef { handle: 10, immutable: false });
    post(&mut s, &mut h, 2, n2);
    assert!(s.get_notification(&key_of(2)).unwrap().data.full_screen_intent.is_some());
}

#[test]
fn instant_apps_cannot_create_notifications() {
    let (mut s, mut h) = setup();
    h.packages.get_mut(&("com.a".to_string(), 0)).unwrap().is_instant_app = true;
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(notif("default", "x")), 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Instant app com.a cannot create notifications");
}

#[test]
fn other_user_needs_interact_across_users() {
    let (mut s, mut h) = setup();
    let e = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(notif("default", "x")), 10).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert!(e.message.starts_with("Permission Denial: enqueueNotification from pid=100, uid=10001 requires"));
}

#[test]
fn fgs_flag_handling() {
    let (mut s, mut h) = setup();
    // posted with the flag and the activity manager says it is the FGS notification
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE | FLAG_AUTO_CANCEL;
    post(&mut s, &mut h, 1, n.clone());
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert_ne!(sh.flags & FLAG_FOREGROUND_SERVICE, 0);
    assert_ne!(sh.flags & FLAG_NO_CLEAR, 0, "FGS notifications get NO_CLEAR");
    assert_eq!(sh.flags & FLAG_AUTO_CANCEL, 0, "AUTO_CANCEL stripped from FGS notifications");
    assert!(!sh.clearable && sh.is_foreground_service);
    // policy says it is not (or no longer) a foreground service: flag stripped
    h.fgs_policy.insert(("com.a".into(), 2), FgsPolicy::NotForegroundService);
    post(&mut s, &mut h, 2, n);
    let sh = s.get_notification(&key_of(2)).unwrap();
    assert_eq!(sh.flags & FLAG_FOREGROUND_SERVICE, 0);
    assert_eq!(sh.flags & FLAG_NO_CLEAR, 0);
    assert_ne!(sh.flags & FLAG_AUTO_CANCEL, 0);
}

#[test]
fn fgs_update_only_policy_ignores_unshown_notifications() {
    let (mut s, mut h) = setup();
    h.fgs_policy.insert(("com.a".into(), 1), FgsPolicy::UpdateOnly);
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE;
    assert_eq!(post(&mut s, &mut h, 1, n.clone()), EnqueueOutcome::Dropped(DropReason::UpdateOnlyNotShown));
    h.fgs_policy.insert(("com.a".into(), 1), FgsPolicy::ShowImmediately);
    post(&mut s, &mut h, 1, n.clone());
    h.fgs_policy.insert(("com.a".into(), 1), FgsPolicy::UpdateOnly);
    assert!(matches!(post(&mut s, &mut h, 1, n), EnqueueOutcome::Posted { updated: true, .. }));
}

#[test]
fn fgs_flag_survives_a_plain_update() {
    let (mut s, mut h) = setup();
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 1, n);
    // the app updates without the flag; the policy says the service still runs
    h.fgs_policy.insert(("com.a".into(), 1), FgsPolicy::ShowImmediately);
    post(&mut s, &mut h, 1, notif("low", "still fgs"));
    assert!(s.get_notification(&key_of(1)).unwrap().is_foreground_service);
}

#[test]
fn fgs_notification_cannot_be_cancelled_by_the_app_but_by_the_system() {
    let (mut s, mut h) = setup();
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 1, n);
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    s.cancel_all_notifications(&mut h, APP_A, "com.a", 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    // the service stops: the flag goes, the app can cancel
    s.remove_foreground_service_flag(&mut h, SYSTEM, "com.a", 1, 0).unwrap();
    assert!(!s.get_notification(&key_of(1)).unwrap().is_foreground_service);
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(s.posted_keys().is_empty());
}

#[test]
fn system_can_cancel_fgs_notification_directly() {
    let (mut s, mut h) = setup();
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 1, n);
    // e.g. the app's data is cleared: nothing is spared
    s.clear_data(&mut h, SYSTEM, "com.a", APP_A_UID).unwrap();
    assert!(s.posted_keys().is_empty());
}

#[test]
fn running_foreground_service_notification_is_protected_even_without_the_flag() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "plain"));
    h.fgs_running.insert(("com.a".into(), 1));
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    h.fgs_running.clear();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(s.posted_keys().is_empty());
}

#[test]
fn fgs_notification_posted_by_the_activity_manager() {
    let (mut s, mut h) = setup();
    let mut n = notif("low", "fgs");
    n.flags = FLAG_FOREGROUND_SERVICE;
    let o = s
        .enqueue_notification_from_foreground_service(&mut h, "com.a", "com.a", APP_A_UID, 100, None, 4, n, 0)
        .unwrap();
    assert!(matches!(o, EnqueueOutcome::Posted { .. }));
    assert!(s.get_notification(&key_of(4)).unwrap().is_foreground_service);
}

#[test]
fn ongoing_media_gets_no_dismiss_and_modern_media_no_clear() {
    let (mut s, mut h) = setup();
    h.packages.get_mut(&("com.a".to_string(), 0)).unwrap().target_sdk = 35;
    let mut n = notif("low", "song");
    n.style = StyleKind::Media;
    n.media = Some(MediaData { session_token: Some(BlobRef(1)), compact_view_actions: vec![] });
    n.flags = FLAG_ONGOING_EVENT;
    post(&mut s, &mut h, 1, n.clone());
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert_ne!(sh.flags & FLAG_NO_DISMISS, 0);
    assert_ne!(sh.flags & FLAG_NO_CLEAR, 0, "target >= 35 media notifications are not clearable");
    // user swipes it: NO_DISMISS wins
    s.notification_cleared(&mut h, SHELL, &key_of(1), false).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
    // an ongoing non-media notification does not get NO_DISMISS (it is dismissible by the user)
    let mut plain = notif("low", "plain");
    plain.flags = FLAG_ONGOING_EVENT;
    post(&mut s, &mut h, 2, plain);
    assert_eq!(s.get_notification(&key_of(2)).unwrap().flags & FLAG_NO_DISMISS, 0);
    s.notification_cleared(&mut h, SHELL, &key_of(2), false).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(1)]);
}

#[test]
fn default_timeout_is_three_days_and_spares_fgs() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    let mut fgs = notif("low", "fgs");
    fgs.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 2, fgs);
    let mut short = notif("default", "short");
    short.timeout_after_ms = 5_000;
    post(&mut s, &mut h, 3, short);
    h.take();
    h.advance(4_000);
    s.tick(&mut h);
    assert_eq!(s.posted_keys().len(), 3);
    h.advance(1_001);
    s.tick(&mut h);
    assert!(s.get_notification(&key_of(3)).is_none());
    assert_eq!(removed_events(&h), vec![(key_of(3), REASON_TIMEOUT)]);
    h.advance(NOTIFICATION_TTL_MS);
    s.tick(&mut h);
    assert_eq!(s.posted_keys(), vec![key_of(2)], "only the foreground service notification stays");
}

#[test]
fn cancel_by_app_removes_with_reason_and_no_delete_intent() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "x");
    n.delete_intent = Some(PendingIntentRef { handle: 11, immutable: true });
    post(&mut s, &mut h, 1, n);
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(removed_events(&h), vec![(key_of(1), REASON_APP_CANCEL)]);
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::SendPendingIntent { .. })), "app cancel does not fire the delete intent");
    // cancelling again is a no-op, not an error
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.removals().len(), 1);
}

#[test]
fn cancel_all_notifications_of_the_app_only() {
    let (mut s, mut h) = setup();
    create_channels(&mut s, &mut h, APP_B, "com.b");
    for i in 0..3 {
        post(&mut s, &mut h, i, notif("default", "a"));
    }
    s.enqueue_notification_with_tag(&mut h, APP_B, Some("com.b"), Some("com.b"), None, 1, Some(notif("default", "b")), 0).unwrap();
    h.take();
    s.cancel_all_notifications(&mut h, APP_A, "com.a", 0).unwrap();
    assert_eq!(s.posted_keys(), vec!["0|com.b|1|null|10002".to_string()]);
    let reasons: Vec<_> = removed_events(&h).into_iter().map(|(_, r)| r).collect();
    assert_eq!(reasons, vec![REASON_APP_CANCEL_ALL; 3]);
    let e = s.cancel_all_notifications(&mut h, APP_B, "com.a", 0).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Package com.a is not owned by uid 10002");
}

#[test]
fn user_dismissal_sends_delete_intent() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "x");
    n.delete_intent = Some(PendingIntentRef { handle: 11, immutable: true });
    post(&mut s, &mut h, 1, n);
    h.take();
    s.notification_cleared(&mut h, SHELL, &key_of(1), false).unwrap();
    assert!(s.posted_keys().is_empty());
    assert!(h.effects.contains(&Effect::SendPendingIntent {
        intent: PendingIntentRef { handle: 11, immutable: true },
        package: "com.a".into(),
        kind: IntentKind::Delete
    }));
    assert_eq!(removed_events(&h), vec![(key_of(1), REASON_CANCEL)]);
}

#[test]
fn click_cancels_only_auto_cancel_notifications() {
    let (mut s, mut h) = setup();
    let mut ac = notif("default", "auto");
    ac.flags = FLAG_AUTO_CANCEL;
    post(&mut s, &mut h, 1, ac);
    post(&mut s, &mut h, 2, notif("default", "sticky"));
    let mut fgs = notif("low", "fgs");
    fgs.flags = FLAG_FOREGROUND_SERVICE | FLAG_AUTO_CANCEL;
    post(&mut s, &mut h, 3, fgs);
    h.take();
    s.notification_clicked(&mut h, SHELL, &key_of(1)).unwrap();
    s.notification_clicked(&mut h, SHELL, &key_of(2)).unwrap();
    s.notification_clicked(&mut h, SHELL, &key_of(3)).unwrap();
    assert_eq!(s.posted_keys().len(), 2);
    assert_eq!(removed_events(&h), vec![(key_of(1), REASON_CLICK)]);
    assert_eq!(s.package_counters("com.a").num_clicked, 3);
}

#[test]
fn shell_calls_require_system_ui_permission() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    let e = s.notification_cleared(&mut h, APP_B, &key_of(1), false).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "onNotificationClear: uid 10002 does not have android.permission.STATUS_BAR_SERVICE.");
    assert!(s.notification_clicked(&mut h, APP_B, &key_of(1)).is_err());
    assert!(s.clear_all(&mut h, APP_B, 0).is_err());
}

#[test]
fn clear_all_skips_ongoing_and_no_clear() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "plain"));
    let mut ongoing = notif("default", "ongoing");
    ongoing.flags = FLAG_ONGOING_EVENT;
    post(&mut s, &mut h, 2, ongoing);
    let mut noclear = notif("default", "noclear");
    noclear.flags = FLAG_NO_CLEAR;
    post(&mut s, &mut h, 3, noclear);
    h.take();
    s.clear_all(&mut h, SHELL, 0).unwrap();
    assert_eq!(s.posted_keys().len(), 2);
    assert_eq!(removed_events(&h), vec![(key_of(1), REASON_CANCEL_ALL)]);
}

#[test]
fn app_notifications_are_removed_when_the_package_is_banned() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    post(&mut s, &mut h, 2, notif("default", "y"));
    h.take();
    s.set_notifications_enabled_for_package(&mut h, SHELL, "com.a", APP_A_UID, false).unwrap();
    assert!(h.effects.contains(&Effect::SetNotificationPermission { package: "com.a".into(), user_id: 0, granted: false, user_set: true }));
    assert!(h.effects.contains(&Effect::Broadcast(Broadcast::AppBlockStateChanged { package: "com.a".into(), user_id: 0, blocked: true })));
    // the permission service applies it and tells us
    h.post_perm.insert(APP_A_UID, PermissionState::DeniedByUser);
    s.on_notification_permission_changed(&mut h, "com.a", 0);
    assert!(s.posted_keys().is_empty());
    let reasons: Vec<_> = removed_events(&h).into_iter().map(|(_, r)| r).collect();
    assert_eq!(reasons, vec![REASON_PACKAGE_BANNED; 2]);
}

#[test]
fn setting_enabled_state_requires_system_ui() {
    let (mut s, mut h) = setup();
    let e = s.set_notifications_enabled_for_package(&mut h, APP_A, "com.a", APP_A_UID, false).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert!(s.are_notifications_enabled(&h, APP_A, "com.a").unwrap());
    h.post_perm.insert(APP_A_UID, PermissionState::DeniedByUser);
    assert!(!s.are_notifications_enabled(&h, APP_A, "com.a").unwrap());
    // another app cannot ask about it
    assert!(s.are_notifications_enabled_for_package(&h, APP_B, "com.a", APP_A_UID).is_err());
    assert!(s.are_notifications_enabled_for_package(&h, SHELL, "com.a", APP_A_UID).is_ok());
}

#[test]
fn package_removal_cancels_everything_and_forgets_settings() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    h.take();
    s.on_package_removed(&mut h, "com.a", APP_A_UID, 0);
    assert!(s.posted_keys().is_empty());
    assert_eq!(removed_events(&h), vec![(key_of(1), REASON_PACKAGE_CHANGED)]);
    let chans = s.get_notification_channels_for_package(&mut h, SHELL, "com.a", APP_A_UID, false).unwrap();
    assert!(chans.is_empty(), "settings forgotten: {chans:?}");
}

#[test]
fn a_force_stopped_package_loses_its_notifications_but_keeps_its_settings() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    post(&mut s, &mut h, 2, notif("default", "y"));
    h.take();
    s.on_package_restarted(&mut h, "com.a", 0);
    assert!(s.posted_keys().is_empty());
    assert_eq!(removed_events(&h).len(), 2);
    assert!(removed_events(&h).iter().all(|(_, r)| *r == REASON_PACKAGE_CHANGED));
    let chans = s.get_notification_channels_for_package(&mut h, SHELL, "com.a", APP_A_UID, false).unwrap();
    assert!(!chans.is_empty(), "the channels stay: {chans:?}");
}

#[test]
fn clear_data_requires_system_and_drops_notifications() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    assert!(s.clear_data(&mut h, APP_A, "com.a", APP_A_UID).is_err());
    s.clear_data(&mut h, SYSTEM, "com.a", APP_A_UID).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(s.removals()[0].reason, REASON_CLEAR_DATA);
}

#[test]
fn get_app_active_notifications_is_scoped_to_the_app() {
    let (mut s, mut h) = setup();
    create_channels(&mut s, &mut h, APP_B, "com.b");
    post(&mut s, &mut h, 1, notif("default", "a"));
    s.enqueue_notification_with_tag(&mut h, APP_B, Some("com.b"), Some("com.b"), None, 1, Some(notif("default", "b")), 0).unwrap();
    let a = s.get_app_active_notifications(&h, APP_A, "com.a", 0).unwrap();
    assert_eq!(arc_keys(&a), vec![key_of(1)]);
    assert!(s.get_app_active_notifications(&h, APP_A, "com.b", 0).is_err());
}

#[test]
fn custom_views_extras_and_blobs_arrive_intact() {
    let (mut s, mut h) = setup();
    let mut n = notif("default", "rich");
    n.extras = Some(BlobRef(99));
    n.custom_views.big = true;
    n.style = StyleKind::BigText;
    n.big_text = Some("a long text".into());
    n.people = vec!["content://contacts/1".into()];
    n.color = 0xff00ff00u32 as i32;
    n.category = Some(CATEGORY_MESSAGE.into());
    n.group = None;
    post(&mut s, &mut h, 1, n.clone());
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert_eq!(sh.data.parcel, Some(BlobRef(7)));
    assert_eq!(sh.data.extras, Some(BlobRef(99)));
    assert!(sh.data.contains_custom_views());
    assert_eq!(sh.people, n.people);
    assert_eq!(sh.color, n.color);
    assert_eq!(sh.category.as_deref(), Some("msg"));
    assert_eq!(sh.data.big_text.as_deref(), Some("a long text"));
}

#[test]
fn style_detection_from_template_class() {
    assert_eq!(StyleKind::from_template(None), StyleKind::None);
    assert_eq!(StyleKind::from_template(Some("android.app.Notification$BigTextStyle")), StyleKind::BigText);
    assert_eq!(StyleKind::from_template(Some("android.app.Notification$MessagingStyle")), StyleKind::Messaging);
    assert_eq!(StyleKind::from_template(Some("android.app.Notification$CallStyle")), StyleKind::Call);
    assert_eq!(StyleKind::from_template(Some("android.app.Notification$DecoratedMediaCustomViewStyle")), StyleKind::DecoratedMediaCustomView);
    assert_eq!(StyleKind::from_template(Some("com.x.MyStyle")), StyleKind::Other("com.x.MyStyle".into()));
    let mut n = notif("c", "t");
    n.style = StyleKind::DecoratedMediaCustomView;
    assert!(!n.is_media_notification(), "needs a session token");
    n.media = Some(MediaData { session_token: Some(BlobRef(1)), compact_view_actions: vec![] });
    assert!(n.is_media_notification());
    assert!(n.is_custom_notification());
}

#[test]
fn progress_helpers_match_notification_java() {
    let mut n = notif("c", "t");
    assert_eq!(n.progress_state(), 0);
    n.progress = Some(Progress { max: 0, value: 0, indeterminate: false });
    assert_eq!(n.progress_state(), 0);
    assert!(!n.has_completed_progress());
    n.progress = Some(Progress { max: 0, value: 0, indeterminate: true });
    assert_eq!(n.progress_state(), 1);
    n.progress = Some(Progress { max: 10, value: 4, indeterminate: false });
    assert_eq!(n.progress_state(), 1);
    n.progress = Some(Progress { max: 10, value: 10, indeterminate: false });
    assert_eq!(n.progress_state(), 2);
    assert!(n.has_completed_progress());
}

#[test]
fn restoring_a_deleted_conversation_channel_on_post() {
    let (mut s, mut h) = setup();
    let parent = NotificationChannel::new("msgs", "Messages", IMPORTANCE_HIGH);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![parent.clone()]).unwrap();
    s.create_conversation_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, parent.clone(), "conv1").unwrap();
    let cid = s
        .get_conversation_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "msgs", false, Some("conv1"))
        .unwrap()
        .unwrap()
        .id;
    // delete it, then post with the shortcut id: it comes back
    s.delete_notification_channel(&mut h, APP_A, "com.a", &cid).unwrap();
    let mut n = notif("msgs", "hi");
    n.shortcut_id = Some("conv1".into());
    post(&mut s, &mut h, 1, n);
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert_eq!(sh.channel_id, cid);
    // without the shortcut it posts to the parent
    post(&mut s, &mut h, 2, notif("msgs", "hi"));
    assert_eq!(s.get_notification(&key_of(2)).unwrap().channel_id, "msgs");
}

#[test]
fn listener_packages_are_not_rate_or_count_limited() {
    // a registered listener's own notifications skip the quotas (isNotificationFromListener)
    let (mut s, mut h) = setup();
    h.add_app("rubisco.shell", SHELL.uid, 34);
    let shell_caller = Caller::new(SHELL.uid, 2);
    s.create_notification_channels(&mut h, shell_caller, "rubisco.shell", vec![NotificationChannel::new("c", "C", IMPORTANCE_LOW)]).unwrap();
    for i in 0..60 {
        let r = s
            .enqueue_notification_with_tag(&mut h, shell_caller, Some("rubisco.shell"), Some("rubisco.shell"), None, i, Some(notif("c", "x")), 0)
            .unwrap();
        assert!(matches!(r, EnqueueOutcome::Posted { .. }), "post {i}: {r:?}");
    }
}
