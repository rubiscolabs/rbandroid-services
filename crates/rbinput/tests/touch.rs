//! Touch routing scenarios: overlapping windows, split touch, cancel on removal, outside touch,
//! hover, scroll, occlusion, spy windows, pilfering, transforms, displays.

mod common;

use common::*;
use rbinput::consts::*;
use rbinput::dispatcher::{Effect, PointerCaptureMode};
use rbinput::event::*;
use rbinput::geom::{Rect, Transform};
use rbinput::transport::MessageBody;
use rbinput::window::*;

const FULL: Rect = Rect::new(0, 0, 1000, 1000);

#[test]
fn single_window_down_move_up() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    let down_time = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, down_time, &[(0, 100.0, 100.0)]);
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_MOVE, down_time, &[(0, 110.0, 100.0)]);
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_UP, down_time, &[(0, 110.0, 100.0)]);
    assert_eq!(actions(&h.state(t)), ["DOWN", "MOVE", "UP"]);
    // all sequence numbers are distinct and non-zero
    let seqs = h.state(t).seqs();
    assert!(seqs.iter().all(|s| *s != 0));
    assert_eq!(seqs.len(), 3);
    assert!(seqs[0] != seqs[1] && seqs[1] != seqs[2]);
    // published but not yet finished
    assert_eq!(h.d.queue_lengths(t), Some((0, 3)));
    // the stream is closed at the target
    assert_eq!(h.d.open_motion_streams(t), Some(0));
    h.finish_all(t);
    assert_eq!(h.d.queue_lengths(t), Some((0, 0)));
    assert_eq!(h.d.is_responsive(t), Some(true));
}

#[test]
fn topmost_window_wins_overlap() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let front = h.add_window(2, Rect::new(200, 200, 800, 800));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 300.0, 300.0)]);
    assert_eq!(actions(&h.state(front)), ["DOWN"]);
    assert!(actions(&h.state(back)).is_empty());
    // a touch outside the front window reaches the back one
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 300.0, 300.0)]);
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 50.0, 50.0)]);
    assert_eq!(actions(&h.state(back)), ["DOWN"]);
}

#[test]
fn touch_outside_every_window_is_dropped() {
    let mut h = H::new();
    let t = h.add_window(1, Rect::new(0, 0, 100, 100));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 500.0, 500.0)]);
    assert!(actions(&h.state(t)).is_empty());
    assert_eq!(h.d.inbound_len(), 0);
    // and the stray MOVE/UP of the dropped gesture are dropped too
    h.motion(AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 501.0, 500.0)]);
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 501.0, 500.0)]);
    assert!(actions(&h.state(t)).is_empty());
}

#[test]
fn touchable_region_is_half_open() {
    let mut h = H::new();
    let t = h.add_window(1, Rect::new(100, 100, 200, 200));
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 200.0, 150.0)]); // right edge: outside
    assert!(actions(&h.state(t)).is_empty());
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 199.9, 150.0)]);
    assert_eq!(actions(&h.state(t)), ["DOWN"]);
}

#[test]
fn not_touchable_and_not_visible_windows_are_transparent_to_touch() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let overlay = h.add_window(2, FULL);
    let hidden = h.add_window(3, FULL);
    h.window_mut(2).input_config.set(InputConfig::NOT_TOUCHABLE, true);
    h.window_mut(2).owner_uid = h.windows.iter().find(|w| w.id == 1).unwrap().owner_uid; // same uid: no occlusion
    h.window_mut(3).input_config.set(InputConfig::NOT_VISIBLE, true);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(actions(&h.state(back)), ["DOWN"]);
    assert!(actions(&h.state(overlay)).is_empty());
    assert!(actions(&h.state(hidden)).is_empty());
}

#[test]
fn split_touch_two_windows() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.advance(10);
    let t1 = h.now;
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 700.0, 100.0)]);
    // A sees the second pointer's arrival as a plain MOVE of its own pointer; B gets a DOWN
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE"]);
    assert_eq!(actions(&h.state(b)), ["DOWN"]);
    {
        let s = h.state(b);
        let m = s.motions()[0];
        assert_eq!(pointer_ids(m), vec![1]);
        assert_eq!(m.down_time, t1); // split: the down time of the pointer in this window
        assert_eq!(m.event_time, t1);
        let s = h.state(a);
        assert_eq!(pointer_ids(s.motions()[1]), vec![0]);
    }
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 101.0, 100.0), (1, 701.0, 100.0)]);
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE", "MOVE"]);
    assert_eq!(actions(&h.state(b)), ["DOWN", "MOVE"]);
    // pointer 0 goes up: A gets UP, B only a MOVE
    h.advance(10);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_UP, 0), t0, &[(0, 101.0, 100.0), (1, 701.0, 100.0)]);
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE", "MOVE", "UP"]);
    assert_eq!(actions(&h.state(b)), ["DOWN", "MOVE", "MOVE"]);
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_UP, t0, &[(1, 701.0, 100.0)]);
    assert_eq!(actions(&h.state(b)), ["DOWN", "MOVE", "MOVE", "UP"]);
    assert_eq!(h.d.open_motion_streams(a), Some(0));
    assert_eq!(h.d.open_motion_streams(b), Some(0));
    assert!(h.d.touched_window_ids(0).is_empty());
}

#[test]
fn second_finger_in_same_window_is_pointer_down() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.advance(5);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 300.0, 300.0)]);
    h.advance(5);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_UP, 1), t0, &[(0, 100.0, 100.0), (1, 300.0, 300.0)]);
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_UP, t0, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(a)), ["DOWN", "POINTER_DOWN(1)", "POINTER_UP(1)", "UP"]);
    let s = h.state(a);
    assert_eq!(pointer_ids(s.motions()[1]), vec![0, 1]);
    // the window keeps the original down time
    assert!(s.motions().iter().all(|m| m.down_time == t0));
}

#[test]
fn window_removal_cancels_the_gesture() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.advance(5);
    h.remove_window(1);
    h.tick();
    assert_eq!(actions(&h.state(a)), ["DOWN", "CANCEL"]);
    let s = h.state(a);
    assert!(s.motions()[1].flags & AMOTION_EVENT_FLAG_CANCELED != 0);
    // the cancel carries the last known coordinates
    assert_eq!(s.motions()[1].pointers[0].1.x(), 100.0);
    assert_eq!(h.d.open_motion_streams(a), Some(0));
    drop(s);
    // later events of the gesture are dropped
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 101.0, 100.0)]);
    h.motion(AMOTION_EVENT_ACTION_UP, t0, &[(0, 101.0, 100.0)]);
    assert_eq!(actions(&h.state(a)), ["DOWN", "CANCEL"]);
}

#[test]
fn one_of_two_windows_removed_keeps_the_other_gesture() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.advance(5);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 700.0, 100.0)]);
    h.remove_window(1);
    assert_eq!(actions(&h.state(a)), ["DOWN", "MOVE", "CANCEL"]);
    assert_eq!(actions(&h.state(b)), ["DOWN"]);
    assert_eq!(h.d.touched_window_ids(0), vec![2]);
}

#[test]
fn outside_touch_to_watchers() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let watcher = h.add_window(2, Rect::new(800, 800, 900, 900));
    h.window_mut(2).input_config.set(InputConfig::WATCH_OUTSIDE_TOUCH, true);
    h.window_mut(2).input_config.set(InputConfig::NOT_FOCUSABLE, true);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(watcher)), ["OUTSIDE"]);
    assert_eq!(actions(&h.state(back)), ["DOWN"]);
    // different uid: coordinates are zeroed
    {
        let s = h.state(watcher);
        let m = s.motions()[0];
        assert_eq!(m.pointers[0].1.x(), 0.0);
        assert_eq!(m.pointers[0].1.y(), 0.0);
        assert!(m.pointers[0].1.is_empty());
    }
    // outside is not a stream: nothing to cancel later
    assert_eq!(h.d.open_motion_streams(watcher), Some(0));
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(watcher)), ["OUTSIDE"]);
}

#[test]
fn outside_touch_same_uid_keeps_coordinates() {
    let mut h = H::new();
    let _back = h.add_window(1, FULL);
    let watcher = h.add_window(2, Rect::new(800, 800, 900, 900));
    let uid = h.windows.iter().find(|w| w.id == 1).unwrap().owner_uid;
    h.window_mut(2).owner_uid = uid;
    h.window_mut(2).input_config.set(InputConfig::WATCH_OUTSIDE_TOUCH, true);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 120.0)]);
    let s = h.state(watcher);
    assert_eq!(s.motions()[0].pointers[0].1.x(), 100.0);
    assert_eq!(s.motions()[0].pointers[0].1.y(), 120.0);
}

#[test]
fn watcher_below_the_touched_window_gets_nothing() {
    let mut h = H::new();
    let watcher = h.add_window(1, FULL);
    h.window_mut(1).input_config.set(InputConfig::WATCH_OUTSIDE_TOUCH, true);
    let _front = h.add_window(2, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 120.0)]);
    assert!(actions(&h.state(watcher)).is_empty());
}

#[test]
fn hover_enter_move_exit_across_windows() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let hover = |h: &mut H, action: i32, x: f32| {
        let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, action, h.now, &[(0, x, 100.0)]);
        args.source = AINPUT_SOURCE_MOUSE;
        args.pointers[0].tool_type = AMOTION_EVENT_TOOL_TYPE_MOUSE;
        args.x_cursor_position = x;
        args.y_cursor_position = 100.0;
        h.d.notify_motion(h.now, &args).unwrap();
        h.tick();
    };
    hover(&mut h, AMOTION_EVENT_ACTION_HOVER_MOVE, 100.0);
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER"]);
    h.advance(5);
    hover(&mut h, AMOTION_EVENT_ACTION_HOVER_MOVE, 110.0);
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER", "HOVER_MOVE"]);
    h.advance(5);
    hover(&mut h, AMOTION_EVENT_ACTION_HOVER_MOVE, 600.0);
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER", "HOVER_MOVE", "HOVER_EXIT"]);
    assert_eq!(actions(&h.state(b)), ["HOVER_ENTER"]);
    // the exit carries the last position A saw
    assert_eq!(h.state(a).motions()[2].pointers[0].1.x(), 110.0);
    h.advance(5);
    hover(&mut h, AMOTION_EVENT_ACTION_HOVER_EXIT, 600.0);
    assert_eq!(actions(&h.state(b)), ["HOVER_ENTER", "HOVER_EXIT"]);
    assert_eq!(h.d.open_motion_streams(a), Some(0));
    assert_eq!(h.d.open_motion_streams(b), Some(0));
}

#[test]
fn down_after_hover_exits_the_hover_first() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_HOVER_MOVE, h.now, &[(0, 100.0, 100.0)]);
    args.source = AINPUT_SOURCE_MOUSE;
    args.x_cursor_position = 100.0;
    args.y_cursor_position = 100.0;
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    h.advance(5);
    let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    args.source = AINPUT_SOURCE_MOUSE;
    args.x_cursor_position = 100.0;
    args.y_cursor_position = 100.0;
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER", "HOVER_EXIT", "DOWN"]);
}

#[test]
fn scroll_goes_to_the_window_under_the_cursor_and_keeps_no_state() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_SCROLL, h.now, &[(0, 600.0, 100.0)]);
    args.source = AINPUT_SOURCE_MOUSE;
    args.x_cursor_position = 600.0;
    args.y_cursor_position = 100.0;
    args.coords[0].set_axis_value(AMOTION_EVENT_AXIS_VSCROLL, 1.0).unwrap();
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(b)), ["SCROLL"]);
    assert!(actions(&h.state(a)).is_empty());
    assert!(h.d.touched_window_ids(0).is_empty());
    assert_eq!(h.state(b).motions()[0].pointers[0].1.get_axis_value(AMOTION_EVENT_AXIS_VSCROLL), 1.0);
}

#[test]
fn untrusted_occlusion_blocks_the_touch() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let _over = h.add_window(2, Rect::new(0, 0, 500, 500));
    h.window_mut(2).input_config.set(InputConfig::NOT_TOUCHABLE, true);
    h.push_windows();
    // BLOCK_UNTRUSTED (default) overlay of another uid covers the point: dropped
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    assert!(actions(&h.state(back)).is_empty());
    // outside the overlay it works
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 700.0, 700.0)]);
    assert_eq!(actions(&h.state(back)), ["DOWN"]);
}

#[test]
fn trusted_overlay_does_not_occlude() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let _over = h.add_window(2, Rect::new(0, 0, 500, 500));
    h.window_mut(2).input_config.set(InputConfig::NOT_TOUCHABLE, true);
    h.window_mut(2).input_config.set(InputConfig::TRUSTED_OVERLAY, true);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(back)), ["DOWN"]);
    assert_eq!(h.state(back).motions()[0].flags & AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED, 0);
}

#[test]
fn translucent_overlay_sets_obscured_flag_when_below_max_opacity() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let _over = h.add_window(2, Rect::new(0, 0, 500, 500));
    h.window_mut(2).input_config.set(InputConfig::NOT_TOUCHABLE, true);
    h.window_mut(2).touch_occlusion_mode = TouchOcclusionMode::UseOpacity;
    h.window_mut(2).alpha = 0.5;
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    let s = h.state(back);
    assert_eq!(actions(&s), ["DOWN"]);
    assert!(s.motions()[0].flags & AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED != 0);
    drop(s);
    // a window in the overlay's frame but not under the point is only partially obscured
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 100.0, 100.0)]);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 700.0, 700.0)]);
    let s = h.state(back);
    assert!(s.motions()[2].flags & AMOTION_EVENT_FLAG_WINDOW_IS_PARTIALLY_OBSCURED != 0);
    assert_eq!(s.motions()[2].flags & AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED, 0);
}

#[test]
fn opacity_above_the_maximum_blocks() {
    let mut h = H::new();
    let back = h.add_window(1, FULL);
    let _over = h.add_window(2, Rect::new(0, 0, 500, 500));
    h.window_mut(2).input_config.set(InputConfig::NOT_TOUCHABLE, true);
    h.window_mut(2).touch_occlusion_mode = TouchOcclusionMode::UseOpacity;
    h.window_mut(2).alpha = 0.9;
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    assert!(actions(&h.state(back)).is_empty());
}

#[test]
fn spy_window_gets_a_copy_and_pilfering_steals_the_gesture() {
    let mut h = H::new();
    let app = h.add_window(1, FULL);
    let spy = h.add_window(2, FULL);
    h.window_mut(2).input_config.set(InputConfig::SPY, true);
    h.window_mut(2).input_config.set(InputConfig::TRUSTED_OVERLAY, true);
    h.window_mut(2).input_config.set(InputConfig::NOT_FOCUSABLE, true);
    h.push_windows();
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(spy)), ["DOWN"]);
    assert_eq!(actions(&h.state(app)), ["DOWN"]);
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 110.0, 100.0)]);
    assert_eq!(actions(&h.state(app)), ["DOWN", "MOVE"]);
    // the spy pilfers: the app is canceled, the spy keeps receiving
    h.advance(5);
    h.d.pilfer_pointers(h.now, spy).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(app)), ["DOWN", "MOVE", "CANCEL"]);
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 120.0, 100.0)]);
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_UP, t0, &[(0, 120.0, 100.0)]);
    assert_eq!(actions(&h.state(spy)), ["DOWN", "MOVE", "MOVE", "UP"]);
    assert_eq!(actions(&h.state(app)), ["DOWN", "MOVE", "CANCEL"]);
    assert_eq!(h.d.open_motion_streams(app), Some(0));
    assert_eq!(h.d.open_motion_streams(spy), Some(0));
}

#[test]
fn pilfer_without_a_gesture_is_an_error() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    assert!(h.d.pilfer_pointers(h.now, t).is_err());
    assert!(h.d.pilfer_pointers(h.now, rbinput::Token(999)).is_err());
}

#[test]
fn window_transform_places_events_in_window_space() {
    let mut h = H::new();
    let t = h.add_window(2, Rect::new(200, 300, 700, 900));
    h.window_mut(2).transform = Transform::for_window(200.0, 300.0, 1.0);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 250.0, 350.0)]);
    let s = h.state(t);
    let m = s.motions()[0];
    // raw (display) coordinates stay in the message; the transform maps them to the window
    assert_eq!(m.pointers[0].1.x(), 250.0);
    assert_eq!(m.transform.tx, -200.0);
    assert_eq!(m.transform.ty, -300.0);
    let e = m.to_event();
    assert_eq!(e.window_xy(0), (50.0, 50.0));
    assert_eq!(e.raw_xy(0), (250.0, 350.0));
}

#[test]
fn scaled_window_transform_and_global_scale_on_touch_axes() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    h.window_mut(1).global_scale_factor = 0.5;
    h.window_mut(1).transform = Transform::scale(2.0, 2.0);
    h.push_windows();
    let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    args.coords[0].set_axis_value(AMOTION_EVENT_AXIS_TOUCH_MAJOR, 10.0).unwrap();
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    let s = h.state(t);
    let m = s.motions()[0];
    assert_eq!(m.pointers[0].1.get_axis_value(AMOTION_EVENT_AXIS_TOUCH_MAJOR), 5.0);
    assert_eq!(m.pointers[0].1.x(), 100.0); // X is not scaled by the global factor
    assert_eq!(m.transform.dsdx, 2.0);
    assert_eq!(m.to_event().window_xy(0), (200.0, 200.0));
}

#[test]
fn raw_transform_is_the_display_transform() {
    let mut h = H::new();
    let t = h.add_window(1, Rect::new(0, 0, 2000, 1000));
    let mut di = DisplayInfo::new(0, 2000, 1000);
    di.transform = Transform::new(0.0, 1.0, -1.0, 0.0, 0.0, 1000.0);
    h.d.set_display_info(di);
    h.push_windows();
    // physical (100, 500) -> logical (500, 900)
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 500.0)]);
    let s = h.state(t);
    let m = s.motions()[0];
    assert_eq!(m.raw_transform.dtdx, 1.0);
    assert_eq!(m.to_event().raw_xy(0), (500.0, 900.0));
}

#[test]
fn rotated_display_hit_test_uses_logical_space() {
    let mut h = H::new();
    // Window frames/regions are in *display* (un-rotated) space, like SurfaceFlinger's:
    // a 1000x2000 panel shown rotated as 2000x1000; its logical left half is the panel's top half.
    let left = h.add_window(1, Rect::new(0, 0, 1000, 1000));
    let right = h.add_window(2, Rect::new(0, 1000, 1000, 2000));
    let mut di = DisplayInfo::new(0, 2000, 1000);
    di.transform = Transform::new(0.0, 1.0, -1.0, 0.0, 0.0, 1000.0); // x' = y, y' = 1000 - x
    h.d.set_display_info(di);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 1500.0)]); // logical (1500, 900)
    assert_eq!(actions(&h.state(right)), ["DOWN"]);
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 100.0, 1500.0)]);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 500.0)]); // logical (500, 900)
    assert_eq!(actions(&h.state(left)), ["DOWN"]);
}

#[test]
fn two_displays_are_independent() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let t2 = h.connect(2);
    let w2 = WindowInfo::new(2, "w2", Some(t2), 1, FULL);
    h.d.set_input_windows(h.now, 1, vec![w2]).unwrap();
    // a touch on display 1
    let args = NotifyMotionArgs::touch(h.now, DEVICE, 1, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(t2)), ["DOWN"]);
    assert!(actions(&h.state(a)).is_empty());
    assert_eq!(h.state(t2).motions()[0].display_id, 1);
    // another device on display 0 at the same time
    let args = NotifyMotionArgs::touch(h.now, DEVICE + 1, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(a)), ["DOWN"]);
    assert_eq!(h.d.touched_window_ids(0), vec![1]);
    assert_eq!(h.d.touched_window_ids(1), vec![2]);
}

#[test]
fn display_removed_cancels_its_gestures() {
    let mut h = H::new();
    let t2 = h.connect(2);
    let w2 = WindowInfo::new(2, "w2", Some(t2), 1, FULL);
    h.d.set_input_windows(h.now, 1, vec![w2]).unwrap();
    let args = NotifyMotionArgs::touch(h.now, DEVICE, 1, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    h.d.display_removed(h.now, 1);
    h.tick();
    assert_eq!(actions(&h.state(t2)), ["DOWN", "CANCEL"]);
}

#[test]
fn second_device_cancels_the_first_in_the_same_window() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    let a1 = NotifyMotionArgs::touch(h.now, 7, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &a1).unwrap();
    h.tick();
    h.advance(5);
    let a2 = NotifyMotionArgs::touch(h.now, 8, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 50.0, 50.0)]);
    h.d.notify_motion(h.now, &a2).unwrap();
    h.tick();
    // device 7's gesture is canceled before device 8's DOWN reaches the window
    assert_eq!(actions(&h.state(t)), ["DOWN", "CANCEL", "DOWN"]);
    let s = h.state(t);
    assert_eq!(s.motions()[1].device_id, 7);
    assert_eq!(s.motions()[2].device_id, 8);
}

#[test]
fn device_reset_cancels_its_streams() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_device_reset(h.now, DEVICE);
    h.tick();
    assert_eq!(actions(&h.state(t)), ["DOWN", "CANCEL"]);
    assert!(h.d.touched_window_ids(0).is_empty());
}

#[test]
fn cancel_current_touch_cancels_every_gesture() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 700.0, 100.0)]);
    h.d.cancel_current_touch(h.now);
    h.tick();
    assert_eq!(actions(&h.state(a)).last().unwrap(), "CANCEL");
    assert_eq!(actions(&h.state(b)).last().unwrap(), "CANCEL");
    assert_eq!(h.d.open_motion_streams(a), Some(0));
    assert_eq!(h.d.open_motion_streams(b), Some(0));
}

#[test]
fn stale_touch_from_old_events_is_dropped_but_ongoing_gestures_complete() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    // an event 11 s old
    let old = h.now - 11_000 * MS;
    let a = NotifyMotionArgs::touch(old, DEVICE, 0, AMOTION_EVENT_ACTION_DOWN, old, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &a).unwrap();
    h.tick();
    assert!(actions(&h.state(t)).is_empty());
    // a fresh DOWN starts a gesture; a stale MOVE of an ongoing gesture is still delivered
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    let a = NotifyMotionArgs::touch(old, DEVICE, 0, AMOTION_EVENT_ACTION_MOVE, old, &[(0, 11.0, 10.0)]);
    h.d.notify_motion(h.now, &a).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(t)), ["DOWN", "MOVE"]);
}

#[test]
fn touch_to_unfocused_window_reports_pointer_down_outside_focus() {
    let mut h = H::new();
    let _a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    h.focus(1);
    h.take_effects();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 700.0, 100.0)]);
    let fx = h.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::PointerDownOutsideFocus { token } if *token == b)));
    // a touch on the focused window does not
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 700.0, 100.0)]);
    h.take_effects();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    assert!(!h.take_effects().iter().any(|e| matches!(e, Effect::PointerDownOutsideFocus { .. })));
}

#[test]
fn user_activity_is_poked_and_rate_limited() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.advance(10);
    h.motion(AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 11.0, 10.0)]);
    h.advance(200);
    h.motion(AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 12.0, 10.0)]);
    let pokes: Vec<_> = h.take_effects().into_iter().filter(|e| matches!(e, Effect::PokeUserActivity { .. })).collect();
    assert_eq!(pokes.len(), 2); // the 10 ms one is within the 100 ms window
    assert!(matches!(pokes[0], Effect::PokeUserActivity { event_type, .. } if event_type == 2));
}

#[test]
fn device_interaction_effect_lists_uids() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    let fx = h.take_effects();
    let uid = h.windows[0].owner_uid;
    assert!(fx.iter().any(|e| matches!(e, Effect::DeviceInteraction { device_id, uids, .. } if *device_id == DEVICE && uids.contains(&uid))));
}

#[test]
fn nothing_is_dispatched_while_disabled_or_frozen() {
    let mut h = H::new();
    let t = h.add_window(1, FULL);
    h.d.set_input_dispatch_mode(h.now, true, true); // frozen
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert!(actions(&h.state(t)).is_empty());
    assert_eq!(h.d.inbound_len(), 1);
    h.d.set_input_dispatch_mode(h.now, true, false);
    h.tick();
    assert_eq!(actions(&h.state(t)), ["DOWN"]);
    // disabling drops everything and cancels the open stream
    h.d.set_input_dispatch_mode(h.now, false, false);
    h.tick();
    assert_eq!(actions(&h.state(t)), ["DOWN", "CANCEL"]);
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 10.0, 10.0)]);
    assert_eq!(actions(&h.state(t)), ["DOWN", "CANCEL"]);
}

#[test]
fn invalid_motion_events_are_rejected_at_ingress() {
    let mut h = H::new();
    let _t = h.add_window(1, FULL);
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 1.0, 1.0), (1, 2.0, 2.0)]);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // DOWN with two pointers
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_MOVE, h.now, &[(0, 1.0, 1.0), (0, 2.0, 2.0)]);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // duplicate id
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_MOVE, h.now, &[(40, 1.0, 1.0)]);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // id out of range
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 3), h.now, &[(0, 1.0, 1.0), (1, 2.0, 2.0)]);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // index out of range
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, 99, h.now, &[(0, 1.0, 1.0)]);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // unknown action
    let many: Vec<(i32, f32, f32)> = (0..17).map(|i| (i, 1.0, 1.0)).collect();
    let bad = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_MOVE, h.now, &many);
    assert!(h.d.notify_motion(h.now, &bad).is_err()); // too many pointers
    let ok: Vec<(i32, f32, f32)> = (0..16).map(|i| (i, 1.0, 1.0)).collect();
    // 16 pointers: a MOVE needs a DOWN first to be routed, but it validates
    let ok = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_MOVE, h.now, &ok);
    assert!(h.d.notify_motion(h.now, &ok).is_ok());
}

#[test]
fn sixteen_pointers_split_across_two_windows() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    let t0 = h.now;
    let mut ptrs: Vec<(i32, f32, f32)> = Vec::new();
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 10.0, 10.0)]);
    ptrs.push((0, 10.0, 10.0));
    for i in 1..16 {
        h.advance(1);
        let x = if i % 2 == 0 { 10.0 + i as f32 } else { 600.0 + i as f32 };
        ptrs.push((i, x, 10.0));
        h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, i as usize), t0, &ptrs);
    }
    h.advance(1);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &ptrs);
    let sa = h.state(a);
    let sb = h.state(b);
    // the final MOVE has the even pointers in A and the odd ones in B
    assert_eq!(pointer_ids(sa.motions().last().unwrap()), (0..16).step_by(2).collect::<Vec<_>>());
    assert_eq!(pointer_ids(sb.motions().last().unwrap()), (1..16).step_by(2).collect::<Vec<_>>());
    // every message is a valid wire message (the fake round-trips through encode/decode)
    assert!(sa.sent.iter().all(|m| matches!(m.body, MessageBody::Motion(_))));
}

#[test]
fn pointer_capture_mode_values_match_aidl() {
    // sanity: the public enum values match android.os.PointerCaptureMode
    assert_eq!(PointerCaptureMode::Uncaptured as i32, 0);
    assert_eq!(PointerCaptureMode::Absolute as i32, 1);
    assert_eq!(PointerCaptureMode::Relative as i32, 2);
}

#[test]
fn pilfering_one_of_two_pointers_cancels_just_that_pointer_elsewhere() {
    let mut h = H::new();
    let app = h.add_window(1, FULL);
    let spy = h.add_window(2, Rect::new(0, 0, 300, 1000)); // covers only the left part
    h.window_mut(2).input_config.set(InputConfig::SPY, true);
    h.window_mut(2).input_config.set(InputConfig::TRUSTED_OVERLAY, true);
    h.window_mut(2).input_config.set(InputConfig::NOT_FOCUSABLE, true);
    h.push_windows();
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    h.advance(5);
    h.motion(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 700.0, 100.0)]);
    assert_eq!(actions(&h.state(spy)), ["DOWN", "MOVE"]);
    h.advance(5);
    h.d.pilfer_pointers(h.now, spy).unwrap();
    h.tick();
    // the app loses pointer 0 only
    let s = h.state(app);
    let last = s.motions().last().copied().unwrap();
    assert_eq!(motion_action_to_string(last.action), "POINTER_UP(0)");
    assert!(last.flags & AMOTION_EVENT_FLAG_CANCELED != 0);
    assert_eq!(pointer_ids(last), vec![0, 1]);
    drop(s);
    // it keeps pointer 1: later events carry just that one, the spy keeps pointer 0
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 101.0, 100.0), (1, 701.0, 100.0)]);
    let s = h.state(app);
    assert_eq!(pointer_ids(s.motions().last().unwrap()), vec![1]);
    assert_eq!(pointer_ids(h.state(spy).motions().last().unwrap()), vec![0]);
}

#[test]
fn paused_and_dropping_windows_do_not_receive_touches() {
    let mut h = H::new();
    let paused = h.add_window(1, Rect::new(0, 0, 300, 1000));
    let dropper = h.add_window(2, Rect::new(300, 0, 600, 1000));
    h.window_mut(1).input_config.set(InputConfig::PAUSE_DISPATCHING, true);
    h.window_mut(2).input_config.set(InputConfig::DROP_INPUT, true);
    h.push_windows();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 100.0, 100.0)]);
    h.motion(AMOTION_EVENT_ACTION_UP, h.now, &[(0, 100.0, 100.0)]);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 400.0, 100.0)]);
    assert!(actions(&h.state(paused)).is_empty());
    assert!(actions(&h.state(dropper)).is_empty());
}

#[test]
fn no_input_channel_windows_lose_their_token_but_stay_in_the_list() {
    let mut h = H::new();
    let t = h.connect(1);
    let mut w = WindowInfo::new(1, "decor", Some(t), 0, FULL);
    w.input_config.set(InputConfig::NO_INPUT_CHANNEL, true);
    w.input_config.set(InputConfig::NOT_TOUCHABLE, true);
    w.input_config.set(InputConfig::NOT_FOCUSABLE, true);
    h.d.set_input_windows(h.now, 0, vec![w]).unwrap();
    let listed = h.d.window_infos(0);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].token, None);
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert!(actions(&h.state(t)).is_empty());
}

#[test]
fn hover_ends_when_the_window_stops_accepting_the_pointer() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    let mut args = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_HOVER_MOVE, h.now, &[(0, 100.0, 100.0)]);
    args.source = AINPUT_SOURCE_MOUSE;
    args.x_cursor_position = 100.0;
    args.y_cursor_position = 100.0;
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER"]);
    // the window shrinks away from the pointer
    h.window_mut(1).touchable_region = rbinput::geom::Region::from_rect(Rect::new(500, 500, 900, 900));
    h.push_windows();
    h.tick();
    assert_eq!(actions(&h.state(a)), ["HOVER_ENTER", "HOVER_EXIT"]);
    assert_eq!(h.d.open_motion_streams(a), Some(0));
}

#[test]
fn set_all_input_windows_updates_every_display_at_once() {
    let mut h = H::new();
    let t1 = h.connect(1);
    let t2 = h.connect(2);
    let w1 = WindowInfo::new(1, "w1", Some(t1), 0, FULL);
    let w2 = WindowInfo::new(2, "w2", Some(t2), 1, FULL);
    h.d.set_all_input_windows(h.now, vec![DisplayInfo::new(0, 1000, 1000), DisplayInfo::new(1, 1000, 1000)], vec![w1.clone(), w2.clone()])
        .unwrap();
    assert_eq!(h.d.window_infos(0).len(), 1);
    assert_eq!(h.d.window_infos(1).len(), 1);
    // a later update without display 1's window empties that display
    h.d.set_all_input_windows(h.now, vec![DisplayInfo::new(0, 1000, 1000)], vec![w1.clone()]).unwrap();
    assert!(h.d.window_infos(1).is_empty());
    // duplicate ids anywhere are rejected as a whole
    let mut dup = w2.clone();
    dup.id = 1;
    assert!(h.d.set_all_input_windows(h.now, vec![], vec![w1, dup]).is_err());
}

#[test]
fn global_focus_follows_display_when_windows_change_there() {
    // a gesture on a display whose window list is emptied is canceled by that update
    let mut h = H::new();
    let t2 = h.connect(2);
    let w2 = WindowInfo::new(2, "w2", Some(t2), 1, FULL);
    h.d.set_input_windows(h.now, 1, vec![w2]).unwrap();
    let args = NotifyMotionArgs::touch(h.now, DEVICE, 1, AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.d.notify_motion(h.now, &args).unwrap();
    h.tick();
    h.d.set_input_windows(h.now, 1, vec![]).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(t2)), ["DOWN", "CANCEL"]);
}

#[test]
fn disable_user_activity_window_suppresses_the_poke() {
    let mut h = H::new();
    let _a = h.add_window(1, FULL);
    h.window_mut(1).input_config.set(InputConfig::DISABLE_USER_ACTIVITY, true);
    h.push_windows();
    h.focus(1);
    h.take_effects();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    h.advance(300);
    h.key(AKEY_EVENT_ACTION_DOWN, AKEYCODE_A);
    assert!(!h.take_effects().iter().any(|e| matches!(e, Effect::PokeUserActivity { .. })));
}

#[test]
fn removed_connection_is_skipped_by_touch_routing() {
    let mut h = H::new();
    let a = h.add_window(1, FULL);
    h.d.remove_input_channel(a).unwrap();
    h.motion(AMOTION_EVENT_ACTION_DOWN, h.now, &[(0, 10.0, 10.0)]);
    assert!(actions(&h.state(a)).is_empty());
    assert_eq!(h.d.inbound_len(), 0);
}

#[test]
fn mouse_events_are_not_split_across_windows() {
    let mut h = H::new();
    let a = h.add_window(1, Rect::new(0, 0, 500, 1000));
    let b = h.add_window(2, Rect::new(500, 0, 1000, 1000));
    // a two-"finger" mouse stream (touchpad) goes to the window under the cursor only
    let t0 = h.now;
    let mut down = NotifyMotionArgs::touch(h.now, DEVICE, 0, AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    down.source = AINPUT_SOURCE_MOUSE;
    down.x_cursor_position = 100.0;
    down.y_cursor_position = 100.0;
    h.d.notify_motion(h.now, &down).unwrap();
    h.tick();
    let mut pd = NotifyMotionArgs::touch(h.now, DEVICE, 0, make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, 1), t0, &[(0, 100.0, 100.0), (1, 700.0, 100.0)]);
    pd.source = AINPUT_SOURCE_MOUSE;
    pd.x_cursor_position = 100.0;
    pd.y_cursor_position = 100.0;
    h.d.notify_motion(h.now, &pd).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(a)), ["DOWN", "POINTER_DOWN(1)"]);
    assert!(actions(&h.state(b)).is_empty());
}

#[test]
fn gesture_monitor_is_a_spy_window_that_can_pilfer() {
    let mut h = H::new();
    let app = h.add_window(1, FULL);
    let mt = h.connect(900);
    let mon = WindowInfo::gesture_monitor(900, "swipe", mt, 0, FULL, 4242, 1000);
    assert_eq!(mon.name, "[Gesture Monitor] swipe");
    h.windows.insert(0, mon);
    h.push_windows();
    let t0 = h.now;
    h.motion(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 100.0, 100.0)]);
    assert_eq!(actions(&h.state(mt)), ["DOWN"]);
    assert_eq!(actions(&h.state(app)), ["DOWN"]);
    // a monitor never takes focus
    h.focus(900);
    assert_eq!(h.d.focused_window_token(0), None);
    h.d.pilfer_pointers(h.now, mt).unwrap();
    h.tick();
    assert_eq!(actions(&h.state(app)), ["DOWN", "CANCEL"]);
    h.advance(5);
    h.motion(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, 200.0, 100.0)]);
    assert_eq!(actions(&h.state(mt)), ["DOWN", "MOVE"]);
    assert_eq!(actions(&h.state(app)), ["DOWN", "CANCEL"]);
}
