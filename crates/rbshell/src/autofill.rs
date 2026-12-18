//! The autofill UI in the Rubisco shell: suggestions in the keyboard's strip (or a dialog), the save prompt, the "make X your autofill
//! provider" prompt, and the control object the settings app uses.
//!
//! ```text
//!  AutofillSvc (rbsvc-autofill)                           the shell (Flutter + Zig)
//!   ShellAutofill::show_suggestions  --Keyboard.SetSuggestions(app_id, field, set_id, [(label, sub, icon, kind)]) -> b shown-->
//!                                      (false / no such method / no shell: Prompt.RequestAutofill(set_id, package, label, items, {}) instead)
//!   <--- signal Keyboard.SuggestionChosen(app_id, set_id, index) | com.rubisco.Android.Autofill.AnswerSuggestion(set_id, index) ---
//!   ShellAutofill::hide_suggestions   --Keyboard.ClearSuggestions(app_id, set_id) | Prompt.Cancel(set_id)-->
//!   ShellAutofill::prompt_save        --Prompt.RequestAutofillSave(id, package, label, provider, save_type, [(kind, preview)], {})-->
//!   <--- com.rubisco.Android.Autofill.AnswerSave(id, accepted) ---
//!   settings app --com.rubisco.Android.Autofill.SetService(component)-->  Prompt.RequestAutofillService(id, component, label, {}) -->
//!   <--- AnswerService(id, accepted)   (the shell itself may set it directly: it is the user)
//! ```
//! Only the shell (the owner of `com.rubisco.Shell`) may answer prompts and suggestions: `verify_sender` as everywhere in this crate.
//! A suggestion set or a prompt nobody answered is shown again when the shell appears.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rbautofill::core::{SavePrompt, Suggestion, SuggestionKind, SuggestionSet};
use rbautofill::model::{AutofillId, Virtual};
use rbautofill::provider::{CredentialProviders, ProviderInfo};
use rbsvc_autofill::traits::ShellAutofill;

use crate::config::ShellConfig;
use crate::credproviders::Registry;
use crate::dbus::{Bus, Message, MethodError, MethodResult, ObjectHandler, Type, Value, WeakBus};
use crate::labels::AppLabels;
use crate::proto::*;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the bridge calls back into (implemented over `AutofillSvc` in rbserver, a fake in the tests).
pub trait AutofillCoreApi: Send + Sync {
    fn suggestion_chosen(&self, session: i32, set_id: u64, index: usize);
    fn suggestions_dismissed(&self, session: i32, set_id: u64);
    fn save_decided(&self, session: i32, accepted: bool);
    /// The selected autofill service as `Settings.Secure.AUTOFILL_SERVICE` writes it (`None`: off).
    fn service(&self) -> Option<String>;
    fn set_service(&self, component: Option<&str>) -> Result<(), String>;
    /// `(component, label)` of every installed Android autofill service.
    fn services(&self) -> Vec<(String, String)>;
}

/// What the bridge calls back into for the credential selector (`rbsvc_autofill::credential::CredentialSvc`).
pub trait CredentialCoreApi: Send + Sync {
    fn selected(&self, req: u64, index: usize);
    fn dismissed(&self, req: u64);
}

enum Shown {
    /// In the keyboard's strip.
    Keyboard,
    /// As a dialog (`Prompt.RequestAutofill`).
    Dialog,
    /// Neither yet (the shell is away).
    Pending,
}

struct SetInfo {
    session: i32,
    app_id: String,
    set: SuggestionSet,
    shown: Shown,
}

#[derive(Default)]
struct State {
    sets: BTreeMap<u64, SetInfo>,
    saves: BTreeMap<u64, (i32, SavePrompt)>,
    service_asks: BTreeMap<u64, String>,
    /// Open credential selectors: request -> (package, kind, entries) (shown again when the shell appears).
    creds: BTreeMap<u64, (String, u32, Vec<(String, String, String, u32)>)>,
    next: u64,
}

pub struct AutofillBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    labels: Arc<dyn AppLabels>,
    core: Mutex<Option<Arc<dyn AutofillCoreApi>>>,
    cred_core: Mutex<Option<Arc<dyn CredentialCoreApi>>>,
    registry: Mutex<Option<Arc<Registry>>>,
    st: Mutex<State>,
}

fn field_key(id: &AutofillId) -> String {
    match id.virtual_id {
        None => format!("{}", id.view_id),
        Some(Virtual::Int(v)) => format!("{}/{v}", id.view_id),
        Some(Virtual::Long(v)) => format!("{}/{v}", id.view_id),
    }
}

fn items_value(items: &[Suggestion]) -> Value {
    let t = Type::parse_all("(sssu)").expect("signature").remove(0);
    Value::Array(
        t,
        items
            .iter()
            .map(|i| Value::Struct(vec![Value::s(&i.label), Value::s(i.sublabel.clone().unwrap_or_default()), Value::s(i.icon.clone().unwrap_or_default()), Value::u(if i.kind == SuggestionKind::Unlock { 1 } else { 0 })]))
            .collect(),
    )
}

impl AutofillBridge {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus, labels: Arc<dyn AppLabels>) -> Arc<AutofillBridge> {
        let me = Arc::new(AutofillBridge { cfg, bus: bus.downgrade(), labels, core: Mutex::new(None), cred_core: Mutex::new(None), registry: Mutex::new(None), st: Mutex::new(State { next: 1 << 40, ..Default::default() }) });
        let sig = |member: &str| crate::dbus::MatchRule::signal(KEYBOARD_IFACE, member).path(KEYBOARD_PATH);
        let w = Arc::downgrade(&me);
        bus.subscribe(sig(KB_SIG_SUGGESTION_CHOSEN), move |m| {
            if let Some(me) = w.upgrade() {
                me.on_chosen(m);
            }
        });
        let w = Arc::downgrade(&me);
        bus.subscribe(sig(KB_SIG_SUGGESTIONS_DISMISSED), move |m| {
            if let Some(me) = w.upgrade() {
                me.on_dismissed(m);
            }
        });
        let w = Arc::downgrade(&me);
        bus.watch_name(&me.cfg.shell_name, move |owner| {
            if let (Some(me), Some(_)) = (w.upgrade(), owner) {
                me.resend_all();
            }
        });
        bus.export(OWN_AUTOFILL_PATH, Arc::new(AutofillObject(Arc::downgrade(&me))));
        me
    }

    pub fn set_core(&self, c: Arc<dyn AutofillCoreApi>) {
        *lock(&self.core) = Some(c);
    }

    pub fn set_credential_core(&self, c: Arc<dyn CredentialCoreApi>) {
        *lock(&self.cred_core) = Some(c);
    }

    pub fn set_registry(&self, r: Arc<Registry>) {
        *lock(&self.registry) = Some(r);
    }

    fn core(&self) -> Option<Arc<dyn AutofillCoreApi>> {
        lock(&self.core).clone()
    }

    fn app_id(&self, package: &str) -> String {
        format!("{}{}", self.cfg.app_id_prefix, package)
    }

    fn label(&self, p: &str) -> String {
        self.labels.label(p).unwrap_or_else(|| p.to_string())
    }

    /// Suggestion sets and prompts waiting for the user (tests, diagnostics): `(set id, items)`.
    pub fn pending_sets(&self) -> Vec<(u64, Vec<String>)> {
        lock(&self.st).sets.iter().map(|(k, v)| (*k, v.set.items.iter().map(|i| i.label.clone()).collect())).collect()
    }
    pub fn pending_saves(&self) -> Vec<u64> {
        lock(&self.st).saves.keys().copied().collect()
    }

    fn from_shell(&self, m: &Message) -> bool {
        if !self.cfg.verify_sender {
            return true;
        }
        let owner = self.bus.upgrade().and_then(|b| b.owner_of(&self.cfg.shell_name));
        m.sender.is_some() && m.sender == owner
    }

    // ---- showing ----------------------------------------------------------------------------------

    fn present(self: &Arc<Self>, set_id: u64) {
        let info = {
            let st = lock(&self.st);
            st.sets.get(&set_id).map(|i| (i.app_id.clone(), i.set.clone()))
        };
        let Some((app_id, set)) = info else { return };
        let me = self.clone();
        // the shell may take a moment (or be away): never block the service's effect thread
        std::thread::spawn(move || {
            let Some(bus) = me.bus.upgrade() else { return };
            let call = |member: &str, body: Vec<Value>| Message::method_call(&me.cfg.shell_name, KEYBOARD_PATH, KEYBOARD_IFACE, member).with_body(body);
            let kb = bus.call(call(KB_SET_SUGGESTIONS, vec![Value::s(&app_id), Value::s(field_key(&set.field)), Value::t(set_id), items_value(&set.items)]), Some(Duration::from_millis(1500)));
            let shown_in_keyboard = matches!(&kb, Ok(r) if r.body.first().and_then(Value::as_bool).unwrap_or(false));
            let how = if shown_in_keyboard {
                Shown::Keyboard
            } else if bus.owner_of(&me.cfg.shell_name).is_some() {
                // no strip for this app (the keyboard is not up, or this shell has none): a dialog
                let p = Message::method_call(&me.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_REQUEST_AUTOFILL).with_body(vec![
                    Value::t(set_id),
                    Value::s(&set.package),
                    Value::s(me.label(&set.package)),
                    items_value(&set.items),
                    Value::dict_sv([("provider", Value::s(&set.provider_label)), ("field", Value::s(field_key(&set.field)))]),
                ]);
                let _ = bus.send_noreply(p.no_reply());
                Shown::Dialog
            } else {
                Shown::Pending
            };
            if let Some(i) = lock(&me.st).sets.get_mut(&set_id) {
                i.shown = how;
            }
        });
    }

    fn resend_all(self: &Arc<Self>) {
        let ids: Vec<u64> = lock(&self.st).sets.iter().filter(|(_, i)| matches!(i.shown, Shown::Pending)).map(|(k, _)| *k).collect();
        for id in ids {
            self.present(id);
        }
        let saves: Vec<(u64, SavePrompt)> = lock(&self.st).saves.iter().map(|(k, v)| (*k, v.1.clone())).collect();
        for (id, p) in saves {
            self.send_save(id, &p);
        }
        let creds: Vec<(u64, (String, u32, Vec<(String, String, String, u32)>))> = lock(&self.st).creds.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (id, (package, kind, entries)) in creds {
            self.send_cred(id, &package, kind, &entries);
        }
        let asks: Vec<(u64, String)> = lock(&self.st).service_asks.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (id, c) in asks {
            self.send_service_ask(id, &c);
        }
    }

    fn send_save(&self, id: u64, p: &SavePrompt) {
        let Some(bus) = self.bus.upgrade() else { return };
        let fields = Value::Array(
            Type::parse_all("(ss)").expect("signature").remove(0),
            p.fields.iter().map(|(k, v)| Value::Struct(vec![Value::s(format!("{k:?}").to_lowercase()), Value::s(v)])).collect(),
        );
        let m = Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_REQUEST_AUTOFILL_SAVE).with_body(vec![
            Value::t(id),
            Value::s(&p.package),
            Value::s(self.label(&p.package)),
            Value::s(&p.provider_label),
            Value::u(p.save_type as u32),
            fields,
            Value::dict_sv([("description", Value::s(p.description.clone().unwrap_or_default()))]),
        ]);
        let _ = bus.send_noreply(m.no_reply());
    }

    fn send_cred(&self, id: u64, package: &str, kind: u32, entries: &[(String, String, String, u32)]) {
        let Some(bus) = self.bus.upgrade() else { return };
        let v = Value::Array(
            Type::parse_all("(sssu)").expect("signature").remove(0),
            entries.iter().map(|(t, s, p, k)| Value::Struct(vec![Value::s(t), Value::s(s), Value::s(p), Value::u(*k)])).collect(),
        );
        let m = Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_REQUEST_CREDENTIAL).with_body(vec![Value::t(id), Value::s(package), Value::s(self.label(package)), Value::u(kind), v, Value::empty_dict_sv()]);
        let _ = bus.send_noreply(m.no_reply());
    }

    /// The credential selector (`Prompt.RequestCredential(t req, s package, s label, u kind, a(sssu) entries, a{sv})`; `kind` 0 = get, 1 = create;
    /// an entry is `(title, subtitle, provider, kind)`, kind 0 credential, 1 create, 2 action, 3 authentication, 4 remote).
    pub fn cred_show(&self, req: u64, package: &str, kind: u32, entries: Vec<(String, String, String, u32)>) {
        lock(&self.st).creds.insert(req, (package.to_string(), kind, entries.clone()));
        self.send_cred(req, package, kind, &entries);
    }

    pub fn cred_hide(&self, req: u64) {
        if lock(&self.st).creds.remove(&req).is_some() {
            if let Some(bus) = self.bus.upgrade() {
                let m = Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_CANCEL).with_body(vec![Value::t(req)]);
                let _ = bus.send_noreply(m.no_reply());
            }
        }
    }

    fn send_service_ask(&self, id: u64, component: &str) {
        let Some(bus) = self.bus.upgrade() else { return };
        let label = component.split('/').next().map(|p| self.label(p)).unwrap_or_default();
        let m = Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_REQUEST_AUTOFILL_SERVICE).with_body(vec![Value::t(id), Value::s(component), Value::s(label), Value::empty_dict_sv()]);
        let _ = bus.send_noreply(m.no_reply());
    }

    // ---- answers ----------------------------------------------------------------------------------

    fn on_chosen(&self, m: &Message) {
        if !self.from_shell(m) {
            return;
        }
        let (Some(set_id), Some(index)) = (m.body.get(1).and_then(Value::as_u64), m.body.get(2).and_then(Value::as_u32)) else { return };
        self.answer_suggestion(set_id, index as usize);
    }

    fn on_dismissed(&self, m: &Message) {
        if !self.from_shell(m) {
            return;
        }
        if let Some(set_id) = m.body.get(1).and_then(Value::as_u64) {
            self.dismiss_suggestions(set_id);
        }
    }

    fn answer_suggestion(&self, set_id: u64, index: usize) -> bool {
        let session = lock(&self.st).sets.remove(&set_id).map(|i| i.session);
        let (Some(s), Some(c)) = (session, self.core()) else { return false };
        c.suggestion_chosen(s, set_id, index);
        true
    }

    fn dismiss_suggestions(&self, set_id: u64) -> bool {
        let session = lock(&self.st).sets.remove(&set_id).map(|i| i.session);
        let (Some(s), Some(c)) = (session, self.core()) else { return false };
        c.suggestions_dismissed(s, set_id);
        true
    }

    fn answer_save(&self, id: u64, accepted: bool) -> bool {
        let s = lock(&self.st).saves.remove(&id).map(|x| x.0);
        let (Some(s), Some(c)) = (s, self.core()) else { return false };
        c.save_decided(s, accepted);
        true
    }
}

impl AutofillBridge {
    pub fn show(self: &Arc<Self>, set: &SuggestionSet) {
        let app_id = self.app_id(&set.package);
        // a new set for a session replaces its old one
        let old: Vec<u64> = lock(&self.st).sets.iter().filter(|(_, i)| i.session == set.session).map(|(k, _)| *k).collect();
        for o in old {
            self.hide(set.session, o);
        }
        lock(&self.st).sets.insert(set.set_id, SetInfo { session: set.session, app_id, set: set.clone(), shown: Shown::Pending });
        self.present(set.set_id);
    }

    pub fn hide(&self, _session: i32, set_id: u64) {
        let info = lock(&self.st).sets.remove(&set_id);
        let (Some(i), Some(bus)) = (info, self.bus.upgrade()) else { return };
        match i.shown {
            Shown::Keyboard | Shown::Pending => {
                let m = Message::method_call(&self.cfg.shell_name, KEYBOARD_PATH, KEYBOARD_IFACE, KB_CLEAR_SUGGESTIONS).with_body(vec![Value::s(&i.app_id), Value::t(set_id)]);
                let _ = bus.send_noreply(m.no_reply());
            }
            Shown::Dialog => {
                let m = Message::method_call(&self.cfg.shell_name, PROMPT_PATH, PROMPT_IFACE, PROMPT_CANCEL).with_body(vec![Value::t(set_id)]);
                let _ = bus.send_noreply(m.no_reply());
            }
        }
    }

    pub fn save_prompt(&self, p: &SavePrompt) {
        let id = {
            let mut st = lock(&self.st);
            st.next += 1;
            let id = st.next;
            st.saves.insert(id, (p.session, p.clone()));
            id
        };
        self.send_save(id, p);
    }

    pub fn ended(&self, session: i32) {
        let ids: Vec<u64> = lock(&self.st).sets.iter().filter(|(_, i)| i.session == session).map(|(k, _)| *k).collect();
        for id in ids {
            self.hide(session, id);
        }
    }
}

/// The bridge as the `ShellAutofill` of the autofill service.
pub struct AutofillShell(pub Arc<AutofillBridge>);

impl ShellAutofill for AutofillShell {
    fn show_suggestions(&self, set: &SuggestionSet) {
        self.0.show(set);
    }
    fn hide_suggestions(&self, session: i32, set_id: u64) {
        self.0.hide(session, set_id);
    }
    fn prompt_save(&self, p: &SavePrompt) {
        self.0.save_prompt(p);
    }
    fn session_ended(&self, session: i32) {
        self.0.ended(session);
    }
}

// =============================================================================================
// com.rubisco.Android.Autofill
// =============================================================================================

struct AutofillObject(std::sync::Weak<AutofillBridge>);

const XML: &str = r#"<interface name="com.rubisco.Android.Autofill">
  <method name="AnswerSuggestion"><arg type="t" name="set_id" direction="in"/><arg type="u" name="index" direction="in"/><arg type="b" direction="out"/></method>
  <method name="DismissSuggestions"><arg type="t" name="set_id" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AnswerSave"><arg type="t" name="id" direction="in"/><arg type="b" name="accepted" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AnswerService"><arg type="t" name="id" direction="in"/><arg type="b" name="accepted" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AnswerCredential"><arg type="t" name="req" direction="in"/><arg type="i" name="index" direction="in"/><arg type="b" direction="out"/></method>
  <method name="GetService"><arg type="s" direction="out"/></method>
  <method name="SetService"><arg type="s" name="component" direction="in"/><arg type="s" name="result" direction="out"/></method>
  <method name="ListServices"><arg type="a(sss)" name="services" direction="out"/></method>
  <method name="ListProviders"><arg type="a(sssbb)" name="providers" direction="out"/></method>
</interface>
"#;

impl ObjectHandler for AutofillObject {
    fn introspect(&self) -> String {
        XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        let me = self.0.upgrade().ok_or_else(|| MethodError::failed("shutting down"))?;
        if c.interface.as_deref().is_some_and(|i| i != OWN_AUTOFILL_IFACE) {
            return Err(MethodError::unknown_method(c.member.as_deref().unwrap_or("")));
        }
        let member = c.member.as_deref().unwrap_or("");
        let shell = |what: &str| if me.from_shell(c) { Ok(()) } else { Err(MethodError::access_denied(format!("only the shell may {what}"))) };
        let t0 = c.body.first().and_then(Value::as_u64);
        match member {
            "AnswerSuggestion" => {
                shell("answer suggestions")?;
                let (Some(id), Some(i)) = (t0, c.body.get(1).and_then(Value::as_u32)) else { return Err(MethodError::invalid_args("(t set_id, u index)")) };
                Ok(vec![Value::b(me.answer_suggestion(id, i as usize))])
            }
            "DismissSuggestions" => {
                shell("dismiss suggestions")?;
                Ok(vec![Value::b(me.dismiss_suggestions(t0.ok_or_else(|| MethodError::invalid_args("(t set_id)"))?))])
            }
            "AnswerSave" => {
                shell("answer the save prompt")?;
                let (Some(id), Some(a)) = (t0, c.body.get(1).and_then(Value::as_bool)) else { return Err(MethodError::invalid_args("(t id, b accepted)")) };
                Ok(vec![Value::b(me.answer_save(id, a))])
            }
            "AnswerService" => {
                shell("answer the provider prompt")?;
                let (Some(id), Some(a)) = (t0, c.body.get(1).and_then(Value::as_bool)) else { return Err(MethodError::invalid_args("(t id, b accepted)")) };
                let comp = lock(&me.st).service_asks.remove(&id);
                let (Some(comp), Some(core)) = (comp, me.core()) else { return Ok(vec![Value::b(false)]) };
                if a {
                    core.set_service(if comp.is_empty() { None } else { Some(&comp) }).map_err(MethodError::failed)?;
                }
                Ok(vec![Value::b(true)])
            }
            "AnswerCredential" => {
                shell("answer the credential selector")?;
                let (Some(req), Some(i)) = (t0, c.body.get(1).and_then(Value::as_i32)) else { return Err(MethodError::invalid_args("(t req, i index)")) };
                let known = lock(&me.st).creds.remove(&req).is_some();
                let core = lock(&me.cred_core).clone();
                if let (true, Some(core)) = (known, core) {
                    if i < 0 { core.dismissed(req) } else { core.selected(req, i as usize) }
                }
                Ok(vec![Value::b(known)])
            }
            "GetService" => Ok(vec![Value::s(me.core().and_then(|c| c.service()).unwrap_or_default())]),
            "SetService" => {
                let comp = c.body.first().and_then(Value::as_str).ok_or_else(|| MethodError::invalid_args("(s component)"))?.to_string();
                let core = me.core().ok_or_else(|| MethodError::failed("no autofill service"))?;
                if me.from_shell(c) {
                    // the shell is the user: no second question
                    core.set_service(if comp.is_empty() || comp == "none" { None } else { Some(&comp) }).map_err(MethodError::failed)?;
                    return Ok(vec![Value::s("ok")]);
                }
                // anybody else (the settings app, the app asking `ACTION_REQUEST_SET_AUTOFILL_SERVICE`) needs the user's yes
                let id = {
                    let mut st = lock(&me.st);
                    st.next += 1;
                    let id = st.next;
                    st.service_asks.insert(id, if comp == "none" { String::new() } else { comp.clone() });
                    id
                };
                me.send_service_ask(id, &comp);
                Ok(vec![Value::s("pending")])
            }
            "ListServices" => {
                let core = me.core();
                let mut v: Vec<Value> = core.map(|c| c.services()).unwrap_or_default().into_iter().map(|(comp, label)| Value::Struct(vec![Value::s(comp), Value::s(label), Value::s("android")])).collect();
                v.push(Value::Struct(vec![Value::s(rbautofill::RUBISCO_SERVICE), Value::s("Rubisco (Secret Service, Bitwarden CLI, registered managers)"), Value::s("rubisco")]));
                Ok(vec![Value::Array(Type::parse_all("(sss)").expect("signature").remove(0), v)])
            }
            "ListProviders" => {
                let reg = lock(&me.registry).clone();
                let list: Vec<ProviderInfo> = reg.map(|r| r.providers()).unwrap_or_default();
                let v = list.into_iter().map(|p| Value::Struct(vec![Value::s(p.id), Value::s(p.name), Value::s(p.icon), Value::b(p.available), Value::b(p.builtin)])).collect();
                Ok(vec![Value::Array(Type::parse_all("(sssbb)").expect("signature").remove(0), v)])
            }
            m => Err(MethodError::unknown_method(m)),
        }
    }
}

/// The bridge as the `ShellCredentials` of the credential service.
pub struct CredentialShell(pub Arc<AutofillBridge>);

impl rbsvc_autofill::credential::ShellCredentials for CredentialShell {
    fn show(&self, req: u64, package: &str, kind: rbautofill::credman::ReqKind, entries: &[rbautofill::credman::EntryView]) {
        use rbautofill::credman::EntryKind;
        let k = if kind == rbautofill::credman::ReqKind::Create { 1 } else { 0 };
        let e = entries
            .iter()
            .map(|e| {
                (
                    e.title.clone(),
                    e.subtitle.clone(),
                    e.provider.clone(),
                    match e.kind {
                        EntryKind::Credential => 0,
                        EntryKind::Create => 1,
                        EntryKind::Action => 2,
                        EntryKind::Authentication => 3,
                        EntryKind::Remote => 4,
                    },
                )
            })
            .collect();
        self.0.cred_show(req, package, k, e);
    }
    fn hide(&self, req: u64) {
        self.0.cred_hide(req);
    }
}
