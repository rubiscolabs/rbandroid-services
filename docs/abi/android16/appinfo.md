# Android 16 QPR2: app-process wire layouts (`rbabi-app`)

Spec for what system_server tells a freshly started app process (`IApplicationThread.bindApplication`)
and for the parcelables in it: `Configuration`, `CompatibilityInfo`, `ApplicationInfo`, the component infos.
Implementation: `crates/rbabi-app` (`configuration.rs`, `appinfo.rs`, `components.rs`, `bindapp.rs`, `util.rs`).
Every layout is the hand-written Java `writeToParcel` of `android16-qpr2-release`; paths are under
`android/src/frameworks_base/`, `core/java/` unless noted. Companion: `zygote.md`.

## 0. Conventions (read before the tables)

| Java call | Wire | Rust (`util.rs`) |
|---|---|---|
| `writeInt/Float` | 4 bytes LE | `write_i32/f32` |
| `writeBoolean` / `readBoolean` | int32 (`!= 0` on read) | `write_bool` |
| `writeLong` | 8 bytes LE | `write_i64` |
| `writeString` (`String16`) | int32 length in UTF-16 units (-1 null), units, NUL, pad to 4 | `write_string16` |
| **`writeString8`** (`Parcel.java:1325`) | int32 length in **UTF-8 bytes** (-1 null), bytes, NUL, pad to 4 | `ParcelExt::write_string8` |
| `writeString8Array` (`:2050`) | int32 N (-1 null), N x String8 | `write_string8_array` |
| `writeStringList` (`:2373`) | int32 N (-1 null), N x **String16** | `write_string16_list` |
| `writeTypedObject` | int32 0 (null) / int32 1 + `writeToParcel` | `rbbinder::parcelable::write_typed_object` |
| `writeTypedList` / `writeTypedArray` (`:2348`, `:2474`) | int32 N (-1 null), N x typed object | `write_typed_list` |
| `writeParcelable` (`:2875`) | String16 class name (null parcelable = null string) + `writeToParcel` | `util::write_parcelable` |
| `writeValue(Parcelable)` (`:2645`, `:5153`) | int32 `VAL_PARCELABLE`(4), int32 byte length, String16 class name, data | `util::write_value_parcelable` |
| `writeSparseArray` (`:1652`) | int32 N (-1 null), N x (int32 key, `writeValue`) | `appinfo::write_sparse_int_arrays` |
| `writeBundle` (`:1568`) | int32 -1 (null) or `Bundle.writeToParcel` | `RawBundle::write_nullable` |
| `ParcelFileDescriptor.writeToParcel` (`ParcelFileDescriptor.java:1124`) | int32 hasCommChannel, fd object, [comm fd object] | `components::ParcelFd` |
| `SharedMemory.writeToParcel` (`os/SharedMemory.java:292`) | one fd object | `bindapp::SharedMemory` |

* The ApplicationInfo family uses **String8** everywhere (not String16). Mixing them up shifts the stream.
* `TextUtils.writeToParcel(CharSequence)` (`text/TextUtils.java:804`): a plain string is int32 `1` + String8; a `Spanned`
  is int32 `0` + String8 + span records. Only the plain form is implemented (a `Spanned` yields `BAD_VALUE`).
* A `Bundle` (`BaseBundle.java:1853-1897` write, `:1904-1960` read; confirmed by `rbabi-intent/src/bundle.rs`): empty = int32 `0`;
  else int32 `length`, int32 magic (`0x4C444E42` 'BNDL' / `0x4C444E44` 'BNDN'), `length` bytes of body, int32 `mHasIntent`
  (Android 16: not written for the empty case). `length` excludes the magic. `RawBundle` carries the exact bytes.
  **Binder/fd entries inside a bundle are not carried** (they sit in the parcel's object table); none appear in the bundles
  system_server sends here (metaData, coreSettings, instrumentation args).
* `Parcel.writeString`/`readString` = String16; `readByte()` = `readInt() & 0xff` (see CameraCompatibilityInfo).
* **Squashing** (`Parcel.java:2995` `maybeWriteSquashed`, `:3045` `readSquashed`). `ApplicationInfo.writeToParcel` begins
  (`ApplicationInfo.java:2158`) with an int32 marker: `0` = "full body follows" (always, unless the enclosing parcelable
  called `Parcel.allowSquashing()`); non-zero = back reference: `marker = pos_of_this_marker + 4 - pos_of_first_body`, i.e. the
  first object's body began `marker` bytes before the cursor after reading this marker. Only `ProviderInfoList` turns
  squashing on (`content/pm/ProviderInfoList.java:51`). `ApplicationInfo::read` resolves back references by re-parsing the earlier
  body (and requires the int32 before it to be 0); `ProviderInfoList` writes them like Java (`SquashWriter`);
  `ProviderInfoList::write_unsquashed` repeats the body each time (also valid).
* **No aconfig/`@FlaggedApi` branch exists in any parcel method below.** Flagged fields (`PackageItemInfo.isArchived`,
  `ActivityInfo` handle-all-config-changes, `ApplicationInfo` audio-capture/conscrypt/sdk-lib flags) are always written and read; the
  value that matters is the *content* (e.g. `isArchived=false`), not the layout. Layout therefore does not depend on release flag
  values.

## 1. Configuration and friends (`configuration.rs`)

### `android.content.res.Configuration` (`content/res/Configuration.java:2106-2141`; reader `:2143-2188`)

| # | field | wire |
|---|---|---|
| 1 | fontScale | float |
| 2-3 | mcc, mnc | int32 |
| 4 | `mLocaleList` | `writeTypedObject`: int32 1 + `LocaleList` = **String8** of language tags (`os/LocaleList.java:143`, `forLanguageTags(readString8())` at `:280`); empty list = String8 `""` |
| 5 | userSetLocale | int32 (`readInt() == 1`, **not** `!= 0`) |
| 6-11 | touchscreen, keyboard, keyboardHidden, hardKeyboardHidden, navigation, navigationHidden | int32 |
| 12-15 | orientation, screenLayout, colorMode, uiMode | int32 |
| 16-18 | screenWidthDp, screenHeightDp, smallestScreenWidthDp | int32 |
| 19 | densityDpi | int32 |
| 20-22 | compatScreenWidthDp, compatScreenHeightDp, compatSmallestScreenWidthDp | int32 |
| 23 | `windowConfiguration` | `WindowConfiguration.writeToParcel` (inline, no marker) |
| 24-25 | assetsSeq, seq | int32 |
| 26 | fontWeightAdjustment | int32 (`Integer.MAX_VALUE` = undefined) |
| 27 | `mGrammaticalGender` | int32 (-1 undefined; 0 not specified, 1 neutral, 2 feminine, 3 masculine) |

`locale` is not on the wire (Java derives `locale = list.get(0)` on read, `fixUpLocaleList()` before write); the list is the only
locale state. A null list marker is malformed (Java NPEs). Defaults: `setToDefaults` (`:1590-1614`). A default `Configuration`
is exactly 42 words (golden test `unset_configuration_golden_bytes`).

### `android.app.WindowConfiguration` (`app/WindowConfiguration.java:239-260`)
`mBounds` (Rect: 4 int32 left, top, right, bottom), `mAppBounds` (typed object: int32 0 or 1 + Rect), `mMaxBounds` (Rect),
`mWindowingMode`, `mActivityType`, `mAlwaysOnTop`, `mRotation`, `mDisplayRotation` (int32 each). Constants: windowing mode
undefined 0 / fullscreen 1 / pinned 2 / freeform 5 / multi-window 6 (`:113-122`); activity type undefined 0 / standard 1 / home 2 /
recents 3 / assistant 4 / dream 5 (`:141-151`); alwaysOnTop undefined 0 / on 1 / off 2 (`:171-175`); rotation undefined -1 (`:106`).

### `android.util.MergedConfiguration` (`util/MergedConfiguration.java:57-67`)
Three `Configuration.writeToParcel` in a row: global, override, merged. No markers.

### `android.content.res.CompatibilityInfo` (`content/res/CompatibilityInfo.java:951-960`; reader `:976-985`)
int32 `mCompatibilityFlags` (SCALING_REQUIRED 1, ALWAYS_NEEDS_COMPAT 2, NEVER_NEEDS_COMPAT 4, NEEDS_SCREEN_COMPAT 8,
NEEDS_COMPAT_RES 16, HAS_OVERRIDE_SCALING 32; `:77-108`), int32 applicationDensity, float applicationScale,
applicationInvertedScale, applicationDensityScale, applicationDensityInvertedScale, `writeTypedObject(cameraCompatibilityInfo)`,
`writeIntArray(overrideDensityDisplayIds)` (int32 -1 = null).
`CameraCompatibilityInfo` (`content/res/CameraCompatibilityInfo.java:203`): int32 rotateAndCropRotation, bool, bool, int32
displayRotationSandbox, bool. `cameraCompatibilityInfo` must never be null (the app NPEs in `isCameraCompatModeActive`); its Java default is `Builder().build()` = {-1, false, false, -1, **true**} (`CameraCompatibilityInfo.java:112-117`; `CameraCompatibilityInfo::default()`). The no-compat default (`DEFAULT_COMPATIBILITY_INFO`, ctor `:366`, `:374`) is flags `4`, density = the
device density, scale 1, `applicationDensityScale = DENSITY_DEVICE_STABLE / density`: `CompatibilityInfo::default_info`.
For a modern app the real value comes from `CompatibilityInfo(appInfo, screenLayout, sw, forceCompat, ...)` (`:165-360`); that
constructor is not ported (only the default).

### Deriving the size dependent fields (`derive_screen`, `Configuration::for_display`, `Configuration::phone`)
Port of `DisplayContent.computeScreenAppConfiguration` / `computeSizeRanges` (`services/core/java/com/android/server/wm/DisplayContent.java:2536-2547, 2649-2735`),
`WindowContainer.computeScreenLayout` (`WindowContainer.java:1698`), `Configuration.resetScreenLayout`/`reduceScreenLayout`
(`Configuration.java:421-482`) and `CompatibilityInfo.computeCompatibleScaling` (`:806`), all in `f32` like Java. With
`density = dpi * (1/160)`:

* `screenWidthDp = (int)(w/density + 0.5f)`, `screenHeightDp` likewise; `orientation = widthDp <= heightDp ? PORTRAIT : LANDSCAPE`;
* `screenLayout = reduceScreenLayout(LONG_YES|SIZE_XLARGE, max(wdp,hdp), min(wdp,hdp))` (size small < 470 long; xlarge >= 960x720;
  large >= 640x480; else normal; COMPAT_NEEDED if short > 321 or long > 570; LONG_YES if long*3/5 >= short-1), then the policy bits
  `ROUND_NO` (DisplayContent `:2562`) and `LAYOUTDIR_LTR` (set by `Configuration.setLayoutDirection(locale)` when the global config
  is updated);
* `smallestScreenWidthDp = (int)(min(w,h)/density + 0.5f)` (no decor insets);
* `compatScreenWidthDp/HeightDp = (int)(dp / 1.0f)` (compat scale 1);
* `compatSmallestScreenWidthDp`: min over both orientations of `(int)(((w / scale)/density) + .5f)` with `scale = computeCompatibleScaling`
  (short side `320*density`, aspect capped at 854/480).

Reference phone, 1080x2340 @ 400 dpi portrait (`Configuration::phone()`): 432x936 dp, smallest 432, `screenLayout = 0x10000162`
(NORMAL | LONG_YES | LAYOUTDIR_LTR | ROUND_NO | COMPAT_NEEDED), compatSmallest 320, `uiMode = 0x11` (normal, night no),
`colorMode = HDR_NO | WCG_NO`, touch finger, no keyboard, no nav, `appBounds = bounds = maxBounds = (0,0,1080,2340)`,
windowing mode 1, rotation 0, locale `en-US`. Decor (status/navigation bar) is not subtracted: a real server subtracts insets for
`appBounds` and `screenHeightDp` of task/activity override configurations (`ConfigurationContainer`); this is a display-level config.

## 2. PackageItemInfo, ApplicationInfo, SharedLibraryInfo (`appinfo.rs`)

### `PackageItemInfo` (`content/pm/PackageItemInfo.java:460-470`, ctor `:492-503`)
String8 name, String8 packageName, int32 labelRes, CharSequence nonLocalizedLabel (int32 1 + String8), int32 icon, int32 logo,
Bundle metaData (`writeBundle`, -1 null), int32 banner, int32 showUserIcon, boolean isArchived.
(`showUserIcon` default is `UserHandle.USER_NULL` = -10000.)

### `ApplicationInfo` (`content/pm/ApplicationInfo.java:2155-2252`, ctor `:2266-2354`)
Squash marker int32 (see §0), `PackageItemInfo`, then:

| field | wire |
|---|---|
| taskAffinity, permission, processName, className | String8 |
| theme, flags, privateFlags, privateFlagsExt | int32 |
| requiresSmallestWidthDp, compatibleWidthLimitDp, largestWidthLimitDp | int32 |
| storageUuid | int32 0, or int32 1 + int64 msb + int64 lsb |
| scanSourceDir, scanPublicSourceDir, sourceDir, publicSourceDir | String8 |
| splitNames, splitSourceDirs, splitPublicSourceDirs | String8[] (null = -1) |
| splitDependencies | `SparseArray<int[]>`: int32 N (-1), N x (int32 key, `writeValue(int[])` = int32 `VAL_INTARRAY`(18) + int array; int32 `VAL_NULL`(-1) for a null) |
| nativeLibraryDir, secondaryNativeLibraryDir, nativeLibraryRootDir | String8 |
| nativeLibraryRootRequiresIsa | int32 |
| primaryCpuAbi, secondaryCpuAbi | String8 |
| resourceDirs, overlayPaths | String8[] |
| seInfo, seInfoUser | String8 |
| sharedLibraryFiles | String8[] |
| sharedLibraryInfos, optionalSharedLibraryInfos | typed list of `SharedLibraryInfo` (§ below) |
| dataDir, deviceProtectedDataDir, credentialProtectedDataDir | String8 |
| uid, minSdkVersion, targetSdkVersion | int32 |
| longVersionCode | int64 (`versionCode` is derived) |
| enabled | int32; enabledSetting, installLocation int32 |
| manageSpaceActivityName, backupAgentName | String8 |
| descriptionRes, uiOptions, fullBackupContent, dataExtractionRulesRes | int32 |
| crossProfile | boolean |
| networkSecurityConfigRes, category, targetSandboxVersion | int32 |
| classLoaderName | String8; splitClassLoaderNames String8[] |
| compileSdkVersion int32; compileSdkVersionCodename, appComponentFactory | String8 |
| iconRes, roundIconRes, mHiddenApiPolicy | int32; hiddenUntilInstalled int32 |
| zygotePreloadName | String8 |
| gwpAsanMode, memtagMode, nativeHeapZeroInitialized | int32 |
| requestRawExternalStorageAccess | `Parcelling.ForBoolean` (`util/Parcelling.java:254`): null = int32 1, false = 0, true = -1 (anything else throws) |
| createTimestamp | int64 |
| mAppClassNamesByProcess | int32 N, N x (String16 key, String16 value) (map created on read only if N > 0) |
| localeConfigRes | int32; allowCrossUidActivitySwitchFromBelow int32; mPageSizeAppCompatFlags int32 |
| unalignedNativeLibraries | typed array of `LibraryAlignmentInfo` |
| mKnownActivityEmbeddingCerts | `Parcelling.ForStringSet` (`:173`): int32 N (-1 null), N x String16; an empty/null set reads back as null |

Total for a null/zero `ApplicationInfo` with one name set: 89 words (golden test pins it, hand-counted from the source order).
Not on the wire (so not in the struct): `maxAspectRatio`, `minAspectRatio`, `versionCode`, `volumeUuid` (derived from `storageUuid`).
Java defaults used by `Default`: `enabled=true`, `installLocation=-1`, `category=-1`, `gwpAsanMode=memtagMode=nativeHeapZeroInitialized=mHiddenApiPolicy=-1`,
`allowCrossUidActivitySwitchFromBelow=true`.

### `SharedLibraryInfo` (`content/pm/SharedLibraryInfo.java:491-509`, ctor `:194-214`)
String8 path, String8 packageName, int32 hasCodePaths [+ String8[] codePaths when 1], String8 name, int64 version, int32 type,
`writeParcelable(declaringPackage)` (String16 class name or null string, then data), `writeList(dependentPackages)` (int32 N / -1, each
`writeValue` => `VAL_PARCELABLE` record with class `android.content.pm.VersionedPackage`), `writeTypedList(dependencies)` (recursive),
boolean isNative, `writeParcelableList(optionalDependentPackages)` (int32 N / -1, each `writeParcelable` with class name),
`writeStringList(certDigests)` (**String16**). `VersionedPackage` (`content/pm/VersionedPackage.java:119`): String8 packageName, int64 versionCode.
The reader turns `optionalDependentPackages == -1` into an empty (never null) list; `None` here writes -1.

### `LibraryAlignmentInfo` (`com/android/internal/content/LibraryAlignmentInfo.aidl`)
AIDL structured parcelable: int32 total size (from the size word), String16 libraryName, int32 errorCode; unknown trailing fields
are skipped by size.

## 3. Component infos (`components.rs`)

| class | source | wire (after its superclass part) |
|---|---|---|
| `ComponentInfo` | `ComponentInfo.java:234-256` | `PackageItemInfo`; **`applicationInfo.writeToParcel` directly** (squash marker + body, no typed-object marker); String8 processName; String8 splitName; String8[] attributionTags; int32 descriptionRes; int32 enabled; int32 exported; int32 directBootAware |
| `ActivityInfo` | `ActivityInfo.java:2286-2321`, reader `:2413-2448` | `ComponentInfo`; int32 theme, launchMode, documentLaunchMode; String8 permission, taskAffinity, targetActivity, launchToken; int32 flags, privateFlags, screenOrientation, configChanges, softInputMode, uiOptions; String8 parentActivityName; int32 persistableMode, maxRecents, lockTaskLaunchMode; windowLayout (int32 `1` + WindowLayout, else int32 0; read as `== 1`); int32 resizeMode; String8 requestedVrComponent; int32 rotationAnimation, colorMode; float mMaxAspectRatio, mMinAspectRatio; boolean supportsSizeChanges; mKnownActivityEmbeddingCerts (string set, as above); String8 requiredDisplayCategory; int32 requireContentUriPermissionFromCaller |
| `ActivityInfo.WindowLayout` | `:2576-2585`, `:2484-2492` | int32 width, float widthFraction, int32 height, float heightFraction, int32 gravity, minWidth, minHeight, String8 windowLayoutAffinity |
| `ServiceInfo` | `ServiceInfo.java:726-748` | `ComponentInfo`; String8 permission; int32 flags; int32 mForegroundServiceType |
| `ProviderInfo` | `ProviderInfo.java:156-199` | `ComponentInfo`; String8 authority, readPermission, writePermission; int32 grantUriPermissions, forceUriPermissions; typed array `PatternMatcher` uriPermissionPatterns; typed array `PathPermission` pathPermissions; int32 multiprocess, initOrder, flags, isSyncable |
| `PatternMatcher` | `os/PatternMatcher.java:191-201` | String16 pattern; int32 type; int32[] parsedPattern (-1 null; non-null only for type 3 advanced glob) |
| `PathPermission` | `content/pm/PathPermission.java:47-57` | `PatternMatcher`; String16 readPermission; String16 writePermission |
| `InstrumentationInfo` | `InstrumentationInfo.java:159-209` | `PackageItemInfo` (**not** ComponentInfo); String8 targetPackage, targetProcesses, sourceDir, publicSourceDir; String8[] splitNames, splitSourceDirs, splitPublicSourceDirs; SparseArray splitDependencies (read with the untyped `readSparseArray`); String8 dataDir, deviceProtectedDataDir, credentialProtectedDataDir, primaryCpuAbi, secondaryCpuAbi, nativeLibraryDir, secondaryNativeLibraryDir; int32 handleProfiling, functionalTest |
| `ConfigurationInfo` | `ConfigurationInfo.java:108-132` | int32 reqTouchScreen, reqKeyboardType, reqNavigation, reqInputFeatures, reqGlEsVersion |
| `FeatureInfo` | `FeatureInfo.java:110-145` | String8 name; int32 version, reqGlEsVersion, flags |
| `ProfilerInfo` | `app/ProfilerInfo.java:210-227`, `:260-272` | String16 profileFile; int32 hasFd [+ PFD: int32 hasComm, fd, [comm fd]]; int32 samplingInterval; int32 autoStopProfiler; int32 streamingOutput; String16 agent; boolean attachAgentDuringBind; int32 clockType; int32 profilerOutputVersion; boolean profileLongRunningMethods; int64 durationMicros |
| `ProviderInfoList` | `ProviderInfoList.java:51` | `allowSquashing`, then `writeTypedList(list)`: int32 N, N x (int32 1 + ProviderInfo). Equal `ApplicationInfo`s after the first become squash back references |

None of these writes a class name or a typed-object marker itself: the enclosing call (`writeTypedObject`, `writeTypedList`, `writeParcelable`)
does. `ActivityInfo` etc. have no `readFromParcel`, only `CREATOR`.

## 4. `IApplicationThread.bindApplication` (`bindapp.rs`)

`app/IApplicationThread.aidl:86-100`. Interface descriptor `android.app.IApplicationThread`; the interface is `oneway` (no reply,
`FLAG_ONEWAY`). Transaction code `FIRST_CALL_TRANSACTION + 4 = 5` (5th declared method; the file has no explicit ids).
The proxy writes the interface token (`rbbinder` `write_interface_token`), then the arguments, in order:

| # | arg | AIDL type | wire |
|---|---|---|---|
| 1 | packageName (really the *process name*, `ActivityManagerService.java:4821` passes `processName`) | `in String` | String16 |
| 2 | info | `in ApplicationInfo` | typed object (int32 1 + marker 0 + body); the target app, or the instrumentation target |
| 3-4 | sdkSandboxClientAppVolumeUuid, sdkSandboxClientAppPackage | `in String` | String16 (null = -1) |
| 5 | isSdkInSandbox | `in boolean` | int32 |
| 6 | providerList | `in ProviderInfoList` | typed object (int32 1 + squashed typed list). Before `mProcessesReady` AMS passes `fromList(null)` which serialises as N = -1 and reads back as an empty list; `ActivityThread` calls `providerList.getList()` unconditionally, so never send a null *object* |
| 7 | testName | `in ComponentName` | typed object (1 + String16 pkg + String16 class) |
| 8 | profilerInfo | `in ProfilerInfo` | typed object (may carry fds) |
| 9 | testArguments | `in Bundle` | **typed object**: int32 0 (null) / 1 + `Bundle.writeToParcel` (not `writeBundle`'s -1) |
| 10-11 | testWatcher, uiAutomationConnection | `IInstrumentationWatcher`, `IUiAutomationConnection` | strong binder (null = null object) |
| 12 | debugMode | `int` | int32 (`ApplicationThreadConstants.DEBUG_OFF`=0, `DEBUG_ON`=1, `DEBUG_WAIT`=2, `DEBUG_SUSPEND`=3: UNVERIFIED values, `ApplicationThreadConstants.java` not read) |
| 13-16 | enableBinderTracking, trackAllocation, restrictedBackupMode, persistent | `boolean` | int32 |
| 17 | config | `in Configuration` | typed object (`preBindInfo.configuration`: the process's merged/global config; see §1) |
| 18 | compatInfo | `in CompatibilityInfo` | typed object |
| 19 | services | `in Map` | `writeMap`: int32 N (-1 null), N x (`writeValue(String)` = int32 0 + String16, `writeValue(IBinder)` = int32 `VAL_IBINDER`(15) + strong binder, or int32 `VAL_NULL`(-1)). Content: `COMMON_SERVICES` (`ActivityManagerService.java:2826-2870`), only those registered in servicemanager; isolated: `package`, `permissionmgr` |
| 20 | coreSettings | `in Bundle` | typed object. **Android 16 core settings are device aware: must be `{"0": {}}`** (`RawBundle::core_settings_default_device()`; an empty bundle NPEs in `handleSetCoreSettings`, found on a real app) |
| 21 | buildSerial | `in String` | String16 (`Build.UNKNOWN` = "unknown" unless targetSdk < P and not instant) |
| 22 | autofillOptions | `in AutofillOptions` | typed object, null for uid < 10000 or no autofill service |
| 23 | contentCaptureOptions | `in ContentCaptureOptions` | typed object, null likewise |
| 24-25 | disabledCompatChanges, loggableCompatChanges | `in long[]` | int32 N (-1 null) + N x int64 |
| 26 | logChangeChecksToStatsD | `in boolean` | int32 |
| 27 | serializedSystemFontMap | `in SharedMemory` | typed object: int32 1 + one fd object (null allowed) |
| 28 | applicationSharedMemoryFd | `in FileDescriptor` | one fd object, **must not be null** (`ApplicationSharedMemory.fromFileDescriptor` is called first) |
| 29-30 | startRequestedElapsedTime, startRequestedUptime | `long` | int64 |

`AutofillOptions` (`content/AutofillOptions.java:179-216`): int32 loggingLevel; bool compatModeEnabled; bool augmentedAutofillEnabled;
`writeArraySet(whitelistedActivities)` (int32 N / -1, each `VAL_PARCELABLE` ComponentName: int32 4, int32 length, String16
"android.content.ComponentName", String16 pkg, String16 class); int64 appDisabledExpiration; int32 N then N x (String16 activity, int64 expiration) (read when N > 0).
`ContentCaptureOptions` (`content/ContentCaptureOptions.java:316-345`, `ContentProtectionOptions` `:478-502`): bool lite; int32 loggingLevel; if !lite:
int32 maxBufferSize, idleFlushingFrequencyMs, textChangeFlushingFrequencyMs, logHistorySize; bool disableFlushForViewTreeAppearing; bool enableReceiver;
ContentProtectionOptions {bool enableReceiver; int32 bufferSize; requiredGroups (int32 N, N x `writeStringList`); optionalGroups (same); int32 optionalGroupsThreshold};
`writeArraySet(whitelistedComponents)`.

What the app does with them first (`ActivityThread.java:1389-1470`): `ServiceManager.initServiceCache(services)`;
`ApplicationSharedMemory.fromFileDescriptor(fd, false)`; `SystemFeaturesCache.setInstance(new SystemFeaturesCache(instance.readSystemFeaturesCache()))` (throws
`IllegalArgumentException` unless the cached array has exactly `PackageManager.SDK_FEATURE_COUNT` entries); `setCoreSettings`; then it posts `BIND_APPLICATION` (`handleBindApplication`, `:7815`).

### The `applicationSharedMemoryFd` region (`core/jni/com_android_internal_os_ApplicationSharedMemory.cpp`, `core/jni/android_app_PropertyInvalidatedCache.h`)
The server creates an ashmem/memfd of `APPLICATION_SHARED_MEMORY_SIZE` = 11312 bytes and fills it (`application_shared_memory_image`); apps map it read-only:
`0: int64 networkTime = -1`, `8: float animatorScale = 1.0` (+4 pad), `16: int32 features[512]`, `2064: int64 featuresLength`, `2072:` nonce store header
`{int32 128, int32 8192, int32 24, int32 1048, int32 hash 0, int32 pad 0}`, `2096: int64 nonce[128]`, `3120: int8 bytes[8192]`. The fd handed to apps should be
read-only (`ashmem_set_prot_region(PROT_READ)` / sealed memfd). `featuresLength` and the array must equal `SDK_FEATURE_COUNT` (**188 in this image**, evidence: the app's own exception "Unexpected cached SDK feature count: 300 (expected 188)"; `SDK_FEATURE_COUNT`, `application_shared_memory_image_no_features()`; generated into
`com.android.internal.pm.SystemFeaturesMetadata`, absent from the checkout; not in the checkout), unavailable = `i32::MIN`
(`SystemFeaturesCache.java`), available = the feature's version.

### The conversation around it (ActivityManagerService.java)
1. App (after `ActivityThread.main`, `ActivityThread.java:9238`): `ActivityManager.getService()` = servicemanager `"activity"` -> `IActivityManager.attachApplication(IApplicationThread app, long startSeq)`
   (**synchronous**, `IActivityManager.aidl:209`; `attach()` at `ActivityThread.java:9057-9124`). `startSeq` is the `seq=N` zygote argument. The process is identified by calling pid and uid, which must match
   the pending start record (`attachApplicationLocked`, `AMS.java:4583`): pid from `ZygoteProcess` reply, uid from `--setuid`.
2. Server, inside that call: `linkToDeath(thread)`, then `thread.bindApplication(...)` (`AMS.java:4820`). Because the call is `oneway`, bindApplication is queued to the app and the server's `attachApplication` returns immediately.
3. App runs `handleBindApplication` (installs providers, makes the `Application`, `onCreate`) then calls `IActivityManager.finishAttachApplication(long startSeq, long timestampApplicationOnCreateNs)`
   (`IActivityManager.aidl:211`, `ActivityThread.java:8178`; handler `finishAttachApplicationInner`, `AMS.java:4949`; start-seq/uid mismatch kills the process). Only then does the server schedule the pending activity/service/broadcast
   (when `mEnableWaitForFinishAttachApplication`; otherwise they are launched from inside `attachApplication`).
4. During `handleBindApplication` the app calls (so these services must already exist): `"package"` (`IPackageManager.getApplicationInfo`, inside `handleBindApplication`), `"connectivity"` (proxy), `"content_capture"`
   (options listener), content providers' `IActivityManager.publishContentProviders`, `Settings` via the settings content provider, and it installs StrictMode defaults. Activities then arrive as `IApplicationThread.scheduleTransaction`.

### `ClientTransaction` items that embed these types (for the next worker; not implemented here)
`ClientTransaction` (`app/servertransaction/ClientTransaction.java:257`): `writeParcelableList(items)` = int32 N (-1 null), N x (String16 class name + item data).
`LaunchActivityItem` (`LaunchActivityItem.java:245-272`): strong binder activityToken; int32 ident; typed `Configuration` curConfig; typed `Configuration` overrideConfig; int32 deviceId; String16 referrer;
strong interface voiceInteractor; int32 procState; Bundle state (`writeBundle`); PersistableBundle persistentState; typed list pendingResults; typed list pendingNewIntents; typed `SceneTransitionInfo`; bool isForward; typed `ProfilerInfo`;
strong binder assistToken; strong interface activityClientController; strong binder shareableActivityToken; bool launchedFromBubble; strong binder taskFragmentToken; strong binder initialCallerInfoAccessToken;
typed `ActivityWindowInfo`; int32 displayId; typed `Intent`; typed `ActivityInfo` (marker 1 + `ActivityInfo.writeToParcel` above).
`scheduleCreateService(token, ServiceInfo, CompatibilityInfo, processState)`, `scheduleReceiver(Intent, ActivityInfo, CompatibilityInfo, ...)`, `scheduleInstallProvider(ProviderInfo)`, `scheduleApplicationInfoChanged(ApplicationInfo)`
all take these as typed objects. `ReceiverInfo` (`scheduleReceiverList`) is an AIDL parcelable not covered here.

## 5. Rust API map

| Java | Rust |
|---|---|
| Configuration, WindowConfiguration, LocaleList, MergedConfiguration | `Configuration`, `WindowConfiguration`, `LocaleList`, `MergedConfiguration` (+ `derive_screen`, `Configuration::phone/for_display`) |
| CompatibilityInfo, CameraCompatibilityInfo | `CompatibilityInfo`, `CameraCompatibilityInfo` |
| PackageItemInfo, ApplicationInfo, SharedLibraryInfo, VersionedPackage, LibraryAlignmentInfo | `PackageItemInfo`, `ApplicationInfo` (+ `SquashWriter`), `SharedLibraryInfo`, `VersionedPackage`, `LibraryAlignmentInfo` |
| ComponentInfo, ActivityInfo, WindowLayout, ServiceInfo, ProviderInfo, PatternMatcher, PathPermission, InstrumentationInfo, ConfigurationInfo, FeatureInfo, ProfilerInfo, ProviderInfoList | same names in `components.rs` |
| AutofillOptions, ContentCaptureOptions, SharedMemory, bindApplication | `AutofillOptions`, `ContentCaptureOptions`, `SharedMemory`, `BindApplicationArgs::{write_transaction, write_args, read_args}` |
| ApplicationSharedMemory | `application_shared_memory_image`, `APPLICATION_SHARED_MEMORY_SIZE` |

Carried opaquely: `Bundle` (`RawBundle`: `PackageItemInfo.metaData`, `testArguments`, `coreSettings`), `ComponentName` (local stand-in
`util::ComponentName`, **TODO: replace with `rbabi_intent::ComponentName`**, same wire), binder objects (`SpIBinder`), file descriptors (`FdHandle`).
Span-carrying `CharSequence` labels are rejected (`BAD_VALUE`).

## 6. UNVERIFIED (not settled from the checkout)

1. **AIDL-generated encodings** (the aidl compiler is not in the tree): `in Bundle`/`in Configuration`/... as `writeTypedObject`; untyped `in Map` as `Parcel.writeMap`; `IBinder`-typed args as strong binders; `in FileDescriptor` as a raw fd object;
   transaction code 5 for `bindApplication`. These follow AIDL's long-standing Java backend rules and the matching `ActivityThread` stub, but were not read from generated code. Verify with a real capture of `attachApplication` -> `bindApplication` on the VM rig.
2. `SDK_FEATURE_COUNT` = 188 comes from runtime evidence, not source (see §4).
3. `ApplicationThreadConstants.DEBUG_*` values and `IVold.REMOUNT_MODE_*` numeric values (only flags go on the wire for the latter).
4. The `SystemCacheNonce` default state (`nativeInit` default constructor) is replicated from `android_app_PropertyInvalidatedCache.h`; whether apps tolerate an all-"unset" nonce block (they should: `UNSET` is the initial state) is untested.
5. `ApplicationInfo` squash back-references: implemented from `Parcel.java`, tested against our own writer only; Java's writer squashes by object identity, ours by value.
6. `Spanned` labels in `nonLocalizedLabel` are not parsed.
7. A `CompatibilityInfo` computed for a legacy app (`CompatibilityInfo(appInfo, ...)`) is not ported; only the default and raw field access.
8. `ActivityInfo`/`ComponentInfo` content that PackageManager would compute (`flags`, `configChanges`, ...) is the package-manager worker's job: this crate only (de)serialises.
9. Whether the stock zygote/ART tolerate being started without `system_server` (see `zygote.md` §7).
