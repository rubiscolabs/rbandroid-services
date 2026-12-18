//! Many sessions in threads against one service: the WM lock + ordered effect queue must keep
//! every invariant rbwm itself guarantees (layers created/destroyed once, focus events chained,
//! callbacks in order), and nothing deadlocks.

mod common;
use common::*;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use rbabi_window::session::view_visibility;
use rbsvc_window::fakes::SurfaceCall;
use rbwm::{Effect, Rect, TaskInfo};

const THREADS: usize = 12;
const ROUNDS: usize = 25;

fn check_shell_invariants(effects: &[Effect]) {
    // focus events chain per display: `lost` is what was gained before
    let mut focus: HashMap<i32, Option<rbwm::WindowId>> = HashMap::new();
    for e in effects {
        if let Effect::FocusChanged { display, lost, gained, .. } = e {
            let cur = focus.get(display).copied().flatten();
            assert_eq!(*lost, cur, "focus events out of order on display {display}");
            focus.insert(*display, *gained);
        }
    }
    // a window is added once and removed once, in that order
    let mut live: HashMap<rbwm::WindowId, bool> = HashMap::new();
    for e in effects {
        match e {
            // (an id may come back after its removal: it is the address of the client's IWindow)
            Effect::WindowAdded { window, .. } => assert!(live.insert(*window, true).is_none_or(|was_live| !was_live), "window added twice"),
            Effect::WindowRemoved { window, .. } => assert_eq!(live.insert(*window, false), Some(true), "removed without being added or twice"),
            _ => {}
        }
    }
    assert!(live.values().all(|l| !l), "a window was never removed");
}

fn check_surface_invariants(rig: &Rig) {
    let calls = rig.surfaces.calls();
    let mut live: HashMap<rbwm::LayerId, i32> = HashMap::new();
    for c in &calls {
        match c {
            SurfaceCall::Create { layer, .. } => assert!(live.insert(*layer, 1).is_none(), "layer created twice"),
            SurfaceCall::Destroy { layer, .. } => assert_eq!(live.insert(*layer, 0), Some(1), "layer destroyed without being live"),
            SurfaceCall::Visible { layer, .. } | SurfaceCall::Geometry { layer, .. } | SurfaceCall::Alpha { layer, .. } => {
                assert_eq!(live.get(layer), Some(&1), "a dead layer was touched: {c:?}")
            }
            _ => {}
        }
    }
    assert!(live.values().all(|v| *v == 0), "leaked layers");
}

#[test]
fn many_sessions_in_threads_with_a_shell_thread_resizing() {
    let rig = Rig::new().with_bars();
    let stop = AtomicBool::new(false);
    let windows: Vec<std::sync::Arc<FakeWindow>> = std::thread::scope(|s| {
        // the shell: resizes tasks and rotates the display while apps work
        let shell = s.spawn(|| {
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) {
                for t in 0..THREADS as i32 {
                    let b = if i % 2 == 0 { Rect::new(100, 200, 900, 1400) } else { Rect::new(0, 0, W, H) };
                    rig.svc.with_wm(|wm| {
                        let _ = wm.set_task_bounds(rbwm::TaskId(100 + t), b);
                    });
                }
                rig.svc.with_wm(|wm| {
                    let _ = wm.set_display_rotation(0, (i % 4) as i32);
                });
                i += 1;
                std::thread::yield_now();
            }
        });
        let apps: Vec<_> = (0..THREADS)
            .map(|n| {
                let rig = &rig;
                s.spawn(move || {
                    let uid = APP_UID + n as u32;
                    let task = 100 + n as i32;
                    let tok = rig.fullscreen_task(task, uid);
                    let c = Client::connect(rig, uid, APP_PID + n as i32);
                    let mut mine = vec![];
                    for r in 0..ROUNDS {
                        let (win, fw) = FakeWindow::new();
                        let attrs = c.activity_attrs(&tok, &format!("w{n}-{r}"));
                        let add = c.add(&win, &attrs, 0, 0x1f7).unwrap();
                        assert!(add.code >= 0, "add failed {}", add.code);
                        let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
                        assert!(rl.surface.is_valid(), "the surface exists as soon as the relayout returns");
                        c.finish_drawing(&win, None, 0);
                        let rl2 = c.relayout(&win, None, -1, -1, view_visibility::VISIBLE, 0, 2, 0).unwrap();
                        assert!(rl2.surface.is_valid());
                        if r % 5 == 0 {
                            let _ = c.relayout(&win, None, 0, 0, view_visibility::GONE, 0, 3, 0).unwrap();
                        }
                        c.remove(&win);
                        mine.push(fw);
                    }
                    mine
                })
            })
            .collect();
        let all: Vec<_> = apps.into_iter().flat_map(|h| h.join().unwrap()).collect();
        stop.store(true, Ordering::Relaxed);
        shell.join().unwrap();
        all
    });
    // everything is torn down (the last frame of an activity whose window was removed waits for a replacement: none comes)
    rig.svc.with_wm(|wm| wm.drop_lingering());
    assert_eq!(rig.svc.tracked_window_count(), 0);
    assert_eq!(rig.input.registered_count(), 0);
    assert!(rig.svc.read_wm(|wm| wm.live_layers().is_empty() && wm.window_count() == 0));
    check_surface_invariants(&rig);
    check_shell_invariants(&rig.shell.effects());
    // per window: resized frames carry a non-decreasing seq, and nothing ever arrived out of order
    for fw in &windows {
        let mut last = i32::MIN;
        for c in fw.resized() {
            let WinCall::Resized { layout, .. } = c else { unreachable!() };
            assert!(layout.frames.seq >= last, "resized frames.seq went backwards");
            last = layout.frames.seq;
        }
    }
    let creates = rig.surfaces.calls().iter().filter(|c| matches!(c, SurfaceCall::Create { .. })).count();
    assert!(creates >= THREADS * ROUNDS);
}

#[test]
fn sessions_killed_while_their_apps_are_busy_leave_nothing_behind() {
    let rig = Rig::new().with_bars();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let killer = s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for sid in rig.svc.session_ids() {
                    if sid.0 % 2 == 0 {
                        rig.svc.kill_session(sid);
                    }
                }
                std::thread::yield_now();
            }
        });
        let apps: Vec<_> = (0..THREADS)
            .map(|n| {
                let rig = &rig;
                s.spawn(move || {
                    let uid = APP_UID + n as u32;
                    let tok = rig.fullscreen_task(200 + n as i32, uid);
                    for r in 0..ROUNDS {
                        // a new connection per round, like a process that restarts
                        let c = Client::connect(rig, uid, APP_PID + n as i32);
                        let (win, _fw) = FakeWindow::new();
                        let attrs = c.activity_attrs(&tok, &format!("k{n}-{r}"));
                        // the session may be killed between any two calls: replies stay well formed
                        if let Ok(add) = c.add(&win, &attrs, 0, 0) {
                            if add.code >= 0 {
                                let _ = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0);
                                c.finish_drawing(&win, None, 0);
                                let _ = c.relayout(&win, None, -1, -1, view_visibility::VISIBLE, 0, 2, 0);
                            }
                        }
                        if r % 2 == 1 {
                            c.remove(&win);
                        }
                    }
                })
            })
            .collect();
        for a in apps {
            a.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        killer.join().unwrap();
    });
    for sid in rig.svc.session_ids() {
        rig.svc.kill_session(sid);
    }
    assert_eq!(rig.svc.tracked_window_count(), 0);
    assert_eq!(rig.input.registered_count(), 0);
    assert!(rig.svc.read_wm(|wm| wm.live_layers().is_empty() && wm.window_count() == 0));
    check_surface_invariants(&rig);
    check_shell_invariants(&rig.shell.effects());
}

#[test]
fn callbacks_to_one_window_are_ordered_under_contention() {
    // Many shell threads move the task around while one app window listens: every `resized`
    // it receives must describe a bounds the shell really set, and the frame seq never decreases.
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    fw.take();
    std::thread::scope(|s| {
        for t in 0..8i32 {
            let rig = &rig;
            s.spawn(move || {
                for i in 0..40i32 {
                    let w = 400 + t * 10 + i;
                    rig.svc.with_wm(|wm| wm.set_task(TaskInfo::freeform(10, 0, Rect::new(0, 0, w, 1000))).unwrap());
                }
            });
        }
    });
    let mut last = i32::MIN;
    let mut n = 0;
    for call in fw.resized() {
        let WinCall::Resized { layout, .. } = call else { unreachable!() };
        assert!(layout.frames.seq >= last);
        last = layout.frames.seq;
        let f = layout.frames.frame;
        assert!(f.right >= 400 && f.right < 400 + 80 + 40 && f.bottom == 1000, "{f:?}");
        n += 1;
    }
    assert!(n > 0);
    // the last report matches the final state of the window
    let last_frame = rig.svc.read_wm(|wm| wm.window_info(wid(&win)).unwrap().frame);
    let WinCall::Resized { layout, .. } = fw.resized().pop().unwrap() else { unreachable!() };
    assert_eq!(layout.frames.frame.right, last_frame.right);
}
