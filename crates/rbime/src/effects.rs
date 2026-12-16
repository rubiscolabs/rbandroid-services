//! Everything the core asks the outside world to do. The core never calls anything: it appends
//! [`Effect`]s to an outbox that the adapter drains with `ImeService::take_effects()` after every call
//! and carries out in order.

use crate::ic::*;
use crate::types::*;

/// Effects aimed at the shell's keyboard (the `Host` side of `IInputMethod` / `IInputMethodSession`).
#[derive(Debug, Clone, PartialEq)]
pub enum ImeEffect {
    /// `bindService(...)`: bring the keyboard up for this binding. The shell must answer with
    /// `ime_connected(token)` once ready (and `ime_disconnected(token)` if it dies).
    Bind { token: ImeToken, method_id: String, display: DisplayId },
    /// `unbindService(...)`: the binding goes away (the shell may stop or idle the keyboard).
    Unbind { token: ImeToken },
    /// `IInputMethod.initializeInternal(token, privilegedOps, navButtonFlags)`.
    Initialize { token: ImeToken, display: DisplayId, nav_button_flags: i32 },
    /// `IInputMethod.bindInput(InputBinding)`: a client is now bound to the keyboard.
    BindInput { client_uid: i32, client_pid: i32, fallback_connection: ConnectionId },
    /// `IInputMethod.unbindInput()`.
    UnbindInput,
    /// `IInputMethod.startInput(...)`: a new editor became the target. `connection` is the app's
    /// `IRemoteInputConnection`; all text goes through [`Effect::CallInputConnection`] stamped with the
    /// session id (initially 0). `restarting` = same client, new editor / restartInput.
    StartInput {
        input_token: InputToken,
        connection: Option<ConnectionId>,
        editor_info: EditorInfo,
        restarting: bool,
        nav_button_flags: i32,
        ime_back_callback: Option<u64>,
        session: SessionId,
        client_uid: i32,
        client_pid: i32,
        display: DisplayId,
    },
    /// `IInputMethodSession.finishInput()` (the app's editor lost focus / was detached).
    FinishInput { input_token: Option<InputToken> },
    /// `IInputMethod.showSoftInput(statsToken)`. A16 carries no `InputMethodManager.SHOW_*` flags to
    /// the server (they live in the client's `InputMethodManager`): only the reason.
    Show { reason: ShowHideReason, tracker: Option<TrackerToken> },
    /// `IInputMethod.hideSoftInput(statsToken)`.
    Hide { reason: ShowHideReason, tracker: Option<TrackerToken> },
    /// `IInputMethodSession.updateSelection(...)`.
    UpdateSelection {
        old_sel_start: i32,
        old_sel_end: i32,
        new_sel_start: i32,
        new_sel_end: i32,
        candidates_start: i32,
        candidates_end: i32,
    },
    /// `IInputMethodSession.viewClicked(focusChanged)`.
    ViewClicked { focus_changed: bool },
    /// `IInputMethodSession.updateCursor(Rect)`.
    UpdateCursor { rect: Rect },
    /// `IInputMethodSession.updateCursorAnchorInfo(...)`.
    UpdateCursorAnchorInfo { info: CursorAnchorInfo },
    /// `IInputMethodSession.updateExtractedText(token, text)`.
    UpdateExtractedText { token: i32, text: ExtractedText },
    /// `IInputMethodSession.displayCompletions(...)`.
    DisplayCompletions { completions: Vec<CompletionInfo> },
    /// `IInputMethodSession.appPrivateCommand(...)`.
    AppPrivateCommand { action: String, data: Bundle },
    /// `IInputMethodSession.invalidateInput(editorInfo, connection, sessionId)`: the app re-read its
    /// editor state; the keyboard must use `session_id` from now on (the core already does).
    InvalidateInput { editor_info: EditorInfo, connection: ConnectionId, session_id: i32 },
    /// `IInputMethodSession.removeImeSurface()`.
    RemoveImeSurface,
    /// `IInputMethod.setSessionEnabled(session, enabled)`.
    SetSessionEnabled { session: SessionId, enabled: bool },
    /// `IInputMethodSession.finishSession()`: the adapter may drop the session's stub binder.
    FinishSession { session: SessionId },
    /// `IInputMethod.changeInputMethodSubtype(subtype)`.
    ChangeInputMethodSubtype { subtype: Option<InputMethodSubtype> },
    /// `IInputMethod.onNavButtonFlagsChanged(flags)`.
    NavButtonFlagsChanged { flags: i32 },
    /// The answer (or failure) of an asynchronous `IcCall` the keyboard issued.
    InputConnectionResult { request: RequestId, result: IcResult },
}

/// One outbound effect.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    // ---- IInputMethodClient callbacks (all oneway) --------------------------------------------
    /// `IInputMethodClient.onStartInputResult(res, startInputSeq)`.
    ClientOnStartInputResult { client: ClientId, result: InputBindResult, start_input_seq: i32 },
    /// `IInputMethodClient.onBindMethod(res)` (the deferred `SUCCESS_WITH_IME_SESSION`).
    ClientOnBindMethod { client: ClientId, result: InputBindResult },
    /// `IInputMethodClient.onUnbindMethod(sequence, unbindReason)`.
    ClientOnUnbindMethod { client: ClientId, sequence: i32, reason: UnbindReason },
    /// `IInputMethodClient.setActive(active, fullscreen)`.
    ClientSetActive { client: ClientId, active: bool, fullscreen: bool },
    /// `IInputMethodClient.setInteractive(interactive, fullscreen)`.
    ClientSetInteractive { client: ClientId, interactive: bool, fullscreen: bool },
    /// `IInputMethodClient.setImeVisibility(visible, statsToken)`: the app's `InsetsController` shows or
    /// hides its IME inset in response (and then reports `updateRequestedVisibleTypes` to rbwm).
    ClientSetImeVisibility { client: ClientId, visible: bool, tracker: Option<TrackerToken> },
    /// `IInputMethodClient.scheduleStartInputIfNecessary(fullscreen)`.
    ClientScheduleStartInputIfNecessary { client: ClientId, fullscreen: bool },
    /// `IInputMethodClient.reportFullscreenMode(fullscreen)`.
    ClientReportFullscreenMode { client: ClientId, fullscreen: bool },
    /// `IInputMethodClient.setImeTraceEnabled(enabled)`.
    ClientSetImeTraceEnabled { client: ClientId, enabled: bool },
    /// `IInputMethodClient.throwExceptionFromSystem(message)`.
    ClientThrowException { client: ClientId, message: String },

    // ---- app's IRemoteInputConnection ----------------------------------------------------------
    /// Call `method` on the app's `IRemoteInputConnection` binder `connection` with
    /// `InputConnectionCommandHeader(session_id)`. When `request` is `Some`, create an `AndroidFuture`
    /// (or `ResultReceiver`), pass it as the last argument and report the completion with
    /// `ImeService::input_connection_reply(request, ..)`.
    CallInputConnection { connection: ConnectionId, session_id: i32, call: IcCall, request: Option<RequestId> },

    // ---- shell keyboard -------------------------------------------------------------------------
    Ime(ImeEffect),

    // ---- window manager (rbwm) ------------------------------------------------------------------
    /// The keyboard window changed: the IME inset of `display` is now `height` px tall (`visible` =
    /// the keyboard is on screen). This is the real IME inset (replaces the empty-window fake).
    SetImeInsets { display: DisplayId, height: i32, visible: bool },
    /// `WindowManagerInternal.updateImeTargetWindow(window)`.
    UpdateImeTargetWindow { window: WindowToken },
    /// `WindowManagerInternal.onToggleImeRequested(show, focusedWindow, requestWindow, displayId)`.
    ImeToggleRequested {
        show: bool,
        focused_window: Option<WindowToken>,
        request_window: Option<WindowToken>,
        display: DisplayId,
    },
    /// `WindowManagerInternal.addWindowToken(token, TYPE_INPUT_METHOD, displayId)`.
    AddImeWindowToken { token: ImeToken, display: DisplayId },
    /// `WindowManagerInternal.removeWindowToken(token, removeWindows, ..., displayId)`.
    RemoveImeWindowToken { token: ImeToken, display: DisplayId },
    /// `WindowManagerInternal.setDismissImeOnBackKeyPressed(bool)`.
    SetDismissImeOnBackKeyPressed { dismiss: bool },

    // ---- shell UI -------------------------------------------------------------------------------
    /// `StatusBarManagerInternal.setImeWindowStatus(displayId, vis, backDisposition, showImeSwitcher)`.
    ImeWindowStatus { display: DisplayId, vis: i32, back_disposition: i32, show_switcher: bool },
    /// Show the IME / subtype picker (`InputMethodMenuController.show`).
    ShowInputMethodPicker {
        display: DisplayId,
        user: UserId,
        items: Vec<PickerItem>,
        selected_ime: String,
        selected_subtype_index: i32,
    },
    /// Dismiss the picker (`InputMethodMenuController.hide`).
    HideInputMethodPicker { display: DisplayId },
    /// `Intent.ACTION_INPUT_METHOD_CHANGED` broadcast (extra `input_method_id`).
    InputMethodChanged { id: String },
    /// `InputMethodManagerInternal.InputMethodListListener.onInputMethodListUpdated`.
    InputMethodListUpdated { user: UserId },

    // ---- ImeTracker -----------------------------------------------------------------------------
    /// `ImeTracker.forLogging()` call on `token` (server origin tokens are created by the core).
    Tracker { token: TrackerToken, event: TrackerEvent },

    // ---- callbacks of stubbed features -----------------------------------------------------------
    /// `IBooleanListener.onResult(value)`.
    BooleanListenerResult { callback: CallbackId, value: bool },
    /// `IConnectionlessHandwritingCallback.onError(code)`.
    ConnectionlessHandwritingError { callback: CallbackId, error_code: i32 },
}
