# Android 16 QPR2: the activity lifecycle conversation (`rbabi-lifecycle`)

What system_server sends to an app inside `IApplicationThread.scheduleTransaction(ClientTransaction)`, and the
parcelables of `IActivityTaskManager` / `IActivityClientController` / `ITaskStackListener` that the generated stubs in
`rbifaces` cannot carry. Implementation: `crates/rbabi-lifecycle` (`items.rs`, `transaction.rs`, `result.rs`,
`taskinfo.rs`, `options.rs`, `misc.rs`). Paths are under `android/src/frameworks_base/core/java/android/` unless noted.
Companion docs: `appinfo.md` (Configuration, ActivityInfo, ProfilerInfo), `intent.md` (Intent, Bundle), `window.md`
(`WindowRelayoutResult`, `InsetsState`, `ActivityWindowInfo`).

Conventions are those of `appinfo.md` §0 (String16 = `writeString`, String8 = `writeString8`, `writeTypedObject` = int32
`1` + data or int32 `0`). A strong binder is written with the stability word `rbbinder` adds. In the golden tests a binder
object is masked, everything else is hand-built from the Java order.

## 0. aconfig / release flags

No `writeToParcel`/`CREATOR` of anything below has an aconfig-gated branch: `grep Flags.` over
`app/servertransaction/*.java`, `app/{ResultInfo,TaskInfo,ActivityManager,ActivityTaskManager,PictureInPictureParams,
AppCompatTaskInfo,CameraCompatTaskInfo,WaitResult}.java`, `window/{WindowContainerToken,SizeConfigurationBuckets,
ActivityWindowInfo}.java` only finds `@FlaggedApi` annotations on methods (no wire effect). Values the layout *does* depend
on (checked with `python3 -I tools/android/aconfig.py get android/rootfs <flag>`):

| flag | value | effect |
|---|---|---|
| `android.security.prevent_intent_redirect` | **true** (READ_ONLY, storage:system) | `Intent.writeToParcel` ends with the creator-token section (every `Intent` below: Launch, NewIntent, ResultInfo, TaskInfo.baseIntent) |
| `android.companion.enable_task_continuity` | **false** (READ_ONLY, code const) | `HandoffActivityData` (arg of `activityStopped`) is `@FlaggedApi`: apps send it as null; the layout is implemented anyway |

## 1. `ClientTransaction` (`app/servertransaction/ClientTransaction.java:253-285`)

Android 14 replaced the old triple (callbacks, lifecycle state request, activity token) by **one list of items**, lifecycle
items included. The wire is `Parcel.writeParcelableList(mTransactionItems)`:

```
int32 N                         (-1 = null list: the server never sends it)
N x { String16 class name       (Parcel.writeParcelable: the item's Class.getName())
      item body }               (the item's writeToParcel)
```

`ClientTransaction.CREATOR` rebuilds the deprecated views on the client: `getLifecycleStateRequest()` = the **first**
`ActivityLifecycleItem` (Resume/Pause/Stop/Destroy/Start), `getCallbacks()` = the others, `getActivityToken()` = the token of the
first item that has one (`ClientTransaction::{lifecycle_state_request, callbacks, activity_token}`).
`IApplicationThread.scheduleTransaction(in ClientTransaction)` is **code 55** (oneway; the 55th method of the AIDL file):
interface token, int32 `1`, the list above. `scheduleTaskFragmentTransaction` (56) is not modelled (no task-fragment
organizer).

`ClientLifecycleManager` (server) batches items per client in a pending transaction dispatched at the end of the lock
scope; `ActivityTaskSupervisor.realStartActivityLocked` sends `LaunchActivityItem` + the lifecycle item as one transaction,
dispatched immediately (`shouldDispatchImmediately`) and, for apps targeting SDK < 35, alone
(`shouldDispatchLaunchActivityItemIndependently`). `rbsvc-task` does the same.

## 2. Items (`items.rs`; class names `android.app.servertransaction.*`)

`ActivityTransactionItem` bodies start with `writeStrongBinder(activityToken)` (`ActivityTransactionItem.java:96`).

| item | body after the token | source |
|---|---|---|
| `LaunchActivityItem` (no token prefix) | see below | `LaunchActivityItem.java:215-247` (write), `:249-290` (read) |
| `ResumeActivityItem` | int `procState`, bool `isForward`, bool `shouldSendCompatFakeFocus` | `ResumeActivityItem.java:120-135` |
| `PauseActivityItem` | bool `finished`, bool `userLeaving`, bool `dontReport`, bool `autoEnteringPip` | `PauseActivityItem.java:100-115` |
| `StopActivityItem` | - | |
| `DestroyActivityItem` | bool `finished` | |
| `StartActivityItem` | typed `SceneTransitionInfo` | |
| `NewIntentItem` | bool `resume`, typed list of `ReferrerIntent` | |
| `ActivityResultItem` | typed list of `ResultInfo` | |
| `ActivityRelaunchItem` | typed list pendingResults, typed list pendingNewIntents, typed `MergedConfiguration`, typed `ActivityWindowInfo`, int `configChanges`, bool `preserveWindow`, int `displayId` | `ActivityRelaunchItem.java` |
| `ActivityConfigurationChangeItem` | typed `Configuration`, typed `ActivityWindowInfo`, int `displayId` | |
| `ConfigurationChangeItem` (no token) | typed `Configuration`, int `deviceId` | |
| `TopResumedActivityChangeItem` | bool `onTop` | |
| `MoveToDisplayItem` | int `targetDisplayId`, typed `Configuration`, typed `ActivityWindowInfo` | |
| `EnterPipRequestedItem` | - | |
| `PipStateTransactionItem` | `PictureInPictureUiState.writeToParcel` **inline** (2 bools, no marker) | |
| `TransferSplashScreenViewStateItem` | typed `SplashScreenViewParcelable` (opaque, see §6), typed `SurfaceControl` | |
| `RefreshCallbackItem` | int `postExecutionState` | |
| `WindowStateResizeItem` (prefix: `IWindow` binder) | `WindowRelayoutResult.writeToParcel` inline, bool reportDraw, bool forceLayout, int displayId, bool syncWithBuffers, bool dragResizing | `WindowStateResizeItem.java:150-178` |
| `WindowStateInsetsControlChangeItem` (prefix: `IWindow`) | typed `InsetsState`, typed `InsetsSourceControl.Array` | |
| `WindowContextInfoChangeItem` (no token) | binder `clientToken`, typed `WindowContextInfo` (= typed `Configuration` + int `displayId`) | |
| `WindowContextWindowRemovalItem` (no token) | binder `clientToken` | |

`PauseActivityItem`'s 4th field is named `dontReport`: the server passes `pauseImmediately` there
(`TaskFragment.schedulePauseActivity`, `TaskFragment.java:2103`) and the shortcut `PauseActivityItem(token)` means
`dontReport = true` (the pause in a launch's lifecycle slot is not acknowledged). A client sends `activityPaused`
only when `dontReport` is false.

### `LaunchActivityItem` body, in order

```
strong binder activityToken      int32 ident
typed Configuration curConfig    typed Configuration overrideConfig     (the process-wide config, then the activity's override)
int32 deviceId                   String16 referrer                      (nullable)
strong interface voiceInteractor int32 procState
Bundle state                     (Parcel.writeBundle: -1 = null, else Bundle blob)
PersistableBundle persistentState (writePersistableBundle: -1 = null)
typed list pendingResults        (ResultInfo, -1 = null)
typed list pendingNewIntents     (ReferrerIntent, -1 = null)
typed SceneTransitionInfo        bool isForward
typed ProfilerInfo               strong binder assistToken
strong interface activityClientController   (null except for the first activity of a process)
strong binder shareableActivityToken         bool launchedFromBubble
strong binder taskFragmentToken              strong binder initialCallerInfoAccessToken
typed ActivityWindowInfo         int32 displayId
typed Intent                     typed ActivityInfo                     (the last two are written after the others: the order differs from the constructor's)
```

`appinfo.md` §4 lists the same fields in a slightly different order (written from the constructor); this table follows
`writeToParcel`, which is what the golden test pins.

## 3. Small parcelables (`result.rs`)

| class | wire | source |
|---|---|---|
| `ResultInfo` | String16 resultWho, int requestCode, int resultCode, `1`+Intent / `0`, strong binder `callerToken` (new in 16) | `app/ResultInfo.java:67-85` |
| `ReferrerIntent` (`com.android.internal.content`) | `Intent.writeToParcel`, String16 referrer, strong binder `callerToken` | `com/android/internal/content/ReferrerIntent.java` |
| `SceneTransitionInfo` (`ActivityOptions.SceneTransitionInfo`) | bool isReturning, int resultCode, typed Intent, `writeStringList`, typed `ResultReceiver`, int exitCoordinatorIndex | `app/ActivityOptions.java:3003` |
| `PictureInPictureUiState` | bool isStashed, bool isTransitioningToPip | |

## 4. Task descriptions (`taskinfo.rs`)

`TaskInfo.writeTaskToParcel` (`app/TaskInfo.java:470-530`), field by field: userId, taskId, effectiveUid, displayId, bool isRunning,
typed baseIntent, 4 x `ComponentName.writeToParcel` (static nullable form: a single `-1` for null) base/top/orig/real
activity, numActivities, long lastActiveTime, typed `TaskDescription`, bool supportsMultiWindow, int resizeMode,
`Configuration.writeToParcel` **inline**, `WindowContainerToken` **inline** (one strong binder, never null),
int topActivityType, typed `PictureInPictureParams`, bool shouldDockBigOverlays, int launchIntoPipHostTaskId,
int lastParentTaskIdBeforePip, typed Rect displayCutoutInsets, typed `ActivityInfo` topActivityInfo, bool isResizeable,
int minWidth, minHeight, defaultMinSize, `writeBinderList(launchCookies)`, typed Point positionInParent, int parentTaskId,
bool isFocused, isVisible, isVisibleRequested, isTopActivityNoDisplay, isSleeping, typed `LocusId`, int displayAreaFeatureId,
bool isTopActivityTransparent, isActivityStackTransparent, typed Rect lastNonFullscreenBounds, typed Uri capturedLink,
long capturedLinkTimestamp, int requestedVisibleTypes, long topActivityRequestOpenInBrowserEducationTimestamp, typed
`AppCompatTaskInfo`, typed Rect topActivityMainWindowFrame, bool isAppBubble. (`isInteractivePictureInPicture` exists in the
class but is not parceled.)

| class | prefix, then the task |
|---|---|
| `ActivityManager.RunningTaskInfo` | int id |
| `ActivityManager.RecentTaskInfo` | int id, int persistentId. `RecentTasks.createRecentTaskInfo`: `id` = the task id when running, **-1** when not; `persistentId` = the task id |
| `ActivityTaskManager.RootTaskInfo` | typed Rect bounds, int[] childTaskIds, String[] childTaskNames, typed Rect[] childTaskBounds, int[] childTaskUserIds, int visible, int position (`ActivityTaskManager.java:535`) |

Others: `AppCompatTaskInfo` (flags int, 4 ints -1 = unset, typed Rect, typed Rect, typed `CameraCompatTaskInfo` (2 ints),
float -1), `LocusId` (String16), `WindowContainerToken` (one binder: an `IWindowContainerToken`; the server must
always provide a real binder), `WaitResult` (int result, int timeout, nullable `ComponentName`, long totalTime, int
launchState), `PictureInPictureParams` (each field `1`+value or `0`: Rational = 2 ints; no `RemoteAction`s, refused on read).

`ActivityManager.TaskDescription` (`ActivityManager.java:2593-2650`): `1`+String16 label | `0`; `1`+`Icon` | `0`; colorPrimary,
colorBackground, statusBarColor, navigationBarColor, systemBarsAppearance, topOpaqueSystemBarsAppearance (int), 2 bool
contrast flags, resizeMode, minWidth, minHeight (int), `1`+String16 iconFilename | `0`, colorBackgroundFloating (int).
`Icon.writeToParcel` (`graphics/java/android/graphics/drawable/Icon.java:1143`, fetched singly, not in the sparse checkout):
type int, then RESOURCE(2) {String16 pkg, int resId, bool useMonochrome, float insetScale} / URI(4,6) {String16} / BITMAP(1,5)
and DATA(3) (an ashmem `Bitmap`/blob: not decoded), tint `0`/`1`+`ColorStateList` (refused), int blend mode. A bitmap icon makes
the rest unreadable: `TaskDescription::partial` is set and the label survives.

## 5. `ActivityOptions` (`options.rs`)

Not a Parcelable: a Bundle wrapper (`new ActivityOptions(Bundle)`, `toBundle()`, `ActivityOptions.java:1371`, `:2524`;
`ComponentOptions.java:50`). The wire is the `in Bundle options` of the AIDL methods (typed object, null allowed and
**common**). `options::key::*` lists every `KEY_*` string of 16 QPR2 (58 keys); `ActivityOptions::{from_bundle, to_bundle}`
decode/encode the scalar, Rect and binder-valued ones and keep the rest in `extra`. `toBundle` writes only non-default values, and
always the `animAbortListener` key (a null binder). `rbtask` reads `avoidMoveToFront` and `launchTaskId`.
Binder-only parcelable classes inside the bundle (`WindowContainerToken`) must be known to `rbabi_intent::ClassRegistry`:
`rbabi_lifecycle::register_classes()`.

## 6. Arguments of calls the generated stubs reject or cannot decode (`misc.rs`)

* `activityStopped(token, state, persistentState, handoffActivityData, description)` (oneway, code 6): typed Bundle, typed
  PersistableBundle, typed `HandoffActivityData`, `CharSequence` = int `1`/`0` presence + `TextUtils.writeToParcel` (`ActivityStoppedArgs`).
* `SizeConfigurationBuckets` (`window/SizeConfigurationBuckets.java:337`): a flag byte written as int32 (`0x1` horizontal,
  `0x2` vertical, `0x4` smallest, `0x8` screenLayoutSize, `0x10` screenLayoutLongSet), then each present int array.
* `HandoffActivityData`: `ComponentName` (non-null), `writePersistableBundle`, `1`+Uri / `0`.
* `SplashScreenViewParcelable` carries `Bitmap`s and a `SurfacePackage`: only an absent value (or caller-supplied raw bytes) can
  be written; a present one is refused on read.

## 7. Rust API map

| Java | Rust |
|---|---|
| `ClientTransaction` | `ClientTransaction` (+ `schedule_transaction`, `schedule_transaction_request`, `read_schedule_transaction`, `SCHEDULE_TRANSACTION`) |
| every `*Item` | `ClientTransactionItem::{LaunchActivity, ResumeActivity, ...}` over `LaunchActivityItem`, `ResumeActivityItem`, ...; `items::class_name::*`, `lifecycle_state::*` |
| `ResultInfo`, `ReferrerIntent`, `SceneTransitionInfo`, `PictureInPictureUiState` | same names (`result.rs`) |
| `TaskInfo` and subclasses | `TaskInfo` (+ `write_task`/`read_task`), `RunningTaskInfo`, `RecentTaskInfo`, `RootTaskInfo`, `TaskDescription`/`TaskIcon`, `WindowContainerToken`, `LocusId`, `AppCompatTaskInfo`, `CameraCompatTaskInfo`, `PictureInPictureParams`, `WaitResult` |
| `ActivityOptions` | `ActivityOptions`, `options::key::*` |
| `HandoffActivityData`, `SizeConfigurationBuckets`, `activityStopped` args | `HandoffActivityData`, `SizeConfigurationBuckets`, `ActivityStoppedArgs` |

## 8. Proposed `rbifaces/map.cfg` additions (not applied: not this crate's file)

```
android.app.ActivityManager.RunningTaskInfo = rbabi_lifecycle::RunningTaskInfo
android.app.ActivityManager.RecentTaskInfo = rbabi_lifecycle::RecentTaskInfo
android.app.ActivityTaskManager.RootTaskInfo = rbabi_lifecycle::RootTaskInfo
android.app.ActivityManager.TaskDescription = rbabi_lifecycle::TaskDescription
android.window.WindowContainerToken = rbabi_lifecycle::WindowContainerToken
android.app.WaitResult = rbabi_lifecycle::WaitResult
android.app.PictureInPictureParams = rbabi_lifecycle::PictureInPictureParams
android.app.PictureInPictureUiState = rbabi_lifecycle::PictureInPictureUiState
android.app.HandoffActivityData = rbabi_lifecycle::HandoffActivityData
android.window.SizeConfigurationBuckets = rbabi_lifecycle::SizeConfigurationBuckets
android.window.ActivityWindowInfo = rbabi_window::relayout::ActivityWindowInfo
android.app.servertransaction.ClientTransaction = rbabi_lifecycle::ClientTransaction
android.app.ActivityOptions.SceneTransitionInfo = rbabi_lifecycle::SceneTransitionInfo
default android.app.WaitResult
default android.app.ActivityManager.TaskDescription
default android.app.PictureInPictureParams
default android.app.PictureInPictureUiState
default android.window.SizeConfigurationBuckets
default android.app.servertransaction.ClientTransaction
default android.app.ActivityOptions.SceneTransitionInfo
```
plus `rbabi-lifecycle = { path = "../rbabi-lifecycle" }` in `crates/rbifaces/Cargo.toml`. Effect on `rbaidlc --report`
(measured with a scratch copy of the config; the generated code itself was not compiled): 2896 -> **2938** supported methods (of 3700);
`IActivityTaskManager` 83 -> 92 of 102, `IActivityClientController` 66 -> 71 of 72, `ITaskStackListener` 17 -> 26 of 27,
`IAppTask` 6 -> 7 of 7, `IApplicationThread` 57 -> 59 of 66 (`scheduleTransaction`, `scheduleOnNewSceneTransitionInfo`). The ten
`IActivityTaskManager` methods that stay unsupported: `getRecentTasks` (generic `ParceledListSlice`), `reportAssistContextExtras`,
`addAppTask` and `getTaskDescriptionIcon` (`Bitmap`), `getTaskSnapshot`, `takeTaskSnapshot`,
`registerRemoteAnimationForNextActivityStart`, `registerRemoteAnimationsForDisplay`, `onSplashScreenViewCopyFinished`,
`startBackNavigation`; the one in
`IActivityClientController` is `registerRemoteAnimations`. `rbsvc-task` answers all of them by hand (see `docs/svc/task.md`).

## 9. UNVERIFIED

1. Nothing here was compared with a capture from a real `system_server`: every layout is the Java source's order, hand-checked
   (golden tests are written from the source, not from the writer). The first real evidence is a recorded `scheduleTransaction`.
2. `IApplicationThread.scheduleTransaction` = code 55 and the typed-object marker around the `ClientTransaction` follow the AIDL
   rules (`docs/AIDL.md`), not generated Java.
3. `Icon` was read from a singly fetched `Icon.java` (the `graphics/` tree is not in the checkout); `ColorStateList` tints and
   bitmaps are not decoded.
4. `PictureInPictureParams` with `RemoteAction`s, `SplashScreenViewParcelable`, `HandoffActivityData` in a non-null form were never
   produced by a real app here.
5. `TaskInfo` default values the Java constructor leaves at 0 (`parentTaskId`, `launchIntoPipHostTaskId`, `minWidth`...) are
   what `Task.fillTaskInfo` overwrites on the server; `rbsvc-task` sets the ones it knows (-1 for "none").
6. `ActivityOptions` decoding was derived from the constructor/`toBundle`; the values of `ANIM_*`, `MODE_BACKGROUND_ACTIVITY_START_*`
   other than `SYSTEM_DEFINED` were not cross-checked.
