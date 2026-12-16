//! Prompts: permission requests, install / uninstall confirmations and VPN consent, shown by the shell
//! (`com.rubisco.Shell.Prompt`, NEW) and answered back into the service that asked.
//!
//! ```text
//!  PermissionPrompt::request_permissions(id, pkg, perms)   -> Shell.Prompt.RequestPermissions(t id, s pkg, s label, as perms, a{sv})
//!  ShellPrompt::request_user_confirmation(Install)         -> Shell.Prompt.RequestInstall(t id, s pkg, s label, b update, s requester, a{sv})
//!  ShellPrompt::request_user_confirmation(Uninstall)       -> Shell.Prompt.RequestUninstall(t id, s pkg, s label, s requester, b all_users, a{sv})
//!  request_vpn_consent(pkg)                                -> Shell.Prompt.RequestVpn(t id, s pkg, s label, a{sv})
//!
//!  the shell calls us:  com.rubisco.Android.Prompt.AnswerPermissions(t id, a(ss) [(permission, decision)]) -> b
//!                       .AnswerConfirmation(t id, b accepted) -> b      (install, uninstall, VPN)
//!                       .Dismiss(t id) -> b                              (closed without an answer)
//! ```
//! `id` is ours (unique per bridge, never reused); `decision` is `allow`, `allow_once`, `deny`, `deny_forever`.
//! Requests that nobody answered are kept and asked again whenever the shell appears (it may have restarted, or not
//! been up yet): a prompt is never lost, as long as this process lives.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rbperm::PermissionDecision;
use rbpm::host::{ConfirmationKind, ConfirmationRequest};
use rbsvc_perm::traits::PermissionPrompt;
use rbsvc_pm::traits::ShellPrompt;

use crate::config::ShellConfig;
use crate::core::PromptCore;
use crate::dbus::{Bus, Message, MethodError, MethodResult, ObjectHandler, Value, WeakBus};
use crate::labels::AppLabels;
use crate::proto::*;

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Permissions { request_id: u64, package: String, permissions: Vec<String>, user_id: i32 },
    Install { session_id: i32, package: String, label: Option<String>, update: bool, requester: String },
    Uninstall { token: i32, package: String, requester: String, all_users: bool },
    Vpn { package: String, user_id: i32 },
}

#[derive(Default)]
struct State {
    next: u64,
    pending: BTreeMap<u64, Kind>,
}

pub struct PromptBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    labels: Arc<dyn AppLabels>,
    core: Mutex<Option<Arc<dyn PromptCore>>>,
    st: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The wire name of a decision, and back.
pub fn decision_of(s: &str) -> Option<PermissionDecision> {
    Some(match s {
        "allow" => PermissionDecision::Grant,
        "allow_once" => PermissionDecision::GrantOneTime,
        "deny" => PermissionDecision::Deny,
        "deny_forever" => PermissionDecision::DenyAndDontAskAgain,
        _ => return None,
    })
}

impl PromptBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus, labels: Arc<dyn AppLabels>) -> Arc<PromptBridge> {
        let me = Arc::new(PromptBridge { cfg, bus: bus.downgrade(), labels, core: Mutex::new(None), st: Mutex::new(State { next: 1, ..Default::default() }) });
        let w = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if let (Some(m), Some(_)) = (w.upgrade(), owner) {
                m.resend_all();
            }
        });
        bus.export(OWN_PROMPT_PATH, Arc::new(PromptObject(Arc::downgrade(&me))));
        me
    }

    pub fn set_core(&self, c: Arc<dyn PromptCore>) {
        *lock(&self.core) = Some(c);
    }

    /// Prompts waiting for an answer (tests, diagnostics): `(our id, description)`.
    pub fn pending(&self) -> Vec<(u64, String)> {
        lock(&self.st).pending.iter().map(|(k, v)| (*k, format!("{v:?}"))).collect()
    }

    fn core(&self) -> Option<Arc<dyn PromptCore>> {
        lock(&self.core).clone()
    }

    fn label(&self, p: &str) -> String {
        self.labels.label(p).unwrap_or_else(|| p.to_string())
    }

    fn message(&self, id: u64, k: &Kind) -> Message {
        let call = |member: &str, body: Vec<Value>| Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, member).with_body(body);
        match k {
            Kind::Permissions { package, permissions, user_id, .. } => call(
                PROMPT_REQUEST_PERMISSIONS,
                vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::strings(permissions.clone()), Value::dict_sv([("user", Value::i(*user_id))])],
            ),
            Kind::Install { package, label, update, requester, .. } => call(
                PROMPT_REQUEST_INSTALL,
                vec![Value::t(id), Value::s(package), Value::s(label.clone().unwrap_or_else(|| self.label(package))), Value::b(*update), Value::s(requester), Value::empty_dict_sv()],
            ),
            Kind::Uninstall { package, requester, all_users, .. } => call(
                PROMPT_REQUEST_UNINSTALL,
                vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::s(requester), Value::b(*all_users), Value::empty_dict_sv()],
            ),
            Kind::Vpn { package, user_id } => {
                call(PROMPT_REQUEST_VPN, vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::dict_sv([("user", Value::i(*user_id))])])
            }
        }
    }

    fn add(&self, k: Kind) {
        let id = {
            let mut st = lock(&self.st);
            let id = st.next;
            st.next += 1;
            st.pending.insert(id, k.clone());
            id
        };
        self.send(id, &k);
    }

    fn send(&self, id: u64, k: &Kind) {
        if let Some(bus) = self.bus.upgrade() {
            // no reply is awaited: the answer is a call back to us. Not connected / no shell: kept for `resend_all`
            let _ = bus.send_noreply(self.message(id, k));
        }
    }

    fn resend_all(&self) {
        let all: Vec<(u64, Kind)> = lock(&self.st).pending.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (id, k) in all {
            self.send(id, &k);
        }
    }

    pub fn resync(&self) {
        self.resend_all();
    }

    /// A VPN app asked for the user's consent (`rbnet`'s `Effect::RequestVpnConsent`); the answer reaches the
    /// `VpnConsentSink` of the composition.
    pub fn request_vpn_consent(&self, package: &str, user_id: i32) {
        self.add(Kind::Vpn { package: package.to_string(), user_id });
    }

    /// The service withdrew a permission request (the app went away): the prompt is closed.
    pub fn cancel_permission_request(&self, request_id: u64) {
        self.cancel_where(|k| matches!(k, Kind::Permissions { request_id: r, .. } if *r == request_id));
    }

    /// The service withdrew an install session's confirmation.
    pub fn cancel_install(&self, session_id: i32) {
        self.cancel_where(|k| matches!(k, Kind::Install { session_id: s, .. } if *s == session_id));
    }

    fn cancel_where(&self, f: impl Fn(&Kind) -> bool) {
        let gone: Vec<u64> = {
            let mut st = lock(&self.st);
            let ids: Vec<u64> = st.pending.iter().filter(|(_, k)| f(k)).map(|(i, _)| *i).collect();
            for i in &ids {
                st.pending.remove(i);
            }
            ids
        };
        if let Some(bus) = self.bus.upgrade() {
            for id in gone {
                let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_CANCEL).with_body(vec![Value::t(id)]));
            }
        }
    }

    // ---- answers ---------------------------------------------------------------------------------

    fn answer_permissions(&self, id: u64, decisions: Vec<(String, PermissionDecision)>) -> bool {
        let k = {
            let mut st = lock(&self.st);
            match st.pending.get(&id) {
                Some(Kind::Permissions { .. }) => st.pending.remove(&id),
                _ => None,
            }
        };
        let Some(Kind::Permissions { request_id, .. }) = k else { return false };
        if let Some(c) = self.core() {
            c.permissions_answered(request_id, &decisions);
        }
        true
    }

    fn answer_confirmation(&self, id: u64, accepted: bool) -> bool {
        let k = {
            let mut st = lock(&self.st);
            match st.pending.get(&id) {
                Some(Kind::Permissions { .. }) | None => None,
                Some(_) => st.pending.remove(&id),
            }
        };
        let Some(k) = k else { return false };
        if let Some(c) = self.core() {
            match k {
                Kind::Install { session_id, .. } => c.install_answered(session_id, accepted),
                Kind::Uninstall { token, .. } => c.uninstall_answered(token, accepted),
                Kind::Vpn { package, user_id } => c.vpn_answered(&package, user_id, accepted),
                Kind::Permissions { .. } => {}
            }
        }
        true
    }

    fn dismiss(&self, id: u64) -> bool {
        let k = lock(&self.st).pending.remove(&id);
        let Some(k) = k else { return false };
        if let Some(c) = self.core() {
            match k {
                Kind::Permissions { request_id, .. } => c.permissions_cancelled(request_id),
                // closing an install / uninstall dialog is a refusal; a VPN dialog closed is "not granted"
                Kind::Install { session_id, .. } => c.install_answered(session_id, false),
                Kind::Uninstall { token, .. } => c.uninstall_answered(token, false),
                Kind::Vpn { package, user_id } => c.vpn_answered(&package, user_id, false),
            }
        }
        true
    }
}

impl PermissionPrompt for PromptBridge {
    fn request_permissions(&self, request_id: u64, package: &str, user_id: i32, permissions: &[String]) {
        self.add(Kind::Permissions { request_id, package: package.to_string(), permissions: permissions.to_vec(), user_id });
    }
}

impl ShellPrompt for PromptBridge {
    fn request_user_confirmation(&self, req: &ConfirmationRequest) {
        let k = match &req.kind {
            ConfirmationKind::Install { package_name, app_label, is_update, requester_package, .. } => Kind::Install {
                session_id: req.session_id,
                package: package_name.clone().unwrap_or_default(),
                label: app_label.clone(),
                update: *is_update,
                requester: requester_package.clone(),
            },
            ConfirmationKind::Uninstall { package_name, requester_package, all_users } => {
                Kind::Uninstall { token: req.session_id, package: package_name.clone(), requester: requester_package.clone(), all_users: *all_users }
            }
        };
        self.add(k);
    }

    fn cancel_user_confirmation(&self, session_id: i32) {
        self.cancel_install(session_id);
    }
}

// =============================================================================================
// com.rubisco.Android.Prompt
// =============================================================================================

struct PromptObject(std::sync::Weak<PromptBridge>);

const PROMPT_XML: &str = r#"<interface name="com.rubisco.Android.Prompt">
  <method name="AnswerPermissions"><arg type="t" name="id" direction="in"/><arg type="a(ss)" name="decisions" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AnswerConfirmation"><arg type="t" name="id" direction="in"/><arg type="b" name="accepted" direction="in"/><arg type="b" direction="out"/></method>
  <method name="Dismiss"><arg type="t" name="id" direction="in"/><arg type="b" direction="out"/></method>
</interface>
"#;

impl ObjectHandler for PromptObject {
    fn introspect(&self) -> String {
        PROMPT_XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        let p = self.0.upgrade().ok_or_else(|| MethodError::failed("shutting down"))?;
        if c.interface.as_deref().is_some_and(|i| i != OWN_PROMPT_IFACE) {
            return Err(MethodError::unknown_method(c.member.as_deref().unwrap_or("")));
        }
        if p.cfg.verify_sender {
            let owner = p.bus.upgrade().and_then(|b| b.owner_of(&p.cfg.shell_name));
            if c.sender.is_none() || c.sender != owner {
                return Err(MethodError::access_denied("only the shell may answer prompts"));
            }
        }
        let id = c.body.first().and_then(Value::as_u64).ok_or_else(|| MethodError::invalid_args("id (t)"))?;
        match c.member.as_deref().unwrap_or("") {
            "AnswerPermissions" => {
                let arr = c.body.get(1).and_then(Value::as_array).ok_or_else(|| MethodError::invalid_args("decisions (a(ss))"))?;
                let mut ds = vec![];
                for e in arr {
                    let f = e.as_struct().ok_or_else(|| MethodError::invalid_args("decision struct"))?;
                    let (perm, d) = (f.first().and_then(Value::as_str), f.get(1).and_then(Value::as_str));
                    let d = d.and_then(decision_of).ok_or_else(|| MethodError::invalid_args("decision must be allow, allow_once, deny or deny_forever"))?;
                    ds.push((perm.ok_or_else(|| MethodError::invalid_args("permission"))?.to_string(), d));
                }
                Ok(vec![Value::b(p.answer_permissions(id, ds))])
            }
            "AnswerConfirmation" => {
                let acc = c.body.get(1).and_then(Value::as_bool).ok_or_else(|| MethodError::invalid_args("accepted (b)"))?;
                Ok(vec![Value::b(p.answer_confirmation(id, acc))])
            }
            "Dismiss" => Ok(vec![Value::b(p.dismiss(id))]),
            other => Err(MethodError::unknown_method(other)),
        }
    }
}
