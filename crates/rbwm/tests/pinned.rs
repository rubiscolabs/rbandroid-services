//! The pinned (picture-in-picture) task: touchable but never focused, always above every other task, cannot be focused or
//! reordered below, is not an IME target. (`WindowConfiguration.canReceiveKeys`, `isAlwaysOnTop`, `WindowState.canBeImeTarget`.)
mod common;
use common::*;
use rbwm::consts::*;
use rbwm::*;

fn pinned_task(wm: &mut WindowManager, id: i32, token: u64) -> (TaskId, TokenId) {
    let mut t = TaskInfo::freeform(id, 0, Rect::new(600, 1500, 1040, 1750));
    t.windowing_mode = wmode::WINDOWING_MODE_PINNED;
    t.always_on_top = true;
    wm.set_task(t).unwrap();
    let tok = TokenId(token);
    wm.add_app_token(tok, AppTokenInfo::new(id, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok, true);
    (TaskId(id), tok)
}

#[test]
fn a_pinned_window_never_takes_focus_but_stays_visible_and_on_top() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (t1, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    wm.focus_task(t1).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    wm.take_effects();
    // the PiP window appears: the fullscreen window keeps the focus, the PiP window is above it
    let (pt, ptok) = pinned_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(ptok));
    assert_eq!(wm.focused_window(0), Some(WindowId(500)), "PiP never takes the key focus");
    let e = wm.take_effects();
    assert!(!e.iter().any(|e| matches!(e, Effect::FocusChanged { gained: Some(w), .. } if *w == WindowId(501))));
    assert!(wm.window_info(WindowId(501)).unwrap().layer_shown, "visible and touchable");
    // asking the shell to focus the pinned task changes nothing
    wm.focus_task(pt).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    // another fullscreen task comes up and is focused: the PiP window is still on top of it
    let (t2, tok2) = fullscreen_task(&mut wm, 12, 102);
    show_window(&mut wm, APP_SESSION, 502, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(502)));
    let _ = t1;
    let order = wm.windows_top_to_bottom(0);
    let pip_at = order.iter().position(|w| *w == WindowId(501)).unwrap();
    let top_at = order.iter().position(|w| *w == WindowId(502)).unwrap();
    assert!(pip_at < top_at, "top-most first: PiP above the focused task: {order:?}");
    // the shell reorders the tasks with the PiP at the bottom: still above
    wm.set_task_order(0, vec![pt, t1, t2]);
    let order = wm.windows_top_to_bottom(0);
    assert_eq!(order[0], WindowId(501), "{order:?}");
}

#[test]
fn a_pinned_window_is_not_an_ime_target() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, ptok) = pinned_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(ptok));
    assert!(!wm.is_ime_input_target(WindowId(501)));
    wm.set_ime_input_target(0, Some(WindowId(501)));
    wm.request_ime_visibility(0, true);
    // the pinned window cannot receive keys, so it is never the window the keyboard types into
    assert_eq!(wm.focused_window(0), None);
}
