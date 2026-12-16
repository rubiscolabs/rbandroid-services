//! `job`: `JobSchedulerService` essentials (what WorkManager and `JobScheduler` clients use).
//!
//! Reference: `apex/jobscheduler/service/java/com/android/server/job/JobSchedulerService.java`
//! (`JobSchedulerStub.schedule/enqueue/scheduleAsPackage/cancel*/getPending*`, `validateJob`,
//! `enforceValidJobRequest`, `scheduleAsPackage`, `getRescheduleJobForFailureLocked`,
//! `getRescheduleJobForPeriodic`, `onJobCompletedLocked`), `controllers/JobStatus.java`
//! (`createFromJobInfo`), `JobServiceContext.java` (timeouts), `JobConcurrencyManager.java`,
//! `framework/.../JobInfo.java` (`enforceValidity`, `Builder.setPeriodic`, backoff), `IJobScheduler.aidl`,
//! `IJobCallback.aidl`, `IJobService.aidl`.
//!
//! The core is a deterministic state machine: constraint state comes in through `set_network`,
//! `set_charging`, `set_battery_not_low`, `set_storage_not_low`, `set_idle` and
//! `content_changed`; time through `now`. Output is `JobEffect`s: bind the app's `JobService`,
//! call `startJob` / `stopJob`, persist, schedule the next tick.
//!
//! Shipped aconfig values (tools/android/aconfig.py): `android.app.job.enforce_minimum_time_windows` = false (a
//! short deadline window is only a warning), `handle_abandoned_jobs` = true (abandoned-job timeouts, aggressive
//! backoff), `get_pending_job_reasons_api/_history_api` = true, `enforce_schedule_limit_to_proxy_jobs` = true
//! (persisted `schedule()` quota applies to proxy jobs too).
//!
//! Simplifications (see docs): every app is in the ACTIVE standby bucket (no bucket quotas, no
//! flexibility policy, no battery-saver / doze restrictions, no prefetch batching).

use crate::common::{perm, userhandle as uh, Caller, Exception, JResult, Ms, PermissionHost};
use std::collections::BTreeMap;

pub const RESULT_FAILURE: i32 = 0;
pub const RESULT_SUCCESS: i32 = 1;

pub const NETWORK_TYPE_NONE: i32 = 0;
pub const NETWORK_TYPE_ANY: i32 = 1;
pub const NETWORK_TYPE_UNMETERED: i32 = 2;
pub const NETWORK_TYPE_NOT_ROAMING: i32 = 3;
pub const NETWORK_TYPE_CELLULAR: i32 = 4;
pub const NETWORK_BYTES_UNKNOWN: i64 = -1;

pub const BACKOFF_POLICY_LINEAR: i32 = 0;
pub const BACKOFF_POLICY_EXPONENTIAL: i32 = 1;
pub const DEFAULT_INITIAL_BACKOFF_MILLIS: i64 = 30_000;
pub const MAX_BACKOFF_DELAY_MILLIS: i64 = 5 * 60 * 60 * 1000;
pub const MIN_BACKOFF_MILLIS: i64 = 10_000;
pub const MIN_PERIOD_MILLIS: i64 = 15 * 60 * 1000;
pub const MIN_FLEX_MILLIS: i64 = 5 * 60 * 1000;
const MIN_ALLOWED_TIME_WINDOW_MILLIS: i64 = MIN_PERIOD_MILLIS;
pub const MAX_ALLOWED_PERIOD_MS: i64 = 365 * 24 * 60 * 60 * 1000;
const PERIODIC_JOB_WINDOW_BUFFER: i64 = 30 * 60 * 1000;

pub const PRIORITY_MIN: i32 = 100;
pub const PRIORITY_LOW: i32 = 200;
pub const PRIORITY_DEFAULT: i32 = 300;
pub const PRIORITY_HIGH: i32 = 400;
pub const PRIORITY_MAX: i32 = 500;
pub const BIAS_DEFAULT: i32 = 0;

pub const FLAG_WILL_BE_FOREGROUND: i32 = 1 << 0;
pub const FLAG_IMPORTANT_WHILE_FOREGROUND: i32 = 1 << 1;
pub const FLAG_PREFETCH: i32 = 1 << 2;
pub const FLAG_EXEMPT_FROM_APP_STANDBY: i32 = 1 << 3;
pub const FLAG_EXPEDITED: i32 = 1 << 4;
pub const FLAG_USER_INITIATED: i32 = 1 << 5;

pub const CONSTRAINT_FLAG_CHARGING: i32 = 1 << 0;
pub const CONSTRAINT_FLAG_BATTERY_NOT_LOW: i32 = 1 << 1;
pub const CONSTRAINT_FLAG_DEVICE_IDLE: i32 = 1 << 2;
pub const CONSTRAINT_FLAG_STORAGE_NOT_LOW: i32 = 1 << 3;

pub const MAX_NUM_DEBUG_TAGS: usize = 32;
pub const MAX_JOBS_PER_APP: usize = 150;
pub const TRIGGER_FLAG_NOTIFY_FOR_DESCENDANTS: i32 = 1;
pub const DEFAULT_TRIGGER_UPDATE_DELAY: i64 = 10_000;
pub const MIN_TRIGGER_UPDATE_DELAY: i64 = 500;
pub const DEFAULT_TRIGGER_MAX_DELAY: i64 = 2 * 60 * 1000;
pub const MIN_TRIGGER_MAX_DELAY: i64 = 1000;

/// aconfig `android.app.job.enforce_minimum_time_windows` (false in the image)
pub const FLAG_ENFORCE_MINIMUM_TIME_WINDOWS: bool = false;
/// `Constants.API_QUOTA_SCHEDULE_COUNT` / `_WINDOW_MS` (persisted `schedule()`/`enqueue()` calls per package)
pub const API_QUOTA_SCHEDULE_COUNT: usize = 250;
pub const API_QUOTA_SCHEDULE_WINDOW_MS: i64 = 60_000;
/// `ABANDONED_JOB_TIMEOUTS_BEFORE_AGGRESSIVE_BACKOFF`
pub const ABANDONED_JOB_TIMEOUTS_BEFORE_AGGRESSIVE_BACKOFF: i32 = 3;

pub const PERMISSION_BIND_JOB_SERVICE: &str = "android.permission.BIND_JOB_SERVICE";

/// `JobParameters.STOP_REASON_*`
pub mod stop_reason {
    pub const UNDEFINED: i32 = 0;
    pub const CANCELLED_BY_APP: i32 = 1;
    pub const PREEMPT: i32 = 2;
    pub const TIMEOUT: i32 = 3;
    pub const DEVICE_STATE: i32 = 4;
    pub const CONSTRAINT_BATTERY_NOT_LOW: i32 = 5;
    pub const CONSTRAINT_CHARGING: i32 = 6;
    pub const CONSTRAINT_CONNECTIVITY: i32 = 7;
    pub const CONSTRAINT_DEVICE_IDLE: i32 = 8;
    pub const CONSTRAINT_STORAGE_NOT_LOW: i32 = 9;
    pub const QUOTA: i32 = 10;
    pub const BACKGROUND_RESTRICTION: i32 = 11;
    pub const APP_STANDBY: i32 = 12;
    pub const USER: i32 = 13;
    pub const SYSTEM_PROCESSING: i32 = 14;
    pub const TIMEOUT_ABANDONED: i32 = 16;
}

/// `JobParameters.INTERNAL_STOP_REASON_*` (JobProtoEnums values)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InternalStopReason {
    Unknown = -1,
    Canceled = 0,
    ConstraintsNotSatisfied = 1,
    Preempt = 2,
    Timeout = 3,
    DeviceIdle = 4,
    Uninstall = 7,
    DataCleared = 8,
    RtcUpdated = 9,
    SuccessfulFinish = 10,
    Anr = 12,
    TimeoutAbandoned = 13,
}

/// `JobScheduler.PENDING_JOB_REASON_*`
pub mod pending_reason {
    pub const INVALID_JOB_ID: i32 = -2;
    pub const EXECUTING: i32 = -1;
    pub const UNDEFINED: i32 = 0;
    pub const CONSTRAINT_BATTERY_NOT_LOW: i32 = 4;
    pub const CONSTRAINT_CHARGING: i32 = 5;
    pub const CONSTRAINT_CONNECTIVITY: i32 = 6;
    pub const CONSTRAINT_CONTENT_TRIGGER: i32 = 7;
    pub const CONSTRAINT_DEVICE_IDLE: i32 = 8;
    pub const CONSTRAINT_MINIMUM_LATENCY: i32 = 9;
    pub const CONSTRAINT_STORAGE_NOT_LOW: i32 = 11;
}

/// A `JobService` component.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Component {
    pub package: String,
    pub class: String,
}

impl Component {
    pub fn new(p: &str, c: &str) -> Self {
        Component { package: p.into(), class: c.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerContentUri {
    pub uri: String,
    pub flags: i32,
}

/// `android.app.job.JobInfo` (the fields the scheduler needs). The adapter keeps the real parcel
/// (extras, ClipData, transient extras, estimated bytes, ...) in `opaque`.
#[derive(Debug, Clone, PartialEq)]
pub struct JobInfo {
    pub id: i32,
    pub service: Component,
    pub required_network: Option<i32>,
    pub requires_charging: bool,
    pub requires_battery_not_low: bool,
    pub requires_device_idle: bool,
    pub requires_storage_not_low: bool,
    pub trigger_content_uris: Vec<TriggerContentUri>,
    pub trigger_content_update_delay: i64,
    pub trigger_content_max_delay: i64,
    pub min_latency_millis: i64,
    pub max_execution_delay_millis: i64,
    pub interval_millis: i64,
    pub flex_millis: i64,
    pub is_periodic: bool,
    pub has_early_constraint: bool,
    pub has_late_constraint: bool,
    pub initial_backoff_millis: i64,
    pub backoff_policy: i32,
    pub backoff_policy_set: bool,
    pub is_persisted: bool,
    pub flags: i32,
    pub priority: i32,
    pub bias: i32,
    pub network_download_bytes: i64,
    pub network_upload_bytes: i64,
    pub minimum_network_chunk_bytes: i64,
    pub has_network_specifier: bool,
    pub has_clip_data: bool,
    pub has_transient_extras: bool,
    pub debug_tags: Vec<String>,
    /// adapter-owned serialized parcel (persisted verbatim)
    pub opaque: Vec<u8>,
}

impl JobInfo {
    /// `new JobInfo.Builder(id, service)` defaults
    pub fn new(id: i32, service: Component) -> Self {
        JobInfo {
            id,
            service,
            required_network: None,
            requires_charging: false,
            requires_battery_not_low: false,
            requires_device_idle: false,
            requires_storage_not_low: false,
            trigger_content_uris: Vec::new(),
            trigger_content_update_delay: -1,
            trigger_content_max_delay: -1,
            min_latency_millis: 0,
            max_execution_delay_millis: 0,
            interval_millis: 0,
            flex_millis: 0,
            is_periodic: false,
            has_early_constraint: false,
            has_late_constraint: false,
            initial_backoff_millis: DEFAULT_INITIAL_BACKOFF_MILLIS,
            backoff_policy: BACKOFF_POLICY_EXPONENTIAL,
            backoff_policy_set: false,
            is_persisted: false,
            flags: 0,
            priority: PRIORITY_DEFAULT,
            bias: BIAS_DEFAULT,
            network_download_bytes: NETWORK_BYTES_UNKNOWN,
            network_upload_bytes: NETWORK_BYTES_UNKNOWN,
            minimum_network_chunk_bytes: NETWORK_BYTES_UNKNOWN,
            has_network_specifier: false,
            has_clip_data: false,
            has_transient_extras: false,
            debug_tags: Vec::new(),
            opaque: Vec::new(),
        }
    }
    // Builder helpers (mirror `JobInfo.Builder`)
    pub fn set_required_network_type(mut self, t: i32) -> Self {
        self.required_network = if t == NETWORK_TYPE_NONE { None } else { Some(t) };
        self
    }
    pub fn set_requires_charging(mut self, v: bool) -> Self {
        self.requires_charging = v;
        self
    }
    pub fn set_requires_battery_not_low(mut self, v: bool) -> Self {
        self.requires_battery_not_low = v;
        self
    }
    pub fn set_requires_device_idle(mut self, v: bool) -> Self {
        self.requires_device_idle = v;
        self
    }
    pub fn set_requires_storage_not_low(mut self, v: bool) -> Self {
        self.requires_storage_not_low = v;
        self
    }
    pub fn set_minimum_latency(mut self, ms: i64) -> Self {
        self.min_latency_millis = ms;
        self.has_early_constraint = true;
        self
    }
    pub fn set_override_deadline(mut self, ms: i64) -> Self {
        self.max_execution_delay_millis = ms;
        self.has_late_constraint = true;
        self
    }
    /// `setPeriodic(interval)`: flex = interval
    pub fn set_periodic(self, interval: i64) -> Self {
        self.set_periodic_flex(interval, interval)
    }
    /// `setPeriodic(interval, flex)`: clamps like the Builder does.
    pub fn set_periodic_flex(mut self, mut interval: i64, mut flex: i64) -> Self {
        if interval < MIN_PERIOD_MILLIS {
            interval = MIN_PERIOD_MILLIS;
        }
        let min_flex = (5 * interval / 100).max(MIN_FLEX_MILLIS);
        if flex < min_flex {
            flex = min_flex;
        }
        self.is_periodic = true;
        self.interval_millis = interval;
        self.flex_millis = flex;
        self.has_early_constraint = true;
        self.has_late_constraint = true;
        self
    }
    /// `setBackoffCriteria`: raises to 10 s minimum
    pub fn set_backoff_criteria(mut self, initial: i64, policy: i32) -> Self {
        self.backoff_policy_set = true;
        self.initial_backoff_millis = initial.max(MIN_BACKOFF_MILLIS);
        self.backoff_policy = policy;
        self
    }
    pub fn set_persisted(mut self, v: bool) -> Self {
        self.is_persisted = v;
        self
    }
    pub fn add_trigger_content_uri(mut self, uri: &str, flags: i32) -> Self {
        self.trigger_content_uris.push(TriggerContentUri { uri: uri.into(), flags });
        self
    }
    pub fn set_priority(mut self, p: i32) -> Self {
        self.priority = p;
        self
    }
    /// `setExpedited(true)`: also raises the default priority to MAX
    pub fn set_expedited(mut self, v: bool) -> Self {
        if v {
            self.flags |= FLAG_EXPEDITED;
            if self.priority == PRIORITY_DEFAULT {
                self.priority = PRIORITY_MAX;
            }
        } else {
            if self.priority == PRIORITY_MAX && self.flags & FLAG_EXPEDITED != 0 {
                self.priority = PRIORITY_DEFAULT;
            }
            self.flags &= !FLAG_EXPEDITED;
        }
        self
    }
    pub fn set_user_initiated(mut self, v: bool) -> Self {
        if v {
            self.flags |= FLAG_USER_INITIATED;
            if self.priority == PRIORITY_DEFAULT {
                self.priority = PRIORITY_MAX;
            }
        } else {
            if self.priority == PRIORITY_MAX && self.flags & FLAG_USER_INITIATED != 0 {
                self.priority = PRIORITY_DEFAULT;
            }
            self.flags &= !FLAG_USER_INITIATED;
        }
        self
    }
    pub fn set_prefetch(mut self, v: bool) -> Self {
        if v {
            self.flags |= FLAG_PREFETCH;
        } else {
            self.flags &= !FLAG_PREFETCH;
        }
        self
    }

    pub fn constraint_flags(&self) -> i32 {
        (if self.requires_charging { CONSTRAINT_FLAG_CHARGING } else { 0 })
            | (if self.requires_battery_not_low { CONSTRAINT_FLAG_BATTERY_NOT_LOW } else { 0 })
            | (if self.requires_device_idle { CONSTRAINT_FLAG_DEVICE_IDLE } else { 0 })
            | (if self.requires_storage_not_low { CONSTRAINT_FLAG_STORAGE_NOT_LOW } else { 0 })
    }
    pub fn is_expedited(&self) -> bool {
        self.flags & FLAG_EXPEDITED != 0
    }
    pub fn is_user_initiated(&self) -> bool {
        self.flags & FLAG_USER_INITIATED != 0
    }

    /// `JobInfo.Builder.build()` check: an idle job with an explicit backoff.
    pub fn build_check(&self) -> JResult<()> {
        if self.backoff_policy_set && self.requires_device_idle {
            return Err(Exception::illegal_argument(
                "An idle mode job will not respect any back-off policy, so calling setBackoffCriteria with setRequiresDeviceIdle is an error.",
            ));
        }
        Ok(())
    }

    /// `JobInfo.enforceValidity` (the `compat` flags mirror the four `@ChangeId` parameters).
    pub fn enforce_validity(&self, compat: &JobCompat) -> JResult<()> {
        let ia = |m: &str| Err(Exception::illegal_argument(m.to_string()));
        let has_network = self.required_network.is_some();
        if (self.network_download_bytes > 0 || self.network_upload_bytes > 0 || self.minimum_network_chunk_bytes > 0) && !has_network {
            return ia("Can't provide estimated network usage without requiring a network");
        }
        if has_network && compat.reject_negative_network_estimates {
            if self.network_upload_bytes != NETWORK_BYTES_UNKNOWN && self.network_upload_bytes < 0 {
                return ia(&format!("Invalid network upload bytes: {}", self.network_upload_bytes));
            }
            if self.network_download_bytes != NETWORK_BYTES_UNKNOWN && self.network_download_bytes < 0 {
                return ia(&format!("Invalid network download bytes: {}", self.network_download_bytes));
            }
        }
        let estimated = if self.network_upload_bytes == NETWORK_BYTES_UNKNOWN {
            self.network_download_bytes
        } else {
            self.network_upload_bytes + if self.network_download_bytes == NETWORK_BYTES_UNKNOWN { 0 } else { self.network_download_bytes }
        };
        if self.minimum_network_chunk_bytes != NETWORK_BYTES_UNKNOWN && estimated != NETWORK_BYTES_UNKNOWN && self.minimum_network_chunk_bytes > estimated {
            return ia("Minimum chunk size can't be greater than estimated network usage");
        }
        if self.minimum_network_chunk_bytes != NETWORK_BYTES_UNKNOWN && self.minimum_network_chunk_bytes <= 0 {
            return ia("Minimum chunk size must be positive");
        }
        if compat.reject_negative_delays_and_deadlines {
            if self.min_latency_millis < 0 {
                return ia(&format!("Minimum latency is negative: {}", self.min_latency_millis));
            }
            if self.max_execution_delay_millis < 0 {
                return ia(&format!("Override deadline is negative: {}", self.max_execution_delay_millis));
            }
        }
        let has_deadline = self.max_execution_delay_millis != 0;
        if self.is_periodic {
            if has_deadline {
                return ia("Can't call setOverrideDeadline() on a periodic job.");
            }
            if self.min_latency_millis != 0 {
                return ia("Can't call setMinimumLatency() on a periodic job");
            }
            if !self.trigger_content_uris.is_empty() {
                return ia("Can't call addTriggerContentUri() on a periodic job");
            }
        }
        if compat.disallow_deadlines_for_prefetch_jobs && has_deadline && self.flags & FLAG_PREFETCH != 0 {
            return ia("Can't call setOverrideDeadline() on a prefetch job.");
        }
        if self.is_persisted {
            if has_network && self.has_network_specifier {
                return ia("Network specifiers aren't supported for persistent jobs");
            }
            if !self.trigger_content_uris.is_empty() {
                return ia("Can't call addTriggerContentUri() on a persisted job");
            }
            if self.has_transient_extras {
                return ia("Can't call setTransientExtras() on a persisted job");
            }
            if self.has_clip_data {
                return ia("Can't call setClipData() on a persisted job");
            }
        }
        if self.flags & FLAG_IMPORTANT_WHILE_FOREGROUND != 0 {
            if self.has_early_constraint {
                return ia("An important while foreground job cannot have a time delay");
            }
            if self.priority != PRIORITY_HIGH && self.priority != PRIORITY_DEFAULT {
                return ia("An important while foreground job must be high or default priority. Don't mark unimportant tasks as important while foreground.");
            }
        }
        let is_exp = self.is_expedited();
        let is_uij = self.is_user_initiated();
        match self.priority {
            PRIORITY_MAX => {
                if !(is_exp || is_uij) {
                    return ia("Only expedited or user-initiated jobs can have max priority");
                }
            }
            PRIORITY_HIGH => {
                if self.flags & FLAG_PREFETCH != 0 {
                    return ia("Prefetch jobs cannot be high priority");
                }
                if self.is_periodic {
                    return ia("Periodic jobs cannot be high priority");
                }
            }
            PRIORITY_DEFAULT | PRIORITY_LOW | PRIORITY_MIN => {}
            p => return ia(&format!("Invalid priority level provided: {p}")),
        }
        let has_functional = has_network || self.constraint_flags() != 0 || !self.trigger_content_uris.is_empty();
        if self.has_late_constraint && !self.is_periodic && has_functional {
            let window_start = if self.has_early_constraint { self.min_latency_millis } else { 0 };
            // `enforceMinimumTimeWindows && Flags.enforceMinimumTimeWindows()`: the aconfig flag is false
            if self.max_execution_delay_millis - window_start < MIN_ALLOWED_TIME_WINDOW_MILLIS && compat.enforce_minimum_time_windows && FLAG_ENFORCE_MINIMUM_TIME_WINDOWS {
                return ia(&format!(
                    "Time window too short. Constraints unlikely to be satisfied. Increase deadline to a reasonable duration. Job '{}/{}#{}' has delay={}, deadline={}",
                    self.service.package, self.service.class, self.id, window_start, self.max_execution_delay_millis
                ));
            }
        }
        if is_exp {
            if self.has_early_constraint {
                return ia("An expedited job cannot have a time delay");
            }
            if self.has_late_constraint {
                return ia("An expedited job cannot have a deadline");
            }
            if self.is_periodic {
                return ia("An expedited job cannot be periodic");
            }
            if is_uij {
                return ia("An expedited job cannot be user-initiated");
            }
            if self.priority != PRIORITY_MAX && self.priority != PRIORITY_HIGH {
                return ia("An expedited job must be high or max priority. Don't use expedited jobs for unimportant tasks.");
            }
            if (self.constraint_flags() & !CONSTRAINT_FLAG_STORAGE_NOT_LOW) != 0 || (self.flags & !(FLAG_EXPEDITED | FLAG_EXEMPT_FROM_APP_STANDBY)) != 0 {
                return ia("An expedited job can only have network and storage-not-low constraints");
            }
            if !self.trigger_content_uris.is_empty() {
                return ia("Can't call addTriggerContentUri() on an expedited job");
            }
        }
        if is_uij {
            if self.has_early_constraint {
                return ia("A user-initiated job cannot have a time delay");
            }
            if self.has_late_constraint {
                return ia("A user-initiated job cannot have a deadline");
            }
            if self.is_periodic {
                return ia("A user-initiated job cannot be periodic");
            }
            if self.flags & FLAG_PREFETCH != 0 {
                return ia("A user-initiated job cannot also be a prefetch job");
            }
            if self.priority != PRIORITY_MAX {
                return ia("A user-initiated job must be max priority.");
            }
            if self.requires_device_idle {
                return ia("A user-initiated job cannot have a device-idle constraint");
            }
            if !self.trigger_content_uris.is_empty() {
                return ia("Can't call addTriggerContentUri() on a user-initiated job");
            }
            if !has_network {
                return ia("A user-initiated data transfer job must specify a valid network type");
            }
        }
        if self.debug_tags.len() > MAX_NUM_DEBUG_TAGS {
            return ia(&format!("Can't have more than {MAX_NUM_DEBUG_TAGS} tags"));
        }
        Ok(())
    }
}

/// The `@ChangeId` gated validity switches (all on = apps targeting a recent SDK).
#[derive(Debug, Clone, Copy)]
pub struct JobCompat {
    pub disallow_deadlines_for_prefetch_jobs: bool,
    pub reject_negative_network_estimates: bool,
    pub enforce_minimum_time_windows: bool,
    pub reject_negative_delays_and_deadlines: bool,
}
impl Default for JobCompat {
    fn default() -> Self {
        JobCompat { disallow_deadlines_for_prefetch_jobs: true, reject_negative_network_estimates: true, enforce_minimum_time_windows: true, reject_negative_delays_and_deadlines: true }
    }
}

/// `ServiceInfo` subset used by `enforceValidJobRequest`.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub uid: i32,
    pub permission: Option<String>,
}

/// Seam for the job scheduler.
pub trait JobHost: PermissionHost {
    /// `PackageManager.getServiceInfo(service, MATCH_DIRECT_BOOT_*)`
    fn service_info(&self, service: &Component, user_id: i32) -> Option<ServiceInfo>;
    fn compat(&self, _uid: i32) -> JobCompat {
        JobCompat::default()
    }
    /// `ActivityManagerInternal.isAppStartModeDisabled`
    fn is_app_start_mode_disabled(&self, _uid: i32, _package: &str) -> bool {
        false
    }
    /// Is this uid in a state to schedule user-initiated jobs (TOP or allowed in background)?
    fn can_schedule_user_initiated_jobs(&self, _uid: i32, _pkg: &str) -> bool {
        true
    }
    /// `ApplicationInfo.FLAG_DEBUGGABLE` (the persisted-schedule API quota throws only for debuggable apps)
    fn is_debuggable(&self, _package: &str, _user_id: i32) -> bool {
        false
    }
    /// uid is on the foreground (active) list for `FLAG_...` exemptions (informational)
    fn is_uid_active(&self, _uid: i32) -> bool {
        false
    }
}

/// Network state delivered by the connectivity side (the coarse form; see [`JobNetwork`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkState {
    None,
    Metered,
    Unmetered,
}

/// What `ConnectivityController` looks at: the capabilities of the current default network
/// (`NET_CAPABILITY_INTERNET` + `VALIDATED`, `NOT_METERED`, `NOT_ROAMING`, `TRANSPORT_CELLULAR`).
/// `Default` = no network at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JobNetwork {
    /// A default network exists and has `NET_CAPABILITY_INTERNET`.
    pub connected: bool,
    /// `NET_CAPABILITY_VALIDATED`: the connectivity check passed. Jobs wait on an unvalidated (captive or broken) network.
    pub validated: bool,
    /// not `NET_CAPABILITY_NOT_METERED`.
    pub metered: bool,
    /// not `NET_CAPABILITY_NOT_ROAMING`.
    pub roaming: bool,
    /// `TRANSPORT_CELLULAR`.
    pub cellular: bool,
}

impl JobNetwork {
    /// A usable (validated), unmetered, non-roaming, non-cellular network (ethernet / home wifi).
    pub const UNMETERED: JobNetwork = JobNetwork { connected: true, validated: true, metered: false, roaming: false, cellular: false };

    /// Does this network satisfy `JobInfo.NETWORK_TYPE_*` `required`?
    pub fn satisfies(&self, required: i32) -> bool {
        if required == NETWORK_TYPE_NONE {
            return true;
        }
        if !(self.connected && self.validated) {
            return false;
        }
        match required {
            NETWORK_TYPE_UNMETERED => !self.metered,
            NETWORK_TYPE_NOT_ROAMING => !self.roaming,
            NETWORK_TYPE_CELLULAR => self.cellular,
            _ => true, // ANY
        }
    }
}

impl From<NetworkState> for JobNetwork {
    fn from(s: NetworkState) -> JobNetwork {
        match s {
            NetworkState::None => JobNetwork::default(),
            NetworkState::Metered => JobNetwork { connected: true, validated: true, metered: true, roaming: false, cellular: true },
            NetworkState::Unmetered => JobNetwork::UNMETERED,
        }
    }
}

/// What identifies a scheduled job: `(uid, namespace, id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobKey {
    pub uid: i32,
    pub namespace: Option<String>,
    pub job_id: i32,
}

/// `JobParameters` as given to `IJobService.startJob`.
#[derive(Debug, Clone, PartialEq)]
pub struct JobParameters {
    pub job_id: i32,
    pub namespace: Option<String>,
    /// opaque id of the `IJobCallback` the adapter handed to the app for this execution
    pub callback_id: u64,
    pub override_deadline_expired: bool,
    pub triggered_content_uris: Vec<String>,
    pub is_expedited: bool,
    pub is_user_initiated: bool,
    /// `JobParameters.getStopReason()` (UNDEFINED while running)
    pub stop_reason: i32,
    /// number of failed attempts (`getStopReason`-independent): informational
    pub num_failures: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JobEffect {
    /// Bind the app's `JobService` (`Context.bindServiceAsUser`).
    BindJobService { key: JobKey, component: Component },
    /// `IJobService.startJob(params)`.
    StartJob { key: JobKey, component: Component, params: JobParameters },
    /// `IJobService.stopJob(params)` with the reason that goes into `getStopReason()`.
    StopJob { key: JobKey, component: Component, stop_reason: i32 },
    /// Unbind the service (job finished and no other job of that component runs).
    UnbindJobService { component: Component },
    /// The job set changed: write the persisted-jobs file.
    PersistJobs,
    /// The job scheduler needs `tick(now)` at this elapsed time (None = nothing pending).
    ScheduleTick { at: Option<Ms> },
    /// `AppStandbyInternal.restrictApp(pkg, user, REASON_SUB_FORCED_SYSTEM_FLAG_BUGGY)` (schedule API quota exceeded)
    RestrictApp { package: String, user_id: i32 },
    /// A partial wake lock for the app while the job runs (`JobServiceContext` holds one).
    JobWakeLock { key: JobKey, held: bool },
}

/// Persistence (`JobStore`): the core writes/reads one text blob.
pub trait JobStore: Send {
    fn read(&self) -> Option<String>;
    fn write(&mut self, data: &str);
}

/// In-memory store (tests / tmpfs).
#[derive(Debug, Default)]
pub struct MemJobStore {
    pub data: Option<String>,
    pub writes: usize,
}
impl JobStore for MemJobStore {
    fn read(&self) -> Option<String> {
        self.data.clone()
    }
    fn write(&mut self, data: &str) {
        self.data = Some(data.to_string());
        self.writes += 1;
    }
}

#[derive(Debug, Clone)]
pub struct JobConfig {
    /// Max jobs running at once (`DEFAULT_CONCURRENCY_LIMIT`: 8..40 by RAM class).
    pub max_concurrent_jobs: usize,
    /// Execution timeout of a regular job (`RUNTIME_MIN_GUARANTEE_MS` = 10 min).
    pub regular_timeout_ms: Ms,
    /// Expedited job (`RUNTIME_MIN_EJ_GUARANTEE_MS` = 3 min).
    pub expedited_timeout_ms: Ms,
    /// User-initiated job (`RUNTIME_MIN_UI_GUARANTEE_MS` = 6 h).
    pub user_initiated_timeout_ms: Ms,
    /// `OP_BIND_TIMEOUT_MILLIS`
    pub bind_timeout_ms: Ms,
    /// `OP_TIMEOUT_MILLIS` (startJob / stopJob acknowledgements)
    pub op_timeout_ms: Ms,
    pub min_linear_backoff_ms: Ms,
    pub min_exp_backoff_ms: Ms,
    /// `SYSTEM_STOP_TO_FAILURE_RATIO`
    pub system_stop_to_failure_ratio: i32,
}
impl Default for JobConfig {
    fn default() -> Self {
        JobConfig {
            max_concurrent_jobs: 16,
            regular_timeout_ms: 10 * 60 * 1000,
            expedited_timeout_ms: 3 * 60 * 1000,
            user_initiated_timeout_ms: 6 * 60 * 60 * 1000,
            bind_timeout_ms: 18_000,
            op_timeout_ms: 8_000,
            min_linear_backoff_ms: MIN_BACKOFF_MILLIS,
            min_exp_backoff_ms: MIN_BACKOFF_MILLIS,
            system_stop_to_failure_ratio: 3,
        }
    }
}

const NO_EARLIEST_RUNTIME: Ms = 0;
const NO_LATEST_RUNTIME: Ms = i64::MAX;

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct JobStatus {
    info: JobInfo,
    uid: i32,
    source_package: String,
    source_user: i32,
    namespace: Option<String>,
    tag: Option<String>,
    num_failures: i32,
    num_abandoned_failures: i32,
    abandoned: bool,
    num_system_stops: i32,
    earliest_run_elapsed: Ms,
    latest_run_elapsed: Ms,
    /// periodic: the original latest run time of the current window (for rescheduling)
    original_latest_run_elapsed: Ms,
    work: Vec<u64>,
    next_work_id: i32,
    delivered_work: Vec<(i32, u64)>,
    // content triggers
    triggered_uris: Vec<String>,
    first_trigger: Option<Ms>,
    last_trigger: Option<Ms>,
    last_successful_run_rtc: Ms,
}

impl JobStatus {
    fn deadline_reached(&self, now: Ms) -> bool {
        self.latest_run_elapsed != NO_LATEST_RUNTIME && now >= self.latest_run_elapsed
    }
    fn delay_satisfied(&self, now: Ms) -> bool {
        self.earliest_run_elapsed == NO_EARLIEST_RUNTIME || now >= self.earliest_run_elapsed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunState {
    Binding,
    Starting,
    Executing,
    Stopping,
}

#[derive(Debug, Clone)]
struct Running {
    key: JobKey,
    component: Component,
    state: RunState,
    state_since: Ms,
    started_at: Ms,
    callback_id: u64,
    stop_reason: i32,
    internal_reason: InternalStopReason,
    /// the job was stopped on purpose (cancel): do not reschedule
    cancel: bool,
    deadline_expired: bool,
    triggered: Vec<String>,
}

/// The `JobSchedulerService` core.
pub struct JobSchedulerCore {
    cfg: JobConfig,
    jobs: BTreeMap<JobKey, JobStatus>,
    running: Vec<Running>,
    store: Box<dyn JobStore>,
    network: JobNetwork,
    charging: bool,
    battery_not_low: bool,
    storage_not_low: bool,
    idle: bool,
    next_callback_id: u64,
    schedule_history: BTreeMap<(i32, String), Vec<Ms>>,
    next_tick: Option<Ms>,
    effects: Vec<JobEffect>,
    /// rtc - elapsed at the last `restore`/call, to rebase persisted times
    persist_dirty: bool,
}

fn sanitize_namespace(ns: Option<&str>) -> Option<String> {
    ns.map(str::to_string)
}

impl JobSchedulerCore {
    pub fn new(cfg: JobConfig, store: Box<dyn JobStore>) -> Self {
        JobSchedulerCore {
            cfg,
            jobs: BTreeMap::new(),
            running: Vec::new(),
            store,
            network: JobNetwork::default(),
            charging: false,
            battery_not_low: true,
            storage_not_low: true,
            idle: false,
            next_callback_id: 1,
            schedule_history: BTreeMap::new(),
            next_tick: None,
            effects: Vec::new(),
            persist_dirty: false,
        }
    }

    pub fn take_effects(&mut self) -> Vec<JobEffect> {
        std::mem::take(&mut self.effects)
    }
    pub fn config(&self) -> &JobConfig {
        &self.cfg
    }
    pub fn store(&self) -> &dyn JobStore {
        &*self.store
    }
    pub fn job_count(&self) -> usize {
        self.jobs.len()
    }
    pub fn running_count(&self) -> usize {
        self.running.len()
    }
    pub fn is_running(&self, key: &JobKey) -> bool {
        self.running.iter().any(|r| &r.key == key)
    }
    pub fn num_failures(&self, key: &JobKey) -> Option<i32> {
        self.jobs.get(key).map(|j| j.num_failures)
    }
    pub fn run_window(&self, key: &JobKey) -> Option<(Ms, Ms)> {
        self.jobs.get(key).map(|j| (j.earliest_run_elapsed, j.latest_run_elapsed))
    }

    // ---- IJobScheduler ---------------------------------------------------------------------------

    /// `IJobScheduler.schedule(namespace, job)`.
    pub fn schedule(&mut self, h: &dyn JobHost, c: Caller, now: Ms, now_rtc: Ms, namespace: Option<&str>, job: JobInfo) -> JResult<i32> {
        self.validate_namespace(namespace)?;
        self.enforce_valid_job_request(h, c, &job)?;
        let r = self.validate_job(h, c, &job, None, None)?;
        if r != RESULT_SUCCESS {
            return Ok(r);
        }
        self.schedule_as_package_impl(h, now, now_rtc, job, None, c.uid, None, c.user_id(), sanitize_namespace(namespace), None)
    }

    /// `IJobScheduler.enqueue(namespace, job, work)`; `work` is an opaque `JobWorkItem` id.
    pub fn enqueue(&mut self, h: &dyn JobHost, c: Caller, now: Ms, now_rtc: Ms, namespace: Option<&str>, job: JobInfo, work: Option<u64>) -> JResult<i32> {
        let Some(work) = work else { return Err(Exception::null_pointer("work is null")) };
        self.validate_namespace(namespace)?;
        self.enforce_valid_job_request(h, c, &job)?;
        let r = self.validate_job(h, c, &job, None, None)?;
        if r != RESULT_SUCCESS {
            return Ok(r);
        }
        self.schedule_as_package_impl(h, now, now_rtc, job, Some(work), c.uid, None, c.user_id(), sanitize_namespace(namespace), None)
    }

    /// `IJobScheduler.scheduleAsPackage(namespace, job, packageName, userId, tag)`:
    /// UPDATE_DEVICE_STATS required.
    pub fn schedule_as_package(&mut self, h: &dyn JobHost, c: Caller, now: Ms, now_rtc: Ms, namespace: Option<&str>, job: JobInfo, package: Option<&str>, user_id: i32, tag: Option<&str>) -> JResult<i32> {
        let Some(package) = package else { return Err(Exception::null_pointer("Must specify a package for scheduleAsPackage()")) };
        if !h.has_permission(c.uid, c.pid, perm::UPDATE_DEVICE_STATS) {
            return Err(Exception::security(format!("Caller uid {} not permitted to schedule jobs for other apps", c.uid)));
        }
        self.enforce_valid_job_request(h, c, &job)?;
        let r = self.validate_job(h, c, &job, Some(user_id), Some(package))?;
        if r != RESULT_SUCCESS {
            return Ok(r);
        }
        self.validate_namespace(namespace)?;
        self.schedule_as_package_impl(h, now, now_rtc, job, None, c.uid, Some(package.to_string()), user_id, sanitize_namespace(namespace), tag.map(str::to_string))
    }

    fn validate_namespace(&self, ns: Option<&str>) -> JResult<()> {
        if let Some(ns) = ns {
            if ns.is_empty() {
                return Err(Exception::illegal_argument("namespace cannot be empty"));
            }
            if ns.chars().count() > 1000 {
                return Err(Exception::illegal_argument("namespace cannot be more than 1000 characters"));
            }
        }
        Ok(())
    }

    /// `enforceValidJobRequest`
    fn enforce_valid_job_request(&self, h: &dyn JobHost, c: Caller, job: &JobInfo) -> JResult<()> {
        let svc = &job.service;
        let Some(si) = h.service_info(svc, c.user_id()) else {
            return Err(Exception::illegal_argument(format!("Tried to schedule job for non-existent component: {}/{}", svc.package, svc.class)));
        };
        if si.uid != c.uid {
            return Err(Exception::illegal_argument(format!("uid {} cannot schedule job in {}", c.uid, svc.package)));
        }
        if si.permission.as_deref() != Some(PERMISSION_BIND_JOB_SERVICE) {
            return Err(Exception::illegal_argument(format!("Scheduled service {}/{} does not require android.permission.BIND_JOB_SERVICE permission", svc.package, svc.class)));
        }
        if job.is_persisted && !(c.uid == uh::SYSTEM_UID || c.uid == uh::ROOT_UID || h.has_permission(c.uid, c.pid, perm::RECEIVE_BOOT_COMPLETED)) {
            return Err(Exception::illegal_argument("Requested job cannot be persisted without holding android.permission.RECEIVE_BOOT_COMPLETED permission"));
        }
        if job.required_network.is_some() && !(c.uid == uh::SYSTEM_UID || h.has_permission(c.uid, c.pid, perm::ACCESS_NETWORK_STATE)) {
            return Err(Exception::security("android.permission.ACCESS_NETWORK_STATE required for jobs with a connectivity constraint"));
        }
        Ok(())
    }

    /// `validateJob` (+ `JobInfo.enforceValidity`, bias / flag permission rules)
    fn validate_job(&self, h: &dyn JobHost, c: Caller, job: &JobInfo, source_user: Option<i32>, source_pkg: Option<&str>) -> JResult<i32> {
        job.enforce_validity(&h.compat(c.uid))?;
        if job.flags & FLAG_WILL_BE_FOREGROUND != 0 {
            h.enforce(c, perm::CONNECTIVITY_INTERNAL, "JobScheduler")?;
        }
        if job.flags & FLAG_EXEMPT_FROM_APP_STANDBY != 0 && c.uid != uh::SYSTEM_UID {
            return Err(Exception::security("Job has invalid flags"));
        }
        if job.bias != BIAS_DEFAULT && !h.has_permission(c.uid, c.pid, perm::UPDATE_DEVICE_STATS) {
            return Err(Exception::security("Apps may not call setBias()"));
        }
        if job.is_user_initiated() {
            if !h.has_permission(c.uid, c.pid, perm::RUN_USER_INITIATED_JOBS) {
                return Err(Exception::security("android.permission.RUN_USER_INITIATED_JOBS required to schedule user-initiated jobs."));
            }
            let pkg = source_pkg.map(str::to_string).unwrap_or_else(|| job.service.package.clone());
            let _ = source_user;
            if !h.can_schedule_user_initiated_jobs(c.uid, &pkg) {
                return Ok(RESULT_FAILURE);
            }
        }
        Ok(RESULT_SUCCESS)
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule_as_package_impl(&mut self, h: &dyn JobHost, now: Ms, now_rtc: Ms, job: JobInfo, work: Option<u64>, calling_uid: i32, package: Option<String>, user_id: i32, namespace: Option<String>, tag: Option<String>) -> JResult<i32> {
        let service_pkg = job.service.package.clone();
        // API quota for persisted jobs: enforce_schedule_limit_to_proxy_jobs = true, so also for
        // jobs scheduled on behalf of another package
        if job.is_persisted {
            let pkg = package.clone().unwrap_or_else(|| service_pkg.clone());
            let hist = self.schedule_history.entry((user_id, pkg.clone())).or_default();
            hist.retain(|t| now - *t < API_QUOTA_SCHEDULE_WINDOW_MS);
            let within = hist.len() < API_QUOTA_SCHEDULE_COUNT;
            hist.push(now);
            if !within {
                self.effects.push(JobEffect::RestrictApp { package: pkg.clone(), user_id });
                if h.is_debuggable(&pkg, user_id) {
                    // android.os.LimitExceededException (an IllegalStateException)
                    return Err(Exception::illegal_state(format!(
                        "schedule()/enqueue() called more than {API_QUOTA_SCHEDULE_COUNT} times in the past {API_QUOTA_SCHEDULE_WINDOW_MS}ms. See the documentation for more information."
                    )));
                }
                // API_QUOTA_SCHEDULE_RETURN_FAILURE_RESULT = false: the call goes through
            }
        }
        if h.is_app_start_mode_disabled(calling_uid, &service_pkg) {
            return Ok(RESULT_FAILURE);
        }
        let key = JobKey { uid: calling_uid, namespace: namespace.clone(), job_id: job.id };
        let _ = now_rtc;
        // enqueue() onto an identical existing job just adds the work item
        if let (Some(w), Some(existing)) = (work, self.jobs.get_mut(&key)) {
            if existing.info == job {
                existing.work.push(w);
                return Ok(RESULT_SUCCESS);
            }
        }
        if package.is_none() && self.jobs.keys().filter(|k| k.uid == calling_uid).count() > MAX_JOBS_PER_APP && !self.jobs.contains_key(&key) {
            return Err(Exception::illegal_state(format!("Apps may not schedule more than {MAX_JOBS_PER_APP} distinct jobs")));
        }
        let mut st = Self::create_status(job, calling_uid, package.unwrap_or(service_pkg), user_id, namespace, tag, now);
        if let Some(w) = work {
            st.work.push(w);
        }
        if self.jobs.contains_key(&key) {
            // cancelJobImplLocked(toCancel, newJob, STOP_REASON_CANCELLED_BY_APP, "job rescheduled by app")
            self.cancel_impl(&key, stop_reason::CANCELLED_BY_APP, now, false);
        }
        let persisted = st.info.is_persisted;
        self.jobs.insert(key, st);
        if persisted {
            self.persist_dirty = true;
        }
        self.pump(now, now_rtc);
        Ok(RESULT_SUCCESS)
    }

    /// `JobStatus.createFromJobInfo`
    fn create_status(job: JobInfo, uid: i32, source_pkg: String, source_user: i32, namespace: Option<String>, tag: Option<String>, now: Ms) -> JobStatus {
        let (earliest, latest);
        if job.is_periodic {
            let period = MIN_PERIOD_MILLIS.max(MAX_ALLOWED_PERIOD_MS.min(job.interval_millis));
            latest = now + period;
            earliest = latest - MIN_FLEX_MILLIS.max(period.min(job.flex_millis));
        } else {
            earliest = if job.has_early_constraint { now + job.min_latency_millis } else { NO_EARLIEST_RUNTIME };
            latest = if job.has_late_constraint { now + job.max_execution_delay_millis } else { NO_LATEST_RUNTIME };
        }
        JobStatus {
            info: job,
            uid,
            source_package: source_pkg,
            source_user,
            namespace,
            tag,
            num_failures: 0,
            num_abandoned_failures: 0,
            abandoned: false,
            num_system_stops: 0,
            earliest_run_elapsed: earliest,
            latest_run_elapsed: latest,
            original_latest_run_elapsed: latest,
            work: Vec::new(),
            next_work_id: 1,
            delivered_work: Vec::new(),
            triggered_uris: Vec::new(),
            first_trigger: None,
            last_trigger: None,
            last_successful_run_rtc: 0,
        }
    }

    /// `cancel(namespace, jobId)`: stops it when running (`STOP_REASON_CANCELLED_BY_APP`).
    pub fn cancel(&mut self, c: Caller, now: Ms, now_rtc: Ms, namespace: Option<&str>, job_id: i32) -> JResult<()> {
        self.validate_namespace(namespace)?;
        let key = JobKey { uid: c.uid, namespace: sanitize_namespace(namespace), job_id };
        if self.jobs.contains_key(&key) {
            self.cancel_impl(&key, stop_reason::CANCELLED_BY_APP, now, true);
            self.pump(now, now_rtc);
        }
        Ok(())
    }

    /// `cancelAll()`: all of the caller's jobs in every namespace.
    pub fn cancel_all(&mut self, c: Caller, now: Ms, now_rtc: Ms) {
        let keys: Vec<JobKey> = self.jobs.keys().filter(|k| k.uid == c.uid).cloned().collect();
        for k in keys {
            self.cancel_impl(&k, stop_reason::CANCELLED_BY_APP, now, true);
        }
        self.pump(now, now_rtc);
    }

    /// `cancelAllInNamespace(namespace)`
    pub fn cancel_all_in_namespace(&mut self, c: Caller, now: Ms, now_rtc: Ms, namespace: Option<&str>) -> JResult<()> {
        self.validate_namespace(namespace)?;
        let ns = sanitize_namespace(namespace);
        let keys: Vec<JobKey> = self.jobs.keys().filter(|k| k.uid == c.uid && k.namespace == ns).cloned().collect();
        for k in keys {
            self.cancel_impl(&k, stop_reason::CANCELLED_BY_APP, now, true);
        }
        self.pump(now, now_rtc);
        Ok(())
    }

    /// App data cleared / uninstalled / force-stopped: cancel everything of a uid.
    pub fn cancel_jobs_for_uid(&mut self, now: Ms, now_rtc: Ms, uid: i32) {
        let keys: Vec<JobKey> = self.jobs.keys().filter(|k| k.uid == uid).cloned().collect();
        for k in keys {
            self.cancel_impl(&k, stop_reason::CANCELLED_BY_APP, now, true);
        }
        self.pump(now, now_rtc);
    }

    fn cancel_impl(&mut self, key: &JobKey, reason: i32, now: Ms, persist: bool) {
        let persisted = self.jobs.get(key).map(|j| j.info.is_persisted).unwrap_or(false);
        // a running job gets stopJob; it is dropped from the table right away (no reschedule)
        if let Some(i) = self.running.iter().position(|r| &r.key == key) {
            let r = &mut self.running[i];
            r.cancel = true;
            match r.state {
                RunState::Executing | RunState::Starting => {
                    r.state = RunState::Stopping;
                    r.state_since = now;
                    r.stop_reason = reason;
                    r.internal_reason = InternalStopReason::Canceled;
                    let (k, comp) = (r.key.clone(), r.component.clone());
                    self.effects.push(JobEffect::StopJob { key: k, component: comp, stop_reason: reason });
                }
                RunState::Binding => {
                    let r = self.running.remove(i);
                    self.finish_running_cleanup(&r);
                }
                RunState::Stopping => {}
            }
        }
        self.jobs.remove(key);
        if persisted && persist {
            self.persist_dirty = true;
        } else if persisted {
            self.persist_dirty = true;
        }
    }

    fn finish_running_cleanup(&mut self, r: &Running) {
        self.effects.push(JobEffect::JobWakeLock { key: r.key.clone(), held: false });
        if !self.running.iter().any(|x| x.component == r.component) {
            self.effects.push(JobEffect::UnbindJobService { component: r.component.clone() });
        }
    }

    /// `getAllPendingJobs()`: namespace -> jobs of the caller (running jobs included).
    pub fn get_all_pending_jobs(&self, c: Caller) -> BTreeMap<Option<String>, Vec<JobInfo>> {
        let mut out: BTreeMap<Option<String>, Vec<JobInfo>> = BTreeMap::new();
        for (k, j) in &self.jobs {
            if k.uid == c.uid {
                out.entry(k.namespace.clone()).or_default().push(j.info.clone());
            }
        }
        out
    }
    /// `getAllPendingJobsInNamespace`
    pub fn get_all_pending_jobs_in_namespace(&self, c: Caller, namespace: Option<&str>) -> JResult<Vec<JobInfo>> {
        self.validate_namespace(namespace)?;
        let ns = sanitize_namespace(namespace);
        Ok(self.jobs.iter().filter(|(k, _)| k.uid == c.uid && k.namespace == ns).map(|(_, j)| j.info.clone()).collect())
    }
    /// `getPendingJob(namespace, jobId)`: null when absent
    pub fn get_pending_job(&self, c: Caller, namespace: Option<&str>, job_id: i32) -> JResult<Option<JobInfo>> {
        self.validate_namespace(namespace)?;
        Ok(self.jobs.get(&JobKey { uid: c.uid, namespace: sanitize_namespace(namespace), job_id }).map(|j| j.info.clone()))
    }
    /// `getStartedJobs()` (needs `MANAGE_ACTIVITY_TASKS`-style permission in Android; the adapter checks).
    pub fn get_started_jobs(&self) -> Vec<JobInfo> {
        self.running.iter().filter_map(|r| self.jobs.get(&r.key).map(|j| j.info.clone())).collect()
    }
    /// `getPendingJobReasons(namespace, jobId)`
    pub fn get_pending_job_reasons(&self, c: Caller, now: Ms, namespace: Option<&str>, job_id: i32) -> JResult<Vec<i32>> {
        self.validate_namespace(namespace)?;
        let key = JobKey { uid: c.uid, namespace: sanitize_namespace(namespace), job_id };
        let Some(j) = self.jobs.get(&key) else { return Ok(vec![pending_reason::INVALID_JOB_ID]) };
        if self.is_running(&key) {
            return Ok(vec![pending_reason::EXECUTING]);
        }
        let mut r = Vec::new();
        if !j.delay_satisfied(now) {
            r.push(pending_reason::CONSTRAINT_MINIMUM_LATENCY);
        }
        if !j.deadline_reached(now) {
            if j.info.requires_charging && !self.charging {
                r.push(pending_reason::CONSTRAINT_CHARGING);
            }
            if j.info.requires_battery_not_low && !self.battery_not_low {
                r.push(pending_reason::CONSTRAINT_BATTERY_NOT_LOW);
            }
            if j.info.requires_storage_not_low && !self.storage_not_low {
                r.push(pending_reason::CONSTRAINT_STORAGE_NOT_LOW);
            }
            if j.info.requires_device_idle && !self.idle {
                r.push(pending_reason::CONSTRAINT_DEVICE_IDLE);
            }
            if let Some(t) = j.info.required_network {
                if !self.network_ok(t) {
                    r.push(pending_reason::CONSTRAINT_CONNECTIVITY);
                }
            }
            if !j.info.trigger_content_uris.is_empty() && !self.content_ready(j, now) {
                r.push(pending_reason::CONSTRAINT_CONTENT_TRIGGER);
            }
        }
        if r.is_empty() {
            r.push(pending_reason::UNDEFINED);
        }
        Ok(r)
    }
    pub fn can_run_user_initiated_jobs(&self, h: &dyn JobHost, c: Caller) -> bool {
        h.has_permission(c.uid, c.pid, perm::RUN_USER_INITIATED_JOBS)
    }

    // ---- JobWorkItem queue (IJobCallback.dequeueWork / completeWork) --------------------------------

    /// Queue operation under `dequeueWork`: next work item as `(workId, opaque)`, moved to the executing list.
    pub fn dequeue_work(&mut self, key: &JobKey) -> Option<(i32, u64)> {
        let j = self.jobs.get_mut(key)?;
        if j.work.is_empty() {
            return None;
        }
        let w = j.work.remove(0);
        let id = j.next_work_id;
        j.next_work_id += 1;
        j.delivered_work.push((id, w));
        Some((id, w))
    }
    /// Queue operation under `completeWork`: true when `work_id` was an executing (delivered, not yet completed) item,
    /// like `JobStatus.completeWorkLocked` ("true if the JobWorkItem queue was updated").
    pub fn complete_work(&mut self, key: &JobKey, work_id: i32) -> bool {
        match self.jobs.get_mut(key) {
            Some(j) => {
                let before = j.delivered_work.len();
                j.delivered_work.retain(|(id, _)| *id != work_id);
                j.delivered_work.len() != before
            }
            None => false,
        }
    }

    /// `JobServiceContext.doDequeueWork`: the callback of a job that is not running (or is stopping / finished) gets null; the
    /// call that finds no pending work while nothing is executing finishes the job ("last work dequeued", no reschedule).
    pub fn callback_dequeue_work(&mut self, now: Ms, now_rtc: Ms, key: &JobKey) -> Option<(i32, u64)> {
        match self.running.iter().find(|r| &r.key == key) {
            None => return None,
            Some(r) if r.state == RunState::Stopping => return None,
            Some(_) => {}
        }
        let got = self.dequeue_work(key);
        if got.is_none() && self.jobs.get(key).is_some_and(|j| j.delivered_work.is_empty()) {
            self.job_finished(now, now_rtc, key, false);
        }
        got
    }
    /// `JobServiceContext.doCompleteWork`: a callback that is not the running job's answers TRUE (so the exception is not just kicked
    /// down the road to `JobParameters.completeWork`, which throws "Given work is not active" on false); otherwise
    /// `completeWorkLocked`: true only when the item was executing.
    pub fn callback_complete_work(&mut self, key: &JobKey, work_id: i32) -> bool {
        if !self.running.iter().any(|r| &r.key == key) {
            return true;
        }
        self.complete_work(key, work_id)
    }

    // ---- constraint state inputs ---------------------------------------------------------------------

    pub fn set_network(&mut self, now: Ms, now_rtc: Ms, state: NetworkState) {
        self.set_network_caps(now, now_rtc, state.into());
    }
    /// The default network changed (rbnet's `NetworkCapabilities` of it, or none): jobs whose connectivity constraint is
    /// now satisfied start, running jobs whose constraint went away are stopped (`STOP_REASON_CONSTRAINT_CONNECTIVITY`).
    pub fn set_network_caps(&mut self, now: Ms, now_rtc: Ms, n: JobNetwork) {
        if self.network != n {
            self.network = n;
            self.pump(now, now_rtc);
        }
    }
    pub fn set_charging(&mut self, now: Ms, now_rtc: Ms, v: bool) {
        if self.charging != v {
            self.charging = v;
            self.pump(now, now_rtc);
        }
    }
    pub fn set_battery_not_low(&mut self, now: Ms, now_rtc: Ms, v: bool) {
        if self.battery_not_low != v {
            self.battery_not_low = v;
            self.pump(now, now_rtc);
        }
    }
    pub fn set_storage_not_low(&mut self, now: Ms, now_rtc: Ms, v: bool) {
        if self.storage_not_low != v {
            self.storage_not_low = v;
            self.pump(now, now_rtc);
        }
    }
    pub fn set_idle(&mut self, now: Ms, now_rtc: Ms, v: bool) {
        if self.idle != v {
            self.idle = v;
            self.pump(now, now_rtc);
        }
    }

    /// A content URI changed (`ContentObserverController`): `uri` is the changed URI; jobs
    /// triggering on a URI that equals it (or is its ancestor with NOTIFY_FOR_DESCENDANTS) record it.
    pub fn content_changed(&mut self, now: Ms, now_rtc: Ms, uri: &str) {
        for j in self.jobs.values_mut() {
            let hit = j.info.trigger_content_uris.iter().any(|t| {
                uri == t.uri || (t.flags & TRIGGER_FLAG_NOTIFY_FOR_DESCENDANTS != 0 && uri.starts_with(&format!("{}/", t.uri.trim_end_matches('/'))))
            });
            if hit {
                if !j.triggered_uris.iter().any(|u| u == uri) {
                    j.triggered_uris.push(uri.to_string());
                }
                if j.first_trigger.is_none() {
                    j.first_trigger = Some(now);
                }
                j.last_trigger = Some(now);
            }
        }
        self.pump(now, now_rtc);
    }

    fn network_ok(&self, required: i32) -> bool {
        self.network.satisfies(required)
    }

    fn content_ready(&self, j: &JobStatus, now: Ms) -> bool {
        let (Some(first), Some(last)) = (j.first_trigger, j.last_trigger) else { return false };
        let upd = if j.info.trigger_content_update_delay < 0 { DEFAULT_TRIGGER_UPDATE_DELAY } else { j.info.trigger_content_update_delay.max(MIN_TRIGGER_UPDATE_DELAY) };
        let max = if j.info.trigger_content_max_delay < 0 { DEFAULT_TRIGGER_MAX_DELAY } else { j.info.trigger_content_max_delay.max(MIN_TRIGGER_MAX_DELAY) };
        now >= last + upd || now >= first + max
    }

    /// `isReady`: timing + (all functional constraints | deadline)
    fn is_ready(&self, j: &JobStatus, now: Ms) -> bool {
        if !j.delay_satisfied(now) {
            return false;
        }
        if j.deadline_reached(now) {
            return true;
        }
        self.functional_satisfied(j, now)
    }

    fn functional_satisfied(&self, j: &JobStatus, now: Ms) -> bool {
        let i = &j.info;
        (!i.requires_charging || self.charging)
            && (!i.requires_battery_not_low || self.battery_not_low)
            && (!i.requires_storage_not_low || self.storage_not_low)
            && (!i.requires_device_idle || self.idle)
            && i.required_network.map_or(true, |t| self.network_ok(t))
            && (i.trigger_content_uris.is_empty() || self.content_ready(j, now))
            // a job whose only trigger is its window still needs the window to have opened
            && true
    }

    /// Stop reason for a running job whose constraints are no longer satisfied.
    fn unsatisfied_constraint_reason(&self, j: &JobStatus, now: Ms) -> Option<i32> {
        if j.deadline_reached(now) {
            return None;
        }
        let i = &j.info;
        // expedited jobs only care about network + storage
        if i.requires_charging && !self.charging && !i.is_expedited() {
            return Some(stop_reason::CONSTRAINT_CHARGING);
        }
        if i.requires_battery_not_low && !self.battery_not_low && !i.is_expedited() {
            return Some(stop_reason::CONSTRAINT_BATTERY_NOT_LOW);
        }
        if i.requires_storage_not_low && !self.storage_not_low {
            return Some(stop_reason::CONSTRAINT_STORAGE_NOT_LOW);
        }
        if i.requires_device_idle && !self.idle {
            return Some(stop_reason::CONSTRAINT_DEVICE_IDLE);
        }
        if let Some(t) = i.required_network {
            if !self.network_ok(t) {
                return Some(stop_reason::CONSTRAINT_CONNECTIVITY);
            }
        }
        None
    }

    // ---- the pump: start ready jobs, stop jobs whose constraints went away -------------------------------

    fn pump(&mut self, now: Ms, now_rtc: Ms) {
        let _ = now_rtc;
        // 1. stop running jobs that lost a constraint
        let mut to_stop: Vec<(usize, i32)> = Vec::new();
        for (i, r) in self.running.iter().enumerate() {
            if r.state == RunState::Executing || r.state == RunState::Starting {
                if let Some(j) = self.jobs.get(&r.key) {
                    if let Some(reason) = self.unsatisfied_constraint_reason(j, now) {
                        to_stop.push((i, reason));
                    }
                }
            }
        }
        for (i, reason) in to_stop {
            let r = &mut self.running[i];
            r.state = RunState::Stopping;
            r.state_since = now;
            r.stop_reason = reason;
            r.internal_reason = InternalStopReason::ConstraintsNotSatisfied;
            let (key, component) = (r.key.clone(), r.component.clone());
            self.effects.push(JobEffect::StopJob { key, component, stop_reason: reason });
        }
        // 2. start ready jobs (highest priority first, then oldest first), within the limit
        let mut ready: Vec<JobKey> = self
            .jobs
            .iter()
            .filter(|(k, j)| !self.running.iter().any(|r| &r.key == *k) && self.is_ready(j, now))
            .map(|(k, _)| k.clone())
            .collect();
        ready.sort_by(|a, b| {
            let (ja, jb) = (&self.jobs[a], &self.jobs[b]);
            jb.info.priority.cmp(&ja.info.priority).then(ja.earliest_run_elapsed.cmp(&jb.earliest_run_elapsed))
        });
        for key in ready {
            if self.running.len() >= self.cfg.max_concurrent_jobs {
                break;
            }
            self.start(&key, now);
        }
        // 3. persist
        if self.persist_dirty {
            self.persist_dirty = false;
            self.write_store(now_rtc, now);
            self.effects.push(JobEffect::PersistJobs);
        }
        self.update_tick(now);
    }

    fn start(&mut self, key: &JobKey, now: Ms) {
        let Some(j) = self.jobs.get(key) else { return };
        let component = j.info.service.clone();
        let deadline_expired = j.latest_run_elapsed != NO_LATEST_RUNTIME && now >= j.latest_run_elapsed && !self.functional_satisfied(j, now);
        let triggered = j.triggered_uris.clone();
        let cb = self.next_callback_id;
        self.next_callback_id += 1;
        self.effects.push(JobEffect::JobWakeLock { key: key.clone(), held: true });
        self.effects.push(JobEffect::BindJobService { key: key.clone(), component: component.clone() });
        self.running.push(Running { key: key.clone(), component, state: RunState::Binding, state_since: now, started_at: now, callback_id: cb, stop_reason: stop_reason::UNDEFINED, internal_reason: InternalStopReason::Unknown, cancel: false, deadline_expired, triggered });
        // the triggered URIs are consumed by this run
        if let Some(j) = self.jobs.get_mut(key) {
            j.triggered_uris.clear();
            j.first_trigger = None;
            j.last_trigger = None;
        }
    }

    /// The adapter bound the `JobService` (`onServiceConnected`): sends `startJob`.
    pub fn service_connected(&mut self, now: Ms, key: &JobKey) {
        let Some(i) = self.running.iter().position(|r| &r.key == key) else { return };
        if self.running[i].state != RunState::Binding {
            return;
        }
        let r = &mut self.running[i];
        r.state = RunState::Starting;
        r.state_since = now;
        r.started_at = now;
        let Some(j) = self.jobs.get(key) else { return };
        let params = JobParameters {
            job_id: key.job_id,
            namespace: key.namespace.clone(),
            callback_id: r.callback_id,
            override_deadline_expired: r.deadline_expired,
            triggered_content_uris: r.triggered.clone(),
            is_expedited: j.info.is_expedited(),
            is_user_initiated: j.info.is_user_initiated(),
            stop_reason: stop_reason::UNDEFINED,
            num_failures: j.num_failures,
        };
        let component = r.component.clone();
        self.effects.push(JobEffect::StartJob { key: key.clone(), component, params });
        self.update_tick(now);
    }

    /// Binding failed (`onBindingDied` / `onNullBinding`): the job is rescheduled with backoff.
    pub fn service_bind_failed(&mut self, now: Ms, now_rtc: Ms, key: &JobKey) {
        if let Some(i) = self.running.iter().position(|r| &r.key == key) {
            let r = self.running.remove(i);
            self.finish_running_cleanup(&r);
            self.complete(&r.key, stop_reason::UNDEFINED, InternalStopReason::Anr, true, now, now_rtc);
        }
        self.pump(now, now_rtc);
    }

    /// `IJobCallback.acknowledgeStartMessage(jobId, ongoing)`
    pub fn acknowledge_start(&mut self, now: Ms, now_rtc: Ms, key: &JobKey, ongoing: bool) {
        let Some(i) = self.running.iter().position(|r| &r.key == key) else { return };
        if self.running[i].state != RunState::Starting {
            return;
        }
        if ongoing {
            self.running[i].state = RunState::Executing;
            self.running[i].state_since = now;
            self.update_tick(now);
        } else {
            // startJob returned false: work is done
            let r = self.running.remove(i);
            self.finish_running_cleanup(&r);
            self.complete(&r.key, stop_reason::UNDEFINED, InternalStopReason::SuccessfulFinish, false, now, now_rtc);
            self.pump(now, now_rtc);
        }
    }

    /// `IJobCallback.jobFinished(jobId, reschedule)`
    pub fn job_finished(&mut self, now: Ms, now_rtc: Ms, key: &JobKey, needs_reschedule: bool) {
        let Some(i) = self.running.iter().position(|r| &r.key == key) else { return };
        let r = self.running.remove(i);
        self.finish_running_cleanup(&r);
        let (sr, ir) = (stop_reason::UNDEFINED, InternalStopReason::SuccessfulFinish);
        if r.cancel {
            // already canceled: nothing to reschedule
        } else {
            self.complete(&r.key, sr, ir, needs_reschedule, now, now_rtc);
        }
        self.pump(now, now_rtc);
    }

    /// `IJobCallback.handleAbandonedJob(jobId)`: the app's `JobParameters` were garbage collected
    /// without `jobFinished` (aconfig `handle_abandoned_jobs` = true). A later timeout is reported as
    /// `STOP_REASON_TIMEOUT_ABANDONED` and counts towards aggressive backoff.
    pub fn handle_abandoned_job(&mut self, key: &JobKey) {
        if self.running.iter().any(|r| &r.key == key) {
            if let Some(j) = self.jobs.get_mut(key) {
                j.abandoned = true;
            }
        }
    }
    pub fn num_abandoned_failures(&self, key: &JobKey) -> Option<i32> {
        self.jobs.get(key).map(|j| j.num_abandoned_failures)
    }

    /// `IJobCallback.acknowledgeStopMessage(jobId, reschedule)`: answer to `StopJob`.
    pub fn acknowledge_stop(&mut self, now: Ms, now_rtc: Ms, key: &JobKey, reschedule: bool) {
        let Some(i) = self.running.iter().position(|r| &r.key == key) else { return };
        let r = self.running.remove(i);
        self.finish_running_cleanup(&r);
        if !r.cancel {
            self.complete(&r.key, r.stop_reason, r.internal_reason, reschedule, now, now_rtc);
        }
        self.pump(now, now_rtc);
    }

    /// `onJobCompletedLocked` (+ reschedule rules)
    fn complete(&mut self, key: &JobKey, stop_reason_: i32, internal: InternalStopReason, needs_reschedule: bool, now: Ms, now_rtc: Ms) {
        let Some(old) = self.jobs.get(key).cloned() else { return };
        if matches!(internal, InternalStopReason::Uninstall | InternalStopReason::DataCleared) {
            self.jobs.remove(key);
            self.persist_dirty = true;
            return;
        }
        let resched = if needs_reschedule { Some(self.reschedule_for_failure(&old, stop_reason_, internal, now)) } else { None };
        let is_periodic = old.info.is_periodic;
        match resched {
            Some(mut n) => {
                n.last_successful_run_rtc = old.last_successful_run_rtc;
                self.jobs.insert(key.clone(), n);
            }
            None if is_periodic => {
                let n = self.reschedule_periodic(&old, now, now_rtc);
                self.jobs.insert(key.clone(), n);
            }
            None => {
                self.jobs.remove(key);
            }
        }
        if old.info.is_persisted {
            self.persist_dirty = true;
        }
    }

    /// `getRescheduleJobForFailureLocked`
    fn reschedule_for_failure(&self, old: &JobStatus, stop_reason_: i32, internal: InternalStopReason, now: Ms) -> JobStatus {
        let mut num_failures = old.num_failures;
        let mut num_abandoned = old.num_abandoned_failures;
        let mut num_system_stops = old.num_system_stops;
        if matches!(internal, InternalStopReason::SuccessfulFinish | InternalStopReason::Timeout | InternalStopReason::Anr) || stop_reason_ == stop_reason::USER {
            num_failures += 1;
        } else if internal == InternalStopReason::TimeoutAbandoned {
            // handle_abandoned_jobs = true (OVERRIDE_HANDLE_ABANDONED_JOBS is @Disabled by default)
            num_abandoned += 1;
            num_failures += 1;
        } else {
            num_system_stops += 1;
        }
        let aggressive = num_abandoned > ABANDONED_JOB_TIMEOUTS_BEFORE_AGGRESSIVE_BACKOFF;
        let attempts = num_failures + num_system_stops / self.cfg.system_stop_to_failure_ratio;
        let earliest = if attempts == 0 {
            NO_EARLIEST_RUNTIME
        } else {
            let initial = old.info.initial_backoff_millis;
            let policy = if aggressive { BACKOFF_POLICY_EXPONENTIAL } else { old.info.backoff_policy };
            let mut delay = match policy {
                BACKOFF_POLICY_LINEAR => initial.max(self.cfg.min_linear_backoff_ms) * attempts as i64,
                _ => {
                    let b = initial.max(self.cfg.min_exp_backoff_ms);
                    // Math.scalb(backoff, attempts - 1) (as double, then cast)
                    ((b as f64) * 2f64.powi(attempts - 1)) as i64
                }
            };
            delay = delay.min(MAX_BACKOFF_DELAY_MILLIS).max(0);
            now + delay
        };
        let mut n = old.clone();
        // `JobStatus.stopTrackingJobLocked(incoming)`: the work that was executing goes back to the FRONT of the pending work
        let mut again: Vec<u64> = n.delivered_work.drain(..).map(|(_, w)| w).collect();
        again.append(&mut n.work);
        n.work = again;
        n.earliest_run_elapsed = earliest;
        n.latest_run_elapsed = NO_LATEST_RUNTIME;
        n.original_latest_run_elapsed = old.original_latest_run_elapsed;
        n.num_failures = num_failures;
        n.num_abandoned_failures = num_abandoned;
        n.abandoned = false;
        n.num_system_stops = num_system_stops;
        // periodic jobs keep their window start/end for the *next* period after success; a
        // failed run just backs off (the deadline is gone like in Android)
        n
    }

    /// `getRescheduleJobForPeriodic`
    fn reschedule_periodic(&self, old: &JobStatus, now: Ms, now_rtc: Ms) -> JobStatus {
        let period = MIN_PERIOD_MILLIS.max(MAX_ALLOWED_PERIOD_MS.min(old.info.interval_millis));
        let flex = MIN_FLEX_MILLIS.max(period.min(old.info.flex_millis));
        let mut reschedule_buffer = 0;
        let mut olrte = old.original_latest_run_elapsed;
        if olrte < 0 || olrte == NO_LATEST_RUNTIME {
            olrte = now;
        }
        let latest = olrte;
        let diff = (now - latest).abs();
        let new_latest;
        if now > latest {
            let mut skipped = diff / period + 1;
            if period != flex && (period - flex - (diff % period)) <= flex / 6 {
                skipped += 1;
            }
            new_latest = latest + period * skipped;
        } else {
            new_latest = latest + period;
            if diff < PERIODIC_JOB_WINDOW_BUFFER && diff < period / 6 {
                reschedule_buffer = PERIODIC_JOB_WINDOW_BUFFER.min(period / 6 - diff);
            }
        }
        let mut n = old.clone();
        n.num_failures = 0;
        n.num_abandoned_failures = 0;
        n.abandoned = false;
        n.num_system_stops = 0;
        n.last_successful_run_rtc = now_rtc;
        if new_latest < now {
            n.earliest_run_elapsed = now + period - flex;
            n.latest_run_elapsed = now + period;
        } else {
            n.earliest_run_elapsed = new_latest - flex.min(period - reschedule_buffer);
            n.latest_run_elapsed = new_latest;
        }
        n.original_latest_run_elapsed = n.latest_run_elapsed;
        n
    }

    // ---- time -------------------------------------------------------------------------------------------

    fn timeout_for(&self, key: &JobKey) -> Ms {
        match self.jobs.get(key) {
            Some(j) if j.info.is_user_initiated() => self.cfg.user_initiated_timeout_ms,
            Some(j) if j.info.is_expedited() => self.cfg.expedited_timeout_ms,
            _ => self.cfg.regular_timeout_ms,
        }
    }

    /// Advance time: enforce binding / ack / execution timeouts and start newly eligible jobs.
    pub fn tick(&mut self, now: Ms, now_rtc: Ms) {
        let mut i = 0;
        while i < self.running.len() {
            let r = self.running[i].clone();
            let waited = now - r.state_since;
            match r.state {
                RunState::Binding if waited >= self.cfg.bind_timeout_ms => {
                    let r = self.running.remove(i);
                    self.finish_running_cleanup(&r);
                    self.complete(&r.key, stop_reason::UNDEFINED, InternalStopReason::Anr, true, now, now_rtc);
                    continue;
                }
                RunState::Starting if waited >= self.cfg.op_timeout_ms => {
                    // no acknowledgement of startJob: ANR-like, reschedule
                    let r = self.running.remove(i);
                    self.finish_running_cleanup(&r);
                    self.effects.push(JobEffect::StopJob { key: r.key.clone(), component: r.component.clone(), stop_reason: stop_reason::UNDEFINED });
                    self.complete(&r.key, stop_reason::UNDEFINED, InternalStopReason::Anr, true, now, now_rtc);
                    continue;
                }
                RunState::Stopping if waited >= self.cfg.op_timeout_ms => {
                    let r = self.running.remove(i);
                    self.finish_running_cleanup(&r);
                    if !r.cancel {
                        self.complete(&r.key, r.stop_reason, InternalStopReason::Anr, true, now, now_rtc);
                    }
                    continue;
                }
                RunState::Executing => {
                    let limit = self.timeout_for(&r.key);
                    if now - r.started_at >= limit {
                        // handle_abandoned_jobs: a job the app dropped without finishing times out as "abandoned"
                        let abandoned = self.jobs.get(&r.key).map_or(false, |j| j.abandoned);
                        let (sr, ir) = if abandoned { (stop_reason::TIMEOUT_ABANDONED, InternalStopReason::TimeoutAbandoned) } else { (stop_reason::TIMEOUT, InternalStopReason::Timeout) };
                        let rr = &mut self.running[i];
                        rr.state = RunState::Stopping;
                        rr.state_since = now;
                        rr.stop_reason = sr;
                        rr.internal_reason = ir;
                        self.effects.push(JobEffect::StopJob { key: r.key.clone(), component: r.component.clone(), stop_reason: sr });
                    }
                }
                _ => {}
            }
            i += 1;
        }
        self.pump(now, now_rtc);
    }

    fn update_tick(&mut self, now: Ms) {
        let mut next: Option<Ms> = None;
        let mut upd = |t: Ms| {
            if t > now || true {
                next = Some(next.map_or(t, |n: Ms| n.min(t)));
            }
        };
        for r in &self.running {
            match r.state {
                RunState::Binding => upd(r.state_since + self.cfg.bind_timeout_ms),
                RunState::Starting | RunState::Stopping => upd(r.state_since + self.cfg.op_timeout_ms),
                RunState::Executing => {
                    let lim = match self.jobs.get(&r.key) {
                        Some(j) if j.info.is_user_initiated() => self.cfg.user_initiated_timeout_ms,
                        Some(j) if j.info.is_expedited() => self.cfg.expedited_timeout_ms,
                        _ => self.cfg.regular_timeout_ms,
                    };
                    upd(r.started_at + lim)
                }
            }
        }
        for (k, j) in &self.jobs {
            if self.running.iter().any(|r| &r.key == k) {
                continue;
            }
            if j.earliest_run_elapsed != NO_EARLIEST_RUNTIME && j.earliest_run_elapsed > now {
                upd(j.earliest_run_elapsed);
            }
            if j.latest_run_elapsed != NO_LATEST_RUNTIME && j.latest_run_elapsed > now {
                upd(j.latest_run_elapsed);
            }
            if let (Some(first), Some(last)) = (j.first_trigger, j.last_trigger) {
                let upd_d = if j.info.trigger_content_update_delay < 0 { DEFAULT_TRIGGER_UPDATE_DELAY } else { j.info.trigger_content_update_delay.max(MIN_TRIGGER_UPDATE_DELAY) };
                let max_d = if j.info.trigger_content_max_delay < 0 { DEFAULT_TRIGGER_MAX_DELAY } else { j.info.trigger_content_max_delay.max(MIN_TRIGGER_MAX_DELAY) };
                let t = (last + upd_d).min(first + max_d);
                if t > now {
                    upd(t);
                }
            }
        }
        let next = next.filter(|t| *t > now).or(None);
        if next != self.next_tick {
            self.next_tick = next;
            self.effects.push(JobEffect::ScheduleTick { at: next });
        }
    }

    pub fn next_tick(&self) -> Option<Ms> {
        self.next_tick
    }

    /// The wall clock changed: persisted jobs re-base are handled at restore; running periodic
    /// windows are in elapsed time, so nothing to do. (`INTERNAL_STOP_REASON_RTC_UPDATED` only
    /// matters for RTC-based deadlines, which Android no longer uses.)
    pub fn time_changed(&mut self, now: Ms, now_rtc: Ms) {
        self.pump(now, now_rtc);
    }

    // ---- persistence ---------------------------------------------------------------------------------------

    fn esc(s: &str) -> String {
        let mut o = String::new();
        for c in s.chars() {
            match c {
                '\\' => o.push_str("\\\\"),
                '\t' => o.push_str("\\t"),
                '\n' => o.push_str("\\n"),
                _ => o.push(c),
            }
        }
        o
    }
    fn unesc(s: &str) -> String {
        let mut o = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some('t') => o.push('\t'),
                    Some('n') => o.push('\n'),
                    Some(x) => o.push(x),
                    None => {}
                }
            } else {
                o.push(c);
            }
        }
        o
    }
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
    }

    /// Serialize the persisted jobs. Delays/deadlines are stored relative to "now" as
    /// remaining milliseconds so they survive the elapsed clock restarting at boot (the real
    /// JobStore stores wall-clock based times and rebases them the same way).
    fn write_store(&mut self, _now_rtc: Ms, now: Ms) {
        let mut out = String::from("rbjobs\t1\n");
        for (k, j) in &self.jobs {
            if !j.info.is_persisted {
                continue;
            }
            let i = &j.info;
            let rem_e = if j.earliest_run_elapsed == NO_EARLIEST_RUNTIME { -1 } else { (j.earliest_run_elapsed - now).max(0) };
            let rem_l = if j.latest_run_elapsed == NO_LATEST_RUNTIME { -1 } else { (j.latest_run_elapsed - now).max(0) };
            let fields: Vec<String> = vec![
                k.uid.to_string(),
                j.source_user.to_string(),
                Self::esc(&j.source_package),
                k.namespace.as_ref().map(|n| format!("n{}", Self::esc(n))).unwrap_or_else(|| "-".into()),
                k.job_id.to_string(),
                Self::esc(&i.service.package),
                Self::esc(&i.service.class),
                i.required_network.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
                i.constraint_flags().to_string(),
                i.min_latency_millis.to_string(),
                i.max_execution_delay_millis.to_string(),
                i.interval_millis.to_string(),
                i.flex_millis.to_string(),
                (i.is_periodic as i32).to_string(),
                (i.has_early_constraint as i32).to_string(),
                (i.has_late_constraint as i32).to_string(),
                i.initial_backoff_millis.to_string(),
                i.backoff_policy.to_string(),
                i.flags.to_string(),
                i.priority.to_string(),
                i.bias.to_string(),
                j.num_failures.to_string(),
                j.num_system_stops.to_string(),
                rem_e.to_string(),
                rem_l.to_string(),
                (if j.original_latest_run_elapsed == NO_LATEST_RUNTIME { -1 } else { (j.original_latest_run_elapsed - now).max(0) }).to_string(),
                Self::hex(&i.opaque),
                j.tag.as_ref().map(|t| Self::esc(t)).unwrap_or_else(|| "-".into()),
            ];
            out.push_str(&fields.join("\t"));
            out.push('\n');
        }
        self.store.write(&out);
    }

    /// Load persisted jobs after a reboot (`JobStore.initAndGet`): remaining delays are rebased
    /// onto the new elapsed clock. Existing in-memory jobs are kept (restore is for boot).
    pub fn restore(&mut self, now: Ms, now_rtc: Ms) -> usize {
        let Some(data) = self.store.read() else { return 0 };
        let mut n = 0;
        for line in data.lines().skip(1) {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 28 {
                continue;
            }
            let p = |s: &str| s.parse::<i64>().unwrap_or(0);
            let uid = p(f[0]) as i32;
            let namespace = if f[3] == "-" { None } else { Some(Self::unesc(&f[3][1..])) };
            let mut info = JobInfo::new(p(f[4]) as i32, Component::new(&Self::unesc(f[5]), &Self::unesc(f[6])));
            info.required_network = if f[7] == "-" { None } else { Some(p(f[7]) as i32) };
            let cf = p(f[8]) as i32;
            info.requires_charging = cf & CONSTRAINT_FLAG_CHARGING != 0;
            info.requires_battery_not_low = cf & CONSTRAINT_FLAG_BATTERY_NOT_LOW != 0;
            info.requires_device_idle = cf & CONSTRAINT_FLAG_DEVICE_IDLE != 0;
            info.requires_storage_not_low = cf & CONSTRAINT_FLAG_STORAGE_NOT_LOW != 0;
            info.min_latency_millis = p(f[9]);
            info.max_execution_delay_millis = p(f[10]);
            info.interval_millis = p(f[11]);
            info.flex_millis = p(f[12]);
            info.is_periodic = p(f[13]) != 0;
            info.has_early_constraint = p(f[14]) != 0;
            info.has_late_constraint = p(f[15]) != 0;
            info.initial_backoff_millis = p(f[16]);
            info.backoff_policy = p(f[17]) as i32;
            info.flags = p(f[18]) as i32;
            info.priority = p(f[19]) as i32;
            info.bias = p(f[20]) as i32;
            info.is_persisted = true;
            info.opaque = Self::unhex(f[26]);
            let key = JobKey { uid, namespace: namespace.clone(), job_id: info.id };
            let (rem_e, rem_l, rem_o) = (p(f[23]), p(f[24]), p(f[25]));
            let st = JobStatus {
                info,
                uid,
                source_package: Self::unesc(f[2]),
                source_user: p(f[1]) as i32,
                namespace,
                tag: if f[27] == "-" { None } else { Some(Self::unesc(f[27])) },
                num_failures: p(f[21]) as i32,
                num_abandoned_failures: 0,
                abandoned: false,
                num_system_stops: p(f[22]) as i32,
                earliest_run_elapsed: if rem_e < 0 { NO_EARLIEST_RUNTIME } else { now + rem_e },
                latest_run_elapsed: if rem_l < 0 { NO_LATEST_RUNTIME } else { now + rem_l },
                original_latest_run_elapsed: if rem_o < 0 { NO_LATEST_RUNTIME } else { now + rem_o },
                work: Vec::new(),
                next_work_id: 1,
                delivered_work: Vec::new(),
                triggered_uris: Vec::new(),
                first_trigger: None,
                last_trigger: None,
                last_successful_run_rtc: 0,
            };
            self.jobs.entry(key).or_insert(st);
            n += 1;
        }
        self.pump(now, now_rtc);
        n
    }

    /// `dumpsys jobscheduler` style one-liner per job.
    pub fn dump(&self, now: Ms) -> String {
        let mut s = format!("JobScheduler: {} jobs, {} running\n", self.jobs.len(), self.running.len());
        for (k, j) in &self.jobs {
            s.push_str(&format!(
                "  #{}/{}{} {} earliest={} latest={} failures={} running={}\n",
                uh::format_uid(k.uid),
                k.job_id,
                k.namespace.as_ref().map(|n| format!("@{n}")).unwrap_or_default(),
                j.info.service.class,
                if j.earliest_run_elapsed == NO_EARLIEST_RUNTIME { "none".into() } else { (j.earliest_run_elapsed - now).to_string() },
                if j.latest_run_elapsed == NO_LATEST_RUNTIME { "none".into() } else { (j.latest_run_elapsed - now).to_string() },
                j.num_failures,
                self.is_running(k)
            ));
        }
        s
    }

    /// Source package/user of a job (for `scheduleAsPackage` jobs).
    pub fn job_source(&self, key: &JobKey) -> Option<(String, i32, Option<String>)> {
        self.jobs.get(key).map(|j| (j.source_package.clone(), j.source_user, j.tag.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::ExceptionKind;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct H {
        services: BTreeMap<(String, String), ServiceInfo>,
        perms: BTreeSet<(i32, String)>,
        uij_ok: bool,
    }
    impl PermissionHost for H {
        fn has_permission(&self, uid: i32, _: i32, p: &str) -> bool {
            self.perms.contains(&(uid, p.to_string()))
        }
    }
    impl JobHost for H {
        fn service_info(&self, s: &Component, _: i32) -> Option<ServiceInfo> {
            self.services.get(&(s.package.clone(), s.class.clone())).cloned()
        }
        fn can_schedule_user_initiated_jobs(&self, _: i32, _: &str) -> bool {
            self.uij_ok
        }
    }
    const UID: i32 = 10_100;
    const APP: Caller = Caller::new(UID, 500);
    fn svc() -> Component {
        Component::new("com.app", "com.app.SyncService")
    }
    fn host() -> H {
        let mut h = H::default();
        h.uij_ok = true;
        for cls in ["com.app.SyncService", "com.app.Other", "com.app.Third"] {
            h.services.insert(("com.app".into(), cls.into()), ServiceInfo { uid: UID, permission: Some(PERMISSION_BIND_JOB_SERVICE.into()) });
        }
        h.perms.insert((UID, perm::ACCESS_NETWORK_STATE.into()));
        h.perms.insert((UID, perm::RECEIVE_BOOT_COMPLETED.into()));
        h
    }
    fn core() -> JobSchedulerCore {
        JobSchedulerCore::new(JobConfig::default(), Box::new(MemJobStore::default()))
    }
    fn job(id: i32) -> JobInfo {
        JobInfo::new(id, svc())
    }
    fn key(id: i32) -> JobKey {
        JobKey { uid: UID, namespace: None, job_id: id }
    }
    const RTC0: Ms = 1_700_000_000_000;
    fn sched(c: &mut JobSchedulerCore, h: &H, now: Ms, j: JobInfo) -> i32 {
        c.schedule(h, APP, now, RTC0 + now, None, j).unwrap()
    }
    fn starts(fx: &[JobEffect]) -> Vec<(JobKey, JobParameters)> {
        fx.iter().filter_map(|e| if let JobEffect::StartJob { key, params, .. } = e { Some((key.clone(), params.clone())) } else { None }).collect()
    }
    fn stops(fx: &[JobEffect]) -> Vec<(JobKey, i32)> {
        fx.iter().filter_map(|e| if let JobEffect::StopJob { key, stop_reason, .. } = e { Some((key.clone(), *stop_reason)) } else { None }).collect()
    }
    fn binds(fx: &[JobEffect]) -> Vec<JobKey> {
        fx.iter().filter_map(|e| if let JobEffect::BindJobService { key, .. } = e { Some(key.clone()) } else { None }).collect()
    }
    /// run a job to Executing: connected + start acknowledged
    fn run(c: &mut JobSchedulerCore, now: Ms, id: i32) {
        c.service_connected(now, &key(id));
        c.acknowledge_start(now, RTC0 + now, &key(id), true);
    }

    // ---- scheduling & validation -------------------------------------------------------------------

    #[test]
    fn plain_job_runs_immediately() {
        let h = host();
        let mut c = core();
        assert_eq!(sched(&mut c, &h, 1000, job(1)), RESULT_SUCCESS);
        let fx = c.take_effects();
        assert_eq!(binds(&fx), vec![key(1)]);
        assert!(fx.contains(&JobEffect::JobWakeLock { key: key(1), held: true }));
        c.service_connected(1100, &key(1));
        let fx = c.take_effects();
        let s = starts(&fx);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1.job_id, 1);
        assert!(!s[0].1.override_deadline_expired);
        assert_eq!(s[0].1.stop_reason, 0);
        c.acknowledge_start(1100, RTC0, &key(1), true);
        c.job_finished(2000, RTC0, &key(1), false);
        assert_eq!(c.job_count(), 0);
        let fx = c.take_effects();
        assert!(fx.contains(&JobEffect::UnbindJobService { component: svc() }));
        assert!(fx.contains(&JobEffect::JobWakeLock { key: key(1), held: false }));
    }

    #[test]
    fn unknown_service_is_illegal_argument() {
        let h = host();
        let mut c = core();
        let e = c.schedule(&h, APP, 0, 0, None, JobInfo::new(1, Component::new("com.app", "com.app.Nope"))).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        assert!(e.message.starts_with("Tried to schedule job for non-existent component"));
    }

    #[test]
    fn service_of_another_uid_or_without_bind_permission_is_rejected() {
        let mut h = host();
        let mut c = core();
        h.services.insert(("com.other".into(), "O".into()), ServiceInfo { uid: 10_999, permission: Some(PERMISSION_BIND_JOB_SERVICE.into()) });
        let e = c.schedule(&h, APP, 0, 0, None, JobInfo::new(1, Component::new("com.other", "O"))).unwrap_err();
        assert_eq!(e.message, "uid 10100 cannot schedule job in com.other");
        h.services.insert(("com.app".into(), "Open".into()), ServiceInfo { uid: UID, permission: None });
        let e = c.schedule(&h, APP, 0, 0, None, JobInfo::new(1, Component::new("com.app", "Open"))).unwrap_err();
        assert!(e.message.contains("does not require android.permission.BIND_JOB_SERVICE permission"));
    }

    #[test]
    fn persisted_job_needs_boot_completed_and_network_job_needs_network_state() {
        let mut h = host();
        let mut c = core();
        h.perms.clear();
        let e = c.schedule(&h, APP, 0, 0, None, job(1).set_persisted(true)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalArgument);
        let e = c.schedule(&h, APP, 0, 0, None, job(2).set_required_network_type(NETWORK_TYPE_ANY)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert_eq!(e.message, "android.permission.ACCESS_NETWORK_STATE required for jobs with a connectivity constraint");
    }

    #[test]
    fn namespace_validation() {
        let h = host();
        let mut c = core();
        assert_eq!(c.schedule(&h, APP, 0, 0, Some(""), job(1)).unwrap_err().message, "namespace cannot be empty");
        let long = "x".repeat(1001);
        assert_eq!(c.schedule(&h, APP, 0, 0, Some(&long), job(1)).unwrap_err().message, "namespace cannot be more than 1000 characters");
        assert_eq!(c.schedule(&h, APP, 0, 0, Some("ok"), job(1)), Ok(RESULT_SUCCESS));
    }

    #[test]
    fn reschedule_same_id_replaces_job() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        sched(&mut c, &h, 1, job(1).set_requires_charging(true).set_required_network_type(NETWORK_TYPE_ANY));
        assert_eq!(c.job_count(), 1);
        let j = c.get_pending_job(APP, None, 1).unwrap().unwrap();
        assert_eq!(j.required_network, Some(NETWORK_TYPE_ANY));
    }

    #[test]
    fn namespaces_are_independent() {
        let h = host();
        let mut c = core();
        c.schedule(&h, APP, 0, 0, Some("a"), job(1).set_requires_charging(true)).unwrap();
        c.schedule(&h, APP, 0, 0, Some("b"), job(1).set_requires_charging(true)).unwrap();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        assert_eq!(c.job_count(), 3);
        let all = c.get_all_pending_jobs(APP);
        assert_eq!(all.len(), 3);
        assert_eq!(c.get_all_pending_jobs_in_namespace(APP, Some("a")).unwrap().len(), 1);
        c.cancel_all_in_namespace(APP, 0, 0, Some("a")).unwrap();
        assert_eq!(c.job_count(), 2);
        c.cancel(APP, 0, 0, None, 1).unwrap();
        assert_eq!(c.job_count(), 1);
        c.cancel_all(APP, 0, 0);
        assert_eq!(c.job_count(), 0);
    }

    #[test]
    fn get_pending_job_returns_null_for_other_apps() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        assert!(c.get_pending_job(Caller::new(10_200, 1), None, 1).unwrap().is_none());
        assert!(c.get_pending_job(APP, None, 2).unwrap().is_none());
        assert!(c.get_pending_job(APP, None, 1).unwrap().is_some());
        assert!(c.get_all_pending_jobs(Caller::new(10_200, 1)).is_empty());
    }

    #[test]
    fn distinct_job_limit_150() {
        let h = host();
        let mut c = core();
        for i in 0..=150 {
            assert_eq!(sched(&mut c, &h, 0, job(i).set_requires_charging(true)), RESULT_SUCCESS);
        }
        let e = c.schedule(&h, APP, 0, 0, None, job(1000).set_requires_charging(true)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalState);
        assert_eq!(e.message, "Apps may not schedule more than 150 distinct jobs");
        // rescheduling an existing id still works
        assert_eq!(sched(&mut c, &h, 0, job(5).set_requires_charging(true)), RESULT_SUCCESS);
    }

    #[test]
    fn schedule_as_package_requires_update_device_stats() {
        let mut h = host();
        let mut c = core();
        let e = c.schedule_as_package(&h, APP, 0, 0, None, job(1), Some("com.target"), 0, Some("tag")).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::Security);
        assert!(c.schedule_as_package(&h, APP, 0, 0, None, job(1), None, 0, None).is_err());
        h.perms.insert((UID, perm::UPDATE_DEVICE_STATS.into()));
        assert_eq!(c.schedule_as_package(&h, APP, 0, 0, None, job(1).set_requires_charging(true), Some("com.target"), 0, Some("tag")), Ok(RESULT_SUCCESS));
        assert_eq!(c.job_source(&key(1)), Some(("com.target".to_string(), 0, Some("tag".to_string()))));
    }

    #[test]
    fn invalid_flag_and_bias_rules() {
        let h = host();
        let mut c = core();
        let mut j = job(1);
        j.flags |= FLAG_EXEMPT_FROM_APP_STANDBY;
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j).unwrap_err().message, "Job has invalid flags");
        let mut j = job(2);
        j.bias = 20;
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j).unwrap_err().kind, ExceptionKind::Security);
        let mut j = job(3);
        j.flags |= FLAG_WILL_BE_FOREGROUND;
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j).unwrap_err().kind, ExceptionKind::Security);
    }

    // ---- JobInfo validity ----------------------------------------------------------------------------

    #[test]
    fn periodic_builder_clamps() {
        let j = job(1).set_periodic(60_000);
        assert_eq!(j.interval_millis, MIN_PERIOD_MILLIS);
        // setPeriodic(interval) == setPeriodic(interval, interval): flex is the *requested*
        // interval (60 s) raised to max(5% of the clamped interval, 5 min)
        assert_eq!(j.flex_millis, MIN_FLEX_MILLIS);
        assert_eq!(job(1).set_periodic(2 * MIN_PERIOD_MILLIS).flex_millis, 2 * MIN_PERIOD_MILLIS);
        let j = job(1).set_periodic_flex(MIN_PERIOD_MILLIS, 1_000);
        assert_eq!(j.flex_millis, MIN_FLEX_MILLIS);
        let j = job(1).set_periodic_flex(10 * 60 * 60 * 1000, 1_000);
        assert_eq!(j.flex_millis, 5 * 10 * 60 * 60 * 1000 / 100); // 5% of interval
        assert!(j.has_early_constraint && j.has_late_constraint);
    }

    #[test]
    fn backoff_criteria_min_and_idle_conflict() {
        let j = job(1).set_backoff_criteria(1_000, BACKOFF_POLICY_LINEAR);
        assert_eq!(j.initial_backoff_millis, MIN_BACKOFF_MILLIS);
        let j = job(1).set_requires_device_idle(true).set_backoff_criteria(30_000, BACKOFF_POLICY_LINEAR);
        assert_eq!(j.build_check().unwrap_err().kind, ExceptionKind::IllegalArgument);
        assert!(job(1).set_requires_device_idle(true).build_check().is_ok());
    }

    fn validity(j: JobInfo) -> Result<(), String> {
        j.enforce_validity(&JobCompat::default()).map_err(|e| e.message)
    }

    #[test]
    fn periodic_cannot_have_deadline_latency_or_content_triggers() {
        assert_eq!(validity(job(1).set_periodic(MIN_PERIOD_MILLIS).set_override_deadline(10)).unwrap_err(), "Can't call setOverrideDeadline() on a periodic job.");
        assert_eq!(validity(job(1).set_periodic(MIN_PERIOD_MILLIS).set_minimum_latency(10)).unwrap_err(), "Can't call setMinimumLatency() on a periodic job");
        assert_eq!(validity(job(1).set_periodic(MIN_PERIOD_MILLIS).add_trigger_content_uri("content://a", 0)).unwrap_err(), "Can't call addTriggerContentUri() on a periodic job");
        assert!(validity(job(1).set_periodic(MIN_PERIOD_MILLIS)).is_ok());
    }

    #[test]
    fn persisted_restrictions() {
        assert_eq!(validity(job(1).set_persisted(true).add_trigger_content_uri("content://a", 0)).unwrap_err(), "Can't call addTriggerContentUri() on a persisted job");
        let mut j = job(1).set_persisted(true);
        j.has_clip_data = true;
        assert_eq!(validity(j).unwrap_err(), "Can't call setClipData() on a persisted job");
        let mut j = job(1).set_persisted(true);
        j.has_transient_extras = true;
        assert_eq!(validity(j).unwrap_err(), "Can't call setTransientExtras() on a persisted job");
    }

    #[test]
    fn network_estimate_rules() {
        let mut j = job(1);
        j.network_download_bytes = 10;
        assert_eq!(validity(j).unwrap_err(), "Can't provide estimated network usage without requiring a network");
        let mut j = job(1).set_required_network_type(NETWORK_TYPE_ANY);
        j.network_download_bytes = -5;
        assert_eq!(validity(j).unwrap_err(), "Invalid network download bytes: -5");
        let mut j = job(1).set_required_network_type(NETWORK_TYPE_ANY);
        j.network_download_bytes = 100;
        j.network_upload_bytes = 100;
        j.minimum_network_chunk_bytes = 500;
        assert_eq!(validity(j).unwrap_err(), "Minimum chunk size can't be greater than estimated network usage");
        let mut j = job(1).set_required_network_type(NETWORK_TYPE_ANY);
        j.minimum_network_chunk_bytes = 0;
        assert_eq!(validity(j).unwrap_err(), "Minimum chunk size must be positive");
    }

    #[test]
    fn negative_delay_and_deadline_rejected() {
        assert_eq!(validity(job(1).set_minimum_latency(-1)).unwrap_err(), "Minimum latency is negative: -1");
        assert_eq!(validity(job(1).set_override_deadline(-1)).unwrap_err(), "Override deadline is negative: -1");
    }

    #[test]
    fn short_time_window_with_constraints_is_only_a_warning_because_the_flag_is_off() {
        // aconfig android.app.job.enforce_minimum_time_windows = false in the image
        assert!(validity(job(1).set_requires_charging(true).set_override_deadline(60_000)).is_ok());
        assert!(validity(job(1).set_override_deadline(60_000)).is_ok());
        assert!(validity(job(1).set_requires_charging(true).set_override_deadline(MIN_PERIOD_MILLIS)).is_ok());
        assert!(!FLAG_ENFORCE_MINIMUM_TIME_WINDOWS);
    }

    #[test]
    fn priority_rules() {
        assert_eq!(validity(job(1).set_priority(PRIORITY_MAX)).unwrap_err(), "Only expedited or user-initiated jobs can have max priority");
        assert_eq!(validity(job(1).set_priority(PRIORITY_HIGH).set_periodic(MIN_PERIOD_MILLIS)).unwrap_err(), "Periodic jobs cannot be high priority");
        assert_eq!(validity(job(1).set_priority(PRIORITY_HIGH).set_prefetch(true)).unwrap_err(), "Prefetch jobs cannot be high priority");
        assert_eq!(validity(job(1).set_priority(123)).unwrap_err(), "Invalid priority level provided: 123");
        assert!(validity(job(1).set_priority(PRIORITY_LOW)).is_ok());
    }

    #[test]
    fn expedited_rules() {
        assert!(validity(job(1).set_expedited(true)).is_ok());
        assert_eq!(job(1).set_expedited(true).priority, PRIORITY_MAX);
        assert_eq!(validity(job(1).set_expedited(true).set_minimum_latency(1)).unwrap_err(), "An expedited job cannot have a time delay");
        assert_eq!(validity(job(1).set_expedited(true).set_override_deadline(1)).unwrap_err(), "An expedited job cannot have a deadline");
        assert_eq!(validity(job(1).set_expedited(true).set_requires_charging(true)).unwrap_err(), "An expedited job can only have network and storage-not-low constraints");
        assert!(validity(job(1).set_expedited(true).set_required_network_type(NETWORK_TYPE_ANY).set_requires_storage_not_low(true)).is_ok());
        assert_eq!(validity(job(1).set_expedited(true).set_priority(PRIORITY_DEFAULT)).unwrap_err(), "An expedited job must be high or max priority. Don't use expedited jobs for unimportant tasks.");
        assert_eq!(validity(job(1).set_expedited(true).set_user_initiated(true)).unwrap_err(), "An expedited job cannot be user-initiated");
        assert_eq!(validity(job(1).set_expedited(true).add_trigger_content_uri("content://x", 0)).unwrap_err(), "An expedited job can only have network and storage-not-low constraints".to_string().replace("An expedited job can only have network and storage-not-low constraints", "Can't call addTriggerContentUri() on an expedited job"));
    }

    #[test]
    fn user_initiated_rules() {
        assert_eq!(validity(job(1).set_user_initiated(true)).unwrap_err(), "A user-initiated data transfer job must specify a valid network type");
        assert!(validity(job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY)).is_ok());
        assert_eq!(validity(job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY).set_requires_device_idle(true)).unwrap_err(), "A user-initiated job cannot have a device-idle constraint");
        assert_eq!(validity(job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY).set_periodic(MIN_PERIOD_MILLIS)).unwrap_err(), "A user-initiated job cannot have a time delay");
        assert_eq!(validity(job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY).set_override_deadline(MIN_PERIOD_MILLIS)).unwrap_err(), "A user-initiated job cannot have a deadline");
    }

    #[test]
    fn user_initiated_scheduling_needs_permission_and_state() {
        let mut h = host();
        let mut c = core();
        let j = job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY);
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j.clone()).unwrap_err().kind, ExceptionKind::Security);
        h.perms.insert((UID, perm::RUN_USER_INITIATED_JOBS.into()));
        h.uij_ok = false;
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j.clone()), Ok(RESULT_FAILURE));
        h.uij_ok = true;
        assert_eq!(c.schedule(&h, APP, 0, 0, None, j), Ok(RESULT_SUCCESS));
        assert!(c.can_run_user_initiated_jobs(&h, APP));
    }

    // ---- constraints ---------------------------------------------------------------------------------------

    #[test]
    fn charging_constraint_gates_start() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 1).unwrap(), vec![pending_reason::CONSTRAINT_CHARGING]);
        c.set_charging(100, RTC0, true);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
        assert_eq!(c.get_pending_job_reasons(APP, 100, None, 1).unwrap(), vec![pending_reason::EXECUTING]);
    }

    #[test]
    fn multiple_constraints_all_required() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true).set_required_network_type(NETWORK_TYPE_UNMETERED).set_requires_battery_not_low(true));
        c.set_charging(1, RTC0, true);
        c.set_network(2, RTC0, NetworkState::Metered);
        assert!(binds(&c.take_effects()).is_empty());
        let r = c.get_pending_job_reasons(APP, 2, None, 1).unwrap();
        assert_eq!(r, vec![pending_reason::CONSTRAINT_CONNECTIVITY]);
        c.set_network(3, RTC0, NetworkState::Unmetered);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn battery_not_low_and_storage_not_low() {
        let h = host();
        let mut c = core();
        c.set_battery_not_low(0, RTC0, false);
        c.set_storage_not_low(0, RTC0, false);
        sched(&mut c, &h, 0, job(1).set_requires_battery_not_low(true));
        sched(&mut c, &h, 0, job(2).set_requires_storage_not_low(true));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 1).unwrap(), vec![pending_reason::CONSTRAINT_BATTERY_NOT_LOW]);
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 2).unwrap(), vec![pending_reason::CONSTRAINT_STORAGE_NOT_LOW]);
        c.set_battery_not_low(10, RTC0, true);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
        c.set_storage_not_low(20, RTC0, true);
        assert_eq!(binds(&c.take_effects()), vec![key(2)]);
    }

    #[test]
    fn idle_constraint() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_device_idle(true));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 1).unwrap(), vec![pending_reason::CONSTRAINT_DEVICE_IDLE]);
        c.set_idle(5, RTC0, true);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn network_type_matrix() {
        let cases = [
            (NETWORK_TYPE_ANY, NetworkState::None, false),
            (NETWORK_TYPE_ANY, NetworkState::Metered, true),
            (NETWORK_TYPE_ANY, NetworkState::Unmetered, true),
            (NETWORK_TYPE_UNMETERED, NetworkState::Metered, false),
            (NETWORK_TYPE_UNMETERED, NetworkState::Unmetered, true),
            (NETWORK_TYPE_NOT_ROAMING, NetworkState::Metered, true),
            (NETWORK_TYPE_NOT_ROAMING, NetworkState::None, false),
            (NETWORK_TYPE_CELLULAR, NetworkState::Metered, true),
            (NETWORK_TYPE_CELLULAR, NetworkState::Unmetered, false),
            (NETWORK_TYPE_NONE, NetworkState::None, true),
        ];
        for (ty, st, ok) in cases {
            let h = host();
            let mut c = core();
            c.set_network(0, RTC0, st);
            sched(&mut c, &h, 0, job(1).set_required_network_type(ty));
            assert_eq!(!binds(&c.take_effects()).is_empty(), ok, "type {ty} state {st:?}");
        }
    }

    #[test]
    fn network_capability_matrix_from_the_default_network() {
        let eth = JobNetwork::UNMETERED;
        let unvalidated = JobNetwork { validated: false, ..eth };
        let wifi_metered = JobNetwork { metered: true, ..eth };
        let roaming_cell = JobNetwork { connected: true, validated: true, metered: true, roaming: true, cellular: true };
        let cell = JobNetwork { roaming: false, ..roaming_cell };
        let none = JobNetwork::default();
        let cases = [
            (NETWORK_TYPE_ANY, none, false),
            (NETWORK_TYPE_ANY, unvalidated, false), // a captive / broken network does not run network jobs
            (NETWORK_TYPE_ANY, eth, true),
            (NETWORK_TYPE_ANY, roaming_cell, true),
            (NETWORK_TYPE_UNMETERED, eth, true),
            (NETWORK_TYPE_UNMETERED, wifi_metered, false),
            (NETWORK_TYPE_UNMETERED, cell, false),
            (NETWORK_TYPE_NOT_ROAMING, eth, true),
            (NETWORK_TYPE_NOT_ROAMING, cell, true),
            (NETWORK_TYPE_NOT_ROAMING, roaming_cell, false),
            (NETWORK_TYPE_CELLULAR, eth, false),
            (NETWORK_TYPE_CELLULAR, cell, true),
            (NETWORK_TYPE_CELLULAR, unvalidated, false),
            (NETWORK_TYPE_NONE, none, true),
        ];
        for (ty, n, ok) in cases {
            let h = host();
            let mut c = core();
            c.set_network_caps(0, RTC0, n);
            sched(&mut c, &h, 0, job(1).set_required_network_type(ty));
            assert_eq!(!binds(&c.take_effects()).is_empty(), ok, "type {ty} network {n:?}");
        }
    }

    #[test]
    fn a_constrained_job_waits_for_validation_then_runs_and_stops_when_the_network_goes() {
        // what F-Droid's RepoUpdateWorker (NETWORK_TYPE_CONNECTED/UNMETERED via WorkManager) sees as the NIC comes up
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(7).set_required_network_type(NETWORK_TYPE_ANY));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 7).unwrap(), vec![pending_reason::CONSTRAINT_CONNECTIVITY]);
        // the link is up but the connectivity probe has not passed
        c.set_network_caps(10, RTC0, JobNetwork { validated: false, ..JobNetwork::UNMETERED });
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 10, None, 7).unwrap(), vec![pending_reason::CONSTRAINT_CONNECTIVITY]);
        // validated: the job starts
        c.set_network_caps(20, RTC0, JobNetwork::UNMETERED);
        assert_eq!(binds(&c.take_effects()), vec![key(7)]);
        run(&mut c, 30, 7);
        c.take_effects();
        // the network disappears while the job runs
        c.set_network_caps(40, RTC0, JobNetwork::default());
        assert_eq!(stops(&c.take_effects()), vec![(key(7), stop_reason::CONSTRAINT_CONNECTIVITY)]);
    }

    #[test]
    fn losing_a_constraint_stops_the_running_job_and_it_restarts_without_penalty() {
        let h = host();
        let mut c = core();
        c.set_network(0, RTC0, NetworkState::Unmetered);
        sched(&mut c, &h, 0, job(1).set_required_network_type(NETWORK_TYPE_UNMETERED));
        run(&mut c, 10, 1);
        c.take_effects();
        c.set_network(1000, RTC0, NetworkState::Metered);
        let fx = c.take_effects();
        assert_eq!(stops(&fx), vec![(key(1), stop_reason::CONSTRAINT_CONNECTIVITY)]);
        // the app acknowledges and wants a reschedule
        c.acknowledge_stop(1100, RTC0, &key(1), true);
        assert_eq!(c.num_failures(&key(1)), Some(0));
        assert_eq!(c.running_count(), 0);
        c.take_effects();
        c.set_network(2000, RTC0, NetworkState::Unmetered);
        // first two system stops carry no backoff
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn system_stops_back_off_every_third_time() {
        let h = host();
        let mut c = core();
        c.set_charging(0, RTC0, true);
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        let mut t = 100;
        for round in 1..=3 {
            run(&mut c, t, 1);
            c.set_charging(t + 1, RTC0, false);
            c.acknowledge_stop(t + 2, RTC0, &key(1), true);
            c.take_effects();
            c.set_charging(t + 3, RTC0, true);
            let b = binds(&c.take_effects());
            if round < 3 {
                assert_eq!(b, vec![key(1)], "round {round}");
            } else {
                // third system stop: 3/3 = one backoff attempt => 30 s delay
                assert!(b.is_empty());
                let (e, _) = c.run_window(&key(1)).unwrap();
                assert_eq!(e, t + 2 + 30_000);
            }
            t += 10;
        }
    }

    #[test]
    fn deadline_overrides_unsatisfied_constraints() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true).set_override_deadline(MIN_PERIOD_MILLIS));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.next_tick(), Some(MIN_PERIOD_MILLIS));
        c.tick(MIN_PERIOD_MILLIS - 1, RTC0);
        assert!(binds(&c.take_effects()).is_empty());
        c.tick(MIN_PERIOD_MILLIS, RTC0);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
        c.service_connected(MIN_PERIOD_MILLIS, &key(1));
        let s = starts(&c.take_effects());
        assert!(s[0].1.override_deadline_expired);
    }

    #[test]
    fn minimum_latency_delays_start() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 1000, job(1).set_minimum_latency(60_000));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 1000, None, 1).unwrap(), vec![pending_reason::CONSTRAINT_MINIMUM_LATENCY]);
        assert_eq!(c.next_tick(), Some(61_000));
        c.tick(60_999, RTC0);
        assert!(binds(&c.take_effects()).is_empty());
        c.tick(61_000, RTC0);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn deadline_running_job_is_not_stopped_when_constraints_drop() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true).set_override_deadline(MIN_PERIOD_MILLIS));
        c.tick(MIN_PERIOD_MILLIS, RTC0);
        run(&mut c, MIN_PERIOD_MILLIS, 1);
        c.take_effects();
        c.set_charging(MIN_PERIOD_MILLIS + 5, RTC0, true);
        c.set_charging(MIN_PERIOD_MILLIS + 6, RTC0, false);
        assert!(stops(&c.take_effects()).is_empty());
    }

    // ---- content triggers -------------------------------------------------------------------------------

    #[test]
    fn content_trigger_waits_for_update_delay() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).add_trigger_content_uri("content://media/external", 0));
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 1).unwrap(), vec![pending_reason::CONSTRAINT_CONTENT_TRIGGER]);
        c.content_changed(1_000, RTC0, "content://media/external");
        assert!(binds(&c.take_effects()).is_empty());
        assert_eq!(c.next_tick(), Some(11_000));
        c.tick(10_999, RTC0);
        assert!(binds(&c.take_effects()).is_empty());
        c.tick(11_000, RTC0);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
        c.service_connected(11_000, &key(1));
        let s = starts(&c.take_effects());
        assert_eq!(s[0].1.triggered_content_uris, vec!["content://media/external".to_string()]);
    }

    #[test]
    fn content_trigger_max_delay_caps_waiting() {
        let h = host();
        let mut c = core();
        let mut j = job(1).add_trigger_content_uri("content://a", 0);
        j.trigger_content_update_delay = 5_000;
        j.trigger_content_max_delay = 12_000;
        sched(&mut c, &h, 0, j);
        for t in [1_000, 4_000, 8_000, 11_000] {
            c.content_changed(t, RTC0, "content://a");
        }
        c.tick(12_999, RTC0);
        assert!(binds(&c.take_effects()).is_empty());
        c.tick(13_000, RTC0); // first change (1000) + max delay (12000)
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn content_trigger_descendants_flag() {
        let h = host();
        let mut c = core();
        let mut a = job(1).add_trigger_content_uri("content://media/images", 0);
        a.trigger_content_update_delay = 500;
        let mut b = job(2).add_trigger_content_uri("content://media/images", TRIGGER_FLAG_NOTIFY_FOR_DESCENDANTS);
        b.trigger_content_update_delay = 500;
        sched(&mut c, &h, 0, a);
        sched(&mut c, &h, 0, b);
        c.content_changed(0, RTC0, "content://media/images/42");
        c.tick(500, RTC0);
        assert_eq!(binds(&c.take_effects()), vec![key(2)]);
        // exact match triggers job 1
        c.content_changed(600, RTC0, "content://media/images");
        c.tick(1100, RTC0);
        assert!(binds(&c.take_effects()).contains(&key(1)));
    }

    // ---- periodic -----------------------------------------------------------------------------------------

    #[test]
    fn periodic_window_and_reschedule_after_success() {
        let h = host();
        let mut c = core();
        let p = 60 * 60 * 1000;
        sched(&mut c, &h, 0, job(1).set_periodic_flex(p, 15 * 60_000));
        let (e, l) = c.run_window(&key(1)).unwrap();
        assert_eq!((e, l), (p - 15 * 60_000, p));
        assert!(binds(&c.take_effects()).is_empty());
        c.tick(e, RTC0);
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
        run(&mut c, e + 1_000, 1);
        c.job_finished(e + 5_000, RTC0 + e, &key(1), false);
        // still scheduled: next window is one period later (latest = old latest + period)
        assert_eq!(c.job_count(), 1);
        let (e2, l2) = c.run_window(&key(1)).unwrap();
        assert_eq!(l2, 2 * p);
        // finished well before the deadline (diff = l - now >= period/6) => no buffer
        assert_eq!(e2, 2 * p - 15 * 60_000);
    }

    #[test]
    fn periodic_with_flex_equal_to_period_is_eligible_immediately() {
        // Android: the window [latest - flex, latest] is the whole period, so the first run
        // may happen right after scheduling.
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 1_000, job(1).set_periodic(60 * 60 * 1000));
        assert_eq!(binds(&c.take_effects()), vec![key(1)]);
    }

    #[test]
    fn periodic_ran_late_skips_windows() {
        let h = host();
        let mut c = core();
        let p = 60 * 60 * 1000;
        sched(&mut c, &h, 1_000, job(1).set_periodic_flex(p, p / 4));
        let latest = p + 1_000;
        // device was off for 2.5 periods
        let t = latest + 5 * p / 2;
        c.tick(t, RTC0);
        run(&mut c, t, 1);
        c.job_finished(t + 100, RTC0, &key(1), false);
        let (e, l) = c.run_window(&key(1)).unwrap();
        // diff = 2.5p + 100: numSkippedWindows = 2 + 1 = 3 => latest = latest + 3p
        assert_eq!(l, latest + 3 * p);
        assert_eq!(e, l - p / 4);
    }

    #[test]
    fn periodic_ran_close_to_the_deadline_buffers_the_next_window() {
        let h = host();
        let mut c = core();
        let p = 60 * 60 * 1000;
        sched(&mut c, &h, 1_000, job(1).set_periodic_flex(p, p / 2));
        let latest = p + 1_000;
        let t = latest - 60_000; // finishes one minute before the deadline (diff < period/6)
        c.tick(t, RTC0);
        run(&mut c, t, 1);
        c.job_finished(t, RTC0, &key(1), false);
        let (e, l) = c.run_window(&key(1)).unwrap();
        assert_eq!(l, latest + p);
        // rescheduleBuffer = min(30 min, period/6 - diff) = 10 min - 1 min = 9 min
        let buffer = (p / 6 - 60_000).min(30 * 60_000);
        assert_eq!(e, l - (p / 2).min(p - buffer));
    }

    #[test]
    fn periodic_failure_backs_off_without_losing_the_job() {
        let h = host();
        let mut c = core();
        let p = 60 * 60 * 1000;
        sched(&mut c, &h, 1_000, job(1).set_periodic_flex(p, p / 4));
        let latest = p + 1_000;
        c.tick(latest, RTC0);
        run(&mut c, latest, 1);
        c.job_finished(latest + 10, RTC0, &key(1), true); // retry
        assert_eq!(c.num_failures(&key(1)), Some(1));
        let (e, l) = c.run_window(&key(1)).unwrap();
        assert_eq!(e, latest + 10 + 30_000);
        assert_eq!(l, NO_LATEST_RUNTIME);
        // after a successful retry the periodic cadence resumes with a clean failure count
        c.tick(e, RTC0);
        run(&mut c, e, 1);
        c.job_finished(e + 5, RTC0, &key(1), false);
        assert_eq!(c.num_failures(&key(1)), Some(0));
        let (_, l2) = c.run_window(&key(1)).unwrap();
        assert!(l2 > e && l2 != NO_LATEST_RUNTIME);
    }

    // ---- backoff -------------------------------------------------------------------------------------------

    #[test]
    fn exponential_backoff_doubles_and_caps() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_backoff_criteria(30_000, BACKOFF_POLICY_EXPONENTIAL));
        let mut t = 10;
        let mut expect = 30_000;
        for attempt in 1..=14 {
            run(&mut c, t, 1);
            c.job_finished(t + 1, RTC0, &key(1), true);
            let (e, _) = c.run_window(&key(1)).unwrap();
            let delay = (30_000i64 * (1i64 << (attempt - 1))).min(MAX_BACKOFF_DELAY_MILLIS);
            assert_eq!(e - (t + 1), delay, "attempt {attempt}");
            let _ = expect;
            expect *= 2;
            t = e + 1;
            c.tick(t, RTC0);
        }
        // finally capped at five hours
        let (e, _) = c.run_window(&key(1)).unwrap();
        assert!(e > 0);
    }

    #[test]
    fn linear_backoff() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_backoff_criteria(20_000, BACKOFF_POLICY_LINEAR));
        let mut t = 10;
        for attempt in 1..=4i64 {
            run(&mut c, t, 1);
            c.job_finished(t + 1, RTC0, &key(1), true);
            let (e, _) = c.run_window(&key(1)).unwrap();
            assert_eq!(e - (t + 1), 20_000 * attempt);
            t = e + 1;
            c.tick(t, RTC0);
        }
    }

    #[test]
    fn successful_finish_without_reschedule_removes_job() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        run(&mut c, 10, 1);
        c.job_finished(20, RTC0, &key(1), false);
        assert_eq!(c.job_count(), 0);
        assert!(c.get_pending_job(APP, None, 1).unwrap().is_none());
        // finishing something that is not running is a no-op
        c.job_finished(30, RTC0, &key(1), true);
    }

    #[test]
    fn start_returning_false_finishes_the_job() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        c.service_connected(1, &key(1));
        c.acknowledge_start(2, RTC0, &key(1), false);
        assert_eq!(c.job_count(), 0);
        assert_eq!(c.running_count(), 0);
    }

    // ---- cancel / stop --------------------------------------------------------------------------------------

    #[test]
    fn cancel_running_job_sends_stop_with_cancelled_by_app() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        run(&mut c, 10, 1);
        c.take_effects();
        c.cancel(APP, 20, RTC0, None, 1).unwrap();
        assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::CANCELLED_BY_APP)]);
        assert_eq!(c.job_count(), 0);
        // ack does not resurrect it even when the app asks for a reschedule
        c.acknowledge_stop(30, RTC0, &key(1), true);
        assert_eq!(c.job_count(), 0);
        assert_eq!(c.running_count(), 0);
    }

    #[test]
    fn cancel_while_binding_just_unbinds() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        c.take_effects();
        c.cancel(APP, 5, RTC0, None, 1).unwrap();
        let fx = c.take_effects();
        assert!(fx.contains(&JobEffect::UnbindJobService { component: svc() }));
        assert!(stops(&fx).is_empty());
        assert_eq!(c.running_count(), 0);
    }

    #[test]
    fn cancel_unknown_job_and_double_cancel_are_noops() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        c.cancel(APP, 0, 0, None, 99).unwrap();
        c.cancel(APP, 0, 0, None, 1).unwrap();
        c.cancel(APP, 0, 0, None, 1).unwrap();
        assert_eq!(c.job_count(), 0);
    }

    #[test]
    fn replacing_a_running_job_stops_the_old_one() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        run(&mut c, 10, 1);
        c.take_effects();
        sched(&mut c, &h, 20, job(1).set_requires_charging(true));
        let fx = c.take_effects();
        assert_eq!(stops(&fx), vec![(key(1), stop_reason::CANCELLED_BY_APP)]);
        assert_eq!(c.job_count(), 1);
    }

    #[test]
    fn cancel_all_for_uid_on_package_removal() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        sched(&mut c, &h, 0, job(2).set_requires_charging(true));
        c.cancel_jobs_for_uid(1, RTC0, UID);
        assert_eq!(c.job_count(), 0);
    }

    // ---- timeouts ---------------------------------------------------------------------------------------------

    #[test]
    fn regular_job_times_out_after_ten_minutes() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        run(&mut c, 100, 1);
        c.take_effects();
        c.tick(100 + 10 * 60_000 - 1, RTC0);
        assert!(stops(&c.take_effects()).is_empty());
        assert_eq!(c.next_tick(), Some(100 + 10 * 60_000));
        c.tick(100 + 10 * 60_000, RTC0);
        assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::TIMEOUT)]);
        // app answers: job rescheduled with backoff (a timeout counts as a failure)
        c.acknowledge_stop(100 + 10 * 60_000 + 10, RTC0, &key(1), true);
        assert_eq!(c.num_failures(&key(1)), Some(1));
        let (e, _) = c.run_window(&key(1)).unwrap();
        assert_eq!(e, 100 + 10 * 60_000 + 10 + 30_000);
    }

    #[test]
    fn expedited_job_times_out_after_three_minutes() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_expedited(true));
        run(&mut c, 0, 1);
        c.take_effects();
        c.tick(3 * 60_000, RTC0);
        assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::TIMEOUT)]);
    }

    #[test]
    fn user_initiated_job_has_six_hours() {
        let mut h = host();
        h.perms.insert((UID, perm::RUN_USER_INITIATED_JOBS.into()));
        let mut c = core();
        c.set_network(0, RTC0, NetworkState::Unmetered);
        sched(&mut c, &h, 0, job(1).set_user_initiated(true).set_required_network_type(NETWORK_TYPE_ANY));
        run(&mut c, 0, 1);
        c.take_effects();
        c.tick(6 * 3_600_000 - 1, RTC0);
        assert!(stops(&c.take_effects()).is_empty());
        c.tick(6 * 3_600_000, RTC0);
        assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::TIMEOUT)]);
    }

    #[test]
    fn binding_timeout_reschedules_with_backoff() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        c.take_effects();
        c.tick(17_999, RTC0);
        assert_eq!(c.running_count(), 1);
        c.tick(18_000, RTC0);
        assert_eq!(c.running_count(), 0);
        assert_eq!(c.num_failures(&key(1)), Some(1));
        assert!(c.take_effects().contains(&JobEffect::UnbindJobService { component: svc() }));
    }

    #[test]
    fn start_ack_timeout() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        c.service_connected(100, &key(1));
        c.tick(100 + 7_999, RTC0);
        assert_eq!(c.running_count(), 1);
        c.tick(100 + 8_000, RTC0);
        assert_eq!(c.running_count(), 0);
        assert_eq!(c.num_failures(&key(1)), Some(1));
    }

    #[test]
    fn stop_ack_timeout_reschedules() {
        let h = host();
        let mut c = core();
        c.set_charging(0, RTC0, true);
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        run(&mut c, 10, 1);
        c.set_charging(20, RTC0, false);
        c.take_effects();
        c.tick(20 + 8_000, RTC0);
        assert_eq!(c.running_count(), 0);
        assert_eq!(c.num_failures(&key(1)), Some(1)); // ANR counts as a failure
    }

    // ---- concurrency ---------------------------------------------------------------------------------------------

    #[test]
    fn concurrency_limit_and_priority_order() {
        let h = host();
        let mut cfg = JobConfig::default();
        cfg.max_concurrent_jobs = 2;
        let mut c = JobSchedulerCore::new(cfg, Box::new(MemJobStore::default()));
        c.set_charging(0, RTC0, false);
        for id in 1..=4 {
            sched(&mut c, &h, 0, job(id).set_requires_charging(true).set_priority(if id == 3 { PRIORITY_HIGH } else { PRIORITY_DEFAULT }));
        }
        c.take_effects();
        c.set_charging(10, RTC0, true);
        let b = binds(&c.take_effects());
        assert_eq!(b.len(), 2);
        assert_eq!(b[0], key(3)); // high priority first
        assert_eq!(c.running_count(), 2);
        run(&mut c, 20, 3);
        c.job_finished(30, RTC0, &key(3), false);
        let b = binds(&c.take_effects());
        assert_eq!(b.len(), 1);
        assert_eq!(c.running_count(), 2);
    }

    #[test]
    fn two_jobs_of_one_service_share_the_binding() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        sched(&mut c, &h, 0, job(2));
        run(&mut c, 1, 1);
        run(&mut c, 1, 2);
        c.take_effects();
        c.job_finished(5, RTC0, &key(1), false);
        assert!(!c.take_effects().iter().any(|e| matches!(e, JobEffect::UnbindJobService { .. })));
        c.job_finished(6, RTC0, &key(2), false);
        assert!(c.take_effects().contains(&JobEffect::UnbindJobService { component: svc() }));
    }

    // ---- work items --------------------------------------------------------------------------------------------------

    #[test]
    fn enqueue_adds_work_items_to_an_existing_identical_job() {
        let h = host();
        let mut c = core();
        let j = job(1).set_requires_charging(true);
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, j.clone(), Some(100)), Ok(RESULT_SUCCESS));
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, j.clone(), Some(101)), Ok(RESULT_SUCCESS));
        assert_eq!(c.job_count(), 1);
        assert_eq!(c.dequeue_work(&key(1)), Some((1, 100)));
        assert_eq!(c.dequeue_work(&key(1)), Some((2, 101)));
        assert_eq!(c.dequeue_work(&key(1)), None);
        // both were delivered: both are active until completed once (JobStatus.completeWorkLocked)
        assert!(c.complete_work(&key(1), 1));
        assert!(c.complete_work(&key(1), 2));
        assert!(!c.complete_work(&key(1), 2), "completed twice");
        assert!(!c.complete_work(&key(1), 99), "never delivered");
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, j, None).unwrap_err().kind, ExceptionKind::NullPointer);
    }

    #[test]
    fn callback_work_semantics_follow_job_service_context() {
        let h = host();
        let mut c = core();
        let j = job(1);
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, j.clone(), Some(100)), Ok(RESULT_SUCCESS));
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, j, Some(101)), Ok(RESULT_SUCCESS));
        // not running yet: dequeue answers null, complete answers true (the assertCallerLocked escape)
        assert_eq!(c.callback_dequeue_work(1, RTC0, &key(9)), None);
        assert!(c.callback_complete_work(&key(9), 7));
        c.take_effects();
        run(&mut c, 2, 1);
        assert_eq!(c.callback_dequeue_work(3, RTC0, &key(1)), Some((1, 100)));
        // an unknown work id is NOT active: false makes JobParameters.completeWork throw "Given work is not active"
        assert!(!c.callback_complete_work(&key(1), 42));
        assert!(c.callback_complete_work(&key(1), 1));
        assert!(!c.callback_complete_work(&key(1), 1), "already completed");
        assert_eq!(c.callback_dequeue_work(4, RTC0, &key(1)), Some((2, 101)));
        // nothing pending but item 2 still executing: null and the job keeps running
        assert_eq!(c.callback_dequeue_work(5, RTC0, &key(1)), None);
        assert!(c.is_running(&key(1)));
        assert!(c.callback_complete_work(&key(1), 2));
        // last work dequeued with nothing executing: the job finishes by itself
        assert_eq!(c.callback_dequeue_work(6, RTC0, &key(1)), None);
        assert!(!c.is_running(&key(1)));
        assert_eq!(c.job_count(), 0);
    }

    #[test]
    fn executing_work_is_requeued_when_the_job_is_rescheduled() {
        let h = host();
        let mut c = core();
        assert_eq!(c.enqueue(&h, APP, 0, 0, None, job(1), Some(100)), Ok(RESULT_SUCCESS));
        c.enqueue(&h, APP, 0, 0, None, job(1), Some(101)).unwrap();
        run(&mut c, 2, 1);
        assert_eq!(c.callback_dequeue_work(3, RTC0, &key(1)), Some((1, 100)));
        c.job_finished(4, RTC0, &key(1), true);
        // rescheduled: item 100 (was executing) comes back first
        assert_eq!(c.dequeue_work(&key(1)), Some((2, 100)));
        assert_eq!(c.dequeue_work(&key(1)), Some((3, 101)));
    }

    // ---- persistence ----------------------------------------------------------------------------------------------------

    #[test]
    fn persisted_jobs_survive_a_restart() {
        let h = host();
        let mut c = JobSchedulerCore::new(JobConfig::default(), Box::new(MemJobStore::default()));
        let mut j = job(7).set_persisted(true).set_required_network_type(NETWORK_TYPE_UNMETERED).set_requires_charging(true).set_minimum_latency(60_000).set_backoff_criteria(40_000, BACKOFF_POLICY_LINEAR);
        j.opaque = vec![1, 2, 3, 0xff];
        c.schedule(&h, APP, 1_000, RTC0 + 1_000, Some("ns\twith tab"), j).unwrap();
        assert!(c.take_effects().contains(&JobEffect::PersistJobs));
        // a non-persisted job is not written
        sched(&mut c, &h, 1_000, job(8).set_requires_charging(true));
        c.take_effects();
        let data = c.store().read().unwrap();
        assert_eq!(data.lines().count(), 2);
        // "reboot": new core, elapsed clock restarted; 30 s of the latency are left
        let mut store2 = MemJobStore::default();
        store2.data = Some(data);
        let mut c2 = JobSchedulerCore::new(JobConfig::default(), Box::new(store2));
        assert_eq!(c2.restore(5_000, RTC0 + 100_000), 1);
        let k = JobKey { uid: UID, namespace: Some("ns\twith tab".into()), job_id: 7 };
        let got = c2.get_pending_job(APP, Some("ns\twith tab"), 7).unwrap().unwrap();
        assert!(got.is_persisted);
        assert_eq!(got.required_network, Some(NETWORK_TYPE_UNMETERED));
        assert!(got.requires_charging);
        assert_eq!(got.initial_backoff_millis, 40_000);
        assert_eq!(got.backoff_policy, BACKOFF_POLICY_LINEAR);
        assert_eq!(got.opaque, vec![1, 2, 3, 0xff]);
        assert_eq!(c2.run_window(&k).unwrap().0, 5_000 + 60_000);
        assert!(c2.get_pending_job(APP, None, 8).unwrap().is_none());
    }

    #[test]
    fn cancel_updates_the_store() {
        let h = host();
        let mut c = core();
        c.schedule(&h, APP, 0, RTC0, None, job(1).set_persisted(true).set_requires_charging(true)).unwrap();
        assert_eq!(c.store().read().unwrap().lines().count(), 2);
        c.cancel(APP, 5, RTC0, None, 1).unwrap();
        assert_eq!(c.store().read().unwrap().lines().count(), 1);
    }

    #[test]
    fn restore_with_no_data_is_zero() {
        let mut c = core();
        assert_eq!(c.restore(0, 0), 0);
    }

    #[test]
    fn dump_lists_jobs() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        let d = c.dump(0);
        assert!(d.contains("1 jobs"));
        assert!(d.contains("u0a100/1"));
    }

    #[test]
    fn app_start_mode_disabled_fails_schedule() {
        struct D(H);
        impl PermissionHost for D {
            fn has_permission(&self, u: i32, p: i32, s: &str) -> bool {
                self.0.has_permission(u, p, s)
            }
        }
        impl JobHost for D {
            fn service_info(&self, s: &Component, u: i32) -> Option<ServiceInfo> {
                self.0.service_info(s, u)
            }
            fn is_app_start_mode_disabled(&self, _: i32, _: &str) -> bool {
                true
            }
        }
        let mut c = core();
        assert_eq!(c.schedule(&D(host()), APP, 0, 0, None, job(1)), Ok(RESULT_FAILURE));
    }

    #[test]
    fn pending_reason_invalid_id() {
        let c = core();
        assert_eq!(c.get_pending_job_reasons(APP, 0, None, 5).unwrap(), vec![pending_reason::INVALID_JOB_ID]);
    }

    #[test]
    fn get_started_jobs_lists_running() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1));
        sched(&mut c, &h, 0, job(2).set_requires_charging(true));
        assert_eq!(c.get_started_jobs().len(), 1);
    }

    #[test]
    fn schedule_tick_effect_follows_earliest_event() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_minimum_latency(100_000));
        sched(&mut c, &h, 0, job(2).set_minimum_latency(50_000));
        let last = c.take_effects().into_iter().rev().find_map(|e| if let JobEffect::ScheduleTick { at } = e { Some(at) } else { None });
        assert_eq!(last, Some(Some(50_000)));
    }

    // ---- fuzz ---------------------------------------------------------------------------------------------------

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn fuzz_invariants_hold_under_random_constraint_flapping() {
        for seed in 1..=40u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
            let h = host();
            let mut cfg = JobConfig::default();
            cfg.max_concurrent_jobs = 3;
            let mut c = JobSchedulerCore::new(cfg, Box::new(MemJobStore::default()));
            let mut now: Ms = 1_000;
            // per-key: number of outstanding wake locks (must never exceed 1 or go negative)
            let mut held: BTreeMap<JobKey, i32> = BTreeMap::new();
            let mut started: BTreeSet<JobKey> = BTreeSet::new();
            for _ in 0..400 {
                match rng.below(12) {
                    0 | 1 => {
                        let id = 1 + rng.below(6) as i32;
                        let mut j = job(id);
                        if rng.below(2) == 0 {
                            j = j.set_requires_charging(true);
                        }
                        if rng.below(2) == 0 {
                            j = j.set_required_network_type(NETWORK_TYPE_UNMETERED);
                        }
                        if rng.below(3) == 0 {
                            j = j.set_minimum_latency(rng.below(60_000) as i64);
                        }
                        let _ = c.schedule(&h, APP, now, RTC0 + now, None, j);
                    }
                    2 => {
                        let _ = c.cancel(APP, now, RTC0 + now, None, 1 + rng.below(6) as i32);
                    }
                    3 => c.set_charging(now, RTC0 + now, rng.below(2) == 0),
                    4 => c.set_network(now, RTC0 + now, [NetworkState::None, NetworkState::Metered, NetworkState::Unmetered][rng.below(3) as usize]),
                    5 => {
                        now += rng.below(40_000) as i64;
                        c.tick(now, RTC0 + now);
                    }
                    6 => {
                        let id = 1 + rng.below(6) as i32;
                        c.service_connected(now, &key(id));
                    }
                    7 => {
                        let id = 1 + rng.below(6) as i32;
                        c.acknowledge_start(now, RTC0 + now, &key(id), rng.below(5) != 0);
                    }
                    8 => {
                        let id = 1 + rng.below(6) as i32;
                        c.job_finished(now, RTC0 + now, &key(id), rng.below(2) == 0);
                    }
                    9 => {
                        let id = 1 + rng.below(6) as i32;
                        c.acknowledge_stop(now, RTC0 + now, &key(id), rng.below(2) == 0);
                    }
                    _ => {
                        now += rng.below(700_000) as i64;
                        c.tick(now, RTC0 + now);
                    }
                }
                for e in c.take_effects() {
                    match e {
                        JobEffect::JobWakeLock { key, held: true } => {
                            let n = held.entry(key.clone()).or_insert(0);
                            *n += 1;
                            assert!(*n <= 1, "seed {seed}: job {key:?} started twice concurrently");
                        }
                        JobEffect::JobWakeLock { key, held: false } => {
                            let n = held.entry(key.clone()).or_insert(0);
                            *n -= 1;
                            assert!(*n >= 0, "seed {seed}: wake lock released twice for {key:?}");
                        }
                        JobEffect::StartJob { key, .. } => {
                            assert!(held.get(&key).copied().unwrap_or(0) == 1, "seed {seed}: StartJob for a job that is not running");
                            started.insert(key);
                        }
                        _ => {}
                    }
                }
                assert!(c.running_count() <= 3, "seed {seed}: concurrency limit exceeded");
                let live_held: i32 = held.values().sum();
                assert_eq!(live_held as usize, c.running_count(), "seed {seed}: held wake locks != running jobs");
                assert!(c.job_count() <= 6);
            }
        }
    }

    // ---- shipped aconfig flags ----------------------------------------------------------------------------------

    #[test]
    fn abandoned_job_timeout_is_reported_as_abandoned_and_backs_off_aggressively() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_backoff_criteria(30_000, BACKOFF_POLICY_LINEAR));
        let mut t = 0;
        for round in 1..=5i32 {
            run(&mut c, t, 1);
            c.handle_abandoned_job(&key(1));
            c.take_effects();
            c.tick(t + 10 * 60_000, RTC0);
            assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::TIMEOUT_ABANDONED)]);
            c.acknowledge_stop(t + 10 * 60_000 + 1, RTC0, &key(1), true);
            assert_eq!(c.num_abandoned_failures(&key(1)), Some(round));
            assert_eq!(c.num_failures(&key(1)), Some(round));
            let (e, _) = c.run_window(&key(1)).unwrap();
            let delay = e - (t + 10 * 60_000 + 1);
            if round <= 3 {
                assert_eq!(delay, 30_000 * round as i64, "linear while <= 3 abandoned timeouts (round {round})");
            } else {
                // more than 3 abandoned failures: forced exponential
                assert_eq!(delay, (30_000i64 << (round - 1)).min(MAX_BACKOFF_DELAY_MILLIS), "round {round}");
            }
            t = e;
            c.tick(t, RTC0);
        }
    }

    #[test]
    fn abandoned_flag_only_applies_to_running_jobs_and_normal_timeouts_are_unchanged() {
        let h = host();
        let mut c = core();
        sched(&mut c, &h, 0, job(1).set_requires_charging(true));
        c.handle_abandoned_job(&key(1)); // not running: ignored
        c.set_charging(1, RTC0, true);
        run(&mut c, 1, 1);
        c.take_effects();
        c.tick(1 + 10 * 60_000, RTC0);
        assert_eq!(stops(&c.take_effects()), vec![(key(1), stop_reason::TIMEOUT)]);
        c.acknowledge_stop(1 + 10 * 60_000, RTC0, &key(1), true);
        assert_eq!(c.num_abandoned_failures(&key(1)), Some(0));
    }

    #[test]
    fn persisted_schedule_api_quota_is_250_per_minute() {
        let mut h = host();
        let mut c = core();
        for i in 0..250 {
            c.schedule(&h, APP, 1_000 + i, RTC0, None, job(1 + (i % 3) as i32).set_persisted(true).set_requires_charging(true)).unwrap();
        }
        assert!(!c.take_effects().iter().any(|e| matches!(e, JobEffect::RestrictApp { .. })));
        // 251st within the minute: the app is restricted but (non-debuggable app, RETURN_FAILURE_RESULT=false) the call succeeds
        assert_eq!(c.schedule(&h, APP, 1_300, RTC0, None, job(1).set_persisted(true).set_requires_charging(true)), Ok(RESULT_SUCCESS));
        assert!(c.take_effects().contains(&JobEffect::RestrictApp { package: "com.app".into(), user_id: 0 }));
        // non-persisted schedules do not count
        assert_eq!(c.schedule(&h, APP, 1_400, RTC0, None, job(9).set_requires_charging(true)), Ok(RESULT_SUCCESS));
        assert!(!c.take_effects().iter().any(|e| matches!(e, JobEffect::RestrictApp { .. })));
        // after the window the quota recovers
        c.schedule(&h, APP, 100_000, RTC0, None, job(1).set_persisted(true).set_requires_charging(true)).unwrap();
        assert!(!c.take_effects().iter().any(|e| matches!(e, JobEffect::RestrictApp { .. })));
        // debuggable apps get the LimitExceededException (IllegalStateException)
        struct D(H);
        impl PermissionHost for D {
            fn has_permission(&self, u: i32, p: i32, s: &str) -> bool {
                self.0.has_permission(u, p, s)
            }
        }
        impl JobHost for D {
            fn service_info(&self, s: &Component, u: i32) -> Option<ServiceInfo> {
                self.0.service_info(s, u)
            }
            fn is_debuggable(&self, _: &str, _: i32) -> bool {
                true
            }
        }
        h.perms.insert((UID, perm::UPDATE_DEVICE_STATS.into()));
        let d = D(h);
        let mut c = core();
        for i in 0..250 {
            c.schedule(&d, APP, 1_000 + i, RTC0, None, job(1).set_persisted(true).set_requires_charging(true)).unwrap();
        }
        let e = c.schedule(&d, APP, 1_300, RTC0, None, job(1).set_persisted(true).set_requires_charging(true)).unwrap_err();
        assert_eq!(e.kind, ExceptionKind::IllegalState);
        assert!(e.message.starts_with("schedule()/enqueue() called more than 250 times in the past 60000ms"));
    }

    #[test]
    fn proxy_persisted_jobs_count_against_the_target_packages_quota() {
        let mut h = host();
        h.perms.insert((UID, perm::UPDATE_DEVICE_STATS.into()));
        let mut c = core();
        for i in 0..251 {
            c.schedule_as_package(&h, APP, 1_000 + i, RTC0, None, job(1).set_persisted(true).set_requires_charging(true), Some("com.target"), 0, None).unwrap();
        }
        let fx = c.take_effects();
        assert!(fx.contains(&JobEffect::RestrictApp { package: "com.target".into(), user_id: 0 }));
    }
}
