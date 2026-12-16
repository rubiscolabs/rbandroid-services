# The rbmisc faces (`crates/rbserver/src/miscface.rs`)

`MiscSystem` holds the `rbmisc` cores (power, alarm, clipboard, uimode, locale, thermal, battery, deviceidle) behind one lock each, a clock
(`Ms` since start; `Now{elapsed, rtc}` for alarms), a `Hosts` object implementing every host trait over a `MiscEnv`, and a binder-identity registry
(`SpIBinder` -> `u64`, with a death link: wake lock, alarm listener, clipboard listener, thermal listener). `build(table, log)` returns the
`TableFace` of one rbmisc table with the real handlers plugged in by method name; every other `Core` method keeps the neutral value
(logged once as `FACE ... NEUTRAL (core not wired)`); stub rows keep the canned reply of the table. A 250 ms timer thread calls `tick`.
`MiscEnv` (`set_env`, default `DefaultMiscEnv`: uid 0/1000/2000 hold everything, apps `WAKE_LOCK`/`ACCESS_NETWORK_STATE`/`RECEIVE_BOOT_COMPLETED`/`USE_EXACT_ALARM`;
a package nobody knows belongs to the caller): permissions, package uid, targetSdk, window focus (clipboard), default IME. `misc_system()` is the host input
(`power().set_*`, `thermal().set_status`, `battery().update`...).

## What is real
| interface (service) | answered by a core / table rows | notes |
|---|---|---|
| `IPowerManager` (`power`) | 24 of 41 core-backed: `acquireWakeLock[WithUid]`, `releaseWakeLock`, `update*`, the `*Async` oneways (same handlers), `isWakeLockLevelSupported[WithDisplayId]`, `userActivity`, `wakeUp`, `goToSleep`, `getBrightnessConstraint`, `isInteractive`, `isDisplayInteractive`, `isPowerSaveMode`, `getPowerSaveState` (PowerSaveState parcel), device-idle getters, `getLastShutdownReason`, `getLastSleepReason`, `setStayOnSetting`, `boostScreenBrightness`, `isScreenBrightnessBoosted`, `isBatterySaverSupported`, `isAmbientDisplayAvailable` | `WorkSource` parsed by hand (uids + names; chains read and dropped). Wake-lock tokens are binder identities with death -> `wake_lock_died`. Effects (screen state, suspend blocker, SCREEN_ON/OFF) are drained, nobody consumes them yet. `reboot`/`shutdown`/`nap`/ambient suppress still neutral. |
| `IAlarmManager` (`alarm`) | 6 of 9: `set` (operation / listener / `AlarmClockInfo` / `WorkSource`), `remove`, `getNextAlarmClock`, `canScheduleExactAlarms`, `setTime`, `setTimeZone` | `Fire` -> `IIntentSender.send` (raw parcel, fill-in intent with `EXTRA_ALARM_COUNT`, null options) or `IAlarmListener.doAlarm(IAlarmCompleteListener)` (a local `alarmComplete` binder calls `alarm_complete`). Not wired: `hasScheduleExactAlarm`, the wake lock the core asks for before sending (`acquire_wakelock_before_send`), `NextAlarmClockChanged` / `ACTION_NEXT_ALARM_CLOCK_CHANGED`, `SetTime` effects. |
| `IClipboard` (`clipboard`) | 9 of 12: set / clear / get / description / has / hasText / source / add+remove listener | real `ClipData` (rbabi-intent) kept per `ClipRef` id; `dispatchPrimaryClipChanged` to listeners. `GrantClipUris`, the "pasted" toast, auto-clear effect are not executed (`tick` clears the core's ref but not the stored `ClipData`: small leak). |
| `IUiModeManager` (`uimode`) | 11 of 28: mode type, night mode get/set, locked flags, custom night type/start/end getters, `setNightModeActivated`, contrast, force-invert state | `ConfigurationChanged` effects are drained (the shell applies them later). |
| `ILocaleManager` (`locale`) | 3 of 3 | `LocaleList` = `writeString8(tags)`. |
| `IThermalService` (`thermalservice`) | 4 of 4 | listeners are registered; `ThermalEffect`s drained (nobody calls `onStatusChange` yet). |
| `IBatteryPropertiesRegistrar` (`batteryproperties`) | 1 of 1: `getProperty` (int status + out `BatteryProperty` typed object: long, String8) | |
| `IDeviceIdleController` (`deviceidle`) | 10 of 22: allowlist add/remove/is/get*, temp allowlist | package app id comes from `MiscEnv::package_uid`. |
| `IUserManager` (`user`) | unchanged: hand-written constants (the one user, `UserInfo`, running/unlocked flags) | NOT yet driven by `UserManagerCore` (0 of 53 core-backed through the core). |

Totals over the 24 tables: 826 methods, 219 core-backed, 68 answered by core-driven handlers + the previous 17 hand-written constants of `user`.

## Not done (still `FACE ... NEUTRAL` or canned)
* `IJobScheduler` (14 core-backed): needs `JobInfo` / `JobWorkItem` / `JobParameters` parcels (the real parcel is kept in `JobInfo::opaque` by the core but the
  constraint fields must be parsed from `JobInfo.writeToParcel`) and a `JobServiceBinder` (bind the app's `JobService`, `IJobService.startJob/stopJob`, `IJobCallback`).
  The core effects (`BindJobService`, `StartJob`, ...) are ready; the AM adapter (`rbsvc-am`) has no public bind facility yet: the trait to define is
  `trait JobServiceBinder { fn bind(&self, component, user) -> Result<SpIBinder>; fn unbind(&self, ..); }` (diff wanted in rbsvc-am: a `bind_service_as_system`).
* `IRoleManager` (24), `IBatteryStats` (the one core-backed `isCharging`; `noteXxx` are canned `Void`), `IStatusBarService` (7), `IUserManager` through its core.
* Neutral inside the interfaces above: `reboot`, `shutdown`, `nap`, ambient-display suppression, `hasScheduleExactAlarm`, `getNextWakeFromIdleTime`, the clipboard
  notification toggles, uimode custom-time setters / projection / car mode, deviceidle exit/temp-allowlist variants and `IDeviceIdleController` listeners.
* Accessibility, autofill, content capture, appwidget, search, launcher apps, wallpaper, backup, print, shortcut, text services: tables only (as before).

## Tests
`cargo test -p rbserver --test miscface` (5; in-process, the client side is hand-built parcels and fake app binders: wake lock acquire/release/permission/WorkSource,
alarm fired through a listener and through a PendingIntent `IIntentSender`, clipboard round trip with `ClipData` + change listener + "No items", uimode/thermal/battery/locale,
deviceidle) and `--test e2e_net` (real binder device in the VM: servicemanager + faces + a second `ProcessState`; the `power` wake lock and the connectivity callback
travel through the driver). The tests serialize on a mutex because the misc system is a process-wide singleton (as in the server) with a test identity override.

## UNVERIFIED
Message/parcel layouts of `PowerSaveState`, `BatteryProperty`, `AlarmClockInfo`, `WorkSource`, `LocaleList` are from source (checked against `writeToParcel`), not
against a recorded real conversation. `IIntentSender.send` code 1 and `IAlarmListener.doAlarm` code 1 come from the AIDL order. `IOnPrimaryClipChangedListener`
code 1. Real apps' behaviour with the rbpi `IIntentSender` for alarm-sent broadcasts is untested (rbpi's `IIntentSender` Remotable is only exercised by its own e2e).

## Update: jobs, users, roles (second pass)
* `IJobScheduler` is real: `rbabi_net::job` (`JobInfo` keeps the exact parcel bytes + parsed scheduling fields, `JobWorkItem`, `JobParameters`), handlers schedule / enqueue /
  scheduleAsPackage / cancel* / getAllPendingJobs[InNamespace] / getPendingJob / getPendingJobReason(s). Execution: core effects -> `JobServiceBinder` (`bind` -> `connected(IJobService)`,
  `unbind`) -> `IJobService.startJob/stopJob` (oneway codes 1/2) with a per-job local `IJobCallback` (acknowledgeStart/Stop, dequeueWork, completeWork, jobFinished, handleAbandonedJob; the
  rest accepted). `AmJobBinder` uses the new additive `rbsvc_am::Core::bind_service_as_system`: rbproc has no system ProcessRecord, so the bind is made through the target package's own
  running process; if it is not running the service is started (zygote spawns it) and the call answers `BIND_SYSTEM_RETRY`, polled every 250 ms (70 tries); `unbind` stops that service again.
  UNVERIFIED against a real WorkManager/SystemJobService; jobs are not persisted across restarts (MemJobStore); constraints are fed by `job_set_network/charging` (default: unmetered, charging, battery ok).
* `IUserManager` goes through `UserManagerCore` (getUsers/getUserInfo/getProfiles/getProfileIds/getProfileType/restrictions Bundle/isUser*/serial/handle/main/primary...), `getUserPropertiesCopy`
  writes `UserProperties` with every property present (`mPropertiesPresent` = bits 0..18) and the Builder defaults (showInSharingSurfaces = SEPARATE). `getProfileType(0)` is "" like
  `UserManagerService` (only profiles return their type string).
* `IRoleManager`: holders, add/remove/clear with `RemoteCallback` (non-null Bundle = success), listeners (`onRoleHoldersChanged`), browser/sms/emergency holder, visibility. HOME seeded from `RB_HOME_PACKAGE`.
* `IBatteryStats.isCharging` from the battery core. Statusbar, battery broadcasts, uimode/thermal/power effect consumers: still not wired (no EffectSink for them yet).

## Update: JobScheduler network constraints follow the default network (2026-12-15)
`rbmisc::job::JobNetwork {connected, validated, metered, roaming, cellular}` replaces the always-unmetered default: `satisfies(NETWORK_TYPE_*)` = a default network with
INTERNET **and VALIDATED**, then ANY / UNMETERED (NOT_METERED) / NOT_ROAMING (NOT_ROAMING capability) / CELLULAR (`TRANSPORT_CELLULAR`); `NETWORK_TYPE_NONE` always runs.
`JobSchedulerCore::set_network_caps` pumps the queue (waiting jobs start, running jobs whose constraint went away get `STOP_REASON_CONSTRAINT_CONNECTIVITY`); `set_network(NetworkState)` stays as the
coarse form. rbserver: `netface::wire_job_network` feeds it from `NetSystem::watch_default_network` (docs/svc/net.md); before the first default network (no NIC) the state is
"none", so a constrained job waits (`getPendingJobReasons` = `CONSTRAINT_CONNECTIVITY`) instead of running. Tests: `job::tests::network_capability_matrix_from_the_default_network`,
`a_constrained_job_waits_for_validation_then_runs_and_stops_when_the_network_goes`, `rbserver::netface::job_net_tests`, `rbsvc-net` `default_network_watchers_follow_validation_and_removal`.
Evidence with a real app: F-Droid's WorkManager `RepoUpdateWorker` (constrained) ran through `SystemJobService` once the NIC was up (docs/SYSTEM.md section 8, "F-Droid repo update").
