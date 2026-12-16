# Android 16 QPR2: permission and AppOps wire layouts (`rbabi-perm`)

Spec for the parcelables of `android.permission.IPermissionManager`, `com.android.internal.app.IAppOpsService`,
`android.permission.IPermissionChecker` and the callbacks around them.
Implementation: `crates/rbabi-perm` (`perm.rs`, `attribution.rs`, `appops.rs`, `tables.rs`).
Every layout is the hand-written Java `writeToParcel` of `android16-qpr2-release`, the `@DataClass` generated parcelling, or what the AIDL
Java backend writes for a structured parcelable (`docs/AIDL.md`). Paths are under `android/src/frameworks_base/core/java/` unless
noted. Conventions (String8 vs String16, `writeValue`, typed objects...) are those of `appinfo.md` section 0. Golden bytes:
`crates/rbabi-perm/tests/golden/vectors.rs`, produced by `tests/golden_gen.py`, an independent re-implementation of each Java method
(no code shared with the crate); 22 vectors, each written, compared byte for byte and read back.

`@DataClass` codegen writes a `byte` of presence flags first (a `byte` is an int32), then the fixed fields, then the optional ones
(only when flagged). The flag values below are the ones in the source.

## 1. Permission manager

| type (Rust) | Java | wire |
|---|---|---|
| `PermissionInfo` | `content/pm/PermissionInfo.java:765` (ctor `:829`) | `PackageItemInfo` prefix (`PackageItemInfo.java:460`: String8 name, String8 packageName, int labelRes, CharSequence label, int icon, int logo, Bundle meta, int banner, int showUserIcon, bool isArchived), int protectionLevel, int flags, **String8** group, **String8** backgroundPermission, int descriptionRes, int requestRes, CharSequence nonLocalizedDescription, `knownCerts` (`Parcelling.java:173` ForStringSet: int N or -1, N x **String16**), bool requiresPurpose, int requiresPurposeTargetSdkVersion, `validPurposes` as a **Bundle** (`:856`, `ValidPurposeInfo` values as `VAL_PARCELABLE`, an empty map is the single int32 0). The purpose fields are written whatever the aconfig flag says |
| `PermissionGroupInfo` | `content/pm/PermissionGroupInfo.java:192` | `PackageItemInfo` prefix, int descriptionRes, int requestRes, int requestDetailResourceId, int backgroundRequestResourceId, int backgroundRequestDetailResourceId, CharSequence nonLocalizedDescription, int flags, int priority |
| `ValidPurposeInfo` | `content/pm/ValidPurposeInfo.java:77` | String16 name, int maxTargetSdkVersion |
| `SplitPermissionInfoParcelable` (= `PermissionManager.SplitPermissionInfo`, a wrapper without wire of its own, `PermissionManager.java:1450`) | `content/pm/permission/SplitPermissionInfoParcelable.java:161` | String16 splitPermission, `writeStringList(newPermissions)`, int targetSdk |
| `PermissionState` | `permission/PermissionManager.java:2183` | bool granted, int flags |
| `RuntimePermissionPresentationInfo` (both classes, same bytes) | `permission/RuntimePermissionPresentationInfo.java:94` | `writeCharSequence(label)` (int 1 + String8), int flags (1 granted, 2 standard) |

Returns: `PermissionInfo` / `PermissionGroupInfo` as typed objects; `getAllPermissionGroups` / `queryPermissionsByGroup` return a raw
`ParceledListSlice` (typed object, then `rbabi_intent::ParceledListSlice::write_inline`); `getSplitPermissions` is a typed list;
`getAllPermissionStates` is `Map<String, PermissionState>`: int N, then String16 key + typed object per entry.

## 2. Attribution sources

`AttributionSourceState.aidl` is **not in the checkout** (fetched from `frameworks/native/libs/permission/aidl/android/content/`):
`int pid = -1; int uid = -1; int deviceId = 0; String packageName; String attributionTag; IBinder token; String[] renouncedPermissions;
AttributionSourceState[] next`. `@utf8InCpp` only affects the C++ backend, so Java writes **String16**. Wire (structured
parcelable): int32 size counted from itself, pid, uid, deviceId, `writeString` x2, `writeStrongBinder(token)`, `writeStringArray`,
`writeTypedArray(next)` (int N or -1, each `1` + a nested parcelable). Readers stop at the size (older / newer writers).

`AttributionSource` (`content/AttributionSource.java`) writes exactly `mAttributionSourceState.writeToParcel` (`:621`). When an AIDL
signature says `in AttributionSource` the Java stub unparcels it with `AttributionSource(Parcel)` (`:188`), which **verifies the
caller**: `uid` must be the caller's unless the caller is root or a system app id (`:360`), a oneway call invalidates the pid,
and the pid must be the caller's unless `-1` (`:397`). `rbabi_perm::AttributionSource::enforce_unparceled` is that, with Java's
messages. `equalsExceptToken` (`:601`) compares uid, package, tag, renounced permissions (null != empty) and the whole `next`
source *with* its token; it is `AttributionSourceState::equals_except_token`.

## 3. AppOps

| type | Java | wire |
|---|---|---|
| `OpEventProxyInfo` | `AppOpsManager.java:3990` | byte flg (`0x2` package, `0x4` tag, `0x8` deviceId, always set), int uid, [String16 package], [String16 tag], String16 deviceId (`"default:0"`) |
| `NoteOpEvent` | `:4177` | byte flg (`0x4` proxy), long noteTime, long duration (-1 for a note), [typed object proxy] |
| `AttributedOpEntry` | `:4764`, `LongSparseArrayParceling :4653` | byte flg (`0x2` running, `0x4` access events, `0x8` reject events), int op, then access and reject events: int -1 (null) or int N + N x (long key, `writeParcelable` = String16 class `android.app.AppOpsManager$NoteOpEvent` + event); keys ascending, `makeKey(uidState, flags) = (uidState << 31) \| flags` (`:895`) |
| `OpEntry` | `:5392` | int op, int mode, `writeMap(attributions)`: int N, per entry `writeValue(tag)` (`VAL_STRING` + String16, or `VAL_NULL` for the null tag) and `writeValue(entry)` (`VAL_PARCELABLE`: int 4, int byte length, class `android.app.AppOpsManager$AttributedOpEntry`, data) |
| `PackageOps` | `:3819` | String16 package, int uid, int N, N x `OpEntry.writeToParcel` **without** typed-object markers |
| `SyncNotedAppOp` | `app/SyncNotedAppOp.java:208` | byte flg (`0x4` tag, `0x8` package), int opMode, int opCode, [tag], [package] |
| `AsyncNotedAppOp` | `app/AsyncNotedAppOp.java:218` | byte flg (`0x4` tag), int opCode, int notingUid, [tag], String16 message, long time |
| `PackageTagsList` | `os/PackageTagsList.java:207` | int N, per package `writeString8(package)` + `writeArraySet(tags)` (int M or -1, each `writeValue`); `ArrayMap`/`ArraySet` order = ascending `String.hashCode()` (null = 0), which the writer reproduces. An empty tag set means every tag |
| `MessageSamplingConfig` | `com/android/internal/app/MessageSamplingConfig.java:119` | int sampledOpCode, int acceptableLeftDistance, long expirationTimeSinceBootMillis |
| `RuntimeAppOpAccessMessage` | `app/RuntimeAppOpAccessMessage.java:160` | byte flg (`0x8` tag), int uid, int opCode, String16 package, [tag], String16 message, int samplingStrategy |
| `NotedOp` + batch | `AppOpsManager.java:7828`, sender `:9862` | `noteOperationsInBatch(in Map)` is a raw map: int N, per entry `VAL_PARCELABLE` `NotedOp` (int op, int uid, String16 package, String16 tag, int virtualDeviceId, String16 message, bool, bool) and `VAL_INTEGER` count |
| empty `HistoricalOps` | `:6110` | long begin, long end, int -1 (no uid ops). Only the empty one is produced; it travels in a bundle under `"historical_ops"` |

Lists returned by `IAppOpsService`: `List<PackageOps>` is a typed list (null = -1: `getPackagesForOps`, `getOpsForPackage`, `getUidOps`
return null when there is nothing); `getPackagesForOpsForDevice` returns a `ParceledListSlice<PackageOps>` (null typed object when
nothing), `extractAsyncOps` a typed list of `AsyncNotedAppOp` (null when nothing was kept).

## 4. Interfaces without a generated module (`tables.rs`)

`IPermissionChecker` (3 methods: `checkPermission` 1, `finishDataDelivery` 2, `checkOp` 3; constants `PERMISSION_GRANTED/SOFT_DENIED/
HARD_DENIED` = 0/1/2) and the oneway callbacks `IAppOpsCallback.opChanged(int op, int uid, String packageName, String
persistentDeviceId)`, `IAppOpsActiveCallback.opActiveChanged(op, uid, packageName, attributionTag, virtualDeviceId, active,
attributionFlags, attributionChainId)`, `IAppOpsStartedCallback.opStarted(op, uid, packageName, attributionTag, virtualDeviceId, flags,
mode, startedType, attributionFlags, attributionChainId)`, `IAppOpsNotedCallback.opNoted(op, uid, packageName, attributionTag,
virtualDeviceId, flags, mode)`, `IAppOpsAsyncNotedCallback.opNoted(in AsyncNotedAppOp)`: each is transaction 1.

## 5. Tests

`cargo test -p rbabi-perm` (17): 22 byte vectors (every type above, written, compared with the independent derivation, read back,
consumed to the last byte), readers vs. structured-parcelable growth / shrink, `AttributionSource` caller checks and equality, 18
readers x every truncation x 3 byte corruptions (never a panic or a hostile allocation), `ParceledListSlice` class names.

## 6. Deviations and UNVERIFIED

* `OpEntry` attribution keys are written in the order given (a Java `LinkedHashMap`); readers do not care. `AttributedOpEntry` event keys
  are written ascending like a `LongSparseArray`.
* `PermissionInfo.validPurposes` and `HistoricalOps` carry only what rbperm models (empty / values given); a populated `HistoricalOps`
  is never produced or accepted.
* Never checked against bytes produced by the real Java classes of the emulator image (no recording of these interfaces exists yet): the
  vectors are derived from source. The `Map<String, PermissionState>` encoding relies on rbaidl's reading of `generate_java_binder.cpp`.
