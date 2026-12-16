mod common;
use common::*;
use rbwm::consts::*;
use rbwm::*;

fn focus_events(e: &[Effect]) -> Vec<(Option<WindowId>, Option<WindowId>)> {
    e.iter().filter_map(|e| match e { Effect::FocusChanged { lost, gained, .. } => Some((*lost, *gained)), _ => None }).collect()
}

#[test]
fn focus_follows_the_shell_focused_task() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (t1, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    wm.take_effects();
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    // the shell has not focused task 2 yet: task 1 (focused app) keeps focus? the new window is
    // in a task above, with no focused app set, so the topmost focusable window wins
    wm.focus_task(t2).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
    wm.take_effects();
    wm.focus_task(t1).unwrap();
    let e = wm.take_effects();
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    // one event describing the move
    assert_eq!(focus_events(&e), vec![(Some(WindowId(501)), Some(WindowId(500)))]);
    assert!(e.iter().any(|e| matches!(e, Effect::SetInputFocus { window: Some(w), .. } if *w == WindowId(500))));
    assert_eq!(wm.task_order(0), vec![t2, t1]);
    assert!(wm.window_info(WindowId(500)).unwrap().has_focus);
    assert!(!wm.window_info(WindowId(501)).unwrap().has_focus);
    // unknown task
    assert!(wm.focus_task(TaskId(99)).is_err());
}

#[test]
fn dialog_takes_focus_and_returns_it_when_removed() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    show_window(&mut wm, APP_SESSION, 501, dialog_attrs(tok));
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
    let e = wm.take_effects();
    assert_eq!(focus_events(&e), vec![(Some(WindowId(500)), Some(WindowId(501)))]);
    // the dialog is centered in the area between the bars (88..2284), wrap content 600x400
    wm.relayout(APP_SESSION, WindowId(501), None, 600, 400, VIEW_VISIBLE, 0, 5, 0, true, true).unwrap();
    assert_eq!(wm.window_info(WindowId(501)).unwrap().frame, Rect::new(240, 986, 840, 1386));
    wm.take_effects();
    wm.remove_window(APP_SESSION, WindowId(501));
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    let e = wm.take_effects();
    assert_eq!(focus_events(&e), vec![(Some(WindowId(501)), Some(WindowId(500)))]);
}

#[test]
fn not_focusable_windows_never_take_focus() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    let mut d = dialog_attrs(tok);
    d.flags |= flag::NOT_FOCUSABLE;
    show_window(&mut wm, APP_SESSION, 501, d);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert!(focus_events(&wm.take_effects()).is_empty());
    // flipping the flag through relayout makes it focusable (focusMayChange)
    wm.relayout(APP_SESSION, WindowId(501), Some(dialog_attrs(tok)), 100, 100, VIEW_VISIBLE, 0, 3, 0, true, true).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
}

#[test]
fn invisible_and_gone_windows_cannot_hold_focus() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    show_window(&mut wm, APP_SESSION, 501, dialog_attrs(tok));
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
    wm.relayout(APP_SESSION, WindowId(501), None, 100, 100, VIEW_INVISIBLE, 0, 2, 0, true, true).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    wm.relayout(APP_SESSION, WindowId(501), None, 100, 100, VIEW_VISIBLE, 0, 3, 0, true, true).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
    wm.relayout(APP_SESSION, WindowId(501), None, 100, 100, VIEW_GONE, 0, 4, 0, true, true).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
}

#[test]
fn hidden_activity_loses_focus_and_shell_policy_hides_windows() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    wm.set_app_visibility(tok, false);
    assert_eq!(wm.focused_window(0), None);
    wm.set_app_visibility(tok, true);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    wm.set_window_visible(WindowId(500), false);
    assert_eq!(wm.focused_window(0), None);
    assert!(!wm.window_info(WindowId(500)).unwrap().layer_shown);
    wm.set_window_visible(WindowId(500), true);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert!(wm.window_info(WindowId(500)).unwrap().layer_shown);
}

#[test]
fn focus_does_not_leak_to_tasks_below_the_focused_app() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    // task 2 is on top but its only window cannot take focus
    let mut a = app_attrs(tok2);
    a.flags |= flag::NOT_FOCUSABLE;
    show_window(&mut wm, APP_SESSION, 501, a);
    wm.focus_task(t2).unwrap();
    assert_eq!(wm.focused_app(0), Some(tok2));
    assert_eq!(wm.focused_window(0), None, "task 1 is below the focused app: no focus there");
    // a window of the focused app that can take focus does
    show_window(&mut wm, APP_SESSION, 502, dialog_attrs(tok2));
    assert_eq!(wm.focused_window(0), Some(WindowId(502)));
}

#[test]
fn overlays_above_apps_take_focus_only_when_focusable() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let mut c = CallerInfo::app(APP_UID + 7, 99, "overlay.app");
    c.can_draw_overlays = true;
    wm.open_session(SessionId(5), c);
    let mut o = LayoutParams::new(wtype::TYPE_APPLICATION_OVERLAY).with_package("overlay.app");
    o.flags |= flag::NOT_FOCUSABLE;
    show_window(&mut wm, SessionId(5), 600, o.clone());
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    o.flags &= !flag::NOT_FOCUSABLE;
    wm.relayout(SessionId(5), WindowId(600), Some(o), 200, 200, VIEW_VISIBLE, 0, 5, 0, true, true).unwrap();
    assert_eq!(wm.focused_window(0), Some(WindowId(600)));
    // z-order: overlay above app
    assert_eq!(wm.windows_top_to_bottom(0), vec![WindowId(600), WindowId(500)]);
}

#[test]
fn ime_window_is_never_focused_and_sits_above_its_target() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    let ime = show_ime_window(&mut wm, 800, 800);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    let order = wm.windows_top_to_bottom(0);
    assert_eq!(order, vec![ime, WindowId(500)]);
    // IME layer is anchored above the app task
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::ImeLayerAnchor { above_task: Some(t), layer: Some(_), .. } if *t == TaskId(10))));
    // a second task on top: IME moves above it once it hosts the focus
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    assert_eq!(wm.windows_top_to_bottom(0), vec![ime, WindowId(501), WindowId(500)]);
    assert_eq!(wm.ime_control_target(0), Some(WindowId(501)));
    wm.take_effects();
    wm.focus_task(TaskId(10)).unwrap();
    // IME follows the new focus: layered above task 10, whose window is beneath task 11's
    assert_eq!(wm.ime_control_target(0), Some(WindowId(500)));
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::ImeTargetChanged { window: Some(w), .. } if *w == WindowId(500))));
    assert!(e.iter().any(|e| matches!(e, Effect::ImeLayerAnchor { above_task: Some(t), .. } if *t == TaskId(10))));
}

#[test]
fn explicit_ime_input_target_overrides_focus_and_removal_clears_it() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    show_window(&mut wm, APP_SESSION, 501, dialog_attrs(tok));
    assert_eq!(wm.ime_control_target(0), Some(WindowId(501)));
    wm.set_ime_input_target(0, Some(WindowId(500)));
    assert_eq!(wm.ime_control_target(0), Some(WindowId(500)));
    wm.remove_window(APP_SESSION, WindowId(500));
    // the explicit target is gone: back to the focused window
    assert_eq!(wm.ime_control_target(0), Some(WindowId(501)));
}

#[test]
fn alt_focusable_im_window_cannot_be_the_ime_target() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let mut d = dialog_attrs(tok);
    d.flags |= flag::ALT_FOCUSABLE_IM; // focusable but the IME goes to the window behind
    show_window(&mut wm, APP_SESSION, 501, d);
    assert_eq!(wm.focused_window(0), Some(WindowId(501)));
    assert_eq!(wm.ime_control_target(0), None, "the focused window cannot be an IME target");
}

#[test]
fn ime_visibility_requests_reach_the_target_app() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    wm.request_ime_visibility(0, true);
    wm.request_ime_visibility(0, false);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::ShowInsets { window, types } if *window == WindowId(500) && *types == itype::IME)));
    assert!(e.iter().any(|e| matches!(e, Effect::HideInsets { window, types } if *window == WindowId(500) && *types == itype::IME)));
}

#[test]
fn ime_client_visibility_follows_the_new_target_request() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    show_ime_window(&mut wm, 800, 800);
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    assert!(wm.ime_client_visible(0));
    // a second app that did not ask for the IME takes focus: the IME is not requested visible
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    assert!(!wm.ime_client_visible(0));
    let st = wm.window_insets_state(WindowId(501)).unwrap();
    assert!(!st.peek_source(insets::ID_IME).unwrap().visible);
}

#[test]
fn focus_is_per_display() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let vd = wm
        .create_virtual_display(&VirtualDisplayConfig { name: "vd".into(), width: 800, height: 600, density_dpi: 240, flags: rbwm::display::vflag::PUBLIC | rbwm::display::vflag::TRUSTED, owner_uid: 0, owner_package: "x".into() })
        .unwrap();
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    wm.set_task(TaskInfo::fullscreen(20, vd, Rect::new(0, 0, 800, 600))).unwrap();
    let tok2 = TokenId(200);
    wm.add_app_token(tok2, AppTokenInfo::new(20, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok2, true);
    let mut r = AddWindowRequest::new(501, app_attrs(tok2));
    r.display_id = vd;
    assert!(wm.add_window(APP_SESSION, r).unwrap().code >= 0);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert_eq!(wm.focused_window(vd), Some(WindowId(501)));
    wm.relayout(APP_SESSION, WindowId(501), Some(app_attrs(tok2)), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    assert_eq!(wm.window_info(WindowId(501)).unwrap().frame, Rect::new(0, 0, 800, 600));
    // releasing a display with windows is refused; after removal it works
    assert!(wm.release_virtual_display(vd).is_err());
    wm.remove_task(TaskId(20));
    assert_eq!(wm.focused_window(vd), None);
    wm.release_virtual_display(vd).unwrap();
}

#[test]
fn removing_a_task_removes_its_windows_and_moves_focus() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    wm.take_effects();
    wm.remove_task(t2);
    let e = wm.take_effects();
    assert_eq!(count(&e, |e| matches!(e, Effect::DestroyLayer { .. })), 1);
    assert_eq!(wm.window_count(), 1);
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert_eq!(wm.task_order(0), vec![TaskId(10)]);
}

#[test]
fn z_order_of_sub_windows_follows_their_types() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let sub = |t: i32| {
        let mut a = LayoutParams::new(t).with_token(TokenId(500)).with_package("com.example.app");
        a.flags |= flag::NOT_FOCUSABLE;
        a
    };
    show_window(&mut wm, APP_SESSION, 501, sub(wtype::TYPE_APPLICATION_PANEL));
    show_window(&mut wm, APP_SESSION, 502, sub(wtype::TYPE_APPLICATION_MEDIA));
    show_window(&mut wm, APP_SESSION, 503, sub(wtype::TYPE_APPLICATION_ABOVE_SUB_PANEL));
    assert_eq!(wm.windows_top_to_bottom(0), vec![WindowId(503), WindowId(501), WindowId(500), WindowId(502)]);
    // layer order effect is bottom-to-top, per parent window
    let mut wm2 = phone();
    open_sessions(&mut wm2);
    let (_, tok) = fullscreen_task(&mut wm2, 10, 100);
    show_window(&mut wm2, APP_SESSION, 500, app_attrs(tok));
    show_window(&mut wm2, APP_SESSION, 501, sub(wtype::TYPE_APPLICATION_PANEL));
    let e = wm2.take_effects();
    let order = e.iter().rev().find_map(|e| match e { Effect::SetLayerOrder { parent: LayerParent::Task(_), order } => Some(order.clone()), _ => None }).unwrap();
    assert_eq!(order.len(), 1);
    let child = e.iter().rev().find_map(|e| match e { Effect::SetLayerOrder { parent: LayerParent::Window(p), order } if *p == WindowId(500) => Some(order.clone()), _ => None });
    assert!(child.is_some());
}
