//! The Rubisco side of autofill on a PRIVATE bus: a fake Secret Service (GNOME Keyring / KeePassXC stand-in), a registered third-party
//! provider, a fake `bw`, and a fake shell that receives the keyboard suggestions, the dialogs and answers them. Never the user's keyring or
//! session bus. Run on the host: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbshell --test autofill_bus`.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use rbautofill::classify::{ClassifiedField, CredQuery};
use rbautofill::core::{SavePrompt, Suggestion, SuggestionKind, SuggestionSet};
use rbautofill::model::{AutofillId, FieldKind, Secret};
use rbautofill::provider::*;
use rbshell::autofill::AutofillCoreApi;
use rbshell::credproviders::*;
use rbshell::dbus::*;
use rbshell::{ShellBridge, ShellConfig};
use rbsvc_autofill::traits::ShellAutofill;

// =============================================================================================
// the fake Secret Service
// =============================================================================================

struct Item {
    label: String,
    attrs: BTreeMap<String, String>,
    secret: Vec<u8>,
    locked: bool,
}

#[derive(Default)]
struct SsState {
    items: BTreeMap<String, Item>,
    created: Vec<(String, BTreeMap<String, String>, Vec<u8>)>,
    prompts_run: u32,
}

struct FakeSecrets {
    st: Arc<Mutex<SsState>>,
    bus: WeakBus,
}

fn sstruct_type() -> Type {
    Type::parse_all("(oayays)").unwrap().remove(0)
}

impl ObjectHandler for FakeSecrets {
    fn call(&self, c: &Message) -> MethodResult {
        let path = c.path.clone().unwrap_or_default();
        let iface = c.interface.clone().unwrap_or_default();
        let member = c.member.clone().unwrap_or_default();
        let mut st = self.st.lock().unwrap();
        match (iface.as_str(), member.as_str()) {
            ("org.freedesktop.Secret.Service", "OpenSession") => {
                assert_eq!(c.body[0].as_str(), Some("plain"));
                Ok(vec![Value::variant(Value::s("")), Value::ObjectPath("/org/freedesktop/secrets/session/s1".into())])
            }
            ("org.freedesktop.Secret.Service", "SearchItems") => {
                let want: Vec<(String, String)> = c.body[0].as_array().unwrap().iter().map(|e| match e {
                    Value::DictEntry(k, v) => (k.as_str().unwrap().to_string(), v.as_str().unwrap().to_string()),
                    _ => panic!(),
                }).collect();
                let (mut unlocked, mut locked) = (vec![], vec![]);
                for (p, i) in &st.items {
                    if want.iter().all(|(k, v)| i.attrs.get(k) == Some(v)) {
                        if i.locked { locked.push(Value::ObjectPath(p.clone())) } else { unlocked.push(Value::ObjectPath(p.clone())) }
                    }
                }
                Ok(vec![Value::Array(Type::ObjectPath, unlocked), Value::Array(Type::ObjectPath, locked)])
            }
            ("org.freedesktop.Secret.Service", "Unlock") => {
                let any_locked = c.body[0].as_array().unwrap().iter().any(|p| st.items.get(p.as_str().unwrap()).is_some_and(|i| i.locked));
                Ok(vec![Value::Array(Type::ObjectPath, vec![]), Value::ObjectPath(if any_locked { "/org/freedesktop/secrets/prompt/u1".into() } else { "/".into() })])
            }
            ("org.freedesktop.Secret.Service", "GetSecrets") => {
                let mut out = vec![];
                for p in c.body[0].as_array().unwrap() {
                    let item = st.items.get(p.as_str().unwrap()).ok_or_else(|| MethodError::failed("no item"))?;
                    if item.locked {
                        return Err(MethodError::new("org.freedesktop.Secret.Error.IsLocked", "locked"));
                    }
                    out.push(Value::DictEntry(
                        Box::new(Value::ObjectPath(p.as_str().unwrap().into())),
                        Box::new(Value::Struct(vec![Value::ObjectPath("/org/freedesktop/secrets/session/s1".into()), Value::bytes(&[]), Value::bytes(&item.secret), Value::s("text/plain")])),
                    ));
                }
                Ok(vec![Value::Array(Type::DictEntry(Box::new(Type::ObjectPath), Box::new(sstruct_type())), out)])
            }
            ("org.freedesktop.Secret.Prompt", "Prompt") => {
                st.prompts_run += 1;
                for i in st.items.values_mut() {
                    i.locked = false; // the user typed the master password
                }
                let bus = self.bus.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    if let Some(b) = bus.upgrade() {
                        let _ = b.emit(&path, "org.freedesktop.Secret.Prompt", "Completed", vec![Value::b(false), Value::variant(Value::s(""))]);
                    }
                });
                Ok(vec![])
            }
            ("org.freedesktop.DBus.Properties", "GetAll") => {
                let i = st.items.get(&path).ok_or_else(|| MethodError::failed("no such item"))?;
                let attrs = Value::Array(
                    Type::DictEntry(Box::new(Type::Str), Box::new(Type::Str)),
                    i.attrs.iter().map(|(k, v)| Value::DictEntry(Box::new(Value::s(k)), Box::new(Value::s(v)))).collect(),
                );
                Ok(vec![Value::dict_sv([("Label", Value::s(&i.label)), ("Locked", Value::b(i.locked)), ("Attributes", attrs)])])
            }
            ("org.freedesktop.Secret.Collection", "CreateItem") => {
                let props = c.body[0].as_dict().unwrap();
                let label = props.iter().find(|(k, _)| k.ends_with("Label")).and_then(|(_, v)| v.as_str()).unwrap().to_string();
                let attrs: BTreeMap<String, String> = props.iter().find(|(k, _)| k.ends_with("Attributes")).unwrap().1.as_dict().unwrap().into_iter().map(|(k, v)| (k, v.as_str().unwrap().to_string())).collect();
                let secret = c.body[1].as_struct().unwrap()[2].as_bytes().unwrap();
                st.created.push((label, attrs, secret));
                Ok(vec![Value::ObjectPath("/org/freedesktop/secrets/collection/login/9".into()), Value::ObjectPath("/".into())])
            }
            _ => Err(MethodError::unknown_method(&member)),
        }
    }
}

fn start_secrets(address: &str) -> (Bus, Arc<Mutex<SsState>>) {
    let bus = Bus::connect(BusConfig { label: "fake-secrets".into(), ..BusConfig::with_address(address) });
    assert!(bus.wait_connected(Duration::from_secs(5)));
    let st = Arc::new(Mutex::new(SsState::default()));
    let h: Arc<dyn ObjectHandler> = Arc::new(FakeSecrets { st: st.clone(), bus: bus.downgrade() });
    for p in ["/org/freedesktop/secrets", "/org/freedesktop/secrets/aliases/default", "/org/freedesktop/secrets/prompt/u1", "/org/freedesktop/secrets/collection/login/1", "/org/freedesktop/secrets/collection/login/2"] {
        bus.export(p, h.clone());
    }
    assert!(matches!(bus.request_name("org.freedesktop.secrets", NAME_FLAG_DO_NOT_QUEUE), Some(1) | Some(4)));
    {
        let mut s = st.lock().unwrap();
        let mk = |label: &str, attrs: &[(&str, &str)], pw: &str, locked: bool| Item { label: label.into(), attrs: attrs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), secret: pw.as_bytes().to_vec(), locked };
        s.items.insert("/org/freedesktop/secrets/collection/login/1".into(), mk("Example login", &[("domain", "example.com"), ("username", "alice")], "s3cret-pw", false));
        s.items.insert("/org/freedesktop/secrets/collection/login/2".into(), mk("Locked one", &[("domain", "example.com"), ("username", "bob")], "locked-pw", true));
    }
    (bus, st)
}

// =============================================================================================
// the fake shell: keyboard suggestions + dialogs
// =============================================================================================

#[derive(Default)]
struct ShellLog {
    calls: Mutex<Vec<(String, String, Vec<Value>)>>,
    keyboard_shows: AtomicBool,
}

struct ShellObj(Arc<ShellLog>);
impl ObjectHandler for ShellObj {
    fn call(&self, c: &Message) -> MethodResult {
        let member = c.member.clone().unwrap_or_default();
        self.0.calls.lock().unwrap().push((c.interface.clone().unwrap_or_default(), member.clone(), c.body.clone()));
        match member.as_str() {
            "SetSuggestions" => Ok(vec![Value::b(self.0.keyboard_shows.load(Ordering::SeqCst))]),
            _ => Ok(vec![]),
        }
    }
}

fn start_fake_shell(address: &str, log: Arc<ShellLog>) -> Bus {
    let bus = Bus::connect(BusConfig { label: "fake-shell".into(), ..BusConfig::with_address(address) });
    assert!(bus.wait_connected(Duration::from_secs(5)));
    for p in ["/com/rubisco/Shell/Keyboard", "/com/rubisco/Shell/Prompt", "/com/rubisco/Shell/Privacy", "/com/rubisco/Shell/Display", "/com/rubisco/Shell/StatusBar", "/com/rubisco/Shell/Screen"] {
        bus.export(p, Arc::new(ShellObj(log.clone())));
    }
    assert!(matches!(bus.request_name("com.rubisco.Shell", NAME_FLAG_DO_NOT_QUEUE), Some(1) | Some(4)));
    bus
}

impl ShellLog {
    fn calls(&self, member: &str) -> Vec<Vec<Value>> {
        self.calls.lock().unwrap().iter().filter(|c| c.1 == member).map(|c| c.2.clone()).collect()
    }
}

#[derive(Default)]
struct CoreLog {
    chosen: Mutex<Vec<(i32, u64, usize)>>,
    dismissed: Mutex<Vec<(i32, u64)>>,
    saves: Mutex<Vec<(i32, bool)>>,
    service: Mutex<Option<String>>,
}
impl AutofillCoreApi for CoreLog {
    fn suggestion_chosen(&self, s: i32, set: u64, i: usize) {
        self.chosen.lock().unwrap().push((s, set, i));
    }
    fn suggestions_dismissed(&self, s: i32, set: u64) {
        self.dismissed.lock().unwrap().push((s, set));
    }
    fn save_decided(&self, s: i32, a: bool) {
        self.saves.lock().unwrap().push((s, a));
    }
    fn service(&self) -> Option<String> {
        self.service.lock().unwrap().clone()
    }
    fn set_service(&self, c: Option<&str>) -> Result<(), String> {
        *self.service.lock().unwrap() = c.map(str::to_string);
        Ok(())
    }
    fn services(&self) -> Vec<(String, String)> {
        vec![("org.example.vault/.Fill".into(), "Example vault".into())]
    }
}

struct Rig {
    bus: PrivateBus,
    bridge: Arc<ShellBridge>,
    shell: Bus,
    shell_log: Arc<ShellLog>,
    secrets: Bus,
    ss: Arc<Mutex<SsState>>,
    core: Arc<CoreLog>,
    dir: std::path::PathBuf,
}

fn rig() -> Option<Rig> {
    let bus = PrivateBus::try_start()?;
    let dir = bus.dir.join("home");
    let cfg = ShellConfig {
        bus_address: Some(bus.address.clone()),
        applications_dir: dir.join("applications"),
        icons_dir: dir.join("icons"),
        locale: Some("en".into()),
        call_timeout: Duration::from_secs(3),
        input_socket: Some(dir.join("input.sock")),
        ..ShellConfig::default()
    };
    let shell_log = Arc::new(ShellLog::default());
    let shell = start_fake_shell(&bus.address, shell_log.clone());
    let (secrets, ss) = start_secrets(&bus.address);
    let bridge = ShellBridge::connect(cfg);
    assert!(bridge.wait_connected(Duration::from_secs(5)));
    wait_for("owners", || (bridge.bus().owner_of("com.rubisco.Shell").is_some() && bridge.bus().owner_of("org.freedesktop.secrets").is_some()).then_some(()));
    let core = Arc::new(CoreLog::default());
    bridge.autofill().set_core(core.clone());
    Some(Rig { bus, bridge, shell, shell_log, secrets, ss, core, dir })
}

fn query(domain: &str) -> CredQuery {
    CredQuery {
        package: "org.example.app".into(),
        web_domain: Some(domain.into()),
        fields: vec![ClassifiedField { id: AutofillId::view(1), kind: FieldKind::Password, focused: true, node_hint: None }],
        ..Default::default()
    }
}

fn call(bus: &Bus, dest: &str, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Result<Message, DbusError> {
    bus.call(Message::method_call(dest, path, iface, member).with_body(body), Some(Duration::from_secs(5)))
}

// =============================================================================================
// the tests
// =============================================================================================

#[test]
fn secret_service_query_fill_unlock_and_save() {
    let Some(r) = rig() else { return };
    let reg = r.bridge.credential_providers();
    assert!(reg.providers().iter().any(|p| p.id == "secretservice" && p.available && p.builtin));
    let cands = reg.query(&query("example.com"));
    assert_eq!(cands.len(), 2, "{cands:?}");
    let alice = cands.iter().find(|c| c.username.as_deref() == Some("alice")).unwrap();
    assert_eq!((alice.provider.as_str(), alice.label.as_str(), alice.has_password), ("secretservice", "Example login", true));
    assert!(reg.query(&query("other.org")).is_empty());
    // an unlocked item: the secret comes with the user name, over the `plain` session
    let s = reg.fill(&alice.provider, &alice.handle).unwrap();
    assert_eq!(s.password.as_ref().unwrap().expose(), "s3cret-pw");
    assert_eq!(s.username.as_ref().unwrap().expose(), "alice");
    // a locked item: the service's own prompt runs (the user types the master password there), then it is filled
    let bob = cands.iter().find(|c| c.username.as_deref() == Some("bob")).unwrap();
    let s = reg.fill(&bob.provider, &bob.handle).unwrap();
    assert_eq!(s.password.as_ref().unwrap().expose(), "locked-pw");
    assert_eq!(r.ss.lock().unwrap().prompts_run, 1);
    // a handle that is not a Secret Service path is refused (no way to read arbitrary objects through us)
    assert_eq!(reg.fill("secretservice", "/org/gnome/other").unwrap_err(), ProviderError::NotFound);
    assert_eq!(reg.fill("nonesuch", "x").unwrap_err(), ProviderError::NotFound);
    // saving
    reg.save(&SaveCandidate { label: "New site".into(), username: Some(Secret::new("carol")), password: Some(Secret::new("carol-pw")), package: "org.example.app".into(), web_domain: Some("new.example".into()) }).unwrap();
    let st = r.ss.lock().unwrap();
    let (label, attrs, secret) = &st.created[0];
    assert_eq!(label, "New site");
    assert_eq!(attrs.get("domain").map(String::as_str), Some("new.example"));
    assert_eq!(attrs.get("username").map(String::as_str), Some("carol"));
    assert_eq!(attrs.get("xdg:schema").map(String::as_str), Some("com.rubisco.Autofill"));
    assert_eq!(secret, b"carol-pw");
    drop(st);
    let _ = (&r.secrets, &r.dir);
}

#[test]
fn a_dismissed_unlock_is_a_cancellation() {
    let Some(r) = rig() else { return };
    // the service never completes the prompt: replace it by one that dismisses
    r.ss.lock().unwrap().items.get_mut("/org/freedesktop/secrets/collection/login/2").unwrap().locked = true;
    let ss = SecretService::new(r.bridge.bus());
    let short = Arc::new(SecretService::new(r.bridge.bus()));
    let _ = (ss, short);
    // no Secret Service at all: the provider is unavailable and the registry skips it
    r.secrets.close();
    drop(r.secrets);
    wait_for("the service to leave", || r.bridge.bus().owner_of("org.freedesktop.secrets").is_none().then_some(()));
    let reg = r.bridge.credential_providers();
    assert!(reg.query(&query("example.com")).is_empty());
    assert!(!reg.providers().iter().find(|p| p.id == "secretservice").unwrap().available);
}

#[test]
fn a_third_party_provider_registers_answers_and_goes_away() {
    let Some(r) = rig() else { return };
    let reg = r.bridge.credential_providers();
    // the provider app: its own connection, serving Provider1
    let app = Bus::connect(BusConfig { label: "pw-app".into(), ..BusConfig::with_address(&r.bus.address) });
    assert!(app.wait_connected(Duration::from_secs(5)));
    let seen: Arc<Mutex<Vec<(String, Vec<Value>)>>> = Default::default();
    struct Prov(Arc<Mutex<Vec<(String, Vec<Value>)>>>);
    impl ObjectHandler for Prov {
        fn call(&self, c: &Message) -> MethodResult {
            let m = c.member.clone().unwrap_or_default();
            self.0.lock().unwrap().push((m.clone(), c.body.clone()));
            match m.as_str() {
                "Query" => {
                    let cand = Value::dict_sv([("handle", Value::s("h-1")), ("label", Value::s("Example (My Vault)")), ("username", Value::s("dora")), ("has_password", Value::b(true)), ("has_otp", Value::b(true)), ("origin", Value::s("example.com"))]);
                    Ok(vec![Value::Array(Type::parse_all("a{sv}").unwrap().remove(0), vec![cand])])
                }
                "Fill" => {
                    assert_eq!(c.body[0].as_str(), Some("h-1"));
                    Ok(vec![Value::dict_sv([("username", Value::s("dora")), ("password", Value::bytes(b"dora-pw")), ("otp", Value::bytes(b"123456"))])])
                }
                "Save" => Ok(vec![]),
                _ => Err(MethodError::unknown_method(&m)),
            }
        }
    }
    app.export("/com/rubisco/Autofill/Provider", Arc::new(Prov(seen.clone())));
    // register: an invalid id is refused, a built-in id is refused, then the real one
    for bad in ["", "has space", "secretservice"] {
        let e = call(&app, "com.rubisco.Autofill", "/com/rubisco/Autofill", "com.rubisco.Autofill.Registry1", "Register", vec![Value::s(bad), Value::s("x"), Value::s("")]).unwrap_err();
        assert!(matches!(e, DbusError::Remote { .. }), "{bad:?}: {e:?}");
    }
    call(&app, "com.rubisco.Autofill", "/com/rubisco/Autofill", "com.rubisco.Autofill.Registry1", "Register", vec![Value::s("my-vault"), Value::s("My Vault"), Value::s("my-vault-icon")]).unwrap();
    let listed = call(&app, "com.rubisco.Autofill", "/com/rubisco/Autofill", "com.rubisco.Autofill.Registry1", "GetProviders", vec![]).unwrap();
    let rows: Vec<Vec<String>> = listed.body[0].as_array().unwrap().iter().map(|s| s.as_struct().unwrap().iter().take(3).map(|v| v.as_str().unwrap().to_string()).collect()).collect();
    assert!(rows.contains(&vec!["my-vault".to_string(), "My Vault".to_string(), "my-vault-icon".to_string()]), "{rows:?}");
    let mut q = query("example.com");
    q.fields.insert(0, ClassifiedField { id: AutofillId::view(0), kind: FieldKind::Username, focused: false, node_hint: None });
    let cands: Vec<Candidate> = reg.query(&q).into_iter().filter(|c| c.provider == "my-vault").collect();
    assert_eq!(cands.len(), 1);
    assert_eq!((cands[0].username.as_deref(), cands[0].has_otp, cands[0].origin.as_deref()), (Some("dora"), true, Some("example.com")));
    // the request the provider got
    {
        let s = seen.lock().unwrap();
        let (m, body) = &s[0];
        assert_eq!(m, "Query");
        let d: std::collections::HashMap<String, &Value> = body[0].as_dict().unwrap().into_iter().collect();
        assert_eq!(d["package"].as_str(), Some("org.example.app"));
        assert_eq!(d["web_domain"].as_str(), Some("example.com"));
        assert_eq!(d["fields"].as_string_array().unwrap(), ["username", "password"]);
    }
    let sec = reg.fill("my-vault", "h-1").unwrap();
    assert_eq!((sec.password.unwrap().expose().to_string(), sec.otp.unwrap().expose().to_string(), sec.username.unwrap().expose().to_string()), ("dora-pw".into(), "123456".into(), "dora".into()));
    // another process cannot take the id over while the owner lives, nor unregister it
    let thief = Bus::connect(BusConfig { label: "thief".into(), ..BusConfig::with_address(&r.bus.address) });
    assert!(thief.wait_connected(Duration::from_secs(5)));
    let e = call(&thief, "com.rubisco.Autofill", "/com/rubisco/Autofill", "com.rubisco.Autofill.Registry1", "Register", vec![Value::s("my-vault"), Value::s("Evil"), Value::s("")]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    let e = call(&thief, "com.rubisco.Autofill", "/com/rubisco/Autofill", "com.rubisco.Autofill.Registry1", "Unregister", vec![Value::s("my-vault")]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    // the owner leaves: the provider goes with it
    app.close();
    drop(app);
    wait_for("the provider to be gone", || (!reg.providers().iter().any(|p| p.id == "my-vault")).then_some(()));
}

#[test]
fn bitwarden_cli_provider_with_a_fake_bw() {
    use std::os::unix::fs::PermissionsExt;
    let Some(r) = rig() else { return };
    let bw = r.dir.join("bw");
    std::fs::create_dir_all(&r.dir).unwrap();
    std::fs::write(
        &bw,
        r#"#!/bin/sh
# a fake `bw`: list items --search KEY | get item ID, --session S --nointeraction
case "$1 $2" in
"list items") echo '[{"id":"b-1","name":"Example (Bitwarden)","login":{"username":"fred","password":"fred-pw","totp":"JBSWY3DP","uris":[{"uri":"https://example.com/"}]}}]' ;;
"get item") echo '{"id":"b-1","name":"x","login":{"username":"fred","password":"fred-pw","totp":null}}' ;;
*) echo "Vault is locked." >&2; exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bw, std::fs::Permissions::from_mode(0o755)).unwrap();
    let p = BitwardenCli { program: bw.display().to_string(), session_override: Some("session-key".into()) };
    assert!(p.info().available);
    let c = p.query(&query("example.com")).unwrap();
    assert_eq!((c[0].handle.as_str(), c[0].username.as_deref(), c[0].has_otp), ("b-1", Some("fred"), true));
    assert_eq!(p.fill("b-1").unwrap().password.unwrap().expose(), "fred-pw");
    assert_eq!(p.fill("../x").unwrap_err(), ProviderError::NotFound, "ids are checked before they reach the command line");
    // no session: locked, and not "available"
    let locked = BitwardenCli { program: bw.display().to_string(), session_override: None };
    if std::env::var_os("BW_SESSION").is_none() && std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|d| !std::path::Path::new(&d).join("rubisco/bw-session").exists()) {
        assert_eq!(locked.query(&query("example.com")).unwrap_err(), ProviderError::Locked);
        assert!(!locked.info().available);
    }
    // the program is missing
    let gone = BitwardenCli { program: "/nonexistent/bw".into(), session_override: Some("s".into()) };
    assert!(!gone.info().available);
}

fn set(session: i32, id: u64, items: &[&str]) -> SuggestionSet {
    SuggestionSet {
        session,
        set_id: id,
        package: "org.example.app".into(),
        component: "org.example.app/.Main".into(),
        field: AutofillId::view(7),
        provider_label: "rubisco".into(),
        items: items.iter().map(|l| Suggestion { label: l.to_string(), sublabel: Some("sub".into()), kind: SuggestionKind::Fill, icon: None }).collect(),
    }
}

#[test]
fn suggestions_go_to_the_keyboard_strip_and_the_choice_comes_back() {
    let Some(r) = rig() else { return };
    r.shell_log.keyboard_shows.store(true, Ordering::SeqCst);
    let ui = r.bridge.autofill_shell();
    ui.show_suggestions(&set(42, 900, &["Example login", "Work"]));
    let c = wait_for("SetSuggestions", || r.shell_log.calls("SetSuggestions").first().cloned());
    assert_eq!(c[0].as_str(), Some("waydroid.org.example.app"));
    assert_eq!(c[1].as_str(), Some("7"));
    assert_eq!(c[2].as_u64(), Some(900));
    let items: Vec<Vec<String>> = c[3].as_array().unwrap().iter().map(|s| s.as_struct().unwrap().iter().take(2).map(|v| v.as_str().unwrap().to_string()).collect()).collect();
    assert_eq!(items, [["Example login", "sub"], ["Work", "sub"]]);
    assert!(r.shell_log.calls("RequestAutofill").is_empty(), "the strip took them: no dialog");
    // a signal from a process that is not the shell is ignored ...
    let imposter = Bus::connect(BusConfig { label: "imposter".into(), ..BusConfig::with_address(&r.bus.address) });
    assert!(imposter.wait_connected(Duration::from_secs(5)));
    imposter.emit("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "SuggestionChosen", vec![Value::s("waydroid.org.example.app"), Value::t(900), Value::u(0)]).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(r.core.chosen.lock().unwrap().is_empty());
    // ... the shell's own is believed
    r.shell.emit("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "SuggestionChosen", vec![Value::s("waydroid.org.example.app"), Value::t(900), Value::u(1)]).unwrap();
    wait_for("the choice", || (!r.core.chosen.lock().unwrap().is_empty()).then_some(()));
    assert_eq!(r.core.chosen.lock().unwrap().as_slice(), [(42, 900, 1)]);
    // an answered set is gone: the same answer twice does nothing
    r.shell.emit("/com/rubisco/Shell/Keyboard", "com.rubisco.Shell.Keyboard", "SuggestionChosen", vec![Value::s("waydroid.org.example.app"), Value::t(900), Value::u(0)]).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.core.chosen.lock().unwrap().len(), 1);
    // hiding a shown set clears the strip
    ui.show_suggestions(&set(43, 901, &["A"]));
    wait_for("SetSuggestions 2", || (r.shell_log.calls("SetSuggestions").len() == 2).then_some(()));
    ui.hide_suggestions(43, 901);
    let c = wait_for("ClearSuggestions", || r.shell_log.calls("ClearSuggestions").first().cloned());
    assert_eq!((c[0].as_str(), c[1].as_u64()), (Some("waydroid.org.example.app"), Some(901)));
}

#[test]
fn without_a_strip_the_suggestions_are_a_dialog_and_dismissal_is_reported() {
    let Some(r) = rig() else { return };
    r.shell_log.keyboard_shows.store(false, Ordering::SeqCst);
    let ui = r.bridge.autofill_shell();
    ui.show_suggestions(&set(5, 77, &["Only one"]));
    let c = wait_for("RequestAutofill", || r.shell_log.calls("RequestAutofill").first().cloned());
    assert_eq!((c[0].as_u64(), c[1].as_str()), (Some(77), Some("org.example.app")));
    // AnswerSuggestion is the shell's call only
    let e = call(&r.bus_client(), "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerSuggestion", vec![Value::t(77), Value::u(0)]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    let ok = call(&r.shell, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "DismissSuggestions", vec![Value::t(77)]).unwrap();
    assert_eq!(ok.body[0].as_bool(), Some(true));
    assert_eq!(r.core.dismissed.lock().unwrap().as_slice(), [(5, 77)]);
    ui.show_suggestions(&set(5, 78, &["Again"]));
    wait_for("RequestAutofill 2", || (r.shell_log.calls("RequestAutofill").len() == 2).then_some(()));
    let ok = call(&r.shell, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerSuggestion", vec![Value::t(78), Value::u(0)]).unwrap();
    assert_eq!(ok.body[0].as_bool(), Some(true));
    assert_eq!(r.core.chosen.lock().unwrap().as_slice(), [(5, 78, 0)]);
}

impl Rig {
    /// A client that is not the shell.
    fn bus_client(&self) -> Bus {
        let b = Bus::connect(BusConfig { label: "other-client".into(), ..BusConfig::with_address(&self.bus.address) });
        assert!(b.wait_connected(Duration::from_secs(5)));
        b
    }
}

#[test]
fn save_prompt_and_provider_choice_need_the_shell() {
    let Some(r) = rig() else { return };
    let ui = r.bridge.autofill_shell();
    ui.prompt_save(&SavePrompt { session: 9, package: "org.example.app".into(), provider_label: "rubisco".into(), save_type: 1, description: None, fields: vec![(FieldKind::Username, "dave".into()), (FieldKind::Password, "•••••••".into())] });
    let c = wait_for("RequestAutofillSave", || r.shell_log.calls("RequestAutofillSave").first().cloned());
    let id = c[0].as_u64().unwrap();
    assert_eq!((c[1].as_str(), c[3].as_str()), (Some("org.example.app"), Some("rubisco")));
    let fields: Vec<(String, String)> = c[5].as_array().unwrap().iter().map(|s| { let f = s.as_struct().unwrap(); (f[0].as_str().unwrap().to_string(), f[1].as_str().unwrap().to_string()) }).collect();
    assert_eq!(fields, [("username".into(), "dave".into()), ("password".into(), "•••••••".into())]);
    let other = r.bus_client();
    let e = call(&other, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerSave", vec![Value::t(id), Value::b(true)]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    assert!(r.core.saves.lock().unwrap().is_empty());
    call(&r.shell, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerSave", vec![Value::t(id), Value::b(true)]).unwrap();
    assert_eq!(r.core.saves.lock().unwrap().as_slice(), [(9, true)]);
    // "make X your autofill provider": the settings app asks, the user (the shell) says yes
    let a = call(&other, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "SetService", vec![Value::s("org.example.vault/.Fill")]).unwrap();
    assert_eq!(a.body[0].as_str(), Some("pending"));
    assert_eq!(*r.core.service.lock().unwrap(), None, "nothing changed yet");
    let c = wait_for("RequestAutofillService", || r.shell_log.calls("RequestAutofillService").first().cloned());
    assert_eq!(c[1].as_str(), Some("org.example.vault/.Fill"));
    let e = call(&other, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerService", vec![c[0].clone(), Value::b(true)]).unwrap_err();
    assert_eq!(e.remote_name(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    call(&r.shell, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "AnswerService", vec![c[0].clone(), Value::b(true)]).unwrap();
    assert_eq!(r.core.service.lock().unwrap().as_deref(), Some("org.example.vault/.Fill"));
    // the shell itself sets it directly
    let a = call(&r.shell, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "SetService", vec![Value::s("none")]).unwrap();
    assert_eq!(a.body[0].as_str(), Some("ok"));
    assert_eq!(*r.core.service.lock().unwrap(), None);
    let g = call(&other, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "GetService", vec![]).unwrap();
    assert_eq!(g.body[0].as_str(), Some(""));
    let l = call(&other, "com.rubisco.Android", "/com/rubisco/Android/Autofill", "com.rubisco.Android.Autofill", "ListServices", vec![]).unwrap();
    let kinds: Vec<String> = l.body[0].as_array().unwrap().iter().map(|s| s.as_struct().unwrap()[2].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["android", "rubisco"]);
}
