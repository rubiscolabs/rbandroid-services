//! An activity that is replaced in its task keeps its windows on screen until the replacement has drawn (`AppTransition` closing apps:
//! the transition starts when the opening windows are drawn). Before this the old window's layer was hidden the moment the new activity
//! was resumed, and the desktop showed through the window until the new one's first frame ("clicking a Settings entry makes the window
//! transparent for a moment").

mod common;
use common::*;
use rbwm::consts::VIEW_VISIBLE;
use rbwm::*;

fn vis(e: &[Effect], window: u64) -> Vec<bool> {
    e.iter().filter_map(|e| if let Effect::SetLayerVisible { window: w, visible, .. } = e { (*w == WindowId(window)).then_some(*visible) } else { None }).collect()
}
fn dispatched(e: &[Effect], window: u64) -> Vec<bool> {
    e.iter().filter_map(|e| if let Effect::DispatchAppVisibility { window: w, visible, .. } = e { (*w == WindowId(window)).then_some(*visible) } else { None }).collect()
}

/// Task 10 with activity A (window 500) on screen, then activity B started on top of it: visible requested, A told to hide, B has no window yet.
fn replaced() -> (WindowManager, TokenId, TokenId) {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, a) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(a));
    assert_eq!(vis(&wm.take_effects(), 500), [true]);
    let b = TokenId(101);
    wm.add_app_token(b, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(b, true);
    wm.set_app_visibility(a, false);
    (wm, a, b)
}

#[test]
fn the_old_window_stays_until_the_new_one_has_drawn() {
    let (mut wm, a, b) = replaced();
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty(), "A is hidden the moment B was requested visible: {e:?}");
    assert!(dispatched(&e, 500).is_empty(), "the client is not told 'invisible' yet either (its ViewRootImpl would relayout GONE)");

    // B's process adds its window and gets a surface: still not drawn
    let attrs = app_attrs(b);
    wm.add_window(APP_SESSION, AddWindowRequest::new(501, attrs.clone())).unwrap();
    wm.relayout(APP_SESSION, WindowId(501), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && dispatched(&e, 500).is_empty());

    // finishDrawing of B: B is shown, and A goes away in the same pass, the show first
    wm.finish_drawing(APP_SESSION, WindowId(501), 0, false);
    let e = wm.take_effects();
    assert_eq!(vis(&e, 501), [true]);
    assert_eq!(vis(&e, 500), [false]);
    assert_eq!(dispatched(&e, 500), [false]);
    let show = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { window, visible: true, .. } if *window == WindowId(501))).unwrap();
    let hide = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { window, visible: false, .. } if *window == WindowId(500))).unwrap();
    assert!(show < hide, "no commit may take A away before B is shown");
}

#[test]
fn the_hold_ends_after_the_transition_timeout_if_the_new_activity_never_draws() {
    let (mut wm, _a, _b) = replaced();
    let e = wm.take_effects();
    let token = e.iter().find_map(|e| if let Effect::ScheduleClosingTimeout { token, delay_ms } = e { assert_eq!(*delay_ms, CLOSING_TIMEOUT_MS); Some(*token) } else { None }).expect("a timeout is scheduled");
    wm.closing_timeout(token);
    let e = wm.take_effects();
    assert_eq!(vis(&e, 500), [false]);
    assert_eq!(dispatched(&e, 500), [false]);
    // a second timeout changes nothing
    wm.closing_timeout(token);
    assert!(wm.take_effects().is_empty());
}

#[test]
fn an_activity_shown_again_before_the_hide_committed_never_changes_for_the_client() {
    // a trampoline activity finishes without drawing: A is the top again
    let (mut wm, a, _b) = replaced();
    wm.take_effects();
    wm.set_app_visibility(a, true);
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && dispatched(&e, 500).is_empty(), "{e:?}");
}

#[test]
fn nothing_waits_when_nothing_replaces_the_activity() {
    // the last activity of a task hides (the task goes to the back): its window goes at once
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, a) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(a));
    wm.take_effects();
    wm.set_app_visibility(a, false);
    let e = wm.take_effects();
    assert_eq!(vis(&e, 500), [false]);
    assert_eq!(dispatched(&e, 500), [false]);
}

#[test]
fn a_replacement_that_finishes_without_drawing_leaves_the_old_window_alone() {
    // B finishes in onCreate (no window): the task manager shows A again, then removes B
    let (mut wm, a, b) = replaced();
    wm.take_effects();
    wm.set_app_visibility(a, true);
    wm.remove_app_token(b);
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && dispatched(&e, 500).is_empty(), "A stayed on screen the whole time: {e:?}");
}

// ---- relaunch: the old window's last frame stays until the new window has drawn ------------------------------------------------------

fn destroyed(e: &[Effect], window: u64) -> usize {
    count(e, |e| matches!(e, Effect::DestroyLayer { window: w, .. } if *w == WindowId(window)))
}

/// Applies layer effects to a set of layers that are on screen, the way a compositor would see them.
fn apply(on_screen: &mut std::collections::BTreeSet<LayerId>, e: &[Effect]) {
    for e in e {
        match e {
            Effect::SetLayerVisible { layer, visible: true, .. } => {
                on_screen.insert(*layer);
            }
            Effect::SetLayerVisible { layer, visible: false, .. } | Effect::DestroyLayer { layer, .. } => {
                on_screen.remove(layer);
            }
            _ => {}
        }
    }
}

#[test]
fn a_relaunch_keeps_the_old_frame_until_the_new_window_drew() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    // ActivityRelaunchItem: the old activity's window is removed ...
    wm.remove_window(APP_SESSION, WindowId(500));
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && destroyed(&e, 500) == 0, "the old layer must stay on screen: {e:?}");
    // ... and the new activity adds its own: not drawn yet, the old picture stays
    let attrs = app_attrs(tok);
    wm.add_window(APP_SESSION, AddWindowRequest::new(501, attrs.clone())).unwrap();
    wm.relayout(APP_SESSION, WindowId(501), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && destroyed(&e, 500) == 0);
    // its first frame: shown, THEN the old layer goes
    wm.finish_drawing(APP_SESSION, WindowId(501), 0, false);
    let e = wm.take_effects();
    assert_eq!(vis(&e, 501), [true]);
    assert_eq!(destroyed(&e, 500), 1);
    let show = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { window, visible: true, .. } if *window == WindowId(501))).unwrap();
    let gone = e.iter().position(|e| matches!(e, Effect::DestroyLayer { window, .. } if *window == WindowId(500))).unwrap();
    assert!(show < gone);
}

#[test]
fn a_relaunch_that_never_draws_drops_the_old_frame_at_the_timeout() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    wm.remove_window(APP_SESSION, WindowId(500));
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::ScheduleClosingTimeout { token, .. } if *token == tok)));
    wm.closing_timeout(tok);
    assert_eq!(destroyed(&wm.take_effects(), 500), 1);
}

#[test]
fn a_destroyed_activity_does_not_leave_its_last_frame_behind() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    wm.remove_app_token(tok);
    let e = wm.take_effects();
    assert_eq!(destroyed(&e, 500), 1);
    assert_eq!(vis(&e, 500), [false]);
}

#[test]
fn twenty_relaunches_in_a_row_never_leave_the_task_empty() {
    // a resize drag with a relaunch at every breakpoint: the window of the activity is removed and added again, 20 times
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    let mut on_screen = std::collections::BTreeSet::new();
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    apply(&mut on_screen, &wm.take_effects());
    assert_eq!(on_screen.len(), 1);
    let mut cur = 500u64;
    for i in 1..=20u64 {
        wm.remove_window(APP_SESSION, WindowId(cur));
        apply(&mut on_screen, &wm.take_effects());
        assert_eq!(on_screen.len(), 1, "relaunch {i}: the old frame is still there after its window was removed");
        let next = 500 + i;
        let attrs = app_attrs(tok);
        wm.add_window(APP_SESSION, AddWindowRequest::new(next, attrs.clone())).unwrap();
        wm.relayout(APP_SESSION, WindowId(next), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
        apply(&mut on_screen, &wm.take_effects());
        assert_eq!(on_screen.len(), 1, "relaunch {i}: the old frame until the new one drew");
        wm.finish_drawing(APP_SESSION, WindowId(next), 0, false);
        let e = wm.take_effects();
        // the show of the new window comes before anything leaves: apply in order and never see an empty screen
        let mut seen_min = usize::MAX;
        for ef in &e {
            apply(&mut on_screen, std::slice::from_ref(ef));
            if matches!(ef, Effect::SetLayerVisible { .. } | Effect::DestroyLayer { .. }) {
                seen_min = seen_min.min(on_screen.len());
            }
        }
        assert!(seen_min >= 1, "relaunch {i}: an empty screen between two effects: {e:?}");
        assert_eq!(on_screen.len(), 1, "relaunch {i}: exactly the new frame is left");
        cur = next;
    }
}

#[test]
fn a_relayout_of_the_held_window_keeps_its_layer() {
    // the old activity's ViewRootImpl relayouts while the new one is starting (insets, configuration): the surface it still has must stay
    // (`relayoutWindow` asks `isClientVisible()`, which is still true until the closing apps are committed)
    let (mut wm, _a, _b) = replaced();
    wm.take_effects();
    let r = wm.relayout(APP_SESSION, WindowId(500), None, -1, -1, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    assert_ne!(r.surface, SurfaceAction::Release, "the held window keeps its surface");
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && destroyed(&e, 500) == 0, "{e:?}");
}

#[test]
fn a_stopped_activity_hiding_its_decor_keeps_its_frame_until_the_replacement_drew() {
    // Activity.performStop: the decor view turns INVISIBLE and the ViewRootImpl relayouts with that: the surface may not go while A is
    // the picture on screen (`WindowState.mAnimatingExit`)
    let (mut wm, _a, b) = replaced();
    wm.take_effects();
    let r = wm.relayout(APP_SESSION, WindowId(500), None, -1, -1, rbwm::consts::VIEW_INVISIBLE, 0, 2, 0, true, true).unwrap();
    assert_eq!(r.surface, SurfaceAction::Release, "the client is told it has no surface");
    let e = wm.take_effects();
    assert!(vis(&e, 500).is_empty() && destroyed(&e, 500) == 0, "A stays on screen: {e:?}");
    // B draws: B shown, then A hidden and destroyed
    let attrs = app_attrs(b);
    wm.add_window(APP_SESSION, AddWindowRequest::new(501, attrs.clone())).unwrap();
    wm.relayout(APP_SESSION, WindowId(501), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    wm.take_effects();
    wm.finish_drawing(APP_SESSION, WindowId(501), 0, false);
    let e = wm.take_effects();
    let show = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { window, visible: true, .. } if *window == WindowId(501))).unwrap();
    let hide = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { window, visible: false, .. } if *window == WindowId(500))).unwrap();
    assert!(show < hide);
    assert_eq!(destroyed(&e, 500), 1);
}

// ---- dialogs of an activity: above its decor window whenever they were added ----------------------------------------------------------

#[test]
fn a_dialog_added_before_the_decor_window_is_above_it() {
    // RequestRoleActivity shows its dialog in onCreate, before the decor window of the activity is added: the dialog (touchable, drawn) must
    // be above the transparent decor window, or it is covered and not clickable
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 600, dialog_attrs(tok));
    show_window(&mut wm, APP_SESSION, 601, app_attrs(tok));
    let order = wm.windows_top_to_bottom(0);
    let pos = |id: u64| order.iter().position(|w| *w == WindowId(id)).unwrap();
    assert!(pos(600) < pos(601), "the dialog is above the main window: {order:?}");
}
