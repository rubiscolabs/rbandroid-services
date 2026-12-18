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
    Install { session_id: i32, package: String, label: Option<String>, update: bool, requester: String, icon: Option<String>, icon_file: Option<std::path::PathBuf> },
    Uninstall { token: i32, package: String, requester: String, all_users: bool },
    Vpn { package: String, user_id: i32 },
    /// "`package` wants to route your whole device": `VpnScope::System` asked for by somebody who is not the shell.
    VpnScope { package: String, user_id: i32 },
}

#[derive(Default)]
struct State {
    next: u64,
    pending: BTreeMap<u64, Kind>,
}

/// A biometric prompt that is up: its text (for a resend when the shell appears) and what to tell when the user leaves it.
struct BioEntry {
    text: rbshell_api::biometrics::BioPromptText,
    state: Option<(String, String)>,
    on_exit: Arc<dyn Fn(rbshell_api::biometrics::BioPromptExit) + Send + Sync>,
}

pub struct PromptBridge {
    bio: Mutex<BTreeMap<u64, BioEntry>>,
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
        let _ = std::fs::remove_dir_all(cfg.icons_dir.join("pending")); // icons of install dialogs that a restart left behind
        let me = Arc::new(PromptBridge { bio: Mutex::new(BTreeMap::new()), cfg, bus: bus.downgrade(), labels, core: Mutex::new(None), st: Mutex::new(State { next: 1, ..Default::default() }) });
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

    /// `a{sv}` options of a dialog: `extra` plus `icon` (PNG path the shell can read) when `icon` is known.
    fn options(&self, icon: Option<String>, mut extra: Vec<(&'static str, Value)>) -> Value {
        if let Some(i) = icon {
            extra.push(("icon", Value::s(i)));
        }
        if extra.is_empty() {
            Value::empty_dict_sv()
        } else {
            Value::dict_sv(extra)
        }
    }

    /// The preview icon file of a finished install dialog goes.
    fn drop_icon(k: &Kind) {
        if let Kind::Install { icon_file: Some(f), .. } = k {
            let _ = std::fs::remove_file(f);
        }
    }

    fn message(&self, id: u64, k: &Kind) -> Message {
        let call = |member: &str, body: Vec<Value>| Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, member).with_body(body);
        match k {
            Kind::Permissions { package, permissions, user_id, .. } => call(
                PROMPT_REQUEST_PERMISSIONS,
                vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::strings(permissions.clone()), self.options(self.labels.icon(package), vec![("user", Value::i(*user_id))])],
            ),
            Kind::Install { package, label, update, requester, icon, .. } => call(
                PROMPT_REQUEST_INSTALL,
                vec![Value::t(id), Value::s(package), Value::s(label.clone().unwrap_or_else(|| self.label(package))), Value::b(*update), Value::s(requester), self.options(icon.clone().or_else(|| self.labels.icon(package)), vec![])],
            ),
            Kind::Uninstall { package, requester, all_users, .. } => call(
                PROMPT_REQUEST_UNINSTALL,
                vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::s(requester), Value::b(*all_users), self.options(self.labels.icon(package), vec![])],
            ),
            Kind::Vpn { package, user_id } => {
                call(PROMPT_REQUEST_VPN, vec![Value::t(id), Value::s(package), Value::s(self.label(package)), self.options(self.labels.icon(package), vec![("user", Value::i(*user_id))])])
            }
            Kind::VpnScope { package, user_id } => call(
                PROMPT_REQUEST_VPN_SCOPE,
                vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::dict_sv([("user", Value::i(*user_id)), ("scope", Value::s("system"))])],
            ),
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
        let bios: Vec<(u64, rbshell_api::biometrics::BioPromptText, Option<(String, String)>)> = lock(&self.bio).iter().map(|(k, v)| (*k, v.text.clone(), v.state.clone())).collect();
        for (id, text, state) in bios {
            self.send_biometric(id, &text);
            if let Some((st, msg)) = state {
                self.send_biometric_state(id, &st, &msg);
            }
        }
    }

    fn send_biometric(&self, id: u64, t: &rbshell_api::biometrics::BioPromptText) {
        let Some(bus) = self.bus.upgrade() else { return };
        let label = if t.package.is_empty() { String::new() } else { self.label(&t.package) };
        let opts = Value::dict_sv([
            ("title", Value::s(&t.title)),
            ("subtitle", Value::s(&t.subtitle)),
            ("description", Value::s(&t.description)),
            ("negative", Value::s(&t.negative_text)),
            ("credential", Value::b(t.credential_allowed)),
            ("modalities", Value::strings(t.modalities.clone())),
            ("confirmation", Value::b(t.confirmation_required)),
        ]);
        let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_REQUEST_BIOMETRIC).with_body(vec![Value::t(id), Value::s(&t.package), Value::s(label), opts]));
    }

    fn send_biometric_state(&self, id: u64, state: &str, message: &str) {
        if let Some(bus) = self.bus.upgrade() {
            let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_BIOMETRIC_STATE).with_body(vec![Value::t(id), Value::s(state), Value::s(message)]));
        }
    }

    /// A `BiometricPrompt`: the shell shows the dialog; `on_exit` hears how the user left it (negative button / back =
    /// `Dismissed` through `Dismiss(id)`, "Use passcode" = `UseCredential` through `AnswerConfirmation(id, true)`).
    pub fn request_biometric(&self, text: rbshell_api::biometrics::BioPromptText, on_exit: Arc<dyn Fn(rbshell_api::biometrics::BioPromptExit) + Send + Sync>) -> u64 {
        let id = {
            let mut st = lock(&self.st);
            let id = st.next;
            st.next += 1;
            id
        };
        lock(&self.bio).insert(id, BioEntry { text: text.clone(), state: None, on_exit });
        self.send_biometric(id, &text);
        id
    }

    pub fn update_biometric(&self, id: u64, state: &str, message: &str) {
        if let Some(e) = lock(&self.bio).get_mut(&id) {
            e.state = Some((state.to_string(), message.to_string()));
        }
        self.send_biometric_state(id, state, message);
    }

    /// The service closes the prompt (success, error, cancelled).
    pub fn close_biometric(&self, id: u64) {
        if lock(&self.bio).remove(&id).is_some() {
            if let Some(bus) = self.bus.upgrade() {
                let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_CANCEL).with_body(vec![Value::t(id)]));
            }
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

    /// Somebody (not the shell) asked to route the whole device through this VPN (rbnet's `Effect::RequestVpnScopeConsent`).
    pub fn request_vpn_scope_consent(&self, package: &str, user_id: i32) {
        self.add(Kind::VpnScope { package: package.to_string(), user_id });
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
                if let Some(k) = st.pending.remove(i) {
                    Self::drop_icon(&k);
                }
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
        let bio = lock(&self.bio).remove(&id);
        if let Some(b) = bio {
            (b.on_exit)(if accepted { rbshell_api::biometrics::BioPromptExit::UseCredential } else { rbshell_api::biometrics::BioPromptExit::Dismissed });
            return true;
        }
        let k = {
            let mut st = lock(&self.st);
            match st.pending.get(&id) {
                Some(Kind::Permissions { .. }) | None => None,
                Some(_) => st.pending.remove(&id),
            }
        };
        let Some(k) = k else { return false };
        Self::drop_icon(&k);
        if let Some(c) = self.core() {
            match k {
                Kind::Install { session_id, .. } => c.install_answered(session_id, accepted),
                Kind::Uninstall { token, .. } => c.uninstall_answered(token, accepted),
                Kind::Vpn { package, user_id } => c.vpn_answered(&package, user_id, accepted),
                Kind::VpnScope { package, user_id } => c.vpn_scope_answered(&package, user_id, accepted),
                Kind::Permissions { .. } => {}
            }
        }
        true
    }

    fn dismiss(&self, id: u64) -> bool {
        let bio = lock(&self.bio).remove(&id);
        if let Some(b) = bio {
            (b.on_exit)(rbshell_api::biometrics::BioPromptExit::Dismissed);
            return true;
        }
        let k = lock(&self.st).pending.remove(&id);
        let Some(k) = k else { return false };
        Self::drop_icon(&k);
        if let Some(c) = self.core() {
            match k {
                Kind::Permissions { request_id, .. } => c.permissions_cancelled(request_id),
                // closing an install / uninstall dialog is a refusal; a VPN dialog closed is "not granted"
                Kind::Install { session_id, .. } => c.install_answered(session_id, false),
                Kind::Uninstall { token, .. } => c.uninstall_answered(token, false),
                Kind::Vpn { package, user_id } => c.vpn_answered(&package, user_id, false),
                Kind::VpnScope { package, user_id } => c.vpn_scope_answered(&package, user_id, false),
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
            ConfirmationKind::Install { package_name, app_label, is_update, requester_package, apk_path, .. } => {
                // the APK's own name and icon (what the user is about to install), the installer's label as the fallback
                let preview = apk_path.as_deref().and_then(|a| self.labels.preview_apk(std::path::Path::new(a), &format!("install-{}", req.session_id)));
                let (label, icon, icon_file) = match preview {
                    Some((l, i)) => (Some(l), i.as_ref().map(|i| i.0.clone()), i.map(|i| i.1)),
                    None => (app_label.clone(), None, None),
                };
                Kind::Install {
                    session_id: req.session_id,
                    package: package_name.clone().unwrap_or_default(),
                    label,
                    update: *is_update,
                    requester: requester_package.clone(),
                    icon,
                    icon_file,
                }
            }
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
