//! Marshalling of the `IWindowSession` / `IWindow` / `IWindowManager.openSession` calls: how a
//! Rust window manager *reads* the requests an app sends and *writes* the replies, and how it
//! *builds* the oneway `IWindow` callbacks it sends to the app.
//!
//! AIDL (Java backend) wire rules used (the peers are the real framework.jar proxies/stubs):
//!
//! * Request: interface token (`Parcel::write_interface_token(DESCRIPTOR)`), then the `in`/`inout`
//!   parameters in declaration order: `int` -> int32, `boolean` -> int32, `float` -> float32,
//!   `IBinder`/`IWindow` -> strong binder (null allowed), a parcelable -> int32 `1` + `writeToParcel`
//!   (or `0` for null). **`out` parameters are not in the request at all.**
//! * Reply of a non-oneway call: `writeNoException()` (an int32 `0`), the return value, then every
//!   `out` parameter in declaration order, each as `writeTypedObject` (int32 `1` + data, or `0` for
//!   null) with `PARCELABLE_WRITE_RETURN_VALUE` (which makes `SurfaceControl`/`InputChannel` release
//!   their local copy after writing: irrelevant for a Rust sender, which keeps its own handle).
//! * `oneway` calls get no reply.

use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::{BAD_VALUE, UNEXPECTED_NULL};
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::codes;
use crate::geometry::{Rect, Region};
use crate::insets::{ImeTrackerToken, InsetsSourceControlArray, InsetsState};
use crate::layout_params::LayoutParams;
use crate::relayout::WindowRelayoutResult;
use crate::surface::{InputChannel, SurfaceControl};

/// `WindowManagerGlobal.ADD_*` return codes of `addToDisplay*` (WindowManagerGlobal.java:116),
/// OR-ed with `ADD_FLAG_*` when `>= 0`.
pub mod add_result {
    pub const FLAG_IN_TOUCH_MODE: i32 = 0x1;
    pub const FLAG_APP_VISIBLE: i32 = 0x2;
    pub const OKAY: i32 = 0;
    pub const BAD_APP_TOKEN: i32 = -1;
    pub const BAD_SUBWINDOW_TOKEN: i32 = -2;
    pub const NOT_APP_TOKEN: i32 = -3;
    pub const APP_EXITING: i32 = -4;
    pub const DUPLICATE_ADD: i32 = -5;
    pub const STARTING_NOT_NEEDED: i32 = -6;
    pub const MULTIPLE_SINGLETON: i32 = -7;
    pub const PERMISSION_DENIED: i32 = -8;
    pub const INVALID_DISPLAY: i32 = -9;
    pub const INVALID_TYPE: i32 = -10;
    pub const INVALID_USER: i32 = -11;
}

/// `WindowManagerGlobal.RELAYOUT_RES_*` bits returned by `relayout` and the `flags` argument.
pub mod relayout_res {
    pub const FIRST_TIME: i32 = 1;
    pub const SURFACE_CHANGED: i32 = 1 << 1;
    pub const SURFACE_RESIZED: i32 = 1 << 2;
    pub const CANCEL_AND_REDRAW: i32 = 1 << 3;
    /// `relayout(..., flags)`: `RELAYOUT_INSETS_PENDING`.
    pub const INSETS_PENDING: i32 = 1;
}

/// `View.VISIBLE / INVISIBLE / GONE`, the `viewVisibility` arguments.
pub mod view_visibility {
    pub const VISIBLE: i32 = 0;
    pub const INVISIBLE: i32 = 4;
    pub const GONE: i32 = 8;
}

fn read_attrs(p: &mut Parcel) -> PResult<Option<LayoutParams>> {
    read_typed_object::<LayoutParams>(p)
}

/// Arguments of `addToDisplay` / `addToDisplayAsUser` / `addToDisplayWithoutInputChannel`.
#[derive(Debug, Clone)]
pub struct AddToDisplayArgs {
    /// The app's `IWindow` callback binder (its identity is the window's identity everywhere).
    pub window: Option<SpIBinder>,
    pub attrs: LayoutParams,
    pub view_visibility: i32,
    pub display_id: i32,
    /// `UserHandle.myUserId()` for `addToDisplayAsUser`; `None` for the other two (the session uid).
    pub user_id: Option<i32>,
    /// `requestedVisibleTypes` (`InsetsController.getRequestedVisibleTypes()`);
    /// `None` for `addToDisplayWithoutInputChannel` (defaults to `Type.defaultVisible()`).
    pub requested_visible_types: Option<i32>,
}

impl AddToDisplayArgs {
    /// `code` is `codes::iwindow_session::ADD_TO_DISPLAY`, `_AS_USER` or `_WITHOUT_INPUT_CHANNEL`.
    /// `p` is positioned after the interface token.
    pub fn read(code: u32, p: &mut Parcel) -> PResult<Self> {
        use codes::iwindow_session as c;
        let window = p.read_strong_binder()?;
        let attrs = read_attrs(p)?.ok_or(UNEXPECTED_NULL)?;
        let view_visibility = p.read_i32()?;
        let display_id = p.read_i32()?; // `layerStackId` in the AIDL: it is the display id
        let (user_id, requested_visible_types) = match code {
            c::ADD_TO_DISPLAY => (None, Some(p.read_i32()?)),
            c::ADD_TO_DISPLAY_AS_USER => {
                let u = p.read_i32()?;
                (Some(u), Some(p.read_i32()?))
            }
            c::ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL => (None, None),
            _ => return Err(BAD_VALUE),
        };
        Ok(AddToDisplayArgs { window, attrs, view_visibility, display_id, user_id, requested_visible_types })
    }
}

/// Reply of `addToDisplay*`: `0 (no exception)`, `int result`, `out InputChannel` (typed), `out
/// WindowRelayoutResult` (typed). `addToDisplayWithoutInputChannel` has no `InputChannel` out.
pub fn write_add_to_display_reply<C: Parcelable>(
    reply: &mut Parcel,
    result: i32,
    input_channel: Option<&InputChannel>,
    out: &WindowRelayoutResult<C>,
) {
    reply.write_no_exception();
    reply.write_i32(result);
    if let Some(ch) = input_channel {
        write_typed_object(reply, Some(ch));
    }
    write_typed_object(reply, Some(out));
}

/// Arguments of `relayout` / `relayoutAsync`.
#[derive(Debug, Clone)]
pub struct RelayoutArgs {
    pub window: Option<SpIBinder>,
    pub attrs: Option<LayoutParams>,
    pub requested_width: i32,
    pub requested_height: i32,
    pub view_visibility: i32,
    pub flags: i32,
    pub seq: i32,
    pub last_sync_seq_id: i32,
}

impl RelayoutArgs {
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(RelayoutArgs {
            window: p.read_strong_binder()?,
            attrs: read_attrs(p)?,
            requested_width: p.read_i32()?,
            requested_height: p.read_i32()?,
            view_visibility: p.read_i32()?,
            flags: p.read_i32()?,
            seq: p.read_i32()?,
            last_sync_seq_id: p.read_i32()?,
        })
    }
}

/// Reply of `relayout`: `0`, `int result` (`relayout_res::*` bits), `out @nullable WindowRelayoutResult`
/// (typed), `out SurfaceControl` (typed; write [`SurfaceControl::empty`] when the window has no
/// surface: the app treats `!isValid()` as "surface gone").
pub fn write_relayout_reply<C: Parcelable>(
    reply: &mut Parcel,
    result: i32,
    out: Option<&WindowRelayoutResult<C>>,
    surface: &SurfaceControl,
) {
    reply.write_no_exception();
    reply.write_i32(result);
    write_typed_object(reply, out);
    write_typed_object(reply, Some(surface));
}

/// Reply of `IWindowManager.openSession(IWindowSessionCallback)`: `0` + the `IWindowSession` binder.
pub fn write_open_session_reply(reply: &mut Parcel, session: &SpIBinder) {
    reply.write_no_exception();
    reply.write_strong_binder(Some(session));
}

/// `IWindowSession.finishDrawing(IWindow, @nullable Transaction, int seqId)` (oneway). The
/// transaction parcel is left unread in `p` at the position returned: see
/// `sf::JavaTransaction::read`.
pub fn read_finish_drawing_head(p: &mut Parcel) -> PResult<Option<SpIBinder>> {
    p.read_strong_binder()
}

/// `IWindowSession.setInsets(IWindow, int touchableInsets, in Rect contentInsets, in Rect visibleInsets,
/// in Region touchableRegion)` (oneway). `touchableInsets`: `TOUCHABLE_INSETS_FRAME = 0,
/// CONTENT = 1, VISIBLE = 2, REGION = 3`.
#[derive(Debug, Clone)]
pub struct SetInsetsArgs {
    pub window: Option<SpIBinder>,
    pub touchable_insets: i32,
    pub content_insets: Rect,
    pub visible_insets: Rect,
    pub touchable_region: Region,
}

impl SetInsetsArgs {
    pub fn read(p: &mut Parcel) -> PResult<Self> {
        Ok(SetInsetsArgs {
            window: p.read_strong_binder()?,
            touchable_insets: p.read_i32()?,
            content_insets: read_typed_object::<Rect>(p)?.unwrap_or_default(),
            visible_insets: read_typed_object::<Rect>(p)?.unwrap_or_default(),
            touchable_region: read_typed_object::<Region>(p)?.unwrap_or_default(),
        })
    }
}

/// `IWindowSession.updateRequestedVisibleTypes(IWindow, int, in @nullable ImeTracker.Token)` (oneway).
pub fn read_update_requested_visible_types(p: &mut Parcel) -> PResult<(Option<SpIBinder>, i32, Option<ImeTrackerToken>)> {
    Ok((p.read_strong_binder()?, p.read_i32()?, read_typed_object::<ImeTrackerToken>(p)?))
}

// ---- IWindow requests (server -> app, all oneway) ------------------------------------------------

fn iwindow_request(descriptor_only: bool) -> Parcel {
    let _ = descriptor_only;
    let mut p = Parcel::new();
    p.write_interface_token(codes::iwindow::DESCRIPTOR);
    p
}

/// `IWindow.resized(in WindowRelayoutResult layout, boolean reportDraw, boolean forceLayout,
/// int displayId, boolean syncWithBuffers, boolean dragResizing)`; transact with
/// `codes::iwindow::RESIZED` and `FLAG_ONEWAY`.
pub fn build_resized<C: Parcelable>(
    layout: &WindowRelayoutResult<C>,
    report_draw: bool,
    force_layout: bool,
    display_id: i32,
    sync_with_buffers: bool,
    drag_resizing: bool,
) -> Parcel {
    let mut p = iwindow_request(true);
    write_typed_object(&mut p, Some(layout));
    p.write_bool(report_draw);
    p.write_bool(force_layout);
    p.write_i32(display_id);
    p.write_bool(sync_with_buffers);
    p.write_bool(drag_resizing);
    p
}

/// `IWindow.insetsControlChanged(in InsetsState, in InsetsSourceControl.Array)`
/// (`codes::iwindow::INSETS_CONTROL_CHANGED`).
pub fn build_insets_control_changed(state: &InsetsState, controls: &InsetsSourceControlArray) -> Parcel {
    let mut p = iwindow_request(true);
    write_typed_object(&mut p, Some(state));
    write_typed_object(&mut p, Some(controls));
    p
}

/// `IWindow.showInsets(int types, in @nullable ImeTracker.Token)` / `hideInsets` (same layout).
pub fn build_show_hide_insets(types: i32, token: Option<&ImeTrackerToken>) -> Parcel {
    let mut p = iwindow_request(true);
    p.write_i32(types);
    write_typed_object(&mut p, token);
    p
}

/// `IWindow.moved(int newX, int newY)`.
pub fn build_moved(x: i32, y: i32) -> Parcel {
    let mut p = iwindow_request(true);
    p.write_i32(x);
    p.write_i32(y);
    p
}

/// `IWindow.dispatchAppVisibility(boolean visible, int seqId)`.
pub fn build_dispatch_app_visibility(visible: bool, seq_id: i32) -> Parcel {
    let mut p = iwindow_request(true);
    p.write_bool(visible);
    p.write_i32(seq_id);
    p
}

/// `IWindow.closeSystemDialogs(String reason)`.
pub fn build_close_system_dialogs(reason: &str) -> Parcel {
    let mut p = iwindow_request(true);
    p.write_str16(reason);
    p
}

/// `IWindow.dispatchGetNewSurface()` / `dispatchWindowShown()`: header only.
pub fn build_no_arg() -> Parcel {
    iwindow_request(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relayout::ConfigBlob;
    use crate::util::*;

    fn session_request(code: u32) -> Parcel {
        // what the Java proxy of `addToDisplay*` writes
        let mut p = Parcel::new();
        p.write_interface_token(codes::iwindow_session::DESCRIPTOR);
        p.write_strong_binder(Some(&test_binder("IWindow")));
        let mut lp = LayoutParams::new();
        lp.package_name = Some("com.x".into());
        write_typed_object(&mut p, Some(&lp));
        p.write_i32(0); // viewVisibility
        p.write_i32(0); // displayId
        if code == codes::iwindow_session::ADD_TO_DISPLAY_AS_USER {
            p.write_i32(10); // userId
        }
        if code != codes::iwindow_session::ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL {
            p.write_i32(0x1f7); // requestedVisibleTypes
        }
        p.rewind();
        assert!(p.enforce_interface(codes::iwindow_session::DESCRIPTOR));
        p
    }

    #[test]
    fn reads_add_to_display_as_user() {
        let mut p = session_request(codes::iwindow_session::ADD_TO_DISPLAY_AS_USER);
        let a = AddToDisplayArgs::read(codes::iwindow_session::ADD_TO_DISPLAY_AS_USER, &mut p).unwrap();
        assert_eq!((a.user_id, a.requested_visible_types, a.display_id), (Some(10), Some(0x1f7), 0));
        assert_eq!(a.attrs.package_name.as_deref(), Some("com.x"));
        assert_eq!(p.data_avail(), 0);
        let mut p = session_request(codes::iwindow_session::ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL);
        let a = AddToDisplayArgs::read(codes::iwindow_session::ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL, &mut p).unwrap();
        assert_eq!((a.user_id, a.requested_visible_types), (None, None));
    }

    #[test]
    fn add_to_display_reply_layout() {
        let mut out = WindowRelayoutResult::<ConfigBlob>::default();
        out.frames.compat_scale = 1.0;
        out.sync_seq_id = 1;
        let mut reply = Parcel::new();
        write_add_to_display_reply(&mut reply, add_result::FLAG_IN_TOUCH_MODE | add_result::FLAG_APP_VISIBLE, Some(&InputChannel::default()), &out);
        let w = words(&reply);
        // [0 no exception][result 3][1 marker, 0 uninitialised InputChannel][1 marker, WindowRelayoutResult...]
        assert_eq!(&w[..5], &[0, 3, 1, 0, 1]);
        // relayout result: frames (16 words) then config (empty blobs: 0 words) then insets state ...
        assert_eq!(w[5 + 15], i32::MIN); // frames.seq
    }

    #[test]
    fn relayout_request_and_reply() {
        let mut p = Parcel::new();
        p.write_interface_token(codes::iwindow_session::DESCRIPTOR);
        p.write_strong_binder(Some(&test_binder("IWindow")));
        p.write_i32(0); // attrs null
        for v in [1080, 2340, 0, 1, 7, 3] {
            p.write_i32(v);
        }
        p.rewind();
        assert!(p.enforce_interface(codes::iwindow_session::DESCRIPTOR));
        let r = RelayoutArgs::read(&mut p).unwrap();
        assert!(r.attrs.is_none());
        assert_eq!((r.requested_width, r.requested_height, r.view_visibility, r.flags, r.seq, r.last_sync_seq_id), (1080, 2340, 0, 1, 7, 3));

        let mut reply = Parcel::new();
        write_relayout_reply::<ConfigBlob>(&mut reply, relayout_res::FIRST_TIME | relayout_res::SURFACE_CHANGED, None, &SurfaceControl::empty());
        // 0, result 3, null result (0), SurfaceControl typed: 1, width 0, height 0, no native 0
        assert_eq!(words(&reply), vec![0, 3, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn iwindow_requests() {
        let p = build_moved(5, -6);
        let w = words(&p);
        assert_eq!(&w[w.len() - 2..], &[5, -6]);
        let p = build_dispatch_app_visibility(true, 9);
        let w = words(&p);
        assert_eq!(&w[w.len() - 2..], &[1, 9]);
        let p = build_show_hide_insets(8, None);
        let w = words(&p);
        assert_eq!(&w[w.len() - 2..], &[8, 0]);
        let layout = WindowRelayoutResult::<ConfigBlob>::default();
        let p = build_resized(&layout, true, false, 0, true, false);
        let w = words(&p);
        assert_eq!(&w[w.len() - 5..], &[1, 0, 0, 1, 0]); // reportDraw forceLayout displayId syncWithBuffers dragResizing
        let mut hdr = Parcel::from_bytes(p.data().to_vec());
        assert!(hdr.enforce_interface("android.view.IWindow"));
        assert_eq!(hdr.read_i32().unwrap(), 1, "WindowRelayoutResult typed-object marker");
    }

    #[test]
    fn set_insets_args() {
        let mut p = Parcel::new();
        p.write_strong_binder(Some(&test_binder("w")));
        p.write_i32(3);
        write_typed_object(&mut p, Some(&Rect::new(1, 2, 3, 4)));
        write_typed_object(&mut p, Some(&Rect::new(5, 6, 7, 8)));
        write_typed_object(&mut p, Some(&Region { rects: vec![Rect::new(0, 0, 9, 9)] }));
        p.rewind();
        let a = SetInsetsArgs::read(&mut p).unwrap();
        assert_eq!(a.touchable_insets, 3);
        assert_eq!(a.visible_insets, Rect::new(5, 6, 7, 8));
        assert_eq!(a.touchable_region.rects.len(), 1);
    }
}
