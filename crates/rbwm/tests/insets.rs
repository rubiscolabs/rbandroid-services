//! Insets: hand-computed expectations for a 1080x2340 phone (status bar 88px, gesture handle
//! 56px, notch 80px tall at the top centre). Every number below is derived by hand from
//! `InsetsSource.calculateArbitraryInsets` / `WindowLayout.computeFrames`.
mod common;
use common::*;
use rbwm::consts::*;
use rbwm::geom::gravity;
use rbwm::insets::{ids, CutoutSide, DisplayCutout, InsetsState};
use rbwm::*;

fn full() -> Rect {
    Rect::new(0, 0, W, H)
}

fn state_of(wm: &WindowManager, id: u64) -> InsetsState {
    wm.window_insets_state(WindowId(id)).unwrap()
}

#[test]
fn portrait_fullscreen_app_sees_bars_notch_and_gestures() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let st = state_of(&wm, 500);
    let f = full();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::of(0, 88, 0, 56));
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(0, 80, 0, 0));
    assert_eq!(st.insets_for(&f, itype::TAPPABLE_ELEMENT), Insets::of(0, 88, 0, 0));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_GESTURES), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&f, itype::MANDATORY_SYSTEM_GESTURES), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&f, itype::IME), Insets::NONE);
    // status bar + notch together: the larger one wins per side
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::DISPLAY_CUTOUT), Insets::of(0, 88, 0, 0));
    // the display facts the client needs for relative cutout / corners
    assert_eq!(st.display_frame, f);
    assert_eq!(st.display_cutout.safe_insets, Insets::of(0, 80, 0, 0));
    assert_eq!(st.rounded_corners.corners[0].radius, 60);
    // source ids
    assert!(st.peek_source(ids::STATUS_BAR).unwrap().visible);
    assert!(st.peek_source(insets::ID_IME).is_some_and(|s| !s.visible && s.has_flags(insets::sflag::INVALID)));
}

#[test]
fn hidden_status_bar_contributes_nothing_but_keeps_its_frame() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, STATUS_H)), false);
    let e = wm.take_effects();
    let st = state_of(&wm, 500);
    assert_eq!(st.insets_for(&full(), itype::STATUS_BARS), Insets::NONE);
    // "insets ignoring visibility" still sees the frame
    assert_eq!(st.calculate_insets(&full(), Some(&full()), itype::STATUS_BARS, true), Insets::of(0, 88, 0, 0));
    assert!(e.iter().any(|e| matches!(e, Effect::ResizedCallback { window, insets, .. } if *window == WindowId(500) && !insets.peek_source(ids::STATUS_BAR).unwrap().visible)));
}

#[test]
fn legacy_window_fitting_system_bars_is_laid_out_between_the_bars() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    // a window that does not opt into edge-to-edge: default fit types (systemBars), all sides
    let mut a = app_attrs(tok);
    a.fit_insets_types = itype::SYSTEM_BARS;
    a.fit_insets_sides = side::ALL;
    let r = show_window(&mut wm, APP_SESSION, 500, a);
    let f = r.data.unwrap().frames;
    // displayFrame = bounds - (0,88,0,56); the notch (80) is covered by the status bar (88)
    assert_eq!(f.display_frame, Rect::new(0, 88, W, H - 56));
    assert_eq!(f.parent_frame, Rect::new(0, 88, W, H - 56));
    assert_eq!(f.frame, Rect::new(0, 88, W, H - 56));
    assert!(!f.is_parent_frame_clipped_by_display_cutout);
}

#[test]
fn default_cutout_mode_window_hides_below_the_notch_when_bars_are_hidden() {
    // Status bar hidden by the shell: the 88px bar no longer covers the 80px notch, so a
    // DEFAULT-mode window that fits the (invisible) bars must avoid the notch itself.
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, STATUS_H)), false);
    let mut a = app_attrs(tok);
    a.fit_insets_types = 0;
    a.fit_insets_sides = 0;
    a.layout_in_display_cutout_mode = cutout_mode::DEFAULT;
    let f = show_window(&mut wm, APP_SESSION, 500, a).data.unwrap().frames;
    // requested visible types default to all-but-IME, i.e. the status bar is "requested" visible,
    // so systemBars().top (88) >= safeInsetTop (80) and the window may extend under the notch
    assert_eq!(f.frame, full());
    // an app that asked for the bars hidden has systemBars.top == 0 < 80: it is pushed below
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE & !(itype::STATUS_BARS | itype::NAVIGATION_BARS)).unwrap();
    wm.relayout(APP_SESSION, WindowId(500), None, -1, -1, VIEW_VISIBLE, 0, 5, 0, true, true).unwrap();
    // systemBars().top is now 0 < safeInsetTop 80: a DEFAULT-mode window must avoid the notch
    let f = wm.window_info(WindowId(500)).unwrap();
    assert_eq!(f.frame, Rect::new(0, 80, W, H));
}

#[test]
fn landscape_rotation_moves_notch_to_the_left_and_resizes_everything() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    assert_eq!(wm.set_display_rotation(0, ROTATION_90).unwrap(), true);
    // the shell resends its bars for the rotated picture
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, H, 88)), true);
    wm.set_system_bar(0, SystemBarKind::Navigation, Some(Rect::new(0, W - 56, H, W)), true);
    let land = Rect::new(0, 0, H, W);
    let info = wm.display_info(0).unwrap();
    assert_eq!((info.logical_width, info.logical_height, info.rotation), (H, W, 1));
    // notch rect (459,0,621,80) rotated 90deg about 1080 wide: (0,459,80,621) on the left edge
    let c = info.display_cutout.unwrap();
    assert_eq!(c.bounds, vec![(CutoutSide::Left, Rect::new(0, 459, 80, 621))]);
    assert_eq!(c.safe_insets, Insets::of(80, 0, 0, 0));
    let st = state_of(&wm, 500);
    assert_eq!(st.display_frame, land);
    assert_eq!(st.insets_for(&land, itype::DISPLAY_CUTOUT), Insets::of(80, 0, 0, 0));
    assert_eq!(st.insets_for(&land, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    assert_eq!(st.insets_for(&land, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 56));
    // the fullscreen task followed the display; a DEFAULT cutout-mode window avoids the notch
    // on the left (bars give left inset 0 < 80)
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(80, 0, H, W));
    // rounded corners rotated: top-left became bottom-left etc. (all 60 here); centers moved
    assert_eq!(st.rounded_corners.corners[1].cx, H - 60);
    let cfg = wm.window_merged_config(WindowId(500)).unwrap().merged;
    assert_eq!(cfg.orientation, cfg::ORIENTATION_LANDSCAPE);
    assert_eq!(cfg.window.rotation, ROTATION_90);
    assert_eq!((cfg.screen_width_dp, cfg.screen_height_dp), (891, 411));
}

#[test]
fn landscape_default_cutout_mode_window_avoids_the_notch_side() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_display_rotation(0, ROTATION_90).unwrap();
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, H, 88)), true);
    wm.set_system_bar(0, SystemBarKind::Navigation, Some(Rect::new(0, W - 56, H, W)), true);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    // DEFAULT mode, LAYOUT_IN_SCREEN|INSET_DECOR, nothing fitted: the bars give left inset 0 < 80
    let mut a = app_attrs(tok);
    a.layout_in_display_cutout_mode = cutout_mode::DEFAULT;
    let f = show_window(&mut wm, APP_SESSION, 500, a.clone()).data.unwrap().frames;
    assert_eq!(f.frame, Rect::new(80, 0, H, W));
    assert!(f.is_parent_frame_clipped_by_display_cutout);
    // ALWAYS extends into the notch
    a.layout_in_display_cutout_mode = cutout_mode::ALWAYS;
    wm.relayout(APP_SESSION, WindowId(500), Some(a.clone()), -1, -1, VIEW_VISIBLE, 0, 2, 0, true, true).unwrap();
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(0, 0, H, W));
    // SHORT_EDGES on a landscape display lets left/right be filled
    a.layout_in_display_cutout_mode = cutout_mode::SHORT_EDGES;
    wm.relayout(APP_SESSION, WindowId(500), Some(a), -1, -1, VIEW_VISIBLE, 0, 3, 0, true, true).unwrap();
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(0, 0, H, W));
}

#[test]
fn ime_frame_and_insets_when_the_keyboard_is_up() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let ime = show_ime_window(&mut wm, 800, 800);
    // IME laid out at the bottom: display frame excludes the status bar but not the nav bar
    let i = wm.window_info(ime).unwrap();
    assert_eq!(i.display_frame, Rect::new(0, 88, W, H));
    assert_eq!(i.frame, Rect::new(0, H - 800, W, H));
    // the app is the IME control target but did not ask for the IME yet: source invisible
    let st = state_of(&wm, 500);
    let src = st.peek_source(insets::ID_IME).unwrap();
    assert_eq!(src.frame, Rect::new(0, 1540, W, H));
    assert!(!src.visible);
    assert_eq!(st.insets_for(&full(), itype::IME), Insets::NONE);
    // the app requests the IME visible
    wm.take_effects();
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL).unwrap();
    let st = state_of(&wm, 500);
    assert!(st.peek_source(insets::ID_IME).unwrap().visible);
    assert_eq!(st.insets_for(&full(), itype::IME), Insets::of(0, 0, 0, 800));
    let e = wm.take_effects();
    // the app learns through a resized callback (insets changed)
    assert!(e.iter().any(|e| matches!(e, Effect::ResizedCallback { window, insets, .. }
        if *window == WindowId(500) && insets.peek_source(insets::ID_IME).unwrap().visible)));
    // the IME window itself never receives the IME source and always sees a visible nav bar
    let ist = state_of(&wm, 800);
    assert!(ist.peek_source(insets::ID_IME).is_none());
    assert!(ist.peek_source(ids::NAVIGATION_BAR).unwrap().visible);
}

#[test]
fn ime_control_goes_to_the_focused_app_with_a_leash() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.take_effects();
    let ime = show_ime_window(&mut wm, 800, 800);
    let e = wm.take_effects();
    // a leash was created for the IME layer and the app got an InsetsControlChanged with it
    let leash = e.iter().find_map(|e| match e { Effect::CreateInsetsLeash { leash, window: Some(window), .. } if *window == ime => Some(*leash), _ => None }).unwrap();
    let ctl = e.iter().rev().find_map(|e| match e { Effect::InsetsControlChanged { window, controls, .. } if *window == WindowId(500) => Some(controls.clone()), _ => None }).unwrap();
    assert_eq!(ctl.len(), 1);
    assert_eq!(ctl[0].id, insets::ID_IME);
    assert_eq!(ctl[0].leash, Some(leash));
    assert!(!ctl[0].initially_visible);
    assert_eq!(ctl[0].insets_hint, Insets::of(0, 0, 0, 800));
    assert_eq!(wm.ime_control_target(0), Some(WindowId(500)));
    // removing the IME window revokes the control and destroys the leash
    wm.take_effects();
    wm.remove_window(IME_SESSION, ime);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::DestroyInsetsLeash { leash: l } if *l == leash)));
    assert!(e.iter().any(|e| matches!(e, Effect::InsetsControlChanged { window, controls, .. } if *window == WindowId(500) && controls.is_empty())));
}

#[test]
fn freeform_window_gets_only_ime_and_caption_by_stock_policy() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(0, 0, 900, 1000))).unwrap();
    let tok = TokenId(101);
    wm.add_app_token(tok, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok, true);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok));
    let st = state_of(&wm, 501);
    let f = Rect::new(0, 0, 900, 1000);
    // top-left freeform window overlaps the status bar region but gets no bar insets
    assert_eq!(st.insets_for(&f, itype::SYSTEM_BARS), Insets::NONE);
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::NONE);
    assert!(st.sources.values().all(|s| s.type_ == itype::CAPTION_BAR || s.type_ == itype::IME || false));
    // ...but the display cutout object is still handed over for relative computation
    assert!(!st.display_cutout.is_empty());
    // "edge-to-edge in its window": the shell asks to keep the bars
    wm.set_task_insets_policy(TaskId(11), TaskInsetsPolicy::EdgeToEdgeInWindow).unwrap();
    let st = state_of(&wm, 501);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    // the notch region (459..621) is inside the window's width: cutout reaches the window
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(0, 80, 0, 0));
}

#[test]
fn freeform_window_hosting_the_ime_target_keeps_the_ime_source() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(100, 1000, 900, 2000))).unwrap();
    let tok = TokenId(101);
    wm.add_app_token(tok, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok, true);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok));
    show_ime_window(&mut wm, 800, 800);
    wm.update_requested_visible_types(APP_SESSION, WindowId(501), itype::ALL).unwrap();
    let st = state_of(&wm, 501);
    let f = Rect::new(100, 1000, 900, 2000);
    // IME frame (0,1540,1080,2340) ∩ window = (100,1540,900,2000): IME insets are bottom-only: 460
    assert_eq!(st.insets_for(&f, itype::IME), Insets::of(0, 0, 0, 460));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_BARS), Insets::NONE);
    // a different freeform window of another task does not
    wm.set_task(TaskInfo::freeform(12, 0, Rect::new(100, 1000, 900, 2000))).unwrap();
    let tok2 = TokenId(102);
    wm.add_app_token(tok2, AppTokenInfo::new(12, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok2, true);
    show_window(&mut wm, APP_SESSION, 502, app_attrs(tok2));
    wm.focus_task(TaskId(11)).unwrap();
    let st = state_of(&wm, 502);
    assert_eq!(st.insets_for(&f, itype::IME), Insets::NONE);
}

#[test]
fn caption_bar_source_local_to_a_task_is_kept_for_floating_windows() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(100, 300, 900, 1300))).unwrap();
    let tok = TokenId(101);
    wm.add_app_token(tok, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok, true);
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok));
    wm.set_task_insets_source(TaskId(11), SourceSpec { id: ids::CAPTION_BAR, type_: itype::CAPTION_BAR, frame: Rect::new(100, 300, 900, 364), visible: true, flags: 0 });
    let st = state_of(&wm, 501);
    let f = Rect::new(100, 300, 900, 1300);
    assert_eq!(st.insets_for(&f, itype::CAPTION_BAR), Insets::of(0, 64, 0, 0));
    // caption also reports as gestures/tappable only when the shell adds those sources (it did not)
    assert_eq!(st.insets_for(&f, itype::TAPPABLE_ELEMENT), Insets::NONE);
    // a fullscreen task of another app does not see it
    let (_, tok2) = fullscreen_task(&mut wm, 12, 102);
    show_window(&mut wm, APP_SESSION, 502, app_attrs(tok2));
    assert!(state_of(&wm, 502).sources.values().all(|s| s.type_ != itype::CAPTION_BAR));
}

#[test]
fn transient_bars_show_and_are_aborted_when_the_app_requests_them() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    // the app hides the bars (immersive); the shell is told what the focused app wants
    wm.take_effects();
    let want = itype::ALL & !(itype::STATUS_BARS | itype::NAVIGATION_BARS | itype::IME);
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), want).unwrap();
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::SystemBarsRequest { window: Some(w), requested_visible_types, .. }
        if *w == WindowId(500) && *requested_visible_types == want)));
    // the shell hides the bars (this is what changes the layout)...
    wm.set_system_bar(0, SystemBarKind::Status, Some(Rect::new(0, 0, W, STATUS_H)), false);
    wm.set_system_bar(0, SystemBarKind::Navigation, Some(Rect::new(0, H - NAV_H, W, H)), false);
    // ...then the user swipes: the shell reveals them transiently
    wm.take_effects();
    let shown = wm.show_transient(0, itype::STATUS_BARS | itype::NAVIGATION_BARS);
    assert_eq!(shown, itype::STATUS_BARS | itype::NAVIGATION_BARS);
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::ShowTransient { types, .. } if *types == (itype::STATUS_BARS | itype::NAVIGATION_BARS))));
    let st = state_of(&wm, 500);
    assert!(!st.peek_source(ids::STATUS_BAR).unwrap().visible, "transient bars never change the layout");
    assert_eq!(st.insets_for(&full(), itype::SYSTEM_BARS), Insets::NONE);
    // the app asks for the status bar: transient state is aborted for that type
    wm.take_effects();
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), want | itype::STATUS_BARS).unwrap();
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::AbortTransient { types, .. } if *types == itype::STATUS_BARS)));
    assert_eq!(wm.transient_types(0), itype::NAVIGATION_BARS);
    wm.hide_transient(0);
    assert_eq!(wm.transient_types(0), 0);
}

#[test]
fn transient_cannot_reveal_a_visible_bar() {
    let mut wm = phone();
    assert_eq!(wm.show_transient(0, itype::STATUS_BARS), 0);
    assert!(wm.take_effects().is_empty());
}

#[test]
fn system_bar_request_follows_focus_between_apps() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (t1, tok1) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok1));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::ALL & !itype::STATUS_BARS & !itype::IME).unwrap();
    let (t2, tok2) = fullscreen_task(&mut wm, 11, 101);
    wm.take_effects();
    show_window(&mut wm, APP_SESSION, 501, app_attrs(tok2));
    wm.focus_task(t2).unwrap();
    let e = wm.take_effects();
    let last = e.iter().rev().find_map(|e| match e { Effect::SystemBarsRequest { window, requested_visible_types, .. } => Some((*window, *requested_visible_types)), _ => None }).unwrap();
    assert_eq!(last, (Some(WindowId(501)), itype::DEFAULT_VISIBLE));
    wm.focus_task(t1).unwrap();
    let e = wm.take_effects();
    let last = e.iter().rev().find_map(|e| match e { Effect::SystemBarsRequest { window, requested_visible_types, .. } => Some((*window, *requested_visible_types)), _ => None }).unwrap();
    assert_eq!(last, (Some(WindowId(500)), itype::ALL & !itype::STATUS_BARS & !itype::IME));
}

#[test]
fn window_metrics_insets_report_transient_bars_hidden_and_task_rounded_corner_frame() {
    let mut wm = phone();
    open_sessions(&mut wm);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(100, 300, 900, 1300))).unwrap();
    let tok = TokenId(101);
    wm.add_app_token(tok, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    let st = wm.get_insets_for_window_metrics(0, Some(tok));
    // floating task: rounded corners stay relative to the display
    assert_eq!(st.rounded_corner_frame, Rect::EMPTY);
    let (_, tok2) = fullscreen_task(&mut wm, 12, 102);
    let st = wm.get_insets_for_window_metrics(0, Some(tok2));
    assert_eq!(st.rounded_corner_frame, full());
    assert_eq!(wm.get_stable_insets(0), Rect::EMPTY);
}

#[test]
fn nav_mode_changes_tappable_and_gesture_sources() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    // gestural: tappable element only from the status bar
    assert_eq!(state_of(&wm, 500).insets_for(&full(), itype::TAPPABLE_ELEMENT), Insets::of(0, 88, 0, 0));
    wm.set_nav_mode(NavMode::ThreeButton);
    assert_eq!(state_of(&wm, 500).insets_for(&full(), itype::TAPPABLE_ELEMENT), Insets::of(0, 88, 0, 56));
}

#[test]
fn custom_display_source_such_as_a_side_dock_pads_fullscreen_windows() {
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let id = insets::create_id(5, itype::SYSTEM_OVERLAYS);
    wm.set_insets_source(0, SourceSpec { id, type_: itype::SYSTEM_OVERLAYS, frame: Rect::new(0, 0, 100, H), visible: true, flags: 0 });
    let st = state_of(&wm, 500);
    assert_eq!(st.insets_for(&full(), itype::SYSTEM_OVERLAYS), Insets::of(100, 0, 0, 0));
    wm.remove_insets_source(0, id);
    assert_eq!(state_of(&wm, 500).insets_for(&full(), itype::SYSTEM_OVERLAYS), Insets::NONE);
}

#[test]
fn pure_policy_function_matches_hand_computation_without_a_window_manager() {
    // Build the raw state by hand.
    let mut raw = InsetsState::default();
    raw.display_frame = full();
    raw.display_cutout = DisplayCutout::from_bounds(W, H, vec![(CutoutSide::Top, Rect::new(459, 0, 621, 80))]);
    let mut s = insets::InsetsSource::new(ids::STATUS_BAR, itype::STATUS_BARS).with_frame(Rect::new(0, 0, W, 88));
    s.update_side_hint(&full());
    raw.add_source(s);
    let mut n = insets::InsetsSource::new(ids::NAVIGATION_BAR, itype::NAVIGATION_BARS).with_frame(Rect::new(0, 2284, W, 2340));
    n.update_side_hint(&full());
    raw.add_source(n);
    // fullscreen app: everything
    let st = compute_insets_for_input(&raw, &WindowInsetsInput::fullscreen_app());
    assert_eq!(st, raw);
    // freeform: sources dropped, cutout kept
    let mut input = WindowInsetsInput::fullscreen_app();
    input.windowing_mode = wmode::WINDOWING_MODE_FREEFORM;
    let st = compute_insets_for_input(&raw, &input);
    assert!(st.sources.is_empty());
    assert_eq!(st.display_cutout, raw.display_cutout);
    // IME window: own IME source removed, nav bar forced visible
    let mut raw2 = raw.clone();
    raw2.add_source(insets::InsetsSource::new(insets::ID_IME, itype::IME).with_frame(Rect::new(0, 1540, W, H)).with_visible(true));
    raw2.sources.get_mut(&ids::NAVIGATION_BAR).unwrap().visible = false;
    let mut input = WindowInsetsInput::fullscreen_app();
    input.window_type = wtype::TYPE_INPUT_METHOD;
    input.is_ime_window = true;
    let st = compute_insets_for_input(&raw2, &input);
    assert!(st.peek_source(insets::ID_IME).is_none());
    assert!(st.peek_source(ids::NAVIGATION_BAR).unwrap().visible);
    // consume-IME-insets window sees an invisible IME
    let mut input = WindowInsetsInput::fullscreen_app();
    input.consumes_ime = true;
    let st = compute_insets_for_input(&raw2, &input);
    assert!(!st.peek_source(insets::ID_IME).unwrap().visible);
    // pinned/floating never get IME even if the target requests it
    let mut input = WindowInsetsInput::fullscreen_app();
    input.windowing_mode = wmode::WINDOWING_MODE_PINNED;
    input.shares_task_with_visible_ime_target = true;
    assert!(compute_insets_for_input(&raw2, &input).sources.is_empty());
    // always-on-top multi-window behaves like floating
    let mut input = WindowInsetsInput::fullscreen_app();
    input.windowing_mode = wmode::WINDOWING_MODE_MULTI_WINDOW;
    input.always_on_top = true;
    input.shares_task_with_visible_ime_target = true;
    let st = compute_insets_for_input(&raw2, &input);
    assert_eq!(st.sources.keys().copied().collect::<Vec<_>>(), vec![insets::ID_IME]);
    // transient types are reported hidden
    let mut input = WindowInsetsInput::fullscreen_app();
    input.transient_types = itype::STATUS_BARS;
    let st = compute_insets_for_input(&raw, &input);
    assert!(!st.peek_source(ids::STATUS_BAR).unwrap().visible);
    assert!(st.peek_source(ids::NAVIGATION_BAR).unwrap().visible);
    let _ = gravity::BOTTOM;
}
