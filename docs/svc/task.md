# `activity_task`: the binder face of `rbtask` (`rbsvc-task`)

Crate `crates/rbsvc-task`. Registers the service **`activity_task`** (`android.app.IActivityTaskManager`) and serves the
`android.app.IActivityClientController` it hands out (`getActivityClientController()`, and the first `LaunchActivityItem` of every
process). The core is `crates/rbtask` (`docs/core/rbtask.md`); the wire formats are `crates/rbabi-lifecycle`
(`docs/abi/android16/lifecycle.md`). Core design rules: `docs/CORE_DESIGN.md`.

```
 app process ──binder──▶ AtmBinder / AccBinder ──▶ TaskService ──▶ rbtask::TaskManager   (one Mutex)
      ▲                    (hand decoding + generated stubs)            │ effects, queued under the lock
      │ IApplicationThread.scheduleTransaction                          ▼
      └──────────── ClientTransaction (rbabi-lifecycle) ◀── pump: prepare (side tables) → execute (no lock)
                                                            ├─ ProcessStarter.start      (zygote, rbsvc-am later)
                                                            ├─ WmHooks                   (rbwm: activity tokens, visibility)
                                                            ├─ ShellTasks + ITaskStackListener fan-out
                                                            └─ IRequestFinishCallback.requestFinish
```

## API

```rust
let svc = TaskService::new(TaskServiceConfig::default(), Hosts { resolver, starter, wm, shell, clock, permissions });
rbsvc_task::install(&context_manager, &svc)?;          // addService("activity_task", svc.atm_binder())
svc.spawn_timer();                                      // fires the core's timeouts (pause 500 ms, stop 11 s, ...)
// activity-manager adapter (rbsvc-am), after IActivityManager.attachApplication:
let app = svc.process_attached(pid, uid, "process.name", app_thread_binder);   // links death; launches what waited
svc.process_died(pid); svc.app_crashed(pid); svc.process_start_failed(name, uid);
// shell (rbwm / Rubisco shell):
svc.set_task_visible(t, b); svc.set_focused_task(t); svc.set_task_order(&[..]); svc.move_task_to_back(t);
svc.set_task_configuration(t, cfg); svc.set_default_configuration(cfg); svc.start_activity_as_shell(&intent, user);
// tokens: the binder every record is known by (what rbwm sees in addWindow)
svc.token_binder(ActivityToken) -> Option<SpIBinder>;  svc.activity_for_binder(&SpIBinder) -> Option<ActivityToken>;
svc.quiesce();  // wait until queued effects were performed (tests); svc.with_core(|c| ...) read-only queries
```

### Host traits (`hosts.rs`; fakes in `fakes.rs`)

| trait | what it stands for | fake |
|---|---|---|
| `PackageResolver` | `resolve_activity`, `get_activity_info`, `query_activities` (-> wire `ActivityInfo`), `packages_for_uid` (validates `callingPackage`), `is_translucent` (theme) | `FakePackageResolver` + `ActivityInfoBuilder` |
| `ProcessStarter` | `StartProcess`: fork via zygote; later `process_attached` / `process_start_failed` | `RecordingProcessStarter` |
| `WmHooks` | `ActivityAdded/Removed/Moved/WindowVisibility` with the token binder | `RecordingWm` |
| `ShellTasks` | `TaskCreated/Removed/ToFront/ToBack/Changed`, `RecentsChanged` | `RecordingShell` |
| `PermissionChecker` | `checkPermission(perm, pid, uid)` (also the core's `Policy`) | `AllowAllPermissions` (all but `START_ANY_ACTIVITY`) |
| `Clock` | monotonic ms (the core has no clock) | `ManualClock`, `SystemClock` |
| `IntentSenderResolver` (optional, `set_intent_sender_resolver`) | `startActivityIntentSender`: the `PendingIntent` record store | none: the call is `UnsupportedOperationException` |

`ProcessDirectory` (concrete, `svc.directory()`) maps `AppThread` ids <-> `IApplicationThread` binders and pids; the `caller`
argument of `startActivity*` is looked up in it (`binder_caller`).

## Effect execution

* Every input goes through `with_state`: lock, `tick(clock)`, call the core, **queue the drained effects while still holding the
  lock** (so their order is the core's order whatever the threading), unlock, `pump`. The pump (one thread at a time; a call made
  from inside an effect is queued behind it) turns effects into `Action`s under the lock (`prepare`: tokens, intents, infos) and
  performs them without it (`execute`). A binder call therefore returns once the core accepted the input; its effects are
  performed by whichever thread is pumping (`quiesce()` waits).
* Client effects of one input for one app are batched into one `ClientTransaction` (`Pause`, `Resume`, `NewIntent`,
  `ActivityResult`, `Stop`, `Destroy`, `TopResumedChange`, `ConfigChange`, `Relaunch` + its lifecycle item); `Launch` flushes the app's
  pending batch and is sent immediately and alone with its lifecycle item (`Resume` / `Pause` (`dontReport`) / `Stop`).
* `Launch` -> `LaunchActivityItem`: `ident` = the token id; the process's global `curConfig` + the task's `overrideConfig`;
  `deviceId` 0; `procState` TOP; saved state (`Bundle` + `PersistableBundle`) from the stopped report; results / new intents only when
  resuming (`None` when empty, as Android); `activityClientController` only for the first activity of a process; `assist`,
  `shareable`, `initialCallerInfoAccess` tokens fresh per record; `taskFragmentToken` null; `ActivityWindowInfo` = the task bounds.
* `Pause{pause_immediately}` -> `PauseActivityItem.dontReport = pause_immediately` (the Java field naming, see `lifecycle.md` §2).
* A failed `scheduleTransaction` with `DEAD_OBJECT` is a process death; so is the death recipient on the app's `IApplicationThread`
  (`link_to_death`; ignored for local binders in tests, which call `process_died`).
* `TaskCreated/Removed/ToFront/ToBack/Changed`, `RecentsChanged` go to `ShellTasks` **and** to every registered `ITaskStackListener`
  (`onTaskCreated`, `onTaskRemoved`, `onTaskMovedToFront`/`onTaskMovedToBack` with a `RunningTaskInfo` built by hand, `onTaskStackChanged`,
  `onRecentTaskListUpdated`; `setTaskDescription` -> `onTaskDescriptionChanged`; `setRequestedOrientation` ->
  `onActivityRequestedOrientationChanged`). A dead listener is dropped.
* Side tables (the core models only what the rules read): original wire `Intent`s (handle in the core intent's `extras`, mark and
  sweep from the core's live records when the table passes `intent_gc_threshold`), wire `ActivityInfo` per component, token binders,
  saved states, back-press callbacks, task descriptions, `IWindowContainerToken`s, per-task configurations.

## What each AIDL method does

Why some transactions are decoded by hand (`AtmBinder::HAND_CODED`, `AccBinder::HAND_CODED`, a test checks that every method the
generated stub cannot carry is in the list): **the generated stubs answer `NullPointerException` for a null argument that the AIDL
does not mark `@nullable`** (`rbaidl::rt::nn`), but Java clients send null for `resultTo`, `profilerInfo`, `options`, `activityIdle`'s
`config`, `finishActivity`'s `data`... and the generated reply for a nullable *return* (`getCallingPackage`, `getActivityTokenBelow`)
cannot be null. `startActivity` without `resultTo` is the commonest call there is: through the generated stub it would never work.
Every hand-coded method decodes with Java's null semantics. (Generator finding, see the diffs at the end.)

### `IActivityTaskManager` (102 methods)

| answer | methods |
|---|---|
| **real, through the core** (29) | `startActivity`, `startActivities` (resultTo for the first only), `startActivityAsUser`, `startNextMatchingActivity` (next resolver match, `FORWARD_RESULT`; the caller is not marked finishing meanwhile), `startActivityAndWait` (returns at once, no waiting for the launch to complete), `startActivityWithConfig` (`newConfig` ignored), `startActivityFromRecents` (`START_TASKS_FROM_RECENTS`), `startActivityAsCaller` (a normal start), `unhandledBack`, `getActivityClientController`, `setFocusedTask`, `setFocusedRootTask`, `focusTopTask` (`MANAGE_ACTIVITY_TASKS`), `removeTask`, `removeAllVisibleRecentTasks` (`REMOVE_TASKS`), `getTasks`, `getRecentTasks` (ParceledListSlice, caller filtered unless `GET_TASKS`/`REAL_GET_TASKS`), `moveTaskToFront` (`REORDER_TASKS`, `callingPackage` checked), `getFocusedRootTaskInfo`, `getAllRootTaskInfos`, `getRootTaskInfo`, `getAllRootTaskInfosOnDisplay`, `getRootTaskInfoOnDisplay` (every task is its own root task), `getTaskBounds`, `getAppTasks` (`IAppTask` binders: finish/moveToFront), `registerTaskStackListener` (`MANAGE_ACTIVITY_TASKS`), `unregisterTaskStackListener`, `resizeTask`, `updateConfiguration` (`CHANGE_CONFIGURATION`: locale, night mode, font scale, density -> every task) |
| `startActivityIntentSender` | needs an `IntentSenderResolver`; without one `UnsupportedOperationException` |
| **fixed answer / no-op** (54) | `preloadRecentsActivity`, `isActivityStartAllowedOnDisplay` (true), `isTaskMoveAllowedOnDisplay` (true), `getFrontActivityScreenCompatMode`, `setFrontActivityScreenCompatMode`, `setTaskIsPerceptible`, `isTopActivityImmersive`, `canBeUniversalResizeable`, `updateLockTaskPackages`, `isInLockTaskMode`, `getLockTaskModeState`, `startSystemLockTaskMode`, `stopSystemLockTaskMode`, `getAppTaskThumbnailSize`, `releaseSomeActivities`, `setTaskResizeable`, `moveRootTaskToDisplay`, `moveTaskToRootTask`, `removeRootTasksInWindowingModes`, `removeRootTasksWithActivityTypes`, `setLockScreenShown`, `getAssistContextExtras`, `requestAssistContextExtras`, `requestAutofillData`, `isAssistDataAllowed`, `requestAssistDataForTask`, `keyguardGoingAway`, `suppressResizeConfigChanges`, `supportsLocalVoiceInteraction`, `requestOpenInBrowserEducation`, `getDeviceConfigurationInfo` (touchscreen, GLES 3.2), `cancelTaskWindowTransition`, `getLastResumedActivityUserId` (0), `updateLockTaskFeatures`, `alwaysShowUnsupportedCompileSdkWarning`, `setVrThread`, `setPersistentVrThread`, `stopAppSwitches`, `resumeAppSwitches`, `setActivityController`, `setVoiceKeepAwake`, `getPackageScreenCompatMode`, `setPackageScreenCompatMode`, `getPackageAskScreenCompat`, `setPackageAskScreenCompat`, `clearLaunchParamsForPackages`, `detachNavigationBarFromApp`, `setRunningRemoteTransitionDelegate`, `startPredictiveBackAnimation` (false), `registerBackgroundActivityStartCallback`, `unregisterBackgroundActivityStartCallback`, `registerScreenCaptureObserver`, `unregisterScreenCaptureObserver`, `moveRootTaskToDisplayOnTopOrBottom` |
| **accepted, arguments ignored / null returned** (10) | `reportAssistContextExtras`, `registerRemoteAnimationForNextActivityStart`, `registerRemoteAnimationsForDisplay`, `onSplashScreenViewCopyFinished`, `onPictureInPictureUiStateChanged`, `reportHandoffActivityData` (void); `getTaskDescriptionIcon`, `getTaskSnapshot`, `takeTaskSnapshot`, `startBackNavigation` (null) |
| **unsupported** (`UnsupportedOperationException`) (8) | `startVoiceActivity`, `getVoiceInteractorPackageName`, `startAssistantActivity`, `startActivityFromGameSession`, `finishVoiceTask`, `addAppTask`, `getWindowOrganizerController`, `getTaskSnapshotManager` |

### `IActivityClientController` (72 methods)

| answer | methods |
|---|---|
| **real, through the core** (31) | `activityIdle`, `activityResumed`, `activityTopResumedStateLost`, `activityPaused`, `activityStopped` (state -> side table, handle to the core), `activityDestroyed`, `activityRelaunched`, `moveActivityTaskToBack`, `shouldUpRecreateTask`, `navigateUpTo`, `releaseActivityInstance`, `finishActivity`, `finishActivityAffinity`, `finishSubActivity`, `isTopOfTask`, `willActivityBeVisible`, `getTaskForActivity`, `getTaskConfiguration`, `getActivityTokenBelow`, `getCallingActivity`, `getCallingPackage`, `getLaunchedFromUid`, `getActivityCallerUid`, `getLaunchedFromPackage`, `getActivityCallerPackage`, `setRequestedOrientation`, `getRequestedOrientation`, `convertFromTranslucent`, `convertToTranslucent` (refused: false), `setTaskDescription` (stored, `onTaskDescriptionChanged`), `onBackPressed` (callback kept; `RequestFinish` calls it) |
| **fixed answer / no-op** (35) | `setForceSendResultForMediaProjection`, `getDisplayId` (0), `checkActivityCallerContentUriPermission` (-1, denied), `isImmersive`, `setImmersive`, `isHandoffEnabled`, `isHandoffFullTaskRecreationAllowed`, `setHandoffEnabled`, `setShouldDockBigOverlays`, `toggleFreeformWindowingMode`, `requestMultiwindowFullscreen`, `startLockTaskModeByToken`, `stopLockTaskModeByToken`, `showLockTaskEscapeMessage`, `showAssistFromActivity` (false), `isRootVoiceInteraction`, `startLocalVoiceInteraction`, `stopLocalVoiceInteraction`, `setShowWhenLocked`, `setInheritShowWhenLocked`, `setTurnScreenOn`, `setAllowCrossUidActivitySwitchFromBelow`, `reportActivityFullyDrawn`, `overrideActivityTransition`, `clearOverrideActivityTransition`, `overridePendingTransition`, `setVrMode` (0), `setRecentsScreenshotEnabled`, `invalidateHomeTaskSnapshot`, `dismissKeyguard` (calls `onDismissSucceeded`: no keyguard), `unregisterRemoteAnimations`, `splashScreenAttached`, `enableTaskLocaleOverride`, `isRequestedToLaunchInTaskFragment` (false), `setActivityRecordInputSinkEnabled` |
| **accepted, arguments ignored** (6) | `activityRefreshed`, `activityLocalRelaunch`, `reportSizeConfigurations`, `registerRemoteAnimations`, `enterPictureInPictureMode` (false: no PiP), `setPictureInPictureParams` |

Calls with an unknown token (a record already removed) are ignored and answer the "nothing" value (`false`, `-1`, null).

### Caller identity, users, permissions

`startActivity*`: pid/uid from the binder transaction (`rbbinder::calling_pid/uid`); `callingPackage` must belong to the uid
(`PackageResolver::packages_for_uid`, `SecurityException "Package X does not belong to N"`); the `caller` `IApplicationThread` must be
a registered process (else `START_PERMISSION_DENIED`, `ActivityStarter.executeRequest`) and then provides the pid/uid the core sees;
`userId` is accepted when 0, the caller's own user, `USER_CURRENT(_OR_SELF)` or the caller is system/root (else
`SecurityException ... INTERACT_ACROSS_USERS_FULL`; always user 0 in effect). The core's exported / `android:permission` checks give
`SecurityException "Permission Denial: starting ... not exported from uid N"`. Permissions checked by this layer for non-system
callers: `REORDER_TASKS`, `REMOVE_TASKS`, `MANAGE_ACTIVITY_TASKS`, `START_TASKS_FROM_RECENTS`, `CHANGE_CONFIGURATION`, and `GET_TASKS` /
`REAL_GET_TASKS` for the task lists.

## Tests (`cargo test -p rbsvc-task`, run in the VM rig)

* `tests/scenarios.rs` (15): start -> `StartProcess` -> attach -> `Launch+Resume` bytes (controller binder, token identity, configs,
  intent, info) -> the app (a fake `IApplicationThread` decoding `scheduleTransaction` with `rbabi-lifecycle`, answering through the
  generated `ActivityClientControllerProxy`) reports resumed/idle -> second activity: `TopResumed(A,false)+Pause(A)`, `Launch(B)+Resume(B)`,
  `TopResumed(B,true)`, `Stop(A)` -> back: `Pause(B,finishing)`, `Resume(A)`, `Destroy(B,finished)`; start for result (the `Result` item before
  `Resume`, extras intact); `singleTop` -> `NewIntent(resume)`; error codes (`NOT_RESOLVED`, `CLASS_NOT_FOUND`, `PERMISSION_DENIED`); implicit
  resolution by filter priority; `SecurityException`s (not exported, calling package); avoid-move-to-front options; process death
  (unsaved record removed, a new process; saved state shipped in the relaunch `Launch`); failed fork; pause timeout at 500 ms by
  the clock; back with the finish callback / back on a shell-launched root.
* `tests/api.rs` (22): `getTasks`, `getRecentTasks` (ParceledListSlice, decoded with `rbabi-lifecycle`), caller filtering, `removeTask`
  (Destroy + window closed), task-stack listener fan-out (created / front / back / description / removed, decoded), `moveTaskToFront`
  permission, nullable returns are null (`getCallingPackage`...), unknown tokens and wrong interface tokens, null `resultData`,
  `startActivities`, `startActivityAndWait`, controller only in the first launch of a process, `DEAD_OBJECT` on send = death,
  configuration changes (`ConfigChange` vs `Relaunch`), `updateConfiguration`, app tasks, `startNextMatchingActivity`, the hand-coded
  tables cover every method the generated stubs cannot carry, 8 concurrent clients, the timer thread, side-table sweeping.
* `tests/fuzz.rs` (1): ~10 000 random parcels over every code of both binders, no panic, core invariants hold. (It found an overflow
  in `resizeTask` with hostile bounds: fixed.)
* `tests/e2e.rs` (2): servicemanager + service + an app with its own driver connection (`RB_BINDERFS`): `startActivity` through the real
  driver, `scheduleTransaction` back to the app (tokens and the controller cross the driver as binders and come back as the same
  records), `getTasks` with a `WindowContainerToken` over the driver, generated proxies; the death of a child process reaches the core
  through the death notification (the activity that never reported resumed is kept and a process is requested again).
* unit tests of the conversions (`convert.rs`): the intent side table keeps selector/extras/categories, the configuration mapping.

## Deliberately different

* One display, one user (0); `userId` parameters are accepted and mapped. No lock task, no voice interaction, no PiP, no split screen, no
  assist, no starting window / splash screen transfer, no remote animations: the corresponding calls are accepted and ignored or refused
  as listed above.
* `startActivityAndWait` does not wait for the launch to complete (`WaitResult.totalTime` 0, `launchState` COLD).
* `startActivities` gives `resultTo` to the first intent only (Android chains each new activity as the next `resultTo`).
* `startNextMatchingActivity` forwards the result with `FLAG_ACTIVITY_FORWARD_RESULT` instead of marking the caller finishing for the start.
* `startActivityAsCaller` is a normal start by the calling identity (no `START_ACTIVITIES_FROM_BACKGROUND`/chooser identity switch).
* `convertToTranslucent` answers false (the core fixes translucency from the theme at start); `convertFromTranslucent` true.
* `Intent`s the core never saw are rebuilt from the core's fields only (the core creates none today).
* Per-record `assist` / `shareable` / `initialCallerInfoAccess` tokens are plain binders.
* `ResultInfo.callerToken` / `ReferrerIntent.callerToken` are always null (the core keeps only the caller uid).
* Background-activity-start policy, `ActivityRecord` memory trimming and app-switch timeouts are not modelled.

## UNVERIFIED

1. Nothing was run against a real Android 16 `ActivityThread`: the byte layouts follow the source (`lifecycle.md` §9). The first
   real conversation is the one in step 5/6 of `STATUS.md`.
2. `rbaidl`'s null policy (above) was read from the generated code, not argued with the Java stub: the Java `Stub.onTransact` really accepts
   `resultTo == null`; the generated code rejecting it is the generator's choice.
3. Over the real driver, `ProcessState::proxy_for_handle` returns one proxy per handle, which `ProcessDirectory::by_thread` relies on
   (`ptr_eq`): true in the e2e test (the same `IApplicationThread` arrives as an argument and as the registered proxy).
4. The `ListenerCall` payloads (`RunningTaskInfo` for moved-to-front/back/description) were decoded by our own reader only.
5. `TaskInfo.token`: apps that call methods on the `IWindowContainerToken` get `UNKNOWN_TRANSACTION`.
6. `updateConfiguration` maps only locale (primary tag), night mode, font scale and density; other fields (keyboard, layout direction) are
   whatever the core's default configuration says.
7. The timer thread granularity is the core's `next_deadline` clamped to [1 ms, 1 s].

## Diffs wanted elsewhere

1. `crates/rbtask/src/effects.rs`: `pub trait Policy: Send + Sync` (today `TaskManager` is not `Send`; `rbsvc-task` wraps it in an
   `unsafe impl Send` newtype, safe only because it installs its own `Send + Sync` policy).
2. `crates/rbifaces/map.cfg` + `Cargo.toml`: the mappings in `lifecycle.md` §8 (+40 supported methods, measured).
3. `crates/rbaidl`: in `null_policy = lenient`, a null *binder* or *parcelable* argument that the AIDL does not mark `@nullable` must be
   accepted (Java accepts it): generate `Option<&SpIBinder>` / `Option<&T>` for such parameters, or at least for `IBinder`, `Bundle`,
   `Intent`, `ProfilerInfo` (otherwise `startActivity`, `activityIdle`, `finishActivity` ... cannot use the generated stubs, as seen here).
   Likewise a non-`@nullable` `String`/`IBinder`/parcelable *return* is written non-null: nullable returns cannot be expressed.
4. `crates/rbsvc-am` (later): call `TaskService::process_attached(pid, uid, process_name, thread)` after `attachApplication` and
   `process_died` / `process_start_failed`; implement `ProcessStarter`; hold the `TaskService` handle alive (the binders hold strong
   references to it).
