# rbpm

Functional core of Android 16 QPR2's `PackageManagerService` for Rubisco's `system_server` replacement. No Android
code, no binder, no threads, no clock, no file system: the world is reached through `Host` (effects and facts),
`PackageSource` (APK parsing; production: `apk::RbapkSource` over `crates/rbapk`) and `Store` (`packages.json`,
`packages.list`, `sessions.json`, `package_cache.json`; `FileStore` / `MemStore`). The adapter-facing spec (Host
effects, every `IPackageManager` / `IPackageInstaller` / `IPackageInstallerSession` method with its transaction code and
the rbpm entry point) is the old design note `docs/core/rbpm.md` (removed from the tree, in git history). Dependencies: `rbapk` only (JSON is hand written, `json.rs`).

Design choice (CORE_DESIGN item 4): effects are **method calls on `Host`**, not a returned `Vec<Effect>`. An install is a
transaction whose later steps depend on the result of earlier effects (rename, native-library extraction, dexopt can
fail and must abort/roll back before the database is touched), which a precomputed effect list cannot express.
`testing::RecordingHost` records every call as an `Effect` and injects failures, so tests assert on the recorded list.

## Modules (named after the Android class they port)

| module | ports |
|---|---|
| `settings` | `Settings`, `PackageSetting`, `SharedUserSetting`, `PackageUserStateImpl`, `AppIdSettingMap`, JSON persistence, `packages.list` |
| `install` | `InstallPackageHelper.preparePackageLI`, `PackageManagerServiceUtils.verifySignatures/checkDowngrade/canJoinSharedUserId`, `ReconcilePackageUtils`, `ScanPackageUtils` (commit), `installExistingPackageAsUser` |
| `installer` | `PackageInstallerService` / `PackageInstallerSession` (sessions, commit, status, user action, progress, expiry, uninstall through the installer) |
| `delete` | `DeletePackageHelper`, `RemovePackageHelper`, `clearApplicationUserData` |
| `scan` | `InitAppsHelper`, `ScanPartition`, parsed-package cache, updated-system-app reconciliation |
| `query`, `infogen` | `ComputerEngine`, `PackageInfoUtils`, `PackageUserStateUtils` (flag semantics), enabled/hidden/suspended/stopped state |
| `resolve` | `ComponentResolver`, `IntentResolver`, `ResolveIntentHelper`, `PreferredActivityHelper`, home/browser defaults |
| `filter` | `AppsFilterImpl` / `AppsFilterBase` / `AppsFilterUtils` (package visibility) |
| `intent`, `signing`, `model`, `info`, `status`, `consts`, `misc` | `IntentFilter`/`PatternMatcher`/`Uri`, `SigningDetails`, `ParsedPackage`, `*Info`, `PackageManager.*StatusTo*`, constants, small APIs |

## API summary

`PackageManager::new(cfg, host, source, store)` -> `boot(&partitions)` -> serve. Mutations return codes/`Result<_, PmError>`
exactly like the AIDL (`install_package(&InstallParams) -> InstallResult`, `delete_package(..) -> DeleteResult`,
`create_session/open_write/commit_session/abandon_session/...`). Queries take `(Caller, ..., flags: i64, user_id)` and apply
visibility filtering: `get_package_info`, `get_application_info`, `get_{activity,receiver,service,provider}_info`,
`get_installed_{packages,applications}` (ordered like `ArrayMap` by `String.hashCode()`), `query_intent_{activities,
services,receivers,content_providers}`, `query_intent_activity_options`, `resolve_intent`, `resolve_service`,
`resolve_content_provider`, `get_home_activities`, `check_signatures`, `get_package_uid/gids`, `get_packages_for_uid`, ...

## Typed fields and dexopt request (follow-up)

- `DexoptRequest` now carries the real `uid` (`make_uid(target_user, app_id)`, the app id allocated/peeked before dexopt, also for new
  packages) and `target_sdk`.
- `MetaData.value` is a `MetaValue` (`Str`/`Int`/`Bool`/`Float`; `android:resource` is an `Int` resource id), so
  `metaData.getBoolean(..)` works. New info fields: ApplicationInfo `classLoaderName`/`splitDependencies`/..., ActivityInfo
  `windowLayout`/`persistableMode`/aspect ratios/`resizeMode`/..., PackageInfo `configPreferences`/`featureGroups`/`attributions`;
  `SessionParams`/`SessionInfo` `originatingUri`/`referrerUri`. Tests: `tests/fields.rs` (6) plus
  `dexopt_gets_the_real_uid_and_target_sdk_even_for_new_packages`.

## Tests (226 + 1)

`cargo test -p rbpm`. Unit (23: JSON, filters/URI/glob/MIME matching, SigningDetails lineage, app-id allocation, Java string
hash, status tables) plus scenario tests per area:

* `tests/install.rs` (42): first uid and stopped state, random code dirs, effect order, all-users vs one user, `OLDER_SDK`,
  deprecated target SDK / bypass / test-only, unsigned, bad name, `ALREADY_EXISTS`, ABI selection (64/32-bit, multiarch,
  override, `NO_MATCHING_ABIS`), native-lib extraction, dexopt/rename/extract failures and rollback, missing shared library
  (builtin / provided / optional), static libraries (synthetic names, hidden from non-users, not updatable), permission
  redeclaration (other signer, same signer, platform permission), shared user (join, signature mismatch, release,
  `sharedUserMaxSdkVersion`, `UID_CHANGED`), update signature matrix (same, other, lineage rotation, missing
  `INSTALLED_DATA`/`ROLLBACK` capability, multi-signer), downgrade rules (debuggable, debug build, request flags, revision
  codes, system floor), required installed version, persistent apps, permission-model downgrade, update broadcast order and
  kept state, `DONT_KILL_APP`, split APK consistency (config/feature splits, versions, signers, cycles, required splits,
  split revision downgrade), permission grants, install source, `<original-package>` rename, `installExistingPackage`,
  conflicting provider authorities.
* `tests/uninstall.rs` (12): full removal and broadcasts, uid not reused until reboot, `KEEP_DATA` (+reinstall, reboot),
  per-user removal, `ALL_USERS`, unknown/wrong version/blocked/permission, library in use, system apps (only per user with
  `DELETE_SYSTEM_APP`), reverting an updated system app, clear data/cache, keep-uninstalled list, preferred activities cleanup.
* `tests/boot.rs` (20): well-known shared uids, partition flags (priv-app, vendor, product, system_ext, odm), fixed uid for
  `android.uid.system`, rescan after reboot, parsed-package cache (hit, invalidated by file change, dropped by OTA, pruned),
  vanished system/data packages, updated system apps across reboot / OTA / foreign signer / removed from image, invalid
  packages, staging cleanup (orphan vs live session), first-boot and OTA dexopt, `scan_partition`, `packages.list`, settings
  persistence, corrupt settings.
* `tests/visibility.rs` (20): the full `AppsFilter` matrix (default blind, legacy targets, `QUERY_ALL_PACKAGES`, `<queries>`
  package/intent (wildcards, protected broadcasts, exported only)/provider, shared uid, force-queryable (manifest, config,
  platform-signed, system-only), installer/initiator, implicit grants (retained vs not, on update), `makeUidVisible`,
  uses-library, uses-permission, order independence) and its use in every query kind.
* `tests/resolution.rs` (24): ordering (priority, preferred order, default, match, system, package), `MATCH_DEFAULT_ONLY`,
  once per component, empty intent, chooser/ambiguity, preferred activities (set equality, persistence, clearing), default
  browser (role, setting), explicit components, disabled components/apps (`MATCH_DISABLED_*`, until-used), system-only/safe
  mode/stopped filtering, direct boot, MIME and scheme matching, `GET_RESOLVED_FILTER`, activity options, services/
  receivers/providers, multiple authorities, home activity (shell package, role holder), launch component.
* `tests/flags.rs` (29): `GET_*`/`MATCH_*` tables for package/application/component info, meta data, permissions (granted
  marking), signatures vs signing certificates (lineage reports the oldest), gids, disabled components, system-only/factory-only,
  hidden/suspended/stopped (+ first-launch broadcast), any-user/uninstalled, `ArrayMap` hash order, application info fields,
  label/icon overrides, the enabled-setting API and its `PACKAGE_CHANGED` broadcasts, uid/name queries, `checkSignatures`
  matrix, shared libraries, changed packages, instrumentation, persistent apps, provider queries, protected broadcasts.
* `tests/sessions.rs` (28): silent vs confirmed installs, rejected confirmation, forced prompts, shell/system sessions, installer
  ownership, flag masking, invalid params, ownership checks, write/progress rules, active state, status-code mapping, commit
  validation, abandon, inherit-existing (add/remove split, signer check), silent-update policy (+ throttle), update/self-update
  permissions, listings, limits, expiry, uninstall through the installer (direct, confirm, decline), install-existing, labels,
  persistence across reboot.
* `tests/misc.rs` (10), `tests/properties.rs` (8: random install/uninstall/enable/reboot sequences with database invariants
  and reboot equivalence, parser fuzzing, pattern/filter/lineage algebra, JSON round trips), `tests/real_apks.rs` (4:
  `rubisco-os/rbandroid/*/out/*.apk` parsed, installed end to end with the real parser, and a sample of `android/rootfs`
  booted with `RbapkSource`; skipped cleanly if the files are absent).

## Deliberately different

* **Single user model**: users are plumbed everywhere (`user_id` arguments, per-user state, `USER_ALL`), `Config::users` defaults to
  `[0]`; no profiles, no cross-profile resolution (`canForwardTo`, cross-profile filters are no-ops), no user restrictions.
* **Synchronous**: Android verifies and installs on handler threads; `commit_session` runs the whole install and delivers
  status/callbacks before it returns (same order of events). No verifiers, no `PackageVerificationState`.
* **Dexopt before commit**: Android commits the package and rolls back on `INSTALL_FAILED_DEXOPT`; here the files are placed
  and optimised first, so a dexopt failure leaves no trace in the database.
* **Not supported (raise the same `IllegalArgumentException` as `createSession` for unsupported configs or return the default)**:
  multi-package, staged and APEX sessions, data loaders/incremental, pre-approval, archiving/unarchiving, instant apps (no
  instant-app branches in the filter or resolver), adoptable storage/`movePackage`, key sets and upgrade-keysets, domain
  verification, mime groups, manifest `<property>`, app checksums, dynamic code logging, `IArtManager`.
* **Install location**: always internal.
* **Visibility**: `AppsFilterImpl` is evaluated on demand (memoised per (caller uid, target app id, user), cleared on any
  package change) instead of the incremental matrices, so the *result* is identical but there is no overlay-actor rule
  (`OverlayReferenceMapper`) and no SDK-sandbox rule.
* **Preferred activities**: `PreferredActivityHelper` is reduced to "a saved filter matches the intent, the candidate set equals
  the saved set, the chosen component is among them and has the saved match"; no persistent-preferred-activity resolver
  intents, no `getLastChosenActivity`, no domain-approval preference.
* **Default browser**: the `BROWSER` role holder (via `RoleSource`), else a stored setting; applied only when the query is a web
  intent and the browser is among ambiguous candidates (Android routes this through domain verification).
* **Resolution index**: filters are matched in registration order (package name order, then manifest order) instead of through
  the action/type/scheme index buckets. Same set and, after the stable priority sort, the same order, except that
  `IntentResolver`'s bucket order can reorder otherwise fully tied results (same priority, default, match, system flag *and*
  package) between components of one package. An intent with no action, type or scheme resolves to nothing (as with the index).
* **`SaferIntentUtils`** (null-action blocking and explicit-intent filter enforcement for apps targeting 34+) is not applied;
  `FLAG_EXCLUDE_STOPPED_PACKAGES` is.
* **Partial `PackageSetting.scannedAsStoppedSystemApp`**: system apps are never stopped.
* **`SigningDetails.mergeLineageWith`** (shared-user signature merge) keeps the descendant lineage without merging capability
  flags; `Signature.areEffectiveMatch`/compat-signature recovery (`matchSignaturesCompat/Recover`) are not implemented.
* **`getPackagesHoldingPermissions`** uses "requests it in the manifest and the host reports it granted"; permission state is rbperm's.
* **Advanced path patterns** (`PATTERN_ADVANCED_GLOB`) use a backtracking matcher with a step budget (Android uses a
  no-backtracking evaluator): accepts a slightly larger language for patterns where Android's greedy evaluator gives up.
* **Aconfig flags**: `min_target_sdk_24` on (min target SDK 24); `relative_reference_intent_filters` (URI relative filter
  groups) not implemented (off); `sdk_dependency_installer`, `archiving`, `verification_service`, `rollback_lifetime` not
  implemented.

## UNVERIFIED

* `can_join_shared_user` / `verifySignatures` were ported from the source but not exercised with real rotated-lineage APKs.
* `RbapkSource` with `skip_verify` still verifies: `rbapk` has no certificates-only entry point (Android uses
  `unsafeGetCertsWithoutVerification` for system partitions). A debug-build scan of the whole system image is therefore slow
  (hashing every APK); ask `rbapk` for `signatures_unverified(&Apk)` or run release builds.
* `uses-permission` filtering by `maxSdkVersion` uses SDK 36 inside `RbapkSource` (the adapter could pass `Config::sdk_int`).
* Whether Android clears user data when reverting a system update without `DELETE_KEEP_DATA` (implemented: yes; derived from
  the flow, not from a test).
* `ABI` selection for system apps (`PackageAbiHelperImpl` special cases: 32-bit only system partitions, `lib64` split dirs) is
  simplified to "first device ABI present in the APK".
* `USER_ACTION_*` computation covers `INSTALL_PACKAGES`, `INSTALL_PACKAGE_UPDATES`, `INSTALL_SELF_UPDATES`,
  `UPDATE_PACKAGES_WITHOUT_USER_ACTION` + throttle, `INSTALL_FORCE_PERMISSION_PROMPT`; device-owner/emergency installer and
  update-ownership branches are not implemented.
* Boot scan does not run the provider-authority / permission conflict checks (they are install-time only here).
* `INSTALL_FAILED_SHARED_LIBRARY_BAD_CERTIFICATE_DIGEST` (static library certificate digests) and
  `INSTALL_FAILED_MISSING_FEATURE` are not enforced (the latter is not enforced by Android's install path either).
* Native libraries: `extractNativeLibs=false` with compressed/unaligned libraries is not rejected (Android rejects at install).
* `get_changed_packages` keeps the last 1000 changes; `ChangedPackagesTracker`'s exact eviction is not modelled.
