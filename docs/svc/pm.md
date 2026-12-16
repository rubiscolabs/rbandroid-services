# `package`: the binder face of the package manager (`rbsvc-pm`)

`crates/rbsvc-pm` serves **`android.content.pm.IPackageManager`** as the service `package`, **`IPackageInstaller`** (through
`getPackageInstaller()`), one **`IPackageInstallerSession`** binder per `openSession`, and the callbacks / observers / status
receivers around them, on top of the functional core `crates/rbpm` (spec: `docs/core/rbpm.md`; wire types: `crates/rbabi-pm`,
`docs/abi/android16/pm.md`). No Android code; everything the core cannot do is a small trait.

```
app (ApplicationPackageManager, PackageInstaller)         shell (confirmation), activity manager, rbperm
        | binder                                                    ^ traits (ShellPrompt, BroadcastSink, PermissionHost)
 [ Intercept ]-> generated PackageManagerStub<PmBinder> ---> Shared { Mutex<rbpm::PackageManager> } --> ServiceHost (rbpm::Host)
 hand written handlers (rbabi-pm wire types)                    | outbox: broadcasts, kills, statuses, prompts, callbacks
                                                                +--> InstalldApi (rbinstalld client), IIntentSender.send ...
```

## 1. Structure

| module | what |
|---|---|
| `service` | `Deps` (everything the embedder supplies), `Shared` (the locked core + callbacks + monitor registrations + `flush`), `PmService` (the embedder's handle: `boot`, `package_binder`, `installer_binder`, `set_permissions_result`, `confirm_uninstall`, `expire_sessions`, `on_user_added`, `grant_implicit_access`, `install_path`, `with_pm`) |
| `pm_binder`, `pm_handlers` | `IPackageManager`: the typed methods implemented over the generated stub, the hand written handlers for the rest (`build_package_binder`) |
| `installer_binder` | `IPackageInstaller` + `IPackageInstallerSession` (stage files, status receivers) |
| `intercept` | `Intercept` (a `Remotable` answering chosen codes itself, delegating the others to the generated stub), `Reply` (result writers), `Args` (request readers) |
| `host` | `ServiceHost: rbpm::Host` over the seams + the **outbox** (deferred effects) + the `IntentSender` registry |
| `traits` | the seams: `InstalldApi`, `PermissionHost`, `BroadcastSink`, `ShellPrompt`, `PendingIntentSender` (and `rbpm::host::RoleSource`) |
| `installd` | `BinderInstalld` (`InstalldApi` over `rbinstalld::client::InstalldClient`) and the native library extraction (`rbapk`) |
| `sender` | the `fillIn` intents of `PackageInstallerSession.sendOnPackageInstalled` & co, `IIntentSender.send` |
| `convert` | rbpm infos/intents/sessions <-> wire types |
| `install` | `install(cm, deps)` registers `package` with the service manager; `partitions_under(root)`, `boot_partitions(root, data)`, `default_config(data)` |
| `client`, `cli` | a typed client of the service (generated proxies + hand written requests; decodes with `rbabi-pm`) and the `rbpm-install` tool built on it |
| `fakes` | `FakeInstalld`, `FakePermissions`, `RecordingBroadcasts`, `RecordingPrompt`, `RecordingSender` |

## 2. Why an interception layer

`rbifaces` generates a stub for `IPackageManager` where 178 of 222 methods are supported; the 44 others use types that
have no mapping in `map.cfg` (`PackageInfo`, `ResolveInfo`, the generic `ParceledListSlice`, `SuspendDialogInfo`, ...) and
answer `UnsupportedOperationException` **without reading their arguments**. The generated stub also cannot return `null` for a parcelable
or a `String`, which `PackageManagerService` does for "not found" (`getApplicationInfo`, `getActivityInfo`, `getNameForUid`,
`getInstallerPackageName`, ...) and the framework relies on. `Intercept` is a `Remotable` that, for a set of transaction codes,
runs a hand written handler (enforcing the interface token exactly like the generated stub, then reading the arguments with
`Args` and writing the result with `Reply`), and hands every other code to `PackageManagerStub<PmBinder>`. Handlers are the
same code path an app takes: the in-process tests call them through `SpIBinder::Local`, the VM tests through the kernel.

Replies written by hand follow the Java backend of the AIDL compiler: header `0` (or the exception: code, String16 message, `0`),
then `writeTypedObject(x)` (`1` + data, `0` for null) for parcelables and `ParceledListSlice`, `writeString` (-1 null),
`writeStringArray` (N, -1 null), `writeTypedList` for `out List<ResolveInfo>`.

## 3. Identity, users, visibility

* `Caller { uid, pid }` = `rbbinder::calling_uid()/calling_pid()` of the transaction. Tests use `rbbinder::with_calling_identity`.
* **Cross-user** (`Shared::resolve_user`, `ActivityManager.handleIncomingUser`): `USER_CURRENT`/`USER_CURRENT_OR_SELF` become the calling
  user (`uid / 100000`); another user or `USER_ALL` needs `INTERACT_ACROSS_USERS_FULL` (or `INTERACT_ACROSS_USERS` for plain
  queries), which system/root/shell hold implicitly, else `SecurityException("Permission Denial: ...")`. Queries use
  `allowAll=false, requireFull=false`; install/uninstall/session/callback methods use `allowAll=true, requireFull=true`.
* **Visibility filtering** (`AppsFilter`) and the cheap permission checks are inside the core (it gets the `Caller`).
* **`resolvedType`**: the client computes it (`Intent.resolveTypeIfNeeded`) and the adapter passes it on; when it is empty the intent's explicit
  type is used, and for a `file:` URI the type is guessed from a short extension table (`convert::resolved_type`); a `content:` URI's
  type (a call into the provider) is not looked up.

## 4. Threading and locking

One `Mutex<rbpm::PackageManager>`. The core runs an install (copy, native libraries, **dexopt**, database write) inside **one `&mut self` call**, so the lock
is held for that long and a concurrent query waits for it: the core exposes no finer split and queries read the same in-memory database.
(Dexopt takes ~100 ms with `verify` and seconds with `speed`.) What keeps it short and deadlock free:

* every effect that calls out to another service is **queued** by `ServiceHost` while the lock is held and delivered by `Shared::flush` **after the lock
  is released**, in the order the core emitted them, on the calling binder thread before the reply is written: broadcasts (`BroadcastSink`, and the
  `registerPackageMonitorCallback` callbacks), process kills, status receivers (`IIntentSender.send`), the shell prompt, `IPackageInstallerCallback` events.
  A sink that queries the package manager from inside `broadcast` (the activity manager answering `PACKAGE_ADDED`) therefore cannot deadlock
  (`tests/concurrency.rs`).
* installd and the permission manager are called **under** the lock (their results are needed by the install): they must not call back into the package manager.
  `BinderInstalld` is a binder call to another process.
* `commit` is synchronous: the status is delivered (queued, then flushed) before `commit` returns, unlike Android where it is asynchronous.
  A UI thread that calls `Session.commit` blocks for the install; apps (F-Droid, Settings) call it from a worker.

## 5. Installer sessions

`createSession` -> `rbpm::create_session`; the stage directory is `<app_dir>/vmdl<id>.tmp`. `openWrite(name, offset, length)` opens (creates, 0644, no truncation,
`lseek(offset)`, `posix_fallocate(length)`) the file the core names and returns the descriptor; `write(name, offset, length, fd)` copies (`length` -1 = to EOF); `openRead`;
`commit(statusReceiver)` registers the `IntentSender`'s `IIntentSender` binder and passes its id to the core. Final statuses are delivered as
`IIntentSender.send(0, fillIn, null, null, null, null, null)` (oneway) with the extras Java sets: install `PACKAGE_NAME, SESSION_ID, STATUS, STATUS_MESSAGE, LEGACY_STATUS, PRE_APPROVAL`
(+ `OTHER_PACKAGE_NAME`), pending user action `SESSION_ID, STATUS=-1, PRE_APPROVAL, INTENT` (the `CONFIRM_INSTALL` intent with `EXTRA_SESSION_ID`), uninstall `PACKAGE_NAME, STATUS, STATUS_MESSAGE, LEGACY_STATUS`.
The sender registration is released with the final status. `close()` after the session finished (a silent install destroys it) is not an error.

The shell answers a confirmation through `PmService::set_permissions_result(session, accepted)` / `confirm_uninstall(token, accepted)` (as the system).

## 6. Seams

`Deps::new(config, store_dir, installd, perms, broadcasts, prompt)` fills the production defaults (`RbapkSource`, `FileStore(store_dir)`, `BinderIntentSender`, system clock,
`default_system_features()`); the fields are public to replace any of them.

| seam | the core calls (under the lock) | notes |
|---|---|---|
| `InstalldApi` | `create_app_data`, `destroy_app_data`, `clear_app_data`, `dexopt` (one `IInstalld.dexopt` per code path: `DEX2OAT_FROM_SCRATCH`, output `<apk dir>/oat`, `BOOTCOMPLETE\|PUBLIC`), `extract_native_libs` (in this process), `app_size` (`getPackageSizeInfo`) | `BinderInstalld::default_target_sdk` = 36 for `-Xtarget-sdk-version` (the request has no target SDK) |
| `PermissionHost` | `grant_permissions`, `remove_permissions`, `gids_for_uid`, `granted_permissions`, `check_uid_permission`, `is_install_from_unknown_sources_allowed`; `checkPermission`, `grantRuntimePermission`, `getAppOpPermissionPackages`, `isAutoRevokeWhitelisted`, `addPermission`, `removePermission`, `getPermissionGroupInfo` | the last three answer unsupported by default |
| `BroadcastSink` (deferred) | `broadcast`, `kill_app`, `send_device_customization_ready`, `launch_intent_sender` | |
| `ShellPrompt` (deferred) | `request_user_confirmation` | |
| `PendingIntentSender` (deferred) | `send(target IIntentSender, fillIn)` | `BinderIntentSender` = the oneway binder call; the activity manager's `PendingIntentRecord` is that binder |
| `RoleSource` | `role_holders` | |

## 7. Boot and registration

```rust
let deps = rbsvc_pm::Deps::new(rbsvc_pm::install::default_config("/data"), "/data/system/rbpm", installd, perms, broadcasts, prompt);
let handles = rbsvc_pm::install(&ps.context_manager(), deps)?;          // registers `package` (allowIsolated, dump priority default)
handles.service.boot(&rbsvc_pm::install::boot_partitions("/", "/data")); // /system, /vendor, /odm, /oem, /product, /system_ext {priv-app,app} + /data/app
```
`install_path(path, installer, user)` installs a file (staged as `base.apk` in a `vmdl-install-*.tmp` directory under the app dir, the original untouched) or a stage directory without a session
(tests, boot helpers). `rbpm-install [--device D] [--user N] [--installer PKG] install FILE.apk [SPLIT.apk...] | uninstall PKG | list | info PKG` is the CLI over binder (create session, write, commit,
wait for the status on a local `IIntentSender`); exit status 0/1/2/3.

`package_native` (`IPackageManagerNative`) and `launcherapps` (`ILauncherApps`, `LauncherActivityInfoInternal` is in `rbabi-pm` for it) are **not** served: rbserver keeps its stubs for them.

## 8. Method table

Transaction code = `FIRST_CALL_TRANSACTION + index` (`rbifaces` constants, checked in `tests/coverage.rs`). "generated stub" = the typed method in `pm_binder.rs`/`installer_binder.rs`;
"hand-written handler" = `pm_handlers.rs` / `installer_binder.rs` (`Intercept`); "unsupported" = the documented "not supported" rows of `docs/core/rbpm.md` (the generated stub or the trait default answer
`UnsupportedOperationException("...")`). `tests/coverage.rs` calls every code of the three interfaces and checks that none is `UNKNOWN_TRANSACTION`, that each unsupported one is in the documented list, and that
every method `rbifaces` cannot generate is intercepted or documented unsupported.

**Answered / unsupported**: `IPackageManager` 222 = 75 hand-written + 107 generated + 2 generated-over-a-seam (`getLaunchIntentSenderForPackage`, `removePermission`) = 184 answered, 38 unsupported;
`IPackageInstaller` 34 = 8 + 12 = 20 answered, 14 unsupported; `IPackageInstallerSession` 34 = 1 + 19 = 20 answered, 14 unsupported.
Several "answered" rows are the documented constants/no-ops of docs/core/rbpm.md (cross-profile, instant apps, quarantine, ...).

### IPackageManager (222 methods)

| code | method | answer | rbpm entry / default |
|---:|---|---|---|
| 1 | `checkPackageStartable` | generated stub | `PackageManager::check_package_startable` |
| 2 | `isPackageAvailable` | generated stub | `PackageManager::is_package_available` |
| 3 | `getPackageInfo` | hand-written handler | `PackageManager::get_package_info` |
| 4 | `getPackageInfoVersioned` | hand-written handler | `PackageManager::get_package_info_versioned` |
| 5 | `getPackageUid` | generated stub | `PackageManager::get_package_uid` |
| 6 | `getPackageGids` | hand-written handler | `PackageManager::get_package_gids` |
| 7 | `currentToCanonicalPackageNames` | generated stub | `PackageManager::current_to_canonical_package_names` |
| 8 | `canonicalToCurrentPackageNames` | generated stub | `PackageManager::canonical_to_current_package_names` |
| 9 | `getApplicationInfo` | hand-written handler | `PackageManager::get_application_info` |
| 10 | `getTargetSdkVersion` | generated stub | `PackageManager::get_target_sdk_version` |
| 11 | `getActivityInfo` | hand-written handler | `PackageManager::get_activity_info` |
| 12 | `activitySupportsIntentAsUser` | generated stub | `PackageManager::activity_supports_intent` |
| 13 | `getReceiverInfo` | hand-written handler | `PackageManager::get_receiver_info` |
| 14 | `getServiceInfo` | hand-written handler | `PackageManager::get_service_info` |
| 15 | `getProviderInfo` | hand-written handler | `PackageManager::get_provider_info` |
| 16 | `isProtectedBroadcast` | generated stub | `PackageManager::is_protected_broadcast` |
| 17 | `checkSignatures` | generated stub | `PackageManager::check_signatures` |
| 18 | `checkUidSignatures` | generated stub | `PackageManager::check_uid_signatures` |
| 19 | `getAllPackages` | generated stub | `PackageManager::get_all_packages` |
| 20 | `getPackagesForUid` | hand-written handler | `PackageManager::get_packages_for_uid` |
| 21 | `getNameForUid` | hand-written handler | `PackageManager::get_name_for_uid` |
| 22 | `getNamesForUids` | hand-written handler | `PackageManager::get_names_for_uids` |
| 23 | `getUidForSharedUser` | generated stub | `PackageManager::get_uid_for_shared_user` |
| 24 | `getFlagsForUid` | generated stub | `PackageManager::get_flags_for_uid` |
| 25 | `getPrivateFlagsForUid` | generated stub | `PackageManager::get_private_flags_for_uid` |
| 26 | `isUidPrivileged` | generated stub | `PackageManager::is_uid_privileged` |
| 27 | `resolveIntent` | hand-written handler | `PackageManager::resolve_intent` |
| 28 | `findPersistentPreferredActivity` | hand-written handler | `PackageManager::find_persistent_preferred_activity` |
| 29 | `canForwardTo` | generated stub | cross-profile: return false (single user) |
| 30 | `queryIntentActivities` | hand-written handler | `PackageManager::query_intent_activities` |
| 31 | `queryIntentActivityOptions` | hand-written handler | `PackageManager::query_intent_activity_options` |
| 32 | `queryIntentReceivers` | hand-written handler | `PackageManager::query_intent_receivers` |
| 33 | `resolveService` | hand-written handler | `PackageManager::resolve_service` |
| 34 | `queryIntentServices` | hand-written handler | `PackageManager::query_intent_services` |
| 35 | `queryIntentContentProviders` | hand-written handler | `PackageManager::query_intent_content_providers` |
| 36 | `getInstalledPackages` | hand-written handler | `PackageManager::get_installed_packages` |
| 37 | `getAppMetadataFd` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 38 | `getPackagesHoldingPermissions` | hand-written handler | `PackageManager::get_packages_holding_permissions` |
| 39 | `getInstalledApplications` | hand-written handler | `PackageManager::get_installed_applications` |
| 40 | `getPersistentApplications` | hand-written handler | `PackageManager::get_persistent_applications` |
| 41 | `resolveContentProvider` | hand-written handler | `PackageManager::resolve_content_provider` |
| 42 | `resolveContentProviderForUid` | hand-written handler | `PackageManager::resolve_content_provider_for_uid` |
| 43 | `querySyncProviders` | generated stub | adapter: fill from `query_content_providers(None, -1, 0, None)` keeping `is_syncable` |
| 44 | `queryContentProviders` | hand-written handler | `PackageManager::query_content_providers` |
| 45 | `getInstrumentationInfoAsUser` | hand-written handler | `PackageManager::get_instrumentation_info` |
| 46 | `queryInstrumentationAsUser` | hand-written handler | `PackageManager::query_instrumentation` |
| 47 | `finishPackageInstall` | generated stub | not used (no verifier) |
| 48 | `setInstallerPackageName` | generated stub | `PackageManager::set_installer_package_name` |
| 49 | `relinquishUpdateOwnership` | generated stub | not supported: SecurityException-free no-op |
| 50 | `setApplicationCategoryHint` | generated stub | `PackageManager::set_application_category_hint` |
| 51 | `deletePackageAsUser` | hand-written handler | `PackageManager::delete_package` |
| 52 | `deletePackageVersioned` | hand-written handler | `PackageManager::delete_package` |
| 53 | `deleteExistingPackageAsUser` | hand-written handler | `PackageManager::delete_existing_package` |
| 54 | `getInstallerPackageName` | hand-written handler | `PackageManager::get_installer_package_name` |
| 55 | `getInstallSourceInfo` | hand-written handler | `PackageManager::get_install_source_info` |
| 56 | `resetApplicationPreferences` | generated stub | `PackageManager::reset_application_preferences` |
| 57 | `getLastChosenActivity` | hand-written handler | not supported: return null |
| 58 | `setLastChosenActivity` | generated stub | not supported: no-op |
| 59 | `addPreferredActivity` | generated stub | `PackageManager::add_preferred_activity` |
| 60 | `replacePreferredActivity` | generated stub | `PackageManager::replace_preferred_activity` |
| 61 | `clearPackagePreferredActivities` | generated stub | `PackageManager::clear_package_preferred_activities` |
| 62 | `getPreferredActivities` | generated stub | `PackageManager::get_preferred_activities` |
| 63 | `addPersistentPreferredActivity` | generated stub | add_preferred_activity (persistent = true) |
| 64 | `clearPackagePersistentPreferredActivities` | generated stub | `PackageManager::clear_package_persistent_preferred_activities` |
| 65 | `clearPersistentPreferredActivity` | generated stub | use `clear_package_persistent_preferred_activities` (filter-granular removal not implemented) |
| 66 | `addCrossProfileIntentFilter` | generated stub | cross-profile: no-op |
| 67 | `removeCrossProfileIntentFilter` | generated stub | cross-profile: return false |
| 68 | `clearCrossProfileIntentFilters` | generated stub | cross-profile: no-op |
| 69 | `setDistractingPackageRestrictionsAsUser` | generated stub | not supported: return all names as failed |
| 70 | `setPackagesSuspendedAsUser` | hand-written handler | `PackageManager::set_packages_suspended` |
| 71 | `getUnsuspendablePackagesForUser` | generated stub | `PackageManager::get_unsuspendable_packages` |
| 72 | `isPackageSuspendedForUser` | generated stub | `PackageManager::is_package_suspended_for_user` |
| 73 | `isPackageQuarantinedForUser` | generated stub | return false |
| 74 | `isPackageStoppedForUser` | generated stub | `PackageManager::is_package_stopped_for_user` |
| 75 | `getSuspendedPackageAppExtras` | hand-written handler | not supported: return null |
| 76 | `getSuspendingPackage` | hand-written handler | `PackageManager::get_suspending_package` |
| 77 | `getPreferredActivityBackup` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 78 | `restorePreferredActivities` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 79 | `getDefaultAppsBackup` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 80 | `restoreDefaultApps` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 81 | `getDomainVerificationBackup` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 82 | `restoreDomainVerification` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 83 | `getHomeActivities` | hand-written handler | `PackageManager::get_home_activities` |
| 84 | `setHomeActivity` | generated stub | `PackageManager::set_home_activity` |
| 85 | `overrideLabelAndIcon` | generated stub | `PackageManager::override_label_and_icon` |
| 86 | `restoreLabelAndIcon` | generated stub | `PackageManager::restore_label_and_icon` |
| 87 | `setComponentEnabledSetting` | generated stub | `PackageManager::set_component_enabled_setting` |
| 88 | `setComponentEnabledSettings` | hand-written handler | `PackageManager::set_component_enabled_settings` |
| 89 | `getComponentEnabledSetting` | generated stub | `PackageManager::get_component_enabled_setting` |
| 90 | `setApplicationEnabledSetting` | generated stub | `PackageManager::set_application_enabled_setting` |
| 91 | `getApplicationEnabledSetting` | generated stub | `PackageManager::get_application_enabled_setting` |
| 92 | `logAppProcessStartIfNeeded` | generated stub | ignore |
| 93 | `flushPackageRestrictionsAsUser` | generated stub | no-op (every change is written immediately) |
| 94 | `setPackageStoppedState` | generated stub | `PackageManager::set_package_stopped_state` |
| 95 | `freeStorageAndNotify` | **unsupported** (`UnsupportedOperationException`) | host (storage): not in rbpm |
| 96 | `freeStorage` | **unsupported** (`UnsupportedOperationException`) | host (storage): not in rbpm |
| 97 | `deleteApplicationCacheFiles` | hand-written handler | `PackageManager::delete_application_cache_files` |
| 98 | `deleteApplicationCacheFilesAsUser` | hand-written handler | `PackageManager::delete_application_cache_files` |
| 99 | `clearApplicationUserData` | hand-written handler | `PackageManager::clear_application_user_data` |
| 100 | `clearApplicationProfileData` | generated stub | host (installd): not in rbpm |
| 101 | `getPackageSizeInfo` | hand-written handler | host (installd): not in rbpm |
| 102 | `getSystemSharedLibraryNames` | generated stub | `PackageManager::get_system_shared_library_names` |
| 103 | `getSystemSharedLibraryNamesAndPaths` | generated stub | `PackageManager::get_system_shared_library_names_and_paths` |
| 104 | `getSystemAvailableFeatures` | hand-written handler | `PackageManager::get_system_available_features` |
| 105 | `hasSystemFeature` | generated stub | `PackageManager::has_system_feature` |
| 106 | `getInitialNonStoppedSystemPackages` | generated stub | (none: Rubisco starts no system package stopped) return [] |
| 107 | `enterSafeMode` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 108 | `isSafeMode` | generated stub | `PackageManager::is_safe_mode` |
| 109 | `hasSystemUidErrors` | generated stub | return false |
| 110 | `notifyPackageUse` | generated stub | ignore (oneway) |
| 111 | `notifyDexLoad` | generated stub | ignore (oneway) |
| 112 | `registerDexModule` | generated stub | ignore (oneway) |
| 113 | `getMoveStatus` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 114 | `registerMoveCallback` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 115 | `unregisterMoveCallback` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 116 | `movePackage` | **unsupported** (`UnsupportedOperationException`) | not supported (no adoptable storage) |
| 117 | `movePrimaryStorage` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 118 | `setInstallLocation` | generated stub | `PackageManager::set_install_location` |
| 119 | `getInstallLocation` | generated stub | `PackageManager::get_install_location` |
| 120 | `installExistingPackageAsUser` | generated stub | `PackageManager::install_existing_package` |
| 121 | `verifyPendingInstall` | **unsupported** (`UnsupportedOperationException`) | not supported (no verifier) |
| 122 | `extendVerificationTimeout` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 123 | `verifyIntentFilter` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 124 | `getIntentVerificationStatus` | generated stub | `PackageManager::get_intent_verification_status` |
| 125 | `updateIntentVerificationStatus` | generated stub | return false |
| 126 | `getIntentFilterVerifications` | hand-written handler | return empty list |
| 127 | `getAllIntentFilters` | hand-written handler | `PackageManager::get_all_intent_filters` |
| 128 | `getVerifierDeviceIdentity` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 129 | `isFirstBoot` | generated stub | `PackageManager::is_first_boot` |
| 130 | `isDeviceUpgrading` | generated stub | `PackageManager::is_device_upgrading` |
| 131 | `isStorageLow` | generated stub | host: not in rbpm |
| 132 | `setApplicationHiddenSettingAsUser` | generated stub | `PackageManager::set_application_hidden_setting` |
| 133 | `getApplicationHiddenSettingAsUser` | generated stub | `PackageManager::get_application_hidden_setting` |
| 134 | `setSystemAppHiddenUntilInstalled` | generated stub | `PackageManager::set_system_app_hidden_until_installed` |
| 135 | `setSystemAppInstallState` | generated stub | install_existing_package / delete_existing_package (per `installed`) |
| 136 | `getPackageInstaller` | generated stub | adapter: returns the IPackageInstaller binder (see below) |
| 137 | `setBlockUninstallForUser` | generated stub | `PackageManager::set_block_uninstall` |
| 138 | `getBlockUninstallForUser` | generated stub | `PackageManager::get_block_uninstall` |
| 139 | `getKeySetByAlias` | **unsupported** (`UnsupportedOperationException`) | not supported (key sets) |
| 140 | `getSigningKeySet` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 141 | `isPackageSignedByKeySet` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 142 | `isPackageSignedByKeySetExactly` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 143 | `getPermissionControllerPackageName` | hand-written handler | well_known_package("permission_controller") |
| 144 | `getSdkSandboxPackageName` | hand-written handler | well_known_package("sdk_sandbox") |
| 145 | `getInstantApps` | hand-written handler | `PackageManager::get_instant_apps` |
| 146 | `getInstantAppCookie` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 147 | `setInstantAppCookie` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 148 | `getInstantAppIcon` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 149 | `isInstantApp` | generated stub | `PackageManager::is_instant_app` |
| 150 | `setRequiredForSystemUser` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 151 | `setUpdateAvailable` | generated stub | `PackageManager::set_update_available` |
| 152 | `getServicesSystemSharedLibraryPackageName` | hand-written handler | well_known_package("services_shared_library") |
| 153 | `getSharedSystemSharedLibraryPackageName` | hand-written handler | well_known_package("shared_system_library") |
| 154 | `getChangedPackages` | hand-written handler | `PackageManager::get_changed_packages` |
| 155 | `isPackageDeviceAdminOnAnyUser` | generated stub | return false |
| 156 | `getInstallReason` | generated stub | `PackageManager::get_install_reason` |
| 157 | `getSharedLibraries` | hand-written handler | `PackageManager::get_shared_libraries` |
| 158 | `getDeclaredSharedLibraries` | hand-written handler | `PackageManager::get_declared_shared_libraries` |
| 159 | `canRequestPackageInstalls` | generated stub | `PackageManager::can_request_package_installs` |
| 160 | `deletePreloadsFileCache` | generated stub | no-op |
| 161 | `getInstantAppResolverComponent` | hand-written handler | return null |
| 162 | `getInstantAppResolverSettingsComponent` | hand-written handler | return null |
| 163 | `getInstantAppInstallerComponent` | hand-written handler | return null |
| 164 | `getInstantAppAndroidId` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 165 | `getArtManager` | **unsupported** (`UnsupportedOperationException`) | adapter (ART) |
| 166 | `setHarmfulAppWarning` | generated stub | `PackageManager::set_harmful_app_warning` |
| 167 | `getHarmfulAppWarning` | hand-written handler | `PackageManager::get_harmful_app_warning` |
| 168 | `hasSigningCertificate` | generated stub | `PackageManager::has_signing_certificate` |
| 169 | `hasUidSigningCertificate` | generated stub | `PackageManager::has_uid_signing_certificate` |
| 170 | `getDefaultTextClassifierPackageName` | hand-written handler | well_known_package("text_classifier") |
| 171 | `getSystemTextClassifierPackageName` | hand-written handler | well_known_package("text_classifier") |
| 172 | `getAttentionServicePackageName` | hand-written handler | well_known_package("attention") |
| 173 | `getRotationResolverPackageName` | hand-written handler | well_known_package("rotation_resolver") |
| 174 | `getWellbeingPackageName` | hand-written handler | well_known_package("wellbeing") |
| 175 | `getAppPredictionServicePackageName` | hand-written handler | well_known_package("app_prediction") |
| 176 | `getSystemCaptionsServicePackageName` | hand-written handler | well_known_package("system_captions") |
| 177 | `getSetupWizardPackageName` | hand-written handler | well_known_package("setup_wizard") |
| 178 | `getIncidentReportApproverPackageName` | hand-written handler | well_known_package("incident_report_approver") |
| 179 | `isPackageStateProtected` | generated stub | `PackageManager::is_package_state_protected` |
| 180 | `sendDeviceCustomizationReadyBroadcast` | generated stub | adapter: send via the activity manager |
| 181 | `getInstalledModules` | hand-written handler | return empty list |
| 182 | `getModuleInfo` | hand-written handler | return null |
| 183 | `getRuntimePermissionsVersion` | generated stub | `PackageManager::get_runtime_permissions_version` |
| 184 | `setRuntimePermissionsVersion` | generated stub | `PackageManager::set_runtime_permissions_version` |
| 185 | `notifyPackagesReplacedReceived` | generated stub | ignore |
| 186 | `requestPackageChecksums` | **unsupported** (`UnsupportedOperationException`) | not supported (checksums) |
| 187 | `getLaunchIntentSenderForPackage` | generated stub; `BroadcastSink::launch_intent_sender` (unsupported while the sink has none) | adapter: `get_launch_component` + the activity manager creates the IntentSender |
| 188 | `getAppOpPermissionPackages` | generated stub | rbperm (permission manager) |
| 189 | `getPermissionGroupInfo` | hand-written handler | rbperm (permission manager) |
| 190 | `addPermission` | hand-written handler | rbperm (permission manager) |
| 191 | `addPermissionAsync` | hand-written handler | rbperm (permission manager) |
| 192 | `removePermission` | generated stub; `PermissionHost::remove_permission` (unsupported by default) | rbperm (permission manager) |
| 193 | `checkPermission` | generated stub | rbperm (permission manager) |
| 194 | `grantRuntimePermission` | generated stub | rbperm (permission manager) |
| 195 | `checkUidPermission` | generated stub | rbperm (permission manager) |
| 196 | `setMimeGroup` | **unsupported** (`UnsupportedOperationException`) | not supported (mime groups) |
| 197 | `getSplashScreenTheme` | hand-written handler | `PackageManager::get_splash_screen_theme` |
| 198 | `setSplashScreenTheme` | generated stub | `PackageManager::set_splash_screen_theme` |
| 199 | `getUserMinAspectRatio` | generated stub | `PackageManager::get_user_min_aspect_ratio` |
| 200 | `setUserMinAspectRatio` | generated stub | `PackageManager::set_user_min_aspect_ratio` |
| 201 | `getMimeGroup` | generated stub | return empty list |
| 202 | `isAutoRevokeWhitelisted` | generated stub | rbperm |
| 203 | `makeProviderVisible` | generated stub | `PackageManager::make_provider_visible` |
| 204 | `makeUidVisible` | generated stub | `PackageManager::make_uid_visible` |
| 205 | `getHoldLockToken` | **unsupported** (`UnsupportedOperationException`) | not supported (test only) |
| 206 | `holdLock` | **unsupported** (`UnsupportedOperationException`) | not supported (test only) |
| 207 | `getPropertyAsUser` | **unsupported** (`UnsupportedOperationException`) | not supported (manifest `<property>` is not in the model) |
| 208 | `queryProperty` | **unsupported** (`UnsupportedOperationException`) | not supported (manifest `<property>`) |
| 209 | `setKeepUninstalledPackages` | generated stub | `PackageManager::set_keep_uninstalled_packages` |
| 210 | `canPackageQuery` | generated stub | `PackageManager::can_package_query` |
| 211 | `waitForHandler` | generated stub | return true (the core has no handler) |
| 212 | `registerPackageMonitorCallback` | generated stub | adapter: fan out `Broadcast`s of PACKAGE_* to the callbacks |
| 213 | `unregisterPackageMonitorCallback` | generated stub | adapter |
| 214 | `getArchivedPackage` | **unsupported** (`UnsupportedOperationException`) | not supported (archiving) |
| 215 | `getArchivedAppIcon` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 216 | `isAppArchivable` | generated stub | return false |
| 217 | `getAppMetadataSource` | generated stub | return 0 |
| 218 | `getDomainVerificationAgent` | hand-written handler | return null |
| 219 | `setPageSizeAppCompatFlagsSettingsOverride` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 220 | `isPageSizeCompatEnabled` | generated stub | return false |
| 221 | `getPageSizeCompatWarningMessage` | hand-written handler | return null |
| 222 | `getAllApexDirectories` | generated stub | return empty list |

Totals: {'handler': 75, 'typed': 107, 'unsupported': 38, 'seam': 2}

### IPackageInstaller (34 methods)

| code | method | answer | rbpm entry / default |
|---:|---|---|---|
| 1 | `createSession` | hand-written handler | `PackageManager::create_session` |
| 2 | `updateSessionAppIcon` | hand-written handler | `PackageManager::update_session_app_icon` |
| 3 | `updateSessionAppLabel` | generated stub | `PackageManager::update_session_app_label` |
| 4 | `abandonSession` | generated stub | `PackageManager::abandon_session` |
| 5 | `openSession` | generated stub | `PackageManager::open_session` |
| 6 | `getSessionInfo` | hand-written handler | `PackageManager::get_session_info` |
| 7 | `getAllSessions` | hand-written handler | `PackageManager::get_all_sessions` |
| 8 | `getMySessions` | hand-written handler | `PackageManager::get_my_sessions` |
| 9 | `getStagedSessions` | hand-written handler | return empty list (staged sessions unsupported) |
| 10 | `registerCallback` | generated stub | adapter: keep the IPackageInstallerCallback list, deliver `Host::session_event` |
| 11 | `unregisterCallback` | generated stub | adapter |
| 12 | `uninstall` | generated stub | `PackageManager::uninstall` |
| 13 | `uninstallExistingPackage` | generated stub | `PackageManager::uninstall_existing_package` |
| 14 | `installExistingPackage` | generated stub | `PackageManager::installer_install_existing_package` |
| 15 | `setPermissionsResult` | generated stub | `PackageManager::set_permissions_result` |
| 16 | `bypassNextStagedInstallerCheck` | generated stub | ignore |
| 17 | `bypassNextAllowedApexUpdateCheck` | generated stub | ignore |
| 18 | `disableVerificationForUid` | generated stub | ignore |
| 19 | `setAllowUnlimitedSilentUpdates` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 20 | `setSilentUpdatesThrottleTime` | **unsupported** (`UnsupportedOperationException`) | not supported (constant 30 s) |
| 21 | `checkInstallConstraints` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 22 | `waitForInstallConstraints` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 23 | `requestArchive` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 24 | `requestUnarchive` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 25 | `installPackageArchived` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 26 | `reportUnarchivalStatus` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 27 | `getDeveloperVerificationPolicy` | **unsupported** (`UnsupportedOperationException`) | not supported (developer verification is a Play Protect feature) |
| 28 | `setDeveloperVerificationPolicy` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 29 | `getDeveloperVerificationServiceProvider` | hand-written handler | return null |
| 30 | `getDeveloperVerificationPolicyDelegatePackage` | hand-written handler | return null |
| 31 | `setDeveloperVerificationUserResponse` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 32 | `getDeveloperVerificationUserConfirmationInfo` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 33 | `addDeveloperVerificationExperiment` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 34 | `clearDeveloperVerificationExperiment` | **unsupported** (`UnsupportedOperationException`) | not supported |

Totals: {'handler': 8, 'typed': 12, 'unsupported': 14, 'seam': 0}

### IPackageInstallerSession (34 methods)

| code | method | answer | rbpm entry / default |
|---:|---|---|---|
| 1 | `setClientProgress` | generated stub | `PackageManager::set_client_progress` |
| 2 | `addClientProgress` | generated stub | `PackageManager::add_client_progress` |
| 3 | `getNames` | generated stub | `PackageManager::get_session_names` |
| 4 | `openWrite` | generated stub | open_write (adapter opens the returned path and returns the fd) |
| 5 | `openRead` | generated stub | `PackageManager::open_read` |
| 6 | `write` | generated stub | open_write + adapter copies the fd |
| 7 | `stageViaHardLink` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 8 | `setChecksums` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 9 | `requestChecksums` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 10 | `removeSplit` | generated stub | `PackageManager::remove_split` |
| 11 | `close` | generated stub | `PackageManager::close_session` |
| 12 | `commit` | generated stub | `PackageManager::commit_session` |
| 13 | `transfer` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 14 | `abandon` | generated stub | `PackageManager::abandon_session` |
| 15 | `seal` | generated stub | `PackageManager::seal` |
| 16 | `fetchPackageNames` | generated stub | return the session package name |
| 17 | `getDataLoaderParams` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 18 | `addFile` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 19 | `removeFile` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 20 | `isMultiPackage` | generated stub | return false |
| 21 | `getChildSessionIds` | generated stub | return [] |
| 22 | `addChildSessionId` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 23 | `removeChildSessionId` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 24 | `getParentSessionId` | generated stub | return -1 |
| 25 | `isStaged` | generated stub | return false |
| 26 | `getInstallFlags` | generated stub | `get_session_info(...).install_flags` |
| 27 | `requestUserPreapproval` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 28 | `isApplicationEnabledSettingPersistent` | generated stub | return false |
| 29 | `isRequestUpdateOwnership` | generated stub | `install_flags & INSTALL_REQUEST_UPDATE_OWNERSHIP` |
| 30 | `getAppMetadataFd` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 31 | `openWriteAppMetadata` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 32 | `removeAppMetadata` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 33 | `setPreVerifiedDomains` | **unsupported** (`UnsupportedOperationException`) | not supported |
| 34 | `getPreVerifiedDomains` | hand-written handler | return null |

Totals: {'handler': 1, 'typed': 19, 'unsupported': 14, 'seam': 0}

## 9. Tests

`cargo test -p rbabi-pm -p rbsvc-pm` (runner `tools/vm/run.sh`; `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env` for host runs of everything but `vm`).

| file | tests | what |
|---|---:|---|
| `src/sender.rs` | 2 | the `fillIn` extras (install final, pending user action with the confirm intent) |
| `tests/inproc.rs` | 13 | a fake app (generated proxies + `client` + `rbabi-pm` decoding) through `SpIBinder::Local`: install then `getPackageInfo`/`getApplicationInfo`/`getActivityInfo`/`resolveIntent`/`queryIntent*`/`getInstalledPackages`/uid queries, null results, silent session install (callbacks, status receiver, source info), pending user action + shell answer, rejection, uninstall, dexopt failure, session errors/ownership/cross-user/wrong token, delete observers |
| `tests/golden.rs` | 4 | reply bytes: null results, primitives, exception layout, installer replies |
| `tests/coverage.rs` | 4 | all 290 codes answered or documented unsupported; handled codes valid; every blocked generated method covered |
| `tests/concurrency.rs` | 2 | a sink querying the core from `broadcast` (no deadlock); 4 query threads vs install/delete |
| `tests/vm.rs` (custom harness, VM) | 4 | **real binder device + real `rbinstalld` service + real processes**: session install/query/uninstall with fd passing, `IntentSender` callbacks, installer callbacks, app data created by installd on a real file system owned by the app uid, wrong interface/unknown code; an app process with uid 10000 (kernel-reported uid, visibility, cross-user denial, pending user action answered by the shell); the `rbpm-install` CLI (re-exec); a **real fixture APK installed and dexopted by the real Android 16 `dex2oat64`** (skipped with a message unless started by `crates/rbsvc-pm/tests/real-dex2oat.sh`, which needs `tools/android/extract.sh` + `smoke.sh` output: passes, boot image 2.2 s, install with dexopt 0.1 s, `oatdump` reads the oat) |

## 10. Deliberately different from Android

* `commit` / `uninstall` are synchronous (see 4). No verifiers, no staged/APEX/multi-package sessions, no incremental/data loaders, no pre-approval, archiving, checksums, key sets,
  instant apps, adoptable storage / `movePackage`, domain verification, mime groups, `<property>` (all in the unsupported list).
* `SessionParams` with an `appIcon` (`Bitmap`) or `dataLoaderParams` is refused (`IllegalArgumentException`), a session's `SessionInfo.appIcon` is always null; `updateSessionAppIcon` records the call without reading the bitmap.
* `SigningDetails.mPublicKeys` is written as a null set (see `docs/abi/android16/pm.md`).
* `<meta-data>` values are strings (resources are ints): the core keeps no typed values (`true`/`123` stay strings).
* Slices: the first chunk goes inline up to 64 KiB, the rest through a retriever binder served by this process (Java's `BaseParceledListSlice`); a client that drops the proxy releases it.
* `getPackageSizeInfo` goes to installd `getAppSize` (code/data/cache, external); `freeStorage*` and `clearApplicationProfileData` are not in rbpm (the latter is accepted and ignored).
* `getPreferredActivities` returns 0 and fills the out lists; `clearPersistentPreferredActivity(filter)` is a no-op (the core removes by package only).

## 11. UNVERIFIED

* No capture of a real Java client exists yet: request/reply layouts are from the Java source (`docs/abi/android16/pm.md`); the typed-object framing of results/arguments (`writeTypedObject`) and `ParceledListSlice` framing follow the AIDL Java backend rules and the `rbaidl` goldens.
* Whether `PackageInstallerSession.openWrite` truncates (we do not: `O_CREAT|O_WRONLY`, source read from memory) and the exact stage file modes.
* `getPreferredActivities`' return value (0), `registerPackageMonitorCallback`'s bundle key (`EXTRA_PACKAGE_MONITOR_CALLBACK_RESULT` with the intent) and the user filter of the monitor callbacks.
* The dependent packages' version codes of `SharedLibraryInfo` use the installed `versionCode` (`-1` if the package is gone).
* `rbpm` gives a `0` uid hint to dexopt for a package that is new (the core allocates the app id later): installd writes the oat files owned by system with group 0; world readable (`DEXOPT_PUBLIC`), so ART can map them, but not what Android does.
* The service was never run against the real framework yet: step 5 of STATUS.md (an app reaching `Application.onCreate`) is where `getApplicationInfo`/`getPackageInfo` meet the real `ActivityThread`.
