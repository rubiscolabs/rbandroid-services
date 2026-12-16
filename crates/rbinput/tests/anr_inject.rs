//! ANR detection and recovery, channel failures, and event injection.

mod common;

use common::*;
use rbinput::consts::*;
use rbinput::dispatcher::*;
use rbinput::event::*;
use rbinput::geom::{Rect, Transform};
use rbinput::transport::Status;
use rbinput::window::*;
use rbinput::Token;

const FULL: Rect = Rect::new(0, 0, 1000, 1000);

fn unresponsive(fx: &[Effect]) -> Vec<(Token, Option<i32>, String)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::WindowUnresponsive { token, pid, reason } => Some((*token, *pid, reason.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn anr_after_five_seconds_then_responsive_again() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let pid = h.windows[0].owner_pid;
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(h.d.next_wakeup(), Some(h.now + 5_000 * MS));
    h.take_effects();
    h.tick_after(4_999);
    assert!(unresponsive(&h.take_effects()).is_empty());
    assert_eq!(h.d.is_responsive(a), Some(true));
    h.tick_after(1);
    let u = unresponsive(&h.take_effects());
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].0, a);
    assert_eq!(u[0].1, Some(pid));
    assert!(u[0].2.starts_with("w1 is not responding. Waited 5000ms for MotionEvent"), "{}", u[0].2);
    assert_eq!(h.d.is_responsive(a), Some(false));
    // the stream is canceled so the app is consistent when it comes back
    assert_eq!(actions(&h.state(a)), ["DOWN", "CANCEL"]);
    // no second ANR for the same stall
    h.tick_after(10_000);
    assert!(unresponsive(&h.take_effects()).is_empty());
    // the rest of the canceled gesture is not delivered, and neither is a new touch
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 10.0, 10.0)]);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(actions(&h.state(a)), ["DOWN", "CANCEL"]);
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 10.0, 10.0)]);
    // the app wakes up and answers everything
    h.finish_all(a);
    let fx = h.take_effects();
    assert!(fx.contains(&Effect::WindowResponsive { token: a, pid: Some(pid) }));
    assert_eq!(h.d.is_responsive(a), Some(true));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(actions(&h.state(a)).last().unwrap(), "DOWN");
}

#[test]
fn no_anr_when_finished_in_time() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.tick_after(4_900);
    h.finish_all(a);
    h.take_effects();
    h.tick_after(10_000);
    assert!(unresponsive(&h.take_effects()).is_empty());
    assert_eq!(h.d.next_wakeup(), None);
}

#[test]
fn anr_timeout_follows_the_window() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.window_mut(1).dispatching_timeout = 1_000 * MS;
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.take_effects();
    h.tick_after(1_000);
    assert_eq!(unresponsive(&h.take_effects()).len(), 1);
    assert_eq!(h.d.is_responsive(a), Some(false));
}

#[test]
fn anr_is_per_connection() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]); // a stalls
    h.advance(100);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(1, 600.0, 10.0)]); // b is fine
    // (the second DOWN above is a new device-0 DOWN while 0 is down: treated as a new gesture)
    h.finish_all(b);
    h.take_effects();
    h.tick_after(5_000);
    let u = unresponsive(&h.take_effects());
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].0, a);
    assert_eq!(h.d.is_responsive(b), Some(true));
}

#[test]
fn unresponsive_window_is_skipped_by_spies_and_below() {
    let mut h = H::new();
    let top = h.add_window(2, FULL);
    let back = h.add_window(1, FULL);
    // order: windows are inserted in front, so 1 is on top now; swap by re-pushing
    h.windows.sort_by_key(|w| -(w.id));
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.take_effects();
    h.tick_after(5_000);
    assert_eq!(h.d.is_responsive(top), Some(false));
    // the front window is unresponsive: it is not a valid target, but the one behind it is NOT
    // used as a fallback for the same point (the frontmost touchable window decides)
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 20.0, 20.0)]);
    assert!(actions(&h.state(back)).is_empty());
}

#[test]
fn channel_full_queues_in_outbound_without_error() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.fakes[&a].borrow_mut().capacity = 2;
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 10.0, 10.0)]);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 11.0, 10.0)]);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 12.0, 10.0)]);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 13.0, 10.0)]);
    assert_eq!(h.state(a).sent.len(), 2);
    assert_eq!(h.d.queue_lengths(a), Some((2, 2)));
    assert_eq!(h.d.connection_status(a), Some(ConnectionStatus::Normal));
    // the app reads and answers: the rest flows
    h.finish_all(a);
    h.finish_all(a);
    h.finish_all(a);
    assert_eq!(h.state(a).sent.len(), 4);
    assert_eq!(h.d.queue_lengths(a), Some((0, 0)));
    // ordering is preserved
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE", "MOVE", "MOVE"]);
}

#[test]
fn would_block_with_nothing_in_flight_breaks_the_channel() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.fakes[&a].borrow_mut().capacity = 0;
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(h.d.connection_status(a), Some(ConnectionStatus::Broken));
    assert!(h.take_effects().contains(&Effect::InputChannelBroken { token: a }));
    assert_eq!(h.d.queue_lengths(a), Some((0, 0)));
    // no more events are enqueued for a broken connection
    h.fakes[&a].borrow_mut().capacity = usize::MAX;
    h.motion(AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 11.0, 10.0)]);
    assert!(h.state(a).sent.is_empty());
}

#[test]
fn dead_peer_breaks_the_channel() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.fakes[&a].borrow_mut().dead = true;
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(h.d.connection_status(a), Some(ConnectionStatus::Broken));
    assert!(h.take_effects().contains(&Effect::InputChannelBroken { token: a }));
}

#[test]
fn other_send_errors_break_the_channel_too() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.fakes[&a].borrow_mut().fail_next_send = Some(Status::Errno(-5));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(h.d.connection_status(a), Some(ConnectionStatus::Broken));
}

#[test]
fn consumer_hangup_removes_the_connection_and_notifies() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.fakes[&a].borrow_mut().dead = true;
    h.d.poll_connection(h.now, a);
    assert_eq!(h.d.connection_status(a), None);
    assert!(h.take_effects().contains(&Effect::InputChannelBroken { token: a }));
    h.tick();
    // an event for the removed window now has no target
    h.motion(AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 11.0, 10.0)]);
    assert!(h.d.next_wakeup().is_none());
}

#[test]
fn explicit_unregistration_is_silent() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.take_effects();
    h.d.remove_input_channel(a).unwrap();
    assert!(!h.take_effects().iter().any(|e| matches!(e, Effect::InputChannelBroken { .. })));
    assert!(h.d.remove_input_channel(a).is_err());
    assert_eq!(h.d.next_wakeup(), None); // ANR tracker forgot the connection
}

#[test]
fn monitor_anr_uses_the_monitor_pid() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let (mc, ms) = rbinput::conn::FakeConnection::new("mon");
    let mt = Token(900);
    h.d.add_focus_monitor(0, mt, mc, 4242).unwrap();
    h.fakes.insert(mt, ms);
    h.focus(1);
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    h.finish_all(a); // only the window answers
    h.take_effects();
    h.tick_after(5_000);
    let u = unresponsive(&h.take_effects());
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].0, mt);
    assert_eq!(u[0].1, Some(4242));
    // an unresponsive monitor stops receiving keys
    h.finish_all(a);
    h.key(AKEY_EVENT_ACTION_UP, AKEYCODE_A);
    let monitor_keys = h.state(mt).keys().len();
    assert!(monitor_keys <= 2); // DOWN + the synthesized cancel
}

// ---------------------------------------------------------------------------- injection

fn key_event(action: i32, code: i32) -> KeyEvent {
    KeyEvent {
        id: 0,
        device_id: 99,
        source: AINPUT_SOURCE_KEYBOARD,
        display_id: -1,
        action,
        flags: 0,
        key_code: code,
        scan_code: 0,
        meta_state: 0,
        repeat_count: 0,
        down_time: 0,
        event_time: 0,
    }
}

fn motion_event(action: i32, x: f32, y: f32) -> MotionEvent {
    MotionEvent {
        id: 0,
        device_id: 99,
        source: AINPUT_SOURCE_TOUCHSCREEN,
        display_id: -1,
        action,
        action_button: 0,
        flags: 0,
        meta_state: 0,
        button_state: 0,
        classification: 0,
        edge_flags: 0,
        x_precision: 1.0,
        y_precision: 1.0,
        x_cursor_position: f32::NAN,
        y_cursor_position: f32::NAN,
        down_time: 0,
        event_time: 0,
        pointers: vec![PointerProperties::finger(0)],
        coords: vec![PointerCoords::xy(x, y)],
        transform: Transform::IDENTITY,
        raw_transform: Transform::IDENTITY,
        hmac: [0; 32],
    }
}

fn injection_results(fx: &[Effect]) -> Vec<(InjectionId, InjectionResult)> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::InjectionResult { id, result } => Some((*id, *result)),
            _ => None,
        })
        .collect()
}

#[test]
fn async_key_injection_succeeds_immediately_and_is_delivered_as_virtual_keyboard() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    let ticket = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::None, 30_000 * MS, 0);
    assert_eq!(ticket.result, Some(InjectionResult::Succeeded));
    h.tick();
    let s = h.state(a);
    let k = s.keys()[0];
    assert_eq!(k.device_id, VIRTUAL_KEYBOARD_ID);
    assert_eq!(k.key_code, AKEYCODE_A);
    assert!(s.sent.last().unwrap().seq != 0);
}

#[test]
fn injection_without_a_target_fails() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    let ticket = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::WaitForResult, 30_000 * MS, 0);
    assert_eq!(ticket.result, None);
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(ticket.id, InjectionResult::Failed)]);
}

#[test]
fn wait_for_result_reports_when_dispatched() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::WaitForResult, 30_000 * MS, 0);
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::Succeeded)]);
}

#[test]
fn wait_for_finished_reports_after_the_app_answers() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::WaitForFinished, 30_000 * MS, 0);
    h.tick();
    assert!(injection_results(&h.take_effects()).is_empty());
    h.finish_all(a);
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::Succeeded)]);
}

#[test]
fn wait_for_finished_times_out() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    // like InputManagerService: injected keys do not auto-repeat
    let t = h.d.inject(
        h.now,
        InjectEvent::Key(key_event(0, AKEYCODE_A)),
        None,
        InjectionSync::WaitForFinished,
        1_000 * MS,
        POLICY_FLAG_DISABLE_KEY_REPEAT,
    );
    h.tick();
    assert!(injection_results(&h.take_effects()).is_empty());
    assert_eq!(h.d.next_wakeup(), Some(h.now + 1_000 * MS));
    h.tick_after(1_000);
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::TimedOut)]);
    // a late answer does not produce a second report
    h.finish_all(a);
    assert!(injection_results(&h.take_effects()).is_empty());
}

#[test]
fn targeted_injection_only_reaches_windows_of_that_uid() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    let uid = h.windows[0].owner_uid;
    // matching uid: delivered
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), Some(uid), InjectionSync::WaitForResult, 30_000 * MS, 0);
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::Succeeded)]);
    h.finish_all(a);
    // mismatch
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(1, AKEYCODE_A)), Some(uid + 1), InjectionSync::WaitForResult, 30_000 * MS, 0);
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::TargetMismatch)]);
    assert_eq!(h.state(a).describe(), ["FOCUS(true)", "KEY_DOWN"]);
}

#[test]
fn targeted_touch_injection_mismatch() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let uid = h.windows[0].owner_uid;
    let t = h.d.inject(
        h.now,
        InjectEvent::Motion(motion_event(AMOTION_EVENT_ACTION_DOWN, 10.0, 10.0)),
        Some(uid + 5),
        InjectionSync::WaitForResult,
        30_000 * MS,
        0,
    );
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::TargetMismatch)]);
    assert!(actions(&h.state(a)).is_empty());
}

#[test]
fn injected_touch_is_routed_like_a_real_one() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    for (action, x) in [(AMOTION_EVENT_ACTION_DOWN, 10.0), (AMOTION_EVENT_ACTION_MOVE, 12.0), (AMOTION_EVENT_ACTION_UP, 12.0)] {
        let t = h.d.inject(h.now, InjectEvent::Motion(motion_event(action, x, 10.0)), None, InjectionSync::None, 30_000 * MS, 0);
        assert_eq!(t.result, Some(InjectionResult::Succeeded));
        h.advance(5);
        h.tick();
    }
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE", "UP"]);
    assert_eq!(h.state(a).motions()[0].device_id, VIRTUAL_KEYBOARD_ID);
    assert_eq!(h.state(a).motions()[0].display_id, 0); // pointer events default to display 0
}

#[test]
fn injected_coordinates_honor_the_injected_transform() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let mut ev = motion_event(AMOTION_EVENT_ACTION_DOWN, 10.0, 10.0);
    ev.transform = Transform::scale(2.0, 2.0); // the injector speaks a space that is 2x the display
    h.d.inject(h.now, InjectEvent::Motion(ev), None, InjectionSync::None, 30_000 * MS, 0);
    h.tick();
    assert_eq!(h.state(a).motions()[0].pointers[0].1.x(), 20.0);
}

#[test]
fn invalid_injection_fails_immediately() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(9, AKEYCODE_A)), None, InjectionSync::WaitForResult, 30_000 * MS, 0);
    assert_eq!(t.result, Some(InjectionResult::Failed));
    let mut bad = motion_event(AMOTION_EVENT_ACTION_DOWN, 1.0, 1.0);
    bad.pointers.push(PointerProperties::finger(1));
    bad.coords.push(PointerCoords::xy(2.0, 2.0));
    let t = h.d.inject(h.now, InjectEvent::Motion(bad), None, InjectionSync::None, 30_000 * MS, 0);
    assert_eq!(t.result, Some(InjectionResult::Failed));
}

#[test]
fn accessibility_injection_sets_the_flag() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::None, 30_000 * MS, POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY);
    h.d.inject(
        h.now,
        InjectEvent::Motion(motion_event(AMOTION_EVENT_ACTION_DOWN, 10.0, 10.0)),
        None,
        InjectionSync::None,
        30_000 * MS,
        POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY,
    );
    h.tick_after(600); // the key waits for the earlier focus event ack? it was finished: no wait
    let s = h.state(a);
    assert!(s.keys()[0].flags & AKEY_EVENT_FLAG_IS_ACCESSIBILITY_EVENT != 0);
    assert!(s.motions()[0].flags & AMOTION_EVENT_FLAG_IS_ACCESSIBILITY_EVENT != 0);
}

#[test]
fn pending_injection_fails_when_dispatch_is_disabled() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.d.set_input_dispatch_mode(h.now, true, true); // frozen: nothing moves
    let t = h.d.inject(h.now, InjectEvent::Motion(motion_event(AMOTION_EVENT_ACTION_DOWN, 10.0, 10.0)), None, InjectionSync::WaitForResult, 30_000 * MS, 0);
    h.tick();
    assert!(injection_results(&h.take_effects()).is_empty());
    h.d.set_input_dispatch_mode(h.now, false, false); // disabled: queue dropped
    h.tick();
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::Failed)]);
}

#[test]
fn wait_for_result_times_out_when_the_event_is_stuck() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.d.set_focused_application(0, Some(ApplicationInfo::new("app", Token(5)))); // key will wait for a focused window
    let t = h.d.inject(h.now, InjectEvent::Key(key_event(0, AKEYCODE_A)), None, InjectionSync::WaitForResult, 2_000 * MS, 0);
    h.tick();
    assert!(injection_results(&h.take_effects()).is_empty());
    h.tick_after(2_000);
    assert_eq!(injection_results(&h.take_effects()), vec![(t.id, InjectionResult::TimedOut)]);
}
