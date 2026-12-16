//! The dispatcher against real input channels (socketpairs) with the `InputConsumer` as the app.

use rbinput::conn::SocketConnection;
use rbinput::consts::*;
use rbinput::dispatcher::{Config, Dispatcher, Effect, FocusRequest};
use rbinput::event::*;
use rbinput::geom::{Rect, Transform};
use rbinput::transport::*;
use rbinput::window::*;

const MS: i64 = 1_000_000;
const FULL: Rect = Rect::new(0, 0, 1000, 1000);

struct World {
    d: Dispatcher<SocketConnection>,
    now: i64,
}

impl World {
    fn new() -> World {
        World { d: Dispatcher::new(Config::default()), now: 1_000 * MS }
    }
    /// A window with a real channel; returns (token, the app's consumer).
    fn window(&mut self, id: i32, frame: Rect) -> (Token, InputConsumer) {
        let (tok, client) = self.d.create_input_channel(&format!("w{id}")).unwrap();
        let w = WindowInfo::new(id, &format!("w{id}"), Some(tok), 0, frame);
        let mut all: Vec<WindowInfo> = self.d.window_infos(0).iter().map(|w| (**w).clone()).collect();
        all.insert(0, w);
        self.d.set_input_windows(self.now, 0, all).unwrap();
        (tok, InputConsumer::new(client))
    }
    fn touch(&mut self, action: i32, down_time: i64, pointers: &[(i32, f32, f32)]) {
        let a = NotifyMotionArgs::touch(self.now, 7, 0, action, down_time, pointers);
        self.d.notify_motion(self.now, &a).unwrap();
        self.d.tick(self.now);
    }
}

#[test]
fn touch_roundtrip_over_a_real_socket() {
    let mut w = World::new();
    let (tok, mut app) = w.window(1, FULL);
    w.d.set_input_windows(
        w.now,
        0,
        vec![{
            let mut i = (*w.d.window_infos(0)[0]).clone();
            i.transform = Transform::for_window(100.0, 200.0, 1.0);
            i.frame = Rect::new(100, 200, 900, 900);
            i.touchable_region = rbinput::geom::Region::from_rect(i.frame);
            i
        }],
    )
    .unwrap();
    let t0 = w.now;
    w.touch(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 150.0, 250.0)]);
    let ev = app.consume(true).unwrap();
    let ConsumedEvent::Motion { seq, event, history } = ev else { panic!("{ev:?}") };
    assert!(history.is_empty());
    assert_eq!(event.action, AMOTION_EVENT_ACTION_DOWN);
    assert_eq!(event.window_xy(0), (50.0, 50.0));
    assert_eq!(event.raw_xy(0), (150.0, 250.0));
    assert_eq!(event.source, AINPUT_SOURCE_TOUCHSCREEN);
    assert_eq!(event.device_id, 7);
    assert_eq!(event.down_time, t0);
    assert_eq!(w.d.queue_lengths(tok), Some((0, 1)));
    app.send_finished_signal(seq, true).unwrap();
    w.d.poll_connection(w.now, tok);
    assert_eq!(w.d.queue_lengths(tok), Some((0, 0)));
    w.touch(AMOTION_EVENT_ACTION_UP, t0, &[(0, 150.0, 250.0)]);
    let ConsumedEvent::Motion { seq, event, .. } = app.consume(true).unwrap() else { panic!() };
    assert_eq!(event.action, AMOTION_EVENT_ACTION_UP);
    app.send_finished_signal(seq, true).unwrap();
    w.d.poll_connection(w.now, tok);
    assert_eq!(w.d.queue_lengths(tok), Some((0, 0)));
}

#[test]
fn focus_and_keys_over_a_real_socket() {
    let mut w = World::new();
    let (tok, mut app) = w.window(1, FULL);
    w.d.set_focused_window(w.now, FocusRequest { token: tok, window_name: "w1".into(), display_id: 0 });
    w.d.tick(w.now);
    let ConsumedEvent::Focus { seq, has_focus, .. } = app.consume(true).unwrap() else { panic!() };
    assert!(has_focus);
    app.send_finished_signal(seq, true).unwrap();
    w.d.poll_connection(w.now, tok);
    let mut k = NotifyKeyArgs::key(w.now, 3, AKEY_EVENT_ACTION_DOWN, AKEYCODE_A, AMETA_SHIFT_ON);
    k.scan_code = 30;
    w.d.notify_key(w.now, &k).unwrap();
    w.d.tick(w.now);
    let ConsumedEvent::Key { seq, event } = app.consume(true).unwrap() else { panic!() };
    assert_eq!(event.key_code, AKEYCODE_A);
    assert_eq!(event.scan_code, 30);
    assert_eq!(event.meta_state, AMETA_SHIFT_ON);
    // not handled: the dispatcher asks the (default) policy and does nothing more
    app.send_finished_signal(seq, false).unwrap();
    w.d.poll_connection(w.now, tok);
    assert_eq!(w.d.queue_lengths(tok), Some((0, 0)));
}

#[test]
fn unanswered_event_raises_anr_over_a_real_socket() {
    let mut w = World::new();
    let (tok, mut app) = w.window(1, FULL);
    w.touch(AMOTION_EVENT_ACTION_DOWN, w.now, &[(0, 10.0, 10.0)]);
    // the app reads the event but never answers
    assert!(matches!(app.consume(true).unwrap(), ConsumedEvent::Motion { .. }));
    w.d.take_effects();
    w.now += 5_000 * MS;
    w.d.tick(w.now);
    let fx = w.d.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::WindowUnresponsive { token, .. } if *token == tok)));
    // the CANCEL is already in the socket
    let ConsumedEvent::Motion { event, .. } = app.consume(true).unwrap() else { panic!() };
    assert_eq!(event.action, AMOTION_EVENT_ACTION_CANCEL);
    assert!(event.flags & AMOTION_EVENT_FLAG_CANCELED != 0);
}

#[test]
fn closing_the_app_end_removes_the_connection() {
    let mut w = World::new();
    let (tok, app) = w.window(1, FULL);
    w.touch(AMOTION_EVENT_ACTION_DOWN, w.now, &[(0, 10.0, 10.0)]);
    drop(app); // the app process died
    w.d.poll_connection(w.now, tok);
    assert_eq!(w.d.connection_status(tok), None);
    assert!(w.d.take_effects().iter().any(|e| matches!(e, Effect::InputChannelBroken { token } if *token == tok)));
}

#[test]
fn sixteen_pointers_over_a_real_socket() {
    let mut w = World::new();
    let (tok, mut app) = w.window(1, FULL);
    let t0 = w.now;
    let mut ptrs: Vec<(i32, f32, f32)> = vec![(0, 10.0, 10.0)];
    w.touch(AMOTION_EVENT_ACTION_DOWN, t0, &ptrs);
    for i in 1..16 {
        ptrs.push((i, 10.0 + 10.0 * i as f32, 20.0));
        w.touch(make_pointer_action(AMOTION_EVENT_ACTION_POINTER_DOWN, i as usize), t0, &ptrs);
    }
    w.touch(AMOTION_EVENT_ACTION_MOVE, t0, &ptrs);
    let mut last = None;
    while let Ok(ev) = app.consume(true) {
        let seq = ev.seq();
        app.send_finished_signal(seq, true).unwrap();
        last = Some(ev);
    }
    let ConsumedEvent::Motion { event, .. } = last.unwrap() else { panic!() };
    assert_eq!(event.action, AMOTION_EVENT_ACTION_MOVE);
    assert_eq!(event.pointer_count(), 16);
    assert_eq!(event.coords[15].x(), 160.0);
    w.d.poll_connection(w.now, tok);
    assert_eq!(w.d.queue_lengths(tok), Some((0, 0)));
}

#[test]
fn a_full_socket_queues_and_drains_in_order() {
    let mut w = World::new();
    let (tok, app) = w.window(1, FULL);
    let t0 = w.now;
    w.touch(AMOTION_EVENT_ACTION_DOWN, t0, &[(0, 0.0, 10.0)]);
    let n = 3000;
    for i in 1..=n {
        w.touch(AMOTION_EVENT_ACTION_MOVE, t0, &[(0, (i % 900) as f32, 10.0)]);
    }
    let (outbound, waiting) = w.d.queue_lengths(tok).unwrap();
    assert!(outbound > 0, "the socket should have filled up (outbound={outbound}, waiting={waiting})");
    assert_eq!(w.d.connection_status(tok), Some(ConnectionStatus::Normal));
    // The app drains and answers, in rounds, reading the raw channel to see every message.
    let ch = app.channel();
    let mut received = Vec::new();
    for _round in 0..10_000 {
        let mut progressed = false;
        while let Ok(m) = ch.receive_message() {
            progressed = true;
            if let MessageBody::Motion(b) = &m.body {
                received.push((m.seq, b.pointers[0].1.x() as i32, b.action));
            }
            ch.send_message(&InputMessage::finished(m.seq, true, monotonic_ns())).unwrap();
        }
        w.d.poll_connection(w.now, tok);
        w.d.tick(w.now);
        if !progressed && w.d.queue_lengths(tok) == Some((0, 0)) {
            break;
        }
    }
    assert_eq!(received.len(), n + 1);
    assert_eq!(received[0].2, AMOTION_EVENT_ACTION_DOWN);
    let xs: Vec<i32> = received.iter().skip(1).map(|r| r.1).collect();
    let expect: Vec<i32> = (1..=n).map(|i| (i % 900) as i32).collect();
    assert_eq!(xs, expect);
    // sequence numbers are strictly increasing
    assert!(received.windows(2).all(|p| p[0].0 < p[1].0));
    assert_eq!(w.d.queue_lengths(tok), Some((0, 0)));
}

use rbinput::dispatcher::ConnectionStatus;

#[test]
fn focus_monitor_over_a_real_socket() {
    let mut w = World::new();
    let (tok, mut app) = w.window(1, FULL);
    let (_mt, mclient) = w.d.create_focus_input_monitor(0, "monitor", 321).unwrap();
    let mut mon = InputConsumer::new(mclient);
    w.d.set_focused_window(w.now, FocusRequest { token: tok, window_name: "w1".into(), display_id: 0 });
    w.d.tick(w.now);
    let ConsumedEvent::Focus { seq, .. } = app.consume(true).unwrap() else { panic!() };
    app.send_finished_signal(seq, true).unwrap();
    w.d.poll_connection(w.now, tok);
    let k = NotifyKeyArgs::key(w.now, 3, AKEY_EVENT_ACTION_DOWN, AKEYCODE_A, 0);
    w.d.notify_key(w.now, &k).unwrap();
    w.d.tick(w.now);
    assert!(matches!(app.consume(true).unwrap(), ConsumedEvent::Key { .. }));
    assert!(matches!(mon.consume(true).unwrap(), ConsumedEvent::Key { .. }));
    assert!(w.d.create_focus_input_monitor(-1, "bad", 1).is_err());
}

#[test]
fn channels_have_distinct_tokens_and_names() {
    let mut w = World::new();
    let (t1, a1) = w.window(1, Rect::new(0, 0, 10, 10));
    let (t2, a2) = w.window(2, Rect::new(20, 0, 30, 10));
    assert_ne!(t1, t2);
    assert_eq!(a1.channel().name(), "w1");
    assert_eq!(a2.channel().token(), Some(t2));
}
