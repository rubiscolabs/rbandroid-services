# rbproc: process management core of ActivityManagerService

Functional core (no binder, no threads, no clock, no filesystem) of the parts of Android 16 QPR2's
`ActivityManagerService` that are about **processes**: `ProcessList`/`ProcessRecord`/`UidRecord`, the
app start and attach protocol, `OomAdjuster`, the cached-app trimming and the freezer policy, process
death handling, `ActiveServices` and the content-provider bookkeeping (`ContentProviderHelper`).
Reference: `android/src/frameworks_base/services/core/java/com/android/server/am/*`, app side
`core/java/android/app/ActivityThread.java`.

```
binder adapter (rbserver) --calls--> ProcessManager::method(now, ..) -> small result
                          <--effects- ProcessManager::take_effects() -> Vec<Effect>
Host event loop           -- next_deadline() / tick(now) --> timeouts
```

## Shape of the API

* `ProcessManager::new(Config, Box<dyn PackageInfoSource>, Box<dyn PermissionSource>)`.
* Every mutator takes `now: Millis` (uptime, must not go backwards), appends [`Effect`]s to an internal
  queue and recomputes oom_adj for all processes before returning (the real AMS does it incrementally; the
  result is a pure function of the state and only *changes* are emitted). The queue (instead of `&mut dyn
  Host`) is deliberate: one call fans out into effects for several subsystems and the tests assert on the
  whole ordered list. Drain with `take_effects()` and execute **in order**.
* Timeouts: `next_deadline() -> Option<Millis>`; call `tick(now)` when it is reached (harmless more often).
* Reads: `process(id)`, `find_process(name, uid)`, `process_by_pid`, `process_by_thread`, `lru_processes`,
  `running_app_processes`, `uid_record`, `uid_proc_state`, `is_uid_active`, `uid_capabilities`, `service`,
  `find_service`, `provider`, `provider_connection`, `app_start_mode`, `is_bad_process`.
* Handles: `ProcId` (the `ProcessRecord`, valid before there is a pid), `ServiceId` (the **service token
  binder** the app sees), `BindingId` (the `IntentBindRecord`, the `bindToken`), `ConnId`, `ProviderId`,
  `ProviderConnId` (the `ContentProviderHolder.connection` binder). The adapter owns the mapping to real
  binder objects. Adapter-owned opaque handles: `ThreadHandle` (`IApplicationThread`), `ConnHandle`
  (`IServiceConnection`), `BinderHandle` (published service / `IContentProvider`), `ExternalToken`,
  `NotificationRef`. `IntentRef{key, handle}`: `key` = `Intent.FilterComparison` identity (everything
  but extras), computed by the adapter; `handle` = the parcel.

### Wiring with the other cores (rbtask / rbbcast / rbnotify / rbperm)

| from | to rbproc | rbproc effect -> consumer |
|---|---|---|
| rbtask `StartProcess` | `start_process(StartRequest{hosting: Activity, is_top..})` | `ProcessReady` -> rbtask `process_attached`; `ProcessStartFailed` -> `process_start_failed`; `ProcessDied` -> `process_died` |
| rbbcast `StartProcess` | `start_process(StartRequest{hosting: BroadcastReceiver, known_to_be_dead: true})` | same events |
| rbtask: top app, activity state | `set_top_app`, `set_activity_state(ActivityState{..})`, `set_pending_top_uid` | `UidChanged` -> rbperm `UidStateTracker`, observers |
| rbbcast: receiver executing | `set_receiving_broadcast(proc, Some(sched_group))` | `SetOomAdj`/`SetSchedGroup`/`UnfreezeProcess` |
| rbnotify | | `PostForegroundNotification` / `CancelForegroundNotification` |

`ProcessEvents` (+ `dispatch_events(&effects, &mut listener)`) is the small trait the other cores implement
to consume the notification-type effects; it returns the effects it did not handle (zygote, lmkd, freezer,
apps). `ProcessReady` is one event: rbbcast should apply its delivery after the batch has been executed
(the real order is activities, services, broadcasts and the services are already queued behind it).

## Host effect list

| Effect | Who executes it | Android equivalent |
|---|---|---|
| `StartProcess(ProcessStartRequest)` | zygote client (`rbabi-app` zygote protocol); answer with `process_started(start_seq, pid)` or `process_start_failed(start_seq, reason)` | `Process.start` args: uid, gid, gids, runtimeFlags, mountExternal, targetSdkVersion, seInfo, abi, instructionSet, appDataDir, packageName, zygotePolicyFlags, isTopApp, `seq=<startSeq>`, data-isolation package list, zygote kind (regular/app/webview), isolated, hosting |
| `KillProcess(KillRequest)` | kill the pid (`killProcessQuiet` + `killProcessGroup`); when death is observed call `process_died(pid)`. `proc == ProcId(0)`: unknown process (attach from nobody) | `ProcessRecord.killLocked` |
| `SetOomAdj{pid, uid, adj}` | lmkd `LMK_PROCPRIO` | `ProcessList.setOomAdj` |
| `SetSchedGroup{pid, uid, group}` | cgroup/thread group (`SCHED_GROUP_*`) | `setProcessGroup` |
| `FreezeProcess` / `UnfreezeProcess{reason}` | cgroup freezer; on failure call `freeze_failed(proc)` | `CachedAppOptimizer.freezeProcess/unfreezeAppLSP` |
| `BindApplication(BindApplicationArgs)` | `IApplicationThread.bindApplication` (adapter fills configuration, compat info, services map, core settings, build serial, autofill/content-capture options, font map, shared memory) | `attachApplicationLocked` |
| `RunIsolatedEntryPoint` | `IApplicationThread.runIsolatedEntryPoint` | isolated process with custom entry point |
| `ScheduleCreateService` / `ScheduleBindService` / `ScheduleUnbindService` / `ScheduleServiceArgs` / `ScheduleStopService` | `IApplicationThread.scheduleCreateService(token, info, null, processState)`, `scheduleBindService(token, bindToken, intent, rebind, processState, bindSeq)`, `scheduleUnbindService(token, bindToken, intent)`, `scheduleServiceArgs(token, ParceledListSlice<ServiceStartArgs>)`, `scheduleStopService(token)` | `ActiveServices` |
| `ScheduleInstallProvider` | `IApplicationThread.scheduleInstallProvider(ProviderInfo)` | `getContentProviderImpl` into a running process |
| `NotifyContentProviderPublishStatus{thread, holder, authorities, user, published}` | `IApplicationThread.notifyContentProviderPublishStatus` | `ContentProviderRecord.onProviderPublishStatusLocked` |
| `UnstableProviderDied{thread, provider}` | `IApplicationThread.unstableProviderDied(IBinder)` | `removeDyingProviderLocked` |
| `ScheduleExit` | `IApplicationThread.scheduleExit` | attach from an unknown process without pid |
| `ScheduleCrash{thread, message, type_id, component}` | `IApplicationThread.scheduleCrash(msg, typeId, extras)`; `type_id == CRASH_TYPE_FOREGROUND_SERVICE_DID_NOT_START_IN_TIME` (extras: the service component) | `serviceForegroundCrash` |
| `ServiceConnected{conn, component, binder, dead}` | `IServiceConnection.connected(name, binder, dead)` (oneway) | `publishServiceLocked`, `bindServiceLocked`, `bringDownServiceLocked` |
| `ProcessAttached` | rbtask may attach its `WindowProcessController` | `expediteActivityLaunchOnColdStart` off |
| `ProcessReady` | rbtask starts pending activities, rbbcast delivers pending broadcasts | `finishAttachApplicationInner` |
| `ProcessStartFailed` | rbtask/rbbcast give up on the process | start timeout / zygote failure / death during start |
| `ProcessDied(ProcessDied)` | rbtask (`onCleanUpApplicationRecord`), rbbcast (`onApplicationCleanupLocked`), `IProcessObserver.onProcessDied` | `cleanUpApplicationRecordLocked` |
| `UidChanged(UidChange{change bits})` | `IUidObserver` dispatch (adapter filters by the observer's `which` mask and cutpoint), rbperm `UidStateTracker`, `ActivityTaskManagerInternal.onUidProcStateChanged` | `enqueueUidChangeLocked` |
| `ForegroundActivitiesChanged` / `ForegroundServicesChanged` | `IProcessObserver` | `ProcessChangeItem` |
| `PostForegroundNotification` / `CancelForegroundNotification` | rbnotify | `ServiceRecord.postNotification`, `cancelForegroundNotificationLocked` |
| `AppNotResponding{kind}` | ANR policy (dialog / kill / `kill_process`) | `AnrHelper.appNotResponding` |

## Binder methods the adapter must answer

`IActivityManager` (core/java/android/app/IActivityManager.aidl) -> `ProcessManager`:

| AIDL | call | notes |
|---|---|---|
| `attachApplication(thread, startSeq)` | `attach_application(now, callingPid, callingUid, ThreadHandle, startSeq)` | returns `Bound`/`Dropped`; the adapter links to `thread`'s death and calls `process_died(pid)` |
| `finishAttachApplication(startSeq, ts)` | `finish_attach_application(now, pid, uid, startSeq)` | |
| `startService(caller, intent, resolvedType, requireForeground, pkg, feature, user)` | `start_service(now, StartServiceRequest)` | map `StartServiceOutcome`: `Started(c)` -> c, `Null` -> null, `SecurityException(m)` -> `ComponentName("!", m)`, `IllegalState(m)` -> `ComponentName("?", "app is in background uid ..")`, `NotAllowedBySystem` -> `"!!"`; `Err(ForegroundServiceStartNotAllowed)` -> exception |
| `stopService(caller, intent, type, user)` | `stop_service` | 1 / 0 / -1 |
| `bindService` / `bindIsolatedService` / `bindServiceInstance` | `bind_service(now, BindServiceRequest)` | `BindOutcome::{Bound=1, NotFound=0, PermissionDenied=-1}`; `Err(Security)` -> `SecurityException` |
| `unbindService(IServiceConnection)` | `unbind_service(now, ConnHandle)` | bool |
| `publishService(token, bindToken, binder)` | `publish_service` | `Err(IllegalArgument)` for bad tokens |
| `unbindFinished(token, bindToken)` | `unbind_finished` | |
| `serviceDoneExecuting(token, type, startId, res)` (oneway) | `service_done_executing` | |
| `stopServiceToken(className, token, startId)` | `stop_service_token(service, startId)` | |
| `setServiceForeground(className, token, id, notification, flags, type)` | `set_service_foreground` | `id == 0` is `stopForeground(flags)`; errors: `IllegalArgument`, `Security`, `ForegroundServiceStartNotAllowed`, `MissingForegroundServiceType`, `InvalidForegroundServiceType`, `StartForegroundCalledOnStoppedService` |
| `getForegroundServiceType(className, token)` | `foreground_service_type(service)` | |
| `peekService(intent, type, pkg)` | `peek_service` | |
| `getContentProvider(caller, pkg, name, user, stable)` | `get_content_provider(now, GetProviderRequest)` | returns a holder immediately; `provider == None && !local` => the app waits for `notifyContentProviderPublishStatus` (Android 16 never blocks the binder thread) |
| `getContentProviderExternal(name, user, token, tag)` | `get_content_provider_external` | no connection, counted by token |
| `publishContentProviders(caller, holders)` | `publish_content_providers(now, proc, [PublishedProvider{class, binder}])` | |
| `refContentProvider(conn, stable, unstable)` | `ref_content_provider` | returns `!conn.dead`; `Err(IllegalState/NullPointer)` |
| `removeContentProvider(conn, stable)` (oneway) | `remove_content_provider` | last reference is released 5 s later |
| `unstableProviderDied(conn)` | `unstable_provider_died(conn, provider_alive)` | the adapter pings the provider binder |
| `removeContentProviderExternalAsUser(name, token, user)` | `remove_content_provider_external` | |
| `getRunningAppProcesses`, `getUidProcessState`, `isUidActive`, `getUidProcessCapabilities` | `running_app_processes`, `uid_proc_state`, `is_uid_active`, `uid_capabilities` | |
| `killBackgroundProcesses`, `killPids`, `forceStopPackage`, `killApplication`, `killProcessesBelowForeground` | `kill_pid`, `force_stop_package`, `kill_processes_below_adj`, `remove_process` | |
| `handleApplicationCrash` | `app_crashed(now, proc, shortMsg, longMsg)` | crash-loop (`BadProcess`) accounting |
| `registerUidObserver`, `registerProcessObserver` | adapter-side registries fed by `UidChanged` etc. | |
| `setHasTopUi`, `setProcessImportant`, `setRenderThread` | `set_activity_state` (`has_top_ui`, `has_shown_ui`, `forcing_to_important`) | |

`IApplicationThread` calls emitted by effects: `bindApplication`, `runIsolatedEntryPoint`, `scheduleCreateService`,
`scheduleBindService`, `scheduleUnbindService`, `scheduleServiceArgs`, `scheduleStopService`,
`scheduleInstallProvider`, `notifyContentProviderPublishStatus`, `unstableProviderDied`, `scheduleExit`,
`scheduleCrash`. `IServiceConnection.connected(name, service, dead)` for `ServiceConnected`. The remaining
`IApplicationThread` methods (receivers, trim memory, configuration, ...) belong to rbbcast/rbtask/others.

`bindApplication` parameters the core fills: `packageName` (= process name), `info`, `sdkSandboxClient*`,
`providerList`, `testName`/`testArguments`/`testWatcher`/`uiAutomationConnection` (from
`set_instrumentation`), `debugMode` (0), `restrictedBackupMode` (false), `persistent`,
`disabledCompatChanges`/`loggableCompatChanges` (empty: PlatformCompat is the adapter's), `startRequestedElapsedTime`
and `startRequestedUptime`. Everything else (config, compatInfo, services, coreSettings, buildSerial, autofill,
content capture, fonts, shared memory) is the adapter's.

## Behaviour implemented (with the Java it mirrors)

* **Start / attach** (`ProcessList.startProcessLocked`, `handleProcessStartedLocked`, `isProcStartValidLocked`,
  `AMS.attachApplicationLocked`, `finishAttachApplicationInner`): pending-start table by `startSeq`; zygote args incl.
  `computeGidsForProcess`, runtime flags (debuggable/profileable/safe mode/hidden-API policy bits/app-image cache),
  mount mode, ABI + instruction set; `PROC_START_TIMEOUT` 10 s (armed when the pid is known, cancelled by attach);
  attach before the zygote's answer; attach from unknown pid/uid/seq is dropped; duplicate attach; `BIND_APPLICATION_TIMEOUT`
  15 s -> ANR; `mPendingFinishAttach` keeps the hard-coded startup scores (adj 0, cached-empty/top) until `finishAttach`;
  providers of the process are generated at attach, publish timeout 10 s (kills the process).
* **Death** (`appDiedLocked`, `cleanUpApplicationRecordLocked`, `removeProcessLocked`): providers (launching restart
  up to `MAX_RETRY_COUNT` 3, stable clients killed `REASON_DEPENDENCY_DIED`, unstable clients told), connections of the
  dying client dropped (auto-create services brought down), hosted services restart per policy (below), uid `GONE`,
  `ProcessDied`, persistent processes restart, death during start = `ProcessStartFailed`.
* **Crash loops** (`AppErrors.handleAppCrashLSPB`): second crash within `MIN_CRASH_INTERVAL` (2 min) or >=12 crashes in
  12 h marks the process bad (not for persistent/isolated); `FLAG_FROM_BACKGROUND` starts of a bad process are refused,
  user-initiated starts reset it; service `crashCount`/`tryAgain`.
* **Isolated / app zygote**: isolated uid 99000..99999, app-zygote children 90000..98999 (one uid per process, lowest
  free, recycled); no gids, no data-dir bind mounts; isolated processes with no services are killed ("isolated not needed").
* **OomAdjuster** (`OomAdjusterImpl.computeOomAdjLSP`, `computeServiceHostOomAdjLSP`, `computeProviderHostOomAdjLSP`,
  `OomAdjWindowCalculator`, `applyLruAdjust`, `updateAndTrimProcessLSP`, `applyOomAdjLSP`): see the table below.
* **Uids** (`updateUidsLSP`, `idleUidsLocked`, `UidRecord`): `UID_CHANGE_*` bits exactly as computed by Android
  (`GONE|PROCSTATE` on last process; `IDLE|PROCSTATE` after `BACKGROUND_SETTLE_TIME` 60 s in background;
  `ACTIVE` back in the foreground; `CACHED`/`UNCACHED` across `PROCESS_STATE_RECEIVER`; `CAPABILITY`, `PROCADJ`);
  idle uids stop their started services that the background check no longer allows (`stopInBackgroundLocked`).
* **Freezer** (`CachedAppOptimizer`, `getFreezePolicy` with `cpu_time_capability_based_freeze_policy` ON): a process is
  freezable exactly when it holds neither `PROCESS_CAPABILITY_CPU_TIME` nor `IMPLICIT_CPU_TIME`. CPU_TIME comes from
  `getCpuCapability` (allowlisted uid, foreground activities, executing services, FGS, receiving a broadcast,
  instrumentation, persistent); IMPLICIT from `adj < FREEZER_CUTOFF_ADJ (900)` or `max_adj < 900`; both are transmitted from a
  client to the host over every binding (also `BIND_WAIVE_PRIORITY`; not with `BIND_ALLOW_FREEZE`; `BIND_SIMULATE_ALLOW_FREEZE`
  = legacy reason) and over provider connections. Freeze after `FREEZER_DEBOUNCE_TIMEOUT` 10 s; unfreeze when the
  policy turns false; `unfreeze_temporarily` (binder call, bind, provider access) restarts the debounce; `freeze_failed`
  retries. (`should_not_freeze` is still tracked but only informational.)
* **Services** (`ActiveServices`): see "Service scenarios".
* **Providers** (`ContentProviderHelper`, `ContentProviderConnection`, `ContentProviderRecord`): see "Provider scenarios".

### Oom adj table (what the tests pin down)

| state | adj | procstate | sched |
|---|---|---|---|
| persistent (system+persistent app) | max_adj (-800) | PERSISTENT / PERSISTENT_UI (UI, awake) / BOUND_FGS + RESTRICTED (UI, screen off) | DEFAULT / TOP_APP |
| top app | 0 | TOP (TOP_SLEEPING and BACKGROUND group when `!awake`) | TOP_APP |
| receiver executing | 0 | RECEIVER | queue group |
| executing service callback | 0 | SERVICE | DEFAULT (fg) / BACKGROUND |
| instrumentation | 0 | FOREGROUND_SERVICE (+BFSL) | DEFAULT |
| provider with external client | 0 | IMPORTANT_FOREGROUND | DEFAULT |
| visible activity | 100 + task layer (<= 199) | TOP | DEFAULT |
| recent top app with FGS (15 s) | 50 | FGS | DEFAULT |
| FGS / overlay UI / toast | 200 | FGS / IMPORTANT_FOREGROUND / TRANSIENT_BACKGROUND | DEFAULT |
| paused / stopping activity | 200 | TOP / LAST_ACTIVITY | DEFAULT / BACKGROUND |
| short FGS (3 min + 5 s) | 226 | FGS (no BFSL) | DEFAULT |
| backup / heavy-weight / home / started service | 300 / 400 / 600 / 500 (B list 800) | TRANSIENT_BG / HEAVY / HOME / SERVICE | BACKGROUND |
| previous (60 s) / recent provider (20 s) | 700 | LAST_ACTIVITY | BACKGROUND |
| cached with activities / recent tasks / client activities | 900,910,.. newest first (+5 for empty) | CACHED_ACTIVITY / CACHED_RECENT / CACHED_ACTIVITY_CLIENT | BACKGROUND |
| empty | 905,915,.. | CACHED_EMPTY | BACKGROUND |
| bound service (flags) | `max(clientAdj, 100)`; `BIND_IMPORTANT` -> client adj + client sched group; `BIND_ABOVE_CLIENT` -> client adj and the *client* drops (0 -> 100 -> 200 -> 250 -> 500 -> 900); `BIND_NOT_PERCEPTIBLE` 250; `BIND_NOT_VISIBLE` 200 | client TOP -> BOUND_TOP; `BIND_NOT_FOREGROUND` -> TRANSIENT_BACKGROUND; `BIND_FOREGROUND_SERVICE` -> BOUND_FGS | |
| provider host | `max(clientAdj, 0)` | client TOP -> BOUND_TOP, client <= FGS -> BOUND_FGS | DEFAULT |

## Service scenarios (`ActiveServices`)

start (cold: pending until `finishAttach`; warm), restart-before-start, `startForegroundService` contract (30 s deadline in
this branch, then stop + `ScheduleCrash` + ANR 10 s later), start/stop/`stopSelf(startId)`, bind (auto-create, published
binder reuse, rebind after `onUnbind=true`), unbind (last auto-create connection destroys the service), `ServiceConnected(dead)`
on stop, restart policy (`scheduleServiceRestartLocked`: delay 1 s, x4 per quick death up to the crash duration, reset
after 60 s of running, `SERVICE_MIN_RESTART_TIME_BETWEEN` 10 s spacing, persistent apps immediately, delivered
starts requeued with `START_FLAG_REDELIVERY`/`RETRY`, `START_STICKY` -> null-intent restart, `START_NOT_STICKY` no restart,
`START_REDELIVER_INTENT`, crash limit 16), restart cut short when the process comes up for another reason,
explicit start cancels the backoff, callback ANR 20 s / 200 s, background-start rules (`getAppStartModeLOSP`: idle uid,
O+ targets, legacy `RUN_IN_BACKGROUND` app op, allowlists, persistent, pending-top uid, restricted/forced standby,
ephemeral), FGS start from background (`FGS_BG_START_RESTRICTION`/`FGS_START_EXCEPTION` for S+; allow reasons: BFSL
capability or <= BOUND_TOP uid state, system uid, `START_FOREGROUND_SERVICES_FROM_BACKGROUND`, allowlist, bound by an
allowed client), `startForeground` checks (permission `FOREGROUND_SERVICE`, type subset of manifest, SHORT_SERVICE rules,
U+ mandatory type and `FOREGROUND_SERVICE_*` type permissions, app op), `stopForeground(REMOVE/DETACH)`, bind flag
security checks, per-process connection limit 3000, isolated services, instances (`#name`).

## Provider scenarios (`ContentProviderHelper`)

cold get -> process start -> publish -> `NotifyContentProviderPublishStatus`; warm get; own process / multiprocess =
local holder; install into a running process; several waiting clients; stable/unstable shared connection and counts;
`refContentProvider` validation; delayed last release + recent-provider adj; provider death (stable clients killed,
unstable ones told, unregistered, next get relaunches); launching process dying (restart up to 3 times, then waiters get
`published=false`); publish timeout (10 s, ANR + remove), ready timeout (20 s); killed provider process not reused;
`unstableProviderDied`; external clients by token; multi-authority providers; not exported / unknown / unknown caller.

## Tests: 184 pass + 1 ignored soak (`cargo test -p rbproc`)

| module | tests | what |
|---|---|---|
| `lifecycle` | 38 | start request fields, seq table, timeouts, attach protocol, death fan-out, persistent restart, crash loop, isolated uids, force stop, kill paths, events dispatch, config defaults |
| `oom` | 53 | every row of the table above, cached LRU slots, trimming limits, delta-only application, sched groups, max_adj clamp, waiting-to-kill, freezer (debounce, unfreeze, failure retry, exemptions) |
| `services` | 57 | all of the service scenarios |
| `providers` | 21 | all of the provider scenarios |
| `uids` | 11 | uid observer bits, idle/active, allowlist, start-mode table, importance table |
| `invariants` | 5 (+1 ignored soak) | random operations (about 1M steps in `soak`): table consistency, effect contracts |

## Deliberately different

* One user (user 0) in practice; `userId` parameters are accepted and keyed, single-user providers/services map to user 0.
* **Effects queue instead of `&mut dyn Host`**; oom_adj is recomputed for every process after each public call
  (modern-implementation semantics, not the incremental reachable-set optimisation). Counts used for cached-slot
  assignment and trimming are the *current* round's (Android uses the previous round's).
* LRU is derived (tier: has activities/recent tasks > hosts services/providers > rest; then `touch` recency), not the
  three-region list with explicit insertion points of `updateLruProcessLocked`.
* Aconfig flags: values read with `tools/android/aconfig.py` from `android/rootfs` (docs/ACONFIG.md; all READ_ONLY). A flag
  declared in the source but absent from the image's pb/storage is compiled in as `false`.
  ON: `cpu_time_capability_based_freeze_policy` (CPU-time capabilities, freeze policy above), `skip_ref_content_provider`
  (`ref_content_provider` returns false without touching counts when no unstable ref is added/held;
  `ProviderHolder.no_release_needed_if_unstable` for persistent hosts), `push_activity_state_to_oomadjuster`,
  `push_broadcast_state_to_oomadjuster`, `push_global_state_to_oomadjuster` (the state comes from rbtask/rbbcast through
  `set_activity_state` / `set_receiving_broadcast` / `set_top_app` / `set_awake`: same as this design),
  `not_skip_connection_recompute_for_bind_schedule_like_top_app` (optimisation only: we recompute every process),
  `trace_update_app_freeze_state_lsp`, `app_start_info*`, `enable_system_user_only_for_services_and_providers`,
  `android.content.flags.enable_bind_package_isolated_process` (`BIND_PACKAGE_ISOLATED_PROCESS` is not modelled).
  OFF: `oomadjuster_vis_laddering`, `oomadjuster_prev_laddering`, `remove_lru_spam_prevention`, `fix_apply_oomadj_order`
  (processes are applied newest first, inside the trimming pass), `skip_unimportant_connections`, `perceptible_tasks`
  (no "perceptible-act" adj; `ActivityState.perceptible_task_stopped_time` is ignored), `prototype_aggressive_freezing`
  (cutoff 900), `oomadjuster_cached_app_tiers`, `psc_batch_service_updates`, `psc_batch_update`, `expedite_activity_launch_on_cold_start`
  (ATM attaches at `ProcessReady`), `auto_trigger_oomadj_updates`, `android.os.native_framework_prototype`,
  `android.app.system_dialer_phone_call_fgs_grant`, `android.content.flags.enable_update_service_bindings`.
* Not modelled: delayed background starts (`mStartingBackground`/`mDelayedStartList`: `startService` never waits for
  other background starts), service-start permission review, package-frozen deferral, SDK sandbox, `ForegroundServiceDelegation`,
  time-limited FGS types (`dataSync`/`mediaProcessing` timeouts), short-FGS `onTimeout` callbacks (only the adj behaviour),
  `BIND_ALMOST_PERCEPTIBLE` follow-ups of started services, memory-pressure extra restart delay, PSS/low-memory service-B
  promotion, app-op/battery/process stats/usage stats bookkeeping, `ProcessList` kill-timeout predecessor/successor chain
  (a start for a record whose process is dying cleans the old one immediately), app zygote pools (one isolated uid per
  process), `Intent` extras and URI grants, the binder freezer's "binder transaction to frozen app" kill.
* Service timeout fires at `executingStart + timeout` inclusive (Android: strictly after).
* The background-start check is Android's: starting a service of an app whose uid is not active (no foreground process)
  is refused with "app is in background uid" for O+ targets **whoever the caller is**, unless the target is allowlisted
  (`PermissionSource::background_check_exempt`), persistent, or the uid is marked `set_pending_top_uid` (rbtask does this
  while it starts an activity for it). The Rubisco shell must therefore allowlist or pending-top the apps it starts
  services for.
* `startForegroundService` deadline is `ActivityManagerConstants.DEFAULT_SERVICE_START_FOREGROUND_TIMEOUT_MS` of this
  branch (30 s, then a 10 s ANR delay), not the 10 s of older releases (configurable: `service_start_foreground_timeout`).

## UNVERIFIED

* Everything is derived from the source; nothing has been compared with a recording of the real `system_server` yet.
  (The `rbsm` tap recordings are the planned golden corpus.)
* Capability propagation covers BFSL, CPU-time (+reasons), default and propagated network capabilities, FGS while-in-use bits; `SDK sandbox` audio control is not modelled.
* `FGS_BG_START_RESTRICTION`/`FGS_START_EXCEPTION` are approximated by "target SDK >= S" of the service and the caller
  (the real values come from `CompatChanges`; the adapter may pass overrides by setting `AppInfo.target_sdk_version`).
* `ForegroundServiceTypePolicy` is reduced to: U+ targets need a non-empty type and the `FOREGROUND_SERVICE_<TYPE>`
  permission; the "foreground-only" while-in-use permission checks for camera/microphone/location are not done.
* While-in-use FGS capabilities (`FOREGROUND_LOCATION/CAMERA/MICROPHONE`) are granted to every FGS of that type.
* `isForegroundServiceAllowedInBackgroundRestricted` (bg-restricted apps starting FGS) is assumed true.
* `ProcessRecord.mHasShownUi` is an input (`ActivityState.has_shown_ui`); rbtask must set it when the process first shows an
  activity (Android clears it on attach).
