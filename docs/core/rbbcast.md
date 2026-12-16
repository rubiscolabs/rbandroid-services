# rbbcast: broadcast delivery core

Crate: `crates/rbbcast` (std only, no dependencies). Reference: Android 16 QPR2
(`android16-qpr2-release`), `frameworks/base/services/core/java/com/android/server/am/`:
`BroadcastController`, `BroadcastQueueImpl`, `BroadcastProcessQueue`, `BroadcastRecord`,
`BroadcastSkipPolicy`, `BroadcastFilter`, `ReceiverList`, `BroadcastConstants`, plus
`pm/resolution/ComponentResolver`, `IntentResolver`, `pm/SaferIntentUtils`, `pm/BroadcastHelper`,
`am/UserController` and the app side `LoadedApk.ReceiverDispatcher`, `ActivityThread.handleReceiver`,
`BroadcastReceiver.PendingResult`.

It is the functional core behind `Context.sendBroadcast`, `sendOrderedBroadcast`,
`sendStickyBroadcast`, `registerReceiver`, `unregisterReceiver`, `removeStickyBroadcast` and the
system's own boot/user/package broadcasts. No binder, no threads, no clock; the binder adapter
(`rbserver`) wraps it.

## Which implementation: the modern per-process queue

The `android16-qpr2-release` checkout has exactly one queue implementation, `BroadcastQueueImpl`
(the per-process one that earlier branches called `BroadcastQueueModernImpl`; the abstract base is
`BroadcastQueue`, and the legacy two-queue `BroadcastDispatcher` is not in `am/`). `rbbcast` follows
its observable behaviour:

* one `BroadcastProcessQueue` per `(process name, uid)`, three pending deques (urgent / normal /
  offload) with the anti-starvation counters (`MAX_CONSECUTIVE_URGENT/NORMAL_DISPATCHES`);
* a *runnable at* time per queue (enqueue time of the next entry plus a delay chosen by
  `updateRunnableAt`: foreground/interactive/instrumented/uid-foreground/top/persistent get
  `-120 s`, ordered/alarm/prioritized/manifest/result-to/core uid get `0`, normal apps `+500 ms`,
  cached (freezable) apps `+120 s`, infinite defer for deferrable broadcasts to cached apps,
  `MAX_PENDING_BROADCASTS` bypasses all delays);
* at most `MAX_RUNNING_PROCESS_QUEUES` (4) queues running, +1 extra slot only for urgent work, and at
  most one cold start in flight; a running queue is retired after 16 active deliveries (core uids:
  16 blocking / 64 non-blocking);
* inside one process, a single receiver at a time; across processes only ordered / prioritized
  broadcasts constrain order (`blockedUntilBeyondCount`);
* unordered registered receivers are "assumed delivered" (no `finishReceiver`), everything else is
  blocking and armed with the 10 s (foreground flag) / 60 s (background) timeout;
* ordered: priority order inside one merged registered+manifest list, result code/data/extras
  passed along, `abortBroadcast` skips the rest (unless `FLAG_RECEIVER_NO_ABORT`), final `resultTo`
  fires when every receiver is *beyond* (terminal or deferred).

aconfig flags (`broadcasts_flags.aconfig` only has `log_broadcast_processed_event`: statsd logging,
not modelled). `Flags.deferOutgoingBroadcasts`, `blockNullActionIntents`,
`enableIntentMatchingFlags` are not modelled (see UNVERIFIED in the crate README).

## Shape

```rust
let mut core = Broadcaster::new(Config::default());
let effects: Vec<Effect> = core.process_attached(&env, now_ms, ProcessInfo { .. });
let out = core.broadcast_intent(&env, now_ms, BroadcastArgs { .. })?;   // Outcome { value: i32, effects }
```

`env: &dyn Env` is `Host` (read-only queries) + `PackageInfoSource` (manifest receiver roster); the
adapter implements both over live services. Every input advances the core's notion of time to
`now_ms` (monotonic: it never goes back), mutates state, runs the scheduler to a fixpoint (what
the Java `MSG_UPDATE_RUNNING_LIST` handler does), and returns the effects. `next_wakeup()` tells the
adapter when to call `tick(now)` next (a delay expiring, an ANR deadline, a cold start giving up).
`Broadcaster: Send` (records are `Arc<Mutex<_>>`), so the adapter can keep it in a `Mutex`.

### Inputs

| method | Java it replaces |
|---|---|
| `register_receiver(env, now, RegisterArgs) -> Result<Outcome<Option<Intent>>, BcastError>` | `registerReceiverWithFeature` |
| `unregister_receiver(env, now, BinderId) -> Vec<Effect>` | `unregisterReceiver` |
| `registered_intent_filters(BinderId) -> Option<Vec<Filter>>` | `getRegisteredIntentFilters` |
| `broadcast_intent(env, now, BroadcastArgs) -> Result<Outcome<i32>, BcastError>` | `broadcastIntentWithFeature`, `broadcastIntentInPackage`, in-system `broadcastIntentLocked` |
| `unbroadcast_intent(env, pid, uid, &Intent, resolved_type, user) -> Result<(), BcastError>` | `unbroadcastIntent` |
| `finish_receiver(env, now, who: BinderId, code, data, extras, abort, flags) -> Vec<Effect>` | `finishReceiver` (oneway) |
| `process_attached(env, now, ProcessInfo)` / `process_died(env, now, pid)` / `process_start_failed(env, now, name, uid)` | `attachApplication`, `cleanUpApplicationRecordLocked`, `startProcessLocked` failing |
| `set_process_state(env, now, pid, ProcessState)` | `setProcessAndUidState` (uid foreground, freezable, instrumented, persistent, top, debugging, crashing, killed, in full backup, reported proc state) |
| `package_changed(Option<UserId>)` | invalidates the manifest receiver index (install, update, enable/disable, uninstall) |
| `cleanup_disabled_package_receivers(env, now, pkg?, classes?, user)` | `cleanupDisabledPackageReceiversLocked` |
| `remove_sticky_broadcasts_for_user(user)` | `removeStickyBroadcasts` |
| `tick(env, now)` / `next_wakeup()` / `set_processes_ready(bool)` | timers; `systemReady` |
| `is_idle()`, `pending_receivers()`, `running_queues()`, `sticky_broadcasts(action, user)`, `dump()`, `stats()` | `dumpsys activity broadcasts`, tests |

`helpers::*` build the system's own broadcasts with the flags/extras/permissions Android 16 gives
them: `locked_boot_completed`, `boot_completed`, `user_started/unlocked/stopped/foreground/background/
switched/starting/stopping/added/removed`, `shutdown`, `package_added/removed/replaced/changed/
data_cleared/restarted`, `my_package_replaced`, `uid_removed`. Send them with `broadcast_intent`.

### Effects

| effect | what the adapter does |
|---|---|
| `DeliverToRegistered(RegisteredDelivery)` | `IApplicationThread.scheduleRegisteredReceiver` (below) |
| `DeliverToManifest(ManifestDelivery)` | `IApplicationThread.scheduleReceiver` (below) |
| `FinishedBroadcast(FinishedBroadcast)` | the sender's `resultTo`: `scheduleRegisteredReceiver(resultTo, intent, code, data, extras, ordered=false, sticky, assumeDelivered=true, user, procState, sentFromUid, sentFromPackage)`; `pid == None` means system_server itself: call the local `IIntentReceiver.performReceive`. `canceled` = refused broadcast (`RESULT_CANCELED`, `scheduleCanceledResultTo`) |
| `StartProcess(StartProcess)` | `ActivityManagerService.startProcessLocked(processName, appInfo, knownToBeDead=true, intentFlags, HostingRecord(BROADCAST, component, action), zygotePolicy, allowWhileBooting)`; later call `process_attached`, or `process_start_failed` |
| `Anr(Anr)` | `appNotResponding(app, TimeoutRecord.forBroadcastReceiver(intent, package, class))` (the core has already moved on to the next receiver) |
| `Skipped(Skipped)` | log line for `dumpsys` (reason string is the Java message); also emitted for failures (`"failure: ..."`) |
| `SideEffect(SideEffect)` | the activity-manager work `broadcastIntentLocked` does for special actions (force stop on `PACKAGE_REMOVED`, appops reset on `UID_REMOVED`, recents cleanup, `PROXY_CHANGE`...), the permission check on the sender has already passed |
| `BroadcastCompleted{broadcast,..}` | `notifyFinishBroadcast` (history/stats) |
| `TempAllowlist{uid,duration_ms,reason}` | `tempAllowlistUidLocked` when a receiver with `BroadcastOptions.setTemporaryAppAllowlist` is dispatched |
| `ColdStartAbandoned{..}` | a pending cold start exceeded `PENDING_COLD_START_ABANDON_TIMEOUT_MILLIS`; the broadcast is retried once |

## What the binder adapter must answer

All of these are `android.app.IActivityManager` transactions (AIDL in
`core/java/android/app/IActivityManager.aidl`). `caller` is the app's `IApplicationThread` (the same
binder identity `ProcessInfo.app_thread` was registered with). Calling pid/uid come from the binder
call (`calling_pid()`, `calling_uid()`); a refusal is a `BcastError` the adapter writes as the
corresponding exception in the reply (`Security` -> `java.lang.SecurityException`, `IllegalArgument`
-> `IllegalArgumentException`, `IllegalState` -> `IllegalStateException`; `err.exception()` and
`err.message()`).

1. `Intent registerReceiverWithFeature(in IApplicationThread caller, in String callerPackage, in String callingFeatureId, in String receiverId, in IIntentReceiver receiver, in IntentFilter filter, in String requiredPermission, int userId, int flags)`
   -> `RegisterArgs { caller, caller_package, feature, receiver_id, receiver: Some(id) or None,
   filter, permission, user_id, flags }`. Returns the sticky `Intent` (or null) from
   `Outcome::value`. `receiver == null` (no `IIntentReceiver`) is the sticky read used by
   `BroadcastStickyCache`; nothing is registered. Also answer the older `registerReceiver(caller,
   callerPackage, receiver, filter, requiredPermission, userId, flags)` (maxTargetSdk 29) the same way
   with `feature = None`. The adapter keeps the `IIntentReceiver` proxy alive and calls
   `unregister_receiver`/`process_died` on binder death (`ReceiverList.binderDied`).
2. `void unregisterReceiver(in IIntentReceiver receiver)` -> `unregister_receiver`.
3. `List<IntentFilter> getRegisteredIntentFilters(in IIntentReceiver receiver)` ->
   `registered_intent_filters`.
4. `int broadcastIntentWithFeature(in IApplicationThread caller, in String callingFeatureId, in Intent intent, in String resolvedType, in IIntentReceiver resultTo, int resultCode, in String resultData, in Bundle map, in String[] requiredPermissions, in String[] excludePermissions, in String[] excludePackages, int appOp, in Bundle options, boolean serialized, boolean sticky, int userId)`
   -> `BroadcastArgs { caller: Some(thread), calling_pid/uid, real_calling_pid/uid = same, caller_package
   = the app's package, feature, intent, resolved_type, result_to: Some(ResultTo{receiver, app:
   None}) (the core fills the caller's pid), result_code, result_data, result_extras = map,
   required/excluded_*, app_op, options (decode `BroadcastOptions` bundle), ordered = serialized,
   sticky, user_id }`. The return value is `Outcome::value` (`BROADCAST_SUCCESS` 0,
   `BROADCAST_STICKY_CANT_HAVE_PERMISSION` -1, `BROADCAST_FAILED_USER_STOPPED` -2). The deprecated
   `broadcastIntent(caller, intent, resolvedType, resultTo, resultCode, resultData, map,
   requiredPermissions, appOp, options, serialized, sticky, userId)` is the same with empty exclusions
   and no feature. The adapter must reject Intents/Bundles carrying file descriptors
   (`IllegalArgumentException`: "File descriptors passed in Intent" / "...in Bundle") before calling.
5. `void unbroadcastIntent(in IApplicationThread caller, in Intent intent, int userId)` ->
   `unbroadcast_intent(env, calling_pid, calling_uid, &intent, None, userId)`.
6. `oneway void finishReceiver(in IBinder who, int resultCode, in String resultData, in Bundle map, boolean abortBroadcast, int flags)`
   -> `finish_receiver(env, now, BinderId(who), ...)`. `who` is the app's `IApplicationThread` binder
   (`PendingResult.mToken`). Apps call it only when the delivery was not `assume_delivered`
   (unordered calls pass `0, null, null, false`). Late/duplicate calls are ignored.
7. `attachApplication(in IApplicationThread app, long startSeq)` / `finishAttachApplication`:
   the adapter's process table calls `process_attached` once `bindApplication` is done (the app can
   take `IApplicationThread` calls), with `ProcessInfo` (`pid`, `uid`, `process_name`, `app_thread`,
   `packages`, `target_sdk`, `persistent`, `instant_app`); death -> `process_died`.
8. In-system senders (`PendingIntent` broadcasts: `PendingIntentRecord` ->
   `broadcastIntentInPackage`; `AlarmManager`, `UserController`, `PackageManagerService`) call
   `broadcast_intent` with `caller: None`, the right `calling_uid/pid` and `caller_package`, and for
   a result receiver inside system_server `result_to = Some(ResultTo { receiver: <local id>, app: None })`.

### App side: what the effects become

`IApplicationThread` (oneway, `IApplicationThread.aidl`):

* `DeliverToRegistered` ->
  `scheduleRegisteredReceiver(in IIntentReceiver receiver, in Intent intent, int resultCode, in String data, in Bundle extras, boolean ordered, boolean sticky, boolean assumeDelivered, int sendingUser, int processState, int sentFromUid, in String sentFromPackage)`
  with `receiver` = the registered `IIntentReceiver` (`RegisteredDelivery.receiver`), `intent`,
  `result_code`, `result_data`, `result_extras`, `ordered`, `sticky` (= initial sticky replay),
  `assume_delivered`, `sending_user`, `process_state`, `sent_from_uid` (-1 unless share-identity),
  `sent_from_package`. Send it on `app_thread`.
* `DeliverToManifest` ->
  `scheduleReceiver(in Intent intent, in ActivityInfo info, in CompatibilityInfo compatInfo, int resultCode, in String data, in Bundle extras, boolean ordered, boolean assumeDelivered, int sendingUser, int processState, int sentFromUid, in String sentFromPackage)`
  with `intent` (component already set to the receiver), `info` = the receiver's `ActivityInfo` built
  from `ManifestDelivery.receiver` (the `ReceiverInfo` the roster supplied; keep the original
  `ActivityInfo` next to it, or rebuild it), `compatInfo` = the app's (adapter), `assume_delivered`
  is always false. (`scheduleReceiverList(List<ReceiverInfo>)` is not used by this queue.)
* The app answers a blocking delivery with `finishReceiver` (above); for `ordered` ones with the
  final `resultCode/resultData/extras/abort`.
* If delivering to a thread fails (dead binder), the adapter must kill/declare the process dead and
  call `process_died`: the active receiver then fails (`DELIVERY_FAILURE`), pending registered
  receivers are skipped, pending manifest receivers cold-start again.

### What the core asks the host (`trait Host`)

`check_permission(permission, pid, uid)` (the root/system/isolated shortcuts of
`ActivityManager.checkComponentPermission` are applied by the core), `is_protected_broadcast`,
`has_permission` (receiver-side data-delivery check), `permission_to_op`, `check_op`, `note_op`,
`is_valid_op`, `package_has_permission`, `is_signature_permission`, `package_state` (stopped /
available / permission review / instant), `user_state` (`running`, `unlocked` = unlocking or
unlocked), `started_users` (expansion of `USER_ALL`), `current_user` (expansion of
`USER_CURRENT`), `run_in_background_mode` (`OP_RUN_IN_BACKGROUND` for pre-O apps),
`is_uid_exempt_from_background_check` (pending top / temp allowlist), `can_close_system_dialogs`,
`package_exists`, `firewall_allows`, `association_allowed`. Defaults are permissive except
`check_permission`, `is_protected_broadcast` and `package_has_permission`, which must be answered.

`PackageInfoSource::manifest_receivers(user)` returns every `<receiver>` as a `ReceiverInfo`
(component, process, uid for that user, exported, permission, enabled, filters in declaration order
each with its priority, direct-boot aware, target sdk, system app, single-user, instant-app flags,
attribution tags, `limit_priority_scope` compat state). The core matches intents against the filters
itself and keeps a per-user index until `package_changed`.

The implicit-broadcast exemption list (`Config::allow_implicit_broadcasts`, the
`<allow-implicit-broadcast>` entries of sysconfig) defaults to the 23 actions of the Android 16
system image's `framework-sysconfig.xml`; load `product/etc/sysconfig/*.xml` additions into it.

## Behaviour map (what was read, where)

| rule | source |
|---|---|
| exported flag requirement for context receivers (target >= 34), both-flags error, sticky read | `BroadcastController.registerReceiverWithFeatureTraced` |
| system receivers of `USER_/PACKAGE_/UID_/EXTERNAL_` get `SYSTEM_HIGH_PRIORITY` when priority is 0 | same |
| protected broadcasts only from system / persistent callers; widget action restriction | `broadcastIntentLockedTraced` |
| `FLAG_EXCLUDE_STOPPED_PACKAGES` always added; `REGISTERED_ONLY` before boot; unordered `resultTo` core only; stopped user -> -2 | same |
| special actions (`PACKAGE_*`, `UID_REMOVED`, `EXTERNAL_*`, `PACKAGES_[UN]SUSPENDED`, time, proxy, `INSTALL_SHORTCUT` dropped, `PRE_BOOT_COMPLETED` timeout-exempt, `CLOSE_SYSTEM_DIALOGS`) | same |
| sticky storage/replacement/permission/conflict with `USER_ALL`; replay with `initialSticky`; "exported or same uid" return rule | same + `registerReceiver...` |
| receiver resolution, one result per component/receiver, sort by priority; manifest sort tie-breaks | `IntentResolver.queryIntent`, `ComponentResolver.RESOLVE_PRIORITY_SORTER` |
| registered+manifest merge (`>=` puts registered first) and skip of the package being added | `broadcastIntentLockedTraced` |
| implicit intents only match exported components (target > 33) | `SaferIntentUtils.filterNonExportedComponents` |
| skip policy (permissions both ways, appops, exported, instant, excluded perms/packages, background execution, availability, user running, target-sdk window) | `BroadcastSkipPolicy` (+ `ActivityManagerService.getAppStartModeLOSP`, `appRestrictedInBackgroundLOSP`) |
| queue selection, runnable-at, deferral, retirement, cold start slot, timeouts | `BroadcastQueueImpl`, `BroadcastProcessQueue`, `BroadcastConstants`, `ActivityManagerService` (`BROADCAST_FG/BG_TIMEOUT`) |
| ordered semantics (`blockedUntilBeyondCount`, abort, result chaining, `NO_ABORT`) | `BroadcastRecord`, `BroadcastQueueImpl.finishReceiverLocked` |
| `finishReceiver` token = `IApplicationThread`; unregistered receivers are acknowledged by the app | `BroadcastReceiver.PendingResult`, `LoadedApk.ReceiverDispatcher` |
| boot/user/package broadcast flags and extras | `UserController`, `BroadcastHelper` |

Tests: see `crates/rbbcast/README.md` for the scenario list.
