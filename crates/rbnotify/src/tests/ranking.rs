//! Ordering (the comparator tiers, group proxies, global sort keys) and ranking snapshots.

use super::fake::*;
use crate::consts::*;
use crate::*;

fn order(s: &NotificationService) -> Vec<String> {
    s.posted_keys()
}

fn ids(s: &NotificationService) -> Vec<i32> {
    s.posted_keys().iter().map(|k| k.split('|').nth(2).unwrap().parse().unwrap()).collect()
}

#[test]
fn newest_first_within_the_same_importance() {
    let (mut s, mut h) = setup();
    for i in 1..=3 {
        post(&mut s, &mut h, i, notif("low", "x"));
        h.advance(1000);
    }
    assert_eq!(ids(&s), vec![3, 2, 1]);
}

#[test]
fn importance_beats_recency() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "old high"));
    h.advance(1000);
    post(&mut s, &mut h, 2, notif("default", "newer default"));
    h.advance(1000);
    post(&mut s, &mut h, 3, notif("low", "newest low"));
    assert_eq!(ids(&s), vec![1, 2, 3]);
    let r = s.ranking_for(LISTENER).unwrap();
    assert_eq!(r.keys(), vec![key_of(1), key_of(2), key_of(3)]);
    assert_eq!(r.rankings.iter().map(|x| x.rank).collect::<Vec<_>>(), vec![0, 1, 2]);
    assert_eq!(r.rankings.iter().map(|x| x.importance).collect::<Vec<_>>(), vec![IMPORTANCE_HIGH, IMPORTANCE_DEFAULT, IMPORTANCE_LOW]);
}

#[test]
fn media_comes_first_then_foreground_service_then_people_then_importance() {
    let (mut s, mut h) = setup();
    h.affinity = 1.0;
    // every notification in its own app group: the autogroup summary stays out of the way
    let single = |mut n: NotificationData, i: i32| {
        n.group = Some(format!("solo{i}"));
        n
    };
    post(&mut s, &mut h, 1, single(notif("high", "plain high"), 1));
    h.advance(1000);
    let mut people = notif("low", "from a contact");
    people.people = vec!["content://contacts/lookup/1".into()];
    post(&mut s, &mut h, 2, single(people, 2));
    h.advance(1000);
    let mut fgs = notif("low", "fgs");
    fgs.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 3, single(fgs, 3));
    h.advance(1000);
    let mut media = notif("low", "song");
    media.style = StyleKind::Media;
    media.media = Some(MediaData { session_token: Some(BlobRef(1)), compact_view_actions: vec![] });
    post(&mut s, &mut h, 4, single(media, 4));
    assert_eq!(ids(&s), vec![4, 3, 2, 1]);
}

#[test]
fn min_importance_fgs_or_media_is_not_promoted() {
    let (mut s, mut h) = setup();
    // a MIN channel fgs notification is bumped to LOW by the service (fgs rule) and so does count
    let mut fgs = notif("min", "fgs");
    fgs.flags = FLAG_FOREGROUND_SERVICE;
    post(&mut s, &mut h, 1, fgs);
    assert_eq!(s.get_notification(&key_of(1)).unwrap().importance, IMPORTANCE_LOW, "FGS notifications on MIN channels are raised to LOW");
    h.advance(1000);
    post(&mut s, &mut h, 2, notif("high", "plain"));
    assert_eq!(ids(&s), vec![1, 2], "foreground service tier outranks importance");
    // media on a MIN channel (user-set min) is ordinary
    let mut c = NotificationChannel::new("minmedia", "MM", IMPORTANCE_MIN);
    c.set_sound(None, USAGE_NOTIFICATION);
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    let mut media = notif("minmedia", "song");
    media.style = StyleKind::Media;
    media.media = Some(MediaData { session_token: Some(BlobRef(1)), compact_view_actions: vec![] });
    h.advance(1000);
    post(&mut s, &mut h, 3, media);
    assert_eq!(ids(&s).last(), Some(&3));
}

#[test]
fn text_change_on_update_moves_notification_to_the_top_but_identical_update_does_not() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "one"));
    h.advance(1000);
    post(&mut s, &mut h, 2, notif("low", "two"));
    assert_eq!(ids(&s), vec![2, 1]);
    h.advance(1000);
    // identical content: ranking time unchanged (stability), stays below
    post(&mut s, &mut h, 1, notif("low", "one"));
    assert_eq!(ids(&s), vec![2, 1]);
    h.advance(1000);
    // new title: visually interruptive, ranking time reset
    post(&mut s, &mut h, 1, notif("low", "one changed"));
    assert_eq!(ids(&s), vec![1, 2]);
}

#[test]
fn app_provided_when_is_the_ranking_time_unless_in_the_future() {
    let (mut s, mut h) = setup();
    let mut a = notif("low", "a");
    a.has_app_provided_when = true;
    a.when_ms = h.wall - 10_000;
    post(&mut s, &mut h, 1, a);
    h.advance(1);
    post(&mut s, &mut h, 2, notif("low", "b")); // post time = now
    h.advance(1);
    let mut c = notif("low", "c");
    c.has_app_provided_when = true;
    c.when_ms = h.wall + 3_600_000; // in the future: use post time
    post(&mut s, &mut h, 3, c);
    assert_eq!(ids(&s), vec![3, 2, 1]);
}

#[test]
fn global_sort_key_format() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("low", "solo"));
    assert_eq!(s.posted[0].global_sort_key, "crtcl=0x0002:intrsv=2:grnk=0x0000:gsmry=1:nsk:rnk=0x0000");
    let mut g = notif("low", "child");
    g.group = Some("g".into());
    g.sort_key = Some("abc".into());
    h.advance(1000);
    post(&mut s, &mut h, 2, g);
    let k = s.posted.iter().find(|r| r.key == key_of(2)).unwrap().global_sort_key.clone();
    assert!(k.ends_with(":gsmry=1:gsk=abc:rnk=0x0000"), "{k}");
    let mut e = notif("low", "empty sort key");
    e.group = Some("g2".into());
    e.sort_key = Some(String::new());
    h.advance(1000);
    post(&mut s, &mut h, 3, e);
    let k = s.posted.iter().find(|r| r.key == key_of(3)).unwrap().global_sort_key.clone();
    assert!(k.contains(":gsmry=1:esk:rnk="), "{k}");
}

#[test]
fn group_members_stay_together_ranked_by_their_best_child_with_summary_first() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("high", "solo high"));
    h.advance(1000);
    // group g: a summary and two low children; group h: one default child
    let mut sum = notif("low", "summary");
    sum.group = Some("g".into());
    sum.flags = FLAG_GROUP_SUMMARY;
    post(&mut s, &mut h, 2, sum);
    h.advance(1000);
    let mut c1 = notif("low", "c1");
    c1.group = Some("g".into());
    post(&mut s, &mut h, 3, c1);
    h.advance(1000);
    let mut c2 = notif("low", "c2");
    c2.group = Some("g".into());
    post(&mut s, &mut h, 4, c2);
    h.advance(1000);
    let mut d = notif("default", "d");
    d.group = Some("h".into());
    post(&mut s, &mut h, 5, d);
    // solo high, then group h (default), then group g (low): summary first inside the group, then
    // children newest first
    assert_eq!(ids(&s), vec![1, 5, 2, 4, 3]);
    s.check_invariants().unwrap();
}

#[test]
fn group_children_ordered_by_sort_key_with_missing_key_last() {
    let (mut s, mut h) = setup();
    let mk = |sk: Option<&str>, t: &str| {
        let mut n = notif("low", t);
        n.group = Some("g".into());
        n.sort_key = sk.map(str::to_string);
        n
    };
    post(&mut s, &mut h, 1, mk(None, "none"));
    h.advance(10);
    post(&mut s, &mut h, 2, mk(Some("b"), "b"));
    h.advance(10);
    post(&mut s, &mut h, 3, mk(Some("a"), "a"));
    h.advance(10);
    post(&mut s, &mut h, 4, mk(Some(""), "empty"));
    assert_eq!(ids(&s), vec![4, 3, 2, 1], "empty < a < b < no sort key");
}

#[test]
fn time_ranking_mode_ignores_importance() {
    let mut h = FakeHost::new();
    let mut s = NotificationService::new(Config { ranking_mode: RankingMode::Time, ..Config::default() });
    create_channels(&mut s, &mut h, APP_A, "com.a");
    post(&mut s, &mut h, 1, notif("high", "old high"));
    h.advance(1000);
    post(&mut s, &mut h, 2, notif("low", "new low"));
    assert_eq!(ids(&s), vec![2, 1]);
}

#[test]
fn ranking_fields_reflect_the_record() {
    let (mut s, mut h) = setup();
    let mut c = NotificationChannel::new("conv", "Conv", IMPORTANCE_HIGH);
    c.lockscreen_visibility = VISIBILITY_PRIVATE;
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    let mut n = notif("conv", "x");
    n.group = Some("g".into());
    post(&mut s, &mut h, 1, n);
    post(&mut s, &mut h, 2, notif("min", "ambient"));
    let r = s.ranking_for(LISTENER).unwrap();
    let a = r.get(&key_of(1)).unwrap();
    assert_eq!(a.channel.id, "conv");
    assert!(a.can_show_badge);
    assert!(!a.can_bubble);
    assert!(!a.is_ambient());
    assert_eq!(a.importance_explanation.as_deref(), Some("app"));
    assert_eq!(a.user_sentiment, 0);
    assert!(a.override_people.is_empty() && a.snooze_criteria.is_empty() && a.smart_actions.is_empty() && a.smart_replies.is_empty());
    assert_eq!(a.suppressed_visual_effects, 0);
    let m = r.get(&key_of(2)).unwrap();
    assert!(m.is_ambient(), "MIN importance is ambient");
}

#[test]
fn ranking_update_is_per_listener_visible_set() {
    let (mut s, mut h) = setup();
    post(&mut s, &mut h, 1, notif("default", "x"));
    // a third party listener registered for the (only) user sees it too; one registered for another user does not
    h.settings.insert("enabled_notification_listeners".into(), "com.b/.Nls".into());
    s.register_listener(&mut h, APP_B, ListenerId(2), "com.b/.Nls", 0).unwrap();
    s.register_listener(&mut h, SHELL, ListenerId(3), "rubisco.shell/.Other", 10).unwrap();
    assert_eq!(s.ranking_for(ListenerId(2)).unwrap().rankings.len(), 1);
    assert_eq!(s.ranking_for(ListenerId(3)).unwrap().rankings.len(), 0);
    assert_eq!(s.ranking_for(LISTENER).unwrap().rankings.len(), 1);
}

#[test]
fn order_is_stable_for_equal_ranking_time() {
    let (mut s, mut h) = setup();
    // same millisecond: ties are broken by key so the order is deterministic
    post(&mut s, &mut h, 2, notif("low", "b"));
    post(&mut s, &mut h, 1, notif("low", "a"));
    let first = order(&s);
    let mut s2_h = FakeHost::new();
    let mut s2 = NotificationService::new(Config { autogroup_at_count: usize::MAX, ..Config::default() });
    create_channels(&mut s2, &mut s2_h, APP_A, "com.a");
    post(&mut s2, &mut s2_h, 1, notif("low", "a"));
    post(&mut s2, &mut s2_h, 2, notif("low", "b"));
    assert_eq!(first, order(&s2));
}
