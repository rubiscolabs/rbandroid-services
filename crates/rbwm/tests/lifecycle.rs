mod common;
use common::*;
use rbwm::consts::relayout::*;
use rbwm::consts::*;
use rbwm::*;

#[test]
fn full_window_lifecycle_add_relayout_draw_visible_resize_remove() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (task, tok) = fullscreen_task(&mut wm, 10, 100);
    wm.take_effects();

    // add
    let attrs = app_attrs(tok);
    let add = wm.add_window(APP_SESSION, AddWindowRequest::new(500, attrs.clone())).unwrap();
    assert_eq!(add.code & !0x3, 0);
    assert!(add.code & consts::add::ADD_FLAG_IN_TOUCH_MODE != 0);
    assert!(add.code & consts::add::ADD_FLAG_APP_VISIBLE != 0);
    assert_eq!(add.data.as_ref().unwrap().sync_seq_id, -1);
    let e = wm.take_effects();
    assert!(matches!(e.iter().find(|e| matches!(e, Effect::WindowAdded { .. })), Some(Effect::WindowAdded { window, task: Some(t), .. }) if *window == WindowId(500) && *t == task));
    // the window can already take focus while "adding"
    assert_eq!(wm.focused_window(0), Some(WindowId(500)));
    assert!(e.iter().any(|e| matches!(e, Effect::FocusChanged { gained: Some(g), lost: None, .. } if *g == WindowId(500))));
    assert!(e.iter().any(|e| matches!(e, Effect::SetInputFocus { window: Some(w), .. } if *w == WindowId(500))));
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::NoSurface);

    // first relayout: creates the surface, first-time + surface-changed
    let r = wm.relayout(APP_SESSION, WindowId(500), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    assert_eq!(r.code, RELAYOUT_RES_FIRST_TIME | RELAYOUT_RES_SURFACE_CHANGED);
    let data = r.data.unwrap();
    assert_eq!(data.frames.frame, Rect::new(0, 0, W, H));
    let SurfaceAction::Use(layer) = r.surface else { panic!("no surface") };
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::DrawPending);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::CreateLayer { layer: l, window, parent: LayerParent::Task(t), .. } if *l == layer && *window == WindowId(500) && *t == task)));
    // the layer is not shown until the client has drawn
    assert!(!e.iter().any(|e| matches!(e, Effect::SetLayerVisible { visible: true, .. })));
    // the first resize report asks the client to report its draw
    assert!(e.iter().any(|e| matches!(e, Effect::ResizedCallback { report_draw: true, .. })));

    // finishDrawing: DRAW_PENDING -> COMMIT -> READY -> HAS_DRAWN, layer shown
    wm.finish_drawing(APP_SESSION, WindowId(500), 0, true);
    let e = wm.take_effects();
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::HasDrawn);
    let apply = e.iter().position(|e| matches!(e, Effect::ApplyPostDrawTransaction { .. })).unwrap();
    let show = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { visible: true, .. })).unwrap();
    assert!(apply < show, "buffers are applied before the layer becomes visible");
    assert!(e.iter().any(|e| matches!(e, Effect::ActivityDrawn { token, .. } if *token == tok)));
    assert!(wm.window_info(WindowId(500)).unwrap().layer_shown);

    // a second relayout is no longer "first time"
    let r = wm.relayout(APP_SESSION, WindowId(500), None, W, H, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    assert_eq!(r.code, 0);
    assert_eq!(r.surface, SurfaceAction::Use(layer));

    // the shell shrinks the task: the window is resized
    wm.take_effects();
    wm.set_task(TaskInfo::freeform(10, 0, Rect::new(100, 200, 900, 1400))).unwrap();
    let e = wm.take_effects();
    let resized: Vec<_> = e.iter().filter(|e| matches!(e, Effect::ResizedCallback { .. })).collect();
    assert_eq!(resized.len(), 1);
    let Effect::ResizedCallback { frames, config, .. } = resized[0] else { unreachable!() };
    assert_eq!(frames.frame, Rect::new(100, 200, 900, 1400));
    assert_eq!(config.merged.window.windowing_mode, wmode::WINDOWING_MODE_FREEFORM);
    assert!(e.iter().any(|e| matches!(e, Effect::SetLayerGeometry { size: (800, 1200), .. })));

    // remove: the shell is told at once; the layer of a window of a visible activity stays (its last frame, until the activity's next
    // window drew: tests/closing.rs) and goes hidden, then destroyed once
    wm.take_effects();
    wm.remove_window(APP_SESSION, WindowId(500));
    let mut e = wm.take_effects();
    assert!(!e.iter().any(|e| matches!(e, Effect::DestroyLayer { .. })));
    wm.drop_lingering();
    e.extend(wm.take_effects());
    let hide = e.iter().position(|e| matches!(e, Effect::SetLayerVisible { visible: false, .. })).unwrap();
    let destroy = e.iter().position(|e| matches!(e, Effect::DestroyLayer { layer: l, .. } if *l == layer)).unwrap();
    let removed = e.iter().position(|e| matches!(e, Effect::WindowRemoved { .. })).unwrap();
    assert!(hide < destroy && removed < hide);
    assert!(wm.live_layers().is_empty());
    assert_eq!(wm.focused_window(0), None);
    assert!(e.iter().any(|e| matches!(e, Effect::FocusChanged { lost: Some(l), gained: None, .. } if *l == WindowId(500))));
}

#[test]
fn relayout_gone_destroys_surface_and_release_is_reported() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    let attrs = app_attrs(tok);
    show_window(&mut wm, APP_SESSION, 500, attrs.clone());
    wm.take_effects();
    let r = wm.relayout(APP_SESSION, WindowId(500), None, 0, 0, VIEW_GONE, 0, 2, 0, true, true).unwrap();
    assert_eq!(r.surface, SurfaceAction::Release);
    assert!(r.code & RELAYOUT_RES_SURFACE_CHANGED != 0);
    let e = wm.take_effects();
    assert_eq!(count(&e, |e| matches!(e, Effect::DestroyLayer { .. })), 1);
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::NoSurface);
    // visible again: new surface, draw pending again, first time
    let r = wm.relayout(APP_SESSION, WindowId(500), None, -1, -1, VIEW_VISIBLE, 0, 3, 0, true, true).unwrap();
    assert!(r.code & RELAYOUT_RES_FIRST_TIME != 0 && r.code & RELAYOUT_RES_SURFACE_CHANGED != 0);
    assert_eq!(wm.window_info(WindowId(500)).unwrap().draw_state, DrawState::DrawPending);
}

#[test]
fn stale_relayout_sequence_is_ignored() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let r = wm.relayout(APP_SESSION, WindowId(500), None, 10, 10, VIEW_VISIBLE, 0, 5, 0, true, true).unwrap();
    assert!(r.data.is_some());
    // an older seq than the last one seen returns 0 and changes nothing
    let r = wm.relayout(APP_SESSION, WindowId(500), None, 10, 10, VIEW_GONE, 0, 4, 0, true, true).unwrap();
    assert_eq!(r.code, 0);
    assert!(r.data.is_none());
    assert_eq!(wm.window_info(WindowId(500)).unwrap().view_visibility, VIEW_VISIBLE);
}

#[test]
fn relayout_from_the_wrong_session_does_nothing() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let r = wm.relayout(SYS_SESSION, WindowId(500), None, 10, 10, VIEW_GONE, 0, 9, 0, true, true).unwrap();
    assert!(r.data.is_none());
    assert_eq!(wm.window_info(WindowId(500)).unwrap().view_visibility, VIEW_VISIBLE);
}

#[test]
fn window_type_cannot_change_and_provided_insets_cannot_change() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let mut bad = app_attrs(tok);
    bad.type_ = wtype::TYPE_APPLICATION;
    let e = wm.relayout(APP_SESSION, WindowId(500), Some(bad), 10, 10, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap_err();
    assert!(matches!(e, WmError::IllegalArgument(m) if m.contains("type can not be changed")));
    let mut bad = app_attrs(tok);
    bad.provided_insets = Some(vec![InsetsFrameProvider { id: 1, type_: itype::STATUS_BARS, index: 0 }]);
    let e = wm.relayout(APP_SESSION, WindowId(500), Some(bad), 10, 10, VIEW_VISIBLE, 0, 3, 0, true, true).unwrap_err();
    assert!(matches!(e, WmError::IllegalArgument(m) if m.contains("Insets amount")));
}

#[test]
fn title_and_alpha_changes_in_relayout_reach_shell_and_layer() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    let mut a = app_attrs(tok);
    a.title = "Renamed".into();
    a.alpha = 0.5;
    wm.relayout(APP_SESSION, WindowId(500), Some(a), W, H, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::WindowTitled { title, .. } if title == "Renamed")));
    assert!(e.iter().any(|e| matches!(e, Effect::SetLayerAlpha { alpha, .. } if *alpha == 0.5)));
}

#[test]
fn session_death_removes_all_windows_and_destroys_each_layer_once() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let mut dlg = LayoutParams::new(wtype::TYPE_APPLICATION_ATTACHED_DIALOG).with_token(TokenId(500)).with_title("dlg");
    dlg.width = WRAP_CONTENT;
    dlg.height = WRAP_CONTENT;
    show_window(&mut wm, APP_SESSION, 501, dlg);
    assert_eq!(wm.live_layers().len(), 2);
    wm.take_effects();
    wm.session_died(APP_SESSION);
    let e = wm.take_effects();
    assert_eq!(count(&e, |e| matches!(e, Effect::DestroyLayer { .. })), 2);
    assert_eq!(count(&e, |e| matches!(e, Effect::WindowRemoved { .. })), 2);
    assert_eq!(wm.window_count(), 0);
    assert!(wm.live_layers().is_empty());
}

#[test]
fn activity_drawn_is_reported_once_and_again_after_hide_show() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let e = wm.take_effects();
    assert_eq!(count(&e, |e| matches!(e, Effect::ActivityDrawn { .. })), 1);
    // hide the activity: windows get dispatchAppVisibility(false) and the layer is hidden
    wm.set_app_visibility(tok, false);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::DispatchAppVisibility { visible: false, seq_id: -1, .. })));
    assert!(e.iter().any(|e| matches!(e, Effect::SetLayerVisible { visible: false, .. })));
    // show again: seq id > 0 and the layer returns without a new ActivityDrawn until redrawn
    wm.set_app_visibility(tok, true);
    let e = wm.take_effects();
    let seq = e.iter().find_map(|e| match e { Effect::DispatchAppVisibility { visible: true, seq_id, .. } => Some(*seq_id), _ => None }).unwrap();
    assert!(seq > 0);
    assert!(e.iter().any(|e| matches!(e, Effect::SetLayerVisible { visible: true, .. })));
}

#[test]
fn hidden_activity_window_relayout_does_not_create_surface() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    wm.set_app_visibility(tok, false);
    let attrs = app_attrs(tok);
    wm.add_window(APP_SESSION, AddWindowRequest::new(500, attrs.clone())).unwrap();
    let r = wm.relayout(APP_SESSION, WindowId(500), Some(attrs), -1, -1, VIEW_VISIBLE, 0, 1, 0, true, true).unwrap();
    assert_eq!(r.surface, SurfaceAction::Release);
    assert_eq!(r.code & RELAYOUT_RES_SURFACE_CHANGED, 0);
    assert!(wm.live_layers().is_empty());
}
