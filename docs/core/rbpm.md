# rbpm: PackageManagerService core

`crates/rbpm` is the functional core of Android 16 QPR2's `PackageManagerService` for Rubisco's `system_server`
replacement: package database, install / update / uninstall flows, `PackageInstaller` sessions, intent resolution,
info queries with the real flag semantics, package visibility (`AppsFilter`), boot scan of the partitions. It has
**no Android code, no binder, no threads, no clock, no file system**: the world is reached through three traits.

```
binder adapter (rbserver)  ->  PackageManager  ->  Host            (installd, activity manager, rbperm, files, user prompt)
 (IPackageManager,              (rbpm)         ->  PackageSource   (APK parsing: RbapkSource over crates/rbapk)
  IPackageInstaller, ...)                      ->  Store           (packages.json / packages.list / sessions.json / package_cache.json)
```

`PackageManager` is `Send` (put it in a `Mutex`); every method is synchronous and deterministic. All state changes are
written to the `Store` before the method returns (no deferred writes).

## 1. Construction and boot

```rust
let cfg = Config { home_package: Some("rubisco.shell".into()), ..Config::default() };
let mut pm = PackageManager::new(cfg, Box::new(host), Box::new(RbapkSource::new()), Box::new(FileStore::new("/data/system/rbpm")));
let report = pm.boot(&rbpm::scan::default_partitions());   // system, vendor, odm, oem, product, system_ext + /data/app
// after that: serve binder calls; on a timer: pm.expire_sessions(); when a user is created: pm.on_user_added(id)
```

`boot` = `PackageManagerService`'s constructor scan phase: load uncommitted install sessions (`sessions.json`), scan the
partitions (parsed-package cache first, keyed by path + file name/size/mtime, dropped when `Config::fingerprint`
changes), reconcile system vs `/data/app` copies (updated system apps, stale updates after an OTA, signature mismatch),
prune packages whose code vanished (system: data destroyed; data apps: removed), delete invalid data packages and
orphan `vmdl*.tmp` staging dirs, create missing app data, run first-boot / post-OTA dexopt (`Host::dexopt` with reason
`first-boot` / `boot-after-ota`), write the database and `packages.list`.
`pm.is_first_boot()` / `is_device_upgrading()` stay true for the whole session. `scan_partition(&ScanPartition)` scans
one folder (used e.g. for a hot-plugged partition). `default_partitions()` returns `/{system,vendor,odm,oem,product,system_ext}/{priv-app,app}`.

UIDs: `10000..=19999` (`AppIdSettingMap`: a freed id is not reused before the next boot), shared users keep one id for
all members, the system shared users (`android.uid.system` 1000, `phone` 1001, `log` 1007, `nfc` 1027, `bluetooth` 1002,
`shell` 2000, `se` 1068, `networkstack` 1073, `uwb` 1083) are pre-registered.

## 2. `Config` (policy and build facts, not effects)

| field | default | meaning |
|---|---|---|
| `sdk_int` | 36 | `Build.VERSION.SDK_INT`; `minSdk` above it -> `INSTALL_FAILED_OLDER_SDK` |
| `cpu_abis` | arm64-v8a, armeabi-v7a, armeabi | `ro.product.cpu.abilist`, preference order; no common ABI -> `INSTALL_FAILED_NO_MATCHING_ABIS` |
| `min_installable_target_sdk` | 24 | `MIN_INSTALLABLE_TARGET_SDK` (the `min_target_sdk_24` aconfig flag is on in the 16 release) |
| `debuggable_build` | false | `Build.IS_DEBUGGABLE` (downgrades of any app when requested) |
| `users` | [0] | existing users (only user 0 in Rubisco; ids are carried everywhere) |
| `home_package` | None | the Rubisco shell: `getHomeActivities`' default home (the `HOME` role holder wins when the host reports one) |
| `resolver_component` | `android/com.android.internal.app.ResolverActivity` | what `resolveIntent` returns for an unresolved ambiguity (`ResolveInfo::is_resolver`) |
| `force_queryable_packages`, `system_apps_queryable`, `filtering_enabled` | [], false, true | `AppsFilter` knobs |
| `safe_mode` | false | resolution restricted to system components (`MATCH_SYSTEM_ONLY`) |
| `app_dir` | `/data/app` | staging (`vmdl<id>.tmp`) and installed code (`~~random==/<pkg>-random==/`) |
| `fingerprint` | `rubisco/test` | `Build.FINGERPRINT`: a change = OTA (`is_device_upgrading`) |
| `builtin_libraries` | [] | `SystemConfig` shared libraries `(name, jar)` |
| `well_known_packages` | {} | permission_controller, setup_wizard, wellbeing, text_classifier, ..., `package_installer` (the confirmation UI package; default `rubisco.shell`) |

## 3. `Caller` and errors

Every query/mutation that Android filters or permission-checks takes a `Caller { uid, pid }` (the binder calling
identity). The core applies **visibility filtering** (`should_filter_application`) and the cheap **permission checks**
Android does inside PMS (via `Host::check_uid_permission`; system/root/shell always pass, a package may act on itself);
**cross-user enforcement (`INTERACT_ACROSS_USERS*`) is the adapter's job**: pass the already resolved user id
(`USER_CURRENT` -> the calling user). Unknown users yield "not found" results.

`PmError` -> binder exception: `IllegalArgument` -> `IllegalArgumentException`, `Security` -> `SecurityException`,
`IllegalState` -> `IllegalStateException`, `NameNotFound` -> `PackageManager.NameNotFoundException` (the AIDL itself
returns null/-1/false for "not found"; methods return `Option`/sentinels exactly as the AIDL does).

## 4. The `Host` trait (effects and facts)

All methods are called synchronously, in Android's order; fallible ones return `HostResult` and the core maps the
failure to the right `INSTALL_FAILED_*`. Test fake: `rbpm::testing::RecordingHost` (records `Effect`s, injects failures).

| `Host` method | when | notes |
|---|---|---|
| `now_ms()` | every timestamp | the only clock |
| `file_meta(path)`, `list_dir(path)` | boot scan, staging, cache fingerprints | read-only |
| `mkdirs`, `copy_file`, `rename`, `remove_all` | install: `mkdirs(<app_dir>/~~r==)`, `rename(stage -> <app_dir>/~~r==/<pkg>-r==)`; inherit-existing sessions: `copy_file`; cleanup: `remove_all` | failure -> `INSTALL_FAILED_INSUFFICIENT_STORAGE` |
| `extract_native_libs(req)` | `extractNativeLibs=true`, code present, per selected ABI (`lib/<isa>/`) | failure code propagated |
| `dexopt(req)` | after the files are in place, before the commit, per ISA; boot: first-boot / OTA | failure -> `INSTALL_FAILED_DEXOPT` |
| `create_app_data(req)` | after the commit, per target user (`flags` 3 = DE|CE) | failure only logged (`problems()`) |
| `destroy_app_data`, `clear_app_data(cache_only)` | uninstall, `clearApplicationUserData`, system-update revert | |
| `grant_permissions(req)` | after every install (with `INSTALL_GRANT_ALL_REQUESTED_PERMISSIONS`, whitelisted restricted permissions, `is_update`) | rbperm reads `ParsedPackageRef` |
| `remove_permissions(pkg, app_id, users)` | uninstall, boot pruning | |
| `broadcast(Broadcast)` | PACKAGE_ADDED / REMOVED / REPLACED / MY_PACKAGE_REPLACED / CHANGED / FULLY_REMOVED / DATA_CLEARED / FIRST_LAUNCH, UID_REMOVED, PACKAGES_(UN)SUSPENDED | `data_package`, typed `extras` (`Extra`), `target_package` (`MY_PACKAGE_REPLACED`), `user_id` (`USER_ALL` = -1) |
| `kill_app(pkg, uid, user, reason)` | replace (unless `INSTALL_DONT_KILL_APP`), uninstall, enable/disable (unless `DONT_KILL_APP`), hide, suspend, clear data | |
| `send_status(IntentSenderId, StatusIntent)` | session commit result / pending user action, uninstall result | the adapter builds the `fillIn` intent: `EXTRA_STATUS`, `EXTRA_STATUS_MESSAGE`, `EXTRA_PACKAGE_NAME`, `EXTRA_SESSION_ID`, `EXTRA_LEGACY_STATUS`, `Intent.EXTRA_INTENT` |
| `request_user_confirmation(req)` | session needs user action / uninstall by a non-privileged caller | the shell prompts and answers with `set_permissions_result(session, accepted)` / `confirm_uninstall(token, accepted)` |
| `session_event(SessionEvent)` | `IPackageInstallerCallback` | Created, BadgingChanged, ActiveChanged, ProgressChanged, Finished |
| `system_features()`, `gids_for_uid()`, `granted_permissions()`, `check_uid_permission()`, `is_install_from_unknown_sources_allowed()`, `role_holders(role, user)` (`RoleSource`: `HOME`, `BROWSER`) | queries | rbperm / AppOps / RoleManager |

Install effect order (see `tests/install.rs::install_effects_happen_in_android_order`): `mkdirs` -> `rename` ->
`extract_native_libs` -> `dexopt` -> (kill running app on update) -> commit -> `create_app_data` -> `grant_permissions` ->
`broadcast`s. Update broadcasts: `PACKAGE_REMOVED(REPLACING)`, `PACKAGE_ADDED(REPLACING)`, `PACKAGE_REPLACED`,
`MY_PACKAGE_REPLACED(target=pkg)`. Full uninstall: `PACKAGE_REMOVED(DATA_REMOVED, REMOVED_FOR_ALL_USERS)`,
`PACKAGE_FULLY_REMOVED`, `UID_REMOVED`. Reverting a system update: the four replace broadcasts.

## 5. `PackageSource` and `RbapkSource`

`PackageSource::parse_package(path, flags)` turns an APK file or a directory (`base.apk` + `split_*.apk`) into a
`ParsedPackage` (the model in `model.rs`: manifest data, components with intent filters, `ApkLite` per APK incl. its
`SigningDetails` with the v3 lineage, native libraries); `parse_lite(path)` is the cheap `ApkLite` read used for staged
session files. `rbpm::apk::RbapkSource` is the production implementation (APK zip, binary manifest, resources and
v1/v2/v3/v3.1 signatures from `crates/rbapk`); `ParseFlags::skip_verify` is passed for system partitions (see README:
rbapk still verifies today).

## 6. Binder methods the adapter must answer

Transaction code = `FIRST_CALL_TRANSACTION (1)` + declaration index in the AIDL file, i.e. the number in the first
column (checked against `android/src/frameworks_base/core/java/android/content/pm/*.aidl`). "return ..." rows say what the
adapter answers for features the core deliberately does not model; none of them touches package state.

Adapter conventions: `flags` arguments are `long` (the AIDL `long flags`); `ParceledListSlice` results are the `Vec`s
returned; `userId` is already resolved; the `Intent`/`IntentFilter`/`ComponentName`/`IntentSender` wire types are
converted to `rbpm::intent::{Intent, IntentFilter, ComponentName}` / `IntentSenderId` (the adapter keeps the map
`IntentSenderId -> IIntentSender binder`); the `*Info` results are `rbpm::info::*` (field names mirror
`android.content.pm.*`). `getPackageInstaller()` returns the `IPackageInstaller` binder whose methods are below;
`openSession(id)` returns an `IPackageInstallerSession` binder bound to that id.

### `IPackageManager` (222 methods; transaction code = FIRST_CALL_TRANSACTION + index = the number shown)

| code | AIDL method | rbpm |
|---:|---|---|
| 1 | `checkPackageStartable` | `PackageManager::check_package_startable` |
| 2 | `isPackageAvailable` | `PackageManager::is_package_available` |
| 3 | `getPackageInfo` | `PackageManager::get_package_info` |
| 4 | `getPackageInfoVersioned` | `PackageManager::get_package_info_versioned` |
| 5 | `getPackageUid` | `PackageManager::get_package_uid` |
| 6 | `getPackageGids` | `PackageManager::get_package_gids` |
| 7 | `currentToCanonicalPackageNames` | `PackageManager::current_to_canonical_package_names` |
| 8 | `canonicalToCurrentPackageNames` | `PackageManager::canonical_to_current_package_names` |
| 9 | `getApplicationInfo` | `PackageManager::get_application_info` |
| 10 | `getTargetSdkVersion` | `PackageManager::get_target_sdk_version` |
| 11 | `getActivityInfo` | `PackageManager::get_activity_info` |
| 12 | `activitySupportsIntentAsUser` | `PackageManager::activity_supports_intent` |
| 13 | `getReceiverInfo` | `PackageManager::get_receiver_info` |
| 14 | `getServiceInfo` | `PackageManager::get_service_info` |
| 15 | `getProviderInfo` | `PackageManager::get_provider_info` |
| 16 | `isProtectedBroadcast` | `PackageManager::is_protected_broadcast` |
| 17 | `checkSignatures` | `PackageManager::check_signatures` |
| 18 | `checkUidSignatures` | `PackageManager::check_uid_signatures` |
| 19 | `getAllPackages` | `PackageManager::get_all_packages` |
| 20 | `getPackagesForUid` | `PackageManager::get_packages_for_uid` |
| 21 | `getNameForUid` | `PackageManager::get_name_for_uid` |
| 22 | `getNamesForUids` | `PackageManager::get_names_for_uids` |
| 23 | `getUidForSharedUser` | `PackageManager::get_uid_for_shared_user` |
| 24 | `getFlagsForUid` | `PackageManager::get_flags_for_uid` |
| 25 | `getPrivateFlagsForUid` | `PackageManager::get_private_flags_for_uid` |
| 26 | `isUidPrivileged` | `PackageManager::is_uid_privileged` |
| 27 | `resolveIntent` | `PackageManager::resolve_intent` |
| 28 | `findPersistentPreferredActivity` | `PackageManager::find_persistent_preferred_activity` |
| 29 | `canForwardTo` | cross-profile: return false (single user) |
| 30 | `queryIntentActivities` | `PackageManager::query_intent_activities` |
| 31 | `queryIntentActivityOptions` | `PackageManager::query_intent_activity_options` |
| 32 | `queryIntentReceivers` | `PackageManager::query_intent_receivers` |
| 33 | `resolveService` | `PackageManager::resolve_service` |
| 34 | `queryIntentServices` | `PackageManager::query_intent_services` |
| 35 | `queryIntentContentProviders` | `PackageManager::query_intent_content_providers` |
| 36 | `getInstalledPackages` | `PackageManager::get_installed_packages` |
| 37 | `getAppMetadataFd` | not supported |
| 38 | `getPackagesHoldingPermissions` | `PackageManager::get_packages_holding_permissions` |
| 39 | `getInstalledApplications` | `PackageManager::get_installed_applications` |
| 40 | `getPersistentApplications` | `PackageManager::get_persistent_applications` |
| 41 | `resolveContentProvider` | `PackageManager::resolve_content_provider` |
| 42 | `resolveContentProviderForUid` | `PackageManager::resolve_content_provider_for_uid` |
| 43 | `querySyncProviders` | adapter: fill from `query_content_providers(None, -1, 0, None)` keeping `is_syncable` |
| 44 | `queryContentProviders` | `PackageManager::query_content_providers` |
| 45 | `getInstrumentationInfoAsUser` | `PackageManager::get_instrumentation_info` |
| 46 | `queryInstrumentationAsUser` | `PackageManager::query_instrumentation` |
| 47 | `finishPackageInstall` | not used (no verifier) |
| 48 | `setInstallerPackageName` | `PackageManager::set_installer_package_name` |
| 49 | `relinquishUpdateOwnership` | not supported: SecurityException-free no-op |
| 50 | `setApplicationCategoryHint` | `PackageManager::set_application_category_hint` |
| 51 | `deletePackageAsUser` | `PackageManager::delete_package` |
| 52 | `deletePackageVersioned` | `PackageManager::delete_package` |
| 53 | `deleteExistingPackageAsUser` | `PackageManager::delete_existing_package` |
| 54 | `getInstallerPackageName` | `PackageManager::get_installer_package_name` |
| 55 | `getInstallSourceInfo` | `PackageManager::get_install_source_info` |
| 56 | `resetApplicationPreferences` | `PackageManager::reset_application_preferences` |
| 57 | `getLastChosenActivity` | not supported: return null |
| 58 | `setLastChosenActivity` | not supported: no-op |
| 59 | `addPreferredActivity` | `PackageManager::add_preferred_activity` |
| 60 | `replacePreferredActivity` | `PackageManager::replace_preferred_activity` |
| 61 | `clearPackagePreferredActivities` | `PackageManager::clear_package_preferred_activities` |
| 62 | `getPreferredActivities` | `PackageManager::get_preferred_activities` |
| 63 | `addPersistentPreferredActivity` | add_preferred_activity (persistent = true) |
| 64 | `clearPackagePersistentPreferredActivities` | `PackageManager::clear_package_persistent_preferred_activities` |
| 65 | `clearPersistentPreferredActivity` | use `clear_package_persistent_preferred_activities` (filter-granular removal not implemented) |
| 66 | `addCrossProfileIntentFilter` | cross-profile: no-op |
| 67 | `removeCrossProfileIntentFilter` | cross-profile: return false |
| 68 | `clearCrossProfileIntentFilters` | cross-profile: no-op |
| 69 | `setDistractingPackageRestrictionsAsUser` | not supported: return all names as failed |
| 70 | `setPackagesSuspendedAsUser` | `PackageManager::set_packages_suspended` |
| 71 | `getUnsuspendablePackagesForUser` | `PackageManager::get_unsuspendable_packages` |
| 72 | `isPackageSuspendedForUser` | `PackageManager::is_package_suspended_for_user` |
| 73 | `isPackageQuarantinedForUser` | return false |
| 74 | `isPackageStoppedForUser` | `PackageManager::is_package_stopped_for_user` |
| 75 | `getSuspendedPackageAppExtras` | not supported: return null |
| 76 | `getSuspendingPackage` | `PackageManager::get_suspending_package` |
| 77 | `getPreferredActivityBackup` | not supported |
| 78 | `restorePreferredActivities` | not supported |
| 79 | `getDefaultAppsBackup` | not supported |
| 80 | `restoreDefaultApps` | not supported |
| 81 | `getDomainVerificationBackup` | not supported |
| 82 | `restoreDomainVerification` | not supported |
| 83 | `getHomeActivities` | `PackageManager::get_home_activities` |
| 84 | `setHomeActivity` | `PackageManager::set_home_activity` |
| 85 | `overrideLabelAndIcon` | `PackageManager::override_label_and_icon` |
| 86 | `restoreLabelAndIcon` | `PackageManager::restore_label_and_icon` |
| 87 | `setComponentEnabledSetting` | `PackageManager::set_component_enabled_setting` |
| 88 | `setComponentEnabledSettings` | `PackageManager::set_component_enabled_settings` |
| 89 | `getComponentEnabledSetting` | `PackageManager::get_component_enabled_setting` |
| 90 | `setApplicationEnabledSetting` | `PackageManager::set_application_enabled_setting` |
| 91 | `getApplicationEnabledSetting` | `PackageManager::get_application_enabled_setting` |
| 92 | `logAppProcessStartIfNeeded` | ignore |
| 93 | `flushPackageRestrictionsAsUser` | no-op (every change is written immediately) |
| 94 | `setPackageStoppedState` | `PackageManager::set_package_stopped_state` |
| 95 | `freeStorageAndNotify` | host (storage): not in rbpm |
| 96 | `freeStorage` | host (storage): not in rbpm |
| 97 | `deleteApplicationCacheFiles` | `PackageManager::delete_application_cache_files` |
| 98 | `deleteApplicationCacheFilesAsUser` | `PackageManager::delete_application_cache_files` |
| 99 | `clearApplicationUserData` | `PackageManager::clear_application_user_data` |
| 100 | `clearApplicationProfileData` | host (installd): not in rbpm |
| 101 | `getPackageSizeInfo` | host (installd): not in rbpm |
| 102 | `getSystemSharedLibraryNames` | `PackageManager::get_system_shared_library_names` |
| 103 | `getSystemSharedLibraryNamesAndPaths` | `PackageManager::get_system_shared_library_names_and_paths` |
| 104 | `getSystemAvailableFeatures` | `PackageManager::get_system_available_features` |
| 105 | `hasSystemFeature` | `PackageManager::has_system_feature` |
| 106 | `getInitialNonStoppedSystemPackages` | (none: Rubisco starts no system package stopped) return [] |
| 107 | `enterSafeMode` | not supported |
| 108 | `isSafeMode` | `PackageManager::is_safe_mode` |
| 109 | `hasSystemUidErrors` | return false |
| 110 | `notifyPackageUse` | ignore (oneway) |
| 111 | `notifyDexLoad` | ignore (oneway) |
| 112 | `registerDexModule` | ignore (oneway) |
| 113 | `getMoveStatus` | not supported |
| 114 | `registerMoveCallback` | not supported |
| 115 | `unregisterMoveCallback` | not supported |
| 116 | `movePackage` | not supported (no adoptable storage) |
| 117 | `movePrimaryStorage` | not supported |
| 118 | `setInstallLocation` | `PackageManager::set_install_location` |
| 119 | `getInstallLocation` | `PackageManager::get_install_location` |
| 120 | `installExistingPackageAsUser` | `PackageManager::install_existing_package` |
| 121 | `verifyPendingInstall` | not supported (no verifier) |
| 122 | `extendVerificationTimeout` | not supported |
| 123 | `verifyIntentFilter` | not supported |
| 124 | `getIntentVerificationStatus` | `PackageManager::get_intent_verification_status` |
| 125 | `updateIntentVerificationStatus` | return false |
| 126 | `getIntentFilterVerifications` | return empty list |
| 127 | `getAllIntentFilters` | `PackageManager::get_all_intent_filters` |
| 128 | `getVerifierDeviceIdentity` | not supported |
| 129 | `isFirstBoot` | `PackageManager::is_first_boot` |
| 130 | `isDeviceUpgrading` | `PackageManager::is_device_upgrading` |
| 131 | `isStorageLow` | host: not in rbpm |
| 132 | `setApplicationHiddenSettingAsUser` | `PackageManager::set_application_hidden_setting` |
| 133 | `getApplicationHiddenSettingAsUser` | `PackageManager::get_application_hidden_setting` |
| 134 | `setSystemAppHiddenUntilInstalled` | `PackageManager::set_system_app_hidden_until_installed` |
| 135 | `setSystemAppInstallState` | install_existing_package / delete_existing_package (per `installed`) |
| 136 | `getPackageInstaller` | adapter: returns the IPackageInstaller binder (see below) |
| 137 | `setBlockUninstallForUser` | `PackageManager::set_block_uninstall` |
| 138 | `getBlockUninstallForUser` | `PackageManager::get_block_uninstall` |
| 139 | `getKeySetByAlias` | not supported (key sets) |
| 140 | `getSigningKeySet` | not supported |
| 141 | `isPackageSignedByKeySet` | not supported |
| 142 | `isPackageSignedByKeySetExactly` | not supported |
| 143 | `getPermissionControllerPackageName` | well_known_package("permission_controller") |
| 144 | `getSdkSandboxPackageName` | well_known_package("sdk_sandbox") |
| 145 | `getInstantApps` | `PackageManager::get_instant_apps` |
| 146 | `getInstantAppCookie` | not supported |
| 147 | `setInstantAppCookie` | not supported |
| 148 | `getInstantAppIcon` | not supported |
| 149 | `isInstantApp` | `PackageManager::is_instant_app` |
| 150 | `setRequiredForSystemUser` | not supported |
| 151 | `setUpdateAvailable` | `PackageManager::set_update_available` |
| 152 | `getServicesSystemSharedLibraryPackageName` | well_known_package("services_shared_library") |
| 153 | `getSharedSystemSharedLibraryPackageName` | well_known_package("shared_system_library") |
| 154 | `getChangedPackages` | `PackageManager::get_changed_packages` |
| 155 | `isPackageDeviceAdminOnAnyUser` | return false |
| 156 | `getInstallReason` | `PackageManager::get_install_reason` |
| 157 | `getSharedLibraries` | `PackageManager::get_shared_libraries` |
| 158 | `getDeclaredSharedLibraries` | `PackageManager::get_declared_shared_libraries` |
| 159 | `canRequestPackageInstalls` | `PackageManager::can_request_package_installs` |
| 160 | `deletePreloadsFileCache` | no-op |
| 161 | `getInstantAppResolverComponent` | return null |
| 162 | `getInstantAppResolverSettingsComponent` | return null |
| 163 | `getInstantAppInstallerComponent` | return null |
| 164 | `getInstantAppAndroidId` | not supported |
| 165 | `getArtManager` | adapter (ART) |
| 166 | `setHarmfulAppWarning` | `PackageManager::set_harmful_app_warning` |
| 167 | `getHarmfulAppWarning` | `PackageManager::get_harmful_app_warning` |
| 168 | `hasSigningCertificate` | `PackageManager::has_signing_certificate` |
| 169 | `hasUidSigningCertificate` | `PackageManager::has_uid_signing_certificate` |
| 170 | `getDefaultTextClassifierPackageName` | well_known_package("text_classifier") |
| 171 | `getSystemTextClassifierPackageName` | well_known_package("text_classifier") |
| 172 | `getAttentionServicePackageName` | well_known_package("attention") |
| 173 | `getRotationResolverPackageName` | well_known_package("rotation_resolver") |
| 174 | `getWellbeingPackageName` | well_known_package("wellbeing") |
| 175 | `getAppPredictionServicePackageName` | well_known_package("app_prediction") |
| 176 | `getSystemCaptionsServicePackageName` | well_known_package("system_captions") |
| 177 | `getSetupWizardPackageName` | well_known_package("setup_wizard") |
| 178 | `getIncidentReportApproverPackageName` | well_known_package("incident_report_approver") |
| 179 | `isPackageStateProtected` | `PackageManager::is_package_state_protected` |
| 180 | `sendDeviceCustomizationReadyBroadcast` | adapter: send via the activity manager |
| 181 | `getInstalledModules` | return empty list |
| 182 | `getModuleInfo` | return null |
| 183 | `getRuntimePermissionsVersion` | `PackageManager::get_runtime_permissions_version` |
| 184 | `setRuntimePermissionsVersion` | `PackageManager::set_runtime_permissions_version` |
| 185 | `notifyPackagesReplacedReceived` | ignore |
| 186 | `requestPackageChecksums` | not supported (checksums) |
| 187 | `getLaunchIntentSenderForPackage` | adapter: `get_launch_component` + the activity manager creates the IntentSender |
| 188 | `getAppOpPermissionPackages` | rbperm (permission manager) |
| 189 | `getPermissionGroupInfo` | rbperm (permission manager) |
| 190 | `addPermission` | rbperm (permission manager) |
| 191 | `addPermissionAsync` | rbperm (permission manager) |
| 192 | `removePermission` | rbperm (permission manager) |
| 193 | `checkPermission` | rbperm (permission manager) |
| 194 | `grantRuntimePermission` | rbperm (permission manager) |
| 195 | `checkUidPermission` | rbperm (permission manager) |
| 196 | `setMimeGroup` | not supported (mime groups) |
| 197 | `getSplashScreenTheme` | `PackageManager::get_splash_screen_theme` |
| 198 | `setSplashScreenTheme` | `PackageManager::set_splash_screen_theme` |
| 199 | `getUserMinAspectRatio` | `PackageManager::get_user_min_aspect_ratio` |
| 200 | `setUserMinAspectRatio` | `PackageManager::set_user_min_aspect_ratio` |
| 201 | `getMimeGroup` | return empty list |
| 202 | `isAutoRevokeWhitelisted` | rbperm |
| 203 | `makeProviderVisible` | `PackageManager::make_provider_visible` |
| 204 | `makeUidVisible` | `PackageManager::make_uid_visible` |
| 205 | `getHoldLockToken` | not supported (test only) |
| 206 | `holdLock` | not supported (test only) |
| 207 | `getPropertyAsUser` | not supported (manifest `<property>` is not in the model) |
| 208 | `queryProperty` | not supported (manifest `<property>`) |
| 209 | `setKeepUninstalledPackages` | `PackageManager::set_keep_uninstalled_packages` |
| 210 | `canPackageQuery` | `PackageManager::can_package_query` |
| 211 | `waitForHandler` | return true (the core has no handler) |
| 212 | `registerPackageMonitorCallback` | adapter: fan out `Broadcast`s of PACKAGE_* to the callbacks |
| 213 | `unregisterPackageMonitorCallback` | adapter |
| 214 | `getArchivedPackage` | not supported (archiving) |
| 215 | `getArchivedAppIcon` | not supported |
| 216 | `isAppArchivable` | return false |
| 217 | `getAppMetadataSource` | return 0 |
| 218 | `getDomainVerificationAgent` | return null |
| 219 | `setPageSizeAppCompatFlagsSettingsOverride` | not supported |
| 220 | `isPageSizeCompatEnabled` | return false |
| 221 | `getPageSizeCompatWarningMessage` | return null |
| 222 | `getAllApexDirectories` | return empty list |

### `IPackageInstaller` (34 methods; transaction code = FIRST_CALL_TRANSACTION + index = the number shown)

| code | AIDL method | rbpm |
|---:|---|---|
| 1 | `createSession` | `PackageManager::create_session` |
| 2 | `updateSessionAppIcon` | `PackageManager::update_session_app_icon` |
| 3 | `updateSessionAppLabel` | `PackageManager::update_session_app_label` |
| 4 | `abandonSession` | `PackageManager::abandon_session` |
| 5 | `openSession` | `PackageManager::open_session` |
| 6 | `getSessionInfo` | `PackageManager::get_session_info` |
| 7 | `getAllSessions` | `PackageManager::get_all_sessions` |
| 8 | `getMySessions` | `PackageManager::get_my_sessions` |
| 9 | `getStagedSessions` | return empty list (staged sessions unsupported) |
| 10 | `registerCallback` | adapter: keep the IPackageInstallerCallback list, deliver `Host::session_event` |
| 11 | `unregisterCallback` | adapter |
| 12 | `uninstall` | `PackageManager::uninstall` |
| 13 | `uninstallExistingPackage` | `PackageManager::uninstall_existing_package` |
| 14 | `installExistingPackage` | `PackageManager::installer_install_existing_package` |
| 15 | `setPermissionsResult` | `PackageManager::set_permissions_result` |
| 16 | `bypassNextStagedInstallerCheck` | ignore |
| 17 | `bypassNextAllowedApexUpdateCheck` | ignore |
| 18 | `disableVerificationForUid` | ignore |
| 19 | `setAllowUnlimitedSilentUpdates` | not supported |
| 20 | `setSilentUpdatesThrottleTime` | not supported (constant 30 s) |
| 21 | `checkInstallConstraints` | not supported |
| 22 | `waitForInstallConstraints` | not supported |
| 23 | `requestArchive` | not supported |
| 24 | `requestUnarchive` | not supported |
| 25 | `installPackageArchived` | not supported |
| 26 | `reportUnarchivalStatus` | not supported |
| 27 | `getDeveloperVerificationPolicy` | not supported (developer verification is a Play Protect feature) |
| 28 | `setDeveloperVerificationPolicy` | not supported |
| 29 | `getDeveloperVerificationServiceProvider` | return null |
| 30 | `getDeveloperVerificationPolicyDelegatePackage` | return null |
| 31 | `setDeveloperVerificationUserResponse` | not supported |
| 32 | `getDeveloperVerificationUserConfirmationInfo` | not supported |
| 33 | `addDeveloperVerificationExperiment` | not supported |
| 34 | `clearDeveloperVerificationExperiment` | not supported |

### `IPackageInstallerSession` (34 methods; transaction code = FIRST_CALL_TRANSACTION + index = the number shown)

| code | AIDL method | rbpm |
|---:|---|---|
| 1 | `setClientProgress` | `PackageManager::set_client_progress` |
| 2 | `addClientProgress` | `PackageManager::add_client_progress` |
| 3 | `getNames` | `PackageManager::get_session_names` |
| 4 | `openWrite` | open_write (adapter opens the returned path and returns the fd) |
| 5 | `openRead` | `PackageManager::open_read` |
| 6 | `write` | open_write + adapter copies the fd |
| 7 | `stageViaHardLink` | not supported |
| 8 | `setChecksums` | not supported |
| 9 | `requestChecksums` | not supported |
| 10 | `removeSplit` | `PackageManager::remove_split` |
| 11 | `close` | `PackageManager::close_session` |
| 12 | `commit` | `PackageManager::commit_session` |
| 13 | `transfer` | not supported |
| 14 | `abandon` | `PackageManager::abandon_session` |
| 15 | `seal` | `PackageManager::seal` |
| 16 | `fetchPackageNames` | return the session package name |
| 17 | `getDataLoaderParams` | not supported |
| 18 | `addFile` | not supported |
| 19 | `removeFile` | not supported |
| 20 | `isMultiPackage` | return false |
| 21 | `getChildSessionIds` | return [] |
| 22 | `addChildSessionId` | not supported |
| 23 | `removeChildSessionId` | not supported |
| 24 | `getParentSessionId` | return -1 |
| 25 | `isStaged` | return false |
| 26 | `getInstallFlags` | `get_session_info(...).install_flags` |
| 27 | `requestUserPreapproval` | not supported |
| 28 | `isApplicationEnabledSettingPersistent` | return false |
| 29 | `isRequestUpdateOwnership` | `install_flags & INSTALL_REQUEST_UPDATE_OWNERSHIP` |
| 30 | `getAppMetadataFd` | not supported |
| 31 | `openWriteAppMetadata` | not supported |
| 32 | `removeAppMetadata` | not supported |
| 33 | `setPreVerifiedDomains` | not supported |
| 34 | `getPreVerifiedDomains` | return null |

### `IPackageInstallerCallback` (server -> client)

| code | AIDL method | rbpm event |
|---:|---|---|
| 1 | `onSessionCreated` | `SessionEvent::Created` (`Host::session_event`) |
| 2 | `onSessionBadgingChanged` | `SessionEvent::BadgingChanged` (`Host::session_event`) |
| 3 | `onSessionActiveChanged` | `SessionEvent::ActiveChanged` (`Host::session_event`) |
| 4 | `onSessionProgressChanged` | `SessionEvent::ProgressChanged` (`Host::session_event`) |
| 5 | `onSessionFinished` | `SessionEvent::Finished` (`Host::session_event`) |

### Observers

`IPackageDeleteObserver2.onPackageDeleted(packageName, returnCode, msg)` and
`IPackageInstallObserver2.onPackageInstalled(basePackageName, returnCode, msg, extras)`: the core returns
`DeleteResult { code, message }` / `InstallResult { return_code, message, package_name, uid, is_update }`
from `delete_package` / `install_package`; the session/uninstall paths instead use `send_status`.
`IPackageDataObserver.onRemoveCompleted(packageName, succeeded)`: `clear_application_user_data` / `delete_application_cache_files` return the boolean.
`status.rs` has `install_status_to_public_status`, `install_status_to_string`, `delete_status_*` (the exact
`PackageManager.*StatusTo*` mappings) for the adapter's own callbacks.

## 7. What the adapter must do around the core

* **Identity**: build `Caller` from `Binder.getCallingUid()/Pid()`; for `Binder.clearCallingIdentity()` flows use `Caller::system()`.
* **Streaming**: `openWrite(name, offset, length)` -> `open_write` returns the staged path; the adapter opens it
  (create/truncate, `offset`), hands the fd back, and the client writes. `write(name, offset, length, fd)` copies into the same path.
  Nothing else is needed: `commit_session` lists the stage directory.
* **Status receivers**: map `IntentSender` -> `IntentSenderId` on `commit`/`uninstall`; implement `Host::send_status` as
  `IntentSender.sendIntent(fillIn)` (`EXTRA_STATUS` = `status`, `EXTRA_STATUS_MESSAGE` = `message`, ...).
* **User confirmation**: `Host::request_user_confirmation` -> the Rubisco shell UI; its answer calls
  `set_permissions_result` (install) / `confirm_uninstall` (uninstall) as the system.
* **Broadcasts**: `Host::broadcast` -> activity manager `broadcastIntent` with the data URI `package:<name>`; apply `registered_only`/`target_package`.
* **Process kill**: `Host::kill_app` -> activity manager `forceStopPackage`-style kill (without the `PACKAGE_RESTARTED` broadcast for `reason == "replace pkg"`).
* **Activity-manager interactions**: when an app starts/binds/calls another app's component, call
  `PackageManager::grant_implicit_access(recipient_uid, visible_uid, retain_on_update)` (`AppsFilter.grantImplicitAccess`);
  resolve activities to start with `query_intent_activities_internal(.., resolve_for_start = true)` / `resolve_intent_internal`
  (no visibility filtering; the exported check is the activity manager's), broadcasts with `query_intent_receivers_internal(.., for_send = true)`.
* **Timers**: `expire_sessions()` (3-day session expiry), nothing else is time driven.
* **Users**: `on_user_added(id)` when `UserManager` creates a user (system apps are installed for it, the rest is not).


## Follow-up: typed meta-data, extra info fields, dexopt request

- `Host::dexopt` receives `DexoptRequest { uid, target_sdk, .. }` with the real uid (app id allocated before dexopt) and the package targetSdk.
- Adapter conversions (`rbsvc-pm/src/convert.rs`): `MetaValue` -> Bundle `putString/putInt/putBoolean/putFloat` (resource refs are ints);
  ApplicationInfo/ActivityInfo/PackageInfo new fields mapped to the wire; `SessionParams`/`SessionInfo` originatingUri/referrerUri
  map both ways.
