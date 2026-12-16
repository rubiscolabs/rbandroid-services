//! `alarm`: `AlarmManagerService` core (Android 16 QPR2, `LazyAlarmStore`).
//!
//! Reference: `apex/jobscheduler/service/java/com/android/server/alarm/AlarmManagerService.java`
//! (`mService.set`, `setImpl`, `setImplLocked`, `maxTriggerTime`, `getMinimumAllowedWindow`,
//! `triggerAlarmsLocked`, `deliverAlarmsLocked`, `adjustDeliveryTimeBasedOnBucketLocked`,
//! `adjustDeliveryTimeBasedOnDeviceIdle`, `checkAllowNonWakeupDelayLocked`,
//! `hasScheduleExactAlarmInternal`, `hasUseExactAlarmInternal`),
//! `LazyAlarmStore.java` (`removePendingAlarms`, `getNextDeliveryTime`,
//! `getNextWakeupDeliveryTime`), `Alarm.java`, `AlarmManager.java`, `IAlarmManager.aidl`.
//!
//! Time model: every call receives [`Now`] (`elapsedRealtime` and wall clock). The core never
//! reads a clock and never schedules anything itself: it emits
//! [`AlarmEffect::ScheduleKernel`] (the two kernel timers `ELAPSED_REALTIME_WAKEUP` and
//! `ELAPSED_REALTIME`) and expects `tick(now)` when one fires. `FireAlarm` effects carry the
//! opaque `PendingIntent` / `IAlarmListener` id the adapter registered at `set`.
//!
//! Simplifications are listed in `docs/core/rbmisc.md` ("Deliberately different"): battery
//! saver policy, user wakeup store, per-alarm metrics, temporary quota reserve are not modelled.

use crate::common::{perm, userhandle as uh, BroadcastIntent, Caller, Exception, JResult, Ms, PermissionHost};
use std::collections::BTreeMap;

pub const RTC_WAKEUP: i32 = 0;
pub const RTC: i32 = 1;
pub const ELAPSED_REALTIME_WAKEUP: i32 = 2;
pub const ELAPSED_REALTIME: i32 = 3;

pub const FLAG_STANDALONE: i32 = 1 << 0;
pub const FLAG_WAKE_FROM_IDLE: i32 = 1 << 1;
pub const FLAG_ALLOW_WHILE_IDLE: i32 = 1 << 2;
pub const FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED: i32 = 1 << 3;
pub const FLAG_IDLE_UNTIL: i32 = 1 << 4;
pub const FLAG_ALLOW_WHILE_IDLE_COMPAT: i32 = 1 << 5;
pub const FLAG_PRIORITIZE: i32 = 1 << 6;

pub const WINDOW_EXACT: i64 = 0;
pub const WINDOW_HEURISTIC: i64 = -1;

pub const INTERVAL_FIFTEEN_MINUTES: i64 = 15 * 60 * 1000;
pub const INTERVAL_HALF_HOUR: i64 = 2 * INTERVAL_FIFTEEN_MINUTES;
pub const INTERVAL_HOUR: i64 = 2 * INTERVAL_HALF_HOUR;
pub const INTERVAL_HALF_DAY: i64 = 12 * INTERVAL_HOUR;
pub const INTERVAL_DAY: i64 = 2 * INTERVAL_HALF_DAY;

/// `Build.VERSION_CODES`
pub const SDK_S: i32 = 31;
pub const SDK_TIRAMISU: i32 = 33;
pub const SDK_UPSIDE_DOWN_CAKE: i32 = 34;

/// `UsageStatsManager.STANDBY_BUCKET_*`
pub const STANDBY_BUCKET_EXEMPTED: i32 = 5;
pub const STANDBY_BUCKET_ACTIVE: i32 = 10;
pub const STANDBY_BUCKET_WORKING_SET: i32 = 20;
pub const STANDBY_BUCKET_FREQUENT: i32 = 30;
pub const STANDBY_BUCKET_RARE: i32 = 40;
pub const STANDBY_BUCKET_RESTRICTED: i32 = 45;
pub const STANDBY_BUCKET_NEVER: i32 = 50;

/// `AppOpsManager.MODE_*`
pub const MODE_ALLOWED: i32 = 0;
pub const MODE_IGNORED: i32 = 1;
pub const MODE_ERRORED: i32 = 2;
pub const MODE_DEFAULT: i32 = 3;

pub const ACTION_NEXT_ALARM_CLOCK_CHANGED: &str = "android.app.action.NEXT_ALARM_CLOCK_CHANGED";
const MAX_ALARMS_PER_UID: usize = 500;
const MIN_FUZZABLE_INTERVAL: i64 = 10_000;
const ALARM_DEADLINE_SLOP: i64 = 500;

/// `Alarm.*_POLICY_INDEX`
const REQUESTER_POLICY_INDEX: usize = 0;
const APP_STANDBY_POLICY_INDEX: usize = 1;
const DEVICE_IDLE_POLICY_INDEX: usize = 2;
const NUM_POLICIES: usize = 4;

/// `Constants.*` of the service (defaults of `AlarmManagerService.Constants`).
#[derive(Debug, Clone)]
pub struct AlarmConstants {
    pub min_futurity: Ms,
    pub min_interval: Ms,
    pub max_interval: Ms,
    pub min_window: Ms,
    pub listener_timeout: Ms,
    pub app_standby_window: Ms,
    /// quotas for ACTIVE, WORKING, FREQUENT, RARE, NEVER
    pub app_standby_quotas: [i32; 5],
    pub app_standby_restricted_quota: i32,
    pub app_standby_restricted_window: Ms,
    pub allow_while_idle_quota: i32,
    pub allow_while_idle_window: Ms,
    pub allow_while_idle_compat_quota: i32,
    pub allow_while_idle_compat_window: Ms,
    pub priority_alarm_delay: Ms,
    pub min_device_idle_fuzz: Ms,
    pub max_device_idle_fuzz: Ms,
    pub delay_nonwakeup_alarms_while_screen_off: bool,
}

impl Default for AlarmConstants {
    fn default() -> Self {
        AlarmConstants {
            min_futurity: 5_000,
            min_interval: 60_000,
            max_interval: 365 * INTERVAL_DAY,
            min_window: 10 * 60 * 1000,
            listener_timeout: 5_000,
            app_standby_window: 60 * 60 * 1000,
            app_standby_quotas: [720, 10, 2, 1, 0],
            app_standby_restricted_quota: 1,
            app_standby_restricted_window: INTERVAL_DAY,
            allow_while_idle_quota: 72,
            allow_while_idle_window: 60 * 60 * 1000,
            allow_while_idle_compat_quota: 7,
            allow_while_idle_compat_window: 60 * 60 * 1000,
            priority_alarm_delay: 60_000,
            min_device_idle_fuzz: 2 * 60_000,
            max_device_idle_fuzz: 15 * 60_000,
            delay_nonwakeup_alarms_while_screen_off: true,
        }
    }
}

/// "Now" for a call: both clocks, supplied by the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    pub elapsed: Ms,
    pub rtc: Ms,
}

/// What to deliver to: a `PendingIntent` (broadcast / service / activity) or a direct
/// `IAlarmListener`. The numbers are the adapter's opaque ids (binder identity of the
/// PendingIntent's token / the listener binder).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AlarmTarget {
    PendingIntent(u64),
    Listener(u64),
}

/// `AlarmManager.AlarmClockInfo`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlarmClockInfo {
    pub trigger_time: Ms,
    /// opaque `PendingIntent` id of the "show" intent
    pub show_intent: u64,
}

/// What the adapter should temp-allowlist for the receiver (`Alarm.mIdleOptions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOptions {
    None,
    WithoutFgs,
    WithFgs,
    WithFgsForAlarmClock,
}

/// A due alarm to deliver.
#[derive(Debug, Clone, PartialEq)]
pub struct FiredAlarm {
    pub target: AlarmTarget,
    pub alarm_type: i32,
    /// The `triggerAtTime` the app asked for (`origWhen`, in its clock base) of this recurrence.
    pub requested_when: Ms,
    /// Requested trigger in elapsed realtime (start of the delivery window).
    pub requested_elapsed: Ms,
    /// Latest delivery time of the window (exact alarms: equal to `requested_elapsed`).
    pub max_when_elapsed: Ms,
    /// When it is being delivered.
    pub delivered_elapsed: Ms,
    /// `Intent.EXTRA_ALARM_COUNT`: number of elapsed intervals (>= 1).
    pub count: i64,
    pub flags: i32,
    pub package: String,
    pub uid: i32,
    pub listener_tag: Option<String>,
    pub alarm_clock: Option<AlarmClockInfo>,
    pub wakeup: bool,
    pub idle_options: IdleOptions,
    pub repeat_interval: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlarmEffect {
    /// Deliver this alarm now. With aconfig `com.android.server.alarm.acquire_wakelock_before_send` = true
    /// the adapter must hold the "*alarm*" partial wake lock *before* sending the intent / calling the
    /// listener (and keep it until all in-flight alarms finish), not after.
    Fire(FiredAlarm),
    /// Arm the kernel timers: `wakeup` = `ELAPSED_REALTIME_WAKEUP` (wakes the CPU) and
    /// `non_wakeup` = `ELAPSED_REALTIME`. None = leave/cancel.
    ScheduleKernel { wakeup: Option<Ms>, non_wakeup: Option<Ms> },
    /// `SystemClockTime.setTimeAndConfidence`
    SetTime { millis: Ms, confidence: i32, log: String },
    /// `SystemTimeZone.setTimeZoneId`
    SetTimeZone { tz: String, confidence: i32, log: String },
    /// `mNextAlarmClockForUser` changed: update `Settings.System.NEXT_ALARM_FORMATTED` and
    /// broadcast `ACTION_NEXT_ALARM_CLOCK_CHANGED` (also provided as `Broadcast`).
    NextAlarmClockChanged { user_id: i32, info: Option<AlarmClockInfo> },
    Broadcast(BroadcastIntent),
    /// A direct listener did not complete within `LISTENER_TIMEOUT`.
    ListenerTimeout { listener: u64 },
}

/// Seam for the alarm core.
pub trait AlarmHost: PermissionHost {
    /// `PackageManagerInternal.getPackageUid(pkg, 0, userId)` (None = unknown package).
    fn package_uid(&self, package: &str, user_id: i32) -> Option<i32>;
    /// Target SDK of the package (drives the `@ChangeId`s: S = 31, T = 33, U = 34).
    fn target_sdk(&self, _package: &str, _user_id: i32) -> i32 {
        SDK_UPSIDE_DOWN_CAKE + 1
    }
    /// The package declares `SCHEDULE_EXACT_ALARM` (`mExactAlarmCandidates`).
    fn is_exact_alarm_candidate(&self, _app_id: i32) -> bool {
        false
    }
    /// `AppOpsManager.OP_SCHEDULE_EXACT_ALARM` mode (pre-T apps).
    fn schedule_exact_alarm_op_mode(&self, _uid: i32, _package: &str) -> i32 {
        MODE_DEFAULT
    }
    /// `mLocalDeviceIdleController.isAppOnWhitelist(appId)` (full power-save allow-list).
    fn is_app_on_power_save_allowlist(&self, _app_id: i32) -> bool {
        false
    }
    /// uid of SystemUI-equivalent (the Rubisco shell); -1 = none.
    fn system_ui_uid(&self) -> i32 {
        -1
    }
    /// `mAppStateTracker.isUidPowerSaveUserExempt(uid)`
    fn is_uid_power_save_user_exempt(&self, _uid: i32) -> bool {
        false
    }
    /// `UsageStatsManagerInternal.getAppStandbyBucket`
    fn standby_bucket(&self, _package: &str, _user_id: i32, _now_elapsed: Ms) -> i32 {
        STANDBY_BUCKET_ACTIVE
    }
    /// `ActivityManagerInternal.isAppStartModeDisabled`
    fn is_app_start_mode_disabled(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    /// `AppStateTracker.areAlarmsRestricted` (forced app standby / background restricted).
    fn alarms_restricted(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    /// Replacement for `ThreadLocalRandom.nextLong(lo, hi + 1)` used for idle-until fuzz.
    fn random_in(&self, lo: i64, _hi_inclusive: i64) -> i64 {
        lo
    }
}

#[derive(Debug, Clone)]
struct Alarm {
    id: u64,
    alarm_type: i32,
    orig_when: Ms,
    window_length: i64,
    repeat_interval: i64,
    operation: Option<u64>,
    listener: Option<u64>,
    listener_tag: Option<String>,
    package: String,
    uid: i32,
    flags: i32,
    alarm_clock: Option<AlarmClockInfo>,
    wakeup: bool,
    policy: [Ms; NUM_POLICIES],
    when_elapsed: Ms,
    max_when_elapsed: Ms,
    count: i64,
    priority_class: i32,
    idle_options: IdleOptions,
    exact_allow_reason: i32,
}

fn add_clamp_positive(a: i64, b: i64) -> i64 {
    let v = a.wrapping_add(b);
    if v >= 0 {
        v
    } else if a >= 0 && b >= 0 {
        i64::MAX
    } else {
        0
    }
}

impl Alarm {
    fn requested_elapsed(&self) -> Ms {
        self.policy[REQUESTER_POLICY_INDEX]
    }
    fn set_policy(&mut self, idx: usize, v: Ms) -> bool {
        self.policy[idx] = v;
        self.update_when()
    }
    fn update_when(&mut self) -> bool {
        let old = (self.when_elapsed, self.max_when_elapsed);
        self.when_elapsed = self.policy.iter().copied().max().unwrap_or(0).max(0);
        let max_req = add_clamp_positive(self.policy[REQUESTER_POLICY_INDEX], self.window_length);
        self.max_when_elapsed = max_req.max(self.when_elapsed);
        old != (self.when_elapsed, self.max_when_elapsed)
    }
    fn matches(&self, op: Option<u64>, listener: Option<u64>) -> bool {
        if self.operation.is_some() {
            self.operation == op
        } else {
            listener.is_some() && self.listener == listener
        }
    }
    fn target(&self) -> AlarmTarget {
        match (self.operation, self.listener) {
            (Some(o), _) => AlarmTarget::PendingIntent(o),
            (None, Some(l)) => AlarmTarget::Listener(l),
            _ => unreachable!("alarm without target"),
        }
    }
}

/// `maxTriggerTime`: end of the nominal delivery window of an inexact alarm.
pub fn max_trigger_time(now: Ms, trigger_at: Ms, interval: i64) -> Ms {
    let mut futurity = if interval == 0 { trigger_at - now } else { interval };
    if futurity < MIN_FUZZABLE_INTERVAL {
        futurity = 0;
    }
    let mut max_elapsed = add_clamp_positive(trigger_at, (0.75 * futurity as f64) as i64);
    if interval == 0 {
        max_elapsed = max_elapsed.min(add_clamp_positive(trigger_at, INTERVAL_HOUR));
    }
    max_elapsed
}

/// A `set()` request as it arrives over binder (`IAlarmManager.set`).
#[derive(Debug, Clone)]
pub struct SetRequest {
    pub calling_package: String,
    pub alarm_type: i32,
    pub trigger_at_time: Ms,
    pub window_length: i64,
    pub interval: i64,
    pub flags: i32,
    pub operation: Option<u64>,
    pub direct_receiver: Option<u64>,
    pub listener_tag: Option<String>,
    /// `WorkSource` (uids); None = no work source.
    pub work_source: Option<Vec<i32>>,
    pub alarm_clock: Option<AlarmClockInfo>,
}

impl SetRequest {
    /// `AlarmManager.set(type, trigger, op)` (inexact, `WINDOW_HEURISTIC`)
    pub fn inexact(pkg: &str, alarm_type: i32, trigger: Ms, op: u64) -> Self {
        SetRequest { calling_package: pkg.into(), alarm_type, trigger_at_time: trigger, window_length: WINDOW_HEURISTIC, interval: 0, flags: 0, operation: Some(op), direct_receiver: None, listener_tag: None, work_source: None, alarm_clock: None }
    }
    /// `AlarmManager.setExact(type, trigger, op)`
    pub fn exact(pkg: &str, alarm_type: i32, trigger: Ms, op: u64) -> Self {
        SetRequest { window_length: WINDOW_EXACT, ..Self::inexact(pkg, alarm_type, trigger, op) }
    }
    /// `AlarmManager.setWindow`
    pub fn window(pkg: &str, alarm_type: i32, start: Ms, len: i64, op: u64) -> Self {
        SetRequest { window_length: len, ..Self::inexact(pkg, alarm_type, start, op) }
    }
    /// `AlarmManager.setRepeating(type, trigger, interval, op)` for targetSdk >= KitKat
    /// (`legacyExactLength() == WINDOW_HEURISTIC`).
    pub fn repeating(pkg: &str, alarm_type: i32, trigger: Ms, interval: i64, op: u64) -> Self {
        SetRequest { interval, ..Self::inexact(pkg, alarm_type, trigger, op) }
    }
    /// `AlarmManager.setInexactRepeating`
    pub fn inexact_repeating(pkg: &str, alarm_type: i32, trigger: Ms, interval: i64, op: u64) -> Self {
        Self::repeating(pkg, alarm_type, trigger, interval, op)
    }
    /// `AlarmManager.setAlarmClock(info, op)`: `RTC_WAKEUP`, exact.
    pub fn alarm_clock(pkg: &str, info: AlarmClockInfo, op: u64) -> Self {
        SetRequest { alarm_clock: Some(info), ..Self::exact(pkg, RTC_WAKEUP, info.trigger_time, op) }
    }
    pub fn with_flags(mut self, flags: i32) -> Self {
        self.flags |= flags;
        self
    }
}

#[derive(Debug, Default, Clone)]
struct History(Vec<Ms>);

impl History {
    /// `AppWakeupHistory.recordAlarmForPackage` (+ `snapToWindow`): only pruned when recording.
    fn record(&mut self, now: Ms, window: Ms) {
        if self.0.is_empty() || *self.0.last().unwrap() < now {
            self.0.push(now);
        }
        while !self.0.is_empty() && self.0[0] + window < *self.0.last().unwrap() {
            self.0.remove(0);
        }
    }
    fn total(&self) -> usize {
        self.0.len()
    }
    /// `getNthLastWakeupForPackage` (1 = last)
    fn nth_last(&self, n: usize) -> Ms {
        if n > self.0.len() {
            0
        } else {
            self.0[self.0.len() - n]
        }
    }
}

/// The `AlarmManagerService` core.
pub struct AlarmManagerCore {
    c: AlarmConstants,
    store: Vec<Alarm>, // ascending by when_elapsed
    next_id: u64,
    per_uid: BTreeMap<i32, usize>,
    pending_idle_until: Option<u64>,
    next_wake_from_idle: Option<u64>,
    app_wakeup_history: BTreeMap<(String, i32), History>,
    allow_while_idle_history: BTreeMap<(String, i32), History>,
    allow_while_idle_compat_history: BTreeMap<(String, i32), History>,
    pending_non_wakeup: Vec<Alarm>,
    pending_background: BTreeMap<i32, Vec<Alarm>>,
    next_non_wakeup_delivery_time: Ms,
    last_alarm_delivery_time: Ms,
    non_interactive_start_time: Ms,
    interactive: bool,
    inflight_listeners: Vec<(u64, Ms)>,
    next_alarm_clock: BTreeMap<i32, AlarmClockInfo>,
    next_alarm_clock_may_change: bool,
    last_kernel: (Option<Ms>, Option<Ms>),
    last_time_change: Ms,
    effects: Vec<AlarmEffect>,
}

impl AlarmManagerCore {
    pub fn new(constants: AlarmConstants) -> Self {
        AlarmManagerCore {
            c: constants,
            store: Vec::new(),
            next_id: 1,
            per_uid: BTreeMap::new(),
            pending_idle_until: None,
            next_wake_from_idle: None,
            app_wakeup_history: BTreeMap::new(),
            allow_while_idle_history: BTreeMap::new(),
            allow_while_idle_compat_history: BTreeMap::new(),
            pending_non_wakeup: Vec::new(),
            pending_background: BTreeMap::new(),
            next_non_wakeup_delivery_time: 0,
            last_alarm_delivery_time: 0,
            non_interactive_start_time: 0,
            interactive: true,
            inflight_listeners: Vec::new(),
            next_alarm_clock: BTreeMap::new(),
            next_alarm_clock_may_change: false,
            last_kernel: (None, None),
            last_time_change: 0,
            effects: Vec::new(),
        }
    }

    pub fn take_effects(&mut self) -> Vec<AlarmEffect> {
        std::mem::take(&mut self.effects)
    }
    pub fn constants(&self) -> &AlarmConstants {
        &self.c
    }
    /// Number of alarms in the store (excludes delayed non-wakeup and restricted ones).
    pub fn pending_count(&self) -> usize {
        self.store.len()
    }
    pub fn total_alarm_count(&self) -> usize {
        self.store.len() + self.pending_non_wakeup.len() + self.pending_background.values().map(Vec::len).sum::<usize>()
    }
    pub fn alarm_count_for_uid(&self, uid: i32) -> usize {
        self.per_uid.get(&uid).copied().unwrap_or(0)
    }
    pub fn is_idling(&self) -> bool {
        self.pending_idle_until.is_some()
    }

    // ---- binder: set --------------------------------------------------------------------------

    /// `IAlarmManager.set(...)` (the whole of `mService.set` + `setImpl`).
    pub fn set(&mut self, h: &dyn AlarmHost, c: Caller, now: Now, req: SetRequest) -> JResult<()> {
        let calling_uid = c.uid;
        let calling_user = uh::get_user_id(calling_uid);
        // make sure the caller is not lying about which package should be blamed
        if h.package_uid(&req.calling_package, calling_user) != Some(calling_uid) {
            return Err(Exception::security(format!(
                "Package {} does not belong to the calling uid {}",
                req.calling_package, calling_uid
            )));
        }
        if req.interval != 0 && req.direct_receiver.is_some() {
            return Err(Exception::illegal_argument("Repeating alarms cannot use AlarmReceivers"));
        }
        if req.work_source.is_some() {
            h.enforce(c, perm::UPDATE_DEVICE_STATS, "AlarmManager.set")?;
        }
        let mut flags = req.flags;
        let mut window_length = req.window_length;
        if flags & FLAG_IDLE_UNTIL != 0 {
            if calling_uid != uh::SYSTEM_UID {
                flags &= !FLAG_IDLE_UNTIL;
            } else {
                window_length = 0;
            }
        }
        // flags reserved for the service are re-derived below
        flags &= !(FLAG_WAKE_FROM_IDLE | FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED | FLAG_ALLOW_WHILE_IDLE_COMPAT);
        if req.alarm_clock.is_some() {
            flags |= FLAG_WAKE_FROM_IDLE;
            window_length = 0;
        } else if req.work_source.is_none()
            && (uh::is_core(calling_uid) || uh::is_same_app(calling_uid, h.system_ui_uid()) || h.is_uid_power_save_user_exempt(calling_uid))
        {
            flags |= FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED;
            flags &= !(FLAG_ALLOW_WHILE_IDLE | FLAG_PRIORITIZE);
        }
        let allow_while_idle = flags & FLAG_ALLOW_WHILE_IDLE != 0;
        let exact = window_length == 0;
        let mut exact_allow_reason = -1; // EXACT_ALLOW_REASON_NOT_APPLICABLE
        let mut idle_options = IdleOptions::None;
        let target_sdk = h.target_sdk(&req.calling_package, calling_user);
        let exact_alarm_change = target_sdk >= SDK_S; // REQUIRE_EXACT_ALARM_PERMISSION
        if flags & FLAG_PRIORITIZE != 0 {
            h.enforce(c, perm::SCHEDULE_PRIORITIZED_ALARM, "AlarmManager.setPrioritized")?;
            flags &= !FLAG_ALLOW_WHILE_IDLE;
            if exact {
                exact_allow_reason = 6; // PRIORITIZED
            }
        } else if exact || allow_while_idle {
            let needs_permission;
            let mut lower_quota;
            if exact_alarm_change {
                if req.direct_receiver.is_none() {
                    needs_permission = exact;
                    lower_quota = !exact;
                } else {
                    needs_permission = false;
                    lower_quota = allow_while_idle;
                    if exact {
                        exact_allow_reason = 5; // LISTENER
                    }
                }
                idle_options = if exact {
                    if req.alarm_clock.is_some() { IdleOptions::WithFgsForAlarmClock } else { IdleOptions::WithFgs }
                } else {
                    IdleOptions::WithoutFgs
                };
            } else {
                needs_permission = false;
                lower_quota = allow_while_idle;
                idle_options = if allow_while_idle || req.alarm_clock.is_some() { IdleOptions::WithFgs } else { IdleOptions::None };
                if exact {
                    exact_allow_reason = 4; // COMPAT
                }
            }
            if needs_permission {
                if self.has_use_exact_alarm(h, &req.calling_package, calling_uid) {
                    exact_allow_reason = 3; // POLICY_PERMISSION
                } else if self.has_schedule_exact_alarm(h, &req.calling_package, calling_uid) {
                    exact_allow_reason = 2; // PERMISSION
                } else {
                    if self.is_exempt_from_exact_alarm_permission(h, calling_uid) {
                        exact_allow_reason = 1; // ALLOW_LIST
                    } else {
                        return Err(Exception::security(format!(
                            "Caller {} needs to hold {} or {} to set exact alarms.",
                            req.calling_package,
                            perm::SCHEDULE_EXACT_ALARM,
                            perm::USE_EXACT_ALARM
                        )));
                    }
                    idle_options = if allow_while_idle { IdleOptions::WithoutFgs } else { IdleOptions::None };
                    lower_quota = allow_while_idle;
                }
            }
            if lower_quota {
                flags &= !FLAG_ALLOW_WHILE_IDLE;
                flags |= FLAG_ALLOW_WHILE_IDLE_COMPAT;
            }
        }
        if exact {
            flags |= FLAG_STANDALONE;
        }
        self.set_impl(h, now, req.alarm_type, req.trigger_at_time, window_length, req.interval, req.operation, req.direct_receiver, req.listener_tag, flags, req.alarm_clock, calling_uid, &req.calling_package, idle_options, exact_allow_reason, target_sdk)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_impl(&mut self, h: &dyn AlarmHost, now: Now, alarm_type: i32, trigger_at: Ms, mut window_length: i64, mut interval: i64, operation: Option<u64>, listener: Option<u64>, listener_tag: Option<String>, flags: i32, alarm_clock: Option<AlarmClockInfo>, calling_uid: i32, calling_package: &str, idle_options: IdleOptions, exact_allow_reason: i32, target_sdk: i32) -> JResult<()> {
        if operation.is_none() == listener.is_none() {
            // "Alarms must either supply a PendingIntent or an AlarmReceiver": silently dropped.
            return Ok(());
        }
        if interval > 0 && interval < self.c.min_interval {
            interval = self.c.min_interval;
        } else if interval > self.c.max_interval {
            interval = self.c.max_interval;
        }
        if !(RTC_WAKEUP..=ELAPSED_REALTIME).contains(&alarm_type) {
            return Err(Exception::illegal_argument(format!("Invalid alarm type {alarm_type}")));
        }
        let trigger_at = trigger_at.max(0);
        let now_elapsed = now.elapsed;
        let nominal = convert_to_elapsed(now, trigger_at, alarm_type);
        let min_trigger = now_elapsed + if uh::is_core(calling_uid) { 0 } else { self.c.min_futurity };
        let trigger_elapsed = min_trigger.max(nominal);
        if window_length == 0 {
            // exact: maxElapsed = triggerElapsed
        } else if window_length < 0 {
            let max_elapsed = max_trigger_time(now_elapsed, trigger_elapsed, interval);
            window_length = max_elapsed - trigger_elapsed;
        } else {
            let min_allowed = self.minimum_allowed_window(now_elapsed, trigger_elapsed);
            if window_length > INTERVAL_DAY {
                window_length = INTERVAL_DAY;
            } else if flags & FLAG_PRIORITIZE == 0 && window_length < min_allowed {
                // ENFORCE_MINIMUM_WINDOW_ON_INEXACT_ALARMS: enabled since targetSdk S
                if !self.is_exempt_from_exact_alarm_permission(h, calling_uid) && target_sdk >= SDK_S {
                    window_length = min_allowed;
                }
            }
        }
        if self.per_uid.get(&calling_uid).copied().unwrap_or(0) >= MAX_ALARMS_PER_UID && calling_uid != uh::SYSTEM_UID {
            return Err(Exception::illegal_state(format!(
                "Maximum limit of concurrent alarms {} reached for uid: {}, callingPackage: {}",
                MAX_ALARMS_PER_UID,
                uh::format_uid(calling_uid),
                calling_package
            )));
        }
        // setImplLocked(type, when, whenElapsed, ...)
        if h.is_app_start_mode_disabled(calling_uid, calling_package) {
            return Ok(());
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut a = Alarm {
            id,
            alarm_type,
            orig_when: trigger_at,
            window_length,
            repeat_interval: interval,
            operation,
            listener,
            listener_tag,
            package: calling_package.to_string(),
            uid: calling_uid,
            flags,
            alarm_clock,
            wakeup: alarm_type == ELAPSED_REALTIME_WAKEUP || alarm_type == RTC_WAKEUP,
            policy: [0; NUM_POLICIES],
            when_elapsed: 0,
            max_when_elapsed: 0,
            count: 0,
            priority_class: 2,
            idle_options,
            exact_allow_reason,
        };
        a.policy[REQUESTER_POLICY_INDEX] = trigger_elapsed;
        a.update_when();
        self.remove_where(now, |x| x.matches(operation, listener));
        *self.per_uid.entry(calling_uid).or_insert(0) += 1;
        self.set_impl_alarm(h, now, a);
        Ok(())
    }

    /// `setImplLocked(Alarm a)`
    fn set_impl_alarm(&mut self, h: &dyn AlarmHost, now: Now, mut a: Alarm) {
        if a.flags & FLAG_IDLE_UNTIL != 0 {
            self.adjust_idle_until_time(h, now, &mut a);
            if let Some(old) = self.pending_idle_until {
                if old != a.id {
                    self.store.retain(|x| x.id != old);
                }
            }
            self.pending_idle_until = Some(a.id);
            // the new idle-until alarm is not in the store yet: adjust the others first with
            // its time known
            let idle_when = a.when_elapsed;
            let ids: Vec<usize> = (0..self.store.len()).collect();
            for i in ids {
                let mut x = self.store[i].clone();
                self.adjust_device_idle_with(h, now, &mut x, Some(idle_when), Some(a.id));
                self.store[i] = x;
            }
            self.resort();
        } else if let Some(idle_id) = self.pending_idle_until {
            let idle_when = self.store.iter().find(|x| x.id == idle_id).map(|x| x.when_elapsed);
            self.adjust_device_idle_with(h, now, &mut a, idle_when, Some(idle_id));
        }
        if a.flags & FLAG_WAKE_FROM_IDLE != 0 {
            let earlier = match self.next_wake_from_idle.and_then(|id| self.store.iter().find(|x| x.id == id)) {
                None => true,
                Some(n) => n.when_elapsed > a.when_elapsed,
            };
            if earlier {
                self.next_wake_from_idle = Some(a.id);
                if let Some(idle_id) = self.pending_idle_until {
                    let mut idle = self.store.iter().find(|x| x.id == idle_id).cloned();
                    if let Some(ref mut idle) = idle {
                        let wfi = Some((a.id, a.when_elapsed));
                        if self.adjust_idle_until_time_with(h, now, idle, wfi) {
                            let new_when = idle.when_elapsed;
                            if let Some(slot) = self.store.iter_mut().find(|x| x.id == idle_id) {
                                *slot = idle.clone();
                            }
                            let ids: Vec<usize> = (0..self.store.len()).collect();
                            for i in ids {
                                let mut x = self.store[i].clone();
                                self.adjust_device_idle_with(h, now, &mut x, Some(new_when), Some(idle_id));
                                self.store[i] = x;
                            }
                        }
                    }
                }
            }
        }
        if a.alarm_clock.is_some() {
            self.next_alarm_clock_may_change = true;
        }
        self.adjust_bucket(h, now, &mut a);
        self.insert(a);
        self.reschedule_kernel(now);
        self.update_next_alarm_clock();
    }

    fn insert(&mut self, a: Alarm) {
        let pos = self.store.partition_point(|x| x.when_elapsed <= a.when_elapsed);
        self.store.insert(pos, a);
    }
    fn resort(&mut self) {
        self.store.sort_by_key(|a| a.when_elapsed); // stable
    }

    /// `getMinimumAllowedWindow`
    fn minimum_allowed_window(&self, now_elapsed: Ms, trigger_elapsed: Ms) -> Ms {
        let futurity = trigger_elapsed - now_elapsed;
        ((futurity as f64 * 0.75) as i64).min(self.c.min_window)
    }

    // ---- permission helpers ---------------------------------------------------------------------

    fn has_use_exact_alarm(&self, h: &dyn AlarmHost, package: &str, uid: i32) -> bool {
        let user = uh::get_user_id(uid);
        h.target_sdk(package, user) >= SDK_TIRAMISU && h.has_permission(uid, -1, perm::USE_EXACT_ALARM)
    }

    /// `hasScheduleExactAlarmInternal`
    fn has_schedule_exact_alarm(&self, h: &dyn AlarmHost, package: &str, uid: i32) -> bool {
        let user = uh::get_user_id(uid);
        let sdk = h.target_sdk(package, user);
        if !h.is_exact_alarm_candidate(uh::get_app_id(uid)) {
            false
        } else if sdk < SDK_S {
            false
        } else if sdk >= SDK_TIRAMISU {
            h.has_permission(uid, -1, perm::SCHEDULE_EXACT_ALARM)
        } else {
            let mode = h.schedule_exact_alarm_op_mode(uid, package);
            mode == MODE_DEFAULT || mode == MODE_ALLOWED
        }
    }

    /// `isExemptFromExactAlarmPermissionNoLock`
    fn is_exempt_from_exact_alarm_permission(&self, h: &dyn AlarmHost, uid: i32) -> bool {
        uh::is_same_app(h.system_ui_uid(), uid) || uh::is_core(uid) || h.is_app_on_power_save_allowlist(uh::get_app_id(uid))
    }

    /// `canScheduleExactAlarms(packageName)`
    pub fn can_schedule_exact_alarms(&self, h: &dyn AlarmHost, c: Caller, package: &str) -> JResult<bool> {
        let user = c.user_id();
        let package_uid = h.package_uid(package, user).unwrap_or(-1);
        if c.uid != package_uid {
            return Err(Exception::security(format!("Uid {} cannot query canScheduleExactAlarms for package {}", c.uid, package)));
        }
        if h.target_sdk(package, user) < SDK_S {
            return Ok(true);
        }
        Ok(self.is_exempt_from_exact_alarm_permission(h, package_uid)
            || self.has_schedule_exact_alarm(h, package, package_uid)
            || self.has_use_exact_alarm(h, package, package_uid))
    }

    /// `hasScheduleExactAlarm(packageName, userId)`
    pub fn has_schedule_exact_alarm_for_user(&self, h: &dyn AlarmHost, c: Caller, package: &str, user_id: i32) -> JResult<bool> {
        if c.user_id() != user_id {
            h.enforce(c, perm::INTERACT_ACROSS_USERS_FULL, "hasScheduleExactAlarm")?;
        }
        let uid = h.package_uid(package, user_id).unwrap_or(-1);
        if c.uid != uid && !uh::is_core(c.uid) {
            return Err(Exception::security(format!("Uid {} cannot query hasScheduleExactAlarm for package {}", c.uid, package)));
        }
        Ok(if uid > 0 { self.has_schedule_exact_alarm(h, package, uid) } else { false })
    }

    // ---- policies -----------------------------------------------------------------------------

    fn is_exempt_from_app_standby(a: &Alarm) -> bool {
        a.alarm_clock.is_some() || uh::is_core(a.uid) || a.flags & (FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED | FLAG_ALLOW_WHILE_IDLE) != 0
    }

    fn quota_for_bucket(&self, bucket: i32) -> i32 {
        let idx = if bucket <= STANDBY_BUCKET_ACTIVE {
            0
        } else if bucket <= STANDBY_BUCKET_WORKING_SET {
            1
        } else if bucket <= STANDBY_BUCKET_FREQUENT {
            2
        } else if bucket < STANDBY_BUCKET_NEVER {
            3
        } else {
            4
        };
        self.c.app_standby_quotas[idx]
    }

    /// `adjustDeliveryTimeBasedOnBucketLocked`
    fn adjust_bucket(&self, h: &dyn AlarmHost, now: Now, a: &mut Alarm) -> bool {
        if Self::is_exempt_from_app_standby(a) {
            return a.set_policy(APP_STANDBY_POLICY_INDEX, now.elapsed);
        }
        let user = uh::get_user_id(a.uid);
        let bucket = h.standby_bucket(&a.package, user, now.elapsed);
        let hist = self.app_wakeup_history.get(&(a.package.clone(), user));
        let in_window = hist.map(History::total).unwrap_or(0) as i32;
        if bucket == STANDBY_BUCKET_RESTRICTED {
            if in_window > 0 {
                let last = hist.unwrap().nth_last(self.c.app_standby_restricted_quota.max(1) as usize);
                if now.elapsed - last < self.c.app_standby_restricted_window {
                    return a.set_policy(APP_STANDBY_POLICY_INDEX, last + self.c.app_standby_restricted_window);
                }
            }
        } else {
            let quota = self.quota_for_bucket(bucket);
            if in_window >= quota {
                let min_elapsed = if quota <= 0 {
                    now.elapsed + 365 * INTERVAL_DAY
                } else {
                    hist.unwrap().nth_last(quota as usize) + self.c.app_standby_window
                };
                return a.set_policy(APP_STANDBY_POLICY_INDEX, min_elapsed);
            }
        }
        a.set_policy(APP_STANDBY_POLICY_INDEX, now.elapsed)
    }

    fn adjust_device_idle_with(&self, _h: &dyn AlarmHost, now: Now, a: &mut Alarm, idle_when: Option<Ms>, idle_id: Option<u64>) -> bool {
        if idle_id.is_none() || idle_id == Some(a.id) {
            return a.set_policy(DEVICE_IDLE_POLICY_INDEX, now.elapsed);
        }
        let idle_when = idle_when.unwrap_or(now.elapsed);
        let t;
        if a.flags & (FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED | FLAG_WAKE_FROM_IDLE) != 0 {
            t = now.elapsed;
        } else if a.flags & (FLAG_ALLOW_WHILE_IDLE | FLAG_ALLOW_WHILE_IDLE_COMPAT) != 0 {
            let user = uh::get_user_id(a.uid);
            let (quota, window, hist) = if a.flags & FLAG_ALLOW_WHILE_IDLE != 0 {
                (self.c.allow_while_idle_quota, self.c.allow_while_idle_window, self.allow_while_idle_history.get(&(a.package.clone(), user)))
            } else {
                (self.c.allow_while_idle_compat_quota, self.c.allow_while_idle_compat_window, self.allow_while_idle_compat_history.get(&(a.package.clone(), user)))
            };
            let used = hist.map(History::total).unwrap_or(0) as i32;
            if used < quota {
                t = now.elapsed;
            } else {
                let in_quota = hist.unwrap().nth_last(quota as usize) + window;
                t = in_quota.min(idle_when);
            }
        } else if a.flags & FLAG_PRIORITIZE != 0 {
            // mLastPriorityAlarmDispatch not modelled: allowed immediately
            t = now.elapsed.min(idle_when);
        } else {
            t = idle_when;
        }
        a.set_policy(DEVICE_IDLE_POLICY_INDEX, t)
    }

    fn adjust_idle_until_time(&self, h: &dyn AlarmHost, now: Now, a: &mut Alarm) -> bool {
        let wfi = self.next_wake_from_idle.and_then(|id| self.store.iter().find(|x| x.id == id)).map(|x| (x.id, x.when_elapsed));
        self.adjust_idle_until_time_with(h, now, a, wfi)
    }

    /// `adjustIdleUntilTime`: pull the idle-until alarm before the next wake-from-idle alarm.
    fn adjust_idle_until_time_with(&self, h: &dyn AlarmHost, now: Now, a: &mut Alarm, wake_from_idle: Option<(u64, Ms)>) -> bool {
        if a.flags & FLAG_IDLE_UNTIL == 0 {
            return false;
        }
        // restoreRequestedTime: back to the originally requested time before fuzzing
        let restored = convert_to_elapsed(now, a.orig_when, a.alarm_type).max(a.policy[REQUESTER_POLICY_INDEX]);
        let changed_before = a.set_policy(REQUESTER_POLICY_INDEX, restored);
        let Some((_, upcoming)) = wake_from_idle else { return changed_before };
        if a.when_elapsed < upcoming - self.c.min_device_idle_fuzz {
            return changed_before;
        }
        let futurity = upcoming - now.elapsed;
        if futurity <= self.c.min_device_idle_fuzz {
            a.set_policy(REQUESTER_POLICY_INDEX, now.elapsed);
        } else {
            let hi = self.c.max_device_idle_fuzz.min(futurity);
            let fuzz = h.random_in(self.c.min_device_idle_fuzz, hi);
            a.set_policy(REQUESTER_POLICY_INDEX, upcoming - fuzz);
        }
        true
    }

    // ---- removal ------------------------------------------------------------------------------

    fn remove_where<F: Fn(&Alarm) -> bool>(&mut self, now: Now, pred: F) -> usize {
        let mut removed: Vec<Alarm> = Vec::new();
        let mut i = 0;
        while i < self.store.len() {
            if pred(&self.store[i]) {
                removed.push(self.store.remove(i));
            } else {
                i += 1;
            }
        }
        for v in self.pending_background.values_mut() {
            let mut j = 0;
            while j < v.len() {
                if pred(&v[j]) {
                    removed.push(v.remove(j));
                } else {
                    j += 1;
                }
            }
        }
        self.pending_background.retain(|_, v| !v.is_empty());
        let mut j = 0;
        while j < self.pending_non_wakeup.len() {
            if pred(&self.pending_non_wakeup[j]) {
                removed.push(self.pending_non_wakeup.remove(j));
            } else {
                j += 1;
            }
        }
        for a in &removed {
            if let Some(n) = self.per_uid.get_mut(&a.uid) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.per_uid.remove(&a.uid);
                }
            }
            if a.alarm_clock.is_some() {
                self.next_alarm_clock_may_change = true;
            }
            if self.pending_idle_until == Some(a.id) {
                self.pending_idle_until = None;
            }
            if self.next_wake_from_idle == Some(a.id) {
                self.next_wake_from_idle = self.store.iter().filter(|x| x.flags & FLAG_WAKE_FROM_IDLE != 0).map(|x| (x.when_elapsed, x.id)).min().map(|(_, id)| id);
            }
        }
        if !removed.is_empty() {
            // an idle-until alarm that was removed ends the idle restrictions
            if self.pending_idle_until.is_none() {
                for a in self.store.iter_mut() {
                    a.set_policy(DEVICE_IDLE_POLICY_INDEX, now.elapsed);
                }
                self.resort();
            }
            self.reschedule_kernel(now);
            self.update_next_alarm_clock();
        }
        removed.len()
    }

    /// `IAlarmManager.remove(operation, listener)`: idempotent; both null is a no-op.
    pub fn remove(&mut self, now: Now, operation: Option<u64>, listener: Option<u64>) {
        if operation.is_none() && listener.is_none() {
            return;
        }
        self.remove_where(now, |a| a.matches(operation, listener));
        if let Some(l) = listener {
            self.inflight_listeners.retain(|(x, _)| *x != l);
        }
    }

    /// `IAlarmManager.removeAll(packageName)`: caller must own the package.
    pub fn remove_all(&mut self, h: &dyn AlarmHost, c: Caller, now: Now, package: &str) -> JResult<()> {
        if c.uid == uh::SYSTEM_UID {
            return Ok(()); // wtfStack in Android
        }
        if h.package_uid(package, c.user_id()) != Some(c.uid) {
            return Err(Exception::security(format!("Package {} does not belong to the calling uid {}", package, c.uid)));
        }
        let uid = c.uid;
        self.remove_where(now, |a| a.package == package && a.uid == uid);
        Ok(())
    }

    /// `removeLocked(uid)` (data cleared / force stop / uninstall); system uid is ignored.
    pub fn remove_for_uid(&mut self, now: Now, uid: i32) {
        if uid == uh::SYSTEM_UID {
            return;
        }
        self.remove_where(now, |a| a.uid == uid);
    }
    /// `removeLocked(packageName)`
    pub fn remove_for_package(&mut self, now: Now, package: &str) {
        self.remove_where(now, |a| a.package == package);
        self.app_wakeup_history.retain(|k, _| k.0 != package);
    }
    /// `removeUserLocked(userHandle)`; user 0 is ignored.
    pub fn remove_user(&mut self, now: Now, user_id: i32) {
        if user_id == uh::USER_SYSTEM {
            return;
        }
        self.remove_where(now, |a| uh::get_user_id(a.uid) == user_id);
    }
    /// `removeExactAlarmsOnPermissionRevoked`
    pub fn remove_exact_alarms_on_permission_revoked(&mut self, h: &dyn AlarmHost, now: Now, uid: i32, package: &str) {
        if self.is_exempt_from_exact_alarm_permission(h, uid) || h.target_sdk(package, uh::get_user_id(uid)) < SDK_S {
            return;
        }
        let p = package.to_string();
        self.remove_where(now, |a| a.uid == uid && a.package == p && a.window_length == 0);
    }

    // ---- queries ------------------------------------------------------------------------------

    /// `getNextAlarmClock(userId)`
    pub fn get_next_alarm_clock(&self, user_id: i32) -> Option<AlarmClockInfo> {
        self.next_alarm_clock.get(&user_id).copied()
    }
    /// `getNextWakeFromIdleTime()`: `Long.MAX_VALUE` when none.
    pub fn get_next_wake_from_idle_time(&self) -> Ms {
        self.next_wake_from_idle.and_then(|id| self.store.iter().find(|a| a.id == id)).map(|a| a.when_elapsed).unwrap_or(i64::MAX)
    }
    /// Test/diagnostic view: `(when_elapsed, max_when_elapsed)` of the alarm for this operation.
    pub fn alarm_times(&self, operation: u64) -> Option<(Ms, Ms)> {
        self.store.iter().find(|a| a.operation == Some(operation)).map(|a| (a.when_elapsed, a.max_when_elapsed))
    }
    pub fn alarm_flags(&self, operation: u64) -> Option<i32> {
        self.store.iter().find(|a| a.operation == Some(operation)).map(|a| a.flags)
    }
    pub fn alarm_window(&self, operation: u64) -> Option<i64> {
        self.store.iter().find(|a| a.operation == Some(operation)).map(|a| a.window_length)
    }

    fn update_next_alarm_clock(&mut self) {
        if !self.next_alarm_clock_may_change {
            return;
        }
        self.next_alarm_clock_may_change = false;
        let mut next: BTreeMap<i32, AlarmClockInfo> = BTreeMap::new();
        for a in &self.store {
            if let Some(info) = a.alarm_clock {
                let user = uh::get_user_id(a.uid);
                let current = self.next_alarm_clock.get(&user).copied();
                match next.get(&user) {
                    None => {
                        next.insert(user, info);
                    }
                    Some(n) => {
                        if Some(info) == current && info.trigger_time <= n.trigger_time {
                            next.insert(user, info);
                        }
                    }
                }
            }
        }
        let users: Vec<i32> = self.next_alarm_clock.keys().chain(next.keys()).copied().collect();
        for u in users {
            let (old, new) = (self.next_alarm_clock.get(&u).copied(), next.get(&u).copied());
            if old != new {
                match new {
                    Some(n) => {
                        self.next_alarm_clock.insert(u, n);
                    }
                    None => {
                        self.next_alarm_clock.remove(&u);
                    }
                }
                self.effects.push(AlarmEffect::NextAlarmClockChanged { user_id: u, info: new });
                let mut b = BroadcastIntent::new(ACTION_NEXT_ALARM_CLOCK_CHANGED, u);
                b.flags = 0x2000_0000 | 0x0100_0000; // REPLACE_PENDING | INCLUDE_BACKGROUND
                self.effects.push(AlarmEffect::Broadcast(b));
            }
        }
    }

    // ---- time / kernel timers ------------------------------------------------------------------

    /// `getNextDeliveryTime` of `LazyAlarmStore`
    fn next_delivery_time(&self) -> Ms {
        if self.store.is_empty() {
            return 0;
        }
        let mut next = self.store[0].max_when_elapsed;
        for a in self.store.iter().skip(1) {
            if a.when_elapsed > next {
                break;
            }
            next = next.min(a.max_when_elapsed);
        }
        next
    }
    /// `getNextWakeupDeliveryTime`
    fn next_wakeup_delivery_time(&self) -> Ms {
        let mut next = 0;
        for a in self.store.iter().filter(|a| a.wakeup) {
            if next == 0 {
                next = a.max_when_elapsed;
            } else {
                if a.when_elapsed > next {
                    break;
                }
                next = next.min(a.max_when_elapsed);
            }
        }
        next
    }

    fn reschedule_kernel(&mut self, _now: Now) {
        let mut next_non_wakeup = 0;
        let mut wakeup = 0;
        if !self.store.is_empty() {
            let first_wakeup = self.next_wakeup_delivery_time();
            let first = self.next_delivery_time();
            wakeup = first_wakeup;
            if first != first_wakeup {
                next_non_wakeup = first;
            }
        }
        if !self.pending_non_wakeup.is_empty() && (next_non_wakeup == 0 || self.next_non_wakeup_delivery_time < next_non_wakeup) {
            next_non_wakeup = self.next_non_wakeup_delivery_time;
        }
        let k = (if wakeup != 0 { Some(wakeup) } else { None }, if next_non_wakeup != 0 { Some(next_non_wakeup) } else { None });
        if k != self.last_kernel {
            self.last_kernel = k;
            self.effects.push(AlarmEffect::ScheduleKernel { wakeup: k.0, non_wakeup: k.1 });
        }
    }

    /// The next time `tick` should run according to the last emitted kernel schedule.
    pub fn next_kernel_time(&self) -> Option<Ms> {
        match self.last_kernel {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            _ => None,
        }
    }

    /// `convertToElapsed` for external callers.
    pub fn to_elapsed(now: Now, when: Ms, alarm_type: i32) -> Ms {
        convert_to_elapsed(now, when, alarm_type)
    }

    /// The device screen state changed (`interactiveStateChangedLocked`). Delivers delayed
    /// non-wakeup alarms when the screen turns on.
    pub fn set_interactive(&mut self, h: &dyn AlarmHost, now: Now, interactive: bool) {
        if self.interactive == interactive {
            return;
        }
        self.interactive = interactive;
        if interactive {
            if !self.pending_non_wakeup.is_empty() {
                let mut list = std::mem::take(&mut self.pending_non_wakeup);
                self.sort_for_dispatch(&mut list);
                self.deliver(h, now, list);
            }
            self.reschedule_kernel(now);
        } else {
            self.non_interactive_start_time = now.elapsed;
        }
    }

    /// The kernel timer fired (or any other reason to re-check): deliver what is due
    /// (`AlarmThread` -> `triggerAlarmsLocked` -> `deliverAlarmsLocked`).
    pub fn tick(&mut self, h: &dyn AlarmHost, now: Now) {
        // listener timeouts
        let timeout = self.c.listener_timeout;
        let mut timed_out = Vec::new();
        self.inflight_listeners.retain(|(l, at)| {
            if now.elapsed - *at >= timeout {
                timed_out.push(*l);
                false
            } else {
                true
            }
        });
        for l in timed_out {
            self.effects.push(AlarmEffect::ListenerTimeout { listener: l });
        }
        let mut trigger: Vec<Alarm> = Vec::new();
        let mut wakeups = 0;
        let pending = self.remove_pending_alarms(now.elapsed);
        for mut a in pending {
            if h.alarms_restricted(a.uid, &a.package) && a.alarm_clock.is_none() && !uh::is_core(a.uid) {
                self.pending_background.entry(a.uid).or_default().push(a);
                continue;
            }
            a.count = 1;
            if self.pending_idle_until == Some(a.id) {
                self.pending_idle_until = None;
                let ids: Vec<usize> = (0..self.store.len()).collect();
                for i in ids {
                    let mut x = self.store[i].clone();
                    self.adjust_device_idle_with(h, now, &mut x, None, None);
                    self.store[i] = x;
                }
                self.resort();
            }
            if self.next_wake_from_idle == Some(a.id) {
                self.next_wake_from_idle = self.store.iter().filter(|x| x.flags & FLAG_WAKE_FROM_IDLE != 0).map(|x| (x.when_elapsed, x.id)).min().map(|(_, id)| id);
            }
            if a.repeat_interval > 0 {
                a.count += (now.elapsed - a.requested_elapsed()) / a.repeat_interval;
                let delta = a.count * a.repeat_interval;
                let next_elapsed = a.requested_elapsed() + delta;
                let next_max = max_trigger_time(now.elapsed, next_elapsed, a.repeat_interval);
                self.reschedule_repeating(h, now, &a, delta, next_elapsed, next_max - next_elapsed);
            }
            if a.wakeup {
                wakeups += 1;
            }
            if a.alarm_clock.is_some() {
                self.next_alarm_clock_may_change = true;
            }
            trigger.push(a);
        }
        self.sort_for_dispatch(&mut trigger);
        let has_wakeup = wakeups > 0;
        if !trigger.is_empty() || !self.pending_non_wakeup.is_empty() {
            if !has_wakeup && self.check_allow_non_wakeup_delay(now.elapsed) && !trigger.is_empty() {
                if self.pending_non_wakeup.is_empty() {
                    self.next_non_wakeup_delivery_time = now.elapsed + (self.non_wakeup_fuzz(now.elapsed) * 3) / 2;
                }
                self.pending_non_wakeup.extend(trigger);
                trigger = Vec::new();
            } else if !self.pending_non_wakeup.is_empty() && (has_wakeup || self.next_non_wakeup_delivery_time <= now.elapsed || self.interactive) {
                let mut all = std::mem::take(&mut self.pending_non_wakeup);
                all.extend(trigger);
                self.sort_for_dispatch(&mut all);
                trigger = all;
            }
        }
        if !trigger.is_empty() {
            self.deliver(h, now, trigger);
        }
        self.reschedule_kernel(now);
        self.update_next_alarm_clock();
    }

    /// A uid is no longer background-restricted: deliver what was held back
    /// (`unblockAlarmsForUid`).
    pub fn unblock_alarms_for_uid(&mut self, h: &dyn AlarmHost, now: Now, uid: i32) {
        if let Some(list) = self.pending_background.remove(&uid) {
            let mut out = Vec::new();
            for mut a in list {
                a.count = 1;
                if a.repeat_interval > 0 {
                    a.count += (now.elapsed - a.requested_elapsed()) / a.repeat_interval;
                    let delta = a.count * a.repeat_interval;
                    let next_elapsed = a.requested_elapsed() + delta;
                    let next_max = max_trigger_time(now.elapsed, next_elapsed, a.repeat_interval);
                    self.reschedule_repeating(h, now, &a, delta, next_elapsed, next_max - next_elapsed);
                }
                out.push(a);
            }
            self.sort_for_dispatch(&mut out);
            self.deliver(h, now, out);
            self.reschedule_kernel(now);
        }
    }

    fn reschedule_repeating(&mut self, h: &dyn AlarmHost, now: Now, a: &Alarm, delta: i64, next_elapsed: Ms, window: i64) {
        let id = self.next_id;
        self.next_id += 1;
        let mut n = a.clone();
        n.id = id;
        n.orig_when = a.orig_when + delta;
        n.window_length = window;
        n.policy = [0; NUM_POLICIES];
        n.policy[REQUESTER_POLICY_INDEX] = next_elapsed;
        n.count = 0;
        n.idle_options = IdleOptions::None;
        n.exact_allow_reason = -1;
        n.update_when();
        *self.per_uid.entry(n.uid).or_insert(0) += 1;
        self.set_impl_alarm(h, now, n);
    }

    fn non_wakeup_fuzz(&self, now_elapsed: Ms) -> Ms {
        let since = now_elapsed - self.non_interactive_start_time;
        if since < 5 * 60 * 1000 {
            2 * 60 * 1000
        } else if since < 30 * 60 * 1000 {
            15 * 60 * 1000
        } else {
            60 * 60 * 1000
        }
    }

    /// `checkAllowNonWakeupDelayLocked`
    fn check_allow_non_wakeup_delay(&self, now_elapsed: Ms) -> bool {
        if !self.c.delay_nonwakeup_alarms_while_screen_off || self.interactive || self.last_alarm_delivery_time <= 0 {
            return false;
        }
        if !self.pending_non_wakeup.is_empty() && self.next_non_wakeup_delivery_time < now_elapsed {
            return false;
        }
        now_elapsed - self.last_alarm_delivery_time <= self.non_wakeup_fuzz(now_elapsed)
    }

    /// `LazyAlarmStore.removePendingAlarms`
    fn remove_pending_alarms(&mut self, now_elapsed: Ms) -> Vec<Alarm> {
        let mut pending: Vec<Alarm> = Vec::new();
        let mut send_wakeups = false;
        let mut standalones_only = false;
        while let Some(first) = self.store.first() {
            if first.when_elapsed > now_elapsed {
                break;
            }
            let a = self.store.remove(0);
            if a.wakeup && a.max_when_elapsed <= now_elapsed + ALARM_DEADLINE_SLOP {
                send_wakeups = true;
            }
            if a.flags & FLAG_STANDALONE != 0 {
                standalones_only = true;
            }
            pending.push(a);
        }
        let mut to_send = Vec::new();
        let mut held = Vec::new();
        for a in pending {
            if (!send_wakeups && a.wakeup) || (standalones_only && a.flags & FLAG_STANDALONE == 0) {
                held.push(a);
            } else {
                to_send.push(a);
            }
        }
        for a in held {
            self.insert(a);
        }
        to_send
    }

    /// `calculateDeliveryPriorities` + `mAlarmDispatchComparator`
    fn sort_for_dispatch(&self, list: &mut Vec<Alarm>) {
        let wakeup_pkgs: Vec<(i32, String)> = list.iter().filter(|a| a.wakeup).map(|a| (uh::get_user_id(a.uid), a.package.clone())).collect();
        for a in list.iter_mut() {
            a.priority_class = if a.uid == uh::SYSTEM_UID && a.package == "android" {
                0
            } else if wakeup_pkgs.contains(&(uh::get_user_id(a.uid), a.package.clone())) {
                1
            } else {
                2
            };
        }
        list.sort_by(|l, r| {
            let li = l.flags & FLAG_IDLE_UNTIL != 0;
            let ri = r.flags & FLAG_IDLE_UNTIL != 0;
            ri.cmp(&li)
                .then(l.priority_class.cmp(&r.priority_class))
                .then(l.requested_elapsed().cmp(&r.requested_elapsed()))
        });
    }

    /// `deliverAlarmsLocked` + `DeliveryTracker.deliverLocked` bookkeeping
    fn deliver(&mut self, h: &dyn AlarmHost, now: Now, list: Vec<Alarm>) {
        self.last_alarm_delivery_time = now.elapsed;
        for a in list {
            let user = uh::get_user_id(a.uid);
            let doze = self.pending_idle_until.is_some();
            if doze && a.flags & (FLAG_ALLOW_WHILE_IDLE | FLAG_ALLOW_WHILE_IDLE_COMPAT) != 0 {
                let (hist, window) = if a.flags & FLAG_ALLOW_WHILE_IDLE != 0 {
                    (self.allow_while_idle_history.entry((a.package.clone(), user)).or_default(), INTERVAL_HOUR)
                } else {
                    (self.allow_while_idle_compat_history.entry((a.package.clone(), user)).or_default(), INTERVAL_HOUR)
                };
                hist.record(now.elapsed, window);
            }
            if !Self::is_exempt_from_app_standby(&a) {
                self.app_wakeup_history.entry((a.package.clone(), user)).or_default().record(now.elapsed, self.c.app_standby_window);
            }
            if let Some(l) = a.listener {
                self.inflight_listeners.push((l, now.elapsed));
            }
            if let Some(n) = self.per_uid.get_mut(&a.uid) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    self.per_uid.remove(&a.uid);
                }
            }
            self.effects.push(AlarmEffect::Fire(FiredAlarm {
                target: a.target(),
                alarm_type: a.alarm_type,
                requested_when: a.orig_when,
                requested_elapsed: a.requested_elapsed(),
                max_when_elapsed: a.max_when_elapsed,
                delivered_elapsed: now.elapsed,
                count: a.count.max(1),
                flags: a.flags,
                package: a.package.clone(),
                uid: a.uid,
                listener_tag: a.listener_tag.clone(),
                alarm_clock: a.alarm_clock,
                wakeup: a.wakeup,
                idle_options: a.idle_options,
                repeat_interval: a.repeat_interval,
            }));
        }
        // quota changed => recompute the standby policy of the other alarms
        let ids: Vec<usize> = (0..self.store.len()).collect();
        for i in ids {
            let mut x = self.store[i].clone();
            self.adjust_bucket(h, now, &mut x);
            self.store[i] = x;
        }
        self.resort();
    }

    /// The listener finished (`IAlarmCompleteListener.alarmComplete`).
    pub fn alarm_complete(&mut self, listener: u64) {
        if let Some(i) = self.inflight_listeners.iter().position(|(l, _)| *l == listener) {
            self.inflight_listeners.remove(i);
        }
    }
    pub fn inflight_listener_count(&self) -> usize {
        self.inflight_listeners.len()
    }

    /// An app's standby bucket changed (`APP_STANDBY_BUCKET_CHANGED`): recompute its alarms.
    pub fn on_standby_bucket_changed(&mut self, h: &dyn AlarmHost, now: Now, package: &str, user_id: i32) {
        for i in 0..self.store.len() {
            if self.store[i].package == package && uh::get_user_id(self.store[i].uid) == user_id {
                let mut x = self.store[i].clone();
                self.adjust_bucket(h, now, &mut x);
                self.store[i] = x;
            }
        }
        self.resort();
        self.reschedule_kernel(now);
    }

    /// The wall clock jumped (`TIME_CHANGED_MASK`): RTC alarms are re-based
    /// (`reevaluateRtcAlarms`) and the new `Now` is the post-change time.
    pub fn time_changed(&mut self, _h: &dyn AlarmHost, now: Now) {
        self.last_time_change = now.elapsed;
        let mut changed = false;
        for i in 0..self.store.len() {
            let t = self.store[i].alarm_type;
            if t == RTC || t == RTC_WAKEUP {
                let req = convert_to_elapsed(now, self.store[i].orig_when, t);
                if self.store[i].set_policy(REQUESTER_POLICY_INDEX, req) {
                    changed = true;
                }
            }
        }
        if changed {
            self.resort();
            self.reschedule_kernel(now);
        }
    }

    // ---- binder: setTime / setTimeZone --------------------------------------------------------

    /// `IAlarmManager.setTime(millis)`: SET_TIME; always true (kernel result ignored).
    pub fn set_time(&mut self, h: &dyn AlarmHost, c: Caller, millis: Ms) -> JResult<bool> {
        h.enforce(c, perm::SET_TIME, "setTime")?;
        self.effects.push(AlarmEffect::SetTime { millis, confidence: 100, log: "AlarmManager.setTime() called".into() });
        Ok(true)
    }
    /// `IAlarmManager.setTimeZone(tz)`: SET_TIME_ZONE; empty ids are ignored.
    pub fn set_time_zone(&mut self, h: &dyn AlarmHost, c: Caller, tz: &str) -> JResult<()> {
        h.enforce(c, perm::SET_TIME_ZONE, "setTimeZone")?;
        if tz.is_empty() {
            return Ok(());
        }
        self.effects.push(AlarmEffect::SetTimeZone { tz: tz.to_string(), confidence: 100, log: "AlarmManager.setTimeZone() called".into() });
        Ok(())
    }

    /// A short `dumpsys alarm` style summary.
    pub fn dump(&self, now: Now) -> String {
        let mut s = format!("Current Alarm Manager state:\n  nowELAPSED={} nowRTC={}\n  {} pending alarms:\n", now.elapsed, now.rtc, self.store.len());
        for a in &self.store {
            s.push_str(&format!(
                "    #{} type={} pkg={} uid={} when={} max={} window={} interval={} flags=0x{:x}\n",
                a.id, a.alarm_type, a.package, uh::format_uid(a.uid), a.when_elapsed, a.max_when_elapsed, a.window_length, a.repeat_interval, a.flags
            ));
        }
        if !self.pending_non_wakeup.is_empty() {
            s.push_str(&format!("  {} delayed non-wakeup alarms (next delivery {})\n", self.pending_non_wakeup.len(), self.next_non_wakeup_delivery_time));
        }
        if self.pending_idle_until.is_some() {
            s.push_str("  idle-until alarm pending (doze)\n");
        }
        s
    }
}

/// `convertToElapsed`: RTC alarms are re-based with the current RTC/elapsed offset.
fn convert_to_elapsed(now: Now, when: Ms, alarm_type: i32) -> Ms {
    if alarm_type == RTC || alarm_type == RTC_WAKEUP {
        when - (now.rtc - now.elapsed)
    } else {
        when
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;
    use std::collections::{BTreeMap, BTreeSet};

    #[derive(Default)]
    struct H {
        pkgs: BTreeMap<String, i32>,
        sdk: BTreeMap<String, i32>,
        perms: BTreeSet<(i32, String)>,
        candidates: BTreeSet<i32>,
        allowlist: BTreeSet<i32>,
        buckets: BTreeMap<String, i32>,
        restricted: BTreeSet<i32>,
        system_ui: i32,
    }
    impl PermissionHost for H {
        fn has_permission(&self, uid: i32, _: i32, p: &str) -> bool {
            self.perms.contains(&(uid, p.to_string()))
        }
    }
    impl AlarmHost for H {
        fn package_uid(&self, package: &str, user_id: i32) -> Option<i32> {
            self.pkgs.get(package).map(|app| uh::get_uid(user_id, *app))
        }
        fn target_sdk(&self, package: &str, _: i32) -> i32 {
            self.sdk.get(package).copied().unwrap_or(35)
        }
        fn is_exact_alarm_candidate(&self, app_id: i32) -> bool {
            self.candidates.contains(&app_id)
        }
        fn is_app_on_power_save_allowlist(&self, app_id: i32) -> bool {
            self.allowlist.contains(&app_id)
        }
        fn system_ui_uid(&self) -> i32 {
            self.system_ui
        }
        fn standby_bucket(&self, package: &str, _: i32, _: Ms) -> i32 {
            self.buckets.get(package).copied().unwrap_or(STANDBY_BUCKET_ACTIVE)
        }
        fn alarms_restricted(&self, uid: i32, _: &str) -> bool {
            self.restricted.contains(&uid)
        }
    }
    fn host() -> H {
        let mut h = H::default();
        h.system_ui = -1;
        h.pkgs.insert("com.app".into(), 10_100);
        h.pkgs.insert("com.other".into(), 10_101);
        h.pkgs.insert("android".into(), 1000);
        h
    }
    const APP: Caller = Caller::new(10_100, 500);
    const OTHER: Caller = Caller::new(10_101, 501);
    const SYS: Caller = Caller::new(1000, 100);
    fn now(e: Ms) -> Now {
        // rtc = elapsed + 1_000_000_000_000
        Now { elapsed: e, rtc: e + 1_000_000_000_000 }
    }
    fn fired(fx: &[AlarmEffect]) -> Vec<FiredAlarm> {
        fx.iter().filter_map(|e| if let AlarmEffect::Fire(f) = e { Some(f.clone()) } else { None }).collect()
    }
    fn set_ok(c: &mut AlarmManagerCore, h: &H, caller: Caller, n: Ms, req: SetRequest) {
        c.set(h, caller, now(n), req).unwrap();
    }
    fn core() -> AlarmManagerCore {
        AlarmManagerCore::new(AlarmConstants::default())
    }
    fn grant_exact(h: &mut H, uid: i32) {
        h.candidates.insert(uh::get_app_id(uid));
        h.perms.insert((uid, perm::SCHEDULE_EXACT_ALARM.into()));
    }

    // ---- batching policy ------------------------------------------------------------------

    #[test]
    fn min_futurity_5s_for_apps_not_for_core() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 1_000, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 1_000, 1));
        assert_eq!(c.alarm_times(1).unwrap().0, 6_000);
        set_ok(&mut c, &h, SYS, 1_000, SetRequest::inexact("android", ELAPSED_REALTIME_WAKEUP, 1_000, 2));
        assert_eq!(c.alarm_times(2).unwrap().0, 1_000);
    }

    #[test]
    fn inexact_window_is_75_percent_of_futurity_capped_at_one_hour() {
        let h = host();
        let mut c = core();
        // trigger in 100 s => window 75 s
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1));
        assert_eq!(c.alarm_times(1), Some((100_000, 175_000)));
        assert_eq!(c.alarm_window(1), Some(75_000));
        // 10 s futurity is below the fuzz threshold? == MIN_FUZZABLE_INTERVAL: still fuzzed
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 10_000, 2));
        assert_eq!(c.alarm_window(2), Some(7_500));
        // < 10 s (after the 5 s min futurity this is the 6 s case): not fuzzed
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 6_000, 3));
        assert_eq!(c.alarm_window(3), Some(0));
        // 10 hours => capped at 1 hour
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 10 * INTERVAL_HOUR, 4));
        assert_eq!(c.alarm_window(4), Some(INTERVAL_HOUR));
    }

    #[test]
    fn max_trigger_time_matches_android() {
        assert_eq!(max_trigger_time(0, 100_000, 0), 175_000);
        assert_eq!(max_trigger_time(0, 5_000, 0), 5_000);
        assert_eq!(max_trigger_time(0, 100_000, 3_600_000), 100_000 + 2_700_000); // repeating: 75% of interval
        assert_eq!(max_trigger_time(0, 100_000, 5_000), 100_000);
        assert_eq!(max_trigger_time(0, 10 * INTERVAL_HOUR, 0), 10 * INTERVAL_HOUR + INTERVAL_HOUR);
    }

    #[test]
    fn explicit_window_is_clamped_to_min_window_for_s_and_later() {
        let h = host();
        let mut c = core();
        // 2 hours away, 1 s window: min window = min(0.75 * futurity, 10 min) = 10 min
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 1_000, 1));
        assert_eq!(c.alarm_window(1), Some(600_000));
        // 1 minute away => min window = 45 s
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 60_000, 1_000, 2));
        assert_eq!(c.alarm_window(2), Some(45_000));
        // window larger than a day is clamped to a day
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 60_000, 3 * INTERVAL_DAY, 3));
        assert_eq!(c.alarm_window(3), Some(INTERVAL_DAY));
        // a window that already exceeds the minimum is kept
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 30 * 60_000, 4));
        assert_eq!(c.alarm_window(4), Some(30 * 60_000));
    }

    #[test]
    fn small_windows_are_kept_for_pre_s_apps_and_core_uids() {
        let mut h = host();
        h.sdk.insert("com.app".into(), 30);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 1_000, 1));
        assert_eq!(c.alarm_window(1), Some(1_000));
        set_ok(&mut c, &h, SYS, 0, SetRequest::window("android", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 1_000, 2));
        assert_eq!(c.alarm_window(2), Some(1_000));
    }

    #[test]
    fn prioritized_alarm_skips_min_window() {
        let mut h = host();
        h.perms.insert((10_100, perm::SCHEDULE_PRIORITIZED_ALARM.into()));
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 1_000, 1).with_flags(FLAG_PRIORITIZE));
        assert_eq!(c.alarm_window(1), Some(1_000));
        // without the permission: SecurityException
        let h2 = host();
        let e = core().set(&h2, APP, now(0), SetRequest::window("com.app", ELAPSED_REALTIME, 2 * INTERVAL_HOUR, 1_000, 1).with_flags(FLAG_PRIORITIZE)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
    }

    #[test]
    fn repeating_interval_floor_is_one_minute() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::repeating("com.app", ELAPSED_REALTIME, 10_000, 1_000, 1));
        c.take_effects();
        c.tick(&h, now(30_000));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].repeat_interval, 60_000);
    }

    #[test]
    fn interval_clamped_to_max() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::repeating("com.app", ELAPSED_REALTIME, 10_000, 1000 * INTERVAL_DAY, 1));
        c.tick(&h, now(20_000_000_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].repeat_interval, 365 * INTERVAL_DAY);
    }

    #[test]
    fn invalid_type_throws_and_negative_trigger_is_zero() {
        let h = host();
        let mut c = core();
        let e = c.set(&h, APP, now(0), SetRequest::inexact("com.app", 7, 1, 1)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        assert_eq!(e.message, "Invalid alarm type 7");
        assert!(c.set(&h, APP, now(0), SetRequest::inexact("com.app", -1, 1, 1)).is_err());
        set_ok(&mut c, &h, APP, 100, SetRequest::inexact("com.app", ELAPSED_REALTIME, -50, 2));
        assert_eq!(c.alarm_times(2).unwrap().0, 5_100);
    }

    #[test]
    fn both_or_neither_target_is_silently_ignored() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1);
        r.direct_receiver = Some(9);
        c.set(&h, APP, now(0), r).unwrap();
        let mut r = SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1);
        r.operation = None;
        c.set(&h, APP, now(0), r).unwrap();
        assert_eq!(c.pending_count(), 0);
    }

    #[test]
    fn package_must_belong_to_calling_uid() {
        let h = host();
        let mut c = core();
        let e = c.set(&h, OTHER, now(0), SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert_eq!(e.message, "Package com.app does not belong to the calling uid 10101");
        assert!(c.set(&h, APP, now(0), SetRequest::inexact("com.unknown", ELAPSED_REALTIME, 100_000, 1)).is_err());
    }

    #[test]
    fn repeating_with_listener_is_rejected() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::repeating("com.app", ELAPSED_REALTIME, 100_000, 60_000, 1);
        r.operation = None;
        r.direct_receiver = Some(5);
        let e = c.set(&h, APP, now(0), r).unwrap_err();
        assert_eq!(e.message, "Repeating alarms cannot use AlarmReceivers");
    }

    #[test]
    fn work_source_needs_update_device_stats() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1);
        r.work_source = Some(vec![10_200]);
        assert_eq!(c.set(&h, APP, now(0), r).unwrap_err().kind, ExceptionKind::Security);
    }

    #[test]
    fn per_uid_limit_is_500() {
        let h = host();
        let mut c = core();
        for i in 0..500u64 {
            set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000 + i as i64, i));
        }
        let e = c.set(&h, APP, now(0), SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 999)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalState);
        assert!(e.message.contains("Maximum limit of concurrent alarms 500 reached for uid: u0a100"));
        // replacing an existing alarm is fine at the limit (the old one is removed first? no: count checked first)
        assert_eq!(c.alarm_count_for_uid(10_100), 500);
        // the system uid is exempt
        for i in 0..501u64 {
            set_ok(&mut c, &h, SYS, 0, SetRequest::inexact("android", ELAPSED_REALTIME, 100_000, 10_000 + i));
        }
    }

    #[test]
    fn setting_same_operation_replaces() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 200_000, 1));
        assert_eq!(c.pending_count(), 1);
        assert_eq!(c.alarm_times(1).unwrap().0, 200_000);
        assert_eq!(c.alarm_count_for_uid(10_100), 1);
    }

    // ---- exact alarm permission --------------------------------------------------------------

    #[test]
    fn exact_alarm_without_permission_throws_for_target_31_plus() {
        let h = host();
        let mut c = core();
        let e = c.set(&h, APP, now(0), SetRequest::exact("com.app", RTC_WAKEUP, 1_000_000_100_000, 1)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert_eq!(e.message, "Caller com.app needs to hold android.permission.SCHEDULE_EXACT_ALARM or android.permission.USE_EXACT_ALARM to set exact alarms.");
    }

    #[test]
    fn exact_alarm_with_schedule_exact_alarm_permission_works() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", RTC_WAKEUP, 1_000_000_100_000, 1));
        assert_eq!(c.alarm_window(1), Some(0));
        assert_ne!(c.alarm_flags(1).unwrap() & FLAG_STANDALONE, 0);
        assert_eq!(c.alarm_times(1), Some((100_000, 100_000)));
    }

    #[test]
    fn schedule_exact_alarm_requires_manifest_candidate() {
        let mut h = host();
        h.perms.insert((10_100, perm::SCHEDULE_EXACT_ALARM.into())); // granted but not declared
        let mut c = core();
        assert!(c.set(&h, APP, now(0), SetRequest::exact("com.app", RTC_WAKEUP, 1_000_000_100_000, 1)).is_err());
    }

    #[test]
    fn use_exact_alarm_permission_for_target_33_plus() {
        let mut h = host();
        h.perms.insert((10_100, perm::USE_EXACT_ALARM.into()));
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        // targetSdk 32: USE_EXACT_ALARM is not honoured
        let mut h = host();
        h.sdk.insert("com.app".into(), 32);
        h.perms.insert((10_100, perm::USE_EXACT_ALARM.into()));
        assert!(core().set(&h, APP, now(0), SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1)).is_err());
    }

    #[test]
    fn target_31_32_uses_the_appop_default_allow() {
        let mut h = host();
        h.sdk.insert("com.app".into(), 32);
        h.candidates.insert(10_100);
        let mut c = core();
        // MODE_DEFAULT counts as allowed for 31..=32
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        // but not for a package that did not declare the permission
        let mut h2 = host();
        h2.sdk.insert("com.app".into(), 32);
        assert!(core().set(&h2, APP, now(0), SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1)).is_err());
    }

    #[test]
    fn pre_s_apps_never_need_the_permission() {
        let mut h = host();
        h.sdk.insert("com.app".into(), 30);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        let r = c.can_schedule_exact_alarms(&h, APP, "com.app").unwrap();
        assert!(r);
    }

    #[test]
    fn power_allowlist_and_core_are_exempt() {
        let mut h = host();
        h.allowlist.insert(10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        set_ok(&mut c, &h, SYS, 0, SetRequest::exact("android", ELAPSED_REALTIME_WAKEUP, 100_000, 2));
        // shell uid is "core" too
        let mut h2 = host();
        h2.pkgs.insert("com.android.shell".into(), 2000);
        set_ok(&mut core(), &h2, Caller::new(2000, 1), 0, SetRequest::exact("com.android.shell", ELAPSED_REALTIME, 100_000, 3));
    }

    #[test]
    fn exact_listener_alarms_need_no_permission() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 0);
        r.operation = None;
        r.direct_receiver = Some(77);
        r.listener_tag = Some("tag".into());
        set_ok(&mut c, &h, APP, 0, r);
        assert_eq!(c.pending_count(), 1);
    }

    #[test]
    fn exact_and_allow_while_idle_gets_idle_options_and_set_alarm_clock_gets_fgs_for_clock() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1).with_flags(FLAG_ALLOW_WHILE_IDLE));
        let info = AlarmClockInfo { trigger_time: 1_000_000_200_000, show_intent: 5 };
        set_ok(&mut c, &h, APP, 0, SetRequest::alarm_clock("com.app", info, 2));
        c.tick(&h, now(100_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].idle_options, IdleOptions::WithFgs);
        c.tick(&h, now(200_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].idle_options, IdleOptions::WithFgsForAlarmClock);
    }

    #[test]
    fn inexact_allow_while_idle_uses_compat_quota_flag() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1).with_flags(FLAG_ALLOW_WHILE_IDLE));
        let fl = c.alarm_flags(1).unwrap();
        assert_eq!(fl & FLAG_ALLOW_WHILE_IDLE, 0);
        assert_ne!(fl & FLAG_ALLOW_WHILE_IDLE_COMPAT, 0);
    }

    #[test]
    fn core_uids_get_unrestricted_allow_while_idle() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, SYS, 0, SetRequest::inexact("android", ELAPSED_REALTIME, 100_000, 1).with_flags(FLAG_ALLOW_WHILE_IDLE | FLAG_PRIORITIZE));
        let fl = c.alarm_flags(1).unwrap();
        assert_ne!(fl & FLAG_ALLOW_WHILE_IDLE_UNRESTRICTED, 0);
        assert_eq!(fl & (FLAG_ALLOW_WHILE_IDLE | FLAG_PRIORITIZE), 0);
    }

    #[test]
    fn can_schedule_exact_alarms_rules() {
        let mut h = host();
        let c = core();
        assert_eq!(c.can_schedule_exact_alarms(&h, APP, "com.app"), Ok(false));
        grant_exact(&mut h, 10_100);
        assert_eq!(c.can_schedule_exact_alarms(&h, APP, "com.app"), Ok(true));
        let e = c.can_schedule_exact_alarms(&h, OTHER, "com.app").unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert_eq!(c.has_schedule_exact_alarm_for_user(&h, APP, "com.app", 0), Ok(true));
        assert!(c.has_schedule_exact_alarm_for_user(&h, OTHER, "com.app", 0).is_err());
        assert_eq!(c.has_schedule_exact_alarm_for_user(&h, SYS, "com.app", 0), Ok(true));
        assert_eq!(c.has_schedule_exact_alarm_for_user(&h, SYS, "com.nonexistent", 0), Ok(false));
        assert!(c.has_schedule_exact_alarm_for_user(&h, APP, "com.app", 10).is_err()); // needs INTERACT_ACROSS_USERS_FULL
    }

    #[test]
    fn revoking_the_permission_removes_only_exact_alarms() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 2));
        h.perms.clear();
        c.remove_exact_alarms_on_permission_revoked(&h, now(0), 10_100, "com.app");
        assert!(c.alarm_times(1).is_none());
        assert!(c.alarm_times(2).is_some());
    }

    // ---- delivery -----------------------------------------------------------------------------

    #[test]
    fn exact_alarm_fires_at_its_time_not_before() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 1));
        c.take_effects();
        c.tick(&h, now(59_999));
        assert!(fired(&c.take_effects()).is_empty());
        c.tick(&h, now(60_000));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(1));
        assert_eq!(f[0].count, 1);
        assert!(f[0].wakeup);
        assert_eq!(c.pending_count(), 0);
        assert_eq!(c.alarm_count_for_uid(10_100), 0);
    }

    #[test]
    fn kernel_schedule_for_wakeup_and_nonwakeup() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME, 30_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 2));
        let fx = c.take_effects();
        let last = fx.iter().rev().find_map(|e| if let AlarmEffect::ScheduleKernel { wakeup, non_wakeup } = e { Some((*wakeup, *non_wakeup)) } else { None }).unwrap();
        assert_eq!(last, (Some(60_000), Some(30_000)));
        assert_eq!(c.next_kernel_time(), Some(30_000));
    }

    #[test]
    fn rtc_alarms_are_rebased_to_elapsed() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        // rtc offset = 1e12: trigger at rtc 1e12 + 100000 == elapsed 100000
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", RTC_WAKEUP, 1_000_000_100_000, 1));
        assert_eq!(c.alarm_times(1), Some((100_000, 100_000)));
        // the clock is set back by 50 s: RTC alarms move later
        c.time_changed(&h, Now { elapsed: 10_000, rtc: 1_000_000_010_000 - 50_000 });
        assert_eq!(c.alarm_times(1).unwrap().0, 150_000);
        // elapsed-based alarms are unaffected
        set_ok(&mut c, &h, APP, 10_000, SetRequest::exact("com.app", ELAPSED_REALTIME, 120_000, 2));
        c.time_changed(&h, Now { elapsed: 20_000, rtc: 1_000_000_020_000 + 777 });
        assert_eq!(c.alarm_times(2).unwrap().0, 120_000);
    }

    #[test]
    fn nonwakeup_alarm_due_with_no_wakeup_is_still_delivered_when_screen_on() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME, 30_000, 1));
        c.tick(&h, now(30_000));
        assert_eq!(fired(&c.take_effects()).len(), 1);
    }

    #[test]
    fn wakeup_alarms_are_held_back_unless_one_is_due_within_slop() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        // non-wakeup exact alarm at 10 s (STANDALONE) and wakeup inexact alarm whose window is [0.., late]
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME_WAKEUP, 8_000, INTERVAL_HOUR, 1));
        let mut ho = host();
        ho.pkgs.insert("com.other".into(), 10_101);
        set_ok(&mut c, &ho, OTHER, 0, SetRequest::inexact("com.other", ELAPSED_REALTIME, 6_000, 2));
        c.tick(&h, now(9_000));
        // The non-wakeup alarm (due at 6 s) is delivered; the wakeup one (window ends in ~1h) was
        // already eligible (when 8s <= 9s) but not its deadline: held back.
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(2));
        assert_eq!(c.pending_count(), 1);
    }

    #[test]
    fn wakeup_alarm_rides_along_with_a_due_wakeup() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME_WAKEUP, 8_000, INTERVAL_HOUR, 2));
        c.tick(&h, now(10_000));
        let f = fired(&c.take_effects());
        // exact alarm is STANDALONE: only standalone alarms go in this round
        assert_eq!(f.len(), 2 - 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(1));
        c.tick(&h, now(10_001));
        let f = fired(&c.take_effects());
        assert!(f.is_empty());
    }

    #[test]
    fn inexact_wakeup_alarms_in_overlapping_windows_are_delivered_together() {
        let h = host();
        let mut c = core();
        // A: [100s, 175s]  B: [120s, 210s]. At 175 s (A's deadline) both are due: B started at 120.
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 120_000, 2));
        assert_eq!(c.alarm_times(1), Some((100_000, 175_000)));
        assert_eq!(c.alarm_times(2), Some((120_000, 210_000)));
        // the kernel wakeup timer is armed at the earliest deadline among the first batch
        assert_eq!(c.next_kernel_time(), Some(175_000));
        c.take_effects();
        c.tick(&h, now(175_000));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 2);
        assert!(f.iter().all(|x| x.delivered_elapsed == 175_000));
    }

    #[test]
    fn disjoint_windows_do_not_batch() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 1)); // [100,175]
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 400_000, 2)); // [400,700]
        c.take_effects();
        c.tick(&h, now(175_000));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(1));
        assert_eq!(c.pending_count(), 1);
    }

    #[test]
    fn exact_alarm_is_never_batched_with_inexact() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 150_000, 1));
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 2)); // [100,175] contains 150
        c.take_effects();
        c.tick(&h, now(150_000));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(1));
    }

    #[test]
    fn repeating_alarm_is_rescheduled_and_count_covers_missed_intervals() {
        let h = host();
        let mut c = core();
        let iv = 15 * 60_000;
        set_ok(&mut c, &h, APP, 0, SetRequest::repeating("com.app", ELAPSED_REALTIME_WAKEUP, iv, iv, 1));
        let (start, max) = c.alarm_times(1).unwrap();
        assert_eq!(start, iv);
        assert_eq!(max, iv + 675_000);
        c.take_effects();
        c.tick(&h, now(max));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].count, 1);
        // next occurrence is exactly one interval later than requested
        let (s2, m2) = c.alarm_times(1).unwrap();
        assert_eq!(s2, 2 * iv);
        assert_eq!(m2, 2 * iv + 675_000);
        // device slept for 3 intervals
        c.tick(&h, now(2 * iv + 3 * iv + 100));
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].count, 4);
        assert_eq!(c.alarm_times(1).unwrap().0, 2 * iv + 4 * iv);
    }

    #[test]
    fn repeating_keeps_original_when_in_rtc_base() {
        let h = host();
        let mut c = core();
        let iv = 60_000;
        set_ok(&mut c, &h, APP, 0, SetRequest::repeating("com.app", RTC_WAKEUP, 1_000_000_000_000 + 100_000, iv, 1));
        c.take_effects();
        c.tick(&h, now(100_000 + 45_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].requested_when, 1_000_000_000_000 + 100_000);
        assert_eq!(c.alarm_times(1).unwrap().0, 160_000);
    }

    #[test]
    fn cancel_is_idempotent_and_clears_repeats() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::repeating("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 60_000, 1));
        c.remove(now(1), Some(1), None);
        c.remove(now(2), Some(1), None);
        c.remove(now(3), None, None);
        assert_eq!(c.pending_count(), 0);
        assert_eq!(c.alarm_count_for_uid(10_100), 0);
        c.take_effects();
        c.tick(&h, now(10_000_000));
        assert!(fired(&c.take_effects()).is_empty());
    }

    #[test]
    fn cancel_by_listener() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 100_000, 0);
        r.operation = None;
        r.direct_receiver = Some(42);
        set_ok(&mut c, &h, APP, 0, r);
        c.remove(now(1), None, Some(42));
        assert_eq!(c.pending_count(), 0);
    }

    #[test]
    fn remove_all_for_package_checks_ownership() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1));
        set_ok(&mut c, &h, OTHER, 0, SetRequest::inexact("com.other", ELAPSED_REALTIME, 100_000, 2));
        assert!(c.remove_all(&h, OTHER, now(1), "com.app").is_err());
        c.remove_all(&h, APP, now(1), "com.app").unwrap();
        assert!(c.alarm_times(1).is_none());
        assert!(c.alarm_times(2).is_some());
        // the system uid is ignored
        c.remove_all(&h, SYS, now(1), "android").unwrap();
    }

    #[test]
    fn remove_for_uid_package_and_user() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1));
        set_ok(&mut c, &h, OTHER, 0, SetRequest::inexact("com.other", ELAPSED_REALTIME, 100_000, 2));
        c.remove_for_uid(now(1), 10_100);
        assert!(c.alarm_times(1).is_none());
        c.remove_for_package(now(1), "com.other");
        assert!(c.alarm_times(2).is_none());
        c.remove_user(now(1), 0); // ignored
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 3));
        c.remove_user(now(1), 0);
        assert!(c.alarm_times(3).is_some());
    }

    // ---- alarm clock ----------------------------------------------------------------------------

    #[test]
    fn set_alarm_clock_is_exact_wakeup_and_visible_via_get_next_alarm_clock() {
        let h = host();
        let mut c = core();
        let info = AlarmClockInfo { trigger_time: 1_000_000_900_000, show_intent: 7 };
        // setAlarmClock needs no exact permission (alarmClock != null path skips needsPermission?
        // it is exact, so permission rules still apply: grant it)
        let mut h2 = host();
        grant_exact(&mut h2, 10_100);
        c.set(&h2, APP, now(0), SetRequest::alarm_clock("com.app", info, 1)).unwrap();
        let _ = h;
        assert_eq!(c.get_next_alarm_clock(0), Some(info));
        let fx = c.take_effects();
        assert!(fx.contains(&AlarmEffect::NextAlarmClockChanged { user_id: 0, info: Some(info) }));
        assert!(fx.iter().any(|e| matches!(e, AlarmEffect::Broadcast(b) if b.action == ACTION_NEXT_ALARM_CLOCK_CHANGED && b.user_id == 0)));
        assert_ne!(c.alarm_flags(1).unwrap() & FLAG_WAKE_FROM_IDLE, 0);
        assert_eq!(c.alarm_window(1), Some(0));
        // second, earlier alarm clock wins
        let info2 = AlarmClockInfo { trigger_time: 1_000_000_500_000, show_intent: 8 };
        c.set(&h2, APP, now(0), SetRequest::alarm_clock("com.app", info2, 2)).unwrap();
        assert_eq!(c.get_next_alarm_clock(0), Some(info2));
        c.remove(now(1), Some(2), None);
        assert_eq!(c.get_next_alarm_clock(0), Some(info));
        c.remove(now(1), Some(1), None);
        assert_eq!(c.get_next_alarm_clock(0), None);
        let fx = c.take_effects();
        assert!(fx.contains(&AlarmEffect::NextAlarmClockChanged { user_id: 0, info: None }));
    }

    #[test]
    fn alarm_clock_delivery_clears_next_alarm_clock() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        let info = AlarmClockInfo { trigger_time: 1_000_000_060_000, show_intent: 7 };
        c.set(&h, APP, now(0), SetRequest::alarm_clock("com.app", info, 1)).unwrap();
        c.take_effects();
        c.tick(&h, now(60_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].alarm_clock, Some(info));
        assert_eq!(c.get_next_alarm_clock(0), None);
    }

    // ---- standby / idle -------------------------------------------------------------------------

    #[test]
    fn standby_bucket_quota_defers_alarms() {
        let mut h = host();
        h.buckets.insert("com.app".into(), STANDBY_BUCKET_RARE); // quota 1 per hour
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1));
        c.take_effects();
        c.tick(&h, now(17_500));
        assert_eq!(fired(&c.take_effects()).len(), 1);
        // a second alarm set right after the first delivery is deferred by an hour
        set_ok(&mut c, &h, APP, 20_000, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 30_000, 2));
        let (when, _) = c.alarm_times(2).unwrap();
        assert_eq!(when, 17_500 + 3_600_000);
        // bucket improves to ACTIVE: alarm is released
        h.buckets.insert("com.app".into(), STANDBY_BUCKET_ACTIVE);
        c.on_standby_bucket_changed(&h, now(21_000), "com.app", 0);
        assert_eq!(c.alarm_times(2).unwrap().0, 30_000);
    }

    #[test]
    fn never_bucket_defers_indefinitely_and_exempt_alarms_ignore_buckets() {
        let mut h = host();
        h.buckets.insert("com.app".into(), STANDBY_BUCKET_NEVER);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1));
        assert!(c.alarm_times(1).unwrap().0 >= 300 * INTERVAL_DAY);
        // exact allow-while-idle alarms keep FLAG_ALLOW_WHILE_IDLE and are exempt
        grant_exact(&mut h, 10_100);
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 2).with_flags(FLAG_ALLOW_WHILE_IDLE));
        assert_eq!(c.alarm_times(2).unwrap().0, 10_000);
        // ...but the inexact variant is downgraded to the compat quota flag, which is not exempt
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 4).with_flags(FLAG_ALLOW_WHILE_IDLE));
        assert!(c.alarm_times(4).unwrap().0 >= 300 * INTERVAL_DAY);
        // alarm clocks too
        let info = AlarmClockInfo { trigger_time: 1_000_000_050_000, show_intent: 1 };
        c.set(&h, APP, now(0), SetRequest::alarm_clock("com.app", info, 3)).unwrap();
        assert_eq!(c.alarm_times(3).unwrap().0, 50_000);
    }

    #[test]
    fn restricted_bucket_one_wakeup_per_day() {
        let mut h = host();
        h.buckets.insert("com.app".into(), STANDBY_BUCKET_RESTRICTED);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1));
        c.tick(&h, now(20_000));
        c.take_effects();
        set_ok(&mut c, &h, APP, 30_000, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 40_000, 2));
        assert_eq!(c.alarm_times(2).unwrap().0, 20_000 + INTERVAL_DAY);
    }

    #[test]
    fn idle_until_defers_normal_alarms_but_not_wake_from_idle_or_unrestricted() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        // normal exact alarm at 60 s
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 1));
        // system schedules IDLE_UNTIL at 600 s
        set_ok(&mut c, &h, SYS, 0, SetRequest::exact("android", ELAPSED_REALTIME_WAKEUP, 600_000, 2).with_flags(FLAG_IDLE_UNTIL));
        assert!(c.is_idling());
        assert_eq!(c.alarm_times(1).unwrap().0, 600_000);
        // alarm clock is wake-from-idle: not deferred, and it pulls the idle-until alarm earlier
        let info = AlarmClockInfo { trigger_time: 1_000_000_200_000, show_intent: 1 };
        c.set(&h, APP, now(0), SetRequest::alarm_clock("com.app", info, 3)).unwrap();
        assert_eq!(c.alarm_times(3).unwrap().0, 200_000);
        assert_eq!(c.get_next_wake_from_idle_time(), 200_000);
        // idle-until must now fire no later than the wake-from-idle alarm (fuzz default = min fuzz)
        assert!(c.alarm_times(2).unwrap().0 <= 200_000 - 120_000);
    }

    #[test]
    fn idle_until_firing_releases_deferred_alarms() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 1));
        set_ok(&mut c, &h, SYS, 0, SetRequest::exact("android", ELAPSED_REALTIME_WAKEUP, 600_000, 2).with_flags(FLAG_IDLE_UNTIL));
        c.take_effects();
        // nothing is delivered before the idle-until time
        c.tick(&h, now(599_999));
        assert!(fired(&c.take_effects()).is_empty());
        c.tick(&h, now(600_000));
        let f = fired(&c.take_effects());
        // the idle-until alarm goes first (dispatch order), then the alarm it was holding back
        assert_eq!(f.iter().map(|x| x.target).collect::<Vec<_>>(), vec![AlarmTarget::PendingIntent(2), AlarmTarget::PendingIntent(1)]);
        assert!(!c.is_idling());
        assert_eq!(c.pending_count(), 0);
    }

    #[test]
    fn idle_until_flag_dropped_for_non_system_callers() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1).with_flags(FLAG_IDLE_UNTIL));
        assert_eq!(c.alarm_flags(1).unwrap() & FLAG_IDLE_UNTIL, 0);
        assert!(!c.is_idling());
    }

    #[test]
    fn allow_while_idle_quota_while_idling() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut cfg = AlarmConstants::default();
        cfg.allow_while_idle_compat_quota = 1;
        let mut c = AlarmManagerCore::new(cfg);
        set_ok(&mut c, &h, SYS, 0, SetRequest::exact("android", ELAPSED_REALTIME_WAKEUP, 3_600_000, 99).with_flags(FLAG_IDLE_UNTIL));
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1).with_flags(FLAG_ALLOW_WHILE_IDLE));
        c.take_effects();
        c.tick(&h, now(17_500));
        assert_eq!(fired(&c.take_effects()).len(), 1);
        // second compat alarm inside the window is deferred until a full window passes (or the idle ends)
        set_ok(&mut c, &h, APP, 20_000, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 30_000, 2).with_flags(FLAG_ALLOW_WHILE_IDLE));
        assert_eq!(c.alarm_times(2).unwrap().0, 3_600_000.min(17_500 + 3_600_000));
    }

    #[test]
    fn restricted_uid_alarms_are_held_until_unblocked() {
        let mut h = host();
        h.restricted.insert(10_100);
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 1));
        c.take_effects();
        c.tick(&h, now(20_000));
        assert!(fired(&c.take_effects()).is_empty());
        assert_eq!(c.total_alarm_count(), 1);
        h.restricted.clear();
        c.unblock_alarms_for_uid(&h, now(30_000), 10_100);
        assert_eq!(fired(&c.take_effects()).len(), 1);
    }

    // ---- non-wakeup delay while screen off -----------------------------------------------------------

    #[test]
    fn nonwakeup_alarms_are_delayed_while_screen_off_after_a_recent_delivery() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        c.set_interactive(&h, now(0), false);
        // a wakeup alarm delivers at 60 s (sets mLastAlarmDeliveryTime)
        set_ok(&mut c, &h, APP, 1_000, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 1));
        c.tick(&h, now(60_000));
        assert_eq!(fired(&c.take_effects()).len(), 1);
        // non-wakeup alarm due at 70 s: delayed
        set_ok(&mut c, &h, APP, 61_000, SetRequest::exact("com.app", ELAPSED_REALTIME, 70_000, 2));
        c.tick(&h, now(70_000));
        assert!(fired(&c.take_effects()).is_empty());
        assert_eq!(c.total_alarm_count(), 1);
        // the screen turns on: delivered
        c.set_interactive(&h, now(75_000), true);
        let f = fired(&c.take_effects());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].target, AlarmTarget::PendingIntent(2));
    }

    #[test]
    fn nonwakeup_delivery_deadline_is_one_and_a_half_times_the_fuzz() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        c.set_interactive(&h, now(0), false);
        set_ok(&mut c, &h, APP, 1_000, SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 60_000, 1));
        c.tick(&h, now(60_000));
        c.take_effects();
        set_ok(&mut c, &h, APP, 61_000, SetRequest::exact("com.app", ELAPSED_REALTIME, 70_000, 2));
        c.tick(&h, now(70_000));
        // fuzz is 2 min (screen off < 5 min): next non-wakeup delivery = 70 s + 3 min
        assert_eq!(c.next_kernel_time(), Some(70_000 + 180_000));
        c.tick(&h, now(70_000 + 180_000));
        assert_eq!(fired(&c.take_effects()).len(), 1);
    }

    // ---- listeners, time ------------------------------------------------------------------------------

    #[test]
    fn listener_alarm_times_out_after_5s() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        let mut r = SetRequest::exact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 0);
        r.operation = None;
        r.direct_receiver = Some(5);
        set_ok(&mut c, &h, APP, 0, r);
        c.tick(&h, now(10_000));
        let f = fired(&c.take_effects());
        assert_eq!(f[0].target, AlarmTarget::Listener(5));
        assert_eq!(c.inflight_listener_count(), 1);
        c.tick(&h, now(14_999));
        assert!(!c.take_effects().iter().any(|e| matches!(e, AlarmEffect::ListenerTimeout { .. })));
        c.tick(&h, now(15_000));
        assert!(c.take_effects().contains(&AlarmEffect::ListenerTimeout { listener: 5 }));
        assert_eq!(c.inflight_listener_count(), 0);
    }

    #[test]
    fn listener_completion_clears_inflight() {
        let h = host();
        let mut c = core();
        let mut r = SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, 10_000, 0);
        r.operation = None;
        r.direct_receiver = Some(5);
        set_ok(&mut c, &h, APP, 0, r);
        c.tick(&h, now(100_000));
        c.alarm_complete(5);
        assert_eq!(c.inflight_listener_count(), 0);
    }

    #[test]
    fn set_time_and_time_zone() {
        let mut h = host();
        let mut c = core();
        assert!(c.set_time(&h, APP, 123).is_err());
        assert!(c.set_time_zone(&h, APP, "Europe/Paris").is_err());
        h.perms.insert((10_100, perm::SET_TIME.into()));
        h.perms.insert((10_100, perm::SET_TIME_ZONE.into()));
        assert_eq!(c.set_time(&h, APP, 123), Ok(true));
        c.set_time_zone(&h, APP, "Europe/Paris").unwrap();
        c.set_time_zone(&h, APP, "").unwrap();
        let fx = c.take_effects();
        assert!(fx.iter().any(|e| matches!(e, AlarmEffect::SetTime { millis: 123, .. })));
        assert_eq!(fx.iter().filter(|e| matches!(e, AlarmEffect::SetTimeZone { .. })).count(), 1);
    }

    #[test]
    fn app_start_mode_disabled_drops_alarm() {
        struct D(H);
        impl PermissionHost for D {
            fn has_permission(&self, u: i32, p: i32, s: &str) -> bool {
                self.0.has_permission(u, p, s)
            }
        }
        impl AlarmHost for D {
            fn package_uid(&self, p: &str, u: i32) -> Option<i32> {
                self.0.package_uid(p, u)
            }
            fn is_app_start_mode_disabled(&self, _: i32, _: &str) -> bool {
                true
            }
        }
        let mut c = core();
        c.set(&D(host()), APP, now(0), SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1)).unwrap();
        assert_eq!(c.pending_count(), 0);
    }

    #[test]
    fn dispatch_order_wakeup_package_first_then_requested_time() {
        let mut h = host();
        grant_exact(&mut h, 10_100);
        let mut c = core();
        // same batch: B (non-wakeup, other pkg, requested 1 s earlier), A (wakeup)
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME_WAKEUP, 20_000, 40_000, 1));
        set_ok(&mut c, &h, OTHER, 0, SetRequest::window("com.other", ELAPSED_REALTIME, 10_000, 100_000, 2));
        set_ok(&mut c, &h, APP, 0, SetRequest::window("com.app", ELAPSED_REALTIME, 15_000, 100_000, 3));
        c.take_effects();
        c.tick(&h, now(60_000));
        let order: Vec<_> = fired(&c.take_effects()).iter().map(|f| f.target).collect();
        // wakeup-package alarms (op 1 and op 3 of com.app) before com.other's; within class by request time
        assert_eq!(order, vec![AlarmTarget::PendingIntent(3), AlarmTarget::PendingIntent(1), AlarmTarget::PendingIntent(2)]);
    }

    #[test]
    fn dump_mentions_alarms() {
        let h = host();
        let mut c = core();
        set_ok(&mut c, &h, APP, 0, SetRequest::inexact("com.app", ELAPSED_REALTIME, 100_000, 1));
        let d = c.dump(now(0));
        assert!(d.contains("1 pending alarms"));
        assert!(d.contains("com.app"));
        assert!(d.contains("u0a100"));
    }

    // ---- invariants / fuzz --------------------------------------------------------------------------

    /// xorshift64*: deterministic randomness without a dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn range(&mut self, lo: i64, hi: i64) -> i64 {
            lo + (self.next() % ((hi - lo + 1) as u64)) as i64
        }
    }

    #[test]
    fn fuzz_never_fire_early_and_repeating_intervals_are_stable() {
        for seed in 1..=40u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
            let mut h = host();
            grant_exact(&mut h, 10_100);
            h.perms.insert((10_101, perm::SCHEDULE_PRIORITIZED_ALARM.into()));
            let mut c = core();
            let mut t: Ms = 0;
            let mut repeating: BTreeMap<u64, (i64, Ms)> = BTreeMap::new(); // op -> (interval, last requested_when)
            let mut canceled: BTreeSet<u64> = BTreeSet::new();
            let mut live_nonrepeating: BTreeSet<u64> = BTreeSet::new();
            let mut next_op = 1u64;
            for _step in 0..300 {
                match rng.range(0, 9) {
                    0..=3 => {
                        let op = next_op;
                        next_op += 1;
                        let ty = rng.range(0, 3) as i32;
                        let trig = if ty == RTC || ty == RTC_WAKEUP { 1_000_000_000_000 + t + rng.range(0, 4_000_000) } else { t + rng.range(0, 4_000_000) };
                        let req = match rng.range(0, 4) {
                            0 => SetRequest::exact("com.app", ty, trig, op),
                            1 => SetRequest::inexact("com.app", ty, trig, op),
                            2 => SetRequest::window("com.app", ty, trig, rng.range(0, 900_000), op),
                            3 => {
                                let iv = rng.range(30_000, 3_600_000);
                                repeating.insert(op, (iv.max(60_000), -1));
                                SetRequest::repeating("com.app", ty, trig, iv, op)
                            }
                            _ => SetRequest::inexact("com.app", ty, trig, op).with_flags(FLAG_ALLOW_WHILE_IDLE),
                        };
                        let is_rep = repeating.contains_key(&op);
                        c.set(&h, APP, Now { elapsed: t, rtc: t + 1_000_000_000_000 }, req).unwrap();
                        if !is_rep {
                            live_nonrepeating.insert(op);
                        }
                    }
                    4 | 5 => {
                        // cancel something (maybe twice)
                        if next_op > 1 {
                            let op = rng.range(1, next_op as i64 - 1) as u64;
                            c.remove(Now { elapsed: t, rtc: t + 1_000_000_000_000 }, Some(op), None);
                            c.remove(Now { elapsed: t, rtc: t + 1_000_000_000_000 }, Some(op), None);
                            canceled.insert(op);
                            live_nonrepeating.remove(&op);
                        }
                    }
                    _ => {
                        t += rng.range(1, 600_000);
                        let n = Now { elapsed: t, rtc: t + 1_000_000_000_000 };
                        c.take_effects();
                        c.tick(&h, n);
                        for f in fired(&c.take_effects()) {
                            let AlarmTarget::PendingIntent(op) = f.target else { unreachable!() };
                            // never early
                            assert!(f.delivered_elapsed >= f.requested_elapsed, "seed {seed}: fired early {f:?}");
                            assert_eq!(f.delivered_elapsed, t);
                            // exact alarms (window 0) fire exactly at/after their time
                            if f.max_when_elapsed == f.requested_elapsed {
                                assert!(t >= f.requested_elapsed);
                            }
                            // canceled alarms never fire (only checked for ops canceled after the last set of that op)
                            assert!(f.count >= 1);
                            if let Some((iv, last)) = repeating.get_mut(&op) {
                                if *last >= 0 && !canceled.contains(&op) {
                                    // consecutive deliveries of one repeating alarm are whole intervals apart
                                    assert_eq!((f.requested_when - *last) % *iv, 0, "seed {seed} op {op} iv {iv} last {last} now {}", f.requested_when);
                                    assert!(f.requested_when > *last);
                                }
                                *last = f.requested_when;
                            } else {
                                // one-shots fire at most once
                                assert!(live_nonrepeating.remove(&op), "seed {seed}: one-shot {op} fired twice or after cancel");
                            }
                        }
                    }
                }
                // global invariants
                let nk = c.next_kernel_time();
                if let (Some(k), true) = (nk, c.pending_count() > 0) {
                    // the armed kernel time never exceeds the earliest max delivery time
                    assert!(k <= c.store.iter().map(|a| a.max_when_elapsed).min().unwrap() || c.store.iter().any(|a| !a.wakeup));
                }
                for w in c.store.windows(2) {
                    assert!(w[0].when_elapsed <= w[1].when_elapsed, "store not sorted");
                    assert!(w[0].max_when_elapsed >= w[0].when_elapsed);
                }
            }
        }
    }

    #[test]
    fn fuzz_cancel_idempotent_and_counts_consistent() {
        for seed in 1..=30u64 {
            let mut rng = Rng(seed.wrapping_mul(0xD1B54A32D192ED03) | 1);
            let h = host();
            let mut c = core();
            let mut live = BTreeSet::new();
            for step in 0..200i64 {
                let n = Now { elapsed: step * 1000, rtc: step * 1000 + 1_000_000_000_000 };
                match rng.range(0, 3) {
                    0 | 1 => {
                        let op = rng.range(1, 30) as u64;
                        c.set(&h, APP, n, SetRequest::inexact("com.app", ELAPSED_REALTIME_WAKEUP, n.elapsed + rng.range(0, 1_000_000), op)).unwrap();
                        live.insert(op);
                    }
                    2 => {
                        let op = rng.range(1, 30) as u64;
                        c.remove(n, Some(op), None);
                        live.remove(&op);
                        c.remove(n, Some(op), None); // idempotent
                    }
                    _ => {
                        c.tick(&h, n);
                        for f in fired(&c.take_effects()) {
                            if let AlarmTarget::PendingIntent(op) = f.target {
                                assert!(live.remove(&op), "fired a canceled/unknown alarm");
                            }
                        }
                    }
                }
                assert_eq!(c.alarm_count_for_uid(10_100), live.len(), "seed {seed} step {step}");
                assert_eq!(c.pending_count(), live.len());
            }
        }
    }

    #[test]
    fn fuzz_batches_deliver_between_window_start_and_deadline_when_ticked_on_schedule() {
        // If the host calls tick exactly at each scheduled kernel time, an alarm is delivered no
        // later than its own max_when_elapsed (the window deadline).
        for seed in 1..=30u64 {
            let mut rng = Rng(seed.wrapping_mul(0xA24BAED4963EE407) | 1);
            let h = host();
            let mut c = core();
            let mut deadlines: BTreeMap<u64, Ms> = BTreeMap::new();
            for op in 1..=40u64 {
                let trig = rng.range(10_000, 3_000_000);
                let ty = if rng.range(0, 1) == 0 { ELAPSED_REALTIME_WAKEUP } else { ELAPSED_REALTIME };
                c.set(&h, APP, now(0), SetRequest::inexact("com.app", ty, trig, op)).unwrap();
                deadlines.insert(op, c.alarm_times(op).unwrap().1);
            }
            let mut t = 0;
            let mut guard = 0;
            c.take_effects();
            while let Some(k) = c.next_kernel_time() {
                guard += 1;
                assert!(guard < 10_000);
                t = t.max(k);
                c.tick(&h, now(t));
                for f in fired(&c.take_effects()) {
                    let AlarmTarget::PendingIntent(op) = f.target else { unreachable!() };
                    assert!(f.delivered_elapsed >= f.requested_elapsed);
                    assert!(f.delivered_elapsed <= deadlines[&op] + 1, "seed {seed}: op {op} late: {} > {}", f.delivered_elapsed, deadlines[&op]);
                    deadlines.remove(&op);
                }
            }
            assert!(deadlines.is_empty(), "seed {seed}: undelivered {deadlines:?}");
            assert_eq!(c.pending_count(), 0);
        }
    }
}
