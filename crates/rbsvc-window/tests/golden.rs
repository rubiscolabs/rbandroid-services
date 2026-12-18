//! Exact bytes of the replies (and of the oneway requests to apps) this crate writes, checked
//! against rbabi-window's own writers (which are golden-tested against the AOSP sources there) and
//! against hand-written word vectors.

mod common;
use common::*;

use rbabi_app::Configuration;
use rbabi_window::display::{DisplayAddress, DisplayInfo, OverlayProperties};
use rbabi_window::insets::{insets_type, InsetsSourceControlArray, InsetsState as WInsetsState};
use rbabi_window::relayout::{ConfigBlob, MergedConfiguration, WindowRelayoutResult};
use rbabi_window::session::{self as wire, view_visibility};
use rbabi_window::surface::SurfaceControl;
use rbifaces::r#gen::android::view::i_window_manager::IWindowManager;
use rbsvc_window::fakes::dummy_binder;
use rbbinder::parcelable::write_typed_object;
use rbbinder::{with_calling_identity, Parcel, Parcelable, SpIBinder, Status};
use rbwm::consts::itype;
use rbwm::Rect;

fn app<R>(f: impl FnOnce() -> R) -> R {
    with_calling_identity(APP_PID, APP_UID, f)
}

fn call(b: &SpIBinder, descriptor: &str, code: u32, args: impl FnOnce(&mut Parcel)) -> Vec<u8> {
    let mut p = Parcel::new();
    p.write_interface_token(descriptor);
    args(&mut p);
    app(|| b.transact(code, &p, 0)).unwrap().data().to_vec()
}

fn blob_of(c: &Configuration) -> ConfigBlob {
    let mut p = Parcel::new();
    c.write_to_parcel(&mut p);
    ConfigBlob(p.data().to_vec())
}

fn bytes(f: impl FnOnce(&mut Parcel)) -> Vec<u8> {
    let mut p = Parcel::new();
    f(&mut p);
    p.data().to_vec()
}

const WM: &str = "android.view.IWindowManager";
const DM: &str = "android.hardware.display.IDisplayManager";
const WS: &str = "android.view.IWindowSession";

#[test]
fn open_session_reply_is_zero_plus_the_session_binder() {
    let rig = Rig::new();
    let (cb, _) = session_callback();
    let got = {
        let mut p = Parcel::new();
        p.write_interface_token(WM);
        p.write_strong_binder(Some(&cb));
        let r = app(|| rig.svc.window_manager_binder().transact(4, &p, 0)).unwrap();
        r
    };
    let mut r = got;
    let bytes_got = r.data().to_vec();
    r.rewind();
    Status::read_header(&mut r).unwrap();
    let session = r.read_strong_binder().unwrap().unwrap();
    assert_eq!(bytes_got, bytes(|p| wire::write_open_session_reply(p, &session)));
    assert_eq!(read_words(&bytes_got)[0], 0);
    assert_eq!(session.interface_descriptor().unwrap(), WS);
}

#[test]
fn add_to_display_reply_bytes() {
    let rig = Rig::new(); // no bars, no cutout
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    let add = c.add(&win, &attrs, 0, 0x1f7).unwrap();

    // [0 no exception][result][typed InputChannel][typed WindowRelayoutResult]
    let default_cfg = blob_of(&Configuration::default());
    let mut expected = WindowRelayoutResult::<ConfigBlob>::default();
    expected.merged_configuration = MergedConfiguration { global: default_cfg.clone(), override_: default_cfg.clone(), merged: default_cfg };
    expected.insets_state.display_frame = rbabi_base::Rect::new(0, 0, W, H);
    expected.insets_state.rounded_corner_frame = add.result.insets_state.rounded_corner_frame; // see below
    expected.sync_seq_id = -1;
    expected.active_controls = Some(InsetsSourceControlArray::default());
    assert_eq!(add.result.frames.compat_scale, 1.0);
    // the only source of a display with no bars: the invalid, hidden IME source (id 3, FLAG_INVALID)
    let mut ime = rbabi_window::insets::InsetsSource::new(3, insets_type::IME);
    ime.flags = rbabi_window::insets::insets_source_flags::INVALID;
    assert_eq!(add.result.insets_state.sources, vec![ime.clone()]);
    expected.insets_state.sources = vec![ime];
    expected.insets_state.seq = add.result.insets_state.seq;
    expected.insets_state.privacy_indicator_bounds = add.result.insets_state.privacy_indicator_bounds.clone();
    // Android's default display shape (no config_mainDisplayShape): the display's rectangle, rotation 0
    expected.insets_state.display_shape = Some(rbabi_window::insets::DisplayShape { spec: format!("M0,0 L{W},0 L{W},{H} L0,{H} Z"), display_width: W, display_height: H, physical_pixel_display_size_ratio: 1.0, rotation: 0, offset_x: 0, offset_y: 0, scale: 1.0 });
    assert_eq!(add.result.insets_state.display_shape, expected.insets_state.display_shape);

    // the channel is `[1][size][name][1][0][fd][token]`: skip it by its own size
    let mut r = Parcel::from_bytes(add.raw.clone());
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), add.code);
    assert_eq!(r.read_i32().unwrap(), 1, "typed-object marker of the InputChannel");
    let pos = r.data_position();
    assert_eq!(r.read_i32().unwrap(), 1, "InputChannel is initialised");
    let size = r.read_i32().unwrap() as usize;
    let name = format!("{:x} Main", wid(&win).0);
    let name_words = read_words(&bytes(|p| p.write_str16(&name))).len();
    assert_eq!(size, 4 * (1 + name_words + 1 + 1 + 6 + binder_words()));
    r.set_data_position(pos + 4 + size).unwrap();
    let tail = add.raw[r.data_position()..].to_vec();
    assert_bytes_eq(&tail, &bytes(|p| write_typed_object(p, Some(&expected))), "typed WindowRelayoutResult");
    // and the head
    assert_eq!(&add.raw[..12], &bytes(|p| {
        p.write_no_exception();
        p.write_i32(add.code);
        p.write_i32(1);
    })[..]);
}

#[test]
fn relayout_reply_bytes() {
    let rig = Rig::new();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    // unknown window: [0][0][null result][typed empty SurfaceControl]
    let unknown = c.relayout(&win, None, 1, 1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    assert_eq!(read_words(&unknown.raw), vec![0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(unknown.raw, bytes(|p| wire::write_relayout_reply::<ConfigBlob>(p, 0, None, &SurfaceControl::empty())));

    assert!(c.add(&win, &attrs, 0, 0).unwrap().code >= 0);
    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 2, 0).unwrap();
    let res = rl.result.as_ref().unwrap();
    // independent expectation of the whole result
    let full = Rect::new(0, 0, W, H);
    let r = |x: Rect| rbabi_base::Rect::new(x.left, x.top, x.right, x.bottom);
    let mut expected = WindowRelayoutResult::<ConfigBlob>::default();
    expected.frames.frame = r(full);
    expected.frames.display_frame = r(full);
    expected.frames.parent_frame = r(full);
    expected.frames.seq = res.frames.seq;
    expected.sync_seq_id = res.sync_seq_id;
    expected.insets_state = {
        let mut s = WInsetsState::default();
        s.display_frame = r(full);
        s.rounded_corner_frame = res.insets_state.rounded_corner_frame;
        s.seq = res.insets_state.seq;
        let mut ime = rbabi_window::insets::InsetsSource::new(3, insets_type::IME);
        ime.flags = rbabi_window::insets::insets_source_flags::INVALID;
        s.sources = vec![ime];
        s.display_shape = Some(rbabi_window::insets::DisplayShape { spec: format!("M0,0 L{W},0 L{W},{H} L0,{H} Z"), display_width: W, display_height: H, physical_pixel_display_size_ratio: 1.0, rotation: 0, offset_x: 0, offset_y: 0, scale: 1.0 });
        s
    };
    expected.active_controls = Some(InsetsSourceControlArray::default());
    // configurations: global / merged are the full display configuration, the override of the task window
    assert_eq!(res.merged_configuration.global.density_dpi, 420);
    assert_eq!(res.merged_configuration.global.screen_width_dp, 411);
    assert_eq!(res.merged_configuration.global.screen_height_dp, 891);
    assert_eq!(res.merged_configuration.global.smallest_screen_width_dp, 411);
    assert_eq!(res.merged_configuration.global.orientation, rbabi_app::ORIENTATION_PORTRAIT);
    assert_eq!(res.merged_configuration.global.touchscreen, rbabi_app::TOUCHSCREEN_FINGER);
    assert_eq!(res.merged_configuration.global.locale_list.0, "en-US");
    assert_eq!(res.merged_configuration.global.window_configuration.bounds, r(full));
    assert_eq!(res.merged_configuration.global.window_configuration.windowing_mode, rbabi_app::WINDOWING_MODE_FULLSCREEN);
    assert_eq!(res.merged_configuration.override_.font_scale, 0.0);
    assert_eq!(res.merged_configuration.override_.density_dpi, 0);
    assert_eq!(res.merged_configuration.override_.window_configuration.bounds, r(full));
    assert_eq!(res.merged_configuration.override_.window_configuration.app_bounds, Some(r(full)));
    assert_eq!(res.merged_configuration.merged.density_dpi, 420);
    assert_eq!(res.merged_configuration.merged.font_scale, 1.0);
    // re-serialising what was parsed reproduces the reply byte for byte (stable encoding)
    let mc = &res.merged_configuration;
    expected.merged_configuration = MergedConfiguration { global: blob_of(&mc.global), override_: blob_of(&mc.override_), merged: blob_of(&mc.merged) };
    assert_bytes_eq(&rl.raw, &bytes(|p| wire::write_relayout_reply(p, rl.code, Some(&expected), &rl.surface)), "relayout reply");
    // the whole-result golden words: frames first, then three configurations
    let w = read_words(&rl.raw);
    assert_eq!(&w[..4], &[0, 3, 1, 0], "no exception, FIRST_TIME|SURFACE_CHANGED, typed result, frame.left");
}

#[test]
fn display_manager_reply_bytes() {
    let rig = Rig::new().with_bars();
    let b = rig.svc.display_manager_binder();
    // constants
    assert_eq!(read_words(&call(&b, DM, 43, |_| {})), vec![0, 0], "getPreferredWideGamutColorSpaceId");
    assert_eq!(read_words(&call(&b, DM, 2, |p| p.write_bool(false))), vec![0, 1, 0], "getDisplayIds");
    assert_eq!(read_words(&call(&b, DM, 3, |p| {
        p.write_i32(0);
        p.write_i32(0);
    }))[0], 0);
    assert_eq!(read_words(&call(&b, DM, 26, |_| {})), vec![0, 1, W, H], "getStableDisplaySize (typed Point)");
    assert_eq!(read_words(&call(&b, DM, 17, |_| {})), vec![0, 1], "areUserDisabledHdrTypesAllowed");
    assert_eq!(read_words(&call(&b, DM, 51, |_| {})), vec![0, 0], "getSupportedHdrOutputTypes (empty int[])");
    assert_eq!(read_words(&call(&b, DM, 55, |_| {})), vec![0, 1], "getRefreshRateSwitchingType");
    assert_eq!(read_words(&call(&b, DM, 56, |p| p.write_i32(0))), vec![0, 0], "getDisplayDecorationSupport: null");
    assert_eq!(read_words(&call(&b, DM, 50, |_| {})), vec![0, 1, 1, -1], "getHdrConversionMode: passthrough");
    assert_eq!(read_words(&call(&b, DM, 49, |_| {})), vec![0, 1, 1, -1], "getHdrConversionModeSetting");
    // getOverlaySupport
    assert_eq!(call(&b, DM, 58, |_| {}), bytes(|p| {
        p.write_no_exception();
        write_typed_object(p, Some(&OverlayProperties::default_device()));
    }));
    // getWifiDisplayStatus: 10 ints and three empty String16
    let mut exp = vec![0, 1, 0, 0, 0, 0, 0, 0, 0];
    exp.extend([0, 0, 0, 0, 0, 0]);
    assert_eq!(read_words(&call(&b, DM, 14, |_| {})), exp);
    // getDisplayInfo(0): the built-in panel
    let mut e = DisplayInfo::simple(0, W, H, 420, 60.0);
    e.flags = 1 | 2 | 128;
    e.address = Some(DisplayAddress::Physical(0));
    e.unique_id = Some("local:4630946213340553089".into());
    e.display_cutout = rbabi_window::insets::CutoutParcel::Null;
    e.app_vsync_offset_nanos = 1_000_000;
    e.presentation_deadline_nanos = 15_666_667; // 1e9 / 60.0f32 - 1 ms
    e.brightness_dim = 0.05;
    e.rounded_corners = Some(rbabi_window::insets::RoundedCorners::NONE);
    e.display_shape = Some(rbabi_window::insets::DisplayShape { spec: format!("M0,0 L{W},0 L{W},{H} L0,{H} Z"), display_width: W, display_height: H, physical_pixel_display_size_ratio: 1.0, rotation: 0, offset_x: 0, offset_y: 0, scale: 1.0 });
    let want = bytes(|p| {
        p.write_no_exception();
        rbabi_window::display::write_display_info_reply_body(p, Some(&e));
    });
    assert_bytes_eq(&call(&b, DM, 1, |p| p.write_i32(0)), &want, "getDisplayInfo(0)");
}

#[test]
fn window_manager_reply_bytes() {
    let rig = Rig::new().with_bars();
    let b = rig.svc.window_manager_binder();
    assert_eq!(read_words(&call(&b, WM, 41, |_| {})), vec![0, 1.0f32.to_bits() as i32], "getCurrentAnimatorScale");
    assert_eq!(read_words(&call(&b, WM, 37, |p| p.write_i32(0))), vec![0, 1.0f32.to_bits() as i32]);
    assert_eq!(read_words(&call(&b, WM, 38, |_| {})), vec![0, 3, 0x3f80_0000u32 as i32, 0x3f80_0000u32 as i32, 0x3f80_0000u32 as i32]);
    assert_eq!(read_words(&call(&b, WM, 5, |p| p.write_i32(0))), vec![0, 1, W, H], "getInitialDisplaySize (out Point)");
    assert_eq!(read_words(&call(&b, WM, 6, |p| p.write_i32(0))), vec![0, 1, W, H]);
    assert_eq!(read_words(&call(&b, WM, 9, |p| p.write_i32(0))), vec![0, 420]);
    assert_eq!(read_words(&call(&b, WM, 10, |p| p.write_i32(0))), vec![0, 420]);
    assert_eq!(read_words(&call(&b, WM, 84, |p| p.write_i32(0))), vec![0, 1, 0, 0, 0, 0], "getStableInsets (out Rect)");
    assert_eq!(read_words(&call(&b, WM, 30, |_| {})), vec![0, 0], "isKeyguardLocked");
    assert_eq!(read_words(&call(&b, WM, 31, |p| p.write_i32(0))), vec![0, 0]);
    assert_eq!(read_words(&call(&b, WM, 44, |p| p.write_i32(0))), vec![0, 1], "isInTouchMode");
    assert_eq!(read_words(&call(&b, WM, 48, |_| {})), vec![0, 0], "getDefaultDisplayRotation");
    assert_eq!(read_words(&call(&b, WM, 53, |p| p.write_i32(0))), vec![0, 0x51]);
    assert_eq!(read_words(&call(&b, WM, 57, |_| {})), vec![0, 0], "isRotationFrozen");
    assert_eq!(read_words(&call(&b, WM, 75, |p| p.write_i32(0))), vec![0, 1], "hasNavigationBar");
    assert_eq!(read_words(&call(&b, WM, 100, |p| p.write_i32(0))), vec![0, 1], "getWindowingMode");
    assert_eq!(read_words(&call(&b, WM, 108, |p| p.write_i32(0))), vec![0, 0], "getDisplayImePolicy");
    assert_eq!(read_words(&call(&b, WM, 136, |_| {})), vec![0, 0], "getImeDisplayId");
    assert_eq!(read_words(&call(&b, WM, 125, |_| {})), vec![0, 0], "getSupportedDisplayHashAlgorithms (empty list)");
    assert_eq!(read_words(&call(&b, WM, 142, |_| {})), vec![0, 0xFF00_0000u32 as i32], "getLetterboxBackgroundColorInArgb");
    assert_eq!(read_words(&call(&b, WM, 88, |_| {})), vec![0, 1, 0], "getCurrentImeTouchRegion: typed empty Region");
    assert_eq!(read_words(&call(&b, WM, 91, |p| p.write_strong_binder(Some(&dummy_binder("l"))))), vec![0, 1, 0], "registerDisplayWindowListener: [0]");
    // the generated-unsupported ones answered by the interceptor
    assert_eq!(read_words(&call(&b, WM, 79, |_| {})), vec![0, 0], "getWindowContentFrameStats: null");
    assert_eq!(read_words(&call(&b, WM, 158, |_| {})), vec![0, 0], "transferTouchGesture: false");
    assert_eq!(read_words(&call(&b, WM, 159, |_| {})), vec![0, 0]);
    assert_eq!(read_words(&call(&b, WM, 15, |_| {})), vec![0], "void ack");
    // getWindowInsets: [0][1][InsetsState]: display frame first, then the cutout wrapper (0 = NO_CUTOUT)
    let tok = dummy_binder("t");
    let w = read_words(&call(&b, WM, 118, |p| {
        p.write_i32(0);
        p.write_strong_binder(Some(&tok));
    }));
    assert_eq!(&w[..9], &[0, 1, 0, 0, W, H, 0, 1, 0], "no exception, typed, displayFrame, cutout NO_CUTOUT (0), typed RoundedCorners = NONE (0)");
}

#[test]
fn iwindow_requests_bytes() {
    let rig = Rig::new().with_bars();
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, fw) = FakeWindow::new();
    c.show(&win, &c.activity_attrs(&tok, "Main"));
    fw.take();
    fw.raw.lock().unwrap().clear();
    // dispatchAppVisibility
    rig.svc.with_wm(|wm| wm.set_app_visibility(tid(&tok), false));
    rig.svc.with_wm(|wm| wm.set_app_visibility(tid(&tok), true));
    let raw = fw.raw();
    let vis: Vec<_> = raw.iter().filter(|r| r.0 == 7).collect();
    assert_eq!(vis.len(), 2);
    assert_eq!(vis[0].2, wire::build_dispatch_app_visibility(false, -1).data().to_vec());
    assert_eq!(vis[1].2, wire::build_dispatch_app_visibility(true, 1).data().to_vec());
    assert!(raw.iter().all(|r| r.1 & rbbinder::FLAG_ONEWAY != 0));
    // closeSystemDialogs, keyboard shortcuts request
    fw.raw.lock().unwrap().clear();
    with_calling_identity(SYS_PID, SYS_UID, || rig.wm_proxy().close_system_dialogs("recentapps")).unwrap();
    let raw = fw.raw();
    assert_eq!(raw[0].2, wire::build_close_system_dialogs("recentapps").data().to_vec());
    // resized: re-encoding what the app parsed gives the same bytes (stable wire format)
    fw.raw.lock().unwrap().clear();
    fw.take();
    rig.svc.with_wm(|wm| wm.set_task(rbwm::TaskInfo::freeform(10, 0, Rect::new(100, 200, 900, 1400))).unwrap());
    let raw = fw.raw();
    let (code, _, data) = raw.iter().find(|r| r.0 == 2).unwrap().clone();
    assert_eq!(code, 2);
    let WinCall::Resized { layout, report_draw, force_layout, display_id, sync_with_buffers, drag_resizing } = fw.resized().remove(0) else { unreachable!() };
    assert_eq!(data, wire::build_resized(&layout, report_draw, force_layout, display_id, sync_with_buffers, drag_resizing).data().to_vec());
    assert_eq!(layout.frames.compat_scale, 1.0);
    // the typed-object marker and the start of the frames
    let mut r = Parcel::from_bytes(data);
    assert!(r.enforce_interface("android.view.IWindow"));
    assert_eq!(r.read_i32().unwrap(), 1);
    assert_eq!(r.read_i32().unwrap(), 100);
    assert_eq!(r.read_i32().unwrap(), 200);
    // insetsControlChanged is `[typed InsetsState][typed Array]`
    let ime_req = itype::ALL as i32;
    c.as_me(|| {
        use rbifaces::r#gen::android::view::i_window_session::IWindowSession;
        c.session_proxy.update_requested_visible_types(&win, ime_req, None)
    })
    .unwrap();
    fw.raw.lock().unwrap().clear();
    rig.svc.set_ime_insets(0, 700, true);
    let raw = fw.raw();
    let (_, _, data) = raw.iter().find(|r| r.0 == 3).expect("insetsControlChanged").clone();
    let WinCall::InsetsControlChanged { state: st, controls: arr } = fw.calls().into_iter().find(|c| matches!(c, WinCall::InsetsControlChanged { .. })).unwrap() else { unreachable!() };
    assert_bytes_eq(&data, wire::build_insets_control_changed(&st, &arr).data(), "insetsControlChanged");
    let ime = st.sources.iter().find(|s| s.type_ == insets_type::IME).unwrap();
    assert_eq!(ime.frame, rbabi_base::Rect::new(0, H - 700, W, H));
    // showInsets / hideInsets from the system side (requestImeVisibility)
    fw.raw.lock().unwrap().clear();
    rig.svc.with_wm(|wm| wm.request_ime_visibility(0, true));
    rig.svc.with_wm(|wm| wm.request_ime_visibility(0, false));
    let raw = fw.raw();
    assert_eq!(raw.iter().find(|r| r.0 == 4).unwrap().2, wire::build_show_hide_insets(insets_type::IME, None).data().to_vec());
    assert_eq!(raw.iter().find(|r| r.0 == 5).unwrap().2, wire::build_show_hide_insets(insets_type::IME, None).data().to_vec());
}

#[test]
fn exception_replies_are_the_aidl_exception_header() {
    let rig = Rig::new();
    let b = rig.svc.window_manager_binder();
    // an app calling a signature-permission method gets a SecurityException with a message
    let t = dummy_binder("t");
    let reply = app(|| {
        let mut p = Parcel::new();
        p.write_interface_token(WM);
        p.write_i32(0); // which
        p.write_f32(0.5);
        let _ = &t;
        b.transact(39, &p, 0) // setAnimationScale: SET_ANIMATION_SCALE
    })
    .unwrap();
    let w = read_words(reply.data());
    assert_eq!(w[0], -1, "EX_SECURITY");
    // [-1][message String16][0 remote stack trace size]
    let mut r = Parcel::from_bytes(reply.data().to_vec());
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(-1));
}
