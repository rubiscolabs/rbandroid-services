# Android 16 QPR2: package-manager wire layouts (`rbabi-pm`)

Spec of the parcelables of `IPackageManager`, `IPackageInstaller` and friends. Implementation: `crates/rbabi-pm`. Every layout is the
hand-written Java `writeToParcel` / constructor of `android16-qpr2-release`; paths are under
`android/src/frameworks_base/core/java/android/content/pm/` unless noted, line numbers from that checkout. Each type has golden-byte tests (hand
encoded from the lines cited) and round trips. Conventions (String8 vs String16, typed object markers, squashing, `Bundle`, `CharSequence`) are those of
`appinfo.md` section 0 and `intent.md`; the component infos (`ApplicationInfo`, `ActivityInfo`, `ServiceInfo`, `ProviderInfo`, `InstrumentationInfo`,
`ConfigurationInfo`, `FeatureInfo`, `VersionedPackage`, `SharedLibraryInfo`) and `IntentFilter`, `Intent`, `Uri`, `ComponentName`, `Bundle`, `PersistableBundle`,
`UserHandle`, `IntentSender` come from `rbabi-app` / `rbabi-intent` and are re-exported.

**No aconfig / `@FlaggedApi` branch exists in any `writeToParcel` or `Parcel` constructor of these classes** (checked in the source of every class below:
the `Flags.FLAG_*` uses in `PackageInfo`, `SigningInfo`, `PackageInstaller` are annotations on API methods; the fields are always on the wire). So no layout depends on a
release flag value and `tools/android/aconfig.py` was not needed; the value that matters is the field *content* (e.g. `mArchiveTimeMillis = 0`).

## 1. `ParceledListSlice` results and arguments (`slice`)

`ParceledListSlice<T>` is an AIDL forward declaration (a Java class): a result is `writeTypedObject(slice)`: int32 `1` + `BaseParceledListSlice.writeToParcel` (`BaseParceledListSlice.java:172-250`), or `0` for null:

```
int32 1 | int32 N | if N > 0: String16 element class name (Class.getName()) | N' x (int32 1, element.writeToParcel) | if N' < N: int32 0, strong binder (retriever)
```
Elements are written inline while `i < inlineCountLimit && dest.dataSize() < 64 KiB` (`IBinder.MAX_IPC_SIZE`); the rest is fetched by the client with `transact(FIRST_CALL_TRANSACTION, int i)` on the retriever
(reply: no-exception header, then `(int32 1, element)*`, a final `0` if elements remain). `rbabi_pm::slice::{write_slice, write_slice_limit, read_slice, write_null_slice}` build on `rbabi_intent::{ParceledListSlice, SliceRetriever}`;
`read_slice` follows the retriever. Class names (`rbabi_pm::util::classes`): `android.content.pm.PackageInfo`, `ResolveInfo`, `ApplicationInfo`, `ProviderInfo`, `InstrumentationInfo`, `FeatureInfo`, `SharedLibraryInfo`,
`PackageInstaller$SessionInfo`, `InstantAppInfo`, `android.content.IntentFilter`. Used by `getInstalledPackages`, `getInstalledApplications`, `getPersistentApplications`, `getPackagesHoldingPermissions`, `queryIntent*`,
`queryContentProviders`, `queryInstrumentationAsUser`, `getSystemAvailableFeatures`, `getAllIntentFilters`, `getSharedLibraries`, `getDeclaredSharedLibraries`, `getInstantApps`, `getAllSessions`, `getMySessions`, `getStagedSessions`.
Tests: inline golden, empty/null, a 7-element slice with limit 2 completed through the retriever, a 200-package slice crossing 64 KiB.

## 2. `PackageInfo` (`pkginfo`) - `PackageInfo.java:599-662` write, `:678-737` read

`Parcel.allowSquashing()` is on for the whole object: every component's `ApplicationInfo` equal to an earlier one is a back reference (`Parcel.maybeWriteSquashed`, Parcel.java:2995; marker = position after the marker minus
position of the first body). `rbabi-app`'s `SquashWriter` does this by value; the component writers (`squash`) repeat `ComponentInfo.java:234` / `ActivityInfo.java:2286` / `ServiceInfo.java:726` / `ProviderInfo.java:156` because `rbabi-app` only squashes inside `ProviderInfoList`.
Readers need nothing special (`ApplicationInfo::read` resolves back references).

| # | field | wire |
|---|---|---|
| 1 | packageName | String8 |
| 2 | splitNames | String8[] (null -1) |
| 3-4 | versionCode, versionCodeMajor | int32, int32 (`getLongVersionCode` = major << 32 \| uint(code)) |
| 5 | versionName | String8 |
| 6-7 | baseRevisionCode, splitRevisionCodes | int32, int[] (-1 null) |
| 8-9 | sharedUserId, sharedUserLabel | String8, int32 |
| 10 | applicationInfo | int32 `hasApp`; if non-zero `ApplicationInfo.writeToParcel` (squash marker + body) |
| 11-12 | firstInstallTime, lastUpdateTime | int64, int64 |
| 13 | gids | int[] |
| 14-19 | activities, receivers (`ActivityInfo`), services, providers, instrumentation, permissions | `writeTypedArray`: N (-1 null), each `1` + data |
| 20-21 | requestedPermissions, requestedPermissionsFlags | String8[], int[] |
| 22-26 | signatures (`Signature`), configPreferences, reqFeatures (`FeatureInfo`), featureGroups, attributions | typed arrays |
| 27-30 | installLocation, isStub, coreApp, requiredForAllUsers | int32 each (booleans as `0/1` ints) |
| 31-34 | restrictedAccountType, requiredAccountType, overlayTarget, overlayCategory | String8 |
| 35-36 | overlayPriority, mOverlayIsStatic | int32, boolean |
| 37-38 | compileSdkVersion, compileSdkVersionCodename | int32, String8 |
| 39 | signingInfo | int32 `hasSigningInfo`, `SigningInfo.writeToParcel` |
| 40-42 | isApex, isActiveApex, mArchiveTimeMillis | boolean, boolean, int64 |
| 43 | mApexPackageName | int32 has, String8 |
| 44 | mIsAppMetadataVerified | boolean |

Not on the wire: `targetOverlayableName`. An empty `PackageInfo` is 47 words (golden `empty_package_info_golden`); `small_package_info_golden` pins a populated one with String8s, arrays and a signature.
`Attribution` (`Attribution.java:102`, `:117`): String16 tag, int32 label. `FeatureGroupInfo` (`:48`): typed array of `FeatureInfo`.

## 3. `ResolveInfo` (`resolve`) - `ResolveInfo.java:478-512`, reader `:517`

```
int32 kind (1 ActivityInfo / 2 ServiceInfo / 3 ProviderInfo / 0 none) [+ the info's own writeToParcel: no marker, no class name, no squashing]
int32 hasFilter [+ IntentFilter.writeToParcel] | priority | preferredOrder | match | specificIndex | labelRes
CharSequence nonLocalizedLabel (TextUtils: int32 1 + String8) | icon | String8 resolvePackageName | targetUserId
int32 system | noResourceId | iconResourceId | handleAllWebDataURI | mAutoResolutionAllowed | isInstantAppAvailable
int32 userHandle (UserHandle.USER_CURRENT = -2 when the Java field is null)
```
`auxiliaryInfo` and `isDefault` do not travel. An `out List<ResolveInfo>` (`getHomeActivities`) is `writeTypedList` after the `ComponentName` result.

## 4. Signatures (`sign`)

* `Signature` (`Signature.java:285`): one `byte[]` (the DER certificate; flags of lineage nodes are not on the wire).
* `SigningDetails` (`SigningDetails.java:815`, ctor `:827`, `CREATOR` `:838`): `boolean isUnknown`; if unknown nothing else; else `writeTypedArray(mSignatures)`, int32 `mSignatureSchemeVersion`, `writeArraySet(mPublicKeys)`, `writeTypedArray(mPastSigningCertificates)`.
  `mPublicKeys` is an `ArraySet<PublicKey>` of `VAL_SERIALIZABLE` (21) values (Java object serialization of the key): this crate writes a null set (-1; `readArraySet` accepts it, nothing in the framework needs the keys: they are derived data, `SigningDetails.toSigningKeys`) and keeps what it reads opaquely (`SerializedValue`).
* `SigningInfo` (`SigningInfo.java:227`): its `SigningDetails` written directly (`hasMultipleSigners` etc. are derived).
* `InstallSourceInfo` (`InstallSourceInfo.java:71`, `:80`): String16 initiatingPackageName, `writeParcelable(SigningInfo)` (String16 `android.content.pm.SigningInfo` or null, then data), String16 originatingPackageName, String16 installingPackageName, String8 updateOwnerPackageName, int32 packageSource.

## 5. Permissions (`perm`)

* `PermissionInfo` (`PermissionInfo.java:765-778`, ctor `:820-842`): `PackageItemInfo`, int protectionLevel, int flags, String8 group, String8 backgroundPermission, int descriptionRes, int requestRes, CharSequence nonLocalizedDescription,
  `knownCerts` (`Parcelling.ForStringSet`: N / -1, String16 each), boolean requiresPurpose, int requiresPurposeTargetSdkVersion, `writeBundle(validPurposes)` (an empty bundle is `int32 0`; a non-empty one is kept as raw bundle bytes).
* `PermissionGroupInfo` (`PermissionGroupInfo.java:192`, `:214`): `PackageItemInfo`, int descriptionRes, requestRes, requestDetailResourceId, backgroundRequestResourceId, backgroundRequestDetailResourceId, CharSequence nonLocalizedDescription, int flags, priority.

## 6. Installer (`installer`)

* `PackageInstaller.SessionParams` (`PackageInstaller.java:4105-4149`, ctor `:3196-3240`): int mode, installFlags, installLocation, installReason, installScenario, int64 sizeBytes, String16 appPackageName, `writeParcelable(appIcon: Bitmap)`, String16 appLabel,
  `writeParcelable(originatingUri)`, int originatingUid, `writeParcelable(referrerUri)`, String16 abiOverride, String16 volumeUuid, `writeMap(mPermissionStates)` (N, then per entry `writeValue(String)` = int 0 + String16 and `writeValue(Integer)` = int 1 + int32,
  in `ArrayMap` order), `writeStringList(whitelistedRestrictedPermissions)`, int autoRevokePermissionsMode, String16 installerPackageName, boolean isMultiPackage, isStaged, forceQueryableOverride, int64 requiredInstalledVersionCode,
  `writeParcelable(DataLoaderParamsParcel)`, int rollbackDataPolicy, int64 rollbackLifetimeMillis, int rollbackImpactLevel, requireUserAction, packageSource, boolean applicationEnabledSettingPersistent, int developmentInstallFlags, unarchiveId,
  String16 dexoptCompilerFilter, boolean forceVerification, isAutoInstallDependenciesEnabled, `writePersistableBundle(extensionParams)`.
  `Uri` fields are `writeParcelable`: String16 `android.net.Uri$StringUri|$OpaqueUri|$HierarchicalUri` + `Uri.writeToParcel` (type id + String8). A non-null `Bitmap` icon or `DataLoaderParamsParcel` is refused on read (`BAD_TYPE`) and written as null.
  `new SessionParams(MODE_FULL_INSTALL)` is 38 words (golden), including `installFlags = INSTALL_ALL_WHITELIST_RESTRICTED_PERMISSIONS` (0x400000), `sizeBytes = -1`, `autoRevokePermissionsMode = 3`, `requiredInstalledVersionCode = -1`, `isAutoInstallDependenciesEnabled = true`.
* `PackageInstaller.SessionInfo` (`PackageInstaller.java:5023-5067`, ctor `:4367-4412`): int sessionId, userId, String16 installerPackageName, installerAttributionTag, resolvedBaseCodePath, float progress, int sealed, int active, int mode, installReason, installScenario,
  int64 sizeBytes, String16 appPackageName, `writeParcelable(appIcon)`, String16 appLabel (`toString()`), int installLocation, `writeParcelable(originatingUri)`, int originatingUid, `writeParcelable(referrerUri)`, `writeStringArray(grantedRuntimePermissions)`,
  `writeStringList(whitelistedRestrictedPermissions)`, int autoRevokePermissionsMode, installFlags, boolean isMultiPackage, isStaged, forceQueryable, int parentSessionId, `int[] childSessionIds`, boolean isSessionApplied, isSessionReady, isSessionFailed, int mSessionErrorCode,
  String16 mSessionErrorMessage, boolean isCommitted, isPreapprovalRequested, int rollbackDataPolicy, int64 rollbackLifetimeMillis, int rollbackImpactLevel, int64 createdMillis, int requireUserAction, installerUid, packageSource, boolean applicationEnabledSettingPersistent,
  int pendingUserActionReason, boolean isAutoInstallingDependenciesEnabled.
* Status extras (the `IntentSender` result, `PackageInstallerSession.java:6644-6720`, `PackageInstallerService.java:2250-2310`; keys in `rbsvc_pm::sender`): `EXTRA_STATUS`, `EXTRA_STATUS_MESSAGE`, `EXTRA_PACKAGE_NAME`, `EXTRA_SESSION_ID`, `EXTRA_LEGACY_STATUS`, `EXTRA_OTHER_PACKAGE_NAME`, `EXTRA_PRE_APPROVAL`, `Intent.EXTRA_INTENT`.

## 7. Small classes (`misc`)

| class | source | wire |
|---|---|---|
| `ChangedPackages` | `ChangedPackages.java:55`, `:44` | int sequenceNumber, `writeStringList(packageNames)` |
| `ModuleInfo` | `ModuleInfo.java:177`, `:186` | CharSequence name, String16 packageName, boolean hidden, String16 apexModuleName, `writeStringList(apkInApexPackageNames)` |
| `InstantAppInfo` | `InstantAppInfo.java:131`, `:142` | String16 packageName, CharSequence label, `writeStringArray` requested, `writeStringArray` granted, `writeParcelable(ApplicationInfo)` |
| `PackageManager.Property` | `PackageManager.java:343-620` (`writeToParcel` `:528`) | String16 name, int type (1 bool, 2 float, 3 int, 4 resource, 5 string), String16 packageName, String16 className, then the value of that type |
| `PackageManager.ComponentEnabledSetting` | `PackageManager.java:618-790` (`:749`) | `writeByte(flg)` (an int32: 1 package, 2 component), [String16 package], [typed `ComponentName`], int state, int flags |
| `KeySet` | `KeySet.java:99`, `:90` | one strong binder |
| `PackageStats` | `PackageStats.java:236`, `:109` | String16 packageName, int userHandle, 14 x int64 (code, data, cache, apk, lib, dm, dexopt, curProf, refProf, externalCode, externalData, externalCache, externalMedia, externalObb) |
| `LauncherActivityInfoInternal` | `LauncherActivityInfoInternal.java:89`, `:55` | typed `ActivityInfo`, typed `IncrementalStatesInfo`, typed `UserHandle`, boolean supportsMultiInstance |
| `IncrementalStatesInfo` | `IncrementalStatesInfo.java:62`, `:38` | boolean isLoading, float progress, int64 loadingCompletedTime |
| `SuspendDialogInfo` | `SuspendDialogInfo.java:340`, `:351` | int iconResId, int titleResId, String16 title, int dialogMessageResId, String16 dialogMessage, int neutralButtonTextResId, String16 neutralButtonText, int neutralButtonAction |
| `VerifierDeviceIdentity` | `VerifierDeviceIdentity.java:230`, `:236` | int64 |

Not implemented: `ArchivedPackageParcel` (archiving is off), `IntentFilterVerificationInfo`, `PackageInfoLite`, `InstantAppResolveInfo`, `Checksum`s, `DataLoaderParamsParcel` (the generated one exists in `rbifaces`).

## 8. UNVERIFIED

1. No capture from a real Java client or server: layouts are from the source; the squash back references of `PackageInfo` are tested against `rbabi-app`'s reader (our own writer), Java squashes by object identity and we by value (equal result for a reader).
2. `SigningDetails.mPublicKeys` is written as null (section 4); a Java-written set round-trips opaquely.
3. `SessionParams`/`SessionInfo` `Bitmap` icons and `DataLoaderParamsParcel` are not decodable (their layouts hold ashmem blobs / an AIDL structure we do not carry).
4. `PermissionInfo.validPurposes` non-empty (`ValidPurposeInfo` entries) is kept as the raw bundle, not decoded.
5. The `ArrayMap` order of `mPermissionStates` is by `String.hashCode()` (the writer sorts; readers accept any order).
6. `CharSequence` fields (`nonLocalizedLabel`, `ModuleInfo.name`, ...) accept only the plain (non-`Spanned`) form, like the rest of `rbabi-app`.
