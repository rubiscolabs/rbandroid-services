//! In-memory environments for tests: [`FakeEnv`] records what a send would execute; [`FakeUriEnv`] is a provider/permission
//! table.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use rbabi_intent::{Intent, Uri};
use rbbinder::SpIBinder;
use rbsvc_am::binder_key;

use super::env::PiEnv;
use super::urisvc::UriSvcEnv;
use crate::core::pi::*;
use crate::core::uri::*;
use crate::core::*;

/// What a send executed.
#[derive(Clone, Debug, PartialEq)]
pub enum Executed {
    Activity(Box<StartActivity>),
    ActivityResult { who: Option<String>, request_code: i32, code: i32, intent: Intent },
    Broadcast(Box<StartBroadcast>),
    Service(Box<StartService>),
    Allowlist(TempAllowlist),
    Canceled(PiId, i32),
}

/// A scriptable [`PiEnv`] that records the executed actions.
pub struct FakeEnv {
    pub log: Mutex<Vec<Executed>>,
    /// package -> uid
    pub packages: Mutex<BTreeMap<String, i32>>,
    pub perms: Mutex<BTreeSet<(String, i32)>>,
    pub foreground: Mutex<BTreeSet<i32>>,
    pub target_sdk: Mutex<BTreeMap<String, i32>>,
    pub activities: Mutex<HashMap<u64, ActivityState>>,
    pub activity_result: Mutex<Result<i32, ()>>,
    pub broadcast_result: Mutex<Result<i32, ()>>,
    pub service_result: Mutex<Result<(), bool>>,
    pub current_user: Mutex<i32>,
}

impl FakeEnv {
    pub fn new() -> FakeEnv {
        let e = FakeEnv {
            log: Mutex::new(Vec::new()),
            packages: Mutex::new(BTreeMap::new()),
            perms: Mutex::new(BTreeSet::new()),
            foreground: Mutex::new(BTreeSet::new()),
            target_sdk: Mutex::new(BTreeMap::new()),
            activities: Mutex::new(HashMap::new()),
            activity_result: Mutex::new(Ok(START_SUCCESS)),
            broadcast_result: Mutex::new(Ok(BROADCAST_SUCCESS)),
            service_result: Mutex::new(Ok(())),
            current_user: Mutex::new(0),
        };
        e.packages.lock().unwrap().insert("android".into(), SYSTEM_UID);
        e
    }
    pub fn add_package(&self, package: &str, uid: i32) {
        self.packages.lock().unwrap().insert(package.into(), uid);
    }
    pub fn grant(&self, perm: &str, uid: i32) {
        self.perms.lock().unwrap().insert((perm.into(), uid));
    }
    pub fn take(&self) -> Vec<Executed> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

impl Default for FakeEnv {
    fn default() -> Self {
        FakeEnv::new()
    }
}

impl PiEnv for FakeEnv {
    fn is_same_app(&self, package: &str, uid: i32) -> bool {
        self.packages.lock().unwrap().get(package).is_some_and(|u| is_same_app(*u, uid))
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.lock().unwrap().get(package).map(|u| u + user_id.max(0) * PER_USER_RANGE)
    }
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        uid == ROOT_UID || uid == SYSTEM_UID || self.perms.lock().unwrap().contains(&(permission.to_string(), uid))
    }
    fn current_user(&self) -> i32 {
        *self.current_user.lock().unwrap()
    }
    fn activity_state(&self, token: &SpIBinder) -> ActivityState {
        self.activities.lock().unwrap().get(&binder_key(token)).copied().unwrap_or(ActivityState::Missing)
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.foreground.lock().unwrap().contains(&uid)
    }
    fn target_sdk_of_package(&self, package: &str, _user_id: i32) -> i32 {
        self.target_sdk.lock().unwrap().get(package).copied().unwrap_or(36)
    }
    fn target_sdk_of_uid(&self, _uid: i32) -> i32 {
        36
    }
    fn handle_incoming_user(&self, _pid: i32, uid: i32, user: i32, allow_all: bool, _name: &str) -> Result<i32, PiError> {
        Ok(match user {
            USER_CURRENT | USER_CURRENT_OR_SELF => user_id_of(uid),
            USER_ALL if allow_all => USER_ALL,
            USER_ALL => return Err(PiError::IllegalArgument("Call does not support special user #-1".into())),
            u => u,
        })
    }
    fn name_for_uid(&self, uid: i32) -> Option<String> {
        self.packages.lock().unwrap().iter().find(|(_, u)| **u == uid).map(|(p, _)| p.clone())
    }

    fn start_activity(&self, a: &StartActivity, _result_to: Option<&SpIBinder>) -> Result<i32, ()> {
        self.log.lock().unwrap().push(Executed::Activity(Box::new(a.clone())));
        *self.activity_result.lock().unwrap()
    }
    fn send_activity_result(&self, _activity: &SpIBinder, who: Option<&str>, request_code: i32, code: i32, intent: &Intent) {
        self.log.lock().unwrap().push(Executed::ActivityResult { who: who.map(String::from), request_code, code, intent: intent.clone() });
    }
    fn broadcast(&self, b: &StartBroadcast, _thread: Option<&SpIBinder>, _receiver: Option<&SpIBinder>) -> Result<i32, ()> {
        self.log.lock().unwrap().push(Executed::Broadcast(Box::new(b.clone())));
        *self.broadcast_result.lock().unwrap()
    }
    fn start_service(&self, s: &StartService) -> Result<(), bool> {
        self.log.lock().unwrap().push(Executed::Service(Box::new(s.clone())));
        *self.service_result.lock().unwrap()
    }
    fn temp_allowlist(&self, t: &TempAllowlist) {
        self.log.lock().unwrap().push(Executed::Allowlist(t.clone()));
    }
    fn pending_intent_canceled(&self, id: PiId, reason: i32) {
        self.log.lock().unwrap().push(Executed::Canceled(id, reason));
    }
}

/// A scriptable [`UriSvcEnv`].
pub struct FakeUriEnv {
    pub providers: Mutex<BTreeMap<String, ProviderInfo>>,
    pub packages: Mutex<BTreeMap<String, i32>>,
    pub perms: Mutex<BTreeSet<(String, i32)>>,
    /// `IApplicationThread` binder identity -> uid
    pub threads: Mutex<HashMap<u64, i32>>,
    pub now: Mutex<i64>,
    pub effects: Mutex<Vec<UriEffect>>,
    pub system_pid: Mutex<i32>,
}

impl FakeUriEnv {
    pub fn new() -> FakeUriEnv {
        FakeUriEnv {
            providers: Mutex::new(BTreeMap::new()),
            packages: Mutex::new(BTreeMap::new()),
            perms: Mutex::new(BTreeSet::new()),
            threads: Mutex::new(HashMap::new()),
            now: Mutex::new(1_000),
            effects: Mutex::new(Vec::new()),
            system_pid: Mutex::new(-12345),
        }
    }
    pub fn add_package(&self, package: &str, uid: i32) {
        self.packages.lock().unwrap().insert(package.into(), uid);
    }
    pub fn add_provider(&self, p: ProviderInfo) {
        for a in p.authority.split(';') {
            self.providers.lock().unwrap().insert(a.to_string(), p.clone());
        }
    }
    pub fn grant(&self, perm: &str, uid: i32) {
        self.perms.lock().unwrap().insert((perm.into(), uid));
    }
    pub fn add_thread(&self, thread: &SpIBinder, uid: i32) {
        self.threads.lock().unwrap().insert(binder_key(thread), uid);
    }
}

impl Default for FakeUriEnv {
    fn default() -> Self {
        FakeUriEnv::new()
    }
}

impl ProviderLookup for FakeUriEnv {
    fn resolve_content_provider(&self, authority: &str, _user_id: i32, _calling_uid: i32) -> Option<ProviderInfo> {
        self.providers.lock().unwrap().get(authority).cloned()
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.packages.lock().unwrap().get(package).map(|u| u + user_id.max(0) * PER_USER_RANGE)
    }
}

impl PermissionChecker for FakeUriEnv {
    fn check_uid_permission(&self, permission: &str, uid: i32) -> bool {
        uid == ROOT_UID || self.perms.lock().unwrap().contains(&(permission.to_string(), uid))
    }
    fn check_component_permission(&self, permission: &str, uid: i32, _owning_uid: i32, _exported: bool) -> bool {
        uid == ROOT_UID || uid == SYSTEM_UID || self.perms.lock().unwrap().contains(&(permission.to_string(), uid))
    }
    fn check_provider_uri_permission(&self, _uri: &Uri, _user: i32, _uid: i32, _mode: i32) -> bool {
        false
    }
}

impl UriEnv for FakeUriEnv {}

impl UriSvcEnv for FakeUriEnv {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        uid == ROOT_UID || uid == SYSTEM_UID || self.perms.lock().unwrap().contains(&(permission.to_string(), uid))
    }
    fn handle_incoming_user(&self, _pid: i32, uid: i32, user: i32, _name: &str) -> Result<i32, PiError> {
        Ok(if user == USER_CURRENT { user_id_of(uid) } else { user })
    }
    fn uid_of_thread(&self, thread: &SpIBinder) -> Option<i32> {
        self.threads.lock().unwrap().get(&binder_key(thread)).copied()
    }
    fn now_ms(&self) -> i64 {
        *self.now.lock().unwrap()
    }
    fn apply(&self, e: &UriEffect) {
        self.effects.lock().unwrap().push(e.clone());
    }
    fn is_system_server_pid(&self, pid: i32) -> bool {
        pid == *self.system_pid.lock().unwrap()
    }
}
