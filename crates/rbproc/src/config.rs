//! Tunables (`ActivityManagerConstants`, `ActivityManagerService`, `CachedAppOptimizer`).
//! Defaults are the values checked in to `android16-qpr2-release` (aconfig flags at their
//! checked-in defaults, `Build.HW_TIMEOUT_MULTIPLIER == 1`).

use crate::consts::*;
use crate::types::Millis;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// `ActivityManagerService.PROC_START_TIMEOUT` (10 s).
    pub proc_start_timeout: Millis,
    /// `ActivityManagerService.BIND_APPLICATION_TIMEOUT` (15 s): from `bindApplication` to `finishAttachApplication`.
    pub bind_application_timeout: Millis,
    /// `ActivityManagerConstants.MAX_CACHED_PROCESSES` (1024); `CUR_MAX_CACHED_PROCESSES`.
    pub max_cached_processes: i32,
    /// `BACKGROUND_SETTLE_TIME` (60 s): a background uid becomes idle after this long.
    pub background_settle_time: Millis,
    /// `CONTENT_PROVIDER_RETAIN_TIME` (20 s).
    pub content_provider_retain_time: Millis,
    /// `SERVICE_TIMEOUT` (20 s): foreground service lifecycle callback.
    pub service_timeout: Millis,
    /// `SERVICE_BACKGROUND_TIMEOUT` (200 s).
    pub service_background_timeout: Millis,
    /// `SERVICE_RESTART_DURATION` (1 s).
    pub service_restart_duration: Millis,
    /// `SERVICE_RESET_RUN_DURATION` (60 s).
    pub service_reset_run_duration: Millis,
    /// `SERVICE_RESTART_DURATION_FACTOR` (4).
    pub service_restart_duration_factor: u64,
    /// `SERVICE_MIN_RESTART_TIME_BETWEEN` (10 s).
    pub service_min_restart_time_between: Millis,
    /// `MAX_SERVICE_INACTIVITY` (30 min).
    pub max_service_inactivity: Millis,
    /// `BOUND_SERVICE_CRASH_RESTART_DURATION` (30 min).
    pub bound_service_crash_restart_duration: Millis,
    /// `BOUND_SERVICE_MAX_CRASH_RETRY` (16).
    pub bound_service_max_crash_retry: i32,
    /// `TOP_TO_FGS_GRACE_DURATION` (15 s).
    pub top_to_fgs_grace_duration: Millis,
    /// `TOP_TO_ALMOST_PERCEPTIBLE_GRACE_DURATION` (15 s).
    pub top_to_almost_perceptible_grace_duration: Millis,
    /// `MAX_PREVIOUS_TIME` (60 s).
    pub max_previous_time: Millis,
    /// `mServiceStartForegroundTimeoutMs` (30 s in this branch; older releases: 10 s).
    pub service_start_foreground_timeout: Millis,
    /// `mServiceStartForegroundAnrDelayMs` (10 s).
    pub service_start_foreground_anr_delay: Millis,
    /// `mFgsStartForegroundTimeoutMs` (10 s): plain `startService` then `startForeground` grace.
    pub fgs_start_foreground_timeout: Millis,
    /// `MIN_CRASH_INTERVAL` (2 min).
    pub min_crash_interval: Millis,
    /// `PROCESS_CRASH_COUNT_RESET_INTERVAL` (12 h).
    pub process_crash_count_reset_interval: Millis,
    /// `PROCESS_CRASH_COUNT_LIMIT` (12).
    pub process_crash_count_limit: u32,
    /// `CachedAppOptimizer.USE_FREEZER` default (true; the Host may veto freezing by never
    /// honouring the effect, but when `false` the core never emits freeze effects).
    pub use_freezer: bool,
    /// `FREEZER_DEBOUNCE_TIMEOUT` (10 s).
    pub freezer_debounce_timeout: Millis,
    /// `FREEZER_CUTOFF_ADJ` (`CACHED_APP_MIN_ADJ`).
    pub freezer_cutoff_adj: i32,
    /// `mMaxServiceConnectionsPerProcess` (3000).
    pub max_service_connections_per_process: usize,
    /// `mMaxEmptyTimeMillis` (1000 hours): empty processes older than this are trimmed beyond
    /// `CUR_TRIM_EMPTY_PROCESSES`.
    pub max_empty_time: Millis,
    /// `ContentResolver.CONTENT_PROVIDER_PUBLISH_TIMEOUT_MILLIS` (10 s).
    pub content_provider_publish_timeout: Millis,
    /// `ContentResolver.CONTENT_PROVIDER_READY_TIMEOUT_MILLIS` (20 s).
    pub content_provider_ready_timeout: Millis,
    /// `mShortFgsTimeoutDuration` (3 min) + `mShortFgsProcStateExtraWaitDuration` (5 s).
    pub short_fgs_timeout: Millis,
    pub short_fgs_proc_state_extra_wait: Millis,
    /// `ActivityManagerService.mForceBackgroundCheck` (false).
    pub force_background_check: bool,
    /// `Build.SUPPORTED_ABIS[0]`: ABI used for apps without a primary ABI.
    pub default_abi: String,
    /// Whether to trim cached/empty processes beyond the limits at all (`shouldKillExcessiveProcesses`).
    pub kill_excess_cached: bool,
    /// Processes that stand in for `system_server` (rbserver is not a Java process, `system` is a normal app process hosting
    /// `SettingsProvider` & co.): their own providers are installed by `bindApplication` before any client code runs in the real
    /// system. An acquire of such a provider *from its own process, before it is published* (the framework reads `Settings` early in
    /// `handleBindApplication`, `GraphicsEnvironment`) must not be answered "run it here": `ActivityThread.installProvider` would build and
    /// `onCreate` a second instance whose `ServiceManager.addService("settings")` replaces the real one (docs/SYSTEM.md F50). It gets
    /// `NotFound` (a null provider: `Settings` returns its default) instead.
    pub system_standin_processes: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            proc_start_timeout: 10_000,
            bind_application_timeout: 15_000,
            max_cached_processes: 1024,
            background_settle_time: 60_000,
            content_provider_retain_time: 20_000,
            service_timeout: 20_000,
            service_background_timeout: 200_000,
            service_restart_duration: 1_000,
            service_reset_run_duration: 60_000,
            service_restart_duration_factor: 4,
            service_min_restart_time_between: 10_000,
            max_service_inactivity: 30 * 60 * 1000,
            bound_service_crash_restart_duration: 30 * 60_000,
            bound_service_max_crash_retry: 16,
            top_to_fgs_grace_duration: 15_000,
            top_to_almost_perceptible_grace_duration: 15_000,
            max_previous_time: 60_000,
            service_start_foreground_timeout: 30_000,
            service_start_foreground_anr_delay: 10_000,
            fgs_start_foreground_timeout: 10_000,
            min_crash_interval: 2 * 60 * 1000,
            process_crash_count_reset_interval: 12 * 60 * 60 * 1000,
            process_crash_count_limit: 12,
            use_freezer: true,
            freezer_debounce_timeout: 10_000,
            freezer_cutoff_adj: CACHED_APP_MIN_ADJ,
            max_service_connections_per_process: 3000,
            max_empty_time: 1000 * 60 * 60 * 1000,
            content_provider_publish_timeout: 10_000,
            content_provider_ready_timeout: 20_000,
            short_fgs_timeout: 3 * 60_000,
            short_fgs_proc_state_extra_wait: 5_000,
            force_background_check: false,
            default_abi: "arm64-v8a".to_string(),
            system_standin_processes: vec!["system".into()],
            kill_excess_cached: true,
        }
    }
}

impl Config {
    /// `ActivityManagerConstants.computeEmptyProcessLimit(total)`: `total / 2`.
    pub fn max_empty_processes(&self) -> i32 {
        self.max_cached_processes / 2
    }
    /// `CUR_TRIM_EMPTY_PROCESSES`: `computeEmptyProcessLimit(max) / 2`.
    pub fn trim_empty_processes(&self) -> i32 {
        self.max_empty_processes() / 2
    }
    /// `OomAdjuster.mNumSlots`.
    pub fn num_slots(&self) -> i32 {
        ((CACHED_APP_MAX_ADJ - CACHED_APP_MIN_ADJ + 1) >> 1) / CACHED_APP_IMPORTANCE_LEVELS
    }
}
