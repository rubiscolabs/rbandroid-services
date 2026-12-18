//! The autofill service (`rbsvc-autofill`) wired into the system: package manager questions, the app's view structure through the
//! activity-task service, binding the provider's service through the activity manager, the persisted selection, and a small
//! control binder for the tests (`rbtest autofill ...`: the shell's D-Bus `com.rubisco.Android.Autofill` does the same in production).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbabi_intent::Intent as WireIntent;
use rbautofill::ProviderChoice;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{Parcel, Remotable, SpIBinder, FIRST_CALL_TRANSACTION as F};
use rbifaces::r#gen::android::app::i_application_thread::{ApplicationThreadProxy, IApplicationThread};
use rbpm::consts::*;
use rbpm::pm::Caller;
use rbsvc_autofill::assist::{read_structure_ref, StructureHeader};
use rbsvc_autofill::traits::*;
use rbsvc_autofill::{AutofillSvc, Hooks};
use rbsvc_pm::convert;
use rbsvc_task::atm::AssistReportSink;
use rbsvc_task::TaskService;

use crate::pmglue::Pkgs;

const SYS_FLAGS: i64 = MATCH_DISABLED_COMPONENTS | MATCH_DIRECT_BOOT_AWARE | MATCH_DIRECT_BOOT_UNAWARE | GET_META_DATA;
const ACTION_AUTOFILL_SERVICE: &str = "android.service.autofill.AutofillService";
const ACTION_CREDENTIAL_PROVIDER: &str = "android.service.credentials.CredentialProviderService";
const ACTION_CREDENTIAL_SYSTEM_PROVIDER: &str = "android.service.credentials.system.CredentialProviderService";
const FLAG_SYSTEM: i32 = 1;
/// `ActivityManager.ASSIST_CONTEXT_AUTOFILL`.
const ASSIST_CONTEXT_AUTOFILL: i32 = 2;

/// Package-manager questions of the autofill and credential services.
pub struct PmEnv {
    pub pkgs: Arc<Pkgs>,
    pub labels: rbshell::labels::ApkLabels,
}

impl PmEnv {
    pub fn new(pkgs: Arc<Pkgs>, locale: &str) -> Arc<PmEnv> {
        let p = pkgs.clone();
        let labels = rbshell::labels::ApkLabels::new(locale, move |pkg: &str| p.app_info(pkg, 0).and_then(|a| a.source_dir).map(PathBuf::from));
        Arc::new(PmEnv { pkgs, labels })
    }

    fn services(&self, action: &str, permission: &str) -> Vec<ServiceEntry> {
        let mut i = WireIntent::with_action(action);
        i.component = None;
        let intent = convert::intent_from_wire(&i);
        let found = self.pkgs.pm.with_pm(|pm| pm.query_intent_services(Caller::system(), &intent, None, SYS_FLAGS & !MATCH_DISABLED_COMPONENTS, 0));
        let mut out = Vec::new();
        for r in found {
            let Some(s) = r.service_info else { continue };
            if s.c.permission.as_deref() != Some(permission) || !s.c.enabled {
                continue;
            }
            let label = rbshell::labels::AppLabels::label(&self.labels, &s.c.package_name).unwrap_or_else(|| s.c.package_name.clone());
            out.push(ServiceEntry { package: s.c.package_name.clone(), class: s.c.name.clone(), label, settings_activity: None });
        }
        out
    }
}

impl PackageEnv for PmEnv {
    fn package_uid(&self, package: &str) -> Option<i32> {
        let uid = self.pkgs.pm.with_pm(|pm| pm.get_package_uid(Caller::system(), package, SYS_FLAGS, 0));
        (uid >= 0).then_some(uid)
    }

    fn service_check(&self, package: &str, class: &str) -> ServiceCheck {
        let cn = rbpm::intent::ComponentName::new(package, class);
        match self.pkgs.pm.with_pm(|pm| pm.get_service_info(Caller::system(), &cn, SYS_FLAGS, 0)) {
            Some(s) => ServiceCheck { exists: true, enabled: s.c.enabled, permission: s.c.permission },
            None => ServiceCheck { exists: false, enabled: false, permission: None },
        }
    }

    fn app_label(&self, package: &str) -> Option<String> {
        rbshell::labels::AppLabels::label(&self.labels, package)
    }

    fn autofill_services(&self) -> Vec<ServiceEntry> {
        self.services(ACTION_AUTOFILL_SERVICE, PERM_BIND_AUTOFILL_SERVICE)
    }

    fn credential_services(&self) -> Vec<ServiceEntry> {
        self.services(ACTION_CREDENTIAL_PROVIDER, PERM_BIND_CREDENTIAL_PROVIDER)
    }

    /// `CredentialProviderInfoFactory.getAvailableSystemServices`: only the services of system apps count.
    fn credential_system_services(&self) -> Vec<ServiceEntry> {
        let mut v = self.services(ACTION_CREDENTIAL_SYSTEM_PROVIDER, PERM_BIND_CREDENTIAL_PROVIDER);
        v.retain(|e| self.pkgs.app_info(&e.package, 0).is_some_and(|a| a.flags & FLAG_SYSTEM != 0));
        v
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the view structure
// ---------------------------------------------------------------------------------------------------------------

struct PendingAssist {
    token: SpIBinder,
    /// `ActivityTaskManagerService.reportAssistContextExtras` stamps the structure with the task and the activity (the app sends neither).
    task_id: i32,
    activity: Option<(String, String)>,
    done: Box<dyn FnOnce(Option<StructureHeader>) + Send>,
    deadline: Instant,
}

/// `ActivityTaskManagerInternal.requestAutofillData`: asks the app of an activity for its structure and receives its answer
/// (`reportAssistContextExtras`).
pub struct AssistGlue {
    task: TaskService,
    pending: Mutex<Vec<PendingAssist>>,
    next_session: std::sync::atomic::AtomicI32,
}

impl AssistGlue {
    pub fn new(task: TaskService) -> Arc<AssistGlue> {
        let g = Arc::new(AssistGlue { task: task.clone(), pending: Mutex::new(Vec::new()), next_session: std::sync::atomic::AtomicI32::new(1) });
        task.set_assist_sink(g.clone());
        let w = Arc::downgrade(&g);
        std::thread::Builder::new()
            .name("rbautofill-assist".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                let Some(g) = w.upgrade() else { return };
                let late: Vec<PendingAssist> = {
                    let mut p = g.pending.lock().unwrap();
                    let now = Instant::now();
                    let (late, keep): (Vec<_>, Vec<_>) = p.drain(..).partition(|x| x.deadline < now);
                    *p = keep;
                    late
                };
                for l in late {
                    (l.done)(None);
                }
            })
            .ok();
        g
    }
}

impl AssistRequester for AssistGlue {
    fn request(&self, activity_token: &SpIBinder, flags: i32, done: Box<dyn FnOnce(Option<StructureHeader>) + Send>) {
        let Some(a) = self.task.activity_for_binder(activity_token) else { return done(None) };
        let Some(thread) = self.task.activity_thread(a) else { return done(None) };
        // the token the app hands back with its answer
        let token = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "com.rubisco.AssistRequestToken".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        let (task_id, activity) = self.task.with_core(|c| (c.task_of_activity(a).map(|t| t as i32).unwrap_or(0), c.activity_component(a).map(|x| (x.package.clone(), x.class.clone()))));
        self.pending.lock().unwrap().push(PendingAssist { token: token.clone(), task_id, activity, done, deadline: Instant::now() + Duration::from_secs(5) });
        let session = self.next_session.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = ApplicationThreadProxy::new(thread);
        if p.request_assist_context_extras(activity_token, &token, ASSIST_CONTEXT_AUTOFILL, session, flags).is_err() {
            let mut g = self.pending.lock().unwrap();
            if let Some(i) = g.iter().position(|x| x.token.ptr_eq(&token)) {
                let x = g.remove(i);
                drop(g);
                (x.done)(None);
            }
        }
    }
}

impl AssistReportSink for AssistGlue {
    fn report(&self, assist_token: Option<SpIBinder>, structure: Option<&mut Parcel>) {
        let Some(t) = assist_token else { return };
        let pending = {
            let mut g = self.pending.lock().unwrap();
            let Some(i) = g.iter().position(|x| x.token.ptr_eq(&t)) else { return };
            g.remove(i)
        };
        let header = structure.and_then(|p| read_structure_ref(p).ok()).map(|mut h| {
            h.task_id = pending.task_id;
            h.activity = pending.activity.clone();
            h
        });
        (pending.done)(header);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// binding the provider's service
// ---------------------------------------------------------------------------------------------------------------

/// `RemoteFillService`'s `bindServiceAsUser` through the activity manager (`rbsvc_am::Core::bind_service_as_system`).
pub struct AmServiceBinder {
    am: Arc<rbsvc_am::Core>,
    /// Marks a package as exempt from the background-start check before the system binds its service (real Android: a bind is never
    /// refused for being in the background, and the system server is never "in the background").
    exempt: Arc<dyn Fn(&str) + Send + Sync>,
    conns: Mutex<HashMap<(String, String), SpIBinder>>,
    stop_action: &'static str,
}

impl AmServiceBinder {
    pub fn new(am: Arc<rbsvc_am::Core>, exempt: Arc<dyn Fn(&str) + Send + Sync>) -> Arc<AmServiceBinder> {
        Self::for_action(am, ACTION_AUTOFILL_SERVICE, exempt)
    }
    pub fn for_action(am: Arc<rbsvc_am::Core>, action: &'static str, exempt: Arc<dyn Fn(&str) + Send + Sync>) -> Arc<AmServiceBinder> {
        Arc::new(AmServiceBinder { am, exempt, conns: Mutex::new(HashMap::new()), stop_action: action })
    }
}

impl ServiceBinder for AmServiceBinder {
    fn bind(&self, user: i32, package: &str, class: &str, action: &str, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        // `IServiceConnection.connected(in ComponentName name, IBinder service, boolean dead)` (oneway, code 1)
        let slot: Arc<Mutex<Option<Box<dyn FnOnce(Option<SpIBinder>) + Send>>>> = Arc::new(Mutex::new(Some(done)));
        let s2 = slot.clone();
        let conn = SpIBinder::new_local(rbbinder::binder::FnService {
            descriptor: "android.app.IServiceConnection".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                if code == F && d.enforce_interface("android.app.IServiceConnection") {
                    let _ = d.read_i32();
                    let _ = <rbabi_intent::ComponentName as rbbinder::Parcelable>::read_from_parcel(d);
                    let b = d.read_strong_binder().ok().flatten();
                    if let Some(cb) = s2.lock().unwrap().take() {
                        cb(b);
                    }
                }
                0
            },
        });
        self.conns.lock().unwrap().insert((package.into(), class.into()), conn.clone());
        let am = self.am.clone();
        (self.exempt)(package);
        let (package, class, action) = (package.to_string(), class.to_string(), action.to_string());
        std::thread::spawn(move || {
            for _ in 0..70 {
                let mut intent = WireIntent::with_action(&action);
                intent.set_component(Some(rbabi_intent::ComponentName::new(&package, &class)));
                match am.bind_service_as_system(intent, None, &conn, 1 /* BIND_AUTO_CREATE */, "android", user) {
                    Ok(1) => return, // `connected` arrives through `conn`
                    Ok(rbsvc_am::ops::BIND_SYSTEM_RETRY) => std::thread::sleep(Duration::from_millis(250)),
                    other => {
                        eprintln!("rbserver: autofill: bind {package}/{class} refused: {other:?}");
                        break;
                    }
                }
            }
            if let Some(cb) = slot.lock().unwrap().take() {
                cb(None);
            }
        });
    }

    fn unbind(&self, user: i32, package: &str, class: &str) {
        if let Some(c) = self.conns.lock().unwrap().remove(&(package.to_string(), class.to_string())) {
            self.am.unbind_service(&c);
        }
        let mut intent = WireIntent::with_action(self.stop_action);
        intent.set_component(Some(rbabi_intent::ComponentName::new(package, class)));
        let who = rbsvc_am::ops::Caller { pid: std::process::id() as i32, uid: 1000 };
        let _ = self.am.stop_service(None, intent, None, user, who);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// persistence
// ---------------------------------------------------------------------------------------------------------------

/// `<dir>/<key>`: one small text file per key (atomic replace).
pub struct FileStore(pub PathBuf);

impl StateStore for FileStore {
    fn get(&self, key: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(key)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
    fn set(&self, key: &str, value: Option<&str>) {
        let _ = std::fs::create_dir_all(&self.0);
        let f = self.0.join(key);
        match value {
            Some(v) => {
                let t = self.0.join(format!(".{key}.tmp"));
                if std::fs::write(&t, v).is_ok() {
                    let _ = std::fs::rename(&t, &f);
                }
            }
            None => {
                let _ = std::fs::remove_file(&f);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the control binder
// ---------------------------------------------------------------------------------------------------------------

/// `com.rubisco.IAutofillControl`: 1 `setService(String)` -> String (`ok` or the reason), 2 `choose(int set, int index)` -> boolean
/// (set 0 = the latest), 3 `state()` -> String (provider, sessions, the log), 4 `listServices()` -> String, 5 `saveDecision(boolean)`.
/// For `rbtest autofill` and the shell's D-Bus object; callers must be the shell (uid 2000), root or system.
pub struct AutofillControl {
    pub svc: Arc<AutofillSvc>,
    pub last: Arc<Mutex<Option<rbautofill::SuggestionSet>>>,
    pub last_save: Arc<Mutex<Option<rbautofill::SavePrompt>>>,
}

/// The credential service and its latest open selector (for the control binder: `rbtest autofill credential-*`).
static CRED: std::sync::OnceLock<Arc<rbsvc_autofill::credential::CredentialSvc>> = std::sync::OnceLock::new();
static CRED_LAST: Mutex<Option<u64>> = Mutex::new(None);

pub const CONTROL_SERVICE: &str = "rbautofill_ctl";
pub const CONTROL_DESCRIPTOR: &str = "com.rubisco.IAutofillControl";

impl Remotable for AutofillControl {
    fn descriptor(&self) -> String {
        CONTROL_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        let uid = rbbinder::calling_uid();
        if !(uid == 0 || uid == 1000 || uid == 2000) || !data.enforce_interface(CONTROL_DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        reply.write_no_exception();
        match code {
            c if c == F => {
                let s = data.read_string16().ok().flatten().unwrap_or_default();
                let r = match ProviderChoice::parse(&s) {
                    None if s.is_empty() || s == "none" => self.svc.set_service(None),
                    None => Err(format!("cannot parse {s:?}")),
                    Some(c) => self.svc.set_service(Some(c)),
                };
                reply.write_string16(Some(&match r {
                    Ok(()) => "ok".to_string(),
                    Err(e) => e,
                }));
            }
            c if c == F + 1 => {
                let (set, index) = (data.read_i32().unwrap_or(0), data.read_i32().unwrap_or(0));
                let l = self.last.lock().unwrap().clone();
                let ok = match l {
                    Some(l) if set == 0 || set as u64 == l.set_id => {
                        self.svc.suggestion_chosen(l.session, l.set_id, index.max(0) as usize);
                        true
                    }
                    _ => false,
                };
                reply.write_bool(ok);
            }
            c if c == F + 2 => {
                let mut s = format!("provider={}\n", self.svc.provider().map(|p| p.flatten()).unwrap_or_else(|| "none".into()));
                if let Some(l) = self.last.lock().unwrap().as_ref() {
                    s += &format!("last-set={} session={} items={:?}\n", l.set_id, l.session, l.items.iter().map(|i| i.label.clone()).collect::<Vec<_>>());
                }
                for l in self.svc.log_lines() {
                    s += &l;
                    s.push('\n');
                }
                reply.write_string16(Some(&s));
            }
            c if c == F + 3 => {
                let mut s = String::new();
                for e in self.svc.hooks().pkg.autofill_services() {
                    s += &format!("{}/{}\t{}\n", e.package, e.class, e.label);
                }
                reply.write_string16(Some(&s));
            }
            c if c == F + 4 => {
                let accept = data.read_bool().unwrap_or(false);
                let l = self.last_save.lock().unwrap().take();
                if let Some(l) = l {
                    self.svc.save_decided(l.session, accept);
                }
            }
            // 6 credential-state, 7 credential-pick(req, index) (req 0 = the latest selector, index -1 = dismiss), 8 credential-enable(String csv)
            c if c == F + 5 => {
                let mut s = format!("selector={:?}\n", *CRED_LAST.lock().unwrap());
                if let Some(c) = CRED.get() {
                    s += &format!("enabled={:?}\n", c.enabled_providers());
                    for l in c.log_lines() {
                        s += &l;
                        s.push('\n');
                    }
                }
                reply.write_string16(Some(&s));
            }
            c if c == F + 6 => {
                let (req, index) = (data.read_i64().unwrap_or(0) as u64, data.read_i32().unwrap_or(0));
                let latest = *CRED_LAST.lock().unwrap();
                let r = if req == 0 { latest } else { Some(req) };
                let ok = match (CRED.get(), r) {
                    (Some(c), Some(r)) => {
                        if index < 0 { c.dismissed(r) } else { c.selected(r, index as usize) }
                        true
                    }
                    _ => false,
                };
                reply.write_bool(ok);
            }
            c if c == F + 7 => {
                let csv = data.read_string16().ok().flatten().unwrap_or_default();
                let list: Vec<String> = csv.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
                if let Some(c) = CRED.get() {
                    c.set_enabled(&list, &list);
                }
                reply.write_bool(CRED.get().is_some());
            }
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

/// A shell for the bring-up: remembers the latest suggestion set and save prompt for the control binder (and logs them).
pub struct TestShell {
    pub last: Arc<Mutex<Option<rbautofill::SuggestionSet>>>,
    pub last_save: Arc<Mutex<Option<rbautofill::SavePrompt>>>,
    pub inner: Option<Arc<dyn ShellAutofill>>,
}

impl ShellAutofill for TestShell {
    fn show_suggestions(&self, set: &rbautofill::SuggestionSet) {
        eprintln!("rbserver: autofill: suggestions for session {}: {:?}", set.session, set.items.iter().map(|i| &i.label).collect::<Vec<_>>());
        *self.last.lock().unwrap() = Some(set.clone());
        if let Some(i) = &self.inner {
            i.show_suggestions(set);
        }
    }
    fn hide_suggestions(&self, session: i32, set_id: u64) {
        let mut l = self.last.lock().unwrap();
        if l.as_ref().is_some_and(|x| x.set_id == set_id) {
            *l = None;
        }
        if let Some(i) = &self.inner {
            i.hide_suggestions(session, set_id);
        }
    }
    fn prompt_save(&self, p: &rbautofill::SavePrompt) {
        eprintln!("rbserver: autofill: save prompt for session {} ({} field(s))", p.session, p.fields.len());
        *self.last_save.lock().unwrap() = Some(p.clone());
        if let Some(i) = &self.inner {
            i.prompt_save(p);
        }
    }
    fn session_ended(&self, session: i32) {
        if let Some(i) = &self.inner {
            i.session_ended(session);
        }
    }
}

/// Builds the autofill service for the system; returns it with the binders to register.
pub fn build(pkgs: Arc<Pkgs>, task: TaskService, am: Arc<rbsvc_am::Core>, exempt: Arc<dyn Fn(&str) + Send + Sync>, data_dir: &str, locale: &str, shell: Option<Arc<dyn ShellAutofill>>, rubisco: Option<Arc<dyn rbautofill::CredentialProviders>>) -> (Arc<AutofillSvc>, SpIBinder, SpIBinder) {
    let env = PmEnv::new(pkgs, locale);
    let last = Arc::new(Mutex::new(None));
    let last_save = Arc::new(Mutex::new(None));
    let test_shell: Arc<dyn ShellAutofill> = Arc::new(TestShell { last: last.clone(), last_save: last_save.clone(), inner: shell });
    // 20 s, not AOSP's 5: a password manager cold-starts in a process of its own (KeePassDX took ~6.5 s in the VM, Bitwarden is bigger)
    let cfg = rbautofill::Config { request_timeout_ms: 20_000, debug: std::env::var_os("RB_AUTOFILL_LOG").is_some(), inline_suggestions: std::env::var("RB_AUTOFILL_INLINE").map(|v| v == "1").unwrap_or(false), ..Default::default() };
    let start = Instant::now();
    let svc = AutofillSvc::new(Hooks {
        pkg: env,
        assist: AssistGlue::new(task),
        binder: AmServiceBinder::new(am, exempt),
        shell: test_shell,
        rubisco,
        store: Arc::new(FileStore(PathBuf::from(format!("{data_dir}/system/rb-autofill")))),
        now_ms: Arc::new(move || start.elapsed().as_millis() as u64),
        config: cfg,
        spawn_ticker: true,
    });
    let ctl = SpIBinder::new_local(AutofillControl { svc: svc.clone(), last, last_save });
    let b = svc.binder();
    (svc, b, ctl)
}

/// The shell bridge's way into the service (answers of the suggestion strip, the save prompt, the settings app).
pub struct SvcCore(pub Arc<AutofillSvc>);

impl rbshell::autofill::AutofillCoreApi for SvcCore {
    fn suggestion_chosen(&self, session: i32, set_id: u64, index: usize) {
        self.0.suggestion_chosen(session, set_id, index);
    }
    fn suggestions_dismissed(&self, session: i32, set_id: u64) {
        self.0.suggestions_dismissed(session, set_id);
    }
    fn save_decided(&self, session: i32, accepted: bool) {
        self.0.save_decided(session, accepted);
    }
    fn service(&self) -> Option<String> {
        self.0.provider().map(|p| p.flatten())
    }
    fn set_service(&self, component: Option<&str>) -> Result<(), String> {
        match component {
            None => self.0.set_service(None),
            Some(c) => match ProviderChoice::parse(c) {
                Some(p) => self.0.set_service(Some(p)),
                None => Err(format!("cannot parse {c:?}")),
            },
        }
    }
    fn services(&self) -> Vec<(String, String)> {
        self.0.hooks().pkg.autofill_services().into_iter().map(|e| (format!("{}/{}", e.package, e.class), e.label)).collect()
    }
}

/// `Settings.Secure.AUTOFILL_SERVICE` as Android's Settings app writes it (`ACTION_REQUEST_SET_AUTOFILL_SERVICE`): the settings provider keeps
/// `/data/system/users/0/settings_secure.xml`; a change of that one value after start-up selects the service (checked every 2 s).
pub fn spawn_settings_watch(svc: Arc<AutofillSvc>, data_dir: &str) {
    let path = PathBuf::from(format!("{data_dir}/system/users/0/settings_secure.xml"));
    let w = Arc::downgrade(&svc);
    drop(svc);
    std::thread::Builder::new()
        .name("rbautofill-settings".into())
        .spawn(move || {
            let mut last: Option<Option<String>> = None;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let Some(svc) = w.upgrade() else { return };
                let now = std::fs::read_to_string(&path).ok().map(|t| setting_value(&t, "autofill_service"));
                let Some(now) = now else { continue };
                match &last {
                    None => last = Some(now),
                    Some(prev) if *prev != now => {
                        eprintln!("rbserver: autofill: Settings.Secure.autofill_service is now {now:?}");
                        let r = match now.as_deref().and_then(ProviderChoice::parse) {
                            Some(c) => svc.set_service(Some(c)),
                            None => svc.set_service(None),
                        };
                        if let Err(e) = r {
                            eprintln!("rbserver: autofill: not applied: {e}");
                        }
                        last = Some(now);
                    }
                    _ => {}
                }
            }
        })
        .ok();
}

/// The `value` of the `<setting name="NAME" ... value="..."/>` element of a SettingsProvider XML file.
pub fn setting_value(xml: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\"");
    let at = xml.find(&needle)?;
    let start = xml[..at].rfind('<')?;
    let end = at + xml[at..].find('>')?;
    let tag = &xml[start..end];
    let v = tag.split("value=\"").nth(1)?.split('"').next()?;
    let v = v.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'");
    (v != "null" && !v.is_empty()).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_settings_secure_value() {
        let x = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<settings version="223">
  <setting id="21" name="autofill_service" value="com.example.vault/com.example.vault.Fill" package="android" defaultValue="null" defaultSysSet="true" />
  <setting id="22" name="other" value="x" package="android" />
</settings>"#;
        assert_eq!(setting_value(x, "autofill_service").as_deref(), Some("com.example.vault/com.example.vault.Fill"));
        assert_eq!(setting_value(x, "other").as_deref(), Some("x"));
        assert_eq!(setting_value(x, "missing"), None);
        assert_eq!(setting_value(r#"<setting name="autofill_service" value="null" />"#, "autofill_service"), None);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// credentials
// ---------------------------------------------------------------------------------------------------------------

/// Sends the `PendingIntent` of a provider's entry as the system (`IIntentSender.send`).
pub struct PiLauncher;

impl rbsvc_autofill::credential::EntryLauncher for PiLauncher {
    fn launch(&self, sender: &SpIBinder, fill_in: &WireIntent) -> bool {
        let token = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "com.rubisco.CredentialToken".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        let receiver = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "android.content.IIntentReceiver".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
        let p = rbifaces::r#gen::android::content::i_intent_sender::IntentSenderProxy::new(sender.clone());
        use rbifaces::r#gen::android::content::i_intent_sender::IIntentSender;
        p.send(0, fill_in, "", &token, &receiver, "", &rbabi_intent::Bundle::new()).is_ok()
    }
}

/// Wires the credential service: providers from the package manager, the selector in the shell, the entry activities followed through
/// the task service's result observer.
pub fn build_credential(
    pkgs: Arc<Pkgs>,
    task: TaskService,
    am: Arc<rbsvc_am::Core>,
    exempt: Arc<dyn Fn(&str) + Send + Sync>,
    data_dir: &str,
    locale: &str,
    shell: Option<Arc<dyn rbsvc_autofill::credential::ShellCredentials>>,
    rubisco: Option<Arc<dyn rbautofill::CredentialProviders>>,
) -> (Arc<rbsvc_autofill::credential::CredentialSvc>, SpIBinder) {
    use rbsvc_autofill::credential::*;
    let env = PmEnv::new(pkgs.clone(), locale);
    let start = Instant::now();
    let p2 = pkgs.clone();
    let svc = CredentialSvc::new(CredHooks {
        pkg: env,
        binder: AmServiceBinder::for_action(am, ACTION_CREDENTIAL_PROVIDER, exempt),
        shell: shell.unwrap_or_else(|| Arc::new(LogSelector)),
        launcher: Arc::new(PiLauncher),
        rubisco,
        store: Arc::new(FileStore(PathBuf::from(format!("{data_dir}/system/rb-autofill")))),
        signing: Arc::new(move |pkg: &str| {
            p2.pm.with_pm(|pm| pm.get_package_info(Caller::system(), pkg, GET_SIGNING_CERTIFICATES, 0)).and_then(|i| i.signing_info).map(|s| s.signatures).unwrap_or_default()
        }),
        now_ms: Arc::new(move || start.elapsed().as_millis() as u64),
        spawn_ticker: true,
    });
    let w = Arc::downgrade(&svc);
    task.set_result_observer(Arc::new(move |e: &rbsvc_task::ActivityResult| {
        // runs under the task service lock: only queue
        let Some(launch) = e.launch.as_ref().and_then(|i| i.extras.as_ref()).and_then(|b| b.to_wire().ok()) else {
            if e.component.class.contains("Credential") || e.component.class.contains("SignIn") {
                eprintln!("rbserver: credential: {} finished (code {}) without readable launch extras", e.component.class, e.result_code);
            }
            return;
        };
        let result = e.data.as_ref().and_then(|d| d.extras.as_ref()).and_then(|b| b.to_wire().ok()).unwrap_or_default();
        let code = e.result_code;
        let w = w.clone();
        std::thread::spawn(move || {
            if let Some(s) = w.upgrade() {
                s.activity_finished(&launch, code, &result);
            }
        });
    }));
    let b = svc.binder();
    let _ = CRED.set(svc.clone());
    (svc, b)
}

/// The bring-up selector (no shell): logs and picks nothing; `rbtest autofill credential-pick N` answers.
pub struct LogSelector;
impl rbsvc_autofill::credential::ShellCredentials for LogSelector {
    fn show(&self, req: u64, package: &str, _kind: rbautofill::credman::ReqKind, entries: &[rbautofill::credman::EntryView]) {
        *CRED_LAST.lock().unwrap() = Some(req);
        eprintln!("rbserver: credential: selector for request {req} ({package}): {:?}", entries.iter().map(|e| format!("{} / {} ({})", e.title, e.subtitle, e.provider)).collect::<Vec<_>>());
    }
    fn hide(&self, req: u64) {
        let mut l = CRED_LAST.lock().unwrap();
        if *l == Some(req) {
            *l = None;
        }
    }
}

/// The shell bridge's answers into the credential service.
pub struct CredCore(pub Arc<rbsvc_autofill::credential::CredentialSvc>);
impl rbshell::autofill::CredentialCoreApi for CredCore {
    fn selected(&self, req: u64, index: usize) {
        self.0.selected(req, index);
    }
    fn dismissed(&self, req: u64) {
        self.0.dismissed(req);
    }
}
