# `rbsvc-notify`: the binder face of the notification manager

Crate `crates/rbsvc-notify` (wire formats: `docs/abi/android16/notification.md`, core: `docs/core/rbnotify.md`). It registers the
real Android 16 service `notification` (`android.app.INotificationManager`) so apps use the unmodified `NotificationManager`, calls
back `INotificationListener` binders and the toast callbacks, and connects the Rubisco shell (the privileged listener, SystemUI's
role) through `ShellSink` and the binder service `com.rubisco.notification_shell` (`com.rubisco.INotificationShell`).

```
 app NotificationManager --INotificationManager--> NotificationManagerBinder = generated stub + hand marshalled codes
 listener apps (NLS)  <--INotificationListener (oneway, hand written proxy)--  executor (state.rs)
 shell  <--ShellSink / INotificationShellCallback--                              ^ Effects, collected under the lock,
 ManagerImpl -> Shared { Mutex<Inner{ NotificationService, Handles, listeners, toast maps }>, Env, ShellSink }   run after it is released
```

## Pieces

| module | what |
|---|---|
| `env` | the small traits the adapter needs (`Clock`, `PackageSource`, `PermissionSource`, `ForegroundSource`, `SettingsSource`, `TelecomSource`, `CallerInfoSource`, `PendingIntentSender`, `BroadcastSink`, `ListenerBinder`, `ToastWindows`, `AppCrasher`) bundled in `Env`; `BinderCaller` = `rbbinder::calling_uid/pid`; `StaticEnv` is a recording in-memory implementation for tests and bring-up |
| `state` | `Shared` (state behind one mutex), `NotifyHost` (`rbnotify::Host` over `Env`; `emit` collects), the effect executor, listener / toast bookkeeping, death handling |
| `handles` | the adapter side of `BlobRef` / `IconRef` / `PendingIntentRef` (`HandleStore` of `rbabi-notif`): parsed `Notification`s of live records, icons interned by content, pending intents by binder identity; GC when more than twice the live set accumulates (skipped while something is snoozed, the core has no accessor for snoozed records) |
| `manager` | `ManagerImpl`: the generated `INotificationManager` trait (all 116 supported methods) + `NotificationManagerBinder` (intercepts 58 codes, delegates the rest to `NotificationManagerStub`) |
| `listener` | hand written client of `INotificationListener` + the `IDispatchCompletionListener` service |
| `shell_api`, `shell` | `ShellSink`, `RecordingShell`; `INotificationShell` service, `ShellForwarder` (sink -> remote callbacks), the shell parcels |
| `conv` | core types <-> wire types (channels, groups, policy, zen rules, rankings) |
| `lib` | `NotifyServer` (owner), `install(cm, &server)` registering `notification` and `com.rubisco.notification_shell` like `crates/rbserver/src/sm.rs`, `tick` / `next_deadline_ms` / `start_ticker`, system callbacks |

Caller identity: `Env.caller` (`BinderCaller` in the server). Effects order and the "after unlock" rule: `Shared::with_core`.

## `INotificationManager` (170 methods, codes verified against `rbifaces`)

* **Answered through the core (about 90)**: enqueue, cancel (tag, all), toasts (`enqueueToast`, `enqueueTextToast`, `cancelToast`, `finishToken`,
  rate limiting), channels and groups (create / update / get / delete / counts / bypass-DND / conversation channels), enabled / badge /
  bubble / importance-lock prefs, delegates, listener registration and every `*FromListener` call, hints, interruption filter, zen mode,
  policy and policy access, automatic zen rules (stored, never evaluated), call filter, backup / restore, `getAppActiveNotifications`,
  `getActiveNotifications*` / `getHistoricalNotifications*` (system callers), listener access grants, promotion prefs.
* **Hand marshalled (types the AIDL generator cannot map)**, code -> what: 7 `enqueueNotificationWithTag` (`Notification`, permission gated
  extras stripped first), 33-35 create channels / groups (`ParceledListSlice`), 38-43 groups / update, 46-49 / 51 / 52 channel getters, 57-59,
  62-63 (`NotifyingApp`), 69-73 `StatusBarNotification[]` / history (`getNotificationHistory` = typed null), 86-87 `getActive/SnoozedNotificationsFromListener`
  (trim honoured), 96-99 privileged listener channel calls, 105 / 118-120 null `ComponentName`, 125 / 129 / 130 `Policy`, 134-138 / 143-144 zen
  rules, 147 `getAppActiveNotifications`, 151 `canUseFullScreenIntent` (the `AttributionSource` is not parsed; the caller's uid decides), 154 `pullStats`
  (0, empty list), 155-156 listener filter (allow all: types 15). 36 / 37 / 41 (conversations, recent blocked groups): empty slice.
  100-102 (assistant adjustments), 127 `notifyConditions`: accepted and ignored.
* **Neutral answers** (assistant / NAS, private notifications, bubbles enabled = true, invalid-message state, `isInCall` via `TelecomSource`):
  see `manager.rs`. `getZenModeConfig` (124) is answered (system / `STATUS_BAR_SERVICE` only): `ZenModeConfig` with a manual rule while DND is on (`MANUAL_RULE`, enabler `android`), the core's automatic rules as `ZenRule`s (name, mode from the interruption filter, condition id, owner package), no deleted rules, `hasPriorityChannels` from the consolidated policy. `getAutomaticZenRules` (136) returns `ParceledListSlice<AutomaticZenRule.AzrWithId>` as Android 16's `NotificationManager` expects (it was `AutomaticZenRule` elements before: fixed).

Exceptions: `NotifyError` kinds map to `Status::{security, illegal_argument, illegal_state, null_pointer}` with the core's Android messages.

## Listener callbacks (`INotificationListener`, all `oneway`, Android 16 signatures with `long dispatchToken`)

`ListenerEvent::Connected` -> `onListenerConnected(update, completionListener, token)`; `Posted` -> `onNotificationPostedFull(sbn, update, token)`
(trim light drops RemoteViews and the large icon); `Removed` -> `onNotificationRemovedFull(sbn, update, stats, reason, token)`;
`RankingUpdate`, `HintsChanged`, `InterruptionFilterChanged`, `StatusBarIconsBehaviorChanged`, `ChannelModification`, `ChannelGroupModification` likewise.
The `NotificationRankingUpdate` travels in a sealed `memfd`. A `DEAD_OBJECT` from a callback runs `on_listener_died` (also on link-to-death).
`onNotificationPosted` (holder variant), `...EnqueuedWithChannel*`, `...SnoozedUntilContext*` and the other listener interface methods are not sent.

## Toasts

`enqueueToast`: the callback binder is linked to death and mapped to a `CallbackRef`; `ToastShow` -> `ITransientNotification.show(windowToken)` with a
local binder per `AddToastWindowToken` (also reported to `ToastWindows`), `ToastHide` -> `hide()`. A failed `show` -> `on_toast_callback_dead`.
`enqueueTextToast`: `ShellSink::toast_show` (+ `ToastHide` -> `toast_hide`); the shell reports `toastShown(token)` / `toastHidden(token)` and the service calls
`ITransientNotificationCallback.onToastShown/Hidden` on the app. Durations and timers belong to the core: call `NotifyServer::tick()` (or `start_ticker`).

## `com.rubisco.INotificationShell` (hand written; all calls need system or `STATUS_BAR_SERVICE`)

Descriptor `com.rubisco.INotificationShell`, codes `FIRST_CALL_TRANSACTION + n`: 1 `registerCallback(IBinder)` (also registers the shell as the privileged
listener, component `com.rubisco.shell/com.rubisco.shell.NotificationShell`, user ALL), 2 `unregisterCallback`, 3 `getActiveNotifications() -> int N + ShellNotification[]`,
4 `getNotification(key) -> typed android.app.Notification`, 5 `notificationClicked(key)` (sends `contentIntent` through `PendingIntentSender`, then the core's
click rules: only `AUTO_CANCEL` cancels), 6 `notificationCleared(key)`, 7 `clearAll(userId)`, 8 `sendAction(key, index)`, 9 `sendReply(key, index, resultKey, text)`
(validated against the action's remote inputs; the text goes to the sender as `SendRequest.reply`), 10 `snooze(key, ms)`, 11 / 12 `toastShown/Hidden(long token)`, 13 `getRanking()`.

`ShellNotification` parcel: `int version(1)`, key, package, opPackage (String16), `int uid, initialPid, userId, id`, `String16 tag`, `long postTime`, channel id / name,
`int importance, channelImportance`, `String16 channelGroup, groupKey, overrideGroupKey`, `bool isGroupSummary, isAutogroupSummary`, `String16 sortKey`, `long when`, `int flags`,
`bool clearable, ongoing, isForegroundService`, `int fgsType, color`, `String16 category`, `int visibility`, then `int 1` + `Notification` (`rbabi-notif`; reader:
`ShellNotificationParcel::read`). `ShellRanking`: `int N` + (key, rank, importance, matchesInterruptionFilter, visibilityOverride, suppressedVisualEffects, overrideGroupKey,
canBubble, isConversation, isAmbient, `long lastAudiblyAlertedMs`, isNoisy). Callback interface `com.rubisco.INotificationShellCallback` (oneway): 1 `onConnected(ranking)`,
2 `onPosted(notification, ranking)`, 3 `onRemoved(notification, ranking, reason)`, 4 `onRankingUpdate`, 5 `onAlert(key, package, userId, sound, usage, vibrate{0 none,1 default,2 + long[]},
insistent, light{0 | 1 argb on off}, inCall)`, 6 `onClearAlert(key)`, 7 `onToastShow(uid, package, long token, display, duration, isSystem, text)`, 8 `onToastHide(package, token)`,
9 `onDeveloperWarning(uid, text)`, 10 `onHintsChanged`, 11 `onInterruptionFilterChanged`. An in-process shell implements `ShellSink` instead (`NotifyServer::set_shell`).

## Deliberately different

* Autogroup summaries are created by the core without a `Notification`: `state::synth_notification` builds a minimal one (title / text / channel / group / flags).
* `NotificationChannel` -> core drops `VibrationEffect` and the audio content type; the wire channel returned rebuilds `AudioAttributes` from the usage (content type 4).
* `AutomaticZenRule` -> core keeps name, owner package, condition id, filter, enabled; `ZenPolicy` / `ZenDeviceEffects` / configuration activity are not stored (the rule echoes back without them).
* One mutex serialises the core; listener callbacks run on the calling binder thread after the lock is released (a slow listener delays that caller, not the service).
* `getActiveNotifications` for non-system callers is refused with the `ACCESS_NOTIFICATIONS` message; apps use `getAppActiveNotifications` as the framework does.
* Persistence: `set_policy_store(Box<dyn Store + Send>)`; `Effect::PolicyDirty` saves immediately (no debounce).

## UNVERIFIED

* No real Android peer was run: every layout is derived from source; the first oracle is the bring-up (`rbtrace` recordings). The e2e test proves our own client and server agree over the real driver
  (fd inside an extras parcelable, binders, oneway callbacks, the driver's sender uid).
* `Icon` / `Bitmap` / `AudioAttributes` / `MediaSession` / `InstanceId` were fetched, not read from the checkout (cited in `docs/abi/android16/notification.md`).
* Text spans 22, 26, 30 are refused; `ShortcutInfo` in a `Ranking` is refused; `RemoteViews` `SetRemoteCollectionItemListAdapterAction` with a service `Intent` relies on `rbabi_intent::Intent` parsing the intent's extras.
* `memfd` as the ranking `SharedMemory` (real system_server uses `SharedMemory.create`, ashmem or memfd by Android version): the receiving `SharedMemory(FileDescriptor)` does `fstat` / ioctl sizing, believed fine for a memfd.
* `INotificationListener` transaction codes and `onListenerConnected`'s completion-listener protocol follow the generated table / Java stub, not a recording.
* `canUseFullScreenIntent` ignores the `AttributionSource` (not parsed).

## Tests (`cargo test -p rbsvc-notify`, 19)

`inproc` (5, incl. zen config / AzrWithId / the Settings getters): post with actions, inline reply, progress, big text and messaging, update, cancel; Android exception messages; channels / groups CRUD and system access; `golden` (4): byte goldens of the
hand marshalled replies and listener calls; `listeners` (9): listener connect / posted / removed / cancel / unregister / trim, refusal paths, channel callbacks, dead listener, text and custom toast flows, shell
service end to end (register, ranking, click, reply, clear all, security), stripped gated extras, policy persistence; `e2e` (1, VM rig): servicemanager + service + app process (real uid 10123) + listener over a real binder
device with a file descriptor in the notification.
