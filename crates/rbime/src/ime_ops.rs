//! Operations that originate in the shell keyboard (the "IME side"):
//!
//! * `IInputMethodPrivilegedOperations` (what an `InputMethodService` calls on IMMS): window status,
//!   `reportStartInput`, fullscreen mode, show/hide "my" soft input, switching IME;
//! * the editor-facing calls an IME makes straight on the app's `IRemoteInputConnection` (commitText,
//!   getTextBeforeCursor, ...), which here pass through the core so that only the *current* input can be
//!   written to, stale ones are refused and request/response pairs are correlated;
//! * the app -> IME calls on `IInputMethodSession` (`updateSelection`, `viewClicked`, ...), which the
//!   adapter receives on the session stub binder and hands to the keyboard through the core.

use crate::effects::*;
use crate::ic::*;
use crate::service::*;
use crate::types::*;

impl ImeService {
    // ------------------------------------------------------------------ IME window state

    /// `calledWithValidTokenLocked`.
    fn valid_ime_token(&self, token: ImeToken) -> Result<UserId, ImeError> {
        self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)
    }

    /// `IInputMethodPrivilegedOperations.setImeWindowStatusAsync(vis, backDisposition)` ->
    /// `setImeWindowStatusLocked`. `vis` is `IME_ACTIVE | IME_VISIBLE` bits. This only reports status
    /// (status bar icon, back handling); the keyboard's real size goes through [`Self::ime_window_visible`].
    pub fn ime_set_window_status(&mut self, token: ImeToken, vis: i32, back_disp: i32) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        // Skip when the IME's display is not the focused one (and not the fallback display).
        let token_display = self.ud(user).binding.cur_token_display;
        if token_display != self.env.top_focused_display() && token_display != DEFAULT_DISPLAY {
            return Ok(());
        }
        {
            let b = &mut self.udm(user).binding;
            b.ime_window_vis = vis;
            b.back_disposition = back_disp;
        }
        self.update_system_ui(vis, back_disp, user);
        let dismiss = match back_disp {
            back_disposition::WILL_DISMISS => true,
            back_disposition::WILL_NOT_DISMISS => false,
            _ => (vis & ime_vis::VISIBLE) != 0,
        };
        self.set_dismiss_ime_on_back(dismiss);
        Ok(())
    }

    /// The keyboard window is on screen and `height_px` tall (call again when the height changes, e.g.
    /// rotation or layout switch). Marks the IME `ACTIVE|VISIBLE` and publishes the IME inset
    /// ([`Effect::SetImeInsets`]) so the focused app gets a real `WindowInsets.Type.ime()`.
    pub fn ime_window_visible(&mut self, token: ImeToken, height_px: i32) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        let bd = self.ud(user).binding.back_disposition;
        self.ime_set_window_status(token, ime_vis::ACTIVE | ime_vis::VISIBLE, bd)?;
        let display = self.ud(user).binding.cur_token_display;
        self.set_ime_insets(display, true, height_px);
        Ok(())
    }

    /// The keyboard window left the screen (animation finished). `IME_ACTIVE` stays while an input is
    /// started, like `InputMethodService.setImeWindowVisibility(IME_ACTIVE)`.
    pub fn ime_window_hidden(&mut self, token: ImeToken) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        let active = if self.ud(user).cur_input.is_some() { ime_vis::ACTIVE } else { 0 };
        let bd = self.ud(user).binding.back_disposition;
        self.ime_set_window_status(token, active, bd)?;
        let display = self.ud(user).binding.cur_token_display;
        self.set_ime_insets(display, false, 0);
        Ok(())
    }

    pub(crate) fn set_ime_insets(&mut self, display: DisplayId, visible: bool, height: i32) {
        if display == INVALID_DISPLAY {
            return;
        }
        let new = if visible { (true, height.max(0)) } else { (false, 0) };
        if self.ime_inset(display) == new {
            return;
        }
        self.ime_insets.insert(display, new);
        self.push(Effect::SetImeInsets { display, height: new.1, visible: new.0 });
    }

    /// `updateSystemUiLocked(vis, backDisposition, userId)`: status bar IME icon / switcher state.
    pub(crate) fn update_system_ui(&mut self, vis: i32, back_disp: i32, user: UserId) {
        if user != self.current_ime_user {
            return;
        }
        let (token, display, cur_id, selected, focused) = {
            let ud = self.ud(user);
            (
                ud.binding.cur_token,
                ud.binding.cur_token_display,
                ud.binding.cur_id.clone(),
                ud.binding.selected_method_id.clone(),
                ud.ime_binding_state.focused_window,
            )
        };
        if token.is_none() {
            return;
        }
        let mut vis = vis;
        if let Some(w) = focused {
            if self.focused_window_perceptible.get(&w) == Some(&false) {
                vis &= !ime_vis::VISIBLE;
            }
        }
        let mut bd = back_disp;
        // While the picker is up or an IME switch is in flight, back is "as if the IME is not shown".
        if self.picker.is_some() || cur_id != selected {
            bd = back_disposition::ADJUST_NOTHING;
        }
        let show_switcher = self.should_show_ime_switcher(vis, user);
        self.push(Effect::ImeWindowStatus { display, vis, back_disposition: bd, show_switcher });
    }

    /// `IInputMethodPrivilegedOperations.reportStartInputAsync(startInputToken)`.
    pub fn ime_report_start_input(&mut self, token: ImeToken, input_token: InputToken) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        if self.cfg.optimize_ime_input_target_update {
            return Ok(());
        }
        if let Some(Some(w)) = self.ime_target_window_map.get(&input_token).copied() {
            self.push(Effect::UpdateImeTargetWindow { window: w });
            self.udm(user).computer.last_ime_target_window = Some(w);
        } else {
            self.udm(user).computer.last_ime_target_window = None;
        }
        Ok(())
    }

    /// `reportFullscreenModeAsync(fullscreen)`.
    pub fn ime_report_fullscreen_mode(&mut self, token: ImeToken, fullscreen: bool) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        if let Some(c) = self.ud(user).cur_client {
            self.udm(user).in_fullscreen_mode = fullscreen;
            self.push(Effect::ClientReportFullscreenMode { client: c, fullscreen });
        }
        Ok(())
    }

    /// `showMySoftInput(statsToken)`: the keyboard itself asks to be shown. The current client and the
    /// focused window's client are told (`showMySoftInputLocked`).
    pub fn ime_show_my_soft_input(&mut self, token: ImeToken, tracker: Option<TrackerToken>) -> Result<(), ImeError> {
        self.show_hide_my_soft_input(token, tracker, true)
    }

    /// `hideMySoftInput(statsToken)`.
    pub fn ime_hide_my_soft_input(&mut self, token: ImeToken, tracker: Option<TrackerToken>) -> Result<(), ImeError> {
        self.show_hide_my_soft_input(token, tracker, false)
    }

    fn show_hide_my_soft_input(&mut self, token: ImeToken, tracker: Option<TrackerToken>, visible: bool) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token).inspect_err(|_| {
            self.trk(tracker, TrackerEvent::Failed(TrackerPhase::ServerCurrentActiveIme));
        })?;
        self.trk(tracker, TrackerEvent::Progress(TrackerPhase::ServerCurrentActiveIme));
        let Some(client) = self.ud(user).cur_client else {
            return Err(ImeError::IllegalState("no current client".into()));
        };
        self.push(Effect::ClientSetImeVisibility { client, visible, tracker });
        self.set_ime_visibility_on_focused_window_client(visible, user, tracker);
        Ok(())
    }

    /// `notifyUserActionAsync()`: the user typed in the current IME (feeds IME switching order).
    pub fn ime_notify_user_action(&mut self, token: ImeToken) -> Result<(), ImeError> {
        let user = self.valid_ime_token(token)?;
        self.note_user_action(user);
        Ok(())
    }

    // ------------------------------------------------------------------ IME -> app: IRemoteInputConnection

    /// Send one `IRemoteInputConnection` call to the editor of the input identified by `input_token`
    /// (the token from [`ImeEffect::StartInput`]). Returns the [`RequestId`] for calls that answer
    /// (`IcCall::expects_reply`); the answer arrives as [`ImeEffect::InputConnectionResult`] once the
    /// adapter has called [`Self::input_connection_reply`] (or on cancellation/timeout).
    ///
    /// Errors: [`ImeError::StaleInput`] when that input is no longer current (nothing is sent),
    /// [`ImeError::NoActiveInput`] when the editor has no connection.
    pub fn ime_call_input_connection(&mut self, input_token: InputToken, call: IcCall) -> Result<Option<RequestId>, ImeError> {
        let user = self
            .users
            .iter()
            .find(|(_, ud)| ud.cur_input.map(|c| c.token) == Some(input_token))
            .map(|(u, _)| *u)
            .ok_or(ImeError::StaleInput)?;
        let (connection, session_id) = {
            let ud = self.ud(user);
            (ud.cur_connection.ok_or(ImeError::NoActiveInput)?, ud.cur_input.expect("current input").session_id)
        };
        let request = if call.expects_reply() {
            let r = RequestId(self.alloc());
            let issued_at = self.env.now_ms();
            self.pending.insert(r, PendingRequest { user, input_token, issued_at, method: call.method_name() });
            Some(r)
        } else {
            None
        };
        self.push(Effect::CallInputConnection { connection, session_id, call, request });
        Ok(request)
    }

    /// The adapter completed the `AndroidFuture`/`ResultReceiver` of `request`. `Err(msg)` =
    /// `completeExceptionally` or a `RemoteException`. Returns `false` if the request is unknown (it
    /// already timed out or was cancelled; the late answer is dropped).
    pub fn input_connection_reply(&mut self, request: RequestId, reply: Result<IcReply, String>) -> bool {
        if self.pending.remove(&request).is_none() {
            return false;
        }
        let result = reply.map_err(IcFailure::Remote);
        self.ime(ImeEffect::InputConnectionResult { request, result });
        true
    }

    /// Fail requests older than `ic_request_timeout_ms` (call from the server's timer; cheap).
    /// Returns how many timed out.
    pub fn tick(&mut self) -> usize {
        let now = self.env.now_ms();
        let limit = self.cfg.ic_request_timeout_ms;
        let expired: Vec<RequestId> = self
            .pending
            .iter()
            .filter(|(_, p)| now.saturating_sub(p.issued_at) >= limit)
            .map(|(r, _)| *r)
            .collect();
        for r in &expired {
            self.pending.remove(r);
            self.ime(ImeEffect::InputConnectionResult { request: *r, result: Err(IcFailure::TimedOut) });
        }
        expired.len()
    }

    /// Fail every outstanding request of `user` (the input ended).
    pub(crate) fn cancel_pending_for_user(&mut self, user: UserId, failure: IcFailure) {
        let ids: Vec<RequestId> = self.pending.iter().filter(|(_, p)| p.user == user).map(|(r, _)| *r).collect();
        for r in ids {
            self.pending.remove(&r);
            self.ime(ImeEffect::InputConnectionResult { request: r, result: Err(failure.clone()) });
        }
    }

    /// Name of the `IRemoteInputConnection` method a request is waiting on (diagnostics).
    pub fn pending_method(&self, request: RequestId) -> Option<&'static str> {
        self.pending.get(&request).map(|p| p.method)
    }

    // ---- thin wrappers over `ime_call_input_connection` for the common operations ------------

    pub fn ime_commit_text(&mut self, input: InputToken, text: &str, new_cursor_position: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(
            input,
            IcCall::CommitText { text: text.to_string(), new_cursor_position, attribute: None },
        )
        .map(|_| ())
    }

    pub fn ime_set_composing_text(&mut self, input: InputToken, text: &str, new_cursor_position: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(
            input,
            IcCall::SetComposingText { text: text.to_string(), new_cursor_position, attribute: None },
        )
        .map(|_| ())
    }

    pub fn ime_finish_composing_text(&mut self, input: InputToken) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::FinishComposingText).map(|_| ())
    }

    pub fn ime_delete_surrounding_text(&mut self, input: InputToken, before: i32, after: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::DeleteSurroundingText { before_length: before, after_length: after })
            .map(|_| ())
    }

    pub fn ime_delete_surrounding_text_in_code_points(&mut self, input: InputToken, before: i32, after: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(
            input,
            IcCall::DeleteSurroundingTextInCodePoints { before_length: before, after_length: after },
        )
        .map(|_| ())
    }

    pub fn ime_send_key_event(&mut self, input: InputToken, event: KeyEvent) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::SendKeyEvent { event }).map(|_| ())
    }

    pub fn ime_perform_editor_action(&mut self, input: InputToken, action_code: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::PerformEditorAction { action_code }).map(|_| ())
    }

    pub fn ime_set_selection(&mut self, input: InputToken, start: i32, end: i32) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::SetSelection { start, end }).map(|_| ())
    }

    pub fn ime_begin_batch_edit(&mut self, input: InputToken) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::BeginBatchEdit).map(|_| ())
    }

    pub fn ime_end_batch_edit(&mut self, input: InputToken) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::EndBatchEdit).map(|_| ())
    }

    pub fn ime_get_text_before_cursor(&mut self, input: InputToken, length: i32, flags: i32) -> Result<RequestId, ImeError> {
        self.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length, flags }).map(|r| r.expect("reply"))
    }

    pub fn ime_get_text_after_cursor(&mut self, input: InputToken, length: i32, flags: i32) -> Result<RequestId, ImeError> {
        self.ime_call_input_connection(input, IcCall::GetTextAfterCursor { length, flags }).map(|r| r.expect("reply"))
    }

    pub fn ime_get_selected_text(&mut self, input: InputToken, flags: i32) -> Result<RequestId, ImeError> {
        self.ime_call_input_connection(input, IcCall::GetSelectedText { flags }).map(|r| r.expect("reply"))
    }

    pub fn ime_get_surrounding_text(&mut self, input: InputToken, before: i32, after: i32, flags: i32) -> Result<RequestId, ImeError> {
        self.ime_call_input_connection(input, IcCall::GetSurroundingText { before_length: before, after_length: after, flags })
            .map(|r| r.expect("reply"))
    }

    pub fn ime_request_cursor_updates(&mut self, input: InputToken, mode: i32, filter: Option<i32>) -> Result<RequestId, ImeError> {
        let display = self.ud(self.current_ime_user).binding.cur_token_display;
        self.ime_call_input_connection(
            input,
            IcCall::RequestCursorUpdates { cursor_update_mode: mode, cursor_update_filter: filter, ime_display_id: display },
        )
        .map(|r| r.expect("reply"))
    }

    pub fn ime_set_ime_consumes_input(&mut self, input: InputToken, consumes: bool) -> Result<(), ImeError> {
        self.ime_call_input_connection(input, IcCall::SetImeConsumesInput { ime_consumes_input: consumes }).map(|_| ())
    }

    // ------------------------------------------------------------------ app -> IME: IInputMethodSession

    /// The user whose *enabled* session this is (`InputMethodSessionWrapper` drops calls from a session
    /// that is not enabled).
    fn session_user(&self, session: SessionId) -> Option<UserId> {
        self.users
            .iter()
            .find(|(_, ud)| ud.enabled_session == Some(session) && ud.cur_client.is_some())
            .map(|(u, _)| *u)
    }

    fn forward_session(&mut self, session: SessionId, e: ImeEffect) -> bool {
        if self.session_user(session).is_some() {
            self.ime(e);
            true
        } else {
            false
        }
    }

    /// `IInputMethodSession.updateSelection(...)`. All `session_*` return `false` when the session is
    /// not the enabled one (the call is dropped, as in the IME process).
    pub fn session_update_selection(
        &mut self,
        session: SessionId,
        old_sel_start: i32,
        old_sel_end: i32,
        new_sel_start: i32,
        new_sel_end: i32,
        candidates_start: i32,
        candidates_end: i32,
    ) -> bool {
        self.forward_session(
            session,
            ImeEffect::UpdateSelection {
                old_sel_start,
                old_sel_end,
                new_sel_start,
                new_sel_end,
                candidates_start,
                candidates_end,
            },
        )
    }

    pub fn session_view_clicked(&mut self, session: SessionId, focus_changed: bool) -> bool {
        self.forward_session(session, ImeEffect::ViewClicked { focus_changed })
    }

    pub fn session_update_cursor(&mut self, session: SessionId, rect: Rect) -> bool {
        self.forward_session(session, ImeEffect::UpdateCursor { rect })
    }

    pub fn session_update_cursor_anchor_info(&mut self, session: SessionId, info: CursorAnchorInfo) -> bool {
        self.forward_session(session, ImeEffect::UpdateCursorAnchorInfo { info })
    }

    pub fn session_update_extracted_text(&mut self, session: SessionId, token: i32, text: ExtractedText) -> bool {
        self.forward_session(session, ImeEffect::UpdateExtractedText { token, text })
    }

    pub fn session_display_completions(&mut self, session: SessionId, completions: Vec<CompletionInfo>) -> bool {
        self.forward_session(session, ImeEffect::DisplayCompletions { completions })
    }

    pub fn session_app_private_command(&mut self, session: SessionId, action: String, data: Bundle) -> bool {
        self.forward_session(session, ImeEffect::AppPrivateCommand { action, data })
    }

    pub fn session_remove_ime_surface(&mut self, session: SessionId) -> bool {
        self.forward_session(session, ImeEffect::RemoveImeSurface)
    }

    /// `IInputMethodSession.finishInput()`: the app's served view lost focus or was detached. The
    /// current input ends: its connection can no longer be written to and its requests are cancelled.
    pub fn session_finish_input(&mut self, session: SessionId) -> bool {
        let Some(user) = self.session_user(session) else { return false };
        let token = self.ud(user).cur_input.map(|c| c.token);
        self.cancel_pending_for_user(user, IcFailure::Cancelled);
        {
            let ud = self.udm(user);
            ud.cur_input = None;
            ud.cur_connection = None;
        }
        // An IME with no input is not "active" any more.
        self.ime(ImeEffect::FinishInput { input_token: token });
        true
    }

    /// `IInputMethodSession.invalidateInput(editorInfo, inputConnection, sessionId)` (A16): the app
    /// reconciled its editor without a full restart. From now on commands carry `session_id`; requests
    /// issued under the old id would be dropped by the app, so they are cancelled now.
    pub fn session_invalidate_input(
        &mut self,
        session: SessionId,
        editor_info: EditorInfo,
        connection: ConnectionId,
        session_id: i32,
    ) -> bool {
        let Some(user) = self.session_user(session) else { return false };
        if self.ud(user).cur_input.is_none() {
            return false;
        }
        self.cancel_pending_for_user(user, IcFailure::Cancelled);
        {
            let ud = self.udm(user);
            ud.cur_connection = Some(connection);
            ud.cur_editor_info = Some(editor_info.clone());
            if let Some(ci) = ud.cur_input.as_mut() {
                ci.session_id = session_id;
            }
        }
        self.ime(ImeEffect::InvalidateInput { editor_info, connection, session_id });
        true
    }
}
