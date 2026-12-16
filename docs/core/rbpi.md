# rbpi (core): PendingIntentController and UriGrantsManager

Crate `crates/rbpi`, module `rbpi::core`. Functional cores for the two pieces of Android 16 QPR2's `ActivityManagerService` that
apps use constantly and `rbsvc-am` did not have: **PendingIntents** (`PendingIntentController`, `PendingIntentRecord`) and
**URI permission grants** (`UriGrantsManagerService`, `UriPermission`, `UriPermissionOwner`, `GrantUri`). No binder, no threads, no
clock, no filesystem except through [`uri::UriStore`]; every input is a method call, every output a return value or an effect list.
The binder faces and the wiring into `rbsvc-am` are `docs/svc/pi.md`.

Value types are the wire types of `rbabi-intent` used as plain data (`Intent`, `Uri`, `Bundle`, `ClipData`, `ComponentName`): the
cores do not convert, and `Intent.fillIn` / `filterEquals` act on the same objects the adapter decoded.

```
core/
  consts.rs   PendingIntent / ActivityManager / Process / UserHandle constants, aconfig values, format_uid
  fillin.rs   Intent.fillIn (+ creator-token key merge), replaceExtras, filter_hash
  creator.rs  Intent creator tokens (prevent_intent_redirect): token table, key, plan
  pi.rs       PendingIntentController: keys, get/cancel/send, listeners, allowlists, BAL, queries
  uri/        UriGrants: grants, owners, provider rules, persistable grants, persistence (grants.rs, persist.rs, mod.rs)
```

## PendingIntentController (`core::pi`)

Reference: `am/PendingIntentController.java`, `am/PendingIntentRecord.java`, `ActivityManagerService.getIntentSenderWithFeatureAsApp`,
`sendIntentSender`, `getInfoForIntentSender`, `isIntentSender*`, `getIntentForIntentSender`, `getTagForIntentSender`,
`tempAllowlistForPendingIntentLocked`, `wm/ActivityTaskManagerService.getIntentSenderLocked` (ACTIVITY_RESULT),
`app/PendingIntent.java` (`checkPendingIntent`, flags), `BroadcastController.enforceBroadcastOptionPermissionsInternal`.

```rust
let mut c = PendingIntentController::new(Config::default());
let r = c.get_intent_sender(&world, GetRequest { kind, package, owner_uid, user_id, intents, flags, .. })?; // GetResult{id, created, effects}
let plan = c.send(&world, SendRequest { id: Some(id), calling_uid, calling_pid, intent: fill_in, .. })?;    // SendPlan
// the adapter executes plan.temp_allowlist, plan.action (StartActivity | SendActivityResult | Broadcast | StartService), then
let done = plan.complete(Primary::Broadcast(Ok(0)));   // Completion { result, finished: Option<FinishedCallback> }
```

* **`PiId`** is the identity of a `PendingIntentRecord` (the adapter owns one `IIntentSender` binder per record). Two PendingIntents are
  equal iff they are the same record: that is how Android compares them across processes, and why the adapter must hand every
  holder the same binder node.
* **`PiWorld`** (read-only queries, no callbacks into the controller): `is_same_app`, `package_uid`, `check_permission`,
  `current_user`, `activity_state`, `is_uid_foreground`, `target_sdk_of_package/uid`, `has_process`, `is_allowlist_manager`.
* **Effects** (`Effect`): `NotifyCancelled{id, listeners}` (`IResultReceiver.send(RESULT_CANCELED, null)` on each), `AlarmsRemove{id}`
  (`AlarmManagerInternal.remove`), `ClearPendingResult{activity, id}`, `TooManyPendingIntents{uid, recent}`.
* **`SendPlan`** carries the primary action (`Action`), the temp-allowlist call (after the permission rules of
  `tempAllowlistForPendingIntentLocked`), the bookkeeping effects (one-shot cancel) and the `finishedReceiver` callback;
  `SendPlan::complete` reproduces the tail of `sendInner` (`sendFinish` is cleared by a successful broadcast; the callback needs
  `res != START_CANCELED`; a `TransactionTooLargeException` is `START_CANCELED`; a `RuntimeException` leaves `START_SUCCESS`).

### Rules implemented (and where they come from)

| rule | source |
|---|---|
| key = type, package, featureId, activity token, who, requestCode, last intent by `filterEquals`, its resolved type, flags (without NO_CREATE/CANCEL_CURRENT/UPDATE_CURRENT), user; extras and options are not part of it | `PendingIntentRecord.Key.equals` |
| NO_CREATE (null), CANCEL_CURRENT (old record canceled with `SUPERSEDED`, listeners told, new record), UPDATE_CURRENT (`replaceExtras`, `allIntents` replaced, record kept, also when immutable), the CANCEL_CURRENT+NO_CREATE corner (returns the canceled record) | `PendingIntentController.getIntentSender` |
| ONE_SHOT: canceled (`ONE_SHOT_SENT`) before the dispatch, next send is `START_CANCELED`, same request makes a new record | `PendingIntentRecord.sendInner` |
| argument checks and texts: empty `Intent[]`, fds in intents/options, `resolvedTypes` length, `FLAG_RECEIVER_BOOT_UPGRADE` for broadcasts, `Permission Denial: getIntentSender() ... is not allowed to send as package` (not for uid 0/1000), `FILTER_MISMATCH` extended flag removed | `AMS.getIntentSenderWithFeatureAsApp` |
| mutable implicit PendingIntent refused for targetSdk >= 34 unless NO_CREATE or `FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT` (the "Targeting U+" text); ACTIVITY_RESULT exempt | `PendingIntent.isNewMutableDisallowedImplicitPendingIntent`, AMS |
| A12+ rule: both mutability flags refused; targetSdk > R must pass one of IMMUTABLE/MUTABLE (the "Targeting S+" text). This is the app-side check; it is repeated here for app creators of non-result PendingIntents (`Config::enforce_client_flag_rules`), not for system-synthesized ones nor `createPendingResult` (which skips it) | `PendingIntent.checkPendingIntent` |
| `PENDING_INTENT_OPTIONS_CHECK`: a creator that sets `pendingIntentBackgroundActivityStartMode` (and a sender that sets the creator mode) gets an IAE when targeting after U, else the option is reset | `PendingIntentController.getIntentSender`, `sendInner` |
| fill-in: `Intent.fillIn(intent, key.flags)` only if not immutable; resolved type of the sender only if `FILL_IN_DATA` changed; sender flag mask never touches `IMMUTABLE_FLAGS` (grant flags); `mFlags \|= other.mFlags`; component/selector only with `FILL_IN_COMPONENT`/`SELECTOR`; extras merged with the creator's winning | `Intent.fillIn`, `sendInner` |
| options: `pendingIntentLaunchFlags` limited to NEW_TASK, MULTIPLE_TASK, RECEIVER_FOREGROUND; broadcast alarm flag only for system, interactive needs `BROADCAST_OPTION_INTERACTIVE`; broadcast result extras are only the launch display | `ActivityOptions.getPendingIntentLaunchFlags`, `enforceBroadcastOptionPermissionsInternal`, `createSafeActivityOptionsBundle` |
| cancel by the owner app only (`Permission Denial: cancelIntentSender() ...`), listeners (registered once per binder, told once, `false` when already canceled), per-uid counts + the "too many" warning at `PENDINGINTENT_WARNING_THRESHOLD` (2000) with the last 10 keys | `PendingIntentController` |
| `removePendingIntentsForPackage` (package + user + appId, `doIt=false` probe; user stop; uninstall; force stop with `OWNER_FORCE_STOPPED`) | `PendingIntentController`, AMS `finishForceStopPackageLocked` |
| ACTIVITY_RESULT: needs a live, not finishing activity (null otherwise); `activity_finished` cancels its records (`HOSTING_ACTIVITY_DESTROYED`) | `ActivityTaskManagerService.getIntentSenderLocked`, `ActivityRecord.cleanUp` |
| allowlist durations per token, `setAllowBgActivityStarts` per sender kind, `clearAllowBgActivityStarts` downgrading an FGS-allowed entry; the allowlist tag string; FGS PendingIntents use the BroadcastOptions allowlist | `PendingIntentRecord` |
| BackgroundStartPrivileges for broadcasts/services: creator's token set, else (`uid != callingUid \|\| bal_check_broadcast_when_dispatched`) and the sender is foreground: the sender's mode (DENIED = none, SYSTEM_DEFINED = default, else ALLOW_BAL); default is ALLOW_FGS for root/system and for targets > T, ALLOW_BAL otherwise | `PendingIntentRecord.getBackgroundStartPrivilegesForActivitySender` |
| queries: type, immutability, creator package/uid, `isIntentSenderTargetedToPackage` (false when `allIntents == null` or any intent has both package and component), tag, intent copy | AMS |
| weak references: the adapter calls `release(id)` when the last reference to the record's binder is dropped; a released record is gone from the key map (a later equal request makes a new record); a canceled record stays answerable (`START_CANCELED`) until released; nothing depends on the creator process | `finalize`/`completeFinalize` |

### aconfig flags (`python3 -I tools/android/aconfig.py get android/rootfs <flag>`)

| flag | value | where |
|---|---|---|
| `android.security.prevent_intent_redirect` | true (FIXED read-only) | creator tokens (`core::creator`) |
| `android.security.prevent_intent_redirect_collect_nested_keys_on_server_if_not_collected` | true | reported by `CreatorPlan::keys_not_collected`, see UNVERIFIED |
| `android.security.prevent_intent_redirect_throw_exception_if_nested_keys_not_collected` | false (code constant) | no exception |
| `android.security.prevent_intent_redirect_show_toast_if_nested_keys_not_collected_r_w` | false (code constant) | no toast |
| `android.security.content_uri_permission_apis` | true | `requireContentUriPermissionFromCaller` enforcement (`core::uri`) |
| `com.android.window.flags.bal_check_broadcast_when_dispatched` | true | BAL for broadcast/service senders |
| `android.content.pm.stay_stopped` | true | force stop cancels the package's PendingIntents (`OWNER_FORCE_STOPPED`) |

### Creator tokens (`core::creator`)

`CreatorTokens` (token id <-> `CreatorKey{creator uid, package, action, data, type, package, component, flags & IMMUTABLE_FLAGS,
clip URIs}`), `is_valid` (the intent still matches its token), `refresh`, `create_for` (a nested intent that already carries a valid
token keeps it) and `plan_creator_tokens` (`ActivityManagerService.addCreatorToken`: the creator uid is the caller's when the client
collected nested keys, `-1` otherwise; nothing to do when the creator is the target package). The adapter turns token ids into local
binders. **Limit:** an intent nested in an *extra* is a raw `Parcelable` of the typed `Bundle` and `rbabi-intent` cannot carry a binder
inside such bytes, so only intents in `ClipData` can be tagged (`apply_to_clip_data`); the others are planned (`Attachment::in_extras`)
and counted by the adapter. Nothing in rbtask verifies tokens yet.

## UriGrants (`core::uri`)

Reference: `uri/UriGrantsManagerService.java`, `UriPermission.java`, `UriPermissionOwner.java`, `GrantUri.java`, `NeededUriGrants.java`;
AMS `grantUriPermission/revokeUriPermission/checkUriPermission/checkContentUriPermissionFull/checkUriPermissions`;
`ContentProvider.{getUserIdFromUri, getUriWithoutUserId, maybeAddUserId}`.

* **Table**: `uid -> GrantUri -> UriPermission` with the four mode sets of Android (`owned`, `global`, `persistable`, `persisted`;
  `modeFlags = owned | global | persisted`) and read/write owner sets. `strength(mode)` (`NONE < OWNED < GLOBAL < PERSISTABLE`) decides
  whether a holder can pass a grant on.
* **Environment**: `UriEnv = ProviderLookup + PermissionChecker`. `ProviderLookup`: authority -> `ProviderInfo` (authority list, package,
  uid, exported, `grantUriPermissions`, `<grant-uri-permission>` patterns, read/write permission, `<path-permission>`s, `forceUriPermissions`),
  `package_uid`. `PermissionChecker`: `check_uid_permission`, `check_component_permission`, `check_provider_uri_permission` (the dynamic
  provider call). `filter_app_access_*` default false.
* **Effects** (`UriEffect`): `GrantImplicitAccess{target, provider uid, direct, retain_on_update}`, `SchedulePersist` (10 s debounce is the
  adapter's).
* **Granting** (`check_grant_uri_permission` = `checkGrantUriPermissionUnlocked`, in this order): not a content URI / no read-write bit -> `-1`;
  the system never issues grants itself (except `com.android.settings.files`, `...module_licenses`); unknown provider -> `-1`; target uid
  lookup; does the target already hold access (provider exported, read/write permission, path permissions last-to-first, force
  permissions asked from the provider)? a basic grant to a target that holds access creates no record (only implicit visibility);
  `forceUriPermissions` always creates one; cross-user special case (basic only); the provider must grant (`grantUriPermissions`
  or a matching pattern) else `Provider pkg/cls does not allow granting of Uri permissions (uri ...)`; the caller must hold access
  itself (provider access or a grant of enough strength) else `UID n does not have permission to <uri>` (with the `ACTION_OPEN_DOCUMENT`
  hint for `MANAGE_DOCUMENTS` providers).
* **From intents** (`check_grant_uri_permission_from_intent` + `grant_unchecked_from_intent`): the data and every ClipData URI, recursing into
  clip items' intents with the outer mode, `contentUserHint`, `NeededUriGrants` (+ `merge`), `EXTRA_STREAM` URIs and
  `requireContentUriPermissionFromCaller` (`none/read/write/readOrWrite/readAndWrite`; `none` records the content URIs the caller could not
  read for the launch event: `take_launch_content_uris`).
* **Revoking** (`revoke_uri_permission`): a caller holding the provider revokes the subtree (`isPathPrefixMatch`) for everybody or the named
  package, a caller without access only the ownerless grants made to itself; `remove_for_package(pkg, user, persistable, target_only)`
  (downloads exempt when not persistable), `clear_granted_uri_permissions`.
* **Owners**: `new_owner`, `grant_uri_permission_from_owner` (`Unknown owner`, `nice try`, `null target`, `null uri`), `revoke_from_owner`
  (by uri / mode / target package / target user), `remove_owner_permissions`, `remove_owner`.
* **Persistable grants**: `take_persistable_uri_permission` (exact or prefix grant, "No persistable permission grants found for UID"),
  `release_persistable_uri_permission`, pruning to 512 per uid (oldest first), `get_uri_permissions(incoming, persisted_only)`,
  `get_granted_uri_permissions`, persistence through `UriStore` (`MemoryStore`, `FileStore` with atomic rename) in a line format
  (`rbpi-uri-grants 1`; escaped fields), restore validates that the provider still belongs to the source package and the target still has
  a uid.

## Tests

`cargo test -p rbpi` (the repository runner is the VM; the cores need no binder: `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env`).

| file | tests | what |
|---|---|---|
| `src/core/fillin.rs`, `creator.rs` (unit) | 21 | the `Intent.fillIn` documentation example, component/selector/package rules, extras merge precedence, clip keys; token identity, validity, refresh, capacity, plans |
| `tests/pi_core.rs` | 59 | the key/flag matrix (request code, every filter field, extras, flags, user, who, activity, resolved type), NO_CREATE/CANCEL_CURRENT/UPDATE_CURRENT/ONE_SHOT, mutability and implicit-mutable exceptions with texts, argument errors, ACTIVITY_RESULT, cancel/listeners/package/user removal, release, per-uid count and warning, send plans for every type with expected effects, fillIn (immutable, mutable, flags mask, resolved type, component flags), options, allowlists, BAL, queries |
| `tests/uri_core.rs` | 55 | provider rules (exported, permissions, path permissions, patterns, force permissions, unknown/system/non-content), prefix grants, strengths and passing grants on, persistable take/release/limits/store round trip/restore validation, revoke variants, owners, package removal, intents and ClipData, user ids in URIs, cross-user, `requireContentUriPermissionFromCaller`, `EXTRA_STREAM`, ignore-non-system |

## Deliberately different

* One user in practice (`userId` parameters accepted and keyed). No visible-background-users redirect (`sendIntentSender` for a `USER_CURRENT` PendingIntent
  sent by a secondary visible user).
* **Background activity starts**: Rubisco has no BAL gate. The plan carries every input (`ActivityBal`) and a simplified verdict: creator token,
  creator or sender is root/system/shell, sender is top/visible, or the creator is visible and neither side denied. A gate may use or ignore it.
* Key buckets use a deterministic hash, not Java's `filterHashCode`; only `filterEquals` matters.
* `getInfoForIntentSender` does not apply `filterAppAccess` (package visibility filtering); `queryIntentComponentsForIntentSender` is the package manager's.
* `CompatChanges` are reduced to the target SDK of the package/uid (`BLOCK_MUTABLE_IMPLICIT_PENDING_INTENT` >= 34, `PENDING_INTENT_OPTIONS_CHECK` > 34,
  `DEFAULT_RESCIND_BAL_PRIVILEGES_FROM_PENDING_INTENT_SENDER` > 33, `PENDING_INTENT_EXPLICIT_MUTABILITY_REQUIRED` > 30): no per-app overrides.
* `Uri.toSafeString()` (log text and the allowlist tag) is approximated; Android's metrics/statsd events are not modelled.
* Persisting uses a text format, not `urigrants.xml`.

## UNVERIFIED

1. `Preconditions.checkFlagsArgument`'s message (`Requested flags 0x.., but only 0x.. are allowed`) is not in the checkout (`core/java/com/android/internal/util/Preconditions.java`)
   and could not be fetched; written from memory.
2. `Uri.toSafeString` rules used for the allowlist tag (`tel/sip/sms/smsto/mailto/nfc` -> `scheme:xxx`, `http/https/ftp...` -> `scheme://host/...`) are a close reading of the
   documentation, not of `Uri.java` line by line.
3. Server-side collection of nested intent keys (`collectNestedIntentKeysRecur(forceUnparcel=true)`) is not done; only the keys the client collected are used
   (`CreatorPlan::keys_not_collected` reports the case).
4. `PendingIntentRecord.Key` equality ignores the options (as the source does); the options of the *first* creator therefore stay for later equal requests.
5. Nothing was compared with a recording of the real `system_server`.
