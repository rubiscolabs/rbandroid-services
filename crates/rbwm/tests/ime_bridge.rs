//! The rbwm <-> rbime seam: requested-visibility calls, focus/removal calls, shell keyboard
//! insets, and the `ImeEnv` queries.
mod common;
use common::*;
use rbwm::consts::*;
use rbwm::*;

#[derive(Default)]
struct FakeIme {
    calls: Vec<String>,
}

impl ImeBridge for FakeIme {
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool {
        self.calls.push(format!("req {:?} {} {:?}", window.map(|w| w.0), visible, tracker));
        true
    }
    fn window_focus_lost(&mut self, window: WindowId) {
        self.calls.push(format!("lost {}", window.0));
    }
    fn window_removed(&mut self, window: WindowId) {
        self.calls.push(format!("removed {}", window.0));
    }
}

fn pump(wm: &mut WindowManager) -> Vec<String> {
    let mut b = FakeIme::default();
    wm.dispatch_ime_calls(&mut b);
    b.calls
}

#[test]
fn focus_request_ime_insets_flow_end_to_end() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    // window focus
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert_eq!(pump(&mut wm), vec!["req Some(500) false None"]);
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID, 4242, 0), ImeClientFocusResult::HasImeFocus);
    // no keyboard yet: the app sees an invalid, invisible IME source
    assert_eq!(wm.window_insets_state(WindowId(500)).unwrap().insets_for(&Rect::new(0, 0, W, H), itype::IME), Insets::NONE);

    // app requests the IME (InputMethodManager.showSoftInput -> WindowInsetsController)
    wm.set_pending_ime_tracker(Some(77));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    assert_eq!(pump(&mut wm), vec!["req Some(500) true Some(77)"]);
    // requesting again changes nothing
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    assert!(pump(&mut wm).is_empty());

    // rbime shows the keyboard and answers SetImeInsets once the shell reports its height
    wm.take_effects();
    wm.set_ime_insets(0, 700, true);
    let e = wm.take_effects();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let src = st.peek_source(insets::ID_IME).unwrap();
    assert_eq!(src.frame, Rect::new(0, H - 700, W, H));
    assert!(src.visible);
    assert_eq!(st.insets_for(&Rect::new(0, 0, W, H), itype::IME), Insets::of(0, 0, 0, 700));
    // the focused app is told (resized callback carries the new state) and gets its control
    assert!(e.iter().any(|e| matches!(e, Effect::ResizedCallback { window, insets, .. }
        if *window == WindowId(500) && insets.peek_source(insets::ID_IME).unwrap().visible)));
    let ctl = e.iter().find_map(|e| match e { Effect::InsetsControlChanged { window, controls, .. } if *window == WindowId(500) => Some(controls.clone()), _ => None }).unwrap();
    assert_eq!(ctl.len(), 1);
    assert!(ctl[0].leash.is_some());
    assert_eq!(ctl[0].insets_hint, Insets::of(0, 0, 0, 700));
    assert!(e.iter().any(|e| matches!(e, Effect::CreateInsetsLeash { window: None, layer: None, display: 0, .. })));

    // the app hides the IME again: rbime is told, then reports the keyboard gone
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL & !itype::IME).unwrap();
    assert_eq!(pump(&mut wm), vec!["req Some(500) false None"]);
    wm.take_effects();
    wm.set_ime_insets(0, 700, false);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::DestroyInsetsLeash { .. })));
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&Rect::new(0, 0, W, H), itype::IME), Insets::NONE);
    assert!(st.peek_source(insets::ID_IME).unwrap().has_flags(insets::sflag::INVALID));
}

#[test]
fn control_target_moving_to_a_window_that_does_not_request_the_ime_is_reported() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    pump(&mut wm);
    wm.set_ime_insets(0, 700, true);
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    // window 501 does not request the IME: rbime must hear (501, false) so it hides the keyboard
    let calls = pump(&mut wm);
    assert!(calls.contains(&"req Some(501) false None".to_string()), "{calls:?}");
    assert!(!wm.ime_client_visible(0));
    // 500 left the IME target role while requesting it: restore on return
    assert!(wm.should_restore_ime_visibility(WindowId(500)));
    wm.focus_task(TaskId(10)).unwrap();
    assert!(!wm.should_restore_ime_visibility(WindowId(500)));
}

#[test]
fn focus_loss_and_removal_are_forwarded() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    pump(&mut wm);
    // nothing can take focus: the activity goes away (shell/launcher takes over)
    wm.set_app_visibility(tok, false);
    assert_eq!(pump(&mut wm), vec!["lost 500", "req None false None"]);
    wm.set_app_visibility(tok, true);
    pump(&mut wm);
    // a dialog takes focus: another IME client window took over, no loss reported
    show_window(&mut wm, APP_SESSION, 501, dialog_attrs(tok));
    assert!(!pump(&mut wm).iter().any(|c| c.starts_with("lost")));
    wm.remove_window(APP_SESSION, WindowId(501));
    let c = pump(&mut wm);
    assert!(c.contains(&"removed 501".to_string()));
    wm.remove_window(APP_SESSION, WindowId(500));
    let c = pump(&mut wm);
    assert!(c.contains(&"removed 500".to_string()) && c.contains(&"lost 500".to_string()), "{c:?}");
}

#[test]
fn ime_env_queries() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID, 1, 0), ImeClientFocusResult::HasImeFocus);
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID, 1, 9), ImeClientFocusResult::InvalidDisplayId);
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID + 1, 1, 0), ImeClientFocusResult::NotImeTargetWindow);
    assert_eq!(wm.has_input_method_client_focus(WindowId(12), APP_UID, 1, 0), ImeClientFocusResult::NotImeTargetWindow);
    let vd = wm
        .create_virtual_display(&VirtualDisplayConfig { name: "v".into(), width: 800, height: 600, density_dpi: 240, flags: rbwm::display::vflag::PUBLIC, owner_uid: 0, owner_package: "x".into() })
        .unwrap();
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID, 1, vd), ImeClientFocusResult::DisplayIdMismatch);
    assert_eq!(wm.top_focused_display(), 0);
    assert!(wm.is_ime_input_target(WindowId(500)));
    assert_eq!(wm.get_display_ime_policy(0), 0);
    // an explicit target set by IMMS
    show_window(&mut wm, APP_SESSION, 501, dialog_attrs(tok));
    assert_eq!(wm.has_input_method_client_focus(WindowId(500), APP_UID, 1, 0), ImeClientFocusResult::NotImeTargetWindow);
}

#[test]
fn shell_keyboard_inset_is_the_bottom_height_of_the_display_and_rotates_with_it() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    wm.set_ime_insets(0, 700, true);
    wm.set_display_rotation(0, ROTATION_90).unwrap();
    wm.set_ime_insets(0, 500, true); // the shell reports the landscape keyboard height
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.peek_source(insets::ID_IME).unwrap().frame, Rect::new(0, W - 500, H, W));
    // height 0 or invisible = no IME source frame
    wm.set_ime_insets(0, 0, true);
    assert!(wm.window_insets_state(WindowId(500)).unwrap().peek_source(insets::ID_IME).unwrap().frame.is_empty());
    wm.clear_ime_insets(0);
}
