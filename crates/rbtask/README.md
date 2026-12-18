# rbtask

Functional core of Android's `ActivityTaskManager` for Rubisco (tasks, back stack, launch modes, results, lifecycle, recents).
Design, effect list and the binder methods the adapter must answer: the old design note `docs/core/rbtask.md` (removed from the tree, in git history). Test with `cargo test -p rbtask`.

## Deliberately different

* One display, one user (`userId` is accepted and ignored: a record's user is `uid / 100000`), no keyguard/sleep/dream/home/recents/
  assistant activity types, no lock task, PiP, activity embedding / `TaskFragment`s, voice interaction, heavy-weight process, watcher
  (`IActivityController`), task persistence, `TaskDescription`, app-time tracking, URI grants, transitions/animations
  (`NO_ANIMATION`, options are ignored), background-activity-launch policy (only `avoid_move_to_front`).
* **No root-task hierarchy**: every task is a leaf and its own shell window; `getOrCreateRootTask` is "put it on top of the z-order".
  Z-order = focus order. Visibility and focus are shell inputs; a task the core raises becomes visible and focused.
* `moveTaskToBack` lowers the task **and marks it invisible** (the app goes to the background; the shell minimises the window). Back on the
  root activity launched by the shell with a MAIN/LAUNCHER intent does the same (`shouldMoveTaskToBack`; "launched from home" =
  `LaunchSource::Home`, which `StartRequest::new` sets for the system uid).
* Multi-resume is always on (`config_multiResumeEnabled`); the pause barrier is global like `allPausedActivitiesComplete`.
* Visibility is `translucent` + position only; an opaque launching top keeps the on-screen activity below visible until it resumes
  (stand-in for "stop after the transition ends"). Zero-delay handler messages (`IDLE_NOW`, posted results) are drained at the end of the
  same input instead of in a later message.
* Safety nets Android does not have: a finishing record waiting in the stopping/finishing list gets an idle timeout of its own; an activity
  whose process does not attach within 10 s (or `process_start_failed`) is finished with `RESULT_CANCELED`.
* `removeTask` does not kill processes (the adapter decides, it only sees `TaskRemoved`/`Destroy`). `Task.getRootActivity` ignores
  `relinquishTaskIdentity` (root = bottom-most non-finishing). `maxRecents` is fixed at 16. Recents are not persisted, no affiliations,
  no profiles; the hidden-task list is never trimmed except with its task.
* Destroying an activity that is still resumed (`singleInstance` replacement, abort of a bulky task) emits a `Pause` before the `Destroy`.
* `LaunchActivity.then == Stop` is part of the protocol (Android launches invisible activities that way) but is never produced: only
  visible activities are launched.
* Intents are not resolved (the adapter passes `ActivityInfo`); no resolver/chooser, no `startNextMatchingActivity`, no intent
  firewall, no runtime-permission action restrictions (only the component `exported` / `permission` check and `START_ANY_ACTIVITY`).
* `Configuration` is a minimal struct (dp size, density, locale, night, font scale, bounds, windowing mode); relaunch vs
  `ConfigChange` is decided with `Configuration.diff` and `ActivityInfo.configChanges`; no size-compat/letterboxing.
* `startActivityFromRecents` on an empty task restarts the task's stored base intent/`ActivityInfo` inside the same task id.
* Top-resumed hand-off uses the legacy scheme (see UNVERIFIED), and a stale `activityTopResumedStateLost` from another activity is ignored
  instead of releasing the wait.

## UNVERIFIED

* The default of aconfig `fixRapidTopResumedSwitch` is not in the checked-in sources; the older "wait for the previous top activity to
  ack (500 ms)" scheme is implemented.
* Exact `nowVisible` timing in `completeFinishing` (`isNextNotYetVisible`): approximated by "the next activity is not on screen yet".
* `RecentTasks` visible-range defaults (`config_minNumVisibleRecentTasks` etc. are resource values): 5 / unlimited / 7 days assumed;
  `getMaxRecentTasksStatic` 48 is from `ActivityTaskManager.java`.
* The order `TopResumedChange(false)` before `Pause` (derived from `setState(PAUSING)` -> `updateTopResumedActivityIfNeeded`), and
  the gain after `Resume` (Android sends it from `setResumedActivity`; a client handles either order).
* `ResetTargetTaskHelper` insertion position of reparented activities (`mActivityReparentPosition`) ported literally but not compared
  against a real device; the bottom-task choice for pending reparents uses the display's bottom-most task.
* Whether `ActivityRecord.handleAppDied` should keep a visible `RESUMED` activity that never reported resumed (`mHaveState` is still true):
  followed the code (it is kept and restarted).
* `START_*` numeric values are taken from `ActivityManager.java` constants (`-100 + n` for errors).


## Picture-in-picture (added)

See the picture-in-picture modules (`src/pip.rs`, `src/pipmode.rs`) and the old `docs/core/rbtask.md` (git history). Deliberately different: no transitions / animations; `isPip2ExperimentEnabled` is not read (same observable rules); an activity started from the PiP activity stays in the pinned task;
`isDisablePip` and VR mode are not modelled; `Policy::check_pip_app_op` stands for `OP_PICTURE_IN_PICTURE`; the 3 s window of `disallowEnterPictureInPictureWhileLaunching` replaces Android's "inside the same launch". UNVERIFIED: device specific
`config_pictureInPicture*` values (AOSP defaults used), PipBoundsAlgorithm's saved position / IME avoidance (corner only).
