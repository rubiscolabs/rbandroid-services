//! `android.view.IWindowSession`: one per client process, tied to the uid/pid that called
//! `IWindowManager.openSession`.
//!
//! Replies follow docs/abi/android16/window.md section 1 byte for byte (see `tests/golden.rs`).
//! The methods whose AIDL types have no mapping (`finishDrawing`, `grantInputChannel`,
//! `updateInputChannel`, `grantEmbeddedWindowFocus`, `setOnBackInvokedCallbackInfo`) and the ones
//! whose `in` parcelable the framework sends as null (`relayout`, `relayoutAsync`: `attrs`) are
//! answered by [`Intercept`] handlers that parse the parcel directly.

use std::sync::Arc;

use rbabi_base::Rect;
use rbabi_window::geometry::Region;
use rbabi_window::input_message::InputSocket;
use rbabi_window::insets::ImeTrackerToken;
use rbabi_window::layout_params::LayoutParams;
use rbabi_app::Configuration;
use rbabi_window::relayout::WindowRelayoutResult;
use rbabi_window::session::{self as wire, RelayoutArgs};
use rbabi_window::sf::{JavaTransaction, LayerStateFlags};
use rbabi_window::surface::{InputChannel, SurfaceControl};
use rbbinder::binder::FnService;
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::OK;
use rbbinder::{Parcel, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::view::i_window_id::{IWindowId, WindowIdStub};
use rbifaces::r#gen::android::view::i_window_session::{self as igen, IWindowSession, WindowSessionStub};
use rbwm::consts::itype;
use rbwm::{AddWindowRequest, SessionId, SurfaceAction, WmError};

use crate::binder_id::{binder_id, window_id};
use crate::convert;
use crate::core::{default_result, lock, BackCallbackInfo, Core, EmbeddedRec, WindowRec};
use crate::deps::{InputChannelKey, InputChannelRegistration};
use crate::intercept::{ack, Intercept};

/// `WindowManager.LayoutParams.INPUT_FEATURE_NO_INPUT_CHANNEL`.
const INPUT_FEATURE_NO_INPUT_CHANNEL: i32 = 1;

pub(crate) fn wm_err(e: WmError) -> Status {
    match e {
        WmError::IllegalArgument(m) => Status::illegal_argument(m),
        WmError::IllegalState(m) => Status::illegal_state(m),
        WmError::Security(m) => Status::security(m),
    }
}

fn noop_token(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> StatusT {
    OK
}

/// A fresh `new BBinder()` for an input connection token.
fn new_token() -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: String::new(), f: noop_token as fn(u32, &mut Parcel, &mut Parcel, u32) -> StatusT })
}

/// The server side of one `IWindowSession`.
#[derive(Clone)]
pub struct SessionImpl {
    pub(crate) core: Arc<Core>,
    pub(crate) id: SessionId,
    pub(crate) uid: i32,
    pub(crate) pid: i32,
}

/// Builds the binder object of a session (the generated stub + the intercepted codes).
pub(crate) fn new_session_binder(s: SessionImpl) -> SpIBinder {
    use igen::transactions as t;
    let stub: Arc<dyn Remotable> = Arc::new(WindowSessionStub::new(s.clone()));
    let mut i = Intercept::new(igen::DESCRIPTOR, stub);
    let a = s.clone();
    i = i.on(t::RELAYOUT, Box::new(move |d, r, o| a.tx_relayout(d, r, o)));
    let a = s.clone();
    i = i.on(t::RELAYOUT_ASYNC, Box::new(move |d, r, o| a.tx_relayout_async(d, r, o)));
    let a = s.clone();
    i = i.on(t::FINISH_DRAWING, Box::new(move |d, r, o| a.tx_finish_drawing(d, r, o)));
    let a = s.clone();
    i = i.on(t::PERFORM_DRAG, Box::new(move |d, r, o| a.tx_perform_drag(d, r, o)));
    let a = s.clone();
    i = i.on(t::GRANT_INPUT_CHANNEL, Box::new(move |d, r, o| a.tx_grant_input_channel(d, r, o)));
    let a = s.clone();
    i = i.on(t::UPDATE_INPUT_CHANNEL, Box::new(move |d, r, o| a.tx_update_input_channel(d, r, o)));
    i = i.on(t::GRANT_EMBEDDED_WINDOW_FOCUS, ack());
    let a = s;
    i = i.on(t::SET_ON_BACK_INVOKED_CALLBACK_INFO, Box::new(move |d, r, o| a.tx_set_back_info(d, r, o)));
    SpIBinder::Local(Arc::new(i))
}

fn reply_status(e: Status, reply: &mut Parcel, oneway: bool) -> StatusT {
    if let Status::Transport(s) = e {
        return s;
    }
    if !oneway {
        e.write_header(reply);
    }
    OK
}

impl SessionImpl {
    fn owns(&self, w: rbwm::WindowId) -> bool {
        lock(&self.core.reg).windows.get(&w).is_some_and(|r| r.session == self.id)
    }

    // ---- addToDisplay* ---------------------------------------------------------------------

    /// Shared body of `addToDisplay`, `addToDisplayAsUser`, `addToDisplayWithoutInputChannel`.
    #[allow(clippy::too_many_arguments)]
    fn add_impl(
        &self,
        window: &SpIBinder,
        attrs: &LayoutParams,
        view_visibility: i32,
        display_id: i32,
        user_id: Option<i32>,
        requested_visible_types: Option<i32>,
        with_channel: bool,
    ) -> rbbinder::Result<(i32, InputChannel, WindowRelayoutResult<Configuration>)> {
        let core = &self.core;
        let wid = window_id(window);
        let inserted = {
            let mut r = lock(&core.reg);
            if r.windows.contains_key(&wid) {
                false
            } else {
                r.windows.insert(
                    wid,
                    WindowRec { binder: window.clone(), session: self.id, uid: self.uid, pid: self.pid, cookie: None, back: None, window_id_binder: None },
                );
                true
            }
        };
        let undo = |core: &Core| {
            if inserted {
                lock(&core.reg).windows.remove(&wid);
            }
        };
        let w_attrs = convert::layout_params(attrs);
        let req = AddWindowRequest {
            client: wid,
            attrs: w_attrs,
            view_visibility,
            display_id,
            user_id: user_id.unwrap_or(self.uid / 100_000),
            requested_visible_types: requested_visible_types.unwrap_or(itype::DEFAULT_VISIBLE as i32) as u32,
        };
        let res = core.mutate(|wm| wm.add_window(self.id, req));
        let res = match res {
            Ok(r) => r,
            Err(e) => {
                undo(core);
                core.flush();
                return Err(wm_err(e));
            }
        };
        let Some(data) = res.data.filter(|_| res.code >= 0) else {
            undo(core);
            core.flush();
            return Ok((res.code, InputChannel::default(), default_result()));
        };
        if inserted {
            let cookie = core.link_window_death(wid, window);
            let mut r = lock(&core.reg);
            match r.windows.get_mut(&wid) {
                Some(rec) => rec.cookie = cookie,
                None => {
                    // the session was killed between the add and now: nothing to watch
                    drop(r);
                    if let Some(c) = cookie {
                        let _ = window.unlink_to_death(c);
                    }
                }
            }
        }
        let mut channel = InputChannel::default();
        if with_channel && attrs.input_features & INPUT_FEATURE_NO_INPUT_CHANNEL == 0 {
            let name = format!("{:x} {}", wid.0, attrs.title.0.as_deref().unwrap_or(""));
            let key = InputChannelKey::Window(wid);
            channel = self.open_channel(key, display_id, &name)?;
            // The window may have been removed (its session killed) while the channel was
            // created: removal cleans up what it finds, so look again and clean up what it
            // could not have seen.
            if !lock(&core.reg).windows.contains_key(&wid) {
                lock(&core.reg).input_tokens.retain(|_, k| *k != key);
                core.deps.input.unregister_input_channel(key);
            }
        }
        let result = convert::add_result(&data, core.controls_wire(wid, &data.controls));
        core.flush();
        Ok((res.code, channel, result))
    }

    /// Creates the socketpair + token of an input channel, hands the server end to the
    /// dispatcher and returns the client end (`InputChannel::openInputChannelPair`).
    fn open_channel(&self, key: InputChannelKey, display: i32, name: &str) -> rbbinder::Result<InputChannel> {
        let (server, client) = InputSocket::open_pair().map_err(Status::Transport)?;
        let token = new_token();
        lock(&self.core.reg).input_tokens.insert(binder_id(&token), key);
        self.core.deps.input.register_input_channel(InputChannelRegistration {
            key,
            display,
            name: name.to_string(),
            token: token.clone(),
            server_end: server,
            owner_uid: self.uid,
            owner_pid: self.pid,
        });
        Ok(InputChannel::new(name, client.fd, token))
    }

    // ---- relayout ------------------------------------------------------------------------

    fn relayout_impl(&self, a: &RelayoutArgs, window: &SpIBinder, want_result: bool) -> rbbinder::Result<(i32, Option<WindowRelayoutResult<Configuration>>, SurfaceControl)> {
        let wid = window_id(window);
        let attrs = a.attrs.as_ref().map(convert::layout_params);
        let r = self
            .core
            .mutate(|wm| wm.relayout(self.id, wid, attrs, a.requested_width, a.requested_height, a.view_visibility, a.flags, a.seq, a.last_sync_seq_id, want_result, want_result))
            .map_err(wm_err);
        self.core.flush();
        let r = r?;
        let result = match (&r.data, want_result) {
            (Some(d), true) => Some(convert::relayout_result(d, self.core.controls_wire(wid, &d.controls))),
            _ => None,
        };
        let surface = match r.surface {
            SurfaceAction::Use(l) => self.core.layer_surface(l).unwrap_or_else(SurfaceControl::empty),
            SurfaceAction::Release | SurfaceAction::None => SurfaceControl::empty(),
        };
        Ok((r.code, result, surface))
    }

    fn tx_relayout(&self, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        let a = match RelayoutArgs::read(data) {
            Ok(a) => a,
            Err(s) => {
                eprintln!("rbsvc-window: BUG: relayout: the arguments cannot be read (status {s})");
                return s;
            }
        };
        let Some(window) = a.window.clone() else {
            return reply_status(Status::null_pointer("window is null"), reply, oneway);
        };
        match self.relayout_impl(&a, &window, true) {
            Ok((code, result, surface)) => {
                wire::write_relayout_reply(reply, code, result.as_ref(), &surface);
                OK
            }
            Err(e) => reply_status(e, reply, oneway),
        }
    }

    fn tx_relayout_async(&self, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        let a = match RelayoutArgs::read(data) {
            Ok(a) => a,
            Err(s) => return s,
        };
        let Some(window) = a.window.clone() else { return OK };
        match self.relayout_impl(&a, &window, false) {
            Ok(_) => OK,
            Err(e) => reply_status(e, reply, oneway),
        }
    }

    // ---- finishDrawing ---------------------------------------------------------------------

    /// `finishDrawing(IWindow, in SurfaceControl.Transaction, int seqId)` (oneway): the AIDL
    /// marker, `Transaction.writeToParcel` (`1` + state, or `0`), then the seq.
    fn tx_finish_drawing(&self, data: &mut Parcel, _reply: &mut Parcel, _oneway: bool) -> StatusT {
        let window = match wire::read_finish_drawing_head(data) {
            Ok(Some(w)) => w,
            Ok(None) => return OK,
            Err(s) => return s,
        };
        let marker = match data.read_i32() {
            Ok(m) => m,
            Err(s) => return s,
        };
        let mut tx: Option<JavaTransaction> = None;
        let mut seq_id = i32::MAX;
        let mut parsed = true;
        if marker != 0 {
            match JavaTransaction::read(data, &LayerStateFlags::RELEASE) {
                Ok(t) => tx = t,
                Err(e) => {
                    eprintln!("rbsvc-window: finishDrawing: unparsable transaction ({e}); completing the draw without it");
                    parsed = false;
                }
            }
        }
        if parsed {
            if let Ok(s) = data.read_i32() {
                seq_id = s;
            }
        }
        let wid = window_id(&window);
        if !self.owns(wid) {
            return OK;
        }
        let has_tx = tx.is_some();
        if let Some(t) = tx {
            lock(&self.core.reg).pending_tx.insert((wid, seq_id), t);
        }
        self.core.mutate(|wm| wm.finish_drawing(self.id, wid, seq_id, has_tx));
        self.core.flush();
        lock(&self.core.reg).pending_tx.remove(&(wid, seq_id));
        OK
    }

    // ---- embedded windows and input channels ----------------------------------------------

    fn read_typed_token(data: &mut Parcel) -> rbbinder::PResult<Option<SpIBinder>> {
        if data.read_i32()? == 0 {
            Ok(None)
        } else {
            data.read_strong_binder()
        }
    }

    /// `grantInputChannel(displayId, in SurfaceControl, IBinder clientToken, @nullable
    /// InputTransferToken host, flags, privateFlags, inputFeatures, type, IBinder windowToken,
    /// InputTransferToken embedded, String name)` -> `@nullable InputChannel`.
    fn tx_grant_input_channel(&self, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        let args = (|| -> rbbinder::PResult<_> {
            let display = data.read_i32()?;
            let _surface = read_typed_object::<SurfaceControl>(data)?;
            let client_token = data.read_strong_binder()?;
            let host = Self::read_typed_token(data)?;
            let flags = data.read_i32()?;
            let _private_flags = data.read_i32()?;
            let input_features = data.read_i32()?;
            let ty = data.read_i32()?;
            let _window_token = data.read_strong_binder()?;
            let _embedded = Self::read_typed_token(data)?;
            let name = data.read_string16()?.unwrap_or_default();
            Ok((display, client_token, host, flags, input_features, ty, name))
        })();
        let (display, client_token, host, flags, input_features, ty, name) = match args {
            Ok(v) => v,
            Err(s) => return s,
        };
        let Some(client_token) = client_token else {
            return reply_status(Status::null_pointer("clientToken is null"), reply, oneway);
        };
        let cid = binder_id(&client_token);
        let host_window = host.map(|h| window_id(&h)).filter(|w| lock(&self.core.reg).windows.contains_key(w));
        let g = self.core.mutate(|wm| wm.grant_input_channel(self.id, display, cid, host_window, flags, ty, input_features));
        self.core.flush();
        if let Err(e) = g {
            return reply_status(wm_err(e), reply, oneway);
        }
        lock(&self.core.reg).embedded.insert(cid, EmbeddedRec { session: self.id, token: client_token });
        match self.open_channel(InputChannelKey::Embedded(cid), display, &name) {
            Ok(ch) => {
                Status::write_ok(reply);
                write_typed_object(reply, Some(&ch));
                OK
            }
            Err(e) => reply_status(e, reply, oneway),
        }
    }

    /// `updateInputChannel(IBinder channelToken, @nullable InputTransferToken host, displayId,
    /// SurfaceControl, flags, privateFlags, inputFeatures, Region)` (oneway).
    fn tx_update_input_channel(&self, data: &mut Parcel, _reply: &mut Parcel, _oneway: bool) -> StatusT {
        let args = (|| -> rbbinder::PResult<_> {
            let channel = data.read_strong_binder()?;
            let _host = Self::read_typed_token(data)?;
            let display = data.read_i32()?;
            let _surface = read_typed_object::<SurfaceControl>(data)?;
            let flags = data.read_i32()?;
            let _private = data.read_i32()?;
            let features = data.read_i32()?;
            let _region = read_typed_object::<Region>(data)?;
            Ok((channel, display, flags, features))
        })();
        let (channel, display, flags, features) = match args {
            Ok(v) => v,
            Err(s) => return s,
        };
        let Some(channel) = channel else { return OK };
        let key = lock(&self.core.reg).input_tokens.get(&binder_id(&channel)).copied();
        if let Some(InputChannelKey::Embedded(c)) = key {
            self.core.mutate(|wm| wm.update_input_channel(c, display, flags, features, false));
            self.core.flush();
        }
        OK
    }

    /// `setOnBackInvokedCallbackInfo(IWindow, in OnBackInvokedCallbackInfo)` (oneway): the
    /// binder of the app's `IOnBackInvokedCallback`, priority, isAnimationCallback,
    /// overrideBehavior; `null` clears it.
    fn tx_set_back_info(&self, data: &mut Parcel, _reply: &mut Parcel, _oneway: bool) -> StatusT {
        let args = (|| -> rbbinder::PResult<_> {
            let window = data.read_strong_binder()?;
            let info = if data.read_i32()? == 0 {
                None
            } else {
                let cb = data.read_strong_binder()?;
                let priority = data.read_i32()?;
                let anim = data.read_bool()?;
                let over = data.read_i32()?;
                cb.map(|callback| BackCallbackInfo { callback, priority, is_animation_callback: anim, override_behavior: over })
            };
            Ok((window, info))
        })();
        let (window, info) = match args {
            Ok(v) => v,
            Err(s) => return s,
        };
        let Some(window) = window else { return OK };
        let wid = window_id(&window);
        if !self.owns(wid) {
            return OK;
        }
        let key = info.as_ref().map(|i| (binder_id(&i.callback), i.priority));
        if let Some(r) = lock(&self.core.reg).windows.get_mut(&wid) {
            r.back = info;
        }
        self.core.mutate(|wm| wm.set_on_back_invoked_callback_info(self.id, wid, key));
        self.core.flush();
        OK
    }

    /// `performDrag` returns the drag token, `null` when no drag could start (drag and drop is
    /// not served): `View.startDragAndDrop` then returns false.
    fn tx_perform_drag(&self, _data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        if !oneway {
            Status::write_ok(reply);
            reply.write_strong_binder(None);
        }
        OK
    }
}

// ---- the generated interface ---------------------------------------------------------------

/// `IWindowId`: `View.getWindowId()`'s focus queries.
struct WindowIdImpl {
    core: Arc<Core>,
    window: rbwm::WindowId,
}

impl IWindowId for WindowIdImpl {
    fn register_focus_observer(&self, _observer: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn unregister_focus_observer(&self, _observer: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }
    fn is_focused(&self) -> rbbinder::Result<bool> {
        Ok(self.core.read(|wm| wm.window_info(self.window).is_some_and(|i| i.has_focus)))
    }
}

impl IWindowSession for SessionImpl {
    fn add_to_display(&self, window: &SpIBinder, attrs: &LayoutParams, view_visibility: i32, layer_stack_id: i32, requested_visible_types: i32, out_input_channel: &mut InputChannel, result: &mut WindowRelayoutResult<Configuration>) -> rbbinder::Result<i32> {
        let (code, ch, res) = self.add_impl(window, attrs, view_visibility, layer_stack_id, None, Some(requested_visible_types), true)?;
        *out_input_channel = ch;
        *result = res;
        Ok(code)
    }

    fn add_to_display_as_user(&self, window: &SpIBinder, attrs: &LayoutParams, view_visibility: i32, layer_stack_id: i32, user_id: i32, requested_visible_types: i32, out_input_channel: &mut InputChannel, result: &mut WindowRelayoutResult<Configuration>) -> rbbinder::Result<i32> {
        let (code, ch, res) = self.add_impl(window, attrs, view_visibility, layer_stack_id, Some(user_id), Some(requested_visible_types), true)?;
        *out_input_channel = ch;
        *result = res;
        Ok(code)
    }

    fn add_to_display_without_input_channel(&self, window: &SpIBinder, attrs: &LayoutParams, view_visibility: i32, layer_stack_id: i32, result: &mut WindowRelayoutResult<Configuration>) -> rbbinder::Result<i32> {
        let (code, _ch, res) = self.add_impl(window, attrs, view_visibility, layer_stack_id, None, None, false)?;
        *result = res;
        Ok(code)
    }

    fn remove(&self, client_token: &SpIBinder) -> rbbinder::Result<()> {
        let id = binder_id(client_token);
        let embedded = lock(&self.core.reg).embedded.get(&id).is_some_and(|e| e.session == self.id);
        if embedded {
            self.core.mutate(|wm| wm.update_input_channel(id, 0, 0, 0, true));
        } else {
            self.core.mutate(|wm| wm.remove_window(self.id, rbwm::WindowId(id)));
        }
        self.core.flush();
        Ok(())
    }

    // `relayout` / `relayoutAsync` are served by the interceptor (null attrs); these are only
    // reachable through the typed trait (in-process callers).
    fn relayout(&self, window: &SpIBinder, attrs: &LayoutParams, requested_width: i32, requested_height: i32, view_visibility: i32, flags: i32, seq: i32, last_sync_seq_id: i32, out_relayout_result: &mut WindowRelayoutResult<Configuration>, out_surface: &mut SurfaceControl) -> rbbinder::Result<i32> {
        let a = RelayoutArgs { window: Some(window.clone()), attrs: Some(attrs.clone()), requested_width, requested_height, view_visibility, flags, seq, last_sync_seq_id };
        let (code, res, sc) = self.relayout_impl(&a, window, true)?;
        if let Some(r) = res {
            *out_relayout_result = r;
        }
        *out_surface = sc;
        Ok(code)
    }

    fn relayout_async(&self, window: &SpIBinder, attrs: &LayoutParams, requested_width: i32, requested_height: i32, view_visibility: i32, flags: i32, seq: i32, last_sync_seq_id: i32) -> rbbinder::Result<()> {
        let a = RelayoutArgs { window: Some(window.clone()), attrs: Some(attrs.clone()), requested_width, requested_height, view_visibility, flags, seq, last_sync_seq_id };
        self.relayout_impl(&a, window, false).map(|_| ())
    }

    fn out_of_memory(&self, window: &SpIBinder) -> rbbinder::Result<bool> {
        let w = window_id(window);
        Ok(self.core.mutate(|wm| wm.out_of_memory(self.id, w)))
    }

    fn set_insets(&self, window: &SpIBinder, touchable_insets: i32, content_insets: &Rect, visible_insets: &Rect, _touchable_region: &Region) -> rbbinder::Result<()> {
        let w = window_id(window);
        self.core.mutate(|wm| wm.set_insets(self.id, w, touchable_insets, convert::rect_back(content_insets), convert::rect_back(visible_insets)));
        self.core.flush();
        Ok(())
    }

    fn perform_drag(&self, _window: &SpIBinder, _flags: i32, _surface: &SurfaceControl, _touch_source: i32, _touch_device_id: i32, _touch_pointer_id: i32, _touch_x: f32, _touch_y: f32, _thumb_center_x: f32, _thumb_center_y: f32, _data: &rbabi_intent::ClipData) -> rbbinder::Result<SpIBinder> {
        // Served by the interceptor (a null token); a typed caller gets "unsupported".
        Err(Status::unsupported("IWindowSession.performDrag"))
    }

    fn drop_for_accessibility(&self, _window: &SpIBinder, _x: i32, _y: i32) -> rbbinder::Result<bool> {
        Ok(false)
    }

    fn report_drop_result(&self, window: &SpIBinder, consumed: bool) -> rbbinder::Result<()> {
        // a drop of a Linux drag (docs/core/desktop-bridges.md section 4): the app answers the `DROP` event here
        if let Some(h) = crate::DROP_RESULT_HOOK.get() {
            h(window, consumed);
        }
        Ok(())
    }

    fn cancel_drag_and_drop(&self, _drag_token: &SpIBinder, _skip_animation: bool) -> rbbinder::Result<()> {
        Ok(())
    }

    fn drag_recipient_entered(&self, _window: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }

    fn drag_recipient_exited(&self, _window: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }

    fn set_wallpaper_position(&self, _window_token: &SpIBinder, _x: f32, _y: f32, _xstep: f32, _ystep: f32) -> rbbinder::Result<()> {
        Ok(())
    }

    fn set_wallpaper_zoom_out(&self, _window_token: &SpIBinder, _scale: f32) -> rbbinder::Result<()> {
        Ok(())
    }

    fn set_should_zoom_out_wallpaper(&self, _window_token: &SpIBinder, _should_zoom: bool) -> rbbinder::Result<()> {
        Ok(())
    }

    fn set_wallpaper_display_offset(&self, _window_token: &SpIBinder, _x: i32, _y: i32) -> rbbinder::Result<()> {
        Ok(())
    }

    fn send_wallpaper_command(&self, _window: &SpIBinder, _action: &str, _x: i32, _y: i32, _z: i32, _extras: &rbabi_intent::Bundle) -> rbbinder::Result<()> {
        Ok(())
    }

    fn on_rectangle_on_screen_requested(&self, _token: &SpIBinder, _rectangle: &Rect, _source: i32) -> rbbinder::Result<()> {
        Ok(())
    }

    fn get_window_id(&self, window: &SpIBinder) -> rbbinder::Result<SpIBinder> {
        let wid = window_id(window);
        if let Some(b) = lock(&self.core.reg).windows.get(&wid).and_then(|r| r.window_id_binder.clone()) {
            return Ok(b);
        }
        let b = WindowIdStub::new(WindowIdImpl { core: self.core.clone(), window: wid }).into_binder();
        if let Some(r) = lock(&self.core.reg).windows.get_mut(&wid) {
            r.window_id_binder = Some(b.clone());
        }
        Ok(b)
    }

    fn poke_draw_lock(&self, _window: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }

    fn start_moving_task(&self, window: &SpIBinder, start_x: f32, start_y: f32) -> rbbinder::Result<bool> {
        let w = window_id(window);
        let r = self.core.mutate(|wm| wm.start_moving_task(self.id, w, start_x, start_y));
        self.core.flush();
        Ok(r)
    }

    fn finish_moving_task(&self, window: &SpIBinder) -> rbbinder::Result<()> {
        let w = window_id(window);
        self.core.mutate(|wm| wm.finish_moving_task(self.id, w));
        self.core.flush();
        Ok(())
    }

    fn update_tap_exclude_region(&self, _window: &SpIBinder, _region: &Region) -> rbbinder::Result<()> {
        Ok(())
    }

    fn update_requested_visible_types(&self, window: &SpIBinder, requested_visible_types: i32, ime_stats_token: Option<&ImeTrackerToken>) -> rbbinder::Result<()> {
        let w = window_id(window);
        let tracker = ime_stats_token.map(|t| t.id as u64);
        let r = self.core.mutate(|wm| {
            wm.set_pending_ime_tracker(tracker);
            wm.update_requested_visible_types(self.id, w, requested_visible_types as u32)
        });
        self.core.flush();
        r.map_err(wm_err)
    }

    fn update_animating_types(&self, _window: &SpIBinder, _animating_types: i32, _ime_stats_token: Option<&ImeTrackerToken>) -> rbbinder::Result<()> {
        Ok(())
    }

    fn report_system_gesture_exclusion_changed(&self, _window: &SpIBinder, _exclusion_rects: &[Rect]) -> rbbinder::Result<()> {
        Ok(())
    }

    fn report_decor_view_gesture_interception_changed(&self, _window: &SpIBinder, _intercepted: bool) -> rbbinder::Result<()> {
        Ok(())
    }

    fn report_keep_clear_areas_changed(&self, _window: &SpIBinder, _restricted: &[Rect], _unrestricted: &[Rect]) -> rbbinder::Result<()> {
        Ok(())
    }

    fn generate_display_hash(&self, _window: &SpIBinder, _bounds_in_window: &Rect, _hash_algorithm: &str, _callback: &rbabi_intent::RemoteCallback) -> rbbinder::Result<()> {
        Ok(())
    }

    fn clear_touchable_region(&self, _window: &SpIBinder) -> rbbinder::Result<()> {
        Ok(())
    }

    fn cancel_draw(&self, window: &SpIBinder, seq_id: i32) -> rbbinder::Result<bool> {
        let w = window_id(window);
        Ok(self.core.mutate(|wm| wm.cancel_draw(self.id, w, seq_id)))
    }

    fn move_focus_to_adjacent_window(&self, _from_window: &SpIBinder, _direction: i32) -> rbbinder::Result<bool> {
        Ok(false)
    }

    fn notify_ime_window_visibility_changed_from_client(&self, _window: &SpIBinder, _visible: bool, _stats_token: &ImeTrackerToken) -> rbbinder::Result<()> {
        Ok(())
    }
}
