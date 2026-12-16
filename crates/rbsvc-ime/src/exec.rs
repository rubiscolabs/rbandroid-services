//! The effects executor: what each [`rbime::Effect`] does in the world.
//!
//! * `Client*` -> `IInputMethodClient` calls on the app (oneway). `onBindMethod` / `onStartInputResult` carry an
//!   `InputBindResult`, which the generated proxy cannot marshal, so they are written here ([`client`]).
//! * `CallInputConnection` -> an `IRemoteInputConnection` call on the app ([`crate::ic_wire`]); for calls that
//!   answer, an `AndroidFuture` (or `ResultReceiver`) whose completion goes back into the core
//!   (`input_connection_reply`).
//! * `Ime(..)` and the shell UI effects -> [`ShellKeyboard`].
//! * `SetImeInsets` & co -> [`WmBridge`].
//! * `BooleanListenerResult` / `ConnectionlessHandwritingError` -> the app's callback binders.
//! * `Tracker` -> the bounded event log (the service itself is the `ImeTracker` sink).

use std::sync::Weak;

use rbabi_window::insets::ImeTrackerToken;
use rbbinder::{Parcel, SpIBinder, FLAG_ONEWAY};
use rbifaces::r#gen::com::android::internal::inputmethod::i_boolean_listener::{BooleanListenerProxy, IBooleanListener};
use rbifaces::r#gen::com::android::internal::inputmethod::i_connectionless_handwriting_callback::{
    ConnectionlessHandwritingCallbackProxy, IConnectionlessHandwritingCallback,
};
use rbifaces::r#gen::com::android::internal::inputmethod::i_input_method_client::{
    self as iclient, IInputMethodClient, InputMethodClientProxy,
};
use rbime::*;

use crate::future::{self, FutureStub, ResultReceiverStub};
use crate::ic_wire;
use crate::parcelables::write_input_bind_result;
use crate::svc::ImeSvc;

/// `IInputMethodClient` calls that carry an `InputBindResult` (unsupported by the generated stub).
pub mod client {
    use super::*;

    /// `IInputMethodClient.onBindMethod(res)`.
    pub fn on_bind_method(client: &SpIBinder, res: &InputBindResult, session: Option<&SpIBinder>) -> rbbinder::Result<()> {
        let mut p = Parcel::new();
        p.write_interface_token(iclient::DESCRIPTOR);
        p.write_i32(1);
        write_input_bind_result(&mut p, res, session);
        client.transact(iclient::transactions::ON_BIND_METHOD, &p, FLAG_ONEWAY).map_err(rbbinder::Status::Transport)?;
        Ok(())
    }

    /// `IInputMethodClient.onStartInputResult(res, startInputSeq)`.
    pub fn on_start_input_result(client: &SpIBinder, res: &InputBindResult, session: Option<&SpIBinder>, seq: i32) -> rbbinder::Result<()> {
        let mut p = Parcel::new();
        p.write_interface_token(iclient::DESCRIPTOR);
        p.write_i32(1);
        write_input_bind_result(&mut p, res, session);
        p.write_i32(seq);
        client.transact(iclient::transactions::ON_START_INPUT_RESULT, &p, FLAG_ONEWAY).map_err(rbbinder::Status::Transport)?;
        Ok(())
    }
}

fn log_err(what: &str, r: rbbinder::Result<()>) {
    if let Err(e) = r {
        eprintln!("rbsvc-ime: {what} failed: {e}");
    }
}

impl ImeSvc {
    pub(crate) fn client_binder(&self, id: ClientId) -> Option<SpIBinder> {
        self.registry().clients.get(id.0)
    }

    /// The `IInputMethodSession` stub binder of a core session (created on first use).
    pub(crate) fn session_binder(&self, id: SessionId) -> SpIBinder {
        let w: Weak<ImeSvc> = self.weak_self.clone();
        self.registry().sessions.entry(id).or_insert_with(|| crate::session::SessionBinder::new(w, id)).clone()
    }

    pub(crate) fn register_callback(&self, b: SpIBinder) -> CallbackId {
        let mut r = self.registry();
        let id = r.next_callback;
        r.next_callback += 1;
        r.callbacks.insert(id, b);
        CallbackId(id)
    }

    fn tracker_token(&self, t: Option<TrackerToken>) -> Option<ImeTrackerToken> {
        t.map(|t| {
            let tag = self.tracker_tags.lock().unwrap_or_else(|e| e.into_inner()).get(&t).cloned().unwrap_or_default();
            ImeTrackerToken { id: t.0 as i64, tag }
        })
    }

    /// Completes the core's request with the app's answer (called from the future / receiver stubs).
    fn reply_request(&self, request: RequestId, r: Result<IcReply, String>) {
        self.with_core(|c| {
            c.input_connection_reply(request, r);
        });
    }

    /// Carries out one effect. Called by the drain loop, never under a lock.
    pub(crate) fn perform(&self, e: Effect) {
        match e {
            // ---- IInputMethodClient
            Effect::ClientOnStartInputResult { client, result, start_input_seq } => {
                if let Some(b) = self.client_binder(client) {
                    let s = result.session.map(|s| self.session_binder(s));
                    log_err("onStartInputResult", client::on_start_input_result(&b, &result, s.as_ref(), start_input_seq));
                }
            }
            Effect::ClientOnBindMethod { client, result } => {
                if let Some(b) = self.client_binder(client) {
                    let s = result.session.map(|s| self.session_binder(s));
                    log_err("onBindMethod", client::on_bind_method(&b, &result, s.as_ref()));
                }
            }
            Effect::ClientOnUnbindMethod { client, sequence, reason } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("onUnbindMethod", InputMethodClientProxy::new(b).on_unbind_method(sequence, reason as i32));
                }
            }
            Effect::ClientSetActive { client, active, fullscreen } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("setActive", InputMethodClientProxy::new(b).set_active(active, fullscreen));
                }
            }
            Effect::ClientSetInteractive { client, interactive, fullscreen } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("setInteractive", InputMethodClientProxy::new(b).set_interactive(interactive, fullscreen));
                }
            }
            Effect::ClientSetImeVisibility { client, visible, tracker } => {
                if let Some(b) = self.client_binder(client) {
                    let t = self.tracker_token(tracker);
                    log_err("setImeVisibility", InputMethodClientProxy::new(b).set_ime_visibility(visible, t.as_ref()));
                }
            }
            Effect::ClientScheduleStartInputIfNecessary { client, fullscreen } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("scheduleStartInputIfNecessary", InputMethodClientProxy::new(b).schedule_start_input_if_necessary(fullscreen));
                }
            }
            Effect::ClientReportFullscreenMode { client, fullscreen } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("reportFullscreenMode", InputMethodClientProxy::new(b).report_fullscreen_mode(fullscreen));
                }
            }
            Effect::ClientSetImeTraceEnabled { client, enabled } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("setImeTraceEnabled", InputMethodClientProxy::new(b).set_ime_trace_enabled(enabled));
                }
            }
            Effect::ClientThrowException { client, message } => {
                if let Some(b) = self.client_binder(client) {
                    log_err("throwExceptionFromSystem", InputMethodClientProxy::new(b).throw_exception_from_system(&message));
                }
            }

            // ---- the app's editor
            Effect::CallInputConnection { connection, session_id, call, request } => {
                self.perform_call_input_connection(connection, session_id, call, request)
            }

            // ---- the shell keyboard
            Effect::Ime(ie) => {
                if let Some(s) = self.shell() {
                    s.on_ime_effect(&ie);
                }
                if let ImeEffect::FinishSession { session } = ie {
                    self.registry().sessions.remove(&session);
                }
            }
            Effect::ImeWindowStatus { display, vis, back_disposition, show_switcher } => {
                if let Some(s) = self.shell() {
                    s.ime_window_status(display, vis, back_disposition, show_switcher);
                }
            }
            Effect::ShowInputMethodPicker { display, user, items, selected_ime, selected_subtype_index } => {
                if let Some(s) = self.shell() {
                    s.show_input_method_picker(display, user, &items, &selected_ime, selected_subtype_index);
                }
            }
            Effect::HideInputMethodPicker { display } => {
                if let Some(s) = self.shell() {
                    s.hide_input_method_picker(display);
                }
            }
            Effect::InputMethodChanged { id } => {
                if let Some(s) = self.shell() {
                    s.input_method_changed(&id);
                }
            }
            Effect::InputMethodListUpdated { user } => {
                if let Some(s) = self.shell() {
                    s.input_method_list_updated(user);
                }
            }

            // ---- the window manager
            Effect::SetImeInsets { display, height, visible } => {
                if let Some(w) = self.wm() {
                    w.set_ime_insets(display, height, visible);
                }
            }
            Effect::UpdateImeTargetWindow { window } => {
                if let Some(w) = self.wm() {
                    w.update_ime_target_window(window);
                }
            }
            Effect::ImeToggleRequested { show, focused_window, request_window, display } => {
                if let Some(w) = self.wm() {
                    w.ime_toggle_requested(show, focused_window, request_window, display);
                }
            }
            Effect::AddImeWindowToken { token, display } => {
                if let Some(w) = self.wm() {
                    w.add_ime_window_token(token, display);
                }
            }
            Effect::RemoveImeWindowToken { token, display } => {
                if let Some(w) = self.wm() {
                    w.remove_ime_window_token(token, display);
                }
            }
            Effect::SetDismissImeOnBackKeyPressed { dismiss } => {
                if let Some(w) = self.wm() {
                    w.set_dismiss_ime_on_back_key_pressed(dismiss);
                }
            }

            // ---- tracker
            Effect::Tracker { token, event } => {
                if let TrackerEvent::Start { reason, package, .. } = &event {
                    self.tracker_tags
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(token, format!("rbime:{reason:?}:{package}"));
                }
                let mut log = self.tracker_log.lock().unwrap_or_else(|e| e.into_inner());
                if log.len() >= 256 {
                    log.pop_front();
                }
                log.push_back((token, event));
            }

            // ---- callbacks of stubbed features
            Effect::BooleanListenerResult { callback, value } => {
                let b = self.registry().callbacks.remove(&callback.0);
                if let Some(b) = b {
                    log_err("IBooleanListener.onResult", BooleanListenerProxy::new(b).on_result(value));
                }
            }
            Effect::ConnectionlessHandwritingError { callback, error_code } => {
                let b = self.registry().callbacks.remove(&callback.0);
                if let Some(b) = b {
                    log_err(
                        "IConnectionlessHandwritingCallback.onError",
                        ConnectionlessHandwritingCallbackProxy::new(b).on_error(error_code),
                    );
                }
            }
        }
    }

    fn perform_call_input_connection(&self, connection: ConnectionId, session_id: i32, call: IcCall, request: Option<RequestId>) {
        let conn = self.registry().connections.get(connection.0);
        let Some(conn) = conn else {
            if let Some(r) = request {
                self.reply_request(r, Err("input connection is gone".to_string()));
            }
            return;
        };
        let reply_binder = request.map(|r| {
            let w = self.weak_self.clone();
            if matches!(call, IcCall::RequestTextBoundsInfo { .. }) {
                ResultReceiverStub::new(move |code, _bundle| {
                    if let Some(s) = w.upgrade() {
                        s.reply_request(r, Ok(IcReply::TextBoundsInfoResult(code)));
                    }
                })
            } else {
                let expect = future::expect_of(&call);
                FutureStub::new(move |res| {
                    if let Some(s) = w.upgrade() {
                        s.reply_request(r, res.and_then(|v| v.into_reply(expect)));
                    }
                })
            }
        });
        let (code, data) = ic_wire::encode(&call, session_id, reply_binder.as_ref());
        if let Err(st) = conn.transact(code, &data, FLAG_ONEWAY) {
            if let Some(r) = request {
                self.reply_request(r, Err(format!("IRemoteInputConnection.{} failed: status {st}", call.method_name())));
            } else {
                eprintln!("rbsvc-ime: IRemoteInputConnection.{} failed: status {st}", call.method_name());
            }
        }
    }
}

// The service is shared by binder threads, the timer and the shell: compile-time proof that it can be.
const _: fn() = || {
    fn is<T: Send + Sync>() {}
    is::<ImeSvc>();
};
