//! A captured mouse (`View.requestPointerCapture()`): the relative stream of `MouseAssembler` through the dispatcher to the window that has
//! the capture, and the rules around it (focus, release, windows that are not the origin).

mod common;

use common::*;
use rbinput::consts::*;
use rbinput::dispatcher::*;
use rbinput::geom::Rect;
use rbinput::ingress::MouseAssembler;
use rbinput::transport::MessageBody;
use rbinput::Token;

const FULL: Rect = Rect::new(0, 0, 1000, 1000);

fn captured_window(h: &mut H) -> Token {
    let a = h.add_window(1, FULL);
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Absolute);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    h.finish_all(a);
    a
}

fn send(h: &mut H, v: Vec<rbinput::event::NotifyMotionArgs>) {
    for mut a in v {
        a.device_id = 3;
        h.d.notify_motion(h.now, &a).unwrap();
    }
    h.tick();
}

#[test]
fn relative_mouse_events_reach_the_window_that_has_the_capture_with_their_deltas() {
    let mut h = H::new();
    let a = captured_window(&mut h);
    let mut m = MouseAssembler::new(3, 0);
    send(&mut h, m.set_captured(1, true));
    send(&mut h, m.relative_motion(2, 7.0, -3.0));
    h.finish_all(a);
    send(&mut h, m.button(3, AMOTION_EVENT_BUTTON_PRIMARY, true));
    h.finish_all(a);
    send(&mut h, m.relative_motion(4, 1.0, 1.0));
    send(&mut h, m.scroll(5, 1.0, 0.0));
    h.finish_all(a);
    send(&mut h, m.button(6, AMOTION_EVENT_BUTTON_PRIMARY, false));
    h.finish_all(a);
    assert_eq!(actions(&h.state(a)), ["MOVE", "DOWN", "BUTTON_PRESS", "MOVE", "SCROLL", "BUTTON_RELEASE", "UP"]);
    let s = h.state(a);
    let ms = s.motions();
    assert!(ms.iter().all(|b| b.source as u32 == AINPUT_SOURCE_MOUSE_RELATIVE && b.device_id == 3));
    // the window transform never touches the deltas of a relative source
    assert_eq!((ms[0].pointers[0].1.x(), ms[0].pointers[0].1.y()), (7.0, -3.0));
    assert_eq!(ms[0].pointers[0].1.get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_X), 7.0);
    assert_eq!(ms[0].pointers[0].1.get_axis_value(AMOTION_EVENT_AXIS_RELATIVE_Y), -3.0);
    assert!(ms[0].x_cursor_position.is_nan());
    assert_eq!(ms[2].button_state, AMOTION_EVENT_BUTTON_PRIMARY);
    assert_eq!(ms[4].pointers[0].1.get_axis_value(AMOTION_EVENT_AXIS_VSCROLL), 1.0);
}

#[test]
fn the_window_is_told_when_the_capture_ends_and_the_mouse_stream_is_absolute_again() {
    let mut h = H::new();
    let a = captured_window(&mut h);
    assert_eq!(h.state(a).describe().iter().filter(|k| *k == "CAPTURE(true)").count(), 1);
    // releasePointerCapture(): the app asks for UNCAPTURED, the source acks
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Uncaptured);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    assert!(!req.is_enable());
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    assert_eq!(h.state(a).describe().last().unwrap(), "CAPTURE(false)");
    assert_eq!(h.d.window_with_pointer_capture(), None);
    // the user's desktop taking the focus away while a window has it: told as well, once
    h.finish_all(a);
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Relative);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    h.finish_all(a);
    assert_eq!(h.d.window_with_pointer_capture(), Some(a));
    h.d.force_release_pointer_capture(h.now);
    h.tick();
    let fx = h.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::SetPointerCapture { request } if !request.is_enable())));
    assert_eq!(h.state(a).describe().last().unwrap(), "CAPTURE(false)");
    assert_eq!(h.d.window_with_pointer_capture(), None);
    // nothing left to release: no second message
    let n = h.state(a).describe().len();
    h.d.force_release_pointer_capture(h.now);
    h.tick();
    assert_eq!(h.state(a).describe().len(), n);
    let _ = MessageBody::Finished;
}

#[test]
fn a_window_that_is_not_at_the_display_origin_still_gets_untransformed_deltas() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(300, 200, 800, 900));
    h.window_mut(1).transform = rbinput::geom::Transform::for_window(300.0, 200.0, 1.0);
    h.push_windows();
    h.focus(1);
    h.finish_all(a);
    h.take_effects();
    h.d.request_pointer_capture(h.now, a, PointerCaptureMode::Relative);
    let req = match &h.take_effects()[..] {
        [Effect::SetPointerCapture { request }] => *request,
        other => panic!("{other:?}"),
    };
    h.d.notify_pointer_capture_changed(h.now, req);
    h.tick();
    h.finish_all(a);
    let mut m = MouseAssembler::new(3, 0);
    send(&mut h, m.set_captured(1, true));
    send(&mut h, m.relative_motion(2, 4.0, 9.0));
    let s = h.state(a);
    let b = s.motions().into_iter().next().unwrap();
    assert_eq!((b.pointers[0].1.x(), b.pointers[0].1.y()), (4.0, 9.0));
}
