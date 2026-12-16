//! Randomized streams: whatever the shell, the window manager and the apps do, every window must
//! see a consistent event stream (down/up pairing, pointer sets) and every gesture must end.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use rbinput::consts::*;
use rbinput::dispatcher::Effect;
use rbinput::event::*;
use rbinput::geom::Rect;
use rbinput::ingress::{MouseAssembler, TouchAssembler};
use rbinput::transport::{InputMessage, MessageBody, MotionBody};
use rbinput::window::*;
use rbinput::Token;

/// xorshift64*
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
    fn f(&mut self, max: f32) -> f32 {
        (self.below(10_000) as f32 / 10_000.0) * max
    }
}

#[derive(Default)]
struct Stream {
    active: BTreeSet<i32>,
    hover: bool,
}

/// What `InputVerifier` + the app-side consumer expect of a message stream.
#[derive(Default)]
struct Verifier {
    streams: BTreeMap<(Token, i32, i32), Stream>,
    keys: BTreeMap<(Token, i32), BTreeSet<i32>>,
    consumed: BTreeMap<Token, usize>,
    seen_seq: BTreeSet<(Token, u32)>,
    counts: BTreeMap<String, usize>,
}

impl Verifier {
    fn check_motion(&mut self, t: Token, b: &MotionBody) -> Result<(), String> {
        let ids: BTreeSet<i32> = b.pointers.iter().map(|p| p.0.id).collect();
        let masked = action_masked(b.action);
        let idx = action_index(b.action);
        *self.counts.entry(motion_action_to_string(masked)).or_default() += 1;
        let s = self.streams.entry((t, b.device_id, b.source)).or_default();
        let err = |m: &str| Err(format!("{m}: action={} ids={ids:?} active={:?} hover={}", motion_action_to_string(b.action), s.active, s.hover));
        match masked {
            AMOTION_EVENT_ACTION_DOWN => {
                if !s.active.is_empty() || s.hover || ids.len() != 1 {
                    return err("bad DOWN");
                }
                s.active = ids;
            }
            AMOTION_EVENT_ACTION_POINTER_DOWN => {
                if s.active.is_empty() || idx >= b.pointers.len() || s.active.contains(&b.pointers[idx].0.id) {
                    return err("bad POINTER_DOWN");
                }
                let mut expect = s.active.clone();
                expect.insert(b.pointers[idx].0.id);
                if ids != expect {
                    return err("POINTER_DOWN pointer set");
                }
                s.active = ids;
            }
            AMOTION_EVENT_ACTION_MOVE => {
                if s.active.is_empty() || ids != s.active {
                    return err("bad MOVE");
                }
            }
            AMOTION_EVENT_ACTION_POINTER_UP => {
                if s.active.len() < 2 || ids != s.active || idx >= b.pointers.len() {
                    return err("bad POINTER_UP");
                }
                s.active.remove(&b.pointers[idx].0.id);
            }
            AMOTION_EVENT_ACTION_UP => {
                if s.active.len() != 1 || ids != s.active {
                    return err("bad UP");
                }
                s.active.clear();
            }
            AMOTION_EVENT_ACTION_CANCEL => {
                if s.active.is_empty() || ids != s.active {
                    return err("bad CANCEL");
                }
                if b.flags & AMOTION_EVENT_FLAG_CANCELED == 0 {
                    return err("CANCEL without FLAG_CANCELED");
                }
                s.active.clear();
            }
            AMOTION_EVENT_ACTION_HOVER_ENTER => {
                if s.hover || !s.active.is_empty() {
                    return err("bad HOVER_ENTER");
                }
                s.hover = true;
            }
            AMOTION_EVENT_ACTION_HOVER_MOVE => {
                if !s.hover {
                    return err("HOVER_MOVE without HOVER_ENTER");
                }
            }
            AMOTION_EVENT_ACTION_HOVER_EXIT => {
                if !s.hover {
                    return err("bad HOVER_EXIT");
                }
                s.hover = false;
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&mut self, t: Token, m: &InputMessage) -> Result<(), String> {
        // Sequence numbers are unique and never 0 (a synthesized cancel gets a later number than
        // the event it precedes, as in the C++, so they are not monotonic).
        if m.seq == 0 || !self.seen_seq.insert((t, m.seq)) {
            return Err(format!("sequence number {} is zero or reused", m.seq));
        }
        match &m.body {
            MessageBody::Motion(b) => self.check_motion(t, b),
            MessageBody::Key(k) => {
                let set = self.keys.entry((t, k.device_id)).or_default();
                if k.action == AKEY_EVENT_ACTION_DOWN {
                    set.insert(k.key_code);
                } else {
                    set.remove(&k.key_code);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Feed all new messages of every connection.
    fn feed(&mut self, h: &H) -> Result<(), String> {
        for (t, st) in &h.fakes {
            let s = st.borrow();
            let start = *self.consumed.entry(*t).or_insert(0);
            for m in &s.sent[start..] {
                self.check(*t, m)?;
            }
            self.consumed.insert(*t, s.sent.len());
        }
        Ok(())
    }

    fn all_closed(&self) -> Result<(), String> {
        for ((t, dev, src), s) in &self.streams {
            if !s.active.is_empty() {
                return Err(format!("stream of window {t:?} device {dev} source {src:#x} not closed: {:?}", s.active));
            }
        }
        for ((t, dev), k) in &self.keys {
            if !k.is_empty() {
                return Err(format!("keys still down on {t:?} device {dev}: {k:?}"));
            }
        }
        Ok(())
    }
}

/// A position inside a random window's frame most of the time.
fn pos(rng: &mut Rng, specs: &[(i32, Rect)]) -> (f32, f32) {
    if rng.chance(85) {
        let (_, f) = specs[rng.below(specs.len() as u64) as usize];
        (f.left as f32 + rng.f(f.width() as f32), f.top as f32 + rng.f(f.height() as f32))
    } else {
        (rng.f(1000.0), rng.f(1000.0))
    }
}

fn run(seed: u64, steps: usize) -> BTreeMap<String, usize> {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let _ = &mut rng;
    let mut h = H::new();
    let n_windows = 2 + rng.below(4) as i32;
    let mut specs: Vec<(i32, Rect)> = Vec::new();
    for id in 1..=n_windows {
        let l = rng.below(600) as i32;
        let t = rng.below(600) as i32;
        let r = l + 100 + rng.below(500) as i32;
        let b = t + 100 + rng.below(500) as i32;
        let frame = Rect::new(l, t, r, b);
        specs.push((id, frame));
        h.connect(id as u64);
    }
    let build = |present: &[bool], rng: &mut Rng, specs: &[(i32, Rect)]| -> Vec<WindowInfo> {
        // random z-order among the present windows
        let mut ids: Vec<usize> = (0..specs.len()).filter(|i| present[*i]).collect();
        for i in (1..ids.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            ids.swap(i, j);
        }
        ids.into_iter()
            .map(|i| {
                let (id, frame) = specs[i];
                let mut w = WindowInfo::new(id, &format!("w{id}"), Some(Token(id as u64)), 0, *&frame);
                w.owner_uid = 10_000 + (id % 3); // some windows share a uid
                if id == 1 && rng.chance(30) {
                    w.input_config.set(InputConfig::WATCH_OUTSIDE_TOUCH, true);
                }
                if id == 2 && rng.chance(30) {
                    w.input_config.set(InputConfig::SPY, true);
                    w.input_config.set(InputConfig::TRUSTED_OVERLAY, true);
                    w.input_config.set(InputConfig::NOT_FOCUSABLE, true);
                }
                if rng.chance(10) {
                    w.input_config.set(InputConfig::NOT_TOUCHABLE, true);
                    w.input_config.set(InputConfig::TRUSTED_OVERLAY, true);
                }
                w
            })
            .collect()
    };
    let mut present = vec![true; specs.len()];
    h.windows = build(&present, &mut rng, &specs);
    h.push_windows();

    let mut touch: Vec<TouchAssembler> = vec![TouchAssembler::new(10, 0), TouchAssembler::new(11, 0)];
    let mut mouse = MouseAssembler::new(20, 0);
    let mut verifier = Verifier::default();
    let mut held: Vec<i32> = Vec::new();
    let mut slot_counter = 0;

    for step in 0..steps {
        let op = rng.below(100);
        match op {
            // touch activity
            0..=44 => {
                let dev = rng.below(2) as usize;
                let tch = &mut touch[dev];
                match rng.below(6) {
                    0 | 1 => {
                        slot_counter += 1;
                        let (x, y) = pos(&mut rng, &specs);
                        tch.down(slot_counter, x, y, 1.0);
                    }
                    2 | 3 => {
                        // move a random existing slot (try a few)
                        for s in (slot_counter - 6).max(1)..=slot_counter {
                            if rng.chance(50) {
                                let (x, y) = pos(&mut rng, &specs);
                                tch.motion(s, x, y, 1.0);
                            }
                        }
                    }
                    4 => {
                        for s in (slot_counter - 6).max(1)..=slot_counter {
                            if rng.chance(30) {
                                tch.up(s);
                            }
                        }
                    }
                    _ => {
                        if rng.chance(10) {
                            tch.cancel();
                        }
                    }
                }
                let evs = tch.frame(h.now);
                for e in evs {
                    h.d.notify_motion(h.now, &e).unwrap();
                }
                h.tick();
            }
            // mouse
            45..=54 => {
                let evs = match rng.below(4) {
                    0 | 1 => {
                        let (x, y) = pos(&mut rng, &specs);
                        mouse.motion(h.now, x, y)
                    }
                    2 => mouse.button(h.now, AMOTION_EVENT_BUTTON_PRIMARY, rng.chance(50)),
                    _ => mouse.scroll(h.now, 1.0, 0.0),
                };
                for e in evs {
                    h.d.notify_motion(h.now, &e).unwrap();
                }
                h.tick();
            }
            // keys
            55..=64 => {
                if rng.chance(60) || held.is_empty() {
                    let code = AKEYCODE_A + rng.below(5) as i32;
                    held.push(code);
                    h.key(AKEY_EVENT_ACTION_DOWN, code);
                } else {
                    let i = rng.below(held.len() as u64) as usize;
                    let code = held.remove(i);
                    h.key(AKEY_EVENT_ACTION_UP, code);
                }
            }
            // window list changes
            65..=74 => {
                for p in present.iter_mut() {
                    if rng.chance(15) {
                        *p = !*p;
                    }
                }
                h.windows = build(&present, &mut rng, &specs);
                h.push_windows();
                h.tick();
            }
            // focus
            75..=77 => {
                let id = 1 + rng.below(n_windows as u64) as i32;
                h.focus(id);
            }
            // apps answer
            78..=92 => {
                let toks: Vec<Token> = h.fakes.keys().copied().collect();
                for t in toks {
                    if rng.chance(85) {
                        h.finish_all(t);
                    }
                }
            }
            // pointer capture / touch mode / pilfer noise
            93..=95 => {
                let id = 1 + rng.below(n_windows as u64) as i32;
                let _ = h.d.pilfer_pointers(h.now, Token(id as u64));
                h.tick();
            }
            _ => {}
        }
        // time passes, sometimes a lot (ANRs)
        if rng.chance(2) {
            h.advance(1_000 + rng.below(6_000) as i64);
        } else {
            h.advance(1 + rng.below(30) as i64);
        }
        h.tick();
        h.take_effects();
        if let Err(e) = verifier.feed(&h) {
            panic!("seed {seed} step {step}: {e}");
        }
    }

    // Wind down: the apps answer everything; held keys are released; gestures end by cancel.
    for _ in 0..3 {
        h.finish_all_windows();
    }
    h.d.cancel_current_touch(h.now);
    for code in held.drain(..) {
        h.key(AKEY_EVENT_ACTION_UP, code);
    }
    for _ in 0..3 {
        h.advance(600);
        h.finish_all_windows();
    }
    // a final disable cancels whatever is still tracked (keys, hovers, split streams)
    h.d.set_input_dispatch_mode(h.now, false, false);
    h.tick();
    for _ in 0..3 {
        h.finish_all_windows();
    }
    h.tick();
    if let Err(e) = verifier.feed(&h) {
        panic!("seed {seed} (wind down): {e}");
    }
    if let Err(e) = verifier.all_closed() {
        panic!("seed {seed} (end): {e}");
    }
    for t in h.fakes.keys() {
        assert_eq!(h.d.open_motion_streams(*t), Some(0), "seed {seed}: dispatcher tracks an open stream for {t:?}");
        assert_eq!(h.d.open_keys(*t), Some(0), "seed {seed}: dispatcher tracks an open key for {t:?}");
    }
    let _ = Effect::FocusedDisplayChanged { display: 0 };
    verifier.counts
}

fn merge(into: &mut BTreeMap<String, usize>, from: BTreeMap<String, usize>) {
    for (k, v) in from {
        *into.entry(k).or_default() += v;
    }
}

#[test]
fn random_streams_stay_consistent() {
    let mut total = BTreeMap::new();
    let seeds: u64 = 60;
    let t = std::time::Instant::now();
    for seed in 1..=seeds {
        merge(&mut total, run(seed, 400));
    }
    eprintln!("ran {seeds} seeds in {:?}; totals: {total:?}", t.elapsed());
    // the generator really exercises every kind of event
    for k in ["DOWN", "UP", "MOVE", "CANCEL", "OUTSIDE", "HOVER_ENTER", "HOVER_EXIT", "SCROLL"] {
        assert!(total.get(k).copied().unwrap_or(0) > 5, "{k} was never produced: {total:?}");
    }
    assert!(total.keys().any(|k| k.starts_with("POINTER_DOWN")), "{total:?}");
    assert!(total.keys().any(|k| k.starts_with("POINTER_UP")), "{total:?}");
}

#[test]
fn random_streams_long() {
    for seed in 1000..1004 {
        run(seed, 3000);
    }
}

#[test]
fn random_generator_volume_report() {
    let t = std::time::Instant::now();
    let c = run(7, 400);
    eprintln!("one run took {:?}", t.elapsed());
    let total: usize = c.values().sum();
    eprintln!("random volume: {total} motion messages in one 400-step run: {c:?}");
    assert!(total > 100);
}

/// `cargo test -p rbinput --test random -- --ignored` : thousands of seeds.
#[test]
#[ignore]
fn random_streams_soak() {
    for seed in 10_000..13_000 {
        run(seed, 600);
    }
}
