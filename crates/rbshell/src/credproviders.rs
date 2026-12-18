//! The Rubisco credential providers: what answers autofill queries when the user chose "Rubisco" as the autofill provider (and
//! Credential Manager password requests). Three kinds, merged by the [`Registry`]:
//!
//! * [`SecretService`]: `org.freedesktop.secrets` (GNOME Keyring, KeePassXC, KWallet's bridge), with the `plain` session algorithm
//!   (the session bus is the user's own; `dh-ietf1024-sha256-aes128-cbc-pkcs7` is a TODO of the provider, documented);
//! * [`BitwardenCli`]: the `bw` command line client, when installed and unlocked (`BW_SESSION`);
//! * registered providers: any app that calls `com.rubisco.Autofill.Registry1.Register` and serves `com.rubisco.Autofill.Provider1`.
//!
//! Secrets travel as `ay` and are wiped (`Secret`, [`wipe`]) once they were put into the field; nothing here logs a value.
//! The contract is `docs/core/autofill.md` section 7.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rbautofill::classify::CredQuery;
use rbautofill::model::{FieldKind, Secret};
use rbautofill::provider::*;

use crate::config::ShellConfig;
use crate::dbus::{Bus, DbusError, MatchRule, Message, MethodError, MethodResult, ObjectHandler, Type, Value, WeakBus, NAME_FLAG_DO_NOT_QUEUE};
use crate::json::{self, Json};
use crate::proto::*;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Overwrites a buffer that held a secret.
pub fn wipe(v: &mut [u8]) {
    for b in v.iter_mut() {
        // SAFETY: a valid byte of a slice we own; volatile so the optimizer keeps the wipe.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

/// A secret from the `ay` of a reply (the buffer is wiped).
fn secret_of(mut bytes: Vec<u8>) -> Option<Secret> {
    let s = std::str::from_utf8(&bytes).ok().map(Secret::new);
    wipe(&mut bytes);
    s
}

/// One source of credentials.
pub trait Provider: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn query(&self, q: &CredQuery) -> Result<Vec<Candidate>, ProviderError>;
    fn fill(&self, handle: &str) -> Result<Secrets, ProviderError>;
    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError>;
}

fn kind_name(k: FieldKind) -> &'static str {
    match k {
        FieldKind::Username => "username",
        FieldKind::Email => "email",
        FieldKind::Password => "password",
        FieldKind::NewPassword => "new-password",
        FieldKind::Otp => "otp",
        FieldKind::Other => "other",
    }
}

fn err_of(e: DbusError) -> ProviderError {
    match &e {
        DbusError::Remote { name, message } if name.ends_with(".Cancelled") || name == "org.freedesktop.DBus.Error.AccessDenied" => {
            let _ = message;
            ProviderError::Cancelled
        }
        DbusError::Remote { name, .. } if name.ends_with(".Locked") || name.ends_with("IsLocked") => ProviderError::Locked,
        DbusError::Remote { name, .. } if name.ends_with(".NotFound") || name.ends_with("NoSuchObject") => ProviderError::NotFound,
        _ => ProviderError::Unavailable(e.to_string()),
    }
}

// ================================================================================================================
// org.freedesktop.secrets
// ================================================================================================================

const SS_NAME: &str = "org.freedesktop.secrets";
const SS_PATH: &str = "/org/freedesktop/secrets";
const SS_SERVICE: &str = "org.freedesktop.Secret.Service";
const SS_ITEM: &str = "org.freedesktop.Secret.Item";
const SS_PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SS_DEFAULT_COLLECTION: &str = "/org/freedesktop/secrets/aliases/default";

pub struct SecretService {
    bus: WeakBus,
    /// How long the user may take at the service's own unlock dialog.
    pub prompt_timeout: Duration,
    session: Mutex<Option<(u64, String)>>,
}

fn attrs(pairs: &[(&str, &str)]) -> Value {
    Value::Array(
        Type::DictEntry(Box::new(Type::Str), Box::new(Type::Str)),
        pairs.iter().map(|(k, v)| Value::DictEntry(Box::new(Value::s(*k)), Box::new(Value::s(*v)))).collect(),
    )
}

fn paths(v: &[String]) -> Value {
    Value::Array(Type::ObjectPath, v.iter().map(|p| Value::ObjectPath(p.clone())).collect())
}

impl SecretService {
    pub fn new(bus: &Bus) -> Arc<SecretService> {
        // `owner_of` knows the names that are watched
        bus.watch_name(SS_NAME, |_| {});
        Arc::new(SecretService { bus: bus.downgrade(), prompt_timeout: Duration::from_secs(120), session: Mutex::new(None) })
    }

    fn bus(&self) -> Result<Bus, ProviderError> {
        self.bus.upgrade().ok_or_else(|| ProviderError::Unavailable("bus gone".into()))
    }

    fn call(&self, path: &str, iface: &str, member: &str, body: Vec<Value>) -> Result<Vec<Value>, ProviderError> {
        let bus = self.bus()?;
        let m = Message::method_call(SS_NAME, path, iface, member).with_body(body);
        bus.call(m, Some(Duration::from_secs(5))).map(|r| r.body).map_err(err_of)
    }

    fn session(&self) -> Result<String, ProviderError> {
        let bus = self.bus()?;
        let generation = bus.generation();
        if let Some((g, p)) = &*lock(&self.session) {
            if *g == generation {
                return Ok(p.clone());
            }
        }
        let r = self.call(SS_PATH, SS_SERVICE, "OpenSession", vec![Value::s("plain"), Value::variant(Value::s(""))])?;
        let path = r.get(1).and_then(Value::as_str).ok_or_else(|| ProviderError::Unavailable("OpenSession: no session".into()))?.to_string();
        *lock(&self.session) = Some((generation, path.clone()));
        Ok(path)
    }

    /// Runs a `Prompt` object of the service and waits for its `Completed` (`false`: the user dismissed it).
    fn run_prompt(&self, prompt: &str) -> Result<bool, ProviderError> {
        if prompt == "/" {
            return Ok(true);
        }
        let bus = self.bus()?;
        let (tx, rx) = channel();
        let sub = bus.subscribe(MatchRule::signal(SS_PROMPT, "Completed").path(prompt), move |m| {
            let dismissed = m.body.first().and_then(Value::as_bool).unwrap_or(true);
            let _ = tx.send(dismissed);
        });
        let r = self.call(prompt, SS_PROMPT, "Prompt", vec![Value::s("")]);
        let out = match r {
            Ok(_) => rx.recv_timeout(self.prompt_timeout).map(|d| !d).map_err(|_| ProviderError::Cancelled),
            Err(e) => Err(e),
        };
        bus.unsubscribe(sub);
        out
    }

    fn item_props(&self, item: &str) -> Result<(String, BTreeMap<String, String>, bool), ProviderError> {
        let r = self.call(item, "org.freedesktop.DBus.Properties", "GetAll", vec![Value::s(SS_ITEM)])?;
        let d = r.first().and_then(Value::as_dict).ok_or_else(|| ProviderError::Unavailable("GetAll".into()))?;
        let mut label = String::new();
        let mut a = BTreeMap::new();
        let mut locked = false;
        for (k, v) in d {
            match k.as_str() {
                "Label" => label = v.as_str().unwrap_or("").to_string(),
                "Locked" => locked = v.as_bool().unwrap_or(false),
                "Attributes" => {
                    for (ak, av) in v.as_dict().unwrap_or_default() {
                        a.insert(ak, av.as_str().unwrap_or("").to_string());
                    }
                }
                _ => {}
            }
        }
        Ok((label, a, locked))
    }
}

/// The attribute sets credentials of one origin are looked up by: Rubisco's own, libsecret's `NetworkPassword` and Chromium's.
fn search_sets(q: &CredQuery) -> Vec<Vec<(String, String)>> {
    let mut v = Vec::new();
    if let Some(d) = &q.web_domain {
        v.push(vec![("domain".to_string(), d.clone())]);
        v.push(vec![("server".to_string(), d.clone())]);
        v.push(vec![("signon_realm".to_string(), format!("https://{d}/"))]);
    }
    v.push(vec![("package".to_string(), q.package.clone())]);
    v
}

impl Provider for SecretService {
    fn info(&self) -> ProviderInfo {
        let available = self.bus.upgrade().and_then(|b| b.owner_of(SS_NAME)).is_some();
        ProviderInfo { id: "secretservice".into(), name: "Secret Service (GNOME Keyring, KeePassXC)".into(), icon: "dialog-password".into(), available, builtin: true }
    }

    fn query(&self, q: &CredQuery) -> Result<Vec<Candidate>, ProviderError> {
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for set in search_sets(q) {
            let pairs: Vec<(&str, &str)> = set.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let r = self.call(SS_PATH, SS_SERVICE, "SearchItems", vec![attrs(&pairs)])?;
            for list in r.iter().take(2) {
                for p in list.as_string_array().unwrap_or_default() {
                    if seen.contains(&p) {
                        continue;
                    }
                    seen.push(p.clone());
                    let Ok((label, a, _locked)) = self.item_props(&p) else { continue };
                    let username = ["username", "user", "username_value", "login"].iter().find_map(|k| a.get(*k).cloned()).filter(|s| !s.is_empty());
                    let origin = ["domain", "server", "package", "origin_url", "signon_realm"].iter().find_map(|k| a.get(*k).cloned());
                    out.push(Candidate {
                        provider: "secretservice".into(),
                        handle: p,
                        label: if label.is_empty() { origin.clone().unwrap_or_else(|| "credential".into()) } else { label },
                        username,
                        has_password: true,
                        has_otp: a.contains_key("otp"),
                        origin,
                    });
                }
            }
        }
        Ok(out)
    }

    fn fill(&self, handle: &str) -> Result<Secrets, ProviderError> {
        if !handle.starts_with("/org/freedesktop/secrets/") {
            return Err(ProviderError::NotFound);
        }
        let (_, a, locked) = self.item_props(handle)?;
        if locked {
            let r = self.call(SS_PATH, SS_SERVICE, "Unlock", vec![paths(&[handle.to_string()])])?;
            let prompt = r.get(1).and_then(Value::as_str).unwrap_or("/").to_string();
            if !self.run_prompt(&prompt)? {
                return Err(ProviderError::Cancelled);
            }
        }
        let session = self.session()?;
        let r = self.call(SS_PATH, SS_SERVICE, "GetSecrets", vec![paths(&[handle.to_string()]), Value::ObjectPath(session)])?;
        let entries = r.first().and_then(Value::as_array).ok_or(ProviderError::NotFound)?;
        for e in entries {
            if let Value::DictEntry(_, v) = e {
                if let Some(f) = v.as_struct() {
                    let bytes = f.get(2).and_then(Value::as_bytes).ok_or(ProviderError::NotFound)?;
                    return Ok(Secrets {
                        username: ["username", "user", "username_value", "login"].iter().find_map(|k| a.get(*k).cloned()).filter(|s| !s.is_empty()).map(Secret::new),
                        password: secret_of(bytes),
                        otp: None,
                    });
                }
            }
        }
        Err(ProviderError::NotFound)
    }

    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError> {
        let Some(pw) = &c.password else { return Err(ProviderError::NotFound) };
        let session = self.session()?;
        let mut pairs: Vec<(&str, String)> = vec![("xdg:schema", "com.rubisco.Autofill".to_string()), ("package", c.package.clone())];
        if let Some(d) = &c.web_domain {
            pairs.push(("domain", d.clone()));
        }
        if let Some(u) = &c.username {
            pairs.push(("username", u.expose().to_string()));
        }
        let ap: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (*a, b.as_str())).collect();
        let props = Value::Array(
            Type::DictEntry(Box::new(Type::Str), Box::new(Type::Variant)),
            vec![
                Value::DictEntry(Box::new(Value::s("org.freedesktop.Secret.Item.Label")), Box::new(Value::variant(Value::s(c.label.clone())))),
                Value::DictEntry(Box::new(Value::s("org.freedesktop.Secret.Item.Attributes")), Box::new(Value::variant(attrs(&ap)))),
            ],
        );
        let secret = Value::Struct(vec![Value::ObjectPath(session), Value::bytes(&[]), Value::bytes(pw.expose().as_bytes()), Value::s("text/plain")]);
        let r = self.call(SS_DEFAULT_COLLECTION, "org.freedesktop.Secret.Collection", "CreateItem", vec![props, secret, Value::b(true)])?;
        let prompt = r.get(1).and_then(Value::as_str).unwrap_or("/").to_string();
        if self.run_prompt(&prompt)? { Ok(()) } else { Err(ProviderError::Cancelled) }
    }
}

// ================================================================================================================
// the Bitwarden command line client
// ================================================================================================================

/// `bw list items --search KEY --nointeraction` and `bw get item ID`; the vault must be unlocked (`BW_SESSION` in the environment, or
/// the first line of `$XDG_RUNTIME_DIR/rubisco/bw-session`). Its "own UI" is `bw unlock`.
pub struct BitwardenCli {
    pub program: String,
    /// A session key instead of `BW_SESSION` / the runtime file (tests).
    pub session_override: Option<String>,
}

impl BitwardenCli {
    pub fn new() -> Arc<BitwardenCli> {
        Arc::new(BitwardenCli { program: std::env::var("RB_BW_PROGRAM").unwrap_or_else(|_| "bw".into()), session_override: None })
    }

    fn resolved(&self) -> Option<std::path::PathBuf> {
        if self.program.contains('/') {
            return std::path::Path::new(&self.program).is_file().then(|| self.program.clone().into());
        }
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(&self.program)).find(|f| f.is_file()))
    }

    fn session(&self) -> Option<String> {
        if let Some(s) = &self.session_override {
            return Some(s.clone());
        }
        std::env::var("BW_SESSION").ok().filter(|s| !s.is_empty()).or_else(|| {
            let d = std::env::var_os("XDG_RUNTIME_DIR")?;
            std::fs::read_to_string(std::path::Path::new(&d).join("rubisco/bw-session")).ok().map(|s| s.lines().next().unwrap_or("").trim().to_string()).filter(|s| !s.is_empty())
        })
    }

    fn run(&self, args: &[&str]) -> Result<String, ProviderError> {
        let prog = self.resolved().ok_or_else(|| ProviderError::Unavailable("bw is not installed".into()))?;
        let session = self.session().ok_or(ProviderError::Locked)?;
        let out = std::process::Command::new(prog)
            .args(args)
            .arg("--nointeraction")
            .arg("--session")
            .arg(&session)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| ProviderError::Unavailable(e.to_string()))?;
        if !out.status.success() {
            let e = String::from_utf8_lossy(&out.stderr).to_lowercase();
            return Err(if e.contains("locked") || e.contains("session") { ProviderError::Locked } else { ProviderError::Unavailable("bw failed".into()) });
        }
        String::from_utf8(out.stdout).map_err(|_| ProviderError::Unavailable("bw: not utf-8".into()))
    }
}

impl Provider for BitwardenCli {
    fn info(&self) -> ProviderInfo {
        ProviderInfo { id: "bitwarden-cli".into(), name: "Bitwarden (bw)".into(), icon: "bitwarden".into(), available: self.resolved().is_some() && self.session().is_some(), builtin: true }
    }

    fn query(&self, q: &CredQuery) -> Result<Vec<Candidate>, ProviderError> {
        let key = q.web_domain.clone().unwrap_or_else(|| q.package.clone());
        let text = self.run(&["list", "items", "--search", &key])?;
        let j = json::parse(&text).map_err(|e| ProviderError::Unavailable(format!("bw: {e}")))?;
        Ok(j.arr()
            .iter()
            .filter_map(|it| {
                let login = it.get("login")?;
                Some(Candidate {
                    provider: "bitwarden-cli".into(),
                    handle: it.get("id")?.str()?.to_string(),
                    label: it.get("name").and_then(Json::str).unwrap_or("").to_string(),
                    username: login.get("username").and_then(Json::str).map(str::to_string),
                    has_password: login.get("password").and_then(Json::str).is_some(),
                    has_otp: login.get("totp").and_then(Json::str).is_some(),
                    origin: login.get("uris").and_then(|u| u.arr().first()).and_then(|u| u.get("uri")).and_then(Json::str).map(str::to_string),
                })
            })
            .collect())
    }

    fn fill(&self, handle: &str) -> Result<Secrets, ProviderError> {
        if !handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(ProviderError::NotFound);
        }
        let text = self.run(&["get", "item", handle])?;
        let j = json::parse(&text).map_err(|e| ProviderError::Unavailable(format!("bw: {e}")))?;
        let login = j.get("login").ok_or(ProviderError::NotFound)?;
        Ok(Secrets {
            username: login.get("username").and_then(Json::str).map(Secret::new),
            password: login.get("password").and_then(Json::str).map(Secret::new),
            otp: None,
        })
    }

    fn save(&self, _c: &SaveCandidate) -> Result<(), ProviderError> {
        // `bw create item` needs the item as base64 JSON: not offered; the other providers keep new credentials
        Err(ProviderError::Unavailable("the Bitwarden CLI provider does not save".into()))
    }
}

// ================================================================================================================
// providers that register themselves on the bus
// ================================================================================================================

struct RemoteProvider {
    bus: WeakBus,
    id: String,
    name: String,
    icon: String,
    owner: String,
}

impl RemoteProvider {
    fn call(&self, member: &str, body: Vec<Value>, timeout: Duration) -> Result<Vec<Value>, ProviderError> {
        let bus = self.bus.upgrade().ok_or_else(|| ProviderError::Unavailable("bus gone".into()))?;
        let m = Message::method_call(&self.owner, AUTOFILL_PROVIDER_PATH, AUTOFILL_PROVIDER_IFACE, member).with_body(body);
        bus.call(m, Some(timeout)).map(|r| r.body).map_err(err_of)
    }
}

impl Provider for RemoteProvider {
    fn info(&self) -> ProviderInfo {
        let available = self.bus.upgrade().and_then(|b| b.owner_of(&self.owner)).is_some();
        ProviderInfo { id: self.id.clone(), name: self.name.clone(), icon: self.icon.clone(), available, builtin: false }
    }

    fn query(&self, q: &CredQuery) -> Result<Vec<Candidate>, ProviderError> {
        let mut req = vec![("package", Value::s(&q.package)), ("fields", Value::strings(q.fields.iter().map(|f| kind_name(f.kind))))];
        if let Some(d) = &q.web_domain {
            req.push(("web_domain", Value::s(d)));
        }
        if let Some(d) = &q.web_scheme {
            req.push(("web_scheme", Value::s(d)));
        }
        if let Some(l) = &q.locale {
            req.push(("locale", Value::s(l)));
        }
        req.push(("new_password", Value::b(q.wants_new_password())));
        let r = self.call("Query", vec![Value::dict_sv(req)], Duration::from_secs(5))?;
        let list = r.first().and_then(Value::as_array).unwrap_or(&[]);
        let mut out = Vec::new();
        for e in list {
            let d: HashMap<String, &Value> = e.as_dict().unwrap_or_default().into_iter().collect();
            let Some(handle) = d.get("handle").and_then(|v| v.as_str()) else { continue };
            out.push(Candidate {
                provider: self.id.clone(),
                handle: handle.to_string(),
                label: d.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                username: d.get("username").and_then(|v| v.as_str()).map(str::to_string),
                has_password: d.get("has_password").and_then(|v| v.as_bool()).unwrap_or(true),
                has_otp: d.get("has_otp").and_then(|v| v.as_bool()).unwrap_or(false),
                origin: d.get("origin").and_then(|v| v.as_str()).map(str::to_string),
            });
        }
        Ok(out)
    }

    fn fill(&self, handle: &str) -> Result<Secrets, ProviderError> {
        // the provider shows its own unlock / biometric UI: the user may take minutes
        let r = self.call("Fill", vec![Value::s(handle), Value::empty_dict_sv()], Duration::from_secs(180))?;
        let d: HashMap<String, &Value> = r.first().and_then(Value::as_dict).unwrap_or_default().into_iter().collect();
        let sec = |k: &str| d.get(k).and_then(|v| v.as_bytes()).and_then(secret_of);
        Ok(Secrets { username: d.get("username").and_then(|v| v.as_str()).map(Secret::new), password: sec("password"), otp: sec("otp") })
    }

    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError> {
        let mut cand = vec![("label", Value::s(&c.label)), ("package", Value::s(&c.package))];
        if let Some(d) = &c.web_domain {
            cand.push(("web_domain", Value::s(d)));
        }
        if let Some(u) = &c.username {
            cand.push(("username", Value::s(u.expose())));
        }
        if let Some(p) = &c.password {
            cand.push(("password", Value::bytes(p.expose().as_bytes())));
        }
        self.call("Save", vec![Value::dict_sv(cand)], Duration::from_secs(180)).map(|_| ())
    }
}

// ================================================================================================================
// the registry
// ================================================================================================================

struct RegState {
    registered: Vec<Arc<RemoteProvider>>,
}

/// Owns `com.rubisco.Autofill`; the Rubisco providers as one [`CredentialProviders`].
pub struct Registry {
    bus: WeakBus,
    cfg: Arc<ShellConfig>,
    builtin: Mutex<Vec<Arc<dyn Provider>>>,
    st: Mutex<RegState>,
    changed: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl Registry {
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus) -> Arc<Registry> {
        let r = Arc::new(Registry { bus: bus.downgrade(), cfg, builtin: Mutex::new(Vec::new()), st: Mutex::new(RegState { registered: Vec::new() }), changed: Mutex::new(Vec::new()) });
        bus.export(AUTOFILL_PATH, Arc::new(RegistryObject(Arc::downgrade(&r))));
        // a second instance must not steal the name
        bus.request_name(AUTOFILL_NAME, NAME_FLAG_DO_NOT_QUEUE);
        r.add_builtin(SecretService::new(bus));
        r.add_builtin(BitwardenCli::new());
        r
    }

    pub fn add_builtin(&self, p: Arc<dyn Provider>) {
        lock(&self.builtin).push(p);
    }

    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        lock(&self.changed).push(Box::new(f));
    }

    fn notify(&self) {
        if let Some(b) = self.bus.upgrade() {
            let _ = b.emit(AUTOFILL_PATH, AUTOFILL_REGISTRY_IFACE, "ProvidersChanged", vec![]);
        }
        for f in lock(&self.changed).iter() {
            f();
        }
    }

    fn all(&self) -> Vec<Arc<dyn Provider>> {
        let mut v: Vec<Arc<dyn Provider>> = lock(&self.builtin).clone();
        v.extend(lock(&self.st).registered.iter().map(|r| r.clone() as Arc<dyn Provider>));
        v
    }

    /// `Register(provider_id, name, icon)` from `sender` (a unique bus name).
    pub fn register(self: &Arc<Self>, sender: &str, id: &str, name: &str, icon: &str) -> Result<(), MethodError> {
        if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
            return Err(MethodError::invalid_args("provider_id: 1-64 characters of [A-Za-z0-9._-]"));
        }
        if lock(&self.builtin).iter().any(|p| p.info().id == id) {
            return Err(MethodError::access_denied("that id belongs to a built-in provider"));
        }
        let bus = self.bus.upgrade().ok_or_else(|| MethodError::failed("bus gone"))?;
        {
            let mut st = lock(&self.st);
            if let Some(old) = st.registered.iter().position(|r| r.id == id) {
                let live = bus.owner_of(&st.registered[old].owner).is_some();
                if live && st.registered[old].owner != sender {
                    return Err(MethodError::access_denied(format!("{id} is registered by another process")));
                }
                st.registered.remove(old);
            }
            st.registered.push(Arc::new(RemoteProvider { bus: self.bus.clone(), id: id.into(), name: name.chars().take(80).collect(), icon: icon.chars().take(120).collect(), owner: sender.into() }));
        }
        // when the process goes away the provider goes with it
        let weak = Arc::downgrade(self);
        let owner = sender.to_string();
        bus.watch_name(sender, move |o| {
            if o.is_none() {
                if let Some(r) = weak.upgrade() {
                    r.remove_owner(&owner);
                }
            }
        });
        self.notify();
        Ok(())
    }

    pub fn unregister(&self, sender: &str, id: &str) -> Result<(), MethodError> {
        let mut st = lock(&self.st);
        let Some(i) = st.registered.iter().position(|r| r.id == id) else { return Err(MethodError::failed("no such provider")) };
        if st.registered[i].owner != sender {
            return Err(MethodError::access_denied("not your provider"));
        }
        st.registered.remove(i);
        drop(st);
        self.notify();
        Ok(())
    }

    pub fn remove_owner(&self, owner: &str) {
        let n = {
            let mut st = lock(&self.st);
            let before = st.registered.len();
            st.registered.retain(|r| r.owner != owner);
            before != st.registered.len()
        };
        if n {
            self.notify();
        }
    }
}

impl CredentialProviders for Registry {
    fn providers(&self) -> Vec<ProviderInfo> {
        self.all().iter().map(|p| p.info()).collect()
    }

    fn query(&self, q: &CredQuery) -> Vec<Candidate> {
        let mut out = Vec::new();
        for p in self.all() {
            if !p.info().available {
                continue;
            }
            if let Ok(mut c) = p.query(q) {
                out.append(&mut c);
            }
        }
        out
    }

    fn fill(&self, provider: &str, handle: &str) -> Result<Secrets, ProviderError> {
        let p = self.all().into_iter().find(|p| p.info().id == provider).ok_or(ProviderError::NotFound)?;
        p.fill(handle)
    }

    fn save(&self, c: &SaveCandidate) -> Result<(), ProviderError> {
        // the first provider that keeps it
        let mut last = ProviderError::NotFound;
        for p in self.all() {
            if !p.info().available {
                continue;
            }
            match p.save(c) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

struct RegistryObject(std::sync::Weak<Registry>);

const REGISTRY_XML: &str = r#"<interface name="com.rubisco.Autofill.Registry1">
  <method name="Register"><arg type="s" name="provider_id" direction="in"/><arg type="s" name="name" direction="in"/><arg type="s" name="icon" direction="in"/></method>
  <method name="Unregister"><arg type="s" name="provider_id" direction="in"/></method>
  <method name="GetProviders"><arg type="a(sssbb)" name="providers" direction="out"/></method>
  <signal name="ProvidersChanged"/>
</interface>
"#;

impl ObjectHandler for RegistryObject {
    fn introspect(&self) -> String {
        REGISTRY_XML.into()
    }

    fn call(&self, c: &Message) -> MethodResult {
        let r = self.0.upgrade().ok_or_else(|| MethodError::failed("shutting down"))?;
        if c.interface.as_deref().is_some_and(|i| i != AUTOFILL_REGISTRY_IFACE) {
            return Err(MethodError::unknown_method(c.member.as_deref().unwrap_or("")));
        }
        let sender = c.sender.clone().ok_or_else(|| MethodError::access_denied("no sender"))?;
        let s = |i: usize| c.body.get(i).and_then(Value::as_str).map(str::to_string);
        match c.member.as_deref().unwrap_or("") {
            "Register" => {
                r.register(&sender, &s(0).ok_or_else(|| MethodError::invalid_args("provider_id"))?, &s(1).unwrap_or_default(), &s(2).unwrap_or_default())?;
                Ok(vec![])
            }
            "Unregister" => {
                r.unregister(&sender, &s(0).ok_or_else(|| MethodError::invalid_args("provider_id"))?)?;
                Ok(vec![])
            }
            "GetProviders" => {
                let v = r.providers().into_iter().map(|p| Value::Struct(vec![Value::s(p.id), Value::s(p.name), Value::s(p.icon), Value::b(p.available), Value::b(p.builtin)])).collect();
                Ok(vec![Value::Array(Type::parse_all("(sssbb)").map_err(|e| MethodError::failed(e.0))?.remove(0), v)])
            }
            m => Err(MethodError::unknown_method(m)),
        }
    }
}
