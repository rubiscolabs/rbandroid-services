//! The core of `InputMethodManagerService`: clients, window focus, `startInput`, show/hide, binding
//! of the (shell) keyboard, sessions and client unbinding.
//!
//! Source of truth: `services/core/java/com/android/server/inputmethod/InputMethodManagerService.java`,
//! `InputMethodBindingController.java`, `ClientController.java`, `ImeVisibilityStateComputer.java`
//! (android16-qpr2-release). Method names in comments (`startInputUncheckedLocked`, ...) refer to them.
//! The IME-originated half is in `ime_ops.rs`, settings/IME list/picker in `methods.rs`.

use std::collections::{BTreeMap, HashMap};

use crate::computer::*;
use crate::effects::*;
use crate::env::ImeEnv;
use crate::methods::UserSettings;
use crate::types::*;

/// How many recent `startInput` tokens remember their target window (`mImeTargetWindowMap`).
const IME_TARGET_WINDOW_MAP_LIMIT: usize = 64;

/// Errors that Android reports as exceptions (the adapter maps them to the binder exception).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeError {
    /// `SecurityException` (e.g. duplicate `addClient` for the same uid/pid/display).
    Security(String),
    /// `IllegalArgumentException` (unknown client, unknown IME id).
    IllegalArgument(String),
    /// `IllegalStateException`.
    IllegalState(String),
    /// An IME operation named an input (editor session) that is no longer the current one. Nothing
    /// was sent to the app.
    StaleInput,
    /// An IME operation but the current input has no `IRemoteInputConnection`.
    NoActiveInput,
    /// A privileged IME operation with a token that is not the current binding's
    /// (`calledWithValidTokenLocked` failed; Android logs and ignores).
    InvalidImeToken,
}

/// Static configuration (resources, DeviceConfig and aconfig flags).
#[derive(Debug, Clone)]
pub struct ImeConfig {
    /// The IMEs known to the system. Rubisco: exactly [`InputMethodInfo::rubisco_keyboard`]; tests use more.
    pub methods: Vec<InputMethodInfo>,
    /// Selected IME for a user that has no setting yet (`resetDefaultImeLocked`).
    pub default_method_id: String,
    /// `Configuration.isLayoutSizeAtLeast(SCREENLAYOUT_SIZE_LARGE)`: auto-show without ADJUST_RESIZE.
    pub large_screen: bool,
    /// `InputMethodDeviceConfigs.shouldHideImeWhenNoEditorFocus()` (DeviceConfig default `true`).
    pub hide_ime_when_no_editor_focus: bool,
    /// `config_preventImeStartupUnlessTextEditor` (AOSP default `false`).
    pub prevent_ime_startup_unless_text_editor: bool,
    /// `config_nonPreemptibleInputMethods`.
    pub non_preemptible_methods: Vec<String>,
    /// aconfig `optimize_ime_input_target_update`. UNVERIFIED release value; `true`.
    pub optimize_ime_input_target_update: bool,
    /// aconfig `report_animating_insets_types`. UNVERIFIED release value; `true`.
    pub report_animating_insets_types: bool,
    /// `ImePlatformCompatUtils.shouldUseSetInteractiveProtocol`: use `setInteractive` (new) instead of
    /// `setActive` (legacy) on screen on/off.
    pub use_set_interactive_protocol: bool,
    /// `InputMethodNavButtonFlags` handed to the IME (`getInputMethodNavButtonFlagsLocked`). Rubisco
    /// draws no IME navigation bar: 0.
    pub nav_button_flags: i32,
    /// System locale (`SystemLocaleWrapper`), used for implicitly enabled subtypes.
    pub system_locale: String,
    pub time_to_reconnect_ms: u64,
    pub ic_request_timeout_ms: u64,
}

impl Default for ImeConfig {
    fn default() -> Self {
        let kb = InputMethodInfo::rubisco_keyboard();
        ImeConfig {
            default_method_id: kb.id.clone(),
            methods: vec![kb],
            large_screen: false,
            hide_ime_when_no_editor_focus: true,
            prevent_ime_startup_unless_text_editor: false,
            non_preemptible_methods: Vec::new(),
            optimize_ime_input_target_update: true,
            report_animating_insets_types: true,
            use_set_interactive_protocol: true,
            nav_button_flags: 0,
            system_locale: "en_US".to_string(),
            time_to_reconnect_ms: TIME_TO_RECONNECT_MS,
            ic_request_timeout_ms: IC_REQUEST_TIMEOUT_MS,
        }
    }
}

/// Arguments of `IInputMethodManager.startInputOrWindowGainedFocus`.
#[derive(Debug, Clone)]
pub struct StartInputArgs {
    pub reason: StartInputReason,
    pub client: ClientId,
    /// `null` is answered with `ERROR_NULL`.
    pub window_token: Option<WindowToken>,
    pub start_input_flags: i32,
    pub soft_input_mode: i32,
    pub window_flags: i32,
    pub editor_info: Option<EditorInfo>,
    pub input_connection: Option<ConnectionId>,
    pub target_sdk_version: i32,
    pub user_id: UserId,
    /// Opaque id of the `imeBackCallbackReceiver` `ResultReceiver` (adapter-held), forwarded to the IME.
    pub ime_back_callback: Option<u64>,
    /// The window already has the IME inset in its `requestedVisibleTypes`.
    pub ime_requested_visible: bool,
    pub start_input_seq: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct ClientState {
    pub id: ClientId,
    pub fallback_connection: ConnectionId,
    pub uid: i32,
    pub pid: i32,
    pub display: DisplayId,
    pub session: Option<SessionId>,
    pub session_requested: bool,
}

/// `InputMethodBindingController` state (minus the Android service-connection plumbing).
#[derive(Debug)]
pub(crate) struct BindingState {
    pub selected_method_id: Option<String>,
    pub current_subtype: Option<InputMethodSubtype>,
    pub cur_seq: i32,
    pub cur_id: Option<String>,
    pub has_main_connection: bool,
    pub visible_bound: bool,
    pub cur_token: Option<ImeToken>,
    pub cur_token_display: DisplayId,
    /// `mCurMethod != null`: the shell keyboard is connected and initialized.
    pub method_connected: bool,
    pub last_bind_time: u64,
    pub ime_window_vis: i32,
    pub back_disposition: i32,
    pub display_id_to_show_ime: DisplayId,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ImeBindingState {
    pub focused_window: Option<WindowToken>,
    pub soft_input_mode: i32,
    pub client: Option<ClientId>,
    pub editor_info: Option<EditorInfo>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CurInput {
    pub token: InputToken,
    /// `InputConnectionCommandHeader.mSessionId` the IME must stamp on its calls.
    pub session_id: i32,
}

#[derive(Debug)]
pub(crate) struct UserData {
    pub user: UserId,
    pub binding: BindingState,
    pub computer: ImeVisibilityStateComputer,
    pub bound_to_method: bool,
    pub ime_binding_state: ImeBindingState,
    pub cur_client: Option<ClientId>,
    pub in_fullscreen_mode: bool,
    pub cur_connection: Option<ConnectionId>,
    pub cur_ime_back_callback: Option<u64>,
    pub cur_editor_info: Option<EditorInfo>,
    pub cur_stats_token: Option<TrackerToken>,
    pub enabled_session: Option<SessionId>,
    pub cur_input: Option<CurInput>,
    pub settings: UserSettings,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingRequest {
    pub user: UserId,
    pub input_token: InputToken,
    pub issued_at: u64,
    pub method: &'static str,
}

/// The input method manager service core. One instance; all methods are synchronous and
/// deterministic; the outside world is reached through [`ImeEnv`] queries and the [`Effect`] outbox.
pub struct ImeService {
    pub(crate) cfg: ImeConfig,
    pub(crate) env: Box<dyn ImeEnv>,
    pub(crate) out: Vec<Effect>,
    pub(crate) system_ready: bool,
    pub(crate) is_interactive: bool,
    pub(crate) current_ime_user: UserId,
    pub(crate) clients: BTreeMap<ClientId, ClientState>,
    pub(crate) users: BTreeMap<UserId, UserData>,
    next_id: u64,
    pub(crate) pending: BTreeMap<RequestId, PendingRequest>,
    pub(crate) ime_target_window_map: BTreeMap<InputToken, Option<WindowToken>>,
    pub(crate) focused_window_perceptible: HashMap<WindowToken, bool>,
    pub(crate) ime_insets: BTreeMap<DisplayId, (bool, i32)>,
    pub(crate) picker: Option<(DisplayId, UserId)>,
    pub(crate) ime_trace_enabled: bool,
    pub(crate) dismiss_ime_on_back: bool,
}

impl ImeService {
    pub fn new(cfg: ImeConfig, env: Box<dyn ImeEnv>) -> ImeService {
        let mut s = ImeService {
            cfg,
            env,
            out: Vec::new(),
            system_ready: false,
            is_interactive: true,
            current_ime_user: USER_SYSTEM,
            clients: BTreeMap::new(),
            users: BTreeMap::new(),
            next_id: 0,
            pending: BTreeMap::new(),
            ime_target_window_map: BTreeMap::new(),
            focused_window_perceptible: HashMap::new(),
            ime_insets: BTreeMap::new(),
            picker: None,
            ime_trace_enabled: false,
            dismiss_ime_on_back: false,
        };
        s.ensure_user(USER_SYSTEM);
        s
    }

    // ------------------------------------------------------------------ plumbing

    /// Drain the effects produced since the last call, in order.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.out)
    }

    pub(crate) fn alloc(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// `WindowManagerInternal.setDismissImeOnBackKeyPressed` (only emitted when the value changes).
    pub(crate) fn set_dismiss_ime_on_back(&mut self, dismiss: bool) {
        if self.dismiss_ime_on_back != dismiss {
            self.dismiss_ime_on_back = dismiss;
            self.out.push(Effect::SetDismissImeOnBackKeyPressed { dismiss });
        }
    }

    pub(crate) fn push(&mut self, e: Effect) {
        self.out.push(e);
    }

    pub(crate) fn ime(&mut self, e: ImeEffect) {
        self.out.push(Effect::Ime(e));
    }

    pub(crate) fn ensure_user(&mut self, user: UserId) {
        if !self.users.contains_key(&user) {
            let settings = UserSettings::new(&self.cfg);
            let selected = Some(self.cfg.default_method_id.clone())
                .filter(|id| self.cfg.methods.iter().any(|m| &m.id == id))
                .or_else(|| self.cfg.methods.first().map(|m| m.id.clone()));
            let ud = UserData {
                user,
                binding: BindingState {
                    selected_method_id: selected,
                    current_subtype: None,
                    cur_seq: 0,
                    cur_id: None,
                    has_main_connection: false,
                    visible_bound: false,
                    cur_token: None,
                    cur_token_display: INVALID_DISPLAY,
                    method_connected: false,
                    last_bind_time: 0,
                    ime_window_vis: 0,
                    back_disposition: back_disposition::DEFAULT,
                    display_id_to_show_ime: INVALID_DISPLAY,
                },
                computer: ImeVisibilityStateComputer::new(),
                bound_to_method: false,
                ime_binding_state: ImeBindingState::default(),
                cur_client: None,
                in_fullscreen_mode: false,
                cur_connection: None,
                cur_ime_back_callback: None,
                cur_editor_info: None,
                cur_stats_token: None,
                enabled_session: None,
                cur_input: None,
                settings,
            };
            self.users.insert(user, ud);
        }
    }

    pub(crate) fn ud(&self, user: UserId) -> &UserData {
        self.users.get(&user).expect("user ensured")
    }

    pub(crate) fn udm(&mut self, user: UserId) -> &mut UserData {
        self.users.get_mut(&user).expect("user ensured")
    }

    pub(crate) fn resolve_user(&self, user: UserId) -> UserId {
        if user == USER_CURRENT { self.current_ime_user } else { user }
    }

    /// `resolveImeUserIdFromWindowLocked`.
    pub(crate) fn user_of_window(&self, window: Option<WindowToken>) -> UserId {
        for (uid, ud) in &self.users {
            if ud.computer.window_state(window).is_some() {
                return *uid;
            }
        }
        self.current_ime_user
    }

    pub(crate) fn trk(&mut self, token: Option<TrackerToken>, event: TrackerEvent) {
        if let Some(t) = token {
            self.out.push(Effect::Tracker { token: t, event });
        }
    }

    /// `createStatsTokenForFocusedClient`: a server-origin ImeTracker token.
    pub(crate) fn new_tracker(&mut self, kind: TrackerType, reason: ShowHideReason, user: UserId) -> TrackerToken {
        let t = TrackerToken(self.alloc());
        let (uid, package) = {
            let ud = self.ud(user);
            let uid = ud
                .ime_binding_state
                .client
                .and_then(|c| self.clients.get(&c))
                .map(|c| c.uid)
                .unwrap_or(-1);
            let package = ud
                .ime_binding_state
                .editor_info
                .as_ref()
                .map(|e| e.package_name.clone())
                .unwrap_or_else(|| format!("uid({uid})"));
            (uid, package)
        };
        self.push(Effect::Tracker {
            token: t,
            event: TrackerEvent::Start { kind, reason, from_user: false, package, uid },
        });
        t
    }

    // ------------------------------------------------------------------ system / settings of the service

    /// `systemRunning()`: from now on third party code may be started.
    pub fn system_ready(&mut self) {
        self.system_ready = true;
    }

    /// `InputMethodManagerInternal.setInteractive` (screen on/off) -> `handleSetInteractive`.
    pub fn set_interactive(&mut self, interactive: bool) {
        let user = self.current_ime_user;
        self.is_interactive = interactive;
        let (vis, bd) = {
            let b = &self.ud(user).binding;
            (if interactive { b.ime_window_vis } else { 0 }, b.back_disposition)
        };
        self.update_system_ui(vis, bd, user);
        let (cur, fullscreen) = {
            let ud = self.ud(user);
            (ud.cur_client, ud.in_fullscreen_mode)
        };
        let Some(client) = cur else { return };
        if self.cfg.use_set_interactive_protocol {
            self.push(Effect::ClientSetInteractive { client, interactive, fullscreen });
        } else {
            self.push(Effect::ClientSetActive { client, active: interactive, fullscreen });
        }
    }

    /// `SecureSettingsChanged(ACCESSIBILITY_SOFT_KEYBOARD_MODE)`: an accessibility service asks for no
    /// soft keyboard (`SHOW_MODE_HIDDEN`) or lifts the request.
    pub fn set_a11y_soft_keyboard_hidden(&mut self, hidden: bool) {
        let user = self.current_ime_user;
        {
            let p = &mut self.udm(user).computer.policy;
            p.a11y_requesting_no_soft_keyboard = hidden;
            if hidden {
                p.pending_a11y_requesting_hide_keyboard = true;
            }
        }
        if hidden {
            let t = self.new_tracker(TrackerType::Hide, ShowHideReason::HideSettingsOnChange, user);
            self.set_ime_visibility_on_focused_window_client(false, user, Some(t));
        } else if self.is_show_requested_for_current_window(user) {
            let t = self.new_tracker(TrackerType::Show, ShowHideReason::ShowSettingsOnChange, user);
            self.set_ime_visibility_on_focused_window_client(true, user, Some(t));
        }
    }

    /// `IInputMethodManager.isImeTraceEnabled`.
    pub fn is_ime_trace_enabled(&self) -> bool {
        self.ime_trace_enabled
    }

    /// `startImeTrace` / `stopImeTrace`: tell every client (`setImeTraceEnabled`).
    pub fn set_ime_trace_enabled(&mut self, enabled: bool) {
        self.ime_trace_enabled = enabled;
        let ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for client in ids {
            self.push(Effect::ClientSetImeTraceEnabled { client, enabled });
        }
    }

    // ------------------------------------------------------------------ clients

    /// `IInputMethodManager.addClient(client, fallbackInputConnection, selfReportedDisplayId)` with the
    /// binder's calling uid/pid. `SecurityException` when that uid/pid/display already registered
    /// (`ClientController.addClient`). The display is not validated here (checked at every interaction).
    pub fn add_client(
        &mut self,
        client: ClientId,
        fallback_connection: ConnectionId,
        display: DisplayId,
        uid: i32,
        pid: i32,
    ) -> Result<(), ImeError> {
        if self.clients.contains_key(&client) {
            return Err(ImeError::IllegalState(format!("client {client:?} already added")));
        }
        for c in self.clients.values() {
            if c.uid == uid && c.pid == pid && c.display == display {
                return Err(ImeError::Security(format!(
                    "uid={uid}/pid={pid}/displayId={display} is already registered"
                )));
            }
        }
        self.clients.insert(
            client,
            ClientState {
                id: client,
                fallback_connection,
                uid,
                pid,
                display,
                session: None,
                session_requested: false,
            },
        );
        Ok(())
    }

    pub fn has_client(&self, client: ClientId) -> bool {
        self.clients.contains_key(&client)
    }

    /// Client binder died (`ClientController.removeClientAsBinder` -> `onClientRemoved`). Returns
    /// `false` when the client was not registered.
    pub fn remove_client(&mut self, client: ClientId) -> bool {
        let Some(cs) = self.clients.get(&client).cloned() else { return false };
        // clearClientSessionLocked(cs)
        self.clear_client_session(client);
        let users: Vec<UserId> = self.users.keys().copied().collect();
        for user in users {
            // onClientRemovedInternalLocked
            if self.ud(user).cur_client == Some(client) {
                let focused = self.ud(user).ime_binding_state.focused_window;
                self.hide_current_input_reason(focused, ShowHideReason::HideRemoveClient, user);
                let (bound, connected) = {
                    let ud = self.ud(user);
                    (ud.bound_to_method, ud.binding.method_connected)
                };
                if bound {
                    self.udm(user).bound_to_method = false;
                    if connected {
                        self.ime(ImeEffect::UnbindInput);
                    }
                }
                self.udm(user).cur_client = None;
                self.cancel_pending_for_user(user, crate::ic::IcFailure::Cancelled);
                self.udm(user).cur_input = None;
                self.udm(user).cur_connection = None;
            }
            // Deliberately more thorough than Android: never keep a dead client as the focused one.
            if self.ud(user).ime_binding_state.client == Some(client) {
                self.udm(user).ime_binding_state = ImeBindingState::default();
            }
        }
        let _ = cs;
        self.clients.remove(&client);
        true
    }

    // ------------------------------------------------------------------ startInputOrWindowGainedFocus

    /// `IInputMethodManager.startInputOrWindowGainedFocus(...)`.
    ///
    /// A16 made the AIDL method return `void`: the [`InputBindResult`] is delivered with
    /// `IInputMethodClient.onStartInputResult(res, startInputSeq)` ([`Effect::ClientOnStartInputResult`],
    /// emitted here) and, for a first-time bind, `onBindMethod` follows when the session exists. The result
    /// is also returned for convenience. `Err` only for what Android throws (unknown client).
    pub fn start_input_or_window_gained_focus(&mut self, a: StartInputArgs) -> Result<InputBindResult, ImeError> {
        let user = self.resolve_user(a.user_id);
        let res = self.start_input_with_result(&a, user)?;
        if self.clients.contains_key(&a.client) {
            self.push(Effect::ClientOnStartInputResult {
                client: a.client,
                result: res.clone(),
                start_input_seq: a.start_input_seq,
            });
            // For first-time client bind, onBindMethod must arrive after onStartInputResult.
            if res.result == ResultCode::SuccessWaitingImeSession {
                self.request_client_session(a.client, user);
            }
        }
        Ok(res)
    }

    fn start_input_with_result(&mut self, a: &StartInputArgs, user: UserId) -> Result<InputBindResult, ImeError> {
        let Some(window) = a.window_token else {
            return Ok(InputBindResult::null());
        };
        if !self.env.is_user_running(user) {
            return Ok(InputBindResult::invalid_user());
        }
        self.ensure_user(user);
        if !self.system_ready {
            let ud = self.ud(user);
            return Ok(InputBindResult {
                result: ResultCode::ErrorSystemNotReady,
                session: None,
                channel: None,
                id: ud.binding.selected_method_id.clone(),
                sequence: ud.binding.cur_seq,
                is_input_method_suppressing_spell_checker: false,
            });
        }
        let Some(cs) = self.clients.get(&a.client).cloned() else {
            return Err(ImeError::IllegalArgument(format!("Unknown client {:?}", a.client)));
        };
        match self.env.has_input_method_client_focus(window, cs.uid, cs.pid, cs.display) {
            ImeClientFocus::DisplayIdMismatch => return Ok(InputBindResult::error(ResultCode::ErrorDisplayIdMismatch)),
            ImeClientFocus::NotImeTargetWindow => return Ok(InputBindResult::not_ime_target_window()),
            ImeClientFocus::InvalidDisplayId => return Ok(InputBindResult::error(ResultCode::ErrorInvalidDisplayId)),
            ImeClientFocus::HasImeFocus => {}
        }
        // A background user asks for IME: hide, reject (single-user IME mode).
        if user != self.current_ime_user {
            let focused = self.ud(user).ime_binding_state.focused_window;
            self.hide_current_input_reason(focused, ShowHideReason::HideInvalidUser, user);
            return Ok(InputBindResult::invalid_user());
        }
        if let Some(ei) = &a.editor_info {
            if !self.env.package_belongs_to_uid(&ei.package_name, cs.uid) {
                return Ok(InputBindResult::error(ResultCode::ErrorInvalidPackageName));
            }
        }
        Ok(self.start_input_internal(a, window, &cs, user))
    }

    /// `startInputOrWindowGainedFocusInternalLocked`.
    fn start_input_internal(
        &mut self,
        a: &StartInputArgs,
        window: WindowToken,
        cs: &ClientState,
        user: UserId,
    ) -> InputBindResult {
        let same_window_focused = self.ud(user).ime_binding_state.focused_window == Some(window);
        let is_text_editor = a.start_input_flags & start_input_flags::IS_TEXT_EDITOR != 0;
        let by_window_gain = a.start_input_flags & start_input_flags::WINDOW_GAINED_FOCUS != 0;
        let tool_type = a.editor_info.as_ref().map(|e| e.initial_tool_type).unwrap_or(0);

        let tws = ImeTargetWindowState::new(
            a.soft_input_mode,
            a.window_flags,
            !same_window_focused,
            is_text_editor,
            by_window_gain,
            tool_type,
        );
        self.udm(user).computer.set_window_state(Some(window), tws);

        if same_window_focused && is_text_editor {
            if let Some(ei) = &a.editor_info {
                return self.start_input_unchecked(cs.id, a.input_connection, ei.clone(), a, user);
            }
            return InputBindResult::report_window_focus_only();
        }

        self.udm(user).ime_binding_state = ImeBindingState {
            focused_window: Some(window),
            soft_input_mode: a.soft_input_mode,
            client: Some(cs.id),
            editor_info: a.editor_info.clone(),
        };
        self.focused_window_perceptible.insert(window, true);

        // Start input before showing the IME, but after closing it (so the IME disappears faster).
        let mut did_start = false;
        let mut res: Option<InputBindResult> = None;
        let allow_visible = is_soft_input_mode_state_visible_allowed(a.target_sdk_version, a.start_input_flags);
        let vis_res = {
            let ctx = ComputeContext {
                env: &*self.env,
                large_screen: self.cfg.large_screen,
                hide_ime_when_no_editor_focus: self.cfg.hide_ime_when_no_editor_focus,
            };
            self.users
                .get_mut(&user)
                .expect("user")
                .computer
                .compute_state(Some(window), allow_visible, a.ime_requested_visible, &ctx)
        };
        if let Some(vr) = vis_res {
            let is_show = matches!(
                vr.reason,
                ShowHideReason::ShowRestoreImeVisibility
                    | ShowHideReason::ShowAutoEditorForwardNav
                    | ShowHideReason::ShowStateVisibleForwardNav
                    | ShowHideReason::ShowStateAlwaysVisible
            );
            if is_show {
                if let Some(ei) = &a.editor_info {
                    res = Some(self.start_input_unchecked(cs.id, a.input_connection, ei.clone(), a, user));
                    did_start = true;
                }
            }
            let kind = if is_show { TrackerType::Show } else { TrackerType::Hide };
            let t = self.new_tracker(kind, vr.reason, user);
            self.set_ime_visibility_on_focused_window_client(vr.visible, user, Some(t));
            if vr.reason == ShowHideReason::HideUnspecifiedWindow {
                // Focused display changed: unbind so the app window on the old display relayouts.
                if cs.display != self.ud(user).binding.cur_token_display {
                    self.unbind_current_method(user);
                }
            }
        }
        if !did_start {
            res = Some(match &a.editor_info {
                Some(ei) => self.start_input_unchecked(cs.id, a.input_connection, ei.clone(), a, user),
                None => InputBindResult::error(ResultCode::ErrorNullEditorInfo),
            });
        }
        res.expect("result")
    }

    /// `startInputUncheckedLocked`: bind/unbind/attach the selected IME to the focused client.
    fn start_input_unchecked(
        &mut self,
        cs_id: ClientId,
        connection: Option<ConnectionId>,
        editor_info: EditorInfo,
        a: &StartInputArgs,
        user: UserId,
    ) -> InputBindResult {
        let focused = self.ud(user).ime_binding_state.focused_window;
        if self.ud(user).computer.window_state(focused).is_none() {
            return InputBindResult::not_ime_target_window();
        }
        let cs_display = self.clients[&cs_id].display;
        // computeImeDisplayId
        let display_to_show = self.compute_ime_display_id(cs_display);
        {
            let ud = self.udm(user);
            ud.computer.set_ime_display_id(focused, display_to_show);
            ud.computer.policy.ime_hidden_by_display_policy = display_to_show == INVALID_DISPLAY;
            ud.binding.display_id_to_show_ime = display_to_show;
        }
        if self.ud(user).computer.policy.ime_hidden_by_display_policy {
            self.hide_current_input_reason(focused, ShowHideReason::HideDisplayImePolicyHide, user);
            return InputBindResult::no_ime();
        }
        let Some(selected) = self.ud(user).binding.selected_method_id.clone() else {
            return InputBindResult::no_ime();
        };
        if self.ud(user).cur_client != Some(cs_id) {
            self.prepare_client_switch(cs_id, user);
        }
        {
            // advanceSequenceNumber
            let b = &mut self.udm(user).binding;
            b.cur_seq += 1;
            if b.cur_seq <= 0 {
                b.cur_seq = 1;
            }
        }
        {
            let ud = self.udm(user);
            ud.cur_client = Some(cs_id);
            ud.cur_connection = connection;
            ud.cur_ime_back_callback = a.ime_back_callback;
            ud.cur_editor_info = Some(editor_info);
        }
        // Avoid starting the IME when it is not going to be shown.
        if self.should_prevent_ime_startup(&selected, a.start_input_flags, a.target_sdk_version, user) {
            self.invalidate_autofill_and_unbind(user);
            return InputBindResult::no_editor();
        }
        // Is the IME changing?
        let (cur_id_matches, token_display) = {
            let b = &self.ud(user).binding;
            (b.cur_id.as_deref() == Some(selected.as_str()), b.cur_token_display)
        };
        if cur_id_matches && display_to_show == token_display {
            if self.clients[&cs_id].session.is_some() {
                // Fast case: already connected to the IME with a session for this client.
                return self.attach_new_input(
                    a.reason,
                    a.start_input_flags & start_input_flags::INITIAL_CONNECTION != 0,
                    user,
                );
            }
            if let Some(r) = self.try_reuse_connection(user) {
                return r;
            }
        }
        self.unbind_current_method(user);
        self.bind_current_method(user)
    }

    fn invalidate_autofill_and_unbind(&mut self, user: UserId) {
        self.unbind_current_method(user);
    }

    fn compute_ime_display_id(&self, display: DisplayId) -> DisplayId {
        // computeImeDisplayIdForTargetInner(displayId, checker, FALLBACK_DISPLAY_ID)
        if display == DEFAULT_DISPLAY || display == INVALID_DISPLAY {
            return DEFAULT_DISPLAY;
        }
        match self.env.display_ime_policy(display) {
            DisplayImePolicy::Local => display,
            DisplayImePolicy::Hide => INVALID_DISPLAY,
            DisplayImePolicy::FallbackDisplay => DEFAULT_DISPLAY,
        }
    }

    /// `shouldPreventImeStartupLocked`.
    fn should_prevent_ime_startup(&self, selected: &str, flags: i32, target_sdk: i32, user: UserId) -> bool {
        if !self.cfg.prevent_ime_startup_unless_text_editor {
            return false;
        }
        if self.is_show_requested_for_current_window(user) {
            return false;
        }
        if is_soft_input_mode_state_visible_allowed(target_sdk, flags) {
            return false;
        }
        let Some(imi) = self.cfg.methods.iter().find(|m| m.id == selected) else { return false };
        !self.cfg.non_preemptible_methods.iter().any(|p| p == &imi.package_name)
    }

    /// `prepareClientSwitchLocked`.
    fn prepare_client_switch(&mut self, cs: ClientId, user: UserId) {
        self.unbind_current_client(UnbindReason::SwitchClient, user);
        if self.is_interactive {
            self.push(Effect::ClientSetActive { client: cs, active: true, fullscreen: false });
        }
    }

    /// `tryReuseConnectionLocked`.
    fn try_reuse_connection(&mut self, user: UserId) -> Option<InputBindResult> {
        let now = self.env.now_ms();
        let b = &self.ud(user).binding;
        if b.has_main_connection {
            if b.method_connected {
                return Some(InputBindResult::waiting(
                    ResultCode::SuccessWaitingImeSession,
                    b.cur_id.clone(),
                    b.cur_seq,
                ));
            }
            // Connected to the service but no interface yet: wait unless it took too long.
            if now.saturating_sub(b.last_bind_time) < self.cfg.time_to_reconnect_ms {
                return Some(InputBindResult::waiting(
                    ResultCode::SuccessWaitingImeBinding,
                    b.cur_id.clone(),
                    b.cur_seq,
                ));
            }
            // else: IMF_FORCE_RECONNECT_IME, fall through to a disconnect/reconnect.
        }
        None
    }

    pub(crate) fn is_show_requested_for_current_window(&self, user: UserId) -> bool {
        let ud = self.ud(user);
        ud.computer.window_state(ud.ime_binding_state.focused_window).map(|s| s.requested_ime_visible).unwrap_or(false)
    }

    // ------------------------------------------------------------------ attach / sessions

    /// `attachNewInputLocked`: the client has a session; start the editor in the IME.
    pub(crate) fn attach_new_input(&mut self, reason: StartInputReason, initial: bool, user: UserId) -> InputBindResult {
        let _ = reason;
        let cs_id = self.ud(user).cur_client.expect("attach without client");
        let cs = self.clients[&cs_id].clone();
        let session = cs.session.expect("attach without session");

        if !self.ud(user).bound_to_method {
            self.ime(ImeEffect::BindInput {
                client_uid: cs.uid,
                client_pid: cs.pid,
                fallback_connection: cs.fallback_connection,
            });
            self.udm(user).bound_to_method = true;
        }

        // A new input supersedes the old one: its in-flight requests will never be answered.
        self.cancel_pending_for_user(user, crate::ic::IcFailure::Cancelled);

        let focused = self.ud(user).ime_binding_state.focused_window;
        let input_token = InputToken(self.alloc());
        self.ime_target_window_map.insert(input_token, focused);
        // Android keeps this in a WeakHashMap keyed by the Binder; bound it instead.
        while self.ime_target_window_map.len() > IME_TARGET_WINDOW_MAP_LIMIT {
            self.ime_target_window_map.pop_first();
        }
        // Fresh RemoteInputConnectionImpl on the app side: header session id restarts at 0.
        self.udm(user).cur_input = Some(CurInput { token: input_token, session_id: 0 });
        let restarting = !initial;

        self.set_enabled_session(Some(session), user);

        let (connection, ei, back_cb, display) = {
            let ud = self.ud(user);
            (
                ud.cur_connection,
                ud.cur_editor_info.clone().unwrap_or_default(),
                ud.cur_ime_back_callback,
                ud.binding.cur_token_display,
            )
        };
        self.ime(ImeEffect::StartInput {
            input_token,
            connection,
            editor_info: ei,
            restarting,
            nav_button_flags: self.cfg.nav_button_flags,
            ime_back_callback: back_cb,
            session,
            client_uid: cs.uid,
            client_pid: cs.pid,
            display,
        });
        if self.cfg.optimize_ime_input_target_update {
            if let Some(w) = focused {
                self.push(Effect::UpdateImeTargetWindow { window: w });
            }
            self.udm(user).computer.last_ime_target_window = focused;
        }
        if self.is_show_requested_for_current_window(user) && focused.is_some() {
            // Re-use the current statsToken, if it exists.
            let tracker = match self.udm(user).cur_stats_token.take() {
                Some(t) => t,
                None => self.new_tracker(TrackerType::Show, ShowHideReason::AttachNewInput, user),
            };
            self.show_current_input_internal(focused, Some(tracker), user);
        }

        let ud = self.ud(user);
        let suppress = ud
            .binding
            .cur_id
            .as_ref()
            .and_then(|id| self.cfg.methods.iter().find(|m| &m.id == id))
            .map(|m| m.suppresses_spell_checker)
            .unwrap_or(false);
        InputBindResult {
            result: ResultCode::SuccessWithImeSession,
            session: Some(session),
            channel: None,
            id: ud.binding.cur_id.clone(),
            sequence: ud.binding.cur_seq,
            is_input_method_suppressing_spell_checker: suppress,
        }
    }

    /// `setEnabledSessionLocked`.
    fn set_enabled_session(&mut self, session: Option<SessionId>, user: UserId) {
        let old = self.ud(user).enabled_session;
        if old != session {
            if let Some(o) = old {
                self.ime(ImeEffect::SetSessionEnabled { session: o, enabled: false });
            }
            self.udm(user).enabled_session = session;
            if let Some(n) = session {
                self.ime(ImeEffect::SetSessionEnabled { session: n, enabled: true });
            }
        }
    }

    /// `requestClientSessionLocked`: ask the IME for a session for `cs`. The shell keyboard needs no
    /// per-client round trip, so once it is connected the session exists immediately
    /// (`onSessionCreated` runs inline).
    pub(crate) fn request_client_session(&mut self, cs_id: ClientId, user: UserId) {
        {
            let Some(cs) = self.clients.get_mut(&cs_id) else { return };
            if cs.session_requested {
                return;
            }
            cs.session_requested = true;
        }
        if self.ud(user).binding.method_connected {
            self.on_session_created(cs_id, user);
        }
    }

    /// `onSessionCreated` (the IME created the session for the current client).
    fn on_session_created(&mut self, cs_id: ClientId, user: UserId) {
        if self.ud(user).cur_client != Some(cs_id) {
            // Session abandoned: the client is not (or no longer) the current one.
            return;
        }
        self.clear_client_session(cs_id);
        let sid = SessionId(self.alloc());
        {
            let cs = self.clients.get_mut(&cs_id).expect("client");
            cs.session = Some(sid);
            cs.session_requested = true;
        }
        let res = self.attach_new_input(StartInputReason::SessionCreatedByIme, true, user);
        if res.session.is_some() {
            self.push(Effect::ClientOnBindMethod { client: cs_id, result: res });
        }
    }

    /// `clearClientSessionLocked`.
    pub(crate) fn clear_client_session(&mut self, cs_id: ClientId) {
        let Some(cs) = self.clients.get_mut(&cs_id) else { return };
        let sess = cs.session.take();
        cs.session_requested = false;
        if let Some(s) = sess {
            self.ime(ImeEffect::FinishSession { session: s });
            for ud in self.users.values_mut() {
                if ud.enabled_session == Some(s) {
                    ud.enabled_session = None;
                }
            }
        }
    }

    /// `reRequestCurrentClientSessionLocked`.
    fn re_request_current_client_session(&mut self, user: UserId) {
        if let Some(c) = self.ud(user).cur_client {
            self.clear_client_session(c);
            self.request_client_session(c, user);
        }
    }

    // ------------------------------------------------------------------ binding the keyboard

    /// `bindCurrentMethod`: ask the shell to bring the keyboard up for the selected IME.
    fn bind_current_method(&mut self, user: UserId) -> InputBindResult {
        let Some(selected) = self.ud(user).binding.selected_method_id.clone() else {
            return InputBindResult::no_ime();
        };
        if !self.cfg.methods.iter().any(|m| m.id == selected) {
            return InputBindResult::no_ime();
        }
        let now = self.env.now_ms();
        let token = ImeToken(self.alloc());
        let display = self.ud(user).binding.display_id_to_show_ime;
        {
            let b = &mut self.udm(user).binding;
            b.has_main_connection = true;
            b.cur_id = Some(selected.clone());
            b.last_bind_time = now;
            b.cur_token = Some(token);
            b.cur_token_display = display;
        }
        self.ime(ImeEffect::Bind { token, method_id: selected.clone(), display });
        self.push(Effect::AddImeWindowToken { token, display });
        let seq = self.ud(user).binding.cur_seq;
        InputBindResult::waiting(ResultCode::SuccessWaitingImeBinding, Some(selected), seq)
    }

    /// `unbindCurrentMethod`.
    pub(crate) fn unbind_current_method(&mut self, user: UserId) {
        if self.ud(user).binding.visible_bound {
            self.udm(user).binding.visible_bound = false;
        }
        let (has_main, token, display) = {
            let b = &self.ud(user).binding;
            (b.has_main_connection, b.cur_token, b.cur_token_display)
        };
        if has_main {
            if let Some(t) = token {
                self.ime(ImeEffect::Unbind { token: t });
            }
            self.udm(user).binding.has_main_connection = false;
        }
        if let Some(t) = token {
            self.reset_system_ui(user);
            self.push(Effect::RemoveImeWindowToken { token: t, display });
            let b = &mut self.udm(user).binding;
            b.cur_token = None;
            b.cur_token_display = INVALID_DISPLAY;
        }
        self.udm(user).binding.cur_id = None;
        self.clear_cur_method_and_sessions(user);
    }

    /// `clearCurMethodAndSessions` + `clearClientSessionsLocked`.
    fn clear_cur_method_and_sessions(&mut self, user: UserId) {
        self.udm(user).computer.input_shown = false;
        // clearClientSessionsLocked
        if self.ud(user).binding.method_connected {
            let ids: Vec<ClientId> = self.clients.keys().copied().collect();
            for c in ids {
                self.clear_client_session(c);
            }
            if let Some(es) = self.udm(user).enabled_session.take() {
                self.ime(ImeEffect::FinishSession { session: es });
            }
        }
        self.udm(user).in_fullscreen_mode = false;
        self.set_dismiss_ime_on_back(false);
        self.cancel_pending_for_user(user, crate::ic::IcFailure::Cancelled);
        self.udm(user).cur_input = None;
        self.udm(user).binding.method_connected = false;
    }

    /// `resetSystemUiLocked`: the IME window is gone; no IME inset, no status icon.
    fn reset_system_ui(&mut self, user: UserId) {
        {
            let b = &mut self.udm(user).binding;
            b.ime_window_vis = 0;
            b.back_disposition = back_disposition::DEFAULT;
        }
        self.update_system_ui(0, back_disposition::DEFAULT, user);
        let display = self.ud(user).binding.cur_token_display;
        self.set_ime_insets(display, false, 0);
    }

    /// The shell keyboard finished starting up (`ServiceConnection.onServiceConnected`). `token` is the
    /// one from [`ImeEffect::Bind`]. Returns `false` for a stale token (ignored, like a connection for a
    /// component that is no longer current).
    pub fn ime_connected(&mut self, token: ImeToken) -> bool {
        let Some(user) = self.user_of_ime_token(token) else { return false };
        if !self.ud(user).binding.has_main_connection {
            return false;
        }
        self.udm(user).binding.method_connected = true;
        let display = self.ud(user).binding.cur_token_display;
        self.ime(ImeEffect::Initialize { token, display, nav_button_flags: self.cfg.nav_button_flags });
        self.re_request_current_client_session(user);
        true
    }

    /// The shell keyboard went away without being told to (`onServiceDisconnected`: crash, restart).
    /// The binding stays (`has_main_connection`): the shell is expected to restart the keyboard and call
    /// [`Self::ime_connected`] again with the same token, or a new `startInput` rebinds.
    pub fn ime_disconnected(&mut self, token: ImeToken) -> bool {
        let Some(user) = self.user_of_ime_token(token) else { return false };
        if !self.ud(user).binding.method_connected {
            return false;
        }
        // "We consider this to be a new bind attempt".
        let now = self.env.now_ms();
        self.udm(user).binding.last_bind_time = now;
        self.clear_cur_method_and_sessions(user);
        self.udm(user).computer.input_shown = false;
        // The keyboard window died with its process: no more IME inset.
        self.reset_system_ui(user);
        self.unbind_current_client(UnbindReason::DisconnectIme, user);
        true
    }

    /// `ServiceConnection.onBindingDied`: the binding is dead; drop it (the next `startInput` rebinds).
    pub fn ime_binding_died(&mut self, token: ImeToken) -> bool {
        let Some(user) = self.user_of_ime_token(token) else { return false };
        self.unbind_current_method(user);
        true
    }

    pub(crate) fn user_of_ime_token(&self, token: ImeToken) -> Option<UserId> {
        self.users.iter().find(|(_, ud)| ud.binding.cur_token == Some(token)).map(|(u, _)| *u)
    }

    /// `unbindCurrentClientLocked`.
    pub(crate) fn unbind_current_client(&mut self, reason: UnbindReason, user: UserId) {
        let Some(c) = self.ud(user).cur_client else { return };
        let (bound, connected, seq) = {
            let ud = self.ud(user);
            (ud.bound_to_method, ud.binding.method_connected, ud.binding.cur_seq)
        };
        if bound {
            self.udm(user).bound_to_method = false;
            if connected {
                self.ime(ImeEffect::UnbindInput);
            }
        }
        self.push(Effect::ClientSetActive { client: c, active: false, fullscreen: false });
        self.push(Effect::ClientOnUnbindMethod { client: c, sequence: seq, reason });
        if let Some(cs) = self.clients.get_mut(&c) {
            cs.session_requested = false;
        }
        // Deliberately: the old input connection must not receive IME commits any more.
        self.cancel_pending_for_user(user, crate::ic::IcFailure::Cancelled);
        {
            let ud = self.udm(user);
            ud.cur_client = None;
            ud.cur_input = None;
            ud.cur_connection = None;
        }
        let t = self.udm(user).cur_stats_token.take();
        self.trk(t, TrackerEvent::Failed(TrackerPhase::ServerWaitIme));
        let display = self.ud(user).binding.cur_token_display;
        self.hide_picker(display);
    }

    // ------------------------------------------------------------------ show / hide

    /// WM -> IMMS: the IME-requested state of `window` changed (`ImeRequestedChangedListener`, set by
    /// `registerImeRequestedChangedListener`). This is how every app-initiated show/hide arrives in
    /// A16 (`InputMethodManager.showSoftInput`/`hideSoftInputFromWindow` only flip the window's
    /// `requestedVisibleTypes`; the legacy `SHOW_*`/`HIDE_*` flags and `ResultReceiver` are handled in
    /// the client process and never reach the server). rbwm must call this when the IME control
    /// target's requested IME visibility changes.
    pub fn ime_requested_changed(&mut self, window: Option<WindowToken>, visible: bool, tracker: Option<TrackerToken>) -> bool {
        let user = self.user_of_window(window);
        if visible {
            self.show_current_input_internal(window, tracker, user)
        } else {
            self.hide_current_input_internal(window, tracker, user)
        }
    }

    /// Convenience wrappers named after the pre-A16 `IInputMethodManager.showSoftInput/hideSoftInput`.
    pub fn show_soft_input(&mut self, window: WindowToken) -> bool {
        self.ime_requested_changed(Some(window), true, None)
    }

    pub fn hide_soft_input(&mut self, window: WindowToken) -> bool {
        self.ime_requested_changed(Some(window), false, None)
    }

    /// `showCurrentInputInternal`.
    pub(crate) fn show_current_input_internal(
        &mut self,
        window: Option<WindowToken>,
        tracker: Option<TrackerToken>,
        user: UserId,
    ) -> bool {
        self.ensure_user(user);
        self.show_current_input_locked(window, tracker, ShowHideReason::ShowSoftInput, user)
    }

    pub(crate) fn hide_current_input_internal(
        &mut self,
        window: Option<WindowToken>,
        tracker: Option<TrackerToken>,
        user: UserId,
    ) -> bool {
        self.ensure_user(user);
        self.hide_current_input_locked(window, tracker, ShowHideReason::HideSoftInput, user)
    }

    /// `showCurrentInputLocked`.
    fn show_current_input_locked(
        &mut self,
        window: Option<WindowToken>,
        tracker: Option<TrackerToken>,
        reason: ShowHideReason,
        user: UserId,
    ) -> bool {
        if !self.ud(user).computer.is_allowed_by_accessibility_and_display_policy() {
            self.trk(tracker, TrackerEvent::Failed(TrackerPhase::ServerAccessibility));
            return false;
        }
        if !self.system_ready {
            self.trk(tracker, TrackerEvent::Failed(TrackerPhase::ServerSystemReady));
            return false;
        }
        self.trk(tracker, TrackerEvent::Progress(TrackerPhase::ServerSystemReady));
        if self.cfg.report_animating_insets_types && self.ud(user).computer.input_shown {
            // We already called showSoftInput on the IME, no need to dispatch a new show request.
            self.trk(tracker, TrackerEvent::Cancelled(TrackerPhase::ServerAlreadyVisible));
            return false;
        }
        self.udm(user).computer.request_ime_visibility(window, true);
        // Ensure the connection is bound when the IME is going to show.
        self.set_current_method_visible(user);
        let pending = self.ud(user).cur_stats_token;
        self.trk(pending, TrackerEvent::Cancelled(TrackerPhase::ServerWaitIme));
        let ready = {
            let ud = self.ud(user);
            ud.binding.method_connected
                && ud.cur_client.and_then(|c| self.clients.get(&c)).map(|c| c.session.is_some()).unwrap_or(false)
        };
        if ready {
            self.trk(tracker, TrackerEvent::Progress(TrackerPhase::ServerHasIme));
            self.udm(user).cur_stats_token = None;
            self.perform_show_ime(window, tracker, reason, user);
            self.udm(user).computer.input_shown = true;
            true
        } else {
            self.trk(tracker, TrackerEvent::Progress(TrackerPhase::ServerWaitIme));
            self.udm(user).cur_stats_token = tracker;
            false
        }
    }

    /// `InputMethodBindingController.setCurrentMethodVisible`.
    fn set_current_method_visible(&mut self, user: UserId) {
        let (connected, has_main, last_bind, token, display) = {
            let b = &self.ud(user).binding;
            (b.method_connected, b.has_main_connection, b.last_bind_time, b.cur_token, b.cur_token_display)
        };
        if connected {
            if has_main && !self.ud(user).binding.visible_bound {
                self.udm(user).binding.visible_bound = true;
            }
            return;
        }
        // No IME is currently connected: re-establish the main connection.
        if !has_main {
            self.bind_current_method(user);
            return;
        }
        let dur = self.env.now_ms().saturating_sub(last_bind);
        if dur >= self.cfg.time_to_reconnect_ms {
            // "Force disconnect/connect to the IME": same token, bind again.
            if let Some(t) = token {
                let method_id = self.ud(user).binding.selected_method_id.clone().unwrap_or_default();
                self.ime(ImeEffect::Unbind { token: t });
                self.ime(ImeEffect::Bind { token: t, method_id, display });
            }
        }
    }

    /// `performShowIme`.
    fn perform_show_ime(&mut self, window: Option<WindowToken>, tracker: Option<TrackerToken>, reason: ShowHideReason, user: UserId) {
        if self.ud(user).binding.method_connected {
            self.ime(ImeEffect::Show { reason, tracker });
            self.on_show_hide_soft_input_requested(true, window, user);
        }
    }

    /// `onShowHideSoftInputRequested` (tell WM which window asked).
    fn on_show_hide_soft_input_requested(&mut self, show: bool, window: Option<WindowToken>, user: UserId) {
        let (focused, display) = {
            let ud = self.ud(user);
            (ud.ime_binding_state.focused_window, ud.binding.cur_token_display)
        };
        self.push(Effect::ImeToggleRequested { show, focused_window: focused, request_window: window, display });
    }

    pub(crate) fn hide_current_input_reason(&mut self, window: Option<WindowToken>, reason: ShowHideReason, user: UserId) -> bool {
        let t = self.new_tracker(TrackerType::Hide, reason, user);
        self.hide_current_input_locked(window, Some(t), reason, user)
    }

    /// `hideCurrentInputLocked`.
    pub(crate) fn hide_current_input_locked(
        &mut self,
        window: Option<WindowToken>,
        tracker: Option<TrackerToken>,
        reason: ShowHideReason,
        user: UserId,
    ) -> bool {
        // Accept a hide from the app even when only `input_shown` says the IME is up (transient
        // state), as CTS has required since Eclair.
        let should_hide = {
            let ud = self.ud(user);
            ud.binding.method_connected && (ud.computer.input_shown || (ud.binding.ime_window_vis & ime_vis::ACTIVE) != 0)
        };
        self.udm(user).computer.request_ime_visibility(window, false);
        if should_hide {
            self.trk(tracker, TrackerEvent::Progress(TrackerPhase::ServerShouldHide));
            self.perform_hide_ime(window, tracker, reason, user);
        } else {
            self.trk(tracker, TrackerEvent::Cancelled(TrackerPhase::ServerShouldHide));
        }
        self.udm(user).binding.visible_bound = false;
        self.udm(user).computer.input_shown = false;
        // Cancel the existing statsToken of a pending show request: we got a hide.
        let t = self.udm(user).cur_stats_token.take();
        self.trk(t, TrackerEvent::Cancelled(TrackerPhase::ServerWaitIme));
        should_hide
    }

    /// `performHideIme`.
    fn perform_hide_ime(&mut self, window: Option<WindowToken>, tracker: Option<TrackerToken>, reason: ShowHideReason, user: UserId) {
        if self.ud(user).binding.method_connected {
            self.ime(ImeEffect::Hide { reason, tracker });
            self.on_show_hide_soft_input_requested(false, window, user);
        }
    }

    /// `setImeVisibilityOnFocusedWindowClient`.
    pub(crate) fn set_ime_visibility_on_focused_window_client(
        &mut self,
        visible: bool,
        user: UserId,
        tracker: Option<TrackerToken>,
    ) -> bool {
        if let Some(c) = self.ud(user).ime_binding_state.client {
            self.push(Effect::ClientSetImeVisibility { client: c, visible, tracker });
            true
        } else {
            self.trk(tracker, TrackerEvent::Failed(TrackerPhase::ServerSetVisibilityOnFocusedWindow));
            false
        }
    }

    /// `InputMethodManagerInternal.hideInputMethod(reason, originatingDisplayId)`: ask the focused
    /// window's client to hide the IME (it answers through the normal requested-visibility path).
    pub fn hide_input_method(&mut self, reason: ShowHideReason, _display: DisplayId) {
        let user = self.current_ime_user;
        let t = self.new_tracker(TrackerType::Hide, reason, user);
        self.set_ime_visibility_on_focused_window_client(false, user, Some(t));
    }

    /// `hideSoftInputFromServerForTest`.
    pub fn hide_soft_input_from_server_for_test(&mut self) {
        let user = self.current_ime_user;
        let focused = self.ud(user).ime_binding_state.focused_window;
        self.hide_current_input_reason(focused, ShowHideReason::HideSoftInput, user);
    }

    // ------------------------------------------------------------------ window lifecycle (WM -> IMMS)

    /// Rubisco extension: `window` lost input focus without another IME client window taking over (the
    /// shell, the launcher or a non-IME window got focus). In Android the next `startInput` of another
    /// client does the cleanup; here the focus owner tells us. If `window` is still the IME focus
    /// window: hide the IME and unbind its client. A later `startInput` from another window of the same
    /// app is unaffected (it re-binds; if it already ran, `window` is no longer the focus window and
    /// this is a no-op).
    pub fn window_focus_lost(&mut self, window: WindowToken) {
        let user = self.user_of_window(Some(window));
        if self.ud(user).ime_binding_state.focused_window != Some(window) {
            return;
        }
        let t = self.new_tracker(TrackerType::Hide, ShowHideReason::HideWindowLostFocus, user);
        self.hide_current_input_locked(Some(window), Some(t), ShowHideReason::HideWindowLostFocus, user);
        self.set_ime_visibility_on_focused_window_client(false, user, None);
        self.unbind_current_client(UnbindReason::Unspecified, user);
        self.udm(user).ime_binding_state = ImeBindingState::default();
        self.focused_window_perceptible.remove(&window);
    }

    /// A window was destroyed: like [`Self::window_focus_lost`], and forget everything about it
    /// (Android keeps these maps in `WeakHashMap`s).
    pub fn window_removed(&mut self, window: WindowToken) {
        self.window_focus_lost(window);
        let users: Vec<UserId> = self.users.keys().copied().collect();
        for u in users {
            self.udm(u).computer.forget_window(window);
        }
        self.focused_window_perceptible.remove(&window);
        self.ime_target_window_map.retain(|_, w| *w != Some(window));
    }

    /// `InputMethodManagerInternal.setHasVisibleImeLayeringOverlay`.
    pub fn set_has_visible_ime_layering_overlay(&mut self, has_overlay: bool) {
        let user = self.current_ime_user;
        self.udm(user).computer.has_visible_ime_layering_overlay = has_overlay;
    }

    /// `InputMethodManagerInternal.onImeInputTargetVisibilityChanged`.
    pub fn on_ime_input_target_visibility_changed(&mut self, target: WindowToken, visible_and_not_removed: bool) {
        let user = self.current_ime_user;
        if visible_and_not_removed {
            self.udm(user).computer.cur_visible_ime_input_target = Some(target);
            return;
        }
        let hide = {
            let c = &self.ud(user).computer;
            c.has_visible_ime_layering_overlay && c.cur_visible_ime_input_target == Some(target)
        };
        if hide {
            let t = self.new_tracker(TrackerType::Hide, ShowHideReason::HideWhenInputTargetInvisible, user);
            self.set_ime_visibility_on_focused_window_client(false, user, Some(t));
        }
        self.udm(user).computer.cur_visible_ime_input_target = None;
    }

    /// `IInputMethodManager.reportPerceptible`.
    pub fn report_perceptible(&mut self, window: WindowToken, perceptible: bool) {
        let user = self.user_of_window(Some(window));
        if self.ud(user).ime_binding_state.focused_window != Some(window) {
            return;
        }
        if self.focused_window_perceptible.get(&window) == Some(&perceptible) {
            return;
        }
        self.focused_window_perceptible.insert(window, perceptible);
        let (vis, bd) = {
            let b = &self.ud(user).binding;
            (b.ime_window_vis, b.back_disposition)
        };
        self.update_system_ui(vis, bd, user);
    }

    /// `IInputMethodManager.removeImeSurfaceFromWindow`.
    pub fn remove_ime_surface_from_window(&mut self, window: WindowToken) {
        let user = self.user_of_window(Some(window));
        let ud = self.ud(user);
        if ud.ime_binding_state.focused_window == Some(window) && ud.enabled_session.is_some() {
            self.ime(ImeEffect::RemoveImeSurface);
        }
    }

    /// `IInputMethodManager.getInputMethodWindowVisibleHeight(client)`: height of the visible IME
    /// window in px (0 when hidden or the caller may not interact with the IME).
    pub fn get_input_method_window_visible_height(&self, client: ClientId) -> Result<i32, ImeError> {
        let user = self.current_ime_user;
        if !self.can_interact_with_ime(client, user)? {
            return Ok(0);
        }
        let display = self.ud(user).binding.cur_token_display;
        Ok(match self.ime_insets.get(&display) {
            Some((true, h)) => *h,
            _ => 0,
        })
    }

    /// `canInteractWithImeLocked`: the current client, or the client of the window that has IME focus.
    pub(crate) fn can_interact_with_ime(&self, client: ClientId, user: UserId) -> Result<bool, ImeError> {
        let ud = self.ud(user);
        if ud.cur_client == Some(client) {
            return Ok(true);
        }
        let Some(cs) = self.clients.get(&client) else {
            return Err(ImeError::IllegalArgument(format!("unknown client {client:?}")));
        };
        Ok(match ud.ime_binding_state.focused_window {
            Some(w) => self.env.has_input_method_client_focus(w, cs.uid, cs.pid, cs.display) == ImeClientFocus::HasImeFocus,
            None => false,
        })
    }

    /// `switchUserOnHandlerLocked` (reduced): unbind the previous user's IME and client, then
    /// `scheduleStartInputIfNecessary` on every client.
    pub fn switch_user(&mut self, new_user: UserId) {
        self.ensure_user(new_user);
        let prev = self.current_ime_user;
        self.unbind_current_method(prev);
        self.unbind_current_client(UnbindReason::SwitchUser, prev);
        self.current_ime_user = new_user;
        if self.is_interactive {
            let fullscreen = self.ud(new_user).in_fullscreen_mode;
            let ids: Vec<ClientId> = self.clients.keys().copied().collect();
            for c in ids {
                self.push(Effect::ClientScheduleStartInputIfNecessary { client: c, fullscreen });
            }
        }
    }

    // ------------------------------------------------------------------ introspection (tests, dumps)

    pub fn current_ime_user(&self) -> UserId {
        self.current_ime_user
    }
    pub fn cur_client(&self, user: UserId) -> Option<ClientId> {
        self.users.get(&user).and_then(|u| u.cur_client)
    }
    pub fn focused_window(&self, user: UserId) -> Option<WindowToken> {
        self.users.get(&user).and_then(|u| u.ime_binding_state.focused_window)
    }
    /// `softInputMode` of the window that has IME focus.
    pub fn focused_soft_input_mode(&self, user: UserId) -> Option<i32> {
        self.users.get(&user).filter(|u| u.ime_binding_state.focused_window.is_some()).map(|u| u.ime_binding_state.soft_input_mode)
    }
    pub fn focused_window_client(&self, user: UserId) -> Option<ClientId> {
        self.users.get(&user).and_then(|u| u.ime_binding_state.client)
    }
    pub fn is_input_shown(&self, user: UserId) -> bool {
        self.users.get(&user).map(|u| u.computer.input_shown).unwrap_or(false)
    }
    pub fn is_requested_ime_visible(&self, user: UserId, window: WindowToken) -> bool {
        self.users.get(&user).map(|u| u.computer.is_requested_ime_visible(Some(window))).unwrap_or(false)
    }
    pub fn is_method_connected(&self, user: UserId) -> bool {
        self.users.get(&user).map(|u| u.binding.method_connected).unwrap_or(false)
    }
    pub fn cur_ime_token(&self, user: UserId) -> Option<ImeToken> {
        self.users.get(&user).and_then(|u| u.binding.cur_token)
    }
    pub fn cur_input_token(&self, user: UserId) -> Option<InputToken> {
        self.users.get(&user).and_then(|u| u.cur_input.map(|c| c.token))
    }
    pub fn cur_input_session_id(&self, user: UserId) -> Option<i32> {
        self.users.get(&user).and_then(|u| u.cur_input.map(|c| c.session_id))
    }
    pub fn cur_sequence(&self, user: UserId) -> i32 {
        self.users.get(&user).map(|u| u.binding.cur_seq).unwrap_or(0)
    }
    pub fn client_session(&self, client: ClientId) -> Option<SessionId> {
        self.clients.get(&client).and_then(|c| c.session)
    }
    pub fn ime_window_vis(&self, user: UserId) -> i32 {
        self.users.get(&user).map(|u| u.binding.ime_window_vis).unwrap_or(0)
    }
    /// `(visible, height_px)` of the IME inset on `display`.
    pub fn ime_inset(&self, display: DisplayId) -> (bool, i32) {
        self.ime_insets.get(&display).copied().unwrap_or((false, 0))
    }
    pub fn pending_request_count(&self) -> usize {
        self.pending.len()
    }
    pub fn in_fullscreen_mode(&self, user: UserId) -> bool {
        self.users.get(&user).map(|u| u.in_fullscreen_mode).unwrap_or(false)
    }

    /// Internal consistency checks (used by the property tests; cheap enough to call in production
    /// debug builds).
    pub fn check_invariants(&self) -> Result<(), String> {
        for (uid, ud) in &self.users {
            if ud.user != *uid {
                return Err(format!("user table corrupt: {uid} vs {}", ud.user));
            }
            if let Some(c) = ud.cur_client {
                if !self.clients.contains_key(&c) {
                    return Err(format!("user {uid}: cur_client {c:?} is not a registered client"));
                }
            }
            if let Some(c) = ud.ime_binding_state.client {
                if !self.clients.contains_key(&c) {
                    return Err(format!("user {uid}: focused window client {c:?} is not registered"));
                }
            }
            if ud.computer.input_shown && !(ud.binding.method_connected && ud.cur_client.is_some()) {
                return Err(format!("user {uid}: input_shown without a connected IME and a current client"));
            }
            if ud.cur_input.is_some() && ud.cur_client.is_none() {
                return Err(format!("user {uid}: active input without a current client"));
            }
            if ud.bound_to_method && ud.cur_client.is_none() {
                return Err(format!("user {uid}: bound_to_method without a current client"));
            }
            if ud.binding.method_connected && !ud.binding.has_main_connection {
                return Err(format!("user {uid}: method connected without a binding"));
            }
            if ud.binding.cur_token.is_some() != ud.binding.has_main_connection {
                return Err(format!("user {uid}: token/binding mismatch"));
            }
            if let Some(s) = ud.enabled_session {
                let owned = self.clients.values().any(|c| c.session == Some(s));
                if !owned {
                    return Err(format!("user {uid}: enabled session {s:?} belongs to no client"));
                }
            }
        }
        // At most one active client (per user, hence per display).
        let mut seen: BTreeMap<UserId, ClientId> = BTreeMap::new();
        for (uid, ud) in &self.users {
            if let Some(c) = ud.cur_client {
                if let Some(prev) = seen.insert(*uid, c) {
                    return Err(format!("two active clients for user {uid}: {prev:?} {c:?}"));
                }
            }
        }
        let mut owners: BTreeMap<SessionId, ClientId> = BTreeMap::new();
        for c in self.clients.values() {
            if let Some(s) = c.session {
                if let Some(other) = owners.insert(s, c.id) {
                    return Err(format!("session {s:?} owned by {other:?} and {:?}", c.id));
                }
            }
        }
        for (rid, p) in &self.pending {
            let ud = self.users.get(&p.user).ok_or_else(|| format!("pending {rid:?} of unknown user"))?;
            if ud.cur_input.map(|c| c.token) != Some(p.input_token) {
                return Err(format!("pending {rid:?} belongs to an input that is not current"));
            }
        }
        Ok(())
    }
}

/// `InputMethodUtils.isSoftInputModeStateVisibleAllowed`.
pub fn is_soft_input_mode_state_visible_allowed(target_sdk: i32, flags: i32) -> bool {
    if target_sdk < TARGET_SDK_P {
        return true; // for compatibility
    }
    if flags & start_input_flags::VIEW_HAS_FOCUS == 0 {
        return false;
    }
    if flags & start_input_flags::IS_TEXT_EDITOR == 0 {
        return false;
    }
    true
}
