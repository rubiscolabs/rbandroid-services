# `activity` service (`crates/rbsvc-am`): `android.app.IActivityManager`

The binder face of two finished functional cores: `rbproc` (processes, services, providers, OomAdjuster, uid state) and `rbbcast`
(broadcasts). Wire types are in `crates/rbabi-am` (`docs/abi/android16/am.md`). Reference: Android 16 QPR2 `ActivityManagerService`,
`ActiveServices`, `ContentProviderHelper`, `BroadcastController`, `UidObserverController`.

```
app --binder--> AmBinder (Remotable "activity")
                  |  by-hand codes: rbabi_am::calls decoders          generated ActivityManagerStub<AmService>
                  v                                                        v
              Core::{start_service, bind_service, get_content_provider, broadcast_intent, ...}   (ops.rs)
                  |  Core::run: lock State{ProcessManager, Broadcaster, binder tables} -> call cores -> settle -> unlock -> pump
                  v
   settle: rbproc effects -> translate_pm ----> actions on 3 lanes (Binder: apps/observers/sinks; Zygote; Kernel)
           rbbcast effects -> translate_bc -/        rbproc ProcessReady/Died/UidChanged -> rbbcast (process_attached/died/set_process_state)
                                                     rbbcast StartProcess/SideEffect/TempAllowlist -> rbproc
```

## Files

| file | content |
|---|---|
| `service.rs` | `AmBinder` (the registered `Remotable`), `AmService` (generated-trait implementation), the by-hand method handlers |
| `ops.rs` | the operations (`Core::start_service`, `bind_service`, `get_content_provider`, `broadcast_intent`, ...): decoded args + caller in, result out |
| `core.rs` | `Core`, `State`, `Host`, `AmOptions`; `run`/`settle`/`pump`; effect translation; observers; death handling |
| `stores.rs` | bounded tables of wire `Intent`s / `Bundle`s and the full `ApplicationInfo`/`ServiceInfo`/`ProviderInfo`/`ActivityInfo` behind the cores' `handle`s and `cookie`s; the `rbproc::PackageInfoSource`, `PermissionSource` and `rbbcast::Env` implementations |
| `convert.rs` | `rbabi-*` <-> `rbproc`/`rbbcast` types (Intent, IntentFilter, infos, FilterComparison key) |
| `traits.rs` | the seams: `Clock`, `Scheduler`/`Ticker`, `PackageQuery`, `PermissionQuery`, `ProcessStarter`, `KernelOps`, `BootInfo`, `ProcessEventsSink`, `ProcessDirectory` |
| `zygote.rs`, `kernel.rs`, `timer.rs`, `boot.rs` | real seams: `ZygoteProcessStarter`, `LinuxKernelOps`, `ThreadScheduler`, `DefaultBootInfo` + the sealed memfd of `applicationSharedMemoryFd` |
| `fakes.rs` | in-memory implementations of every seam |
| `install.rs` | registration: `activity` (allowIsolated), `permission`, `processinfo`, dump-only `meminfo`, `gfxinfo`, `dbinfo`, `cpuinfo`, `cacheinfo` (`setSystemProcess`) |

## Use

```rust
let am = ActivityManager::new(Host { clock, scheduler, packages, perms, boot, starter, kernel }, AmOptions::default());
am.add_sink(Arc::new(my_task_adapter));            // ProcessEventsSink
let dir: Arc<dyn ProcessDirectory> = am.process_directory();   // for rbsvc-task
am.install(&service_manager_binder)?;              // addService("activity", ...), "permission", "processinfo", ...
am.system_ready();                                 // broadcasts may start processes
```

Real seams: `ZygoteProcessStarter::new("/dev/socket/zygote")` (the process must run as uid 1000), `LinuxKernelOps::new()`,
`ThreadScheduler::new(Arc::new(SystemClock))`, `DefaultBootInfo::new(Configuration::phone(), &feature_versions, lookup)`
(`feature_versions` must have exactly `PackageManager.SDK_FEATURE_COUNT` entries or apps throw in `bindApplication`).
`PackageQuery`/`PermissionQuery` arrive with the rbpm/rbperm adapters. **Implementations of these traits must not call back into the
activity service** (they run under the state lock).

## Threading and ordering

* One `Mutex<State>`; `Core::run` = lock, call cores, drain both cores' effects to a fixpoint (`settle`), unlock, execute actions (`pump`).
* Actions are pushed to a lane **while the lock is held**, so each lane executes in the cores' order; every call on an app
  (`IApplicationThread`, `IServiceConnection`, `IIntentReceiver`, `IUidObserver`, `IProcessObserver`) is oneway, so draining never
  blocks on an app. The zygote has its own lane (socket round trip); kernel actions (kill, oom_score_adj, freezer) another.
* Feedback re-enters through `run`: the zygote answer (`process_started`/`process_start_failed`), a `DEAD_OBJECT` from any call on a
  thread (`process_died`), a kill (`process_died(pid)` immediately: a process that never attached has no binder death), a failed
  freeze (`freeze_failed`).
* Timers: after every `run` the earliest of `ProcessManager::next_deadline`, `Broadcaster::next_wakeup` and the temp-allowlist expiry
  goes to `Scheduler::arm`; the timer thread calls `Ticker::tick` (`ProcessManager::tick` + `Broadcaster::tick`).
* Process death: `link_to_death` on the `IApplicationThread` binder given to `attachApplication`; the death handler is `process_died(pid)`.
  `rbbcast::process_died` drops that process's registered receivers, `rbproc` its services/providers/connections.

## Handles

`ThreadHandle`/`ConnHandle`/`BinderHandle`/`ExternalToken` are `binder_key(binder)` (address of a local object, `1<<63 | proxy handle`).
`ServiceId` (`ServiceRecord`), `BindingId` (`IntentBindRecord`) and `ProviderConnId` (`ContentProviderConnection`) are exposed to apps as
anonymous local `Token` binders; the tables map them back and are pruned when the core forgets the record. Binders that apps hand us are
kept in a table owned by their pid and released when that process dies. `IntentRef.handle`/`rbbcast::Intent.cookie` are keys in the
bounded intent store (8192 intents, 4096 bundles; a broadcast's intent is dropped 10 minutes after the send unless it is still sticky).

## Method table (`IActivityManager`, 273 methods)

"hand" = decoded by `rbabi_am::calls` (27 because the generator cannot marshal them, 10 because Java peers pass null where the AIDL says
nothing). "gen" = generated stub, implemented in `AmService`. Everything not listed below is `UnsupportedOperationException` from the
generated default.

**Answered with the real semantics (hand):** `getRunningAppProcesses` (own uid only without `REAL_GET_TASKS`), `handleApplicationCrash`
(`ProcessManager::app_crashed`: crash-loop accounting and kill), `registerReceiver`, `registerReceiverWithFeature`, `broadcastIntent`,
`broadcastIntentWithFeature` (null `resultTo`/`map`/`options`, sticky, ordered, `BroadcastOptions` decoded), `finishReceiver` (clears the
"executing receiver" process state), `getContentProvider`, `getContentProviderExternal` (needs `ACCESS_CONTENT_PROVIDERS_EXTERNALLY`),
`publishContentProviders`, `startService` (return conventions and Parcelable exceptions), `stopService`, `bindService`,
`bindServiceInstance`, `publishService`, `setServiceForeground` (notification bytes forwarded to the sink as `NotificationBlob`),
`getMemoryInfo` (`/proc/meminfo`), `getProcessesInErrorState`, `getServices`, `getProcessMemoryInfo` (`/proc/<pid>/statm` RSS),
`getMyMemoryState`, `getCurrentUser` (user 0), `handleApplicationWtf` (logged, never fatal), `handleApplicationStrictModeViolation` (ignored).

**Answered with the real semantics (gen):** `attachApplication`, `finishAttachApplication`, `unregisterReceiver`, `getRegisteredIntentFilters`,
`unbroadcastIntent`, `refContentProvider` (flag `skip_ref_content_provider` ON), `removeContentProvider`, `unstableProviderDied` (pings the
provider binder), `removeContentProviderExternal(AsUser)`, `unbindService`, `unbindFinished`, `serviceDoneExecuting`, `stopServiceToken`,
`getForegroundServiceType`, `peekService`, `registerUidObserver(ForUids)`, `unregisterUidObserver`, `add/removeUidFromObserver`,
`registerProcessObserver`, `unregisterProcessObserver`, `isUidActive`, `getUidProcessState`, `getBindingUidProcessState`,
`getUidProcessCapabilities`, `getPackageProcessState`, `checkPermission(ForDevice)`, `getConfiguration`, `killBackgroundProcesses`
(`KILL_BACKGROUND_PROCESSES`/`RESTART_PACKAGES`), `killAllBackgroundProcesses`, `forceStopPackage(EvenWhenStopping)` (`FORCE_STOP_PACKAGES`),
`killPids`/`killApplicationProcess`/`killUid`/`killUidForPermissionChange`/`killProcessesBelowForeground` (system/shell/root only),
`killApplication`, `crashApplicationWithType(WithExtras)`, `handleIncomingUser`, `backgroundAllowlistUid`, `isProcessFrozen`,
`isBackgroundRestricted`, `getRunningUserIds`, `getCurrentUserId`, `isUserRunning`.

**Neutral values (no subsystem behind them):** `getTasks`, `getRunningServiceConnections`, `getAllRootTaskInfos` (empty list);
`getRecentTasks`, `getHistoricalProcessStartReasons`, `getHistoricalProcessExitReasons`, `queryIntentComponentsForIntentSender` (empty
`ParceledListSlice`); `getFocusedRootTaskInfo`, `getInfoForIntentSender` (null); `noteWakeupAlarm`, `noteAlarmStart/Finish`,
`setActivityLocusContext` (accepted); `getTaskForActivity` -1, `moveActivityTaskToBack` false, `isInLockTaskMode` false,
`getLockTaskModeState` 0, `isTopOfTask` false, `getLaunchedFromUid` -1, `getProcessLimit` -1, `getMemoryTrimLevel` 0, `isUserAMonkey` false,
`isTopActivityImmersive` false, `getRunningExternalApplications` empty, `isAppFreezerSupported/Enabled` true, `getUidFrozenState` all
UNFROZEN, `getBackgroundRestrictionExemptionReason` REASON_DENIED, `getUidLastIdleElapsedTime` -1, `shouldServiceTimeOut`/
`hasServiceTimeLimitExceeded` false, `registerForegroundServiceObserver` false; accepted and ignored: `logFgsApi*`, `closeSystemDialogs`,
`setProcessImportant`, `setHasTopUi`, `setRenderThread`, `setPersistentVrThread`, `showWaitingForDebugger`, `addPackageDependency`,
`registerStrictModeCallback`, `register/unregisterUserSwitchObserver`, `register/unregisterTaskStackListener`,
`register/unregisterUidFrozenStateChangedCallback`, `updateServiceGroup`, `updateServiceBindings`, `notifyCleartextNetwork`,
`scheduleApplicationInfoChanged`, `waitForNetworkStateUpdate`, `killPackageDependents`, `killProcessesWhenImperceptible`, `appNotResponding`,
`setProcessStateSummary`, `addStartInfoTimestamp`, `reportStartInfoViewTimestamps`, `reportOptimizationInfo`, `resetAppErrors`.

**URI grants (not modelled, no grants table):** `checkUriPermission`, `checkContentUriPermissionFull`, `checkUriPermissions` answer
PERMISSION_GRANTED only for root/system, DENIED otherwise; `grantUriPermission`/`revokeUriPermission` are accepted and ignored.
**This breaks sharing a `content://` URI with a grant (`ACTION_SEND`, `FLAG_GRANT_READ_URI_PERMISSION`): a UriGrantsManager adapter is needed.**

**Permission-gated (SecurityException without the permission, else a no-op):** `setDebugApp`/`setAgentApp` (`SET_DEBUG_APP`),
`setAlwaysFinish`, `signalPersistentProcesses`, `setActivityController`/`registerProcessObserver` (`SET_ACTIVITY_WATCHER`), `setProcessLimit`,
`updateConfiguration`/`updatePersistentConfiguration*`/`updateMccMncConfiguration` (`CHANGE_CONFIGURATION`, the configuration is
owned by the task/display adapter), `enableAppFreezer`/`setProcessMemoryTrimLevel` (system only).

**Unsupported (`UnsupportedOperationException`) and why:**
* PendingIntent / IntentSender (needs a `PendingIntentController` core of its own, **not written**; apps that create a `PendingIntent`
  fail): `getIntentSender`, `getIntentSenderWithFeature`, `cancelIntentSender`, `registerIntentSenderCancelListenerEx`,
  `unregisterIntentSenderCancelListener`, `isIntentSenderTargetedToPackage`, `isIntentSenderAnActivity`, `getIntentForIntentSender`,
  `getTagForIntentSender`, `sendIntentSender`, `refreshIntentCreatorToken`.
* Activities and tasks (belong to `IActivityTaskManager` / rbsvc-task; these are legacy entry points): `startActivity*`, `finishActivity`,
  `moveTaskToFront`, `setRequestedOrientation`, `removeTask`, `moveTaskToRootTask`, `setFocusedRootTask`, `getTaskBounds`,
  `startActivityFromRecents`, `startSystemLockTaskMode`, `setTaskResizeable`, `resizeTask`, `updateLockTaskPackages`,
  `cancelTaskWindowTransition`, `suppressResizeConfigChanges`, `unhandledBack`, `startConfirmDeviceCredentialIntent`, `stopAppSwitches`,
  `resumeAppSwitches`.
* Instrumentation (rbproc has `set_instrumentation` but no start/finish flow yet): `startInstrumentation`, `addInstrumentationResults`,
  `finishInstrumentation`.
* Users (rbmisc user core): `switchUser`, `stopUser*`, `startUser*`, `startProfile*`, `unlockUser*`, `logoutUser`, `restartUserInBackground`,
  `setStopUserOnSwitch`, `getSwitching*Message`, `getDisplayIdsForStartingVisibleBackgroundUsers`, `notifyLockedProfile`.
* Backup (`bindBackupAgent`, `backupAgentCreated`, `unbindBackupAgent`), heap/profiling/bugreport (`dumpHeap`, `dumpHeapFinished`,
  `setDumpHeapDebugLimit`, `profileControl`, `startBinderTracking`, `stopBinderTrackingAndDump`, `dumpBitmapsProto`, `requestBugReport*`,
  `requestSystemServerHeapDump`, `getBugreportWhitelistedPackages`, `launchBugReportHandlerApp`, `hang`, `restart`, `shutdown`,
  `performIdleMaintenance`), misc (`openContentUri`, `getMimeTypeFilterAsync`, `clearApplicationUserData`, `stopAppForUser`,
  `finishHeavyWeightApp`, `getProcessPss`, `showBootMessage`, `enterSafeMode`, `bootAnimationComplete`, `setThemeOverlayReady`,
  `setPackageScreenCompatMode`, `makePackageIdle`, `setDeterministicUidIdle`, `sendIdleJobTrigger`, `holdLock`,
  `appNotRespondingViaProvider`, `waitForBroadcastIdle/Barrier`, `forceDelayBroadcastDelivery`, shell-permission delegation,
  `add/removeApplicationStartInfoCompleteListener`, override-permission methods, `noteAppRestrictionEnabled`,
  `frozenBinderTransactionDetected`, `getLifeMonitor`).

## Effect executor (rbproc / rbbcast to the world)

| effect | action |
|---|---|
| rbproc `StartProcess` | Zygote lane: `ProcessStarter::start` (real: `ZygoteProcessStarter`, `AppSpawn` per `ZygoteProcess.startViaZygote`), then `process_started(seq, pid)` / `process_start_failed` |
| `KillProcess`, `SetOomAdj`, `SetSchedGroup`, `Freeze`/`UnfreezeProcess` | Kernel lane: `KernelOps` (real: `kill(2)`, `/proc/<pid>/oom_score_adj`, `cgroup.freeze`); a kill then calls `process_died(pid)`; a failed freeze calls `freeze_failed` |
| `BindApplication` | `rbabi_am::bind_application` (code 5, oneway); `config`/`compat`/`services`/`coreSettings`/`buildSerial`/autofill/content capture/font map/shared-memory fd from `BootInfo` |
| `ScheduleCreateService`, `ScheduleBindService`, `ScheduleUnbindService`, `ScheduleStopService`, `ScheduleInstallProvider`, `UnstableProviderDied`, `ScheduleExit`, `ScheduleCrash`, `RunIsolatedEntryPoint` | generated `ApplicationThreadProxy` (`ScheduleCrash` extras: `serviceclassname`) |
| `ScheduleServiceArgs`, `NotifyContentProviderPublishStatus` | hand-written parcels (`rbabi_am`) |
| `ServiceConnected` | `IServiceConnection.connected(name, binder or null, dead)` by hand (null binder stays null) |
| `ProcessAttached`/`ProcessReady`/`ProcessStartFailed`/`ProcessDied` | `ProcessEventsSink`; `ProcessReady` also `Broadcaster::process_attached` (after the batch), `ProcessDied` also `process_died` and the table cleanup; `IProcessObserver.onProcessStarted/Died` |
| `UidChanged` | `UidObserverController.dispatchUidsChangedForObserver` port (`which` mask, cutpoint, per-uid last state, uid filter), `ProcessEventsSink::uid_changed`; also feeds `uid_foreground` (`procState <= TOP`) to rbbcast |
| `ForegroundActivitiesChanged`/`ForegroundServicesChanged` | `IProcessObserver` |
| `Post/CancelForegroundNotification` | `ProcessEventsSink::foreground_notification` (the request's `Notification` bytes) |
| `AppNotResponding` | kill for `BindApplication`/`ProviderPublish` (`AmOptions::kill_on_startup_anr`), `ProcessEventsSink::anr` |
| rbbcast `DeliverToRegistered` | `scheduleRegisteredReceiver` on the app's thread (hand-written, null data stays null); blocking deliveries set `set_receiving_broadcast` (cleared by `finishReceiver`/ANR) |
| `DeliverToManifest` | `scheduleReceiver` (ActivityInfo from the roster, `BootInfo::compat_info`) |
| `FinishedBroadcast` | `scheduleRegisteredReceiver(resultTo, ..., assumeDelivered)` on the sender's thread, or `IIntentReceiver.performReceive` when the sender is the system |
| `StartProcess` (rbbcast) | `ProcessManager::start_process(hosting BroadcastReceiver, known_to_be_dead)`; refused -> `process_start_failed` |
| `SideEffect` | `PackageRemoved`/`PackageChanged` with `kill_process` -> `force_stop_package`; all forwarded to the sink |
| `TempAllowlist` | `set_uid_allowlisted(true)`, expiry by the timer |
| `Skipped`, `BroadcastCompleted`, `ColdStartAbandoned` | trace only (`AmOptions::trace`) |

## For the integrator (rbsvc-task, rbserver)

* rbtask's `StartProcess` effect -> `ProcessDirectory::start_process(StartRequest::new(&app, HostingRecord::top_activity(..)))`; rbtask's
  inputs to rbproc (`set_top_app`, `set_activity_state`, `set_pending_top_uid`, `touch`, `set_awake`, anything else through
  `with_process_manager`). rbtask learns about processes through `ProcessEventsSink::{process_ready, process_died,
  process_start_failed}` and finds an app's `IApplicationThread` with `ProcessDirectory::application_thread` / `process_by_pid`
  (`scheduleTransaction` is the task adapter's).
* **Background starts:** `rbproc` refuses `startService` for an idle uid ("app is in background uid") unless it is allowlisted
  (`PermissionQuery::background_check_exempt`) or pending-top: the shell must allowlist or `set_pending_top_uid` the apps it starts services for.
* Foreground-service notifications arrive as raw `Notification` bytes (`NotificationBlob`); parsing belongs to the notification adapter.
* `rbserver` wiring: `let am = ActivityManager::new(host, opts); am.install(&cm)?;` replaces the `activity` stub of `Server::build`.
  `DefaultBootInfo::lookup` is `|name| sm::get_service(&cm, name).ok().flatten()`.
* Broadcasts from the system (boot completed, package events): `Core::broadcast_from_system(BroadcastArgs)` with the `rbbcast::helpers::*`.

## Tests (`cargo test -p rbabi-am -p rbsvc-am`; the cargo runner is the VM)

`rbabi-am` 30 unit tests (golden words per type, see `docs/abi/android16/am.md`). `rbsvc-am`: `tests/flows.rs` 17, `tests/more.rs` 8,
`tests/misc.rs` 9, `tests/e2e.rs` 1 (real binder device, real separate app process as uid 10001). The fake app is a `Remotable`
implementing the generated `IApplicationThread` for the supported methods and decoding `bindApplication`, `scheduleServiceArgs`,
`notifyContentProviderPublishStatus` and the receiver calls with independent readers.
Scenarios: attach -> `bindApplication` decoded (config, shared-memory fd, services, providers) -> `finishAttachApplication` ->
`ProcessReady`; attach from nobody (kill); `startService` cold/warm/stop, `("?")` and null returns, parcelable FGS exception (class
and payload), missing-type exception, `setServiceForeground` notification forwarded and cancelled; `bindService` with a null token,
`publishService` (with a binder and with null), `unbindService`; `getContentProvider` cold -> publish -> `notifyContentProviderPublishStatus`
-> refcounts (flag ON branch), warm, unknown, external with and without permission; registered receiver with a plain `sendBroadcast`
(all nulls), deferral while cached, ordered broadcast with `resultTo` and `finishReceiver`, manifest receiver cold start (`500 ms` delay,
implicit-broadcast rule), receiver-executing process state, sticky broadcasts and `unbroadcastIntent`, `BroadcastOptions` temp allowlist;
process death cleaning receivers/uids and double death; uid observer (state, gone) and process observer (started, died) callbacks;
crash accounting kills the process; running processes/services/user queries; neutral/unsupported/permission answers; hand-written
codes agree with the generated tables and all 27 blocked methods are answered; `ZygoteProcessStarter` against `FakeZygote`
(arguments, `seq=`, failure -> `ProcessStartFailed`); `install` against `rbsm` (`activity`, `permission`, `processinfo`, dump binders);
the timer thread; the memfd; `LinuxKernelOps` on a child.

## Deliberately different

* One user (user 0); `userId` accepted and checked (`handleIncomingUser` with `INTERACT_ACROSS_USERS(_FULL)`).
* No `IntentFirewall`, no `StrictMode` handling of reports, no `AppOps` attribution in these paths, no `ANR` dialog: the sink decides.
* `getRunningAppProcesses`/`getServices` use "own uid only unless `REAL_GET_TASKS`" instead of `filterAppAccess`.
* `registerReceiver` from a thread that never attached is a `SecurityException`; `broadcastIntent` from an unknown thread is treated as
  a system caller (as AMS does for a null caller); `startService`/`stopService`/`bindService`/`getContentProvider` with an unknown
  non-null caller thread are `SecurityException`.
* Calling-package validation (`enforceCallingPackage`) is not done.
* `DEBUG_*` extras of `bindApplication` are 0; PlatformCompat change lists are empty.
* rbbcast's `BroadcastCompleted` carries no intent cookie, so broadcast intents are dropped by age (10 min) rather than on completion.

## UNVERIFIED

1. Nothing was compared with a recording of the real `system_server`; the first oracle will be the `rbtap` captures of attach/start/bind.
2. Transaction codes vs the framework dex (see `am.md`).
3. `uid_foreground = uid procState <= PROCESS_STATE_TOP` mirrors `BroadcastQueueImpl`'s `UidObserver(UID_OBSERVER_PROCSTATE, PROCESS_STATE_TOP)`;
   `freezable = pending_freeze || frozen` mirrors `isProcessFreezable`.
4. `onUidProcAdjChanged` is not delivered (rbproc's `UidChange` carries no adj).
5. The zygote path against the **real** zygote (uid 1000, abstract/`/dev/socket/zygote`) is untested: only `FakeZygote`.
6. `getProcessMemoryInfo` fills only the native RSS; `getMemoryInfo` thresholds are 1/16 of RAM (no lmkd minfree).

## Exact changes wanted outside these crates

1. **`rbaidl` generated stubs (`rt::nn` null policy), highest priority.** For every non-`@nullable` `IBinder`/interface/parcelable parameter
   the Java backend passes `null` through; `rt::nn` makes it a `NullPointerException` reply. Real apps send nulls there constantly
   (see `am.md` section 0). Until the generator can pass `Option<&SpIBinder>` / `Option<&T>` for such parameters in `lenient` mode, every service
   whose methods are called with nulls needs hand decoders like `rbabi_am::calls`. Methods of `IActivityManager` affected beyond the 10
   handled by hand: `getIntentSender*` (`token`), `unbroadcastIntent` (`caller`), `startInstrumentation` (`watcher`, `connection`),
   `setProcessImportant` (`token`), `setActivityController`.
2. `crates/rbifaces/map.cfg`: with these lines 11 of the 27 blocked methods are generated (the hand decoders stay for the null
   cases; do **not** remove them) and the types stop being "unmapped":
   ```
   android.app.ContentProviderHolder = rbabi_am::ContentProviderHolder
   android.app.ActivityManager.RunningAppProcessInfo = rbabi_am::RunningAppProcessInfo
   android.app.ActivityManager.RunningServiceInfo = rbabi_am::RunningServiceInfo
   android.app.ActivityManager.ProcessErrorStateInfo = rbabi_am::ProcessErrorStateInfo
   android.app.ActivityManager.MemoryInfo = rbabi_am::MemoryInfo
   android.os.Debug.MemoryInfo = rbabi_am::DebugMemoryInfo
   android.app.ApplicationErrorReport.ParcelableCrashInfo = rbabi_am::CrashInfo
   android.content.pm.UserInfo = rbabi_am::UserInfo
   android.app.WaitResult = rbabi_am::WaitResult
   default android.app.ActivityManager.RunningAppProcessInfo
   default android.app.ActivityManager.MemoryInfo
   ```
   (`rbifaces` then depends on `rbabi-am`; `rbabi-am` must not depend on `rbifaces`, it does not.) `android.app.ServiceStartArgs` and
   `ParceledListSlice<..>` stay unmapped on purpose (the slice is generic).
3. `crates/rbifaces/targets.txt`: add `android.os.IPermissionController` and `android.os.IProcessInfoService` (both hand-written in
   `install.rs` today).
4. `docs/core/rbproc.md` UNVERIFIED: `skipRefContentProvider` is ON in the image; rbproc implements flag-off, the adapter adds the flag-on
   branch (`ContentProviderHolder.noReleaseNeededIfUnstable`, `refContentProvider` early `false`). Moving both into rbproc would remove the duplication.
5. `rbbcast`: an effect or a call that says when an intent is no longer referenced (or `BroadcastCompleted{cookie}`) would let the
   adapter drop its intent store entries exactly.
