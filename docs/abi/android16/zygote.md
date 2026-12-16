# Android 16 QPR2: the zygote spawn protocol (`rbabi-app::zygote`)

How system_server starts an app process, how our Rust server must do the same, and what the new process does next.
Implementation: `crates/rbabi-app/src/zygote.rs` (client, parser, fake server). Paths below are under
`android/src/frameworks_base/core/java/` unless noted. Companion: `appinfo.md` (what happens after `attachApplication`).

## 1. Who talks to whom

```
rbserver (uid 1000)  --unix stream-->  /dev/socket/zygote            (primary ABI; init `socket zygote stream 660 root system`)
                     --unix stream-->  /dev/socket/zygote_secondary   (secondary ABI, `zygote64_32` only)
                     --unix stream-->  /dev/socket/usap_pool_primary / _secondary   (optional USAP fast path)
                     --abstract unix-> <processClass>/<UUID>          (WebView / app zygote children, `startChildZygote`)
```
(`system/core/rootdir/init.zygote64.rc`, `init.zygote64_32.rc`; names `Zygote.java:300-315`.)

* **The connecting process must have uid 1000.** `ZygoteConnection`'s constructor reads `SO_PEERCRED` and throws
  `ZygoteSecurityException("Only system UID is allowed to connect to Zygote.")` otherwise (`com/android/internal/os/ZygoteConnection.java:96`).
  The zygote runs the Java fork path (not the fast native one) for any other peer (`:246`). rbserver (or its spawner thread/process) therefore
  must run as `system` (1000) with the socket group permission (the socket is `root:system 0660`).
* **Run the zygote without `--start-system-server`.** `init.zygote64.rc` passes it (the `app_process` strips the dashes to `start-system-server`);
  `ZygoteInit.main` (`ZygoteInit.java:814-916`) only forks the Java system server when it sees that argument, otherwise it goes straight to
  `runSelectLoop`. Arguments it accepts: `start-system-server`, `--enable-lazy-preload`, `--abi-list=`, `--socket-name=` (anything else is a fatal
  "Unknown command line argument"). The rest of the zygote needs nothing from system_server to fork.
* Session sockets get `SO_RCVTIMEO = 1000 ms` (`ZygoteConnectionConstants.CONNECTION_TIMEOUT_MILLIS`, `ZygoteConnection.java:87`): write each command with a single `write` (the client does) so the zygote never sees a partial command for a second.
* One connection is a session: the Java client keeps it open and reuses it for every command; the server handles commands sequentially per
  connection. After a fork the child inherits the socket but closes it (`handleChildProc`, `ZygoteConnection.java:507`).

## 2. Framing and replies

Command (client to zygote): text, each line ends in `\n`:

```
<N>\n
<arg 1>\n
...
<arg N>\n
```
`ZygoteProcess.zygoteSendArgsAndGetResult` (`os/ZygoteProcess.java:421-461`) writes `args.size() + "\n" + String.join("\n", args) + "\n"` through a
`BufferedWriter` (UTF-8). Arguments may not contain `\n`, `\r` or NUL (`ZygoteStartFailedEx`, `:431-440`); the whole command must be < 32768 bytes
(`MAX_COMMAND_BYTES`, `core/jni/com_android_internal_os_ZygoteCommandBuffer.cpp:52`; overflow kills the zygote session), and `0 < N < 16384`
(`getCount`, same file `:135-148`).

Reply for a fork: **big-endian** (`DataOutputStream`) `int32 pid` then one byte `boolean usingWrapper` (0/1)
(`attemptZygoteSendArgsAndGetResult`, `os/ZygoteProcess.java:464-489`; Java fork path `ZygoteConnection.java:634-635`; native fast path writes the same 5 bytes with
`usingWrapper = 0`, `ZygoteCommandBuffer.cpp:481-488`). A negative pid is a failed fork. The pid is the pid in the *zygote's* pid namespace view of system_server (same namespace here).

Control commands (one argument, own replies; `ZygoteConnection.java:120-182, 320-380`; client side `os/ZygoteProcess.java`):

| command | reply |
|---|---|
| `--query-abi-list` (sent right after connect, `ZygoteState.connect` `:185`, `getAbiList` `:386`) | `int32 len` + ASCII bytes of `abi1,abi2,...` (e.g. `arm64-v8a,armeabi-v7a`); used to pick which socket serves a package ABI |
| `--get-pid` | `int32 len` + ASCII decimal pid of the zygote |
| `--boot-completed` (after `sys.boot_completed`) | `int32 0` |
| `--preload-default` | `int32 1` if the zygote had already preloaded, else preloads then `int32 0` (client returns `== 0`) |
| `--preload-app <base64>` (app zygote only; the root zygote throws) | `int32 0`. Payload: `Base64(Parcel.marshall(ApplicationInfo.writeToParcel(p, 0)))`, i.e. squash marker 0 + body (`os/ZygoteProcess.java:1143-1176`) |
| `--usap-pool-enabled=<true\|false>` | `int32 0` |
| `--set-api-denylist-exemptions <e1> ... <en>` (count = n+1) | `int32 0` (status) |
| `--hidden-api-log-sampling-rate=<n>` / `--hidden-api-statslog-sampling-rate=<n>` | `int32 0` |

## 3. Arguments for a normal app (`AppSpawn::to_args`)

Built by `ZygoteProcess.startViaZygote` (`os/ZygoteProcess.java:690-800`) from what `ProcessList.startProcess` passes
(`services/core/java/com/android/server/am/ProcessList.java:2453-2620`, `startProcessLocked` `:1869-2120`). In this exact order:

| # | argument | when | value for an app |
|---|---|---|---|
| 1 | `--runtime-args` | always | must precede the others (`ZygoteArguments` requires it, `ZygoteArguments.java:353-360`) |
| 2-3 | `--setuid=<uid>`, `--setgid=<gid>` | always | `app.uid` twice (`Process.start(entryPoint, name, uid, uid, gids...)`, `ProcessList.java:2597`) |
| 4 | `--runtime-flags=<int>` | always | see §6 |
| 5 | `--mount-external-default\|-installer\|-pass-through\|-android-writable` | mountExternal != NONE | from `StorageManagerInternal.getExternalStorageMountMode` (`ProcessList.java:1923`); `NONE` emits nothing |
| 6 | `--target-sdk-version=<n>` | always | `app.info.targetSdkVersion` |
| 7 | `--setgroups=g1,g2,...` | gids non-empty | `computeGidsForProcess` (`ProcessList.java:1809`; `compute_gids_for_process`): permission gids, shared app gid (`50000 + appId-10000`), cache gid (`user*100000 + 20000 + appId-10000`), user gid (`user*100000 + 9997`), storage gids. Isolated processes have `gids == null` |
| 8 | `--nice-name=<process name>` | name != null | `app.processName` |
| 9 | `--seinfo=<s>` | != null | `updateSeInfo(app)` (e.g. `default:targetSdkVersion=35:complete`); selects the SELinux domain via `seapp_contexts` |
| 10 | `--instruction-set=<isa>` | != null | `VMRuntime.getInstructionSet(requiredAbi)` (`arm64`, `x86_64`...) |
| 11 | `--app-data-dir=<dir>` | != null | `app.info.dataDir` |
| 12 | `--invoke-with`, `<wrapper>` (two args) | wrapper != null | only debuggable apps with `lib/wrap.sh`: `/system/bin/logwrapper <nativeLibraryDir>/wrap.sh` (`ProcessList.java:2081`) |
| 13 | `--start-child-zygote` | child zygote | only `startChildZygote` |
| 14 | `--package-name=<pkg>` | != null | `app.info.packageName` |
| 15 | `--is-top-app` | `hostingRecord.isTopApp()` | |
| 16 | `--pkg-data-info-map=<pkg>,<uuid>,<inode>,...` | map non-empty | flattened triples; uuid is the string `null` for internal storage; consumed together with `--bind-mount-data-dirs` for app-data isolation |
| 17 | `--allowlisted-data-info-map=...` | non-empty | same format, for allowlisted packages |
| 18 | `--bind-mount-storage-dirs` | bindMountAppStorageDirs | (note: **before** the data flag; the names differ from the task brief: `Zygote.java:231-243`) |
| 19 | `--bind-mount-data-dirs` | bindMountAppsData | |
| 20 | `--bind-mount-sysprop-overrides` | userdebug/eng + compat override | |
| 21 | `--disabled-compat-changes=c1,c2,...` | non-empty | `app.getDisabledCompatChanges()` (longs) |
| 22 | `android.app.ActivityThread` | always | `processClass` = entry point (`ProcessList.java:2119`) |
| 23 | `seq=<startSeq>` | always for apps | `zygoteArgs = {"seq=" + app.getStartSeq()}` (`ProcessList.java:2597-2602`); `ActivityThread.PROC_START_SEQ_IDENT` |

Never sent by `startViaZygote`: `--capabilities` (the root zygote refuses any, `ZygoteConnection.java:184-190`), `--rlimit=a,b,c` (supported by the parser, unused for apps),
`--preload-*`, `--abi-list` (child zygote extra arg only), `--usap-pool-enabled`. The ABI picks the socket (`openZygoteSocketIfNeeded`, `:1099`); it is not sent.

Golden command for uid 10123, user 0, target SDK 35, seq 114 (test `golden_command_for_a_normal_app`):

```
19\n--runtime-args\n--setuid=10123\n--setgid=10123\n--runtime-flags=23068672\n--mount-external-default\n--target-sdk-version=35\n
--setgroups=50123,20123,1010123,9997\n--nice-name=org.fdroid.fdroid\n--seinfo=default:targetSdkVersion=35:complete\n--instruction-set=arm64\n
--app-data-dir=/data/user/0/org.fdroid.fdroid\n--package-name=org.fdroid.fdroid\n--is-top-app\n--pkg-data-info-map=org.fdroid.fdroid,null,25\n
--bind-mount-storage-dirs\n--bind-mount-data-dirs\n--disabled-compat-changes=1,2\nandroid.app.ActivityThread\nseq=114\n
```
(line breaks inside the block are for reading only; on the wire each argument is one line.)

### Variants

* **Isolated process** (`app.isolated`): uid = isolated uid (99000-99999, or app-zygote range 90000-98999), no `--setgroups`, no `--mount-external-*`, `pkgDataInfoMap`/allowlist forced null,
  otherwise as above; `--nice-name` = process name; package name = the owning package. App-zygote-hosted isolated services go to the app zygote socket.
* **WebView process** (`hostingRecord.usesWebviewZygote()`, `ProcessList.java:2573`, `Process.startWebView` `os/Process.java:773-796`): same builder on the WebView zygote's
  abstract socket (`WebViewZygote.getProcess()`), policy `ZYGOTE_POLICY_FLAG_EMPTY`, no top-app flag, no data-info maps, no bind mounts, extra arg `seq=<n>`; `gid = uid`.
* **App-zygote child** (`usesAppZygote()`, `os/AppZygote.java:132-165`): same builder on the app zygote's abstract socket; `gid = uid`, `isTopApp` passed, data-info maps passed, bind-mount flags all false (the app zygote already did them), policy EMPTY.
* **Starting a child zygote itself** (`ZygoteProcess.startChildZygote`, `os/ZygoteProcess.java:1305-1340`; `AppZygote.connectToZygoteIfNeededLocked` `os/AppZygote.java:190-215`,
  `WebViewZygote` `webkit/WebViewZygote.java:100-125`): sent to the *root* zygote: `processClass` `com.android.internal.os.AppZygoteInit` / `WebViewZygoteInit`, `--start-child-zygote`,
  `--bind-mount-data-dirs`, `targetSdk 0`, no data dir/package, `ZYGOTE_POLICY_FLAG_SYSTEM_PROCESS`, extra args `--zygote-socket=<processClass>/<UUID>` (abstract name),
  `--abi-list=<accepted>`, `--uid-range-start=<n>`, `--uid-range-end=<n>` (`AppSpawn::child_zygote`). The parser rejects `--start-child-zygote` without `--zygote-socket=`. The client then
  connects to that abstract name with retries (50 ms, up to 60 s: `waitForConnectionToZygote`) and sends `--preload-app` for app zygotes.

## 4. USAP pool (optional, documented, minimal client)

When enabled (`usap_pool_enabled`), `shouldAttemptUsapLaunch` (`os/ZygoteProcess.java:529-543`) sends the same command text to a pre-forked unspecialised process through
`/dev/socket/usap_pool_primary|secondary`: a **new connection per launch**, reply is only `int32 pid` (BE), no wrapper byte, then the connection closes
(`attemptUsapSendArgsAndGetResult`, `:493-517`). Conditions: `policy & (SYSTEM_PROCESS | LATENCY_SENSITIVE) == LATENCY_SENSITIVE` and no argument starting with
`--query-abi-list`, `--get-pid`, `--preload-default`, `--preload-package`, `--preload-app`, `--start-child-zygote`, `--set-api-denylist-exemptions`, `--hidden-api-log-sampling-rate`,
`--hidden-api-statslog-sampling-rate`, `--invoke-with`, and no `wrap.<nice-name>` system property (`INVALID_USAP_FLAGS`, `:558`). Failure falls back to the regular socket.
Rust: `command_supported_by_usap`, `policy_specifies_usap_pool_launch`, `spawn_via_usap`. Our server may simply never use it (the zygote works without).

## 5. What the zygote does with the command (server side, `parse_request`, `FakeZygote`)

`ZygoteArguments.parseArgs` (`ZygoteArguments.java:130-380`) is ported flag-for-flag: `--runtime-args`, `--setuid=`, `--setgid=`, `--target-sdk-version=`, `--runtime-flags=`, `--seinfo=`,
`--capabilities=<eff>[,<perm>]` (`Long.decode`), `--rlimit=<t>,<soft>,<hard>` (repeatable), `--setgroups=`, `--invoke-with <w>`, `--nice-name=`, `--mount-external-*`, `--query-abi-list`,
`--get-pid`, `--boot-completed`, `--instruction-set=`, `--app-data-dir=`, `--preload-app <b64>`, `--preload-default`, `--start-child-zygote`, `--set-api-denylist-exemptions ...`,
`--hidden-api-log-sampling-rate=`, `--hidden-api-statslog-sampling-rate=`, `--package-name=`, `--usap-pool-enabled=`, `--is-top-app`, `--disabled-compat-changes=`, `--pkg-data-info-map`,
`--allowlisted-data-info-map`, `--bind-mount-storage-dirs`, `--bind-mount-data-dirs`, `--bind-mount-sysprop-overrides`. Duplicate singletons throw; the first unrecognised argument ends flag
parsing and, with everything after it, becomes `mRemainingArgs` (`["android.app.ActivityThread", "seq=114"]`). Precedence of handling: boot-completed, abi query, pid query,
usap/denylist/hidden-api, preload-default, preload-app, then fork. For a fork: capabilities must be zero; `uid >= 1000` for a system peer; missing uid/gid default to the peer's;
`--invoke-with` is allowed from a non-root peer only if the runtime flags include `DEBUG_ENABLE_JDWP` or `DEBUG_ENABLE_PTRACE` (`Zygote.java:1017, 1092`; `check_spawn_security`).
A violation throws `ZygoteSecurityException` (the connection is dropped, no reply).

Fast path: if the peer is uid 1000, there is no `--invoke-with`, `--start-child-zygote` or `--capabilities`, a `wrap.<nice-name>` property is unset and `--setuid >= 1000`, the zygote forks natively and repeatedly
(`nativeForkRepeatedly`, `ZygoteCommandBuffer.cpp:455-`); same wire, only faster.

## 6. `--runtime-flags` (`Zygote.java:67-130`, built in `ProcessList.java:1940-2040`)

Bits (`zygote::runtime_flags`): JDWP 1, CHECKJNI 2, ASSERT 4, SAFEMODE 8, JNI_LOGGING 16, GENERATE_DEBUG_INFO 32, ALWAYS_JIT 64, NATIVE_DEBUGGABLE 128, JAVA_DEBUGGABLE 256, DISABLE_VERIFIER 512,
ONLY_USE_SYSTEM_OAT_FILES 1024, GENERATE_MINI_DEBUG_INFO 2048, hidden-API policy `policy << 12` (mask `3 << 12`), PROFILE_SYSTEM_SERVER `1<<14`, PROFILE_FROM_SHELL `1<<15`,
USE_APP_IMAGE_STARTUP_CACHE `1<<16`, IGNORE_APP_SIGNAL_HANDLER `1<<17`, DISABLE_TEST_API_ENFORCEMENT_POLICY `1<<18`, memory tag level `<<19` (mask 2 bits: 0 none, 1 TBI, 2 async, 3 sync),
GWP-ASan level `<<21` (0 never, 1 lottery, 2 always, 3 default), NATIVE_HEAP_ZERO_INIT `1<<23`, PROFILEABLE `1<<24`, PTRACE `1<<25`, ENABLE_PAGE_SIZE_APP_COMPAT `1<<26`.
A debuggable app (`FLAG_DEBUGGABLE`) gets JDWP | PTRACE | JAVA_DEBUGGABLE | CHECKJNI; `FLAG_VM_SAFE_MODE` gives SAFEMODE; `isProfileableByShell` PROFILE_FROM_SHELL; `isProfileable` PROFILEABLE; the hidden API policy
comes from `ApplicationInfo.getHiddenApiEnforcementPolicy()`. The memory-safety bits come from `Zygote.getMemorySafetyRuntimeFlags` (not read: UNVERIFIED; 0 is always accepted).
For a plain release-style app on this rig a value of `0` or `hidden-api-policy<<12` is enough.

## 7. What the new process does (app side), and what rbserver must have ready

After the zygote forks (`forkAndSpecialize` or the native fast path: setuid/setgid/setgroups, SELinux context from `--seinfo`, mounts from the data-info flags, cgroups, rlimits, `--nice-name` as process name):

1. `handleChildProc` (`ZygoteConnection.java:507-545`) -> `ZygoteInit.zygoteInit(targetSdk, disabledCompatChanges, remainingArgs, null)` (`ZygoteInit.java:973`):
   `RuntimeInit.redirectLogStreams()`, `RuntimeInit.commonInit()` (uncaught-exception handler, `persist.sys.timezone`, user agent, `TrafficStats` socket tagger; `RuntimeInit.java:233`),
   `nativeZygoteInit()` (opens `/dev/binder` and **starts the app's binder thread pool**), then `RuntimeInit.applicationInit` (`:371`: `VMRuntime.setTargetSdkVersion`,
   `setDisabledCompatChanges`, `findStaticMain(args.startClass = "android.app.ActivityThread", args.startArgs = ["seq=114"])`).
2. `ActivityThread.main(args)` (`app/ActivityThread.java:9238`): `Environment.initForCurrentUser()`, `initializeMainlineModules()`, `Looper.prepareMainLooper()`, parses `seq=<n>` into `startSeq`,
   `new ActivityThread().attach(false, startSeq)`.
3. `attach` (`:9057`): `RuntimeInit.setApplicationObject(mAppThread.asBinder())`, `ActivityManager.getService()` (servicemanager name `"activity"`), then synchronous
   **`IActivityManager.attachApplication(IApplicationThread mAppThread, long startSeq)`**, then `Looper.loop()`.

What rbserver must provide for that first conversation, in order:
* servicemanager (the binder context manager) running, and **`"activity"` registered** (`IActivityManager`, descriptor `android.app.IActivityManager`) before the first spawn; the pid/uid of the `attachApplication` caller are matched against the
  pending start (`app.getStartUid() == callingUid && app.getStartSeq() == startSeq`), so the server records `(pid from the zygote reply, uid, seq)` *before* the app can reach it (the app may call before the zygote's pid reply is read; AMS handles
  that by looking up `mPendingStarts` by seq, `AMS.java:4642-4660`).
* On `attachApplication`: `linkToDeath` the `IApplicationThread` proxy, then send `bindApplication` (`appinfo.md` §4) with a valid `ApplicationInfo`, `Configuration`, `CompatibilityInfo`, the `ApplicationSharedMemory` fd with exactly `SDK_FEATURE_COUNT`
  features, and the services map. The binder call is `oneway`.
* Services the app then needs immediately (`handleBindApplication`): `"package"` (`IPackageManager`), `"connectivity"` (a stub is tolerated), `"content_capture"` if registered, `"activity"` for `finishAttachApplication`,
  `IActivityManager.getContentProvider`/`publishContentProviders` if the manifest has providers, and later `"window"`, `"display"`, `"input_method"`, `"input"`, `"notification"`, `"appops"`, `"permissionmgr"` as activities start.
* On `finishAttachApplication(startSeq, timestampApplicationOnCreateNs)`: now start the pending component (`scheduleTransaction(ClientTransaction[LaunchActivityItem, ResumeActivityItem])`, `scheduleCreateService`, `scheduleReceiver`).
* Death: the zygote child is a child of the *zygote*, not of rbserver; track death through `linkToDeath` on the app's `IApplicationThread` binder (and pidfd/`waitid` if a pid reaper is wanted).

## 8. UNVERIFIED

1. Native fork internals not read: SELinux context assignment from `--seinfo`, bind-mount staging for `--pkg-data-info-map` (needs `/data_mirror`, vold-prepared `/data/user/<u>/<pkg>` inodes matching the sent inode), cgroup/task-profile setup.
   Everything the rig must provide for those is not derived here.
2. Numeric values of `IVold.REMOUNT_MODE_*` (only flag text is sent; `MountExternal` has no numeric form) and of memory-safety runtime flags composed by `Zygote.getMemorySafetyRuntimeFlags`.
3. USAP behaviour was derived from the Java client only (the server half is native, `com_android_internal_os_Zygote.cpp`, not read). `spawn_via_usap` is tested against the fake only.
4. The exact socket permission/SELinux label needed for rbserver (uid 1000) to `connect()` in the VM rig; not testable here (no phone, no VM).
5. Zygote startup without `--start-system-server` is derived from `ZygoteInit.main`; it has not been run.
6. (Settled) any exception while handling a command makes the zygote close that connection without a reply (`ZygoteServer.java:548-562`); `FakeZygote::serve` returns the error instead.
7. Start-sequence race: whether a real AMS-equivalent can rely on `attachApplication` arriving after the zygote reply (it cannot; see §7) was concluded from `attachApplicationLocked`'s `mPendingStarts` fallback.

## 9. Rust API map

| Need | Rust |
|---|---|
| build the argument list | `AppSpawn::app(...)` / `AppSpawn::child_zygote(...)` / struct literal, `to_args()`, `to_command()` |
| gids for `--setgroups` | `compute_gids_for_process` |
| talk to a zygote | `ZygoteClient::{connect_path, connect_abstract, from_stream}`, `spawn`, `spawn_args`, `query_abi_list`, `get_pid`, `preload_default`, `preload_app`, `boot_completed`, `set_api_denylist_exemptions`, `set_hidden_api_log_sampling_rate` |
| framing | `encode_command`, `read_command` (`MAX_COMMAND_BYTES`) |
| parse / serve (tests, fake zygote) | `parse_request` -> `ZygoteRequest` / `SpawnRequest`, `check_spawn_security`, `FakeZygote::serve` |
| USAP | `command_supported_by_usap`, `policy_specifies_usap_pool_launch`, `spawn_via_usap` |
| `--preload-app` payload | `base64_encode`/`base64_decode`, `ApplicationInfo::write_to_parcel` bytes |
