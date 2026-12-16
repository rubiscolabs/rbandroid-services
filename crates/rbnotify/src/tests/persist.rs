//! Persistence: the text format round trip, dirty tracking, tolerance to garbage.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::zen::*;
use crate::*;

fn new_service() -> NotificationService {
    NotificationService::new(Config::default())
}

#[test]
fn channels_groups_and_settings_round_trip() {
    let (mut s, mut h) = setup();
    // groups and channels with every kind of field
    let mut g = NotificationChannelGroup::new("grp", "My group = with spaces\nand a newline");
    g.description = Some("100% described".into());
    s.create_notification_channel_groups(&mut h, APP_A, "com.a", vec![g]).unwrap();
    let mut c = NotificationChannel::new("full", "Full channel", IMPORTANCE_HIGH);
    c.description = Some("desc with = and %".into());
    c.group = Some("grp".into());
    c.lights = true;
    c.light_color = 0x11223344;
    c.set_vibration_pattern(Some(vec![0, 10, 20]));
    c.set_sound(Some("content://media/x y"), USAGE_ALARM);
    c.show_badge = false;
    c.blockable_system = true;
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![c]).unwrap();
    // user customisation: locked fields, bypass dnd
    let mut u = s.get_notification_channel(&mut h, APP_A, "com.a", 0, "com.a", "default").unwrap().unwrap();
    u.bypass_dnd = true;
    u.importance = IMPORTANCE_LOW;
    s.update_notification_channel_for_package(&mut h, SHELL, "com.a", APP_A_UID, u).unwrap();
    s.delete_notification_channel(&mut h, APP_A, "com.a", "min").unwrap();
    s.set_show_badge(&mut h, SHELL, "com.a", APP_A_UID, false).unwrap();
    s.set_bubbles_allowed(&mut h, SHELL, "com.a", APP_A_UID, 1).unwrap();
    s.set_notification_delegate(&mut h, APP_A, "com.a", Some("com.b")).unwrap();
    s.set_zen_mode(&mut h, SYSTEM, ZEN_MODE_IMPORTANT_INTERRUPTIONS, "t", true).unwrap();
    s.set_notification_policy_access_granted(&mut h, SHELL, "com.a", true).unwrap();
    let mut p = s.get_notification_policy();
    p.priority_categories |= PRIORITY_CATEGORY_EVENTS;
    p.priority_call_senders = PRIORITY_SENDERS_CONTACTS;
    p.suppressed_visual_effects = SUPPRESSED_EFFECT_PEEK;
    s.set_notification_policy(&mut h, APP_A, "com.a", p, false).unwrap();
    s.add_automatic_zen_rule(
        &mut h,
        APP_A,
        AutomaticZenRule {
            name: "Rule one".into(),
            owner: String::new(),
            condition_id: Some("cond://1".into()),
            interruption_filter: INTERRUPTION_FILTER_ALARMS,
            enabled: true,
            creation_time_ms: 0,
            condition_state: 2,
        },
        "com.a",
        false,
    )
    .unwrap();

    let mut store = MemoryStore::default();
    assert!(s.is_dirty());
    assert_eq!(s.save(&mut store).unwrap(), true);
    assert!(!s.is_dirty());
    assert_eq!(s.save(&mut store).unwrap(), false, "clean: nothing written");

    let mut s2 = new_service();
    s2.load(&mut store).unwrap();
    assert_eq!(s2.to_text(), s.to_text(), "re-serialising the loaded state is identical");
    assert_eq!(s2.prefs.packages, s.prefs.packages);
    assert_eq!(s2.get_zen_mode(), ZEN_MODE_IMPORTANT_INTERRUPTIONS);
    assert_eq!(s2.get_notification_policy(), s.get_notification_policy());
    assert_eq!(s2.get_automatic_zen_rules(), s.get_automatic_zen_rules());
    assert!(s2.is_notification_policy_access_granted(&h, "com.a"));
    // and it behaves: the restored channel is usable
    let mut h2 = FakeHost::new();
    let o = s2.enqueue_notification_with_tag(&mut h2, APP_A, Some("com.a"), Some("com.a"), None, 1, Some(notif("full", "x")), 0).unwrap();
    assert!(matches!(o, EnqueueOutcome::Posted { .. }));
    // the deleted channel stayed deleted
    let o = s2.enqueue_notification_with_tag(&mut h2, APP_A, Some("com.a"), Some("com.a"), None, 2, Some(notif("min", "x")), 0).unwrap();
    assert_eq!(o, EnqueueOutcome::Dropped(DropReason::NoChannel));
    assert!(s2.prefs.is_delegate_allowed("com.a", APP_A_UID, "com.b", APP_B_UID));
}

#[test]
fn text_has_a_header_and_is_line_based() {
    let (s, _h) = setup();
    let t = s.to_text();
    assert!(t.starts_with("rbnotify-policy 1\n"));
    assert!(t.lines().any(|l| l.starts_with("pkg name=com.a uid=10001")));
    assert_eq!(t.lines().filter(|l| l.starts_with("channel ")).count(), 5);
    assert!(t.ends_with('\n'));
}

#[test]
fn bad_header_is_rejected_and_state_untouched() {
    let (mut s, _h) = setup();
    let before = s.to_text();
    assert!(s.restore_from_text("garbage\nline").is_err());
    assert!(s.restore_from_text("").is_err());
    assert_eq!(s.to_text(), before);
}

#[test]
fn unknown_tags_and_malformed_lines_are_ignored() {
    let mut s = new_service();
    let text = "rbnotify-policy 7\nfuture-thing a=b\nzen mode=3\n\nprefs hide_silent=0\nchannel pkg=nope uid=1 id=x name=x\n=== broken line\n";
    s.restore_from_text(text).unwrap();
    assert_eq!(s.get_zen_mode(), ZEN_MODE_ALARMS);
    assert!(!s.prefs.hide_silent_status_icons);
    assert!(s.prefs.packages.is_empty(), "channel of an unknown package is dropped");
}

#[test]
fn dirty_is_signalled_once_per_clean_period() {
    let (mut s, mut h) = setup();
    let mut store = MemoryStore::default();
    s.save(&mut store).unwrap();
    h.take();
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("a", "A", IMPORTANCE_LOW)]).unwrap();
    s.create_notification_channels(&mut h, APP_A, "com.a", vec![NotificationChannel::new("b", "B", IMPORTANCE_LOW)]).unwrap();
    assert_eq!(h.effects.iter().filter(|e| matches!(e, Effect::PolicyDirty)).count(), 1);
    s.save(&mut store).unwrap();
    h.take();
    s.delete_notification_channel(&mut h, APP_A, "com.a", "a").unwrap();
    assert_eq!(h.effects.iter().filter(|e| matches!(e, Effect::PolicyDirty)).count(), 1);
}

#[test]
fn posting_does_not_dirty_the_policy() {
    let (mut s, mut h) = setup();
    let mut store = MemoryStore::default();
    s.save(&mut store).unwrap();
    h.take();
    post(&mut s, &mut h, 1, notif("default", "x"));
    s.cancel_notification_with_tag(&mut h, APP_A, "com.a", "com.a", None, 1, 0).unwrap();
    assert!(!s.is_dirty());
    assert!(!h.effects.iter().any(|e| matches!(e, Effect::PolicyDirty)));
}

#[test]
fn nothing_stored_means_defaults() {
    let mut s = new_service();
    s.load(&mut MemoryStore::default()).unwrap();
    assert_eq!(s.get_zen_mode(), ZEN_MODE_OFF);
    assert_eq!(s.get_notification_policy(), Policy::default());
}

#[test]
fn store_failures_leave_the_state_dirty() {
    struct Failing;
    impl Store for Failing {
        fn load(&mut self) -> Option<String> {
            None
        }
        fn store(&mut self, _: &str) -> Result<(), String> {
            Err("disk full".into())
        }
    }
    let (mut s, _h) = setup();
    assert!(s.is_dirty());
    assert_eq!(s.save(&mut Failing), Err("disk full".to_string()));
    assert!(s.is_dirty(), "will be retried");
}
