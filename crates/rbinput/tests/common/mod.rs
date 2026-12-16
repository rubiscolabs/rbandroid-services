//! Shared test harness: a `Dispatcher<FakeConnection>` with scripted time and per-window fakes.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use rbinput::conn::{FakeConnection, FakeState};
use rbinput::dispatcher::{Config, Dispatcher, Effect, FocusRequest, Policy};
use rbinput::event::*;
use rbinput::geom::Rect;
use rbinput::transport::{MessageBody, MotionBody};
use rbinput::window::*;
use rbinput::Token;

pub const MS: i64 = 1_000_000;
pub const DEVICE: i32 = 7;

pub struct H {
    pub d: Dispatcher<FakeConnection>,
    pub fakes: BTreeMap<Token, Rc<RefCell<FakeState>>>,
    /// window list, front (topmost) first
    pub windows: Vec<WindowInfo>,
    pub now: i64,
    pub effects: Vec<Effect>,
    finished: BTreeSet<(Token, u32)>,
}

impl H {
    pub fn new() -> H {
        H::with_config(Config::default())
    }

    pub fn with_policy(p: Box<dyn Policy>) -> H {
        let mut h = H::new();
        h.d = Dispatcher::with_policy(Config::default(), p);
        h
    }

    pub fn with_config(c: Config) -> H {
        H {
            d: Dispatcher::new(c),
            fakes: BTreeMap::new(),
            windows: Vec::new(),
            now: 1_000 * MS,
            effects: Vec::new(),
            finished: BTreeSet::new(),
        }
    }

    /// Register a connection for token `n` (name `w{n}`).
    pub fn connect(&mut self, n: u64) -> Token {
        let t = Token(n);
        let (c, s) = FakeConnection::new(&format!("w{n}"));
        self.d.add_connection(t, c);
        self.fakes.insert(t, s);
        t
    }

    /// A window `id` (token = id, connection registered) with `frame`, placed in FRONT of all
    /// existing windows.
    pub fn add_window(&mut self, id: i32, frame: Rect) -> Token {
        let t = self.connect(id as u64);
        let w = WindowInfo::new(id, &format!("w{id}"), Some(t), 0, frame);
        self.windows.insert(0, w);
        self.push_windows();
        t
    }

    pub fn push_windows(&mut self) {
        self.d.set_input_windows(self.now, 0, self.windows.clone()).unwrap();
        self.collect();
    }

    pub fn window_mut(&mut self, id: i32) -> &mut WindowInfo {
        self.windows.iter_mut().find(|w| w.id == id).unwrap()
    }

    pub fn remove_window(&mut self, id: i32) {
        self.windows.retain(|w| w.id != id);
        self.push_windows();
    }

    pub fn state(&self, t: Token) -> std::cell::Ref<'_, FakeState> {
        self.fakes[&t].borrow()
    }

    pub fn collect(&mut self) {
        let e = self.d.take_effects();
        self.effects.extend(e);
    }

    pub fn advance(&mut self, ms: i64) {
        self.now += ms * MS;
    }

    pub fn tick(&mut self) {
        self.d.tick(self.now);
        self.collect();
    }

    /// Advance the clock by `ms` and tick.
    pub fn tick_after(&mut self, ms: i64) {
        self.advance(ms);
        self.tick();
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        self.collect();
        std::mem::take(&mut self.effects)
    }

    pub fn focus(&mut self, id: i32) {
        self.d.set_focused_window(
            self.now,
            FocusRequest { token: Token(id as u64), window_name: format!("w{id}"), display_id: 0 },
        );
        self.collect();
        self.tick();
    }

    pub fn motion(&mut self, action: i32, down_time: i64, pointers: &[(i32, f32, f32)]) {
        let a = NotifyMotionArgs::touch(self.now, DEVICE, 0, action, down_time, pointers);
        self.d.notify_motion(self.now, &a).unwrap();
        self.tick();
    }

    pub fn key(&mut self, action: i32, key_code: i32) {
        let a = NotifyKeyArgs::key(self.now, 3, action, key_code, 0);
        self.d.notify_key(self.now, &a).unwrap();
        self.tick();
    }

    /// The app of `t` answers every published-but-unanswered message and the dispatcher reads it.
    pub fn finish_all(&mut self, t: Token) {
        let seqs: Vec<u32> = self
            .state(t)
            .sent
            .iter()
            .filter(|m| !matches!(m.body, MessageBody::Finished(_) | MessageBody::Timeline(_)))
            .map(|m| m.seq)
            .collect();
        for seq in seqs {
            if self.finished.insert((t, seq)) {
                self.fakes[&t].borrow_mut().reply_finished(seq, true, self.now);
            }
        }
        self.state_consume(t);
        self.d.poll_connection(self.now, t);
        self.collect();
        self.tick();
    }

    /// The fake consumer drained its socket (frees channel capacity).
    pub fn state_consume(&self, t: Token) {
        self.fakes[&t].borrow_mut().consume_all();
    }

    pub fn finish_all_windows(&mut self) {
        let toks: Vec<Token> = self.fakes.keys().copied().collect();
        for t in toks {
            self.finish_all(t);
        }
    }
}

/// Action names of the motion messages of a fake, e.g. ["DOWN", "MOVE", "UP"].
pub fn actions(s: &FakeState) -> Vec<String> {
    s.sent
        .iter()
        .filter_map(|m| match &m.body {
            MessageBody::Motion(b) => Some(motion_action_to_string(b.action)),
            _ => None,
        })
        .collect()
}

pub fn pointer_ids(b: &MotionBody) -> Vec<i32> {
    b.pointers.iter().map(|p| p.0.id).collect()
}
