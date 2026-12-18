mod common;
use common::*;
use rbwm::consts::devent::*;
use rbwm::consts::*;
use rbwm::display::vflag;
use rbwm::*;

fn events(wm: &mut WindowManager) -> Vec<(u64, i32, i32)> {
    wm.take_effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::DisplayEvent(d) => Some((d.callback.0, d.display_id, d.event)),
            _ => None,
        })
        .collect()
}

fn vd_config(flags: i32, owner: i32) -> VirtualDisplayConfig {
    VirtualDisplayConfig { name: "vd".into(), width: 800, height: 600, density_dpi: 240, flags, owner_uid: owner, owner_package: "owner".into() }
}

#[test]
fn default_display_info_snapshot() {
    let wm = phone();
    let i = wm.display_info(0).unwrap();
    assert_eq!((i.display_id, i.type_, i.layer_stack), (0, disp::TYPE_INTERNAL, 0));
    assert_eq!((i.logical_width, i.logical_height, i.app_width, i.app_height), (W, H, W, H));
    assert_eq!((i.smallest_nominal_app_width, i.largest_nominal_app_width), (W, H));
    assert_eq!(i.logical_density_dpi, 420);
    assert_eq!(i.rotation, 0);
    assert_eq!(i.render_frame_rate, 60.0);
    assert_eq!(i.state, disp::STATE_ON);
    assert_eq!(i.supported_modes.len(), 1);
    assert_eq!(i.supported_modes[0].width, W);
    assert_eq!(i.default_mode_id, 1);
    assert_eq!(i.user_preferred_mode_id, disp::INVALID_MODE_ID);
    assert_eq!(i.display_cutout.as_ref().unwrap().safe_insets, Insets::of(0, 80, 0, 0));
    assert_eq!(i.rounded_corners.corners[2].radius, 60);
    assert_eq!(i.rounded_corners.corners[2].cx, W - 60);
    assert_eq!(i.rounded_corners.corners[2].cy, H - 60);
    assert!(i.display_cutout.is_some());
    assert_eq!(i.name, "Built-in Screen");
    assert!(i.can_host_tasks);
    assert_eq!(wm.get_stable_display_size(), Point { x: W, y: H });
    assert_eq!(wm.get_wifi_display_status().feature_state, 0);
    assert_eq!(wm.get_display_ids(10100, false), vec![0]);
    assert!(wm.get_display_info(10100, 5).is_none());
    assert_eq!(wm.get_base_display_size(0), Some(Point { x: W, y: H }));
    assert_eq!(wm.get_base_display_density(0), Some(420));
    assert_eq!(wm.get_display_id_by_unique_id("local:4630946213340553089"), 0);
    assert_eq!(wm.get_display_id_by_unique_id("nope"), disp::INVALID_DISPLAY);
    assert!(wm.has_navigation_bar(0));
    assert_eq!(wm.get_display_ime_policy(0), 0);
}

#[test]
fn rotation_swaps_logical_size_and_sends_basic_changed() {
    let mut wm = phone();
    wm.register_display_callback(CallbackId(1), 100, APP_UID);
    for (rot, (w, h)) in [(1, (H, W)), (2, (W, H)), (3, (H, W)), (0, (W, H))] {
        assert!(wm.set_display_rotation(0, rot).unwrap());
        let i = wm.display_info(0).unwrap();
        assert_eq!((i.logical_width, i.logical_height, i.rotation), (w, h, rot));
        assert_eq!(events(&mut wm), vec![(1, 0, EVENT_DISPLAY_BASIC_CHANGED)]);
        // smallest/largest nominal sizes do not depend on the rotation
        assert_eq!((i.smallest_nominal_app_width, i.largest_nominal_app_width), (W, H));
    }
    // same rotation again: nothing
    assert!(!wm.set_display_rotation(0, 0).unwrap());
    assert!(events(&mut wm).is_empty());
    // rotation numbers wrap like Surface.ROTATION_*
    wm.set_display_rotation(0, 5).unwrap();
    assert_eq!(wm.display_info(0).unwrap().rotation, 1);
}

#[test]
fn cutout_rotates_to_every_side() {
    let mut wm = phone();
    let mut side = |rot: i32| {
        wm.set_display_rotation(0, rot).unwrap();
        let c = wm.display_info(0).unwrap().display_cutout.unwrap();
        (c.bounds[0].0, c.safe_insets)
    };
    use rbwm::insets::CutoutSide::*;
    assert_eq!(side(0), (Top, Insets::of(0, 80, 0, 0)));
    assert_eq!(side(1), (Left, Insets::of(80, 0, 0, 0)));
    assert_eq!(side(2), (Bottom, Insets::of(0, 0, 0, 80)));
    assert_eq!(side(3), (Right, Insets::of(0, 0, 80, 0)));
    // exact rotated rects (RotationUtils.rotateBounds): 180 -> (W-621, H-80, W-459, H)
    wm.set_display_rotation(0, 2).unwrap();
    let c = wm.display_info(0).unwrap().display_cutout.unwrap();
    assert_eq!(c.bounds[0].1, Rect::new(W - 621, H - 80, W - 459, H));
    // 270 -> notch on the right edge
    wm.set_display_rotation(0, 3).unwrap();
    let c = wm.display_info(0).unwrap().display_cutout.unwrap();
    assert_eq!(c.bounds[0].1, Rect::new(H - 80, 459, H, 621));
}

#[test]
fn display_callbacks_respect_event_masks() {
    let mut wm = phone();
    // legacy registration: added, basic changed, refresh rate, removed
    wm.register_display_callback(CallbackId(1), 100, APP_UID);
    // only state events
    wm.register_display_callback_with_event_mask(CallbackId(2), 200, APP_UID, FLAG_DISPLAY_STATE, false).unwrap();
    // everything but connection
    wm.register_display_callback_with_event_mask(CallbackId(3), 300, APP_UID, FLAG_DISPLAY_ADDED | FLAG_DISPLAY_BRIGHTNESS_CHANGED | FLAG_DISPLAY_COMMITTED_STATE_CHANGED, false).unwrap();
    wm.set_display_refresh_rate(0, 90.0).unwrap();
    assert_eq!(events(&mut wm), vec![(1, 0, EVENT_DISPLAY_REFRESH_RATE_CHANGED)]);
    wm.set_display_state(0, disp::STATE_OFF).unwrap();
    let ev = events(&mut wm);
    assert!(ev.contains(&(2, 0, EVENT_DISPLAY_STATE_CHANGED)));
    assert!(ev.contains(&(3, 0, EVENT_DISPLAY_COMMITTED_STATE_CHANGED)));
    assert!(!ev.iter().any(|e| e.0 == 1));
    wm.set_brightness(0, 0.25).unwrap();
    assert_eq!(events(&mut wm), vec![(3, 0, EVENT_DISPLAY_BRIGHTNESS_CHANGED)]);
    assert_eq!(wm.get_brightness(0), 0.25);
    // same brightness: nothing
    wm.set_brightness(0, 0.25).unwrap();
    assert!(events(&mut wm).is_empty());
    wm.set_brightness(0, 7.0).unwrap();
    assert_eq!(wm.get_brightness(0), 1.0);
    let b = wm.get_brightness_info(0).unwrap();
    assert_eq!((b.brightness_minimum, b.brightness_maximum), (0.0, 1.0));
    assert!(wm.set_brightness(9, 0.5).is_err());
    // virtual display: added event only to masks with ADDED (1 and 3)
    wm.take_effects();
    let id = wm.create_virtual_display(&vd_config(vflag::PUBLIC, 10999)).unwrap();
    let mut ev = events(&mut wm);
    ev.sort();
    assert_eq!(ev, vec![(1, id, EVENT_DISPLAY_ADDED), (3, id, EVENT_DISPLAY_ADDED)]);
    // unregistered callbacks stop receiving
    wm.unregister_display_callback(CallbackId(1));
    wm.set_display_size(id, 1000, 700, 240).unwrap();
    assert!(events(&mut wm).is_empty());
}

#[test]
fn registering_again_from_the_same_pid_only_updates_the_mask() {
    let mut wm = phone();
    wm.register_display_callback(CallbackId(1), 100, APP_UID);
    wm.register_display_callback_with_event_mask(CallbackId(2), 100, APP_UID, FLAG_DISPLAY_STATE, false).unwrap();
    assert_eq!(wm.display_manager().callback_count(), 1);
    wm.set_display_rotation(0, 1).unwrap();
    assert!(events(&mut wm).is_empty(), "mask was replaced by STATE only");
}

#[test]
fn connection_events_need_manage_displays() {
    let mut wm = phone();
    let e = wm.register_display_callback_with_event_mask(CallbackId(1), 1, APP_UID, FLAG_DISPLAY_CONNECTION_CHANGED, false).unwrap_err();
    assert!(matches!(e, WmError::Security(_)));
    assert!(wm.register_display_callback_with_event_mask(CallbackId(1), 1, APP_UID, FLAG_DISPLAY_CONNECTION_CHANGED, true).is_ok());
}

#[test]
fn virtual_display_lifecycle_and_visibility() {
    let mut wm = phone();
    wm.register_display_callback(CallbackId(1), 100, APP_UID);
    wm.register_display_callback(CallbackId(2), 200, 10999);
    let id = wm.create_virtual_display(&vd_config(0, 10999)).unwrap();
    assert_eq!(id, 1);
    // a private display is only visible to its owner (and system)
    let ev = events(&mut wm);
    assert_eq!(ev, vec![(2, id, EVENT_DISPLAY_ADDED)]);
    assert_eq!(wm.get_display_ids(APP_UID, false), vec![0]);
    assert_eq!(wm.get_display_ids(10999, false), vec![0, 1]);
    assert_eq!(wm.get_display_ids(1000, false), vec![0, 1]);
    assert!(wm.get_display_info(APP_UID, id).is_none());
    assert!(wm.get_display_info(10999, id).is_some());
    assert!(wm.is_uid_present_on_display(10999, id));
    assert!(!wm.is_uid_present_on_display(APP_UID, id));
    let i = wm.display_info(id).unwrap();
    assert_eq!((i.type_, i.logical_width, i.logical_height, i.logical_density_dpi), (disp::TYPE_VIRTUAL, 800, 600, 240));
    assert_eq!(i.owner_uid, 10999);
    assert_eq!(i.owner_package_name.as_deref(), Some("owner"));
    assert!(i.flags & disp::FLAG_PRIVATE != 0);
    assert_eq!(i.layer_stack, id);
    // resize
    wm.display_manager();
    wm.set_display_size(id, 1000, 500, 320).unwrap();
    assert_eq!(wm.display_info(id).unwrap().logical_width, 1000);
    events(&mut wm);
    // remove: REMOVED goes to everyone who asked (even if they could not see it)
    wm.release_virtual_display(id).unwrap();
    let mut ev = events(&mut wm);
    ev.sort();
    assert_eq!(ev, vec![(1, id, EVENT_DISPLAY_REMOVED), (2, id, EVENT_DISPLAY_REMOVED)]);
    assert!(wm.display_info(id).is_none());
    assert!(wm.release_virtual_display(0).is_err());
    // bad config
    let mut bad = vd_config(0, 1);
    bad.width = 0;
    assert!(matches!(wm.create_virtual_display(&bad), Err(WmError::IllegalArgument(_))));
    // ids are not reused immediately
    let id2 = wm.create_virtual_display(&vd_config(vflag::PUBLIC | vflag::PRESENTATION, 1)).unwrap();
    assert_eq!(id2, 2);
    assert!(wm.display_info(id2).unwrap().flags & disp::FLAG_PRESENTATION != 0);
}

#[test]
fn rotation_watchers_are_notified() {
    let mut wm = phone();
    assert_eq!(wm.watch_rotation(7, 0), 0);
    wm.set_display_rotation(0, 3).unwrap();
    let e = wm.take_effects();
    assert!(e.iter().any(|e| matches!(e, Effect::RotationChanged { watcher: 7, display: 0, rotation: 3 })));
    wm.remove_rotation_watcher(7);
    wm.set_display_rotation(0, 0).unwrap();
    assert!(!wm.take_effects().iter().any(|e| matches!(e, Effect::RotationChanged { .. })));
    assert_eq!(wm.get_display_rotation(0), 0);
}

#[test]
fn fullscreen_tasks_follow_display_size_changes_but_freeform_do_not() {
    let mut wm = phone_no_bars();
    open_sessions(&mut wm);
    let (t1, _) = fullscreen_task(&mut wm, 10, 100);
    wm.set_task(TaskInfo::freeform(11, 0, Rect::new(10, 10, 500, 500))).unwrap();
    wm.set_display_size(0, 1200, 2000, 420).unwrap();
    let _ = t1;
    let tasks = wm.display_info(0).unwrap();
    assert_eq!((tasks.logical_width, tasks.logical_height), (1200, 2000));
    let tok = TokenId(100);
    let mut a = app_attrs(tok);
    a.layout_in_display_cutout_mode = cutout_mode::ALWAYS;
    show_window(&mut wm, APP_SESSION, 500, a);
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(0, 0, 1200, 2000));
    // frame of a window in the freeform task is untouched
    let tok2 = TokenId(101);
    wm.add_app_token(tok2, AppTokenInfo::new(11, "com.example.app", APP_UID)).unwrap();
    wm.set_app_visibility(tok2, true);
    let mut a2 = app_attrs(tok2);
    a2.layout_in_display_cutout_mode = cutout_mode::ALWAYS;
    show_window(&mut wm, APP_SESSION, 501, a2);
    assert_eq!(wm.window_info(WindowId(501)).unwrap().frame, Rect::new(10, 10, 500, 500));
}

/// Desktop windows: two tasks of the SAME size, window A grows (the display gets room for it): window B must keep its own bounds, and its windows
/// their frames. (`set_display_size` makes a fullscreen task whose bounds equal the old display follow it: the bug where every other Android window
/// took the size of the one being resized / focused.)
#[test]
fn growing_the_display_for_one_desktop_window_never_resizes_another() {
    let mut wm = phone_no_bars();
    open_sessions(&mut wm);
    let (w, h) = {
        let i = wm.display_info(0).unwrap();
        (i.logical_width, i.logical_height)
    };
    // two tasks that both happen to be exactly as large as the display
    let (_a, _) = fullscreen_task(&mut wm, 10, 100);
    let (_b, _) = fullscreen_task(&mut wm, 11, 101);
    // A is resized to a bigger window; the display only grows to hold it
    wm.set_task_bounds(rbwm::TaskId(10), Rect::new(0, 0, w + 200, h + 100)).unwrap();
    wm.set_display_size_keep_tasks(0, w + 200, h + 100, 420).unwrap();
    for (tok, win, task) in [(TokenId(100), 500, 10), (TokenId(101), 501, 11)] {
        let mut a = app_attrs(tok);
        a.layout_in_display_cutout_mode = cutout_mode::ALWAYS;
        show_window(&mut wm, APP_SESSION, win, a);
        let want = if task == 10 { Rect::new(0, 0, w + 200, h + 100) } else { Rect::new(0, 0, w, h) };
        assert_eq!(wm.window_info(WindowId(win)).unwrap().frame, want, "task {task}");
    }
    // focusing B, then B being sized, then the display growing again: A and B each keep their own
    wm.focus_task(rbwm::TaskId(11)).unwrap();
    wm.set_task_bounds(rbwm::TaskId(11), Rect::new(0, 0, w + 50, h + 20)).unwrap();
    wm.set_display_size_keep_tasks(0, w + 200, h + 100, 420).unwrap();
    assert_eq!(wm.window_info(WindowId(500)).unwrap().frame, Rect::new(0, 0, w + 200, h + 100));
    assert_eq!(wm.window_info(WindowId(501)).unwrap().frame, Rect::new(0, 0, w + 50, h + 20));
}

#[test]
fn display_config_events_for_apps() {
    let mut wm = phone();
    wm.take_effects();
    wm.set_night_mode(true);
    let e = wm.take_effects();
    let c = e.iter().find_map(|e| match e { Effect::DisplayConfigChanged { config, .. } => Some(config.clone()), _ => None }).unwrap();
    assert_eq!(c.ui_mode & cfg::UI_MODE_NIGHT_MASK, cfg::UI_MODE_NIGHT_YES);
    wm.set_font_scale(1.3);
    wm.set_locales(vec!["fr-FR".into(), "en-US".into()]);
    let e = wm.take_effects();
    assert_eq!(count(&e, |e| matches!(e, Effect::DisplayConfigChanged { .. })), 2);
    let cfg = wm.display_configuration(0);
    assert_eq!((cfg.font_scale, cfg.locales.clone()), (1.3, vec!["fr-FR".to_string(), "en-US".to_string()]));
    // setting the same thing again changes nothing
    wm.set_font_scale(1.3);
    assert!(wm.take_effects().is_empty());
}
