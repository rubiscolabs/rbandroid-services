//! Test doubles shared by the in-process and the real-binder tests: a fake app (client callback, editor, window),
//! a fake shell keyboard and a fake window manager. The fake app's decoding is deliberately the crate's own codec
//! in the *receiving* direction; the parcels it *sends* are written here by hand, field by field, as the Java proxy
//! would, so the server's readers are not tested against themselves.

#![allow(dead_code)]

use std::sync::{Arc, Mutex, OnceLock, Weak};

use rbabi_window::insets::ImeTrackerToken;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{FnService, Parcel, Parcelable, Remotable, SpIBinder};
use rbifaces::r#gen::com::android::internal::inputmethod::i_input_method_client as iclient;
use rbifaces::r#gen::com::android::internal::view::i_input_method_manager as imm;
use rbime::*;
use rbsvc_ime::future::{complete_future, send_result, FutureValue};
use rbsvc_ime::ic_wire;
use rbsvc_ime::parcelables::*;
use rbsvc_ime::*;

pub fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
    0
}

/// Some binder (a window token, a callback).
pub fn dummy(name: &str) -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: name.to_string(), f: noop })
}

// ------------------------------------------------------------------------------------------------
// the app's IInputMethodClient
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ClientEvent {
    BindMethod { result: i32, has_session: bool, id: Option<String>, sequence: i32 },
    StartInputResult { result: i32, has_session: bool, id: Option<String>, sequence: i32, seq: i32 },
    UnbindMethod { sequence: i32, reason: i32 },
    SetActive { active: bool, fullscreen: bool },
    SetInteractive { active: bool, fullscreen: bool },
    SetImeVisibility { visible: bool, token: Option<ImeTrackerToken> },
    ScheduleStartInputIfNecessary(bool),
    ReportFullscreenMode(bool),
    SetImeTraceEnabled(bool),
    ThrowException(String),
}

#[derive(Default)]
pub struct ClientLog {
    pub events: Mutex<Vec<ClientEvent>>,
    pub session: Mutex<Option<SpIBinder>>,
}

impl ClientLog {
    pub fn take(&self) -> Vec<ClientEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    pub fn all(&self) -> Vec<ClientEvent> {
        self.events.lock().unwrap().clone()
    }
}

pub struct ClientStub(pub Arc<ClientLog>);

impl Remotable for ClientStub {
    fn descriptor(&self) -> String {
        iclient::DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        use iclient::transactions as t;
        if !d.enforce_interface(iclient::DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        let ev = (|| -> Result<ClientEvent, StatusT> {
            Ok(match code {
                t::ON_BIND_METHOD | t::ON_START_INPUT_RESULT => {
                    assert_eq!(d.read_i32()?, 1, "typed object marker");
                    let r = read_input_bind_result(d)?;
                    if let Some(s) = &r.method {
                        *self.0.session.lock().unwrap() = Some(s.clone());
                    }
                    if code == t::ON_BIND_METHOD {
                        ClientEvent::BindMethod { result: r.result, has_session: r.method.is_some(), id: r.id, sequence: r.sequence }
                    } else {
                        ClientEvent::StartInputResult { result: r.result, has_session: r.method.is_some(), id: r.id, sequence: r.sequence, seq: d.read_i32()? }
                    }
                }
                t::ON_UNBIND_METHOD => ClientEvent::UnbindMethod { sequence: d.read_i32()?, reason: d.read_i32()? },
                t::SET_ACTIVE => ClientEvent::SetActive { active: d.read_bool()?, fullscreen: d.read_bool()? },
                t::SET_INTERACTIVE => ClientEvent::SetInteractive { active: d.read_bool()?, fullscreen: d.read_bool()? },
                t::SET_IME_VISIBILITY => {
                    let visible = d.read_bool()?;
                    let token = if d.read_i32()? != 0 { Some(ImeTrackerToken::read_from_parcel(d)?) } else { None };
                    ClientEvent::SetImeVisibility { visible, token }
                }
                t::SCHEDULE_START_INPUT_IF_NECESSARY => ClientEvent::ScheduleStartInputIfNecessary(d.read_bool()?),
                t::REPORT_FULLSCREEN_MODE => ClientEvent::ReportFullscreenMode(d.read_bool()?),
                t::SET_IME_TRACE_ENABLED => ClientEvent::SetImeTraceEnabled(d.read_bool()?),
                t::THROW_EXCEPTION_FROM_SYSTEM => ClientEvent::ThrowException(d.read_str16()?),
                _ => return Err(UNKNOWN_TRANSACTION),
            })
        })();
        match ev {
            Ok(e) => {
                self.0.events.lock().unwrap().push(e);
                OK
            }
            Err(e) => e,
        }
    }
}

// ------------------------------------------------------------------------------------------------
// the app's IRemoteInputConnection (the editor)
// ------------------------------------------------------------------------------------------------

type Responder = dyn Fn(&IcCall) -> Option<Result<FutureValue, (&'static str, &'static str)>> + Send + Sync;

pub struct EditorLog {
    pub calls: Mutex<Vec<(i32, IcCall)>>,
    pub responder: Mutex<Arc<Responder>>,
}

impl EditorLog {
    pub fn new() -> Arc<EditorLog> {
        Arc::new(EditorLog { calls: Mutex::new(Vec::new()), responder: Mutex::new(Arc::new(|_| None)) })
    }
    pub fn respond_with(&self, f: impl Fn(&IcCall) -> Option<Result<FutureValue, (&'static str, &'static str)>> + Send + Sync + 'static) {
        *self.responder.lock().unwrap() = Arc::new(f);
    }
    pub fn take(&self) -> Vec<(i32, IcCall)> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

pub struct EditorStub(pub Arc<EditorLog>);

impl Remotable for EditorStub {
    fn descriptor(&self) -> String {
        ic_wire::DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        let dec = match ic_wire::decode(code, d) {
            Ok(x) => x,
            Err(e) => return e,
        };
        self.0.calls.lock().unwrap().push((dec.session_id, dec.call.clone()));
        let responder = self.0.responder.lock().unwrap().clone();
        match dec.reply {
            Some(ic_wire::Reply::Future(b)) => {
                if let Some(ans) = responder(&dec.call) {
                    let _ = complete_future(&b, ans);
                }
            }
            Some(ic_wire::Reply::Receiver(b)) => {
                if responder(&dec.call).is_some() {
                    let _ = send_result(&b, 1, None);
                }
            }
            None => {}
        }
        OK
    }
}

// ------------------------------------------------------------------------------------------------
// the shell keyboard
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    Ime(ImeEffect),
    Result(RequestId, IcResult),
    Status { vis: i32, back: i32, switcher: bool },
    ShowPicker(usize),
    HidePicker,
    Changed(String),
    ListUpdated,
}

/// Records everything; with `auto` it behaves like a keyboard: connects when bound, reports its window when
/// shown / hidden.
pub struct FakeShell {
    pub events: Mutex<Vec<ShellEvent>>,
    pub svc: OnceLock<Weak<ImeSvc>>,
    pub auto: bool,
    pub height: i32,
    pub token: Mutex<Option<ImeToken>>,
    pub input: Mutex<Option<InputToken>>,
}

impl FakeShell {
    pub fn new(auto: bool) -> Arc<FakeShell> {
        Arc::new(FakeShell {
            events: Mutex::new(Vec::new()),
            svc: OnceLock::new(),
            auto,
            height: 800,
            token: Mutex::new(None),
            input: Mutex::new(None),
        })
    }
    pub fn attach(&self, svc: &Arc<ImeSvc>) {
        let _ = self.svc.set(Arc::downgrade(svc));
    }
    fn svc(&self) -> Option<Arc<ImeSvc>> {
        self.svc.get().and_then(|w| w.upgrade())
    }
    pub fn take(&self) -> Vec<ShellEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    pub fn ime_effects(&self) -> Vec<ImeEffect> {
        self.events.lock().unwrap().iter().filter_map(|e| if let ShellEvent::Ime(i) = e { Some(i.clone()) } else { None }).collect()
    }
    pub fn input_token(&self) -> InputToken {
        self.input.lock().unwrap().expect("a StartInput reached the shell")
    }
    pub fn ime_token(&self) -> ImeToken {
        self.token.lock().unwrap().expect("a Bind reached the shell")
    }
}

impl ShellKeyboard for FakeShell {
    fn on_ime_effect(&self, e: &ImeEffect) {
        if let ImeEffect::InputConnectionResult { request, result } = e {
            return self.input_connection_result(*request, result);
        }
        self.events.lock().unwrap().push(ShellEvent::Ime(e.clone()));
        match e {
            ImeEffect::Bind { token, .. } => {
                *self.token.lock().unwrap() = Some(*token);
                if self.auto {
                    if let Some(s) = self.svc() {
                        s.ime_connected(*token);
                    }
                }
            }
            ImeEffect::StartInput { input_token, .. } => {
                *self.input.lock().unwrap() = Some(*input_token);
            }
            ImeEffect::Show { .. } if self.auto => {
                let tok = *self.token.lock().unwrap();
                if let (Some(s), Some(t)) = (self.svc(), tok) {
                    let _ = s.ime_window_visible(t, self.height);
                }
            }
            ImeEffect::Hide { .. } if self.auto => {
                let tok = *self.token.lock().unwrap();
                if let (Some(s), Some(t)) = (self.svc(), tok) {
                    let _ = s.ime_window_hidden(t);
                }
            }
            _ => {}
        }
    }
    fn input_connection_result(&self, request: RequestId, result: &IcResult) {
        self.events.lock().unwrap().push(ShellEvent::Result(request, result.clone()));
    }
    fn ime_window_status(&self, _d: DisplayId, vis: i32, back: i32, switcher: bool) {
        self.events.lock().unwrap().push(ShellEvent::Status { vis, back, switcher });
    }
    fn show_input_method_picker(&self, _d: DisplayId, _u: UserId, items: &[PickerItem], _s: &str, _i: i32) {
        self.events.lock().unwrap().push(ShellEvent::ShowPicker(items.len()));
    }
    fn hide_input_method_picker(&self, _d: DisplayId) {
        self.events.lock().unwrap().push(ShellEvent::HidePicker);
    }
    fn input_method_changed(&self, id: &str) {
        self.events.lock().unwrap().push(ShellEvent::Changed(id.to_string()));
    }
    fn input_method_list_updated(&self, _u: UserId) {
        self.events.lock().unwrap().push(ShellEvent::ListUpdated);
    }
}

// ------------------------------------------------------------------------------------------------
// the window manager
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum WmEvent {
    Insets { display: DisplayId, height: i32, visible: bool },
    Target(WindowToken),
    Toggle { show: bool },
    AddToken(ImeToken),
    RemoveToken(ImeToken),
    DismissOnBack(bool),
}

#[derive(Default)]
pub struct FakeWm {
    pub events: Mutex<Vec<WmEvent>>,
}

impl FakeWm {
    pub fn take(&self) -> Vec<WmEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl WmBridge for FakeWm {
    fn set_ime_insets(&self, display: DisplayId, height: i32, visible: bool) {
        self.events.lock().unwrap().push(WmEvent::Insets { display, height, visible });
    }
    fn update_ime_target_window(&self, window: WindowToken) {
        self.events.lock().unwrap().push(WmEvent::Target(window));
    }
    fn ime_toggle_requested(&self, show: bool, _f: Option<WindowToken>, _r: Option<WindowToken>, _d: DisplayId) {
        self.events.lock().unwrap().push(WmEvent::Toggle { show });
    }
    fn add_ime_window_token(&self, token: ImeToken, _d: DisplayId) {
        self.events.lock().unwrap().push(WmEvent::AddToken(token));
    }
    fn remove_ime_window_token(&self, token: ImeToken, _d: DisplayId) {
        self.events.lock().unwrap().push(WmEvent::RemoveToken(token));
    }
    fn set_dismiss_ime_on_back_key_pressed(&self, dismiss: bool) {
        self.events.lock().unwrap().push(WmEvent::DismissOnBack(dismiss));
    }
}

// ------------------------------------------------------------------------------------------------
// the world
// ------------------------------------------------------------------------------------------------

pub struct World {
    pub svc: Arc<ImeSvc>,
    pub sched: Arc<ManualScheduler>,
    pub shell: Arc<FakeShell>,
    pub wm: Arc<FakeWm>,
    pub tokens: Arc<DefaultWindowTokens>,
}

pub fn world(perms: Arc<dyn PermissionChecker>, auto_shell: bool) -> World {
    let sched = ManualScheduler::new();
    let tokens = Arc::new(DefaultWindowTokens::new());
    let shell = FakeShell::new(auto_shell);
    let wm = Arc::new(FakeWm::default());
    let mut hooks = Hooks::new(sched.clone());
    hooks.perms = perms;
    hooks.tokens = tokens.clone();
    hooks.shell = Some(shell.clone());
    hooks.wm = Some(wm.clone());
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    shell.attach(&svc);
    svc.system_ready();
    World { svc, sched, shell, wm, tokens }
}

/// One app process: its client callback, its editor and its window.
pub struct App {
    pub uid: u32,
    pub pid: i32,
    pub client: SpIBinder,
    pub client_log: Arc<ClientLog>,
    pub editor: SpIBinder,
    pub editor_log: Arc<EditorLog>,
    pub window: SpIBinder,
}

impl App {
    pub fn new(uid: u32, pid: i32) -> App {
        let client_log = Arc::new(ClientLog::default());
        let editor_log = EditorLog::new();
        App {
            uid,
            pid,
            client: SpIBinder::new_local(ClientStub(client_log.clone())),
            client_log,
            editor: SpIBinder::new_local(EditorStub(editor_log.clone())),
            editor_log,
            window: dummy("android.view.IWindow"),
        }
    }
    /// Runs `f` as a call coming from this app's process.
    pub fn call<R>(&self, f: impl FnOnce() -> R) -> R {
        rbbinder::with_calling_identity(self.pid, self.uid, f)
    }
}

// ------------------------------------------------------------------------------------------------
// what the app's InputMethodManager sends for startInputOrWindowGainedFocus (IInputMethodManager.aidl, field by field)
// ------------------------------------------------------------------------------------------------

pub struct StartArgs {
    pub reason: StartInputReason,
    pub window: bool,
    pub start_input_flags: i32,
    pub soft_input_mode: i32,
    pub window_flags: i32,
    pub editor: Option<WireEditorInfo>,
    pub with_connection: bool,
    pub requested_visible: bool,
    pub seq: i32,
}

impl StartArgs {
    pub fn text_field(package: &str) -> StartArgs {
        StartArgs {
            reason: StartInputReason::WindowFocusGain,
            window: true,
            start_input_flags: start_input_flags::VIEW_HAS_FOCUS | start_input_flags::IS_TEXT_EDITOR | start_input_flags::WINDOW_GAINED_FOCUS,
            soft_input_mode: soft_input::STATE_UNSPECIFIED | soft_input::ADJUST_RESIZE,
            window_flags: 0,
            editor: Some(WireEditorInfo { input_type: 1, package_name: Some(package.to_string()), ..Default::default() }),
            with_connection: true,
            requested_visible: false,
            seq: 1,
        }
    }
}

pub fn start_input_request(app: &App, a: &StartArgs) -> Parcel {
    let mut d = Parcel::new();
    d.write_interface_token(imm::DESCRIPTOR);
    d.write_i32(a.reason as i32);
    d.write_strong_binder(Some(&app.client));
    d.write_strong_binder(if a.window { Some(&app.window) } else { None });
    d.write_i32(a.start_input_flags);
    d.write_i32(a.soft_input_mode);
    d.write_i32(a.window_flags);
    match &a.editor {
        Some(e) => {
            d.write_i32(1);
            e.write(&mut d);
        }
        None => d.write_i32(0),
    }
    d.write_strong_binder(if a.with_connection { Some(&app.editor) } else { None });
    d.write_strong_binder(None); // IRemoteAccessibilityInputConnection
    d.write_strong_binder(None); // IRemoteComputerControlInputConnection
    d.write_i32(35); // unverifiedTargetSdkVersion
    d.write_i32(USER_CURRENT);
    d.write_i32(1); // imeBackCallbackReceiver: typed object holding a ResultReceiver binder
    d.write_strong_binder(Some(&dummy("com.android.internal.os.IResultReceiver")));
    d.write_bool(a.requested_visible);
    d.write_i32(a.seq);
    d
}

/// The app's `IInputMethodManagerGlobalInvoker.startInputOrWindowGainedFocus`.
pub fn start_input(mgr: &SpIBinder, app: &App, a: &StartArgs) -> rbbinder::Result<()> {
    let d = start_input_request(app, a);
    let mut r = app.call(|| mgr.transact(imm::transactions::START_INPUT_OR_WINDOW_GAINED_FOCUS, &d, 0)).map_err(rbbinder::Status::Transport)?;
    rbbinder::Status::read_header(&mut r)
}

pub fn w(token: &DefaultWindowTokens, b: &SpIBinder) -> WindowToken {
    use rbsvc_ime::WindowTokens;
    token.window_token(b)
}

pub fn expect_exception(r: rbbinder::Result<()>, code: i32) {
    match r {
        Err(rbbinder::Status::Exception { code: c, .. }) => assert_eq!(c, code),
        other => panic!("expected exception {code}, got {other:?}"),
    }
}
