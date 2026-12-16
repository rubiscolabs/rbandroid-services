//! Property style tests: random operation sequences checked against the invariants
//! (`ImeService::check_invariants`) and an independent ledger of the effects:
//!
//! * at most one active client, every `ClientOnBindMethod` carries a session, every
//!   `ClientOnStartInputResult` answers exactly one start,
//! * every `ImeShow` is eventually matched by a hide, a keyboard unbind/death or a client death,
//! * every request/response `CallInputConnection` is answered exactly once (reply, cancel or timeout).

use std::collections::HashSet;

use super::harness::*;
use crate::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Default)]
struct Ledger {
    shown: bool,
    outstanding: HashSet<RequestId>,
    started: usize,
    start_results: usize,
    shows: usize,
    hides: usize,
    binds: usize,
    unbinds: usize,
    answers: usize,
    cancels: usize,
    timeouts: usize,
}

impl Ledger {
    fn absorb(&mut self, fx: &[Effect]) {
        for e in fx {
            match e {
                Effect::Ime(ImeEffect::Show { .. }) => {
                    self.shown = true;
                    self.shows += 1;
                }
                Effect::Ime(ImeEffect::Hide { .. }) => {
                    self.shown = false;
                    self.hides += 1;
                }
                Effect::Ime(ImeEffect::Unbind { .. }) => self.shown = false,
                Effect::CallInputConnection { request: Some(r), .. } => {
                    assert!(self.outstanding.insert(*r), "request id {r:?} issued twice");
                }
                Effect::Ime(ImeEffect::InputConnectionResult { request, result }) => {
                    assert!(self.outstanding.remove(request), "request {request:?} answered twice or never issued");
                    match result {
                        Ok(_) => self.answers += 1,
                        Err(IcFailure::Cancelled) => self.cancels += 1,
                        Err(IcFailure::TimedOut) => self.timeouts += 1,
                        Err(_) => {}
                    }
                }
                Effect::ClientOnUnbindMethod { .. } => self.unbinds += 1,
                Effect::ClientOnBindMethod { result, .. } => {
                    assert_eq!(result.result, ResultCode::SuccessWithImeSession);
                    assert!(result.session.is_some());
                    self.binds += 1;
                }
                Effect::ClientOnStartInputResult { .. } => self.start_results += 1,
                _ => {}
            }
        }
    }
}

const MODES: [i32; 10] = [
    soft_input::STATE_UNSPECIFIED,
    soft_input::STATE_UNSPECIFIED | soft_input::ADJUST_RESIZE | soft_input::IS_FORWARD_NAVIGATION,
    soft_input::STATE_UNCHANGED,
    soft_input::STATE_HIDDEN | soft_input::IS_FORWARD_NAVIGATION,
    soft_input::STATE_ALWAYS_HIDDEN,
    soft_input::STATE_VISIBLE | soft_input::IS_FORWARD_NAVIGATION,
    soft_input::STATE_VISIBLE,
    soft_input::STATE_ALWAYS_VISIBLE,
    soft_input::STATE_UNCHANGED | soft_input::ADJUST_RESIZE,
    soft_input::STATE_UNSPECIFIED | soft_input::ADJUST_PAN,
];

fn run(seed: u64, steps: usize, two_imes: bool) -> Ledger {
    let mut cfg = ImeConfig::default();
    if two_imes {
        cfg.methods.push(InputMethodInfo::new("com.example.ime", ".Ime"));
    }
    let mut t = T::with(cfg);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut led = Ledger::default();
    let mut ops: Vec<String> = Vec::new();

    for step in 0..steps {
        let op = rng.below(24);
        let n = 1 + rng.below(4);
        let win = 100 + rng.below(6);
        match op {
            0 | 1 => {
                if !t.svc.has_client(c(n)) {
                    t.client(n);
                }
            }
            2 => {
                t.svc.remove_client(c(n));
            }
            3..=7 => {
                if t.svc.has_client(c(n)) {
                    let mut s = Start::new(n, win).mode(MODES[rng.below(MODES.len() as u64) as usize]);
                    let mut flags = 0;
                    if rng.chance(85) {
                        flags |= start_input_flags::VIEW_HAS_FOCUS;
                    }
                    if rng.chance(75) {
                        flags |= start_input_flags::IS_TEXT_EDITOR;
                    }
                    if rng.chance(70) {
                        flags |= start_input_flags::WINDOW_GAINED_FOCUS;
                    }
                    if rng.chance(50) {
                        flags |= start_input_flags::INITIAL_CONNECTION;
                    }
                    s = s.flags(flags);
                    if rng.chance(15) {
                        s = s.null_editor();
                    }
                    if rng.chance(10) {
                        s = s.window_flags(window_flags::FLAG_NOT_FOCUSABLE);
                    }
                    if rng.chance(20) {
                        s = s.requested_visible(true);
                    }
                    if rng.chance(8) {
                        t.env.borrow_mut().restore.insert(w(win));
                    }
                    t.focus(win);
                    t.env.borrow_mut().window_owner.insert(w(win), uid_of(n));
                    if t.svc.start_input_or_window_gained_focus(s.args()).is_ok() {
                        led.started += 1;
                    }
                    ops.push(format!("start client={n} win={win}"));
                }
            }
            8 | 9 => {
                let visible = rng.chance(60);
                t.svc.ime_requested_changed(Some(w(win)), visible, None);
            }
            10 | 11 => {
                if let Some(tok) = t.svc.cur_ime_token(0) {
                    if !t.svc.is_method_connected(0) {
                        t.svc.ime_connected(tok);
                    }
                }
            }
            12 => {
                if rng.chance(30) {
                    if let Some(tok) = t.svc.cur_ime_token(0) {
                        if t.svc.ime_disconnected(tok) {
                            led.shown = false;
                        }
                    }
                }
            }
            13 => {
                if let Some(tok) = t.svc.cur_ime_token(0) {
                    if rng.chance(50) {
                        let _ = t.svc.ime_window_visible(tok, 300 + rng.below(500) as i32);
                    } else {
                        let _ = t.svc.ime_window_hidden(tok);
                    }
                }
            }
            14 | 15 => {
                if let Some(it) = t.svc.cur_input_token(0) {
                    match rng.below(4) {
                        0 => {
                            let _ = t.svc.ime_commit_text(it, "ab", 1);
                        }
                        1 => {
                            let _ = t.svc.ime_get_text_before_cursor(it, 5, 0);
                        }
                        2 => {
                            let _ = t.svc.ime_request_cursor_updates(it, 1, None);
                        }
                        _ => {
                            let _ = t.svc.ime_set_composing_text(it, "x", 1);
                        }
                    }
                }
            }
            16 => {
                // answer an outstanding request (any, in arbitrary order)
                if !led.outstanding.is_empty() {
                    let mut v: Vec<RequestId> = led.outstanding.iter().copied().collect();
                    v.sort();
                    let r = v[rng.below(v.len() as u64) as usize];
                    let ok = t.svc.input_connection_reply(r, Ok(IcReply::Text(Some("t".into()))));
                    assert!(ok, "outstanding request {r:?} unknown to the service");
                }
            }
            17 => {
                t.advance(rng.below(1500));
                t.svc.tick();
            }
            18 => {
                t.svc.window_focus_lost(w(win));
            }
            19 => {
                if let Some(cl) = t.svc.cur_client(0) {
                    if let Some(s) = t.svc.client_session(cl) {
                        if rng.chance(50) {
                            t.svc.session_finish_input(s);
                        } else {
                            t.svc.session_update_selection(s, 0, 0, 1, 1, -1, -1);
                        }
                    }
                }
            }
            20 => {
                if rng.chance(20) {
                    if let Some(tok) = t.svc.cur_ime_token(0) {
                        t.svc.ime_binding_died(tok);
                    }
                }
            }
            21 => {
                t.svc.set_interactive(rng.chance(70));
            }
            22 => {
                if let Some(tok) = t.svc.cur_ime_token(0) {
                    if rng.chance(50) {
                        let _ = t.svc.ime_show_my_soft_input(tok, None);
                    } else {
                        let _ = t.svc.ime_hide_my_soft_input(tok, None);
                    }
                }
            }
            _ => {
                if two_imes && rng.chance(40) {
                    let id = if rng.chance(50) { "com.rubisco.keyboard/.Ime" } else { "com.example.ime/.Ime" };
                    let _ = t.svc.set_input_method(0, id, None);
                } else {
                    t.svc.report_perceptible(w(win), rng.chance(50));
                }
            }
        }
        let fx = t.fx();
        led.absorb(&fx);
        if let Err(e) = t.svc.check_invariants() {
            panic!("seed {seed} step {step} op {op}: {e}\nrecent ops: {:?}", &ops[ops.len().saturating_sub(5)..]);
        }
        if t.svc.is_input_shown(0) {
            assert!(led.shown, "seed {seed} step {step}: input_shown without an unmatched Show effect");
        }
    }

    // teardown: every client dies, the keyboard goes away
    for n in 1..=4 {
        t.svc.remove_client(c(n));
    }
    if let Some(tok) = t.svc.cur_ime_token(0) {
        t.svc.ime_disconnected(tok);
        led.shown = false;
    }
    let fx = t.fx();
    led.absorb(&fx);
    t.svc.check_invariants().unwrap();
    assert!(!led.shown, "seed {seed}: a Show was never matched by a hide");
    assert!(!t.svc.is_input_shown(0));
    assert!(led.outstanding.is_empty(), "seed {seed}: {} requests never answered", led.outstanding.len());
    assert_eq!(t.svc.pending_request_count(), 0);
    assert_eq!(t.svc.cur_client(0), None);
    // each accepted start produced exactly one onStartInputResult
    assert_eq!(led.start_results, led.started, "seed {seed}");
    led
}

/// The random walk must really exercise the interesting transitions, not just reject everything.
fn assert_coverage(total: &Ledger) {
    assert!(total.started > 500, "starts: {}", total.started);
    assert!(total.shows > 100, "shows: {}", total.shows);
    assert!(total.hides > 50, "hides: {}", total.hides);
    assert!(total.binds > 100, "onBindMethod: {}", total.binds);
    assert!(total.unbinds > 50, "onUnbindMethod: {}", total.unbinds);
    assert!(total.answers > 20, "answered requests: {}", total.answers);
    assert!(total.cancels > 20, "cancelled requests: {}", total.cancels);
    assert!(total.timeouts > 5, "timed out requests: {}", total.timeouts);
}

fn add(total: &mut Ledger, l: &Ledger) {
    total.started += l.started;
    total.shows += l.shows;
    total.hides += l.hides;
    total.binds += l.binds;
    total.unbinds += l.unbinds;
    total.answers += l.answers;
    total.cancels += l.cancels;
    total.timeouts += l.timeouts;
}

#[test]
fn random_sequences_keep_the_invariants_single_ime() {
    let mut total = Ledger::default();
    for seed in 1..=150 {
        add(&mut total, &run(seed, 250, false));
    }
    assert_coverage(&total);
}

#[test]
fn random_sequences_keep_the_invariants_with_two_imes() {
    let mut total = Ledger::default();
    for seed in 1000..=1100 {
        add(&mut total, &run(seed, 250, true));
    }
    assert_coverage(&total);
}

#[test]
fn long_run() {
    let l = run(424242, 5000, true);
    assert!(l.shows > 50 && l.binds > 50);
}
