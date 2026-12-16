//! The parcelables the cores refer to by `handle` / `cookie`, and the `PackageInfoSource` / `Env` implementations that
//! fill them while the cores ask the package manager.
//!
//! * [`Stores`]: bounded tables of the wire `Intent`s (`IntentRef.handle`, `rbbcast::Intent.cookie`), result `Bundle`s and
//!   the full `ApplicationInfo` / `ServiceInfo` / `ProviderInfo` / `ActivityInfo` behind the reduced `rbproc` / `rbbcast` types.
//! * [`ProcPackages`]: `rbproc::PackageInfoSource` over a [`PackageQuery`].
//! * [`ProcPerms`]: `rbproc::PermissionSource` over a [`PermissionQuery`].
//! * [`BcastEnv`]: `rbbcast::Env` (`Host` + `PackageInfoSource`).
//!
//! The intent tables are bounded (oldest entries are evicted) because nothing tells the adapter when a core drops its
//! last copy of an intent; a broadcast's entry is removed when the core reports it complete. An evicted entry is
//! rebuilt from the core's reduced view (`convert::intent_from_bc`): extras the core does not model are lost.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use rbabi_app::{ActivityInfo, ApplicationInfo, ProviderInfo, ServiceInfo};
use rbabi_intent::{Bundle, Intent};
use rbbcast as bc;
use rbproc as pm;

use crate::convert::*;
use crate::traits::{PackageQuery, PermissionQuery};

pub const INTENT_CAP: usize = 8192;
pub const BUNDLE_CAP: usize = 4096;

#[derive(Debug)]
pub struct StoredIntent {
    pub intent: Intent,
    pub resolved_type: Option<String>,
}

struct Bounded<V> {
    cap: usize,
    map: HashMap<u64, V>,
    order: VecDeque<u64>,
}

impl<V> Bounded<V> {
    fn new(cap: usize) -> Self {
        Bounded { cap, map: HashMap::new(), order: VecDeque::new() }
    }
    fn insert(&mut self, k: u64, v: V) {
        if self.map.insert(k, v).is_none() {
            self.order.push_back(k);
        }
        while self.map.len() > self.cap {
            match self.order.pop_front() {
                Some(old) => {
                    self.map.remove(&old);
                }
                None => break,
            }
        }
    }
    fn get(&self, k: u64) -> Option<&V> {
        self.map.get(&k)
    }
    fn remove(&mut self, k: u64) {
        self.map.remove(&k);
    }
    fn len(&self) -> usize {
        self.map.len()
    }
}

pub struct Stores {
    next: u64,
    intents: Bounded<Arc<StoredIntent>>,
    bundles: Bounded<Arc<Bundle>>,
    pub apps: HashMap<u64, Arc<ApplicationInfo>>,
    pub services: HashMap<u64, Arc<ServiceInfo>>,
    pub providers: HashMap<u64, Arc<ProviderInfo>>,
    /// Manifest receivers by `(package, class, user)`.
    pub activities: HashMap<(String, String, i32), Arc<ActivityInfo>>,
}

impl Default for Stores {
    fn default() -> Self {
        Stores {
            next: 1,
            intents: Bounded::new(INTENT_CAP),
            bundles: Bounded::new(BUNDLE_CAP),
            apps: HashMap::new(),
            services: HashMap::new(),
            providers: HashMap::new(),
            activities: HashMap::new(),
        }
    }
}

impl Stores {
    pub fn add_intent(&mut self, intent: Intent, resolved_type: Option<String>) -> u64 {
        let h = self.next;
        self.next += 1;
        self.intents.insert(h, Arc::new(StoredIntent { intent, resolved_type }));
        h
    }
    pub fn intent(&self, h: u64) -> Option<Arc<StoredIntent>> {
        self.intents.get(h).cloned()
    }
    pub fn remove_intent(&mut self, h: u64) {
        self.intents.remove(h);
    }
    pub fn intent_count(&self) -> usize {
        self.intents.len()
    }
    pub fn add_bundle(&mut self, b: Bundle) -> u64 {
        let h = self.next;
        self.next += 1;
        self.bundles.insert(h, Arc::new(b));
        h
    }
    pub fn bundle(&self, h: u64) -> Option<Arc<Bundle>> {
        self.bundles.get(h).cloned()
    }
    pub fn remove_bundle(&mut self, h: u64) {
        self.bundles.remove(h);
    }

    /// Stores the application and returns the reduced type.
    pub fn put_app(&mut self, a: &ApplicationInfo) -> pm::AppInfo {
        let package = a.item.package_name.clone().unwrap_or_default();
        let key = key_of(1, &[&package, &user_of(a.uid).to_string()]);
        self.apps.insert(key, Arc::new(a.clone()));
        app_info(a, key)
    }
    pub fn put_service(&mut self, s: &ServiceInfo) -> pm::ServiceInfo {
        let app = self.put_app(&s.component.application_info);
        let class = s.component.item.name.clone().unwrap_or_default();
        let key = key_of(2, &[&app.package_name, &class, &user_of(app.uid).to_string()]);
        self.services.insert(key, Arc::new(s.clone()));
        service_info(s, app, key)
    }
    pub fn put_provider(&mut self, p: &ProviderInfo) -> pm::ProviderInfo {
        let app = self.put_app(&p.component.application_info);
        let class = p.component.item.name.clone().unwrap_or_default();
        let key = key_of(3, &[&app.package_name, &class, &user_of(app.uid).to_string()]);
        self.providers.insert(key, Arc::new(p.clone()));
        provider_info(p, app, key)
    }
    pub fn app_by_handle(&self, h: u64) -> Option<Arc<ApplicationInfo>> {
        self.apps.get(&h).cloned()
    }
}

// ---- rbproc seams ------------------------------------------------------------------------------------------

pub struct ProcPackages {
    pub query: Arc<dyn PackageQuery>,
    pub stores: Arc<Mutex<Stores>>,
}

impl pm::PackageInfoSource for ProcPackages {
    fn resolve_service(&self, intent: &pm::IntentRef, user: i32) -> Option<pm::ServiceInfo> {
        let stored = self.stores.lock().unwrap().intent(intent.handle);
        let (i, ty) = match &stored {
            Some(s) => (s.intent.clone(), s.resolved_type.clone()),
            None => return None,
        };
        let s = self.query.resolve_service(&i, ty.as_deref(), user)?;
        Some(self.stores.lock().unwrap().put_service(&s))
    }
    fn resolve_provider(&self, authority: &str, user: i32) -> Option<pm::ProviderInfo> {
        let p = self.query.resolve_provider(authority, user)?;
        Some(self.stores.lock().unwrap().put_provider(&p))
    }
    fn providers_for_process(&self, process_name: &str, uid: i32) -> Vec<pm::ProviderInfo> {
        let v = self.query.providers_for_process(process_name, uid);
        let mut s = self.stores.lock().unwrap();
        v.iter().map(|p| s.put_provider(p)).collect()
    }
    fn is_package_startable(&self, package: &str, user: i32) -> bool {
        self.query.is_package_startable(package, user)
    }
    fn is_package_persistent(&self, package: &str) -> bool {
        self.query.is_package_persistent(package)
    }
}

pub struct ProcPerms {
    pub perms: Arc<dyn PermissionQuery>,
}

impl pm::PermissionSource for ProcPerms {
    fn package_gids(&self, package: &str, user: i32) -> Vec<i32> {
        self.perms.package_gids(package, user)
    }
    fn mount_external(&self, uid: i32, package: &str) -> i32 {
        self.perms.mount_external(uid, package)
    }
    fn has_external_storage_access(&self, uid: i32, package: &str) -> bool {
        self.perms.has_external_storage_access(uid, package)
    }
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        self.perms.check_permission(permission, pid, uid)
    }
    fn background_check_exempt(&self, uid: i32, package: &str) -> bool {
        self.perms.background_check_exempt(uid, package)
    }
    fn run_in_background_mode(&self, uid: i32, package: &str) -> i32 {
        self.perms.run_in_background_mode(uid, package)
    }
    fn background_restricted(&self, uid: i32, package: &str) -> bool {
        self.perms.background_restricted(uid, package)
    }
    fn start_foreground_op_mode(&self, uid: i32, package: &str) -> i32 {
        self.perms.start_foreground_op_mode(uid, package)
    }
    fn fgs_start_allowlisted(&self, uid: i32, package: &str) -> bool {
        self.perms.fgs_start_allowlisted(uid, package)
    }
    fn is_package_ephemeral(&self, user: i32, package: &str) -> bool {
        self.perms.is_package_ephemeral(user, package)
    }
    fn is_user_running(&self, user: i32) -> bool {
        self.perms.is_user_running(user)
    }
}

// ---- rbbcast seam ----------------------------------------------------------------------------------------------

pub struct BcastEnv {
    pub query: Arc<dyn PackageQuery>,
    pub perms: Arc<dyn PermissionQuery>,
    pub stores: Arc<Mutex<Stores>>,
}

fn op_mode(m: i32) -> bc::OpMode {
    match m {
        0 => bc::OpMode::Allowed,
        1 => bc::OpMode::Ignored,
        2 => bc::OpMode::Errored,
        _ => bc::OpMode::Default,
    }
}

impl bc::Host for BcastEnv {
    fn check_permission(&self, permission: &str, pid: i32, uid: i32) -> bool {
        self.perms.check_permission(permission, pid, uid)
    }
    fn is_protected_broadcast(&self, action: &str) -> bool {
        self.query.is_protected_broadcast(action)
    }
    fn package_has_permission(&self, permission: &str, package: &str, user: i32) -> bool {
        self.perms.package_has_permission(permission, package, user)
    }
    fn package_state(&self, package: &str, user: i32) -> Option<bc::PackageState> {
        self.query.package_state(package, user).map(|s| bc::PackageState {
            stopped: s.stopped,
            available: s.available,
            not_launched: false,
            instant_app: s.instant_app,
            permissions_review_required: s.permissions_review_required,
        })
    }
    fn user_state(&self, user: i32) -> bc::UserState {
        let running = self.perms.is_user_running(user);
        bc::UserState { running, unlocked: running }
    }
    fn run_in_background_mode(&self, uid: i32, package: &str) -> bc::OpMode {
        op_mode(self.perms.run_in_background_mode(uid, package))
    }
    fn is_uid_exempt_from_background_check(&self, uid: i32) -> bool {
        self.perms.background_check_exempt(uid, "")
    }
    fn package_exists(&self, package: &str, user: i32) -> bool {
        self.query.application_info(package, user).is_some()
    }
}

impl bc::PackageInfoSource for BcastEnv {
    fn manifest_generation(&self) -> u64 {
        self.query.package_generation()
    }
    fn manifest_receivers(&self, user: i32) -> Vec<bc::ReceiverInfo> {
        let recs = self.query.manifest_receivers(user);
        let mut stores = self.stores.lock().unwrap();
        recs.iter()
            .map(|r| {
                let info = receiver_info(&r.info, &r.filters, user);
                stores
                    .activities
                    .insert((info.component.package.clone(), info.component.class.clone(), user), Arc::new(r.info.clone()));
                info
            })
            .collect()
    }
}
