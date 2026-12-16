//! `power`: `PowerManagerService` core: wake locks, interactive state, screen policy, reboot /
//! shutdown, device-idle exemptions, battery-saver / thermal answers.
//!
//! Reference: `services/core/java/com/android/server/power/PowerManagerService.java`
//! (`acquireWakeLockInternal`, `setWakeLockDisabledStateLocked`, `updateWakeLockSummaryLocked`,
//! `adjustWakeLockSummary`, `updateUserActivitySummaryLocked`, `isItBedTimeYetLocked`,
//! `userActivityNoUpdateLocked`, `goToSleepInternal`, `wakeupDisplayGroupsLocked`),
//! `core/java/android/os/PowerManager.java` (`validateWakeLockParameters`), `IPowerManager.aidl`.
//!
//! Model: one power group (the default display group). Wakefulness is `Awake` / `Asleep`
//! (no dreaming / dozing: Rubisco has no screensaver; `nap` is accepted and does nothing).
//! All times are uptime milliseconds supplied by the caller (`now`). Effects are queued and
//! drained with [`PowerManagerCore::take_effects`].

use crate::common::{
    perm, procstate, userhandle, BroadcastIntent, Caller, Exception, JResult, Ms, PermissionHost,
};
use std::collections::{BTreeMap, BTreeSet};

// ---- PowerManager constants --------------------------------------------------------------------
pub const PARTIAL_WAKE_LOCK: i32 = 0x0000_0001;
pub const SCREEN_DIM_WAKE_LOCK: i32 = 0x0000_0006;
pub const SCREEN_BRIGHT_WAKE_LOCK: i32 = 0x0000_000a;
pub const FULL_WAKE_LOCK: i32 = 0x0000_001a;
pub const PROXIMITY_SCREEN_OFF_WAKE_LOCK: i32 = 0x0000_0020;
pub const DOZE_WAKE_LOCK: i32 = 0x0000_0040;
pub const DRAW_WAKE_LOCK: i32 = 0x0000_0080;
pub const SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK: i32 = 0x0000_0100;
pub const PARTIAL_SLEEP_WAKE_LOCK: i32 = 0x0000_0200;
pub const WAKE_LOCK_LEVEL_MASK: i32 = 0x0000_ffff;
pub const ACQUIRE_CAUSES_WAKEUP: i32 = 0x1000_0000;
pub const ON_AFTER_RELEASE: i32 = 0x2000_0000;
pub const UNIMPORTANT_FOR_LOGGING: i32 = 0x4000_0000;
pub const SYSTEM_WAKELOCK: i32 = i32::MIN; // 0x80000000
pub const RELEASE_FLAG_WAIT_FOR_NO_PROXIMITY: i32 = 1;
pub const RELEASE_FLAG_TIMEOUT: i32 = 1 << 16;

pub const USER_ACTIVITY_EVENT_OTHER: i32 = 0;
pub const USER_ACTIVITY_EVENT_BUTTON: i32 = 1;
pub const USER_ACTIVITY_EVENT_TOUCH: i32 = 2;
pub const USER_ACTIVITY_EVENT_ACCESSIBILITY: i32 = 3;
pub const USER_ACTIVITY_EVENT_ATTENTION: i32 = 4;
pub const USER_ACTIVITY_FLAG_NO_CHANGE_LIGHTS: i32 = 1;
pub const USER_ACTIVITY_FLAG_INDIRECT: i32 = 2;

pub const GO_TO_SLEEP_REASON_APPLICATION: i32 = 0;
pub const GO_TO_SLEEP_REASON_DEVICE_ADMIN: i32 = 1;
pub const GO_TO_SLEEP_REASON_TIMEOUT: i32 = 2;
pub const GO_TO_SLEEP_REASON_POWER_BUTTON: i32 = 4;
pub const GO_TO_SLEEP_REASON_UNKNOWN: i32 = 14;
pub const GO_TO_SLEEP_FLAG_NO_DOZE: i32 = 1;
pub const GO_TO_SLEEP_FLAG_SOFT_SLEEP: i32 = 2;

pub const WAKE_REASON_UNKNOWN: i32 = 0;
pub const WAKE_REASON_POWER_BUTTON: i32 = 1;
pub const WAKE_REASON_APPLICATION: i32 = 2;
pub const WAKE_REASON_PLUGGED_IN: i32 = 3;

pub const BRIGHTNESS_CONSTRAINT_TYPE_MINIMUM: i32 = 0;
pub const BRIGHTNESS_CONSTRAINT_TYPE_MAXIMUM: i32 = 1;
pub const BRIGHTNESS_CONSTRAINT_TYPE_DEFAULT: i32 = 2;
pub const BRIGHTNESS_CONSTRAINT_TYPE_DIM: i32 = 3;
pub const BRIGHTNESS_INVALID_FLOAT: f32 = -1.0;

pub const SHUTDOWN_REASON_UNKNOWN: i32 = 0;
pub const REBOOT_RECOVERY: &str = "recovery";
pub const REBOOT_RECOVERY_UPDATE: &str = "recovery-update";
pub const REBOOT_SAFE_MODE: &str = "safemode";

/// `ScreenTimeoutOverridePolicy.RELEASE_REASON_*`
pub const RELEASE_REASON_NON_INTERACTIVE: i32 = 1;
pub const RELEASE_REASON_SCREEN_LOCK: i32 = 2;
pub const RELEASE_REASON_USER_ACTIVITY_ATTENTION: i32 = 3;
pub const RELEASE_REASON_USER_ACTIVITY_OTHER: i32 = 4;
pub const RELEASE_REASON_USER_ACTIVITY_BUTTON: i32 = 5;
pub const RELEASE_REASON_USER_ACTIVITY_TOUCH: i32 = 6;
pub const RELEASE_REASON_USER_ACTIVITY_ACCESSIBILITY: i32 = 7;

pub const INVALID_DISPLAY: i32 = -1;
pub const DEFAULT_DISPLAY: i32 = 0;

/// `Settings.Global.STAY_ON_WHILE_PLUGGED_IN` bits (= `BatteryManager.BATTERY_PLUGGED_*`).
pub const STAY_ON_AC: i32 = 1;
pub const STAY_ON_USB: i32 = 2;
pub const STAY_ON_WIRELESS: i32 = 4;
pub const STAY_ON_DOCK: i32 = 8;

const SCREEN_BRIGHTNESS_BOOST_TIMEOUT_MS: Ms = 5_000;

/// The wake lock level of a combined `levelAndFlags`.
pub fn wake_lock_level(flags: i32) -> i32 {
    flags & WAKE_LOCK_LEVEL_MASK
}

/// `PowerManagerService.isScreenLock`
pub fn is_screen_lock(flags: i32) -> bool {
    matches!(wake_lock_level(flags), FULL_WAKE_LOCK | SCREEN_BRIGHT_WAKE_LOCK | SCREEN_DIM_WAKE_LOCK)
}

/// `PowerManager.validateWakeLockParameters`
pub fn validate_wake_lock_parameters(flags: i32, tag: Option<&str>) -> JResult<()> {
    match wake_lock_level(flags) {
        PARTIAL_WAKE_LOCK | SCREEN_DIM_WAKE_LOCK | SCREEN_BRIGHT_WAKE_LOCK | FULL_WAKE_LOCK
        | PROXIMITY_SCREEN_OFF_WAKE_LOCK | DOZE_WAKE_LOCK | DRAW_WAKE_LOCK
        | SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK => {}
        PARTIAL_SLEEP_WAKE_LOCK => {
            return Err(Exception::illegal_argument("Partial sleep wake lock flag not rolled out yet"))
        }
        _ => return Err(Exception::illegal_argument("Must specify a valid wake lock level.")),
    }
    if tag.is_none() {
        return Err(Exception::illegal_argument("The tag must not be null."));
    }
    Ok(())
}

/// Minimal `WorkSource` (uids and optional package names; no work chains).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkSource {
    pub uids: Vec<i32>,
    pub names: Vec<Option<String>>,
}

impl WorkSource {
    pub fn new(uids: Vec<i32>) -> Self {
        let names = vec![None; uids.len()];
        WorkSource { uids, names }
    }
    pub fn with_uid_and_name(uid: i32, name: &str) -> Self {
        WorkSource { uids: vec![uid], names: vec![Some(name.to_string())] }
    }
    pub fn is_empty(&self) -> bool {
        self.uids.is_empty()
    }
}

/// Display power policy requested from the display pipeline (`DisplayPowerRequest.policy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenState {
    Off,
    Dim,
    On,
}

/// Effects of the power core.
#[derive(Debug, Clone, PartialEq)]
pub enum PowerEffect {
    /// Request this display power state from the shell/compositor.
    SetScreenState { state: ScreenState },
    /// `isInteractive()` changed; the shell lights the screen / locks input accordingly.
    SetInteractive(bool),
    /// Broadcast (`ACTION_SCREEN_ON` / `ACTION_SCREEN_OFF`).
    Broadcast(BroadcastIntent),
    /// The kernel "PowerManagerService.WakeLocks" suspend blocker must be held / released.
    CpuWakeLock { held: bool },
    /// A wake lock became effective (accounting for `IBatteryStats.noteStartWakelock`).
    WakeLockAcquired { token: u64, tag: String, uid: i32, flags: i32, work_source: Option<WorkSource> },
    /// A wake lock stopped being effective (released, died, timed out or disabled).
    WakeLockReleased { token: u64, tag: String, uid: i32, flags: i32 },
    /// Next time the core wants `tick(now)` to be called (None = cancel).
    ScheduleTick { at: Option<Ms> },
    /// `PowerManager.reboot(reason)`.
    Reboot { confirm: bool, reason: Option<String>, wait: bool },
    /// `rebootSafeMode`.
    RebootSafeMode { confirm: bool, wait: bool },
    /// `PowerManager.shutdown`.
    Shutdown { confirm: bool, reason: Option<String>, wait: bool },
    /// `boostScreenBrightness`.
    ScreenBrightnessBoost { active: bool },
    /// `setAttentionLight`.
    AttentionLight { on: bool, color: i32 },
    /// A wake up that came from an `ACQUIRE_CAUSES_WAKEUP` lock / `wakeUp()` call; carries the reason.
    Woke { reason: i32, details: Option<String>, uid: i32 },
    /// `goToSleep` happened with this reason.
    Slept { reason: i32, uid: i32 },
    /// `IPowerManager.crash`
    Crash { message: String },
    /// A `SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK` was released by the policy (`releaseAllOverrideWakeLocks`);
    /// tell the app through its `IWakeLockCallback.onStateChanged(false)`.
    WakeLockReleasedByPolicy { token: u64, reason: i32 },
}

/// Seam for what the power core needs from outside (queries only; effects are returned).
pub trait PowerHost: PermissionHost {
    /// `DisplayManagerInternal.isProximitySensorAvailable` (Rubisco phones: usually true on the 6T).
    fn proximity_sensor_available(&self, _display_id: i32) -> bool {
        false
    }
    /// Does a display with this id exist and may `uid` use it? (default display only).
    fn display_access(&self, display_id: i32, _uid: i32) -> DisplayAccess {
        if display_id == DEFAULT_DISPLAY {
            DisplayAccess::Allowed
        } else {
            DisplayAccess::Missing
        }
    }
    /// `TURN_SCREEN_ON` permission / compat check for `ACQUIRE_CAUSES_WAKEUP`
    /// (`isAcquireCausesWakeupFlagAllowed`): true when the app may turn the screen on.
    fn acquire_causes_wakeup_allowed(&self, _package: &str, _uid: i32, _pid: i32) -> bool {
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayAccess {
    Missing,
    Denied,
    Allowed,
}

/// Tunables (the `Settings` values and config resources the service reads).
#[derive(Debug, Clone)]
pub struct PowerConfig {
    /// `Settings.System.SCREEN_OFF_TIMEOUT` (SettingsProvider default `def_screen_off_timeout`).
    pub screen_off_timeout_setting: Ms,
    /// `Settings.Secure.SLEEP_TIMEOUT` (-1 = never; `def_sleep_timeout`).
    pub sleep_timeout: Ms,
    /// `config_minimumScreenOffTimeout`
    pub minimum_screen_off_timeout: Ms,
    /// `config_maximumScreenDimDuration`
    pub maximum_screen_dim_duration: Ms,
    /// `config_maximumScreenDimRatio` (0.2)
    pub maximum_screen_dim_ratio: f64,
    /// `Settings.Global.STAY_ON_WHILE_PLUGGED_IN`
    pub stay_on_while_plugged_in: i32,
    /// `Constants.NO_CACHED_WAKE_LOCKS`
    pub no_cached_wake_locks: bool,
    /// DeviceConfig `disable_screen_wake_locks_while_cached` (default false)
    pub disable_screen_wake_locks_while_cached: bool,
    /// `config_screenTimeoutOverride` (-1 = none; < `minimum_screen_off_timeout` is ignored as in
    /// `ScreenTimeoutOverridePolicy`)
    pub screen_timeout_override: Ms,
    pub battery_saver_supported: bool,
    pub ambient_display_available: bool,
    /// Start awake (interactive) at boot.
    pub start_awake: bool,
}

impl Default for PowerConfig {
    fn default() -> Self {
        PowerConfig {
            screen_off_timeout_setting: 60_000,
            sleep_timeout: -1,
            minimum_screen_off_timeout: 10_000,
            maximum_screen_dim_duration: 7_000,
            maximum_screen_dim_ratio: 0.2,
            stay_on_while_plugged_in: 0,
            no_cached_wake_locks: true,
            disable_screen_wake_locks_while_cached: false,
            screen_timeout_override: -1,
            battery_saver_supported: false,
            ambient_display_available: false,
            start_awake: true,
        }
    }
}

/// `android.os.PowerSaveState` defaults (`new PowerSaveState.Builder().build()`).
#[derive(Debug, Clone, PartialEq)]
pub struct PowerSaveState {
    pub battery_saver_enabled: bool,
    pub global_battery_saver_enabled: bool,
    pub location_mode: i32,
    pub brightness_factor: f32,
}

impl Default for PowerSaveState {
    fn default() -> Self {
        PowerSaveState { battery_saver_enabled: false, global_battery_saver_enabled: false, location_mode: 0, brightness_factor: 0.5 }
    }
}

/// An `acquireWakeLock` request (`IPowerManager.acquireWakeLock*`).
#[derive(Debug, Clone)]
pub struct AcquireRequest {
    /// The client's `WakeLock` binder token (None = null binder).
    pub lock: Option<u64>,
    pub flags: i32,
    pub tag: Option<String>,
    pub package_name: Option<String>,
    pub work_source: Option<WorkSource>,
    pub history_tag: Option<String>,
    pub display_id: i32,
    /// Rubisco extension: server-side expiry (`PowerManager.WakeLock.acquire(timeout)` is
    /// client-side in Android; this is a safety net). None = no server timeout.
    pub timeout_ms: Option<Ms>,
}

impl AcquireRequest {
    pub fn new(lock: u64, flags: i32, tag: &str, package: &str) -> Self {
        AcquireRequest {
            lock: Some(lock),
            flags,
            tag: Some(tag.to_string()),
            package_name: Some(package.to_string()),
            work_source: None,
            history_tag: None,
            display_id: INVALID_DISPLAY,
            timeout_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WakeLock {
    pub token: u64,
    pub flags: i32,
    pub tag: String,
    pub package_name: String,
    pub work_source: Option<WorkSource>,
    pub history_tag: Option<String>,
    pub owner_uid: i32,
    pub owner_pid: i32,
    pub display_id: i32,
    pub acquired_at: Ms,
    pub expires_at: Option<Ms>,
    /// `mDisabled`: not respected right now (cached/idle/standby/frozen).
    pub disabled: bool,
    /// `mIsFrozen`: the owner process is frozen (flag disable_frozen_process_wakelocks = true)
    pub frozen: bool,
    /// Whether the accounting effect `WakeLockAcquired` is currently outstanding.
    notified: bool,
}

#[derive(Debug, Clone)]
struct UidState {
    proc_state: i32,
    active: bool,
    num_wake_locks: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wakefulness {
    Asleep,
    Awake,
}

/// The `PowerManagerService` core.
#[derive(Debug)]
pub struct PowerManagerCore {
    cfg: PowerConfig,
    wake_locks: Vec<WakeLock>,
    uid_state: BTreeMap<i32, UidState>,
    wakefulness: Wakefulness,
    last_wake_time: Ms,
    last_sleep_time: Ms,
    last_user_activity_time: Ms,
    last_user_activity_time_no_change_lights: Ms,
    last_sleep_reason: i32,
    last_shutdown_reason: i32,
    system_ready: bool,
    boot_completed: bool,
    plugged: i32, // BATTERY_PLUGGED_* bits currently powering the device
    stay_on_setting: i32,
    device_idle_mode: bool,
    device_idle_whitelist: BTreeSet<i32>,
    device_idle_temp_whitelist: BTreeSet<i32>,
    force_disable_wakelocks: bool,
    brightness_boost_until: Option<Ms>,
    // derived state (last published to the shell)
    screen_state: ScreenState,
    cpu_held: bool,
    next_tick: Option<Ms>,
    ambient_suppressed: BTreeSet<String>,
    effects: Vec<PowerEffect>,
}

impl PowerManagerCore {
    pub fn new(cfg: PowerConfig, now: Ms) -> Self {
        let awake = cfg.start_awake;
        let stay_on = cfg.stay_on_while_plugged_in;
        let mut p = PowerManagerCore {
            cfg,
            wake_locks: Vec::new(),
            uid_state: BTreeMap::new(),
            wakefulness: if awake { Wakefulness::Awake } else { Wakefulness::Asleep },
            last_wake_time: now,
            last_sleep_time: 0,
            last_user_activity_time: now,
            last_user_activity_time_no_change_lights: 0,
            last_sleep_reason: GO_TO_SLEEP_REASON_UNKNOWN,
            last_shutdown_reason: SHUTDOWN_REASON_UNKNOWN,
            system_ready: true,
            boot_completed: true,
            plugged: 0,
            stay_on_setting: stay_on,
            device_idle_mode: false,
            device_idle_whitelist: BTreeSet::new(),
            device_idle_temp_whitelist: BTreeSet::new(),
            force_disable_wakelocks: false,
            brightness_boost_until: None,
            screen_state: ScreenState::Off,
            cpu_held: false,
            next_tick: None,
            ambient_suppressed: BTreeSet::new(),
            effects: Vec::new(),
        };
        p.update_power_state(now, true);
        p
    }

    pub fn take_effects(&mut self) -> Vec<PowerEffect> {
        std::mem::take(&mut self.effects)
    }
    pub fn config(&self) -> &PowerConfig {
        &self.cfg
    }
    pub fn wake_locks(&self) -> &[WakeLock] {
        &self.wake_locks
    }
    pub fn wakefulness(&self) -> Wakefulness {
        self.wakefulness
    }
    pub fn screen_state(&self) -> ScreenState {
        self.screen_state
    }
    pub fn cpu_wake_lock_held(&self) -> bool {
        self.cpu_held
    }
    pub fn last_sleep_reason(&self) -> i32 {
        self.last_sleep_reason
    }

    // ---- boot --------------------------------------------------------------------------------
    pub fn set_system_ready(&mut self, ready: bool) {
        self.system_ready = ready;
    }
    pub fn set_boot_completed(&mut self, done: bool, now: Ms) {
        self.boot_completed = done;
        self.update_power_state(now, false);
    }

    // ---- wake locks (IPowerManager.acquireWakeLock*, releaseWakeLock) -----------------------------

    /// `acquireWakeLock` / `acquireWakeLockWithUid` / `acquireWakeLockAsync`.
    /// Validation order follows `PowerManagerService.BinderService.acquireWakeLock`.
    pub fn acquire_wake_lock(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, req: AcquireRequest) -> JResult<()> {
        let Some(token) = req.lock else {
            return Err(Exception::illegal_argument("lock must not be null"));
        };
        let Some(package) = req.package_name.clone() else {
            return Err(Exception::illegal_argument("packageName must not be null"));
        };
        validate_wake_lock_parameters(req.flags, req.tag.as_deref())?;
        h.enforce(c, perm::WAKE_LOCK, "")?;
        if req.flags & DOZE_WAKE_LOCK != 0 {
            h.enforce(c, perm::DEVICE_POWER, "")?;
        }
        if req.flags & SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK != 0 {
            // flag enable_early_screen_timeout_detector = true in the shipped image
            h.enforce(c, perm::SCREEN_TIMEOUT_OVERRIDE, "")?;
        }
        let mut ws = req.work_source.clone();
        if let Some(w) = &ws {
            if !w.is_empty() {
                h.enforce(c, perm::UPDATE_DEVICE_STATS, "")?;
            } else {
                ws = None;
            }
        }
        let (mut uid, mut pid) = (c.uid, c.pid);
        if req.flags & SYSTEM_WAKELOCK != 0 {
            h.enforce(c, perm::DEVICE_POWER, "")?;
            let mut w = WorkSource::with_uid_and_name(c.uid, &package);
            if let Some(extra) = ws {
                w.uids.extend(extra.uids);
                w.names.extend(extra.names);
            }
            ws = Some(w);
            uid = userhandle::SYSTEM_UID;
            pid = 0;
        }
        // acquireWakeLockInternal
        if req.display_id != INVALID_DISPLAY {
            match h.display_access(req.display_id, uid) {
                DisplayAccess::Missing => return Ok(()), // Slog.wtf + return
                DisplayAccess::Denied => return Err(Exception::security("Caller does not have access to display")),
                DisplayAccess::Allowed => {}
            }
        }
        let tag = req.tag.clone().unwrap_or_default();
        if let Some(i) = self.wake_locks.iter().position(|w| w.token == token) {
            // "Update existing wake lock. This shouldn't happen but is harmless."
            let wl = &mut self.wake_locks[i];
            wl.flags = req.flags;
            wl.tag = tag;
            wl.package_name = package;
            wl.work_source = ws;
            wl.history_tag = req.history_tag.clone();
            wl.owner_uid = uid;
            wl.owner_pid = pid;
        } else {
            let st = self.uid_state.entry(uid).or_insert(UidState { proc_state: procstate::NONEXISTENT, active: false, num_wake_locks: 0 });
            st.num_wake_locks += 1;
            let mut wl = WakeLock {
                token,
                flags: req.flags,
                tag,
                package_name: package.clone(),
                work_source: ws,
                history_tag: req.history_tag.clone(),
                owner_uid: uid,
                owner_pid: pid,
                display_id: req.display_id,
                acquired_at: now,
                expires_at: req.timeout_ms.map(|t| now + t.max(0)),
                disabled: false,
                frozen: false,
                notified: false,
            };
            wl.disabled = self.compute_disabled(&wl);
            self.wake_locks.push(wl);
            if !self.wake_locks.last().unwrap().disabled {
                self.notify_acquired(self.wake_locks.len() - 1);
            }
        }
        // applyWakeLockFlagsOnAcquireLocked
        let (flags, tag_s, owner_uid, owner_pid) = {
            let w = self.wake_locks.iter().find(|w| w.token == token).unwrap();
            (w.flags, w.tag.clone(), w.owner_uid, w.owner_pid)
        };
        if flags & ACQUIRE_CAUSES_WAKEUP != 0 && is_screen_lock(flags) {
            let (op_pkg, op_uid) = {
                let w = self.wake_locks.iter().find(|w| w.token == token).unwrap();
                match &w.work_source {
                    Some(ws) if !ws.is_empty() => (ws.names[0].clone().unwrap_or(w.package_name.clone()), ws.uids[0]),
                    _ => (w.package_name.clone(), owner_uid),
                }
            };
            if h.acquire_causes_wakeup_allowed(&op_pkg, op_uid, owner_pid) {
                self.wake_up_internal(now, now, WAKE_REASON_APPLICATION, Some(tag_s), op_uid);
            }
        }
        self.update_power_state(now, false);
        Ok(())
    }

    /// `releaseWakeLock(lock, flags)`: unknown locks are silently ignored (as in Android).
    pub fn release_wake_lock(&mut self, now: Ms, lock: u64, flags: i32) {
        let Some(i) = self.wake_locks.iter().position(|w| w.token == lock) else { return };
        let _ = flags & RELEASE_FLAG_WAIT_FOR_NO_PROXIMITY; // no proximity sensor modelled
        self.remove_wake_lock(now, i);
        self.update_power_state(now, false);
    }

    /// The wake lock's binder died (`handleWakeLockDeath`).
    pub fn wake_lock_died(&mut self, now: Ms, lock: u64) {
        self.release_wake_lock(now, lock, 0);
    }

    /// `updateWakeLockUids`: sets the work source to the given uids.
    pub fn update_wake_lock_uids(&mut self, now: Ms, lock: u64, uids: Option<&[i32]>) -> JResult<()> {
        let ws = uids.filter(|u| !u.is_empty()).map(|u| WorkSource::new(u.to_vec()));
        self.update_wake_lock_work_source(now, lock, ws, None)
    }

    /// `updateWakeLockWorkSource`: IllegalArgumentException when the lock is not active.
    pub fn update_wake_lock_work_source(&mut self, now: Ms, lock: u64, ws: Option<WorkSource>, history_tag: Option<String>) -> JResult<()> {
        let Some(wl) = self.wake_locks.iter_mut().find(|w| w.token == lock) else {
            return Err(Exception::illegal_argument(format!("Wake lock not active: {lock}")));
        };
        wl.work_source = ws.filter(|w| !w.is_empty());
        if history_tag.is_some() {
            wl.history_tag = history_tag;
        }
        self.update_power_state(now, false);
        Ok(())
    }

    /// `IBinder.FrozenStateChangeCallback`: the lock owner's process was frozen / unfrozen
    /// (`handleProcessFrozenStateChange`; flag `disable_frozen_process_wakelocks` = true).
    pub fn wake_lock_frozen_state_changed(&mut self, now: Ms, lock: u64, frozen: bool) {
        let Some(i) = self.wake_locks.iter().position(|w| w.token == lock) else { return };
        self.wake_locks[i].frozen = frozen;
        self.refresh_disabled_states(now);
    }

    fn override_lock_held(&self) -> bool {
        self.wake_locks.iter().any(|w| !w.disabled && wake_lock_level(w.flags) == SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK)
    }

    /// `releaseAllOverrideWakeLocks(reason)`
    fn release_all_override_wake_locks(&mut self, now: Ms, reason: i32) {
        let idx: Vec<usize> = self.wake_locks.iter().enumerate().filter(|(_, w)| wake_lock_level(w.flags) == SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK).map(|(i, _)| i).rev().collect();
        for i in idx {
            let token = self.wake_locks[i].token;
            self.remove_wake_lock(now, i);
            self.effects.push(PowerEffect::WakeLockReleasedByPolicy { token, reason });
        }
    }

    fn remove_wake_lock(&mut self, now: Ms, index: usize) {
        let wl = self.wake_locks.remove(index);
        if let Some(st) = self.uid_state.get_mut(&wl.owner_uid) {
            st.num_wake_locks = st.num_wake_locks.saturating_sub(1);
            if st.num_wake_locks == 0 && st.proc_state == procstate::NONEXISTENT {
                self.uid_state.remove(&wl.owner_uid);
            }
        }
        if wl.notified {
            self.effects.push(PowerEffect::WakeLockReleased { token: wl.token, tag: wl.tag.clone(), uid: wl.owner_uid, flags: wl.flags });
        }
        // applyWakeLockFlagsOnReleaseLocked
        if wl.flags & ON_AFTER_RELEASE != 0 && is_screen_lock(wl.flags) {
            self.user_activity_no_update(now, now, USER_ACTIVITY_EVENT_OTHER, USER_ACTIVITY_FLAG_NO_CHANGE_LIGHTS);
        }
    }

    fn notify_acquired(&mut self, i: usize) {
        let w = &mut self.wake_locks[i];
        if w.notified {
            return;
        }
        w.notified = true;
        let e = PowerEffect::WakeLockAcquired { token: w.token, tag: w.tag.clone(), uid: w.owner_uid, flags: w.flags, work_source: w.work_source.clone() };
        self.effects.push(e);
    }

    /// `isWakeLockLevelSupported(level)` (`isWakeLockLevelSupportedInternal`)
    pub fn is_wake_lock_level_supported(&self, h: &dyn PowerHost, level: i32, display_id: i32) -> bool {
        match level {
            PARTIAL_WAKE_LOCK | SCREEN_DIM_WAKE_LOCK | SCREEN_BRIGHT_WAKE_LOCK | FULL_WAKE_LOCK | DOZE_WAKE_LOCK | DRAW_WAKE_LOCK => true,
            PROXIMITY_SCREEN_OFF_WAKE_LOCK => self.system_ready && h.proximity_sensor_available(display_id),
            // enable_early_screen_timeout_detector = true: the policy exists once the system is ready
            SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK => self.system_ready,
            // PARTIAL_SLEEP: partial_sleep_wakelocks = false in the image
            _ => false,
        }
    }

    // ---- uid state (updateUidProcessStateInternal) ------------------------------------------------

    /// `uidActive` / `uidIdle` bookkeeping: the uid may run in the background (JobScheduler/ams).
    pub fn set_uid_active(&mut self, now: Ms, uid: i32, active: bool) {
        let st = self.uid_state.entry(uid).or_insert(UidState { proc_state: procstate::NONEXISTENT, active: false, num_wake_locks: 0 });
        st.active = active;
        self.refresh_disabled_states(now);
    }

    /// `updateUidProcessStateInternal`: a uid's process state changed (cached -> its partial
    /// wake locks get disabled when `NO_CACHED_WAKE_LOCKS`).
    pub fn update_uid_process_state(&mut self, now: Ms, uid: i32, proc_state: i32) {
        let st = self.uid_state.entry(uid).or_insert(UidState { proc_state: procstate::NONEXISTENT, active: false, num_wake_locks: 0 });
        st.proc_state = proc_state;
        self.refresh_disabled_states(now);
    }

    /// `uidGone`: forget the uid state (locks stay, treated as NONEXISTENT = never disabled).
    pub fn uid_gone(&mut self, now: Ms, uid: i32) {
        if let Some(st) = self.uid_state.get_mut(&uid) {
            st.proc_state = procstate::NONEXISTENT;
            st.active = false;
            if st.num_wake_locks == 0 {
                self.uid_state.remove(&uid);
            }
        }
        self.refresh_disabled_states(now);
    }

    pub fn uid_process_state(&self, uid: i32) -> i32 {
        self.uid_state.get(&uid).map(|s| s.proc_state).unwrap_or(procstate::NONEXISTENT)
    }

    /// `setDeviceIdleMode(true)`: partial wake locks of non-allowlisted background uids stop.
    pub fn set_device_idle_mode(&mut self, now: Ms, idle: bool) {
        self.device_idle_mode = idle;
        self.refresh_disabled_states(now);
    }
    /// `setDeviceIdleWhitelist(appids)` / `setDeviceIdleTempWhitelist(appids)`
    pub fn set_device_idle_whitelist(&mut self, now: Ms, appids: &[i32]) {
        self.device_idle_whitelist = appids.iter().copied().collect();
        self.refresh_disabled_states(now);
    }
    pub fn set_device_idle_temp_whitelist(&mut self, now: Ms, appids: &[i32]) {
        self.device_idle_temp_whitelist = appids.iter().copied().collect();
        self.refresh_disabled_states(now);
    }
    /// `setForceDisableWakelocks` (test hook of Android: `mForceDisableWakelocks`).
    pub fn set_force_disable_wakelocks(&mut self, now: Ms, v: bool) {
        self.force_disable_wakelocks = v;
        self.refresh_disabled_states(now);
    }

    /// `setWakeLockDisabledStateLocked`
    fn compute_disabled(&self, wl: &WakeLock) -> bool {
        let st = self.uid_state.get(&wl.owner_uid);
        let (proc_state, active) = st.map(|s| (s.proc_state, s.active)).unwrap_or((procstate::NONEXISTENT, false));
        if wl.frozen {
            return true; // setWakeLockDisabledStateLocked: isFrozenLocked() => disabled
        }
        if wake_lock_level(wl.flags) == PARTIAL_WAKE_LOCK {
            let mut disabled = false;
            let app_id = userhandle::get_app_id(wl.owner_uid);
            if app_id >= userhandle::FIRST_APPLICATION_UID {
                if self.cfg.no_cached_wake_locks {
                    disabled = !active && proc_state != procstate::NONEXISTENT && proc_state > procstate::RECEIVER;
                }
                if self.device_idle_mode
                    && !self.device_idle_whitelist.contains(&app_id)
                    && !self.device_idle_temp_whitelist.contains(&app_id)
                    && proc_state != procstate::NONEXISTENT
                    && proc_state > procstate::BOUND_FOREGROUND_SERVICE
                {
                    disabled = true;
                }
            }
            if self.force_disable_wakelocks {
                disabled = true;
            }
            disabled
        } else if self.cfg.disable_screen_wake_locks_while_cached && is_screen_lock(wl.flags) {
            let app_id = userhandle::get_app_id(wl.owner_uid);
            self.cfg.no_cached_wake_locks
                && app_id >= userhandle::FIRST_APPLICATION_UID
                && !active
                && proc_state != procstate::NONEXISTENT
                && proc_state >= procstate::TOP_SLEEPING
        } else {
            false
        }
    }

    fn refresh_disabled_states(&mut self, now: Ms) {
        let mut changed = false;
        for i in 0..self.wake_locks.len() {
            let l = wake_lock_level(self.wake_locks[i].flags);
            if !(l == PARTIAL_WAKE_LOCK || is_screen_lock(self.wake_locks[i].flags)) {
                continue;
            }
            let d = self.compute_disabled(&self.wake_locks[i]);
            if d != self.wake_locks[i].disabled {
                self.wake_locks[i].disabled = d;
                changed = true;
                if d {
                    let w = &mut self.wake_locks[i];
                    if w.notified {
                        w.notified = false;
                        let e = PowerEffect::WakeLockReleased { token: w.token, tag: w.tag.clone(), uid: w.owner_uid, flags: w.flags };
                        self.effects.push(e);
                    }
                } else {
                    self.notify_acquired(i);
                }
            }
        }
        if changed {
            self.update_power_state(now, false);
        }
    }

    // ---- wakefulness ----------------------------------------------------------------------------

    pub fn is_interactive(&self) -> bool {
        self.wakefulness == Wakefulness::Awake
    }
    pub fn is_display_interactive(&self, display_id: i32) -> bool {
        display_id == DEFAULT_DISPLAY && self.is_interactive()
    }
    /// `PowerManager.isScreenOn()` is the same as `isInteractive()` in `IPowerManager`.
    pub fn is_screen_on(&self) -> bool {
        self.is_interactive()
    }

    /// `userActivity(displayId, time, event, flags)`: requires DEVICE_POWER or USER_ACTIVITY, else
    /// silently ignored (a rate-limited warning in Android). A future `time` is dropped (`wtf`).
    pub fn user_activity(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, display_id: i32, event_time: Ms, event: i32, flags: i32) {
        if !h.has_permission(c.uid, c.pid, perm::DEVICE_POWER) && !h.has_permission(c.uid, c.pid, perm::USER_ACTIVITY) {
            return;
        }
        if event_time > now {
            return;
        }
        if display_id != INVALID_DISPLAY && display_id != DEFAULT_DISPLAY {
            return; // unknown display => displayInfo == null => return
        }
        if self.user_activity_no_update(now, event_time, event, flags) {
            self.update_power_state(now, false);
        }
    }

    /// Internal user activity from the input pipeline (touch / key): `userActivityFromNative`.
    pub fn user_activity_from_input(&mut self, now: Ms, event: i32) {
        if self.user_activity_no_update(now, now, event, 0) {
            self.update_power_state(now, false);
        }
    }

    fn user_activity_no_update(&mut self, _now: Ms, event_time: Ms, event: i32, flags: i32) -> bool {
        if event_time < self.last_sleep_time || event_time < self.last_wake_time || !self.system_ready {
            return false;
        }
        // ScreenTimeoutOverridePolicy.onUserActivity
        if self.override_lock_held() && flags & USER_ACTIVITY_FLAG_INDIRECT == 0 {
            let reason = match event {
                USER_ACTIVITY_EVENT_ATTENTION => Some(RELEASE_REASON_USER_ACTIVITY_ATTENTION),
                USER_ACTIVITY_EVENT_OTHER => Some(RELEASE_REASON_USER_ACTIVITY_OTHER),
                USER_ACTIVITY_EVENT_BUTTON => Some(RELEASE_REASON_USER_ACTIVITY_BUTTON),
                USER_ACTIVITY_EVENT_TOUCH => Some(RELEASE_REASON_USER_ACTIVITY_TOUCH),
                USER_ACTIVITY_EVENT_ACCESSIBILITY => Some(RELEASE_REASON_USER_ACTIVITY_ACCESSIBILITY),
                _ => None,
            };
            if let Some(r) = reason {
                self.release_all_override_wake_locks(event_time.max(0), r);
            }
        }
        if self.wakefulness == Wakefulness::Asleep || flags & USER_ACTIVITY_FLAG_INDIRECT != 0 {
            return false;
        }
        if flags & USER_ACTIVITY_FLAG_NO_CHANGE_LIGHTS != 0 {
            if event_time > self.last_user_activity_time_no_change_lights && event_time > self.last_user_activity_time {
                self.last_user_activity_time_no_change_lights = event_time;
                return true;
            }
        } else if event_time > self.last_user_activity_time {
            self.last_user_activity_time = event_time;
            return true;
        }
        false
    }

    /// `wakeUp(time, reason, details, opPackageName)`: DEVICE_POWER; future time -> IAE.
    pub fn wake_up(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, event_time: Ms, reason: i32, details: Option<&str>, _op_package: Option<&str>) -> JResult<()> {
        Self::validate_wakeup_is_eligible(h, c, now, event_time)?;
        self.wake_up_internal(now, event_time, reason, details.map(str::to_string), c.uid);
        self.update_power_state(now, false);
        Ok(())
    }

    fn validate_wakeup_is_eligible(h: &dyn PowerHost, c: Caller, now: Ms, event_time: Ms) -> JResult<()> {
        if event_time > now {
            return Err(Exception::illegal_argument("event time must not be in the future"));
        }
        h.enforce(c, perm::DEVICE_POWER, "")
    }

    fn wake_up_internal(&mut self, _now: Ms, event_time: Ms, reason: i32, details: Option<String>, uid: i32) -> bool {
        // PowerGroup.wakeUpLocked
        if event_time < self.last_sleep_time || self.wakefulness == Wakefulness::Awake || !self.boot_completed || !self.system_ready {
            return false;
        }
        self.wakefulness = Wakefulness::Awake;
        self.last_wake_time = event_time;
        // updateGlobalWakefulnessLocked: AWAKE => userActivityNoUpdateLocked(OTHER at eventTime)
        self.last_user_activity_time = event_time;
        self.effects.push(PowerEffect::Woke { reason, details, uid });
        true
    }

    /// `goToSleep(time, reason, flags)`: DEVICE_POWER; future time -> IAE.
    /// `GO_TO_SLEEP_FLAG_SOFT_SLEEP` never sleeps; a screen wake lock blocks nothing for explicit
    /// sleeps (it only keeps the *timeout* from sleeping).
    pub fn go_to_sleep(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, event_time: Ms, reason: i32, flags: i32) -> JResult<()> {
        if event_time > now {
            return Err(Exception::illegal_argument("event time must not be in the future"));
        }
        h.enforce(c, perm::DEVICE_POWER, "")?;
        if flags & GO_TO_SLEEP_FLAG_SOFT_SLEEP != 0 {
            return Ok(());
        }
        self.sleep_internal(event_time, reason, c.uid);
        self.update_power_state(now, false);
        Ok(())
    }

    fn sleep_internal(&mut self, event_time: Ms, reason: i32, uid: i32) -> bool {
        // PowerGroup.sleepLocked
        if event_time < self.last_wake_time || self.wakefulness == Wakefulness::Asleep || !self.boot_completed || !self.system_ready {
            return false;
        }
        self.wakefulness = Wakefulness::Asleep;
        self.last_sleep_time = event_time;
        self.last_sleep_reason = reason;
        // ScreenTimeoutOverridePolicy.onWakefulnessChange: non-interactive releases the override locks
        if self.override_lock_held() {
            self.release_all_override_wake_locks(event_time, RELEASE_REASON_NON_INTERACTIVE);
        }
        self.effects.push(PowerEffect::Slept { reason, uid });
        true
    }

    /// `nap(time)`: DEVICE_POWER; dreams are not supported -> accepted, no state change.
    pub fn nap(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, event_time: Ms) -> JResult<()> {
        if event_time > now {
            return Err(Exception::illegal_argument("event time must not be in the future"));
        }
        h.enforce(c, perm::DEVICE_POWER, "")
    }

    /// `boostScreenBrightness(time)`
    pub fn boost_screen_brightness(&mut self, h: &dyn PowerHost, c: Caller, now: Ms, event_time: Ms) -> JResult<()> {
        if event_time > now {
            return Err(Exception::illegal_argument("event time must not be in the future"));
        }
        h.enforce(c, perm::DEVICE_POWER, "")?;
        if !self.system_ready || self.wakefulness == Wakefulness::Asleep {
            return Ok(());
        }
        self.brightness_boost_until = Some(event_time + SCREEN_BRIGHTNESS_BOOST_TIMEOUT_MS);
        self.effects.push(PowerEffect::ScreenBrightnessBoost { active: true });
        self.update_power_state(now, false);
        Ok(())
    }
    pub fn is_screen_brightness_boosted(&self) -> bool {
        self.brightness_boost_until.is_some()
    }

    // ---- settings / inputs from other cores -----------------------------------------------------

    /// `Settings.System.SCREEN_OFF_TIMEOUT` changed.
    pub fn set_screen_off_timeout_setting(&mut self, now: Ms, ms: Ms) {
        self.cfg.screen_off_timeout_setting = ms;
        self.update_power_state(now, false);
    }
    /// `Settings.Global.STAY_ON_WHILE_PLUGGED_IN` (what `setStayOnSetting` writes).
    pub fn set_stay_on_while_plugged_in(&mut self, now: Ms, bits: i32) {
        self.stay_on_setting = bits;
        self.update_power_state(now, false);
    }
    /// `setStayOnSetting(val)` binder method: root or WRITE_SETTINGS holder, adapter checks the
    /// appop (`can_write_settings`); returns silently when not allowed.
    pub fn set_stay_on_setting(&mut self, c: Caller, can_write_settings: bool, now: Ms, val: i32) {
        if c.uid != userhandle::ROOT_UID && !can_write_settings {
            return;
        }
        self.set_stay_on_while_plugged_in(now, val);
    }
    /// The battery core says which plug types now power the device (`BatteryManagerInternal.isPowered`).
    /// A plug-in while asleep wakes the device (`WAKE_REASON_PLUGGED_IN`) only if stay-on applies.
    pub fn set_plugged(&mut self, now: Ms, plug_type: i32) {
        let was = self.plugged;
        self.plugged = plug_type;
        if plug_type != 0 && was == 0 && self.stay_on_setting & plug_type != 0 {
            self.wake_up_internal(now, now, WAKE_REASON_PLUGGED_IN, Some("android.server.power:PLUGGED:true".into()), userhandle::SYSTEM_UID);
        }
        self.update_power_state(now, false);
    }

    fn stay_on(&self) -> bool {
        self.stay_on_setting != 0 && (self.plugged & self.stay_on_setting) != 0
    }

    // ---- derived state --------------------------------------------------------------------------

    /// The effective screen off timeout (`getScreenOffTimeoutLocked`).
    pub fn screen_off_timeout(&self) -> Ms {
        let mut t = self.cfg.screen_off_timeout_setting;
        let sleep = self.cfg.sleep_timeout;
        if sleep >= 0 {
            t = t.min(sleep);
        }
        t.max(self.cfg.minimum_screen_off_timeout)
    }
    /// `getScreenDimDurationLocked`
    pub fn screen_dim_duration(&self) -> Ms {
        let t = self.screen_off_timeout();
        self.cfg.maximum_screen_dim_duration.min((t as f64 * self.cfg.maximum_screen_dim_ratio) as Ms)
    }

    /// Summary of enabled wake locks (`updateWakeLockSummaryLocked` + `adjustWakeLockSummary`).
    fn wake_lock_summary(&self) -> WakeSummary {
        let mut s = WakeSummary::default();
        for w in self.wake_locks.iter().filter(|w| !w.disabled) {
            match wake_lock_level(w.flags) {
                PARTIAL_WAKE_LOCK => s.cpu = true,
                FULL_WAKE_LOCK | SCREEN_BRIGHT_WAKE_LOCK => s.bright = true,
                SCREEN_DIM_WAKE_LOCK => s.dim = true,
                PROXIMITY_SCREEN_OFF_WAKE_LOCK => s.proximity = true,
                DOZE_WAKE_LOCK => s.doze = true,
                DRAW_WAKE_LOCK => s.draw = true,
                SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK => s.timeout_override = true,
                _ => {}
            }
        }
        // adjustWakeLockSummary: DOZE/DRAW only matter while dozing, which this model never enters
        s.doze = false;
        s.draw = false;
        if self.wakefulness == Wakefulness::Asleep {
            s.bright = false;
            s.dim = false;
            s.proximity = false;
        }
        if (s.bright || s.dim) && self.wakefulness == Wakefulness::Awake {
            s.cpu = true;
            s.stay_awake = true;
        }
        s
    }

    /// `updateUserActivitySummaryLocked`: (summary, next timeout)
    fn user_activity_summary(&self, now: Ms) -> (UserActivity, Option<Ms>) {
        if self.wakefulness == Wakefulness::Asleep {
            return (UserActivity::None, None);
        }
        // getDefaultGroupScreenOffTimeoutOverrideLocked: the override lock caps the timeout
        let mut off = self.screen_off_timeout();
        if self.override_lock_held() && self.cfg.screen_timeout_override >= self.cfg.minimum_screen_off_timeout {
            off = off.min(self.cfg.screen_timeout_override);
        }
        let dim = self.cfg.maximum_screen_dim_duration.min((off as f64 * self.cfg.maximum_screen_dim_ratio) as Ms);
        let mut summary = UserActivity::None;
        let mut next = None;
        if self.last_user_activity_time >= self.last_wake_time {
            let t = self.last_user_activity_time + off - dim;
            if now < t {
                summary = UserActivity::Bright;
                next = Some(t);
            } else {
                let t = self.last_user_activity_time + off;
                if now < t {
                    summary = UserActivity::Dim;
                    next = Some(t);
                }
            }
        }
        if summary == UserActivity::None && self.last_user_activity_time_no_change_lights >= self.last_wake_time {
            let t = self.last_user_activity_time_no_change_lights + off;
            if now < t {
                // `isPolicyBrightLocked` / `isPolicyDimLocked`: keep the current policy
                match self.screen_state {
                    ScreenState::On => summary = UserActivity::Bright,
                    ScreenState::Dim => summary = UserActivity::Dim,
                    ScreenState::Off => {}
                }
                next = Some(t);
            }
        }
        (summary, next)
    }

    /// Recompute everything and queue effects (`updatePowerStateLocked`).
    fn update_power_state(&mut self, now: Ms, force: bool) {
        // ScreenTimeoutOverridePolicy.checkScreenWakeLock: any (raw) screen wake lock releases the override locks
        if self.override_lock_held() && self.wake_locks.iter().any(|w| !w.disabled && is_screen_lock(w.flags)) {
            self.release_all_override_wake_locks(now, RELEASE_REASON_SCREEN_LOCK);
        }
        // brightness boost expiry
        if let Some(until) = self.brightness_boost_until {
            if now >= until {
                self.brightness_boost_until = None;
                self.effects.push(PowerEffect::ScreenBrightnessBoost { active: false });
            }
        }
        // wakefulness: bed time?
        for _ in 0..2 {
            let ws = self.wake_lock_summary();
            let (ua, _) = self.user_activity_summary(now);
            if self.wakefulness == Wakefulness::Awake && self.boot_completed {
                let kept = self.stay_on()
                    || ws.stay_awake
                    || ua != UserActivity::None
                    || self.brightness_boost_until.is_some();
                if !kept {
                    // Android: dozes first if allowed; Rubisco has no doze/dream => sleeps.
                    self.sleep_internal(now, GO_TO_SLEEP_REASON_TIMEOUT, userhandle::SYSTEM_UID);
                }
            }
        }
        let ws = self.wake_lock_summary();
        let (ua, ua_next) = self.user_activity_summary(now);
        // display policy
        let new_state = if self.wakefulness == Wakefulness::Asleep {
            ScreenState::Off
        } else if ws.bright || self.stay_on() || self.brightness_boost_until.is_some() || ua == UserActivity::Bright {
            ScreenState::On
        } else if ws.dim || ua == UserActivity::Dim {
            ScreenState::Dim
        } else {
            // awake but nothing keeps the screen lit: sleeps in the next pass; keep lit meanwhile
            ScreenState::On
        };
        let was_interactive = self.screen_state != ScreenState::Off;
        if force || new_state != self.screen_state {
            self.screen_state = new_state;
            self.effects.push(PowerEffect::SetScreenState { state: new_state });
            let now_interactive = new_state != ScreenState::Off;
            if force || now_interactive != was_interactive {
                self.effects.push(PowerEffect::SetInteractive(now_interactive));
            }
            if !force && now_interactive != was_interactive {
                // Notifier.onWakeUp / onGoToSleep -> ACTION_SCREEN_ON / ACTION_SCREEN_OFF
                let action = if now_interactive { "android.intent.action.SCREEN_ON" } else { "android.intent.action.SCREEN_OFF" };
                let mut b = BroadcastIntent::new(action, userhandle::USER_ALL);
                b.flags = crate::common::intent_flags::FLAG_RECEIVER_REGISTERED_ONLY | crate::common::intent_flags::FLAG_RECEIVER_FOREGROUND;
                self.effects.push(PowerEffect::Broadcast(b));
            }
        }
        // CPU wake lock
        let cpu = ws.cpu;
        if cpu != self.cpu_held {
            self.cpu_held = cpu;
            self.effects.push(PowerEffect::CpuWakeLock { held: cpu });
        }
        // next tick: user activity timeout, brightness boost, wake lock expiry
        let mut next = ua_next;
        for t in self.wake_locks.iter().filter_map(|w| w.expires_at) {
            next = Some(next.map_or(t, |n| n.min(t)));
        }
        if let Some(b) = self.brightness_boost_until {
            next = Some(next.map_or(b, |n| n.min(b)));
        }
        if next != self.next_tick {
            self.next_tick = next;
            self.effects.push(PowerEffect::ScheduleTick { at: next });
        }
    }

    /// Time-driven transitions: wake lock expiry, user inactivity timeouts, brightness boost.
    pub fn tick(&mut self, now: Ms) {
        let expired: Vec<usize> =
            self.wake_locks.iter().enumerate().filter(|(_, w)| w.expires_at.map_or(false, |e| e <= now)).map(|(i, _)| i).rev().collect();
        for i in expired {
            self.remove_wake_lock(now, i);
        }
        self.update_power_state(now, false);
    }

    pub fn next_tick(&self) -> Option<Ms> {
        self.next_tick
    }

    // ---- reboot / shutdown ---------------------------------------------------------------------------

    /// `reboot(confirm, reason, wait)`: REBOOT, plus RECOVERY for recovery reasons.
    pub fn reboot(&mut self, h: &dyn PowerHost, c: Caller, confirm: bool, reason: Option<&str>, wait: bool) -> JResult<()> {
        h.enforce(c, perm::REBOOT, "")?;
        if matches!(reason, Some(REBOOT_RECOVERY) | Some(REBOOT_RECOVERY_UPDATE)) {
            h.enforce(c, "android.permission.RECOVERY", "")?;
        }
        self.effects.push(PowerEffect::Reboot { confirm, reason: reason.map(str::to_string), wait });
        Ok(())
    }
    pub fn reboot_safe_mode(&mut self, h: &dyn PowerHost, c: Caller, confirm: bool, wait: bool) -> JResult<()> {
        h.enforce(c, perm::REBOOT, "")?;
        self.effects.push(PowerEffect::RebootSafeMode { confirm, wait });
        Ok(())
    }
    pub fn shutdown(&mut self, h: &dyn PowerHost, c: Caller, confirm: bool, reason: Option<&str>, wait: bool) -> JResult<()> {
        h.enforce(c, perm::REBOOT, "")?;
        self.effects.push(PowerEffect::Shutdown { confirm, reason: reason.map(str::to_string), wait });
        Ok(())
    }
    /// `crash(message)`: REBOOT; the real service throws a RuntimeException on its own thread.
    pub fn crash(&mut self, h: &dyn PowerHost, c: Caller, message: &str) -> JResult<()> {
        h.enforce(c, perm::REBOOT, "")?;
        self.effects.push(PowerEffect::Crash { message: message.to_string() });
        Ok(())
    }
    pub fn get_last_shutdown_reason(&self) -> i32 {
        self.last_shutdown_reason
    }
    pub fn set_last_shutdown_reason(&mut self, r: i32) {
        self.last_shutdown_reason = r;
    }

    // ---- brightness constraints ---------------------------------------------------------------------

    /// `getBrightnessConstraint`: PowerManager float brightness bounds (config of the device).
    pub fn get_brightness_constraint(&self, constraint: i32) -> f32 {
        match constraint {
            BRIGHTNESS_CONSTRAINT_TYPE_MINIMUM => 0.0,
            BRIGHTNESS_CONSTRAINT_TYPE_MAXIMUM => 1.0,
            BRIGHTNESS_CONSTRAINT_TYPE_DEFAULT => 0.4,
            BRIGHTNESS_CONSTRAINT_TYPE_DIM => 0.05,
            _ => BRIGHTNESS_INVALID_FLOAT,
        }
    }

    // ---- idle / saver answers -------------------------------------------------------------------------

    pub fn is_device_idle_mode(&self) -> bool {
        self.device_idle_mode
    }
    pub fn is_light_device_idle_mode(&self) -> bool {
        false
    }
    /// `isPowerSaveMode()`: battery saver is never active.
    pub fn is_power_save_mode(&self) -> bool {
        false
    }
    pub fn is_battery_saver_supported(&self) -> bool {
        self.cfg.battery_saver_supported
    }
    pub fn get_power_save_state(&self, _service_type: i32) -> PowerSaveState {
        PowerSaveState::default()
    }
    /// `setPowerSaveModeEnabled`: POWER_SAVER or DEVICE_POWER; returns false (unsupported).
    pub fn set_power_save_mode_enabled(&mut self, h: &dyn PowerHost, c: Caller, _enabled: bool) -> JResult<bool> {
        if !h.has_permission(c.uid, c.pid, "android.permission.POWER_SAVER") {
            h.enforce(c, perm::DEVICE_POWER, "")?;
        }
        Ok(false)
    }
    pub fn are_auto_power_save_modes_enabled(&self) -> bool {
        false
    }
    pub fn get_power_save_mode_trigger(&self) -> i32 {
        0
    }
    pub fn is_ambient_display_available(&self) -> bool {
        self.cfg.ambient_display_available
    }
    /// `suppressAmbientDisplay(token, suppress)`: DEVICE_POWER-less in Android (`WRITE_DREAM_STATE`);
    /// tokens are tracked per caller uid.
    pub fn suppress_ambient_display(&mut self, c: Caller, token: &str, suppress: bool) {
        let key = format!("{}_{}", c.uid, token);
        if suppress {
            self.ambient_suppressed.insert(key);
        } else {
            self.ambient_suppressed.remove(&key);
        }
    }
    pub fn is_ambient_display_suppressed(&self) -> bool {
        !self.ambient_suppressed.is_empty()
    }
    pub fn is_ambient_display_suppressed_for_token(&self, c: Caller, token: &str) -> bool {
        self.ambient_suppressed.contains(&format!("{}_{}", c.uid, token))
    }
    pub fn set_attention_light(&mut self, h: &dyn PowerHost, c: Caller, on: bool, color: i32) -> JResult<()> {
        h.enforce(c, perm::DEVICE_POWER, "")?;
        self.effects.push(PowerEffect::AttentionLight { on, color });
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct WakeSummary {
    cpu: bool,
    bright: bool,
    dim: bool,
    proximity: bool,
    doze: bool,
    draw: bool,
    stay_awake: bool,
    timeout_override: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserActivity {
    None,
    Bright,
    Dim,
}

// ---- thermal (IThermalService) ---------------------------------------------------------------------

/// `Temperature.THROTTLING_*` / `PowerManager.THERMAL_STATUS_*`
pub const THERMAL_STATUS_NONE: i32 = 0;
pub const THERMAL_STATUS_LIGHT: i32 = 1;
pub const THERMAL_STATUS_MODERATE: i32 = 2;
pub const THERMAL_STATUS_SEVERE: i32 = 3;
pub const THERMAL_STATUS_CRITICAL: i32 = 4;
pub const THERMAL_STATUS_EMERGENCY: i32 = 5;
pub const THERMAL_STATUS_SHUTDOWN: i32 = 6;

/// `IThermalService` core: keeps the current status (host-fed), lists listeners.
#[derive(Debug, Default)]
pub struct ThermalCore {
    status: i32,
    listeners: Vec<u64>,
    effects: Vec<ThermalEffect>,
    headroom_forecast: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ThermalEffect {
    /// Call `IThermalStatusListener.onStatusChange(status)` on listener `id`.
    NotifyStatus { listener: u64, status: i32 },
}

impl ThermalCore {
    pub fn new() -> Self {
        ThermalCore { status: THERMAL_STATUS_NONE, listeners: Vec::new(), effects: Vec::new(), headroom_forecast: f32::NAN }
    }
    pub fn take_effects(&mut self) -> Vec<ThermalEffect> {
        std::mem::take(&mut self.effects)
    }
    /// `getCurrentThermalStatus`
    pub fn get_current_thermal_status(&self) -> i32 {
        self.status
    }
    /// Host input: the device throttling status changed.
    pub fn set_status(&mut self, status: i32) {
        if status != self.status {
            self.status = status;
            for l in &self.listeners {
                self.effects.push(ThermalEffect::NotifyStatus { listener: *l, status });
            }
        }
    }
    /// `registerThermalStatusListener`: returns true; the listener is told the status at once.
    pub fn register_thermal_status_listener(&mut self, listener: u64) -> bool {
        if !self.listeners.contains(&listener) {
            self.listeners.push(listener);
        }
        self.effects.push(ThermalEffect::NotifyStatus { listener, status: self.status });
        true
    }
    pub fn unregister_thermal_status_listener(&mut self, listener: u64) -> bool {
        let n = self.listeners.len();
        self.listeners.retain(|l| *l != listener);
        n != self.listeners.len()
    }
    /// `getThermalHeadroom(forecastSeconds)`: NaN when no thermal HAL data.
    pub fn get_thermal_headroom(&self, _forecast_seconds: i32) -> f32 {
        self.headroom_forecast
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;

    struct H {
        perms: Vec<&'static str>,
        wake_ok: bool,
    }
    impl PermissionHost for H {
        fn has_permission(&self, _: i32, _: i32, p: &str) -> bool {
            self.perms.contains(&p)
        }
    }
    impl PowerHost for H {
        fn acquire_causes_wakeup_allowed(&self, _: &str, _: i32, _: i32) -> bool {
            self.wake_ok
        }
        fn proximity_sensor_available(&self, _: i32) -> bool {
            true
        }
    }
    fn h(perms: &[&'static str]) -> H {
        H { perms: perms.to_vec(), wake_ok: true }
    }
    const APP: Caller = Caller::new(10_042, 777);
    const SYS: Caller = Caller::new(1000, 1);
    fn all() -> H {
        h(&[perm::WAKE_LOCK, perm::DEVICE_POWER, perm::USER_ACTIVITY, perm::REBOOT, perm::UPDATE_DEVICE_STATS, "android.permission.RECOVERY"])
    }
    fn core() -> PowerManagerCore {
        PowerManagerCore::new(PowerConfig::default(), 1_000)
    }
    fn screen_effects(fx: &[PowerEffect]) -> Vec<ScreenState> {
        fx.iter().filter_map(|e| if let PowerEffect::SetScreenState { state } = e { Some(*state) } else { None }).collect()
    }

    #[test]
    fn boots_awake_with_screen_on() {
        let mut p = core();
        assert!(p.is_interactive());
        assert_eq!(p.screen_state(), ScreenState::On);
        let fx = p.take_effects();
        assert_eq!(screen_effects(&fx), vec![ScreenState::On]);
    }

    #[test]
    fn validation_errors_match_android() {
        let mut p = core();
        let hh = all();
        let mut r = AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "pkg");
        r.lock = None;
        assert_eq!(p.acquire_wake_lock(&hh, APP, 0, r).unwrap_err().message, "lock must not be null");
        let mut r = AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "pkg");
        r.package_name = None;
        assert_eq!(p.acquire_wake_lock(&hh, APP, 0, r).unwrap_err().message, "packageName must not be null");
        let mut r = AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "pkg");
        r.tag = None;
        assert_eq!(p.acquire_wake_lock(&hh, APP, 0, r).unwrap_err().message, "The tag must not be null.");
        let r = AcquireRequest::new(1, 0x4, "t", "pkg"); // invalid level
        let e = p.acquire_wake_lock(&hh, APP, 0, r).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        assert_eq!(e.message, "Must specify a valid wake lock level.");
    }

    #[test]
    fn permission_rules() {
        let mut p = core();
        let none = h(&[]);
        assert_eq!(p.acquire_wake_lock(&none, APP, 0, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "p")).unwrap_err().kind, ExceptionKind::Security);
        let wl = h(&[perm::WAKE_LOCK]);
        assert!(p.acquire_wake_lock(&wl, APP, 0, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "p")).is_ok());
        // DOZE needs DEVICE_POWER
        assert!(p.acquire_wake_lock(&wl, APP, 0, AcquireRequest::new(2, DOZE_WAKE_LOCK, "t", "p")).is_err());
        // work source needs UPDATE_DEVICE_STATS
        let mut r = AcquireRequest::new(3, PARTIAL_WAKE_LOCK, "t", "p");
        r.work_source = Some(WorkSource::new(vec![10_001]));
        assert!(p.acquire_wake_lock(&wl, APP, 0, r.clone()).is_err());
        assert!(p.acquire_wake_lock(&h(&[perm::WAKE_LOCK, perm::UPDATE_DEVICE_STATS]), APP, 0, r).is_ok());
        // an empty work source is dropped silently
        let mut r = AcquireRequest::new(4, PARTIAL_WAKE_LOCK, "t", "p");
        r.work_source = Some(WorkSource::default());
        assert!(p.acquire_wake_lock(&wl, APP, 0, r).is_ok());
        assert!(p.wake_locks().iter().find(|w| w.token == 4).unwrap().work_source.is_none());
        // SYSTEM_WAKELOCK needs DEVICE_POWER and is attributed to system
        assert!(p.acquire_wake_lock(&wl, APP, 0, AcquireRequest::new(5, PARTIAL_WAKE_LOCK | SYSTEM_WAKELOCK, "t", "p")).is_err());
        assert!(p.acquire_wake_lock(&all(), APP, 0, AcquireRequest::new(5, PARTIAL_WAKE_LOCK | SYSTEM_WAKELOCK, "t", "p")).is_ok());
        let w = p.wake_locks().iter().find(|w| w.token == 5).unwrap();
        assert_eq!(w.owner_uid, 1000);
        assert_eq!(w.work_source.as_ref().unwrap().uids, vec![10_042]);
    }

    #[test]
    fn unsupported_levels() {
        let mut p = core();
        let hh = all();
        // partial_sleep_wakelocks = false in the image
        assert!(p.acquire_wake_lock(&hh, APP, 0, AcquireRequest::new(1, PARTIAL_SLEEP_WAKE_LOCK, "t", "p")).is_err());
        assert!(!p.is_wake_lock_level_supported(&hh, PARTIAL_SLEEP_WAKE_LOCK, 0));
        // enable_early_screen_timeout_detector = true: the override level is supported
        assert!(p.is_wake_lock_level_supported(&hh, SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK, 0));
        assert!(p.is_wake_lock_level_supported(&hh, FULL_WAKE_LOCK, 0));
        assert!(p.is_wake_lock_level_supported(&hh, PROXIMITY_SCREEN_OFF_WAKE_LOCK, 0));
        assert!(!p.is_wake_lock_level_supported(&AllowAllHost, PROXIMITY_SCREEN_OFF_WAKE_LOCK, 0));
        assert!(!p.is_wake_lock_level_supported(&hh, 0x1234, 0));
        p.set_system_ready(false);
        assert!(!p.is_wake_lock_level_supported(&hh, SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK, 0));
    }

    fn override_core(cfg_ms: Ms) -> PowerManagerCore {
        let mut cfg = PowerConfig::default();
        cfg.screen_timeout_override = cfg_ms;
        PowerManagerCore::new(cfg, 1_000)
    }
    fn acquire_override(p: &mut PowerManagerCore, token: u64, now: Ms) {
        let hh = h(&[perm::WAKE_LOCK, perm::SCREEN_TIMEOUT_OVERRIDE]);
        p.acquire_wake_lock(&hh, APP, now, AcquireRequest::new(token, SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK, "ovr", "com.app")).unwrap();
    }

    #[test]
    fn screen_timeout_override_needs_its_permission() {
        let mut p = core();
        let e = p.acquire_wake_lock(&h(&[perm::WAKE_LOCK]), APP, 0, AcquireRequest::new(1, SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK, "t", "p")).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        acquire_override(&mut p, 1, 1_100);
        assert_eq!(p.wake_locks().len(), 1);
    }

    #[test]
    fn screen_timeout_override_shortens_the_timeout_while_held() {
        let mut p = override_core(15_000);
        acquire_override(&mut p, 1, 1_100);
        // timeout is min(60 s, 15 s) = 15 s from the last activity (1000); dim = 20 % of 15 s = 3 s
        p.tick(1_000 + 11_999);
        assert_eq!(p.screen_state(), ScreenState::On);
        p.tick(1_000 + 12_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
        p.tick(1_000 + 15_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
        // the policy released the lock because the device went non-interactive
        assert!(p.wake_locks().is_empty());
        assert!(p.take_effects().contains(&PowerEffect::WakeLockReleasedByPolicy { token: 1, reason: RELEASE_REASON_NON_INTERACTIVE }));
    }

    #[test]
    fn override_config_below_minimum_is_ignored() {
        let mut p = override_core(5_000); // < 10 s minimum screen-off timeout
        acquire_override(&mut p, 1, 1_100);
        p.tick(1_000 + 59_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
        let mut p = override_core(-1);
        acquire_override(&mut p, 1, 1_100);
        p.tick(1_000 + 53_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
    }

    #[test]
    fn user_activity_releases_override_locks_with_reason() {
        for (event, reason) in [(USER_ACTIVITY_EVENT_TOUCH, RELEASE_REASON_USER_ACTIVITY_TOUCH), (USER_ACTIVITY_EVENT_BUTTON, RELEASE_REASON_USER_ACTIVITY_BUTTON), (USER_ACTIVITY_EVENT_OTHER, RELEASE_REASON_USER_ACTIVITY_OTHER), (USER_ACTIVITY_EVENT_ATTENTION, RELEASE_REASON_USER_ACTIVITY_ATTENTION), (USER_ACTIVITY_EVENT_ACCESSIBILITY, RELEASE_REASON_USER_ACTIVITY_ACCESSIBILITY)] {
            let mut p = override_core(15_000);
            acquire_override(&mut p, 7, 1_100);
            p.take_effects();
            p.user_activity(&all(), SYS, 2_000, DEFAULT_DISPLAY, 2_000, event, 0);
            assert!(p.wake_locks().is_empty(), "event {event}");
            assert!(p.take_effects().contains(&PowerEffect::WakeLockReleasedByPolicy { token: 7, reason }));
        }
    }

    #[test]
    fn indirect_or_other_activity_events_do_not_release_override_locks() {
        let mut p = override_core(15_000);
        acquire_override(&mut p, 7, 1_100);
        p.user_activity(&all(), SYS, 2_000, DEFAULT_DISPLAY, 2_000, USER_ACTIVITY_EVENT_TOUCH, USER_ACTIVITY_FLAG_INDIRECT);
        p.user_activity(&all(), SYS, 2_100, DEFAULT_DISPLAY, 2_100, 5, 0); // FACE_DOWN
        assert_eq!(p.wake_locks().len(), 1);
    }

    #[test]
    fn a_screen_wake_lock_releases_override_locks() {
        let mut p = override_core(15_000);
        acquire_override(&mut p, 7, 1_100);
        p.take_effects();
        p.acquire_wake_lock(&all(), APP, 1_200, AcquireRequest::new(8, SCREEN_DIM_WAKE_LOCK, "d", "com.app")).unwrap();
        assert_eq!(p.wake_locks().len(), 1);
        assert!(p.take_effects().contains(&PowerEffect::WakeLockReleasedByPolicy { token: 7, reason: RELEASE_REASON_SCREEN_LOCK }));
        // a partial lock does not
        let mut p = override_core(15_000);
        acquire_override(&mut p, 7, 1_100);
        p.acquire_wake_lock(&all(), APP, 1_200, AcquireRequest::new(8, PARTIAL_WAKE_LOCK, "c", "com.app")).unwrap();
        assert_eq!(p.wake_locks().len(), 2);
    }

    #[test]
    fn frozen_process_wake_locks_are_disabled_and_restored() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "sync", "c")).unwrap();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(2, FULL_WAKE_LOCK, "scr", "c")).unwrap();
        assert!(p.cpu_wake_lock_held());
        p.take_effects();
        p.wake_lock_frozen_state_changed(2_000, 1, true);
        assert!(p.wake_locks()[0].disabled && p.wake_locks()[0].frozen);
        assert!(p.take_effects().iter().any(|e| matches!(e, PowerEffect::WakeLockReleased { token: 1, .. })));
        // screen locks are covered too (they go through updateWakeLockDisabledStatesLocked)
        p.wake_lock_frozen_state_changed(2_100, 2, true);
        assert!(p.wake_locks()[1].disabled);
        p.wake_lock_frozen_state_changed(2_200, 1, false);
        assert!(!p.wake_locks()[0].disabled);
        p.wake_lock_frozen_state_changed(2_300, 99, true); // unknown: ignored
    }

    struct AllowAllHost;
    impl PermissionHost for AllowAllHost {
        fn has_permission(&self, _: i32, _: i32, _: &str) -> bool {
            true
        }
    }
    impl PowerHost for AllowAllHost {}

    #[test]
    fn partial_wake_lock_holds_cpu_only() {
        let mut p = core();
        p.take_effects();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "sync", "com.x")).unwrap();
        let fx = p.take_effects();
        assert!(fx.contains(&PowerEffect::CpuWakeLock { held: true }));
        assert!(fx.iter().any(|e| matches!(e, PowerEffect::WakeLockAcquired { tag, .. } if tag == "sync")));
        p.release_wake_lock(1_200, 1, 0);
        let fx = p.take_effects();
        assert!(fx.contains(&PowerEffect::CpuWakeLock { held: false }));
        assert!(fx.iter().any(|e| matches!(e, PowerEffect::WakeLockReleased { token: 1, .. })));
    }

    #[test]
    fn release_of_unknown_lock_is_a_noop() {
        let mut p = core();
        p.take_effects();
        p.release_wake_lock(1_100, 99, 0);
        assert!(p.take_effects().is_empty());
    }

    #[test]
    fn screen_times_out_to_dim_then_off_with_default_60s() {
        let mut p = core(); // user activity at 1000
        assert_eq!(p.screen_off_timeout(), 60_000);
        assert_eq!(p.screen_dim_duration(), 7_000);
        p.take_effects();
        p.tick(1_000 + 52_999);
        assert_eq!(p.screen_state(), ScreenState::On);
        p.tick(1_000 + 53_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
        p.tick(1_000 + 59_999);
        assert_eq!(p.screen_state(), ScreenState::Dim);
        p.tick(1_000 + 60_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
        assert!(!p.is_interactive());
        assert_eq!(p.last_sleep_reason(), GO_TO_SLEEP_REASON_TIMEOUT);
        let fx = p.take_effects();
        assert_eq!(screen_effects(&fx), vec![ScreenState::Dim, ScreenState::Off]);
        assert!(fx.iter().any(|e| matches!(e, PowerEffect::Broadcast(b) if b.action == "android.intent.action.SCREEN_OFF")));
        assert!(fx.contains(&PowerEffect::SetInteractive(false)));
    }

    #[test]
    fn next_tick_is_scheduled_at_the_dim_time() {
        let mut p = core();
        assert_eq!(p.next_tick(), Some(1_000 + 53_000));
        p.tick(54_000);
        assert_eq!(p.next_tick(), Some(1_000 + 60_000));
    }

    #[test]
    fn user_activity_extends_the_timeout() {
        let mut p = core();
        p.user_activity(&all(), SYS, 31_000, DEFAULT_DISPLAY, 31_000, USER_ACTIVITY_EVENT_TOUCH, 0);
        p.tick(1_000 + 60_000);
        assert_eq!(p.screen_state(), ScreenState::On);
        p.tick(31_000 + 60_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
    }

    #[test]
    fn user_activity_without_permission_is_ignored_and_future_is_dropped() {
        let mut p = core();
        p.user_activity(&h(&[]), APP, 31_000, DEFAULT_DISPLAY, 31_000, 0, 0);
        p.tick(61_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
        let mut p = core();
        p.user_activity(&all(), SYS, 31_000, DEFAULT_DISPLAY, 40_000, 0, 0); // eventTime > now
        p.tick(61_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
    }

    #[test]
    fn user_activity_while_asleep_does_not_wake() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, GO_TO_SLEEP_REASON_POWER_BUTTON, 0).unwrap();
        assert!(!p.is_interactive());
        p.user_activity(&all(), SYS, 3_000, DEFAULT_DISPLAY, 3_000, USER_ACTIVITY_EVENT_TOUCH, 0);
        assert!(!p.is_interactive());
    }

    #[test]
    fn go_to_sleep_and_wake_up_flow() {
        let mut p = core();
        p.take_effects();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, GO_TO_SLEEP_REASON_POWER_BUTTON, 0).unwrap();
        assert_eq!(p.wakefulness(), Wakefulness::Asleep);
        assert_eq!(p.last_sleep_reason(), GO_TO_SLEEP_REASON_POWER_BUTTON);
        let fx = p.take_effects();
        assert_eq!(screen_effects(&fx), vec![ScreenState::Off]);
        assert!(fx.contains(&PowerEffect::Slept { reason: GO_TO_SLEEP_REASON_POWER_BUTTON, uid: 1000 }));
        p.wake_up(&all(), SYS, 3_000, 3_000, WAKE_REASON_POWER_BUTTON, Some("btn"), Some("android")).unwrap();
        assert!(p.is_interactive());
        assert_eq!(p.screen_state(), ScreenState::On);
        let fx = p.take_effects();
        assert!(fx.iter().any(|e| matches!(e, PowerEffect::Broadcast(b) if b.action == "android.intent.action.SCREEN_ON")));
        // a fresh timeout starts at the wake time
        p.tick(3_000 + 59_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
    }

    #[test]
    fn sleep_wake_validation() {
        let mut p = core();
        assert_eq!(p.go_to_sleep(&all(), SYS, 2_000, 5_000, 0, 0).unwrap_err().message, "event time must not be in the future");
        assert_eq!(p.wake_up(&all(), SYS, 2_000, 5_000, 0, None, None).unwrap_err().kind, ExceptionKind::IllegalArgument);
        assert_eq!(p.go_to_sleep(&h(&[]), APP, 2_000, 2_000, 0, 0).unwrap_err().kind, ExceptionKind::Security);
        assert_eq!(p.wake_up(&h(&[]), APP, 2_000, 2_000, 0, None, None).unwrap_err().kind, ExceptionKind::Security);
        assert!(p.nap(&all(), SYS, 2_000, 2_000).is_ok());
        assert!(p.nap(&h(&[]), APP, 2_000, 2_000).is_err());
    }

    #[test]
    fn sleep_older_than_last_wake_is_ignored() {
        let mut p = core(); // last wake 1000
        p.go_to_sleep(&all(), SYS, 2_000, 900, GO_TO_SLEEP_REASON_APPLICATION, 0).unwrap();
        assert!(p.is_interactive());
    }

    #[test]
    fn soft_sleep_never_sleeps() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, GO_TO_SLEEP_FLAG_SOFT_SLEEP).unwrap();
        assert!(p.is_interactive());
    }

    #[test]
    fn wake_when_already_awake_is_noop() {
        let mut p = core();
        p.take_effects();
        p.wake_up(&all(), SYS, 2_000, 2_000, 0, None, None).unwrap();
        assert!(!p.take_effects().iter().any(|e| matches!(e, PowerEffect::Woke { .. })));
    }

    #[test]
    fn full_wake_lock_keeps_screen_on_past_timeout() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, FULL_WAKE_LOCK, "game", "com.g")).unwrap();
        p.tick(1_000 + 120_000);
        assert_eq!(p.screen_state(), ScreenState::On);
        assert!(p.is_interactive());
        // releasing it starts bed time right away: no activity within the timeout => off
        p.release_wake_lock(1_000 + 120_001, 1, 0);
        assert_eq!(p.screen_state(), ScreenState::Off);
    }

    #[test]
    fn screen_dim_wake_lock_keeps_dim() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, SCREEN_DIM_WAKE_LOCK, "d", "com.g")).unwrap();
        p.tick(1_000 + 70_000);
        assert_eq!(p.screen_state(), ScreenState::Dim);
        assert!(p.is_interactive());
    }

    #[test]
    fn partial_lock_does_not_keep_screen_on() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "cpu", "com.g")).unwrap();
        p.tick(1_000 + 60_000);
        assert_eq!(p.screen_state(), ScreenState::Off);
        assert!(p.cpu_wake_lock_held());
    }

    #[test]
    fn screen_locks_while_asleep_are_ignored() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        p.acquire_wake_lock(&all(), APP, 3_000, AcquireRequest::new(1, FULL_WAKE_LOCK, "x", "com.g")).unwrap();
        assert_eq!(p.screen_state(), ScreenState::Off);
        assert!(!p.is_interactive());
    }

    #[test]
    fn acquire_causes_wakeup_wakes_the_device() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        p.take_effects();
        p.acquire_wake_lock(&all(), APP, 3_000, AcquireRequest::new(1, FULL_WAKE_LOCK | ACQUIRE_CAUSES_WAKEUP, "alarm", "com.clock")).unwrap();
        assert!(p.is_interactive());
        assert_eq!(p.screen_state(), ScreenState::On);
        let fx = p.take_effects();
        assert!(fx.contains(&PowerEffect::Woke { reason: WAKE_REASON_APPLICATION, details: Some("alarm".into()), uid: 10_042 }));
    }

    #[test]
    fn acquire_causes_wakeup_denied_by_host() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        let hh = H { wake_ok: false, ..all() };
        p.acquire_wake_lock(&hh, APP, 3_000, AcquireRequest::new(1, FULL_WAKE_LOCK | ACQUIRE_CAUSES_WAKEUP, "alarm", "com.clock")).unwrap();
        assert!(!p.is_interactive());
    }

    #[test]
    fn acquire_causes_wakeup_ignored_for_partial_locks() {
        let mut p = core();
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        p.acquire_wake_lock(&all(), APP, 3_000, AcquireRequest::new(1, PARTIAL_WAKE_LOCK | ACQUIRE_CAUSES_WAKEUP, "x", "c")).unwrap();
        assert!(!p.is_interactive());
    }

    #[test]
    fn on_after_release_counts_as_user_activity() {
        let mut p = core(); // activity at 1000
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, SCREEN_BRIGHT_WAKE_LOCK | ON_AFTER_RELEASE, "v", "c")).unwrap();
        p.release_wake_lock(100_000, 1, 0);
        // ON_AFTER_RELEASE gives (no-change-lights) activity at 100000: the screen stays on for the timeout
        assert!(p.is_interactive());
        p.tick(100_000 + 59_000);
        assert!(p.is_interactive());
        p.tick(100_000 + 60_000);
        assert!(!p.is_interactive());
    }

    #[test]
    fn without_on_after_release_screen_goes_off_immediately_after_long_hold() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, SCREEN_BRIGHT_WAKE_LOCK, "v", "c")).unwrap();
        p.release_wake_lock(100_000, 1, 0);
        assert!(!p.is_interactive());
    }

    #[test]
    fn cached_uid_disables_partial_locks_and_reenables() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "sync", "c")).unwrap();
        assert!(p.cpu_wake_lock_held());
        p.take_effects();
        p.update_uid_process_state(2_000, 10_042, procstate::CACHED_EMPTY);
        assert!(p.wake_locks()[0].disabled);
        assert!(!p.cpu_wake_lock_held());
        let fx = p.take_effects();
        assert!(fx.iter().any(|e| matches!(e, PowerEffect::WakeLockReleased { token: 1, .. })));
        p.update_uid_process_state(3_000, 10_042, procstate::TOP);
        assert!(!p.wake_locks()[0].disabled);
        assert!(p.cpu_wake_lock_held());
        assert!(p.take_effects().iter().any(|e| matches!(e, PowerEffect::WakeLockAcquired { token: 1, .. })));
    }

    #[test]
    fn receiver_state_boundary() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "x", "c")).unwrap();
        p.update_uid_process_state(2_000, 10_042, procstate::RECEIVER);
        assert!(!p.wake_locks()[0].disabled);
        p.update_uid_process_state(2_000, 10_042, procstate::TOP_SLEEPING);
        assert!(p.wake_locks()[0].disabled);
        // an active uid keeps its locks even when cached
        p.set_uid_active(2_100, 10_042, true);
        assert!(!p.wake_locks()[0].disabled);
    }

    #[test]
    fn system_uids_are_never_disabled_by_cached_state() {
        let mut p = core();
        p.acquire_wake_lock(&all(), SYS, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "x", "android")).unwrap();
        p.update_uid_process_state(2_000, 1000, procstate::CACHED_EMPTY);
        assert!(!p.wake_locks()[0].disabled);
    }

    #[test]
    fn cached_state_handling_can_be_turned_off() {
        let mut cfg = PowerConfig::default();
        cfg.no_cached_wake_locks = false;
        let mut p = PowerManagerCore::new(cfg, 1000);
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "x", "c")).unwrap();
        p.update_uid_process_state(2_000, 10_042, procstate::CACHED_EMPTY);
        assert!(!p.wake_locks()[0].disabled);
    }

    #[test]
    fn device_idle_mode_blocks_non_whitelisted_background_locks() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "x", "c")).unwrap();
        p.update_uid_process_state(1_200, 10_042, procstate::SERVICE);
        assert!(!p.wake_locks()[0].disabled);
        p.set_device_idle_mode(1_300, true);
        assert!(p.wake_locks()[0].disabled);
        p.set_device_idle_whitelist(1_400, &[10_042]);
        assert!(!p.wake_locks()[0].disabled);
        p.set_device_idle_whitelist(1_500, &[]);
        assert!(p.wake_locks()[0].disabled);
        p.set_device_idle_temp_whitelist(1_600, &[10_042]);
        assert!(!p.wake_locks()[0].disabled);
        p.set_device_idle_mode(1_700, false);
        p.set_device_idle_temp_whitelist(1_700, &[]);
        assert!(!p.wake_locks()[0].disabled);
        assert!(!p.is_device_idle_mode());
    }

    #[test]
    fn foreground_service_survives_idle_mode() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "x", "c")).unwrap();
        p.update_uid_process_state(1_200, 10_042, procstate::FOREGROUND_SERVICE);
        p.set_device_idle_mode(1_300, true);
        assert!(!p.wake_locks()[0].disabled);
    }

    #[test]
    fn reacquire_same_token_updates_in_place() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "a", "c")).unwrap();
        p.acquire_wake_lock(&all(), APP, 1_200, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "b", "c")).unwrap();
        assert_eq!(p.wake_locks().len(), 1);
        assert_eq!(p.wake_locks()[0].tag, "b");
        p.release_wake_lock(1_300, 1, 0);
        assert!(p.wake_locks().is_empty());
    }

    #[test]
    fn wake_lock_death_releases() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "a", "c")).unwrap();
        p.wake_lock_died(2_000, 1);
        assert!(p.wake_locks().is_empty());
        assert!(!p.cpu_wake_lock_held());
    }

    #[test]
    fn server_side_timeout_extension() {
        let mut p = core();
        let mut r = AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "t", "c");
        r.timeout_ms = Some(5_000);
        p.acquire_wake_lock(&all(), APP, 10_000, r).unwrap();
        assert_eq!(p.next_tick(), Some(15_000));
        p.tick(14_999);
        assert_eq!(p.wake_locks().len(), 1);
        p.tick(15_000);
        assert!(p.wake_locks().is_empty());
        assert!(!p.cpu_wake_lock_held());
    }

    #[test]
    fn update_work_source() {
        let mut p = core();
        p.acquire_wake_lock(&all(), APP, 1_100, AcquireRequest::new(1, PARTIAL_WAKE_LOCK, "a", "c")).unwrap();
        p.update_wake_lock_uids(1_200, 1, Some(&[10_001, 10_002])).unwrap();
        assert_eq!(p.wake_locks()[0].work_source.as_ref().unwrap().uids, vec![10_001, 10_002]);
        p.update_wake_lock_uids(1_300, 1, None).unwrap();
        assert!(p.wake_locks()[0].work_source.is_none());
        let e = p.update_wake_lock_work_source(1_400, 77, None, None).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
    }

    #[test]
    fn display_id_rules() {
        let mut p = core();
        let mut r = AcquireRequest::new(1, FULL_WAKE_LOCK, "a", "c");
        r.display_id = 5;
        // missing display: acquisition silently dropped (Slog.wtf in Android)
        p.acquire_wake_lock(&all(), APP, 1_100, r).unwrap();
        assert!(p.wake_locks().is_empty());
        let mut r = AcquireRequest::new(2, FULL_WAKE_LOCK, "a", "c");
        r.display_id = DEFAULT_DISPLAY;
        p.acquire_wake_lock(&all(), APP, 1_100, r).unwrap();
        assert_eq!(p.wake_locks().len(), 1);
    }

    #[test]
    fn stay_on_while_plugged_in_keeps_the_screen_on() {
        let mut p = core();
        p.set_stay_on_while_plugged_in(1_100, STAY_ON_AC | STAY_ON_USB);
        p.set_plugged(1_200, 2); // USB
        p.tick(1_000 + 120_000);
        assert!(p.is_interactive());
        assert_eq!(p.screen_state(), ScreenState::On);
        p.set_plugged(130_000, 0);
        // unplugged: no recent activity => sleeps
        assert!(!p.is_interactive());
    }

    #[test]
    fn stay_on_plugged_wakes_a_sleeping_device() {
        let mut p = core();
        p.set_stay_on_while_plugged_in(1_100, STAY_ON_AC);
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        p.set_plugged(3_000, 1);
        assert!(p.is_interactive());
        // other plug type does not
        let mut p = core();
        p.set_stay_on_while_plugged_in(1_100, STAY_ON_AC);
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        p.set_plugged(3_000, 2);
        assert!(!p.is_interactive());
    }

    #[test]
    fn set_stay_on_setting_permission() {
        let mut p = core();
        p.set_stay_on_setting(APP, false, 1_100, STAY_ON_AC);
        p.set_plugged(1_200, 1);
        p.tick(1_000 + 70_000);
        assert!(!p.is_interactive());
        let mut p = core();
        p.set_stay_on_setting(APP, true, 1_100, STAY_ON_AC);
        p.set_plugged(1_200, 1);
        p.tick(1_000 + 70_000);
        assert!(p.is_interactive());
    }

    #[test]
    fn screen_off_timeout_setting_clamped_to_minimum_and_dim_ratio() {
        let mut p = core();
        p.set_screen_off_timeout_setting(1_100, 5_000);
        assert_eq!(p.screen_off_timeout(), 10_000);
        assert_eq!(p.screen_dim_duration(), 2_000);
        p.set_screen_off_timeout_setting(1_100, 15_000);
        assert_eq!(p.screen_dim_duration(), 3_000);
        p.set_screen_off_timeout_setting(1_100, 600_000);
        assert_eq!(p.screen_dim_duration(), 7_000);
    }

    #[test]
    fn sleep_timeout_setting_shortens_screen_timeout() {
        let mut cfg = PowerConfig::default();
        cfg.sleep_timeout = 30_000;
        let p = PowerManagerCore::new(cfg, 0);
        assert_eq!(p.screen_off_timeout(), 30_000);
    }

    #[test]
    fn brightness_boost_keeps_bright_for_five_seconds() {
        let mut p = core();
        p.set_screen_off_timeout_setting(1_000, 10_000);
        p.tick(1_000 + 9_000); // dim (10s timeout, 2s dim)
        assert_eq!(p.screen_state(), ScreenState::Dim);
        p.boost_screen_brightness(&all(), SYS, 10_500, 10_500).unwrap();
        assert_eq!(p.screen_state(), ScreenState::On);
        assert!(p.is_screen_brightness_boosted());
        p.tick(15_500);
        assert!(!p.is_screen_brightness_boosted());
    }

    #[test]
    fn reboot_shutdown_effects_and_permissions() {
        let mut p = core();
        p.take_effects();
        p.reboot(&all(), SYS, false, Some("userrequested"), true).unwrap();
        p.shutdown(&all(), SYS, true, None, false).unwrap();
        p.reboot_safe_mode(&all(), SYS, false, false).unwrap();
        let fx = p.take_effects();
        assert_eq!(fx[0], PowerEffect::Reboot { confirm: false, reason: Some("userrequested".into()), wait: true });
        assert_eq!(fx[1], PowerEffect::Shutdown { confirm: true, reason: None, wait: false });
        assert_eq!(fx[2], PowerEffect::RebootSafeMode { confirm: false, wait: false });
        assert!(p.reboot(&h(&[]), APP, false, None, false).is_err());
        let only_reboot = h(&[perm::REBOOT]);
        assert!(p.reboot(&only_reboot, APP, false, Some("recovery"), false).is_err());
        assert!(p.reboot(&only_reboot, APP, false, Some("bootloader"), false).is_ok());
        assert!(p.shutdown(&h(&[]), APP, false, None, false).is_err());
        assert!(p.reboot_safe_mode(&h(&[]), APP, false, false).is_err());
    }

    #[test]
    fn battery_saver_and_idle_answers() {
        let mut p = core();
        assert!(!p.is_power_save_mode());
        assert!(!p.is_device_idle_mode());
        assert!(!p.is_light_device_idle_mode());
        assert!(!p.is_battery_saver_supported());
        assert_eq!(p.get_power_save_state(1), PowerSaveState { battery_saver_enabled: false, global_battery_saver_enabled: false, location_mode: 0, brightness_factor: 0.5 });
        assert_eq!(p.set_power_save_mode_enabled(&all(), SYS, true), Ok(false));
        assert!(!p.is_power_save_mode());
        assert!(p.set_power_save_mode_enabled(&h(&[]), APP, true).is_err());
        assert!(!p.are_auto_power_save_modes_enabled());
    }

    #[test]
    fn ambient_suppression_tokens_per_caller() {
        let mut p = core();
        p.suppress_ambient_display(APP, "tok", true);
        assert!(p.is_ambient_display_suppressed());
        assert!(p.is_ambient_display_suppressed_for_token(APP, "tok"));
        assert!(!p.is_ambient_display_suppressed_for_token(SYS, "tok"));
        p.suppress_ambient_display(APP, "tok", false);
        assert!(!p.is_ambient_display_suppressed());
    }

    #[test]
    fn brightness_constraints() {
        let p = core();
        assert_eq!(p.get_brightness_constraint(BRIGHTNESS_CONSTRAINT_TYPE_MINIMUM), 0.0);
        assert_eq!(p.get_brightness_constraint(BRIGHTNESS_CONSTRAINT_TYPE_MAXIMUM), 1.0);
        assert_eq!(p.get_brightness_constraint(99), -1.0);
    }

    #[test]
    fn before_system_ready_user_activity_and_sleep_are_ignored() {
        let mut p = core();
        p.set_system_ready(false);
        p.go_to_sleep(&all(), SYS, 2_000, 2_000, 0, 0).unwrap();
        assert!(p.is_interactive());
        p.user_activity(&all(), SYS, 31_000, DEFAULT_DISPLAY, 31_000, 0, 0);
        p.tick(1_000 + 60_000);
        // activity ignored, but the boot-incomplete gate keeps the device awake only if boot is not done
        p.set_system_ready(true);
    }

    #[test]
    fn boot_not_completed_never_sleeps_on_timeout() {
        let mut p = core();
        p.set_boot_completed(false, 1_000);
        p.tick(1_000 + 120_000);
        assert!(p.is_interactive());
        p.set_boot_completed(true, 1_000 + 120_001);
        assert!(!p.is_interactive());
    }

    #[test]
    fn thermal_defaults_and_listeners() {
        let mut t = ThermalCore::new();
        assert_eq!(t.get_current_thermal_status(), THERMAL_STATUS_NONE);
        assert!(t.get_thermal_headroom(10).is_nan());
        assert!(t.register_thermal_status_listener(7));
        assert_eq!(t.take_effects(), vec![ThermalEffect::NotifyStatus { listener: 7, status: 0 }]);
        t.set_status(THERMAL_STATUS_SEVERE);
        assert_eq!(t.take_effects(), vec![ThermalEffect::NotifyStatus { listener: 7, status: 3 }]);
        t.set_status(THERMAL_STATUS_SEVERE);
        assert!(t.take_effects().is_empty());
        assert!(t.unregister_thermal_status_listener(7));
        assert!(!t.unregister_thermal_status_listener(7));
        t.set_status(0);
        assert!(t.take_effects().is_empty());
    }

    #[test]
    fn attention_light_and_crash_need_permissions() {
        let mut p = core();
        assert!(p.set_attention_light(&h(&[]), APP, true, 0xff).is_err());
        assert!(p.set_attention_light(&all(), SYS, true, 0xff).is_ok());
        assert!(p.crash(&h(&[]), APP, "x").is_err());
        assert!(p.crash(&all(), SYS, "boom").is_ok());
    }
}
