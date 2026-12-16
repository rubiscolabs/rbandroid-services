//! In-memory implementations of the seams, for tests (and for bring-up before the real adapters exist).

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rbabi_app::{ActivityInfo, ApplicationInfo, ComponentInfo, FdHandle, ProviderInfo, ServiceInfo};
use rbabi_intent::{ComponentName, Intent, IntentFilter};
use rbbinder::SpIBinder;

use crate::traits::*;

/// A settable clock.
#[derive(Default)]
pub struct FakeClock(pub AtomicU64);

impl FakeClock {
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn uptime_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Records the requested wake-up; tests call `ActivityManager::tick()` themselves.
#[derive(Default)]
pub struct FakeScheduler {
    pub armed: Mutex<Option<u64>>,
    pub ticker: Mutex<Option<Weak<dyn Ticker>>>,
}

impl Scheduler for FakeScheduler {
    fn arm(&self, at_ms: Option<u64>) {
        *self.armed.lock().unwrap() = at_ms;
    }
    fn set_ticker(&self, t: Weak<dyn Ticker>) {
        *self.ticker.lock().unwrap() = Some(t);
    }
}

/// `application_info(...)`-style package list.
#[derive(Default)]
pub struct FakePackages {
    pub apps: Mutex<HashMap<String, ApplicationInfo>>,
    pub services: Mutex<Vec<ServiceInfo>>,
    pub providers: Mutex<Vec<ProviderInfo>>,
    pub receivers: Mutex<Vec<ReceiverRecord>>,
    pub protected: Mutex<Vec<String>>,
    /// `<instrumentation>` elements by class name.
    pub instrumentations: Mutex<Vec<InstrumentationRec>>,
    /// `PackageQuery::package_generation`: bumped by `add_app` / `add_receiver` (the real package manager does it on every roster change)
    pub generation: std::sync::atomic::AtomicU64,
}

impl FakePackages {
    /// Adds an installed app (`uid` for user 0) and returns its `ApplicationInfo`.
    pub fn add_app(&self, package: &str, uid: i32) -> ApplicationInfo {
        let mut a = ApplicationInfo::default();
        a.item.package_name = Some(package.into());
        a.item.name = Some(format!("{package}.App"));
        a.process_name = Some(package.into());
        a.uid = uid;
        a.target_sdk_version = 36;
        a.min_sdk_version = 21;
        a.enabled = true;
        a.source_dir = Some(format!("/data/app/{package}/base.apk"));
        a.public_source_dir = a.source_dir.clone();
        a.data_dir = Some(format!("/data/user/0/{package}"));
        a.se_info = Some("default:targetSdkVersion=36:complete".into());
        a.primary_cpu_abi = Some("arm64-v8a".into());
        self.apps.lock().unwrap().insert(package.into(), a.clone());
        self.generation.fetch_add(1, Ordering::SeqCst);
        a
    }
    pub fn component(&self, app: &ApplicationInfo, class: &str) -> ComponentInfo {
        let mut c = ComponentInfo::default();
        c.item.name = Some(class.into());
        c.item.package_name = app.item.package_name.clone();
        c.application_info = app.clone();
        c.process_name = app.process_name.clone();
        c.enabled = true;
        c.exported = true;
        c
    }
    pub fn add_service(&self, app: &ApplicationInfo, class: &str) -> ServiceInfo {
        let s = ServiceInfo::new(self.component(app, class));
        self.services.lock().unwrap().push(s.clone());
        s
    }
    pub fn add_provider(&self, app: &ApplicationInfo, class: &str, authority: &str) -> ProviderInfo {
        let p = ProviderInfo::new(self.component(app, class), authority);
        self.providers.lock().unwrap().push(p.clone());
        p
    }
    pub fn add_receiver(&self, app: &ApplicationInfo, class: &str, filters: Vec<IntentFilter>) {
        let i = ActivityInfo::new(self.component(app, class));
        self.receivers.lock().unwrap().push(ReceiverRecord { info: i, filters });
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

impl PackageQuery for FakePackages {
    fn resolve_service(&self, intent: &Intent, _t: Option<&str>, _user: i32) -> Option<ServiceInfo> {
        let comp = intent.component.as_ref()?;
        self.services
            .lock()
            .unwrap()
            .iter()
            .find(|s| {
                s.component.item.package_name.as_deref() == Some(comp.package_name())
                    && s.component.item.name.as_deref() == Some(comp.class_name())
            })
            .cloned()
    }
    fn resolve_provider(&self, authority: &str, _user: i32) -> Option<ProviderInfo> {
        self.providers.lock().unwrap().iter().find(|p| p.authority.as_deref().map(|a| a.split(';').any(|x| x == authority)).unwrap_or(false)).cloned()
    }
    fn providers_for_process(&self, process_name: &str, uid: i32) -> Vec<ProviderInfo> {
        self.providers
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.component.process_name.as_deref() == Some(process_name) && p.component.application_info.uid == uid)
            .cloned()
            .collect()
    }
    fn application_info(&self, package: &str, _user: i32) -> Option<ApplicationInfo> {
        self.apps.lock().unwrap().get(package).cloned()
    }
    fn manifest_receivers(&self, _user: i32) -> Vec<ReceiverRecord> {
        self.receivers.lock().unwrap().clone()
    }
    fn package_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    fn is_protected_broadcast(&self, action: &str) -> bool {
        self.protected.lock().unwrap().iter().any(|a| a == action)
    }
    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.apps.lock().unwrap().values().filter(|a| a.uid == uid).filter_map(|a| a.item.package_name.clone()).collect()
    }
    fn instrumentation(&self, class: &ComponentName, _user: i32) -> Option<InstrumentationRec> {
        self.instrumentations.lock().unwrap().iter().find(|i| i.package == class.package_name() && i.class == class.class_name()).cloned()
    }
}

/// Grants everything to uids listed, plus a global switch.
#[derive(Default)]
pub struct FakePerms {
    pub grant_all: bool,
    pub granted: Mutex<Vec<(i32, String)>>,
    pub background_exempt: Mutex<Vec<i32>>,
}

impl FakePerms {
    pub fn allow_all() -> Self {
        FakePerms { grant_all: true, ..Default::default() }
    }
    pub fn grant(&self, uid: i32, perm: &str) {
        self.granted.lock().unwrap().push((uid, perm.into()));
    }
}

impl PermissionQuery for FakePerms {
    fn check_permission(&self, permission: &str, _pid: i32, uid: i32) -> bool {
        self.grant_all || self.granted.lock().unwrap().iter().any(|(u, p)| *u == uid && p == permission)
    }
    fn package_has_permission(&self, _permission: &str, _package: &str, _user: i32) -> bool {
        self.grant_all
    }
    fn package_gids(&self, _package: &str, _user: i32) -> Vec<i32> {
        vec![3003]
    }
    fn background_check_exempt(&self, uid: i32, _package: &str) -> bool {
        self.background_exempt.lock().unwrap().contains(&uid)
    }
}

/// Records starts and answers with increasing pids.
pub struct FakeStarter {
    pub next_pid: AtomicI32,
    pub started: Mutex<Vec<rbproc::ProcessStartRequest>>,
    pub fail: Mutex<Option<String>>,
}

impl Default for FakeStarter {
    fn default() -> Self {
        FakeStarter { next_pid: AtomicI32::new(4000), started: Mutex::new(Vec::new()), fail: Mutex::new(None) }
    }
}

impl ProcessStarter for FakeStarter {
    fn start(&self, req: &rbproc::ProcessStartRequest) -> Result<i32, String> {
        if let Some(f) = self.fail.lock().unwrap().clone() {
            return Err(f);
        }
        self.started.lock().unwrap().push(req.clone());
        Ok(self.next_pid.fetch_add(1, Ordering::SeqCst))
    }
}

/// Records kernel operations.
#[derive(Default)]
pub struct FakeKernel {
    pub killed: Mutex<Vec<i32>>,
    pub oom: Mutex<Vec<(i32, i32)>>,
    pub frozen: Mutex<Vec<(i32, bool)>>,
}

impl KernelOps for FakeKernel {
    fn kill(&self, pid: i32, _uid: i32, _reason: &str) {
        self.killed.lock().unwrap().push(pid);
    }
    fn set_oom_adj(&self, pid: i32, _uid: i32, adj: i32) {
        self.oom.lock().unwrap().push((pid, adj));
    }
    fn set_sched_group(&self, _pid: i32, _uid: i32, _group: i32) {}
    fn freeze(&self, pid: i32, _uid: i32, freeze: bool) -> Result<(), String> {
        self.frozen.lock().unwrap().push((pid, freeze));
        Ok(())
    }
}

/// `BootInfo` with the phone configuration and a memfd for the shared memory.
pub struct FakeBoot {
    pub fd: FdHandle,
    pub services: Mutex<Vec<(String, Option<SpIBinder>)>>,
}

impl FakeBoot {
    pub fn new() -> Self {
        FakeBoot { fd: crate::boot::shared_memory_fd(&[]).expect("memfd"), services: Mutex::new(Vec::new()) }
    }
}

impl Default for FakeBoot {
    fn default() -> Self {
        Self::new()
    }
}

impl BootInfo for FakeBoot {
    fn configuration(&self) -> rbabi_app::Configuration {
        rbabi_app::Configuration::phone()
    }
    fn application_shared_memory_fd(&self) -> FdHandle {
        self.fd.clone()
    }
    fn common_services(&self, _isolated: bool) -> Vec<(String, Option<SpIBinder>)> {
        self.services.lock().unwrap().clone()
    }
}

/// Everything wired with fakes.
pub struct Fakes {
    pub clock: Arc<FakeClock>,
    pub scheduler: Arc<FakeScheduler>,
    pub packages: Arc<FakePackages>,
    pub perms: Arc<FakePerms>,
    pub boot: Arc<FakeBoot>,
    pub starter: Arc<FakeStarter>,
    pub kernel: Arc<FakeKernel>,
}

impl Fakes {
    pub fn new() -> Fakes {
        Fakes {
            clock: Arc::new(FakeClock(AtomicU64::new(1_000))),
            scheduler: Arc::new(FakeScheduler::default()),
            packages: Arc::new(FakePackages::default()),
            perms: Arc::new(FakePerms::allow_all()),
            boot: Arc::new(FakeBoot::new()),
            starter: Arc::new(FakeStarter::default()),
            kernel: Arc::new(FakeKernel::default()),
        }
    }
    pub fn host(&self) -> crate::core::Host {
        crate::core::Host {
            clock: self.clock.clone(),
            scheduler: self.scheduler.clone(),
            packages: self.packages.clone(),
            perms: self.perms.clone(),
            boot: self.boot.clone(),
            starter: self.starter.clone(),
            kernel: self.kernel.clone(),
        }
    }
}

impl Default for Fakes {
    fn default() -> Self {
        Self::new()
    }
}
