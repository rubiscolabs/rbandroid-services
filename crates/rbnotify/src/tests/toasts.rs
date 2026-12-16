//! Toast queue: ordering, timing, limits, background rules.

use super::fake::*;
use crate::consts::*;
use crate::host::*;
use crate::*;

fn text(s: &mut NotificationService, h: &mut FakeHost, caller: Caller, pkg: &str, token: u64, dur: i32) -> bool {
    s.enqueue_text_toast(h, caller, Some(pkg), Some(ToastToken(token)), Some("hello"), dur, 0, Some(CallbackRef(token))).unwrap()
}

fn custom(s: &mut NotificationService, h: &mut FakeHost, caller: Caller, pkg: &str, token: u64, dur: i32) -> bool {
    s.enqueue_toast(h, caller, Some(pkg), Some(ToastToken(token)), Some(CallbackRef(1000 + token)), dur, 0).unwrap()
}

fn hides(h: &FakeHost) -> Vec<ToastToken> {
    h.effects.iter().filter_map(|e| if let Effect::ToastHide(t) = e { Some(t.token) } else { None }).collect()
}

fn queue_tokens(s: &NotificationService) -> Vec<u64> {
    s.toast_queue().iter().map(|t| t.token.0).collect()
}

#[test]
fn text_toast_is_shown_immediately_with_a_window_token() {
    let (mut s, mut h) = setup();
    assert!(text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT));
    assert!(matches!(h.effects[0], Effect::AddToastWindowToken { display_id: 0, .. }));
    let shows = h.toast_shows();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].package, "com.a");
    assert_eq!(shows[0].uid, APP_A_UID);
    assert!(!shows[0].is_system_toast);
    assert_eq!(shows[0].content, ToastContent::Text { text: "hello".into(), callback: Some(CallbackRef(1)) });
    assert!(s.toast_queue()[0].shown);
}

#[test]
fn short_text_toast_lasts_2s_plus_the_in_animation() {
    let (mut s, mut h) = setup();
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    h.take();
    h.advance(2332);
    s.tick(&mut h);
    assert!(hides(&h).is_empty());
    h.advance(1);
    s.tick(&mut h);
    assert_eq!(hides(&h), vec![ToastToken(1)]);
    assert!(s.toast_queue().is_empty());
}

#[test]
fn long_custom_toast_lasts_3_5s_without_animation_padding() {
    let (mut s, mut h) = setup();
    h.toast_foreground_uids.insert(APP_A_UID);
    assert!(custom(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_LONG));
    assert!(matches!(h.toast_shows()[0].content, ToastContent::Custom { callback: CallbackRef(1001) }));
    h.take();
    h.advance(3499);
    s.tick(&mut h);
    assert!(hides(&h).is_empty());
    h.advance(1);
    s.tick(&mut h);
    let hide = h.effects.iter().find_map(|e| if let Effect::ToastHide(t) = e { Some(t.clone()) } else { None }).unwrap();
    assert_eq!(hide.custom_callback, Some(CallbackRef(1001)), "the app is told to hide its view");
}

#[test]
fn queued_toasts_show_one_after_another_with_animation_delays() {
    let (mut s, mut h) = setup();
    assert!(text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT));
    assert!(text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_LONG));
    assert_eq!(h.toast_shows().len(), 1, "only one at a time");
    assert_eq!(queue_tokens(&s), vec![1, 2]);
    h.take();
    h.advance(2333);
    s.tick(&mut h);
    assert_eq!(hides(&h), vec![ToastToken(1)]);
    let shows = h.toast_shows();
    assert_eq!(shows.len(), 1);
    assert_eq!(shows[0].token, ToastToken(2));
    h.take();
    // second toast: LONG 3500 + 250 (previous text toast's out animation) + 333 (its own in animation)
    h.advance(3500 + 250 + 333 - 1);
    s.tick(&mut h);
    assert!(hides(&h).is_empty());
    h.advance(1);
    s.tick(&mut h);
    assert_eq!(hides(&h), vec![ToastToken(2)]);
}

#[test]
fn a_late_tick_catches_up_one_toast_at_a_time() {
    let (mut s, mut h) = setup();
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT);
    h.take();
    h.advance(60_000);
    s.tick(&mut h);
    // the first ended; the second only starts now and is therefore still shown
    assert_eq!(hides(&h), vec![ToastToken(1)]);
    assert_eq!(queue_tokens(&s), vec![2]);
}

#[test]
fn same_token_updates_in_place_without_moving() {
    let (mut s, mut h) = setup();
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_A, "com.a", 3, TOAST_LENGTH_SHORT);
    h.take();
    assert!(text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_LONG));
    assert_eq!(queue_tokens(&s), vec![1, 2, 3]);
    assert!(h.toast_shows().is_empty(), "the head is already shown; an update at index > 0 shows nothing");
    // updating the shown toast does not show it twice either
    assert!(text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT));
    assert!(h.toast_shows().is_empty());
}

#[test]
fn a_package_can_queue_at_most_five_toasts() {
    let (mut s, mut h) = setup();
    for t in 1..=5 {
        assert!(text(&mut s, &mut h, APP_A, "com.a", t, TOAST_LENGTH_SHORT), "toast {t}");
    }
    assert!(!text(&mut s, &mut h, APP_A, "com.a", 6, TOAST_LENGTH_SHORT));
    assert_eq!(s.toast_queue().len(), 5);
    // other packages are independent
    assert!(text(&mut s, &mut h, APP_B, "com.b", 7, TOAST_LENGTH_SHORT));
    // once one finishes there is room again
    s.cancel_toast(&mut h, "com.a", ToastToken(1));
    assert!(text(&mut s, &mut h, APP_A, "com.a", 6, TOAST_LENGTH_SHORT));
}

#[test]
fn system_toast_ordering() {
    let (mut s, mut h) = setup();
    h.add_app("rubisco.shell", SHELL.uid, 34);
    let sh = Caller::new(SHELL.uid, 2);
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT);
    assert!(s.enqueue_text_toast(&mut h, sh, Some("rubisco.shell"), Some(ToastToken(10)), Some("sys1"), 0, 0, None).unwrap());
    assert!(s.enqueue_text_toast(&mut h, sh, Some("rubisco.shell"), Some(ToastToken(11)), Some("sys2"), 0, 0, None).unwrap());
    // 1 is shown; system toasts go right behind it, in order; then app toasts
    assert_eq!(queue_tokens(&s), vec![1, 10, 11, 2]);
    assert!(s.toast_queue()[1].is_system_toast);
}

#[test]
fn custom_toasts_from_background_apps_are_blocked_for_r_plus_apps() {
    let (mut s, mut h) = setup();
    assert!(!custom(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT), "background + target 34");
    assert!(s.toast_queue().is_empty());
    // in the foreground it is fine
    h.toast_foreground_uids.insert(APP_A_UID);
    assert!(custom(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT));
    // an old app (target < 30) may keep using background custom toasts
    h.add_app("com.old", 10003, 28);
    assert!(s.enqueue_toast(&mut h, Caller::new(10003, 9), Some("com.old"), Some(ToastToken(3)), Some(CallbackRef(3)), 0, 0).unwrap());
    // text toasts have no such restriction
    assert!(text(&mut s, &mut h, APP_B, "com.b", 4, TOAST_LENGTH_SHORT));
}

#[test]
fn custom_toast_queued_in_foreground_is_dropped_when_the_app_went_to_background() {
    let (mut s, mut h) = setup();
    h.toast_foreground_uids.insert(APP_A_UID);
    text(&mut s, &mut h, APP_B, "com.b", 1, TOAST_LENGTH_SHORT); // occupies the head
    assert!(custom(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT));
    h.toast_foreground_uids.clear();
    h.take();
    h.advance(2333);
    s.tick(&mut h);
    assert!(h.toast_shows().is_empty(), "blocked at show time");
    assert!(s.toast_queue().is_empty());
    assert!(h.effects.iter().any(|e| matches!(e, Effect::RemoveToastWindowToken { .. })));
}

#[test]
fn disabled_notifications_block_toasts_of_background_apps_only() {
    let (mut s, mut h) = setup();
    h.post_perm.insert(APP_A_UID, PermissionState::DeniedByUser);
    assert!(!text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT));
    h.foreground_uids.insert(APP_A_UID);
    assert!(text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT));
}

#[test]
fn suspended_packages_cannot_toast() {
    let (mut s, mut h) = setup();
    h.suspended.insert("com.a".into());
    assert!(!text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT));
}

#[test]
fn toast_for_someone_elses_package_is_a_security_exception() {
    let (mut s, mut h) = setup();
    let e = s.enqueue_text_toast(&mut h, APP_B, Some("com.a"), Some(ToastToken(1)), Some("x"), 0, 0, None).unwrap_err();
    assert_eq!(e.kind, ExceptionKind::Security);
    assert_eq!(e.message, "Package com.a is not owned by uid 10002");
}

#[test]
fn invalid_toast_arguments_are_refused_quietly() {
    let (mut s, mut h) = setup();
    assert!(!s.enqueue_text_toast(&mut h, APP_A, None, Some(ToastToken(1)), Some("x"), 0, 0, None).unwrap());
    assert!(!s.enqueue_text_toast(&mut h, APP_A, Some("com.a"), None, Some("x"), 0, 0, None).unwrap());
    assert!(!s.enqueue_text_toast(&mut h, APP_A, Some("com.a"), Some(ToastToken(1)), None, 0, 0, None).unwrap());
    assert!(!s.enqueue_toast(&mut h, APP_A, Some("com.a"), Some(ToastToken(1)), None, 0, 0).unwrap());
    assert!(s.toast_queue().is_empty());
}

#[test]
fn background_toast_rate_limit_allows_three_in_twenty_seconds() {
    let (mut s, mut h) = setup();
    for t in 1..=4 {
        assert!(text(&mut s, &mut h, APP_A, "com.a", t, TOAST_LENGTH_SHORT));
    }
    // user dismisses each as soon as it shows
    for t in 1..=3 {
        s.cancel_toast(&mut h, "com.a", ToastToken(t));
    }
    assert_eq!(h.toast_shows().iter().map(|t| t.token.0).collect::<Vec<_>>(), vec![1, 2, 3], "the fourth was shed");
    assert!(s.toast_queue().is_empty());
    // after the window (20 s) toasts are allowed again
    h.advance(20_001);
    h.take();
    assert!(text(&mut s, &mut h, APP_A, "com.a", 5, TOAST_LENGTH_SHORT));
    assert_eq!(h.toast_shows().len(), 1);
}

#[test]
fn foreground_apps_and_unlimited_toast_holders_are_not_rate_limited() {
    let (mut s, mut h) = setup();
    h.toast_foreground_uids.insert(APP_A_UID);
    for t in 1..=5 {
        text(&mut s, &mut h, APP_A, "com.a", t, TOAST_LENGTH_SHORT);
    }
    for t in 1..=5 {
        s.cancel_toast(&mut h, "com.a", ToastToken(t));
    }
    assert_eq!(h.toast_shows().len(), 5);
    h.toast_foreground_uids.clear();
    h.take();
    h.grant(APP_A_UID, PERM_UNLIMITED_TOASTS);
    for t in 11..=15 {
        text(&mut s, &mut h, APP_A, "com.a", t, TOAST_LENGTH_SHORT);
    }
    for t in 11..=15 {
        s.cancel_toast(&mut h, "com.a", ToastToken(t));
    }
    assert_eq!(h.toast_shows().len(), 5);
}

#[test]
fn rate_limiting_can_be_switched_off_by_a_privileged_uid() {
    let (mut s, mut h) = setup();
    assert!(s.set_toast_rate_limiting_enabled(&h, APP_A, false).is_err());
    h.grant(APP_A_UID, "android.permission.MANAGE_TOAST_RATE_LIMITING");
    s.set_toast_rate_limiting_enabled(&h, APP_A, false).unwrap();
    for t in 1..=5 {
        text(&mut s, &mut h, APP_A, "com.a", t, TOAST_LENGTH_SHORT);
    }
    for t in 1..=5 {
        s.cancel_toast(&mut h, "com.a", ToastToken(t));
    }
    assert_eq!(h.toast_shows().len(), 5);
}

#[test]
fn cancel_shows_the_next_toast_and_hides_the_current() {
    let (mut s, mut h) = setup();
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_B, "com.b", 2, TOAST_LENGTH_SHORT);
    h.take();
    s.cancel_toast(&mut h, "com.a", ToastToken(1));
    assert_eq!(hides(&h), vec![ToastToken(1)]);
    assert_eq!(h.toast_shows()[0].token, ToastToken(2));
    // cancelling an unknown toast is a no-op
    h.take();
    s.cancel_toast(&mut h, "com.a", ToastToken(99));
    assert!(h.effects.is_empty());
}

#[test]
fn window_token_is_removed_after_the_kill_timeout_or_finish_token() {
    let (mut s, mut h) = setup();
    text(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    let wt = h.toast_shows()[0].window_token;
    h.take();
    s.cancel_toast(&mut h, "com.a", ToastToken(1));
    h.take();
    h.advance(FINISH_TOKEN_TIMEOUT_MS - 1);
    s.tick(&mut h);
    assert!(h.effects.is_empty());
    h.advance(1);
    s.tick(&mut h);
    assert_eq!(h.effects, vec![Effect::RemoveToastWindowToken { window_token: wt, display_id: 0 }]);
    // finishToken for a toast still queued removes the token at once
    h.take();
    text(&mut s, &mut h, APP_A, "com.a", 2, TOAST_LENGTH_SHORT);
    let wt2 = h.toast_shows()[0].window_token;
    h.take();
    s.finish_token(&mut h, "com.a", ToastToken(2));
    assert_eq!(h.effects, vec![Effect::RemoveToastWindowToken { window_token: wt2, display_id: 0 }]);
    // finishToken for an unknown token: nothing
    h.take();
    s.finish_token(&mut h, "com.a", ToastToken(77));
    assert!(h.effects.is_empty());
}

#[test]
fn dead_custom_toast_callback_moves_on() {
    let (mut s, mut h) = setup();
    h.toast_foreground_uids.insert(APP_A_UID);
    custom(&mut s, &mut h, APP_A, "com.a", 1, TOAST_LENGTH_SHORT);
    text(&mut s, &mut h, APP_B, "com.b", 2, TOAST_LENGTH_SHORT);
    h.take();
    s.on_toast_callback_dead(&mut h, ToastToken(1));
    assert_eq!(queue_tokens(&s), vec![2]);
    assert_eq!(h.toast_shows()[0].token, ToastToken(2));
}
