#![allow(dead_code)]
//! Shared fixtures: a rig (service + recording fakes), a fake app (client) that speaks the wire
//! the way `ViewRootImpl` does, and fake callbacks (`IWindow`, display callback, rotation watcher,
//! back callback) that decode what the server sends them with rbabi-window's readers.

use std::sync::{Arc, Mutex};

use rbabi_app::Configuration;
use rbabi_window::insets::{ImeTrackerToken, InsetsSourceControlArray, InsetsState};
use rbabi_window::layout_params::{CharSequence, LayoutParams};
use rbabi_window::relayout::WindowRelayoutResult;
use rbabi_window::session::view_visibility;
use rbabi_window::sf::{JavaTransaction, LayerStateFlags};
use rbabi_window::surface::{InputChannel, SurfaceControl};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::status::OK;
use rbbinder::{with_calling_identity, Parcel, Parcelable, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::hardware::display::i_display_manager::DisplayManagerProxy;
use rbifaces::r#gen::android::view::i_window_manager::{IWindowManager, WindowManagerProxy};
use rbifaces::r#gen::android::view::i_window_session::{IWindowSession, WindowSessionProxy};
use rbsvc_window::fakes::*;
use rbsvc_window::*;
use rbwm::consts::{flag, wtype};
use rbwm::{AppTokenInfo, DisplaySpec, Rect, TaskInfo, TokenId};

pub const W: i32 = 1080;
pub const H: i32 = 2340;
pub const APP_UID: u32 = 10100;
pub const APP_PID: i32 = 4242;
pub const SYS_UID: u32 = 1000;
pub const SYS_PID: i32 = 777;

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- the rig -------------------------------------------------------------------------------

pub struct Rig {
    pub svc: WindowService,
    pub surfaces: Arc<FakeSurfaceProvider>,
    pub shell: Arc<RecordingShell>,
    pub input: Arc<RecordingInput>,
    pub callers: Arc<StaticCallers>,
    pub ime: Arc<Mutex<FakeIme>>,
}

impl Rig {
    /// A plain 1080x2340 @ 420 dpi phone, no bars yet.
    pub fn new() -> Rig {
        Rig::with_display(DisplaySpec::builtin(W, H, 420), true)
    }

    pub fn with_display(spec: DisplaySpec, auto_toast: bool) -> Rig {
        let surfaces = FakeSurfaceProvider::new();
        let shell = RecordingShell::new();
        let input = RecordingInput::new();
        let callers = StaticCallers::new();
        let ime = Arc::new(Mutex::new(FakeIme::default()));
        let mut deps = Deps::new(callers.clone(), shell.clone(), input.clone(), surfaces.clone(), spec);
        deps.ime = Some(ime.clone());
        deps.auto_toast_timeout = auto_toast;
        Rig { svc: WindowService::new(deps), surfaces, shell, input, callers, ime }
    }

    /// Status bar 88 px and a 56 px gesture handle, as the shell reports them.
    pub fn with_bars(self) -> Rig {
        self.svc.with_wm(|wm| {
            wm.set_system_bar(0, rbwm::SystemBarKind::Status, Some(Rect::new(0, 0, W, 88)), true);
            wm.set_system_bar(0, rbwm::SystemBarKind::Navigation, Some(Rect::new(0, H - 56, W, H)), true);
        });
        self
    }

    /// A fullscreen task with one visible activity; returns its token binder.
    pub fn fullscreen_task(&self, task: i32, uid: u32) -> SpIBinder {
        let tok = dummy_binder("android.os.Binder");
        let t = rbsvc_window::binder_id::token_id(&tok);
        self.svc.with_wm(|wm| {
            wm.set_task(TaskInfo::fullscreen(task, 0, Rect::new(0, 0, W, H))).unwrap();
            wm.add_app_token(t, AppTokenInfo::new(task, "com.example.app", uid as i32)).unwrap();
            wm.set_app_visibility(t, true);
        });
        tok
    }

    pub fn wm_proxy(&self) -> WindowManagerProxy {
        WindowManagerProxy::new(self.svc.window_manager_binder())
    }

    pub fn dm_proxy(&self) -> DisplayManagerProxy {
        DisplayManagerProxy::new(self.svc.display_manager_binder())
    }
}

/// `TokenId` of a binder.
pub fn tid(b: &SpIBinder) -> TokenId {
    rbsvc_window::binder_id::token_id(b)
}

pub fn wid(b: &SpIBinder) -> rbwm::WindowId {
    rbsvc_window::binder_id::window_id(b)
}

// ---- fake callbacks ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum WinCall {
    Resized { layout: WindowRelayoutResult<Configuration>, report_draw: bool, force_layout: bool, display_id: i32, sync_with_buffers: bool, drag_resizing: bool },
    InsetsControlChanged { state: InsetsState, controls: InsetsSourceControlArray },
    ShowInsets(i32, Option<ImeTrackerToken>),
    HideInsets(i32, Option<ImeTrackerToken>),
    Moved(i32, i32),
    AppVisibility(bool, i32),
    CloseSystemDialogs(String),
    KeyboardShortcuts(i32),
}

/// An `IWindow` as `ViewRootImpl.W` would receive the calls (decoded with rbabi readers, real
/// `Configuration`).
pub struct FakeWindow {
    pub calls: Mutex<Vec<WinCall>>,
    /// The raw request parcel of every call, with its transaction code and flags.
    pub raw: Mutex<Vec<(u32, u32, Vec<u8>)>>,
}

impl FakeWindow {
    pub fn new() -> (SpIBinder, Arc<FakeWindow>) {
        let w = Arc::new(FakeWindow { calls: Mutex::new(vec![]), raw: Mutex::new(vec![]) });
        (SpIBinder::Local(w.clone()), w)
    }
    pub fn calls(&self) -> Vec<WinCall> {
        lock(&self.calls).clone()
    }
    pub fn take(&self) -> Vec<WinCall> {
        std::mem::take(&mut *lock(&self.calls))
    }
    pub fn raw(&self) -> Vec<(u32, u32, Vec<u8>)> {
        lock(&self.raw).clone()
    }
    pub fn resized(&self) -> Vec<WinCall> {
        self.calls().into_iter().filter(|c| matches!(c, WinCall::Resized { .. })).collect()
    }
}

impl Remotable for FakeWindow {
    fn descriptor(&self) -> String {
        "android.view.IWindow".into()
    }
    fn on_transact(&self, code: u32, d: &mut Parcel, _r: &mut Parcel, flags: u32) -> StatusT {
        assert!(flags & rbbinder::FLAG_ONEWAY != 0, "IWindow calls are oneway (code {code})");
        lock(&self.raw).push((code, flags, d.data().to_vec()));
        assert!(d.enforce_interface("android.view.IWindow"), "interface token of IWindow call {code}");
        let call = (|| -> rbbinder::PResult<WinCall> {
            Ok(match code {
                2 => {
                    let layout = read_typed_object::<WindowRelayoutResult<Configuration>>(d)?.expect("layout");
                    WinCall::Resized { layout, report_draw: d.read_bool()?, force_layout: d.read_bool()?, display_id: d.read_i32()?, sync_with_buffers: d.read_bool()?, drag_resizing: d.read_bool()? }
                }
                3 => WinCall::InsetsControlChanged {
                    state: read_typed_object::<InsetsState>(d)?.expect("state"),
                    controls: read_typed_object::<InsetsSourceControlArray>(d)?.expect("controls"),
                },
                4 => WinCall::ShowInsets(d.read_i32()?, read_typed_object::<ImeTrackerToken>(d)?),
                5 => WinCall::HideInsets(d.read_i32()?, read_typed_object::<ImeTrackerToken>(d)?),
                6 => WinCall::Moved(d.read_i32()?, d.read_i32()?),
                7 => WinCall::AppVisibility(d.read_bool()?, d.read_i32()?),
                9 => WinCall::CloseSystemDialogs(d.read_str16()?),
                14 => {
                    let _receiver = d.read_strong_binder()?;
                    WinCall::KeyboardShortcuts(d.read_i32()?)
                }
                c => panic!("unexpected IWindow transaction {c}"),
            })
        })();
        match call {
            Ok(c) => {
                assert_eq!(d.data_avail(), 0, "trailing bytes in IWindow call {code}");
                lock(&self.calls).push(c);
                OK
            }
            Err(s) => panic!("IWindow call {code} did not decode: {s}"),
        }
    }
}

/// A simple recorder of `i32`/`f32`/pair callbacks (display callback, rotation watcher, session
/// callback, back callback).
pub struct Recorder {
    descriptor: &'static str,
    pub calls: Mutex<Vec<(u32, Vec<i64>)>>,
}

impl Recorder {
    pub fn new(descriptor: &'static str) -> (SpIBinder, Arc<Recorder>) {
        let r = Arc::new(Recorder { descriptor, calls: Mutex::new(vec![]) });
        (SpIBinder::Local(r.clone()), r)
    }
    pub fn calls(&self) -> Vec<(u32, Vec<i64>)> {
        lock(&self.calls).clone()
    }
}

impl Remotable for Recorder {
    fn descriptor(&self) -> String {
        self.descriptor.into()
    }
    fn on_transact(&self, code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        assert!(d.enforce_interface(self.descriptor));
        let mut args = vec![];
        while d.data_avail() >= 4 {
            args.push(d.read_i32().unwrap() as i64);
        }
        lock(&self.calls).push((code, args));
        OK
    }
}

pub fn display_callback() -> (SpIBinder, Arc<Recorder>) {
    Recorder::new("android.hardware.display.IDisplayManagerCallback")
}
pub fn rotation_watcher() -> (SpIBinder, Arc<Recorder>) {
    Recorder::new("android.view.IRotationWatcher")
}
pub fn session_callback() -> (SpIBinder, Arc<Recorder>) {
    Recorder::new("android.view.IWindowSessionCallback")
}
pub fn back_callback() -> (SpIBinder, Arc<Recorder>) {
    Recorder::new("android.window.IOnBackInvokedCallback")
}

// ---- the fake app --------------------------------------------------------------------------

pub struct AddReply {
    pub code: i32,
    pub channel: InputChannel,
    pub result: WindowRelayoutResult<Configuration>,
    pub raw: Vec<u8>,
}

pub struct RelayoutReply {
    pub code: i32,
    pub result: Option<WindowRelayoutResult<Configuration>>,
    pub surface: SurfaceControl,
    pub raw: Vec<u8>,
}

/// One app process: its identity, its `IWindowSession` and helpers speaking the wire the way the
/// framework does (`ViewRootImpl.setView` / `relayoutWindow` / `reportDrawFinished`).
pub struct Client {
    pub uid: u32,
    pub pid: i32,
    pub session: SpIBinder,
    pub session_proxy: WindowSessionProxy,
    pub callback: SpIBinder,
    pub callback_calls: Arc<Recorder>,
}

impl Client {
    pub fn connect(rig: &Rig, uid: u32, pid: i32) -> Client {
        Client::connect_binder(&rig.svc.window_manager_binder(), uid, pid)
    }

    /// `WindowManagerGlobal.getWindowSession()` against any `IWindowManager` binder (a local
    /// object in-process, a proxy over a real binder device).
    pub fn connect_binder(wm: &SpIBinder, uid: u32, pid: i32) -> Client {
        let (cb, rec) = session_callback();
        let session = with_calling_identity(pid, uid, || WindowManagerProxy::new(wm.clone()).open_session(&cb)).expect("openSession");
        Client { uid, pid, session_proxy: WindowSessionProxy::new(session.clone()), session, callback: cb, callback_calls: rec }
    }

    pub fn as_me<R>(&self, f: impl FnOnce() -> R) -> R {
        with_calling_identity(self.pid, self.uid, f)
    }

    /// The `LayoutParams` of a plain activity window (`PhoneWindow`: layout in screen + inset decor).
    pub fn activity_attrs(&self, token: &SpIBinder, title: &str) -> LayoutParams {
        let mut a = LayoutParams::new();
        a.type_ = wtype::TYPE_BASE_APPLICATION;
        a.token = Some(token.clone());
        a.package_name = Some("com.example.app".into());
        a.title = CharSequence::text(title);
        a.flags |= flag::LAYOUT_IN_SCREEN | flag::LAYOUT_INSET_DECOR;
        a.fit_insets_types = 0;
        a.fit_insets_sides = 0;
        a
    }

    fn call(&self, code: u32, p: &Parcel) -> Result<Parcel, Status> {
        let r = self.as_me(|| self.session.transact(code, p, 0)).map_err(Status::Transport)?;
        Ok(r)
    }

    fn request(&self) -> Parcel {
        let mut p = Parcel::new();
        p.write_interface_token("android.view.IWindowSession");
        p
    }

    /// `addToDisplayAsUser(window, attrs, vis, displayId, userId, requestedVisibleTypes, out, out)`.
    pub fn add(&self, window: &SpIBinder, attrs: &LayoutParams, display: i32, requested_types: i32) -> Result<AddReply, Status> {
        let mut p = self.request();
        p.write_strong_binder(Some(window));
        write_typed_object(&mut p, Some(attrs));
        p.write_i32(view_visibility::VISIBLE);
        p.write_i32(display);
        p.write_i32((self.uid / 100_000) as i32);
        p.write_i32(requested_types);
        let mut r = self.call(2, &p)?;
        let raw = r.data().to_vec();
        Status::read_header(&mut r)?;
        let code = r.read_i32().map_err(Status::Transport)?;
        let channel = read_typed_object::<InputChannel>(&mut r).map_err(Status::Transport)?.expect("channel");
        let result = read_typed_object::<WindowRelayoutResult<Configuration>>(&mut r).map_err(Status::Transport)?.expect("result");
        assert_eq!(r.data_avail(), 0, "trailing bytes in the addToDisplayAsUser reply");
        Ok(AddReply { code, channel, result, raw })
    }

    /// `relayout(window, attrs?, w, h, vis, flags, seq, lastSyncSeqId, out result, out surface)`.
    #[allow(clippy::too_many_arguments)]
    pub fn relayout(&self, window: &SpIBinder, attrs: Option<&LayoutParams>, w: i32, h: i32, vis: i32, flags: i32, seq: i32, last_sync: i32) -> Result<RelayoutReply, Status> {
        let mut p = self.request();
        p.write_strong_binder(Some(window));
        write_typed_object(&mut p, attrs);
        for v in [w, h, vis, flags, seq, last_sync] {
            p.write_i32(v);
        }
        let mut r = self.call(5, &p)?;
        let raw = r.data().to_vec();
        Status::read_header(&mut r)?;
        let code = r.read_i32().map_err(Status::Transport)?;
        let result = read_typed_object::<WindowRelayoutResult<Configuration>>(&mut r).map_err(Status::Transport)?;
        let surface = read_typed_object::<SurfaceControl>(&mut r).map_err(Status::Transport)?.expect("surface");
        assert_eq!(r.data_avail(), 0, "trailing bytes in the relayout reply");
        Ok(RelayoutReply { code, result, surface, raw })
    }

    /// `finishDrawing(window, @nullable Transaction, seq)` (oneway).
    pub fn finish_drawing(&self, window: &SpIBinder, tx: Option<&JavaTransaction>, seq: i32) {
        let mut p = self.request();
        p.write_strong_binder(Some(window));
        match tx {
            None => p.write_i32(0),
            Some(t) => {
                p.write_i32(1); // AIDL marker
                t.write(&mut p, &LayerStateFlags::RELEASE);
            }
        }
        p.write_i32(seq);
        let r = self.as_me(|| self.session.transact(9, &p, rbbinder::FLAG_ONEWAY)).expect("finishDrawing");
        assert_eq!(r.data_size(), 0);
    }

    pub fn remove(&self, window: &SpIBinder) {
        self.as_me(|| self.session_proxy.remove(window)).expect("remove");
    }

    /// The whole `setView` + first traversal: add, relayout, finishDrawing. Returns the surface.
    pub fn show(&self, window: &SpIBinder, attrs: &LayoutParams) -> (AddReply, RelayoutReply) {
        let add = self.add(window, attrs, 0, 0x1f7).unwrap();
        assert!(add.code >= 0, "add failed {}", add.code);
        let rl = self.relayout(window, Some(attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
        self.finish_drawing(window, None, 0);
        (add, rl)
    }
}

pub fn read_words(raw: &[u8]) -> Vec<i32> {
    raw.chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

pub fn status_parcel_exception(mut r: Parcel) -> Option<i32> {
    r.rewind();
    Status::read_header(&mut r).err().and_then(|e| e.exception_code())
}

pub fn assert_config_blob_roundtrips<C: Parcelable + std::fmt::Debug + PartialEq>(c: &C) {
    let mut p = Parcel::new();
    c.write_to_parcel(&mut p);
    p.rewind();
    assert_eq!(&C::read_from_parcel(&mut p).unwrap(), c);
}

pub fn words(p: &Parcel) -> Vec<i32> {
    read_words(p.data())
}

/// 4-byte words of one strong binder in this rbbinder (24-byte flat object + stability word).
pub fn binder_words() -> usize {
    let mut p = Parcel::new();
    p.write_strong_binder(None);
    p.data_size() / 4
}

/// Compares two byte vectors word by word and reports the first difference with its context.
#[track_caller]
pub fn assert_bytes_eq(actual: &[u8], expected: &[u8], what: &str) {
    if actual == expected {
        return;
    }
    let (a, e) = (read_words(&actual[..actual.len() / 4 * 4]), read_words(&expected[..expected.len() / 4 * 4]));
    let i = (0..a.len().max(e.len())).find(|&i| a.get(i) != e.get(i)).unwrap_or(0);
    let ctx = |w: &Vec<i32>| w[i.saturating_sub(6)..(i + 6).min(w.len())].to_vec();
    panic!("{what}: first difference at word {i} (actual {} words, expected {} words)\n actual   ...{:?}\n expected ...{:?}", a.len(), e.len(), ctx(&a), ctx(&e));
}
