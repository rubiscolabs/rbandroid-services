//! The faces over `rbmisc`'s binder tables (power, user, alarm, clipboard, uimode, batterystats, deviceidle, jobscheduler...).
//!
//! The tables say, per method, whether a stub reply or a core call answers. [`MiscSystem`] drives the cores for real
//! with their parcelables: wake locks (`IPowerManager`), alarms (`IAlarmManager`, delivered through `IIntentSender` /
//! `IAlarmListener`), the clipboard (`IClipboard`, real `ClipData`), night mode (`IUiModeManager`), thermal status,
//! battery properties, application locales, the user list. What is still neutral is in docs/svc/misc.md ("FACE ... NEUTRAL").

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rbabi_intent::{Bundle, ClipData, ClipDescription as WClipDescription, Intent, Value};
use rbbinder::binder::DeathRecipient;
use rbbinder::parcelable::{write_typed_object, Parcelable};
use rbbinder::{FLAG_ONEWAY, Parcel, SpIBinder, Status};
use rbmisc::alarm::{AlarmClockInfo, AlarmConstants, AlarmEffect, AlarmHost, AlarmManagerCore, AlarmTarget, FiredAlarm, Now, SetRequest};
use rbmisc::battery::{BatteryConfig, BatteryCore, BatteryPropertyValue};
use rbmisc::binder::ServiceTable;
use rbmisc::clipboard::{ClipDescription, ClipRef, ClipboardConfig, ClipboardCore, ClipboardEffect, ClipboardHost};
use rbmisc::job::{Component as JComponent, JobConfig, JobEffect, JobHost, JobInfo as CoreJob, JobKey, JobParameters as CoreParams, JobSchedulerCore, MemJobStore, NetworkState as JobNet, ServiceInfo as JobServiceInfo, TriggerContentUri};
use rbabi_net::job::{JobInfo as WireJob, JobParameters as WireParams, JobWorkItem, network_type};
use rbmisc::role::{RoleConfig, RoleEffect, RoleHost, RoleManagerCore};
use rbmisc::user::{UserConfig, UserInfo as CoreUser, UserManagerCore};
use rbmisc::idle::{DeviceIdleCore, IdleConfig, IdleHost};
use rbmisc::common::{Caller as MCaller, Exception, ExceptionKind, PermissionHost};
use rbmisc::power::{AcquireRequest, PowerConfig, PowerHost, PowerManagerCore, ThermalCore, WorkSource};
use rbmisc::uimode::{LocaleCore, LocaleHost, UiModeConfig, UiModeCore};
use rbsvc_net::args::{Args, R, r_typed_list, r_bool, r_i32, r_i64, r_string, r_typed, r_void, st};

use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

// ================================================================================================================
// the environment the cores ask about
// ================================================================================================================

/// What the misc cores need to know about the rest of the system (permissions, packages, focus). The integrator plugs
/// the permission/package/window services in through [`set_env`]; the default is permissive for system uids and gives
/// apps the normal permissions.
pub trait MiscEnv: Send + Sync {
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool;
    fn package_uid(&self, _package: &str, _user_id: i32) -> Option<i32> {
        None
    }
    fn target_sdk(&self, _package: &str, _user_id: i32) -> i32 {
        36
    }
    fn is_uid_focused(&self, _uid: i32) -> bool {
        true
    }
    fn is_default_ime(&self, _user_id: i32, _package: &str) -> bool {
        false
    }
    fn package_belongs_to_uid(&self, _uid: i32, _package: &str) -> bool {
        true
    }
    /// `PackageManager.getServiceInfo`: `(uid, permission)` of a `JobService`; `None` = let the core assume the caller's own
    /// service declared with `BIND_JOB_SERVICE`.
    fn job_service(&self, _package: &str, _class: &str, _user_id: i32) -> Option<(i32, Option<String>)> {
        None
    }
    /// True when `job_service` answers from the real package manager: `None` then means "no such service" (IllegalArgumentException
    /// `Tried to schedule job for non-existent component`, oracle probe `job.schedule_missing_service`) instead of "assume the caller's own".
    fn authoritative_packages(&self) -> bool {
        false
    }
}

pub struct DefaultMiscEnv;

const APP_PERMISSIONS: &[&str] = &["android.permission.WAKE_LOCK", "android.permission.ACCESS_NETWORK_STATE", "android.permission.RECEIVE_BOOT_COMPLETED", "android.permission.USE_EXACT_ALARM"];

impl MiscEnv for DefaultMiscEnv {
    fn has_permission(&self, uid: i32, _pid: i32, permission: &str) -> bool {
        matches!(uid, 0 | 1000 | 2000) || APP_PERMISSIONS.contains(&permission)
    }
}

/// `MiscEnv` over the permission and package services (`rbsvc_am` seams).
pub struct PermMiscEnv {
    pub pkgs: Arc<dyn rbsvc_am::PackageQuery>,
    pub perms: Arc<dyn rbsvc_am::PermissionQuery>,
}

impl MiscEnv for PermMiscEnv {
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool {
        matches!(uid, 0 | 1000) || self.perms.check_permission(permission, pid, uid)
    }
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.pkgs.application_info(package, user_id).map(|a| a.uid)
    }
    fn target_sdk(&self, package: &str, user_id: i32) -> i32 {
        self.pkgs.application_info(package, user_id).map(|a| a.target_sdk_version).unwrap_or(36)
    }
    fn package_belongs_to_uid(&self, uid: i32, package: &str) -> bool {
        uid == 0 || self.pkgs.packages_for_uid(uid).iter().any(|p| p == package)
    }
    fn job_service(&self, package: &str, class: &str, user_id: i32) -> Option<(i32, Option<String>)> {
        let mut i = Intent::with_action("android.app.job.JobService");
        i.set_component(Some(rbabi_intent::ComponentName::new(package, class)));
        let s = self.pkgs.resolve_service(&i, None, user_id)?;
        let uid = self.pkgs.application_info(package, user_id).map(|a| a.uid)?;
        Some((uid, s.permission))
    }
    fn authoritative_packages(&self) -> bool {
        true
    }
}

/// Told about the primary clip as APPS change it (not about the bridge's own writes, [`MiscSystem::set_clip_from_host`]).
pub trait ClipObserver: Send + Sync {
    fn changed(&self, clip: Option<&ClipData>, source_package: Option<&str>);
}

static ENV: OnceLock<Arc<dyn MiscEnv>> = OnceLock::new();
static SYSTEM: OnceLock<Arc<MiscSystem>> = OnceLock::new();

/// The environment plugged in with [`set_env`] (the permissive default before).
pub fn env() -> Arc<dyn MiscEnv> {
    ENV.get().cloned().unwrap_or_else(|| Arc::new(DefaultMiscEnv))
}

pub fn set_env(env: Arc<dyn MiscEnv>) {
    let _ = ENV.set(env);
}

/// The system built by the first [`build`] (host events: screen, battery, thermal...).
pub fn misc_system() -> Option<Arc<MiscSystem>> {
    SYSTEM.get().cloned()
}

struct Hosts(Arc<dyn MiscEnv>, Arc<Mutex<Option<(i32, i32)>>>);

impl Hosts {
    /// Permissive fallback when the environment knows no such package: the package belongs to the caller.
    fn current_uid(&self) -> i32 {
        self.1.lock().unwrap().map(|x| x.0).unwrap_or(rbbinder::calling_uid() as i32)
    }
}

impl PermissionHost for Hosts {
    fn has_permission(&self, uid: i32, pid: i32, permission: &str) -> bool {
        self.0.has_permission(uid, pid, permission)
    }
}
impl PowerHost for Hosts {}
impl AlarmHost for Hosts {
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
        self.0.package_uid(package, user_id).or_else(|| Some(self.current_uid()))
    }
    fn target_sdk(&self, package: &str, user_id: i32) -> i32 {
        self.0.target_sdk(package, user_id)
    }
    /// `DeviceIdleController.isAppOnWhitelist(appId)`: the image's `allow-in-power-save` packages (Google Play services among them) are exempt from the exact-alarm
    /// permission (`isExemptFromExactAlarmPermissionNoLock`): without it GMS's `setExact` throws `SecurityException: Caller com.google.android.gms needs to hold ...`.
    fn is_app_on_power_save_allowlist(&self, app_id: i32) -> bool {
        let sys = crate::effectglue::SYSTEM_POWER_SAVE_ALLOW.get().is_some_and(|(full, _)| full.iter().any(|p| self.0.package_uid(p, 0).is_some_and(|u| u % 100_000 == app_id)));
        sys || crate::google::power_whitelist().iter().any(|p| self.0.package_uid(p, 0).is_some_and(|u| u % 100_000 == app_id))
    }
}
impl ClipboardHost for Hosts {
    fn package_belongs_to_uid(&self, uid: i32, package: &str) -> bool {
        self.0.package_belongs_to_uid(uid, package)
    }
    fn is_uid_focused(&self, uid: i32) -> bool {
        self.0.is_uid_focused(uid)
    }
    fn is_default_ime(&self, user_id: i32, package: &str) -> bool {
        self.0.is_default_ime(user_id, package)
    }
}
impl JobHost for Hosts {
    fn service_info(&self, service: &JComponent, user_id: i32) -> Option<JobServiceInfo> {
        match self.0.job_service(&service.package, &service.class, user_id) {
            Some((uid, permission)) => Some(JobServiceInfo { uid, permission }),
            None if self.0.authoritative_packages() => None,
            None => Some(JobServiceInfo { uid: self.current_uid(), permission: Some("android.permission.BIND_JOB_SERVICE".into()) }),
        }
    }
}
impl RoleHost for Hosts {}
impl IdleHost for Hosts {
    fn package_app_id(&self, package: &str, user_id: i32) -> Option<i32> {
        self.0.package_uid(package, user_id).map(|u| u % 100_000)
    }
}
impl LocaleHost for Hosts {
    fn package_uid(&self, package: &str, user_id: i32) -> i32 {
        self.0.package_uid(package, user_id).unwrap_or_else(|| self.current_uid())
    }
}

// ================================================================================================================
// the system
// ================================================================================================================

#[derive(Default)]
struct Ids {
    next: u64,
    by_binder: Vec<(SpIBinder, u64)>,
}

pub struct MiscSystem {
    start: Instant,
    hosts: Hosts,
    power: Mutex<PowerManagerCore>,
    alarm: Mutex<AlarmManagerCore>,
    clip: Mutex<ClipboardCore>,
    clips: Mutex<HashMap<u64, ClipData>>,
    /// the desktop's clipboard bridge (`crate::deskglue`): told when an app sets / clears the clip
    clip_observer: Mutex<Option<Arc<dyn ClipObserver>>>,
    /// told when a role's holders changed (`roles.state` of the desktop bridges)
    role_observer: Mutex<Option<Arc<dyn Fn(&str, &[String]) + Send + Sync>>>,
    /// `ClipboardService.grantUriLocked`: the reader of a clip may read the URIs in it (`crate::bridgeglue`: the documents of the files provider)
    clip_grant: Mutex<Option<Arc<dyn Fn(&ClipData, &str) + Send + Sync>>>,
    next_clip: Mutex<u64>,
    uimode: Mutex<UiModeCore>,
    locale: Mutex<LocaleCore>,
    thermal: Mutex<ThermalCore>,
    idle: Mutex<DeviceIdleCore>,
    user: Mutex<UserManagerCore>,
    job: Mutex<JobSchedulerCore>,
    role: Mutex<RoleManagerCore>,
    job_binder: Mutex<Option<Arc<dyn JobServiceBinder>>>,
    /// Consumer of the effects the cores emit for the host (broadcasts, screen, configuration...): `crate::effectglue`.
    effect_sink: Mutex<Option<Arc<dyn crate::effectglue::EffectSink>>>,
    job_services: Mutex<std::collections::BTreeMap<JobKey, SpIBinder>>,
    job_work: Mutex<HashMap<u64, JobWorkItem>>,
    next_work: Mutex<u64>,
    battery: Mutex<BatteryCore>,
    ids: Mutex<Ids>,
    weak: std::sync::Weak<MiscSystem>,
    /// Test seam: pretend every caller is `(uid, pid)`.
    pub identity_override: Arc<Mutex<Option<(i32, i32)>>>,
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

struct Death {
    sys: std::sync::Weak<MiscSystem>,
    id: u64,
    kind: Kind,
}
#[derive(Clone, Copy)]
enum Kind {
    WakeLock,
    AlarmListener,
    ClipListener,
    ThermalListener,
    RoleListener,
}
impl DeathRecipient for Death {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.sys.upgrade() {
            s.binder_died(self.kind, self.id);
        }
    }
}

/// CLOCK_BOOTTIME in milliseconds.
pub(crate) fn boottime_ms() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as i64 * 1000 + ts.tv_nsec as i64 / 1_000_000
}

pub(crate) fn jex(e: Exception) -> Status {
    match e.kind {
        ExceptionKind::Security => Status::security(e.message),
        ExceptionKind::IllegalArgument => Status::illegal_argument(e.message),
        ExceptionKind::NullPointer => Status::null_pointer(e.message),
        ExceptionKind::IllegalState => Status::illegal_state(e.message),
        ExceptionKind::UnsupportedOperation => Status::unsupported(e.message),
        ExceptionKind::ServiceSpecific(c) => Status::service_specific(c, e.message),
    }
}

impl MiscSystem {
    pub fn new(env: Arc<dyn MiscEnv>) -> Arc<MiscSystem> {
        let identity: Arc<Mutex<Option<(i32, i32)>>> = Arc::new(Mutex::new(None));
        Arc::new_cyclic(|w| MiscSystem {
            start: Instant::now(),
            hosts: Hosts(env, identity.clone()),
            power: Mutex::new({
                let mut cfg = PowerConfig::default();
                // The shell owns the screen: unless Android's screen policy is believed in full (`RB_DEVICE_SCREEN=full`: Dim/Off are forwarded),
                // its Dim/Off requests are dropped, so the stock 60 s `SCREEN_OFF_TIMEOUT` only made Android LIE (`isInteractive()` false, ACTION_SCREEN_OFF,
                // "blocked_screen_off" in apps) ~60 s after every sandbox start while the shell's screen was on and the user was using an app.
                if crate::devicehost::parse_screen_policy(std::env::var("RB_DEVICE_SCREEN").ok().as_deref()) != crate::devicehost::ScreenPolicy::Full {
                    cfg.screen_off_timeout_setting = 24 * 60 * 60 * 1000;
                }
                let mut p = PowerManagerCore::new(cfg, boottime_ms());
                p.set_system_ready(true);
                p
            }),
            alarm: Mutex::new(AlarmManagerCore::new(AlarmConstants::default())),
            clip: Mutex::new(ClipboardCore::new(ClipboardConfig::default())),
            clips: Mutex::new(HashMap::new()),
            clip_observer: Mutex::new(None),
            role_observer: Mutex::new(None),
            clip_grant: Mutex::new(None),
            next_clip: Mutex::new(1),
            uimode: Mutex::new(UiModeCore::new(UiModeConfig::default())),
            locale: Mutex::new(LocaleCore::new("en-US")),
            thermal: Mutex::new(ThermalCore::new()),
            idle: Mutex::new(DeviceIdleCore::new(IdleConfig::default())),
            job: Mutex::new({
                let mut j = JobSchedulerCore::new(JobConfig::default(), Box::new(MemJobStore::default()));
                // the Rubisco host is plugged in; the network constraint follows the default network of rbnet
                // (`wire_job_network`, called once the net system exists): none until then, like a device without a link
                j.set_network(0, 0, JobNet::None);
                j.set_charging(0, 0, true);
                j.set_battery_not_low(0, 0, true);
                j.set_storage_not_low(0, 0, true);
                j
            }),
            role: Mutex::new({
                let mut r = RoleManagerCore::new(RoleConfig { telephony: false });
                // the Rubisco shell is the HOME role holder (package name from the host: RB_HOME_PACKAGE)
                if let Some(home) = std::env::var("RB_HOME_PACKAGE").ok().filter(|v| !v.is_empty()) {
                    r.seed_holder("android.app.role.HOME", 0, &home);
                }
                // the default apps of the user (docs/core/desktop-bridges.md section 3): `roles.conf` / `roles.state`; `none` = nobody holds the role
                let (roles, bad) = rbdesk::roles::Roles::load(&rbdesk::roles::Roles::dir_from_env());
                for b in bad {
                    eprintln!("rbserver: roles: refused line {b:?}");
                }
                for (role, holder) in roles.all() {
                    match holder.package() {
                        Some(p) => r.seed_holder(&role, 0, &p),
                        None => r.seed_clear(&role, 0),
                    }
                }
                r
            }),
            job_binder: Mutex::new(None),
            effect_sink: Mutex::new(None),
            job_services: Mutex::new(Default::default()),
            job_work: Mutex::new(HashMap::new()),
            next_work: Mutex::new(1),
            user: Mutex::new({
                let mut u = UserManagerCore::new(UserConfig::default());
                u.start_system_user(0);
                u
            }),
            battery: Mutex::new(BatteryCore::new(BatteryConfig::default())),
            ids: Mutex::new(Ids { next: 1, ..Default::default() }),
            weak: w.clone(),
            identity_override: identity,
            log: Box::new(|m| eprintln!("rbserver: misc: {m}")),
        })
    }

    /// `SystemClock.elapsedRealtime()` (CLOCK_BOOTTIME): the clock apps compute alarm triggers (`ELAPSED_REALTIME`) and job windows in.
    /// It used to be the time since this service started: every `elapsedRealtime() + N` alarm then fired `uptime-at-start` late (oracle probe
    /// `alarm.delivery_set_window_fires`: the alarm never came within 20 s).
    pub fn now_ms(&self) -> i64 {
        let _ = &self.start;
        boottime_ms()
    }
    fn now(&self) -> Now {
        Now { elapsed: self.now_ms(), rtc: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }
    }
    fn caller(&self) -> MCaller {
        let (uid, pid) = self.identity_override.lock().unwrap().unwrap_or((rbbinder::calling_uid() as i32, rbbinder::calling_pid()));
        MCaller { uid, pid }
    }
    pub fn power(&self) -> std::sync::MutexGuard<'_, PowerManagerCore> {
        self.power.lock().unwrap()
    }
    /// A touch / key reached an app window (`userActivityFromNative`): keeps the power core's screen timeout from running while the user is
    /// using the phone (the input dispatcher's `PokeUserActivity` effect used to be dropped, so Android went to sleep under the user's finger).
    pub fn user_activity_from_input(&self, event_type: i32) {
        let now = self.now_ms();
        self.power.lock().unwrap().user_activity_from_input(now, event_type);
        self.pump();
    }
    pub fn thermal(&self) -> std::sync::MutexGuard<'_, ThermalCore> {
        self.thermal.lock().unwrap()
    }
    pub fn battery(&self) -> std::sync::MutexGuard<'_, BatteryCore> {
        self.battery.lock().unwrap()
    }
    pub fn uimode(&self) -> std::sync::MutexGuard<'_, UiModeCore> {
        self.uimode.lock().unwrap()
    }
    /// Plugs the consumer of the host-facing effects (see `crate::effectglue`); without one they are dropped.
    pub fn set_effect_sink(&self, sink: Arc<dyn crate::effectglue::EffectSink>) {
        *self.effect_sink.lock().unwrap() = Some(sink);
    }

    /// Stable id of a binder (identity), registered with a death link (`kind`) the first time.
    fn id_of(&self, b: &SpIBinder, kind: Option<Kind>) -> u64 {
        let mut ids = self.ids.lock().unwrap();
        if let Some((_, id)) = ids.by_binder.iter().find(|(x, _)| x.ptr_eq(b)) {
            return *id;
        }
        let id = ids.next;
        ids.next += 1;
        ids.by_binder.push((b.clone(), id));
        drop(ids);
        if let Some(kind) = kind {
            let _ = b.link_to_death(Arc::new(Death { sys: self.weak.clone(), id, kind }));
        }
        id
    }
    /// The id the cores use for this binder (registered without a death link).
    pub(crate) fn binder_id(&self, b: &SpIBinder) -> u64 {
        self.id_of(b, None)
    }
    pub(crate) fn binder_of(&self, id: u64) -> Option<SpIBinder> {
        self.ids.lock().unwrap().by_binder.iter().find(|(_, i)| *i == id).map(|(b, _)| b.clone())
    }
    fn forget(&self, id: u64) {
        self.ids.lock().unwrap().by_binder.retain(|(_, i)| *i != id);
    }

    fn binder_died(&self, kind: Kind, id: u64) {
        let now = self.now_ms();
        match kind {
            Kind::WakeLock => self.power.lock().unwrap().wake_lock_died(now, id),
            Kind::AlarmListener => {
                let n = self.now();
                self.alarm.lock().unwrap().remove(n, None, Some(id));
            }
            Kind::ClipListener => self.clip.lock().unwrap().listener_died(id),
            Kind::ThermalListener => {
                self.thermal.lock().unwrap().unregister_thermal_status_listener(id);
            }
            Kind::RoleListener => self.role.lock().unwrap().listener_died(id),
        }
        self.forget(id);
        self.pump();
    }

    /// Timer: ticks the cores (the integrator calls it every ~250 ms; [`MiscSystem::start`] spawns that thread).
    pub fn tick(&self) {
        let n = self.now();
        self.power.lock().unwrap().tick(n.elapsed);
        self.alarm.lock().unwrap().tick(&self.hosts, n);
        self.clip.lock().unwrap().tick(n.elapsed);
        self.job.lock().unwrap().tick(n.elapsed, n.rtc);
        self.pump();
    }

    pub fn start(self: &Arc<Self>) {
        let w = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("rbmisc-timer".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let Some(s) = w.upgrade() else { return };
                s.tick();
            })
            .ok();
    }

    /// Executes the effects the cores queued (outside their locks).
    pub fn pump(&self) {
        let alarm = self.alarm.lock().unwrap().take_effects();
        let mut host = crate::effectglue::HostEffects::default();
        for e in alarm {
            match e {
                AlarmEffect::Fire(f) => self.fire_alarm(f),
                AlarmEffect::ListenerTimeout { listener } => (self.log)(&format!("alarm listener {listener} timed out")),
                other => host.alarm.push(other),
            }
        }
        let clip = self.clip.lock().unwrap().take_effects();
        for e in clip {
            if let ClipboardEffect::Cleared { auto: true, .. } = &e {
                self.clip_changed(None, None);
            }
            if let ClipboardEffect::GrantClipUris { clip, target_package, .. } = &e {
                let (data, f) = (self.clips.lock().unwrap().get(clip).cloned(), self.clip_grant.lock().unwrap().clone());
                if let (Some(d), Some(f)) = (data, f) {
                    f(&d, target_package);
                }
            }
            if let ClipboardEffect::NotifyListener { listener, .. } = e {
                if let Some(b) = self.binder_of(listener) {
                    let mut d = Parcel::new();
                    d.write_interface_token("android.content.IOnPrimaryClipChangedListener");
                    let _ = b.transact(1, &d, FLAG_ONEWAY);
                }
            }
        }
        let role = self.role.lock().unwrap().take_effects();
        for e in role {
            match e {
                RoleEffect::CallbackResult { callback, success } => {
                    if let Some(b) = self.binder_of(callback) {
                        // RemoteCallback.sendResult(Bundle): `IRemoteCallback.sendResult` (oneway, code 1); RoleManager reads
                        // `result != null` as success
                        let mut d = Parcel::new();
                        d.write_interface_token("android.os.IRemoteCallback");
                        if success {
                            write_typed_object(&mut d, Some(&Bundle::new()));
                        } else {
                            d.write_i32(0);
                        }
                        let _ = b.transact(1, &d, FLAG_ONEWAY);
                        self.forget(callback);
                    }
                }
                RoleEffect::NotifyRoleHoldersChanged { listener, role, user_id } => {
                    if let Some(b) = self.binder_of(listener) {
                        let mut d = Parcel::new();
                        d.write_interface_token("android.app.role.IOnRoleHoldersChangedListener");
                        d.write_string16(Some(&role));
                        d.write_i32(user_id);
                        let _ = b.transact(1, &d, FLAG_ONEWAY);
                    }
                }
                RoleEffect::HoldersApplied { role, holders, .. } => {
                    // the package manager reads the BROWSER / HOME holders from the role core itself (`RoleSource`); the desktop bridges persist them
                    if let Some(o) = self.role_observer.lock().unwrap().clone() {
                        o(&role, &holders);
                    }
                }
            }
        }
        self.pump_jobs();
        // power / thermal / battery / uimode / idle / locale effects (and the alarm ones above) are the host's: the consumer
        // (`crate::effectglue`) sends the broadcasts, drives the screen and the configuration; without one they are dropped
        host.power = self.power.lock().unwrap().take_effects();
        host.thermal = self.thermal.lock().unwrap().take_effects();
        host.idle = self.idle.lock().unwrap().take_effects();
        host.battery = self.battery.lock().unwrap().take_effects();
        host.uimode = self.uimode.lock().unwrap().take_effects();
        host.locale = self.locale.lock().unwrap().take_effects();
        if !host.is_empty() {
            let sink = self.effect_sink.lock().unwrap().clone();
            if let Some(sink) = sink {
                sink.consume(host);
            }
        }
    }

    /// `AlarmManagerService.DeliveryTracker`: a `PendingIntent` is sent (`IIntentSender.send` with the alarm count in
    /// the fill-in intent), a listener gets `doAlarm(IAlarmCompleteListener)`.
    fn fire_alarm(&self, f: FiredAlarm) {
        match f.target {
            AlarmTarget::PendingIntent(id) => {
                let Some(b) = self.binder_of(id) else { return };
                let mut i = Intent::default();
                let mut ex = Bundle::new();
                ex.put(rbabi_intent::consts::EXTRA_ALARM_COUNT, Value::Int(f.count as i32));
                i.extras = Some(ex);
                let mut d = Parcel::new();
                d.write_interface_token("android.content.IIntentSender");
                d.write_i32(0); // code
                d.write_i32(1);
                i.write_to_parcel(&mut d); // intent: typed object
                d.write_string16(None); // resolvedType
                d.write_strong_binder(None); // whitelistToken
                d.write_strong_binder(None); // finishedReceiver
                d.write_string16(None); // requiredPermission
                d.write_i32(0); // options: null Bundle
                if let Err(e) = b.transact(1, &d, FLAG_ONEWAY) {
                    (self.log)(&format!("alarm send to {}: {e}", f.package));
                }
            }
            AlarmTarget::Listener(id) => {
                let Some(b) = self.binder_of(id) else { return };
                let w = self.weak.clone();
                let complete = SpIBinder::new_local(rbbinder::binder::FnService {
                    descriptor: "android.app.IAlarmCompleteListener".into(),
                    f: move |_c: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                        if let Some(s) = w.upgrade() {
                            let _ = d.enforce_interface("android.app.IAlarmCompleteListener");
                            let n = s.now();
                            let _ = n;
                            s.alarm.lock().unwrap().alarm_complete(id);
                        }
                        0
                    },
                });
                let mut d = Parcel::new();
                d.write_interface_token("android.app.IAlarmListener");
                d.write_strong_binder(Some(&complete));
                let _ = b.transact(1, &d, FLAG_ONEWAY);
            }
        }
    }

    pub fn set_clip_observer(&self, o: Arc<dyn ClipObserver>) {
        *self.clip_observer.lock().unwrap() = Some(o);
    }

    pub fn set_clip_grant(&self, f: Arc<dyn Fn(&ClipData, &str) + Send + Sync>) {
        *self.clip_grant.lock().unwrap() = Some(f);
    }

    pub fn set_role_observer(&self, o: Arc<dyn Fn(&str, &[String]) + Send + Sync>) {
        *self.role_observer.lock().unwrap() = Some(o);
    }

    fn clip_changed(&self, clip: Option<&ClipData>, source: Option<&str>) {
        let o = self.clip_observer.lock().unwrap().clone();
        if let Some(o) = o {
            o.changed(clip, source);
        }
    }

    /// A clip from the host (the clipboard bridge: another Wayland client copied): the primary clip, set as the system. Android readers
    /// are subject to the usual rules (focus, IME). The observer is NOT told: it is not an app's clip.
    pub fn set_clip_from_host(&self, clip: ClipData) -> Result<(), String> {
        let (c, now) = (MCaller { uid: 1000, pid: std::process::id() as i32 }, self.now_ms());
        let cref = self.put_clip(clip);
        let res = self.clip.lock().unwrap().set_primary_clip(&self.hosts, c, now, Some(cref), "android", 0, 0);
        self.pump();
        res.map_err(|e| e.message)
    }

    pub fn clear_clip_from_host(&self) {
        let (c, now) = (MCaller { uid: 1000, pid: std::process::id() as i32 }, self.now_ms());
        let _ = self.clip.lock().unwrap().clear_primary_clip(&self.hosts, c, now, "android", 0, 0);
        self.pump();
    }

    /// The host's light/dark choice (`crate::themeglue`): the same as `cmd uimode night yes|no` run as the system, so the global
    /// configuration's `UI_MODE_NIGHT_*` follows and every running app gets its configuration change (and `AppCompat` / WebView
    /// `prefers-color-scheme` / `Configuration.uiMode` read it). A no-op where the mode already is that.
    pub fn set_night_mode_from_host(&self, night: bool, resend: bool) {
        let c = MCaller { uid: 1000, pid: std::process::id() as i32 };
        let mode = if night { rbmisc::uimode::MODE_NIGHT_YES } else { rbmisc::uimode::MODE_NIGHT_NO };
        let r = {
            let mut u = self.uimode.lock().unwrap();
            let r = u.set_night_mode(&self.hosts, c, mode);
            if resend {
                u.resend_configuration();
            }
            r
        };
        match r {
            Ok(()) => self.pump(),
            Err(_) => (self.log)("set_night_mode_from_host refused"),
        }
    }

    /// The shell's "Default apps" choice: `Some(package)` makes it the holder of `role`, `None` clears the holders (the observer persists it).
    pub fn set_role_holder_from_host(&self, role: &str, package: Option<&str>) -> Result<(), String> {
        let c = MCaller { uid: 1000, pid: std::process::id() as i32 };
        let r = {
            let mut g = self.role.lock().unwrap();
            match package {
                Some(p) => g.add_role_holder_as_user(&self.hosts, c, role, p, 0, 0, None),
                None => g.clear_role_holders_as_user(&self.hosts, c, role, 0, 0, None),
            }
        };
        self.pump();
        r.map_err(|e| e.message)
    }

    pub fn role_available(&self, role: &str) -> bool {
        self.role.lock().unwrap().is_role_available(role)
    }

    /// The holders of a role (system view, no permission check).
    pub fn role_holders(&self, role: &str, user: i32) -> Vec<String> {
        let c = MCaller { uid: 1000, pid: std::process::id() as i32 };
        self.role.lock().unwrap().get_role_holders_as_user(&self.hosts, c, role, user).unwrap_or_default()
    }

    fn put_clip(&self, clip: ClipData) -> ClipRef {
        let id = {
            let mut n = self.next_clip.lock().unwrap();
            let v = *n;
            *n += 1;
            v
        };
        let mut desc = ClipDescription::new("", &[]);
        desc.label = clip.description.label.clone();
        desc.mime_types = clip.description.mime_types().to_vec();
        let r = ClipRef { id, description: desc, item_count: clip.items.len(), first_item_text_len: clip.items.first().and_then(|i| i.text.as_ref()).map(|t| t.chars().count()) };
        self.clips.lock().unwrap().insert(id, clip);
        r
    }

    fn clip_data(&self, r: &ClipRef) -> Option<ClipData> {
        self.clips.lock().unwrap().get(&r.id).cloned()
    }
}

// ================================================================================================================
// handlers
// ================================================================================================================

fn h<F>(sys: &Arc<MiscSystem>, f: F) -> Handler
where
    F: Fn(&Arc<MiscSystem>, &mut Args, &mut Parcel) -> R<()> + Send + Sync + 'static,
{
    let sys = sys.clone();
    Box::new(move |d, r| f(&sys, &mut Args(d), r))
}

/// `WorkSource.writeToParcel`: `mNum`, `int[] mUids`, `String[] mNames`, chains (`-1` or count + `writeParcelable` each).
/// The `IWakeLockCallback`s of the held wake locks (by lock id).
fn wake_callbacks() -> &'static Mutex<HashMap<u64, SpIBinder>> {
    static M: std::sync::OnceLock<Mutex<HashMap<u64, SpIBinder>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// `IWakeLockCallback.onStateChanged(boolean enabled)` (oneway, code 1).
fn wake_callback_state(cb: &SpIBinder, enabled: bool) {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IWakeLockCallback");
    d.write_bool(enabled);
    let _ = cb.transact(1, &d, rbbinder::FLAG_ONEWAY);
}

fn read_work_source(a: &mut Args) -> R<Option<WorkSource>> {
    if a.i32()? == 0 {
        return Ok(None); // null typed object
    }
    let num = a.i32()?.max(0) as usize;
    let uids = a.ints()?;
    let names = a.0.read_string_array().map_err(st)?.unwrap_or_default();
    let chains = a.i32()?;
    for _ in 0..chains.max(0) {
        // WorkChain: class name, int mSize, int[] uids, String[] tags
        let cls = a.string()?;
        if cls.is_some() {
            let _ = a.i32()?;
            let _ = a.ints()?;
            let _ = a.0.read_string_array().map_err(st)?;
        }
    }
    let n = num.min(uids.len());
    let mut ws = WorkSource::new(uids[..n].to_vec());
    for (i, nm) in names.into_iter().take(n).enumerate() {
        ws.names[i] = nm;
    }
    Ok(Some(ws))
}

fn read_clip(a: &mut Args) -> R<Option<ClipData>> {
    a.typed::<ClipData>()
}

fn power_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("acquireWakeLock", |s, a, r| {
        let lock = a.binder()?;
        let (flags, tag, pkg) = (a.i32()?, a.string()?, a.string()?);
        let ws = read_work_source(a)?;
        let history_tag = a.string()?;
        let display_id = a.i32()?;
        // Android 16: `in IWakeLockCallback callback` follows: told (`Notifier.onWakeLockAcquired` / `onWakeLockReleased`) when the lock is acquired and released
        let callback = a.binder().ok().flatten();
        let c = s.caller();
        let lock_id = lock.as_ref().map(|b| s.id_of(b, Some(Kind::WakeLock)));
        let mut req = AcquireRequest::new(lock_id.unwrap_or(0), flags, tag.as_deref().unwrap_or(""), pkg.as_deref().unwrap_or(""));
        req.lock = lock_id;
        req.tag = tag;
        req.package_name = pkg;
        req.work_source = ws;
        req.history_tag = history_tag;
        req.display_id = display_id;
        let now = s.now_ms();
        let res = s.power.lock().unwrap().acquire_wake_lock(&s.hosts, c, now, req);
        s.pump();
        res.map_err(jex)?;
        if let (Some(cb), Some(id)) = (callback, lock_id) {
            wake_callback_state(&cb, true);
            wake_callbacks().lock().unwrap().insert(id, cb);
        }
        r_void(r)
    });
    add!("acquireWakeLockWithUid", |s, a, r| {
        let lock = a.binder()?;
        let (flags, tag, pkg, uid_to_blame, display_id) = (a.i32()?, a.string()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        let lock_id = lock.as_ref().map(|b| s.id_of(b, Some(Kind::WakeLock)));
        let mut req = AcquireRequest::new(lock_id.unwrap_or(0), flags, tag.as_deref().unwrap_or(""), pkg.as_deref().unwrap_or(""));
        req.lock = lock_id;
        req.tag = tag;
        req.package_name = pkg;
        req.work_source = (uid_to_blame >= 0).then(|| WorkSource::new(vec![uid_to_blame]));
        req.display_id = display_id;
        let now = s.now_ms();
        let res = s.power.lock().unwrap().acquire_wake_lock(&s.hosts, c, now, req);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    for n in ["acquireWakeLockAsync", "releaseWakeLockAsync"] {
        let _ = n;
    }
    add!("releaseWakeLock", |s, a, r| {
        let (lock, flags) = (a.binder()?, a.i32()?);
        if let Some(b) = lock {
            let id = s.id_of(&b, None);
            let now = s.now_ms();
            s.power.lock().unwrap().release_wake_lock(now, id, flags);
            s.pump();
            if let Some(cb) = wake_callbacks().lock().unwrap().remove(&id) {
                wake_callback_state(&cb, false);
            }
        }
        r_void(r)
    });
    add!("updateWakeLockUids", |s, a, r| {
        let lock = a.binder()?;
        let uids = a.0.read_i32_array().map_err(st)?;
        if let Some(b) = lock {
            let id = s.id_of(&b, None);
            let now = s.now_ms();
            s.power.lock().unwrap().update_wake_lock_uids(now, id, uids.as_deref()).map_err(jex)?;
        }
        r_void(r)
    });
    add!("updateWakeLockWorkSource", |s, a, r| {
        let lock = a.binder()?;
        let ws = read_work_source(a)?;
        let tag = a.string()?;
        if let Some(b) = lock {
            let id = s.id_of(&b, None);
            let now = s.now_ms();
            s.power.lock().unwrap().update_wake_lock_work_source(now, id, ws, tag).map_err(jex)?;
        }
        r_void(r)
    });
    add!("isWakeLockLevelSupported", |s, a, r| {
        let level = a.i32()?;
        r_bool(r, s.power.lock().unwrap().is_wake_lock_level_supported(&s.hosts, level, 0))
    });
    add!("isWakeLockLevelSupportedWithDisplayId", |s, a, r| {
        let (level, d) = (a.i32()?, a.i32()?);
        r_bool(r, s.power.lock().unwrap().is_wake_lock_level_supported(&s.hosts, level, d))
    });
    add!("userActivity", |s, a, r| {
        let (display, time, event, flags) = (a.i32()?, a.i64()?, a.i32()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        s.power.lock().unwrap().user_activity(&s.hosts, c, now, display, time.min(now.max(0)), event, flags);
        s.pump();
        r_void(r)
    });
    add!("wakeUp", |s, a, r| {
        let (time, reason, details, op) = (a.i64()?, a.i32()?, a.string()?, a.string()?);
        let (c, now) = (s.caller(), s.now_ms());
        s.power.lock().unwrap().wake_up(&s.hosts, c, now, time, reason, details.as_deref(), op.as_deref()).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    add!("goToSleep", |s, a, r| {
        let (time, reason, flags) = (a.i64()?, a.i32()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        s.power.lock().unwrap().go_to_sleep(&s.hosts, c, now, time, reason, flags).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    add!("getBrightnessConstraint", |s, a, r| {
        let (_display, constraint) = (a.i32()?, a.i32()?);
        r.write_no_exception();
        r.write_f32(s.power.lock().unwrap().get_brightness_constraint(constraint));
        Ok(())
    });
    add!("isInteractive", |s, _, r| r_bool(r, s.power.lock().unwrap().is_interactive()));
    add!("isDisplayInteractive", |s, a, r| {
        let d = a.i32()?;
        r_bool(r, s.power.lock().unwrap().is_display_interactive(d))
    });
    add!("isPowerSaveMode", |s, _, r| r_bool(r, s.power.lock().unwrap().is_power_save_mode()));
    add!("isDeviceIdleMode", |s, _, r| r_bool(r, s.power.lock().unwrap().is_device_idle_mode()));
    add!("isLightDeviceIdleMode", |s, _, r| r_bool(r, s.power.lock().unwrap().is_light_device_idle_mode()));
    add!("isScreenBrightnessBoosted", |s, _, r| r_bool(r, s.power.lock().unwrap().is_screen_brightness_boosted()));
    add!("isBatterySaverSupported", |s, _, r| r_bool(r, s.power.lock().unwrap().is_battery_saver_supported()));
    add!("getPowerSaveState", |s, a, r| {
        let ty = a.i32()?;
        let ps = s.power.lock().unwrap().get_power_save_state(ty);
        r.write_no_exception();
        r.write_i32(1); // typed object
        r.write_i8(ps.battery_saver_enabled as i8);
        r.write_i8(ps.global_battery_saver_enabled as i8);
        r.write_i32(ps.location_mode);
        r.write_i32(0); // soundTriggerMode
        r.write_f32(ps.brightness_factor);
        Ok(())
    });
    add!("getLastShutdownReason", |s, _, r| r_i32(r, s.power.lock().unwrap().get_last_shutdown_reason()));
    add!("getLastSleepReason", |s, _, r| r_i32(r, s.power.lock().unwrap().last_sleep_reason()));
    add!("setStayOnSetting", |s, a, r| {
        let v = a.i32()?;
        let (c, now) = (s.caller(), s.now_ms());
        let can = s.hosts.0.has_permission(c.uid, c.pid, "android.permission.WRITE_SETTINGS");
        s.power.lock().unwrap().set_stay_on_setting(c, can, now, v);
        r_void(r)
    });
    add!("boostScreenBrightness", |s, a, r| {
        let t = a.i64()?;
        let (c, now) = (s.caller(), s.now_ms());
        s.power.lock().unwrap().boost_screen_brightness(&s.hosts, c, now, t).map_err(jex)?;
        r_void(r)
    });
    add!("isAmbientDisplayAvailable", |s, _, r| r_bool(r, s.power.lock().unwrap().is_ambient_display_available()));
    t
}

fn alarm_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("set", |s, a, r| {
        let pkg = a.str()?;
        let (ty, trigger, window, interval, flags) = (a.i32()?, a.i64()?, a.i64()?, a.i64()?, a.i32()?);
        // `in PendingIntent operation`: typed object holding the IIntentSender binder
        let operation = a.messenger()?; // same shape: [1][strong binder] or [0]
        let listener = a.binder()?;
        let tag = a.string()?;
        let ws = read_work_source(a)?;
        // `in AlarmManager.AlarmClockInfo alarmClock`: [1][long triggerTime][writeParcelable(PendingIntent)] or [0]
        let clock = if a.i32()? != 0 {
            let t = a.i64()?;
            let show = if a.string()?.is_some() { a.binder()? } else { None };
            Some((t, show))
        } else {
            None
        };
        let c = s.caller();
        let op_id = operation.as_ref().map(|b| s.id_of(b, None));
        let l_id = listener.as_ref().map(|b| s.id_of(b, Some(Kind::AlarmListener)));
        let req = SetRequest {
            calling_package: pkg,
            alarm_type: ty,
            trigger_at_time: trigger,
            window_length: window,
            interval,
            flags,
            operation: op_id,
            direct_receiver: l_id,
            listener_tag: tag,
            work_source: ws.map(|w| w.uids),
            alarm_clock: clock.map(|(t, show)| AlarmClockInfo { trigger_time: t, show_intent: show.as_ref().map(|b| s.id_of(b, None)).unwrap_or(0) }),
        };
        let now = s.now();
        let res = s.alarm.lock().unwrap().set(&s.hosts, c, now, req);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    add!("remove", |s, a, r| {
        let operation = a.messenger()?;
        let listener = a.binder()?;
        let op = operation.as_ref().map(|b| s.id_of(b, None));
        let l = listener.as_ref().map(|b| s.id_of(b, None));
        let now = s.now();
        s.alarm.lock().unwrap().remove(now, op, l);
        r_void(r)
    });
    add!("getNextAlarmClock", |s, a, r| {
        let user = a.i32()?;
        let info = s.alarm.lock().unwrap().get_next_alarm_clock(user);
        r.write_no_exception();
        match info {
            None => r.write_i32(0),
            Some(i) => {
                r.write_i32(1);
                r.write_i64(i.trigger_time);
                match s.binder_of(i.show_intent) {
                    Some(b) => {
                        r.write_string16(Some("android.app.PendingIntent"));
                        r.write_strong_binder(Some(&b));
                    }
                    None => r.write_string16(None),
                }
            }
        }
        Ok(())
    });
    add!("canScheduleExactAlarms", |s, a, r| {
        let pkg = a.str()?;
        let c = s.caller();
        r_bool(r, s.alarm.lock().unwrap().can_schedule_exact_alarms(&s.hosts, c, &pkg).map_err(jex)?)
    });
    add!("setTime", |s, a, r| {
        let m = a.i64()?;
        let c = s.caller();
        r_bool(r, s.alarm.lock().unwrap().set_time(&s.hosts, c, m).map_err(jex)?)
    });
    add!("setTimeZone", |s, a, r| {
        let z = a.str()?;
        let c = s.caller();
        s.alarm.lock().unwrap().set_time_zone(&s.hosts, c, &z).map_err(jex)?;
        r_void(r)
    });
    t
}

fn clipboard_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("setPrimaryClip", |s, a, r| {
        let clip = read_clip(a)?;
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        let observed = clip.clone();
        let cref = clip.map(|c| s.put_clip(c));
        let res = s.clip.lock().unwrap().set_primary_clip(&s.hosts, c, now, cref, &pkg, user, device);
        s.pump();
        res.map_err(jex)?;
        s.clip_changed(observed.as_ref(), Some(&pkg));
        r_void(r)
    });
    add!("clearPrimaryClip", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        s.clip.lock().unwrap().clear_primary_clip(&s.hosts, c, now, &pkg, user, device).map_err(jex)?;
        s.pump();
        s.clip_changed(None, Some(&pkg));
        r_void(r)
    });
    add!("getPrimaryClip", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        let got = s.clip.lock().unwrap().get_primary_clip(&s.hosts, c, now, &pkg, user, device).map_err(jex)?;
        s.pump();
        let data = got.and_then(|c| s.clip_data(&c));
        r_typed(r, data.as_ref())
    });
    add!("getPrimaryClipDescription", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        let d = s.clip.lock().unwrap().get_primary_clip_description(&s.hosts, c, &pkg, user, device).map_err(jex)?;
        let w = d.map(|d| {
            // the description of the stored clip: it has the extras (`EXTRA_IS_SENSITIVE`, classification...) the core does not model
            let stored = s.clip.lock().unwrap().primary_clip_id(user).and_then(|id| s.clips.lock().unwrap().get(&id).map(|c| c.description.clone()));
            let mut w = stored.unwrap_or_else(|| WClipDescription::new(d.label.as_deref(), &d.mime_types.iter().map(String::as_str).collect::<Vec<_>>()));
            w.label = d.label.clone();
            w.timestamp = d.timestamp;
            w
        });
        r_typed(r, w.as_ref())
    });
    add!("hasPrimaryClip", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.clip.lock().unwrap().has_primary_clip(&s.hosts, c, &pkg, user, device).map_err(jex)?)
    });
    add!("hasClipboardText", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.clip.lock().unwrap().has_clipboard_text(&s.hosts, c, &pkg, user, device).map_err(jex)?)
    });
    add!("getPrimaryClipSource", |s, a, r| {
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        let v = s.clip.lock().unwrap().get_primary_clip_source(&s.hosts, c, &pkg, user, device).map_err(jex)?;
        r_string(r, v.as_deref())
    });
    add!("addPrimaryClipChangedListener", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let (pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        let id = s.id_of(&l, Some(Kind::ClipListener));
        s.clip.lock().unwrap().add_primary_clip_changed_listener(&s.hosts, c, id, &pkg, user, device).map_err(jex)?;
        r_void(r)
    });
    add!("removePrimaryClipChangedListener", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let (_pkg, _tag, user, device) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let c = s.caller();
        let id = s.id_of(&l, None);
        s.clip.lock().unwrap().remove_primary_clip_changed_listener(&s.hosts, c, id, user, device).map_err(jex)?;
        r_void(r)
    });
    t
}

fn uimode_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("getCurrentModeType", |s, a, r| {
        let d = a.i32()?;
        r_i32(r, s.uimode.lock().unwrap().get_current_mode_type(d))
    });
    add!("getNightMode", |s, a, r| {
        let d = a.i32()?;
        r_i32(r, s.uimode.lock().unwrap().get_night_mode(d))
    });
    add!("setNightMode", |s, a, r| {
        let m = a.i32()?;
        let c = s.caller();
        s.uimode.lock().unwrap().set_night_mode(&s.hosts, c, m).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    add!("isNightModeLocked", |s, _, r| r_bool(r, s.uimode.lock().unwrap().is_night_mode_locked()));
    add!("isUiModeLocked", |s, _, r| r_bool(r, s.uimode.lock().unwrap().is_ui_mode_locked()));
    add!("setNightModeActivated", |s, a, r| {
        let on = a.bool()?;
        let c = s.caller();
        r_bool(r, s.uimode.lock().unwrap().set_night_mode_activated(&s.hosts, c, on))
    });
    add!("getNightModeCustomType", |s, _, r| {
        let c = s.caller();
        r_i32(r, s.uimode.lock().unwrap().get_night_mode_custom_type(&s.hosts, c).map_err(jex)?)
    });
    add!("getCustomNightModeStart", |s, _, r| r_i64(r, s.uimode.lock().unwrap().get_custom_night_mode_start()));
    add!("getCustomNightModeEnd", |s, _, r| r_i64(r, s.uimode.lock().unwrap().get_custom_night_mode_end()));
    add!("getContrast", |s, a, r| {
        let u = a.i32()?;
        r.write_no_exception();
        r.write_f32(s.uimode.lock().unwrap().get_contrast(u));
        Ok(())
    });
    add!("getForceInvertState", |s, a, r| {
        let u = a.i32()?;
        r_i32(r, s.uimode.lock().unwrap().get_force_invert_state(u))
    });
    t
}

fn thermal_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    t.push(("getCurrentThermalStatus", h(sys, |s, _, r| r_i32(r, s.thermal.lock().unwrap().get_current_thermal_status()))));
    t.push(("getThermalHeadroom", h(sys, |s, a, r| {
        let f = a.i32()?;
        r.write_no_exception();
        r.write_f32(s.thermal.lock().unwrap().get_thermal_headroom(f));
        Ok(())
    })));
    t.push(("registerThermalStatusListener", h(sys, |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let id = s.id_of(&l, Some(Kind::ThermalListener));
        r_bool(r, s.thermal.lock().unwrap().register_thermal_status_listener(id))
    })));
    t.push(("unregisterThermalStatusListener", h(sys, |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let id = s.id_of(&l, None);
        r_bool(r, s.thermal.lock().unwrap().unregister_thermal_status_listener(id))
    })));
    t
}

fn battery_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    // IBatteryPropertiesRegistrar.getProperty(int id, out BatteryProperty prop): int status, then the out parcelable
    t.push(("getProperty", h(sys, |s, a, r| {
        let id = a.i32()?;
        let c = s.caller();
        let (status, v) = s.battery.lock().unwrap().get_property(&s.hosts, MCaller { uid: c.uid, pid: c.pid }, id).map_err(jex)?;
        r.write_no_exception();
        r.write_i32(status);
        // `out BatteryProperty`: typed object, long mValueLong, String8 mValueString
        r.write_i32(1);
        match v {
            Some(BatteryPropertyValue::Long(l)) => {
                r.write_i64(l);
                r.write_string8(None);
            }
            Some(BatteryPropertyValue::Str(x)) => {
                r.write_i64(0);
                r.write_string8(Some(&x));
            }
            None => {
                r.write_i64(0);
                r.write_string8(None);
            }
        }
        Ok(())
    })));
    t
}

fn locale_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    // LocaleList.writeToParcel: writeString8(languageTags)
    let write_list = |r: &mut Parcel, tags: &str| {
        r.write_i32(1);
        r.write_string8(Some(tags));
    };
    t.push(("getSystemLocales", h(sys, move |s, _, r| {
        r.write_no_exception();
        write_list(r, s.locale.lock().unwrap().get_system_locales());
        Ok(())
    })));
    t.push(("getApplicationLocales", h(sys, move |s, a, r| {
        let (pkg, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        let tags = s.locale.lock().unwrap().get_application_locales(&s.hosts, c, Some(&pkg), user).map_err(jex)?;
        r.write_no_exception();
        write_list(r, &tags);
        Ok(())
    })));
    t.push(("setApplicationLocales", h(sys, |s, a, r| {
        let (pkg, user) = (a.str()?, a.i32()?);
        let tags = if a.i32()? != 0 { a.0.read_string8().map_err(st)? } else { None };
        let from_delegate = a.bool()?;
        let c = s.caller();
        s.locale.lock().unwrap().set_application_locales(&s.hosts, c, Some(&pkg), user, tags.as_deref(), from_delegate).map_err(jex)?;
        s.pump();
        r_void(r)
    })));
    t
}

fn idle_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    add!("addPowerSaveWhitelistApp", |s, a, r| {
        let n = a.str()?;
        let c = s.caller();
        s.idle.lock().unwrap().add_power_save_whitelist_app(&s.hosts, c, &n).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    add!("removePowerSaveWhitelistApp", |s, a, r| {
        let n = a.str()?;
        let c = s.caller();
        s.idle.lock().unwrap().remove_power_save_whitelist_app(&s.hosts, c, &n).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    add!("addPowerSaveWhitelistApps", |s, a, r| {
        let names = a.strings()?.unwrap_or_default();
        let c = s.caller();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        r_i32(r, s.idle.lock().unwrap().add_power_save_whitelist_apps(&s.hosts, c, &refs).map_err(jex)?)
    });
    add!("isPowerSaveWhitelistApp", |s, a, r| {
        let n = a.str()?;
        let c = s.caller();
        r_bool(r, s.idle.lock().unwrap().is_power_save_whitelist_app(&s.hosts, c, &n))
    });
    add!("isPowerSaveWhitelistExceptIdleApp", |s, a, r| {
        let n = a.str()?;
        let c = s.caller();
        r_bool(r, s.idle.lock().unwrap().is_power_save_whitelist_except_idle_app(&s.hosts, c, &n))
    });
    for (name, which) in [("getFullPowerWhitelist", 0), ("getUserPowerWhitelist", 1), ("getSystemPowerWhitelist", 2), ("getFullPowerWhitelistExceptIdle", 3)] {
        t.push((name, h(sys, move |s, _, r| {
            let c = s.caller();
            let g = s.idle.lock().unwrap();
            let v = match which {
                0 => g.get_full_power_whitelist(&s.hosts, c),
                1 => g.get_user_power_whitelist(&s.hosts, c),
                2 => g.get_system_power_whitelist(&s.hosts, c),
                _ => g.get_full_power_whitelist_except_idle(&s.hosts, c),
            };
            rbsvc_net::args::r_string_array(r, &v)
        })));
    }
    add!("addPowerSaveTempWhitelistApp", |s, a, r| {
        let (n, dur, user) = (a.str()?, a.i64()?, a.i32()?);
        let (c, now) = (s.caller(), s.now_ms());
        s.idle.lock().unwrap().add_power_save_temp_whitelist_app(&s.hosts, c, now, &n, dur, user).map_err(jex)?;
        s.pump();
        r_void(r)
    });
    t
}


/// `UserProperties.writeToParcel` for a full user with the `UserProperties.Builder` defaults (every property present, so
/// the client getters never fall back to `mDefaultProperties` and throw): long propertiesPresent, int showInLauncher (WITH_PARENT 0),
/// bool startWithParent, int showInSettings (0), int showInQuietMode (PAUSED 0), int showInSharingSurfaces (SEPARATE 1),
/// int inheritDevicePolicy (NO 0), bool useParentsContacts, bool updateCrossProfileIntentFiltersOnOTA,
/// int crossProfileIntentFilterAccessControl (ALL 0), int crossProfileIntentResolutionStrategy (DEFAULT 0), bool mediaSharedWithParent,
/// bool credentialShareableWithParent, bool authAlwaysRequiredToDisableQuietMode, bool allowStoppingUserWithDelayedLocking,
/// bool deleteAppWithParent, bool alwaysVisible, int crossProfileContentSharingStrategy (NO_DELEGATION 0), int profileApiVisibility (0),
/// bool itemsRestrictedOnHomeScreen.
pub fn write_user_properties(p: &mut Parcel) {
    p.write_i64((1i64 << 19) - 1);
    for v in [0, 0, 0, 0, 1, 0] {
        // showInLauncher, startWithParent, showInSettings, showInQuietMode, showInSharingSurfaces, inheritDevicePolicy
        p.write_i32(v);
    }
    for v in [0, 0, 0, 0] {
        // useParentsContacts, updateOnOTA, filterAccessControl, intentResolutionStrategy
        p.write_i32(v);
    }
    for v in [0, 0, 0, 0, 0, 0, 0, 0, 0] {
        // mediaShared, credentialShareable, authAlwaysRequired, allowStopping, deleteAppWithParent, alwaysVisible,
        // contentSharingStrategy, profileApiVisibility, itemsRestrictedOnHomeScreen
        p.write_i32(v);
    }
}

fn to_wire_user(u: &CoreUser) -> rbabi_am::UserInfo {
    rbabi_am::UserInfo {
        id: u.id,
        name: u.name.clone(),
        icon_path: u.icon_path.clone(),
        flags: u.flags,
        user_type: Some(u.user_type.clone()),
        serial_number: u.serial_number,
        creation_time: u.creation_time,
        last_logged_in_time: u.last_logged_in_time,
        last_logged_in_fingerprint: u.last_logged_in_fingerprint.clone(),
        partial: u.partial,
        pre_created: u.pre_created,
        profile_group_id: u.profile_group_id,
        guest_to_remove: u.guest_to_remove,
        restricted_profile_parent_id: u.restricted_profile_parent_id,
        profile_badge: u.profile_badge,
    }
}

fn user_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    macro_rules! bool_by_id {
        ($name:expr, $m:ident) => {
            add!($name, |s, a, r| {
                let id = a.i32()?;
                let c = s.caller();
                r_bool(r, s.user.lock().unwrap().$m(&s.hosts, c, id).map_err(jex)?)
            });
        };
    }
    bool_by_id!("isUserRunning", is_user_running);
    bool_by_id!("isUserUnlocked", is_user_unlocked);
    bool_by_id!("isUserUnlockingOrUnlocked", is_user_unlocking_or_unlocked);
    bool_by_id!("isUserForeground", is_user_foreground);
    bool_by_id!("isUserVisible", is_user_visible);
    bool_by_id!("isAdminUser", is_admin_user);
    bool_by_id!("isDemoUser", is_demo_user);
    add!("getUsers", |s, a, r| {
        // Android 16 QPR2: getUsers(boolean excludeDying) (the 3-bool form is the older/SDK-wrapper one: UserManager.getUsers)
        let dying = a.bool()?;
        let c = s.caller();
        let v = s.user.lock().unwrap().get_users(&s.hosts, c, dying).map_err(jex)?;
        r_typed_list(r, &v.iter().map(to_wire_user).collect::<Vec<_>>())
    });
    add!("getUserInfo", |s, a, r| {
        let id = a.i32()?;
        let c = s.caller();
        let v = s.user.lock().unwrap().get_user_info(&s.hosts, c, id).map_err(jex)?;
        r_typed(r, v.as_ref().map(to_wire_user).as_ref())
    });
    add!("getPrimaryUser", |s, _, r| {
        let c = s.caller();
        let v = s.user.lock().unwrap().get_primary_user(&s.hosts, c).map_err(jex)?;
        r_typed(r, v.as_ref().map(to_wire_user).as_ref())
    });
    add!("getProfiles", |s, a, r| {
        let (id, en) = (a.i32()?, a.bool()?);
        let c = s.caller();
        let v = s.user.lock().unwrap().get_profiles(&s.hosts, c, id, en).map_err(jex)?;
        r_typed_list(r, &v.iter().map(to_wire_user).collect::<Vec<_>>())
    });
    add!("getProfileIds", |s, a, r| {
        let (id, en) = (a.i32()?, a.bool()?);
        let c = s.caller();
        let v = s.user.lock().unwrap().get_profile_ids(&s.hosts, c, id, en).map_err(jex)?;
        rbsvc_net::args::r_ints(r, &v)
    });
    add!("getProfileType", |s, a, r| {
        let id = a.i32()?;
        let c = s.caller();
        let v = s.user.lock().unwrap().get_profile_type(&s.hosts, c, id).map_err(jex)?;
        r_string(r, Some(&v))
    });
    add!("getProfileParentId", |s, a, r| {
        let id = a.i32()?;
        r_i32(r, s.user.lock().unwrap().get_profile_parent_id(id))
    });
    add!("getUserSerialNumber", |s, a, r| {
        let id = a.i32()?;
        r_i32(r, s.user.lock().unwrap().get_user_serial_number(id))
    });
    add!("getUserHandle", |s, a, r| {
        let n = a.i32()?;
        r_i32(r, s.user.lock().unwrap().get_user_handle(n))
    });
    add!("getMainUserId", |s, _, r| r_i32(r, s.user.lock().unwrap().get_main_user_id()));
    add!("isMainUser", |s, a, r| {
        let id = a.i32()?;
        r_bool(r, s.user.lock().unwrap().is_main_user(id))
    });
    add!("isRestricted", |s, a, r| {
        let id = a.i32()?;
        r_bool(r, s.user.lock().unwrap().is_restricted(id))
    });
    add!("isQuietModeEnabled", |s, a, r| {
        let id = a.i32()?;
        r_bool(r, s.user.lock().unwrap().is_quiet_mode_enabled(id))
    });
    add!("isUserOfType", |s, a, r| {
        let (id, ty) = (a.i32()?, a.str()?);
        r_bool(r, s.user.lock().unwrap().is_user_of_type(id, &ty))
    });
    add!("isHeadlessSystemUserMode", |_, _, r| r_bool(r, false));
    add!("hasUserRestriction", |s, a, r| {
        let (key, id) = (a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.user.lock().unwrap().has_user_restriction(&s.hosts, c, &key, id).map_err(jex)?)
    });
    add!("hasUserRestrictionOnAnyUser", |s, a, r| {
        let key = a.str()?;
        r_bool(r, s.user.lock().unwrap().has_user_restriction_on_any_user(&key))
    });
    add!("getUserRestrictions", |s, a, r| {
        let id = a.i32()?;
        let c = s.caller();
        let v = s.user.lock().unwrap().get_user_restrictions(&s.hosts, c, id).map_err(jex)?;
        let mut b = Bundle::new();
        for k in v.enabled_keys() {
            b.put(k, Value::Boolean(true));
        }
        r_typed(r, Some(&b))
    });
    add!("getUserPropertiesCopy", |s, a, r| {
        // UserManagerService.getUserPropertiesCopy: checkQueryOrInteractPermissionIfCallerInOtherProfileGroup, then
        // the properties, and IllegalArgumentException for a missing/partial user: NEVER null (UserManager.getUserProperties
        // is @NonNull: documentsui NPEs on a null). It used to go through get_user_info, which needs QUERY_USERS even for the
        // caller's own user, and the denial was swallowed as null.
        let id = a.i32()?;
        let c = s.caller();
        {
            let u = s.user.lock().unwrap();
            if id != c.user_id() && !u.is_same_profile_group(&s.hosts, c, c.user_id(), id).map_err(jex)? {
                // another profile group: QUERY_USERS / MANAGE_USERS / CREATE_USERS (INTERACT_ACROSS_USERS also passes in the real one)
                if !s.hosts.has_permission(c.uid, c.pid, "android.permission.INTERACT_ACROSS_USERS") {
                    u.get_user_info(&s.hosts, c, id).map_err(jex)?;
                }
            }
            if !u.user_exists(id) {
                return Err(Status::illegal_argument(format!("Cannot access properties for user {id}")));
            }
        }
        r.write_no_exception();
        r.write_i32(1);
        write_user_properties(r);
        Ok(())
    });
    t
}


// ================================================================================================================
// jobs
// ================================================================================================================

/// Binds a `JobService` (`JobServiceContext.executeRunnableJob`: `bindServiceAsUser`) and gives back its `IJobService`
/// binder; `done(None)` = the bind failed. `AmJobBinder` is the activity-manager implementation.
pub trait JobServiceBinder: Send + Sync {
    fn bind(&self, package: &str, class: &str, user_id: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>);
    fn unbind(&self, package: &str, class: &str, user_id: i32);
}

/// `IJobCallback` of one running job (a local binder handed to the app in `JobParameters`).
struct JobCallback {
    sys: std::sync::Weak<MiscSystem>,
    key: JobKey,
}

impl rbbinder::Remotable for JobCallback {
    fn descriptor(&self) -> String {
        "android.app.job.IJobCallback".into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if !data.enforce_interface("android.app.job.IJobCallback") {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let Some(s) = self.sys.upgrade() else { return rbbinder::status::DEAD_OBJECT };
        let n = s.now();
        let key = &self.key;
        let mut a = Args(data);
        let res: R<()> = (|| {
            if !oneway {
                reply.write_no_exception();
            }
            match code {
                3 => {
                    let (_id, ongoing) = (a.i32()?, a.bool()?);
                    (s.log)(&format!("job {}/{} acknowledgeStartMessage ongoing={ongoing}", key.job_id, key.uid));
                    s.job.lock().unwrap().acknowledge_start(n.elapsed, n.rtc, key, ongoing);
                }
                4 => {
                    let (_id, resched) = (a.i32()?, a.bool()?);
                    s.job.lock().unwrap().acknowledge_stop(n.elapsed, n.rtc, key, resched);
                }
                5 => {
                    let _id = a.i32()?;
                    let got = s.job.lock().unwrap().callback_dequeue_work(n.elapsed, n.rtc, key);
                    let item = got.and_then(|(wid, opaque)| s.job_work.lock().unwrap().get(&opaque).cloned().map(|mut w| {
                        w.work_id = wid;
                        w.delivery_count = 1;
                        w
                    }));
                    write_typed_object(reply, item.as_ref());
                }
                6 => {
                    let (_id, wid) = (a.i32()?, a.i32()?);
                    let active = s.job.lock().unwrap().callback_complete_work(key, wid);
                    reply.write_bool(active);
                }
                7 => {
                    let (_id, resched) = (a.i32()?, a.bool()?);
                    (s.log)(&format!("job {}/{} jobFinished reschedule={resched}", key.job_id, key.uid));
                    s.job.lock().unwrap().job_finished(n.elapsed, n.rtc, key, resched);
                }
                8 => {
                    let _id = a.i32()?;
                    s.job.lock().unwrap().handle_abandoned_job(key);
                }
                _ => {} // transferred-bytes acks, estimates, notifications: accepted
            }
            Ok(())
        })();
        s.pump_jobs();
        match res {
            Ok(()) => rbbinder::status::OK,
            Err(e) => e.into_reply(reply, oneway),
        }
    }
}

fn job_to_core(w: &WireJob) -> CoreJob {
    let mut j = CoreJob::new(w.id, JComponent::new(w.service.package_name(), w.service.class_name()));
    let nt = network_type(w.network_request.as_ref());
    j.required_network = if nt == 0 { None } else { Some(nt) };
    j.requires_charging = w.constraint_flags & 1 != 0;
    j.requires_battery_not_low = w.constraint_flags & 2 != 0;
    j.requires_device_idle = w.constraint_flags & 4 != 0;
    j.requires_storage_not_low = w.constraint_flags & 8 != 0;
    j.trigger_content_uris = w.trigger_content_uris.iter().map(|(u, f)| TriggerContentUri { uri: u.to_string(), flags: *f }).collect();
    j.trigger_content_update_delay = w.trigger_content_update_delay;
    j.trigger_content_max_delay = w.trigger_content_max_delay;
    j.min_latency_millis = w.min_latency_millis;
    j.max_execution_delay_millis = w.max_execution_delay_millis;
    j.interval_millis = w.interval_millis;
    j.flex_millis = w.flex_millis;
    j.is_periodic = w.is_periodic;
    j.has_early_constraint = w.has_early_constraint;
    j.has_late_constraint = w.has_late_constraint;
    j.initial_backoff_millis = w.initial_backoff_millis;
    j.backoff_policy = w.backoff_policy;
    j.backoff_policy_set = w.initial_backoff_millis != 30_000 || w.backoff_policy != 1;
    j.is_persisted = w.is_persisted;
    j.flags = w.flags;
    j.priority = w.priority;
    j.bias = w.bias;
    j.network_download_bytes = w.network_download_bytes;
    j.network_upload_bytes = w.network_upload_bytes;
    j.minimum_network_chunk_bytes = w.minimum_network_chunk_bytes;
    j.has_clip_data = w.clip_data.is_some();
    j.has_transient_extras = w.transient_extras.as_ref().is_some_and(|b| !b.is_empty());
    j.debug_tags = w.debug_tags.clone();
    j.opaque = w.raw.clone();
    j
}

fn wire_of(core: &CoreJob) -> Option<WireJob> {
    WireJob::read_from_parcel(&mut Parcel::from_bytes(core.opaque.clone())).ok()
}

impl MiscSystem {
    /// Plugs the `JobService` binder (`AmJobBinder` in the server; none = every bind fails and jobs back off).
    pub fn set_job_binder(&self, b: Arc<dyn JobServiceBinder>) {
        *self.job_binder.lock().unwrap() = Some(b);
    }

    /// The job scheduler's connectivity constraint from the current default network (`NetSystem::watch_default_network`).
    pub fn job_set_network_caps(&self, n: rbmisc::job::JobNetwork) {
        let t = self.now();
        self.job.lock().unwrap().set_network_caps(t.elapsed, t.rtc, n);
        self.pump_jobs();
    }

    /// Host inputs of the job constraints.
    pub fn job_set_network(&self, s: JobNet) {
        let n = self.now();
        self.job.lock().unwrap().set_network(n.elapsed, n.rtc, s);
        self.pump_jobs();
    }
    pub fn job_set_charging(&self, v: bool) {
        let n = self.now();
        self.job.lock().unwrap().set_charging(n.elapsed, n.rtc, v);
        self.pump_jobs();
    }
    /// `deviceidle.xml` content: the packages of the user power-save allowlist (what `IdleEffect::Persist` asks to save).
    pub fn user_power_whitelist(&self) -> Vec<String> {
        self.idle.lock().unwrap().get_user_power_whitelist(&self.hosts, MCaller { uid: 1000, pid: 0 })
    }
    /// Boot: the system allowlists of the image's sysconfig (`allow-in-power-save`, `allow-in-power-save-except-idle`).
    pub fn seed_power_whitelist(&self, full: &[String], except_idle: &[String]) {
        let f: Vec<&str> = full.iter().map(String::as_str).collect();
        let e: Vec<&str> = except_idle.iter().map(String::as_str).collect();
        self.idle.lock().unwrap().seed_system(&self.hosts, &f, &e);
        self.pump();
    }
    /// Boot: re-adds the persisted user allowlist (unknown packages are skipped by the core, like `readConfigFileLocked`).
    pub fn restore_user_power_whitelist(&self, names: &[String]) {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let _ = self.idle.lock().unwrap().add_power_save_whitelist_apps(&self.hosts, MCaller { uid: 1000, pid: 0 }, &refs);
        self.pump();
    }
    pub fn job_set_battery_not_low(&self, v: bool) {
        let n = self.now();
        self.job.lock().unwrap().set_battery_not_low(n.elapsed, n.rtc, v);
        self.pump_jobs();
    }
    pub fn job_count(&self) -> usize {
        self.job.lock().unwrap().job_count()
    }

    /// Executes the job core's effects: bind, `startJob` / `stopJob` through `IJobService`, unbind.
    pub fn pump_jobs(&self) {
        loop {
            let effects = self.job.lock().unwrap().take_effects();
            if effects.is_empty() {
                return;
            }
            for e in effects {
                match e {
                    JobEffect::BindJobService { key, component } => self.job_bind(key, component),
                    JobEffect::StartJob { key, params, .. } => self.job_call(&key, 1, Some(params), 0),
                    JobEffect::StopJob { key, stop_reason, .. } => self.job_call(&key, 2, None, stop_reason),
                    JobEffect::UnbindJobService { component } => {
                        let b = self.job_binder.lock().unwrap().clone();
                        if let Some(b) = b {
                            b.unbind(&component.package, &component.class, 0);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn job_bind(&self, key: JobKey, component: JComponent) {
        let binder = self.job_binder.lock().unwrap().clone();
        let w = self.weak.clone();
        let user = key.uid / 100_000;
        let done: Box<dyn FnOnce(Option<SpIBinder>) + Send> = Box::new(move |b| {
            let Some(s) = w.upgrade() else { return };
            let n = s.now();
            match b {
                Some(b) => {
                    s.job_services.lock().unwrap().insert(key.clone(), b);
                    s.job.lock().unwrap().service_connected(n.elapsed, &key);
                }
                None => s.job.lock().unwrap().service_bind_failed(n.elapsed, n.rtc, &key),
            }
            s.pump_jobs();
        });
        match binder {
            Some(b) => b.bind(&component.package, &component.class, user, done),
            None => done(None),
        }
    }

    /// `IJobService.startJob` (code 1) / `stopJob` (code 2), oneway.
    fn job_call(&self, key: &JobKey, code: u32, start: Option<CoreParams>, stop_reason: i32) {
        let Some(svc) = self.job_services.lock().unwrap().get(key).cloned() else { return };
        let c = MCaller { uid: key.uid, pid: 0 };
        // ONE lock for both lookups: the guard of a `self.job.lock()` temporary lives to the end of its statement, so an `or_else` closure
        // that locked again (the old code, for every job that was no longer pending: StopJob, a started job) deadlocked the std Mutex on
        // itself and, with it, every later job / power / binder-death call (the intermittent "am launch never returns", docs/SYSTEM.md F35)
        let wire = {
            let mut core = self.job.lock().unwrap();
            let pending = core.get_pending_job(c, key.namespace.as_deref(), key.job_id).ok().flatten();
            pending.or_else(|| core.get_started_jobs().into_iter().find(|j| j.id == key.job_id))
        }
        .and_then(|j| wire_of(&j));
        let cb = SpIBinder::new_local(JobCallback { sys: self.weak.clone(), key: key.clone() });
        let params = WireParams {
            job_id: key.job_id,
            namespace: key.namespace.clone(),
            extras: wire.as_ref().and_then(|w| w.extras.clone()),
            transient_extras: wire.as_ref().and_then(|w| w.transient_extras.clone()),
            clip_data: wire.as_ref().and_then(|w| w.clip_data.clone()),
            callback: Some(cb),
            override_deadline_expired: start.as_ref().is_some_and(|p| p.override_deadline_expired),
            is_expedited: start.as_ref().is_some_and(|p| p.is_expedited),
            is_user_initiated: start.as_ref().is_some_and(|p| p.is_user_initiated),
            triggered_content_uris: start.as_ref().map(|p| p.triggered_content_uris.iter().map(|u| rbabi_intent::Uri::parse(u)).collect()).unwrap_or_default(),
            triggered_content_authorities: start.as_ref().map(|p| p.triggered_content_uris.iter().filter_map(|u| rbabi_intent::Uri::parse(u).authority()).collect()).unwrap_or_default(),
            network: None,
            stop_reason: if code == 2 { stop_reason } else { 0 },
            internal_stop_reason: -1,
            debug_stop_reason: None,
        };
        let mut d = Parcel::new();
        d.write_interface_token("android.app.job.IJobService");
        d.write_i32(1);
        params.write_to_parcel(&mut d);
        if let Err(e) = svc.transact(code, &d, FLAG_ONEWAY) {
            (self.log)(&format!("IJobService call {code} for {key:?}: {e}"));
        }
    }
}

fn job_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    fn read_job(a: &mut Args) -> R<CoreJob> {
        let w = a.typed::<WireJob>()?.ok_or_else(|| Status::null_pointer("job"))?;
        Ok(job_to_core(&w))
    }
    add!("schedule", |s, a, r| {
        let ns = a.string()?;
        let job = read_job(a)?;
        let (c, n) = (s.caller(), s.now());
        let res = s.job.lock().unwrap().schedule(&s.hosts, c, n.elapsed, n.rtc, ns.as_deref(), job);
        s.pump_jobs();
        r_i32(r, res.map_err(jex)?)
    });
    add!("enqueue", |s, a, r| {
        let ns = a.string()?;
        let job = read_job(a)?;
        let work = a.typed::<JobWorkItem>()?.ok_or_else(|| Status::null_pointer("work"))?;
        let wid = {
            let mut n = s.next_work.lock().unwrap();
            let v = *n;
            *n += 1;
            v
        };
        s.job_work.lock().unwrap().insert(wid, work);
        let (c, n) = (s.caller(), s.now());
        let res = s.job.lock().unwrap().enqueue(&s.hosts, c, n.elapsed, n.rtc, ns.as_deref(), job, Some(wid));
        s.pump_jobs();
        r_i32(r, res.map_err(jex)?)
    });
    add!("scheduleAsPackage", |s, a, r| {
        let ns = a.string()?;
        let job = read_job(a)?;
        let (pkg, user, tag) = (a.string()?, a.i32()?, a.string()?);
        let (c, n) = (s.caller(), s.now());
        let res = s.job.lock().unwrap().schedule_as_package(&s.hosts, c, n.elapsed, n.rtc, ns.as_deref(), job, pkg.as_deref(), user, tag.as_deref());
        s.pump_jobs();
        r_i32(r, res.map_err(jex)?)
    });
    add!("cancel", |s, a, r| {
        let (ns, id) = (a.string()?, a.i32()?);
        let (c, n) = (s.caller(), s.now());
        s.job.lock().unwrap().cancel(c, n.elapsed, n.rtc, ns.as_deref(), id).map_err(jex)?;
        s.pump_jobs();
        r_void(r)
    });
    add!("cancelAll", |s, _, r| {
        let (c, n) = (s.caller(), s.now());
        s.job.lock().unwrap().cancel_all(c, n.elapsed, n.rtc);
        s.pump_jobs();
        r_void(r)
    });
    add!("cancelAllInNamespace", |s, a, r| {
        let ns = a.string()?;
        let (c, n) = (s.caller(), s.now());
        s.job.lock().unwrap().cancel_all_in_namespace(c, n.elapsed, n.rtc, ns.as_deref()).map_err(jex)?;
        s.pump_jobs();
        r_void(r)
    });
    add!("getAllPendingJobs", |s, _, r| {
        let c = s.caller();
        let m = s.job.lock().unwrap().get_all_pending_jobs(c);
        // Map<String, ParceledListSlice<JobInfo>>: int count, then String key + typed ParceledListSlice per entry
        r.write_no_exception();
        r.write_i32(m.len() as i32);
        for (ns, jobs) in m {
            r.write_string16(ns.as_deref());
            r.write_i32(1);
            rbabi_intent::ParceledListSlice::from_items(jobs.iter().filter_map(wire_of).collect::<Vec<_>>()).write_inline(r);
        }
        Ok(())
    });
    add!("getAllPendingJobsInNamespace", |s, a, r| {
        let ns = a.string()?;
        let c = s.caller();
        let v = s.job.lock().unwrap().get_all_pending_jobs_in_namespace(c, ns.as_deref()).map_err(jex)?;
        r.write_no_exception();
        r.write_i32(1);
        rbabi_intent::ParceledListSlice::from_items(v.iter().filter_map(wire_of).collect::<Vec<_>>()).write_inline(r);
        Ok(())
    });
    add!("getPendingJob", |s, a, r| {
        let (ns, id) = (a.string()?, a.i32()?);
        let c = s.caller();
        let v = s.job.lock().unwrap().get_pending_job(c, ns.as_deref(), id).map_err(jex)?;
        r_typed(r, v.as_ref().and_then(wire_of).as_ref())
    });
    add!("getPendingJobReason", |s, a, r| {
        let (ns, id) = (a.string()?, a.i32()?);
        let (c, n) = (s.caller(), s.now());
        let v = s.job.lock().unwrap().get_pending_job_reasons(c, n.elapsed, ns.as_deref(), id).map_err(jex)?;
        r_i32(r, v.first().copied().unwrap_or(0))
    });
    add!("getPendingJobReasons", |s, a, r| {
        let (ns, id) = (a.string()?, a.i32()?);
        let (c, n) = (s.caller(), s.now());
        let v = s.job.lock().unwrap().get_pending_job_reasons(c, n.elapsed, ns.as_deref(), id).map_err(jex)?;
        rbsvc_net::args::r_ints(r, &v)
    });
    t
}

/// `JobServiceBinder` over the activity manager (`rbsvc_am::Core::bind_service_as_system`).
pub struct AmJobBinder {
    pub am: Arc<rbsvc_am::Core>,
    conns: Mutex<HashMap<(String, String), SpIBinder>>,
}

impl AmJobBinder {
    pub fn new(am: Arc<rbsvc_am::Core>) -> Arc<AmJobBinder> {
        Arc::new(AmJobBinder { am, conns: Mutex::new(HashMap::new()) })
    }
}

impl JobServiceBinder for AmJobBinder {
    fn bind(&self, package: &str, class: &str, user_id: i32, done: Box<dyn FnOnce(Option<SpIBinder>) + Send>) {
        // `IServiceConnection.connected(in ComponentName name, IBinder service, boolean dead)` (oneway, code 1)
        let slot: Arc<Mutex<Option<Box<dyn FnOnce(Option<SpIBinder>) + Send>>>> = Arc::new(Mutex::new(Some(done)));
        let s2 = slot.clone();
        let conn = SpIBinder::new_local(rbbinder::binder::FnService {
            descriptor: "android.app.IServiceConnection".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                if code == 1 && d.enforce_interface("android.app.IServiceConnection") {
                    let _ = d.read_i32();
                    let _ = rbabi_intent::ComponentName::read_from_parcel(d);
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
        let (package, class) = (package.to_string(), class.to_string());
        std::thread::spawn(move || {
            for _ in 0..70 {
                let mut intent = Intent::with_action("android.app.job.JobService");
                intent.set_component(Some(rbabi_intent::ComponentName::new(&package, &class)));
                match am.bind_service_as_system(intent, None, &conn, 1 /* BIND_AUTO_CREATE */, "android", user_id) {
                    Ok(1) => return, // `connected` arrives through `conn`
                    Ok(rbsvc_am::ops::BIND_SYSTEM_RETRY) => std::thread::sleep(std::time::Duration::from_millis(250)),
                    _ => break,
                }
            }
            if let Some(cb) = slot.lock().unwrap().take() {
                cb(None);
            }
        });
    }

    fn unbind(&self, package: &str, class: &str, user_id: i32) {
        if let Some(c) = self.conns.lock().unwrap().remove(&(package.to_string(), class.to_string())) {
            self.am.unbind_service(&c);
        }
        // the bind started the service to get its process up: stop it again
        let mut intent = Intent::with_action("android.app.job.JobService");
        intent.set_component(Some(rbabi_intent::ComponentName::new(package, class)));
        let who = rbsvc_am::ops::Caller { pid: std::process::id() as i32, uid: 1000 };
        let _ = self.am.stop_service(None, intent, None, user_id, who);
    }
}

pub fn set_job_binder(b: Arc<dyn JobServiceBinder>) {
    system().set_job_binder(b);
}


fn role_handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Handler)> {
    let mut t: Vec<(&'static str, Handler)> = Vec::new();
    macro_rules! add {
        ($name:expr, $f:expr) => {
            t.push(($name, h(sys, $f)));
        };
    }
    /// `in RemoteCallback`: typed object holding one binder
    fn cb(s: &MiscSystem, a: &mut Args) -> R<Option<u64>> {
        Ok(a.messenger()?.map(|b| s.id_of(&b, None)))
    }
    add!("isRoleAvailableAsUser", |s, a, r| {
        let (role, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_role_available_as_user(&s.hosts, c, &role, user).map_err(jex)?)
    });
    add!("isRoleHeldAsUser", |s, a, r| {
        let (role, pkg, user) = (a.str()?, a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_role_held_as_user(&s.hosts, c, &role, &pkg, user).map_err(jex)?)
    });
    add!("getRoleHoldersAsUser", |s, a, r| {
        let (role, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        let v = s.role.lock().unwrap().get_role_holders_as_user(&s.hosts, c, &role, user).map_err(jex)?;
        rbsvc_net::args::r_strings(r, &v)
    });
    add!("addRoleHolderAsUser", |s, a, r| {
        let (role, pkg, flags, user) = (a.str()?, a.str()?, a.i32()?, a.i32()?);
        let callback = cb(s, a)?;
        let c = s.caller();
        let res = s.role.lock().unwrap().add_role_holder_as_user(&s.hosts, c, &role, &pkg, flags, user, callback);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    add!("removeRoleHolderAsUser", |s, a, r| {
        let (role, pkg, flags, user) = (a.str()?, a.str()?, a.i32()?, a.i32()?);
        let callback = cb(s, a)?;
        let c = s.caller();
        let res = s.role.lock().unwrap().remove_role_holder_as_user(&s.hosts, c, &role, &pkg, flags, user, callback);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    add!("clearRoleHoldersAsUser", |s, a, r| {
        let (role, flags, user) = (a.str()?, a.i32()?, a.i32()?);
        let callback = cb(s, a)?;
        let c = s.caller();
        let res = s.role.lock().unwrap().clear_role_holders_as_user(&s.hosts, c, &role, flags, user, callback);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    add!("getDefaultApplicationAsUser", |s, a, r| {
        let (role, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        let v = s.role.lock().unwrap().get_default_application_as_user(&s.hosts, c, &role, user).map_err(jex)?;
        r_string(r, v.as_deref())
    });
    add!("setDefaultApplicationAsUser", |s, a, r| {
        let (role, pkg, flags, user) = (a.str()?, a.string()?, a.i32()?, a.i32()?);
        let callback = cb(s, a)?;
        let c = s.caller();
        let res = s.role.lock().unwrap().set_default_application_as_user(&s.hosts, c, &role, pkg.as_deref(), flags, user, callback);
        s.pump();
        res.map_err(jex)?;
        r_void(r)
    });
    add!("addOnRoleHoldersChangedListenerAsUser", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let user = a.i32()?;
        let c = s.caller();
        let id = s.id_of(&l, Some(Kind::RoleListener));
        s.role.lock().unwrap().add_on_role_holders_changed_listener_as_user(&s.hosts, c, id, user).map_err(jex)?;
        r_void(r)
    });
    add!("removeOnRoleHoldersChangedListenerAsUser", |s, a, r| {
        let l = a.binder()?.ok_or_else(|| Status::null_pointer("listener"))?;
        let user = a.i32()?;
        let c = s.caller();
        let id = s.id_of(&l, None);
        s.role.lock().unwrap().remove_on_role_holders_changed_listener_as_user(&s.hosts, c, id, user).map_err(jex)?;
        r_void(r)
    });
    add!("getBrowserRoleHolder", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller();
        let v = s.role.lock().unwrap().get_browser_role_holder(&s.hosts, c, user).map_err(jex)?;
        r_string(r, v.as_deref())
    });
    add!("getSmsRoleHolder", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller();
        let v = s.role.lock().unwrap().get_sms_role_holder(&s.hosts, c, user).map_err(jex)?;
        r_string(r, v.as_deref())
    });
    add!("getEmergencyRoleHolder", |s, a, r| {
        let user = a.i32()?;
        let c = s.caller();
        let v = s.role.lock().unwrap().get_emergency_role_holder(&s.hosts, c, user).map_err(jex)?;
        r_string(r, v.as_deref())
    });
    add!("isRoleVisibleAsUser", |s, a, r| {
        let (role, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_role_visible_as_user(&s.hosts, c, &role, user).map_err(jex)?)
    });
    add!("isApplicationVisibleForRoleAsUser", |s, a, r| {
        let (role, pkg, user) = (a.str()?, a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_application_visible_for_role_as_user(&s.hosts, c, &role, &pkg, user).map_err(jex)?)
    });
    add!("getHeldRolesFromControllerAsUser", |s, a, r| {
        let (pkg, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        let v = s.role.lock().unwrap().get_held_roles_from_controller_as_user(&s.hosts, c, &pkg, user).map_err(jex)?;
        rbsvc_net::args::r_strings(r, &v)
    });
    add!("isRoleFallbackEnabledAsUser", |s, a, r| {
        let (role, user) = (a.str()?, a.i32()?);
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_role_fallback_enabled_as_user(&s.hosts, c, &role, user).map_err(jex)?)
    });
    add!("isBypassingRoleQualification", |s, _, r| {
        let c = s.caller();
        r_bool(r, s.role.lock().unwrap().is_bypassing_role_qualification(&s.hosts, c).map_err(jex)?)
    });
    t
}

impl MiscSystem {
    /// Host input: seed / replace a role holder (e.g. HOME = the Rubisco shell package).
    pub fn seed_role_holder(&self, role: &str, user_id: i32, package: &str) {
        self.role.lock().unwrap().seed_holder(role, user_id, package);
    }
}

/// The handler tables by service name (`power`, `alarm`, `clipboard`, `uimode`, `thermalservice`, `batteryproperties`,
/// `locale`).
pub fn handlers(sys: &Arc<MiscSystem>) -> Vec<(&'static str, Vec<(&'static str, Handler)>)> {
    vec![
        ("power", power_handlers(sys)),
        ("alarm", alarm_handlers(sys)),
        ("clipboard", clipboard_handlers(sys)),
        ("uimode", uimode_handlers(sys)),
        ("thermalservice", thermal_handlers(sys)),
        ("batteryproperties", battery_handlers(sys)),
        ("locale", locale_handlers(sys)),
        ("deviceidle", idle_handlers(sys)),
        ("user", user_handlers(sys)),
        ("jobscheduler", job_handlers(sys)),
        ("role", role_handlers(sys)),
        ("batterystats", vec![("isCharging", h(sys, |s, _, r| r_bool(r, s.battery.lock().unwrap().is_charging())))]),
    ]
}

// ================================================================================================================
// faces
// ================================================================================================================

fn ret_bool(v: bool) -> Handler {
    Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_bool(v);
        Ok(())
    })
}
fn ret_int(v: i32) -> Handler {
    Box::new(move |_d, r| {
        r.write_no_exception();
        r.write_i32(v);
        Ok(())
    })
}

fn system() -> Arc<MiscSystem> {
    SYSTEM
        .get_or_init(|| {
            let s = MiscSystem::new(ENV.get().cloned().unwrap_or_else(|| Arc::new(DefaultMiscEnv)));
            s.start();
            s
        })
        .clone()
}

pub fn build(t: &'static ServiceTable, log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::from_rbmisc(t, log.clone());
    let sys = system();
    if let Some((_, table)) = handlers(&sys).into_iter().find(|(n, _)| *n == t.service_name) {
        for (name, h) in table {
            if t.method(name).is_some() {
                f = f.handle(name, h);
            }
        }
    }
    match t.service_name {
        "power" => {
            // oneway variants of the wake lock calls share the handlers above
            for (alias, orig) in [("acquireWakeLockAsync", "acquireWakeLock"), ("releaseWakeLockAsync", "releaseWakeLock"), ("updateWakeLockUidsAsync", "updateWakeLockUids")] {
                if t.method(alias).is_some() {
                    if let Some((_, table)) = handlers(&sys).into_iter().find(|(n, _)| *n == "power") {
                        if let Some((_, h)) = table.into_iter().find(|(n, _)| *n == orig) {
                            f = f.handle(alias, h);
                        }
                    }
                }
            }
            for (n, h) in [("setPowerBoost", crate::miscface::ret_void_h()), ("setPowerMode", crate::miscface::ret_void_h())] {
                if t.method(n).is_some() {
                    f = f.handle(n, h);
                }
            }
        }
        "statusbar" => f = crate::statusbarface::apply(f, t),
        "user" => {
            // not in the core's list: the one process user
            for (n, h) in [("getProcessUserId", ret_int(0))] {
                if t.method(n).is_some() {
                    f = f.handle(n, h);
                }
            }
        }
        _ => {}
    }
    f
}

fn ret_void_h() -> Handler {
    Box::new(|_d, r| {
        r.write_no_exception();
        Ok(())
    })
}

/// Services without an `rbmisc` table that real system apps call at startup.
pub fn extra_faces(log: &Arc<TraceLog>) -> Vec<TableFace> {
    // `android.os.ISystemConfig` (SystemConfigService: what `SystemConfig` read from /etc/sysconfig, for SettingsProvider...)
    let rows: [(&str, &str); 9] = [
        ("getDisabledUntilUsedPreinstalledCarrierApps", "List<String>"),
        ("getDisabledUntilUsedPreinstalledCarrierAssociatedApps", "Map"),
        ("getDisabledUntilUsedPreinstalledCarrierAssociatedAppEntries", "Map"),
        ("getSystemPermissionUids", "int[]"),
        ("getEnabledComponentOverrides", "List<ComponentName>"),
        ("getDefaultVrComponents", "List<ComponentName>"),
        ("getPreventUserDisablePackages", "List<String>"),
        ("getEnhancedConfirmationTrustedPackages", "List<SignedPackageParcel>"),
        ("getEnhancedConfirmationTrustedInstallers", "List<SignedPackageParcel>"),
    ];
    let mut f = TableFace::new("system_config", "android.os.ISystemConfig", log.clone());
    for (i, (n, r)) in rows.iter().enumerate() {
        f = f.method(i as u32 + 1, n, r, false, None);
    }
    vec![f]
}
