# rbmisc: the "small" system services (user, power, battery, alarm, jobscheduler, clipboard, uimode, role, ...)

`crates/rbmisc` holds the **functional cores** of the system services apps touch constantly and that need
little more than state, rules and a handful of effects. Reference: Android 16 QPR2 (`android/src`,
`android16-qpr2-release`; `IRoleManager`/`RoleService` come from `packages/modules/Permission`, fetched singly).
std only, no threads, no clock, no filesystem (except through the `JobStore` trait), 345 unit tests.

## Conventions shared by all modules

* **No binder, no time source.** Every method takes explicit time (`now: Ms` uptime/elapsed; the alarm core
  takes `Now { elapsed, rtc }`). Apps/IBinders are opaque `u64` ids chosen by the adapter (wake lock token,
  `PendingIntent`/`IAlarmListener` id, listener id, `IJobCallback` id, ...).
* **Calls return `JResult<T> = Result<T, Exception>`**; `Exception { kind, message }` maps 1:1 to what
  `Parcel.writeException` must carry: `Security` (-1), `IllegalArgument` (-3), `NullPointer` (-4),
  `IllegalState` (-5), `UnsupportedOperation` (-7), `ServiceSpecific(code)` (-8). Messages are Android's text.
* **Effects are queued, then drained**: each core has `take_effects() -> Vec<XEffect>`; the adapter calls it
  after every binder call / timer / host input and executes the effects in order (justification: effects such as
  `StartJob` or `FireAlarm` come out of timer ticks and host inputs, not only out of the call that is returning,
  so a return-value-only design would need a second channel anyway; tests assert on the drained list).
* **Queries go through a per-module `XHost` trait**, always `: PermissionHost`
  (`has_permission(uid, pid, perm) -> bool`; `enforce` throws Android's `SecurityException`). Callers are
  `Caller { uid, pid }` (`Binder.getCallingUid/Pid`). The `userhandle` module (in `common`) has the uid math
  (`get_user_id`, `get_app_id`, `get_uid`, `is_core`, `is_app`, `is_isolated`, `is_sdk_sandbox_uid`,
  shared/cache gids, `format_uid`, `parse_user_arg`) plus `procstate::*` (`ActivityManager.PROCESS_STATE_*`).
* **Timers**: cores that need a callback publish `ScheduleTick { at }` / `next_tick()` / `next_kernel_time()`;
  the adapter arms one timer and calls `tick(now)` when it fires. Calling `tick` early or too often is harmless.
* **Binder surface**: `rbmisc::binder` has, for 24 AIDL interfaces, a table of **every method** (transaction code
  = 1 + declaration index) with either `Answer::Core("module::Type::fn")` or `Answer::Stub(Reply)`. The tables
  are generated from the AIDL in `android/src` by `crates/rbmisc/gen/gen_binder_tables.py` (it also rewrites the
  tables at the end of this file); tests verify that every `Core` target exists in the sources.

| module | Android service | core type | Host trait | effects type |
|---|---|---|---|---|
| `user` | `UserManagerService` (single-user model) | `UserManagerCore` | `PermissionHost` | `UserEffect` |
| `power` | `PowerManagerService`, `ThermalManagerService` | `PowerManagerCore`, `ThermalCore` | `PowerHost` | `PowerEffect`, `ThermalEffect` |
| `battery` | `BatteryService` + `IBatteryPropertiesRegistrar` | `BatteryCore` | `PermissionHost` | `BatteryEffect` |
| `alarm` | `AlarmManagerService` | `AlarmManagerCore` | `AlarmHost` | `AlarmEffect` |
| `job` | `JobSchedulerService` | `JobSchedulerCore` | `JobHost` (+ `JobStore`) | `JobEffect` |
| `clipboard` | `ClipboardService` | `ClipboardCore` | `ClipboardHost` | `ClipboardEffect` |
| `uimode` | `UiModeManagerService`, `LocaleManagerService` | `UiModeCore`, `LocaleCore` | `PermissionHost`, `LocaleHost` | `UiModeEffect`, `LocaleEffect` |
| `role` | `RoleService` (Permission module) | `RoleManagerCore` | `RoleHost` | `RoleEffect` |
| `idle` | `DeviceIdleController` allowlists, `StatusBarManagerService` panels | `DeviceIdleCore`, `StatusBarCore` | `IdleHost` | `IdleEffect`, `StatusBarEffect` |
| `binder` | accessibility, autofill, content capture, app widgets, search, launcher apps, wallpaper, backup, print, shortcuts, text services, batterystats stubs | tables only | - | - |

---

## 1. `user`: `UserManagerService`

Model (Android 16 `UserTypeFactory.getDefaultTypeFullSystem` + `fallbackToSingleUserLP`): one user, id 0, type
`android.os.usertype.full.SYSTEM`, flags `SYSTEM|FULL|PRIMARY|ADMIN|MAIN|INITIALIZED` = `0x4c13`, serial 0,
stored name null reported as **"Owner"**, profile group 0, run state `RUNNING_UNLOCKED` after
`start_system_user()` (no lockscreen: credential-encrypted storage is always unlocked). `max_users = 1`:
`createUserWithThrow` throws `ServiceSpecificException(USER_OPERATION_ERROR_MAX_USERS = 6)`, `removeUser(0)` is false.
The registry accepts `add_user` (managed-profile shaped tests, `switch_user`) so `userId` parameters are well defined.
Permission rules replicated: `checkQueryOrCreateUsersPermission` (`getUsers/getUserInfo`),
`checkManageOrInteractPermissionIfCallerInOtherProfileGroup` (`isUserRunning/Unlocked/getUserRestrictions/...`),
`MANAGE_USERS` for `setUserRestriction/setUserName/getPrimaryUser`.

* **Host**: only permissions. **Effects**: `Broadcast(BroadcastIntent)` for `ACTION_USER_STARTED/STARTING/UNLOCKED`
  (boot), `USER_ADDED/REMOVED/INFO_CHANGED/SWITCHED/BACKGROUND/FOREGROUND`, `android.os.action.USER_RESTRICTIONS_CHANGED`
  (registered receivers only), `APPLICATION_RESTRICTIONS_CHANGED`; `PersistUsers`. The activity core still sends
  `LOCKED_BOOT_COMPLETED`/`BOOT_COMPLETED`; `USER_UNLOCKING` is a system-server callback, not a broadcast.
* aconfig (image): `hsu_not_admin` false (headless system user keeps ADMIN), `demote_main_user` false, `create_initial_user` false,
  `consistent_max_users` + `decouple_max_users_from_profiles` true (max users counts full users only), `logout_user_api` true
  (`get_user_logoutability`: MANAGE_USERS; user 0 -> CANNOT_LOGOUT_SYSTEM_USER (1), restricted switching -> CANNOT_SWITCH (2),
  headless -> DEVICE_NOT_SUPPORTED (3)), `allow_private_profile`/`enable_private_space_features` true (but `canAddPrivateProfile` is
  false: no profile can be created), `support_communal_profile` false, `user_filter_refactoring` false.
* Restrictions: `UserRestrictions` (`Bundle` of booleans, base restrictions only, empty by default;
  `config_defaultFirstUserRestrictions` is empty). Keys are accepted verbatim (constants for the common
  `DISALLOW_*` in `user::restriction`). Restriction *source* is `RESTRICTION_SOURCE_SYSTEM` when set.
* Adapter notes: `getUserName()` throws `SecurityException` without `MANAGE/CREATE/QUERY_USERS` or
  `GET_ACCOUNTS_PRIVILEGED`; `getUserIcon` -> null; `getUserRestrictionSources` -> empty list (stub);
  `removeUserWhenPossible` -> `REMOVE_RESULT_ERROR_SYSTEM_USER` (-4) stub.

## 2. `power`: `PowerManagerService` (+ thermal)

One power group, wakefulness `Awake`/`Asleep` (no dreaming/dozing: `nap` is accepted and ignored). Rules ported:
`validateWakeLockParameters`, permission order of `BinderService.acquireWakeLock` (null lock -> IAE "lock must not
be null", null package, level, `WAKE_LOCK`, `DEVICE_POWER` for DOZE/`SYSTEM_WAKELOCK`, `UPDATE_DEVICE_STATS` for
a non-empty `WorkSource`; an empty work source is dropped), display id access, re-acquire of the same token updates
in place, release of an unknown token is a no-op, `ACQUIRE_CAUSES_WAKEUP` (screen locks only, host decides
`TURN_SCREEN_ON`), `ON_AFTER_RELEASE` (user activity without changing lights), per-uid disabling
(`setWakeLockDisabledStateLocked`: `NO_CACHED_WAKE_LOCKS`: partial locks of non-active uids with proc state
`> RECEIVER` are disabled; device-idle mode with allowlists; screen locks only with the DeviceConfig flag), the
wake-lock summary (`adjustWakeLockSummary`: screen locks ignored while asleep, implied CPU + STAY_AWAKE), user
activity timeouts (`updateUserActivitySummaryLocked`: screen off timeout 60 s default, min 10 s, dim =
`min(7 s, 20 %)`, `STAY_ON_WHILE_PLUGGED_IN`, brightness boost 5 s), bed time -> `GO_TO_SLEEP_REASON_TIMEOUT`,
`goToSleep`/`wakeUp` ordering rules (`eventTime` in the future -> IAE "event time must not be in the future",
older than last wake/sleep ignored, `GO_TO_SLEEP_FLAG_SOFT_SLEEP` never sleeps), `userActivity` without
`DEVICE_POWER`/`USER_ACTIVITY` ignored silently, reboot/shutdown permissions (`REBOOT`, `RECOVERY` for recovery
reasons). Battery saver is off (`isPowerSaveMode`, `isBatterySaverSupported` false; `getPowerSaveState` =
`PowerSaveState.Builder().build()`: location 0, brightness 0.5; `setPowerSaveModeEnabled` -> false).
`ThermalCore`: status `THERMAL_STATUS_NONE`, host-fed `set_status`, listener list, headroom NaN.

* **Host (`PowerHost`)**: `has_permission`, `proximity_sensor_available(display)`, `display_access(display, uid)`,
  `acquire_causes_wakeup_allowed(pkg, uid, pid)`. Inputs: `set_uid_active`, `update_uid_process_state`, `uid_gone`,
  `set_device_idle_mode/whitelist/temp_whitelist`, `set_plugged` (from the battery core), `set_screen_off_timeout_setting`,
  `set_stay_on_while_plugged_in`, `set_system_ready`, `set_boot_completed`, `wake_lock_died`, `user_activity_from_input`.
* **Effects (`PowerEffect`)**: `SetScreenState{On|Dim|Off}` (display power request), `SetInteractive(bool)`,
  `Broadcast(SCREEN_ON/OFF)`, `CpuWakeLock{held}` (suspend blocker), `WakeLockAcquired/Released` (battery
  stats accounting, also when a lock is disabled/enabled), `ScheduleTick{at}`, `Reboot`, `RebootSafeMode`,
  `Shutdown`, `ScreenBrightnessBoost`, `AttentionLight`, `Woke{reason,..}`, `Slept{reason,..}`, `Crash`.
* aconfig (image): `enable_early_screen_timeout_detector` = **true**: `SCREEN_TIMEOUT_OVERRIDE_WAKE_LOCK` (0x100) is supported once
  the system is ready, needs `SCREEN_TIMEOUT_OVERRIDE`, caps the screen-off timeout at `config_screenTimeoutOverride`
  (`PowerConfig::screen_timeout_override`, default -1 = none; values below the 10 s minimum are ignored; the dim duration is recomputed from the
  capped timeout) and is released by the policy (`WakeLockReleasedByPolicy{token, reason}`) on user activity of kind
  ATTENTION/OTHER/BUTTON/TOUCH/ACCESSIBILITY (not INDIRECT), when a screen wake lock exists, or when the device goes non-interactive.
  `disable_frozen_process_wakelocks` = **true**: `wake_lock_frozen_state_changed(token, frozen)` disables the lock like a cached uid.
  `force_disable_wakelocks` = true (the setter works), `partial_sleep_wakelocks` = false (level unsupported, IAE),
  `wake_adjacent_displays_on_wakeup_call`/`separate_timeouts`/`device_aware_display_power` = true (only matter with several display
  groups / per-display dim brightness: single default group here), `wakelock_attribution_via_workchain` = true (work chains are not
  modelled: a plain `WorkSource`), `lock_on_unplug` = true (no keyguard here).
* Extension: `AcquireRequest.timeout_ms` = server-side expiry (Android's `acquire(timeout)` is client-side).

## 3. `battery`: `BatteryService` + battery properties

`BatteryCore::update(HealthInfo, force)` (Rubisco host power state in) implements `processValuesLocked`: plug type
priority AC > USB > wireless > dock, low-battery state machine (warning 20, close +5, critical 10), shutdown
requests (capacity level `CRITICAL`, or level 0 and not charging, or temperature > 68.0 C), and emits
`BATTERY_CHANGED` as a **sticky `BroadcastIntent` with typed extras**: `seq, status, health, present, level,
battery_low, scale(=100), icon-small, plugged, voltage, temperature, technology, invalid_charger,
max_charging_current, max_charging_voltage, charge_counter, android.os.extra.CYCLE_COUNT/CHARGING_STATUS/CAPACITY_LEVEL`
(flags `REGISTERED_ONLY|REPLACE_PENDING`), plus `ACTION_POWER_CONNECTED/DISCONNECTED`, `BATTERY_LOW/OKAY`,
`BATTERY_LEVEL_CHANGED` (needs `BATTERY_STATS`). `get_property(id)` = `IBatteryPropertiesRegistrar.getProperty`
(returns `(status, value)`: 0 ok, -1 unsupported by HAL; `BatteryManager` turns non-zero into `Long.MIN_VALUE` /
`Integer.MIN_VALUE`); manufacturing/first-usage/charging-policy/state-of-health/serial/part-status need
`BATTERY_STATS`. `IBatteryStats`: all `noteXxx` are accepted (`Reply::Void`), `isCharging` is the core, time
remaining -1.

* **Effects**: `Broadcast`, `PlugTypeChanged(plug)` (feed `PowerManagerCore::set_plugged`), `RequestShutdown{reason}`.
* The adapter fills the framework-res icon ids (`BatteryConfig::icon_*`). `update(now, info, force)` takes the time.
* aconfig `rate_limit_battery_changed_broadcast` = **true** (read from the image): `BATTERY_CHANGED` is rate limited exactly as
  `rateLimitBatteryChangedBroadcast`: a change of status/health/present/level/plug/max-voltage/cycle count/charging state/capacity
  level or `force` always sends; otherwise voltage needs >= 1 % **and** 20 s since the last voltage update, temperature >= 1.0 C,
  max charging current >= 5 s; a charge-counter change alone triggers nothing. The LOW/OKAY/POWER_* logic and the sequence number
  run on every trigger, even when the sticky broadcast is withheld. `ACTION_BATTERY_LEVEL_CHANGED` is the batched event queue
  (`EXTRA_EVENTS` = list of bundles incl. `EVENT_TIMESTAMP`, max 100, at most one broadcast per 60 s, `tick(now)` flushes).

## 4. `alarm`: `AlarmManagerService`

`set()` is the whole `IAlarmManager.set` + `setImpl`, with the `LazyAlarmStore` semantics: sorted by
(policy-adjusted) delivery time; `tick` removes alarms whose `whenElapsed <= now`, sends wakeup alarms only if one
has `maxWhenElapsed <= now + 500 ms`, and sends *only* `FLAG_STANDALONE` alarms when one is present. Rules:

* min futurity 5 s (not for core uids), `MIN_INTERVAL` 60 s (repeating shorter -> raised), `MAX_INTERVAL` 365 d;
  heuristic window = 75 % of futurity (or of the interval), capped at 1 h for one-shots, none below 10 s; explicit
  windows are raised to `min(0.75 * futurity, 10 min)` for targetSdk >= 31 unless exempt, capped at 1 day;
  trigger < 0 -> 0; invalid type -> `IllegalArgumentException("Invalid alarm type N")`; both/neither of
  operation+listener -> silently dropped; 500 alarms per uid (system exempt) -> `IllegalStateException`;
  re-setting the same operation/listener replaces; repeating alarms carry `count` = elapsed intervals and are
  rescheduled at `requested + count * interval`.
* Exact alarms: targetSdk >= 31 needs `USE_EXACT_ALARM` (targetSdk >= 33) or `SCHEDULE_EXACT_ALARM`
  (manifest-declared; >= 33 the permission, 31-32 the appop default/allowed) or an exemption (core uid, shell/SystemUI,
  power-save allowlist) else `SecurityException("Caller <pkg> needs to hold android.permission.SCHEDULE_EXACT_ALARM
  or android.permission.USE_EXACT_ALARM to set exact alarms.")`; listener alarms need no permission; exact => `FLAG_STANDALONE`;
  inexact allow-while-idle is downgraded to `FLAG_ALLOW_WHILE_IDLE_COMPAT`; `canScheduleExactAlarms` /
  `hasScheduleExactAlarm` (uid ownership checks, `SecurityException` otherwise). `setAlarmClock` = exact `RTC_WAKEUP`
  + `FLAG_WAKE_FROM_IDLE`, tracked per user (`getNextAlarmClock`, `ACTION_NEXT_ALARM_CLOCK_CHANGED`).
* App standby buckets (ACTIVE 720 / WORKING 10 / FREQUENT 2 / RARE 1 / NEVER 0 wakeups per hour; RESTRICTED 1 per day,
  `AppWakeupHistory`, exempt: alarm clocks, core, allow-while-idle), doze (`FLAG_IDLE_UNTIL` only from system,
  `FLAG_WAKE_FROM_IDLE` pulls it earlier with fuzz 2-15 min, allow-while-idle quota 72/h and compat 7/h while idling),
  non-wakeup delay while the screen is off (fuzz 2 / 15 / 60 min by screen-off time, deadline = 1.5 x fuzz),
  listener timeout 5 s, forced-standby deferral (`alarms_restricted`/`unblock_alarms_for_uid`), RTC rebasing on
  `time_changed`, `setTime` (`SET_TIME`, always true) / `setTimeZone` (`SET_TIME_ZONE`, empty ignored).
* aconfig `acquire_wakelock_before_send` = **true**: the adapter takes the alarm wake lock before executing a `Fire` effect (documented on the effect).
* **Host (`AlarmHost`)**: `package_uid`, `target_sdk`, `is_exact_alarm_candidate`, `schedule_exact_alarm_op_mode`,
  `is_app_on_power_save_allowlist`, `system_ui_uid`, `is_uid_power_save_user_exempt`, `standby_bucket`,
  `is_app_start_mode_disabled`, `alarms_restricted`, `random_in` (idle fuzz). Inputs: `tick`, `set_interactive`,
  `time_changed`, `on_standby_bucket_changed`, `alarm_complete`, `remove_for_uid/package/user`,
  `remove_exact_alarms_on_permission_revoked`.
* **Effects**: `Fire(FiredAlarm{target, count, requested_when, requested_elapsed, max_when_elapsed, delivered_elapsed,
  flags, package, uid, idle_options, ...})`, `ScheduleKernel{wakeup, non_wakeup}` (arm `ELAPSED_REALTIME_WAKEUP` /
  `ELAPSED_REALTIME` timers), `SetTime`, `SetTimeZone`, `NextAlarmClockChanged`, `Broadcast`, `ListenerTimeout`.

## 5. `job`: `JobSchedulerService`

`JobInfo` validity (`enforceValidity` + `Builder.setPeriodic/setBackoffCriteria/setExpedited/setUserInitiated`
clamps), `schedule/enqueue/scheduleAsPackage/cancel/cancelAll/cancelAllInNamespace/getAllPendingJobs*/getPendingJob/
getPendingJobReasons`, namespaces, 150 distinct jobs per app, `enforceValidJobRequest` (service exists, same uid,
`BIND_JOB_SERVICE`, `RECEIVE_BOOT_COMPLETED` for persisted, `ACCESS_NETWORK_STATE` for network jobs), flags/bias
permission rules, user-initiated jobs (`RUN_USER_INITIATED_JOBS`, host state check). Run windows
(`createFromJobInfo`: periodic `[latest - flex, latest]`, one-shot latency/deadline); **readiness** = delay passed AND
(all functional constraints OR deadline reached); constraints: network (`NETWORK_TYPE_*` vs `NetworkState::{None,Metered,Unmetered}`),
charging, battery-not-low, storage-not-low, device idle, content URI triggers (update delay default 10 s, max delay
default 2 min, `NOTIFY_FOR_DESCENDANTS`). Execution: `Binding -> Starting -> Executing -> Stopping`; effects bind the service,
`StartJob{params}`, `StopJob{stop_reason}`; app answers with `service_connected`, `acknowledge_start`, `job_finished`,
`acknowledge_stop`. Timeouts: bind 18 s, start/stop ack 8 s, execution 10 min (regular), 3 min (expedited), 6 h
(user-initiated) then `StopJob(STOP_REASON_TIMEOUT)`. Constraint loss while running -> `StopJob(CONSTRAINT_*)`
(deadline-reached and expedited jobs are exempt as in Android). Rescheduling = `getRescheduleJobForFailureLocked`
(linear/exponential backoff from `initial_backoff`, min 10 s, max 5 h; success-with-reschedule, timeout, ANR and user stops
count as failures; system stops back off every third time) and `getRescheduleJobForPeriodic` (skipped windows, 30 min buffer).
Concurrency limit configurable (default 16). aconfig (image): `handle_abandoned_jobs` = **true** (`OVERRIDE_HANDLE_ABANDONED_JOBS` is @Disabled):
`handle_abandoned_job(key)` marks a running job whose `JobParameters` were dropped; its execution timeout is then
`STOP_REASON_TIMEOUT_ABANDONED` (16) and counts as an abandoned failure; more than 3 abandoned failures force exponential backoff.
`enforce_minimum_time_windows` = **false**: a short deadline window with constraints is no longer rejected (the validity message exists
only as a warning in Android; `FLAG_ENFORCE_MINIMUM_TIME_WINDOWS`). `enforce_schedule_limit_to_proxy_jobs` = true: persisted
`schedule/enqueue/scheduleAsPackage` calls are counted per target package (250 per 60 s); over quota -> `RestrictApp` effect, and an
`IllegalStateException` ("schedule()/enqueue() called more than 250 times in the past 60000ms...") for debuggable apps only
(`JobHost::is_debuggable`), otherwise the call goes through. `get_pending_job_reasons_api` = true (implemented),
`..._history_api` = true (`getPendingJobReasonsHistory` is a stub returning an empty list). `JobWorkItem` queue (`enqueue`, `dequeue_work`, `complete_work`).
Persistence: persisted jobs are written as a text blob through `JobStore` (tab-separated, hex `opaque` parcel from
the adapter, remaining delays relative so they rebase onto the new boot's elapsed clock) and re-read by `restore`.

* **Host (`JobHost`)**: `service_info`, `compat(uid)`, `is_app_start_mode_disabled`, `can_schedule_user_initiated_jobs`,
  `is_uid_active`. Inputs: `set_network/charging/battery_not_low/storage_not_low/idle`, `content_changed`, `tick`,
  `cancel_jobs_for_uid`, `time_changed`, `restore`.
* **Effects**: `BindJobService`, `StartJob`, `StopJob`, `UnbindJobService`, `PersistJobs`, `ScheduleTick`, `JobWakeLock{held}`.

## 6. `clipboard`: `ClipboardService`

Per-user primary clip held as `ClipRef { id, description, item_count, first_item_text_len }` (the adapter keeps the real
`ClipData`). `clipboardAccessAllowed` is ported exactly: package must belong to the uid (else `SecurityException`);
write is always allowed (subject to `OP_WRITE_CLIPBOARD`); **read requires** `READ_CLIPBOARD_IN_BACKGROUND`, the default
IME, input focus (`is_uid_focused`), the system-window app with focus, or the content-capture / augmented-autofill service,
then `OP_READ_CLIPBOARD` (`noteOp` only for `getPrimaryClip` and listener notification). Denied reads return null/false (no exception);
`setPrimaryClip(null or 0 items)` -> `IllegalArgumentException("No items")`; devices other than the default are refused;
cross-user needs `INTERACT_ACROSS_USERS_FULL`; listeners are only notified if they could read; Android 12+ "pasted from"
toast once per reader per clip (suppressed for the owner app, IME, services, `SUPPRESS_CLIPBOARD_ACCESS_NOTIFICATION`,
setting off, or within 1 s of `notify_user_authorized_clip_access`); auto-clear after 1 h (restarted by set/get).
* **Host (`ClipboardHost`)**: `package_belongs_to_uid`, `is_uid_focused`, `is_default_ime`,
  `is_internal_system_window_app_with_focus`, `is_content_capture_service`, `is_augmented_autofill_service`, `op_mode`,
  `is_device_locked` (false), `current_user_id`.
* **Effects**: `NotifyListener`, `ShowClipboardAccessToast{package, uid, user}`, `Cleared{auto}`, `GrantClipUris`,
  `RevokeClipUris`, `ScheduleTick`.

## 7. `uimode`: `UiModeManagerService`, `LocaleManagerService`

Night mode: default `config_defaultNightMode` = NO; `setNightMode` accepts AUTO/NO/YES/CUSTOM else
`IllegalArgumentException("Unknown mode: N")`; CUSTOM defaults to the SCHEDULE type (22:00-06:00, wraps midnight; the
getters return **microseconds of day**, an Android quirk), BEDTIME type is driven by `setNightModeActivated`
(`MODIFY_DAY_NIGHT_MODE`). YES/NO apply at once (`ConfigurationChanged{ui_mode}`), AUTO/CUSTOM wait for screen-off unless
the screen is already off (Android's "no flicker" rule). Car/desk/TV/VR modes are accepted and ignored (type always
`UI_MODE_TYPE_NORMAL`), projection holders are tracked (automotive is exclusive), contrast 0. aconfig `force_invert_color` = true: `getForceInvertState` = DARK while night mode is active and
`ACCESSIBILITY_FORCE_INVERT_COLOR_ENABLED` (`set_force_invert_enabled`) is on, else OFF; per-package override states via
`set_force_invert_package_override`; callbacks get `NotifyForceInvertState`.
Effects: `ConfigurationChanged`, `PersistNightMode`, `PersistCustomTime`, `SetApplicationNightMode`, `NotifyContrast`.
Host inputs: `set_twilight`, `set_time_of_day`, `set_interactive`, `load_settings`.
`LocaleCore`: per-package app locales as BCP-47 tag strings; set needs the package owner or `CHANGE_CONFIGURATION`; get
needs owner/installer/current IME or `READ_APP_SPECIFIC_LOCALES`; unknown package -> IAE; effects `CommitPackageLocales`,
`LocaleChangedBroadcast` only when changed. `LocaleHost`: `package_uid`, `is_caller_installer`,
`is_caller_current_input_method_and_target_foreground`.

## 8. `role`: `RoleManager`

14 roles from `RoleManager` (`HOME, BROWSER, ASSISTANT, NOTES, WALLET, ...` available; `DIALER, SMS, EMERGENCY,
CALL_REDIRECTION, CALL_SCREENING` only with `RoleConfig::telephony`). Holders are seeded by the host
(`seed_holder(HOME, 0, "<shell package>")`) and changed with `add/remove/clearRoleHolderAsUser` (`MANAGE_ROLE_HOLDERS`;
exclusive roles replace; failure = callback result false: unavailable role or unqualified package unless
`setBypassingRoleQualification`), `getRoleHoldersAsUser` (`MANAGE_ROLE_HOLDERS` or `GET_ROLE_HOLDERS`), `isRoleHeldAsUser`,
cross-user needs `INTERACT_ACROSS_USERS(_FULL)`, observers need `OBSERVE_ROLE_HOLDERS`. Effects: `CallbackResult`,
`NotifyRoleHoldersChanged`, `HoldersApplied{kill_app}` (package core must update preferred activities / default apps).
Host: `user_exists`, `is_qualified`, `package_belongs_to_uid`.

## 9. `idle`: allowlists + status bar

`DeviceIdleCore`: system lists (seeded from sysconfig), user list (`addPowerSaveWhitelistApp(s)`: `DEVICE_POWER`),
removed-system list, temp allowlist (cap 5 min; MMS 60 s, SMS 20 s, `whitelistAppTemporarily` 150 s; permission
`CHANGE_DEVICE_IDLE_TEMP_WHITELIST`), `isPowerSaveWhitelistApp` (= `PowerManager.isIgnoringBatteryOptimizations`),
package-visibility filtering. Effects: `WhitelistChanged` (feed `PowerManagerCore::set_device_idle_whitelist`),
`TempWhitelistChanged`, `Broadcast(POWER_SAVE_WHITELIST_CHANGED)`, `Persist`, `ScheduleTick`. Doze itself never starts. aconfig: `use_cpu_time_for_temp_allowlist` = true (Android counts CPU time; this core uses the elapsed clock),
`remove_idle_location` = true (no effect here); `stop_power_save_temp_whitelist_broadcast` / `enable_non_scheduled_exit_from_idle_pending` do not exist in the image.
`StatusBarCore`: `collapsePanels/expandNotificationsPanel/expandSettingsPanel/togglePanel` (`EXPAND_STATUS_BAR`),
`toggle*Panel`, `disable/disable2` per token (`STATUS_BAR`), icons -> effects for the Rubisco shell
(`CollapsePanels`, `ExpandNotificationsPanel`, `ExpandSettingsPanel{sub_panel}`, `DisableFlagsChanged`, ...).

## Deliberately different (summary)

* user: one user; no creation/removal/switching by default; no `UserProperties`, icons, quiet-mode requests, credential owner,
  pre-created users, guest/demo flows, `IUserRestrictionsListener`; restrictions are base bundles (no device/profile owner sources).
* power: no dreaming/dozing/ambient-display state, no proximity handling (a PROXIMITY lock is accepted, never turns the screen off),
  no attention detector, no power groups other than the default one, no profile timeouts,
  no low-power-standby, no battery-saver policy, no `PowerManager` boost/mode HAL (accepted, ignored).
* alarm: no battery-saver policy, no user-wakeup store, no `mTemporaryQuotaReserve`, `FLAG_PRIORITIZE` delay not tracked,
  no stats/metrics/in-flight broadcast accounting, no persistence (Android does not persist either).
* job: all apps are in the ACTIVE bucket; no quota controller, no flexibility/batching policy, no prefetch heuristics, no
  data-transfer estimates/limits, no battery-saver/doze restrictions, no thermal stops; one concurrency number; timeouts are the
  guaranteed runtimes (Android lets a regular job run up to the 30 min free-quota limit when no one needs the slot).
* clipboard: only the default device clipboard, no profile propagation, no text classification, no URI grant bookkeeping
  (the adapter performs `GrantClipUris`), no `checkDataOwner`.
* uimode: no car/desk/dock/TV/VR/watch modes, no power-save night override, no per-display overrides, force-invert/contrast fixed.
* stubs: accessibility/autofill/content-capture/appwidget/search/launcher-apps/wallpaper/backup/print/shortcuts/textservices answer
  "feature absent" values (tables below); `ILauncherApps` queries are placeholders until the package core can answer them.

## aconfig flags (values read from the image with `tools/android/aconfig.py get android/rootfs <package.flag>`, all READ_ONLY)

true: `com.android.server.flags.rate_limit_battery_changed_broadcast`, `com.android.server.power.feature.flags.{enable_early_screen_timeout_detector,
disable_frozen_process_wakelocks, force_disable_wakelocks, wakelock_attribution_via_workchain, wake_adjacent_displays_on_wakeup_call, lock_on_unplug}`,
`com.android.server.alarm.acquire_wakelock_before_send`, `android.app.job.{handle_abandoned_jobs, get_pending_job_reasons_api, get_pending_job_reasons_history_api}`,
`com.android.server.job.{enforce_schedule_limit_to_proxy_jobs, update_media_backup_exemption_policy, allow_cmp_exemption_for_restricted_bucket}`,
`com.android.server.deviceidle.{remove_idle_location, use_cpu_time_for_temp_allowlist}`, `android.view.accessibility.force_invert_color`,
`android.multiuser.{consistent_max_users, decouple_max_users_from_profiles, disallow_removing_last_admin_user, logout_user_api, enable_private_space_features,
unicorn_mode_refactoring_for_hsum_read_only, save_global_and_guest_restrictions_on_system_user_xml_read_only, move_quiet_mode_operations_to_separate_thread}`,
`android.os.allow_private_profile`, `android.app.admin.flags.{quiet_mode_credential_bug_fix, app_restrictions_coexistence}`,
`com.android.server.clipboard.clipboard_get_event_logging` (logging only), `android.permission.flags.supervision_role_enabled`,
`android.companion.virtualdevice.flags.device_aware_display_power`, `com.android.server.display.feature.flags.separate_timeouts`.
false: `com.android.server.power.feature.flags.partial_sleep_wakelocks`, `android.app.job.enforce_minimum_time_windows`, `android.os.state_of_health_public`,
`android.multiuser.{hsu_not_admin, demote_main_user, create_initial_user, support_communal_profile, user_filter_refactoring}`.
Not present in the image (flag code paths absent): `com.android.server.job.{batch_active_bucket_jobs, batch_connectivity_jobs_per_network,
do_not_force_rush_execution_at_boot}`, `com.android.server.deviceidle.{stop_power_save_temp_whitelist_broadcast, enable_non_scheduled_exit_from_idle_pending}`
(batching / rush-at-boot are not modelled anyway). Behaviour for each is described in the module sections above.

## UNVERIFIED

* DeviceIdle temp-allowlist durations (5 min / 60 s / 20 s) come from config resources that are not in the checkout;
  `config_screenTimeoutOverride` defaults to -1 in the checkout (the image may override it: `PowerConfig::screen_timeout_override`).
* `getFocusStrokeWidth/getFocusColor` (accessibility) and `getIconMaxDimensions` (shortcuts) answer 0: the adapter should substitute the
  framework-res values.
* `removeUserWhenPossible` stub (-4) is right for user 0 only.
* Autofill/content-capture `IResultReceiver` codes were derived from the client (`AutofillManager`, `ContentCaptureManager`); the
  server sources (`services/autofill`, `services/contentcapture`) are not in the sparse checkout.
* Alarm: `EXACT_ALLOW_REASON_*` numbers and the `FLAG_PRIORITIZE` delay are approximations (they only feed metrics / delays we do not model).
* Job: `numAbandonedFailures` is not persisted; the `JobWorkItem`/`getPendingJobReasonsHistory` details are simplified.

## What the binder adapter needs

For each service: the interface descriptor and transaction codes are in `rbmisc::binder` (`table("android.os.IPowerManager")`);
`Answer::Core` rows name the function to call, `Answer::Stub` rows the canned reply. Parcelables it must (de)serialise through
`rbabi-*`: `UserInfo`, `Bundle`, `WorkSource`, `PendingIntent`/`IAlarmListener`/`IBinder` tokens (mapped to the `u64` ids), `AlarmClockInfo`,
`JobInfo` (+ `JobWorkItem`, `JobParameters`, `TriggerContentUri`; keep the real parcel in `JobInfo::opaque`), `ClipData`/`ClipDescription`,
`LocaleList`, `RemoteCallback`, `ParceledListSlice`. Cores never throw: they return `Exception`, the adapter writes it with `Status`.

The adapter drives the cores like this: binder call -> core method -> `take_effects()` -> execute; timers -> `tick(now)`;
host events (screen, battery, network, process state, package changes) -> the `set_*`/`*_died`/`remove_*` inputs listed per module.

## Tests

345 unit tests (`cargo test -p rbmisc`): `common` 5 (uid math), `user` 25 (single-user model, permissions, restrictions, broadcasts,
profile group, switch/remove, logoutability), `power` 57 (wake lock flows, validation order, screen timeouts, cached/idle/frozen disabling,
screen-timeout-override policy, stay-on, boost, reboot, thermal), `battery` 28 (BATTERY_CHANGED extras, rate limiting per voltage/temperature/current,
batched level events, low/okay, plug broadcasts, shutdown, properties), `alarm` 64 (batching windows, exact-alarm permission failures per
targetSdk, quotas, doze, repeating counts, alarm clock, non-wakeup delay + three fuzz/invariant tests: never fire early, repeating intervals are
whole multiples, cancel idempotent, deadlines met when ticked on schedule), `job` 71 (validity matrix, constraint transitions, deadlines, content
triggers, backoff, abandoned jobs, schedule API quota, periodic windows, timeouts, concurrency, persistence round trip + a fuzz of the run-state
invariants), `clipboard` 30 (focus/IME/appop rules, toast, auto-clear, listeners), `uimode` 25 (night mode, schedule wrap, bedtime, force invert,
locales), `role` 18, `idle` 14, `binder` 8 (every table well formed, `Core` targets exist).

## Regenerating the binder tables

```
python3 crates/rbmisc/gen/gen_binder_tables.py     # rewrites src/binder_data.rs and the tables below
cargo test -p rbmisc
```

## Binder methods the adapter must answer

(`code` = transaction code; `stub X` = canned reply `Reply::X`; a `module::Type::fn` entry is the core function to call.)

<!-- BEGIN GENERATED METHOD TABLES -->

### `android.os.IPowerManager` (service `power`, 72 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `acquireWakeLock` | `void` | `power::PowerManagerCore::acquire_wake_lock` |
| 2 | `acquireWakeLockWithUid` | `void` | `power::PowerManagerCore::acquire_wake_lock` |
| 3 | `releaseWakeLock` | `void` | `power::PowerManagerCore::release_wake_lock` |
| 4 | `updateWakeLockUids` | `void` | `power::PowerManagerCore::update_wake_lock_uids` |
| 5 | `oneway setPowerBoost` | `void` | stub `Void` |
| 6 | `oneway setPowerMode` | `void` | stub `Void` |
| 7 | `setPowerModeChecked` | `boolean` | stub `Bool(false)` |
| 8 | `updateWakeLockWorkSource` | `void` | `power::PowerManagerCore::update_wake_lock_work_source` |
| 9 | `updateWakeLockCallback` | `void` | stub `Void` |
| 10 | `isWakeLockLevelSupported` | `boolean` | `power::PowerManagerCore::is_wake_lock_level_supported` |
| 11 | `isWakeLockLevelSupportedWithDisplayId` | `boolean` | `power::PowerManagerCore::is_wake_lock_level_supported` |
| 12 | `oneway addScreenTimeoutPolicyListener` | `void` | stub `Void` |
| 13 | `oneway removeScreenTimeoutPolicyListener` | `void` | stub `Void` |
| 14 | `userActivity` | `void` | `power::PowerManagerCore::user_activity` |
| 15 | `wakeUp` | `void` | `power::PowerManagerCore::wake_up` |
| 16 | `wakeUpWithDisplayId` | `void` | `power::PowerManagerCore::wake_up` |
| 17 | `goToSleep` | `void` | `power::PowerManagerCore::go_to_sleep` |
| 18 | `goToSleepWithDisplayId` | `void` | `power::PowerManagerCore::go_to_sleep` |
| 19 | `nap` | `void` | `power::PowerManagerCore::nap` |
| 20 | `getBrightnessConstraint` | `float` | `power::PowerManagerCore::get_brightness_constraint` |
| 21 | `isInteractive` | `boolean` | `power::PowerManagerCore::is_interactive` |
| 22 | `isDisplayInteractive` | `boolean` | `power::PowerManagerCore::is_display_interactive` |
| 23 | `areAutoPowerSaveModesEnabled` | `boolean` | `power::PowerManagerCore::are_auto_power_save_modes_enabled` |
| 24 | `isPowerSaveMode` | `boolean` | `power::PowerManagerCore::is_power_save_mode` |
| 25 | `getPowerSaveState` | `PowerSaveState` | `power::PowerManagerCore::get_power_save_state` |
| 26 | `setPowerSaveModeEnabled` | `boolean` | `power::PowerManagerCore::set_power_save_mode_enabled` |
| 27 | `isBatterySaverSupported` | `boolean` | `power::PowerManagerCore::is_battery_saver_supported` |
| 28 | `getFullPowerSavePolicy` | `BatterySaverPolicyConfig` | stub `Null` |
| 29 | `setFullPowerSavePolicy` | `boolean` | stub `Bool(false)` |
| 30 | `setDynamicPowerSaveHint` | `boolean` | stub `Bool(false)` |
| 31 | `setAdaptivePowerSavePolicy` | `boolean` | stub `Bool(false)` |
| 32 | `setAdaptivePowerSaveEnabled` | `boolean` | stub `Bool(false)` |
| 33 | `getPowerSaveModeTrigger` | `int` | `power::PowerManagerCore::get_power_save_mode_trigger` |
| 34 | `setBatteryDischargePrediction` | `void` | stub `Void` |
| 35 | `getBatteryDischargePrediction` | `ParcelDuration` | stub `Null` |
| 36 | `isBatteryDischargePredictionPersonalized` | `boolean` | stub `Bool(false)` |
| 37 | `isDeviceIdleMode` | `boolean` | `power::PowerManagerCore::is_device_idle_mode` |
| 38 | `isLightDeviceIdleMode` | `boolean` | `power::PowerManagerCore::is_light_device_idle_mode` |
| 39 | `isLowPowerStandbySupported` | `boolean` | stub `Bool(false)` |
| 40 | `isLowPowerStandbyEnabled` | `boolean` | stub `Bool(false)` |
| 41 | `setLowPowerStandbyEnabled` | `void` | stub `Void` |
| 42 | `setLowPowerStandbyActiveDuringMaintenance` | `void` | stub `Void` |
| 43 | `forceLowPowerStandbyActive` | `void` | stub `Void` |
| 44 | `setLowPowerStandbyPolicy` | `void` | stub `Void` |
| 45 | `getLowPowerStandbyPolicy` | `LowPowerStandbyPolicy` | stub `Null` |
| 46 | `isExemptFromLowPowerStandby` | `boolean` | stub `Bool(true)` |
| 47 | `isReasonAllowedInLowPowerStandby` | `boolean` | stub `Bool(true)` |
| 48 | `isFeatureAllowedInLowPowerStandby` | `boolean` | stub `Bool(true)` |
| 49 | `acquireLowPowerStandbyPorts` | `void` | stub `Void` |
| 50 | `releaseLowPowerStandbyPorts` | `void` | stub `Void` |
| 51 | `getActiveLowPowerStandbyPorts` | `List<LowPowerStandbyPortDescription>` | stub `EmptyList` |
| 52 | `reboot` | `void` | `power::PowerManagerCore::reboot` |
| 53 | `rebootSafeMode` | `void` | `power::PowerManagerCore::reboot_safe_mode` |
| 54 | `shutdown` | `void` | `power::PowerManagerCore::shutdown` |
| 55 | `crash` | `void` | `power::PowerManagerCore::crash` |
| 56 | `getLastShutdownReason` | `int` | `power::PowerManagerCore::get_last_shutdown_reason` |
| 57 | `getLastSleepReason` | `int` | `power::PowerManagerCore::last_sleep_reason` |
| 58 | `setStayOnSetting` | `void` | `power::PowerManagerCore::set_stay_on_setting` |
| 59 | `boostScreenBrightness` | `void` | `power::PowerManagerCore::boost_screen_brightness` |
| 60 | `oneway acquireWakeLockAsync` | `void` | `power::PowerManagerCore::acquire_wake_lock` |
| 61 | `oneway releaseWakeLockAsync` | `void` | `power::PowerManagerCore::release_wake_lock` |
| 62 | `oneway updateWakeLockUidsAsync` | `void` | `power::PowerManagerCore::update_wake_lock_uids` |
| 63 | `isScreenBrightnessBoosted` | `boolean` | `power::PowerManagerCore::is_screen_brightness_boosted` |
| 64 | `setAttentionLight` | `void` | `power::PowerManagerCore::set_attention_light` |
| 65 | `setDozeAfterScreenOff` | `void` | stub `Void` |
| 66 | `isAmbientDisplayAvailable` | `boolean` | `power::PowerManagerCore::is_ambient_display_available` |
| 67 | `suppressAmbientDisplay` | `void` | `power::PowerManagerCore::suppress_ambient_display` |
| 68 | `oneway suppressAmbientDisplayBehavior` | `void` | stub `Void` |
| 69 | `isAmbientDisplaySuppressedForToken` | `boolean` | `power::PowerManagerCore::is_ambient_display_suppressed_for_token` |
| 70 | `isAmbientDisplaySuppressed` | `boolean` | `power::PowerManagerCore::is_ambient_display_suppressed` |
| 71 | `isAmbientDisplaySuppressedForTokenByApp` | `boolean` | stub `Bool(false)` |
| 72 | `forceSuspend` | `boolean` | stub `Bool(false)` |

### `android.os.IUserManager` (service `user`, 107 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `getCredentialOwnerProfile` | `int` | stub `Int(0)` |
| 2 | `getProfileParentId` | `int` | `user::UserManagerCore::get_profile_parent_id` |
| 3 | `createUserWithThrow` | `UserInfo` | `user::UserManagerCore::create_user` |
| 4 | `preCreateUserWithThrow` | `UserInfo` | stub `Throw(ServiceSpecific(6))` |
| 5 | `createProfileForUserWithThrow` | `UserInfo` | stub `Throw(ServiceSpecific(6))` |
| 6 | `createRestrictedProfileWithThrow` | `UserInfo` | stub `Throw(ServiceSpecific(6))` |
| 7 | `getPreInstallableSystemPackages` | `String[]` | stub `Null` |
| 8 | `setUserEnabled` | `void` | stub `Void` |
| 9 | `setUserAdmin` | `void` | stub `Void` |
| 10 | `revokeUserAdmin` | `void` | stub `Void` |
| 11 | `evictCredentialEncryptionKey` | `void` | stub `Void` |
| 12 | `removeUser` | `boolean` | `user::UserManagerCore::remove_user` |
| 13 | `removeUserEvenWhenDisallowed` | `boolean` | stub `Bool(false)` |
| 14 | `getUserRemovability` | `int` | stub `Int(0)` |
| 15 | `setUserName` | `void` | `user::UserManagerCore::set_user_name` |
| 16 | `setUserIcon` | `void` | stub `Void` |
| 17 | `getUserIcon` | `ParcelFileDescriptor` | stub `Null` |
| 18 | `getPrimaryUser` | `UserInfo` | `user::UserManagerCore::get_primary_user` |
| 19 | `getMainUserId` | `int` | `user::UserManagerCore::get_main_user_id` |
| 20 | `isMainUser` | `boolean` | `user::UserManagerCore::is_main_user` |
| 21 | `getCommunalProfileId` | `int` | stub `Int(-10000)` |
| 22 | `getPreviousUserToEnterForeground` | `int` | stub `Int(-10000)` |
| 23 | `getUsers` | `List<UserInfo>` | `user::UserManagerCore::get_users` |
| 24 | `getProfiles` | `List<UserInfo>` | `user::UserManagerCore::get_profiles` |
| 25 | `getProfileIds` | `int[]` | `user::UserManagerCore::get_profile_ids` |
| 26 | `isUserTypeEnabled` | `boolean` | `user::UserManagerCore::is_user_type_enabled` |
| 27 | `getCurrentAllowedNumberOfUsers` | `int` | stub `Int(1)` |
| 28 | `canAddMoreUsersOfType` | `boolean` | `user::UserManagerCore::remaining_creatable_user_count` |
| 29 | `getRemainingCreatableUserCount` | `int` | `user::UserManagerCore::remaining_creatable_user_count` |
| 30 | `getRemainingCreatableProfileCount` | `int` | stub `Int(0)` |
| 31 | `canAddMoreProfilesToUser` | `boolean` | stub `Bool(false)` |
| 32 | `getProfileParent` | `UserInfo` | `user::UserManagerCore::get_profile_parent` |
| 33 | `isSameProfileGroup` | `boolean` | `user::UserManagerCore::is_same_profile_group` |
| 34 | `isHeadlessSystemUserMode` | `boolean` | `user::UserManagerCore::is_headless_system_user_mode` |
| 35 | `isUserOfType` | `boolean` | `user::UserManagerCore::is_user_of_type` |
| 36 | `getUserInfo` | `UserInfo` | `user::UserManagerCore::get_user_info` |
| 37 | `getUserPropertiesCopy` | `UserProperties` | stub `Null` |
| 38 | `getUserAccount` | `String` | `user::UserManagerCore::get_user_account` |
| 39 | `setUserAccount` | `void` | `user::UserManagerCore::set_user_account` |
| 40 | `getUserCreationTime` | `long` | `user::UserManagerCore::get_user_creation_time` |
| 41 | `getUserSwitchability` | `int` | `user::UserManagerCore::get_user_switchability` |
| 42 | `isUserSwitcherEnabled` | `boolean` | `user::UserManagerCore::is_user_switcher_enabled` |
| 43 | `getUserLogoutability` | `int` | `user::UserManagerCore::get_user_logoutability` |
| 44 | `isRestricted` | `boolean` | `user::UserManagerCore::is_restricted` |
| 45 | `canHaveRestrictedProfile` | `boolean` | stub `Bool(false)` |
| 46 | `canAddPrivateProfile` | `boolean` | stub `Bool(false)` |
| 47 | `getUserSerialNumber` | `int` | `user::UserManagerCore::get_user_serial_number` |
| 48 | `getUserHandle` | `int` | `user::UserManagerCore::get_user_handle` |
| 49 | `getUserRestrictionSource` | `int` | `user::UserManagerCore::get_user_restriction_source` |
| 50 | `getUserRestrictionSources` | `List<UserManager.EnforcingUser>` | stub `EmptyList` |
| 51 | `getUserRestrictions` | `Bundle` | `user::UserManagerCore::get_user_restrictions` |
| 52 | `hasBaseUserRestriction` | `boolean` | `user::UserManagerCore::has_base_user_restriction` |
| 53 | `hasUserRestriction` | `boolean` | `user::UserManagerCore::has_user_restriction` |
| 54 | `hasUserRestrictionOnAnyUser` | `boolean` | `user::UserManagerCore::has_user_restriction_on_any_user` |
| 55 | `isSettingRestrictedForUser` | `boolean` | stub `Bool(false)` |
| 56 | `addUserRestrictionsListener` | `void` | stub `Void` |
| 57 | `setUserRestriction` | `void` | `user::UserManagerCore::set_user_restriction` |
| 58 | `setApplicationRestrictions` | `void` | `user::UserManagerCore::set_application_restrictions` |
| 59 | `getApplicationRestrictions` | `Bundle` | `user::UserManagerCore::get_application_restrictions` |
| 60 | `getApplicationRestrictionsForUser` | `Bundle` | `user::UserManagerCore::get_application_restrictions` |
| 61 | `setDefaultGuestRestrictions` | `void` | `user::UserManagerCore::set_default_guest_restrictions` |
| 62 | `getDefaultGuestRestrictions` | `Bundle` | `user::UserManagerCore::get_default_guest_restrictions` |
| 63 | `removeUserWhenPossible` | `int` | stub `Int(-4)` |
| 64 | `markGuestForDeletion` | `boolean` | stub `Bool(false)` |
| 65 | `getGuestUsers` | `List<UserInfo>` | stub `EmptyList` |
| 66 | `isQuietModeEnabled` | `boolean` | `user::UserManagerCore::is_quiet_mode_enabled` |
| 67 | `createUserWithAttributes` | `UserHandle` | stub `Throw(ServiceSpecific(6))` |
| 68 | `setSeedAccountData` | `void` | stub `Void` |
| 69 | `getSeedAccountName` | `String` | stub `Null` |
| 70 | `getSeedAccountType` | `String` | stub `Null` |
| 71 | `getSeedAccountOptions` | `PersistableBundle` | stub `Null` |
| 72 | `clearSeedAccountData` | `void` | stub `Void` |
| 73 | `someUserHasSeedAccount` | `boolean` | stub `Bool(false)` |
| 74 | `someUserHasAccount` | `boolean` | stub `Bool(false)` |
| 75 | `getProfileType` | `String` | `user::UserManagerCore::get_profile_type` |
| 76 | `isDemoUser` | `boolean` | `user::UserManagerCore::is_demo_user` |
| 77 | `isAdminUser` | `boolean` | `user::UserManagerCore::is_admin_user` |
| 78 | `isPreCreated` | `boolean` | stub `Bool(false)` |
| 79 | `createProfileForUserEvenWhenDisallowedWithThrow` | `UserInfo` | stub `Throw(ServiceSpecific(6))` |
| 80 | `isUserUnlockingOrUnlocked` | `boolean` | `user::UserManagerCore::is_user_unlocking_or_unlocked` |
| 81 | `getUserIconBadgeResId` | `int` | stub `Int(0)` |
| 82 | `getUserBadgeResId` | `int` | stub `Int(0)` |
| 83 | `getUserBadgeNoBackgroundResId` | `int` | stub `Int(0)` |
| 84 | `getUserBadgeLabelResId` | `int` | stub `Int(0)` |
| 85 | `getUserBadgeColorResId` | `int` | stub `Int(0)` |
| 86 | `getUserBadgeDarkColorResId` | `int` | stub `Int(0)` |
| 87 | `getUserStatusBarIconResId` | `int` | stub `Int(0)` |
| 88 | `hasBadge` | `boolean` | stub `Bool(false)` |
| 89 | `getProfileLabelResId` | `int` | stub `Int(0)` |
| 90 | `getProfileAccessibilityLabelResId` | `int` | stub `Int(0)` |
| 91 | `isUserUnlocked` | `boolean` | `user::UserManagerCore::is_user_unlocked` |
| 92 | `isUserRunning` | `boolean` | `user::UserManagerCore::is_user_running` |
| 93 | `isUserForeground` | `boolean` | `user::UserManagerCore::is_user_foreground` |
| 94 | `isUserVisible` | `boolean` | `user::UserManagerCore::is_user_visible` |
| 95 | `getVisibleUsers` | `int[]` | `user::UserManagerCore::get_visible_users` |
| 96 | `getMainDisplayIdAssignedToUser` | `int` | stub `Int(0)` |
| 97 | `isForegroundUserAdmin` | `boolean` | `user::UserManagerCore::is_foreground_user_admin` |
| 98 | `isUserNameSet` | `boolean` | `user::UserManagerCore::is_user_name_set` |
| 99 | `hasRestrictedProfiles` | `boolean` | stub `Bool(false)` |
| 100 | `requestQuietModeEnabled` | `boolean` | stub `Bool(false)` |
| 101 | `getUserName` | `String` | `user::UserManagerCore::get_user_name` |
| 102 | `getUserStartRealtime` | `long` | `user::UserManagerCore::get_user_start_realtime` |
| 103 | `getUserUnlockRealtime` | `long` | `user::UserManagerCore::get_user_unlock_realtime` |
| 104 | `setUserEphemeral` | `boolean` | stub `Bool(false)` |
| 105 | `setBootUser` | `void` | stub `Void` |
| 106 | `getBootUser` | `int` | stub `Int(0)` |
| 107 | `getProfileIdsExcludingHidden` | `int[]` | stub `EmptyArray` |

### `android.app.IAlarmManager` (service `alarm`, 10 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `set` | `void` | `alarm::AlarmManagerCore::set` |
| 2 | `setTime` | `boolean` | `alarm::AlarmManagerCore::set_time` |
| 3 | `setTimeZone` | `void` | `alarm::AlarmManagerCore::set_time_zone` |
| 4 | `remove` | `void` | `alarm::AlarmManagerCore::remove` |
| 5 | `removeAll` | `void` | `alarm::AlarmManagerCore::remove_all` |
| 6 | `getNextWakeFromIdleTime` | `long` | `alarm::AlarmManagerCore::get_next_wake_from_idle_time` |
| 7 | `getNextAlarmClock` | `AlarmManager.AlarmClockInfo` | `alarm::AlarmManagerCore::get_next_alarm_clock` |
| 8 | `canScheduleExactAlarms` | `boolean` | `alarm::AlarmManagerCore::can_schedule_exact_alarms` |
| 9 | `hasScheduleExactAlarm` | `boolean` | `alarm::AlarmManagerCore::has_schedule_exact_alarm_for_user` |
| 10 | `getConfigVersion` | `int` | stub `Int(0)` |

### `android.app.job.IJobScheduler` (service `jobscheduler`, 19 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `schedule` | `int` | `job::JobSchedulerCore::schedule` |
| 2 | `enqueue` | `int` | `job::JobSchedulerCore::enqueue` |
| 3 | `scheduleAsPackage` | `int` | `job::JobSchedulerCore::schedule_as_package` |
| 4 | `cancel` | `void` | `job::JobSchedulerCore::cancel` |
| 5 | `cancelAll` | `void` | `job::JobSchedulerCore::cancel_all` |
| 6 | `cancelAllInNamespace` | `void` | `job::JobSchedulerCore::cancel_all_in_namespace` |
| 7 | `getAllPendingJobs` | `Map<String, ParceledListSlice<JobInfo>>` | `job::JobSchedulerCore::get_all_pending_jobs` |
| 8 | `getAllPendingJobsInNamespace` | `ParceledListSlice<JobInfo>` | `job::JobSchedulerCore::get_all_pending_jobs_in_namespace` |
| 9 | `getPendingJob` | `JobInfo` | `job::JobSchedulerCore::get_pending_job` |
| 10 | `getPendingJobReason` | `int` | `job::JobSchedulerCore::get_pending_job_reasons` |
| 11 | `getPendingJobReasons` | `int[]` | `job::JobSchedulerCore::get_pending_job_reasons` |
| 12 | `getPendingJobReasonsHistory` | `List<PendingJobReasonsInfo>` | stub `EmptyList` |
| 13 | `canRunUserInitiatedJobs` | `boolean` | `job::JobSchedulerCore::can_run_user_initiated_jobs` |
| 14 | `hasRunUserInitiatedJobsPermission` | `boolean` | `job::JobSchedulerCore::can_run_user_initiated_jobs` |
| 15 | `getStartedJobs` | `List<JobInfo>` | `job::JobSchedulerCore::get_started_jobs` |
| 16 | `getAllJobSnapshots` | `ParceledListSlice` | stub `EmptyList` |
| 17 | `registerUserVisibleJobObserver` | `void` | stub `Void` |
| 18 | `unregisterUserVisibleJobObserver` | `void` | stub `Void` |
| 19 | `notePendingUserRequestedAppStop` | `void` | stub `Void` |

### `android.content.IClipboard` (service `clipboard`, 12 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `setPrimaryClip` | `void` | `clipboard::ClipboardCore::set_primary_clip` |
| 2 | `setPrimaryClipAsPackage` | `void` | `clipboard::ClipboardCore::set_primary_clip_as_package` |
| 3 | `clearPrimaryClip` | `void` | `clipboard::ClipboardCore::clear_primary_clip` |
| 4 | `getPrimaryClip` | `ClipData` | `clipboard::ClipboardCore::get_primary_clip` |
| 5 | `getPrimaryClipDescription` | `ClipDescription` | `clipboard::ClipboardCore::get_primary_clip_description` |
| 6 | `hasPrimaryClip` | `boolean` | `clipboard::ClipboardCore::has_primary_clip` |
| 7 | `addPrimaryClipChangedListener` | `void` | `clipboard::ClipboardCore::add_primary_clip_changed_listener` |
| 8 | `removePrimaryClipChangedListener` | `void` | `clipboard::ClipboardCore::remove_primary_clip_changed_listener` |
| 9 | `hasClipboardText` | `boolean` | `clipboard::ClipboardCore::has_clipboard_text` |
| 10 | `getPrimaryClipSource` | `String` | `clipboard::ClipboardCore::get_primary_clip_source` |
| 11 | `areClipboardAccessNotificationsEnabledForUser` | `boolean` | `clipboard::ClipboardCore::are_clipboard_access_notifications_enabled_for_user` |
| 12 | `setClipboardAccessNotificationsEnabledForUser` | `void` | `clipboard::ClipboardCore::set_clipboard_access_notifications_enabled_for_user` |

### `android.app.IUiModeManager` (service `uimode`, 30 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `addCallback` | `void` | `uimode::UiModeCore::add_callback` |
| 2 | `removeCallback` | `void` | `uimode::UiModeCore::remove_callback` |
| 3 | `enableCarMode` | `void` | `uimode::UiModeCore::enable_car_mode` |
| 4 | `disableCarMode` | `void` | `uimode::UiModeCore::disable_car_mode` |
| 5 | `disableCarModeByCallingPackage` | `void` | `uimode::UiModeCore::disable_car_mode` |
| 6 | `getCurrentModeType` | `int` | `uimode::UiModeCore::get_current_mode_type` |
| 7 | `setNightMode` | `void` | `uimode::UiModeCore::set_night_mode` |
| 8 | `getNightMode` | `int` | `uimode::UiModeCore::get_night_mode` |
| 9 | `setNightModeCustomType` | `void` | `uimode::UiModeCore::set_night_mode_custom_type` |
| 10 | `getNightModeCustomType` | `int` | `uimode::UiModeCore::get_night_mode_custom_type` |
| 11 | `setAttentionModeThemeOverlay` | `void` | `uimode::UiModeCore::set_attention_mode_theme_overlay` |
| 12 | `getAttentionModeThemeOverlay` | `int` | `uimode::UiModeCore::get_attention_mode_theme_overlay` |
| 13 | `setApplicationNightMode` | `void` | `uimode::UiModeCore::set_application_night_mode` |
| 14 | `isUiModeLocked` | `boolean` | `uimode::UiModeCore::is_ui_mode_locked` |
| 15 | `isNightModeLocked` | `boolean` | `uimode::UiModeCore::is_night_mode_locked` |
| 16 | `setNightModeActivatedForCustomMode` | `boolean` | `uimode::UiModeCore::set_night_mode_activated_for_custom_mode` |
| 17 | `setNightModeActivated` | `boolean` | `uimode::UiModeCore::set_night_mode_activated` |
| 18 | `getCustomNightModeStart` | `long` | `uimode::UiModeCore::get_custom_night_mode_start` |
| 19 | `setCustomNightModeStart` | `void` | `uimode::UiModeCore::set_custom_night_mode_start` |
| 20 | `getCustomNightModeEnd` | `long` | `uimode::UiModeCore::get_custom_night_mode_end` |
| 21 | `setCustomNightModeEnd` | `void` | `uimode::UiModeCore::set_custom_night_mode_end` |
| 22 | `requestProjection` | `boolean` | `uimode::UiModeCore::request_projection` |
| 23 | `releaseProjection` | `boolean` | `uimode::UiModeCore::release_projection` |
| 24 | `addOnProjectionStateChangedListener` | `void` | stub `Void` |
| 25 | `removeOnProjectionStateChangedListener` | `void` | stub `Void` |
| 26 | `getProjectingPackages` | `List<String>` | `uimode::UiModeCore::get_projecting_packages` |
| 27 | `getActiveProjectionTypes` | `int` | `uimode::UiModeCore::get_active_projection_types` |
| 28 | `getContrast` | `float` | `uimode::UiModeCore::get_contrast` |
| 29 | `getForceInvertState` | `int` | `uimode::UiModeCore::get_force_invert_state` |
| 30 | `getForceInvertOverrideState` | `int` | `uimode::UiModeCore::get_force_invert_override_state` |

### `android.app.ILocaleManager` (service `locale`, 5 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `setApplicationLocales` | `void` | `uimode::LocaleCore::set_application_locales` |
| 2 | `getApplicationLocales` | `LocaleList` | `uimode::LocaleCore::get_application_locales` |
| 3 | `getSystemLocales` | `LocaleList` | `uimode::LocaleCore::get_system_locales` |
| 4 | `setOverrideLocaleConfig` | `void` | stub `Void` |
| 5 | `getOverrideLocaleConfig` | `LocaleConfig` | stub `Null` |

### `android.os.IBatteryPropertiesRegistrar` (service `batteryproperties`, 2 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `getProperty` | `int` | `battery::BatteryCore::get_property` |
| 2 | `oneway scheduleUpdate` | `void` | stub `Void` |

### `com.android.internal.app.IBatteryStats` (service `batterystats`, 99 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `noteStartSensor` | `void` | stub `Void` |
| 2 | `noteStopSensor` | `void` | stub `Void` |
| 3 | `noteStartVideo` | `void` | stub `Void` |
| 4 | `noteStopVideo` | `void` | stub `Void` |
| 5 | `oneway noteStartAudio` | `void` | stub `Void` |
| 6 | `oneway noteStopAudio` | `void` | stub `Void` |
| 7 | `noteResetVideo` | `void` | stub `Void` |
| 8 | `oneway noteResetAudio` | `void` | stub `Void` |
| 9 | `noteFlashlightOn` | `void` | stub `Void` |
| 10 | `noteFlashlightOff` | `void` | stub `Void` |
| 11 | `noteStartCamera` | `void` | stub `Void` |
| 12 | `noteStopCamera` | `void` | stub `Void` |
| 13 | `noteResetCamera` | `void` | stub `Void` |
| 14 | `noteResetFlashlight` | `void` | stub `Void` |
| 15 | `noteWakeupSensorEvent` | `void` | stub `Void` |
| 16 | `getBatteryUsageStats` | `List<BatteryUsageStats>` | stub `EmptyList` |
| 17 | `isCharging` | `boolean` | `battery::BatteryCore::is_charging` |
| 18 | `computeBatteryTimeRemaining` | `long` | stub `Long(-1)` |
| 19 | `computeChargeTimeRemaining` | `long` | stub `Long(-1)` |
| 20 | `computeBatteryScreenOffRealtimeMs` | `long` | stub `Long(0)` |
| 21 | `getScreenOffDischargeMah` | `long` | stub `Long(0)` |
| 22 | `noteEvent` | `void` | stub `Void` |
| 23 | `noteSyncStart` | `void` | stub `Void` |
| 24 | `noteSyncFinish` | `void` | stub `Void` |
| 25 | `noteJobStart` | `void` | stub `Void` |
| 26 | `noteJobFinish` | `void` | stub `Void` |
| 27 | `noteStartWakelock` | `void` | stub `Void` |
| 28 | `noteStopWakelock` | `void` | stub `Void` |
| 29 | `noteStartWakelockFromSource` | `void` | stub `Void` |
| 30 | `noteChangeWakelockFromSource` | `void` | stub `Void` |
| 31 | `noteStopWakelockFromSource` | `void` | stub `Void` |
| 32 | `noteLongPartialWakelockStart` | `void` | stub `Void` |
| 33 | `noteLongPartialWakelockStartFromSource` | `void` | stub `Void` |
| 34 | `noteLongPartialWakelockFinish` | `void` | stub `Void` |
| 35 | `noteLongPartialWakelockFinishFromSource` | `void` | stub `Void` |
| 36 | `noteVibratorOn` | `void` | stub `Void` |
| 37 | `noteVibratorOff` | `void` | stub `Void` |
| 38 | `noteGpsChanged` | `void` | stub `Void` |
| 39 | `noteGpsSignalQuality` | `void` | stub `Void` |
| 40 | `noteScreenState` | `void` | stub `Void` |
| 41 | `noteScreenBrightness` | `void` | stub `Void` |
| 42 | `noteUserActivity` | `void` | stub `Void` |
| 43 | `noteWakeUp` | `void` | stub `Void` |
| 44 | `noteInteractive` | `void` | stub `Void` |
| 45 | `noteConnectivityChanged` | `void` | stub `Void` |
| 46 | `noteMobileRadioPowerState` | `void` | stub `Void` |
| 47 | `notePhoneOn` | `void` | stub `Void` |
| 48 | `notePhoneOff` | `void` | stub `Void` |
| 49 | `notePhoneSignalStrength` | `void` | stub `Void` |
| 50 | `notePhoneDataConnectionState` | `void` | stub `Void` |
| 51 | `notePhoneState` | `void` | stub `Void` |
| 52 | `noteWifiOn` | `void` | stub `Void` |
| 53 | `noteWifiOff` | `void` | stub `Void` |
| 54 | `noteWifiRunning` | `void` | stub `Void` |
| 55 | `noteWifiRunningChanged` | `void` | stub `Void` |
| 56 | `noteWifiStopped` | `void` | stub `Void` |
| 57 | `noteWifiState` | `void` | stub `Void` |
| 58 | `noteWifiSupplicantStateChanged` | `void` | stub `Void` |
| 59 | `noteWifiRssiChanged` | `void` | stub `Void` |
| 60 | `noteFullWifiLockAcquired` | `void` | stub `Void` |
| 61 | `noteFullWifiLockReleased` | `void` | stub `Void` |
| 62 | `noteWifiScanStarted` | `void` | stub `Void` |
| 63 | `noteWifiScanStopped` | `void` | stub `Void` |
| 64 | `noteWifiMulticastEnabled` | `void` | stub `Void` |
| 65 | `noteWifiMulticastDisabled` | `void` | stub `Void` |
| 66 | `noteFullWifiLockAcquiredFromSource` | `void` | stub `Void` |
| 67 | `noteFullWifiLockReleasedFromSource` | `void` | stub `Void` |
| 68 | `noteWifiScanStartedFromSource` | `void` | stub `Void` |
| 69 | `noteWifiScanStoppedFromSource` | `void` | stub `Void` |
| 70 | `noteWifiBatchedScanStartedFromSource` | `void` | stub `Void` |
| 71 | `noteWifiBatchedScanStoppedFromSource` | `void` | stub `Void` |
| 72 | `noteWifiRadioPowerState` | `void` | stub `Void` |
| 73 | `noteNetworkInterfaceForTransports` | `void` | stub `Void` |
| 74 | `noteNetworkStatsEnabled` | `void` | stub `Void` |
| 75 | `noteDeviceIdleMode` | `void` | stub `Void` |
| 76 | `setBatteryState` | `void` | stub `Void` |
| 77 | `getAwakeTimeBattery` | `long` | stub `Long(0)` |
| 78 | `getAwakeTimePlugged` | `long` | stub `Long(0)` |
| 79 | `noteBleScanStarted` | `void` | stub `Void` |
| 80 | `noteBleScanStopped` | `void` | stub `Void` |
| 81 | `noteBleScanReset` | `void` | stub `Void` |
| 82 | `noteBleScanResults` | `void` | stub `Void` |
| 83 | `getCellularBatteryStats` | `CellularBatteryStats` | stub `Null` |
| 84 | `getWifiBatteryStats` | `WifiBatteryStats` | stub `Null` |
| 85 | `getGpsBatteryStats` | `GpsBatteryStats` | stub `Null` |
| 86 | `getWakeLockStats` | `WakeLockStats` | stub `Null` |
| 87 | `getBluetoothBatteryStats` | `BluetoothBatteryStats` | stub `Null` |
| 88 | `takeUidSnapshot` | `HealthStatsParceler` | stub `Null` |
| 89 | `takeUidSnapshots` | `HealthStatsParceler[]` | stub `EmptyArray` |
| 90 | `oneway takeUidSnapshotsAsync` | `void` | stub `Void` |
| 91 | `oneway noteBluetoothControllerActivity` | `void` | stub `Void` |
| 92 | `oneway noteModemControllerActivity` | `void` | stub `Void` |
| 93 | `oneway noteWifiControllerActivity` | `void` | stub `Void` |
| 94 | `setChargingStateUpdateDelayMillis` | `boolean` | stub `Bool(false)` |
| 95 | `setChargerAcOnline` | `void` | stub `Void` |
| 96 | `setBatteryLevel` | `void` | stub `Void` |
| 97 | `unplugBattery` | `void` | stub `Void` |
| 98 | `resetBattery` | `void` | stub `Void` |
| 99 | `suspendBatteryInput` | `void` | stub `Void` |

### `android.os.IThermalService` (service `thermalservice`, 14 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `registerThermalEventListener` | `boolean` | stub `Bool(true)` |
| 2 | `registerThermalEventListenerWithType` | `boolean` | stub `Bool(true)` |
| 3 | `unregisterThermalEventListener` | `boolean` | stub `Bool(true)` |
| 4 | `getCurrentTemperatures` | `Temperature[]` | stub `EmptyArray` |
| 5 | `getCurrentTemperaturesWithType` | `Temperature[]` | stub `EmptyArray` |
| 6 | `registerThermalStatusListener` | `boolean` | `power::ThermalCore::register_thermal_status_listener` |
| 7 | `unregisterThermalStatusListener` | `boolean` | `power::ThermalCore::unregister_thermal_status_listener` |
| 8 | `getCurrentThermalStatus` | `int` | `power::ThermalCore::get_current_thermal_status` |
| 9 | `getCurrentCoolingDevices` | `CoolingDevice[]` | stub `EmptyArray` |
| 10 | `getCurrentCoolingDevicesWithType` | `CoolingDevice[]` | stub `EmptyArray` |
| 11 | `getThermalHeadroom` | `float` | `power::ThermalCore::get_thermal_headroom` |
| 12 | `getThermalHeadroomThresholds` | `float[]` | stub `EmptyArray` |
| 13 | `registerThermalHeadroomListener` | `boolean` | stub `Bool(true)` |
| 14 | `unregisterThermalHeadroomListener` | `boolean` | stub `Bool(true)` |

### `android.os.IDeviceIdleController` (service `deviceidle`, 22 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `addPowerSaveWhitelistApp` | `void` | `idle::DeviceIdleCore::add_power_save_whitelist_app` |
| 2 | `addPowerSaveWhitelistApps` | `int` | `idle::DeviceIdleCore::add_power_save_whitelist_apps` |
| 3 | `removePowerSaveWhitelistApp` | `void` | `idle::DeviceIdleCore::remove_power_save_whitelist_app` |
| 4 | `removeSystemPowerWhitelistApp` | `void` | `idle::DeviceIdleCore::remove_system_power_whitelist_app` |
| 5 | `restoreSystemPowerWhitelistApp` | `void` | `idle::DeviceIdleCore::restore_system_power_whitelist_app` |
| 6 | `getRemovedSystemPowerWhitelistApps` | `String[]` | `idle::DeviceIdleCore::get_removed_system_power_whitelist_apps` |
| 7 | `getSystemPowerWhitelistExceptIdle` | `String[]` | `idle::DeviceIdleCore::get_system_power_whitelist_except_idle` |
| 8 | `getSystemPowerWhitelist` | `String[]` | `idle::DeviceIdleCore::get_system_power_whitelist` |
| 9 | `getUserPowerWhitelist` | `String[]` | `idle::DeviceIdleCore::get_user_power_whitelist` |
| 10 | `getFullPowerWhitelistExceptIdle` | `String[]` | `idle::DeviceIdleCore::get_full_power_whitelist_except_idle` |
| 11 | `getFullPowerWhitelist` | `String[]` | `idle::DeviceIdleCore::get_full_power_whitelist` |
| 12 | `getAppIdWhitelistExceptIdle` | `int[]` | `idle::DeviceIdleCore::app_id_whitelist_except_idle` |
| 13 | `getAppIdWhitelist` | `int[]` | `idle::DeviceIdleCore::app_id_whitelist` |
| 14 | `getAppIdUserWhitelist` | `int[]` | `idle::DeviceIdleCore::app_id_user_whitelist` |
| 15 | `getAppIdTempWhitelist` | `int[]` | `idle::DeviceIdleCore::app_id_temp_whitelist` |
| 16 | `isPowerSaveWhitelistExceptIdleApp` | `boolean` | `idle::DeviceIdleCore::is_power_save_whitelist_except_idle_app` |
| 17 | `isPowerSaveWhitelistApp` | `boolean` | `idle::DeviceIdleCore::is_power_save_whitelist_app` |
| 18 | `addPowerSaveTempWhitelistApp` | `void` | `idle::DeviceIdleCore::add_power_save_temp_whitelist_app` |
| 19 | `addPowerSaveTempWhitelistAppForMms` | `long` | `idle::DeviceIdleCore::add_power_save_temp_whitelist_app_for_mms` |
| 20 | `addPowerSaveTempWhitelistAppForSms` | `long` | `idle::DeviceIdleCore::add_power_save_temp_whitelist_app_for_sms` |
| 21 | `whitelistAppTemporarily` | `long` | `idle::DeviceIdleCore::whitelist_app_temporarily` |
| 22 | `exitIdle` | `void` | `idle::DeviceIdleCore::exit_idle` |

### `com.android.internal.statusbar.IStatusBarService` (service `statusbar`, 74 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `expandNotificationsPanel` | `void` | `idle::StatusBarCore::expand_notifications_panel` |
| 2 | `collapsePanels` | `void` | `idle::StatusBarCore::collapse_panels` |
| 3 | `togglePanel` | `void` | `idle::StatusBarCore::toggle_panel` |
| 4 | `disable` | `void` | `idle::StatusBarCore::disable` |
| 5 | `disableForUser` | `void` | stub `Void` |
| 6 | `disable2` | `void` | `idle::StatusBarCore::disable2` |
| 7 | `disable2ForUser` | `void` | stub `Void` |
| 8 | `getDisableFlags` | `int[]` | stub `EmptyArray` |
| 9 | `setIcon` | `void` | stub `Void` |
| 10 | `setIconVisibility` | `void` | `idle::StatusBarCore::set_icon_visibility` |
| 11 | `removeIcon` | `void` | stub `Void` |
| 12 | `setImeWindowStatus` | `void` | stub `Void` |
| 13 | `expandSettingsPanel` | `void` | `idle::StatusBarCore::expand_settings_panel` |
| 14 | `registerStatusBar` | `RegisterStatusBarResult` | stub `Null` |
| 15 | `registerStatusBarForAllDisplays` | `Map<String, RegisterStatusBarResult>` | stub `Null` |
| 16 | `onPanelRevealed` | `void` | stub `Void` |
| 17 | `onPanelHidden` | `void` | stub `Void` |
| 18 | `oneway clearNotificationEffects` | `void` | stub `Void` |
| 19 | `onNotificationClick` | `void` | stub `Void` |
| 20 | `onNotificationActionClick` | `void` | stub `Void` |
| 21 | `onNotificationError` | `void` | stub `Void` |
| 22 | `onClearAllNotifications` | `void` | stub `Void` |
| 23 | `onNotificationClear` | `void` | stub `Void` |
| 24 | `onNotificationVisibilityChanged` | `void` | stub `Void` |
| 25 | `onNotificationExpansionChanged` | `void` | stub `Void` |
| 26 | `onNotificationDirectReplied` | `void` | stub `Void` |
| 27 | `onNotificationSmartSuggestionsAdded` | `void` | stub `Void` |
| 28 | `onNotificationSmartReplySent` | `void` | stub `Void` |
| 29 | `onNotificationSettingsViewed` | `void` | stub `Void` |
| 30 | `onNotificationBubbleChanged` | `void` | stub `Void` |
| 31 | `onBubbleMetadataFlagChanged` | `void` | stub `Void` |
| 32 | `hideCurrentInputMethodForBubbles` | `void` | stub `Void` |
| 33 | `grantInlineReplyUriPermission` | `void` | stub `Void` |
| 34 | `oneway clearInlineReplyUriPermissions` | `void` | stub `Void` |
| 35 | `onNotificationFeedbackReceived` | `void` | stub `Void` |
| 36 | `onGlobalActionsShown` | `void` | stub `Void` |
| 37 | `onGlobalActionsHidden` | `void` | stub `Void` |
| 38 | `shutdown` | `void` | stub `Void` |
| 39 | `reboot` | `void` | stub `Void` |
| 40 | `restart` | `void` | stub `Void` |
| 41 | `addTile` | `void` | stub `Void` |
| 42 | `remTile` | `void` | stub `Void` |
| 43 | `clickTile` | `void` | stub `Void` |
| 44 | `handleSystemKey` | `void` | stub `Void` |
| 45 | `getLastSystemKey` | `int` | stub `Int(-1)` |
| 46 | `showPinningEnterExitToast` | `void` | stub `Void` |
| 47 | `showPinningEscapeToast` | `void` | stub `Void` |
| 48 | `showAuthenticationDialog` | `void` | stub `Void` |
| 49 | `onBiometricAuthenticated` | `void` | stub `Void` |
| 50 | `onBiometricHelp` | `void` | stub `Void` |
| 51 | `onBiometricError` | `void` | stub `Void` |
| 52 | `hideAuthenticationDialog` | `void` | stub `Void` |
| 53 | `setBiometicContextListener` | `void` | stub `Void` |
| 54 | `setUdfpsRefreshRateCallback` | `void` | stub `Void` |
| 55 | `showInattentiveSleepWarning` | `void` | stub `Void` |
| 56 | `dismissInattentiveSleepWarning` | `void` | stub `Void` |
| 57 | `startTracing` | `void` | stub `Void` |
| 58 | `stopTracing` | `void` | stub `Void` |
| 59 | `isTracing` | `boolean` | stub `Bool(false)` |
| 60 | `suppressAmbientDisplay` | `void` | stub `Void` |
| 61 | `requestTileServiceListeningState` | `void` | stub `Void` |
| 62 | `requestAddTile` | `void` | stub `Void` |
| 63 | `cancelRequestAddTile` | `void` | stub `Void` |
| 64 | `setNavBarMode` | `void` | stub `Void` |
| 65 | `getNavBarMode` | `int` | stub `Int(0)` |
| 66 | `registerSessionListener` | `void` | stub `Void` |
| 67 | `unregisterSessionListener` | `void` | stub `Void` |
| 68 | `onSessionStarted` | `void` | stub `Void` |
| 69 | `onSessionEnded` | `void` | stub `Void` |
| 70 | `updateMediaTapToTransferSenderDisplay` | `void` | stub `Void` |
| 71 | `updateMediaTapToTransferReceiverDisplay` | `void` | stub `Void` |
| 72 | `registerNearbyMediaDevicesProvider` | `void` | stub `Void` |
| 73 | `unregisterNearbyMediaDevicesProvider` | `void` | stub `Void` |
| 74 | `showRearDisplayDialog` | `void` | stub `Void` |

### `android.app.role.IRoleManager` (service `role`, 30 methods)

| code | method | returns | answer |
|---|---|---|---|
| 1 | `isRoleAvailableAsUser` | `boolean` | `role::RoleManagerCore::is_role_available_as_user` |
| 2 | `isRoleHeldAsUser` | `boolean` | `role::RoleManagerCore::is_role_held_as_user` |
| 3 | `getRoleHoldersAsUser` | `List<String>` | `role::RoleManagerCore::get_role_holders_as_user` |
| 4 | `addRoleHolderAsUser` | `void` | `role::RoleManagerCore::add_role_holder_as_user` |
| 5 | `removeRoleHolderAsUser` | `void` | `role::RoleManagerCore::remove_role_holder_as_user` |
| 6 | `clearRoleHoldersAsUser` | `void` | `role::RoleManagerCore::clear_role_holders_as_user` |
| 7 | `getDefaultApplicationAsUser` | `String` | `role::RoleManagerCore::get_default_application_as_user` |
| 8 | `setDefaultApplicationAsUser` | `void` | `role::RoleManagerCore::set_default_application_as_user` |
| 9 | `getActiveUserForRoleAsUser` | `int` | stub `Int(-10000)` |
| 10 | `setActiveUserForRoleAsUser` | `void` | stub `Void` |
| 11 | `addOnRoleHoldersChangedListenerAsUser` | `void` | `role::RoleManagerCore::add_on_role_holders_changed_listener_as_user` |
| 12 | `removeOnRoleHoldersChangedListenerAsUser` | `void` | `role::RoleManagerCore::remove_on_role_holders_changed_listener_as_user` |
| 13 | `isBypassingRoleQualification` | `boolean` | `role::RoleManagerCore::is_bypassing_role_qualification` |
| 14 | `setBypassingRoleQualification` | `void` | `role::RoleManagerCore::set_bypassing_role_qualification` |
| 15 | `isRoleFallbackEnabledAsUser` | `boolean` | `role::RoleManagerCore::is_role_fallback_enabled_as_user` |
| 16 | `setRoleFallbackEnabledAsUser` | `void` | `role::RoleManagerCore::set_role_fallback_enabled_as_user` |
| 17 | `setRoleNamesFromControllerAsUser` | `void` | stub `Void` |
| 18 | `addRoleHolderFromControllerAsUser` | `boolean` | stub `Bool(false)` |
| 19 | `removeRoleHolderFromControllerAsUser` | `boolean` | stub `Bool(false)` |
| 20 | `getHeldRolesFromControllerAsUser` | `List<String>` | `role::RoleManagerCore::get_held_roles_from_controller_as_user` |
| 21 | `getBrowserRoleHolder` | `String` | `role::RoleManagerCore::get_browser_role_holder` |
| 22 | `setBrowserRoleHolder` | `boolean` | `role::RoleManagerCore::set_browser_role_holder` |
| 23 | `getSmsRoleHolder` | `String` | `role::RoleManagerCore::get_sms_role_holder` |
| 24 | `getEmergencyRoleHolder` | `String` | `role::RoleManagerCore::get_emergency_role_holder` |
| 25 | `isRoleVisibleAsUser` | `boolean` | `role::RoleManagerCore::is_role_visible_as_user` |
| 26 | `isApplicationVisibleForRoleAsUser` | `boolean` | `role::RoleManagerCore::is_application_visible_for_role_as_user` |
| 27 | `getDefaultHoldersForTestAsUser` | `List<String>` | `role::RoleManagerCore::get_default_holders_for_test_as_user` |
| 28 | `setDefaultHoldersForTestAsUser` | `void` | `role::RoleManagerCore::set_default_holders_for_test_as_user` |
| 29 | `isRoleVisibleForTestAsUser` | `boolean` | stub `Bool(false)` |
| 30 | `setRoleVisibleForTestAsUser` | `void` | `role::RoleManagerCore::set_role_visible_for_test_as_user` |

### `android.view.accessibility.IAccessibilityManager` (service `accessibility`, 51 methods)

accessibility is disabled: `addClient` returns state flags 0 (`STATE_FLAG_ACCESSIBILITY_ENABLED`=1, `TOUCH_EXPLORATION_ENABLED`=2 are never set); events are accepted and dropped.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `oneway interrupt` | `void` | stub `Void` |
| 2 | `oneway sendAccessibilityEvent` | `void` | stub `Void` |
| 3 | `addClient` | `long` | stub `Long(0)` |
| 4 | `removeClient` | `boolean` | stub `Bool(true)` |
| 5 | `getInstalledAccessibilityServiceList` | `ParceledListSlice<AccessibilityServiceInfo>` | stub `EmptyList` |
| 6 | `getEnabledAccessibilityServiceList` | `List<AccessibilityServiceInfo>` | stub `EmptyList` |
| 7 | `addAccessibilityInteractionConnection` | `int` | stub `Int(-1)` |
| 8 | `removeAccessibilityInteractionConnection` | `void` | stub `Void` |
| 9 | `setPictureInPictureActionReplacingConnection` | `void` | stub `Void` |
| 10 | `registerUiTestAutomationService` | `void` | stub `Void` |
| 11 | `unregisterUiTestAutomationService` | `void` | stub `Void` |
| 12 | `getWindowToken` | `IBinder` | stub `Null` |
| 13 | `notifyAccessibilityButtonClicked` | `void` | stub `Void` |
| 14 | `notifyAccessibilityButtonLongClicked` | `void` | stub `Void` |
| 15 | `notifyAccessibilityButtonVisibilityChanged` | `void` | stub `Void` |
| 16 | `performAccessibilityShortcut` | `void` | stub `Void` |
| 17 | `getAccessibilityShortcutTargets` | `List<String>` | stub `EmptyList` |
| 18 | `sendFingerprintGesture` | `boolean` | stub `Bool(false)` |
| 19 | `getAccessibilityWindowId` | `int` | stub `Int(-1)` |
| 20 | `getRecommendedTimeoutMillis` | `long` | stub `Long(0)` |
| 21 | `oneway registerSystemAction` | `void` | stub `Void` |
| 22 | `oneway unregisterSystemAction` | `void` | stub `Void` |
| 23 | `oneway setMagnificationConnection` | `void` | stub `Void` |
| 24 | `associateEmbeddedHierarchy` | `void` | stub `Void` |
| 25 | `disassociateEmbeddedHierarchy` | `void` | stub `Void` |
| 26 | `getFocusStrokeWidth` | `int` | stub `Int(0)` |
| 27 | `getFocusColor` | `int` | stub `Int(0)` |
| 28 | `isAudioDescriptionByDefaultEnabled` | `boolean` | stub `Bool(false)` |
| 29 | `setSystemAudioCaptioningEnabled` | `void` | stub `Void` |
| 30 | `isSystemAudioCaptioningUiEnabled` | `boolean` | stub `Bool(false)` |
| 31 | `setSystemAudioCaptioningUiEnabled` | `void` | stub `Void` |
| 32 | `oneway setAccessibilityWindowAttributes` | `void` | stub `Void` |
| 33 | `registerProxyForDisplay` | `boolean` | stub `Bool(false)` |
| 34 | `unregisterProxyForDisplay` | `boolean` | stub `Bool(false)` |
| 35 | `injectInputEventToInputFilter` | `void` | stub `Void` |
| 36 | `startFlashNotificationSequence` | `boolean` | stub `Bool(false)` |
| 37 | `stopFlashNotificationSequence` | `boolean` | stub `Bool(false)` |
| 38 | `startFlashNotificationEvent` | `boolean` | stub `Bool(false)` |
| 39 | `isAccessibilityTargetAllowed` | `boolean` | stub `Bool(true)` |
| 40 | `sendRestrictedDialogIntent` | `boolean` | stub `Bool(false)` |
| 41 | `isAccessibilityServiceWarningRequired` | `boolean` | stub `Bool(false)` |
| 42 | `getWindowTransformationSpec` | `WindowTransformationSpec` | stub `Null` |
| 43 | `attachAccessibilityOverlayToDisplay` | `void` | stub `Void` |
| 44 | `oneway notifyQuickSettingsTilesChanged` | `void` | stub `Void` |
| 45 | `oneway enableShortcutsForTargets` | `void` | stub `Void` |
| 46 | `getA11yFeatureToTileMap` | `Bundle` | stub `EmptyBundle` |
| 47 | `registerUserInitializationCompleteCallback` | `void` | stub `Void` |
| 48 | `unregisterUserInitializationCompleteCallback` | `void` | stub `Void` |
| 49 | `enableTrustedAccessibilityService` | `boolean` | stub `Bool(false)` |
| 50 | `setTrustedAccessibilityServiceForTesting` | `void` | stub `Void` |
| 51 | `oneway enableMagnificationAndZoomIn` | `void` | stub `Void` |

### `android.view.autofill.IAutoFillManager` (service `autofill`, 30 methods)

autofill is disabled: every IResultReceiver call is answered with `send(code, null)` where code 0 = false/disabled, `startSession` -> `NO_SESSION` (Integer.MAX_VALUE).

| code | method | returns | answer |
|---|---|---|---|
| 1 | `addClient` | `void` | stub `ResultCode(0)` |
| 2 | `removeClient` | `void` | stub `Void` |
| 3 | `startSession` | `void` | stub `ResultCode(2147483647)` |
| 4 | `getFillEventHistory` | `void` | stub `ResultCode(0)` |
| 5 | `restoreSession` | `void` | stub `ResultCode(0)` |
| 6 | `updateSession` | `void` | stub `Void` |
| 7 | `setAutofillFailure` | `void` | stub `Void` |
| 8 | `setViewAutofilled` | `void` | stub `Void` |
| 9 | `finishSession` | `void` | stub `Void` |
| 10 | `cancelSession` | `void` | stub `Void` |
| 11 | `setAuthenticationResult` | `void` | stub `Void` |
| 12 | `setHasCallback` | `void` | stub `Void` |
| 13 | `disableOwnedAutofillServices` | `void` | stub `Void` |
| 14 | `isServiceSupported` | `void` | stub `ResultCode(0)` |
| 15 | `isServiceEnabled` | `void` | stub `ResultCode(0)` |
| 16 | `onPendingSaveUi` | `void` | stub `Void` |
| 17 | `getUserData` | `void` | stub `ResultCode(0)` |
| 18 | `getUserDataId` | `void` | stub `ResultCode(0)` |
| 19 | `setUserData` | `void` | stub `Void` |
| 20 | `isFieldClassificationEnabled` | `void` | stub `ResultCode(0)` |
| 21 | `getAutofillServiceComponentName` | `void` | stub `ResultCode(0)` |
| 22 | `getAvailableFieldClassificationAlgorithms` | `void` | stub `ResultCode(0)` |
| 23 | `getDefaultFieldClassificationAlgorithm` | `void` | stub `ResultCode(0)` |
| 24 | `setAugmentedAutofillWhitelist` | `void` | stub `ResultCode(0)` |
| 25 | `notifyNotExpiringResponseDuringAuth` | `void` | stub `Void` |
| 26 | `notifyViewEnteredIgnoredDuringAuthCount` | `void` | stub `Void` |
| 27 | `setAutofillIdsAttemptedForRefill` | `void` | stub `Void` |
| 28 | `notifyImeAnimationStart` | `void` | stub `Void` |
| 29 | `notifyImeAnimationEnd` | `void` | stub `Void` |
| 30 | `autofillRemoteApp` | `void` | stub `Void` |

### `android.view.contentcapture.IContentCaptureManager` (service `content_capture`, 13 methods)

content capture is disabled: `startSession` answers `STATE_DISABLED|STATE_NO_SERVICE` (0x14), `isContentCaptureFeatureEnabled` answers `RESULT_CODE_FALSE` (2).

| code | method | returns | answer |
|---|---|---|---|
| 1 | `startSession` | `void` | stub `ResultCode(20)` |
| 2 | `finishSession` | `void` | stub `Void` |
| 3 | `getServiceComponentName` | `void` | stub `ResultCode(0)` |
| 4 | `removeData` | `void` | stub `Void` |
| 5 | `shareData` | `void` | stub `Void` |
| 6 | `isContentCaptureFeatureEnabled` | `void` | stub `ResultCode(2)` |
| 7 | `getServiceSettingsActivity` | `void` | stub `ResultCode(0)` |
| 8 | `getContentCaptureConditions` | `void` | stub `ResultCode(0)` |
| 9 | `resetTemporaryService` | `void` | stub `Void` |
| 10 | `setTemporaryService` | `void` | stub `Void` |
| 11 | `setDefaultServiceEnabled` | `void` | stub `Void` |
| 12 | `registerContentCaptureOptionsCallback` | `void` | stub `Void` |
| 13 | `onLoginDetected` | `void` | stub `Void` |

### `com.android.internal.appwidget.IAppWidgetService` (service `appwidget`, 37 methods)

no widget host and no providers: queries are empty, binds fail.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `startListening` | `ParceledListSlice` | stub `EmptyList` |
| 2 | `stopListening` | `void` | stub `Void` |
| 3 | `allocateAppWidgetId` | `int` | stub `Int(0)` |
| 4 | `deleteAppWidgetId` | `void` | stub `Void` |
| 5 | `deleteHost` | `void` | stub `Void` |
| 6 | `deleteAllHosts` | `void` | stub `Void` |
| 7 | `getAppWidgetViews` | `RemoteViews` | stub `Null` |
| 8 | `getAppWidgetIdsForHost` | `int[]` | stub `EmptyArray` |
| 9 | `setAppWidgetHidden` | `void` | stub `Void` |
| 10 | `createAppWidgetConfigIntentSender` | `IntentSender` | stub `Null` |
| 11 | `updateAppWidgetIds` | `void` | stub `Void` |
| 12 | `updateAppWidgetOptions` | `void` | stub `Void` |
| 13 | `getAppWidgetOptions` | `Bundle` | stub `Null` |
| 14 | `partiallyUpdateAppWidgetIds` | `void` | stub `Void` |
| 15 | `updateAppWidgetProvider` | `void` | stub `Void` |
| 16 | `updateAppWidgetProviderInfo` | `void` | stub `Void` |
| 17 | `notifyAppWidgetViewDataChanged` | `void` | stub `Void` |
| 18 | `getInstalledProvidersForProfile` | `ParceledListSlice` | stub `EmptyList` |
| 19 | `getAppWidgetInfo` | `AppWidgetProviderInfo` | stub `Null` |
| 20 | `hasBindAppWidgetPermission` | `boolean` | stub `Bool(false)` |
| 21 | `setBindAppWidgetPermission` | `void` | stub `Void` |
| 22 | `bindAppWidgetId` | `boolean` | stub `Bool(false)` |
| 23 | `bindRemoteViewsService` | `boolean` | stub `Bool(false)` |
| 24 | `notifyProviderInheritance` | `void` | stub `Void` |
| 25 | `getMaxBitmapMemory` | `int` | stub `Int(0)` |
| 26 | `getAppWidgetIds` | `int[]` | stub `EmptyArray` |
| 27 | `isBoundWidgetPackage` | `boolean` | stub `Bool(false)` |
| 28 | `requestPinAppWidget` | `boolean` | stub `Bool(false)` |
| 29 | `isRequestPinAppWidgetSupported` | `boolean` | stub `Bool(false)` |
| 30 | `oneway noteAppWidgetTapped` | `void` | stub `Void` |
| 31 | `setWidgetPreview` | `boolean` | stub `Bool(false)` |
| 32 | `getWidgetPreview` | `RemoteViews` | stub `Null` |
| 33 | `removeWidgetPreview` | `void` | stub `Void` |
| 34 | `oneway reportWidgetEvents` | `void` | stub `Void` |
| 35 | `queryAppWidgetEvents` | `ParceledListSlice` | stub `EmptyList` |
| 36 | `isFirstConfigActivityPending` | `boolean` | stub `Bool(false)` |
| 37 | `oneway setConfigActivityComplete` | `void` | stub `Void` |

### `android.app.ISearchManager` (service `search`, 6 methods)

no search provider.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `getSearchableInfo` | `SearchableInfo` | stub `Null` |
| 2 | `getSearchablesInGlobalSearch` | `List<SearchableInfo>` | stub `EmptyList` |
| 3 | `getGlobalSearchActivities` | `List<ResolveInfo>` | stub `EmptyList` |
| 4 | `getGlobalSearchActivity` | `ComponentName` | stub `Null` |
| 5 | `getWebSearchActivity` | `ComponentName` | stub `Null` |
| 6 | `launchAssist` | `void` | stub `Void` |

### `android.content.pm.ILauncherApps` (service `launcherapps`, 42 methods)

LauncherApps is answered by the package core later (activity lists, enabled state); until then the queries are empty. Rubisco shell is the only launcher.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `addOnAppsChangedListener` | `void` | stub `Void` |
| 2 | `removeOnAppsChangedListener` | `void` | stub `Void` |
| 3 | `getLauncherActivities` | `ParceledListSlice` | stub `EmptyList` |
| 4 | `resolveLauncherActivityInternal` | `LauncherActivityInfoInternal` | stub `Null` |
| 5 | `startSessionDetailsActivityAsUser` | `void` | stub `Void` |
| 6 | `startActivityAsUser` | `void` | stub `Void` |
| 7 | `getActivityLaunchIntent` | `PendingIntent` | stub `Null` |
| 8 | `getLauncherUserInfo` | `LauncherUserInfo` | stub `Null` |
| 9 | `getPreInstalledSystemPackages` | `List<String>` | stub `EmptyList` |
| 10 | `getAppMarketActivityIntent` | `IntentSender` | stub `Null` |
| 11 | `getPrivateSpaceSettingsIntent` | `IntentSender` | stub `Null` |
| 12 | `showAppDetailsAsUser` | `void` | stub `Void` |
| 13 | `isPackageEnabled` | `boolean` | stub `Bool(false)` |
| 14 | `getSuspendedPackageLauncherExtras` | `Bundle` | stub `Null` |
| 15 | `isActivityEnabled` | `boolean` | stub `Bool(false)` |
| 16 | `getApplicationInfo` | `ApplicationInfo` | stub `Null` |
| 17 | `getAppUsageLimit` | `LauncherApps.AppUsageLimit` | stub `Null` |
| 18 | `getShortcuts` | `ParceledListSlice` | stub `EmptyList` |
| 19 | `pinShortcuts` | `void` | stub `Void` |
| 20 | `startShortcut` | `boolean` | stub `Bool(false)` |
| 21 | `getShortcutIconResId` | `int` | stub `Int(0)` |
| 22 | `getShortcutIconFd` | `ParcelFileDescriptor` | stub `Null` |
| 23 | `hasShortcutHostPermission` | `boolean` | stub `Bool(false)` |
| 24 | `shouldHideFromSuggestions` | `boolean` | stub `Bool(false)` |
| 25 | `getShortcutConfigActivities` | `ParceledListSlice` | stub `EmptyList` |
| 26 | `getShortcutConfigActivityIntent` | `IntentSender` | stub `Null` |
| 27 | `getShortcutIntent` | `PendingIntent` | stub `Null` |
| 28 | `registerPackageInstallerCallback` | `void` | stub `Void` |
| 29 | `getAllSessions` | `ParceledListSlice` | stub `EmptyList` |
| 30 | `registerShortcutChangeCallback` | `void` | stub `Void` |
| 31 | `unregisterShortcutChangeCallback` | `void` | stub `Void` |
| 32 | `cacheShortcuts` | `void` | stub `Void` |
| 33 | `uncacheShortcuts` | `void` | stub `Void` |
| 34 | `getShortcutIconUri` | `String` | stub `Null` |
| 35 | `getActivityOverrides` | `Map<String, LauncherActivityInfoInternal>` | stub `Null` |
| 36 | `registerDumpCallback` | `void` | stub `Void` |
| 37 | `unRegisterDumpCallback` | `void` | stub `Void` |
| 38 | `setArchiveCompatibilityOptions` | `void` | stub `Void` |
| 39 | `getUserProfiles` | `List<UserHandle>` | stub `SingleUserHandleList` |
| 40 | `saveViewCaptureData` | `void` | stub `Void` |
| 41 | `getAvailableShortcuts` | `ParceledListSlice` | stub `EmptyList` |
| 42 | `getActivityLaunchIntentForAllApps` | `ParceledListSlice` | stub `EmptyList` |

### `android.app.IWallpaperManager` (service `wallpaper`, 38 methods)

no wallpaper engine: `getWallpaper` null, `hasNamedWallpaper` false, wallpapers unsupported.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `setWallpaper` | `ParcelFileDescriptor` | stub `Null` |
| 2 | `setWallpaperComponentChecked` | `void` | stub `Void` |
| 3 | `setWallpaperComponent` | `void` | stub `Void` |
| 4 | `setWallpaperDescriptionId` | `void` | stub `Void` |
| 5 | `getWallpaper` | `ParcelFileDescriptor` | stub `Null` |
| 6 | `getWallpaperWithFeature` | `ParcelFileDescriptor` | stub `Null` |
| 7 | `getBitmapCrops` | `List` | stub `EmptyList` |
| 8 | `getCurrentBitmapCrops` | `Bundle` | stub `Null` |
| 9 | `getFutureBitmapCrops` | `List` | stub `EmptyList` |
| 10 | `getBitmapCrop` | `Rect` | stub `Null` |
| 11 | `getWallpaperIdForUser` | `int` | stub `Int(-1)` |
| 12 | `getWallpaperInfo` | `WallpaperInfo` | stub `Null` |
| 13 | `getWallpaperInfoWithFlags` | `WallpaperInfo` | stub `Null` |
| 14 | `getWallpaperInstance` | `WallpaperInstance` | stub `Null` |
| 15 | `getWallpaperInfoFile` | `ParcelFileDescriptor` | stub `Null` |
| 16 | `clearWallpaper` | `void` | stub `Void` |
| 17 | `hasNamedWallpaper` | `boolean` | stub `Bool(false)` |
| 18 | `setDimensionHints` | `void` | stub `Void` |
| 19 | `getWidthHint` | `int` | stub `Int(0)` |
| 20 | `getHeightHint` | `int` | stub `Int(0)` |
| 21 | `setDisplayPadding` | `void` | stub `Void` |
| 22 | `getName` | `String` | stub `Null` |
| 23 | `settingsRestored` | `void` | stub `Void` |
| 24 | `isWallpaperSupported` | `boolean` | stub `Bool(false)` |
| 25 | `isSetWallpaperAllowed` | `boolean` | stub `Bool(false)` |
| 26 | `isWallpaperBackupEligible` | `boolean` | stub `Bool(false)` |
| 27 | `getWallpaperColors` | `WallpaperColors` | stub `Null` |
| 28 | `removeOnLocalColorsChangedListener` | `void` | stub `Void` |
| 29 | `addOnLocalColorsChangedListener` | `void` | stub `Void` |
| 30 | `registerWallpaperColorsCallback` | `void` | stub `Void` |
| 31 | `unregisterWallpaperColorsCallback` | `void` | stub `Void` |
| 32 | `oneway setInAmbientMode` | `void` | stub `Void` |
| 33 | `oneway notifyWakingUp` | `void` | stub `Void` |
| 34 | `notifyGoingToSleep` | `void` | stub `Void` |
| 35 | `oneway setWallpaperDimAmount` | `void` | stub `Void` |
| 36 | `getWallpaperDimAmount` | `float` | stub `Float(0.0)` |
| 37 | `lockScreenWallpaperExists` | `boolean` | stub `Bool(false)` |
| 38 | `isStaticWallpaper` | `boolean` | stub `Bool(true)` |

### `android.app.backup.IBackupManager` (service `backup`, 58 methods)

backup is disabled (`isBackupEnabled` false, `requestBackup` -> `ERROR_BACKUP_NOT_ALLOWED`).

| code | method | returns | answer |
|---|---|---|---|
| 1 | `dataChangedForUser` | `void` | stub `Void` |
| 2 | `dataChanged` | `void` | stub `Void` |
| 3 | `clearBackupDataForUser` | `void` | stub `Void` |
| 4 | `clearBackupData` | `void` | stub `Void` |
| 5 | `initializeTransportsForUser` | `void` | stub `Void` |
| 6 | `restoreAtInstallForUser` | `void` | stub `Void` |
| 7 | `restoreAtInstall` | `void` | stub `Void` |
| 8 | `setBackupEnabledForUser` | `void` | stub `Void` |
| 9 | `setFrameworkSchedulingEnabledForUser` | `void` | stub `Void` |
| 10 | `setBackupEnabled` | `void` | stub `Void` |
| 11 | `setAutoRestoreForUser` | `void` | stub `Void` |
| 12 | `setAutoRestore` | `void` | stub `Void` |
| 13 | `isBackupEnabledForUser` | `boolean` | stub `Bool(false)` |
| 14 | `isBackupEnabled` | `boolean` | stub `Bool(false)` |
| 15 | `setBackupPassword` | `boolean` | stub `Bool(false)` |
| 16 | `hasBackupPassword` | `boolean` | stub `Bool(false)` |
| 17 | `backupNowForUser` | `void` | stub `Void` |
| 18 | `backupNow` | `void` | stub `Void` |
| 19 | `adbBackup` | `void` | stub `Void` |
| 20 | `fullTransportBackupForUser` | `void` | stub `Void` |
| 21 | `adbRestore` | `void` | stub `Void` |
| 22 | `acknowledgeFullBackupOrRestoreForUser` | `void` | stub `Void` |
| 23 | `acknowledgeFullBackupOrRestore` | `void` | stub `Void` |
| 24 | `updateTransportAttributesForUser` | `void` | stub `Void` |
| 25 | `getCurrentTransportForUser` | `String` | stub `Null` |
| 26 | `getCurrentTransport` | `String` | stub `Null` |
| 27 | `getCurrentTransportComponentForUser` | `ComponentName` | stub `Null` |
| 28 | `listAllTransportsForUser` | `String[]` | stub `EmptyArray` |
| 29 | `listAllTransports` | `String[]` | stub `EmptyArray` |
| 30 | `listAllTransportComponentsForUser` | `ComponentName[]` | stub `EmptyArray` |
| 31 | `getTransportWhitelist` | `String[]` | stub `EmptyArray` |
| 32 | `selectBackupTransportForUser` | `String` | stub `Null` |
| 33 | `selectBackupTransport` | `String` | stub `Null` |
| 34 | `selectBackupTransportAsyncForUser` | `void` | stub `Void` |
| 35 | `getConfigurationIntentForUser` | `Intent` | stub `Null` |
| 36 | `getConfigurationIntent` | `Intent` | stub `Null` |
| 37 | `getDestinationStringForUser` | `String` | stub `Null` |
| 38 | `getDestinationString` | `String` | stub `Null` |
| 39 | `getDataManagementIntentForUser` | `Intent` | stub `Null` |
| 40 | `getDataManagementIntent` | `Intent` | stub `Null` |
| 41 | `getDataManagementLabelForUser` | `CharSequence` | stub `Null` |
| 42 | `beginRestoreSessionForUser` | `IRestoreSession` | stub `Null` |
| 43 | `opCompleteForUser` | `void` | stub `Void` |
| 44 | `opComplete` | `void` | stub `Void` |
| 45 | `setBackupServiceActive` | `void` | stub `Void` |
| 46 | `isBackupServiceActive` | `boolean` | stub `Bool(false)` |
| 47 | `isUserReadyForBackup` | `boolean` | stub `Bool(false)` |
| 48 | `getAvailableRestoreTokenForUser` | `long` | stub `Long(0)` |
| 49 | `isAppEligibleForBackupForUser` | `boolean` | stub `Bool(false)` |
| 50 | `filterAppsEligibleForBackupForUser` | `String[]` | stub `EmptyArray` |
| 51 | `requestBackupForUser` | `int` | stub `Int(-2001)` |
| 52 | `requestBackup` | `int` | stub `Int(-2001)` |
| 53 | `cancelBackupsForUser` | `void` | stub `Void` |
| 54 | `cancelBackups` | `void` | stub `Void` |
| 55 | `getUserForAncestralSerialNumber` | `UserHandle` | stub `Null` |
| 56 | `setAncestralSerialNumber` | `void` | stub `Void` |
| 57 | `excludeKeysFromRestore` | `void` | stub `Void` |
| 58 | `reportDelayedRestoreResult` | `void` | stub `Void` |

### `android.print.IPrintManager` (service `print`, 25 methods)

printing is disabled.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `getPrintJobInfos` | `List<PrintJobInfo>` | stub `EmptyList` |
| 2 | `getPrintJobInfo` | `PrintJobInfo` | stub `Null` |
| 3 | `print` | `Bundle` | stub `Null` |
| 4 | `cancelPrintJob` | `void` | stub `Void` |
| 5 | `restartPrintJob` | `void` | stub `Void` |
| 6 | `addPrintJobStateChangeListener` | `void` | stub `Void` |
| 7 | `removePrintJobStateChangeListener` | `void` | stub `Void` |
| 8 | `addPrintServicesChangeListener` | `void` | stub `Void` |
| 9 | `removePrintServicesChangeListener` | `void` | stub `Void` |
| 10 | `getPrintServices` | `List<PrintServiceInfo>` | stub `EmptyList` |
| 11 | `setPrintServiceEnabled` | `void` | stub `Void` |
| 12 | `isPrintServiceEnabled` | `boolean` | stub `Bool(false)` |
| 13 | `addPrintServiceRecommendationsChangeListener` | `void` | stub `Void` |
| 14 | `removePrintServiceRecommendationsChangeListener` | `void` | stub `Void` |
| 15 | `getPrintServiceRecommendations` | `List<RecommendationInfo>` | stub `EmptyList` |
| 16 | `createPrinterDiscoverySession` | `void` | stub `Void` |
| 17 | `startPrinterDiscovery` | `void` | stub `Void` |
| 18 | `stopPrinterDiscovery` | `void` | stub `Void` |
| 19 | `validatePrinters` | `void` | stub `Void` |
| 20 | `startPrinterStateTracking` | `void` | stub `Void` |
| 21 | `getCustomPrinterIcon` | `Icon` | stub `Null` |
| 22 | `stopPrinterStateTracking` | `void` | stub `Void` |
| 23 | `destroyPrinterDiscoverySession` | `void` | stub `Void` |
| 24 | `getBindInstantServiceAllowed` | `boolean` | stub `Bool(false)` |
| 25 | `setBindInstantServiceAllowed` | `void` | stub `Void` |

### `android.content.pm.IShortcutService` (service `shortcut`, 24 methods)

shortcuts are accepted and dropped: set/add/update succeed, get* are empty.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `setDynamicShortcuts` | `boolean` | stub `Bool(true)` |
| 2 | `addDynamicShortcuts` | `boolean` | stub `Bool(true)` |
| 3 | `removeDynamicShortcuts` | `void` | stub `Void` |
| 4 | `removeAllDynamicShortcuts` | `void` | stub `Void` |
| 5 | `updateShortcuts` | `boolean` | stub `Bool(true)` |
| 6 | `requestPinShortcut` | `boolean` | stub `Bool(false)` |
| 7 | `createShortcutResultIntent` | `Intent` | stub `Null` |
| 8 | `disableShortcuts` | `void` | stub `Void` |
| 9 | `enableShortcuts` | `void` | stub `Void` |
| 10 | `getMaxShortcutCountPerActivity` | `int` | stub `Int(15)` |
| 11 | `getRemainingCallCount` | `int` | stub `Int(10)` |
| 12 | `getRateLimitResetTime` | `long` | stub `Long(0)` |
| 13 | `getIconMaxDimensions` | `int` | stub `Int(0)` |
| 14 | `reportShortcutUsed` | `void` | stub `Void` |
| 15 | `resetThrottling` | `void` | stub `Void` |
| 16 | `oneway onApplicationActive` | `void` | stub `Void` |
| 17 | `getBackupPayload` | `byte[]` | stub `EmptyArray` |
| 18 | `applyRestore` | `void` | stub `Void` |
| 19 | `isRequestPinItemSupported` | `boolean` | stub `Bool(false)` |
| 20 | `getShareTargets` | `ParceledListSlice` | stub `EmptyList` |
| 21 | `hasShareTargets` | `boolean` | stub `Bool(false)` |
| 22 | `removeLongLivedShortcuts` | `void` | stub `Void` |
| 23 | `getShortcuts` | `ParceledListSlice` | stub `EmptyList` |
| 24 | `pushDynamicShortcut` | `void` | stub `Void` |

### `com.android.internal.textservice.ITextServicesManager` (service `textservices`, 6 methods)

no spell checker service.

| code | method | returns | answer |
|---|---|---|---|
| 1 | `getCurrentSpellChecker` | `SpellCheckerInfo` | stub `Null` |
| 2 | `getCurrentSpellCheckerSubtype` | `SpellCheckerSubtype` | stub `Null` |
| 3 | `oneway getSpellCheckerService` | `void` | stub `Void` |
| 4 | `oneway finishSpellCheckerService` | `void` | stub `Void` |
| 5 | `isSpellCheckerEnabled` | `boolean` | stub `Bool(false)` |
| 6 | `getEnabledSpellCheckers` | `SpellCheckerInfo[]` | stub `EmptyArray` |

<!-- END GENERATED METHOD TABLES -->
