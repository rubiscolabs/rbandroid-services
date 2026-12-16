# Android 16 QPR2: `ActivityManagerService` wire layouts (`rbabi-am`)

Spec of what `crates/rbabi-am` reads and writes, for the `activity` service (`crates/rbsvc-am`, `docs/svc/am.md`).
Every layout is the hand-written Java `writeToParcel` / `CREATOR` of `android16-qpr2-release` (paths under
`android/src/frameworks_base/`, `core/java/android/` unless noted) or the AIDL-Java-backend rule for the argument kind. Conventions
(String16 vs String8, typed objects, squashing, bundles) are in `appinfo.md` section 0 and `intent.md`; nothing here repeats them.
Golden tests (words derived from the source, file:line in the test comments) are named below; `cargo test -p rbabi-am` runs 30.

## 0. Why this crate exists (findings from `rbifaces`)

`tools/gen-aidl.sh --report` blocks 27 `IActivityManager` methods: `getRunningAppProcesses`, `handleApplicationCrash`, `getTasks`,
`getContentProvider`, `publishContentProviders`, `getRunningServiceConnections`, `getRecentTasks`, `getInfoForIntentSender`,
`noteWakeupAlarm`, `setServiceForeground`, `getMemoryInfo`, `getProcessesInErrorState`, `getServices`, `getProcessMemoryInfo`,
`handleApplicationWtf`, `handleApplicationStrictModeViolation`, `getContentProviderExternal`, `getMyMemoryState`, `getCurrentUser`,
`getAllRootTaskInfos`, `getFocusedRootTaskInfo`, `noteAlarmStart`, `noteAlarmFinish`, `getHistoricalProcessStartReasons`,
`getHistoricalProcessExitReasons`, `setActivityLocusContext`, `queryIntentComponentsForIntentSender`; and 3 `IApplicationThread` methods
(`bindApplication`, `scheduleServiceArgs`, `notifyContentProviderPublishStatus`). `rbaidl`'s generated stub also **turns a null binder or
parcelable in a parameter that the AIDL does not mark `@nullable` into a `NullPointerException` reply** (`rt::nn`), while the Java backend
does not check, and real apps pass null there on hot paths (`sendBroadcast`: `resultTo`, `map`, `options`; `bindService` from a Service:
`token`; `publishService`: `service` when `onBind` returns null; `finishReceiver`: `map`; sticky-cache `registerReceiver`: `receiver`;
the shell: `caller` of `startService`/`stopService`). `rbabi_am::calls` therefore decodes those transactions by hand, leniently; see
`docs/svc/am.md` for the list.

## 1. Types

| Java | Rust | wire (source) | golden tests |
|---|---|---|---|
| `ContentProviderHolder` | `ContentProviderHolder` | `ProviderInfo.writeToParcel` inline (no marker), strong binder `provider`, strong binder `connection`, int `noReleaseNeeded`, int `mLocal`, int `noReleaseNeededIfUnstable` (`ContentProviderHolder.java:62-72`, reader `:90-98`); AIDL puts typed-object marker 1/0 around it | `holder::tests` (3) |
| `ServiceStartArgs` | `ServiceStartArgs` | int `taskRemoved`, int `startId`, int `flags`, `args != null ? 1 + Intent : 0` (`ServiceStartArgs.java:52-64`) | `servicestart::tests` (2) |
| `ParceledListSlice<ServiceStartArgs>` | `write_service_args_slice` | `scheduleServiceArgs(IBinder token, in ParceledListSlice args)`: marker 1, int N, String16 class `android.app.ServiceStartArgs`, `(1, element)*` (all inline; Java chunking at 64 KiB is not needed for start args) | `appthread::tests::service_args_slice_wire` |
| `BroadcastOptions` | `BroadcastOptionsBundle` | Bundle `android:broadcast.*` keys, only non-defaults written (`BroadcastOptions.java:127-246`, `toBundle` `:1177-1250`, reader `:344-375`); 18 keys | `bcastopts::tests` (4) |
| `IIntentReceiver.performReceive` | `perform_receive` | `in Intent, int resultCode, String data, in Bundle extras, boolean ordered, boolean sticky, int sendingUser` | `appthread::tests::perform_receive_layout` |
| `scheduleRegisteredReceiver` / `scheduleReceiver` | `schedule_registered_receiver` / `schedule_receiver` | `IApplicationThread.aidl:73-77, 113-116`; written by hand so a null `data` stays null (the generated proxy writes `""`) | `registered_receiver_keeps_null_strings_null` |
| `notifyContentProviderPublishStatus` | `notify_content_provider_publish_status` | `in ContentProviderHolder` (typed), String16 authorities, int userId, boolean published (`IApplicationThread.aidl:177`) | `publish_status_without_holder` |
| `bindApplication` | `bind_application` | `rbabi_app::BindApplicationArgs::write_transaction` (code 5, oneway) | `rbabi-app` goldens + `rbsvc-am/tests/flows.rs::attach_application_sends_bind_application...` (decoded by `read_args`) |
| `ActivityManager.RunningAppProcessInfo` | `RunningAppProcessInfo` | AIDL structured parcelable `android.app.RunningAppProcessInfo` (size word + 16 fields), the Java class copies into it (`ActivityManager.java:4315`, `RunningAppProcessInfo.aidl`) | `procinfo::tests::running_app_process_info_golden`, `..._list_is_a_typed_list` |
| `ActivityManager.RunningServiceInfo` | `RunningServiceInfo` | `ActivityManager.java:3373-3388` | `running_service_info_golden` |
| `ActivityManager.ProcessErrorStateInfo` | `ProcessErrorStateInfo` | `:3869-3878` | `wait_result_and_error_state_round_trip` |
| `ActivityManager.MemoryInfo` | `MemoryInfo` | `:3653-3664` (`freeMem` is a `@FlaggedApi(get_free_memory)` field but is always written: no layout branch) | `memory_info_is_88_bytes` |
| `Debug.MemoryInfo` (`ProcessMemoryInfo`) | `DebugMemoryInfo` | `os/Debug.java:923-952`: 27 ints (hasSwappedOutPss sits before `otherSwappedOutPss`) + `writeIntArray(otherStats)` (288 ints) | `debug_memory_info_layout` |
| `WaitResult` | `WaitResult` | `WaitResult.java:96-101` | `wait_result_and_error_state_round_trip` |
| `UserInfo` | `UserInfo` | `content/pm/UserInfo.java:626-642` (String8 strings), `system_user()` = user 0 | `user_tests::user_info_golden_and_round_trip` |
| `ApplicationErrorReport.CrashInfo` / `ParcelableCrashInfo` | `CrashInfo` | 6 String16, int line, 2 String16 (`ApplicationErrorReport.java:447-472`; `ParcelableCrashInfo` adds no fields) | `crash::tests::crash_info_golden_and_short_message` |
| `ApplicationErrorReport` (+ `AnrInfo`, `BatteryInfo`, `RunningServiceInfo`) | `ApplicationErrorReport`, `ErrorReportKind` | `:233-258`, `:564`, `:624`, `:673` | `crash::tests::report_layouts_by_type` |
| Parcelable exceptions | `write_parcelable_exception` | `Parcel.writeException` EX_PARCELABLE (`Parcel.java:3130-3166`): -9, String16 msg, int 0, int size, String16 class, String16 msg; no return value | `exceptions::tests` (3) |
| `startService` return conventions | `StartServiceReturn` | `ComponentName("!"|"!!"|"?", message)`, null = no such service (`ContextImpl.java:2094-2111`) | `start_service_conventions` |
| request decoders | `calls::*` | see section 2 | `calls::tests` (5) |

### Parcelable exceptions `ActiveServices` throws

`ForegroundServiceStartNotAllowedException`, `MissingForegroundServiceTypeException`, `InvalidForegroundServiceTypeException`
(`android.app.*`, string-only parcel) and `StartForegroundCalledOnStoppedServiceException` all implement `Parcelable` and are loaded by the
boot class loader, so `getExceptionCode` gives `EX_PARCELABLE` (the `Parcelable` test comes **before** the `IllegalStateException`
one). A client reads them with `readParcelable(boot loader, Exception.class)`. Not parcelable: `SecurityException`,
`IllegalArgumentException`, `IllegalStateException`, `NullPointerException` (plain codes).

## 2. Hand-decoded `IActivityManager` requests (`calls.rs`)

Argument order of `IActivityManager.aidl`, readers start after the interface token:

| code | method | notes |
|---|---|---|
| 21, 22 | `registerReceiver`, `registerReceiverWithFeature` | `receiver` may be null (sticky cache read); returns typed `Intent` or 0 |
| 25, 26 | `broadcastIntent`, `broadcastIntentWithFeature` | `resultTo`, `map`, `options`, `resultData` null; 3 String[] may be null |
| 28 | `finishReceiver` (oneway) | `map` and `resultData` null |
| 40, 41 | `startService`, `stopService` | `caller` null for the shell |
| 42, 43 | `bindService`, `bindServiceInstance` | `token` null from a Service context |
| 47 | `publishService` | `service` null when `onBind` returned null |
| 15, 16, 32, 35, 36, 39, 68, 73, 77, 82, 85, 86, 93, 106, 108, 113, 135, 138, 140, 171, 174, 197, 198, 229, 234, 236, 247 | the 27 methods the generator cannot marshal | `setServiceForeground`: `Notification` has no length prefix and is not modelled; `flags` and `foregroundServiceType` are the **last 8 bytes** of the request, the notification bytes are in between (`SetServiceForegroundCall.notification_bytes`; binders/fds inside it, such as `PendingIntent`s, live in the object table and are not in that range) |

## 3. aconfig facts used (`python3 -I tools/android/aconfig.py get android/rootfs <flag>`)

| flag | image value | effect on the layout / behaviour |
|---|---|---|
| `android.app.skip_ref_content_provider` | **ENABLED** (storage `flag.val[101] = 1`, READ_ONLY, code const true) | `ContentProviderHolder.noReleaseNeededIfUnstable` is set when the provider process is PERSISTENT/PERSISTENT_UI (`ContentProviderRecord.newHolder`, `:102-112`); `refContentProvider` answers `false` without counting when `unstable <= 0 && conn.unstableCount() <= 0` (`ContentProviderHelper.java:912`). Implemented in `rbsvc-am` (`AmOptions::skip_ref_content_provider`, default true); rbproc itself implements the flag-off path (`docs/core/rbproc.md` UNVERIFIED) |
| `android.app.get_free_memory` | code const false | none (field always written) |
| `com.android.server.am.enable_activity_manager_structured_service` | not present in the image | `activity_structured` is not registered |
| `android.security.prevent_intent_redirect` | ENABLED | handled in `rbabi-intent` (creator token section of `Intent`) |

No `Parcel` method in this document has an aconfig-gated *layout* branch.

## 4. UNVERIFIED

1. Transaction codes (`FIRST_CALL_TRANSACTION + index`, taken from `rbifaces`) were not cross-checked against the dex of the Android 16
   `framework.jar`; the `rbsvc-am` test only checks the by-hand table against the generated one.
2. `ActivityManager.MemoryInfo` / `Debug.MemoryInfo` `out`-parameter framing (`int32 1` + body after the return value) is the AIDL Java
   backend rule, not read from generated code.
3. The `Notification` byte range of `setServiceForeground` (tail trick) assumes the request ends with `flags`, `foregroundServiceType`
   and no trailing padding or work-source data; true for the Java proxy, unchecked against a recording.
4. `ReceiverInfo` / `scheduleReceiverList`: the modern queue does not use it (`docs/core/rbbcast.md`); `rbifaces` has the generated type if
   a later release does.
