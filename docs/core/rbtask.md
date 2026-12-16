# rbtask: the core of `ActivityTaskManager`

Crate `crates/rbtask`. A functional core (no binder, no threads, no clock of its own, std only) for what apps
experience as tasks, the activity back stack, launch modes, results, `onNewIntent`, and the activity lifecycle.
Reference: Android 16 QPR2 `services/core/java/com/android/server/wm` (`ActivityStarter`, `ActivityRecord`, `Task`,
`TaskFragment`, `RootWindowContainer`, `ActivityTaskSupervisor`, `ActivityClientController`, `RecentTasks`,
`ResetTargetTaskHelper`). Every non-obvious rule cites `file:method` in a comment. The lists "Deliberately different" and
"UNVERIFIED" are in `crates/rbtask/README.md`.

## Model

* **One task = one Rubisco shell window.** Tasks live in a z-order list (`task_z_order()`, bottom to top). The shell owns
  *visibility* and *focus order* and says so: `set_task_visible`, `set_focused_task`, `set_task_order`,
  `move_task_to_back`. Tasks the core itself brings forward (start, `moveTaskToFront`, task-to-front by a launch) become
  visible and raised, and the shell is told (`TaskCreated`/`TaskToFront`).
* **Multi-resume.** Every visible task's top running activity is `RESUMED`; a task never has two. Exactly one is the
  *top resumed* activity: the top activity of the focused task (top-most visible task with a running activity). It is the
  only one that gets `TopResumedChange{on_top: true}`. A task that is not visible has its activities paused then stopped
  (after the usual idle processing); when it is shown again its top activity is resumed (restarted, if it was stopped).
* **Visible set of a task** (`ActivityRecord.shouldBeVisible`, simplified): the top running activity, plus those below it
  while the ones above are `translucent`. An opaque top that is still launching does not hide the on-screen activity
  below it until it is itself resumed ("bridge", stands for the transition end in Android).
* **Pause barrier.** As in `TaskFragment.resumeTopActivity` (`allPausedActivitiesComplete`) no activity is resumed or
  launched while any activity anywhere is `PAUSING` (≤ 500 ms, `PAUSE_TIMEOUT`). Resumes wait, process starts do not.
* **Everything is a method call; effects come out.** `TaskManager` methods mutate state, then `settle()` runs the resume /
  visibility pass to a fixed point (with the zero-delay "posted" work: `IDLE_NOW`, posted results). Effects accumulate and
  the adapter drains them (`drain_effects()` or `flush(&mut dyn Host)`), in order, after every call.
* **Time.** Call `tick(now_ms)` with a monotonic millisecond clock before delivering any input that happened at `now`; it
  fires due timeouts in `(deadline, kind, record)` order. `next_deadline()` tells the adapter when to wake up.
  The same inputs always produce the same effects (no hash maps with random order, no randomness; tested).
* **Ids.** `TaskId` (i32, from 1, never reused), `ActivityToken` (u64, never reused: the adapter maps it to the
  `IBinder` token it creates when it sees `ActivityAdded`), `AppThread` (opaque handle of an `IApplicationThread` the adapter
  gives in `process_attached`), `StateHandle` (opaque saved-instance-state `Bundle` the adapter keeps).

## Host effects (what the adapter must do)

Client-bound ones carry `app` (the `AppThread`) and `token`; consecutive effects for one app from one input may be batched into one
`ClientTransaction`, as Android does. The legality of every sequence (no `Pause` of a non-resumed activity, no two resumed in a
task, no two top-resumed, ...) is asserted by the fuzz tests with a shadow client.

| Effect | Android equivalent / what to do |
|---|---|
| `StartProcess{process_name, uid, package, for_activity, is_top}` | `startProcessAsync`: fork via zygote; later call `process_attached` (or `process_start_failed`). Emitted once per `(process_name, uid)` until it attaches. |
| `Launch(LaunchActivity{...})` | `LaunchActivityItem` + the lifecycle item in `then`: `Resume{is_forward,..}` = `ResumeActivityItem`, `Pause` = `PauseActivityItem`, `Stop` = `StopActivityItem` (never produced today: only visible activities are launched). Carries intent, `ActivityInfo`, saved state, pending results/new intents (only with `Resume`), config, launch count, `include_client_controller` (first activity in the process: put the `IActivityClientController` in the item). |
| `Resume{is_forward, ..}` | `ResumeActivityItem`. Preceded by `Effect::ConfigChange`, `ActivityResult`, `NewIntent` items in that order if something was pending (`TaskFragment.resumeTopActivity`). |
| `Pause{finishing, user_leaving, pause_immediately}` | `PauseActivityItem`. The client answers `activityPaused` (the core times out after 500 ms). |
| `Stop`, `Start` | `StopActivityItem` (client answers `activityStopped(state)`; 11 s timeout), `StartActivityItem`. |
| `Destroy{finishing}` | `DestroyActivityItem`. Only a *finishing* destroy is acknowledged by the client with `activityDestroyed` (10 s timeout). A `Pause` is emitted first when the activity was still resumed. |
| `NewIntent{intents, resume}` | `NewIntentItem`. |
| `ActivityResult{results}` | `ActivityResultItem`. |
| `ConfigChange{config}` / `Relaunch{config, pending.., then}` | `ActivityConfigurationChangeItem` (the activity handles the change) / `ActivityRelaunchItem` + the lifecycle item `then`. |
| `TopResumedChange{on_top}` | `TopResumedActivityChangeItem`. Loss goes first; the gain waits for `activityTopResumedStateLost` or 500 ms. |
| `RequestFinish{token}` | default `onBackPressed`: call `IRequestFinishCallback.requestFinish()`; the client then calls `finishActivity`. |
| `ActivityAdded{token, task, component}` / `ActivityRemoved` / `ActivityMoved{from,to}` | window manager (rbwm): create/destroy/move the app window token. |
| `WindowVisibility{token, visible}` | `ActivityRecord.setVisibility`: show/hide the app's windows. |
| `TaskCreated{task, real_activity, affinity, resizeable, user_id}` | `ITaskStackListener.onTaskCreated`: open a window; it is on top, visible, focused (unless started in the background). |
| `TaskRemoved{task}` | close the window (the task may live on in recents, empty, and be restarted by `start_activity_from_recents`). |
| `TaskToFront{task}` / `TaskToBack{task}` | raise + focus + show / lower + hide the window. |
| `TaskChanged{task}`, `RecentsChanged` | `onTaskStackChanged`, recents list updated. |

`startActivity` results are the return value: `Result<i32, TaskError>` with `START_SUCCESS`, `START_CLASS_NOT_FOUND`,
`START_INTENT_NOT_RESOLVED`, `START_FORWARD_AND_REQUEST_CONFLICT`, `START_TASK_TO_FRONT`, `START_DELIVERED_TO_TOP`,
`START_RETURN_INTENT_TO_CALLER`, `START_ABORTED` (module `start`); `TaskError::Security` = `SecurityException`
("Permission Denial: starting ... not exported / requires ..."), `IllegalArgument`, `IllegalState`. Permission questions go through the
`Policy` trait (`check_permission(perm, pid, uid)`; the default `AllowAll` grants everything except `START_ANY_ACTIVITY`).

## Inputs and the binder methods the adapter answers

The adapter parses the parcel, resolves what the core does not (intents to `ActivityInfo` via rbpm, the calling process to
`Caller{pid,uid,package}`, `IBinder` tokens to `ActivityToken`, `IApplicationThread` to `AppThread`, `ActivityOptions` to
`StartOptions`), calls the method, flushes effects, replies.

**`IActivityTaskManager`**

| AIDL method | Core call |
|---|---|
| `startActivity`, `startActivityAsUser`, `startActivityWithConfig`, `startActivityAsCaller`, `startActivityIntentSender` (after resolving the sender), `startActivityFromGameSession` | `start_activity(StartRequest)` (`StartRequest::new(..).from_activity/for_result`) |
| `startActivities` | `start_activities(Vec<StartRequest>)` |
| `startActivityAndWait` | `start_activity` + wait for the `Launch`/`Resume` effect of the new `ActivityAdded` token (adapter) |
| `startActivityFromRecents(taskId, options)` | `start_activity_from_recents(task)` |
| `startNextMatchingActivity` | adapter resolves the next match, then `start_activity` with `FORWARD_RESULT`-like handling and finishes the caller (not in the core) |
| `removeTask(taskId)`, `removeAllVisibleRecentTasks()` | `remove_task`, `remove_all_visible_recent_tasks` |
| `moveTaskToFront(app, pkg, taskId, flags, options)` | `move_task_to_front(task, flags)` |
| `setFocusedTask(taskId)`, `setFocusedRootTask`, `focusTopTask` | `set_focused_task(task)` |
| `getRecentTasks(maxNum, flags, userId)` | `get_recent_tasks(max, flags)` -> `RecentTaskInfo` |
| `getTasks(maxNum, ...)`, `getFocusedRootTaskInfo`, `getAllRootTaskInfos` | `get_tasks(max)`, `focused_task()` |
| `resizeTask`, `setTaskResizeable` | shell: `set_task_configuration(task, cfg)` |
| `getActivityClientController` | return the controller binder (the adapter) |
| `registerTaskStackListener` | adapter fans `TaskCreated/TaskRemoved/TaskToFront/TaskChanged` out to listeners |
| `getLastResumedActivityUserId`, `isTopActivityImmersive`, screen compat, lock task, app tasks, voice/assist, PiP | not modelled (answer in the adapter) |

**`IActivityClientController`** (the app side; all take the activity `token`)

| AIDL method | Core call |
|---|---|
| `activityIdle(token, config, stopProfiling)` | `activity_idle(token)` |
| `activityResumed(token, ..)` | `activity_resumed(token)` (drops the saved state: from now on a death removes the record) |
| `activityTopResumedStateLost(token)` | `activity_top_resumed_state_lost(token)` |
| `activityPaused(token)` | `activity_paused(token)` |
| `activityStopped(token, state, persistentState, handoff, description)` | `activity_stopped(token, Option<StateHandle>)` |
| `activityDestroyed(token)` | `activity_destroyed(token) -> Result<(), IllegalState>` |
| `activityRefreshed`, `activityLocalRelaunch`, `activityRelaunched`, `reportSizeConfigurations`, `splashScreenAttached`, ... | no state in the core (`activity_relaunched` exists as a no-op) |
| `finishActivity(token, code, data, finishTask)` | `finish_activity(token, code, Option<Intent>, finish_task) -> bool` |
| `finishActivityAffinity(token)` | `finish_activity_affinity` |
| `finishSubActivity(token, who, requestCode)` | `finish_sub_activity` |
| `navigateUpTo(token, intent, type, code, data)` | `navigate_up_to(token, intent, resolved ActivityInfo, code, data) -> Result<bool,..>` |
| `shouldUpRecreateTask(token, destAffinity)` | `should_up_recreate_task` |
| `releaseActivityInstance(token)` | `release_activity_instance` |
| `moveActivityTaskToBack(token, nonRoot)` | `move_activity_task_to_back` |
| `onBackPressed(token, callback)` | `on_back_pressed(token)`; on `RequestFinish` call `callback.requestFinish()` |
| `isTopOfTask`, `willActivityBeVisible`, `getTaskForActivity(token, onlyRoot)`, `getCallingActivity`, `getCallingPackage`, `getLaunchedFromUid`, `getLaunchedFromPackage`, `getActivityTokenBelow`, `getRequestedOrientation`/`setRequestedOrientation` | `is_top_of_task`, `will_activity_be_visible`, `get_task_for_activity`, `get_calling_activity`, `get_calling_package`, `get_launched_from_uid`, `get_launched_from_package`, `get_activity_token_below`, `get_requested_orientation`/`set_requested_orientation` |

**Process and shell inputs**

* `IActivityManager.attachApplication` -> `process_attached(pid, process_name, uid, app)`; process death (binder death recipient /
  `waitpid`) -> `process_died(pid)`; the crash handler -> `app_crashed(pid)` (finishes the top crashed activities first);
  fork failure -> `process_start_failed(name, uid)`. A started process that has not attached after 10 s counts as failed.
* Shell: `set_task_visible(task, bool)`, `set_focused_task`, `set_task_order(&[..])`, `move_task_to_back`,
  `set_task_configuration(task, Configuration)` (resize), `set_default_configuration` (locale, night, font, density), `tick`.

## Rules implemented (with the Android source they come from)

* **`ActivityStarter`**: result codes, `FORWARD_RESULT`, `NEW_TASK`+result cancels, `computeLaunchingTaskFlags`
  (including `inTask`/`launch_task_id`), `adjustLaunchFlagsToDocumentMode`, `resolveReusableTask`/`findTask` (real activity, then
  affinity candidate, document data), `findActivity` for `singleInstance`, `recycleTask`/`complyActivityFlags`
  (`CLEAR_TASK`, `CLEAR_TOP`, document into existing, `singleTask/Instance/InstancePerTask`, `REORDER_TO_FRONT`,
  `SINGLE_TOP`, `RESET_TASK_IF_NEEDED`), `deliverToCurrentTopIfNeeded`, `PREVIOUS_IS_TOP`, `START_FLAG_ONLY_IF_NEEDED`, bulky task abort,
  `wasTopOfVisibleRootTask` (`START_DELIVERED_TO_TOP` for a visible task), `MOVE_TO_FRONT_AVOID_VISIBLE_MULTI_WINDOW`
  (a launch from an unfocused visible task into itself keeps focus), `avoid_move_to_front` (background launch).
* **Lifecycle**: `INITIALIZING -> RESUMED -> PAUSING -> PAUSED -> STOPPING -> STOPPED`, `FINISHING`, `DESTROYING`,
  `DESTROYED`; `startPausing`/`completePause`/`resumeTopActivity`, results before new intents before resume,
  `finishIfPossible`/`completeFinishing`/`destroyIfPossible`/`destroyImmediately`/`removeFromHistory`, no-history, idle bookkeeping
  (`activityIdleInternal`, `processStoppingAndFinishingActivities`, `MAX_STOPPING_TO_FORCE`), timeouts pause 500 ms, stop 11 s,
  destroy 10 s, idle 10 s, launch (process attach) 10 s, top-resumed loss 500 ms.
* **Tasks**: task identity (`setIntent`), affinity move/reset (`ResetTargetTaskHelper`: reparenting, `finishOnTaskLaunch`,
  `clearTaskOnLaunch`, `CLEAR_WHEN_TASK_RESET`), `finishAffinity`, `finishAndRemoveTask`, `navigateUpTo`, `moveTaskToFront/Back`,
  `removeTask`, back handling (`shouldMoveTaskToBack`: root launched by the shell with a MAIN/LAUNCHER intent goes to the back).
* **Recents** (`RecentTasks`): MRU order (`findIndexToAdd`), replacement by affinity/intent (`findRemoveIndexForAddTask`,
  documents, `MULTIPLE_TASK`), max size trimming (the trimmed task is removed), excluded-from-recents tasks, auto-remove,
  dormant tasks restartable from recents.
* **Processes**: park the launch until `process_attached`; death keeps activities that have saved state (`mHaveState`), removes the
  rest (`ActivityRecord.handleAppDied`, with the 3-launches-in-60-s guard); results survive in the record and ride the next `Launch`.

## Tests (130, `cargo test -p rbtask`)

`tests/common` is the harness: a recording host, a **shadow client** that asserts every client-bound effect is legal for the
app-side lifecycle, an auto-responder that plays the zygote and the app, and `check_invariants()` after every input.

* `smoke.rs` (3): start, A->B sequencing with top-resumed, back.
* `launch_modes.rs` (35): standard, singleTop (mode and flag, on top / not on top), clear-top (standard recreates, with
  `SINGLE_TOP`, on singleTop), singleTask (inside own task, from another task brings to front, not running),
  singleInstance (isolation, reuse, visible vs hidden task-to-front), singleInstancePerTask (+ `MULTIPLE_TASK`),
  `NEW_TASK` (same / different affinity, `MULTIPLE_TASK`, launcher relaunch, different intent), `REORDER_TO_FRONT`,
  `CLEAR_TASK`, `NO_HISTORY` (flag and manifest), `PREVIOUS_IS_TOP`, non-activity context, `ONLY_IF_NEEDED`, documents
  (`NEW_DOCUMENT`, `documentLaunchMode=always`), error codes, failed start cancels the result, exported/permission checks,
  background start, start into task.
* `lifecycle.rs` (29): pause-before-launch ordering, pause/stop/destroy/idle timeouts at the exact millisecond, back sequence,
  last activity removes task but stays in recents, covered activity finish, `onNewIntent` immediate vs buffered, result/intent/resume
  order, show/hide task, translucent top, top-resumed hand-off and 500 ms timeout, many visible tasks, `user_leaving`,
  forced idle, `RESUME_WHILE_PAUSING`, saved state, config change vs relaunch (also deferred for stopped activities),
  `releaseActivityInstance`, activity queries, deep back walk, orientation, host flush.
* `results.rs` (17): delivery on return from stopped, order after pause, cancelled results, back, batching, forward result (+ conflict),
  new-task cancel, `finishTask` modes, `finishAffinity`, `finishSubActivity`, `navigateUpTo`, `shouldUpRecreateTask`, results surviving the
  caller's death.
* `tasks.rs` (25): reparenting by affinity, no reparenting without the flag, `finishOnTaskLaunch`, `clearTaskOnLaunch`, reparenting
  into a new background task, move to front/back, back on shell-launched root vs app-launched root vs non-MAIN root, recents order /
  limit / replacement / exclusion / auto-remove / restart from recents, `getTasks`, `removeAllVisibleRecentTasks`, z-order input,
  background start does not steal focus, bulky task.
* `process.rs` (16): park until attach, client controller only first, one process per name, 10 s launch timeout, start failure, death
  with/without saved state, restore with saved state and `launch_count`, task removal on death, hidden restart, death while
  pausing/destroying, crash, loop guard, new pid, unknown pid.
* `fuzz.rs` (5 + 1 soak, `-- --ignored`): random sequences of ~25 operation kinds over 60 activity classes (every launch mode and flag
  above), 300+300 seeds x 90 steps, long runs, lost/reordered/dropped acks resolved by the timeouts; asserts the structural invariants
  and the shadow-client legality after every step, convergence after the timeouts (no stuck `PAUSING/DESTROYING`, no finishing record
  left, every visible task's top resumed, the top resumed is the focused task's top), determinism (same seed, same effects), and
  that the fuzzer reaches every effect kind.
