//! [`ShellKeyboard`]: the Rubisco shell's on-screen keyboard as the input method service sees it.

use rbime::*;

/// `ImeEffect::StartInput` as handed to the keyboard.
#[derive(Debug, Clone, PartialEq)]
pub struct StartInput {
    /// The keyboard must use this token for every editor operation of this input.
    pub input_token: InputToken,
    /// The app's `IRemoteInputConnection` (opaque id; the keyboard never touches it, it calls `ime_*` instead).
    pub connection: Option<ConnectionId>,
    pub editor_info: EditorInfo,
    /// Same client, new editor / `restartInput`.
    pub restarting: bool,
    pub nav_button_flags: i32,
    /// Opaque id of the app's `imeBackCallbackReceiver` (see `ImeSvc::send_ime_back_result`).
    pub ime_back_callback: Option<u64>,
    pub session: SessionId,
    pub client_uid: i32,
    pub client_pid: i32,
    pub display: DisplayId,
}

/// The Rubisco shell's on-screen keyboard (`IInputMethod` + `IInputMethodSession` seen from the shell). Every method
/// has an empty default so an implementation only handles what it draws. Calls come from the effect executor, in
/// order, without any service lock held: they may call back into the service (`ime_*`) but must not block.
#[allow(unused_variables)]
pub trait ShellKeyboard: Send + Sync {
    /// Delivers one effect: the default calls the per-effect method below. A transport (the binder bridge)
    /// overrides this to forward the effect as it is.
    fn on_ime_effect(&self, e: &ImeEffect) {
    match e {
        ImeEffect::Bind { token, method_id, display } => self.bind(*token, method_id, *display),
        ImeEffect::Unbind { token } => self.unbind(*token),
        ImeEffect::Initialize { token, display, nav_button_flags } => self.initialize(*token, *display, *nav_button_flags),
        ImeEffect::BindInput { client_uid, client_pid, fallback_connection } => self.bind_input(*client_uid, *client_pid, *fallback_connection),
        ImeEffect::UnbindInput => self.unbind_input(),
        ImeEffect::StartInput {
            input_token,
            connection,
            editor_info,
            restarting,
            nav_button_flags,
            ime_back_callback,
            session,
            client_uid,
            client_pid,
            display,
        } => self.start_input(&StartInput {
            input_token: *input_token,
            connection: *connection,
            editor_info: editor_info.clone(),
            restarting: *restarting,
            nav_button_flags: *nav_button_flags,
            ime_back_callback: *ime_back_callback,
            session: *session,
            client_uid: *client_uid,
            client_pid: *client_pid,
            display: *display,
        }),
        ImeEffect::FinishInput { input_token } => self.finish_input(*input_token),
        ImeEffect::Show { reason, tracker } => self.show(*reason, *tracker),
        ImeEffect::Hide { reason, tracker } => self.hide(*reason, *tracker),
        ImeEffect::UpdateSelection { old_sel_start, old_sel_end, new_sel_start, new_sel_end, candidates_start, candidates_end } => {
            self.update_selection(*old_sel_start, *old_sel_end, *new_sel_start, *new_sel_end, *candidates_start, *candidates_end)
        }
        ImeEffect::ViewClicked { focus_changed } => self.view_clicked(*focus_changed),
        ImeEffect::UpdateCursor { rect } => self.update_cursor(*rect),
        ImeEffect::UpdateCursorAnchorInfo { info } => self.update_cursor_anchor_info(info),
        ImeEffect::UpdateExtractedText { token, text } => self.update_extracted_text(*token, text),
        ImeEffect::DisplayCompletions { completions } => self.display_completions(completions),
        ImeEffect::AppPrivateCommand { action, data } => self.app_private_command(action, data),
        ImeEffect::InvalidateInput { editor_info, connection, session_id } => self.invalidate_input(editor_info, *connection, *session_id),
        ImeEffect::RemoveImeSurface => self.remove_ime_surface(),
        ImeEffect::SetSessionEnabled { session, enabled } => self.set_session_enabled(*session, *enabled),
        ImeEffect::FinishSession { session } => self.finish_session(*session),
        ImeEffect::ChangeInputMethodSubtype { subtype } => self.change_input_method_subtype(subtype.as_ref()),
        ImeEffect::NavButtonFlagsChanged { flags } => self.nav_button_flags_changed(*flags),
        ImeEffect::InputConnectionResult { request, result } => self.input_connection_result(*request, result),
    }
    }

    /// `bindService`: bring the keyboard up for this binding; answer with `ime_connected(token)`.
    fn bind(&self, token: ImeToken, method_id: &str, display: DisplayId) {}
    /// `unbindService`.
    fn unbind(&self, token: ImeToken) {}
    /// `IInputMethod.initializeInternal`.
    fn initialize(&self, token: ImeToken, display: DisplayId, nav_button_flags: i32) {}
    /// `IInputMethod.bindInput`.
    fn bind_input(&self, client_uid: i32, client_pid: i32, fallback_connection: ConnectionId) {}
    /// `IInputMethod.unbindInput`.
    fn unbind_input(&self) {}
    /// `IInputMethod.startInput`.
    fn start_input(&self, input: &StartInput) {}
    /// `IInputMethodSession.finishInput`.
    fn finish_input(&self, input_token: Option<InputToken>) {}
    /// `IInputMethod.showSoftInput`: answer with `ime_window_visible(token, height)` when the keyboard is up.
    fn show(&self, reason: ShowHideReason, tracker: Option<TrackerToken>) {}
    /// `IInputMethod.hideSoftInput`: answer with `ime_window_hidden(token)`.
    fn hide(&self, reason: ShowHideReason, tracker: Option<TrackerToken>) {}
    /// `IInputMethodSession.updateSelection`.
    fn update_selection(&self, old_sel_start: i32, old_sel_end: i32, new_sel_start: i32, new_sel_end: i32, candidates_start: i32, candidates_end: i32) {}
    /// `IInputMethodSession.viewClicked`.
    fn view_clicked(&self, focus_changed: bool) {}
    /// `IInputMethodSession.updateCursor`.
    fn update_cursor(&self, rect: Rect) {}
    /// `IInputMethodSession.updateCursorAnchorInfo`.
    fn update_cursor_anchor_info(&self, info: &CursorAnchorInfo) {}
    /// `IInputMethodSession.updateExtractedText`.
    fn update_extracted_text(&self, token: i32, text: &ExtractedText) {}
    /// `IInputMethodSession.displayCompletions`.
    fn display_completions(&self, completions: &[CompletionInfo]) {}
    /// `IInputMethodSession.appPrivateCommand` (string entries of the bundle only).
    fn app_private_command(&self, action: &str, data: &[(String, String)]) {}
    /// `IInputMethodSession.invalidateInput`: the session id is now `session_id`.
    fn invalidate_input(&self, editor_info: &EditorInfo, connection: ConnectionId, session_id: i32) {}
    /// `IInputMethodSession.removeImeSurface`.
    fn remove_ime_surface(&self) {}
    /// `IInputMethod.setSessionEnabled`.
    fn set_session_enabled(&self, session: SessionId, enabled: bool) {}
    /// `IInputMethodSession.finishSession`.
    fn finish_session(&self, session: SessionId) {}
    /// `IInputMethod.changeInputMethodSubtype`.
    fn change_input_method_subtype(&self, subtype: Option<&InputMethodSubtype>) {}
    /// `IInputMethod.onNavButtonFlagsChanged`.
    fn nav_button_flags_changed(&self, flags: i32) {}
    /// The answer of an asynchronous editor request (`ime_get_text_before_cursor` & co).
    fn input_connection_result(&self, request: RequestId, result: &IcResult) {}

    // ---- shell UI (status bar / dialogs) ----
    /// `StatusBarManagerInternal.setImeWindowStatus`.
    fn ime_window_status(&self, display: DisplayId, vis: i32, back_disposition: i32, show_switcher: bool) {}
    /// `InputMethodMenuController.show`.
    fn show_input_method_picker(&self, display: DisplayId, user: UserId, items: &[PickerItem], selected_ime: &str, selected_subtype_index: i32) {}
    fn hide_input_method_picker(&self, display: DisplayId) {}
    /// `Intent.ACTION_INPUT_METHOD_CHANGED`.
    fn input_method_changed(&self, id: &str) {}
    /// `InputMethodListListener.onInputMethodListUpdated`.
    fn input_method_list_updated(&self, user: UserId) {}
}
