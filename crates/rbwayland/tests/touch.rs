//! `wl_touch` against the fake compositor: the groups of touch events that reach the system. A real compositor (wlroots) sends
//! NO `wl_touch.frame` after the last finger lifted (its frame goes to clients that still have a touch point), so the up of a tap used to
//! wait in the system's assembler for the next touch's frame (seconds late, the pressed highlight stuck): every group must end
//! with a `TouchFrame` whether or not the compositor sent one.

mod support;

use std::sync::{Arc, Mutex};

use rbwayland::*;
use support::harness::*;
use support::*;

#[derive(Default)]
struct Events(Mutex<Vec<(i32, InputEvent)>>);
impl InputSink for Events {
    fn input(&self, task: i32, _t: u32, e: InputEvent) {
        self.0.lock().unwrap().push((task, e));
    }
}
impl Events {
    /// The touch events as short words: D<id> M<id> U<id> F C
    fn touch(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, e)| match e {
                InputEvent::TouchDown { id, .. } => Some(format!("D{id}")),
                InputEvent::TouchMotion { id, .. } => Some(format!("M{id}")),
                InputEvent::TouchUp { id } => Some(format!("U{id}")),
                InputEvent::TouchFrame => Some("F".into()),
                InputEvent::TouchCancel => Some("C".into()),
                _ => None,
            })
            .collect()
    }
}

fn ab24() -> u32 {
    fourcc(b"AB24")
}

fn env() -> (Env, Arc<Events>) {
    let ev = Arc::new(Events::default());
    let mut e = Env::with_input(Opts { touch: true, auto_configure: Some((0, 0)), ..Opts::default() }, |c| c.decoration = DecorationPref::None, Some(ev.clone()));
    let gb = gbuf(0x71, 432, 936, ab24(), Backing::Dmabuf);
    e.open_window(7, &gb);
    e.wait_mapped();
    (e, ev)
}

fn touch(e: &Env, ev: TouchEv) {
    e.fake.send(Cmd::Touch { top: 0, ev });
}

/// Wait until the presenter has handled everything sent so far (a ping round trip is processed in order).
fn settle(e: &Env) {
    e.settle();
    std::thread::sleep(std::time::Duration::from_millis(150));
}

#[test]
fn the_last_finger_up_ends_its_group_even_when_the_compositor_sends_no_frame() {
    let (e, ev) = env();
    // what wlroots does: down + frame, then up with NO frame
    touch(&e, TouchEv::Down { id: 3, x: 50.0, y: 60.0 });
    touch(&e, TouchEv::Frame);
    touch(&e, TouchEv::Up { id: 3 });
    wait_until("the tap's up was flushed", || ev.touch().last().is_some_and(|l| l == "F") && ev.touch().len() >= 4);
    assert_eq!(ev.touch(), ["D3", "F", "U3", "F"]);
}

#[test]
fn a_tap_whose_down_and_up_share_one_group_keeps_its_order() {
    let (e, ev) = env();
    // down, up, frame in one group (0 ms tap)
    touch(&e, TouchEv::Down { id: 1, x: 10.0, y: 10.0 });
    touch(&e, TouchEv::Up { id: 1 });
    touch(&e, TouchEv::Frame);
    wait_until("flushed", || ev.touch().len() >= 4);
    settle(&e);
    // the down is flushed before the up (the system turns the pair into DOWN then UP), the group is closed after it, and the compositor's own
    // frame adds nothing
    assert_eq!(ev.touch(), ["D1", "F", "U1", "F"]);
}

#[test]
fn two_fingers_group_their_ups_and_the_last_one_ends_the_gesture() {
    let (e, ev) = env();
    touch(&e, TouchEv::Down { id: 1, x: 10.0, y: 10.0 });
    touch(&e, TouchEv::Frame);
    touch(&e, TouchEv::Down { id: 2, x: 90.0, y: 90.0 });
    touch(&e, TouchEv::Frame);
    touch(&e, TouchEv::Motion { id: 2, x: 95.0, y: 95.0 });
    touch(&e, TouchEv::Frame);
    // finger 1 lifts, the compositor frames it (another finger is still down)
    touch(&e, TouchEv::Up { id: 1 });
    touch(&e, TouchEv::Frame);
    // finger 2 lifts: no frame
    touch(&e, TouchEv::Up { id: 2 });
    wait_until("the gesture ended", || ev.touch().len() >= 10);
    settle(&e);
    assert_eq!(ev.touch(), ["D1", "F", "D2", "F", "M2", "F", "U1", "F", "U2", "F"]);
}

#[test]
fn a_cancel_ends_everything_and_a_late_up_is_nothing() {
    let (e, ev) = env();
    touch(&e, TouchEv::Down { id: 1, x: 10.0, y: 10.0 });
    touch(&e, TouchEv::Frame);
    touch(&e, TouchEv::Cancel);
    touch(&e, TouchEv::Up { id: 1 });
    touch(&e, TouchEv::Frame);
    wait_until("cancelled", || ev.touch().contains(&"C".to_string()));
    settle(&e);
    assert_eq!(ev.touch(), ["D1", "F", "C"]);
}

#[test]
fn random_gestures_always_end_with_a_frame_after_every_up() {
    let (e, ev) = env();
    let mut seed = 0x2545F4914F6CDD1Du64;
    let mut rnd = move |n: u64| {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        seed.wrapping_mul(0x2545F4914F6CDD1D) % n
    };
    for round in 0..60 {
        let fingers = 1 + rnd(3) as i32;
        let mut down = vec![];
        for id in 0..fingers {
            touch(&e, TouchEv::Down { id, x: rnd(400) as f64, y: rnd(800) as f64 });
            down.push(id);
            if rnd(2) == 0 {
                touch(&e, TouchEv::Frame);
            }
        }
        for _ in 0..rnd(4) {
            touch(&e, TouchEv::Motion { id: down[rnd(down.len() as u64) as usize], x: rnd(400) as f64, y: rnd(800) as f64 });
            touch(&e, TouchEv::Frame);
        }
        while !down.is_empty() {
            let id = down.remove(rnd(down.len() as u64) as usize);
            touch(&e, TouchEv::Up { id });
            // the compositor frames an up while fingers remain (and sometimes also the last one)
            if !down.is_empty() || rnd(3) == 0 {
                touch(&e, TouchEv::Frame);
            }
        }
        // a sink that sees the gesture: wait for its final frame
        let n = ev.touch().len();
        wait_until(&format!("round {round}: the gesture's last frame"), || {
            let t = ev.touch();
            t.len() >= n && t.last().is_some_and(|l| l == "F") && t.iter().filter(|w| w.starts_with('U')).count() == t.iter().filter(|w| w.starts_with('D')).count()
        });
        settle(&e);
    }
    let all = ev.touch();
    // every up is followed by a frame before anything else but another up of the same group
    for (i, w) in all.iter().enumerate() {
        if w.starts_with('U') {
            let next = all[i + 1..].iter().find(|x| !x.starts_with('U'));
            assert_eq!(next.map(String::as_str), Some("F"), "an up must be followed by a frame: {all:?} at {i}");
        }
    }
    assert_eq!(all.last().map(String::as_str), Some("F"));
    assert_eq!(all.iter().filter(|w| w.starts_with('D')).count(), all.iter().filter(|w| w.starts_with('U')).count());
}
