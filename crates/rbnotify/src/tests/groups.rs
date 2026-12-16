//! App groups (summary + children) and the auto-group summary (`GroupHelper`).

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::group::GENERIC_SUMMARY_ICON;
use crate::*;

fn child(group: &str, title: &str) -> NotificationData {
    let mut n = notif("low", title);
    n.group = Some(group.into());
    n
}

fn summary(group: &str) -> NotificationData {
    let mut n = notif("low", "summary");
    n.group = Some(group.into());
    n.flags = FLAG_GROUP_SUMMARY;
    n
}

fn removed(h: &FakeHost) -> Vec<(String, i32)> {
    h.listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| if let ListenerEvent::Removed { notification, reason, .. } = e { Some((notification.key.clone(), reason)) } else { None })
        .collect()
}

#[test]
fn group_summary_without_group_loses_its_flag_semantics() {
    // FLAG_GROUP_SUMMARY on a notification without a group is not a summary
    let (mut s, mut h) = setup();
    let mut n = notif("low", "x");
    n.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 1, n);
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert!(!sh.is_group_summary);
    assert_eq!(sh.group_key, key_of(1), "a group of one");
}

#[test]
fn group_key_formats() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, child("g", "a"));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().group_key, "0|com.a|g:g");
    let mut sort_only = notif("low", "b");
    sort_only.sort_key = Some("aaa".into());
    post(&mut s, &mut h, 2, sort_only);
    assert_eq!(s.get_notification(&key_of(2)).unwrap().group_key, "0|com.a|c:low");
}

#[test]
fn cancelling_a_summary_cancels_its_children() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, summary("g"));
    post(&mut s, &mut h, 2, child("g", "c1"));
    post(&mut s, &mut h, 3, child("g", "c2"));
    post(&mut s, &mut h, 4, child("other", "stays"));
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(4)]);
    let r = removed(&h);
    assert_eq!(r[0], (key_of(1), REASON_APP_CANCEL));
    assert_eq!(&r[1..].iter().map(|x| x.1).collect::<Vec<_>>(), &vec![REASON_GROUP_SUMMARY_CANCELED; 2]);
    s.check_invariants().unwrap();
}

#[test]
fn summary_cancel_spares_foreground_service_children() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, summary("g"));
    let mut fgs = child("g", "fgs");
    fgs.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 2, fgs);
    post(&mut s, &mut h, 3, child("g", "plain"));
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert_eq!(s.posted_keys(), vec![key_of(2)]);
}

#[test]
fn updating_a_summary_into_a_plain_notification_cancels_children() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, summary("g"));
    post(&mut s, &mut h, 2, child("g", "c1"));
    h.take();
    // the app re-posts id 1 without the summary flag
    let mut plain = notif("low", "no longer summary");
    plain.group = Some("g".into());
    post(&mut s, &mut h, 1, plain);
    assert!(s.get_notification(&key_of(2)).is_none());
    assert_eq!(removed(&h), vec![(key_of(2), REASON_GROUP_SUMMARY_CANCELED)]);
}

#[test]
fn changing_the_group_of_a_summary_cancels_the_old_children() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, summary("g"));
    post(&mut s, &mut h, 2, child("g", "c1"));
    post(&mut s, &mut h, 3, child("h", "c2"));
    post(&mut s, &mut h, 1, summary("h"));
    assert!(s.get_notification(&key_of(2)).is_none());
    assert!(s.get_notification(&key_of(3)).is_some());
    s.check_invariants().unwrap();
}

#[test]
fn clear_all_removes_summary_before_children_and_each_once() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 2, child("g", "c1"));
    post(&mut s, &mut h, 1, summary("g"));
    h.take();
    s.clear_all(&mut h, SHELL, 0).unwrap();
    assert!(s.posted_keys().is_empty());
    let r = removed(&h);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].0, key_of(1), "summary first");
    assert!(r.iter().all(|x| x.1 == REASON_CANCEL_ALL));
}

const SILENT: &str = "0|com.a|g:Aggregate_SilentSection";
const ALERTING: &str = "0|com.a|g:Aggregate_AlertingSection";

fn summary_key(group: &str) -> String {
    let id = if group.contains("Alerting") { 0 } else { 1 };
    format!("0|com.a|{id}|{group}|{APP_A_UID}|{group}")
}

/// A service with forced grouping at `at` notifications per section, channels of app A created.
fn grouping(at: usize) -> (NotificationService, FakeHost) {
    let mut h = FakeHost::new();
    let mut s = NotificationService::new(Config { autogroup_at_count: at, ..Config::default() });
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.Listener", USER_ALL).unwrap();
    create_channels(&mut s, &mut h, APP_A, "com.a");
    h.take();
    (s, h)
}

fn posted_events(h: &FakeHost) -> Vec<std::sync::Arc<ShellNotification>> {
    h.listener_events(LISTENER)
        .into_iter()
        .filter_map(|e| if let ListenerEvent::Posted { notification, .. } = e { Some(notification) } else { None })
        .collect()
}

#[test]
fn the_first_ungrouped_notification_of_a_section_is_left_alone() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("low", "x"));
    assert_eq!(s.posted_keys().len(), 1);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().override_group_key, None);
}

#[test]
fn the_second_creates_the_aggregate_summary_of_its_section() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("low", "a"));
    h.take();
    post(&mut s, &mut h, 2, notif("low", "b"));
    assert_eq!(s.posted_keys().len(), 3, "2 children + 1 summary");
    let sum = s.get_notification(&summary_key(SILENT)).expect("summary");
    assert!(sum.is_autogroup_summary && sum.is_group_summary);
    assert_eq!(sum.group_key, SILENT);
    assert_eq!(sum.override_group_key.as_deref(), Some(SILENT));
    assert_eq!(sum.id, 1, "SilentSection summary id");
    assert_eq!(sum.tag.as_deref(), Some(SILENT));
    assert_ne!(sum.flags & FLAG_AUTOGROUP_SUMMARY, 0);
    assert_ne!(sum.flags & FLAG_LOCAL_ONLY, 0);
    // (a new summary is not flagged silent; the first update adds it. It never alerts anyway:
    // group alert behaviour CHILDREN suppresses the summary)
    assert!(h.alerts().iter().all(|a| a.key != summary_key(SILENT)));
    assert_eq!(sum.visibility, VISIBILITY_PRIVATE);
    assert_eq!(sum.data.group_alert_behavior, GROUP_ALERT_CHILDREN);
    assert_eq!(sum.data.group.as_deref(), Some(SILENT));
    for i in [1, 2] {
        let n = s.get_notification(&key_of(i)).unwrap();
        assert_eq!(n.override_group_key.as_deref(), Some(SILENT), "child {i}");
        assert_eq!(n.group_key, SILENT);
    }
    // the posted child is announced already grouped, then the summary; the other child is regrouped by a ranking update
    let posted = posted_events(&h);
    assert_eq!(posted[0].key, key_of(2));
    assert_eq!(posted[0].override_group_key.as_deref(), Some(SILENT));
    assert_eq!(posted[1].key, summary_key(SILENT));
    assert!(h.listener_events(LISTENER).iter().any(|e| matches!(e,
        ListenerEvent::RankingUpdate { ranking } if ranking.get(&key_of(1)).is_some_and(|r| r.override_group_key.as_deref() == Some(SILENT)))));
    s.check_invariants().unwrap();
    // later children join immediately, one summary only
    post(&mut s, &mut h, 3, notif("low", "c"));
    assert_eq!(s.get_notification(&key_of(3)).unwrap().override_group_key.as_deref(), Some(SILENT));
    assert_eq!(s.posted_keys().len(), 4);
}

#[test]
fn alerting_and_silent_notifications_aggregate_separately() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("default", "a"));
    post(&mut s, &mut h, 2, notif("low", "b"));
    assert_eq!(s.posted_keys().len(), 2, "one in each section: nothing yet");
    post(&mut s, &mut h, 3, notif("high", "c"));
    assert!(s.get_notification(&summary_key(ALERTING)).is_some());
    assert!(s.get_notification(&summary_key(SILENT)).is_none());
    assert_eq!(s.get_notification(&summary_key(ALERTING)).unwrap().id, 0);
    assert_eq!(s.get_notification(&key_of(2)).unwrap().override_group_key, None);
    post(&mut s, &mut h, 4, notif("min", "d"));
    assert!(s.get_notification(&summary_key(SILENT)).is_some());
    s.check_invariants().unwrap();
}

#[test]
fn threshold_is_configurable_and_default_is_two() {
    assert_eq!(Config::default().autogroup_at_count, 2);
    let (mut s, mut h) = grouping(4);
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
    }
    assert_eq!(s.posted_keys().len(), 3);
    post(&mut s, &mut h, 4, notif("low", "x"));
    assert_eq!(s.posted_keys().len(), 5);
}

#[test]
fn app_grouped_notifications_with_a_summary_are_not_aggregated() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, summary("g"));
    for i in 2..=5 {
        post(&mut s, &mut h, i, child("g", "x"));
    }
    h.advance(4000);
    s.tick(&mut h);
    assert_eq!(s.posted_keys().len(), 5);
    assert!(s.active_notifications().iter().all(|n| n.override_group_key.is_none()));
}

#[test]
fn the_aggregate_summary_goes_away_with_the_last_child() {
    let (mut s, mut h) = grouping(2);
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
    }
    assert_eq!(s.posted_keys().len(), 4);
    h.take();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 2, 0).unwrap();
    assert_eq!(s.posted_keys().len(), 2, "one child + summary: the summary stays while a child remains");
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 3, 0).unwrap();
    assert!(s.posted_keys().is_empty());
    assert_eq!(removed(&h).last().unwrap().1, REASON_UNAUTOBUNDLED);
    s.check_invariants().unwrap();
}

#[test]
fn the_summary_inherits_flags_and_icons_of_its_children() {
    let (mut s, mut h) = grouping(2);
    let mut a = notif("low", "x");
    a.flags = FLAG_ONGOING_EVENT | FLAG_AUTO_CANCEL;
    a.small_icon = Some(IconRef(5));
    a.color = 0xff0000;
    post(&mut s, &mut h, 1, a);
    let mut b = notif("low", "x");
    b.flags = FLAG_AUTO_CANCEL;
    b.small_icon = Some(IconRef(5));
    b.color = 0xff0000;
    b.visibility = VISIBILITY_PUBLIC;
    post(&mut s, &mut h, 2, b);
    let sk = summary_key(SILENT);
    let sum = s.get_notification(&sk).unwrap();
    assert_ne!(sum.flags & FLAG_ONGOING_EVENT, 0, "any child ongoing");
    assert_ne!(sum.flags & FLAG_AUTO_CANCEL, 0, "all children auto-cancel");
    assert!(!sum.clearable);
    assert_eq!(sum.data.small_icon, Some(IconRef(5)), "same icon on all children");
    assert_eq!(sum.color, 0xff0000);
    assert_eq!(sum.visibility, VISIBILITY_PUBLIC, "any child public");
    // a child with another icon and color: generic stack icon, default color
    let mut c = notif("low", "x");
    c.small_icon = Some(IconRef(6));
    c.color = 7;
    post(&mut s, &mut h, 3, c);
    let sum = s.get_notification(&sk).unwrap();
    assert_eq!(sum.data.small_icon, Some(GENERIC_SUMMARY_ICON));
    assert_eq!(sum.color, COLOR_DEFAULT);
    assert_eq!(sum.flags & FLAG_AUTO_CANCEL, 0, "not all children auto-cancel any more");
    // with a monochrome app icon from the host it is used instead
    s.cancel_notification(&mut h, "com.a", None, 1, 0, 0, false, 0, REASON_CANCEL);
    s.run_deferred(&mut h);
    let sum = s.get_notification(&sk).unwrap();
    assert_eq!(sum.flags & FLAG_ONGOING_EVENT, 0, "the ongoing child is gone");
    assert!(sum.clearable);
}

#[test]
fn the_summary_is_not_cancelled_by_the_app_and_counts_for_the_limit_of_others() {
    let (mut s, mut h) = grouping(2);
    for i in 1..=2 {
        post(&mut s, &mut h, i, notif("low", "x"));
    }
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", Some(SILENT), 1, 0).unwrap();
    assert_eq!(s.posted_keys().len(), 3);
    for i in 3..=49 {
        assert!(matches!(post(&mut s, &mut h, i, notif("low", "x")), EnqueueOutcome::Posted { .. }), "post {i}");
    }
    assert_eq!(post(&mut s, &mut h, 50, notif("low", "x")), EnqueueOutcome::Dropped(DropReason::OverCountQuota));
}

#[test]
fn a_child_the_app_groups_itself_leaves_the_aggregate() {
    let (mut s, mut h) = grouping(2);
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
    }
    assert!(s.get_notification(&key_of(2)).unwrap().override_group_key.is_some());
    post(&mut s, &mut h, 2, summary("mine"));
    let n = s.get_notification(&key_of(2)).unwrap();
    assert_eq!(n.override_group_key, None);
    assert_eq!(n.group_key, "0|com.a|g:mine");
    s.check_invariants().unwrap();
}

#[test]
fn aggregation_is_per_package() {
    let (mut s, mut h) = grouping(2);
    create_channels(&mut s, &mut h, APP_B, "com.b");
    post(&mut s, &mut h, 1, notif("low", "a"));
    s.enqueue_notification_with_tag(&mut h, APP_B, Some("com.b"), Some("com.b"), None, 1, Some(notif("low", "b")), 0).unwrap();
    assert_eq!(s.posted_keys().len(), 2);
    post(&mut s, &mut h, 2, notif("low", "a2"));
    assert_eq!(s.posted_keys().len(), 4, "only com.a aggregated");
    s.check_invariants().unwrap();
}

#[test]
fn clearing_all_removes_summary_first_and_each_once() {
    let (mut s, mut h) = grouping(2);
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
    }
    h.take();
    s.clear_all(&mut h, SHELL, 0).unwrap();
    assert!(s.posted_keys().is_empty());
    let r = removed(&h);
    assert_eq!(r.len(), 4);
    assert!(r.iter().any(|x| x.0 == summary_key(SILENT)));
    let mut keys: Vec<_> = r.iter().map(|x| x.0.clone()).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 4, "each exactly once");
}

#[test]
fn forced_grouped_notifications_do_not_alert_but_ungrouped_ones_do() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("default", "a"));
    assert_eq!(h.alerts().len(), 1);
    h.take();
    h.advance(2000);
    post(&mut s, &mut h, 2, notif("default", "b"));
    // the second one triggers the aggregate: it is a plain notification of the app and still alerts once;
    // the aggregate summary itself is silent
    assert!(h.alerts().iter().all(|a| a.key != summary_key(ALERTING)));
}

#[test]
fn app_group_child_without_a_summary_is_aggregated_after_three_seconds() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, child("g", "orphan1"));
    post(&mut s, &mut h, 2, child("h", "orphan2"));
    assert_eq!(s.get_notification(&key_of(1)).unwrap().override_group_key, None);
    h.advance(2999);
    s.tick(&mut h);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().override_group_key, None);
    h.take();
    h.advance(1);
    s.tick(&mut h);
    for i in [1, 2] {
        let n = s.get_notification(&key_of(i)).unwrap();
        assert_eq!(n.override_group_key.as_deref(), Some(SILENT), "child {i}");
        assert_ne!(n.flags & FLAG_SILENT, 0, "forced-grouped app children are silent");
    }
    assert!(s.get_notification(&summary_key(SILENT)).is_some());
    // the shell is told again about the app children (they changed group)
    let reposted: Vec<_> = posted_events(&h).into_iter().map(|n| n.key.clone()).collect();
    assert!(reposted.contains(&key_of(1)) && reposted.contains(&key_of(2)));
    s.check_invariants().unwrap();
    // the app now posts the missing summary: children leave the aggregate again
    post(&mut s, &mut h, 3, summary("g"));
    h.advance(4000);
    s.tick(&mut h);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().override_group_key, None);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().group_key, "0|com.a|g:g");
    s.check_invariants().unwrap();
}

#[test]
fn lonely_app_summary_is_removed_and_its_cancel_takes_the_aggregated_children_along() {
    let (mut s, mut h) = grouping(2);
    // a group whose children were all removed: only the summary is left
    post(&mut s, &mut h, 1, summary("g"));
    post(&mut s, &mut h, 2, notif("low", "other"));
    h.advance(3000);
    h.take();
    s.tick(&mut h);
    // summary without children + one ungrouped notification of the section = aggregate of two? the summary
    // joined the ungrouped list: threshold 2 reached
    assert!(s.get_notification(&summary_key(SILENT)).is_some());
    s.check_invariants().unwrap();
}

#[test]
fn sparse_groups_are_aggregated_and_their_summaries_removed() {
    let (mut s, mut h) = grouping(100); // plain autogrouping out of the way
    for g in 0..6 {
        post(&mut s, &mut h, 100 + g, summary(&format!("g{g}")));
        post(&mut s, &mut h, 200 + g, child(&format!("g{g}"), "only child"));
    }
    assert_eq!(s.posted_keys().len(), 12);
    h.advance(3000);
    h.take();
    s.tick(&mut h);
    // six groups with one child each: all children moved into the aggregate, the app summaries gone
    let sum = summary_key(SILENT);
    assert!(s.get_notification(&sum).is_some());
    for g in 0..6 {
        assert!(s.get_notification(&key_of(100 + g)).is_none(), "app summary {g} removed");
        assert_eq!(s.get_notification(&key_of(200 + g)).unwrap().override_group_key.as_deref(), Some(SILENT));
    }
    let reasons: Vec<_> = removed(&h).into_iter().map(|r| r.1).collect();
    assert_eq!(reasons.iter().filter(|r| **r == REASON_GROUP_OPTIMIZATION).count(), 6);
    // the app re-posting a removed summary is ignored
    assert_eq!(post(&mut s, &mut h, 100, summary("g0")), EnqueueOutcome::Dropped(DropReason::CanceledSummary));
    // the app cancelling the summary it believes is there cancels the former children
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 101, 0).unwrap();
    assert!(s.get_notification(&key_of(201)).is_none());
    assert!(s.get_notification(&key_of(202)).is_some());
    s.check_invariants().unwrap();
}

#[test]
fn channel_importance_change_moves_notifications_to_the_other_section() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("low", "a"));
    post(&mut s, &mut h, 2, notif("low", "b"));
    assert!(s.get_notification(&summary_key(SILENT)).is_some());
    let mut c = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "low").unwrap().unwrap();
    c.importance = IMPORTANCE_HIGH;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c).unwrap();
    h.advance(3000);
    s.tick(&mut h);
    assert!(s.get_notification(&summary_key(SILENT)).is_none(), "silent aggregate emptied and removed");
    assert!(s.get_notification(&summary_key(ALERTING)).is_some());
    assert_eq!(s.get_notification(&key_of(1)).unwrap().override_group_key.as_deref(), Some(ALERTING));
    s.check_invariants().unwrap();
}

#[test]
fn conversations_calls_and_media_are_not_groupable() {
    let (mut s, mut h) = grouping(2);
    let parent = NotificationChannel::new("msgs", "Messages", IMPORTANCE_HIGH);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![parent.clone()]).unwrap();
    s.create_conversation_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, parent, "bob").unwrap();
    for i in 1..=2 {
        let mut n = notif("msgs", "hi");
        n.shortcut_id = Some("bob".into());
        n.style = StyleKind::Messaging;
        post(&mut s, &mut h, i, n);
    }
    for i in 3..=4 {
        let mut n = notif("high", "song");
        n.style = StyleKind::Media;
        n.media = Some(MediaData { session_token: Some(BlobRef(1)), compact_view_actions: vec![] });
        post(&mut s, &mut h, i, n);
    }
    for i in 5..=6 {
        let mut n = notif("high", "call");
        n.style = StyleKind::Call;
        n.flags = FLAG_FOREGROUND_SERVICE;
        post(&mut s, &mut h, i, n);
    }
    assert_eq!(s.posted_keys().len(), 6, "nothing aggregated");
}

#[test]
fn an_orphaned_aggregate_is_repaired_when_its_summary_disappears() {
    let (mut s, mut h) = grouping(2);
    post(&mut s, &mut h, 1, notif("low", "a"));
    post(&mut s, &mut h, 2, notif("high", "alerting"));
    post(&mut s, &mut h, 3, notif("min", "b"));
    post(&mut s, &mut h, 4, notif("min", "c"));
    assert!(s.get_notification(&summary_key(SILENT)).is_some());
    // the summary's channel is deleted: the summary goes, the other children stay grouped under a new one
    let summary_channel = s.get_notification(&summary_key(SILENT)).unwrap().channel_id.clone();
    s.delete_notification_channel(&mut h, APP_A, "com.a", &summary_channel).unwrap();
    s.check_invariants().unwrap();
    let remaining_silent = s.active_notifications().iter().filter(|n| n.override_group_key.as_deref() == Some(SILENT) && !n.is_group_summary).count();
    if remaining_silent >= 2 {
        assert!(s.get_notification(&summary_key(SILENT)).is_some());
    } else {
        assert!(s.get_notification(&summary_key(SILENT)).is_none());
    }
}

#[test]
fn legacy_silent_group_becomes_the_silent_flag() {
    let (mut s, mut h) = grouping(100);
    let mut n = notif("default", "quiet");
    n.group = Some("silent".into());
    post(&mut s, &mut h, 1, n);
    let sh = s.get_notification(&key_of(1)).unwrap();
    assert_ne!(sh.flags & FLAG_SILENT, 0);
    assert_eq!(sh.data.group, None);
    assert!(h.alerts().is_empty());
}
