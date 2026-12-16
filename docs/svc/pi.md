# rbpi (binder faces): PendingIntent and URI-grant services

Crate `crates/rbpi`, module `rbpi::svc`. The binder face of the two cores of `docs/core/rbpi.md`, and their wiring into `rbsvc-am`
(`docs/svc/am.md`). Everything `docs/svc/am.md` lists as "PendingIntent / IntentSender ... **not written**" and "URI grants (not modelled)"
is answered here once `rbpi::svc::install::install` has run.

```
app --binder--> activity (AmBinder)  --CodeHandler hook-->  PiAmHandler  (IActivityManager PendingIntent methods)   --> PendingIntentService
                                     --CodeHandler hook-->  UriAmHandler (IActivityManager URI methods)             --> UriGrantsService
app --binder--> <IIntentSender>  (one RecordBinder object per PendingIntentRecord, served by system_server's process)  --> PendingIntentService::send
app --binder--> uri_grants (IUriGrantsManager, UriGrantsBinder)                                                           --> UriGrantsService
PendingIntentService --PiEnv--> AmEnv: rbsvc-am Core (broadcast_intent_in_package, start_service as creator, temp allowlist)
                                       + ActivityLauncher (TaskBridge over rbsvc-task)
```

## Files

| file | content |
|---|---|
| `pending.rs` | `PendingIntentService` (controller behind a lock + binder objects + plan execution), `RecordBinder` (the `IIntentSender`), creator tokens, effects |
| `amwire.rs` | `PiAmHandler`: decoders/encoders of the 13 PendingIntent methods, installed as a `rbsvc_am::CodeHandler` |
| `urisvc.rs` | `UriGrantsService`, `UriGrantsBinder` (`android.app.IUriGrantsManager`), `UriAmHandler` (5 `IActivityManager` URI methods), `OwnerToken` |
| `env.rs` | `PiEnv` (system seam), `AmEnv` (real, over `rbsvc-am::Core`), `ActivityLauncher`, `WorldAdapter` |
| `adapters.rs` | the other services' seams: `NotifySender`, `PmSender`, `TaskBridge` (`IntentSenderResolver` + `ActivityLauncher`) |
| `events.rs` | `PackageEvents` (`ProcessEventsSink`): full uninstall cancels PendingIntents, removes URI grants |
| `install.rs` | `install(am, service_manager, launcher, uri_env, store) -> Installed{pending_intents, uri_grants}`, `add_service` |
| `fakes.rs` | `FakeEnv` (records what a send executed), `FakeUriEnv` |

## Wiring

```rust
let am = ActivityManager::new(host, AmOptions::default());
let bridge = TaskBridge::new(task_service.clone());                       // ActivityLauncher + IntentSenderResolver for rbsvc-task
let rbpi = rbpi::svc::install::install(&am, &service_manager_binder, bridge.clone(), uri_env /* Arc<dyn UriSvcEnv> */, Some(store))?;
bridge.attach(rbpi.pending_intents.clone());                               // the service needs the launcher, the resolver needs the service
//   install(): am.add_handler(PiAmHandler), am.add_handler(UriAmHandler), am.add_sink(PackageEvents), addService("uri_grants"), restore()
notify_env.intents = Arc::new(NotifySender::new(rbpi.pending_intents.clone()));        // rbsvc-notify seam
pm_host.intents    = Arc::new(PmSender { svc: rbpi.pending_intents.clone() });         // rbsvc-pm seam
```

## Identity of a PendingIntent

Android compares PendingIntents by the identity of their `IIntentSender` binder. One `RecordBinder` exists per record, created with the
record and found again through `binder_key`; a second `getIntentSender` with an equal key returns the same object. Tokens that apps hold
are therefore the *same node* in every process: equality across processes works by this identity (tested in `tests/e2e.rs`: the creator gets
the same binder twice; the sender, another process, gets that node from the broker).

**Lifetime**: the service keeps `Weak<RecordBinder>`; `rbbinder` keeps the node's `Arc` while any process holds a reference. When the last reference
is gone `RecordBinder::drop` queues the record in a graveyard (no lock is taken in `drop`), the next operation calls `release` (Java's
`finalize` -> `completeFinalize`). **The creator's death changes nothing**: the e2e creator exits and the sender uses its PendingIntents afterwards.

## `IActivityManager` methods answered (routing: `CodeHandler` before rbsvc-am's hand/generated tables)

| code | method | notes |
|---|---|---|
| 70 / 71 | `getIntentSender` / `getIntentSenderWithFeature` | null `token`, `resultWho`, `options`, `resolvedTypes`, `Intent[]` (ACTIVITY_RESULT) decoded leniently; isolated callers refused; `handleIncomingUser` (broadcast: `USER_ALL` allowed), `USER_CURRENT` kept |
| 72 | `cancelIntentSender` | only the owning app (`Permission Denial: cancelIntentSender() ...`) |
| 73 | `getInfoForIntentSender` | `PendingIntentInfo{creatorPackage, creatorUid, immutable, type}`; a stranger's binder: `null, -1, false, UNKNOWN` |
| 74 / 75 | `registerIntentSenderCancelListenerEx` / `unregister...` | `false` for an already canceled PendingIntent; listeners get `IResultReceiver.send(RESULT_CANCELED, null)` oneway |
| 129 / 144 | `isIntentSenderTargetedToPackage` / `isIntentSenderAnActivity` | |
| 166 | `getIntentForIntentSender` | needs `GET_INTENT_SENDER_INTENT` |
| 180 | `getTagForIntentSender` | |
| 213 | `sendIntentSender` | null `intent`, `whitelistToken`, `finishedReceiver`, `options`; creator tokens added to the fill-in; foreign `IIntentSender`: `send` + immediate finish callback |
| 247 | `queryIntentComponentsForIntentSender` | empty slice (package resolution is the package manager adapter's); needs `GET_INTENT_SENDER_INTENT` |
| 272 | `refreshIntentCreatorToken` | needs `INTERACT_ACROSS_USERS_FULL`; null for an intent without a token of ours |
| 60 / 61 / 62 | `checkUriPermission` / `checkContentUriPermissionFull` / `checkUriPermissions` | `pid == MY_PID` granted, root passes, the table decides |
| 63 / 64 | `grantUriPermission` / `revokeUriPermission` | the calling app is identified by its `IApplicationThread` (`UriSvcEnv::uid_of_thread`); unknown: `SecurityException("Unable to find app for caller ...")` |

`IIntentSender.send` (oneway, code 1) on a record's own binder is handled by the `RecordBinder`: used by `rbsvc-pm`'s installer status, `rbsvc-notify`'s
clicks when they go through the binder, and by any app holding the node. Every argument but `code` may be null.

## `uri_grants` (`android.app.IUriGrantsManager`, hand-written)

Codes 1..7 as in the module docs of `urisvc.rs`. `toPackage` is nullable (`""` is not "null" here, unlike the generated stub). `getGrantedUriPermissions` needs
`GET_APP_GRANTED_URI_PERMISSIONS`, `clearGrantedUriPermissions` `CLEAR_APP_GRANTED_URI_PERMISSIONS`, acting on `toPackage` `FORCE_PERSISTABLE_URI_PERMISSIONS`;
`ParceledListSlice<UriPermission>` / `<GrantedUriPermission>` replies are written inline (`UriPermission` = `writeParcelable(uri)` + int + long).

Internal interface (`UriGrantsManagerInternal`) for the task manager, services and broadcasts, on `UriGrantsService`: `new_owner_token(name)` (the owner's
grants die when the token binder is dropped), `check_grant_from_intent`, `grant_unchecked_from_intent(needed, owner)`, `remove_for_package`,
`check_authority_grants`, `check_uri_permission`, `revoke_from_owner`, `remove_owner_permissions`, `restore` / `persist_now`.

## Sending, per type (what executes, with whose identity)

| type | execution | identity |
|---|---|---|
| ACTIVITY | `PiEnv::start_activity` (`TaskBridge`: `TaskService::start_activity_intent_sender` with a private token registered in the bridge's resolver; several intents are started one after another) | creator uid + package; the sender's pid/uid are `calling_*` |
| ACTIVITY_RESULT | `ActivityLauncher::send_activity_result(token, who, requestCode, code, intent)` | |
| BROADCAST | `Core::broadcast_intent_in_package`: `caller_package`, `feature`, `uid` = creator, `real_calling_*` = sender, `resultTo` = the sender's receiver (ordered), required permission, options | creator |
| SERVICE / FOREGROUND_SERVICE | `Core::start_service(None, ...)` as the creator (`Caller{pid: -1, uid: creator}`); a sender allowed to start FGS from the background makes the creator "pending top" for the call | creator |

Before the action: the temp allowlist (`Core::temp_allowlist_uid`, lifted by the core's timer). After it: `SendPlan::complete`, then the `performReceive` callback.
The service call itself runs with `clear_calling_identity()` as `sendInner` does.

## The other services' seams

* `NotifySender` (`rbsvc_notify::env::PendingIntentSender`): sent by the system (uid 1000) with a per-service allowlist token; any user interaction (content/action/full-screen/inline reply)
  first sets a 10 s FGS-allowing allowlist and `FLAG_*_SENDER` background privileges for that token; an inline reply adds the `RemoteInput` results (`android.remoteinput.resultsData`
  in the intent of a `ClipData` item labelled `android.remoteinput.results`, `RemoteInput.addResultsToIntent`). `is_immutable` reads the record's flags.
* `PmSender` (`rbsvc_pm::traits::PendingIntentSender`): the install/uninstall status to the app's `IntentSender`, in process; a foreign binder gets `IIntentSender.send`.
  `PendingIntentService::launch_intent_sender(who, calling_package, launch_intent, user)` builds the `getLaunchIntentSenderForPackage` PendingIntent (ACTIVITY, ONE_SHOT | IMMUTABLE).
* `TaskBridge` (`rbsvc_task::IntentSenderResolver` + `ActivityLauncher`): `startActivityIntentSender` resolves the record (`plan_send`: one-shot, fill-in, flag mask applied), runs it as the creator.

## What `rbsvc-am` routes now (changes made in `crates/rbsvc-am`, all additive; `cargo test -p rbsvc-am` green before and after: 35 tests + 6 new)

| change | file |
|---|---|
| `hooks.rs` (new): `trait CodeHandler { codes(), transact(code, data, reply, flags), package_force_stopped(package, user) }` | `src/hooks.rs`, `lib.rs` (`pub mod hooks`, `pub use CodeHandler`, `ActivityManager::add_handler`) |
| `Core::add_handler`, `handler_for(code)`, `notify_package_force_stopped`, `temp_allowlist_uid(uid, ms)` | `src/core.rs` |
| `AmBinder::on_transact`: a code owned by a handler is checked for the interface token and given to it before `hand()` and the generated stub | `src/service.rs` |
| `Core::broadcast_intent_in_package(PackageBroadcast)` (`ActivityManagerInternal.broadcastIntentInPackage`) + `PackageBroadcast` | `src/ops.rs` |
| `Core::force_stop_package` tells the handlers after the core ran | `src/ops.rs` |
| tests `tests/hooks.rs` (6): routing and override of neutral answers, interface token, force-stop notification, broadcast in a package, allowlist lifted by the timer | |

With a handler installed the answers for `getInfoForIntentSender` (73) and `queryIntentComponentsForIntentSender` (247) change from the neutral values of `docs/svc/am.md`
to the real ones; the 11 "unsupported" PendingIntent methods and the URI methods listed there are no longer unsupported.

## Tests (`cargo test -p rbpi`; the VM runs `tests/e2e.rs`)

| file | tests | what |
|---|---|---|
| `tests/svc_pi.rs` | 28 | wire layouts written independently of the decoders and routed through a real `AmBinder`: create (same binder for same request, no-feature variant, NO_CREATE null), exceptions with their texts, info/type/tag/intent queries and permissions, sends of every type as the creator, the oneway `IIntentSender.send`, ONE_SHOT, finished-receiver rules (activity/service/broadcast/canceled), creator tokens on clip intents, refresh, foreign senders, cancel over the wire (owner, listeners, unregister, supersede), release by drop, creator independence, force-stop/uninstall/user stop hooks, ACTIVITY_RESULT, notification and installer adapters, launch intent senders |
| `tests/svc_uri.rs` | 19 | AM grant/check/revoke over the wire, the SecurityException texts, unknown caller thread, `checkContentUriPermissionFull`/batch, own process, isolated callers, persistable take/release/list over `IUriGrantsManager`, permissions of the privileged methods, owner tokens (grant, nice try, unknown owner, death revokes), revoke from owner, ignore-non-system, store round trip, force stop keeps persisted grants, intent grants with an owner, uninstall |
| `tests/task_bridge.rs` | 4 | the activity PendingIntent started as the creator through a real `TaskService`, `startActivityIntentSender` with ONE_SHOT, activity token state, option merge |
| `tests/e2e.rs` | 1 | **real binder device, two real child processes (uid 10001 creator, 10002 sender)**: three PendingIntents created over binder, the creator exits, the sender sends them: activity launched as 10001 with the creator's intent (kernel-reported uids), service PendingIntent with completion callback starts the creator's process request, broadcast reaches the receiver app's manifest receiver (process start), non-owner cancel refused, cancel listener hears `RESULT_CANCELED` after the owner cancels, a persistable URI granted by the creator is readable by the sender and persisted through `uri_grants` |

## Deliberately different

* **Creator tokens** are attached to intents in `ClipData` only (see `docs/core/rbpi.md`); `unattached_tokens()` counts the planned ones that could not be.
* **Service start privileges**: `rbsvc-am`'s `start_service` has no `BackgroundStartPrivileges` parameter; `AmEnv` emulates "sender may start FGS from the background" by marking the creator
  pending-top around the call. A creator that has no uid record (its process is gone) cannot be allowlisted by `set_uid_allowlisted` (no record): `background_check_exempt` or a launched process is needed.
* **Activities**: `TaskService` has no public "start as uid" entry; `TaskBridge` goes through `start_activity_intent_sender` with a private token (below, diff 4). Several intents are started one after another
  (`startActivitiesInPackage` semantics for results/new tasks are not reproduced). `send_activity_result` has no `TaskService` API: it does nothing in `TaskBridge`.
* `isUidForeground` in `AmEnv` is the task manager's answer when the launcher gives one, else `uid_proc_state <= PROCESS_STATE_TOP`.
* Cancel listeners are not removed when the listener's process dies (`RemoteCallbackList`); the oneway call to a dead binder is ignored.
* `PackageEvents` only reacts to full uninstalls; user stop is `PendingIntentService::user_stopped` (the integrator's `UserController`).
* The URI debounce (10 s) is the integrator's: it gets `UriEffect::SchedulePersist` in `UriSvcEnv::apply` and calls `UriGrantsService::persist_now`.

## UNVERIFIED

1. Transaction codes (70..75, 129, 144, 166, 180, 213, 247, 272; 60..64; `IUriGrantsManager` 1..7) are from the `rbifaces` generated tables, not cross-checked with the framework dex.
2. The exact allowlist behaviour of notification sends (10 s, FGS allowed, all three `FLAG_*_SENDER`) follows what NMS/SystemUI do from memory; the source of the constants is not in the checkout.
3. `IResultReceiver` (descriptor `com.android.internal.os.IResultReceiver`, code 1 `send(int, Bundle)`) is hand-written from its AIDL; not in `rbifaces`.
4. `PendingIntentInfo` wire form (`String, int, boolean, int` after the typed-object marker) read from `ActivityManager.PendingIntentInfo.writeToParcel`.
5. Nothing was compared with a recording of the real `system_server`; the first oracle will be `rbtap` captures of `getIntentSender` / `sendIntentSender`.

## Diffs wanted outside `crates/rbpi` (and `rbsvc-am`'s additive hooks above)

1. `docs/svc/am.md`: remove "PendingIntent / IntentSender ... not written" and "URI grants (not modelled)" from the unsupported/neutral lists, add `hooks.rs`, `CodeHandler`, `broadcast_intent_in_package`, `temp_allowlist_uid`; `rbserver` wiring: call `rbpi::svc::install::install` after `am.install`.
2. `rbsvc-am`: `StartServiceRequest` should carry `BackgroundStartPrivileges` (`allow_background_fgs`), so `AmEnv::start_service` need not use pending-top; `set_uid_allowlisted` for a uid without a record should be remembered (a dead creator).
3. `rbsvc-task`: `TaskService::start_activity_as(Caller, StartArgs)` (public), `TaskService::send_activity_result(token, who, requestCode, code, intent)`, and `finish`/cleanup of an activity calling `PendingIntentService::activity_finished(token)`; the starter should call `UriGrantsService::check_grant_from_intent(... requireContentUriPermissionFromCaller, request hash)` before a start and
   `grant_unchecked_from_intent(needed, owner token of the ActivityRecord)` when it launches (`ActivityStarter.startActivityInner`, `ActivityRecord.grantUriPermissions`), and drop the owner token with the record.
4. `rbproc`/`rbsvc-am` services: `ActiveServices.startServiceLocked` must collect `NeededUriGrants` (`check_grant_from_intent`) and grant them (`grant_unchecked_from_intent(needed, service owner)`) when delivering `scheduleServiceArgs`; `ContentProviderHelper` uses `check_authority_grants`.
5. `rbsvc-pm`: wire `PmSender` as its `PendingIntentSender` (the trait already exists) and call `PendingIntentService::launch_intent_sender` for `getLaunchIntentSenderForPackage`; call `UriGrantsService::remove_for_package` on `clearApplicationUserData` (not keep-state).
6. `rbifaces`: `android.content.IIntentSender` and `android.app.IUriGrantsManager` stay generated but unused by rbpi (hand-written for null policy); `map.cfg` lines for `android.content.UriPermission` / `android.app.GrantedUriPermission` would let a generated client read them.
7. `rbserver`: `UriSvcEnv` and `ActivityLauncher` implementations over rbpm (`resolveContentProvider`, `getPackageUid`, `checkUidPermission`) and rbperm; user stop -> `PendingIntentService::user_stopped(user)`.
