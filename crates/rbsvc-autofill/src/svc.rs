//! `AutofillSvc`: the core behind a lock, the ordered effect executor, and the entry points of the manager binder.
//!
//! Lock order: `core` -> (nothing else while held). Effects are queued under the core lock and performed by whichever thread
//! gets to drain (one at a time, in order, no lock held), so a callback that comes straight back in cannot deadlock and
//! the order of the effects is the order of the state changes.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use rbabi_intent::{Bundle, Intent, ParcelableValue, Value as BValue};
use rbautofill::core::*;
use rbautofill::model::*;
use rbautofill::provider::*;
use rbbinder::{DeathRecipient, Parcel, SpIBinder};

use crate::assist::*;
use crate::client::ClientProxy;
use crate::fill::*;
use crate::handles::Handles;
use crate::service_proxy::*;
use crate::traits::*;

pub const EXTRA_ASSIST_STRUCTURE: &str = "android.view.autofill.extra.ASSIST_STRUCTURE";
pub const EXTRA_AUTHENTICATION_RESULT: &str = "android.view.autofill.extra.AUTHENTICATION_RESULT";
pub const EXTRA_CLIENT_STATE: &str = "android.view.autofill.extra.CLIENT_STATE";
pub const ASSIST_STRUCTURE_CLASS: &str = "android.app.assist.AssistStructure";
pub const FILL_RESPONSE_CLASS: &str = "android.service.autofill.FillResponse";
pub const DATASET_CLASS_NAME: &str = "android.service.autofill.Dataset";
/// A bound service is let go after this long without a request (`RemoteFillService.TIMEOUT_IDLE_BIND_MILLIS`: 5 s).
const IDLE_UNBIND: Duration = Duration::from_secs(10);
/// The persisted selection (`Settings.Secure.AUTOFILL_SERVICE`).
pub const STORE_KEY_SERVICE: &str = "autofill_service";

/// Everything the service is wired to.
pub struct Hooks {
    pub pkg: Arc<dyn PackageEnv>,
    pub assist: Arc<dyn AssistRequester>,
    pub binder: Arc<dyn ServiceBinder>,
    pub shell: Arc<dyn ShellAutofill>,
    pub rubisco: Option<Arc<dyn CredentialProviders>>,
    pub store: Arc<dyn StateStore>,
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub config: Config,
    /// `false` in tests that drive `tick` by hand.
    pub spawn_ticker: bool,
}

struct EnvImpl {
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    pkg: Arc<dyn PackageEnv>,
}

impl AutofillEnv for EnvImpl {
    fn now_ms(&self) -> u64 {
        (self.now)()
    }
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool {
        uid == 0 || uid == 1000 || uid == 2000 || self.pkg.package_uid(package) == Some(uid)
    }
}

struct ClientEntry {
    binder: SpIBinder,
    uid: i32,
    user: i32,
}

enum Conn {
    Binding(Vec<Box<dyn FnOnce(Option<SpIBinder>) + Send>>),
    Bound { binder: SpIBinder, last_used: Instant },
}

type ConnKey = (i32, String, String);

pub struct AutofillSvc {
    core: Mutex<AutofillCore>,
    outbox: Mutex<VecDeque<Effect>>,
    draining: AtomicBool,
    pub handles: Handles,
    clients: Mutex<(u64, HashMap<u64, ClientEntry>)>,
    conns: Mutex<HashMap<ConnKey, Conn>>,
    channels: Mutex<HashMap<i32, Vec<SpIBinder>>>,
    /// Channels of ended sessions, kept a while: a service may still be reading a `SaveRequest` or an authentication's structure.
    graveyard: Mutex<Vec<(Instant, Vec<SpIBinder>)>>,
    hooks: Hooks,
    env: EnvImpl,
    weak: Weak<AutofillSvc>,
    /// Log of what the service did (`RB_AUTOFILL_LOG`): one line per effect, never with a value in it.
    log: Mutex<Vec<String>>,
}

struct ClientDeath {
    svc: Weak<AutofillSvc>,
    id: ClientId,
}

impl DeathRecipient for ClientDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.svc.upgrade() {
            s.client_died(self.id);
        }
    }
}

impl AutofillSvc {
    pub fn new(hooks: Hooks) -> Arc<AutofillSvc> {
        let env = EnvImpl { now: hooks.now_ms.clone(), pkg: hooks.pkg.clone() };
        let mut core = AutofillCore::new(hooks.config.clone());
        if let Some(c) = hooks.store.get(STORE_KEY_SERVICE).as_deref().and_then(ProviderChoice::parse) {
            core.set_provider(0, Some(c));
            let _ = core.take_effects();
        }
        let spawn = hooks.spawn_ticker;
        let svc = Arc::new_cyclic(|w| AutofillSvc {
            core: Mutex::new(core),
            outbox: Mutex::new(VecDeque::new()),
            draining: AtomicBool::new(false),
            handles: Handles::new(),
            clients: Mutex::new((0, HashMap::new())),
            conns: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            graveyard: Mutex::new(Vec::new()),
            hooks,
            env,
            weak: w.clone(),
            log: Mutex::new(Vec::new()),
        });
        if spawn {
            let w = Arc::downgrade(&svc);
            std::thread::Builder::new()
                .name("rbautofill-tick".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(500));
                    let Some(s) = w.upgrade() else { return };
                    s.tick();
                })
                .ok();
        }
        svc
    }

    pub fn hooks(&self) -> &Hooks {
        &self.hooks
    }

    fn note(&self, m: String) {
        if std::env::var_os("RB_AUTOFILL_LOG").is_some() {
            eprintln!("rbserver: autofill: {m}");
        }
        let mut l = self.log.lock().unwrap();
        if l.len() > 400 {
            l.drain(..200);
        }
        l.push(m);
    }

    /// The lines of what the service did (tests).
    pub fn log_lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// Runs `f` on the core, queues its effects, then performs whatever is queued.
    pub fn with_core<R>(&self, f: impl FnOnce(&mut AutofillCore, &dyn AutofillEnv) -> R) -> R {
        let r = {
            let mut c = self.core.lock().unwrap();
            let r = f(&mut c, &self.env);
            let e = c.take_effects();
            if !e.is_empty() {
                self.outbox.lock().unwrap().extend(e);
            }
            r
        };
        self.drain();
        r
    }

    fn drain(&self) {
        loop {
            if self.draining.swap(true, Ordering::SeqCst) {
                return; // another thread performs the queue, in order
            }
            loop {
                let e = self.outbox.lock().unwrap().pop_front();
                match e {
                    Some(e) => self.perform(e),
                    None => break,
                }
            }
            self.draining.store(false, Ordering::SeqCst);
            if self.outbox.lock().unwrap().is_empty() {
                return;
            }
        }
    }

    // ------------------------------------------------------------------------------------------------------
    // clients
    // ------------------------------------------------------------------------------------------------------

    fn client_of(&self, id: ClientId) -> Option<(ClientProxy, i32)> {
        self.clients.lock().unwrap().1.get(&id).map(|c| (ClientProxy(c.binder.clone()), c.uid))
    }

    /// `addClient`: the flags for the result receiver.
    pub fn add_client(&self, client: &SpIBinder, component: Option<(String, String)>, user: i32, uid: i32) -> i32 {
        let (id, fresh) = {
            let mut g = self.clients.lock().unwrap();
            if let Some((id, _)) = g.1.iter().find(|(_, c)| c.binder.ptr_eq(client)) {
                (*id, false)
            } else {
                g.0 += 1;
                let id = g.0;
                g.1.insert(id, ClientEntry { binder: client.clone(), uid, user });
                (id, true)
            }
        };
        if fresh {
            let d: Arc<dyn DeathRecipient> = Arc::new(ClientDeath { svc: self.weak.clone(), id });
            let _ = client.link_to_death(d);
        }
        self.with_core(|c, _| c.add_client(id, component, user, uid))
    }

    pub fn client_id(&self, b: &SpIBinder) -> Option<ClientId> {
        self.clients.lock().unwrap().1.iter().find(|(_, c)| c.binder.ptr_eq(b)).map(|(k, _)| *k)
    }

    pub fn remove_client(&self, b: &SpIBinder) {
        if let Some(id) = self.client_id(b) {
            self.client_died(id);
        }
    }

    pub fn client_died(&self, id: ClientId) {
        self.clients.lock().unwrap().1.remove(&id);
        self.with_core(|c, _| c.remove_client(id));
    }

    // ------------------------------------------------------------------------------------------------------
    // the calls of the manager binder
    // ------------------------------------------------------------------------------------------------------

    pub fn start_session(&self, client: &SpIBinder, activity_token: SpIBinder, app_callback: Option<SpIBinder>, mut a: StartArgs) -> i32 {
        let Some(cid) = self.client_id(client) else { return NO_SESSION };
        a.client = cid;
        a.activity_token = self.handles.put_binder_for(0, activity_token);
        a.app_callback = app_callback.map(|b| self.handles.put_binder_for(0, b));
        let token = a.activity_token;
        let cb = a.app_callback;
        let id = self.with_core(|c, env| c.start_session(env, a));
        if id == NO_SESSION {
            self.handles.release(token);
            if let Some(h) = cb {
                self.handles.release(h);
            }
        } else {
            self.handles.adopt(token, id);
            if let Some(h) = cb {
                self.handles.adopt(h, id);
            }
        }
        id
    }

    pub fn update_session(&self, session: i32, id: AutofillId, bounds: Rect, value: Option<Value>, action: i32, flags: i32, uid: i32) {
        self.with_core(|c, env| c.update_session(env, session, id, bounds, value, action, flags, uid));
    }

    pub fn finish_session(&self, session: i32, reason: i32) {
        self.with_core(|c, env| c.finish_session(env, session, reason));
    }

    pub fn cancel_session(&self, session: i32) {
        self.with_core(|c, _| c.cancel_session(session));
    }

    /// `setAuthenticationResult(data, sessionId, authenticationId)`.
    pub fn set_authentication_result(&self, data: Option<Bundle>, session: i32, auth_id: i32) {
        let mut store = self.handles.for_session(session);
        let (result, cs) = match &data {
            None => (AuthResult::Nothing, None),
            Some(b) => {
                let cs = match b.get(EXTRA_CLIENT_STATE) {
                    Some(BValue::Bundle(cs)) => Some(self.handles.put_bundle_for(session, (**cs).clone())),
                    _ => None,
                };
                let r = match b.get(EXTRA_AUTHENTICATION_RESULT) {
                    Some(BValue::Parcelable(pv)) => parse_auth_result(pv, &mut store),
                    _ => AuthResult::Nothing,
                };
                (r, cs)
            }
        };
        self.note(format!("auth result session {session} id {auth_id:#x}: {}", match &result {
            AuthResult::Response(r) => format!("response, {} dataset(s)", r.datasets.len()),
            AuthResult::Dataset(_) => "dataset".into(),
            AuthResult::Nothing => "nothing".into(),
        }));
        self.with_core(|c, env| c.authentication_result(env, session, auth_id, result, cs));
    }

    pub fn suggestion_chosen(&self, session: i32, set_id: u64, index: usize) {
        self.with_core(|c, env| c.suggestion_chosen(env, session, set_id, index));
    }

    pub fn suggestions_dismissed(&self, session: i32, set_id: u64) {
        self.with_core(|c, _| c.suggestions_dismissed(session, set_id));
    }

    pub fn save_decided(&self, session: i32, accepted: bool) {
        self.with_core(|c, env| c.save_decided(env, session, accepted));
    }

    pub fn tick(&self) {
        let pending = self.core.lock().unwrap().has_pending();
        if pending {
            self.with_core(|c, env| c.tick(env));
        }
        self.graveyard.lock().unwrap().retain(|(t, _)| t.elapsed() < Duration::from_secs(120));
        // idle services are let go
        let sessions = self.core.lock().unwrap().session_count();
        if sessions == 0 {
            let mut drop_keys = Vec::new();
            {
                let g = self.conns.lock().unwrap();
                for (k, c) in g.iter() {
                    if let Conn::Bound { last_used, .. } = c {
                        if last_used.elapsed() > IDLE_UNBIND {
                            drop_keys.push(k.clone());
                        }
                    }
                }
            }
            for k in drop_keys {
                self.conns.lock().unwrap().remove(&k);
                self.hooks.binder.unbind(k.0, &k.1, &k.2);
            }
        }
    }

    // ------------------------------------------------------------------------------------------------------
    // the provider choice (`Settings.Secure.AUTOFILL_SERVICE`)
    // ------------------------------------------------------------------------------------------------------

    pub fn provider(&self) -> Option<ProviderChoice> {
        self.core.lock().unwrap().provider(0).cloned()
    }

    /// Selects the autofill provider of the user. An Android service must exist, be enabled and require
    /// `BIND_AUTOFILL_SERVICE` (`AutofillServiceInfo`); the choice is persisted.
    pub fn set_service(&self, choice: Option<ProviderChoice>) -> Result<(), String> {
        if let Some(ProviderChoice::Android { package, class }) = &choice {
            let chk = self.hooks.pkg.service_check(package, class);
            if !chk.exists {
                return Err(format!("{package}/{class} is not an installed service"));
            }
            if !chk.enabled {
                return Err(format!("{package}/{class} is disabled"));
            }
            if chk.permission.as_deref() != Some(PERM_BIND_AUTOFILL_SERVICE) {
                return Err(format!("{package}/{class} does not require {PERM_BIND_AUTOFILL_SERVICE}"));
            }
        }
        if choice == Some(ProviderChoice::Rubisco) && self.hooks.rubisco.is_none() {
            return Err("no Rubisco credential provider is wired".into());
        }
        self.hooks.store.set(STORE_KEY_SERVICE, choice.as_ref().map(|c| c.flatten()).as_deref());
        self.note(format!("service set to {}", choice.as_ref().map(|c| c.flatten()).unwrap_or_else(|| "none".into())));
        self.with_core(|c, _| c.set_provider(0, choice));
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------------
    // effects
    // ------------------------------------------------------------------------------------------------------

    fn perform(&self, e: Effect) {
        match e {
            Effect::ClientSetState { client, flags } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.set_state(flags);
                }
            }
            Effect::ClientAutofill { client, session, ids, values, hide_highlight } => {
                self.note(format!("autofill session {session}: {} field(s)", ids.len()));
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.autofill(session, &ids, &values, hide_highlight);
                }
            }
            Effect::ClientAuthenticate { client, session, auth_id, sender, request_id: _, client_state, structure, inline } => {
                let Some((p, _)) = self.client_of(client) else { return };
                let Some(sender) = self.handles.binder(sender) else { return };
                let channel = self.channel(session, structure.clone(), true);
                let mut intent = Intent::default();
                let mut extras = Bundle::new();
                extras.put_parcelable_value(EXTRA_ASSIST_STRUCTURE, structure_parcelable(&structure, &channel));
                if let Some(cs) = client_state.and_then(|h| self.handles.bundle(h)) {
                    extras.put_bundle(EXTRA_CLIENT_STATE, cs);
                }
                intent.extras = Some(extras);
                self.note(format!("authenticate session {session} id {auth_id:#x}"));
                let _ = p.authenticate(session, auth_id, &sender, &intent, inline);
            }
            Effect::ClientSetTrackedViews { client, session, savable, save_on_all_invisible, save_on_finish, fillable, trigger } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.set_tracked_views(session, savable.as_deref(), save_on_all_invisible, save_on_finish, fillable.as_deref(), trigger.as_ref());
                }
            }
            Effect::ClientNotifyNoFillUi { client, session, id, finished_state } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.notify_no_fill_ui(session, &id, finished_state);
                }
            }
            Effect::ClientSetSessionFinished { client, state, ids } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.set_session_finished(state, &ids);
                }
            }
            Effect::ClientDisableAutofill { client, duration_ms, component } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.notify_disable_autofill(duration_ms, component.as_ref());
                }
            }
            Effect::ClientHideFillUi { client, session, id } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.request_hide_fill_ui(session, &id);
                }
            }
            Effect::ClientSaveUiState { client, session, shown } => {
                if let Some((p, _)) = self.client_of(client) {
                    let _ = p.set_save_ui_state(session, shown);
                }
            }
            Effect::RequestStructure { session, request_id, activity_token, flags } => {
                let Some(tok) = self.handles.binder(activity_token) else {
                    return self.structure_failed(session, request_id);
                };
                let weak = self.weak.clone();
                self.hooks.assist.request(
                    &tok,
                    flags,
                    Box::new(move |header| {
                        let Some(svc) = weak.upgrade() else { return };
                        // the pull talks to the app: never on the thread that delivered the report
                        std::thread::spawn(move || svc.pull_structure(session, request_id, header));
                    }),
                );
            }
            Effect::CallFill { session, request_id, provider, user, contexts, client_state, flags, inline_max } => {
                self.call_fill(session, request_id, provider, user, contexts, client_state, flags, inline_max);
            }
            Effect::CallSave { session, provider, user, contexts, client_state, dataset_ids } => {
                self.call_save(session, provider, user, contexts, client_state, dataset_ids);
            }
            Effect::CallSessionDestroyed { provider, user } => {
                if let ProviderChoice::Android { package, class } = provider {
                    let key = (user, package, class);
                    let b = match self.conns.lock().unwrap().get(&key) {
                        Some(Conn::Bound { binder, .. }) => Some(binder.clone()),
                        _ => None,
                    };
                    if let Some(b) = b {
                        let _ = ServiceProxy(b).on_session_destroyed();
                    }
                }
            }
            Effect::RubiscoQuery { session, request_id, query } => {
                let Some(r) = self.hooks.rubisco.clone() else { return self.structure_failed(session, request_id) };
                let weak = self.weak.clone();
                std::thread::spawn(move || {
                    let c = r.query(&query);
                    if let Some(s) = weak.upgrade() {
                        s.note(format!("rubisco query for {}: {} candidate(s)", query.matching_key(), c.len()));
                        s.with_core(|core, env| core.rubisco_candidates(env, session, request_id, c));
                    }
                });
            }
            Effect::RubiscoFill { session, request_id, dataset, provider, handle } => {
                let Some(r) = self.hooks.rubisco.clone() else { return };
                let weak = self.weak.clone();
                std::thread::spawn(move || {
                    let res = r.fill(&provider, &handle);
                    if let Some(s) = weak.upgrade() {
                        s.note(format!("rubisco fill via {provider}: {}", if res.is_ok() { "ok" } else { "refused" }));
                        s.with_core(|core, _| core.rubisco_secrets(session, request_id, dataset, res));
                    }
                });
            }
            Effect::RubiscoSave { session: _, candidate } => {
                let Some(r) = self.hooks.rubisco.clone() else { return };
                let weak = self.weak.clone();
                std::thread::spawn(move || {
                    let res = r.save(&candidate);
                    if let Some(s) = weak.upgrade() {
                        s.note(format!("rubisco save: {}", if res.is_ok() { "ok" } else { "failed" }));
                    }
                });
            }
            Effect::ShowSuggestions(set) => {
                self.note(format!("show {} suggestion(s) session {} set {}", set.items.len(), set.session, set.set_id));
                self.hooks.shell.show_suggestions(&set);
            }
            Effect::HideSuggestions { session, set_id } => self.hooks.shell.hide_suggestions(session, set_id),
            Effect::PromptSave(p) => {
                self.note(format!("save prompt session {}", p.session));
                self.hooks.shell.prompt_save(&p);
            }
            Effect::SessionDestroyed { session } => {
                self.handles.release_session(session);
                if let Some(ch) = self.channels.lock().unwrap().remove(&session) {
                    self.graveyard.lock().unwrap().push((Instant::now(), ch));
                }
                self.hooks.shell.session_ended(session);
            }
        }
    }

    fn structure_failed(&self, session: i32, request_id: i32) {
        self.with_core(|c, env| c.structure_ready(env, session, request_id, None));
    }

    fn pull_structure(&self, session: i32, request_id: i32, header: Option<StructureHeader>) {
        let Some(h) = header else { return self.structure_failed(session, request_id) };
        let mut store = self.handles.for_session(session);
        match pull(&h, &mut store) {
            Ok(s) => {
                self.note(format!("structure of session {session}: {} windows, {} nodes", s.windows.len(), s.nodes().len()));
                self.with_core(|c, env| c.structure_ready(env, session, request_id, Some(Arc::new(s))));
            }
            Err(e) => {
                self.note(format!("structure of session {session} unreadable: status {e}"));
                self.structure_failed(session, request_id)
            }
        }
    }

    /// A channel binder for a structure, kept alive with the session.
    fn channel(&self, session: i32, s: Arc<Structure>, sanitize: bool) -> SpIBinder {
        let h = self.handles.clone();
        let extras: Arc<dyn Fn(Handle) -> Option<Bundle> + Send + Sync> = Arc::new(move |x| h.bundle(x));
        let b = StructureChannel::new(s, sanitize, extras);
        self.channels.lock().unwrap().entry(session).or_default().push(b.clone());
        b
    }

    /// Runs `job` with the bound service (binding it first when needed); `None`: it could not be bound.
    fn with_service(&self, user: i32, package: &str, class: &str, job: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        let key: ConnKey = (user, package.to_string(), class.to_string());
        {
            let mut g = self.conns.lock().unwrap();
            match g.get_mut(&key) {
                Some(Conn::Bound { binder, last_used }) => {
                    if binder.ping() {
                        *last_used = Instant::now();
                        let b = binder.clone();
                        drop(g);
                        return job(Some(b));
                    }
                    g.remove(&key);
                }
                Some(Conn::Binding(q)) => {
                    q.push(job);
                    return;
                }
                None => {}
            }
            g.insert(key.clone(), Conn::Binding(vec![job]));
        }
        let weak = self.weak.clone();
        let k2 = key.clone();
        self.hooks.binder.bind(
            user,
            package,
            class,
            SERVICE_ACTION,
            Box::new(move |b| {
                let Some(svc) = weak.upgrade() else { return };
                let queued = {
                    let mut g = svc.conns.lock().unwrap();
                    let q = match g.remove(&k2) {
                        Some(Conn::Binding(q)) => q,
                        _ => Vec::new(),
                    };
                    if let Some(b) = &b {
                        g.insert(k2.clone(), Conn::Bound { binder: b.clone(), last_used: Instant::now() });
                    }
                    q
                };
                match &b {
                    Some(b) => {
                        svc.note(format!("bound {}/{}", k2.1, k2.2));
                        let _ = ServiceProxy(b.clone()).on_connected_state_changed(true);
                    }
                    None => svc.note(format!("bind of {}/{} failed", k2.1, k2.2)),
                }
                for j in queued {
                    j(b.clone());
                }
            }),
        );
    }

    fn contexts_wire(&self, session: i32, contexts: &[FillContextOut], sanitize: bool) -> Vec<(i32, Arc<Structure>, SpIBinder, AutofillId)> {
        contexts.iter().map(|c| (c.request_id, c.structure.clone(), self.channel(session, c.structure.clone(), sanitize), c.focused)).collect()
    }

    fn call_fill(&self, session: i32, request_id: i32, provider: ProviderChoice, user: i32, contexts: Vec<FillContextOut>, client_state: Option<Handle>, flags: i32, inline_max: Option<i32>) {
        let ProviderChoice::Android { package, class } = provider else { return };
        let ctx = self.contexts_wire(session, &contexts, true);
        let cs = client_state.and_then(|h| self.handles.bundle(h));
        let weak = self.weak.clone();
        let cb = FillCallbackStub::new(move |ans| {
            let Some(svc) = weak.upgrade() else { return };
            match ans {
                FillAnswer::Success(None) => svc.with_core(|c, env| c.fill_response(env, session, request_id, None)),
                FillAnswer::Success(Some(mut body)) => {
                    let mut store = svc.handles.for_session(session);
                    match read_fill_response(&mut body, &mut store) {
                        Ok(r) => {
                            svc.note(format!("response for session {session} request {request_id}: {} dataset(s), save={}, auth={}", r.datasets.len(), r.save_info.is_some(), r.authentication.is_some()));
                            svc.with_core(|c, env| c.fill_response(env, session, request_id, Some(r)));
                        }
                        Err(e) => {
                            svc.note(format!("response for session {session} unreadable (status {e}, gave up at {}): dropped", crate::remoteviews::why()));
                            if std::env::var_os("RB_AUTOFILL_DUMP").is_some() {
                                // only for test data: a real response can hold secrets
                                let hex: String = body.data().iter().map(|b| format!("{b:02x}")).collect();
                                eprintln!("rbserver: autofill: DUMP {} bytes {hex}", body.data_size());
                            }
                            svc.with_core(|c, _| c.fill_failure(session, request_id, "unreadable response"));
                        }
                    }
                }
                FillAnswer::Failure(m) => {
                    svc.note(format!("service failed request {request_id}: {m}"));
                    svc.with_core(|c, _| c.fill_failure(session, request_id, &m));
                }
            }
        });
        let weak = self.weak.clone();
        let (pk, cl) = (package.clone(), class.clone());
        self.with_service(
            user,
            &package,
            &class,
            Box::new(move |b| {
                let Some(svc) = weak.upgrade() else { return };
                let Some(b) = b else { return svc.with_core(|c, _| c.fill_failure(session, request_id, "service not bound")) };
                let mut p = Parcel::new();
                let wires: Vec<ContextWire> = ctx.iter().map(|(rid, st, ch, f)| ContextWire { request_id: *rid, structure: st, channel: ch, focused: f }).collect();
                write_fill_request(
                    &mut p,
                    &FillRequestWire { id: request_id, contexts: wires, hints: vec![], client_state: cs, flags, inline_max: inline_max.map(|m| (m, "com.rubisco.keyboard", 0)) },
                );
                svc.note(format!("onFillRequest {pk}/{cl} session {session} request {request_id}"));
                if ServiceProxy(b).on_fill_request(&p, &cb).is_err() {
                    svc.with_core(|c, _| c.fill_failure(session, request_id, "service died"));
                }
            }),
        );
    }

    fn call_save(&self, session: i32, provider: ProviderChoice, user: i32, contexts: Vec<FillContextOut>, client_state: Option<Handle>, dataset_ids: Vec<String>) {
        let ProviderChoice::Android { package, class } = provider else { return };
        // the save request carries the values the user typed: structures go unsanitized
        let ctx = self.contexts_wire(session, &contexts, false);
        let cs = client_state.and_then(|h| self.handles.bundle(h));
        let weak = self.weak.clone();
        let cb = SaveCallbackStub::new({
            let weak = weak.clone();
            move |a| {
                if let Some(s) = weak.upgrade() {
                    s.note(match a {
                        SaveAnswer::Success => "save: service accepted".to_string(),
                        SaveAnswer::Failure(m) => format!("save: service failed: {m}"),
                    });
                }
            }
        });
        self.with_service(
            user,
            &package,
            &class,
            Box::new(move |b| {
                let Some(svc) = weak.upgrade() else { return };
                let Some(b) = b else { return };
                let mut p = Parcel::new();
                let wires: Vec<ContextWire> = ctx.iter().map(|(rid, st, ch, f)| ContextWire { request_id: *rid, structure: st, channel: ch, focused: f }).collect();
                write_save_request(&mut p, &wires, cs.as_ref(), &dataset_ids);
                svc.note(format!("onSaveRequest session {session}"));
                let _ = ServiceProxy(b).on_save_request(&p, &cb);
            }),
        );
    }
}

/// `AssistStructure` as the value of an `Intent` extra: the words of `writeToParcel` then the channel binder.
pub fn structure_parcelable(s: &Structure, channel: &SpIBinder) -> ParcelableValue {
    let mut p = Parcel::new();
    p.write_i32(s.task_id);
    match &s.activity {
        Some((a, b)) => {
            p.write_string16(Some(a));
            p.write_string16(Some(b));
        }
        None => p.write_string16(None),
    }
    p.write_i32(s.is_home as i32);
    ParcelableValue {
        class_name: ASSIST_STRUCTURE_CLASS.into(),
        payload: rbabi_intent::Payload::BytesThenBinder(p.data().to_vec(), Some(rbabi_intent::BinderRef(channel.clone()))),
    }
}

/// What an authentication activity put in `EXTRA_AUTHENTICATION_RESULT`.
pub fn parse_auth_result(pv: &ParcelableValue, store: &mut dyn HandleStore) -> AuthResult {
    let rbabi_intent::Payload::Bytes(bytes) = &pv.payload else { return AuthResult::Nothing };
    let mut p = Parcel::from_bytes(bytes.clone());
    match pv.class_name.as_str() {
        FILL_RESPONSE_CLASS => read_fill_response(&mut p, store).map(AuthResult::Response).unwrap_or(AuthResult::Nothing),
        DATASET_CLASS_NAME => read_dataset(&mut p, store).map(AuthResult::Dataset).unwrap_or(AuthResult::Nothing),
        _ => AuthResult::Nothing,
    }
}
