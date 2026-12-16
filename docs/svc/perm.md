# rbsvc-perm: the binder faces of the permission core

Crate `crates/rbsvc-perm` (wire types: `crates/rbabi-perm`, `docs/abi/android16/perm.md`; core: `docs/core/rbperm.md`).
It makes `rbperm` (permissions, AppOps, PermissionChecker, SystemConfig) usable by real Android 16 processes over binder:
five services, the callbacks the core's effects become, and the inputs the rest of the system feeds in.

| service name | interface | notes |
|---|---|---|
| `permissionmgr` | `android.permission.IPermissionManager` | looked up by `PermissionManager`, `ActivityThread.getPermissionManager`, `UiAutomationConnection`; also goes in the `bindApplication` service cache (`ActivityManagerService.getCommonServicesLocked`) |
| `appops` | `com.android.internal.app.IAppOpsService` | `AppOpsManager`; same cache |
| `permission_checker` | `android.permission.IPermissionChecker` | `PermissionCheckerManager` (no `.aidl` in the checkout) |
| `legacy_permission` | `android.permission.ILegacyPermissionManager` | `LegacyPermissionManager` |
| `permission` | `android.os.IPermissionController` | not in the Java registry (it is registered by `ActivityManagerService`): what native daemons ask through libbinder (`checkPermission(permission, pid, uid)`, `noteOp`...). `Context.PERMISSION_SERVICE` is the client-side name of `PermissionManager`, not a binder service |

## Shape

```rust
let svc = PermService::new(system_config, PermissionConfig::default(), AppOpsConfig::default(), deps);
svc.load()?;                                   // before the first package
svc.package_added(pkg); svc.package_installed(..);   // PackageEvents (rbpm calls these)
svc.uid_proc_state_changed(uid, procstate, caps);    // UidStateEvents (the activity manager adapter calls these)
let faces = rbsvc_perm::install(&context_manager, &svc)?;   // addService x5; faces.permissionmgr / .appops for the bind cache
// the shell: svc.request_permissions(..) -> PermissionPrompt::request_permissions(id, ..) ... svc.permission_request_result(id, decisions)
```

* `Deps`: `Clock` (`SystemClock`), `Store` (`FileStore`: one file per key, atomic rename), `ProcessKiller`, `PermissionPrompt`, optional
  `Scheduler` (`ThreadScheduler`), `my_pid`. Without a scheduler saves are synchronous and timers only advance on `tick()`.
* One mutex around the core. Every entry point locks, runs, **drains the core's effects into an outbox while still holding the lock**
  (they keep the order of the state changes), unlocks, then delivers: a single deliverer at a time (an `AtomicBool`), looping until the
  outbox is empty, so a callback that re-enters the service in-process cannot deadlock and nothing is called under the lock. Lock order:
  the binder registry and the core are never held together.
* Caller identity: `rbbinder::calling_uid()/calling_pid()` per call. Calls from `my_pid` are "ourselves" (what `Process.myPid()` is
  in `system_server`): set it to a pid that is not yours (as `tests/e2e.rs` does) to treat in-process clients as ordinary callers.
* Effects: `NotifyOpChanged` -> `IAppOpsCallback.opChanged`, `OpActiveChanged/OpStarted/OpNoted` -> the matching callback,
  `AsyncNotedOp` -> `IAppOpsAsyncNotedCallback.opNoted` (time = delivery time: the core's effect carries none), `PermissionsChanged`
  -> `IOnPermissionsChangeListener` (generated proxy), `KillUid` -> `ProcessKiller`, `RequestPermissions` -> `PermissionPrompt`. A
  callback that answers `DEAD_OBJECT` drops its watcher.
* Binders: a callback binder gets one `WatcherId` for all its registrations (mode, active, started, noted, async per package,
  permission listener) and one death recipient; the last `stopWatching*` unlinks it and forgets it. A token binder (client id of
  `startOperation`, user-restriction token, attribution source token) gets a token id (= the core's `ClientId` / `source.token`);
  a proxy is linked to death, and its death finishes what it started (`permission_checker_token_died`, `client_died`) and
  unregisters its attribution sources. Registered attribution sources hold their token weakly (Java: `WeakHashMap`) and vanish with it.
* Timers (`tick`): uid-state settle commits (`next_uid_deadline`), one-time sessions (armed for `timeout + revokeAfterKilledDelay`, and
  after a process death for the longest killed delay seen), debounced saves (200 ms). A tick that produced no effect does not save.

## Method tables (answered / stubbed)

**IPermissionManager, 33 of 33 answered.** 24 by the generated stub (`removePermission`, `getPermissionFlags`, `updatePermissionFlags`,
`updatePermissionFlagsForAllApps`, `add/removeOnPermissionsChangeListener` (`OBSERVE_GRANT_REVOKE_PERMISSIONS`),
`getAllowlistedRestrictedPermissions`, `add/removeAllowlistedRestrictedPermission`, `grant/revokeRuntimePermission`,
`revokePostNotificationPermissionWithoutKillForTest`, `shouldShowRequestPermissionRationale`, `isPermissionRevokedByPolicy`,
`start/stopOneTimePermissionSession` (`MANAGE_ONE_TIME_PERMISSION_SESSIONS`), `getAutoRevokeExemption{Requested,Granted}Packages`
(`ADJUST_RUNTIME_PERMISSIONS_POLICY`, not for our own pid), `set/isAutoRevokeExempted`, `getRegisteredAttributionSourceCount`
(`UPDATE_APP_OPS_STATS`), `checkPermission`, `checkUidPermission`, `getPermissionRequestState`); 9 by hand
(`getAllPermissionGroups`, `getPermissionGroupInfo`, `getPermissionInfo`, `queryPermissionsByGroup`, `addPermission`,
`getSplitPermissions`, `registerAttributionSource`, `isRegisteredAttributionSource`, `getAllPermissionStates`). `registerAttributionSource`
ports `AttributionSourceRegistry` (uid or `UPDATE_APP_OPS_STATS`, the package must belong to the uid, a 3+ chain needs a registered
`next`).

**IAppOpsService, 61 of 61 answered**, 38 by the stub, 23 by hand. Backed by the core: `check*` (+raw, +ForDevice), `note*`, `start*`,
`finish*`, the six proxy forms (the `AttributionSource` ones verify the caller as Java does), `startWatching*/stopWatching*` x5,
`getPackagesForOps(+ForDevice)`, `getOpsForPackage`, `getUidOps`, `getPackagesWithNonDefaultUidMode`, `setUidMode/setMode/resetAllModes`,
`setUserRestriction(s)`, `removeUser`, `isOperationActive`, `isProxying`, `checkPackage`, `permissionToOpCode`, `shouldCollectNotes`,
`extractAsyncOps`, `noteOperationsInBatch`. `verifyIncomingUid` (note / start / finish for another uid needs `UPDATE_APP_OPS_STATS`) is
done here: the core leaves it to the facade. Answered **empty / no-op** (16): `getHistoricalOps`, `getHistoricalOpsFromDiskRaw` (the
callback gets an empty `HistoricalOps`; `GET_APP_OPS_STATS`), `offsetHistory`, `setHistoryParameters`, `resetHistoryParameters`,
`resetPackageOpsNoHistory`, `clearHistory`, `rebootHistory`, `reloadNonHistoricalState` (`MANAGE_APPOPS`), `addHistoricalOps` (argument
not read), `collectNoteOpCallsForValidation`, `collectRuntimeAppOpAccessMessage` (null), `reportRuntimeAppOpAccessMessageAndGetConfig`
(`OP_NONE`, valid one hour), `checkAudioOperation` (= `checkOperation`), `setAudioRestriction`, `setCameraAudioRestriction`
(`MANAGE_APP_OPS_MODES`, no effect). Virtual devices: any `virtualDeviceId != 0` -> `MODE_IGNORED`, nothing recorded.

**IPermissionChecker, 3 of 3** (`rbperm::checker`); data deliveries started with a proxy token are finished when it dies.
**ILegacyPermissionManager, 9 of 9**: `checkDeviceIdentifierAccess` / `checkPhoneNumberAccess` ported (no `DevicePolicyManager`: that branch is
false); the 7 telephony default-grant calls enforce system/shell and do nothing. **IPermissionController, 5 of 5.**

## Why hand-written methods exist, and the diff that removes most of them

The generator cannot marshal 9 + 23 of those methods (unmapped Java parcelables, `IAppOpsCallback` and `IPermissionChecker` have no
`.aidl` in the checkout). The faces serve a hand-written code **before** the generated stub, so regenerating changes nothing for them;
the diff below only makes rbifaces able to call the same methods (clients, the shell). Validated with `rbaidlc --report` against a scratch
copy and a scratch crate that built with it: 251 interfaces, `IPermissionManager` 31/33, `IAppOpsService` 58/61, `IPermissionChecker`
3/3, the five callbacks 1/1 (left: `getAllPermissionGroups`, `queryPermissionsByGroup` (raw `ParceledListSlice`),
`getPackagesForOpsForDevice` (generic slice), `noteOperationsInBatch` (raw `Map`), `addHistoricalOps`).

* fetch into the checkout: `frameworks/native/libs/permission/aidl/{android/content/AttributionSourceState.aidl,
  android/permission/IPermissionChecker.aidl, com/android/internal/app/IAppOpsCallback.aidl}` and add
  `frameworks_native/libs/permission/aidl` to the roots of `tools/gen-aidl.sh`;
* `crates/rbifaces/Cargo.toml`: `rbabi-perm = { path = "../rbabi-perm" }`;
* `crates/rbifaces/targets.txt`: `android.permission.IPermissionChecker`, `com.android.internal.app.IAppOpsActiveCallback`,
  `...IAppOpsStartedCallback`, `...IAppOpsNotedCallback`, `...IAppOpsAsyncNotedCallback` (`IAppOpsCallback` is already there);
* `crates/rbifaces/map.cfg`: `android.content.pm.PermissionInfo = rbabi_perm::PermissionInfo`, `...PermissionGroupInfo`,
  `android.content.pm.permission.SplitPermissionInfoParcelable`, `android.permission.PermissionManager.PermissionState`,
  `android.content.AttributionSource` / `AttributionSourceState`, `android.app.AppOpsManager.PackageOps`, `android.app.SyncNotedAppOp`,
  `android.app.AsyncNotedAppOp`, `android.os.PackageTagsList`, `com.android.internal.app.MessageSamplingConfig`,
  `android.app.RuntimeAppOpAccessMessage` (each `= rbabi_perm::<same name>` and a `default` line: all implement `Default`).

## Deliberately different

* Single user model with `userId` plumbing; `deviceId` / `persistentDeviceId` accepted and ignored (default device only).
* `getPermissionInfo` & co. return **no resource ids** for manifest permissions (`labelRes`, `icon`, `descriptionRes` = 0, the readable
  label as `nonLocalizedLabel`): rbperm keeps none (rbpm has them). Dynamic permissions keep the ids their owner supplied in memory
  only (not across restarts).
* `checkAutoRevokeAccess` accepts only the `WHITELIST_AUTO_REVOKE_PERMISSIONS` holder: rbperm does not expose the installer of record.
  Auto-revoke exemption is the core's bookkeeping, not the `OP_AUTO_REVOKE_*` modes of Android.
* History, sampling, audio restrictions, virtual devices: empty answers (see the table). `removeUser` is immediate (Java delays 10 s).
* `AsyncNotedAppOp.time` is the delivery time. `AppOpsManager.OP_*` callbacks always carry `virtualDeviceId = 0`.
* `uid_proc_state_changed` replaces `AppOpsService.updateUidProcState`: the settle delays of `AppOpsUidStateTrackerImpl` come from
  `rbperm::uidstate`; `pending_top` and the FGS-while-in-use allowlist are set through `UidStateEvents`.

## UNVERIFIED

* No byte of this was ever compared with the real Java classes of the emulator image: vectors come from source; stage 1 recordings
  (rbsm tap mode) of `appops` / `permissionmgr` traffic are the missing check, notably the `Map<String, PermissionState>` reply, the
  `ParceledListSlice` replies written with every element inline (Java splits at 64 KiB: a reader accepts both), and the typed-object
  markers of `in AttributionSourceState`.
* `@EnforcePermission` is modelled as "the caller holds it (root/system always do)", `PermissionEnforcer`'s own special cases are not.
* Op strings used by the legacy checks (`android:read_device_identifiers`, `read_phone_state`, `write_sms`, `read_phone_numbers`,
  `read_sms`) come from the op table of rbperm; only the first is exercised by a test.
* `getPackagesForUid` of `IPermissionController` answers from the permission core's package list (the real one asks the package manager).
* aconfig-gated branches follow rbperm's checked-in choices (`docs/core/rbperm.md`); this crate adds none: `PermissionInfo` writes the purpose
  fields unconditionally (they are not flag-gated on the wire), `HistoricalOps` / `OpEventProxyInfo.deviceId` are written as the source
  of this release does.

## Tests (`cargo test -p rbsvc-perm`: 60, all in the VM; `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env` skips only `e2e`)

* `permission_manager.rs` (17): checks, grant/revoke with listener + kill + save, flags, infos with exact fields, dynamic permissions with
  resource ids, splits, `getAllPermissionStates`, request flow (prompt, answer, second denial fixes, cancel), one-time sessions (timer,
  stop, killed delay), attribution sources (register / forge / count / token drop), wrong interface / unknown code, restart, package events,
  allowlists, auto-revoke.
* `appops.rs` (16): note / check / modes / queries, uid and package forgery, running ops per client, mode / started / noted / async / active
  watchers, proxies (trusted / untrusted, deprecated `AttributionSource` form verified like Java), virtual devices, batch, restrictions with
  exclusions, history and sampling answers, foreground modes with the settle timer, restart.
* `checker_and_friends.rs` (8): checker preflight / delivery / start / finish / chains with registered tokens; `permission`
  (`IPermissionController`); `legacy_permission`; `install` with a servicemanager; 8 threads with re-entrant callbacks.
* `wire_goldens.rs` (4, 29 byte vectors from `tests/golden_gen.py`): the hand-written clients' requests, the callbacks, the replies.
* `robustness.rs` (2): every code of every face x random / truncated / hostile requests; prefixes of every hand-written request.
* `e2e.rs` (5, **real binder device**, servicemanager + service + clients in other `ProcessState`s and in child processes): the five services
  over the driver with the exact wire, callbacks to another process state, **a killed watcher process is forgotten**, **a killed client
  finishes its ops (appops token and checker token)**, six parallel clients.
* unit (8): `FileStore` atomicity and key safety; registry identity, kinds, pruning, sweeping.
