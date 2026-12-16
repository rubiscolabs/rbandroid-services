mod common;
use common::*;
use rbwm::consts::relayout::*;
use rbwm::consts::*;
use rbwm::seq::is_incoming_seq_stale;
use rbwm::*;

fn resized(e: &[Effect]) -> Vec<&Effect> {
    e.iter().filter(|e| matches!(e, Effect::ResizedCallback { .. })).collect()
}

fn setup() -> (WindowManager, TokenId) {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    (wm, tok)
}

#[test]
fn display_config_numbers_for_the_phone() {
    let wm = phone();
    let c = wm.display_configuration(0);
    // 1080/2.625 = 411.4 -> 411, 2340/2.625 = 891.4 -> 891
    assert_eq!((c.screen_width_dp, c.screen_height_dp, c.smallest_screen_width_dp, c.density_dpi), (411, 891, 411, 420));
    assert_eq!(c.orientation, cfg::ORIENTATION_PORTRAIT);
    // normal size, long (891*3/5 = 534 >= 410), compat needed (short > 321), LTR, not round
    assert_eq!(c.screen_layout & cfg::SCREENLAYOUT_SIZE_MASK, cfg::SCREENLAYOUT_SIZE_NORMAL);
    assert_eq!(c.screen_layout & cfg::SCREENLAYOUT_LONG_MASK, cfg::SCREENLAYOUT_LONG_YES);
    assert!(c.screen_layout & cfg::SCREENLAYOUT_COMPAT_NEEDED != 0);
    assert_eq!(c.screen_layout & cfg::SCREENLAYOUT_ROUND_MASK, cfg::SCREENLAYOUT_ROUND_NO);
    assert_eq!(c.ui_mode, cfg::UI_MODE_TYPE_NORMAL | cfg::UI_MODE_NIGHT_NO);
    assert_eq!(c.window.bounds, Rect::new(0, 0, W, H));
    assert_eq!(c.window.windowing_mode, wmode::WINDOWING_MODE_FULLSCREEN);
}

#[test]
fn screen_layout_reduction_matches_android() {
    use rbwm::config::*;
    // small: long < 470
    let l = compute_screen_layout(reset_screen_layout(0), 320, 426);
    assert_eq!(l & cfg::SCREENLAYOUT_SIZE_MASK, cfg::SCREENLAYOUT_SIZE_SMALL);
    assert_eq!(l & cfg::SCREENLAYOUT_LONG_MASK, cfg::SCREENLAYOUT_LONG_NO);
    // large tablet-ish 600x960 -> xlarge needs short >= 720; this is large
    let l = compute_screen_layout(reset_screen_layout(0), 600, 960);
    assert_eq!(l & cfg::SCREENLAYOUT_SIZE_MASK, cfg::SCREENLAYOUT_SIZE_LARGE);
    let l = compute_screen_layout(reset_screen_layout(0), 800, 1280);
    assert_eq!(l & cfg::SCREENLAYOUT_SIZE_MASK, cfg::SCREENLAYOUT_SIZE_XLARGE);
    // wide/short is symmetric
    assert_eq!(compute_screen_layout(reset_screen_layout(0), 891, 411), compute_screen_layout(reset_screen_layout(0), 411, 891));
    assert_eq!(px_to_dp(1080, 420), 411);
    assert_eq!(px_to_dp(100, 160), 100);
}

#[test]
fn freeform_window_config_comes_from_its_task_bounds() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(100, 200, 900, 1400))).unwrap();
    let tok = TokenId(101);
    wm.add_app_token(tok, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok, true);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok));
    let c = wm.window_merged_config(WindowId(501)).unwrap();
    // 800/2.625 = 304.8 -> 305, 1200/2.625 = 457.1 -> 457; smallest = min(bounds)
    assert_eq!((c.merged.screen_width_dp, c.merged.screen_height_dp, c.merged.smallest_screen_width_dp), (305, 457, 305));
    assert_eq!(c.merged.orientation, cfg::ORIENTATION_PORTRAIT);
    assert_eq!(c.merged.window.windowing_mode, wmode::WINDOWING_MODE_FREEFORM);
    assert_eq!(c.merged.window.bounds, Rect::new(100, 200, 900, 1400));
    assert_eq!(c.merged.window.max_bounds, Rect::new(0, 0, W, H));
    assert_eq!(c.merged.density_dpi, 420);
    assert_eq!(c.global.screen_width_dp, 411);
    // landscape-shaped freeform window
    wm.set_task_bounds(TaskId(11), Rect::new(0, 100, 1000, 600)).unwrap();
    let c = wm.window_merged_config(WindowId(501)).unwrap();
    assert_eq!(c.merged.orientation, cfg::ORIENTATION_LANDSCAPE);
    assert_eq!(c.merged.smallest_screen_width_dp, 190);
}

#[test]
fn legacy_activity_config_excludes_decor_insets() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::fullscreen(10, 0, Rect::new(0, 0, W, H))).unwrap();
    let mut info = AppTokenInfo::new(10, "old.app", APP_UID);
    info.legacy_config_insets = true;
    wm.add_app_token(TokenId(100), info).unwrap();
    wm.set_app_visibility(TokenId(100), true);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(TokenId(100)));
    let c = wm.window_merged_config(WindowId(500)).unwrap();
    // height minus status (88; the 80px notch is covered) and nav (56): 2196/2.625 = 836.6 -> 837
    assert_eq!((c.merged.screen_width_dp, c.merged.screen_height_dp), (411, 837));
    assert_eq!(c.merged.window.app_bounds, Rect::new(0, 88, W, H - 56));
    assert_eq!(c.merged.window.bounds, Rect::new(0, 0, W, H));
    // modern activities are decoupled: full display
    let (_, tok2) = fullscreen_task(&mut wm, 11, 101);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    let c = wm.window_merged_config(WindowId(501)).unwrap();
    assert_eq!(c.merged.screen_height_dp, 891);
    assert_eq!(c.merged.window.app_bounds, Rect::new(0, 0, W, H));
}

#[test]
fn non_activity_windows_use_the_display_configuration() {
    let (mut wm, _) = setup();
    let mut c = CallerInfo::app(APP_UID, 1, "o");
    c.can_draw_overlays = true;
    wm.open_session(SessionId(5), c);
    let mut o = LayoutParams::new(wtype::TYPE_APPLICATION_OVERLAY).with_package("o");
    o.flags |= flag::NOT_FOCUSABLE;
    show_window(&mut wm, SessionId(5), 600, o);
    let c = wm.window_merged_config(WindowId(600)).unwrap();
    assert_eq!(c.merged, c.global);
}

#[test]
fn config_change_resizes_with_report_draw_and_keeps_the_layer_shown() {
    let (mut wm, _) = setup();
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::HasDrawn);
    wm.set_night_mode(true);
    let e = wm.take_effects();
    let r = resized(&e);
    assert_eq!(r.len(), 1);
    let Effect::ResizedCallback { config, report_draw, force_layout, sync_seq_id, .. } = r[0] else { unreachable!() };
    assert_eq!(config.merged.ui_mode & cfg::UI_MODE_NIGHT_MASK, cfg::UI_MODE_NIGHT_YES);
    assert!(*report_draw, "config change makes the window DRAW_PENDING so the client reports its draw");
    assert!(!force_layout);
    assert_eq!(*sync_seq_id, -1);
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::DrawPending);
    // the layer stays shown while waiting for the redraw (no flicker)
    assert!(wm.window_info(WindowId(500)).unwrap().layer_shown);
    assert!(!e.iter().any(|e| matches!(e, Effect::SetLayerVisible { visible: false, .. })));
    wm.finish_drawing(APP_SESSION, WindowId(500), 0, true);
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::HasDrawn);
    // the same setting again produces no callback
    wm.take_effects();
    wm.set_night_mode(true);
    assert!(resized(&wm.take_effects()).is_empty());
}

#[test]
fn unchanged_layout_never_reports_a_resize() {
    let (mut wm, _) = setup();
    for seq in 2..6 {
        let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, seq, 0, true, true).unwrap();
        assert_eq!(r.code, 0);
    }
    assert!(resized(&wm.take_effects()).is_empty());
    wm.set_task_bounds(TaskId(10), Rect::new(0, 0, W, H)).unwrap();
    assert!(resized(&wm.take_effects()).is_empty());
}

#[test]
fn hidden_activity_gets_no_resize_until_visible() {
    let (mut wm, tok) = setup();
    wm.set_app_visibility(tok, false);
    wm.take_effects();
    wm.set_night_mode(true);
    assert!(resized(&wm.take_effects()).is_empty());
    wm.set_app_visibility(tok, true);
    let e = wm.take_effects();
    let r = resized(&e);
    assert_eq!(r.len(), 1);
    assert!(matches!(r[0], Effect::ResizedCallback { config, .. } if config.merged.ui_mode & cfg::UI_MODE_NIGHT_MASK == cfg::UI_MODE_NIGHT_YES));
}

#[test]
fn relayout_reply_carries_latest_config_only_when_visible_requested() {
    let (mut wm, tok) = setup();
    wm.set_app_visibility(tok, false);
    wm.set_night_mode(true);
    // relayout of a hidden activity's window (GONE->... still hidden): last reported config is kept
    let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    let c = r.data.unwrap().config;
    assert_eq!(c.merged.ui_mode & cfg::UI_MODE_NIGHT_MASK, cfg::UI_MODE_NIGHT_NO);
}

#[test]
fn frame_and_insets_sequence_numbers_are_monotonic() {
    let (mut wm, _) = setup();
    let mut last_frames = i32::MIN;
    let mut last_insets = i32::MIN;
    let mut check = |frames_seq: i32, insets_seq: i32| {
        assert!(!is_incoming_seq_stale(last_frames, frames_seq), "frames seq went back {last_frames} -> {frames_seq}");
        assert!(!is_incoming_seq_stale(last_insets, insets_seq), "insets seq went back {last_insets} -> {insets_seq}");
        last_frames = frames_seq;
        last_insets = insets_seq;
    };
    for i in 0..6 {
        if i % 2 == 0 {
            wm.set_task(TaskInfo::freeform(10, 0, Rect::new(0, 0, 500 + i * 10, 800))).unwrap();
        } else {
            wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, 80 + i)), true);
        }
        for e in wm.take_effects() {
            if let Effect::ResizedCallback { frames, insets, .. } = e {
                check(frames.seq, insets.seq);
            }
        }
        let r = wm.relayout(APP_SESSION, WindowId(500), None, 100, 100, VIEW_VISIBLE, 0, 10 + i, 0, true, true).unwrap().data.unwrap();
        check(r.frames.seq, r.insets.seq);
    }
}

#[test]
fn bar_height_change_reports_new_insets_to_visible_windows_only() {
    let (mut wm, tok) = setup();
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, 100)), true);
    let e = wm.take_effects();
    assert_eq!(resized(&e).len(), 1);
    let Effect::ResizedCallback { insets, report_draw, .. } = resized(&e)[0] else { unreachable!() };
    assert_eq!(insets.insets_for(&Rect::new(0, 0, W, H), itype::STATUS_BARS), Insets::of(0, 100, 0, 0));
    assert!(!report_draw, "an insets-only change does not need a redraw report");
    wm.set_app_visibility(tok, false);
    wm.take_effects();
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, 90)), true);
    assert!(resized(&wm.take_effects()).is_empty());
}

#[test]
fn sync_request_flow_with_buffers() {
    let (mut wm, _) = setup();
    let seq = wm.request_sync(WindowId(500)).unwrap();
    let e = wm.take_effects();
    let r = resized(&e);
    assert_eq!(r.len(), 1);
    let Effect::ResizedCallback { sync_with_buffers, report_draw, force_layout, sync_seq_id, .. } = r[0] else { unreachable!() };
    assert!(*sync_with_buffers && *report_draw && *force_layout);
    assert_eq!(*sync_seq_id, seq);
    // a stale finishDrawing (older seq) drops its buffers and does not complete the sync
    wm.finish_drawing(APP_SESSION, WindowId(500), seq - 1, true);
    let e = wm.take_effects();
    assert!(!e.iter().any(|e| matches!(e, Effect::SyncFinished { .. } | Effect::ApplyPostDrawTransaction { .. })));
    // cancelDraw says the client must redraw
    assert!(wm.cancel_draw(APP_SESSION, WindowId(500), seq));
    // relayout with last sync id >= prepared id asks to cancel & redraw; reports sync id
    let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, 5, seq, true, true).unwrap();
    assert!(r.code & RELAYOUT_RES_CANCEL_AND_REDRAW != 0);
    // the matching finishDrawing completes it
    wm.finish_drawing(APP_SESSION, WindowId(500), seq, true);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::SyncFinished { window, seq: s } if *window == WindowId(500) && *s == seq)));
    assert!(e.iter().any(|e| matches!(e, Effect::ApplyPostDrawTransaction { .. })));
    assert!(!wm.cancel_draw(APP_SESSION, WindowId(500), seq));
}

#[test]
fn relayout_hands_out_the_sync_id_for_a_pending_sync() {
    let (mut wm, _) = setup();
    let seq = wm.request_sync(WindowId(500)).unwrap();
    wm.take_effects();
    let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, 5, 0, true, true).unwrap();
    assert_eq!(r.data.unwrap().sync_seq_id, seq);
    let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, 6, seq, true, true).unwrap();
    assert_eq!(r.data.unwrap().sync_seq_id, -1);
}

#[test]
fn removing_a_window_completes_its_pending_sync() {
    let (mut wm, _) = setup();
    let seq = wm.request_sync(WindowId(500)).unwrap();
    wm.take_effects();
    wm.remove_window(APP_SESSION, WindowId(500));
    assert!(wm.take_effects().iter().any(|e| matches!(e, Effect::SyncFinished { seq: s, .. } if *s == seq)));
}

#[test]
fn given_insets_hint_clears_insets_pending_and_sets_ime_visible_frame() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let ime = show_ime_window(&mut wm, 800, 800);
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    // the IME reports that its visible region starts 100px below its top (candidate bar above)
    wm.set_insets(IME_SESSION, ime, 0, Rect::EMPTY, Rect::new(0, 100, 0, 0));
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let src = st.peek_source(insets::ID_IME).unwrap();
    assert_eq!(src.frame, Rect::new(0, 1540, W, H));
    assert_eq!(src.visible_frame, Some(Rect::new(0, 1640, W, H)));
    // relayout with INSETS_PENDING sets the flag; setInsets clears it (no panic path)
    wm.relayout(IME_SESSION, ime, None, W, 800, VIEW_VISIBLE, RELAYOUT_INSETS_PENDING, 5, 0, true, true).unwrap();
    wm.set_insets(IME_SESSION, ime, 0, Rect::EMPTY, Rect::EMPTY);
}

#[test]
fn back_callback_and_misc_hooks() {
    let (mut wm, _) = setup();
    wm.set_on_back_invoked_callback_info(APP_SESSION, WindowId(500), Some((42, 1)));
    assert_eq!(wm.back_callback_info(WindowId(500)), Some((42, 1)));
    // other sessions cannot change it
    wm.set_on_back_invoked_callback_info(SYS_SESSION, WindowId(500), None);
    assert_eq!(wm.back_callback_info(WindowId(500)), Some((42, 1)));
    wm.set_on_back_invoked_callback_info(APP_SESSION, WindowId(500), None);
    assert_eq!(wm.back_callback_info(WindowId(500)), None);
    assert!(!wm.out_of_memory(APP_SESSION, WindowId(500)));
    // freeform-only moving
    assert!(!wm.start_moving_task(APP_SESSION, WindowId(500), 1.0, 2.0));
    wm.set_task(TaskInfo::freeform(10, 0, Rect::new(0, 0, 500, 500))).unwrap();
    wm.take_effects();
    assert!(wm.start_moving_task(APP_SESSION, WindowId(500), 1.0, 2.0));
    wm.finish_moving_task(APP_SESSION, WindowId(500));
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::StartMovingTask { .. })));
    assert!(e.iter().any(|e| matches!(e, Effect::FinishMovingTask { .. })));
    // embedded input channels need privilege for system types
    assert!(wm.grant_input_channel(APP_SESSION, 0, 9, Some(WindowId(500)), 0, wtype::TYPE_APPLICATION, 0).is_ok());
    assert!(matches!(wm.grant_input_channel(APP_SESSION, 0, 9, None, 0, wtype::TYPE_SYSTEM_ALERT, 0), Err(WmError::Security(_))));
}

#[test]
fn orientation_requests_reach_the_shell_once_per_change() {
    let (mut wm, tok) = setup();
    let orient_effects = |e: &[Effect]| -> Vec<(Option<TaskId>, i32)> { e.iter().filter_map(|e| match e { Effect::RequestOrientation { task, orientation, .. } => Some((*task, *orientation)), _ => None }).collect() };
    wm.set_app_requested_orientation(tok, orient::LANDSCAPE);
    assert_eq!(orient_effects(&wm.take_effects()), vec![(Some(TaskId(10)), orient::LANDSCAPE)]);
    wm.set_app_requested_orientation(tok, orient::LANDSCAPE);
    assert!(orient_effects(&wm.take_effects()).is_empty());
    wm.set_app_requested_orientation(tok, orient::UNSPECIFIED);
    assert_eq!(orient_effects(&wm.take_effects()), vec![(Some(TaskId(10)), orient::UNSPECIFIED)]);
    // window attribute screenOrientation is honoured when the activity has no explicit request
    let mut a = app_attrs(tok);
    a.screen_orientation = orient::SENSOR_PORTRAIT;
    wm.relayout(APP_SESSION, WindowId(500), Some(a), W, H, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    let e = wm.take_effects();
    assert_eq!(orient_effects(&e), vec![(Some(TaskId(10)), orient::SENSOR_PORTRAIT)]);
    assert!(e.iter().any(|e| matches!(e, Effect::RequestOrientation { window: Some(w), .. } if *w == WindowId(500))));
}

#[test]
fn only_the_top_visible_activity_of_a_task_decides_orientation() {
    let (mut wm, tok) = setup();
    wm.set_app_requested_orientation(tok, orient::PORTRAIT);
    wm.take_effects();
    let tok2 = TokenId(101);
    wm.add_app_token(tok2, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok2, true);
    wm.set_app_requested_orientation(tok2, orient::LANDSCAPE);
    assert!(wm.take_effects().iter().any(|e| matches!(e, Effect::RequestOrientation { orientation, .. } if *orientation == orient::LANDSCAPE)));
    // the top activity goes away: the one below decides again
    wm.remove_app_token(tok2);
    assert!(wm.take_effects().iter().any(|e| matches!(e, Effect::RequestOrientation { orientation, .. } if *orientation == orient::PORTRAIT)));
}

#[test]
fn window_tokens_persist_and_implicit_ones_do_not() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let sys = CallerInfo::privileged(1000, 1, "android");
    wm.add_window_token(&sys, TokenId(9), wtype::TYPE_WALLPAPER, 0).unwrap();
    assert!(wm.is_window_token(TokenId(9)));
    // removal needs MANAGE_APP_TOKENS
    assert!(wm.remove_window_token(&CallerInfo::app(1, 1, "x"), TokenId(9), 0).is_err());
    // add the same token twice: ignored
    wm.add_window_token(&sys, TokenId(9), wtype::TYPE_WALLPAPER, 0).unwrap();
    // wrong display: no-op
    wm.remove_window_token(&sys, TokenId(9), 4).unwrap();
    assert!(wm.is_window_token(TokenId(9)));
    wm.remove_window_token(&sys, TokenId(9), 0).unwrap();
    assert!(!wm.is_window_token(TokenId(9)));
    // add_app_token errors
    assert!(wm.add_app_token(TokenId(1), AppTokenInfo::new(77, "x", 1)).is_err());
    wm.set_task(TaskInfo::fullscreen(10, 0, Rect::new(0, 0, W, H))).unwrap();
    wm.add_app_token(TokenId(1), AppTokenInfo::new(10, "x", 1)).unwrap();
    assert!(wm.add_app_token(TokenId(1), AppTokenInfo::new(10, "x", 1)).is_err());
    // activity tokens persist when their last window goes
    show_window_hidden_ok(&mut wm);
}

fn show_window_hidden_ok(wm: &mut WindowManager) {
    wm.set_app_visibility(TokenId(1), true);
    wm.open_session(APP_SESSION, CallerInfo::app(1, 1, "x"));
    let mut a = app_attrs(TokenId(1));
    a.package_name = "x".into();
    show_window(wm, APP_SESSION, 50, a);
    wm.remove_window(APP_SESSION, WindowId(50));
    assert!(wm.is_window_token(TokenId(1)));
}

#[test]
fn set_task_errors_and_task_order() {
    let mut wm = phone();
    assert!(wm.set_task(TaskInfo::fullscreen(1, 9, Rect::new(0, 0, 1, 1))).is_err());
    for i in 1..=3 {
        wm.set_task(TaskInfo::fullscreen(i, 0, Rect::new(0, 0, W, H))).unwrap();
    }
    assert_eq!(wm.task_order(0), vec![TaskId(1), TaskId(2), TaskId(3)]);
    wm.set_task_order(0, vec![TaskId(3), TaskId(1)]);
    assert_eq!(wm.task_order(0), vec![TaskId(2), TaskId(3), TaskId(1)]);
    wm.focus_task(TaskId(2)).unwrap();
    assert_eq!(wm.task_order(0), vec![TaskId(3), TaskId(1), TaskId(2)]);
    assert!(wm.set_task_bounds(TaskId(9), Rect::EMPTY).is_err());
    wm.remove_task(TaskId(2));
    assert_eq!(wm.task_order(0), vec![TaskId(3), TaskId(1)]);
}
