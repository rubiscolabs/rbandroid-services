mod common;
use common::*;
use rbwm::consts::add::*;
use rbwm::consts::*;
use rbwm::*;

fn add(wm: &mut WindowManager, session: SessionId, client: u64, a: LayoutParams) -> i32 {
    wm.add_window(session, AddWindowRequest::new(client, a)).unwrap().code
}

fn setup() -> (WindowManager, TokenId) {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    wm.take_effects();
    (wm, tok)
}

#[test]
fn unknown_session_is_an_illegal_state() {
    let (mut wm, tok) = setup();
    let e = wm.add_window(SessionId(99), AddWindowRequest::new(1, app_attrs(tok))).unwrap_err();
    assert!(matches!(e, WmError::IllegalState(_)));
}

#[test]
fn invalid_window_types() {
    let (mut wm, _) = setup();
    assert_eq!(add(&mut wm, APP_SESSION, 1, LayoutParams::new(100)), ADD_INVALID_TYPE);
    assert_eq!(add(&mut wm, APP_SESSION, 2, LayoutParams::new(0)), ADD_INVALID_TYPE);
    assert_eq!(add(&mut wm, APP_SESSION, 3, LayoutParams::new(3000)), ADD_INVALID_TYPE);
    assert_eq!(wm.window_count(), 0);
}

#[test]
fn app_window_needs_a_known_activity_token() {
    let (mut wm, tok) = setup();
    // no token at all / unknown token
    assert_eq!(add(&mut wm, APP_SESSION, 1, LayoutParams::new(wtype::TYPE_BASE_APPLICATION)), ADD_BAD_APP_TOKEN);
    assert_eq!(add(&mut wm, APP_SESSION, 2, LayoutParams::new(wtype::TYPE_BASE_APPLICATION).with_token(TokenId(12345))), ADD_BAD_APP_TOKEN);
    // a plain window token is not an application token
    let sys = CallerInfo::privileged(1000, 1, "android");
    wm.add_window_token(&sys, TokenId(777), wtype::TYPE_TOAST, 0).unwrap();
    assert_eq!(add(&mut wm, APP_SESSION, 3, LayoutParams::new(wtype::TYPE_APPLICATION).with_token(TokenId(777))), ADD_NOT_APP_TOKEN);
    // the real one works
    assert!(add(&mut wm, APP_SESSION, 4, app_attrs(tok)) >= 0);
}

#[test]
fn sub_window_rules() {
    let (mut wm, tok) = setup();
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    // unknown parent window
    assert_eq!(add(&mut wm, APP_SESSION, 1, LayoutParams::new(wtype::TYPE_APPLICATION_PANEL).with_token(TokenId(999))), ADD_BAD_SUBWINDOW_TOKEN);
    // no token
    assert_eq!(add(&mut wm, APP_SESSION, 2, LayoutParams::new(wtype::TYPE_APPLICATION_PANEL)), ADD_BAD_SUBWINDOW_TOKEN);
    // parent = the window's own IWindow identity (500)
    assert!(add(&mut wm, APP_SESSION, 3, LayoutParams::new(wtype::TYPE_APPLICATION_PANEL).with_token(TokenId(500))) >= 0);
    // a sub-window cannot be a parent
    assert_eq!(add(&mut wm, APP_SESSION, 4, LayoutParams::new(wtype::TYPE_APPLICATION_SUB_PANEL).with_token(TokenId(3))), ADD_BAD_SUBWINDOW_TOKEN);
    // the child lives in the parent's token and display
    let i = wm.window_info(WindowId(3)).unwrap();
    assert_eq!(i.token, tok);
    assert_eq!(i.parent, Some(WindowId(500)));
}

#[test]
fn duplicate_add() {
    let (mut wm, tok) = setup();
    assert!(add(&mut wm, APP_SESSION, 500, app_attrs(tok)) >= 0);
    assert_eq!(add(&mut wm, APP_SESSION, 500, app_attrs(tok)), ADD_DUPLICATE_ADD);
    assert_eq!(add(&mut wm, SYS_SESSION, 500, app_attrs(tok)), ADD_DUPLICATE_ADD);
}

#[test]
fn invalid_and_private_displays() {
    let (mut wm, tok) = setup();
    let mut r = AddWindowRequest::new(1, app_attrs(tok));
    r.display_id = 7;
    assert_eq!(wm.add_window(APP_SESSION, r).unwrap().code, ADD_INVALID_DISPLAY);
    // a private virtual display owned by another uid
    let id = wm
        .create_virtual_display(&VirtualDisplayConfig { name: "vd".into(), width: 800, height: 600, density_dpi: 240, flags: 0, owner_uid: 10999, owner_package: "other".into() })
        .unwrap();
    let mut a = LayoutParams::new(wtype::TYPE_TOAST).with_package("com.example.app");
    a.token = Some(TokenId(55));
    let mut r = AddWindowRequest::new(2, a);
    r.display_id = id;
    assert_eq!(wm.add_window(APP_SESSION, r).unwrap().code, ADD_INVALID_DISPLAY);
}

#[test]
fn application_overlay_requires_the_overlay_permission() {
    let (mut wm, _) = setup();
    let a = || LayoutParams::new(wtype::TYPE_APPLICATION_OVERLAY).with_package("com.example.app");
    assert_eq!(add(&mut wm, APP_SESSION, 1, a()), ADD_PERMISSION_DENIED);
    let mut c = CallerInfo::app(APP_UID, 4242, "com.example.app");
    c.can_draw_overlays = true;
    wm.open_session(SessionId(5), c);
    let code = add(&mut wm, SessionId(5), 2, a());
    assert!(code >= 0);
    // without a token the window gets its own plain token, removed with the window
    assert!(wm.is_window_token(TokenId(2)));
    wm.remove_window(SessionId(5), WindowId(2));
    assert!(!wm.is_window_token(TokenId(2)));
}

#[test]
fn legacy_system_alert_windows() {
    let (mut wm, _) = setup();
    let mut c = CallerInfo::app(APP_UID, 4242, "com.example.app");
    c.can_draw_overlays = true;
    wm.open_session(SessionId(5), c.clone());
    // targeting O+: TYPE_SYSTEM_ALERT needs INTERNAL_SYSTEM_WINDOW even with the overlay permission
    let a = LayoutParams::new(wtype::TYPE_SYSTEM_ALERT).with_package("com.example.app");
    assert_eq!(add(&mut wm, SessionId(5), 1, a.clone()), ADD_PERMISSION_DENIED);
    // an old app (target 25) with the overlay permission may
    c.target_sdk = 25;
    wm.open_session(SessionId(6), c);
    assert!(add(&mut wm, SessionId(6), 2, a.clone()) >= 0);
    // system uid is always fine
    assert!(add(&mut wm, SYS_SESSION, 3, a) >= 0);
}

#[test]
fn unprivileged_system_types_are_denied() {
    let (mut wm, _) = setup();
    for (i, t) in [wtype::TYPE_SYSTEM_DIALOG, wtype::TYPE_KEYGUARD, wtype::TYPE_DRAG, wtype::TYPE_SCREENSHOT].into_iter().enumerate() {
        assert_eq!(add(&mut wm, APP_SESSION, 1 + i as u64, LayoutParams::new(t)), ADD_PERMISSION_DENIED, "type {t}");
    }
    let mut ro = LayoutParams::new(wtype::TYPE_BASE_APPLICATION);
    ro.private_flags |= pflag::IS_ROUNDED_CORNERS_OVERLAY;
    assert_eq!(add(&mut wm, APP_SESSION, 9, ro), ADD_PERMISSION_DENIED);
}

#[test]
fn input_method_window_needs_the_input_method_token() {
    let (mut wm, _) = setup();
    let sys = CallerInfo::privileged(IME_UID, 5, "ime");
    wm.open_session(IME_SESSION, sys.clone());
    let a = |tok: Option<u64>| {
        let mut a = LayoutParams::new(wtype::TYPE_INPUT_METHOD).with_package("ime");
        a.token = tok.map(TokenId);
        a
    };
    assert_eq!(add(&mut wm, IME_SESSION, 1, a(None)), ADD_BAD_APP_TOKEN);
    assert_eq!(add(&mut wm, IME_SESSION, 2, a(Some(4242))), ADD_BAD_APP_TOKEN);
    wm.add_window_token(&sys, TokenId(9), wtype::TYPE_WALLPAPER, 0).unwrap();
    assert_eq!(add(&mut wm, IME_SESSION, 3, a(Some(9))), ADD_BAD_APP_TOKEN);
    wm.add_window_token(&sys, TokenId(10), wtype::TYPE_INPUT_METHOD, 0).unwrap();
    assert!(add(&mut wm, IME_SESSION, 4, a(Some(10))) >= 0);
    // an app without MANAGE_APP_TOKENS cannot create window tokens
    let e = wm.add_window_token(&CallerInfo::app(APP_UID, 1, "x"), TokenId(11), wtype::TYPE_INPUT_METHOD, 0).unwrap_err();
    assert!(matches!(e, WmError::Security(_)));
}

#[test]
fn toast_windows() {
    let (mut wm, _) = setup();
    let sys = CallerInfo::privileged(1000, 1, "android");
    // apps targeting > N MR1 must use the token from the notification service
    let toast = |tok: Option<u64>| {
        let mut a = LayoutParams::new(wtype::TYPE_TOAST).with_package("com.example.app");
        a.token = tok.map(TokenId);
        a.flags |= flag::NOT_FOCUSABLE;
        a
    };
    assert_eq!(add(&mut wm, APP_SESSION, 1, toast(None)), ADD_BAD_APP_TOKEN);
    wm.add_window_token(&sys, TokenId(66), wtype::TYPE_TOAST, 0).unwrap();
    wm.take_effects();
    assert!(add(&mut wm, APP_SESSION, 2, toast(Some(66))) >= 0);
    let e = wm.take_effects();
    // flags/timeouts normalised by adjustWindowParamsLw
    assert!(e.iter().any(|e| matches!(e, Effect::ScheduleToastTimeout { window, delay_ms: 3500 } if *window == WindowId(2))));
    assert!(wm.focused_window(0).is_none());
    // only one toast per uid at a time
    assert_eq!(add(&mut wm, APP_SESSION, 3, toast(Some(66))), ADD_DUPLICATE_ADD);
    // timeout hides the window for good
    wm.relayout(APP_SESSION, WindowId(2), None, 300, 100, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    wm.finish_drawing(APP_SESSION, WindowId(2), 0, false);
    assert!(wm.window_info(WindowId(2)).unwrap().layer_shown);
    wm.toast_timeout(WindowId(2));
    assert!(!wm.window_info(WindowId(2)).unwrap().layer_shown);
    // a legacy app (target 25) may add a toast without a token
    let mut c = CallerInfo::app(APP_UID + 1, 1, "old.app");
    c.target_sdk = 25;
    wm.open_session(SessionId(8), c);
    assert!(add(&mut wm, SessionId(8), 4, toast(None)) >= 0);
}

#[test]
fn starting_windows() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::fullscreen(10, 0, Rect::new(0, 0, W, H))).unwrap();
    let t1 = TokenId(100);
    wm.add_app_token(t1, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    let starting = |t: TokenId| LayoutParams::new(wtype::TYPE_APPLICATION_STARTING).with_token(t);
    assert_eq!(add(&mut wm, SYS_SESSION, 1, starting(t1)), ADD_STARTING_NOT_NEEDED);
    let t2 = TokenId(101);
    let mut info = AppTokenInfo::new(10, "com.example.app", APP_UID);
    info.starting_window_expected = true;
    wm.add_app_token(t2, info).unwrap();
    assert!(add(&mut wm, SYS_SESSION, 2, starting(t2)) >= 0);
    assert_eq!(add(&mut wm, SYS_SESSION, 3, starting(t2)), ADD_DUPLICATE_ADD);
}

#[test]
fn security_exceptions_for_privileged_attributes() {
    let (mut wm, tok) = setup();
    let mut a = app_attrs(tok);
    a.private_flags |= pflag::TRUSTED_OVERLAY;
    assert!(matches!(wm.add_window(APP_SESSION, AddWindowRequest::new(1, a)), Err(WmError::Security(_))));
    let mut a = app_attrs(tok);
    a.provided_insets = Some(vec![InsetsFrameProvider { id: 3, type_: itype::STATUS_BARS, index: 0 }]);
    assert!(matches!(wm.add_window(APP_SESSION, AddWindowRequest::new(2, a)), Err(WmError::Security(_))));
    // nothing was added by the failed calls
    assert_eq!(wm.window_count(), 0);
    assert!(wm.live_layers().is_empty());
}

#[test]
fn singleton_system_bar_windows() {
    let (mut wm, _) = setup();
    let a = || LayoutParams::new(wtype::TYPE_STATUS_BAR).with_package("android");
    // Rubisco has no SystemUI: unprivileged callers cannot add one
    assert!(matches!(wm.add_window(APP_SESSION, AddWindowRequest::new(1, a())), Err(WmError::Security(_))));
    let mut tok = a();
    tok.token = Some(TokenId(777));
    assert!(add(&mut wm, SYS_SESSION, 2, tok.clone()) >= 0);
    tok.token = Some(TokenId(778));
    assert_eq!(add(&mut wm, SYS_SESSION, 3, tok), ADD_MULTIPLE_SINGLETON);
    // TYPE_STATUS_BAR_PANEL is simply invalid
    assert_eq!(add(&mut wm, SYS_SESSION, 4, LayoutParams::new(wtype::TYPE_STATUS_BAR_PANEL)), ADD_INVALID_TYPE);
}

#[test]
fn other_user_needs_privilege() {
    let (mut wm, tok) = setup();
    let mut r = AddWindowRequest::new(1, app_attrs(tok));
    r.user_id = 10;
    assert_eq!(wm.add_window(APP_SESSION, r).unwrap().code, ADD_INVALID_USER);
    let mut r = AddWindowRequest::new(2, app_attrs(tok));
    r.user_id = 10;
    // privileged callers may (their uid maps to user 0 and the request is for another)
    assert!(wm.add_window(SYS_SESSION, r).unwrap().code >= 0);
}

#[test]
fn activity_token_is_replaced_for_system_types() {
    let (mut wm, tok) = setup();
    let mut c = CallerInfo::app(APP_UID, 4242, "com.example.app");
    c.can_draw_overlays = true;
    wm.open_session(SessionId(5), c);
    let mut a = LayoutParams::new(wtype::TYPE_APPLICATION_OVERLAY).with_package("com.example.app");
    a.token = Some(tok); // an activity token used for an overlay window
    assert!(add(&mut wm, SessionId(5), 7, a) >= 0);
    let i = wm.window_info(WindowId(7)).unwrap();
    assert_ne!(i.token, tok);
    assert_eq!(i.task, None);
}

#[test]
fn token_on_another_display_is_unknown() {
    let (mut wm, tok) = setup();
    let id = wm
        .create_virtual_display(&VirtualDisplayConfig { name: "vd".into(), width: 800, height: 600, density_dpi: 240, flags: vflag_public(), owner_uid: 0, owner_package: "x".into() })
        .unwrap();
    let mut r = AddWindowRequest::new(1, app_attrs(tok));
    r.display_id = id;
    assert_eq!(wm.add_window(APP_SESSION, r).unwrap().code, ADD_BAD_APP_TOKEN);
}

fn vflag_public() -> i32 {
    rbwm::display::vflag::PUBLIC
}

#[test]
fn add_result_carries_insets_and_controls_but_no_config() {
    let (mut wm, tok) = setup();
    let r = wm.add_window(APP_SESSION, AddWindowRequest::new(1, app_attrs(tok))).unwrap();
    let d = r.data.unwrap();
    assert_eq!(d.config, MergedConfig::default());
    assert!(d.insets.peek_source(insets::ids::STATUS_BAR).is_some());
    assert!(d.controls.is_empty());
    assert_eq!(d.frames.attached_frame, None);
    // a child reports its parent's frame as attached frame
    show_window(&mut wm, APP_SESSION, 2, app_attrs(tok));
    let r = wm.add_window(APP_SESSION, AddWindowRequest::new(3, LayoutParams::new(wtype::TYPE_APPLICATION_PANEL).with_token(TokenId(2)))).unwrap();
    assert_eq!(r.data.unwrap().frames.attached_frame, Some(Rect::new(0, 0, W, H)));
}
