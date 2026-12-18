//! In-process tests: a fake app built from the generated proxies and rbabi-window's wire
//! readers calls the real `Remotable`s through `SpIBinder::Local`, performing the startup
//! sequence of docs/abi/android16/window.md. Callbacks come back to fake `IWindow`s.

mod common;
use common::*;

use rbabi_window::display::OverlayProperties;
use rbabi_window::geometry::Region;
use rbabi_window::insets::{insets_type, InsetsState};
use rbabi_window::relayout::WindowContextInfo;
use rbabi_window::session::{add_result, relayout_res, view_visibility};
use rbabi_window::sf::{JavaTransaction, TransactionState};
use rbabi_window::surface::InputChannel;
use rbabi_window::input_message::{msg_type, InputSocket};
use rbbinder::parcelable::{read_typed_object, Parcelable};
use rbbinder::status::*;
use rbbinder::{with_calling_identity, Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::view::i_window_id::{IWindowId, WindowIdProxy};
use rbifaces::r#gen::android::view::i_window_manager::IWindowManager;
use rbifaces::r#gen::android::view::i_window_session::IWindowSession;
use rbifaces::r#gen::android::hardware::display::i_display_manager::IDisplayManager;
use rbsvc_window::fakes::*;
use rbsvc_window::*;
use rbwm::consts::{devent, itype, wmode};
use rbwm::{Effect, Rect, TaskInfo};

fn app<R>(f: impl FnOnce() -> R) -> R {
    with_calling_identity(APP_PID, APP_UID, f)
}
fn sys<R>(f: impl FnOnce() -> R) -> R {
    with_calling_identity(SYS_PID, SYS_UID, f)
}

// ---- process start: display and window manager -----------------------------------------------

#[test]
fn process_start_sequence_display_and_window_manager() {
    let rig = Rig::new().with_bars();
    let dm = rig.dm_proxy();
    let wm = rig.wm_proxy();
    let (cb, _rec) = display_callback();
    app(|| {
        // DisplayManagerGlobal constructor (DisplayManagerGlobal.java:176)
        assert_eq!(dm.get_preferred_wide_gamut_color_space_id().unwrap(), WIDE_GAMUT_COLOR_SPACE_ID);
        // WindowManagerGlobal.getWindowManagerService
        assert_eq!(wm.get_current_animator_scale().unwrap(), 1.0);
        // first Display use
        let info = dm.get_display_info(0).unwrap();
        assert_eq!((info.logical_width, info.logical_height, info.logical_density_dpi, info.rotation, info.state), (W, H, 420, 0, 2));
        dm.register_callback_with_event_mask(&cb, devent::LEGACY_REGISTER_MASK).unwrap();
        assert_eq!(dm.get_display_ids(false).unwrap(), vec![0]);
        assert_eq!(dm.is_uid_present_on_display(APP_UID as i32, 0).unwrap(), rig.svc.read_wm(|wm| wm.is_uid_present_on_display(APP_UID as i32, 0)));
        assert!(!dm.is_uid_present_on_display(APP_UID as i32, 9).unwrap());
        let p = dm.get_stable_display_size().unwrap();
        assert_eq!((p.x, p.y), (W, H));
        // metrics
        let tok = dummy_binder("ctx");
        let mut st = InsetsState::default();
        wm.get_window_insets(0, &tok, &mut st).unwrap();
        assert_eq!(st.display_frame, rbabi_base::Rect::new(0, 0, W, H));
        assert!(st.sources.iter().any(|s| s.type_ == insets_type::STATUS_BARS && s.frame == rbabi_base::Rect::new(0, 0, W, 88)));
        let possible = wm.get_possible_display_info(0).unwrap();
        assert_eq!(possible.len(), 1);
        assert_eq!(possible[0].logical_width, W);
        assert_eq!(wm.get_initial_display_density(0).unwrap(), 420);
        let mut size = rbabi_base::Point::default();
        wm.get_initial_display_size(0, &mut size).unwrap();
        assert_eq!((size.x, size.y), (W, H));
        wm.get_base_display_size(0, &mut size).unwrap();
        assert_eq!((size.x, size.y), (W, H));
        assert_eq!(wm.get_base_display_density(0).unwrap(), 420);
        assert_eq!(wm.get_initial_display_density(7).unwrap(), -1);
        assert!(wm.is_in_touch_mode(0).unwrap());
        assert!(wm.has_navigation_bar(0).unwrap());
        assert!(!wm.is_rotation_frozen().unwrap());
        assert_eq!(wm.get_default_display_rotation().unwrap(), 0);
        assert_eq!(wm.get_display_ime_policy(0).unwrap(), 0);
        assert_eq!(wm.get_ime_display_id().unwrap(), 0);
        assert_eq!(wm.get_preferred_options_panel_gravity(0).unwrap(), 0x51);
        assert_eq!(wm.get_display_id_by_unique_id("local:4630946213340553089").unwrap(), 0);
        assert_eq!(wm.get_display_id_by_unique_id("nope").unwrap(), -1);
        assert!(!wm.is_keyguard_locked().unwrap());
        assert!(!wm.is_keyguard_secure(0).unwrap());
        assert!(!wm.is_safe_mode_enabled().unwrap());
        assert_eq!(wm.get_animation_scales().unwrap(), vec![1.0, 1.0, 1.0]);
        assert_eq!(wm.get_windowing_mode(0).unwrap(), 1);
        assert!(!wm.should_show_system_decors(0).unwrap());
        assert!(wm.get_supported_display_hash_algorithms().unwrap().is_empty());
        let mut r = rbabi_base::Rect::default();
        wm.get_stable_insets(0, &mut r).unwrap();
        assert_eq!(r, rbabi_base::Rect::default());
    });
}

#[test]
fn overlay_support_and_wifi_status_replies() {
    let rig = Rig::new();
    let b = rig.svc.display_manager_binder();
    app(|| {
        let mut p = Parcel::new();
        p.write_interface_token("android.hardware.display.IDisplayManager");
        let mut r = b.transact(58, &p, 0).unwrap(); // getOverlaySupport
        Status::read_header(&mut r).unwrap();
        let props = read_typed_object::<OverlayProperties>(&mut r).unwrap().unwrap();
        assert_eq!(props, OverlayProperties::default_device());
        assert_eq!(r.data_avail(), 0);

        let mut r = b.transact(14, &p, 0).unwrap(); // getWifiDisplayStatus
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i32().unwrap(), 1); // non-null
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0, 0));
        assert_eq!(r.read_i32().unwrap(), 0); // no active display
        assert_eq!(r.read_i32().unwrap(), 0); // no displays
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
        for _ in 0..3 {
            assert_eq!(r.read_str16().unwrap(), "");
        }
        assert_eq!(r.data_avail(), 0);

        // an unknown display is a null DisplayInfo, not an exception
        let dm = rig.dm_proxy();
        assert!(dm.get_display_info(9).is_err()); // the typed proxy refuses a null
        let mut q = Parcel::new();
        q.write_interface_token("android.hardware.display.IDisplayManager");
        q.write_i32(9);
        let mut r = b.transact(1, &q, 0).unwrap();
        Status::read_header(&mut r).unwrap();
        assert_eq!(r.read_i32().unwrap(), 0);
    });
}

// ---- window lifecycle ----------------------------------------------------------------------------

#[test]
fn full_window_lifecycle_through_the_wire() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    assert_eq!(rig.svc.session_ids().len(), 1);
    let (win, fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");

    // setView: addToDisplayAsUser
    let add = c.add(&win, &attrs, 0, 0x1f7).unwrap();
    assert_eq!(add.code & !(add_result::FLAG_IN_TOUCH_MODE | add_result::FLAG_APP_VISIBLE), add_result::OKAY);
    assert!(add.code & add_result::FLAG_IN_TOUCH_MODE != 0 && add.code & add_result::FLAG_APP_VISIBLE != 0);
    assert!(add.channel.inner.is_some());
    assert_eq!(add.result.frames.compat_scale, 1.0);
    assert_eq!(add.result.sync_seq_id, -1);
    assert_eq!(add.result.frames.attached_frame, None);
    assert_eq!(add.result.insets_state.display_frame, rbabi_base::Rect::new(0, 0, W, H));
    assert!(add.result.active_controls.is_some());
    // the server end went to the input dispatcher and talks to the client end
    let key = InputChannelKey::Window(wid(&win));
    assert!(rig.input.registered(key));
    let core = add.channel.inner.as_ref().unwrap();
    let client_end = InputSocket { fd: core.fd.try_clone().unwrap() };
    rig.input.with_channel(key, |r| {
        r.server_end.publish_focus(1, 7, true).unwrap();
        assert!(r.token.ptr_eq(core.token.as_ref().unwrap()));
        assert_eq!(r.owner_uid, APP_UID as i32);
    });
    let m = client_end.receive_message().unwrap();
    assert_eq!(m.type_id(), msg_type::FOCUS);
    assert_eq!(rig.svc.owner_of_input_token(core.token.as_ref().unwrap()), Some(key));
    // the window manager told the shell and the dispatcher
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::WindowAdded { window, .. } if *window == wid(&win))));
    assert!(rig.input.calls().contains(&InputCall::Focus(0, Some(wid(&win)))));

    // first traversal: relayout
    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    assert_eq!(rl.code, relayout_res::FIRST_TIME | relayout_res::SURFACE_CHANGED);
    assert!(rl.surface.is_valid());
    let res = rl.result.as_ref().unwrap();
    assert_eq!(res.frames.frame, rbabi_base::Rect::new(0, 0, W, H));
    assert_eq!(res.merged_configuration.merged.window_configuration.windowing_mode, wmode::WINDOWING_MODE_FULLSCREEN);
    assert_eq!(res.merged_configuration.global.density_dpi, 420);
    assert_eq!(res.merged_configuration.override_.density_dpi, 0);
    assert_eq!(res.merged_configuration.merged.screen_width_dp, 411);
    // the surface belongs to the layer the provider created
    let layer = rig.surfaces.calls().into_iter().find_map(|c| match c {
        SurfaceCall::Create { layer, window, owner_uid, .. } if window == wid(&win) => {
            assert_eq!(owner_uid, APP_UID as i32);
            Some(layer)
        }
        _ => None,
    }).expect("layer created");
    let n = rl.surface.native.as_ref().unwrap();
    assert!(n.handle.as_ref().unwrap().ptr_eq(&rig.surfaces.handle_of(layer).unwrap()));
    assert!(n.client.as_ref().unwrap().ptr_eq(&rig.surfaces.client_binder()));
    // legacy sync: the first relayout asked for a draw report
    assert!(fw.resized().iter().any(|c| matches!(c, WinCall::Resized { report_draw: true, .. })));
    assert!(!rig.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Visible { visible: true, .. })));

    // finishDrawing: the layer is shown
    c.finish_drawing(&win, None, 0);
    assert!(rig.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Visible { layer: l, visible: true } if *l == layer)));
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::ActivityDrawn { .. })));

    // a later relayout without attrs (null) is no longer first-time
    let rl2 = c.relayout(&win, None, W, H, view_visibility::VISIBLE, 0, 2, 0).unwrap();
    assert_eq!(rl2.code, 0);
    assert!(rl2.result.is_some());
    assert!(rl2.surface.is_valid());

    // the shell resizes the task: IWindow.resized
    fw.take();
    rig.svc.with_wm(|wm| wm.set_task(TaskInfo::freeform(10, 0, Rect::new(100, 200, 900, 1400))).unwrap());
    let resized = fw.resized();
    assert_eq!(resized.len(), 1);
    let WinCall::Resized { layout, display_id, .. } = &resized[0] else { unreachable!() };
    assert_eq!(layout.frames.frame, rbabi_base::Rect::new(100, 200, 900, 1400));
    assert_eq!(layout.merged_configuration.merged.window_configuration.windowing_mode, wmode::WINDOWING_MODE_FREEFORM);
    assert_eq!(*display_id, 0);

    // remove
    c.remove(&win);
    // its last frame stays until the activity's next window drew (a relaunch), or the transition timeout
    assert!(!rig.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Destroy { layer: l, .. } if *l == layer)));
    rig.svc.with_wm(|wm| wm.drop_lingering());
    assert!(rig.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Destroy { layer: l, .. } if *l == layer)));
    assert!(!rig.input.registered(key));
    assert!(rig.input.calls().contains(&InputCall::Unregistered(key)));
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::WindowRemoved { window, .. } if *window == wid(&win))));
    assert_eq!(rig.svc.tracked_window_count(), 0);
    assert!(rig.svc.read_wm(|wm| wm.live_layers().is_empty()));
}

#[test]
fn add_errors_keep_the_reply_decodable_and_the_first_window_intact() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    assert!(c.add(&win, &attrs, 0, 0).unwrap().code >= 0);
    // same IWindow again
    let dup = c.add(&win, &attrs, 0, 0).unwrap();
    assert_eq!(dup.code, add_result::DUPLICATE_ADD);
    assert!(dup.channel.inner.is_none());
    assert_eq!(dup.result.frames.compat_scale, 1.0);
    assert_eq!(rig.svc.tracked_window_count(), 1);
    assert!(rig.input.registered(InputChannelKey::Window(wid(&win))));
    // an unknown token
    let (w2, _f2) = FakeWindow::new();
    let mut bad = attrs.clone();
    bad.token = Some(dummy_binder("not a token"));
    assert_eq!(c.add(&w2, &bad, 0, 0).unwrap().code, add_result::BAD_APP_TOKEN);
    assert_eq!(rig.svc.tracked_window_count(), 1);
    // an invalid window type
    let mut ty = attrs.clone();
    ty.type_ = 5000;
    assert_eq!(c.add(&w2, &ty, 0, 0).unwrap().code, add_result::INVALID_TYPE);
    // a display that does not exist
    assert_eq!(c.add(&w2, &attrs, 99, 0).unwrap().code, add_result::INVALID_DISPLAY);
    assert_eq!(rig.svc.tracked_window_count(), 1);
    assert_eq!(rig.input.registered_count(), 1);
    // no input channel when the window asks for none
    let (w3, _f3) = FakeWindow::new();
    let mut ni = attrs.clone();
    ni.input_features = 1;
    let add = c.add(&w3, &ni, 0, 0).unwrap();
    assert!(add.code >= 0 && add.channel.inner.is_none());
    assert!(!rig.input.registered(InputChannelKey::Window(wid(&w3))));
}

#[test]
fn relayout_of_an_unknown_window_is_a_zero_reply() {
    let rig = Rig::new();
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let rl = c.relayout(&win, None, 10, 10, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    assert_eq!(rl.code, 0);
    assert!(rl.result.is_none());
    assert!(!rl.surface.is_valid());
}

#[test]
fn gone_relayout_releases_the_surface() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    c.show(&win, &attrs);
    let rl = c.relayout(&win, None, 0, 0, view_visibility::GONE, 0, 2, 0).unwrap();
    assert!(rl.code & relayout_res::SURFACE_CHANGED != 0);
    assert!(!rl.surface.is_valid());
    assert_eq!(rig.surfaces.calls().iter().filter(|c| matches!(c, SurfaceCall::Destroy { .. })).count(), 1);
    let rl = c.relayout(&win, None, -1, -1, view_visibility::VISIBLE, 0, 3, 0).unwrap();
    assert!(rl.surface.is_valid());
    assert!(rl.code & relayout_res::FIRST_TIME != 0);
}

#[test]
fn finish_drawing_hands_the_clients_transaction_to_the_surface_provider() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    assert!(c.add(&win, &attrs, 0, 0).unwrap().code >= 0);
    c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    let tx = JavaTransaction { state: TransactionState::new(0x1234_0001), log_call_points: false, apply_token: Some(dummy_binder("applyToken")), listener_callbacks: vec![] };
    c.finish_drawing(&win, Some(&tx), 0);
    let calls = rig.surfaces.calls();
    let i = calls.iter().position(|c| matches!(c, SurfaceCall::PostDraw { had_transaction: true, seq_id: 0, .. })).expect("post-draw transaction applied");
    let v = calls.iter().position(|c| matches!(c, SurfaceCall::Visible { visible: true, .. })).unwrap();
    assert!(i < v, "buffers are applied before the layer becomes visible");
    // nothing is left parked
    assert!(rig.svc.read_wm(|wm| wm.window_info(wid(&win)).unwrap().layer_shown));
}

#[test]
fn a_foreign_session_cannot_touch_a_window() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let a = Client::connect(&rig, APP_UID, APP_PID);
    let b = Client::connect(&rig, APP_UID + 1, APP_PID + 1);
    let (win, _fw) = FakeWindow::new();
    a.show(&win, &a.activity_attrs(&tok, "Main"));
    // another process removes / relayouts / finishes the window: ignored
    b.remove(&win);
    assert_eq!(rig.svc.tracked_window_count(), 1);
    let rl = b.relayout(&win, None, 1, 1, view_visibility::GONE, 0, 9, 0).unwrap();
    assert_eq!(rl.code, 0);
    assert!(rl.result.is_none());
    assert!(rig.svc.read_wm(|wm| wm.window_info(wid(&win)).unwrap().layer_shown));
    // and cannot add the same IWindow
    assert_eq!(b.add(&win, &a.activity_attrs(&tok, "x"), 0, 0).unwrap().code, add_result::DUPLICATE_ADD);
}

// ---- session death ----------------------------------------------------------------------------------

#[test]
fn killing_a_session_removes_its_windows_once() {
    let rig = Rig::new().with_bars();
    let t1 = rig.fullscreen_task(10, APP_UID);
    let t2 = rig.fullscreen_task(11, APP_UID);
    let a = Client::connect(&rig, APP_UID, APP_PID);
    let other = Client::connect(&rig, APP_UID + 7, APP_PID + 7);
    let (w1, _f1) = FakeWindow::new();
    let (w2, _f2) = FakeWindow::new();
    let (w3, f3) = FakeWindow::new();
    a.show(&w1, &a.activity_attrs(&t1, "one"));
    a.show(&w2, &a.activity_attrs(&t2, "two"));
    other.show(&w3, &other.activity_attrs(&rig.fullscreen_task(12, APP_UID + 7), "three"));
    assert_eq!(rig.svc.session_ids().len(), 2);
    assert_eq!(rig.svc.tracked_window_count(), 3);
    let sid = rig.svc.session_ids()[0];
    f3.take();
    rig.svc.kill_session(sid);
    assert_eq!(rig.svc.session_ids().len(), 1);
    assert_eq!(rig.svc.tracked_window_count(), 1);
    assert_eq!(rig.input.registered_count(), 1);
    let destroyed = rig.surfaces.calls().iter().filter(|c| matches!(c, SurfaceCall::Destroy { .. })).count();
    let created = rig.surfaces.calls().iter().filter(|c| matches!(c, SurfaceCall::Create { .. })).count();
    assert_eq!((created, destroyed), (3, 2));
    assert_eq!(rig.shell.effects().iter().filter(|e| matches!(e, Effect::WindowRemoved { .. })).count(), 2);
    // killing it again is harmless
    rig.svc.kill_session(sid);
    assert_eq!(rig.svc.tracked_window_count(), 1);
}

// ---- callbacks to apps -----------------------------------------------------------------------------

#[test]
fn app_visibility_and_close_system_dialogs_reach_the_window() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    fw.take();
    rig.svc.with_wm(|wm| wm.set_app_visibility(tid(&tok), false));
    assert!(fw.calls().iter().any(|c| matches!(c, WinCall::AppVisibility(false, -1))));
    fw.take();
    rig.svc.with_wm(|wm| wm.set_app_visibility(tid(&tok), true));
    assert!(fw.calls().iter().any(|c| matches!(c, WinCall::AppVisibility(true, s) if *s >= 1)));
    // closeSystemDialogs is a system call
    fw.take();
    app(|| rig.wm_proxy().close_system_dialogs("homekey")).unwrap();
    assert!(fw.calls().is_empty(), "an app cannot close other apps' dialogs");
    sys(|| rig.wm_proxy().close_system_dialogs("homekey")).unwrap();
    assert!(fw.calls().iter().any(|c| matches!(c, WinCall::CloseSystemDialogs(r) if r == "homekey")));
    // requestAppKeyboardShortcuts goes to the focused window
    fw.take();
    app(|| rig.wm_proxy().request_app_keyboard_shortcuts(&dummy_binder("receiver"), 5)).unwrap();
    assert!(fw.calls().iter().any(|c| matches!(c, WinCall::KeyboardShortcuts(5))));
}

#[test]
fn ime_request_control_and_insets_flow() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    fw.take();
    // the app asks for the keyboard: WindowInsetsController -> updateRequestedVisibleTypes
    let all = itype::ALL as i32;
    c.as_me(|| c.session_proxy.update_requested_visible_types(&win, all, Some(&rbabi_window::insets::ImeTrackerToken { id: 77, tag: "t".into() }))).unwrap();
    {
        let ime = rig.ime.lock().unwrap();
        assert!(ime.calls.iter().any(|c| matches!(c, rbwm::ImeCall::RequestedChanged { window: Some(w), visible: true, tracker: Some(77) } if *w == wid(&win))), "{:?}", ime.calls);
    }
    // rbime reports the keyboard height: the app gets its IME control and the new state
    rig.svc.set_ime_insets(0, 700, true);
    let calls = fw.calls();
    let ctl = calls.iter().find_map(|c| match c { WinCall::InsetsControlChanged { controls, state } => Some((controls.clone(), state.clone())), _ => None }).expect("insetsControlChanged");
    let controls = ctl.0.controls.expect("controls");
    assert_eq!(controls.len(), 1);
    let ime = controls[0].as_ref().unwrap();
    assert_eq!(ime.type_, insets_type::IME);
    assert!(ime.leash.as_ref().is_some_and(|l| l.is_valid()), "the IME leash exists when the control is sent");
    assert_eq!(ime.insets_hint, rbabi_window::geometry::Insets::new(0, 0, 0, 700));
    assert!(ctl.0.seq > i32::MIN);
    assert!(ctl.1.sources.iter().any(|s| s.type_ == insets_type::IME && s.visible));
    assert!(calls.iter().any(|c| matches!(c, WinCall::Resized { layout, .. } if layout.insets_state.sources.iter().any(|s| s.type_ == insets_type::IME && s.visible))));
    // a second report carries a larger controls seq
    fw.take();
    rig.svc.set_ime_insets(0, 600, true);
    let seq2 = fw.calls().iter().find_map(|c| match c { WinCall::InsetsControlChanged { controls, .. } => Some(controls.seq), _ => None });
    if let Some(s) = seq2 {
        assert!(s > ctl.0.seq);
    }
    // hiding: the leash goes away
    rig.svc.set_ime_insets(0, 600, false);
    assert!(rig.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::DestroyLeash { .. })));
}

#[test]
fn back_callback_is_kept_and_dispatched() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    assert!(!rig.svc.dispatch_back(wid(&win)), "no callback registered yet");
    let (cb, rec) = back_callback();
    // setOnBackInvokedCallbackInfo(IWindow, OnBackInvokedCallbackInfo{callback, priority 0, animation true, override 0})
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&win));
    p.write_i32(1);
    p.write_strong_binder(Some(&cb));
    p.write_i32(0);
    p.write_bool(true);
    p.write_i32(0);
    c.as_me(|| c.session.transact(36, &p, rbbinder::FLAG_ONEWAY)).unwrap();
    let info = rig.svc.back_callback(wid(&win)).expect("stored");
    assert!(info.callback.ptr_eq(&cb));
    assert!(info.is_animation_callback);
    assert_eq!(rig.svc.read_wm(|wm| wm.back_callback_info(wid(&win))), Some((rbsvc_window::binder_id::binder_id(&cb), 0)));
    assert!(rig.svc.dispatch_back(wid(&win)));
    assert_eq!(rec.calls(), vec![(4, vec![])]); // onBackInvoked
    // null info clears it
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&win));
    p.write_i32(0);
    c.as_me(|| c.session.transact(36, &p, rbbinder::FLAG_ONEWAY)).unwrap();
    assert!(rig.svc.back_callback(wid(&win)).is_none());
    assert!(!rig.svc.dispatch_back(wid(&win)));
    // another process cannot set it
    let other = Client::connect(&rig, APP_UID + 3, APP_PID + 3);
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&win));
    p.write_i32(1);
    p.write_strong_binder(Some(&cb));
    p.write_i32(0);
    p.write_bool(false);
    p.write_i32(0);
    other.as_me(|| other.session.transact(36, &p, rbbinder::FLAG_ONEWAY)).unwrap();
    assert!(rig.svc.back_callback(wid(&win)).is_none());
}

#[test]
fn window_id_reports_focus() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    let id = c.as_me(|| c.session_proxy.get_window_id(&win)).unwrap();
    let again = c.as_me(|| c.session_proxy.get_window_id(&win)).unwrap();
    assert!(id.ptr_eq(&again));
    assert!(WindowIdProxy::new(id).is_focused().unwrap());
}

#[test]
fn moving_task_and_misc_session_calls() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    let s = &c.session_proxy;
    c.as_me(|| {
        // fullscreen tasks cannot be dragged by the app
        assert!(!s.start_moving_task(&win, 1.0, 2.0).unwrap());
        s.finish_moving_task(&win).unwrap();
        assert!(!s.out_of_memory(&win).unwrap());
        assert!(!s.cancel_draw(&win, 0).unwrap());
        assert!(!s.move_focus_to_adjacent_window(&win, 1).unwrap());
        assert!(!s.drop_for_accessibility(&win, 1, 1).unwrap());
        s.poke_draw_lock(&win).unwrap();
        s.set_insets(&win, 3, &rbabi_base::Rect::new(0, 0, 0, 10), &rbabi_base::Rect::new(0, 0, 0, 20), &Region::empty()).unwrap();
        s.update_tap_exclude_region(&win, &Region::empty()).unwrap();
        s.report_keep_clear_areas_changed(&win, &[], &[]).unwrap();
        s.report_system_gesture_exclusion_changed(&win, &[rbabi_base::Rect::new(0, 0, 1, 1)]).unwrap();
        s.clear_touchable_region(&win).unwrap();
    });
    // the freeform task can
    rig.svc.with_wm(|wm| wm.set_task(TaskInfo::freeform(10, 0, Rect::new(100, 200, 900, 1400))).unwrap());
    assert!(c.as_me(|| s.start_moving_task(&win, 1.0, 2.0)).unwrap());
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::StartMovingTask { start_x, start_y, .. } if *start_x == 1.0 && *start_y == 2.0)));
    // performDrag answers a null token
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    let mut r = c.as_me(|| c.session.transact(10, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(r.read_strong_binder().unwrap().is_none());
}

#[test]
fn embedded_window_input_channel_grant_update_and_revoke() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    let client_token = dummy_binder("embedded client token");
    let host_token = dummy_binder("host input transfer token");
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_i32(0); // displayId
    p.write_i32(1); // SurfaceControl (typed)
    rbbinder::Parcelable::write_to_parcel(&rbabi_window::surface::SurfaceControl::empty(), &mut p);
    p.write_strong_binder(Some(&client_token));
    p.write_i32(1); // hostInputTransferToken (typed)
    p.write_strong_binder(Some(&host_token));
    p.write_i32(0); // flags
    p.write_i32(0); // privateFlags
    p.write_i32(0); // inputFeatures
    p.write_i32(rbwm::consts::wtype::TYPE_APPLICATION); // type
    p.write_strong_binder(Some(&dummy_binder("windowToken")));
    p.write_i32(1); // embedded InputTransferToken
    p.write_strong_binder(Some(&dummy_binder("embedded transfer token")));
    p.write_str16("embedded");
    let mut r = c.as_me(|| c.session.transact(32, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    let ch = read_typed_object::<InputChannel>(&mut r).unwrap().expect("typed channel");
    assert!(ch.inner.is_some());
    let key = InputChannelKey::Embedded(rbsvc_window::binder_id::binder_id(&client_token));
    assert!(rig.input.registered(key));
    assert!(rig.input.calls().iter().any(|c| matches!(c, InputCall::Embedded(e) if !e.revoked && e.window_type == 2)));
    // updateInputChannel(channelToken, host?, display, surface, flags, privateFlags, features, region)
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(ch.inner.as_ref().unwrap().token.as_ref());
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(1);
    rbbinder::Parcelable::write_to_parcel(&rbabi_window::surface::SurfaceControl::empty(), &mut p);
    p.write_i32(8);
    p.write_i32(0);
    p.write_i32(4);
    p.write_i32(1);
    rbbinder::Parcelable::write_to_parcel(&Region::empty(), &mut p);
    c.as_me(|| c.session.transact(33, &p, rbbinder::FLAG_ONEWAY)).unwrap();
    assert!(rig.input.calls().iter().any(|c| matches!(c, InputCall::Embedded(e) if !e.revoked && e.flags == 8 && e.input_features == 4)));
    // remove(clientToken) revokes it
    c.remove(&client_token);
    assert!(!rig.input.registered(key));
    assert!(rig.input.calls().iter().any(|c| matches!(c, InputCall::Embedded(e) if e.revoked)));
    // an app cannot grant a system-type embedded window
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_i32(0);
    p.write_i32(0);
    p.write_strong_binder(Some(&dummy_binder("t2")));
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(0);
    p.write_i32(rbwm::consts::wtype::TYPE_STATUS_BAR);
    p.write_strong_binder(None);
    p.write_i32(0);
    p.write_str16("x");
    let r = c.as_me(|| c.session.transact(32, &p, 0)).unwrap();
    assert_eq!(status_parcel_exception(r), Some(EX_SECURITY));
}

// ---- display callbacks, rotation, scales, permissions ---------------------------------------------------

#[test]
fn display_events_reach_the_registered_callback_with_the_mask() {
    let rig = Rig::new().with_bars();
    let (cb, rec) = display_callback();
    app(|| rig.dm_proxy().register_callback_with_event_mask(&cb, devent::FLAG_DISPLAY_BASIC_CHANGED)).unwrap();
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 1).unwrap());
    assert_eq!(rec.calls(), vec![(1, vec![0, devent::EVENT_DISPLAY_BASIC_CHANGED as i64])]);
    // the display info follows the rotation
    let info = app(|| rig.dm_proxy().get_display_info(0)).unwrap();
    assert_eq!((info.rotation, info.logical_width, info.logical_height), (1, H, W));
    // an event outside the mask is not delivered (brightness)
    rig.svc.with_wm(|wm| wm.set_display_state(0, 1).unwrap());
    assert_eq!(rec.calls().len(), 1);
    // re-registering from the same pid only changes the mask
    let (cb2, rec2) = display_callback();
    app(|| rig.dm_proxy().register_callback_with_event_mask(&cb2, devent::FLAG_DISPLAY_STATE | devent::FLAG_DISPLAY_BASIC_CHANGED)).unwrap();
    rig.svc.with_wm(|wm| wm.set_display_state(0, 2).unwrap());
    assert!(rec.calls().iter().any(|c| c.1 == vec![0, devent::EVENT_DISPLAY_STATE_CHANGED as i64]));
    assert!(rec2.calls().is_empty());
    // connection events need MANAGE_DISPLAYS
    let (cb3, _) = display_callback();
    let r = with_calling_identity(APP_PID + 9, APP_UID + 9, || rig.dm_proxy().register_callback_with_event_mask(&cb3, devent::FLAG_DISPLAY_CONNECTION_CHANGED));
    assert_eq!(r.unwrap_err().exception_code(), Some(EX_SECURITY));
    assert!(with_calling_identity(SYS_PID, SYS_UID, || rig.dm_proxy().register_callback_with_event_mask(&cb3, devent::FLAG_DISPLAY_CONNECTION_CHANGED)).is_ok());
    // the legacy call registers with the legacy mask
    let (cb4, rec4) = display_callback();
    with_calling_identity(APP_PID + 11, APP_UID + 11, || rig.dm_proxy().register_callback(&cb4)).unwrap();
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 0).unwrap());
    assert!(!rec4.calls().is_empty());
}

#[test]
fn rotation_watchers_are_told() {
    let rig = Rig::new().with_bars();
    let (w, rec) = rotation_watcher();
    assert_eq!(app(|| rig.wm_proxy().watch_rotation(&w, 0)).unwrap(), 0);
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 3).unwrap());
    assert_eq!(rec.calls(), vec![(1, vec![3])]);
    assert_eq!(app(|| rig.wm_proxy().get_default_display_rotation()).unwrap(), 3);
    app(|| rig.wm_proxy().remove_rotation_watcher(&w)).unwrap();
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 0).unwrap());
    assert_eq!(rec.calls().len(), 1);
    // the shell sees the rotation too
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::RotationChanged { rotation: 3, .. })));
}

#[test]
fn rotation_policy_is_forwarded_to_the_shell_for_privileged_callers() {
    let rig = Rig::new();
    let wm = rig.wm_proxy();
    assert_eq!(app(|| wm.freeze_rotation(1, "app")).unwrap_err().exception_code(), Some(EX_SECURITY));
    sys(|| wm.freeze_rotation(1, "settings")).unwrap();
    assert!(app(|| wm.is_rotation_frozen()).unwrap());
    assert!(app(|| wm.is_display_rotation_frozen(0)).unwrap());
    sys(|| wm.thaw_rotation("settings")).unwrap();
    assert!(!app(|| wm.is_rotation_frozen()).unwrap());
    sys(|| wm.freeze_display_rotation(0, 2, "x")).unwrap();
    assert!(rig.shell.is_rotation_frozen(0));
    sys(|| wm.thaw_display_rotation(0, "x")).unwrap();
    assert!(!rig.shell.is_rotation_frozen(0));
}

#[test]
fn permissions_gate_the_system_calls() {
    let rig = Rig::new().with_bars();
    let wm = rig.wm_proxy();
    let t = dummy_binder("token");
    let ex = |r: rbbinder::Result<()>| r.unwrap_err().exception_code();
    assert_eq!(ex(app(|| wm.add_window_token(&t, rbwm::consts::wtype::TYPE_INPUT_METHOD, 0, &Default::default()))), Some(EX_SECURITY));
    assert!(!app(|| wm.is_window_token(&t)).unwrap());
    sys(|| wm.add_window_token(&t, rbwm::consts::wtype::TYPE_INPUT_METHOD, 0, &Default::default())).unwrap();
    assert!(app(|| wm.is_window_token(&t)).unwrap());
    assert_eq!(ex(app(|| wm.remove_window_token(&t, 0))), Some(EX_SECURITY));
    sys(|| wm.remove_window_token(&t, 0)).unwrap();
    assert!(!app(|| wm.is_window_token(&t)).unwrap());
    assert_eq!(ex(app(|| wm.set_animation_scale(0, 0.5))), Some(EX_SECURITY));
    // WindowManagerService.setInTouchMode raises nothing: without the permission (and without owning the focused window) it is a no-op
    app(|| wm.set_in_touch_mode(false, 0)).unwrap();
    assert!(wm.is_in_touch_mode(0).unwrap());
    assert_eq!(ex(app(|| wm.set_forced_display_size(0, 100, 100))), Some(EX_SECURITY));
    sys(|| wm.set_in_touch_mode(false, 0)).unwrap();
    assert!(!wm.is_in_touch_mode(0).unwrap());
    assert!(rig.input.calls().contains(&InputCall::TouchMode(0, false)));
    // display service
    let dm = rig.dm_proxy();
    assert_eq!(ex(app(|| dm.set_brightness(0, 0.3))), Some(EX_SECURITY));
    sys(|| dm.set_brightness(0, 0.3)).unwrap();
    assert!((dm.get_brightness(0).unwrap() - 0.3).abs() < 1e-6);
    assert_eq!(ex(app(|| dm.start_wifi_display_scan())), Some(EX_SECURITY));
    // brightness info is gated and decodes for the system
    let b = rig.svc.display_manager_binder();
    let mut p = Parcel::new();
    p.write_interface_token("android.hardware.display.IDisplayManager");
    p.write_i32(0);
    let r = app(|| b.transact(42, &p, 0)).unwrap();
    assert_eq!(status_parcel_exception(r), Some(EX_SECURITY));
    let mut r = sys(|| b.transact(42, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.data_avail(), 4 * 8, "BrightnessInfo: 4 floats, int, float, int, boolean");
}

#[test]
fn animator_scale_is_read_by_apps_and_pushed_to_session_callbacks() {
    let rig = Rig::new();
    let c = Client::connect(&rig, APP_UID, APP_PID);
    assert_eq!(app(|| rig.wm_proxy().get_current_animator_scale()).unwrap(), 1.0);
    assert_eq!(app(|| rig.wm_proxy().get_animation_scale(1)).unwrap(), 1.0);
    assert_eq!(app(|| rig.wm_proxy().get_animation_scale(9)).unwrap(), 0.0);
    sys(|| rig.wm_proxy().set_animation_scale(2, 0.5)).unwrap();
    assert_eq!(app(|| rig.wm_proxy().get_current_animator_scale()).unwrap(), 0.5);
    let calls = c.callback_calls.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, 1);
    assert_eq!(f32::from_bits(calls[0].1[0] as u32), 0.5);
    rig.svc.set_animator_scale(2.0);
    assert_eq!(rig.svc.animator_scale(), 2.0);
    assert_eq!(c.callback_calls.calls().len(), 2);
}

#[test]
fn window_context_attach_returns_the_display_configuration() {
    let rig = Rig::new().with_bars();
    let wm = rig.wm_proxy();
    let b = rig.svc.window_manager_binder();
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowManager");
    p.write_strong_binder(Some(&dummy_binder("app thread")));
    p.write_strong_binder(Some(&dummy_binder("client token")));
    p.write_i32(2); // type
    p.write_i32(0); // display
    p.write_i32(0); // options null
    let mut r = app(|| b.transact(128, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    let info = read_typed_object::<WindowContextInfo<rbabi_app::Configuration>>(&mut r).unwrap().expect("non-null");
    assert_eq!(info.display_id, 0);
    assert_eq!(info.configuration.density_dpi, 420);
    assert_eq!(info.configuration.screen_width_dp, 411);
    assert_eq!(info.configuration.orientation, 1);
    assert_eq!(r.data_avail(), 0);
    // an unknown display is null
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowManager");
    p.write_strong_binder(Some(&dummy_binder("app thread")));
    p.write_strong_binder(Some(&dummy_binder("client token")));
    p.write_i32(2);
    p.write_i32(9);
    p.write_i32(0);
    let mut r = app(|| b.transact(128, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    app(|| wm.detach_window_context(&dummy_binder("client token"))).unwrap();
    assert!(app(|| wm.reparent_window_context_to_display_area(&dummy_binder("a"), &dummy_binder("b"), 0)).unwrap());
}

#[test]
fn display_window_listener_hears_configuration_changes() {
    let rig = Rig::new().with_bars();
    let (l, rec) = Recorder::new("android.view.IDisplayWindowListener");
    let ids = sys(|| rig.wm_proxy().register_display_window_listener(&l)).unwrap();
    assert_eq!(ids, vec![0]);
    rig.svc.with_wm(|wm| wm.set_night_mode(true));
    // onDisplayConfigurationChanged (code 2) carries the display and a Configuration
    assert!(rec.calls().iter().any(|c| c.0 == 2 && c.1[0] == 0));
    sys(|| rig.wm_proxy().unregister_display_window_listener(&l)).unwrap();
    let n = rec.calls().len();
    rig.svc.with_wm(|wm| wm.set_night_mode(false));
    assert_eq!(rec.calls().len(), n);
}

#[test]
fn sessions_are_per_caller_and_carry_their_identity() {
    let rig = Rig::new().with_bars();
    rig.callers.package(APP_UID, "com.example.app");
    let tok = rig.fullscreen_task(10, APP_UID);
    let a = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    // a system alert window needs the overlay permission, which the app does not hold
    let mut attrs = a.activity_attrs(&tok, "Overlay");
    attrs.type_ = rbwm::consts::wtype::TYPE_APPLICATION_OVERLAY;
    attrs.token = None;
    assert_eq!(a.add(&win, &attrs, 0, 0).unwrap().code, add_result::PERMISSION_DENIED);
    // a privileged session may
    rig.callers.privilege(APP_UID + 5);
    let p = Client::connect(&rig, APP_UID + 5, APP_PID + 5);
    let (w2, _f2) = FakeWindow::new();
    let add = p.add(&w2, &attrs, 0, 0).unwrap();
    assert!(add.code >= 0, "{}", add.code);
}

// ---- coverage of every method ---------------------------------------------------------------------------

fn snake(name: &str) -> String {
    let mut s = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                s.push('_');
            }
            s.push(ch.to_ascii_lowercase());
        } else {
            s.push(ch);
        }
    }
    s
}

/// A request with just the interface token must not be answered "unknown transaction" or
/// "unsupported operation" (a malformed one may fail to decode: that is a transport error).
fn assert_answered(b: &SpIBinder, descriptor: &str, code: u32, oneway: bool, who: &str) {
    let mut p = Parcel::new();
    p.write_interface_token(descriptor);
    let flags = if oneway { rbbinder::FLAG_ONEWAY } else { 0 };
    match sys(|| b.transact(code, &p, flags)) {
        Err(UNKNOWN_TRANSACTION) => panic!("{who} code {code}: unknown transaction"),
        Err(_) => {}
        Ok(mut r) => {
            if !oneway {
                if let Err(e) = Status::read_header(&mut r) {
                    assert_ne!(e.exception_code(), Some(EX_UNSUPPORTED_OPERATION), "{who} code {code}: UnsupportedOperationException ({e:?})");
                }
            }
        }
    }
}

macro_rules! coverage {
    ($name:ident, $module:path, $src:literal, $binder:expr, $descriptor:expr, $allowed_unsupported:expr) => {
        #[test]
        fn $name() {
            use $module as m;
            let rig = Rig::new().with_bars();
            let b = $binder(&rig);
            let src = include_str!($src);
            let mut unsupported_by_generator = vec![];
            for mi in m::METHODS {
                if mi.supported {
                    // the implementation must override the trait default for every supported method
                    assert!(src.contains(&format!("fn {}(", snake(mi.name))), "{} is not implemented in {}", mi.name, $src);
                } else {
                    unsupported_by_generator.push(mi.name);
                    if $allowed_unsupported.contains(&mi.name) {
                        continue;
                    }
                    assert_answered(&b, $descriptor, mi.code, mi.oneway, mi.name);
                }
            }
            // intercepted methods (non-AIDL-mappable) are at most a small, known set
            assert!(unsupported_by_generator.len() <= 20, "{unsupported_by_generator:?}");
        }
    };
}

coverage!(every_iwindowmanager_method_is_answered, rbifaces::r#gen::android::view::i_window_manager, "../src/wm_service.rs", |r: &Rig| r.svc.window_manager_binder(), "android.view.IWindowManager", [] as [&str; 0]);
coverage!(every_iwindowsession_method_is_answered, rbifaces::r#gen::android::view::i_window_session, "../src/session.rs", |r: &Rig| {
    let c = Client::connect(r, APP_UID, APP_PID);
    c.session.clone()
}, "android.view.IWindowSession", [] as [&str; 0]);
coverage!(every_idisplaymanager_method_is_answered, rbifaces::r#gen::android::hardware::display::i_display_manager, "../src/display_service.rs", |r: &Rig| r.svc.display_manager_binder(), "android.hardware.display.IDisplayManager", ["createVirtualDisplay"]);

#[test]
fn create_virtual_display_is_the_documented_stub() {
    let rig = Rig::new();
    let b = rig.svc.display_manager_binder();
    let mut p = Parcel::new();
    p.write_interface_token("android.hardware.display.IDisplayManager");
    let r = sys(|| b.transact(21, &p, 0)).unwrap();
    assert_eq!(status_parcel_exception(r), Some(EX_UNSUPPORTED_OPERATION));
}

#[test]
fn wrong_interface_token_is_refused_on_every_service() {
    let rig = Rig::new();
    let c = Client::connect(&rig, APP_UID, APP_PID);
    for (b, codes) in [
        (rig.svc.window_manager_binder(), vec![4u32, 128, 64]), // openSession, attach, an intercepted one
        (rig.svc.display_manager_binder(), vec![1, 43, 58]),
        (c.session.clone(), vec![2, 5, 9, 4]),
    ] {
        for code in codes {
            let mut p = Parcel::new();
            p.write_interface_token("not.the.Interface");
            let r = b.transact(code, &p, 0).unwrap();
            assert_eq!(status_parcel_exception(r), Some(EX_SECURITY), "code {code}");
        }
    }
}

// ---- the other addToDisplay variants, sync, conversions -------------------------------------------

#[test]
fn add_to_display_and_without_input_channel_variants() {
    use rbabi_window::relayout::WindowRelayoutResult;
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let attrs = c.activity_attrs(&tok, "Main");

    // addToDisplay(window, attrs, vis, displayId, requestedVisibleTypes, out channel, out result)
    let (w1, _f1) = FakeWindow::new();
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&w1));
    rbbinder::parcelable::write_typed_object(&mut p, Some(&attrs));
    for v in [0, 0, 0x1f7] {
        p.write_i32(v);
    }
    let mut r = c.as_me(|| c.session.transact(1, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(r.read_i32().unwrap() >= 0);
    assert!(read_typed_object::<InputChannel>(&mut r).unwrap().unwrap().inner.is_some());
    let res = read_typed_object::<WindowRelayoutResult<rbabi_app::Configuration>>(&mut r).unwrap().unwrap();
    assert_eq!(res.frames.compat_scale, 1.0);
    assert_eq!(r.data_avail(), 0);
    assert!(rig.input.registered(InputChannelKey::Window(wid(&w1))));

    // addToDisplayWithoutInputChannel(window, attrs, vis, displayId, out result): no channel at all
    let (w2, _f2) = FakeWindow::new();
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&w2));
    rbbinder::parcelable::write_typed_object(&mut p, Some(&attrs));
    for v in [0, 0] {
        p.write_i32(v);
    }
    let mut r = c.as_me(|| c.session.transact(3, &p, 0)).unwrap();
    Status::read_header(&mut r).unwrap();
    assert!(r.read_i32().unwrap() >= 0);
    let res = read_typed_object::<WindowRelayoutResult<rbabi_app::Configuration>>(&mut r).unwrap().unwrap();
    assert_eq!(res.sync_seq_id, -1);
    assert_eq!(r.data_avail(), 0);
    assert!(!rig.input.registered(InputChannelKey::Window(wid(&w2))));
    assert_eq!(rig.svc.tracked_window_count(), 2);
}

#[test]
fn a_requested_sync_round_trips_through_resized_and_finish_drawing() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    fw.take();
    let seq = rig.svc.with_wm(|wm| wm.request_sync(wid(&win))).expect("window exists");
    let r = fw.resized();
    assert_eq!(r.len(), 1);
    let WinCall::Resized { layout, force_layout, .. } = &r[0] else { unreachable!() };
    assert_eq!(layout.sync_seq_id, seq);
    assert!(*force_layout || layout.sync_seq_id > 0);
    c.finish_drawing(&win, None, seq);
    assert!(rig.shell.effects().iter().any(|e| matches!(e, Effect::SyncFinished { window, seq: s } if *window == wid(&win) && *s == seq)));
    // a relayout reports the sync id only while one is pending
    let rl = c.relayout(&win, None, -1, -1, view_visibility::VISIBLE, 0, 5, seq).unwrap();
    assert_eq!(rl.result.unwrap().sync_seq_id, -1);
}

#[test]
fn layout_params_conversion_keeps_what_the_window_manager_reads() {
    use rbabi_window::insets::{insets_source_id, InsetsFrameProvider};
    let tok = dummy_binder("tok");
    let mut a = rbabi_window::layout_params::LayoutParams::new();
    a.type_ = rbwm::consts::wtype::TYPE_APPLICATION_PANEL;
    a.flags = 0x0100_0200;
    a.private_flags = 4;
    a.soft_input_mode = 0x10;
    a.gravity = 0x50;
    a.x = 3;
    a.y = -4;
    a.width = 500;
    a.height = -2;
    a.alpha = 0.5;
    a.format = -3;
    a.token = Some(tok.clone());
    a.package_name = Some("p.q".into());
    a.title = rbabi_window::layout_params::CharSequence::text("T");
    a.layout_in_display_cutout_mode = 3;
    a.fit_insets_types = insets_type::STATUS_BARS;
    a.fit_insets_sides = 5;
    a.surface_insets = [1, 2, 3, 4];
    a.system_ui_visibility = 1;
    a.subtree_system_ui_visibility = 2;
    a.insets_behavior = 2;
    a.insets_appearance = 8;
    a.hide_timeout_milliseconds = 1234;
    a.provided_insets = Some(vec![Some(InsetsFrameProvider::new(insets_source_id(0, 2, insets_type::NAVIGATION_BARS)))]);
    let w = rbsvc_window::convert::layout_params(&a);
    assert_eq!((w.type_, w.flags, w.private_flags, w.soft_input_mode, w.gravity), (1000, 0x0100_0200, 4, 0x10, 0x50));
    assert_eq!((w.x, w.y, w.width, w.height, w.alpha, w.format), (3, -4, 500, -2, 0.5, -3));
    assert_eq!(w.token, Some(tid(&tok)));
    assert_eq!((w.package_name.as_str(), w.title.as_str()), ("p.q", "T"));
    assert_eq!((w.fit_insets_types, w.fit_insets_sides, w.layout_in_display_cutout_mode), (itype::STATUS_BARS, 5, 3));
    assert_eq!(w.surface_insets, Rect::new(1, 2, 3, 4));
    assert_eq!(w.system_ui_visibility, 3);
    assert_eq!((w.insets_behavior, w.insets_appearance, w.hide_timeout_ms), (2, 8, 1234));
    let p = w.provided_insets.unwrap();
    assert_eq!((p[0].type_, p[0].index), (itype::NAVIGATION_BARS, 2));
    // the window-context token stands in when attrs.token is null
    let mut b = a.clone();
    b.token = None;
    b.window_context_token = Some(tok.clone());
    assert_eq!(rbsvc_window::convert::layout_params(&b).token, Some(tid(&tok)));
}

// ---- dead peers --------------------------------------------------------------------------------------

/// A callback binder whose process is gone: every call fails with DEAD_OBJECT.
struct DeadPeer(&'static str);
impl rbbinder::Remotable for DeadPeer {
    fn descriptor(&self) -> String {
        self.0.into()
    }
    fn on_transact(&self, _c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32) -> i32 {
        DEAD_OBJECT
    }
}

#[test]
fn dead_object_from_an_iwindow_cleans_up_the_whole_session() {
    let rig = Rig::new().with_bars();
    let t1 = rig.fullscreen_task(10, APP_UID);
    let t2 = rig.fullscreen_task(11, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (alive, _fa) = FakeWindow::new();
    let dead = SpIBinder::Local(std::sync::Arc::new(DeadPeer("android.view.IWindow")));
    assert!(c.add(&alive, &c.activity_attrs(&t1, "alive"), 0, 0).unwrap().code >= 0);
    assert!(c.add(&dead, &c.activity_attrs(&t2, "dead"), 0, 0).unwrap().code >= 0);
    assert_eq!(rig.svc.tracked_window_count(), 2);
    // the first relayout makes the server call `resized` on the dead window: DEAD_OBJECT
    let _ = c.relayout(&dead, Some(&c.activity_attrs(&t2, "dead")), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    assert!(rig.svc.session_ids().is_empty(), "the session of a dead process is gone");
    assert_eq!(rig.svc.tracked_window_count(), 0);
    assert_eq!(rig.input.registered_count(), 0);
    assert!(rig.svc.read_wm(|wm| wm.live_layers().is_empty() && wm.window_count() == 0));
    let calls = rig.surfaces.calls();
    assert_eq!(calls.iter().filter(|c| matches!(c, SurfaceCall::Create { .. })).count(), calls.iter().filter(|c| matches!(c, SurfaceCall::Destroy { .. })).count());
}

#[test]
fn dead_object_from_a_display_callback_unregisters_it() {
    let rig = Rig::new();
    let dead = SpIBinder::Local(std::sync::Arc::new(DeadPeer("android.hardware.display.IDisplayManagerCallback")));
    app(|| rig.dm_proxy().register_callback_with_event_mask(&dead, devent::LEGACY_REGISTER_MASK)).unwrap();
    assert_eq!(rig.svc.read_wm(|wm| wm.display_manager().callback_count()), 1);
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 1).unwrap());
    assert_eq!(rig.svc.read_wm(|wm| wm.display_manager().callback_count()), 0);
    // the pid may register again afterwards
    let (cb, rec) = display_callback();
    app(|| rig.dm_proxy().register_callback_with_event_mask(&cb, devent::LEGACY_REGISTER_MASK)).unwrap();
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 2).unwrap());
    assert_eq!(rec.calls().len(), 1);
}


// ---- typed Bitmap / OverlayProperties / Configuration mappings --------------------------------------------------------------------

/// `screenshotWallpaper` and `snapshotTaskForRecents` return `Bitmap` (nullable): `READ_FRAME_BUFFER` or a SecurityException with
/// the real message; a permitted caller gets null (no wallpaper window / no task snapshot in rbwm). Wire: `[0][0]` = no
/// exception, null typed object.
#[test]
fn bitmap_returning_methods_check_read_frame_buffer_then_answer_null() {
    let rig = Rig::new();
    let wm = rig.wm_proxy();
    let e = app(|| wm.screenshot_wallpaper()).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SECURITY));
    assert!(format!("{e}").contains("Requires READ_FRAME_BUFFER permission"), "{e}");
    assert_eq!(app(|| wm.snapshot_task_for_recents(1)).unwrap_err().exception_code(), Some(EX_SECURITY));
    // the system server's own process and permission holders pass
    assert!(sys(|| wm.screenshot_wallpaper()).unwrap().is_none());
    assert!(sys(|| wm.snapshot_task_for_recents(1)).unwrap().is_none());
    // raw bytes: header 0, typed-object marker 0
    let b = rig.svc.window_manager_binder();
    let words = |code: u32, arg: Option<i32>| {
        let mut p = Parcel::new();
        p.write_interface_token("android.view.IWindowManager");
        if let Some(a) = arg {
            p.write_i32(a);
        }
        read_words(&sys(|| b.transact(code, &p, 0)).unwrap().data().to_vec())
    };
    assert_eq!(words(rbifaces::r#gen::android::view::i_window_manager::transactions::SCREENSHOT_WALLPAPER, None), vec![0, 0]);
    assert_eq!(words(rbifaces::r#gen::android::view::i_window_manager::transactions::SNAPSHOT_TASK_FOR_RECENTS, Some(1)), vec![0, 0]);
}

/// `getOverlaySupport`: `[0 no exception][1 typed][1 Java OverlayProperties non-null][AIDL struct: size, combinations[1 element],
/// supportMixedColorSpaces, lutProperties = null]`, byte for byte from `OverlayProperties.aidl` (android.gui) + `OverlayProperties.java`.
#[test]
fn overlay_support_bytes_follow_the_aidl_structure() {
    let rig = Rig::new();
    let dm = rig.dm_proxy();
    assert_eq!(app(|| dm.get_overlay_support()).unwrap(), OverlayProperties::default_device());
    let b = rig.svc.display_manager_binder();
    let mut p = Parcel::new();
    p.write_interface_token("android.hardware.display.IDisplayManager");
    let code = rbifaces::r#gen::android::hardware::display::i_display_manager::transactions::GET_OVERLAY_SUPPORT;
    let w = read_words(&app(|| b.transact(code, &p, 0)).unwrap().data().to_vec());
    let (bt709, srgb, full) = (1 << 16, 2 << 22, 1 << 27);
    assert_eq!(
        w,
        vec![
            0, 1, 1, // no exception, typed object, OverlayProperties.writeToParcel's "native object present"
            56, // the structured parcelable's size, including this word
            1,  // combinations.length
            1,  // element present
            36, // SupportedBufferCombinations size
            1, 1, // pixelFormats = {RGBA_8888}
            1, bt709, // standards
            1, srgb, // transfers
            1, full, // ranges
            1,  // supportMixedColorSpaces
            -1, // lutProperties: null array
        ]
    );
}

/// The generated `WindowRelayoutResult<Configuration>`: a relayout reply parses back into real `Configuration`s (the three of
/// `MergedConfiguration`), with the task window's override a delta and global == merged.
#[test]
fn relayout_result_carries_real_configurations() {
    let rig = Rig::new();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    c.add(&win, &attrs, 0, 0).unwrap();
    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 2, 0).unwrap();
    let r = rl.result.unwrap();
    let m: &rbabi_window::relayout::MergedConfiguration<rbabi_app::Configuration> = &r.merged_configuration;
    assert_eq!(m.global.density_dpi, 420);
    assert_eq!(m.merged.density_dpi, 420);
    assert_eq!(m.global.screen_width_dp, m.merged.screen_width_dp);
    // the override is a delta: it does not repeat the display's density
    assert_ne!(m.override_.density_dpi, 420);
    // a Configuration parses back exactly from its own bytes (what `Configuration.CREATOR` reads)
    let mut p = Parcel::new();
    m.merged.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(rbabi_app::Configuration::read_from_parcel(&mut p).unwrap(), m.merged);
    assert_eq!(p.data_avail(), 0);
}

/// System UI crashed 324 times in one stage-8 run on `SecurityException: getDisplayTopology requires MANAGE_DISPLAYS`: the method has no permission
/// check and answers null while there is a single display; the brightness methods are permission gated, not denied for everybody.
#[test]
fn display_topology_is_null_for_everybody_and_gated_methods_answer_the_holders() {
    let rig = Rig::new();
    let call = |uid: u32, code: u32, write: &dyn Fn(&mut Parcel)| {
        let mut p = Parcel::new();
        p.write_interface_token("android.hardware.display.IDisplayManager");
        write(&mut p);
        p.set_data_position(0).unwrap();
        with_calling_identity(uid as i32 + 1, uid, || rig.svc.display_manager_binder().transact(code, &p, 0)).unwrap()
    };
    use rbifaces::r#gen::android::hardware::display::i_display_manager::transactions as t;
    // an ordinary app: no exception, null topology
    let mut r = call(APP_UID, t::GET_DISPLAY_TOPOLOGY, &|_| {});
    r.set_data_position(0).unwrap();
    assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
    // CONFIGURE_DISPLAY_BRIGHTNESS is not held by an app...
    let mut r = call(APP_UID, t::GET_DEFAULT_BRIGHTNESS_CONFIGURATION, &|_| {});
    r.set_data_position(0).unwrap();
    assert_eq!(r.read_i32().unwrap(), EX_SECURITY);
    // ... and the system (which holds everything) gets "no stored curve"
    let mut r = call(SYS_UID, t::GET_DEFAULT_BRIGHTNESS_CONFIGURATION, &|_| {});
    r.set_data_position(0).unwrap();
    assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
    let mut r = call(SYS_UID, t::GET_BRIGHTNESS_EVENTS, &|p| p.write_string16(Some("android")));
    r.set_data_position(0).unwrap();
    assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 1, 0));
}
