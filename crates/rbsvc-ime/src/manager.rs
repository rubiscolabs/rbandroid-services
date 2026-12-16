//! `com.android.internal.view.IInputMethodManager`, the `input_method` service.
//!
//! [`ManagerBinder`] wraps the generated stub: the methods that use Java parcelables the generator cannot map
//! (`InputMethodInfo`, `InputMethodSubtype`, `EditorInfo`, `InputMethodInfoSafeList`, `CursorAnchorInfo`) are
//! intercepted by transaction code and read/written with `crate::parcelables`; everything else is the generated
//! stub calling [`ManagerImpl`].

use std::sync::{Arc, Weak};

use rbaidl::rt::{stub_err, wrong_interface};
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{calling_pid, calling_uid, DeathRecipient, Parcel, Remotable, SpIBinder, Status, FLAG_ONEWAY};
use rbifaces::r#gen::com::android::internal::inputmethod::i_ime_tracker::{IImeTracker, ImeTrackerStub};
use rbifaces::r#gen::com::android::internal::view::i_input_method_manager::{self as imm, IInputMethodManager, InputMethodManagerStub};
use rbime::*;

use crate::future::{self, FutureValue};
use crate::parcelables::*;
use crate::svc::ImeSvc;
use crate::wire::*;

pub const PERM_TEST_INPUT_METHOD: &str = "android.permission.TEST_INPUT_METHOD";
pub const PERM_WRITE_SECURE_SETTINGS: &str = "android.permission.WRITE_SECURE_SETTINGS";
pub const PERM_INTERACT_ACROSS_USERS_FULL: &str = "android.permission.INTERACT_ACROSS_USERS_FULL";
pub const PERM_CONTROL_UI_TRACING: &str = "android.permission.CONTROL_UI_TRACING";

/// The `Binder.getCallingUid()/getCallingPid()` of the call being served.
fn caller() -> (i32, i32) {
    (calling_uid() as i32, calling_pid())
}

/// An error of the core as the exception Android throws; the IME-side errors (stale input, ...) are not thrown.
pub fn map_err(e: ImeError) -> Status {
    match e {
        ImeError::Security(m) => Status::security(m),
        ImeError::IllegalArgument(m) => Status::illegal_argument(m),
        ImeError::IllegalState(m) => Status::illegal_state(m),
        ImeError::StaleInput => Status::illegal_state("stale input"),
        ImeError::NoActiveInput => Status::illegal_state("no active input"),
        ImeError::InvalidImeToken => Status::security("invalid IME token"),
    }
}

struct ClientDeath {
    svc: Weak<ImeSvc>,
    id: ClientId,
}

impl DeathRecipient for ClientDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.svc.upgrade() {
            s.client_died(self.id);
        }
    }
}

impl ImeSvc {
    /// The `input_method` binder service.
    pub fn binder(self: &Arc<Self>) -> SpIBinder {
        SpIBinder::new_local(ManagerBinder { svc: self.clone(), stub: InputMethodManagerStub::new(ManagerImpl { svc: self.clone() }) })
    }

    pub(crate) fn require(&self, permission: &str) -> rbbinder::Result<()> {
        let (uid, pid) = caller();
        if self.perms.check(permission, pid, uid) {
            Ok(())
        } else {
            Err(Status::security(format!("Neither user {uid} nor current process has {permission}.")))
        }
    }

    /// `ClientController.removeClientAsBinder`: the client process died.
    pub fn client_died(&self, id: ClientId) {
        self.with_core(|c| c.remove_client(id));
        let mut r = self.registry();
        r.clients.remove(id.0);
        r.client_death.remove(&id.0);
        if let Some(c) = r.client_fallback.remove(&id.0) {
            r.connections.remove(c);
        }
    }

    /// `addClient(client, fallbackInputConnection, displayId)` for the binder caller.
    pub fn add_client(&self, client: &SpIBinder, fallback: &SpIBinder, display: i32, uid: i32, pid: i32) -> rbbinder::Result<()> {
        let (cid, conn, fresh) = {
            let mut r = self.registry();
            let existing = r.clients.lookup(client);
            let cid = r.clients.intern(client);
            (ClientId(cid), ConnectionId(r.connections.intern(fallback)), existing.is_none())
        };
        let res = self.with_core(|c| c.add_client(cid, conn, display, uid, pid));
        match res {
            Err(e) => {
                if fresh {
                    self.registry().clients.remove(cid.0);
                }
                Err(map_err(e))
            }
            Ok(()) => {
                self.registry().client_fallback.insert(cid.0, conn.0);
                let d: Arc<dyn DeathRecipient> = Arc::new(ClientDeath { svc: self.weak_self.clone(), id: cid });
                match client.link_to_death(d) {
                    Ok(cookie) => {
                        self.registry().client_death.insert(cid.0, cookie);
                    }
                    Err(st) if st == DEAD_OBJECT => self.client_died(cid),
                    Err(_) => {} // a local binder (tests) cannot die
                }
                Ok(())
            }
        }
    }

    /// The core id of a registered client binder.
    pub fn client_id(&self, b: &SpIBinder) -> Option<ClientId> {
        self.registry().clients.lookup(b).map(ClientId)
    }

    /// Number of client binders the service holds (tests).
    #[doc(hidden)]
    pub fn registry_len_for_test(&self) -> usize {
        self.registry().clients.len()
    }

    /// Some registered client (tests).
    #[doc(hidden)]
    pub fn first_client_for_test(&self) -> Option<ClientId> {
        self.registry().clients.first_id().map(ClientId)
    }

    fn window_of(&self, b: &SpIBinder) -> WindowToken {
        self.tokens.window_token(b)
    }

    /// `startInputOrWindowGainedFocus`, arguments already read.
    #[allow(clippy::too_many_arguments)]
    pub fn start_input_or_window_gained_focus(
        &self,
        reason: i32,
        client: &SpIBinder,
        window: Option<&SpIBinder>,
        start_input_flags: i32,
        soft_input_mode: i32,
        window_flags: i32,
        editor: Option<&WireEditorInfo>,
        input_connection: Option<&SpIBinder>,
        target_sdk: i32,
        user_id: i32,
        ime_back_callback: Option<&SpIBinder>,
        ime_requested_visible: bool,
        start_input_seq: i32,
    ) -> rbbinder::Result<()> {
        let cid = self.client_id(client).ok_or_else(|| Status::illegal_argument("unknown client"))?;
        let window_token = window.map(|w| self.window_of(w));
        let connection = input_connection.map(|b| ConnectionId(self.registry().connections.intern(b)));
        let back = ime_back_callback.map(|b| self.registry().back_callbacks.intern(b));
        let args = StartInputArgs {
            reason: StartInputReason::from_i32(reason),
            client: cid,
            window_token,
            start_input_flags,
            soft_input_mode,
            window_flags,
            editor_info: editor.map(WireEditorInfo::to_core),
            input_connection: connection,
            target_sdk_version: target_sdk,
            user_id,
            ime_back_callback: back,
            ime_requested_visible,
            start_input_seq,
        };
        self.with_core(|c| c.start_input_or_window_gained_focus(args)).map(|_| ()).map_err(map_err)
    }

    fn check_user(&self, user: i32) -> rbbinder::Result<()> {
        let (uid, _) = caller();
        if user != USER_CURRENT && user != uid / 100_000 {
            self.require(PERM_INTERACT_ACROSS_USERS_FULL)?;
        }
        Ok(())
    }

    fn tracker_service(&self) -> SpIBinder {
        let mut slot = self.tracker_service.lock().unwrap_or_else(|e| e.into_inner());
        slot.get_or_insert_with(|| SpIBinder::new_local(TrackerBinder { svc: self.weak_self.clone(), stub: ImeTrackerStub::new(TrackerImpl) })).clone()
    }
}

// ------------------------------------------------------------------------------------------------
// the generated-trait part: the methods whose types the generator maps
// ------------------------------------------------------------------------------------------------

pub struct ManagerImpl {
    svc: Arc<ImeSvc>,
}

impl IInputMethodManager for ManagerImpl {
    fn add_client(&self, client: &SpIBinder, inputmethod: &SpIBinder, untrusted_display_id: i32) -> rbbinder::Result<()> {
        let (uid, pid) = caller();
        self.svc.add_client(client, inputmethod, untrusted_display_id, uid, pid)
    }

    fn hide_soft_input_from_server_for_test(&self) -> rbbinder::Result<()> {
        self.svc.require(PERM_TEST_INPUT_METHOD)?;
        self.svc.with_core(|c| c.hide_soft_input_from_server_for_test());
        Ok(())
    }

    fn show_input_method_picker_from_client(&self, client: &SpIBinder, auxiliary_subtype_mode: i32) -> rbbinder::Result<()> {
        let (uid, _) = caller();
        if let Some(cid) = self.svc.client_id(client) {
            self.svc.with_core(|c| c.show_input_method_picker_from_client(cid, uid, auxiliary_subtype_mode));
        }
        Ok(())
    }

    fn show_input_method_picker_from_system(&self, auxiliary_subtype_mode: i32, display_id: i32) -> rbbinder::Result<()> {
        self.svc.require(PERM_WRITE_SECURE_SETTINGS)?;
        self.svc.require(PERM_INTERACT_ACROSS_USERS_FULL)?;
        self.svc.with_core(|c| c.show_input_method_picker_from_system(auxiliary_subtype_mode, display_id));
        Ok(())
    }

    fn is_input_method_picker_shown_for_test(&self) -> rbbinder::Result<bool> {
        self.svc.require(PERM_TEST_INPUT_METHOD)?;
        Ok(self.svc.read_core(|c| c.is_input_method_picker_shown_for_test()))
    }

    fn on_ime_switch_button_click_from_system(&self, display_id: i32) -> rbbinder::Result<()> {
        self.svc.require(PERM_WRITE_SECURE_SETTINGS)?;
        self.svc.require(PERM_INTERACT_ACROSS_USERS_FULL)?;
        let _ = self.svc.with_core(|c| c.on_ime_switch_button_click(display_id));
        Ok(())
    }

    fn should_show_ime_switcher_button_for_test(&self) -> rbbinder::Result<bool> {
        self.svc.require(PERM_TEST_INPUT_METHOD)?;
        Ok(self.svc.read_core(|c| c.should_show_ime_switcher_button_for_test()))
    }

    fn set_explicitly_enabled_input_method_subtypes(&self, ime_id: &str, subtype_hash_codes: &[i32], user_id: i32) -> rbbinder::Result<()> {
        self.svc.check_user(user_id)?;
        let (uid, _) = caller();
        self.svc.with_core(|c| c.set_explicitly_enabled_input_method_subtypes(ime_id, subtype_hash_codes, user_id, uid)).map(|_| ()).map_err(map_err)
    }

    fn get_input_method_window_visible_height(&self, client: &SpIBinder) -> rbbinder::Result<i32> {
        let cid = self.svc.client_id(client).ok_or_else(|| Status::illegal_argument("unknown client"))?;
        self.svc.read_core(|c| c.get_input_method_window_visible_height(cid)).map_err(map_err)
    }

    fn report_perceptible(&self, window_token: &SpIBinder, perceptible: bool) -> rbbinder::Result<()> {
        let w = self.svc.window_of(window_token);
        self.svc.with_core(|c| c.report_perceptible(w, perceptible));
        Ok(())
    }

    fn remove_ime_surface_from_window(&self, window_token: &SpIBinder) -> rbbinder::Result<()> {
        let w = self.svc.window_of(window_token);
        self.svc.with_core(|c| c.remove_ime_surface_from_window(w));
        Ok(())
    }

    fn is_ime_trace_enabled(&self) -> rbbinder::Result<bool> {
        Ok(self.svc.read_core(|c| c.is_ime_trace_enabled()))
    }

    fn start_ime_trace(&self) -> rbbinder::Result<()> {
        self.svc.require(PERM_CONTROL_UI_TRACING)?;
        self.svc.with_core(|c| c.set_ime_trace_enabled(true));
        Ok(())
    }

    fn stop_ime_trace(&self) -> rbbinder::Result<()> {
        self.svc.require(PERM_CONTROL_UI_TRACING)?;
        self.svc.with_core(|c| c.set_ime_trace_enabled(false));
        Ok(())
    }

    fn start_stylus_handwriting(&self, client: &SpIBinder) -> rbbinder::Result<()> {
        if let Some(cid) = self.svc.client_id(client) {
            self.svc.with_core(|c| c.start_stylus_handwriting(cid));
        }
        Ok(())
    }

    fn prepare_stylus_handwriting_delegation(&self, client: &SpIBinder, _user_id: i32, _delegate: &str, _delegator: &str) -> rbbinder::Result<()> {
        if let Some(cid) = self.svc.client_id(client) {
            self.svc.with_core(|c| c.prepare_stylus_handwriting_delegation(cid));
        }
        Ok(())
    }

    fn accept_stylus_handwriting_delegation(&self, client: &SpIBinder, _user_id: i32, _delegate: &str, _delegator: &str, _flags: i32) -> rbbinder::Result<bool> {
        Ok(match self.svc.client_id(client) {
            Some(cid) => self.svc.with_core(|c| c.accept_stylus_handwriting_delegation(cid)),
            None => false,
        })
    }

    fn accept_stylus_handwriting_delegation_async(
        &self,
        _client: &SpIBinder,
        _user_id: i32,
        _delegate: &str,
        _delegator: &str,
        _flags: i32,
        callback: &SpIBinder,
    ) -> rbbinder::Result<()> {
        let cb = self.svc.register_callback(callback.clone());
        self.svc.with_core(|c| c.accept_stylus_handwriting_delegation_async(cb));
        Ok(())
    }

    fn is_stylus_handwriting_available_as_user(&self, user_id: i32, connectionless: bool) -> rbbinder::Result<bool> {
        self.svc.check_user(user_id)?;
        Ok(self.svc.read_core(|c| c.is_stylus_handwriting_available_as_user(user_id, connectionless)))
    }

    fn add_virtual_stylus_id_for_test_session(&self, _client: &SpIBinder) -> rbbinder::Result<()> {
        self.svc.require(PERM_TEST_INPUT_METHOD)
    }

    fn set_stylus_window_idle_timeout_for_test(&self, _client: &SpIBinder, _timeout: i64) -> rbbinder::Result<()> {
        self.svc.require(PERM_TEST_INPUT_METHOD)
    }

    fn get_ime_tracker_service(&self) -> rbbinder::Result<SpIBinder> {
        Ok(self.svc.tracker_service())
    }

    fn set_allowed_imes_by_policy_for_test(&self, _client: &SpIBinder, _allowed_packages: &[String]) -> rbbinder::Result<()> {
        self.svc.require(PERM_TEST_INPUT_METHOD)
    }
}

// ------------------------------------------------------------------------------------------------
// the binder object
// ------------------------------------------------------------------------------------------------

/// The `input_method` service object.
pub struct ManagerBinder {
    svc: Arc<ImeSvc>,
    stub: InputMethodManagerStub<ManagerImpl>,
}

impl ManagerBinder {
    /// The transactions the generated stub cannot do (unmapped Java parcelables).
    fn handle(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, oneway: bool) -> StatusT {
        use imm::transactions as t;
        let svc = &self.svc;
        let r: Result<(), Status> = (|| {
            match code {
                t::GET_CURRENT_INPUT_METHOD_INFO_AS_USER => {
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let info = svc.with_core(|c| c.get_current_input_method_info_as_user(user));
                    Status::write_ok(reply);
                    write_typed(reply, info.as_ref(), |i, p| write_input_method_info(p, i, None));
                }
                t::GET_INPUT_METHOD_LIST => {
                    let (user, direct_boot) = (data.read_i32()?, data.read_i32()?);
                    svc.check_user(user)?;
                    let list = svc.with_core(|c| c.get_input_method_list(user, direct_boot));
                    Status::write_ok(reply);
                    reply.write_i32(1); // typed object: InputMethodInfoSafeList
                    write_input_method_info_safe_list(reply, &list)?;
                }
                t::GET_ENABLED_INPUT_METHOD_LIST => {
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let list = svc.with_core(|c| c.get_enabled_input_method_list(user));
                    Status::write_ok(reply);
                    reply.write_i32(1);
                    write_input_method_info_safe_list(reply, &list)?;
                }
                t::GET_INPUT_METHOD_LIST_LEGACY => {
                    let (user, direct_boot) = (data.read_i32()?, data.read_i32()?);
                    svc.check_user(user)?;
                    let list = svc.with_core(|c| c.get_input_method_list(user, direct_boot));
                    Status::write_ok(reply);
                    write_typed_list(reply, Some(&list), |i, p| write_input_method_info(p, i, None));
                }
                t::GET_ENABLED_INPUT_METHOD_LIST_LEGACY => {
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let list = svc.with_core(|c| c.get_enabled_input_method_list(user));
                    Status::write_ok(reply);
                    write_typed_list(reply, Some(&list), |i, p| write_input_method_info(p, i, None));
                }
                t::GET_ENABLED_INPUT_METHOD_SUBTYPE_LIST => {
                    let imi = data.read_string16()?;
                    let allow_implicit = data.read_bool()?;
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let l = svc.with_core(|c| c.get_enabled_input_method_subtype_list(imi.as_deref(), allow_implicit, user));
                    Status::write_ok(reply);
                    write_typed_list(reply, Some(&l), |s, p| write_subtype(p, s));
                }
                t::GET_LAST_INPUT_METHOD_SUBTYPE => {
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let s = svc.with_core(|c| c.get_last_input_method_subtype(user));
                    Status::write_ok(reply);
                    write_typed(reply, s.as_ref(), |s, p| write_subtype(p, s));
                }
                t::GET_CURRENT_INPUT_METHOD_SUBTYPE => {
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let s = svc.with_core(|c| c.get_current_input_method_subtype(user));
                    Status::write_ok(reply);
                    write_typed(reply, s.as_ref(), |s, p| write_subtype(p, s));
                }
                t::SET_ADDITIONAL_INPUT_METHOD_SUBTYPES => {
                    let id = data.read_string16()?.unwrap_or_default();
                    let subtypes = read_typed_list(data, read_subtype)?.unwrap_or_default();
                    let user = data.read_i32()?;
                    svc.check_user(user)?;
                    let (uid, _) = caller();
                    svc.with_core(|c| c.set_additional_input_method_subtypes(&id, &subtypes, user, uid));
                    Status::write_ok(reply);
                }
                t::START_INPUT_OR_WINDOW_GAINED_FOCUS => {
                    let reason = data.read_i32()?;
                    let client = data.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                    let window = data.read_strong_binder()?;
                    let start_input_flags = data.read_i32()?;
                    let soft_input_mode = data.read_i32()?;
                    let window_flags = data.read_i32()?;
                    let editor = read_typed(data, WireEditorInfo::read)?;
                    let ic = data.read_strong_binder()?;
                    let _a11y = data.read_strong_binder()?;
                    let _computer_control = data.read_strong_binder()?;
                    let target_sdk = data.read_i32()?;
                    let user = data.read_i32()?;
                    let back = if data.read_i32()? != 0 { data.read_strong_binder()? } else { None };
                    let visible = data.read_bool()?;
                    let seq = data.read_i32()?;
                    svc.start_input_or_window_gained_focus(
                        reason,
                        &client,
                        window.as_ref(),
                        start_input_flags,
                        soft_input_mode,
                        window_flags,
                        editor.as_ref(),
                        ic.as_ref(),
                        target_sdk,
                        user,
                        back.as_ref(),
                        visible,
                        seq,
                    )?;
                    Status::write_ok(reply);
                }
                t::START_CONNECTIONLESS_STYLUS_HANDWRITING => {
                    let _client = data.read_strong_binder()?;
                    let _user = data.read_i32()?;
                    let _cai = read_typed(data, read_cursor_anchor_info)?;
                    let _delegate = data.read_string16()?;
                    let _delegator = data.read_string16()?;
                    let cb = data.read_strong_binder()?.ok_or(UNEXPECTED_NULL)?;
                    let cb = svc.register_callback(cb);
                    svc.with_core(|c| c.start_connectionless_stylus_handwriting(cb));
                }
                _ => unreachable!(),
            }
            Ok(())
        })();
        match r {
            Ok(()) => OK,
            Err(e) => {
                // Parcel read errors (`Transport`) are the transaction's status; exceptions go in the reply.
                reply.rewind();
                *reply = Parcel::new();
                stub_err(e, reply, oneway)
            }
        }
    }
}

impl Remotable for ManagerBinder {
    fn descriptor(&self) -> String {
        imm::DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        use imm::transactions as t;
        let oneway = flags & FLAG_ONEWAY != 0;
        match code {
            t::GET_CURRENT_INPUT_METHOD_INFO_AS_USER
            | t::GET_INPUT_METHOD_LIST
            | t::GET_ENABLED_INPUT_METHOD_LIST
            | t::GET_INPUT_METHOD_LIST_LEGACY
            | t::GET_ENABLED_INPUT_METHOD_LIST_LEGACY
            | t::GET_ENABLED_INPUT_METHOD_SUBTYPE_LIST
            | t::GET_LAST_INPUT_METHOD_SUBTYPE
            | t::GET_CURRENT_INPUT_METHOD_SUBTYPE
            | t::SET_ADDITIONAL_INPUT_METHOD_SUBTYPES
            | t::START_INPUT_OR_WINDOW_GAINED_FOCUS
            | t::START_CONNECTIONLESS_STYLUS_HANDWRITING => {
                if !data.enforce_interface(imm::DESCRIPTOR) {
                    return wrong_interface(reply, oneway);
                }
                self.handle(code, data, reply, oneway)
            }
            _ => self.stub.on_transact(code, data, reply, flags),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// IImeTracker: the service that collects ImeTracker statistics; ours ignores them
// ------------------------------------------------------------------------------------------------

struct TrackerImpl;

impl IImeTracker for TrackerImpl {
    fn on_start(&self, _t: &rbabi_window::insets::ImeTrackerToken, _uid: i32, _ty: i32, _origin: i32, _reason: i32, _from_user: bool, _wall: i64, _ts: i64) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_progress(&self, _t: &rbabi_window::insets::ImeTrackerToken, _phase: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_failed(&self, _t: &rbabi_window::insets::ImeTrackerToken, _phase: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_cancelled(&self, _t: &rbabi_window::insets::ImeTrackerToken, _phase: i32) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_shown(&self, _t: &rbabi_window::insets::ImeTrackerToken) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_hidden(&self, _t: &rbabi_window::insets::ImeTrackerToken) -> rbbinder::Result<()> {
        Ok(())
    }
    fn on_dispatched(&self, _t: &rbabi_window::insets::ImeTrackerToken) -> rbbinder::Result<()> {
        Ok(())
    }
}

/// `IImeTracker`: the calls are accepted and dropped; the two test methods complete their future at once
/// (there is never a pending request to wait for).
pub struct TrackerBinder {
    svc: Weak<ImeSvc>,
    stub: ImeTrackerStub<TrackerImpl>,
}

impl Remotable for TrackerBinder {
    fn descriptor(&self) -> String {
        rbifaces::r#gen::com::android::internal::inputmethod::i_ime_tracker::DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        use rbifaces::r#gen::com::android::internal::inputmethod::i_ime_tracker::{transactions as t, DESCRIPTOR};
        match code {
            t::WAIT_UNTIL_NO_PENDING_REQUESTS | t::FINISH_TRACKING_PENDING_REQUESTS => {
                if !data.enforce_interface(DESCRIPTOR) {
                    return wrong_interface(reply, true);
                }
                let allowed = self.svc.upgrade().map(|s| s.require(PERM_TEST_INPUT_METHOD).is_ok()).unwrap_or(false);
                let fut = match future::read_future_arg(data) {
                    Ok(f) => f,
                    Err(e) => return e,
                };
                if allowed {
                    if let Some(f) = fut {
                        let _ = future::complete_future(&f, Ok(FutureValue::Null));
                    }
                }
                OK
            }
            _ => self.stub.on_transact(code, data, reply, flags),
        }
    }
}
