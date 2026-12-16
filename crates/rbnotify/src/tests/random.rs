//! Random operation sequences with invariants checked after every step:
//!
//! * keys are unique, summaries/autogroup bookkeeping consistent, the list is sorted
//!   (`NotificationService::check_invariants`)
//! * the shell's mirror of the notification list built from listener callbacks equals the real list
//! * the last ranking a listener received equals the current ranking
//! * at the end every life of every key was removed exactly once, with a real reason

use std::collections::BTreeSet;

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
}

/// What the shell would know after replaying the listener callbacks.
#[derive(Default)]
struct Mirror {
    keys: BTreeSet<String>,
    last_ranking: Option<RankingUpdate>,
}

impl Mirror {
    fn apply(&mut self, h: &mut FakeHost) {
        for e in h.take() {
            if let Effect::Listener { listener, event } = e {
                if listener != LISTENER {
                    continue;
                }
                match event {
                    ListenerEvent::Connected { ranking } => {
                        self.keys = ranking.keys().iter().map(|k| k.to_string()).collect();
                        self.last_ranking = Some(ranking);
                    }
                    ListenerEvent::Posted { notification, ranking } => {
                        self.keys.insert(notification.key.clone());
                        self.last_ranking = Some(ranking);
                    }
                    ListenerEvent::Removed { notification, ranking, .. } => {
                        assert!(self.keys.remove(&notification.key), "removal of a notification the shell never saw: {}", notification.key);
                        self.last_ranking = Some(ranking);
                    }
                    ListenerEvent::RankingUpdate { ranking } => self.last_ranking = Some(ranking),
                    _ => {}
                }
            }
        }
    }
}

fn random_notification(r: &mut Rng) -> NotificationData {
    let channel = ["default", "low", "high", "min", "silent"][r.below(5) as usize];
    let mut n = notif(channel, &format!("t{}", r.below(4)));
    if r.chance(1, 3) {
        n.group = Some(format!("g{}", r.below(2)));
        if r.chance(1, 3) {
            n.flags |= FLAG_GROUP_SUMMARY;
        }
    }
    if r.chance(1, 8) {
        n.flags |= FLAG_ONGOING_EVENT;
    }
    if r.chance(1, 5) {
        n.flags |= FLAG_AUTO_CANCEL;
    }
    if r.chance(1, 12) {
        n.flags |= FLAG_FOREGROUND_SERVICE;
    }
    if r.chance(1, 10) {
        n.delete_intent = Some(PendingIntentRef { handle: 3, immutable: true });
    }
    if r.chance(1, 10) {
        n.timeout_after_ms = 1000 + r.below(20_000) as i64;
    }
    if r.chance(1, 10) {
        n.sort_key = Some(format!("{}", r.below(3)));
    }
    if r.chance(1, 12) {
        n.request_promoted_ongoing = true;
        n.flags |= FLAG_ONGOING_EVENT;
    }
    n
}

fn run(seed: u64, steps: usize) -> BTreeSet<i32> {
    let mut h = FakeHost::new();
    h.settings.insert("notification_cooldown_enabled".into(), "1".into());
    h.grant(APP_A_UID, PERM_POST_PROMOTED_NOTIFICATIONS);
    let mut s = NotificationService::new(Config { autogroup_at_count: 3, ..Config::default() });
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.L", USER_ALL).unwrap();
    create_channels(&mut s, &mut h, APP_A, "com.a");
    let mut m = Mirror::default();
    m.apply(&mut h);
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut snoozed_ids: Vec<String> = Vec::new();

    for step in 0..steps {
        let id = r.below(10) as i32;
        let tag = if r.chance(1, 4) { Some("t") } else { None };
        match r.below(20) {
            0..=6 => {
                let n = random_notification(&mut r);
                let _ = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), tag, id, Some(n), 0);
            }
            7 => {
                let _ = s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", tag, id, 0);
            }
            8 => {
                if r.chance(1, 4) {
                    let _ = s.cancel_all_notifications(&mut h, APP_A, "com.a", 0);
                }
            }
            9 => {
                let keys = s.posted_keys();
                if !keys.is_empty() {
                    let k = keys[r.below(keys.len() as u64) as usize].clone();
                    match r.below(6) {
                        0 => s.notification_cleared(&mut h, SHELL, &k, false).unwrap(),
                        1 => s.notification_clicked(&mut h, SHELL, &k).unwrap(),
                        2 => s.cancel_notifications_from_listener(&mut h, LISTENER, Some(&[k])).unwrap(),
                        3 => s.notification_direct_replied(&mut h, SHELL, &k).unwrap(),
                        4 => s.notification_action_clicked(&mut h, SHELL, &k).unwrap(),
                        _ => s.on_avalanche_trigger(&h),
                    }
                }
            }
            10 => {
                if r.chance(1, 5) {
                    s.clear_all(&mut h, SHELL, 0).unwrap();
                }
            }
            11 => {
                let keys = s.posted_keys();
                if !keys.is_empty() {
                    let k = keys[r.below(keys.len() as u64) as usize].clone();
                    s.snooze_notification_until_from_listener(&mut h, LISTENER, &k, 500 + r.below(10_000) as i64).unwrap();
                    snoozed_ids.push(k);
                }
            }
            12..=13 => {
                h.advance(r.below(8_000) as i64);
                s.tick(&mut h);
            }
            14 => {
                let ch = ["default", "low", "high", "min"][r.below(4) as usize];
                if let Ok(Some(mut c)) = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", ch) {
                    c.importance = [IMPORTANCE_NONE, IMPORTANCE_LOW, IMPORTANCE_DEFAULT, IMPORTANCE_HIGH][r.below(4) as usize];
                    let _ = s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, c);
                }
            }
            15 => {
                let ch = ["low", "high", "min", "silent"][r.below(4) as usize];
                let _ = s.delete_notification_channel(&mut h, APP_A, "com.a", ch);
                if r.chance(1, 2) {
                    create_channels(&mut s, &mut h, APP_A, "com.a");
                }
            }
            16 => {
                let mode = [ZEN_MODE_OFF, ZEN_MODE_IMPORTANT_INTERRUPTIONS, ZEN_MODE_NO_INTERRUPTIONS, ZEN_MODE_ALARMS][r.below(4) as usize];
                s.set_zen_mode(&mut h, SYSTEM, mode, "fuzz", true).unwrap();
            }
            17 => {
                if r.chance(1, 4) {
                    let blocked = r.chance(1, 2);
                    h.post_perm.insert(APP_A_UID, if blocked { PermissionState::DeniedByUser } else { PermissionState::Granted });
                    s.on_notification_permission_changed(&mut h, "com.a", 0);
                }
            }
            18 => {
                if let Some(k) = snoozed_ids.pop() {
                    let _ = s.unsnooze_notification_from_listener(&mut h, LISTENER, &k);
                }
            }
            _ => {
                let _ = s.enqueue_text_toast(&mut h, APP_A, Some("com.a"), Some(ToastToken(r.below(8))), Some("t"), 0, 0, None);
                if r.chance(1, 2) {
                    s.cancel_toast(&mut h, "com.a", ToastToken(r.below(8)));
                }
            }
        }
        m.apply(&mut h);
        if let Err(e) = s.check_invariants() {
            panic!("seed {seed} step {step}: invariant violated: {e}\nkeys: {:?}", s.posted_keys());
        }
        let visible: BTreeSet<String> = s.active_notifications().iter().map(|n| n.key.clone()).collect();
        assert_eq!(m.keys, visible, "seed {seed} step {step}: the shell's mirror diverged");
        let current = s.ranking_for(LISTENER).unwrap();
        let last = m.last_ranking.as_ref().expect("connected");
        assert!(
            last.same_for_update(&current),
            "seed {seed} step {step}: last ranking sent to the shell is stale\nlast {:?}\ncur  {:?}",
            last.keys(),
            current.keys()
        );
    }

    // tear everything down: the package goes away
    h.post_perm.insert(APP_A_UID, PermissionState::Granted);
    s.on_package_removed(&mut h, "com.a", APP_A_UID, 0);
    m.apply(&mut h);
    assert!(s.posted_keys().is_empty(), "seed {seed}");
    assert!(m.keys.is_empty(), "seed {seed}");
    assert!(s.snoozed_keys().is_empty(), "seed {seed}");
    s.check_invariants().unwrap();
    // every life ended exactly once
    for key in s.all_keys_ever() {
        assert_eq!(s.lives_started(&key) as usize, s.removal_count(&key), "seed {seed} key {key}: lives vs removals");
    }
    for rem in s.removals() {
        assert!((REASON_CLICK..=REASON_BUNDLE_DISMISSED).contains(&rem.reason), "seed {seed}: bad reason {}", rem.reason);
    }
    s.removals().iter().map(|r| r.reason).collect()
}

#[test]
fn random_sequences_keep_invariants_seeds_0_to_19() {
    let mut reasons = BTreeSet::new();
    for seed in 0..20 {
        reasons.extend(run(seed, 250));
    }
    // the generator really exercises the different removal paths
    for r in [REASON_CLICK, REASON_CANCEL, REASON_CANCEL_ALL, REASON_APP_CANCEL, REASON_APP_CANCEL_ALL, REASON_LISTENER_CANCEL, REASON_GROUP_SUMMARY_CANCELED, REASON_SNOOZED, REASON_TIMEOUT, REASON_CHANNEL_REMOVED, REASON_CHANNEL_BANNED, REASON_PACKAGE_BANNED, REASON_PACKAGE_CHANGED] {
        assert!(reasons.contains(&r), "reason {r} never produced: {reasons:?}");
    }
}

#[test]
fn random_sequences_keep_invariants_seeds_20_to_299() {
    for seed in 20..300 {
        let _ = run(seed, 150);
    }
}

#[test]
fn one_long_random_sequence() {
    let reasons = run(0xDEAD_BEEF, 1500);
    assert!(reasons.len() >= 8, "{reasons:?}");
}

#[test]
fn keys_are_unique_across_users_and_tags() {
    let (mut s, mut h) = setup();
    for tag in [None, Some("a"), Some("b")] {
        for id in 0..3 {
            let mut n = notif("low", "x");
            n.group = Some(format!("g{id}"));
            let _ = s.enqueue_notification_with_tag(&mut h, APP_A, Some("com.a"), Some("com.a"), tag, id, Some(n), 0);
        }
    }
    let keys = s.posted_keys();
    let set: BTreeSet<_> = keys.iter().collect();
    assert_eq!(keys.len(), 9);
    assert_eq!(set.len(), 9);
}
