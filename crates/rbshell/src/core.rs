//! The ways back INTO the cores: small traits the bridge calls when the shell answers, with implementations for the
//! real services (`ImeSvc`, `PermService`, `PmService`, `com.rubisco.INotificationShell`). They exist so the bridge can be tested
//! with recording fakes and so a core may live in another process (the notification one is a binder client).

use std::sync::Arc;

use rbbinder::{Parcel, SpIBinder, Status};
use rbime::{IcCall, ImeToken, InputToken, RequestId};
use rbperm::PermissionDecision;
use rbsvc_ime::ImeSvc;
use rbsvc_notify::shell::{codes, SHELL_DESCRIPTOR};
use rbsvc_perm::PermService;
use rbsvc_pm::PmService;

// =============================================================================================
// IME
// =============================================================================================

/// The part of the input method service the shell keyboard drives (`ImeSvc::ime_*`).
pub trait ImeCore: Send + Sync {
    /// The keyboard process is there for binding `token` (answer to `ShellKeyboard::bind`).
    fn connected(&self, token: ImeToken);
    /// The keyboard is on screen, `height_px` tall.
    fn window_visible(&self, token: ImeToken, height_px: i32);
    fn window_hidden(&self, token: ImeToken);
    /// The user put the keyboard away (`hideMySoftInput`).
    fn hide_my_soft_input(&self, token: ImeToken);
    /// One editor operation that does not answer (commit, delete, key...).
    fn input_call(&self, input: InputToken, call: IcCall) -> Result<(), String>;
    /// An operation that answers through `ShellKeyboard::input_connection_result`; `on_request` is run under the core's
    /// lock before the answer can be delivered: record the request id there.
    fn input_request(&self, input: InputToken, call: IcCall, on_request: &mut dyn FnMut(Option<RequestId>)) -> Result<(), String>;
}

impl ImeCore for ImeSvc {
    fn connected(&self, token: ImeToken) {
        self.ime_connected(token);
    }
    fn window_visible(&self, token: ImeToken, height_px: i32) {
        let _ = self.ime_window_visible(token, height_px);
    }
    fn window_hidden(&self, token: ImeToken) {
        let _ = self.ime_window_hidden(token);
    }
    fn hide_my_soft_input(&self, token: ImeToken) {
        let _ = self.ime_hide_my_soft_input(token);
    }
    fn input_call(&self, input: InputToken, call: IcCall) -> Result<(), String> {
        self.ime_call_input_connection(input, call).map(|_| ()).map_err(|e| format!("{e:?}"))
    }
    fn input_request(&self, input: InputToken, call: IcCall, on_request: &mut dyn FnMut(Option<RequestId>)) -> Result<(), String> {
        let mut f = Some(on_request);
        self.ime_call_input_connection_with(input, call, |r| {
            if let (Some(f), Ok(id)) = (f.take(), r) {
                f(*id);
            }
        })
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
    }
}

// =============================================================================================
// Prompts
// =============================================================================================

/// The user's answers to prompts, on their way into the services that asked.
pub trait PromptCore: Send + Sync {
    /// `(permission, decision)` for the permissions of the request, as `PermService::permission_request_result`.
    fn permissions_answered(&self, request_id: u64, decisions: &[(String, PermissionDecision)]);
    /// The prompt was closed without an answer.
    fn permissions_cancelled(&self, request_id: u64);
    fn install_answered(&self, session_id: i32, accepted: bool);
    fn uninstall_answered(&self, token: i32, accepted: bool);
    fn vpn_answered(&self, package: &str, user_id: i32, granted: bool);
    /// The answer to "`package` wants to route your whole device" (`VpnScope::System`).
    fn vpn_scope_answered(&self, _package: &str, _user_id: i32, _granted: bool) {}
}

/// The VPN consent answer goes to `rbnet` (`ConnectivityService::vpn_consent_result`); that service is not wired in
/// `rbserver` yet, so the composition supplies this.
pub trait VpnConsentSink: Send + Sync {
    fn vpn_consent_result(&self, user_id: i32, package: &str, granted: bool);
    /// The answer to the "route your whole device" prompt.
    fn vpn_scope_consent_result(&self, _user_id: i32, _package: &str, _granted: bool) {}
}

/// The network system is the real VPN consent sink: `CoreAnswers { vpn: Some(net_system), .. }`.
impl VpnConsentSink for rbsvc_net::NetSystem {
    fn vpn_consent_result(&self, user_id: i32, package: &str, granted: bool) {
        rbsvc_net::NetSystem::vpn_consent_result(self, user_id, package, granted)
    }
    fn vpn_scope_consent_result(&self, user_id: i32, package: &str, granted: bool) {
        rbsvc_net::NetSystem::vpn_scope_consent_result(self, user_id, package, granted)
    }
}

/// [`PromptCore`] over the real services; any of them may be absent.
#[derive(Default, Clone)]
pub struct CoreAnswers {
    pub perm: Option<Arc<PermService>>,
    pub pm: Option<PmService>,
    pub vpn: Option<Arc<dyn VpnConsentSink>>,
}

impl PromptCore for CoreAnswers {
    fn permissions_answered(&self, request_id: u64, decisions: &[(String, PermissionDecision)]) {
        if let Some(p) = &self.perm {
            p.permission_request_result(request_id, decisions);
        }
    }
    fn permissions_cancelled(&self, request_id: u64) {
        if let Some(p) = &self.perm {
            p.cancel_permission_request(request_id);
        }
    }
    fn install_answered(&self, session_id: i32, accepted: bool) {
        if let Some(p) = &self.pm {
            if let Err(e) = p.set_permissions_result(session_id, accepted) {
                eprintln!("rbshell: install answer for session {session_id}: {e}");
            }
        }
    }
    fn uninstall_answered(&self, token: i32, accepted: bool) {
        if let Some(p) = &self.pm {
            if let Err(e) = p.confirm_uninstall(token, accepted) {
                eprintln!("rbshell: uninstall answer for token {token}: {e}");
            }
        }
    }
    fn vpn_answered(&self, package: &str, user_id: i32, granted: bool) {
        if let Some(v) = &self.vpn {
            v.vpn_consent_result(user_id, package, granted);
        }
    }
    fn vpn_scope_answered(&self, package: &str, user_id: i32, granted: bool) {
        if let Some(v) = &self.vpn {
            v.vpn_scope_consent_result(user_id, package, granted);
        }
    }
}

// =============================================================================================
// Notifications: com.rubisco.INotificationShell
// =============================================================================================

/// Client of the notification service's shell interface (`com.rubisco.INotificationShell`): a local binder
/// (`NotifyServer::shell_binder()`) or the service registered as `com.rubisco.notification_shell`.
#[derive(Clone)]
pub struct NotifyShellClient {
    binder: SpIBinder,
}

impl NotifyShellClient {
    pub fn new(binder: SpIBinder) -> NotifyShellClient {
        NotifyShellClient { binder }
    }

    fn call(&self, code: u32, fill: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
        let mut d = Parcel::new();
        d.write_interface_token(SHELL_DESCRIPTOR);
        fill(&mut d);
        let run = || {
            let mut r = self.binder.transact(code, &d, 0).map_err(Status::Transport)?;
            Status::read_header(&mut r)?;
            Ok(r)
        };
        match &self.binder {
            // an in-process service reads the caller from the thread: we are the system (uid 1000)
            SpIBinder::Local(_) => rbbinder::with_calling_identity(std::process::id() as i32, 1000, run),
            _ => run(),
        }
    }

    pub fn clicked(&self, key: &str) -> Result<(), Status> {
        self.call(codes::NOTIFICATION_CLICKED, |d| d.write_string16(Some(key))).map(|_| ())
    }
    pub fn cleared(&self, key: &str) -> Result<(), Status> {
        self.call(codes::NOTIFICATION_CLEARED, |d| d.write_string16(Some(key))).map(|_| ())
    }
    pub fn clear_all(&self, user: i32) -> Result<(), Status> {
        self.call(codes::CLEAR_ALL, |d| d.write_i32(user)).map(|_| ())
    }
    pub fn send_action(&self, key: &str, index: i32) -> Result<(), Status> {
        self.call(codes::SEND_ACTION, |d| {
            d.write_string16(Some(key));
            d.write_i32(index);
        })
        .map(|_| ())
    }
    pub fn send_reply(&self, key: &str, index: i32, result_key: &str, text: &str) -> Result<(), Status> {
        self.call(codes::SEND_REPLY, |d| {
            d.write_string16(Some(key));
            d.write_i32(index);
            d.write_string16(Some(result_key));
            d.write_string16(Some(text));
        })
        .map(|_| ())
    }
    pub fn toast(&self, token: u64, shown: bool) -> Result<(), Status> {
        self.call(if shown { codes::TOAST_SHOWN } else { codes::TOAST_HIDDEN }, |d| d.write_i64(token as i64)).map(|_| ())
    }
    /// `getNotification(key)`: the full parcelable (icons, pictures), or `None`.
    pub fn get_notification(&self, key: &str) -> Result<Option<rbabi_notif::notification::Notification>, Status> {
        let mut r = self.call(codes::GET_NOTIFICATION, |d| d.write_string16(Some(key)))?;
        if r.read_i32().map_err(Status::Transport)? == 0 {
            return Ok(None);
        }
        rbabi_notif::notification::Notification::read(&mut r).map(Some).map_err(|e| Status::illegal_state(e.message))
    }
}
