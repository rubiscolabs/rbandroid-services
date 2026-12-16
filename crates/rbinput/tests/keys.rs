//! Focus, key routing, key repeat, policy hooks, pointer capture, touch mode.

mod common;

use common::*;
use rbinput::consts::*;
use rbinput::dispatcher::*;
use rbinput::event::*;
use rbinput::geom::Rect;
use rbinput::transport::MessageBody;
use rbinput::window::*;
use rbinput::Token;

const FULL: Rect = Rect::new(0, 0, 1000, 1000);

fn kinds(h: &H, t: Token) -> Vec<String> {
    h.state(t).describe()
}

#[test]
fn focus_request_sends_focus_event_and_routes_keys() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let _b = h.add_window(2, FULL);
    h.focus(1);
    assert_eq!(kinds(&h, a), ["FOCUS(true)"]);
    assert!(h.take_effects().contains(&Effect::FocusChanged { old: None, new: Some(a) }));
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    h.advance(10);
    h.key(AKEY_EVENT_ACTION_UP, AKEYCODE_A);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "KEY_DOWN", "KEY_UP"]);
    let s = h.state(a);
    let k = s.keys();
    assert_eq!(k[0].key_code, AKEYCODE_A);
    assert_eq!(k[0].device_id, 3);
    assert_eq!(k[0].repeat_count, 0);
    assert_eq!(k[1].action, AKEY_EVENT_ACTION_UP);
}

#[test]
fn focus_change_cancels_held_keys_and_moves_the_focus_events() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let b = h.add_window(2, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    h.focus(2);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "KEY_DOWN", "KEY_UP", "FOCUS(false)"]);
    assert!(h.state(a).keys()[1].flags & AKEY_EVENT_FLAG_CANCELED != 0);
    assert_eq!(kinds(&h, b), ["FOCUS(true)"]);
    assert_eq!(h.d.open_keys(a), Some(0));
    // keys now go to b
    h.finish_all_windows();
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A + 1);
    assert_eq!(kinds(&h, b), ["FOCUS(true)", "KEY_DOWN"]);
}

#[test]
fn unfocusable_window_waits_until_it_becomes_focusable() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.window_mut(1).input_config.set(InputConfig::NOT_FOCUSABLE, true);
    h.push_windows();
    h.focus(1);
    assert_eq!(h.d.focused_window_token(0), None);
    assert!(kinds(&h, a).is_empty());
    // becomes focusable: the remembered request is granted
    h.window_mut(1).input_config.set(InputConfig::NOT_FOCUSABLE, false);
    h.push_windows();
    h.tick();
    assert_eq!(h.d.focused_window_token(0), Some(a));
    assert_eq!(kinds(&h, a), ["FOCUS(true)"]);
}

#[test]
fn invisible_window_cannot_be_focused_and_focus_follows_visibility() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    assert_eq!(h.d.focused_window_token(0), Some(a));
    h.window_mut(1).input_config.set(InputConfig::NOT_VISIBLE, true);
    h.push_windows();
    h.tick();
    assert_eq!(h.d.focused_window_token(0), None);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "FOCUS(false)"]);
    h.window_mut(1).input_config.set(InputConfig::NOT_VISIBLE, false);
    h.push_windows();
    h.tick();
    assert_eq!(h.d.focused_window_token(0), Some(a));
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "FOCUS(false)", "FOCUS(true)"]);
}

#[test]
fn removing_the_focused_window_drops_focus() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.take_effects();
    h.remove_window(1);
    h.tick();
    assert_eq!(h.d.focused_window_token(0), None);
    assert!(h.take_effects().contains(&Effect::FocusChanged { old: Some(a), new: None }));
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "FOCUS(false)"]);
}

#[test]
fn focus_transfer_target_gets_the_focus() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    let b = h.add_window(2, FULL);
    h.window_mut(1).focus_transfer_target = Some(b);
    h.push_windows();
    h.focus(1);
    assert_eq!(h.d.focused_window_token(0), Some(b));
    assert_eq!(kinds(&h, b), ["FOCUS(true)"]);
}

#[test]
fn focus_transfer_cycle_does_not_hang() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let b = h.add_window(2, FULL);
    h.window_mut(1).focus_transfer_target = Some(b);
    h.window_mut(2).focus_transfer_target = Some(a);
    h.push_windows();
    h.focus(1);
    assert!(h.d.focused_window_token(0).is_some());
}

#[test]
fn focus_request_for_a_window_that_appears_later() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.focus(5); // no such window
    assert_eq!(h.d.focused_window_token(0), None);
    let w = h.add_window(5, FULL);
    h.tick();
    assert_eq!(h.d.focused_window_token(0), Some(w));
    assert_eq!(kinds(&h, w), ["FOCUS(true)"]);
}

#[test]
fn key_without_focus_or_application_is_dropped() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert!(kinds(&h, a).is_empty());
    assert_eq!(h.d.inbound_len(), 0);
}

#[test]
fn key_waits_for_a_focused_window_and_raises_no_focused_window_anr() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let app = ApplicationInfo::new("app", Token(77));
    h.d.set_focused_application(0, Some(app.clone()));
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert_eq!(h.d.inbound_len(), 1); // waiting
    h.tick_after(4_000);
    assert!(h.take_effects().iter().all(|e| !matches!(e, Effect::NoFocusedWindowAnr { .. })));
    assert_eq!(h.d.next_wakeup(), Some(h.now + 1_000 * MS));
    h.tick_after(1_000);
    let fx = h.take_effects();
    assert!(fx.contains(&Effect::NoFocusedWindowAnr { application: app }));
    // the window finally appears and gets focus: the pending key goes to it
    h.focus(1);
    // the pending key follows the focus event: it waits until the app acknowledged that one
    h.finish_all(a);
    assert!(kinds(&h, a).contains(&"KEY_DOWN".to_string()));
}

#[test]
fn pending_key_is_dropped_when_the_focused_application_goes_away() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.d.set_focused_application(0, Some(ApplicationInfo::new("app", Token(77))));
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.d.set_focused_application(0, None);
    h.tick();
    assert_eq!(h.d.inbound_len(), 0);
    assert!(kinds(&h, a).is_empty());
}

#[test]
fn key_waits_up_to_500ms_for_unfinished_events_then_goes() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]); // not finished
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "DOWN"]);
    h.tick_after(400);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "DOWN"]);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 100 * MS));
    h.tick_after(100);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "DOWN", "KEY_DOWN"]);
}

#[test]
fn key_goes_immediately_once_earlier_events_are_finished() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert_eq!(kinds(&h, a).len(), 2);
    h.finish_all(a); // the app acknowledges the motion: pending key is released
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "DOWN", "KEY_DOWN"]);
}

#[test]
fn key_repeat_after_500ms_then_every_50ms() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 500 * MS));
    h.tick_after(499);
    assert_eq!(h.state(a).keys().len(), 1);
    h.tick_after(1); // 500 ms
    h.finish_all(a);
    h.tick_after(50);
    h.finish_all(a);
    h.tick_after(50);
    h.finish_all(a);
    let s = h.state(a);
    let keys = s.keys();
    assert_eq!(keys.len(), 4);
    assert_eq!(keys.iter().map(|k| k.repeat_count).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    assert!(keys[1].flags & AKEY_EVENT_FLAG_LONG_PRESS != 0);
    assert_eq!(keys[2].flags & AKEY_EVENT_FLAG_LONG_PRESS, 0);
    // repeats keep the original down time and carry fresh event times
    assert!(keys.iter().all(|k| k.down_time == keys[0].down_time));
    assert_eq!(keys[1].event_time - keys[0].event_time, 500 * MS);
    assert_eq!(keys[2].event_time - keys[1].event_time, 50 * MS);
}

#[test]
fn key_up_stops_the_repeat() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    h.tick_after(500);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_UP, AKEYCODE_A);
    h.finish_all(a);
    assert_eq!(h.d.next_wakeup(), None);
    h.tick_after(1_000);
    assert_eq!(h.state(a).keys().len(), 3); // DOWN, repeat, UP
}

#[test]
fn another_key_replaces_the_repeating_key() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    h.advance(100);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A + 1);
    h.finish_all(a);
    h.tick_after(500);
    h.finish_all(a);
    let s = h.state(a);
    let reps: Vec<_> = s.keys().iter().filter(|k| k.repeat_count > 0).map(|k| k.key_code).collect();
    assert_eq!(reps, vec![AKEYCODE_A + 1]);
}

#[test]
fn device_generated_repeats_are_counted_and_not_duplicated() {
    // two identical downs in a row from one device: the driver repeats; the dispatcher stops its own timer
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    h.advance(100);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    assert_eq!(h.state(a).keys()[1].repeat_count, 1);
    assert!(h.state(a).keys()[1].flags & AKEY_EVENT_FLAG_LONG_PRESS != 0);
    assert_eq!(h.d.next_wakeup(), None);
}

#[test]
fn repeat_disabled_by_configuration() {
    let mut h = H::new();
    h.d.set_key_repeat_configuration(500 * MS, 50 * MS, false);
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    assert_eq!(h.d.next_wakeup(), None);
    h.tick_after(2_000);
    assert_eq!(h.state(a).keys().len(), 1);
}

#[test]
fn custom_repeat_timing() {
    let mut h = H::new();
    h.d.set_key_repeat_configuration(200 * MS, 20 * MS, true);
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 200 * MS));
    h.tick_after(200);
    h.finish_all(a);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 20 * MS));
}

struct ShortcutPolicy {
    home_retries: i32,
    unhandled: Vec<i32>,
}

impl Policy for ShortcutPolicy {
    fn intercept_key_before_dispatching(&mut self, _focused: Option<Token>, ev: &KeyEvent, _flags: u32) -> InterceptDecision {
        match ev.key_code {
            AKEYCODE_BACK => InterceptDecision::Skip,
            AKEYCODE_HOME if self.home_retries > 0 => {
                self.home_retries -= 1;
                InterceptDecision::TryAgainLater(100 * MS)
            }
            _ => InterceptDecision::Continue,
        }
    }
    fn dispatch_unhandled_key(&mut self, _t: Token, ev: &KeyEvent, _f: u32) -> Option<KeyEvent> {
        self.unhandled.push(ev.key_code);
        if ev.key_code == AKEYCODE_MENU {
            let mut fb = ev.clone();
            fb.key_code = AKEYCODE_ESCAPE;
            return Some(fb);
        }
        None
    }
}

#[test]
fn policy_can_consume_keys() {
    let mut h = H::with_policy(Box::new(ShortcutPolicy { home_retries: 0, unhandled: vec![] }));
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_BACK);
    h.key(AKEY_EVENT_ACTION_UP, AKEYCODE_BACK);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert_eq!(kinds(&h, a), ["FOCUS(true)", "KEY_DOWN"]);
    assert_eq!(h.state(a).keys()[0].key_code, AKEYCODE_A);
}

#[test]
fn policy_try_again_later_delays_the_key() {
    let mut h = H::with_policy(Box::new(ShortcutPolicy { home_retries: 1, unhandled: vec![] }));
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_HOME);
    assert_eq!(h.state(a).keys().len(), 0);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 100 * MS));
    h.tick_after(99);
    assert_eq!(h.state(a).keys().len(), 0);
    h.tick_after(1);
    assert_eq!(h.state(a).keys().len(), 1);
}

#[test]
fn unhandled_key_gets_a_fallback_from_the_policy() {
    let mut h = H::with_policy(Box::new(ShortcutPolicy { home_retries: 0, unhandled: vec![] }));
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_MENU);
    // the app does not handle it
    let seq = h.state(a).sent.last().unwrap().seq;
    h.fakes[&a].borrow_mut().reply_finished(seq, false, h.now);
    h.d.poll_connection(h.now, a);
    h.tick();
    let s = h.state(a);
    let keys = s.keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].key_code, AKEYCODE_ESCAPE);
    assert!(keys[1].flags & AKEY_EVENT_FLAG_FALLBACK != 0);
}

#[test]
fn handled_key_gets_no_fallback() {
    let mut h = H::with_policy(Box::new(ShortcutPolicy { home_retries: 0, unhandled: vec![] }));
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_MENU);
    h.finish_all(a); // handled = true
    assert_eq!(h.state(a).keys().len(), 1);
}

#[test]
fn pointer_capture_request_ack_and_forced_release() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let b = h.add_window(2, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    // a window that is not focused cannot capture
    h.d.request_pointer_capture(h.now, b, PointerCaptureMode::Relative);
    assert!(h.take_effects().is_empty());
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Relative);
    let fx = h.take_effects();
    let req = match &fx[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    assert_eq!(req.window, Some(a));
    assert_eq!(req.mode, PointerCaptureMode::Relative);
    // the source acks: the window learns
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    assert_eq!(kinds(&h, a).last().unwrap(), "CAPTURE(true)");
    assert_eq!(h.d.window_with_pointer_capture(), Some(a));
    // requesting the same mode again is a no-op
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Relative);
    assert!(h.take_effects().is_empty());
    // focus moves: capture is forcibly released BEFORE the focus event
    h.finish_all(a);
    h.focus(2);
    let fx = h.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::SetPointerCapture { request } if !request.is_enable())));
    let k = kinds(&h, a);
    let cap = k.iter().position(|s| s == "CAPTURE(false)").unwrap();
    let foc = k.iter().position(|s| s == "FOCUS(false)").unwrap();
    assert!(cap < foc, "{k:?}");
    assert_eq!(h.d.window_with_pointer_capture(), None);
    assert_eq!(kinds(&h, b).last().unwrap(), "FOCUS(true)");
}

#[test]
fn pointer_capture_release_by_window_and_ineligible_display() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.d.set_display_eligibility_for_pointer_capture(0, false);
    h.take_effects();
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Absolute);
    assert!(h.take_effects().is_empty());
    h.d.set_display_eligibility_for_pointer_capture(0, true);
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Absolute);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    h.finish_all(a);
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Uncaptured);
    let fx = h.take_effects();
    let off = match &fx[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    assert!(!off.is_enable());
    h.d.notify_pointer_capture_changed(h.now, off);
    h.tick();
    assert_eq!(kinds(&h, a).last().unwrap(), "CAPTURE(false)");
}

#[test]
fn stale_pointer_capture_ack_is_ignored() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Relative);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    let mut stale = req;
    stale.seq -= 1;
    h.d.notify_pointer_capture_changed(h.now, stale);
    h.tick();
    assert!(!kinds(&h, a).contains(&"CAPTURE(true)".to_string()));
}

#[test]
fn touch_mode_event_reaches_every_window_of_the_display() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let b = h.add_window(2, FULL);
    assert!(h.d.set_in_touch_mode(h.now, false, 1, 1, true, 0));
    h.tick();
    assert_eq!(kinds(&h, a), ["TOUCH_MODE(false)"]);
    assert_eq!(kinds(&h, b), ["TOUCH_MODE(false)"]);
    assert_eq!(h.d.touch_mode(0), Some(false));
    // same value again: nothing
    assert!(!h.d.set_in_touch_mode(h.now, false, 1, 1, true, 0));
}

#[test]
fn touch_mode_change_requires_permission_or_ownership() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.focus(1);
    let (pid, uid) = (h.windows[0].owner_pid, h.windows[0].owner_uid);
    assert!(!h.d.set_in_touch_mode(h.now, false, 999, 999, false, 0)); // stranger
    assert!(h.d.set_in_touch_mode(h.now, false, pid, uid, false, 0)); // owns the focused window
}

#[test]
fn touch_mode_change_allowed_for_a_recently_touched_window() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    let _b = h.add_window(2, Rect::new(2000, 2000, 3000, 3000));
    // nothing focused; a touch on window 1 makes it a recent interaction
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    let w = h.windows.iter().find(|w| w.id == 1).unwrap();
    let (pid, uid) = (w.owner_pid, w.owner_uid);
    assert!(h.d.set_in_touch_mode(h.now, false, pid, uid, false, 0));
}

#[test]
fn keys_follow_the_focused_display() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let t2 = h.connect(2);
    let w2 = WindowInfo::new(2, "w2", Some(t2), 1, FULL);
    h.d.set_input_windows(h.now, 1, vec![w2]).unwrap();
    h.focus(1);
    h.d.set_focused_window(h.now, FocusRequest { token: t2, window_name: "w2".into(), display_id: 1 });
    h.tick();
    h.finish_all(a);
    h.finish_all(t2);
    // keys without a display go to the focused display (0): window 1
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert!(kinds(&h, a).contains(&"KEY_DOWN".to_string()));
    assert!(!kinds(&h, t2).contains(&"KEY_DOWN".to_string()));
    h.key(AKEY_EVENT_ACTION_UP, AKEYCODE_A);
    h.finish_all(a);
    // switch the focused display: the held-key state of display 0 is canceled, keys go to window 2
    h.d.set_focused_display(h.now, 1);
    h.take_effects();
    h.tick();
    h.finish_all_windows();
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A + 1);
    assert!(kinds(&h, t2).contains(&"KEY_DOWN".to_string()));
}

#[test]
fn focus_monitor_sees_keys_of_its_display() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let (mc, ms) = rbinput::conn::FakeConnection::new("monitor");
    let mt = Token(900);
    h.d.add_focus_monitor(0, mt, mc, 4242).unwrap();
    h.fakes.insert(mt, ms);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert_eq!(kinds(&h, mt), ["KEY_DOWN"]);
    assert!(kinds(&h, a).contains(&"KEY_DOWN".to_string()));
    // monitors get no pointer events
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(kinds(&h, mt), ["KEY_DOWN"]);
    assert!(h.d.add_focus_monitor(-1, Token(901), rbinput::conn::FakeConnection::new("x").0, 1).is_err());
}

#[test]
fn key_event_wire_fields() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    let mut args = NotifyKeyArgs::key(h.now, 3, AKEY_EVENT_ACTION_DOWN, AKEYCODE_A, AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON);
    args.scan_code = 30;
    args.flags = AKEY_EVENT_FLAG_FROM_SYSTEM;
    h.d.notify_key(h.now, &args).unwrap();
    h.tick();
    let s = h.state(a);
    let k = s.keys()[0];
    assert_eq!(k.key_code, AKEYCODE_A);
    assert_eq!(k.scan_code, 30);
    assert_eq!(k.meta_state, AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON);
    assert_eq!(k.flags & AKEY_EVENT_FLAG_FROM_SYSTEM, AKEY_EVENT_FLAG_FROM_SYSTEM);
    assert_eq!(k.display_id, -1);
    assert_eq!(k.source as u32, AINPUT_SOURCE_KEYBOARD);
    assert_eq!(k.hmac, [0; 32]);
    assert!(matches!(s.sent.last().unwrap().body, MessageBody::Key(_)));
}

#[test]
fn invalid_key_action_is_rejected() {
    let mut h = H::new();
    let args = NotifyKeyArgs::key(h.now, 3, 5, AKEYCODE_A, 0);
    assert!(h.d.notify_key(h.now, &args).is_err());
}

#[test]
fn window_updates_with_spy_not_trusted_are_rejected() {
    let mut h = H::new();
    let t = h.connect(1);
    let mut w = WindowInfo::new(1, "spy", Some(t), 0, FULL);
    w.input_config.set(InputConfig::SPY, true);
    assert!(matches!(h.d.set_input_windows(h.now, 0, vec![w.clone()]), Err(InputError::InvalidWindow(_))));
    w.input_config.set(InputConfig::TRUSTED_OVERLAY, true);
    assert!(h.d.set_input_windows(h.now, 0, vec![w.clone()]).is_ok());
    // duplicate ids
    assert!(h.d.set_input_windows(h.now, 0, vec![w.clone(), w]).is_err());
}

#[test]
fn windows_without_a_registered_channel_are_ignored_until_it_exists() {
    let mut h = H::new();
    let w = WindowInfo::new(1, "w1", Some(Token(1)), 0, FULL);
    h.d.set_input_windows(h.now, 0, vec![w.clone()]).unwrap();
    assert!(h.d.window_infos(0).is_empty());
    h.connect(1);
    h.d.set_input_windows(h.now, 0, vec![w]).unwrap();
    assert_eq!(h.d.window_infos(0).len(), 1);
}
