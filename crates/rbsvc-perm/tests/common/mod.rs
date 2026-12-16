#![allow(dead_code)]
//! Shared fixtures of the service tests: the platform package of rbperm's own test fixture (a curated subset of
//! framework-res's manifest), a harness that builds a `PermService` with recording fakes for everything it calls out
//! to, and helpers to call the faces as a given uid.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rbbinder::with_calling_identity;
use rbperm::protection::*;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::*;
use rbsvc_perm::*;

pub const APP_SIG: &str = "sig:app";
pub const PLATFORM_SIG: &str = "sig:platform";
pub const OTHER_SIG: &str = "sig:other";

pub const CONTACTS: &str = "android.permission.READ_CONTACTS";
pub const WRITE_CONTACTS: &str = "android.permission.WRITE_CONTACTS";
pub const CAMERA: &str = "android.permission.CAMERA";
pub const MIC: &str = "android.permission.RECORD_AUDIO";
pub const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";
pub const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
pub const BG_LOC: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
pub const INTERNET: &str = "android.permission.INTERNET";
pub const NOTIF: &str = "android.permission.POST_NOTIFICATIONS";
pub const READ_SMS: &str = "android.permission.READ_SMS";
pub const READ_STORAGE: &str = "android.permission.READ_EXTERNAL_STORAGE";
pub const WRITE_STORAGE: &str = "android.permission.WRITE_EXTERNAL_STORAGE";
pub const MEDIA_IMAGES: &str = "android.permission.READ_MEDIA_IMAGES";
pub const GRANT_RT: &str = "android.permission.GRANT_RUNTIME_PERMISSIONS";
pub const REVOKE_RT: &str = "android.permission.REVOKE_RUNTIME_PERMISSIONS";
pub const GET_RT: &str = "android.permission.GET_RUNTIME_PERMISSIONS";

pub const SYSTEM_UID: i32 = 1000;
pub const APP1: i32 = 10_001;
pub const APP2: i32 = 10_002;
pub const APP3: i32 = 10_003;

pub fn uid(user: i32, app: i32) -> i32 {
    user * 100_000 + app
}

pub fn sys() -> Caller {
    Caller::new(SYSTEM_UID, 1)
}

pub fn permission(name: &str, level: i32) -> PermissionInfo {
    PermissionInfo::new(name, "android", level)
}

pub fn platform_xml() -> &'static str {
    r#"<permissions>
      <permission name="android.permission.INTERNET"><group gid="inet"/></permission>
      <permission name="android.permission.READ_EXTERNAL_STORAGE" perUser="true"><group gid="sdcard_rw"/></permission>
      <assign-permission name="android.permission.MANAGE_APP_OPS_MODES" uid="shell"/>
      <assign-permission name="android.permission.UPDATE_APP_OPS_STATS" uid="media"/>
      <split-permission name="android.permission.ACCESS_FINE_LOCATION"><new-permission name="android.permission.ACCESS_COARSE_LOCATION"/></split-permission>
      <split-permission name="android.permission.WRITE_EXTERNAL_STORAGE"><new-permission name="android.permission.READ_EXTERNAL_STORAGE"/></split-permission>
      <split-permission name="android.permission.ACCESS_FINE_LOCATION" targetSdk="29"><new-permission name="android.permission.ACCESS_BACKGROUND_LOCATION"/></split-permission>
      <split-permission name="android.permission.ACCESS_COARSE_LOCATION" targetSdk="29"><new-permission name="android.permission.ACCESS_BACKGROUND_LOCATION"/></split-permission>
      <split-permission name="android.permission.READ_CONTACTS" targetSdk="16"><new-permission name="android.permission.READ_CALL_LOG"/></split-permission>
      <split-permission name="android.permission.READ_EXTERNAL_STORAGE" targetSdk="33"><new-permission name="android.permission.READ_MEDIA_IMAGES"/></split-permission>
      <split-permission name="android.permission.BODY_SENSORS" targetSdk="33"><new-permission name="android.permission.BODY_SENSORS_BACKGROUND"/></split-permission>
      <privapp-permissions package="com.sys.priv"><permission name="android.permission.INSTALL_PACKAGES"/><deny-permission name="android.permission.NET_ADMIN"/></privapp-permissions>
      <privapp-permissions package="com.permctl"><permission name="android.permission.WHITELIST_RESTRICTED_PERMISSIONS"/><permission name="android.permission.INTERACT_ACROSS_USERS"/></privapp-permissions>
      <privapp-permissions package="com.exempt"><permission name="android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS"/></privapp-permissions>
      <privapp-permissions package="com.sys.vendorpriv"><permission name="android.permission.VPRIV"/></privapp-permissions>
      <oem-permissions package="com.oem.app"><permission name="android.permission.OEMP"/></oem-permissions>
      <signature-permissions package="com.vendor.sigapp"><permission name="android.permission.SIGNATURE_ONLY"/></signature-permissions>
    </permissions>"#
}

/// The platform's own declarations (a curated subset of framework-res's manifest).
pub fn platform_declarations() -> Vec<PermissionInfo> {
    let rt = |n: &str, g: &str| {
        let mut p = permission(n, PROTECTION_DANGEROUS);
        p.group = Some(g.into());
        p
    };
    let mut fine = rt(FINE, "android.permission-group.LOCATION");
    fine.background_permission = Some(BG_LOC.into());
    let mut coarse = rt(COARSE, "android.permission-group.LOCATION");
    coarse.background_permission = Some(BG_LOC.into());
    let mut sms = rt(READ_SMS, "android.permission-group.SMS");
    sms.flags = FLAG_HARD_RESTRICTED;
    let mut rstorage = rt(READ_STORAGE, "android.permission-group.UNDEFINED");
    rstorage.flags = FLAG_SOFT_RESTRICTED;
    let mut wstorage = rt(WRITE_STORAGE, "android.permission-group.UNDEFINED");
    wstorage.flags = FLAG_SOFT_RESTRICTED;
    let sigpriv = PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED;
    vec![
        permission(INTERNET, PROTECTION_NORMAL),
        permission("android.permission.VIBRATE", PROTECTION_NORMAL),
        permission("android.permission.WAKE_LOCK", PROTECTION_NORMAL),
        rt(CONTACTS, "android.permission-group.CONTACTS"),
        rt(WRITE_CONTACTS, "android.permission-group.CONTACTS"),
        rt(
            "android.permission.READ_CALL_LOG",
            "android.permission-group.CALL_LOG",
        ),
        rt(CAMERA, "android.permission-group.CAMERA"),
        rt(MIC, "android.permission-group.MICROPHONE"),
        fine,
        coarse,
        rt(BG_LOC, "android.permission-group.UNDEFINED"),
        rt(NOTIF, "android.permission-group.NOTIFICATIONS"),
        rt(MEDIA_IMAGES, "android.permission-group.READ_MEDIA_VISUAL"),
        rt(
            "android.permission.READ_MEDIA_VISUAL_USER_SELECTED",
            "android.permission-group.READ_MEDIA_VISUAL",
        ),
        rt(
            "android.permission.ACCESS_MEDIA_LOCATION",
            "android.permission-group.UNDEFINED",
        ),
        rt(
            "android.permission.BODY_SENSORS",
            "android.permission-group.SENSORS",
        ),
        rt(
            "android.permission.BODY_SENSORS_BACKGROUND",
            "android.permission-group.UNDEFINED",
        ),
        rt(
            "android.permission.BLUETOOTH_CONNECT",
            "android.permission-group.NEARBY_DEVICES",
        ),
        sms,
        rstorage,
        wstorage,
        // signature family
        permission("android.permission.INSTALL_PACKAGES", sigpriv),
        permission("android.permission.NET_ADMIN", sigpriv),
        permission("android.permission.SIGNATURE_ONLY", PROTECTION_SIGNATURE),
        permission(
            "android.permission.SIGP",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.VPRIV",
            sigpriv | PROTECTION_FLAG_VENDOR_PRIVILEGED,
        ),
        permission(
            "android.permission.OEMP",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_OEM,
        ),
        permission(
            "android.permission.LEGACY_SIG_OR_SYSTEM",
            PROTECTION_SIGNATURE_OR_SYSTEM,
        ),
        permission(
            "android.permission.PRE23",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRE23,
        ),
        permission(
            "android.permission.INSTALLER_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER,
        ),
        permission(
            "android.permission.VERIFIER_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            "android.permission.SETUP_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_SETUP,
        ),
        permission(
            "android.permission.PREINSTALLED_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PREINSTALLED,
        ),
        permission(
            "android.permission.MODULE_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_MODULE,
        ),
        permission(
            "android.permission.COMPANION_ONLY",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_COMPANION,
        ),
        permission(
            "android.permission.DEV_PERM",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_DEVELOPMENT,
        ),
        permission(
            "android.permission.ROLE_PERM",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_ROLE,
        ),
        permission(
            "android.permission.SYSTEM_ALERT_WINDOW",
            PROTECTION_SIGNATURE
                | PROTECTION_FLAG_APPOP
                | PROTECTION_FLAG_PRE23
                | PROTECTION_FLAG_DEVELOPMENT,
        ),
        permission(
            "android.permission.WRITE_SETTINGS",
            PROTECTION_SIGNATURE
                | PROTECTION_FLAG_APPOP
                | PROTECTION_FLAG_PRE23
                | PROTECTION_FLAG_PREINSTALLED,
        ),
        permission(
            "android.permission.INTERNAL_ONLY",
            PROTECTION_INTERNAL | PROTECTION_FLAG_PRIVILEGED,
        ),
        // permissions the callers of the service itself need
        permission(
            GRANT_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            REVOKE_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            GET_RT,
            PROTECTION_SIGNATURE | PROTECTION_FLAG_INSTALLER | PROTECTION_FLAG_VERIFIER,
        ),
        permission(
            "android.permission.ADJUST_RUNTIME_PERMISSIONS_POLICY",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.WHITELIST_RESTRICTED_PERMISSIONS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.INTERACT_ACROSS_USERS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.INTERACT_ACROSS_USERS_FULL",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.MANAGE_APP_OPS_MODES",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission("android.permission.MANAGE_APPOPS", PROTECTION_SIGNATURE),
        permission(
            "android.permission.GET_APP_OPS_STATS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.UPDATE_APP_OPS_STATS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission("android.permission.WATCH_APPOPS", PROTECTION_SIGNATURE),
        permission(
            "android.permission.MANAGE_APP_OPS_RESTRICTIONS",
            PROTECTION_SIGNATURE,
        ),
        permission(
            "android.permission.EXEMPT_FROM_AUDIO_RECORD_RESTRICTIONS",
            PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED,
        ),
        permission(
            "android.permission.RENOUNCE_PERMISSIONS",
            PROTECTION_SIGNATURE,
        ),
        permission("android.permission.OBSERVE_GRANT_REVOKE_PERMISSIONS", PROTECTION_SIGNATURE),
        permission("android.permission.MANAGE_ONE_TIME_PERMISSION_SESSIONS", PROTECTION_SIGNATURE),
        permission("android.permission.WHITELIST_AUTO_REVOKE_PERMISSIONS", PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED),
        permission("android.permission.READ_PRIVILEGED_PHONE_STATE", PROTECTION_SIGNATURE | PROTECTION_FLAG_PRIVILEGED),
        permission("android.permission.READ_PHONE_STATE", PROTECTION_DANGEROUS),
        permission("android.permission.INTERACT_ACROSS_USERS_FULL2", PROTECTION_SIGNATURE),
    ]
}

pub fn platform_package() -> PackageState {
    let mut p = PackageState::new("android", SYSTEM_UID, 36)
        .system()
        .signed(PLATFORM_SIG);
    p = p.declaring(platform_declarations());
    p.permission_groups = [
        "CONTACTS",
        "CAMERA",
        "MICROPHONE",
        "LOCATION",
        "SMS",
        "NOTIFICATIONS",
        "CALL_LOG",
        "SENSORS",
    ]
    .iter()
    .map(|g| PermissionGroupInfo {
        name: format!("android.permission-group.{g}"),
        package_name: "android".into(),
        priority: 100,
        ..Default::default()
    })
    .collect();
    p
}

pub fn system_config() -> SystemConfig {
    let mut c = SystemConfig::new();
    c.read_file(
        "/system/etc/permissions/platform.xml",
        platform_xml(),
        &Partition::System,
        &ParseOptions::default(),
    )
    .unwrap();
    c
}


/// A package: a normal third-party app.
pub fn app(name: &str, app_id: i32, target_sdk: i32, requested: &[&str]) -> PackageState {
    PackageState::new(name, app_id, target_sdk).requesting(requested).signed(APP_SIG)
}

// ---- fakes -------------------------------------------------------------------------------------------------------------

/// Settable clock (ms). `now` and `elapsed` move together.
pub struct TestClock {
    ms: AtomicU64,
}
impl TestClock {
    pub fn new() -> Arc<TestClock> {
        Arc::new(TestClock { ms: AtomicU64::new(1_700_000_000_000) })
    }
}
impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.ms.load(Ordering::SeqCst)
    }
    fn elapsed_ms(&self) -> u64 {
        self.ms.load(Ordering::SeqCst) - 1_700_000_000_000
    }
}

/// A store the test can look into after the service saved to it.
#[derive(Clone, Default)]
pub struct SharedStore(pub Arc<Mutex<MemStore>>);
impl Store for SharedStore {
    fn read(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().read(key)
    }
    fn write(&mut self, key: &str, data: &str) {
        self.0.lock().unwrap().write(key, data)
    }
}

#[derive(Default)]
pub struct RecordingKiller(pub Mutex<Vec<(i32, String)>>);
impl ProcessKiller for RecordingKiller {
    fn kill_uid(&self, uid: i32, reason: &str) {
        self.0.lock().unwrap().push((uid, reason.to_string()));
    }
}

#[derive(Default)]
pub struct RecordingPrompt(pub Mutex<Vec<(u64, String, i32, Vec<String>)>>);
impl PermissionPrompt for RecordingPrompt {
    fn request_permissions(&self, request_id: u64, package: &str, user_id: i32, permissions: &[String]) {
        self.0.lock().unwrap().push((request_id, package.to_string(), user_id, permissions.to_vec()));
    }
}

/// Runs scheduled tasks when the test advances the clock.
pub struct ManualScheduler {
    clock: Arc<TestClock>,
    tasks: Mutex<Vec<(u64, Box<dyn FnOnce() + Send>)>>,
}
impl ManualScheduler {
    pub fn pending(&self) -> usize {
        self.tasks.lock().unwrap().len()
    }
    /// Moves time forward `ms`, running every task that comes due (and those they schedule) in time order.
    pub fn advance(&self, ms: u64) {
        let target = self.clock.ms.load(Ordering::SeqCst) + ms;
        loop {
            let next = {
                let mut t = self.tasks.lock().unwrap();
                let due = t.iter().enumerate().filter(|(_, (at, _))| *at <= target).min_by_key(|(_, (at, _))| *at).map(|(i, _)| i);
                due.map(|i| t.remove(i))
            };
            match next {
                Some((at, task)) => {
                    let now = self.clock.ms.load(Ordering::SeqCst);
                    if at > now {
                        self.clock.ms.store(at, Ordering::SeqCst);
                    }
                    task();
                }
                None => break,
            }
        }
        self.clock.ms.store(target, Ordering::SeqCst);
    }
}
impl Scheduler for ManualScheduler {
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send + 'static>) {
        let at = self.clock.ms.load(Ordering::SeqCst) + delay_ms;
        self.tasks.lock().unwrap().push((at, task));
    }
}

// ---- the harness ---------------------------------------------------------------------------------------------------------

pub struct H {
    pub svc: Arc<PermService>,
    pub faces: Faces,
    pub clock: Arc<TestClock>,
    pub store: SharedStore,
    pub killer: Arc<RecordingKiller>,
    pub prompt: Arc<RecordingPrompt>,
    pub sched: Arc<ManualScheduler>,
}

pub const SYS_PID: i32 = 4000;
pub const SHELL_UID: i32 = 2000;

pub fn harness() -> H {
    harness_with(true)
}

/// `scheduled`: use the manual scheduler (saves are debounced and ticks are armed) instead of none.
pub fn harness_with(scheduled: bool) -> H {
    let clock = TestClock::new();
    let store = SharedStore::default();
    let killer = Arc::new(RecordingKiller::default());
    let prompt = Arc::new(RecordingPrompt::default());
    let sched = Arc::new(ManualScheduler { clock: clock.clone(), tasks: Mutex::new(vec![]) });
    let mut deps = Deps::new(Box::new(store.clone()));
    deps.clock = clock.clone();
    deps.killer = killer.clone();
    deps.prompt = prompt.clone();
    if scheduled {
        deps.scheduler = Some(sched.clone());
    }
    let svc = PermService::new(system_config(), PermissionConfig::default(), AppOpsConfig::default(), deps);
    svc.package_added(platform_package());
    let faces = Faces::new(&svc);
    H { svc, faces, clock, store, killer, prompt, sched }
}

impl H {
    /// Installs a package for user 0 (scan + install).
    pub fn install(&self, pkg: PackageState) {
        let name = pkg.package_name.clone();
        self.svc.package_added(pkg);
        self.svc.package_installed(&name, 0, &InstalledParams::default());
    }

    /// Op code by its `OPSTR_*` name.
    pub fn op(&self, name: &str) -> i32 {
        self.svc.read_rbperm(|rb| rb.appops.table().str_op_to_op(name)).unwrap_or_else(|| panic!("no op {name}"))
    }
}

/// Runs `f` as a binder call from `uid` / `pid`.
pub fn as_uid<R>(uid: i32, pid: i32, f: impl FnOnce() -> R) -> R {
    with_calling_identity(pid, uid as u32, f)
}
pub fn as_sys<R>(f: impl FnOnce() -> R) -> R {
    as_uid(SYSTEM_UID, SYS_PID, f)
}
pub fn as_shell<R>(f: impl FnOnce() -> R) -> R {
    as_uid(SHELL_UID, 4100, f)
}
/// An app of user 0 (`app_id` is 10000 + n); its pid is derived.
pub fn as_app<R>(app_id: i32, f: impl FnOnce() -> R) -> R {
    as_uid(app_id, 5000 + (app_id - 10_000), f)
}

impl TestClock {
    pub fn ms_advance(&self, ms: u64) {
        self.ms.fetch_add(ms, Ordering::SeqCst);
    }
}
