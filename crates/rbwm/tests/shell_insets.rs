//! `ShellInsetsSpec` (the shell's safe area) and how rbwm keeps the display equal to it: the phone profile of the OnePlus 6T
//! (`RBC_SAFE_AREA=88,0,56,0`, display scale 2.5), the rotation table of rubisco-os' `RbSafeArea.forRotation` (the same
//! expectations as `rbui/test/safe_area_rotation_test.dart`), scaling to a desktop window, the text format, and the
//! `InsetsState` an app sees through all of it.
mod common;
use common::*;
use rbwm::consts::*;
use rbwm::insets::{ids, CutoutSide};
use rbwm::shell_insets::{for_rotation, ShapeSpec};
use rbwm::*;

fn panel() -> DisplaySpec {
    DisplaySpec::builtin(W, H, 420)
}

fn wm_with(spec: Option<ShellInsetsSpec>) -> WindowManager {
    let mut wm = WindowManager::new(panel());
    wm.set_shell_insets(spec);
    wm.take_effects();
    wm
}

#[test]
fn rotation_table_is_the_shells() {
    // rbui/test/safe_area_rotation_test.dart, same numbers: [top, right, bottom, left]
    let p = [88, 0, 56, 0];
    assert_eq!(for_rotation(p, 0), p);
    assert_eq!(for_rotation(p, 90), [0, 0, 56, 88]);
    assert_eq!(for_rotation(p, 270), [0, 88, 56, 0]);
    // upside down the notch is at the bottom, over the handle's band
    assert_eq!(for_rotation(p, 180), [0, 0, 88, 0]);
    for d in [0, 90, 180, 270] {
        assert!(for_rotation(p, d)[2] >= 56);
    }
    // a corner inset on the panel's sides turns too
    assert_eq!(for_rotation([88, 30, 56, 20], 90), [30, 0, 56, 88]);
    assert_eq!(for_rotation(p, -90), for_rotation(p, 270));
    assert_eq!(for_rotation(p, 450), for_rotation(p, 90));
}

#[test]
fn phone_profile_resolves_to_the_oneplus_6t_numbers() {
    let s = ShellInsetsSpec::phone();
    // shell minimums: 28 / 22 / 20 / 18 logical pixels at scale 2.5
    assert_eq!((s.min_status_bar, s.min_nav_bar, s.gesture_edge, s.corner_radii), (70, 55, 45, [50; 4]));
    let r = s.resolve(W, H, 420, 0);
    assert_eq!(r.status, Some(Rect::new(0, 0, W, 88)));
    assert_eq!(r.nav, Some(Rect::new(0, H - 56, W, H)));
    assert_eq!(r.gesture_left, Some(Rect::new(0, 0, 45, H)));
    assert_eq!(r.gesture_right, Some(Rect::new(W - 45, 0, W, H)));
    assert_eq!(r.cutout.bounds, vec![(CutoutSide::Top, Rect::new(459, 0, 621, 80))]);
    assert_eq!(r.cutout.safe_insets, Insets::of(0, 80, 0, 0));
    assert_eq!(r.corner_radii, [50; 4]);
    assert!(r.shape.unwrap().starts_with("M0,50 A50,50 0 0 1 50,0 L1030,0"));
}

#[test]
fn rotated_frames_follow_the_shells_geometry() {
    let s = ShellInsetsSpec::phone();
    // landscape (rotation 90): the frame is 2340 wide; the status bar is the shell's minimum 70 (no notch above it any more),
    // the handle's band stays at the bottom, the notch is on the left
    let r = s.resolve(W, H, 420, 1);
    assert_eq!(r.status, Some(Rect::new(0, 0, H, 70)));
    assert_eq!(r.nav, Some(Rect::new(0, W - 56, H, W)));
    assert_eq!(r.gesture_left, Some(Rect::new(0, 0, 45, W)));
    // upside down: the notch is at the bottom, the band is the notch's 88
    let r = s.resolve(W, H, 420, 2);
    assert_eq!(r.status, Some(Rect::new(0, 0, W, 70)));
    assert_eq!(r.nav, Some(Rect::new(0, H - 88, W, H)));
}

#[test]
fn lengths_scale_with_the_display_density() {
    // a 420x760 dp desktop window at 160 dpi: the profile's 88 px at 420 dpi are 33.5 dp
    let s = ShellInsetsSpec::phone();
    let r = s.resolve(420, 760, 160, 0);
    assert_eq!(r.status, Some(Rect::new(0, 0, 420, 34)));
    assert_eq!(r.nav, Some(Rect::new(0, 760 - 21, 420, 760)));
    assert_eq!(r.cutout.bounds, vec![(CutoutSide::Top, Rect::new(210 - 31, 0, 210 + 31, 30))]);
    assert_eq!(r.corner_radii, [19; 4]);
    // the same numbers at 320 dpi (output scale 2)
    let r = s.resolve(840, 1520, 320, 0);
    assert_eq!(r.status, Some(Rect::new(0, 0, 840, 67)));
}

#[test]
fn desktop_profile_has_nothing() {
    let s = ShellInsetsSpec::default();
    assert!(!s.has_bars());
    let r = s.resolve(1280, 800, 160, 0);
    assert_eq!((r.status, r.nav, r.gesture_left, r.gesture_right, r.shape), (None, None, None, None, None));
    assert!(r.cutout.is_empty());
    assert_eq!(r.corner_radii, [0; 4]);
}

#[test]
fn environment_of_the_shells_session() {
    let s = ShellInsetsSpec::from_env_values(Some("88,0,56,0"), Some("2.5"), 420).unwrap();
    assert_eq!(s.resolve(W, H, 420, 0), ShellInsetsSpec::phone().resolve(W, H, 420, 0));
    // side insets are bands the hardware covers; the minimums follow the scale
    let s = ShellInsetsSpec::from_env_values(Some("40, 10, 30, 20"), Some("3"), 480).unwrap();
    assert_eq!((s.min_status_bar, s.min_nav_bar, s.gesture_edge), (84, 66, 54));
    assert!(ShellInsetsSpec::from_env_values(None, Some("2.5"), 420).is_none());
    assert!(ShellInsetsSpec::from_env_values(Some("  "), None, 420).is_none());
}

#[test]
fn text_format_round_trips_and_rejects_nonsense() {
    for s in [ShellInsetsSpec::phone(), ShellInsetsSpec::default(), {
        let mut s = ShellInsetsSpec::phone();
        s.shape = ShapeSpec::Path("M0,0 L10,0 L10,10 Z".into());
        s.nav_mode = NavMode::ThreeButton;
        s.cutouts.push(rbwm::shell_insets::CutoutSpec { side: CutoutSide::Left, center_permille: 250, length: 90, depth: 40 });
        s
    }] {
        let back = ShellInsetsSpec::parse(&s.to_text()).unwrap();
        let mut want = s.clone();
        want.name = back.name.clone();
        assert_eq!(back, want, "{}", s.to_text());
    }
    let s = ShellInsetsSpec::parse("# a punch hole in the top left corner\nref_density=420\nsafe_area=96,0,48,0\ncutout=top,100,60,60\ncorner_radii=40\n").unwrap();
    assert_eq!(s.corner_radii, [40; 4]);
    assert_eq!(s.cutouts.len(), 1);
    for bad in ["safe_area=1,2,3", "cutout=middle,1,2,3", "bogus=1", "shape=triangle", "no equals sign", "min_status_bar=x"] {
        assert!(ShellInsetsSpec::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn display_follows_the_spec_through_rotation_and_resize() {
    let mut wm = wm_with(Some(ShellInsetsSpec::phone()));
    let i = wm.display_info(0).unwrap();
    assert_eq!(i.display_cutout.as_ref().unwrap().safe_insets, Insets::of(0, 80, 0, 0));
    assert_eq!(i.rounded_corners.corners[0].radius, 50);
    assert!(i.display_shape.spec.starts_with("M0,50 A50,50"));
    assert_eq!((i.display_shape.width, i.display_shape.height, i.display_shape.rotation), (W, H, 0));
    // rotate: bars, cutout, corners and shape all follow without the shell resending anything
    assert!(wm.set_display_rotation(0, ROTATION_90).unwrap());
    let i = wm.display_info(0).unwrap();
    assert_eq!((i.logical_width, i.logical_height), (H, W));
    assert_eq!(i.display_cutout.as_ref().unwrap().bounds, vec![(CutoutSide::Left, Rect::new(0, 459, 80, 621))]);
    assert_eq!(i.display_shape.rotation, 1);
    let st = wm.get_insets_for_window_metrics(0, None);
    let f = Rect::new(0, 0, H, W);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 70, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(80, 0, 0, 0));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_GESTURES), Insets::of(45, 0, 45, 56));
    assert_eq!(st.display_shape.as_ref().unwrap().rotation, 1);
    // a new size (a desktop window resized, another output scale) is resolved again
    assert!(wm.set_display_rotation(0, ROTATION_0).unwrap());
    wm.set_display_size(0, 420, 760, 160).unwrap();
    let st = wm.get_insets_for_window_metrics(0, None);
    let f = Rect::new(0, 0, 420, 760);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 34, 0, 0));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_GESTURES), Insets::of(17, 0, 17, 21));
    assert_eq!(st.insets_for(&f, itype::TAPPABLE_ELEMENT), Insets::of(0, 34, 0, 0));
    // dropping the spec leaves the display as it is, a desktop spec removes everything
    wm.set_shell_insets(Some(ShellInsetsSpec::default()));
    let st = wm.get_insets_for_window_metrics(0, None);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::NAVIGATION_BARS | itype::SYSTEM_GESTURES | itype::DISPLAY_CUTOUT), Insets::NONE);
    assert!(wm.display_info(0).unwrap().display_cutout.is_none());
    assert!(st.peek_source(ids::GESTURE_LEFT).is_none());
}

#[test]
fn an_app_sees_the_shells_bars_and_the_rotated_notch() {
    let mut wm = wm_with(Some(ShellInsetsSpec::phone()));
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let f = Rect::new(0, 0, W, H);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(0, 80, 0, 0));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_GESTURES), Insets::of(45, 0, 45, 56));
    assert_eq!(st.insets_for(&f, itype::MANDATORY_SYSTEM_GESTURES), Insets::of(0, 0, 0, 56));
    wm.take_effects();
    wm.set_display_rotation(0, ROTATION_90).unwrap();
    let e = wm.take_effects();
    // the app is told through a ResizedCallback whose insets are the rotated ones
    let land = Rect::new(0, 0, H, W);
    let ins = e.iter().find_map(|e| match e {
        Effect::ResizedCallback { window, insets, .. } if *window == WindowId(500) => Some(insets.clone()),
        _ => None,
    });
    let ins = ins.expect("the rotation reaches the app");
    assert_eq!(ins.insets_for(&land, itype::STATUS_BARS), Insets::of(0, 70, 0, 0));
    assert_eq!(ins.insets_for(&land, itype::DISPLAY_CUTOUT), Insets::of(80, 0, 0, 0));
    // the window avoids the notch's side in DEFAULT mode (bars give it no left inset), as in the hand-computed rotation test
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(80, 0, H, W));
}

#[test]
fn bars_follow_the_focused_apps_request_when_the_shell_does() {
    let mut wm = wm_with(Some(ShellInsetsSpec::phone()));
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    let f = Rect::new(0, 0, W, H);
    // the app asks for both bars hidden (WindowInsetsController.hide(systemBars)): the shell goes immersive
    wm.take_effects();
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE & !(itype::STATUS_BARS | itype::NAVIGATION_BARS)).unwrap();
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::SystemBarsRequest { requested_visible_types, .. } if requested_visible_types & (itype::STATUS_BARS | itype::NAVIGATION_BARS) == 0)));
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::NONE);
    // frames are kept: the app still knows where the bars would be
    assert_eq!(st.calculate_insets(&f, Some(&f), itype::STATUS_BARS, true), Insets::of(0, 88, 0, 0));
    // a swipe from the edge shows them transiently without changing the layout
    assert_eq!(wm.show_transient(0, itype::STATUS_BARS | itype::NAVIGATION_BARS), itype::STATUS_BARS | itype::NAVIGATION_BARS);
    // asking for them again brings them back
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE).unwrap();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::of(0, 88, 0, 56));
    // hiding only the status bar is not something the shell can do (it is immersive or it is not): both stay
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE & !itype::STATUS_BARS).unwrap();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    // without the shell following (desktop profile, a hand-driven shell) the request changes nothing
    let mut wm = phone();
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE & !(itype::STATUS_BARS | itype::NAVIGATION_BARS)).unwrap();
    assert_eq!(wm.window_insets_state(WindowId(500)).unwrap().insets_for(&f, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
}

#[test]
fn keyboard_height_becomes_the_ime_inset_above_the_handle() {
    let mut wm = wm_with(Some(ShellInsetsSpec::phone()));
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE | itype::IME).unwrap();
    wm.set_ime_insets(0, 700, true);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let f = Rect::new(0, 0, W, H);
    assert_eq!(st.insets_for(&f, itype::IME), Insets::of(0, 0, 0, 700));
    // the keyboard covers the navigation bar: the window's bottom inset is the larger of the two (Android's own rule)
    assert_eq!(st.insets_for(&f, itype::IME | itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 700));
    wm.set_ime_insets(0, 0, false);
    assert_eq!(wm.window_insets_state(WindowId(500)).unwrap().insets_for(&f, itype::IME), Insets::NONE);
}

#[test]
fn a_window_that_is_not_the_whole_screen_gets_insets_only_where_it_touches_the_bars() {
    // split screen / freeform / PiP-sized frames against the phone profile: the insets are the part of each source inside the frame
    let wm = wm_with(Some(ShellInsetsSpec::phone()));
    let st = wm.get_insets_for_window_metrics(0, None);
    let lower = Rect::new(0, 1170, W, H);
    assert_eq!(st.insets_for(&lower, itype::STATUS_BARS), Insets::NONE);
    assert_eq!(st.insets_for(&lower, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 56));
    assert_eq!(st.insets_for(&lower, itype::DISPLAY_CUTOUT), Insets::NONE);
    let upper = Rect::new(0, 0, W, 1170);
    assert_eq!(st.insets_for(&upper, itype::STATUS_BARS), Insets::of(0, 88, 0, 0));
    assert_eq!(st.insets_for(&upper, itype::NAVIGATION_BARS), Insets::NONE);
    // a window in the middle of the screen touches neither bar, but still the back-gesture edge if it reaches it
    let middle = Rect::new(0, 600, 540, 1400);
    assert_eq!(st.insets_for(&middle, itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::NONE);
    assert_eq!(st.insets_for(&middle, itype::SYSTEM_GESTURES), Insets::of(45, 0, 0, 0));
}

/// A desktop window in the display's room: the phone profile is the WINDOW's, not the room's.
fn room_with_window(w: i32, h: i32) -> WindowManager {
    let mut wm = WindowManager::new(DisplaySpec::builtin(4096, 4096, 160));
    wm.set_shell_insets(Some(ShellInsetsSpec::phone()));
    wm.set_shell_insets_room(true);
    open_sessions(&mut wm);
    let task = TaskInfo::fullscreen(10, 0, Rect::new(0, 0, w, h));
    wm.set_task(task).unwrap();
    let t = TokenId(100);
    wm.add_app_token(t, AppTokenInfo::new(10, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(t, true);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(t));
    wm.take_effects();
    wm
}

#[test]
fn a_desktop_window_in_a_room_is_a_phone_screen_of_its_own() {
    let mut wm = room_with_window(420, 760);
    // the room itself has no cutout, corners or bars
    let i = wm.display_info(0).unwrap();
    assert!(i.display_cutout.is_none());
    assert_eq!(i.rounded_corners.corners[0].radius, 0);
    let f = Rect::new(0, 0, 420, 760);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 34, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 21));
    assert_eq!(st.insets_for(&f, itype::SYSTEM_GESTURES), Insets::of(17, 0, 17, 21));
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(0, 30, 0, 0));
    assert_eq!(st.display_frame, f);
    assert_eq!(st.rounded_corners.corners[0].radius, 19);
    assert_eq!(st.rounded_corners.corners[2].cx, 420 - 19);
    // a second window elsewhere gets its own too (a task not at the origin)
    wm.set_task_bounds(TaskId(10), Rect::new(300, 200, 720, 960)).unwrap();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let f = Rect::new(300, 200, 720, 960);
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS), Insets::of(0, 34, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 21));
    assert_eq!(st.rounded_corners.corners[0].cx, 300 + 19);
    // the phone is turned: the safe area turns inside the window (the window is wide now), the display does not
    wm.set_task_bounds(TaskId(10), Rect::new(0, 0, 760, 420)).unwrap();
    wm.set_shell_rotation(1);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    let f = Rect::new(0, 0, 760, 420);
    assert_eq!(st.insets_for(&f, itype::DISPLAY_CUTOUT), Insets::of(30, 0, 0, 0));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS), Insets::of(0, 0, 0, 21));
    assert_eq!(wm.display_info(0).unwrap().rotation, 0);
    // asking for the bars away takes this window's bars, nobody else's
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE & !(itype::STATUS_BARS | itype::NAVIGATION_BARS)).unwrap();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::NONE);
}

#[test]
fn current_window_metrics_of_a_desktop_window_carry_its_safe_area() {
    let wm = room_with_window(420, 760);
    let st = wm.get_insets_for_window_metrics(0, Some(TokenId(100)));
    assert_eq!(st.insets_for(&Rect::new(0, 0, 420, 760), itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::of(0, 34, 0, 21));
    // without a window or token it is the room's (nothing)
    let st = wm.get_insets_for_window_metrics(0, None);
    assert_eq!(st.insets_for(&Rect::new(0, 0, 4096, 4096), itype::STATUS_BARS | itype::NAVIGATION_BARS), Insets::NONE);
}

#[test]
fn the_phone_panel_profile_is_exact_pixels_at_the_shells_400_dpi() {
    // `--display 432x936@160` x the shell's 2.5 scale = 1080x2340 at 400 dpi: what the shell draws (88 / 56 / 45) is what apps are told, unscaled
    let s = ShellInsetsSpec::phone_panel();
    let r = s.resolve(W, H, 400, 0);
    assert_eq!(r.status, Some(Rect::new(0, 0, W, 88)));
    assert_eq!(r.nav, Some(Rect::new(0, H - 56, W, H)));
    assert_eq!(r.gesture_left, Some(Rect::new(0, 0, 45, H)));
    assert_eq!(r.cutout.safe_insets, Insets::of(0, 80, 0, 0));
    assert_eq!(r.corner_radii, [50; 4]);
}

#[test]
fn the_keyboard_inset_counts_from_the_screens_bottom_and_never_adds_to_the_handle() {
    // The shell's `Keyboard.Inset(app, px)` = (keyboard height + the handle's band) x dpr: how far up from the display's bottom edge the keyboard's top is
    // (rbmobile `keyboardTop = height - band - keyboard`). The window keeps its whole size (drawn over, never resized): its content ends exactly at the
    // keyboard's top, because insets of different types combine by MAX per side, not by sum.
    let mut wm = wm_with(Some(ShellInsetsSpec::phone()));
    open_sessions(&mut wm);
    let (_, tok) = fullscreen_task(&mut wm, 10, 100);
    show_window(&mut wm, APP_SESSION, 500, app_attrs(tok));
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE | itype::IME).unwrap();
    let (keyboard, band) = (840, 56);
    wm.set_ime_insets(0, keyboard + band, true);
    let f = Rect::new(0, 0, W, H);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.peek_source(insets::ID_IME).unwrap().frame, Rect::new(0, H - 896, W, H), "the keyboard's top");
    assert_eq!(st.insets_for(&f, itype::IME), Insets::of(0, 0, 0, 896));
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS | itype::IME), Insets::of(0, 0, 0, 896), "max of the handle (56) and the keyboard (896), not 952");
    assert_eq!(st.insets_for(&f, itype::SYSTEM_BARS | itype::IME), Insets::of(0, 88, 0, 896));
    // the window is not resized by the keyboard
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, f);
    // a keyboard that is down leaves the handle alone
    wm.set_ime_insets(0, 0, false);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::NAVIGATION_BARS | itype::IME), Insets::of(0, 0, 0, 56));
}

#[test]
fn the_keyboard_inset_of_a_desktop_window_in_a_room_is_above_that_windows_bottom() {
    // the display is a room (4096 px here, 10240 on the phone): the shell keyboard's height is measured from the bottom of the SCREEN the window
    // fills, so the IME inset must sit at the window's bottom, not at the room's (where no window ever sees it)
    let mut wm = room_with_window(420, 760);
    wm.update_requested_visible_types(APP_SESSION, WindowId(500), itype::DEFAULT_VISIBLE | itype::IME).unwrap();
    wm.set_ime_insets(0, 300, true);
    let f = Rect::new(0, 0, 420, 760);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&f, itype::IME), Insets::of(0, 0, 0, 300), "the app sees the keyboard");
    // a window elsewhere in the room: the same, relative to its own bounds
    wm.set_task_bounds(TaskId(10), Rect::new(300, 200, 720, 960)).unwrap();
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&Rect::new(300, 200, 720, 960), itype::IME), Insets::of(0, 0, 0, 300));
    wm.set_ime_insets(0, 0, false);
    let st = wm.window_insets_state(WindowId(500)).unwrap();
    assert_eq!(st.insets_for(&Rect::new(300, 200, 720, 960), itype::IME), Insets::NONE);
}
