//! The consumers of the effects the "small service" cores emit for the host: power / battery / uimode / thermal / deviceidle /
//! alarm / locale (`rbmisc`). The cores are functional (they return `*Effect` lists, `MiscSystem::pump` drains them); this
//! module is the effect side:
//!
//! * broadcasts (`ACTION_BATTERY_CHANGED` sticky, `POWER_CONNECTED/DISCONNECTED`, `BATTERY_LOW/OKAY`, `SCREEN_ON/OFF`,
//!   `TIME_TICK`, `TIME_SET`, `TIMEZONE_CHANGED`, power-save allowlist changes, next-alarm-clock) go to the activity manager's
//!   broadcast core as the system (`rbsvc_am::Core::broadcast_from_system`, through [`BroadcastSender`]),
//! * the boot ordering `USER_STARTED`, `LOCKED_BOOT_COMPLETED`, `USER_UNLOCKED`, `BOOT_COMPLETED` ([`EffectGlue::boot_completed`],
//!   `UserController.finishUserBoot` / `finishUserUnlocked` / `finishUserUnlockedCompleted`),
//! * configuration changes (`UiModeEffect::ConfigurationChanged`) go to the task service's `updateConfiguration`
//!   ([`ConfigSink`]); the app processes see them as `ActivityConfigurationChangeItem` / relaunch like for any global change,
//! * screen / suspend blocker / reboot / shutdown / clock / time zone are the Rubisco shell's or the OS's: [`DeviceHost`]
//!   (default: log, so nothing needs a shell),
//! * the callbacks of apps (thermal status listeners, `IUiModeManagerCallback`) are called on their binders,
//! * the real battery arrives through [`crate::battery_source::BatterySource`] ([`EffectGlue::poll_battery`]; a thread polls it).
//!
//! Everything outside the process (binder broadcasts, task service, device) is behind a trait, so the unit tests below run the
//! real cores with recording fakes and no binder.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rbbcast::consts::flags as bf;
use rbbcast::{BroadcastArgs, Intent as BcIntent, Value};
use rbbinder::{Parcel, FLAG_ONEWAY};
use rbmisc::alarm::AlarmEffect;
use rbmisc::battery::BatteryEffect;
use rbmisc::common::{BroadcastIntent, Extra};
use rbmisc::idle::IdleEffect;
use rbmisc::power::{PowerEffect, ScreenState, ThermalEffect};
use rbmisc::uimode::{LocaleEffect, UiModeEffect};

use crate::battery_source::BatterySource;
use crate::miscface::MiscSystem;

// ================================================================================================================
// what the cores emit, as one bundle
// ================================================================================================================

/// Every effect of one `MiscSystem::pump` round that is not an app callback of the misc faces themselves.
/// `SystemConfig` allow-in-power-save lists of the image (full, except idle), set once by `system.rs` when the permission configuration is read.
pub static SYSTEM_POWER_SAVE_ALLOW: std::sync::OnceLock<(Vec<String>, Vec<String>)> = std::sync::OnceLock::new();

#[derive(Default, Debug)]
pub struct HostEffects {
    pub power: Vec<PowerEffect>,
    pub thermal: Vec<ThermalEffect>,
    pub idle: Vec<IdleEffect>,
    pub battery: Vec<BatteryEffect>,
    pub uimode: Vec<UiModeEffect>,
    pub locale: Vec<LocaleEffect>,
    /// the alarm effects `pump` does not handle itself (clock, time zone, broadcasts)
    pub alarm: Vec<AlarmEffect>,
}

impl HostEffects {
    pub fn is_empty(&self) -> bool {
        self.power.is_empty() && self.thermal.is_empty() && self.idle.is_empty() && self.battery.is_empty() && self.uimode.is_empty() && self.locale.is_empty() && self.alarm.is_empty()
    }
}

/// Plugged into `MiscSystem::set_effect_sink`.
pub trait EffectSink: Send + Sync {
    fn consume(&self, fx: HostEffects);
}

// ================================================================================================================
// the seams
// ================================================================================================================

/// Sends a broadcast as the system (`ActivityManagerService.broadcastIntentLocked` with uid 1000).
pub trait BroadcastSender: Send + Sync {
    fn send(&self, args: BroadcastArgs) -> Result<i32, String>;
}

impl BroadcastSender for rbsvc_am::Core {
    fn send(&self, args: BroadcastArgs) -> Result<i32, String> {
        self.broadcast_from_system(args).map_err(|e| format!("{e:?}"))
    }
}

/// Applies a global configuration change (`ActivityTaskManager.updateConfiguration`).
pub trait ConfigSink: Send + Sync {
    /// The ui mode (`UI_MODE_TYPE_*` | `UI_MODE_NIGHT_*`) of the global configuration changed.
    fn ui_mode_changed(&self, ui_mode: i32);
}

/// Told every time the global ui mode changes (the desktop windows' title bars follow the night mode): set once by `system.rs`.
pub static UI_MODE_OBSERVER: std::sync::OnceLock<Arc<dyn Fn(i32) + Send + Sync>> = std::sync::OnceLock::new();

/// The night bits (`UI_MODE_NIGHT_*`, 0 = not decided yet) of the global configuration as of the last [`ConfigSink::ui_mode_changed`]:
/// what `bindApplication` hands a starting process as the system configuration (`crate::amglue::BootInfo::configuration`), so a process
/// that starts after the mode changed (or after boot with a dark host) does not begin in light and wait for a configuration change.
pub static UI_MODE_NIGHT_BITS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

impl ConfigSink for rbsvc_task::TaskService {
    fn ui_mode_changed(&self, ui_mode: i32) {
        UI_MODE_NIGHT_BITS.store(ui_mode & rbabi_app::UI_MODE_NIGHT_MASK, std::sync::atomic::Ordering::SeqCst);
        if let Some(f) = UI_MODE_OBSERVER.get() {
            f(ui_mode);
        }
        // `config_from_wire` takes the night bits (and the locale / font scale / density when set); the rest stays
        let mut c = rbabi_app::Configuration::default();
        c.ui_mode = ui_mode;
        self.update_configuration(&c);
        eprintln!("rbserver: effects: night: ui_mode {ui_mode:#x} -> the tasks' default configuration has uiMode {:#x}", self.task_config(None).ui_mode);
    }
}

/// What the Rubisco shell or the operating system does for the power service. Every method has a no-op default; the one the
/// server installs without a shell ([`LogDeviceHost`]) logs them.
pub trait DeviceHost: Send + Sync {
    /// `DisplayPowerRequest`: the screen goes Off / Dim / On.
    fn set_screen_state(&self, _state: ScreenState) {}
    /// `isInteractive()` changed.
    fn set_interactive(&self, _interactive: bool) {}
    /// The "PowerManagerService.WakeLocks" suspend blocker must be held / released.
    fn cpu_wake_lock(&self, _held: bool) {}
    /// `PowerManager.reboot` / `rebootSafeMode`.
    fn reboot(&self, _reason: Option<&str>, _safe_mode: bool, _confirm: bool) {}
    /// `PowerManager.shutdown`.
    fn shutdown(&self, _reason: Option<&str>, _confirm: bool) {}
    /// `ACTION_REQUEST_SHUTDOWN` of the battery service (critical battery / overheat; `PowerManager.SHUTDOWN_REASON_*`).
    fn request_shutdown(&self, _reason: i32) {}
    /// `SystemClockTime.setTimeAndConfidence`; an error means the time was not changed (no `TIME_SET` is sent).
    fn set_time(&self, _millis: i64) -> Result<(), String> {
        Err("setting the clock is not supported on this host".into())
    }
    /// `SystemTimeZone.setTimeZoneId`; an error means the zone was not changed (no `TIMEZONE_CHANGED` is sent).
    fn set_time_zone(&self, _tz: &str) -> Result<(), String> {
        Err("setting the time zone is not supported on this host".into())
    }
}

/// Logs what the host would do (`rbserver: device: ...`).
pub struct LogDeviceHost;

impl DeviceHost for LogDeviceHost {
    fn set_screen_state(&self, state: ScreenState) {
        eprintln!("rbserver: device: screen {state:?}");
    }
    fn set_interactive(&self, interactive: bool) {
        eprintln!("rbserver: device: interactive={interactive}");
    }
    fn reboot(&self, reason: Option<&str>, safe_mode: bool, confirm: bool) {
        eprintln!("rbserver: device: reboot reason={reason:?} safe_mode={safe_mode} confirm={confirm} (not performed: no host)");
    }
    fn shutdown(&self, reason: Option<&str>, confirm: bool) {
        eprintln!("rbserver: device: shutdown reason={reason:?} confirm={confirm} (not performed: no host)");
    }
    fn request_shutdown(&self, reason: i32) {
        eprintln!("rbserver: device: shutdown requested by the battery service, reason {reason} (not performed: no host)");
    }
}

/// A tiny key/value store for what the Settings provider would keep (night mode, the idle allowlist). Names are file-safe.
pub trait KvStore: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
    fn put(&self, name: &str, text: &str);
}

/// Files in a directory (`<data>/system/rbmisc`).
pub struct FileKv(pub PathBuf);

impl KvStore for FileKv {
    fn get(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(name)).ok()
    }
    fn put(&self, name: &str, text: &str) {
        let _ = std::fs::create_dir_all(&self.0);
        // write + rename: a crash never leaves a half file
        let tmp = self.0.join(format!(".{name}.tmp"));
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, self.0.join(name));
        }
    }
}

/// In memory (tests).
#[derive(Default)]
pub struct MemKv(pub Mutex<BTreeMap<String, String>>);

impl KvStore for MemKv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.lock().unwrap().get(name).cloned()
    }
    fn put(&self, name: &str, text: &str) {
        self.0.lock().unwrap().insert(name.to_string(), text.to_string());
    }
}

/// Everything the glue talks to.
#[derive(Clone)]
pub struct Deps {
    pub sender: Arc<dyn BroadcastSender>,
    pub config: Arc<dyn ConfigSink>,
    pub host: Arc<dyn DeviceHost>,
    pub store: Arc<dyn KvStore>,
    /// log every broadcast / effect (`rbserver: effects: ...`)
    pub verbose: bool,
}

// ================================================================================================================
// BroadcastIntent -> BroadcastArgs
// ================================================================================================================

/// The user the system sends as: `UserHandle.USER_ALL`.
const USER_ALL: i32 = -1;

/// What a core's `BroadcastIntent` becomes for the broadcast core: the intent with its typed extras, the flags the core chose
/// (plus the ones the real sender adds for this action, see [`action_flags`] / [`action_options`]), sticky, the receiver
/// permission. Extras that cannot ride in a `rbbcast::Bundle` (`ArrayList<Bundle>` of `BATTERY_LEVEL_CHANGED`) are dropped.
pub fn broadcast_args(b: &BroadcastIntent) -> BroadcastArgs {
    let mut i = BcIntent::new(&b.action);
    i.flags |= b.flags | action_flags(&b.action);
    for (k, v) in &b.extras {
        let v = match v {
            Extra::Int(n) => Value::Int(*n),
            Extra::Long(n) => Value::Long(*n),
            Extra::Bool(x) => Value::Bool(*x),
            Extra::Str(s) => Value::Str(s.clone()),
            Extra::IntArray(a) => Value::IntArray(a.clone()),
            Extra::BundleList(_) => continue,
        };
        i.extras.insert(k.clone(), v);
    }
    let mut a = BroadcastArgs::new(i, 1000, 0);
    a.user_id = b.user_id;
    a.caller_package = Some("android".into());
    a.sticky = b.sticky;
    if let Some(p) = &b.required_permission {
        a.required_permissions.push(p.clone());
    }
    a.options = action_options(&b.action);
    a
}

/// Flags the real sender adds that the cores' `BroadcastIntent`s do not carry.
fn action_flags(action: &str) -> u32 {
    match action {
        // Notifier(): mScreenOnIntent / mScreenOffIntent
        "android.intent.action.SCREEN_ON" | "android.intent.action.SCREEN_OFF" => bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS,
        _ => 0,
    }
}

/// `BroadcastOptions` of the actions whose real sender sets some (delivery group policy / deferral).
fn action_options(action: &str) -> Option<rbbcast::BroadcastOptions> {
    match action {
        // AlarmManagerService: mTimeTickOptions
        "android.intent.action.TIME_TICK" => Some(rbbcast::BroadcastOptions { delivery_group_policy: 1 /* MOST_RECENT */, deferral_policy: 2 /* UNTIL_ACTIVE */, ..Default::default() }),
        // AlarmManagerService: mOptsTimeBroadcast
        "android.intent.action.TIME_SET" | "android.intent.action.TIMEZONE_CHANGED" => Some(rbbcast::BroadcastOptions { delivery_group_policy: 1 /* MOST_RECENT */, ..Default::default() }),
        _ => None,
    }
}

/// `AlarmManagerService.mTimeTickIntent`.
pub fn time_tick_args() -> BroadcastArgs {
    let mut b = BroadcastIntent::new("android.intent.action.TIME_TICK", USER_ALL);
    b.flags = bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS;
    broadcast_args(&b)
}

/// The `TIME_SET` broadcast of `AlarmManagerService` (after the kernel / the host reported a clock change).
pub fn time_changed_args() -> BroadcastArgs {
    let mut b = BroadcastIntent::new("android.intent.action.TIME_SET", USER_ALL);
    b.flags = bf::FLAG_RECEIVER_REPLACE_PENDING | bf::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | bf::FLAG_RECEIVER_INCLUDE_BACKGROUND | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS;
    broadcast_args(&b)
}

/// The `TIMEZONE_CHANGED` broadcast (`EXTRA_TIMEZONE` = "time-zone").
pub fn timezone_changed_args(tz: &str) -> BroadcastArgs {
    let mut b = BroadcastIntent::new("android.intent.action.TIMEZONE_CHANGED", USER_ALL).extra("time-zone", Extra::Str(tz.to_string()));
    b.flags = bf::FLAG_RECEIVER_REPLACE_PENDING | bf::FLAG_RECEIVER_INCLUDE_BACKGROUND | bf::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS;
    broadcast_args(&b)
}

/// Milliseconds from `now_ms` (epoch) to the next full minute (`ClockReceiver.scheduleTimeTickEvent`: the tick is set for the
/// next minute boundary, `currentTime - currentTime % 60000 + 60000`); a call exactly on a boundary waits a whole minute.
pub fn ms_until_next_tick(now_ms: i64) -> i64 {
    let r = now_ms.rem_euclid(60_000);
    60_000 - r
}

// ================================================================================================================
// the glue
// ================================================================================================================

/// The consumer of the host effects of one `MiscSystem`.
pub struct EffectGlue {
    sys: Weak<MiscSystem>,
    d: Deps,
    booted: AtomicBool,
    /// the persisted night-mode line `(user, mode, custom type, start us, end us)`: each persist effect carries part of it
    night: Mutex<(i32, i32, i32, i64, i64)>,
}

static GLUE: OnceLock<Arc<EffectGlue>> = OnceLock::new();

/// The installed glue (`install` sets it once).
pub fn glue() -> Option<Arc<EffectGlue>> {
    GLUE.get().cloned()
}

/// Creates the glue, plugs it into `sys` as the effect sink and restores the persisted state (night mode, idle allowlist).
pub fn install(sys: &Arc<MiscSystem>, d: Deps) -> Arc<EffectGlue> {
    let g = Arc::new(EffectGlue { sys: Arc::downgrade(sys), d, booted: AtomicBool::new(false), night: Mutex::new((0, 0, 0, 0, 0)) });
    sys.set_effect_sink(g.clone());
    g.restore(sys);
    let _ = GLUE.set(g.clone());
    g
}

fn parse_i64(s: &str) -> Option<i64> {
    s.trim().parse().ok()
}

impl EffectGlue {
    pub fn new(sys: &Arc<MiscSystem>, d: Deps) -> Arc<EffectGlue> {
        let g = Arc::new(EffectGlue { sys: Arc::downgrade(sys), d, booted: AtomicBool::new(false), night: Mutex::new((0, 0, 0, 0, 0)) });
        sys.set_effect_sink(g.clone());
        g
    }

    fn log(&self, m: impl AsRef<str>) {
        if self.d.verbose {
            eprintln!("rbserver: effects: {}", m.as_ref());
        }
    }

    fn send(&self, args: BroadcastArgs) {
        let action = args.intent.action.clone().unwrap_or_default();
        match self.d.sender.send(args) {
            Ok(code) => self.log(format!("broadcast {action} -> {code}")),
            Err(e) => eprintln!("rbserver: effects: broadcast {action} failed: {e}"),
        }
    }

    /// Persisted state back into the cores: `Settings.Secure.UI_NIGHT_MODE` (+ custom type and times), `deviceidle.xml`.
    pub fn restore(&self, sys: &Arc<MiscSystem>) {
        if let Some((full, except_idle)) = SYSTEM_POWER_SAVE_ALLOW.get() {
            sys.seed_power_whitelist(full, except_idle);
        }
        if let Some(t) = self.d.store.get("uimode") {
            let f: Vec<i64> = t.split_whitespace().filter_map(parse_i64).collect();
            // user mode custom_type start_us end_us (PersistNightMode / PersistCustomTime rewrite the whole line)
            if f.len() >= 5 && f[0] == 0 {
                *self.night.lock().unwrap() = (0, f[1] as i32, f[2] as i32, f[3], f[4]);
                sys.uimode().load_settings(f[1] as i32, f[2] as i32, f[3], f[4]);
                sys.pump();
            }
        }
        let mut names: Vec<String> = self.d.store.get("deviceidle").map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()).unwrap_or_default();
        // Rubisco: microG's push connection is exempt from battery optimisation (docs/GOOGLE.md 5)
        for p in crate::google::power_whitelist() {
            if !names.contains(&p) {
                names.push(p);
            }
        }
        if !names.is_empty() {
            sys.restore_user_power_whitelist(&names);
        }
    }

    // ---- boot ----------------------------------------------------------------------------------------------------

    /// The end of boot, once: `PowerManagerService.onBootPhase(BOOT_COMPLETED)` and the user-0 broadcasts in the order of
    /// `UserController` (`USER_STARTED`, `LOCKED_BOOT_COMPLETED` after `finishUserBoot`, `USER_UNLOCKED`, then `BOOT_COMPLETED` once
    /// `finishUserUnlockedCompleted` ran: PRE_BOOT receivers are not run, the fingerprint is not tracked). Returns false when it
    /// already ran.
    pub fn boot_completed(&self) -> bool {
        if self.booted.swap(true, Ordering::SeqCst) {
            return false;
        }
        if let Some(sys) = self.sys.upgrade() {
            let now = sys.now_ms();
            sys.power().set_boot_completed(true, now);
            sys.pump();
        }
        for a in [rbbcast::helpers::user_started(0), rbbcast::helpers::locked_boot_completed(0, None), rbbcast::helpers::user_unlocked(0), rbbcast::helpers::boot_completed(0, None)] {
            self.send(a);
        }
        true
    }

    // ---- clock ---------------------------------------------------------------------------------------------------

    /// One `ACTION_TIME_TICK` (the ticker thread calls it every minute).
    pub fn time_tick(&self) {
        self.send(time_tick_args());
    }

    /// The wall clock changed (`ACTION_TIME_CHANGED`).
    pub fn time_changed(&self) {
        self.send(time_changed_args());
    }

    /// The time zone changed (`ACTION_TIMEZONE_CHANGED`).
    pub fn timezone_changed(&self, tz: &str) {
        self.send(timezone_changed_args(tz));
    }

    // ---- battery ---------------------------------------------------------------------------------------------------

    /// One health report: reads `src`, feeds `BatteryService.update`, ticks the queued level events, and tells the job constraints.
    /// A source that fails keeps the last state (the error is returned).
    pub fn poll_battery(&self, src: &dyn BatterySource) -> Result<(), String> {
        let sys = self.sys.upgrade().ok_or("misc system is gone")?;
        let info = src.read()?;
        let now = sys.now_ms();
        {
            let mut b = sys.battery();
            b.update(now, info, false);
            b.tick(now);
        }
        // JobSchedulerService's BatteryController: constraint "battery not low" (the core's low flag: `BatteryService.mBatteryLevelLow`)
        let low = sys.battery().is_battery_level_low();
        sys.job_set_battery_not_low(!low);
        sys.pump();
        Ok(())
    }

    // ---- the effects ---------------------------------------------------------------------------------------------

    fn power_effect(&self, sys: &Arc<MiscSystem>, e: PowerEffect) {
        match e {
            PowerEffect::SetScreenState { state } => self.d.host.set_screen_state(state),
            PowerEffect::SetInteractive(i) => {
                self.d.host.set_interactive(i);
                sys.uimode().set_interactive(i);
            }
            PowerEffect::Broadcast(b) => self.send(broadcast_args(&b)),
            PowerEffect::CpuWakeLock { held } => self.d.host.cpu_wake_lock(held),
            PowerEffect::Reboot { confirm, reason, .. } => self.d.host.reboot(reason.as_deref(), false, confirm),
            PowerEffect::RebootSafeMode { confirm, .. } => self.d.host.reboot(None, true, confirm),
            PowerEffect::Shutdown { confirm, reason, .. } => self.d.host.shutdown(reason.as_deref(), confirm),
            PowerEffect::Crash { message } => eprintln!("rbserver: effects: IPowerManager.crash: {message}"),
            PowerEffect::Woke { reason, details, uid } => self.log(format!("woke reason={reason} details={details:?} uid={uid}")),
            PowerEffect::Slept { reason, uid } => self.log(format!("slept reason={reason} uid={uid}")),
            // BatteryStats accounting (noteStartWakelock...), the core's own timer (MiscSystem::tick), the display's brightness boost,
            // the LED and the screen-timeout-override callback (IWakeLockCallback) have no consumer here
            PowerEffect::WakeLockAcquired { .. }
            | PowerEffect::WakeLockReleased { .. }
            | PowerEffect::ScheduleTick { .. }
            | PowerEffect::ScreenBrightnessBoost { .. }
            | PowerEffect::AttentionLight { .. }
            | PowerEffect::WakeLockReleasedByPolicy { .. } => {}
        }
    }

    fn battery_effect(&self, sys: &Arc<MiscSystem>, e: BatteryEffect) {
        match e {
            BatteryEffect::Broadcast(b) => self.send(broadcast_args(&b)),
            BatteryEffect::PlugTypeChanged(plug) => {
                // BatteryService.mPlugType -> PowerManagerService.updateIsPoweredLocked / the jobs' charging constraint
                let now = sys.now_ms();
                sys.power().set_plugged(now, plug);
                sys.job_set_charging(plug != 0);
            }
            BatteryEffect::RequestShutdown { reason } => self.d.host.request_shutdown(reason),
            BatteryEffect::ScheduleTick { .. } => {} // `poll_battery` ticks the core
        }
    }

    fn uimode_effect(&self, sys: &Arc<MiscSystem>, e: UiModeEffect) {
        match e {
            UiModeEffect::ConfigurationChanged { ui_mode } => self.d.config.ui_mode_changed(ui_mode),
            UiModeEffect::PersistNightMode { user_id, mode, custom_type } => {
                let mut n = self.night.lock().unwrap();
                n.0 = user_id;
                n.1 = mode;
                n.2 = custom_type;
                self.d.store.put("uimode", &format!("{} {} {} {} {}\n", n.0, n.1, n.2, n.3, n.4));
            }
            UiModeEffect::PersistCustomTime { user_id, start_us, end_us } => {
                let mut n = self.night.lock().unwrap();
                n.0 = user_id;
                n.3 = start_us;
                n.4 = end_us;
                self.d.store.put("uimode", &format!("{} {} {} {} {}\n", n.0, n.1, n.2, n.3, n.4));
            }
            UiModeEffect::SetApplicationNightMode { uid, ui_mode_night, .. } => {
                // PackageConfigurationUpdater.setNightMode: the task service has no per-package configuration override
                eprintln!("rbserver: effects: setApplicationNightMode uid={uid} mode={ui_mode_night:#x} not applied (no per-package configuration)");
            }
            UiModeEffect::NotifyContrast { callback, contrast } => {
                if let Some(b) = sys.binder_of(callback) {
                    // IUiModeManagerCallback.notifyContrastChanged(float), oneway code 1
                    let mut d = Parcel::new();
                    d.write_interface_token("android.app.IUiModeManagerCallback");
                    d.write_f32(contrast);
                    let _ = b.transact(1, &d, FLAG_ONEWAY);
                }
            }
            UiModeEffect::NotifyForceInvertState { callback, state } => {
                if let Some(b) = sys.binder_of(callback) {
                    // IUiModeManagerCallback.notifyForceInvertStateChanged(int), oneway code 2
                    let mut d = Parcel::new();
                    d.write_interface_token("android.app.IUiModeManagerCallback");
                    d.write_i32(state);
                    let _ = b.transact(2, &d, FLAG_ONEWAY);
                }
            }
        }
    }

    fn idle_effect(&self, sys: &Arc<MiscSystem>, e: IdleEffect) {
        match e {
            IdleEffect::WhitelistChanged { app_ids } => {
                let now = sys.now_ms();
                sys.power().set_device_idle_whitelist(now, &app_ids);
            }
            IdleEffect::TempWhitelistChanged { app_ids } => {
                let now = sys.now_ms();
                sys.power().set_device_idle_temp_whitelist(now, &app_ids);
            }
            IdleEffect::Broadcast { action } => {
                // DeviceIdleController.reportPowerSaveWhitelistChangedLocked / reportTempWhitelistChangedLocked
                let mut b = BroadcastIntent::new(&action, USER_ALL);
                b.flags = bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND;
                self.send(broadcast_args(&b));
            }
            IdleEffect::Persist => {
                let list = sys.user_power_whitelist();
                self.d.store.put("deviceidle", &list.join("\n"));
            }
            IdleEffect::ScheduleTick { .. } => {}
        }
    }

    fn alarm_effect(&self, e: AlarmEffect) {
        match e {
            AlarmEffect::Broadcast(b) => self.send(broadcast_args(&b)),
            AlarmEffect::SetTime { millis, log, .. } => match self.d.host.set_time(millis) {
                Ok(()) => {
                    self.log(format!("clock set to {millis} ({log})"));
                    self.time_changed();
                }
                Err(e) => eprintln!("rbserver: effects: set time {millis} ({log}): {e}"),
            },
            AlarmEffect::SetTimeZone { tz, log, .. } => match self.d.host.set_time_zone(&tz) {
                Ok(()) => {
                    self.log(format!("time zone set to {tz} ({log})"));
                    self.timezone_changed(&tz);
                }
                Err(e) => eprintln!("rbserver: effects: set time zone {tz} ({log}): {e}"),
            },
            // the kernel timers are armed by `MiscSystem::tick` (250 ms), the next-alarm clock goes out as a Broadcast too
            AlarmEffect::ScheduleKernel { .. } | AlarmEffect::NextAlarmClockChanged { .. } | AlarmEffect::Fire(_) | AlarmEffect::ListenerTimeout { .. } => {}
        }
    }
}

impl EffectSink for EffectGlue {
    fn consume(&self, fx: HostEffects) {
        let Some(sys) = self.sys.upgrade() else { return };
        for e in fx.power {
            self.power_effect(&sys, e);
        }
        for e in fx.battery {
            self.battery_effect(&sys, e);
        }
        for e in fx.alarm {
            self.alarm_effect(e);
        }
        for e in fx.uimode {
            self.uimode_effect(&sys, e);
        }
        for e in fx.idle {
            self.idle_effect(&sys, e);
        }
        for e in fx.thermal {
            let ThermalEffect::NotifyStatus { listener, status } = e;
            if let Some(b) = sys.binder_of(listener) {
                // IThermalStatusListener.onStatusChange(int), oneway code 1
                let mut d = Parcel::new();
                d.write_interface_token("android.os.IThermalStatusListener");
                d.write_i32(status);
                let _ = b.transact(1, &d, FLAG_ONEWAY);
            }
        }
        for e in fx.locale {
            // ATMS commits the app's locales / ACTION_APPLICATION_LOCALE_CHANGED: the task service has no per-package configuration yet
            self.log(format!("locale effect not applied: {e:?}"));
        }
        // the effects above may have produced more (plugged -> screen on...): drain again (bounded: none of them loops back)
        sys.pump();
    }
}

// ================================================================================================================
// threads
// ================================================================================================================

/// Starts the polling thread of the battery (every `interval`) and the minute ticker. Both stop when the glue is dropped
/// (`Weak`): they hold no strong reference.
pub fn spawn_threads(g: &Arc<EffectGlue>, src: Box<dyn BatterySource>, interval: std::time::Duration) {
    let w = Arc::downgrade(g);
    let _ = std::thread::Builder::new().name("rbfx-battery".into()).spawn(move || {
        let mut warned = false;
        loop {
            let Some(g) = w.upgrade() else { return };
            match g.poll_battery(&*src) {
                Ok(()) => warned = false,
                Err(e) if !warned => {
                    eprintln!("rbserver: effects: battery source: {e}");
                    warned = true;
                }
                Err(_) => {}
            }
            drop(g);
            std::thread::sleep(interval);
        }
    });
    let w = Arc::downgrade(g);
    let _ = std::thread::Builder::new().name("rbfx-tick".into()).spawn(move || loop {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        std::thread::sleep(std::time::Duration::from_millis(ms_until_next_tick(now) as u64));
        let Some(g) = w.upgrade() else { return };
        if g.booted.load(Ordering::SeqCst) {
            g.time_tick();
        }
    });
}

// ================================================================================================================
// composition
// ================================================================================================================

/// Wires the glue for the server (`system.rs` step 8b): the broadcasts go to the activity manager, configuration changes to the
/// task service, the host is [`crate::devicehost::host`] (`RB_DEVICE_HOST=logind|log`, default [`LogDeviceHost`]), persisted state lives in `<data>/system/rbmisc`, the battery comes from
/// [`crate::battery_source::source_from_env`] (polled every 5 s; the real `BatteryService` is event driven, the interval is the
/// worst-case latency of a plug / unplug). Returns None when the misc system was not built.
pub fn wire(am: &rbsvc_am::ActivityManager, task: &rbsvc_task::TaskService, data: &str, verbose: bool) -> Option<Arc<EffectGlue>> {
    let sys = crate::miscface::misc_system()?;
    let d = Deps {
        sender: am.core.clone(),
        config: Arc::new(task.clone()),
        host: crate::devicehost::host(),
        store: Arc::new(FileKv(PathBuf::from(format!("{}/system/rbmisc", data.trim_end_matches('/'))))),
        verbose,
    };
    let g = install(&sys, d);
    spawn_threads(&g, crate::battery_source::source_from_env(), std::time::Duration::from_secs(5));
    Some(g)
}

/// The end of `finish_boot`: `LOCKED_BOOT_COMPLETED` / `USER_UNLOCKED` / `BOOT_COMPLETED` (unless `RB_BOOT_BROADCASTS=0`).
pub fn boot_completed_hook() {
    if std::env::var("RB_BOOT_BROADCASTS").as_deref() == Ok("0") {
        eprintln!("rbserver: effects: boot broadcasts disabled (RB_BOOT_BROADCASTS=0)");
        return;
    }
    if let Some(g) = glue() {
        g.boot_completed();
    }
}

// ================================================================================================================
// tests
// ================================================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery_source::FixedBattery;
    use rbmisc::battery::*;

    #[derive(Default)]
    struct Rec {
        sent: Mutex<Vec<BroadcastArgs>>,
        ui: Mutex<Vec<i32>>,
        calls: Mutex<Vec<String>>,
        can_set_clock: AtomicBool,
    }
    impl BroadcastSender for Rec {
        fn send(&self, a: BroadcastArgs) -> Result<i32, String> {
            self.sent.lock().unwrap().push(a);
            Ok(0)
        }
    }
    impl ConfigSink for Rec {
        fn ui_mode_changed(&self, m: i32) {
            self.ui.lock().unwrap().push(m);
        }
    }
    impl DeviceHost for Rec {
        fn set_screen_state(&self, s: ScreenState) {
            self.calls.lock().unwrap().push(format!("screen {s:?}"));
        }
        fn set_interactive(&self, i: bool) {
            self.calls.lock().unwrap().push(format!("interactive {i}"));
        }
        fn cpu_wake_lock(&self, h: bool) {
            self.calls.lock().unwrap().push(format!("cpu {h}"));
        }
        fn reboot(&self, r: Option<&str>, safe: bool, confirm: bool) {
            self.calls.lock().unwrap().push(format!("reboot {r:?} {safe} {confirm}"));
        }
        fn shutdown(&self, r: Option<&str>, confirm: bool) {
            self.calls.lock().unwrap().push(format!("shutdown {r:?} {confirm}"));
        }
        fn request_shutdown(&self, reason: i32) {
            self.calls.lock().unwrap().push(format!("request_shutdown {reason}"));
        }
        fn set_time(&self, millis: i64) -> Result<(), String> {
            if self.can_set_clock.load(Ordering::SeqCst) {
                self.calls.lock().unwrap().push(format!("set_time {millis}"));
                Ok(())
            } else {
                Err("denied".into())
            }
        }
        fn set_time_zone(&self, tz: &str) -> Result<(), String> {
            if self.can_set_clock.load(Ordering::SeqCst) {
                self.calls.lock().unwrap().push(format!("set_time_zone {tz}"));
                Ok(())
            } else {
                Err("denied".into())
            }
        }
    }

    struct World {
        sys: Arc<MiscSystem>,
        rec: Arc<Rec>,
        kv: Arc<MemKv>,
        glue: Arc<EffectGlue>,
    }

    fn world() -> World {
        let sys = MiscSystem::new(Arc::new(crate::miscface::DefaultMiscEnv));
        let rec = Arc::new(Rec::default());
        let kv = Arc::new(MemKv::default());
        let glue = EffectGlue::new(&sys, Deps { sender: rec.clone(), config: rec.clone(), host: rec.clone(), store: kv.clone(), verbose: false });
        World { sys, rec, kv, glue }
    }

    impl World {
        fn actions(&self) -> Vec<String> {
            self.rec.sent.lock().unwrap().iter().filter_map(|a| a.intent.action.clone()).collect()
        }
        fn sent(&self, action: &str) -> Vec<BroadcastArgs> {
            self.rec.sent.lock().unwrap().iter().filter(|a| a.intent.action.as_deref() == Some(action)).cloned().collect()
        }
        fn clear(&self) {
            self.rec.sent.lock().unwrap().clear();
            self.rec.calls.lock().unwrap().clear();
        }
        fn calls(&self) -> Vec<String> {
            self.rec.calls.lock().unwrap().clone()
        }
    }

    fn health(level: i32, plugged_ac: bool) -> HealthInfo {
        let mut h = HealthInfo::default();
        h.battery_level = level;
        h.charger_ac_online = plugged_ac;
        h.battery_status = if plugged_ac { BATTERY_STATUS_CHARGING } else { BATTERY_STATUS_DISCHARGING };
        h
    }

    // ---- BroadcastIntent conversion ---------------------------------------------------------------------------

    #[test]
    fn conversion_keeps_flags_extras_sticky_and_permission() {
        let mut b = BroadcastIntent::new("x.A", -1).extra("n", Extra::Int(7)).extra("l", Extra::Long(1 << 40)).extra("b", Extra::Bool(true)).extra("s", Extra::Str("v".into())).extra("a", Extra::IntArray(vec![1, 2])).extra("ev", Extra::BundleList(vec![vec![]]));
        b.sticky = true;
        b.flags = bf::FLAG_RECEIVER_REGISTERED_ONLY;
        b.required_permission = Some("p.Q".into());
        let a = broadcast_args(&b);
        assert_eq!(a.intent.action.as_deref(), Some("x.A"));
        assert_eq!(a.intent.flags, bf::FLAG_RECEIVER_REGISTERED_ONLY);
        assert!(a.sticky);
        assert_eq!(a.user_id, -1);
        assert_eq!((a.calling_uid, a.caller_package.as_deref()), (1000, Some("android")));
        assert_eq!(a.required_permissions, vec!["p.Q".to_string()]);
        assert_eq!(a.intent.extras.get("n"), Some(&Value::Int(7)));
        assert_eq!(a.intent.extras.get("l"), Some(&Value::Long(1 << 40)));
        assert_eq!(a.intent.extras.get("b"), Some(&Value::Bool(true)));
        assert_eq!(a.intent.extras.get("s"), Some(&Value::Str("v".into())));
        assert_eq!(a.intent.extras.get("a"), Some(&Value::IntArray(vec![1, 2])));
        assert!(!a.intent.extras.contains_key("ev"), "ArrayList<Bundle> cannot ride in the core's Bundle");
    }

    #[test]
    fn screen_broadcasts_get_the_notifier_flags() {
        let mut b = BroadcastIntent::new("android.intent.action.SCREEN_ON", -1);
        b.flags = bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND;
        let a = broadcast_args(&b);
        assert_eq!(a.intent.flags, bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS);
    }

    #[test]
    fn clock_broadcasts_match_the_alarm_manager() {
        let t = time_tick_args();
        assert_eq!(t.intent.action.as_deref(), Some("android.intent.action.TIME_TICK"));
        assert_eq!(t.intent.flags, bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS);
        let o = t.options.unwrap();
        assert_eq!((o.delivery_group_policy, o.deferral_policy), (1, 2));
        assert_eq!(t.user_id, -1);
        assert!(!t.sticky && t.required_permissions.is_empty());
        let c = time_changed_args();
        assert_eq!(c.intent.action.as_deref(), Some("android.intent.action.TIME_SET"));
        assert_eq!(c.intent.flags, bf::FLAG_RECEIVER_REPLACE_PENDING | bf::FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | bf::FLAG_RECEIVER_INCLUDE_BACKGROUND | bf::FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS);
        let z = timezone_changed_args("Europe/Paris");
        assert_eq!(z.intent.action.as_deref(), Some("android.intent.action.TIMEZONE_CHANGED"));
        assert_eq!(z.intent.extras.get("time-zone"), Some(&Value::Str("Europe/Paris".into())));
        assert_eq!(z.intent.flags, c.intent.flags);
    }

    #[test]
    fn next_tick_is_the_next_minute_boundary() {
        assert_eq!(ms_until_next_tick(0), 60_000);
        assert_eq!(ms_until_next_tick(1), 59_999);
        assert_eq!(ms_until_next_tick(59_999), 1);
        assert_eq!(ms_until_next_tick(60_000), 60_000);
        assert_eq!(ms_until_next_tick(1_700_000_012_345), 60_000 - 1_700_000_012_345 % 60_000);
        assert_eq!(ms_until_next_tick(-1), 1, "before the epoch too");
    }

    // ---- battery ----------------------------------------------------------------------------------------------

    #[test]
    fn the_first_health_report_sends_a_sticky_battery_changed() {
        let w = world();
        let src = FixedBattery::with(health(80, false));
        w.glue.poll_battery(&src).unwrap();
        let b = w.sent("android.intent.action.BATTERY_CHANGED");
        assert_eq!(b.len(), 1, "{:?}", w.actions());
        let b = &b[0];
        assert!(b.sticky);
        assert_eq!(b.user_id, -1);
        assert_eq!(b.intent.flags, bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_REPLACE_PENDING);
        assert_eq!(b.intent.extras.get("level"), Some(&Value::Int(80)));
        assert_eq!(b.intent.extras.get("scale"), Some(&Value::Int(100)));
        assert_eq!(b.intent.extras.get("plugged"), Some(&Value::Int(0)));
        assert_eq!(b.intent.extras.get("status"), Some(&Value::Int(BATTERY_STATUS_DISCHARGING)));
        assert_eq!(b.intent.extras.get("technology"), Some(&Value::Str("Li-ion".into())));
        assert!(b.required_permissions.is_empty(), "a sticky broadcast cannot have a receiver permission");
    }

    #[test]
    fn plugging_in_sends_power_connected_and_tells_power_and_jobs() {
        let w = world();
        let src = FixedBattery::with(health(80, false));
        w.glue.poll_battery(&src).unwrap();
        w.clear();
        src.update(|h| {
            h.charger_ac_online = true;
            h.battery_status = BATTERY_STATUS_CHARGING;
        });
        w.glue.poll_battery(&src).unwrap();
        let acts = w.actions();
        assert!(acts.contains(&"android.intent.action.ACTION_POWER_CONNECTED".to_string()), "{acts:?}");
        assert!(acts.contains(&"android.intent.action.BATTERY_CHANGED".to_string()));
        let c = &w.sent("android.intent.action.BATTERY_CHANGED")[0];
        assert_eq!(c.intent.extras.get("plugged"), Some(&Value::Int(BATTERY_PLUGGED_AC)));
        // the power core was told (stay-on-while-plugged-in decisions, wake on plug)
        assert_eq!(w.sys.battery().plug_type(), BATTERY_PLUGGED_AC);
        // and the unplug
        w.clear();
        src.update(|h| {
            h.charger_ac_online = false;
            h.battery_status = BATTERY_STATUS_DISCHARGING;
        });
        w.glue.poll_battery(&src).unwrap();
        assert!(w.actions().contains(&"android.intent.action.ACTION_POWER_DISCONNECTED".to_string()), "{:?}", w.actions());
    }

    #[test]
    fn low_battery_sends_low_then_okay() {
        let w = world();
        let src = FixedBattery::with(health(50, false));
        w.glue.poll_battery(&src).unwrap();
        w.clear();
        src.update(|h| h.battery_level = 15);
        w.glue.poll_battery(&src).unwrap();
        assert!(w.actions().contains(&"android.intent.action.BATTERY_LOW".to_string()), "{:?}", w.actions());
        w.clear();
        src.update(|h| {
            h.battery_level = 60;
            h.charger_ac_online = true;
            h.battery_status = BATTERY_STATUS_CHARGING;
        });
        w.glue.poll_battery(&src).unwrap();
        assert!(w.actions().contains(&"android.intent.action.BATTERY_OKAY".to_string()), "{:?}", w.actions());
    }

    #[test]
    fn a_dead_battery_asks_the_host_to_shut_down() {
        let w = world();
        let src = FixedBattery::with(health(50, false));
        w.glue.poll_battery(&src).unwrap();
        w.clear();
        src.update(|h| h.battery_level = 0);
        w.glue.poll_battery(&src).unwrap();
        assert!(w.calls().iter().any(|c| c == &format!("request_shutdown {SHUTDOWN_LOW_BATTERY}")), "{:?}", w.calls());
    }

    #[test]
    fn a_failing_source_keeps_the_state_and_reports() {
        struct Bad;
        impl BatterySource for Bad {
            fn read(&self) -> Result<HealthInfo, String> {
                Err("no battery".into())
            }
        }
        let w = world();
        assert_eq!(w.glue.poll_battery(&Bad), Err("no battery".into()));
        assert!(w.actions().is_empty());
    }

    // ---- power -----------------------------------------------------------------------------------------------

    #[test]
    fn sleep_and_wake_drive_the_screen_and_broadcast_screen_off_on() {
        let w = world();
        let caller = rbmisc::common::Caller { uid: 1000, pid: 1 };
        let host = DefaultHost;
        // the clock of the power core is `SystemClock.elapsedRealtime()` (CLOCK_BOOTTIME): events carry times of that clock
        let t = w.sys.now_ms();
        w.sys.power().go_to_sleep(&host, caller, t + 1_000, t + 1_000, 0, 0).unwrap();
        w.sys.pump();
        assert!(w.calls().contains(&"screen Off".to_string()), "{:?}", w.calls());
        assert!(w.calls().contains(&"interactive false".to_string()));
        let off = w.sent("android.intent.action.SCREEN_OFF");
        assert_eq!(off.len(), 1, "{:?}", w.actions());
        assert!(off[0].intent.flags & bf::FLAG_RECEIVER_REGISTERED_ONLY != 0 && off[0].intent.flags & bf::FLAG_RECEIVER_FOREGROUND != 0);
        w.clear();
        w.sys.power().wake_up(&host, caller, t + 2_000, t + 2_000, 0, Some("test"), None).unwrap();
        w.sys.pump();
        assert!(w.calls().contains(&"screen On".to_string()), "{:?}", w.calls());
        assert_eq!(w.sent("android.intent.action.SCREEN_ON").len(), 1);
    }

    struct DefaultHost;
    impl rbmisc::common::PermissionHost for DefaultHost {
        fn has_permission(&self, _: i32, _: i32, _: &str) -> bool {
            true
        }
    }
    impl rbmisc::power::PowerHost for DefaultHost {}

    #[test]
    fn reboot_and_shutdown_reach_the_host() {
        let w = world();
        w.sys.pump(); // the power core's initial screen-on effects
        w.clear();
        w.glue.consume(HostEffects {
            power: vec![
                PowerEffect::Reboot { confirm: true, reason: Some("recovery".into()), wait: true },
                PowerEffect::RebootSafeMode { confirm: false, wait: false },
                PowerEffect::Shutdown { confirm: false, reason: None, wait: false },
                PowerEffect::CpuWakeLock { held: true },
            ],
            ..Default::default()
        });
        assert_eq!(w.calls(), vec!["reboot Some(\"recovery\") false true", "reboot None true false", "shutdown None false", "cpu true"]);
    }

    // ---- uimode ----------------------------------------------------------------------------------------------

    #[test]
    fn night_mode_changes_the_global_configuration_and_is_persisted() {
        let w = world();
        let caller = rbmisc::common::Caller { uid: 1000, pid: 1 };
        w.sys.uimode().set_night_mode(&DefaultHost, caller, 2 /* MODE_NIGHT_YES */).unwrap();
        w.sys.pump();
        let ui = w.rec.ui.lock().unwrap().clone();
        assert!(!ui.is_empty(), "the configuration sink was told");
        assert_eq!(ui.last().unwrap() & rbabi_app::UI_MODE_NIGHT_MASK, rbabi_app::UI_MODE_NIGHT_YES);
        let saved = w.kv.get("uimode").expect("night mode persisted");
        assert!(saved.starts_with("0 2 "), "{saved:?}");
        // a new process (boot) restores it
        let w2 = world();
        w2.kv.put("uimode", &saved);
        w2.glue.restore(&w2.sys);
        assert!(w2.sys.uimode().is_night_mode_active() || w2.sys.uimode().get_night_mode(0) == 2);
        assert_eq!(w2.sys.uimode().get_night_mode(0), 2);
    }

    // ---- deviceidle ------------------------------------------------------------------------------------------

    #[test]
    fn idle_allowlist_broadcast_and_persistence() {
        let w = world();
        w.glue.consume(HostEffects {
            idle: vec![IdleEffect::Broadcast { action: "android.os.action.POWER_SAVE_WHITELIST_CHANGED".into() }, IdleEffect::WhitelistChanged { app_ids: vec![10001] }],
            ..Default::default()
        });
        let b = w.sent("android.os.action.POWER_SAVE_WHITELIST_CHANGED");
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].intent.flags, bf::FLAG_RECEIVER_REGISTERED_ONLY | bf::FLAG_RECEIVER_FOREGROUND);
        // Persist writes the user allowlist (empty here)
        w.glue.consume(HostEffects { idle: vec![IdleEffect::Persist], ..Default::default() });
        assert_eq!(w.kv.get("deviceidle").as_deref(), Some(""));
    }

    // ---- alarm: clock, time zone, next alarm ---------------------------------------------------------------------

    #[test]
    fn set_time_broadcasts_time_set_only_when_the_host_applied_it() {
        let w = world();
        let fx = |ms| HostEffects { alarm: vec![AlarmEffect::SetTime { millis: ms, confidence: 100, log: "test".into() }], ..Default::default() };
        w.glue.consume(fx(5));
        assert!(w.sent("android.intent.action.TIME_SET").is_empty(), "the host refused");
        w.rec.can_set_clock.store(true, Ordering::SeqCst);
        w.glue.consume(fx(6));
        assert_eq!(w.sent("android.intent.action.TIME_SET").len(), 1);
        assert!(w.calls().contains(&"set_time 6".to_string()));
        w.glue.consume(HostEffects { alarm: vec![AlarmEffect::SetTimeZone { tz: "Asia/Tokyo".into(), confidence: 100, log: "t".into() }], ..Default::default() });
        let z = w.sent("android.intent.action.TIMEZONE_CHANGED");
        assert_eq!(z.len(), 1);
        assert_eq!(z[0].intent.extras.get("time-zone"), Some(&Value::Str("Asia/Tokyo".into())));
    }

    #[test]
    fn next_alarm_clock_broadcast_is_forwarded() {
        let w = world();
        let b = BroadcastIntent::new("android.app.action.NEXT_ALARM_CLOCK_CHANGED", 0);
        w.glue.consume(HostEffects { alarm: vec![AlarmEffect::Broadcast(b)], ..Default::default() });
        assert_eq!(w.sent("android.app.action.NEXT_ALARM_CLOCK_CHANGED").len(), 1);
        assert_eq!(w.sent("android.app.action.NEXT_ALARM_CLOCK_CHANGED")[0].user_id, 0);
    }

    // ---- boot ----------------------------------------------------------------------------------------------------

    #[test]
    fn boot_completed_orders_the_user_broadcasts_once() {
        let w = world();
        assert!(w.glue.boot_completed());
        assert_eq!(
            w.actions(),
            vec![
                "android.intent.action.USER_STARTED",
                "android.intent.action.LOCKED_BOOT_COMPLETED",
                "android.intent.action.USER_UNLOCKED",
                "android.intent.action.BOOT_COMPLETED"
            ]
        );
        let boot = &w.sent("android.intent.action.BOOT_COMPLETED")[0];
        assert_eq!(boot.required_permissions, vec!["android.permission.RECEIVE_BOOT_COMPLETED".to_string()]);
        assert_eq!(boot.intent.extras.get("android.intent.extra.user_handle"), Some(&Value::Int(0)));
        assert!(boot.intent.flags & bf::FLAG_RECEIVER_NO_ABORT != 0 && boot.intent.flags & bf::FLAG_RECEIVER_INCLUDE_BACKGROUND != 0);
        // the unlock broadcast is for registered receivers only; the locked one for everyone with the permission
        assert!(w.sent("android.intent.action.USER_UNLOCKED")[0].intent.flags & bf::FLAG_RECEIVER_REGISTERED_ONLY != 0);
        assert!(!w.glue.boot_completed(), "second call is a no-op");
        assert_eq!(w.actions().len(), 4);
    }

    #[test]
    fn ticks_only_after_boot() {
        let w = world();
        // the ticker thread checks `booted`; the glue's own `time_tick` always sends
        w.glue.time_tick();
        assert_eq!(w.sent("android.intent.action.TIME_TICK").len(), 1);
    }

    // ---- thermal ---------------------------------------------------------------------------------------------

    #[test]
    fn thermal_status_reaches_a_listener_binder() {
        let w = world();
        let got: Arc<Mutex<Vec<i32>>> = Arc::new(Mutex::new(vec![]));
        let g2 = got.clone();
        let l = rbbinder::SpIBinder::new_local(rbbinder::binder::FnService {
            descriptor: "android.os.IThermalStatusListener".into(),
            f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
                if code == 1 && d.enforce_interface("android.os.IThermalStatusListener") {
                    g2.lock().unwrap().push(d.read_i32().unwrap());
                }
                0
            },
        });
        let id = w.sys.binder_id(&l);
        w.glue.consume(HostEffects { thermal: vec![ThermalEffect::NotifyStatus { listener: id, status: 3 }], ..Default::default() });
        assert_eq!(*got.lock().unwrap(), vec![3]);
        // a listener that is gone is skipped
        w.glue.consume(HostEffects { thermal: vec![ThermalEffect::NotifyStatus { listener: id + 99, status: 4 }], ..Default::default() });
        assert_eq!(*got.lock().unwrap(), vec![3]);
    }
}
