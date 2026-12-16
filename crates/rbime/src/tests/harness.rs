//! Recording fake environment + helpers shared by the scenario tests.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::*;

/// Index of the first effect matching a pattern.
macro_rules! idx {
    ($fx:expr, $pat:pat) => {
        $fx.iter().position(|e| matches!(e, $pat))
    };
}

/// Number of effects matching a pattern.
macro_rules! count {
    ($fx:expr, $pat:pat) => {
        $fx.iter().filter(|e| matches!(e, $pat)).count()
    };
}

#[derive(Default)]
pub struct EnvState {
    pub now: u64,
    /// The window that currently has input focus (as WindowManager would say).
    pub focused_window: Option<WindowToken>,
    pub window_displays: HashMap<WindowToken, DisplayId>,
    /// Owner uid of a window; when present only that uid's clients count as having its focus.
    pub window_owner: HashMap<WindowToken, i32>,
    pub restore: HashSet<WindowToken>,
    /// package -> uid
    pub packages: HashMap<String, i32>,
    pub policies: HashMap<DisplayId, DisplayImePolicy>,
    pub top_focused: DisplayId,
    pub extra_users: HashSet<UserId>,
}

#[derive(Clone)]
pub struct FakeEnv(pub Rc<RefCell<EnvState>>);

impl ImeEnv for FakeEnv {
    fn now_ms(&self) -> u64 {
        self.0.borrow().now
    }
    fn is_user_running(&self, user: UserId) -> bool {
        user == 0 || self.0.borrow().extra_users.contains(&user)
    }
    fn user_exists(&self, user: UserId) -> bool {
        user == 0 || self.0.borrow().extra_users.contains(&user)
    }
    fn has_input_method_client_focus(&self, window: WindowToken, uid: i32, _pid: i32, display: DisplayId) -> ImeClientFocus {
        let s = self.0.borrow();
        if s.focused_window != Some(window) {
            return ImeClientFocus::NotImeTargetWindow;
        }
        if s.window_owner.get(&window).map(|o| *o != uid).unwrap_or(false) {
            return ImeClientFocus::NotImeTargetWindow;
        }
        if s.window_displays.get(&window).copied().unwrap_or(0) != display {
            return ImeClientFocus::DisplayIdMismatch;
        }
        ImeClientFocus::HasImeFocus
    }
    fn should_restore_ime_visibility(&self, window: WindowToken) -> bool {
        self.0.borrow().restore.contains(&window)
    }
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool {
        self.0.borrow().packages.get(package) == Some(&uid)
    }
    fn display_ime_policy(&self, display: DisplayId) -> DisplayImePolicy {
        self.0.borrow().policies.get(&display).copied().unwrap_or(DisplayImePolicy::Local)
    }
    fn top_focused_display(&self) -> DisplayId {
        self.0.borrow().top_focused
    }
}

/// The service under test + its environment + the effect log.
pub struct T {
    pub svc: ImeService,
    pub env: Rc<RefCell<EnvState>>,
    /// Everything emitted so far (Tracker effects removed), in order.
    pub log: Vec<Effect>,
}

pub fn w(n: u64) -> WindowToken {
    WindowToken(n)
}
pub fn c(n: u64) -> ClientId {
    ClientId(n)
}

/// Uid of test client `n`.
pub fn uid_of(n: u64) -> i32 {
    10_000 + n as i32
}

impl T {
    pub fn new() -> T {
        Self::with(ImeConfig::default())
    }

    pub fn with(cfg: ImeConfig) -> T {
        let env = Rc::new(RefCell::new(EnvState::default()));
        let mut svc = ImeService::new(cfg, Box::new(FakeEnv(env.clone())));
        svc.system_ready();
        T { svc, env, log: Vec::new() }
    }

    /// Drain the outbox (without Tracker events), append to the log, return the new effects.
    pub fn fx(&mut self) -> Vec<Effect> {
        let v: Vec<Effect> = self.svc.take_effects().into_iter().filter(|e| !matches!(e, Effect::Tracker { .. })).collect();
        self.log.extend(v.iter().cloned());
        v
    }

    /// Register client `n` (uid `uid_of(n)`, pid `n`, display 0) and its package `app{n}`.
    pub fn client(&mut self, n: u64) {
        self.env.borrow_mut().packages.insert(format!("app{n}"), uid_of(n));
        self.svc.add_client(c(n), ConnectionId(1000 + n), 0, uid_of(n), n as i32).unwrap();
    }

    /// Give input focus to window `win` (WindowManager side).
    pub fn focus(&mut self, win: u64) {
        self.env.borrow_mut().focused_window = Some(w(win));
    }

    pub fn advance(&mut self, ms: u64) {
        self.env.borrow_mut().now += ms;
    }

    /// Start input for client `n` in window `win` with `mode` as softInputMode; the window is given
    /// focus first. Returns the `InputBindResult`.
    pub fn start(&mut self, s: Start) -> InputBindResult {
        self.focus(s.window);
        self.env.borrow_mut().window_owner.insert(w(s.window), uid_of(s.client));
        self.svc.start_input_or_window_gained_focus(s.args()).unwrap()
    }

    /// The `Bind` token of the most recent `ImeEffect::Bind` in the log.
    pub fn last_bind_token(&self) -> Option<ImeToken> {
        self.log.iter().rev().find_map(|e| match e {
            Effect::Ime(ImeEffect::Bind { token, .. }) => Some(*token),
            _ => None,
        })
    }

    /// The shell keyboard answers the last `Bind`.
    pub fn connect_ime(&mut self) -> Vec<Effect> {
        let t = self.last_bind_token().expect("a Bind effect");
        assert!(self.svc.ime_connected(t));
        self.fx()
    }

    /// Start input and, if the keyboard has to be brought up, connect it. Returns the first result.
    pub fn open(&mut self, s: Start) -> InputBindResult {
        let r = self.start(s);
        self.fx();
        if r.result == ResultCode::SuccessWaitingImeBinding {
            self.connect_ime();
        }
        r
    }

    pub fn input_token(&self) -> InputToken {
        self.svc.cur_input_token(0).expect("an active input")
    }

    pub fn ime_token(&self) -> ImeToken {
        self.svc.cur_ime_token(0).expect("a bound IME")
    }

    /// Ime effects of `fx`.
    pub fn imes(fx: &[Effect]) -> Vec<&ImeEffect> {
        fx.iter().filter_map(|e| if let Effect::Ime(i) = e { Some(i) } else { None }).collect()
    }

    pub fn count_show(fx: &[Effect]) -> usize {
        fx.iter().filter(|e| matches!(e, Effect::Ime(ImeEffect::Show { .. }))).count()
    }

    pub fn count_hide(fx: &[Effect]) -> usize {
        fx.iter().filter(|e| matches!(e, Effect::Ime(ImeEffect::Hide { .. }))).count()
    }

    /// `ClientSetImeVisibility` effects as (client, visible).
    pub fn vis_calls(fx: &[Effect]) -> Vec<(u64, bool)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::ClientSetImeVisibility { client, visible, .. } => Some((client.0, *visible)),
                _ => None,
            })
            .collect()
    }

    pub fn start_result(fx: &[Effect]) -> Option<InputBindResult> {
        fx.iter().find_map(|e| match e {
            Effect::ClientOnStartInputResult { result, .. } => Some(result.clone()),
            _ => None,
        })
    }

    pub fn bind_method(fx: &[Effect]) -> Option<InputBindResult> {
        fx.iter().find_map(|e| match e {
            Effect::ClientOnBindMethod { result, .. } => Some(result.clone()),
            _ => None,
        })
    }

    pub fn ic_calls(fx: &[Effect]) -> Vec<(ConnectionId, i32, IcCall, Option<RequestId>)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::CallInputConnection { connection, session_id, call, request } => {
                    Some((*connection, *session_id, call.clone(), *request))
                }
                _ => None,
            })
            .collect()
    }

    pub fn ic_results(fx: &[Effect]) -> Vec<(RequestId, IcResult)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Ime(ImeEffect::InputConnectionResult { request, result }) => Some((*request, result.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn insets(fx: &[Effect]) -> Vec<(DisplayId, i32, bool)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::SetImeInsets { display, height, visible } => Some((*display, *height, *visible)),
                _ => None,
            })
            .collect()
    }

    pub fn assert_ok(&self) {
        if let Err(e) = self.svc.check_invariants() {
            panic!("invariant violated: {e}");
        }
    }
}

/// Builder for `startInputOrWindowGainedFocus`.
#[derive(Clone)]
pub struct Start {
    pub client: u64,
    pub window: u64,
    a: StartInputArgs,
}

impl Start {
    /// Client `client` gains window focus on `window` with a focused text editor (the common
    /// `onPostWindowFocus` + `checkFocus` start): flags VIEW_HAS_FOCUS | IS_TEXT_EDITOR |
    /// INITIAL_CONNECTION | WINDOW_GAINED_FOCUS, softInputMode UNSPECIFIED, targetSdk 34.
    pub fn new(client: u64, window: u64) -> Start {
        Start {
            client,
            window,
            a: StartInputArgs {
                reason: StartInputReason::WindowFocusGain,
                client: c(client),
                window_token: Some(w(window)),
                start_input_flags: start_input_flags::VIEW_HAS_FOCUS
                    | start_input_flags::IS_TEXT_EDITOR
                    | start_input_flags::INITIAL_CONNECTION
                    | start_input_flags::WINDOW_GAINED_FOCUS,
                soft_input_mode: soft_input::STATE_UNSPECIFIED,
                window_flags: 0,
                editor_info: Some(EditorInfo::for_package(&format!("app{client}"))),
                input_connection: Some(ConnectionId(client * 10)),
                target_sdk_version: 34,
                user_id: 0,
                ime_back_callback: None,
                ime_requested_visible: false,
                start_input_seq: 1,
            },
        }
    }

    pub fn args(&self) -> StartInputArgs {
        self.a.clone()
    }
    pub fn mode(mut self, mode: i32) -> Start {
        self.a.soft_input_mode = mode;
        self
    }
    pub fn flags(mut self, f: i32) -> Start {
        self.a.start_input_flags = f;
        self
    }
    pub fn window_flags(mut self, f: i32) -> Start {
        self.a.window_flags = f;
        self
    }
    /// Window gained focus but no editor is focused (no EditorInfo, not a text editor).
    pub fn no_editor(mut self) -> Start {
        self.a.editor_info = None;
        self.a.input_connection = None;
        self.a.start_input_flags = start_input_flags::WINDOW_GAINED_FOCUS | start_input_flags::INITIAL_CONNECTION;
        self
    }
    /// A restart in the same window (no window focus change): the editor changes.
    pub fn restart(mut self) -> Start {
        self.a.reason = StartInputReason::CheckFocus;
        self.a.start_input_flags = start_input_flags::VIEW_HAS_FOCUS | start_input_flags::IS_TEXT_EDITOR;
        self
    }
    /// Keep the flags but pass no EditorInfo / connection (`startInputOrWindowGainedFocus` with only the
    /// window focus to report).
    pub fn null_editor(mut self) -> Start {
        self.a.editor_info = None;
        self.a.input_connection = None;
        self
    }
    pub fn seq(mut self, s: i32) -> Start {
        self.a.start_input_seq = s;
        self
    }
    pub fn sdk(mut self, s: i32) -> Start {
        self.a.target_sdk_version = s;
        self
    }
    pub fn requested_visible(mut self, v: bool) -> Start {
        self.a.ime_requested_visible = v;
        self
    }
    pub fn connection(mut self, id: u64) -> Start {
        self.a.input_connection = Some(ConnectionId(id));
        self
    }
    pub fn editor(mut self, e: EditorInfo) -> Start {
        self.a.editor_info = Some(e);
        self
    }
    pub fn user(mut self, u: UserId) -> Start {
        self.a.user_id = u;
        self
    }
}
