//! The autofill session state machine (`AutofillManagerService` + `AutofillManagerServiceImpl` + `Session` + `ViewState`).
//!
//! Reference: `services/autofill/java/com/android/server/autofill/{AutofillManagerService, AutofillManagerServiceImpl, Session,
//! ViewState}.java`, `core/java/android/view/autofill/AutofillManager.java` (the client's half of every call).
//! What is deliberately different (the shell draws the UI; the provider may be a Rubisco one): `docs/core/autofill.md` section 9.

use std::collections::HashMap;
use std::sync::Arc;

use crate::classify::{build_query, CredQuery};
use crate::model::*;
use crate::provider::*;

pub type ClientId = u64;
pub type UserId = i32;

pub mod flags {
    /// `AutofillManager.FLAG_ADD_CLIENT_*`.
    pub const ADD_CLIENT_ENABLED: i32 = 1;
    pub const ADD_CLIENT_DEBUG: i32 = 2;
    pub const ADD_CLIENT_VERBOSE: i32 = 4;
    /// `AutofillManager.SET_STATE_FLAG_*`.
    pub const SET_STATE_ENABLED: i32 = 1;
    pub const SET_STATE_RESET_SESSION: i32 = 2;
    pub const SET_STATE_RESET_CLIENT: i32 = 4;
    pub const SET_STATE_DEBUG: i32 = 8;
    pub const SET_STATE_VERBOSE: i32 = 16;
    /// `AutofillManager.ACTION_*`.
    pub const ACTION_START_SESSION: i32 = 1;
    pub const ACTION_VIEW_ENTERED: i32 = 2;
    pub const ACTION_VIEW_EXITED: i32 = 3;
    pub const ACTION_VALUE_CHANGED: i32 = 4;
    pub const ACTION_RESPONSE_EXPIRED: i32 = 5;
    /// `AutofillManager.STATE_*` (what `setSessionFinished` / `notifyNoFillUi` carry).
    pub const STATE_UNKNOWN: i32 = 0;
    pub const STATE_ACTIVE: i32 = 1;
    pub const STATE_FINISHED: i32 = 2;
    pub const STATE_SHOWING_SAVE_UI: i32 = 3;
    pub const STATE_DISABLED_BY_SERVICE: i32 = 4;
    pub const STATE_UNKNOWN_FAILED: i32 = 6;
    /// `FillRequest.FLAG_*`.
    pub const FILL_MANUAL_REQUEST: i32 = 1;
    pub const FILL_COMPATIBILITY_MODE: i32 = 2;
    pub const FILL_PASSWORD_INPUT_TYPE: i32 = 4;
    pub const FILL_VIEW_NOT_FOCUSED: i32 = 0x10;
    pub const FILL_IME_SHOWING: i32 = 0x80;
    /// `AutofillManager.COMMIT_REASON_*`.
    pub const COMMIT_ACTIVITY_FINISHED: i32 = 1;
    pub const COMMIT_VIEW_COMMITTED: i32 = 2;
    pub const COMMIT_VIEW_CLICKED: i32 = 3;
    pub const COMMIT_VIEW_CHANGED: i32 = 4;
    pub const COMMIT_SESSION_DESTROYED: i32 = 5;
}
use flags::*;

/// Who answers fill requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderChoice {
    /// An installed app declaring `android.service.autofill.AutofillService` (`Settings.Secure.AUTOFILL_SERVICE`).
    Android { package: String, class: String },
    /// The Rubisco providers (Secret Service, registered `com.rubisco.Autofill` providers...).
    Rubisco,
}

impl ProviderChoice {
    /// Parses `Settings.Secure.AUTOFILL_SERVICE` (`pkg/cls`, `pkg/.Cls`, or [`RUBISCO_SERVICE`]).
    pub fn parse(s: &str) -> Option<ProviderChoice> {
        let s = s.trim();
        if s.is_empty() || s == "null" {
            return None;
        }
        if s == RUBISCO_SERVICE {
            return Some(ProviderChoice::Rubisco);
        }
        let (p, c) = s.split_once('/')?;
        let class = if let Some(rest) = c.strip_prefix('.') { format!("{p}.{rest}") } else { c.to_string() };
        (!p.is_empty() && !class.is_empty()).then(|| ProviderChoice::Android { package: p.to_string(), class })
    }
    pub fn flatten(&self) -> String {
        match self {
            ProviderChoice::Android { package, class } => format!("{package}/{class}"),
            ProviderChoice::Rubisco => RUBISCO_SERVICE.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub debug: bool,
    pub verbose: bool,
    /// `AutofillManager.DEFAULT_MAX_PARTITIONS_SIZE`.
    pub max_partitions: usize,
    /// How long a request may take (structure + service) before the session gives up on it (`Helper`'s remote fill timeout, 5 s).
    pub request_timeout_ms: u64,
    /// A session that nobody touched for this long is dropped (`pruneAbandonedSessionsLocked`).
    pub abandoned_session_ms: u64,
    /// Ask the keyboard for inline suggestions (`FillRequest.getInlineSuggestionsRequest`).
    pub inline_suggestions: bool,
    pub max_inline_suggestions: i32,
    pub max_sessions: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            debug: false,
            verbose: false,
            max_partitions: 10,
            request_timeout_ms: 5000,
            abandoned_session_ms: 5 * 60_000,
            inline_suggestions: true,
            max_inline_suggestions: 5,
            max_sessions: 64,
        }
    }
}

/// Read-only questions (the few places where Android calls into another service and uses the answer at once).
pub trait AutofillEnv {
    fn now_ms(&self) -> u64;
    /// `AutofillManagerService.enforceValidCallingPackage` (`PackageManagerInternal.getPackageUid(pkg) == uid`).
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool;
}

/// `AutofillManagerService.startSession`'s arguments (the binder objects are the adapter's: [`Handle`]s).
#[derive(Clone, Debug)]
pub struct StartArgs {
    pub client: ClientId,
    pub activity_token: Handle,
    pub app_callback: Option<Handle>,
    pub id: AutofillId,
    pub bounds: Rect,
    pub value: Option<Value>,
    pub user: UserId,
    pub uid: i32,
    pub has_callback: bool,
    pub flags: i32,
    pub component: Option<(String, String)>,
    pub compat_mode: bool,
}

/// One row of what the user is offered.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub sublabel: Option<String>,
    pub kind: SuggestionKind,
    pub icon: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKind {
    /// A dataset (or Rubisco credential) the user can pick to fill.
    Fill,
    /// The service wants the user to authenticate first (`FillResponse.setAuthentication` / `Dataset.setAuthentication`).
    Unlock,
}

/// What the shell shows (the keyboard's suggestion strip, or a dialog when there is no keyboard).
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestionSet {
    pub session: i32,
    pub set_id: u64,
    pub package: String,
    pub component: String,
    pub field: AutofillId,
    pub provider_label: String,
    pub items: Vec<Suggestion>,
}

/// What the user is asked before a credential is saved.
#[derive(Clone, Debug, PartialEq)]
pub struct SavePrompt {
    pub session: i32,
    pub package: String,
    pub provider_label: String,
    pub save_type: i32,
    pub description: Option<String>,
    /// `(kind, masked or plain preview)`: never the secret itself.
    pub fields: Vec<(FieldKind, String)>,
}

/// The fill request as the service gets it.
#[derive(Clone, Debug)]
pub struct FillContextOut {
    pub request_id: i32,
    pub structure: Arc<Structure>,
    pub focused: AutofillId,
}

#[derive(Clone, Debug)]
pub enum Effect {
    /// `IAutoFillManagerClient.setState(flags)` (`SET_STATE_FLAG_*`).
    ClientSetState { client: ClientId, flags: i32 },
    /// `IAutoFillManagerClient.autofill(sessionId, ids, values, hideHighlight)`. The values are secrets: take them out of the effect.
    ClientAutofill { client: ClientId, session: i32, ids: Vec<AutofillId>, values: Vec<Value>, hide_highlight: bool },
    /// `IAutoFillManagerClient.authenticate(sessionId, authenticationId, intentSender, fillInIntent, authenticateInline)`.
    ClientAuthenticate { client: ClientId, session: i32, auth_id: i32, sender: Handle, request_id: i32, client_state: Option<Handle>, structure: Arc<Structure>, inline: bool },
    /// `IAutoFillManagerClient.setTrackedViews`.
    ClientSetTrackedViews { client: ClientId, session: i32, savable: Option<Vec<AutofillId>>, save_on_all_invisible: bool, save_on_finish: bool, fillable: Option<Vec<AutofillId>>, trigger: Option<AutofillId> },
    /// `IAutoFillManagerClient.notifyNoFillUi(sessionId, id, sessionFinishedState)`.
    ClientNotifyNoFillUi { client: ClientId, session: i32, id: AutofillId, finished_state: i32 },
    /// `IAutoFillManagerClient.setSessionFinished(newState, autofillableIds)`.
    ClientSetSessionFinished { client: ClientId, state: i32, ids: Vec<AutofillId> },
    /// `IAutoFillManagerClient.notifyDisableAutofill(duration, component)`.
    ClientDisableAutofill { client: ClientId, duration_ms: i64, component: Option<(String, String)> },
    /// `IAutoFillManagerClient.requestHideFillUi`.
    ClientHideFillUi { client: ClientId, session: i32, id: AutofillId },
    /// `IAutoFillManagerClient.setSaveUiState(sessionId, shown)`.
    ClientSaveUiState { client: ClientId, session: i32, shown: bool },
    /// `ActivityTaskManagerInternal.requestAutofillData(receiver, extras, activityToken, flags)`: the answer is `structure_ready`.
    RequestStructure { session: i32, request_id: i32, activity_token: Handle, flags: i32 },
    /// `IAutoFillService.onFillRequest`.
    CallFill { session: i32, request_id: i32, provider: ProviderChoice, user: UserId, contexts: Vec<FillContextOut>, client_state: Option<Handle>, flags: i32, inline_max: Option<i32> },
    /// `IAutoFillService.onSaveRequest`.
    CallSave { session: i32, provider: ProviderChoice, user: UserId, contexts: Vec<FillContextOut>, client_state: Option<Handle>, dataset_ids: Vec<String> },
    /// `IAutoFillService.onSessionDestroyed` (no history is kept).
    CallSessionDestroyed { provider: ProviderChoice, user: UserId },
    /// Ask the Rubisco providers (answer: `rubisco_candidates`).
    RubiscoQuery { session: i32, request_id: i32, query: CredQuery },
    /// `Fill(handle)` on the Rubisco provider (answer: `rubisco_secrets`).
    RubiscoFill { session: i32, request_id: i32, dataset: usize, provider: String, handle: String },
    /// `Save(candidate)` on the Rubisco providers: the credential is read from the session's views by the adapter-less core.
    RubiscoSave { session: i32, candidate: SaveCandidate },
    /// Show / refresh suggestions.
    ShowSuggestions(SuggestionSet),
    HideSuggestions { session: i32, set_id: u64 },
    /// `Session.showSaveLocked`: ask before saving.
    PromptSave(SavePrompt),
    /// The adapter may drop everything it keeps for this session (handles, structure channels).
    SessionDestroyed { session: i32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewStateKind {
    Initial,
    Fillable,
    Filled,
    Autofilled,
    AutofillFailed,
    Changed,
}

#[derive(Clone, Debug)]
struct ViewState {
    id: AutofillId,
    state: ViewStateKind,
    initial: Option<Value>,
    current: Option<Value>,
    autofilled: Option<Value>,
    bounds: Rect,
}

#[derive(Clone, Debug, PartialEq)]
enum ItemRef {
    Dataset { request: i32, index: usize },
    Unlock { request: i32 },
}

#[derive(Clone, Debug)]
struct Shown {
    set_id: u64,
    items: Vec<ItemRef>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Structure,
    Provider,
}

#[derive(Clone, Debug)]
struct Pending {
    request_id: i32,
    view: AutofillId,
    flags: i32,
    started: u64,
    stage: Stage,
}

#[derive(Clone, Debug)]
struct SavePending {
    #[allow(dead_code)]
    started: u64,
}

struct Session {
    id: i32,
    client: ClientId,
    user: UserId,
    uid: i32,
    package: String,
    component: Option<(String, String)>,
    activity_token: Handle,
    has_callback: bool,
    compat: bool,
    provider: ProviderChoice,
    views: HashMap<IdKey, ViewState>,
    focus: Option<AutofillId>,
    contexts: Vec<FillContextOut>,
    responses: Vec<Response>,
    pending: Vec<Pending>,
    next_request: i32,
    partitions: usize,
    client_state: Option<Handle>,
    selected_datasets: Vec<String>,
    shown: Option<Shown>,
    last_query: Option<CredQuery>,
    save: Option<SavePending>,
    pending_auth: bool,
    touched: u64,
}

struct Client {
    user: UserId,
    uid: i32,
    package: Option<String>,
}

/// The core. One per user in principle; Rubisco has one user, the `user` fields are kept for the wire.
pub struct AutofillCore {
    cfg: Config,
    clients: HashMap<ClientId, Client>,
    sessions: HashMap<i32, Session>,
    provider: HashMap<UserId, ProviderChoice>,
    effects: Vec<Effect>,
    rng: u64,
    next_set: u64,
}

impl AutofillCore {
    pub fn new(cfg: Config) -> AutofillCore {
        AutofillCore { cfg, clients: HashMap::new(), sessions: HashMap::new(), provider: HashMap::new(), effects: Vec::new(), rng: 0x9E37_79B9_7F4A_7C15, next_set: 1 }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
    fn push(&mut self, e: Effect) {
        self.effects.push(e);
    }

    // ------------------------------------------------------------------------------------------------------
    // service selection
    // ------------------------------------------------------------------------------------------------------

    /// The provider of `user` (`getServiceComponentName`): `None` = autofill is off for the user.
    pub fn provider(&self, user: UserId) -> Option<&ProviderChoice> {
        self.provider.get(&user)
    }

    /// `Settings.Secure.AUTOFILL_SERVICE` changed (`AutofillManagerService.onSettingsChanged` -> `updateCachedServiceLocked`):
    /// every session of the user ends and every client learns the new enabled state.
    pub fn set_provider(&mut self, user: UserId, choice: Option<ProviderChoice>) {
        if self.provider.get(&user) == choice.as_ref() {
            return;
        }
        match &choice {
            Some(c) => {
                self.provider.insert(user, c.clone());
            }
            None => {
                self.provider.remove(&user);
            }
        }
        let ids: Vec<i32> = self.sessions.values().filter(|s| s.user == user).map(|s| s.id).collect();
        for id in ids {
            self.destroy(id);
        }
        let state = self.client_flags(user) | SET_STATE_RESET_SESSION | SET_STATE_RESET_CLIENT;
        let clients: Vec<ClientId> = self.clients.iter().filter(|(_, c)| c.user == user).map(|(k, _)| *k).collect();
        for c in clients {
            self.push(Effect::ClientSetState { client: c, flags: state });
        }
    }

    fn client_flags(&self, user: UserId) -> i32 {
        let mut f = 0;
        if self.provider.contains_key(&user) {
            f |= SET_STATE_ENABLED;
        }
        if self.cfg.debug {
            f |= SET_STATE_DEBUG;
        }
        if self.cfg.verbose {
            f |= SET_STATE_VERBOSE;
        }
        f
    }

    // ------------------------------------------------------------------------------------------------------
    // clients
    // ------------------------------------------------------------------------------------------------------

    /// `addClient`: the flags the client's `IResultReceiver` is sent (`FLAG_ADD_CLIENT_*`).
    pub fn add_client(&mut self, client: ClientId, component: Option<(String, String)>, user: UserId, uid: i32) -> i32 {
        self.clients.insert(client, Client { user, uid, package: component.map(|c| c.0) });
        let mut f = 0;
        if self.provider.contains_key(&user) {
            f |= ADD_CLIENT_ENABLED;
        }
        if self.cfg.debug {
            f |= ADD_CLIENT_DEBUG;
        }
        if self.cfg.verbose {
            f |= ADD_CLIENT_VERBOSE;
        }
        f
    }

    /// `removeClient` or the client's death: its sessions end.
    pub fn remove_client(&mut self, client: ClientId) {
        self.clients.remove(&client);
        let ids: Vec<i32> = self.sessions.values().filter(|s| s.client == client).map(|s| s.id).collect();
        for id in ids {
            self.destroy(id);
        }
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
    pub fn has_session(&self, id: i32) -> bool {
        self.sessions.contains_key(&id)
    }
    pub fn session_uid(&self, session: i32) -> Option<i32> {
        self.sessions.get(&session).map(|s| s.uid)
    }
    pub fn client_of(&self, session: i32) -> Option<ClientId> {
        self.sessions.get(&session).map(|s| s.client)
    }
    pub fn sessions_of_client(&self, client: ClientId) -> Vec<i32> {
        let mut v: Vec<i32> = self.sessions.values().filter(|s| s.client == client).map(|s| s.id).collect();
        v.sort();
        v
    }

    // ------------------------------------------------------------------------------------------------------
    // sessions
    // ------------------------------------------------------------------------------------------------------

    fn new_session_id(&mut self) -> i32 {
        loop {
            // xorshift64*
            let mut x = self.rng;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.rng = x;
            let v = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as i32 & 0x3fff_ffff;
            if v != 0 && v != NO_SESSION && !self.sessions.contains_key(&v) {
                return v;
            }
        }
    }

    /// `startSession`: the session id, or `NO_SESSION` when the user has no provider, the caller lies about its package, or there
    /// are too many sessions (`AutofillManagerServiceImpl.startSessionLocked`).
    pub fn start_session(&mut self, env: &dyn AutofillEnv, a: StartArgs) -> i32 {
        let now = env.now_ms();
        let Some(provider) = self.provider.get(&a.user).cloned() else { return NO_SESSION };
        let Some((package, class)) = a.component.clone() else { return NO_SESSION };
        if !env.package_belongs_to_uid(&package, a.uid) {
            return NO_SESSION;
        }
        self.prune_abandoned(now);
        if self.sessions.len() >= self.cfg.max_sessions {
            return NO_SESSION;
        }
        // a client has one active session at a time: a new one ends the previous (`AutofillManagerServiceImpl.destroyAllSessions` of a task is not
        // needed, the client resets its own state in `startSessionLocked`)
        let stale: Vec<i32> = self.sessions.values().filter(|s| s.client == a.client && s.save.is_none()).map(|s| s.id).collect();
        for id in stale {
            self.destroy(id);
        }
        let id = self.new_session_id();
        let s = Session {
            id,
            client: a.client,
            user: a.user,
            uid: a.uid,
            package: package.clone(),
            component: Some((package, class)),
            activity_token: a.activity_token,
            has_callback: a.has_callback,
            compat: a.compat_mode,
            provider,
            views: HashMap::new(),
            focus: None,
            contexts: Vec::new(),
            responses: Vec::new(),
            pending: Vec::new(),
            next_request: 1,
            partitions: 0,
            client_state: None,
            selected_datasets: Vec::new(),
            shown: None,
            last_query: None,
            save: None,
            pending_auth: false,
            touched: now,
        };
        self.sessions.insert(id, s);
        self.update_session_inner(env, id, a.id, a.bounds, a.value, ACTION_START_SESSION, a.flags);
        id
    }

    fn prune_abandoned(&mut self, now: u64) {
        let limit = self.cfg.abandoned_session_ms;
        let old: Vec<i32> = self.sessions.values().filter(|s| now.saturating_sub(s.touched) > limit).map(|s| s.id).collect();
        for id in old {
            self.destroy(id);
        }
    }

    /// `updateSession`.
    pub fn update_session(&mut self, env: &dyn AutofillEnv, session: i32, id: AutofillId, bounds: Rect, value: Option<Value>, action: i32, flags: i32, uid: i32) {
        match self.sessions.get(&session) {
            Some(s) if s.uid == uid || uid < 0 => {}
            _ => return,
        }
        self.update_session_inner(env, session, id, bounds, value, action, flags);
    }

    fn update_session_inner(&mut self, env: &dyn AutofillEnv, sid: i32, id: AutofillId, bounds: Rect, value: Option<Value>, action: i32, flags: i32) {
        let now = env.now_ms();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.touched = now;
        if s.save.is_some() {
            return; // the user is deciding about saving: the client has already moved on
        }
        let key = id.key();
        let is_new = !s.views.contains_key(&key);
        let vs = s.views.entry(key).or_insert_with(|| ViewState { id, state: ViewStateKind::Initial, initial: value.clone(), current: None, autofilled: None, bounds });
        vs.bounds = bounds;
        match action {
            ACTION_START_SESSION | ACTION_VIEW_ENTERED => {
                if action == ACTION_VIEW_ENTERED {
                    if let Some(v) = value.clone() {
                        if vs.current.is_none() {
                            vs.initial = Some(v);
                        }
                    }
                }
                if let Some(v) = value {
                    vs.current = Some(v);
                }
                s.focus = Some(id);
                // does a response we already have cover the view?
                let covered = s.responses.iter().any(|r| response_covers(r, &id));
                let ignored = s.responses.iter().any(|r| r.ignored_ids.iter().any(|i| i.key() == key));
                let in_flight = s.pending.iter().any(|p| p.view.key() == key);
                let manual = flags & FILL_MANUAL_REQUEST != 0;
                let first = s.responses.is_empty() && s.pending.is_empty();
                let has_room = s.partitions < self.cfg.max_partitions;
                if covered && !manual {
                    self.refresh_ui(sid);
                } else if (first || ((is_new || manual) && !ignored && !in_flight)) && has_room {
                    let mut f = flags;
                    if let Some(s) = self.sessions.get(&sid) {
                        if s.compat {
                            f |= FILL_COMPATIBILITY_MODE;
                        }
                    }
                    self.request_fill(sid, id, f, now);
                } else {
                    self.hide_ui(sid);
                }
            }
            ACTION_VIEW_EXITED => {
                if s.focus.map(|f| f.key()) == Some(key) {
                    s.focus = None;
                    self.hide_ui(sid);
                }
            }
            ACTION_VALUE_CHANGED => {
                let changed = vs.current != value;
                if let Some(v) = value {
                    if vs.state == ViewStateKind::Autofilled && vs.autofilled.as_ref() != Some(&v) {
                        vs.state = ViewStateKind::Changed;
                    }
                    vs.current = Some(v);
                } else {
                    vs.current = None;
                }
                if changed && s.focus.map(|f| f.key()) == Some(key) {
                    self.refresh_ui(sid);
                }
            }
            _ => {}
        }
    }

    fn request_fill(&mut self, sid: i32, view: AutofillId, flags: i32, now: u64) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let request_id = s.next_request;
        s.next_request += 1;
        s.partitions += 1;
        s.pending.push(Pending { request_id, view, flags, started: now, stage: Stage::Structure });
        let token = s.activity_token;
        self.push(Effect::RequestStructure { session: sid, request_id, activity_token: token, flags });
    }

    /// The assist structure of request `request_id` arrived (`None`: the app did not answer).
    pub fn structure_ready(&mut self, env: &dyn AutofillEnv, sid: i32, request_id: i32, structure: Option<Arc<Structure>>) {
        let now = env.now_ms();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(p) = s.pending.iter_mut().find(|p| p.request_id == request_id) else { return };
        let Some(structure) = structure else {
            return self.fill_failure(sid, request_id, "no assist structure");
        };
        p.stage = Stage::Provider;
        p.started = now;
        let (view, rflags) = (p.view, p.flags);
        let focused = s.focus.unwrap_or(view);
        s.contexts.push(FillContextOut { request_id, structure: structure.clone(), focused: view });
        // the current values of the views the client reported take the place of what the app put in the structure
        let _ = focused;
        match s.provider.clone() {
            ProviderChoice::Android { .. } => {
                let provider = s.provider.clone();
                let user = s.user;
                let contexts = s.contexts.clone();
                let client_state = s.client_state;
                let inline = (self.cfg.inline_suggestions).then_some(self.cfg.max_inline_suggestions);
                self.push(Effect::CallFill { session: sid, request_id, provider, user, contexts, client_state, flags: rflags, inline_max: inline });
            }
            ProviderChoice::Rubisco => {
                let q = build_query(&s.package, &structure, Some(view));
                if !q.is_credential_form() {
                    s.last_query = Some(q);
                    return self.fill_response(env, sid, request_id, None);
                }
                s.last_query = Some(q.clone());
                self.push(Effect::RubiscoQuery { session: sid, request_id, query: q });
            }
        }
    }

    /// The provider answered with candidates (the Rubisco path): they become one dataset each, plus a `SaveInfo` so the
    /// credential the user types can be kept.
    pub fn rubisco_candidates(&mut self, env: &dyn AutofillEnv, sid: i32, request_id: i32, candidates: Vec<Candidate>) {
        let Some(s) = self.sessions.get(&sid) else { return };
        let Some(q) = s.last_query.clone() else { return };
        let mut r = Response { request_id, ..Default::default() };
        for c in candidates {
            let mut fields = Vec::new();
            for f in &q.fields {
                let relevant = match f.kind {
                    FieldKind::Username | FieldKind::Email => c.username.is_some(),
                    FieldKind::Password | FieldKind::NewPassword => c.has_password,
                    FieldKind::Otp => c.has_otp,
                    FieldKind::Other => false,
                };
                if relevant {
                    fields.push(DatasetField { id: f.id, value: None, label: None, kind: Some(f.kind) });
                }
            }
            if fields.is_empty() {
                continue;
            }
            r.datasets.push(Dataset {
                id: Some(format!("{}:{}", c.provider, c.handle)),
                fields,
                label: Some(c.label.clone()),
                sub_label: c.username.clone().or(c.origin.clone()),
                authentication: None,
                deferred: Some(Deferred { provider: c.provider, handle: c.handle }),
            });
        }
        let pw = q.field_ids(FieldKind::is_password);
        if !pw.is_empty() {
            let user_ids = q.field_ids(FieldKind::is_username);
            r.save_info = Some(SaveInfo {
                save_type: if user_ids.is_empty() { save_type::PASSWORD } else { save_type::PASSWORD | save_type::USERNAME },
                required_ids: pw,
                optional_ids: user_ids,
                ..Default::default()
            });
        }
        self.fill_response(env, sid, request_id, Some(r));
    }

    /// `FillCallback.onSuccess(response)` / `onSuccess(null)`.
    pub fn fill_response(&mut self, env: &dyn AutofillEnv, sid: i32, request_id: i32, response: Option<Response>) {
        let now = env.now_ms();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.touched = now;
        let Some(pi) = s.pending.iter().position(|p| p.request_id == request_id) else { return };
        let pending = s.pending.remove(pi);
        let client = s.client;
        let component = s.component.clone();
        match response {
            Some(mut r) if !r.is_empty() => {
                r.request_id = request_id;
                if r.disable_duration_ms > 0 {
                    // `FillResponse.disableAutofill`: the client stops asking for that long; the session ends
                    let d = r.disable_duration_ms;
                    self.push(Effect::ClientDisableAutofill { client, duration_ms: d, component });
                    self.push(Effect::ClientSetSessionFinished { client, state: STATE_DISABLED_BY_SERVICE, ids: vec![] });
                    return self.destroy(sid);
                }
                if let Some(cs) = r.client_state {
                    s.client_state = Some(cs);
                }
                s.responses.push(r);
                self.update_tracked_ids(sid);
                self.refresh_ui(sid);
            }
            _ => {
                // `processNullResponseLocked`: the view is not autofillable: tell the client, and finish when nothing else is going on
                let id = pending.view;
                self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id, finished_state: 0 });
                let s = self.sessions.get(&sid).unwrap();
                if s.responses.is_empty() && s.pending.is_empty() {
                    self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id, finished_state: STATE_FINISHED });
                    self.destroy(sid);
                } else {
                    self.hide_ui(sid);
                }
            }
        }
    }

    /// `FillCallback.onFailure` / a request that timed out or lost its structure.
    pub fn fill_failure(&mut self, sid: i32, request_id: i32, _message: &str) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(pi) = s.pending.iter().position(|p| p.request_id == request_id) else { return };
        let p = s.pending.remove(pi);
        let client = s.client;
        let empty = s.responses.is_empty() && s.pending.is_empty();
        self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id: p.view, finished_state: if empty { STATE_UNKNOWN_FAILED } else { 0 } });
        if empty {
            self.push(Effect::ClientSetSessionFinished { client, state: STATE_UNKNOWN_FAILED, ids: vec![] });
            self.destroy(sid);
        }
    }

    /// Fails requests that waited too long. Call about once a second while `has_pending()`.
    pub fn tick(&mut self, env: &dyn AutofillEnv) {
        let now = env.now_ms();
        let limit = self.cfg.request_timeout_ms;
        let mut late = Vec::new();
        for s in self.sessions.values() {
            for p in &s.pending {
                if now.saturating_sub(p.started) > limit {
                    late.push((s.id, p.request_id));
                }
            }
        }
        for (sid, rid) in late {
            self.fill_failure(sid, rid, "timeout");
        }
        self.prune_abandoned(now);
    }

    pub fn has_pending(&self) -> bool {
        self.sessions.values().any(|s| !s.pending.is_empty())
    }

    // ------------------------------------------------------------------------------------------------------
    // tracked views
    // ------------------------------------------------------------------------------------------------------

    /// `Session.updateTrackedIdsLocked`.
    fn update_tracked_ids(&mut self, sid: i32) {
        let Some(s) = self.sessions.get(&sid) else { return };
        let mut savable: Vec<AutofillId> = Vec::new();
        let mut fillable: Vec<AutofillId> = Vec::new();
        let mut trigger = None;
        let (mut on_invisible, mut on_finish) = (false, true);
        for r in &s.responses {
            if let Some(si) = &r.save_info {
                for i in si.required_ids.iter().chain(&si.optional_ids) {
                    if !savable.iter().any(|x| x.key() == i.key()) {
                        savable.push(*i);
                    }
                }
                on_invisible |= si.flags & save_flags::SAVE_ON_ALL_VIEWS_INVISIBLE != 0;
                on_finish &= si.flags & save_flags::DONT_SAVE_ON_FINISH == 0;
                trigger = trigger.or(si.trigger_id);
            }
            for d in &r.datasets {
                for f in &d.fields {
                    if !fillable.iter().any(|x| x.key() == f.id.key()) {
                        fillable.push(f.id);
                    }
                }
            }
            if let Some(a) = &r.authentication {
                for i in &a.ids {
                    if !fillable.iter().any(|x| x.key() == i.key()) {
                        fillable.push(*i);
                    }
                }
            }
        }
        let client = s.client;
        self.push(Effect::ClientSetTrackedViews {
            client,
            session: sid,
            savable: (!savable.is_empty()).then_some(savable),
            save_on_all_invisible: on_invisible,
            save_on_finish: on_finish,
            fillable: (!fillable.is_empty()).then_some(fillable),
            trigger,
        });
    }

    // ------------------------------------------------------------------------------------------------------
    // the user interface
    // ------------------------------------------------------------------------------------------------------

    fn provider_label(s: &Session) -> String {
        match &s.provider {
            ProviderChoice::Android { package, .. } => package.clone(),
            ProviderChoice::Rubisco => "rubisco".into(),
        }
    }

    /// The suggestions for the focused field (`Session.maybeStartFillResponseUiLocked` + `FillUi` filtering).
    fn build_items(s: &Session) -> Option<(AutofillId, Vec<Suggestion>, Vec<ItemRef>)> {
        let focus = s.focus?;
        let typed = s.views.get(&focus.key()).and_then(|v| v.current.as_ref()).and_then(|v| v.as_text()).map(|t| t.to_lowercase()).filter(|t| !t.is_empty());
        let mut items = Vec::new();
        let mut refs = Vec::new();
        for r in &s.responses {
            if let Some(a) = &r.authentication {
                if a.ids.iter().any(|i| i.key() == focus.key()) {
                    items.push(Suggestion { label: a.label.clone().unwrap_or_else(|| "Unlock".into()), sublabel: None, kind: SuggestionKind::Unlock, icon: None });
                    refs.push(ItemRef::Unlock { request: r.request_id });
                    continue;
                }
            }
            for (i, d) in r.datasets.iter().enumerate() {
                let Some(f) = d.field(&focus) else { continue };
                // `DatasetFieldFilter`: with typed text only the datasets whose value starts with it stay (a value we do not know yet stays)
                if let (Some(t), Some(Value::Text(v))) = (&typed, &f.value) {
                    if !v.expose().to_lowercase().starts_with(t.as_str()) {
                        continue;
                    }
                }
                let label = d.display_label(Some(&focus)).map(str::to_string).or_else(|| f.value.as_ref().and(None)).unwrap_or_else(|| d.id.clone().unwrap_or_else(|| "Autofill".into()));
                items.push(Suggestion {
                    label,
                    sublabel: d.sub_label.clone(),
                    kind: if d.authentication.is_some() { SuggestionKind::Unlock } else { SuggestionKind::Fill },
                    icon: None,
                });
                refs.push(ItemRef::Dataset { request: r.request_id, index: i });
            }
        }
        Some((focus, items, refs))
    }

    fn refresh_ui(&mut self, sid: i32) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if s.pending_auth || s.save.is_some() {
            return;
        }
        let built = Self::build_items(s);
        let old = s.shown.take();
        let (package, component, label, client) = (s.package.clone(), s.component.as_ref().map(|c| format!("{}/{}", c.0, c.1)).unwrap_or_default(), Self::provider_label(s), s.client);
        match built {
            Some((focus, items, refs)) if !items.is_empty() => {
                let set_id = self.next_set;
                self.next_set += 1;
                if let Some(o) = old {
                    self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
                }
                if let Some(s) = self.sessions.get_mut(&sid) {
                    s.shown = Some(Shown { set_id, items: refs });
                }
                self.push(Effect::ShowSuggestions(SuggestionSet { session: sid, set_id, package, component, field: focus, provider_label: label, items }));
            }
            Some((focus, _, _)) => {
                if let Some(o) = old {
                    self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
                    self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id: focus, finished_state: 0 });
                }
            }
            None => {
                if let Some(o) = old {
                    self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
                }
            }
        }
    }

    fn hide_ui(&mut self, sid: i32) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if let Some(o) = s.shown.take() {
            self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
        }
    }

    /// The user picked row `index` of set `set_id` in the keyboard strip or the dialog.
    pub fn suggestion_chosen(&mut self, env: &dyn AutofillEnv, sid: i32, set_id: u64, index: usize) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(shown) = &s.shown else { return };
        if shown.set_id != set_id {
            return; // a stale set
        }
        let Some(item) = shown.items.get(index).cloned() else { return };
        s.shown = None;
        s.touched = env.now_ms();
        self.push(Effect::HideSuggestions { session: sid, set_id });
        match item {
            ItemRef::Unlock { request } => {
                // a dataset with an authentication is an `Unlock` row too: tell them apart by the response
                let s = self.sessions.get(&sid).unwrap();
                let r = s.responses.iter().find(|r| r.request_id == request);
                let focus = s.focus;
                if let (Some(r), Some(f)) = (r, focus) {
                    if r.authentication.as_ref().is_some_and(|a| a.ids.iter().any(|i| i.key() == f.key())) {
                        let auth = r.authentication.clone().unwrap();
                        return self.start_authentication(sid, make_authentication_id(request, AUTH_DATASET_UNDEFINED), auth.sender, request);
                    }
                }
            }
            ItemRef::Dataset { request, index } => {
                let s = self.sessions.get(&sid).unwrap();
                let Some(r) = s.responses.iter().find(|r| r.request_id == request) else { return };
                let Some(d) = r.datasets.get(index).cloned() else { return };
                if let Some(auth) = d.authentication {
                    return self.start_authentication(sid, make_authentication_id(request, index as i32), auth, request);
                }
                if let Some(df) = &d.deferred {
                    let (provider, handle) = (df.provider.clone(), df.handle.clone());
                    return self.push(Effect::RubiscoFill { session: sid, request_id: request, dataset: index, provider, handle });
                }
                self.autofill_dataset(sid, request, &d);
            }
        }
    }

    /// The user closed the suggestions without choosing.
    pub fn suggestions_dismissed(&mut self, sid: i32, set_id: u64) {
        if let Some(s) = self.sessions.get_mut(&sid) {
            if s.shown.as_ref().is_some_and(|x| x.set_id == set_id) {
                s.shown = None;
            }
        }
    }

    fn start_authentication(&mut self, sid: i32, auth_id: i32, sender: Handle, request_id: i32) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.pending_auth = true;
        let (client, cs) = (s.client, s.client_state);
        let structure = s.contexts.iter().rev().find(|c| c.request_id == request_id).or(s.contexts.last()).map(|c| c.structure.clone()).unwrap_or_default();
        self.push(Effect::ClientAuthenticate { client, session: sid, auth_id, sender, request_id, client_state: cs, structure, inline: false });
    }

    /// `setAuthenticationResult`: what the authentication activity returned.
    pub fn authentication_result(&mut self, env: &dyn AutofillEnv, sid: i32, auth_id: i32, result: AuthResult, new_client_state: Option<Handle>) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.touched = env.now_ms();
        s.pending_auth = false;
        let request = request_of_authentication_id(auth_id);
        let didx = dataset_of_authentication_id(auth_id);
        let Some(ri) = s.responses.iter().position(|r| r.request_id == request) else {
            return self.destroy(sid); // `authenticatedResponse == null`: removeFromService
        };
        if let Some(cs) = new_client_state {
            s.client_state = Some(cs);
        }
        match result {
            AuthResult::Response(mut r) if didx == AUTH_DATASET_UNDEFINED => {
                r.request_id = request;
                if let Some(cs) = r.client_state {
                    s.client_state = Some(cs);
                }
                s.responses[ri] = r;
                self.update_tracked_ids(sid);
                self.refresh_ui(sid);
            }
            AuthResult::Dataset(d) if didx != AUTH_DATASET_UNDEFINED => {
                if (didx as usize) < s.responses[ri].datasets.len() {
                    let ephemeral = false;
                    if !ephemeral {
                        s.responses[ri].datasets[didx as usize] = d.clone();
                    }
                    self.autofill_dataset(sid, request, &d);
                } else {
                    self.destroy(sid);
                }
            }
            _ => {
                // `processNullResponseLocked`: nothing usable came back
                let s = self.sessions.get_mut(&sid).unwrap();
                let (client, focus) = (s.client, s.focus);
                if let Some(f) = focus {
                    self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id: f, finished_state: 0 });
                }
            }
        }
    }

    /// `Session.autoFillApp(dataset)`.
    fn autofill_dataset(&mut self, sid: i32, _request: i32, d: &Dataset) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let mut ids = Vec::new();
        let mut values = Vec::new();
        for f in &d.fields {
            if let Some(v) = &f.value {
                ids.push(f.id);
                values.push(v.clone());
                let vs = s.views.entry(f.id.key()).or_insert_with(|| ViewState { id: f.id, state: ViewStateKind::Initial, initial: None, current: None, autofilled: None, bounds: Rect::default() });
                vs.state = ViewStateKind::Autofilled;
                vs.autofilled = Some(v.clone());
                vs.current = Some(v.clone());
            }
        }
        if let Some(id) = &d.id {
            s.selected_datasets.push(id.clone());
        }
        let client = s.client;
        if let Some(o) = s.shown.take() {
            self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
        }
        if !ids.is_empty() {
            let hide = ids.len() == 1;
            self.push(Effect::ClientAutofill { client, session: sid, ids, values, hide_highlight: hide });
        }
    }

    /// The Rubisco provider returned the secrets of the chosen dataset (or failed / was cancelled).
    pub fn rubisco_secrets(&mut self, sid: i32, request_id: i32, dataset: usize, result: Result<Secrets, ProviderError>) {
        let Some(s) = self.sessions.get(&sid) else { return };
        let Some(r) = s.responses.iter().find(|r| r.request_id == request_id) else { return };
        let Some(d) = r.datasets.get(dataset).cloned() else { return };
        match result {
            Ok(sec) => {
                let mut f = d.clone();
                for fld in &mut f.fields {
                    fld.value = fld.kind.and_then(|k| sec.for_kind(k));
                }
                f.deferred = None;
                // the dataset the session remembers stays deferred: secrets are not kept
                self.autofill_dataset(sid, request_id, &f);
            }
            Err(_) => {
                let (client, focus) = (s.client, s.focus);
                if let Some(id) = focus {
                    self.push(Effect::ClientNotifyNoFillUi { client, session: sid, id, finished_state: 0 });
                }
            }
        }
    }

    /// `setAutofillFailure` / `setViewAutofilled`: bookkeeping of what the client managed to fill.
    pub fn set_autofill_failure(&mut self, sid: i32, ids: &[AutofillId]) {
        if let Some(s) = self.sessions.get_mut(&sid) {
            for i in ids {
                if let Some(v) = s.views.get_mut(&i.key()) {
                    v.state = ViewStateKind::AutofillFailed;
                }
            }
        }
    }
    pub fn set_view_autofilled(&mut self, sid: i32, id: AutofillId) {
        if let Some(s) = self.sessions.get_mut(&sid) {
            if let Some(v) = s.views.get_mut(&id.key()) {
                v.state = ViewStateKind::Autofilled;
            }
        }
    }
    pub fn set_has_callback(&mut self, sid: i32, has: bool) {
        if let Some(s) = self.sessions.get_mut(&sid) {
            s.has_callback = has;
        }
    }
    pub fn view_state(&self, sid: i32, id: &AutofillId) -> Option<ViewStateKind> {
        self.sessions.get(&sid)?.views.get(&id.key()).map(|v| v.state.clone())
    }

    // ------------------------------------------------------------------------------------------------------
    // finishing and saving
    // ------------------------------------------------------------------------------------------------------

    /// `cancelSession`.
    pub fn cancel_session(&mut self, sid: i32) {
        self.destroy(sid);
    }

    /// `finishSession`: save when the user typed something new that the service asked to keep (`Session.showSaveLocked`).
    pub fn finish_session(&mut self, env: &dyn AutofillEnv, sid: i32, _commit_reason: i32) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        s.touched = env.now_ms();
        if s.save.is_some() {
            return;
        }
        match Self::save_decision(s) {
            Some(prompt) => {
                s.save = Some(SavePending { started: env.now_ms() });
                let client = s.client;
                self.push(Effect::ClientSaveUiState { client, session: sid, shown: true });
                self.hide_ui(sid);
                self.push(Effect::PromptSave(prompt));
            }
            None => self.destroy(sid),
        }
    }

    /// The conditions of `Session.showSaveLocked`: a `SaveInfo` whose required views all have a non-empty value, with at least
    /// one value the user changed (not just a dataset accepted as it is).
    fn save_decision(s: &Session) -> Option<SavePrompt> {
        let si = s.responses.iter().rev().find_map(|r| r.save_info.as_ref())?;
        if si.required_ids.is_empty() {
            return None;
        }
        let mut changed = false;
        let mut fields = Vec::new();
        for id in &si.required_ids {
            let v = s.views.get(&id.key())?;
            let cur = v.current.as_ref()?;
            if cur.is_empty() {
                return None;
            }
            if v.autofilled.as_ref() != Some(cur) {
                changed = true;
            }
        }
        if s.selected_datasets.is_empty() {
            changed = true;
        }
        for id in si.required_ids.iter().chain(&si.optional_ids) {
            if let Some(v) = s.views.get(&id.key()) {
                if let Some(cur) = &v.current {
                    if !cur.is_empty() && v.autofilled.as_ref() != Some(cur) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return None;
        }
        // what each field is: the Rubisco query knows; for an Android service classify the last structure
        let owned = if s.last_query.is_none() { s.contexts.last().map(|c| build_query(&s.package, &c.structure, None)) } else { None };
        let q = s.last_query.as_ref().or(owned.as_ref());
        for id in si.required_ids.iter().chain(&si.optional_ids) {
            let kind = q.and_then(|q| q.fields.iter().find(|f| f.id.key() == id.key()).map(|f| f.kind)).unwrap_or(FieldKind::Other);
            let preview = match (kind, s.views.get(&id.key()).and_then(|v| v.current.as_ref())) {
                (k, Some(Value::Text(t))) if k.is_password() || k == FieldKind::Other => "•".repeat(t.expose().chars().count().min(12)),
                (_, Some(Value::Text(t))) => t.expose().to_string(),
                _ => String::new(),
            };
            fields.push((kind, preview));
        }
        Some(SavePrompt { session: s.id, package: s.package.clone(), provider_label: Self::provider_label(s), save_type: si.save_type, description: si.description.clone(), fields })
    }

    /// The user answered the save prompt.
    pub fn save_decided(&mut self, env: &dyn AutofillEnv, sid: i32, accepted: bool) {
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if s.save.take().is_none() {
            return;
        }
        s.touched = env.now_ms();
        let client = s.client;
        self.push(Effect::ClientSaveUiState { client, session: sid, shown: false });
        if accepted {
            let s = self.sessions.get(&sid).unwrap();
            match s.provider.clone() {
                ProviderChoice::Android { .. } => {
                    let contexts = Self::contexts_for_save(s);
                    let (provider, user, cs, ids) = (s.provider.clone(), s.user, s.client_state, s.selected_datasets.clone());
                    self.push(Effect::CallSave { session: sid, provider, user, contexts, client_state: cs, dataset_ids: ids });
                }
                ProviderChoice::Rubisco => {
                    if let Some(c) = Self::rubisco_candidate(s) {
                        self.push(Effect::RubiscoSave { session: sid, candidate: c });
                    }
                }
            }
        }
        self.destroy(sid);
    }

    fn rubisco_candidate(s: &Session) -> Option<SaveCandidate> {
        let q = s.last_query.as_ref()?;
        let val = |f: &dyn Fn(FieldKind) -> bool| -> Option<Secret> {
            q.fields.iter().filter(|x| f(x.kind)).find_map(|x| match s.views.get(&x.id.key())?.current.as_ref()? {
                Value::Text(t) if !t.is_empty() => Some(t.clone()),
                _ => None,
            })
        };
        let username = val(&|k| k.is_username());
        let password = val(&|k| k.is_password());
        password.as_ref()?;
        let label = q.web_domain.clone().unwrap_or_else(|| s.package.clone());
        Some(SaveCandidate { label, username, password, package: s.package.clone(), web_domain: q.web_domain.clone() })
    }

    /// The contexts of a `SaveRequest`: the structures of the fill requests with the values the views have now.
    fn contexts_for_save(s: &Session) -> Vec<FillContextOut> {
        s.contexts
            .iter()
            .map(|c| {
                let mut st = (*c.structure).clone();
                fn upd(n: &mut ViewNode, s: &Session) {
                    if let Some(id) = n.autofill_id {
                        if let Some(v) = s.views.get(&id.key()).and_then(|v| v.current.clone()) {
                            n.autofill_value = Some(v);
                            n.sanitized = true;
                        }
                    }
                    for ch in &mut n.children {
                        upd(ch, s);
                    }
                }
                for w in &mut st.windows {
                    upd(&mut w.root, s);
                }
                FillContextOut { request_id: c.request_id, structure: Arc::new(st), focused: c.focused }
            })
            .collect()
    }

    /// `onSaveRequest`'s callback finished (or the service never answered): nothing more to do, the session is already gone.
    pub fn save_done(&mut self, _sid: i32) {}

    fn destroy(&mut self, sid: i32) {
        let Some(s) = self.sessions.remove(&sid) else { return };
        if let Some(o) = s.shown {
            self.push(Effect::HideSuggestions { session: sid, set_id: o.set_id });
        }
        if let ProviderChoice::Android { .. } = s.provider {
            self.push(Effect::CallSessionDestroyed { provider: s.provider.clone(), user: s.user });
        }
        self.push(Effect::SessionDestroyed { session: sid });
    }
}

/// The result of an authentication activity (`AutofillManager.EXTRA_AUTHENTICATION_RESULT`).
#[derive(Clone, Debug)]
pub enum AuthResult {
    Response(Response),
    Dataset(Dataset),
    Nothing,
}

fn response_covers(r: &Response, id: &AutofillId) -> bool {
    r.datasets.iter().any(|d| d.field(id).is_some()) || r.authentication.as_ref().is_some_and(|a| a.ids.iter().any(|i| i.key() == id.key()))
}
