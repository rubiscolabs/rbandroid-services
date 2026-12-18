//! Random-sequence invariants: focus is on at most one window per display, layers are created
//! and destroyed exactly once, resize/insets sequence numbers never go backwards, layers are only
//! shown when drawn, focus events chain.
mod common;
use common::*;
use rbwm::consts::*;
use rbwm::seq::is_incoming_seq_stale;
use rbwm::*;
use std::collections::{BTreeMap, BTreeSet};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Default)]
struct Tracker {
    live: BTreeSet<u64>,
    created: BTreeSet<u64>,
    shown: BTreeSet<u64>,
    last_focus: BTreeMap<i32, Option<WindowId>>,
    frames_seq: BTreeMap<WindowId, i32>,
    insets_seq: BTreeMap<WindowId, i32>,
}

impl Tracker {
    fn consume(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::CreateLayer { layer, .. } => {
                    assert!(self.created.insert(layer.0), "layer {layer:?} created twice");
                    self.live.insert(layer.0);
                }
                Effect::DestroyLayer { layer, .. } => {
                    assert!(self.live.remove(&layer.0), "layer {layer:?} destroyed twice or never created");
                    self.shown.remove(&layer.0);
                }
                Effect::SetLayerVisible { layer, visible, .. } => {
                    assert!(self.live.contains(&layer.0), "visibility of a dead layer {layer:?}");
                    if visible { self.shown.insert(layer.0); } else { self.shown.remove(&layer.0); }
                }
                Effect::SetLayerGeometry { layer, .. } | Effect::SetLayerAlpha { layer, .. } => assert!(self.live.contains(&layer.0)),
                Effect::WindowRemoved { window, .. } => {
                    // a window id may be reused by a new client
                    self.frames_seq.remove(&window);
                    self.insets_seq.remove(&window);
                }
                Effect::FocusChanged { display, lost, gained, .. } => {
                    let prev = self.last_focus.get(&display).copied().flatten();
                    assert_eq!(lost, prev, "focus lost {lost:?} but previous focus was {prev:?}");
                    assert_ne!(lost, gained);
                    self.last_focus.insert(display, gained);
                }
                Effect::ResizedCallback { window, frames, insets, .. } => {
                    let pf = self.frames_seq.insert(window, frames.seq).unwrap_or(i32::MIN);
                    assert!(!is_incoming_seq_stale(pf, frames.seq), "frames seq regressed for {window:?}");
                    let pi = self.insets_seq.insert(window, insets.seq).unwrap_or(i32::MIN);
                    assert!(!is_incoming_seq_stale(pi, insets.seq), "insets seq regressed for {window:?}");
                }
                _ => {}
            }
        }
    }
}

fn check(wm: &WindowManager, t: &Tracker) {
    for d in [0] {
        let focused: Vec<_> = wm.windows_top_to_bottom(d).into_iter().filter(|w| wm.window_info(*w).unwrap().has_focus).collect();
        assert!(focused.len() <= 1, "more than one focused window: {focused:?}");
        assert_eq!(focused.first().copied(), wm.focused_window(d));
        if let Some(f) = wm.focused_window(d) {
            let i = wm.window_info(f).unwrap();
            assert_eq!(i.view_visibility, VIEW_VISIBLE, "focused window must be visible");
            assert!(i.policy_visible);
        }
    }
    // the layers the WM believes alive == layers the effects say are alive
    let wm_live: BTreeSet<u64> = wm.live_layers().into_iter().map(|l| l.0).collect();
    assert_eq!(wm_live, t.live);
    for id in wm.windows_top_to_bottom(0) {
        let i = wm.window_info(id).unwrap();
        if i.layer_shown {
            // (a config change may put a shown window back to DRAW_PENDING; the layer stays up)
            assert!(i.layer.is_some() && i.draw_state != DrawState::NoSurface, "shown without surface {i:?}");
            assert!(t.shown.contains(&i.layer.unwrap().0));
        }
        if i.layer.is_none() {
            assert_eq!(i.draw_state, DrawState::NoSurface);
        }
    }
}

fn run(seed: u64, steps: usize) {
    let mut rng = Rng(seed);
    let mut wm = phone();
    open_sessions(&mut wm);
    let mut t = Tracker::default();
    let mut windows: Vec<(u64, SessionId, TokenId)> = vec![];
    let mut tokens: Vec<TokenId> = vec![];
    let mut tasks: Vec<TaskId> = vec![];
    let mut next_id = 1000u64;
    let ime_priv = CallerInfo::privileged(IME_UID, 555, "ime");
    wm.open_session(IME_SESSION, ime_priv.clone());
    wm.add_window_token(&ime_priv, IME_TOKEN, wtype::TYPE_INPUT_METHOD, 0).unwrap();
    let mut rel_seq: BTreeMap<u64, i32> = BTreeMap::new();
    for _ in 0..steps {
        let op = rng.below(18);
        match op {
            0 | 1 => {
                // new task + token
                let id = next_id as i32;
                next_id += 1;
                let info = if rng.below(2) == 0 { TaskInfo::fullscreen(id, 0, Rect::new(0, 0, wm.display_info(0).unwrap().logical_width, wm.display_info(0).unwrap().logical_height)) } else { TaskInfo::freeform(id, 0, Rect::new(50, 100, 700, 1200)) };
                wm.set_task(info).unwrap();
                let tok = TokenId(next_id);
                next_id += 1;
                wm.add_app_token(tok, AppTokenInfo::new(id, "com.example.app", APP_UID)).unwrap();
                wm.set_app_visibility(tok, true);
                tasks.push(TaskId(id));
                tokens.push(tok);
            }
            2 | 3 | 4 if !tokens.is_empty() => {
                let tok = tokens[rng.below(tokens.len() as u64) as usize];
                let id = next_id;
                next_id += 1;
                let mut a = match rng.below(3) {
                    0 => app_attrs(tok),
                    1 => dialog_attrs(tok),
                    _ => { let mut a = LayoutParams::new(wtype::TYPE_APPLICATION).with_token(tok).with_package("com.example.app"); a.flags |= flag::NOT_FOCUSABLE; a }
                };
                a.title = format!("w{id}");
                if let Ok(r) = wm.add_window(APP_SESSION, AddWindowRequest::new(id, a)) {
                    if r.code >= 0 {
                        windows.push((id, APP_SESSION, tok));
                    }
                }
            }
            5 | 6 if !windows.is_empty() => {
                let (id, s, _) = windows[rng.below(windows.len() as u64) as usize];
                let vis = [VIEW_VISIBLE, VIEW_VISIBLE, VIEW_INVISIBLE, VIEW_GONE][rng.below(4) as usize];
                let seq = rel_seq.entry(id).or_insert(0);
                *seq += 1;
                let _ = wm.relayout(s, WindowId(id), None, rng.below(800) as i32 + 1, rng.below(1600) as i32 + 1, vis, 0, *seq, 0, true, true);
            }
            7 | 8 if !windows.is_empty() => {
                let (id, s, _) = windows[rng.below(windows.len() as u64) as usize];
                wm.finish_drawing(s, WindowId(id), 0, rng.below(2) == 0);
            }
            9 if !windows.is_empty() => {
                let i = rng.below(windows.len() as u64) as usize;
                let (id, s, _) = windows.remove(i);
                wm.remove_window(s, WindowId(id));
            }
            10 if !tasks.is_empty() => {
                let _ = wm.focus_task(tasks[rng.below(tasks.len() as u64) as usize]);
            }
            11 if !tokens.is_empty() => {
                let tok = tokens[rng.below(tokens.len() as u64) as usize];
                wm.set_app_visibility(tok, rng.below(2) == 0);
            }
            12 => {
                wm.set_display_rotation(0, rng.below(4) as i32).unwrap();
                let i = wm.display_info(0).unwrap();
                wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, i.logical_width, 88)), rng.below(4) != 0);
                wm.set_system_bar(0, SystemBarKind::Navigation, Some(Rect::new(0, i.logical_height - 56, i.logical_width, i.logical_height)), true);
            }
            13 if !windows.is_empty() => {
                let (id, s, _) = windows[rng.below(windows.len() as u64) as usize];
                let types = if rng.below(2) == 0 { itype::ALL } else { itype::DEFAULT_VISIBLE };
                wm.update_requested_visible_types(s, WindowId(id), types).unwrap();
            }
            14 if !windows.is_empty() => {
                let (id, _, _) = windows[rng.below(windows.len() as u64) as usize];
                wm.set_window_visible(WindowId(id), rng.below(3) != 0);
            }
            15 if !tasks.is_empty() => {
                let task = tasks[rng.below(tasks.len() as u64) as usize];
                let _ = wm.set_task_bounds(task, Rect::new(0, 0, 400 + rng.below(600) as i32, 600 + rng.below(1500) as i32));
            }
            16 => {
                // the keyboard comes and goes
                if wm.window_info(WindowId(9000)).is_none() {
                    let a = {
                        let mut a = LayoutParams::new(wtype::TYPE_INPUT_METHOD).with_token(IME_TOKEN).with_package("ime");
                        a.flags |= flag::NOT_FOCUSABLE;
                        a.gravity = rbwm::geom::gravity::BOTTOM;
                        a.height = WRAP_CONTENT;
                        a
                    };
                    if wm.add_window(IME_SESSION, AddWindowRequest::new(9000, a)).unwrap().code >= 0 {
                        let _ = wm.relayout(IME_SESSION, WindowId(9000), None, 1080, 700, VIEW_VISIBLE, 0, 1, 0, true, true);
                        wm.finish_drawing(IME_SESSION, WindowId(9000), 0, false);
                    }
                } else {
                    wm.remove_window(IME_SESSION, WindowId(9000));
                }
            }
            17 if !tasks.is_empty() && rng.below(4) == 0 => {
                let i = rng.below(tasks.len() as u64) as usize;
                let task = tasks.remove(i);
                wm.remove_task(task);
                tokens.retain(|tk| wm.is_window_token(*tk));
                windows.retain(|(id, _, _)| wm.window_info(WindowId(*id)).is_some());
            }
            _ => {}
        }
        // windows may have died with their token
        windows.retain(|(id, _, _)| wm.window_info(WindowId(*id)).is_some());
        t.consume(wm.take_effects());
        check(&wm, &t);
    }
    // tear everything down: every layer destroyed exactly once
    for (id, s, _) in windows.drain(..) {
        wm.remove_window(s, WindowId(id));
    }
    wm.remove_window(IME_SESSION, WindowId(9000));
    wm.session_died(APP_SESSION);
    wm.drop_lingering(); // the last frames kept for a window an activity may add again
    t.consume(wm.take_effects());
    check(&wm, &t);
    assert!(t.live.is_empty(), "layers leaked: {:?}", t.live);
    assert_eq!(wm.window_count(), 0);
}

#[test]
fn random_sequences_keep_invariants() {
    for seed in 1..=60u64 {
        run(seed, 250);
    }
}

#[test]
fn long_random_sequence() {
    run(0xdead_beef, 1500);
}

#[test]
fn same_sequence_gives_the_same_effects() {
    // determinism: the core has no hidden state
    let record = |seed: u64| {
        let mut rng = Rng(seed);
        let mut wm = phone();
        open_sessions(&mut wm);
        let (t, tok) = fullscreen_task(&mut wm, 10, 100);
        let mut out = vec![];
        for i in 0..40u64 {
            match rng.below(4) {
                0 => { let _ = wm.add_window(APP_SESSION, AddWindowRequest::new(i, dialog_attrs(tok))); }
                1 => { let _ = wm.relayout(APP_SESSION, WindowId(i.saturating_sub(1)), None, 100, 100, VIEW_VISIBLE, 0, i as i32, 0, true, true); }
                2 => wm.finish_drawing(APP_SESSION, WindowId(i.saturating_sub(2)), 0, false),
                _ => { let _ = wm.focus_task(t); }
            }
            out.extend(wm.take_effects());
        }
        out
    };
    assert_eq!(record(5), record(5));
}
