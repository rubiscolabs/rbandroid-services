# Booting the real Android 16 userland with Rubisco services (rbinit)

Result: **stages 1-5 work** in the rootless VM rig. The real zygote (no `system_server`) is started by `rbinit`, our `rbsm` +
`rbserver` answer binder, the real zygote forks a real APK process, and with a throwaway `IActivityManager` test double the
app's `Application.onCreate` runs. Everything below was produced by `tools/android/boot/run-stage.sh N` (about 5 s per run).

The same stages also run **without the VM**, in a rootless sandbox on the bare-metal host (host GPU, faster): `RB_RUNNER=native tools/android/boot/run-stage.sh N`,
see `docs/NATIVE.md`.

```
tools/android/boot/run-stage.sh 1     # environment (mounts, props, linkerconfig, classpaths, logd) + checks with real toybox/getprop/log
tools/android/boot/run-stage.sh 2     # + the real zygote, handshake as uid 1000
tools/android/boot/run-stage.sh 3     # + rbsm (tracing) + rbserver, checked with the real `service`/`cmd` (libbinder)
tools/android/boot/run-stage.sh 4     # + test APK installed, app process forked by the zygote, attachApplication seen
tools/android/boot/run-stage.sh 5     # + IActivityManager/display/package/... test doubles: Application.onCreate runs
   options: --fresh-data (new /data disk) --keep S (keep VM S seconds, dumps the zygote's own view) --mem MB
```

Inputs: `android/work/android-root.ext4` (built by `tools/android/smoke.sh`, mounted by the rig at `/mnt/data`, `snapshot`: nothing is
written to it), `tools/android/boot/work/data.ext4` (persistent rw 3 GB ext4, `/data`), the test APK built by
`tools/android/boot/build-apk.sh` (SDK tools only: `aapt2`, `javac --release 17`, `d8`, `zipalign`, `apksigner`; `hello-apk/`).
Nothing in `tools/vm` was changed. Code: `crates/rbinit` (`android_fs.rs` stage 1, `svc.rs` process/namespace plumbing, `rc.rs` init-rc
subset, `logd.rs`, `smtrace.rs`, `amdouble.rs` stage-5 doubles, `boot.rs` stages), bins `rbinit`, `rblogd`, `rbsmtrace`.

## What rbinit does (stage 1, 0.15 s)

1. `unshare(NEWNS|NEWPID|NEWUTS|NEWIPC)`, fork: rbinit is pid 1 of its pid namespace (reaps children).
2. Bind-mount the rootfs (`/mnt/data` -> `/aroot`), `/system /system_ext /product /vendor /apex /system_dlkm` read-only. (Flattened APEXes are
   plain directories `/apex/<name>` + `<name>@<ver>` symlinks, as extracted; no apex bind mounts are needed: linkerconfig, ART, bionic accept it.)
3. `/dev` tmpfs + char nodes (null zero full random urandom kmsg tty console ptmx fuse tun hwrng), devpts, `/dev/shm`, `/dev/socket`, proc, sysfs,
   `/tmp`, `/linkerconfig`, `/mnt`, `/storage` tmpfs, cgroups, **binderfs** at `/dev/binderfs` with symlinks `/dev/binder /dev/hwbinder /dev/vndbinder`.
4. `rblogd` thread on `/dev/socket/logdw` (liblog datagram + SO_PASSCRED pid), started before anything that logs.
5. `/data` from the rw disk (`mode 0771 system:system`).
6. Properties: `rbprops::PropertyService::from_dirs(/aroot, /aroot/dev/__properties__)` (serialized layout, `property_info` + per-context
   files; verified with the REAL `getprop`/`setprop` of this image: 334/334 properties listed, `setprop` through `/dev/socket/property_service`
   visible to `getprop`) and `androidboot.*` from a fake cmdline (`androidboot.hardware=ranchu`).
7. The REAL `/system/etc/init/hw/init.rc` + `/init.environ.rc` are parsed (`rc.rs`) and the filesystem commands of `on early-init`, `on init`,
   `on post-fs-data` executed (`mkdir chmod chown symlink write copy mount export setrlimit`): 377 commands run, 85 fail harmlessly (kernel/hardware knobs
   the VM lacks, grouped in the output); `start/exec_start/restorecon/...` are ignored. This yields `/data/**`, `/dev/cpuset/**`, `/mnt/**`, `/data_mirror`,
   the exports `ANDROID_ROOT ANDROID_ASSETS ANDROID_DATA ANDROID_STORAGE ANDROID_ART_ROOT ANDROID_I18N_ROOT ANDROID_TZDATA_ROOT EXTERNAL_STORAGE ASEC_MOUNTPOINT ...`.
   Plus vold's `init_user0` equivalent (`/data/data`, `/data/user/0 -> /data/data`, `user_de/0`, `misc_ce/0`, `system_ce/0`, ...).
8. `/apex/com.android.runtime/bin/linkerconfig --target /linkerconfig` (real, as init) -> 30 entries incl. the 244 KB `ld.config.txt`.
9. `/apex/com.android.sdkext/bin/derive_classpath /data/system/environ/classpath` run as uid 1000 gid 1000 groups {1000,1065}: **works** (exit 0) once logd
   exists: it gives BOOTCLASSPATH (46 jars in the real order), DEX2OATBOOTCLASSPATH (14), SYSTEMSERVERCLASSPATH, STANDALONE_SYSTEMSERVER_JARS. (The
   rootfs worker's SIGABRT was the missing logd/`/data/system/environ`.) `classpaths.env` is only a fallback (`--classpaths-env`).
10. The long-lived **Android mount namespace** (holder process) all Android processes `setns` into (see requirement R7).

Checks (all `CHECK ok`): toybox runs; `getprop ro.build.version.sdk` = 36; 334 props; `ro.zygote=zygote64`; setprop round trip; env has ANDROID_*/BOOTCLASSPATH;
cgroup dirs; liblog message reaches rblogd; maps paths are root-relative.

## Stage 2: zygote (1.5 s to the select loop; 0.5 s with warm cache)

`/system/bin/app_process64 -Xzygote /system/bin --zygote --socket-name=zygote` (no `--start-system-server`), root, groups {0, 3009 readproc, 1065},
sockets `zygote` and `usap_pool_primary` (0660 root:system) passed as `ANDROID_SOCKET_<name>` fds 100/101, env = init env + classpaths, stdio = /dev/null.

Evidence (rblogd): `AndroidRuntime START com.android.internal.os.ZygoteInit uid 0`, `Using default boot image`, `Zygote: Preloading classes...`,
`...preloaded 18802 classes in 397ms`, `Preloading resources`, `Called ZygoteHooks.endPreload()`, `Zygote: Accepting command socket connections`;
`rbinit zyclient` as **uid 1000** (`rbabi_app::zygote::ZygoteClient`): `--query-abi-list -> ["x86_64","arm64-v8a"]`, `--get-pid -> 37`,
`--preload-default -> false (already preloaded)`. **A boot image DOES ship**: `/system/framework/x86_64/boot*.{art,oat,vdex}` (ANDROID_ROOTFS.md says no);
ART uses it with no `-Ximage` (default boot image), so no dex2oat/odrefresh/dalvik-cache is needed at all.

## Stage 3: rbsm + rbserver

`rbsmtrace` (rbsm behind a logging wrapper, `smtrace.rs`) becomes the context manager of `/aroot/dev/binderfs/binder`, then `rbserver` registers 145
services. Checked with the REAL libbinder tools: `service list` -> `Found 145 services` with interface descriptors; `service check activity` -> `found`.
Two things the real client needed (R5, R6 below), one is a bug in rbsm (B1).

## Stage 4: first real app process (a real APK forked by the real zygote)

`rbinit sysserver` (uid 1000) sends the zygote command (`--setuid=10000 ... android.app.ActivityThread seq=1`); the zygote forks pid 86 in 5 ms
(`Zygote: Forked child process 86`, `Process 86 created for com.rubisco.test.hello`). Evidence on rbserver:

```
[rbsm]      sm checkService2 "activity" uid=10000 pid=86 -> found
[rbserver]  UNIMPLEMENTED activity (android.app.IActivityManager) code=29 oneway=false uid=10000 pid=86   <- attachApplication
```
**The app performs exactly ONE ServiceManager lookup before attaching: `"activity"`** (via `ServiceManager.getService -> checkService2`), then
`IActivityManager.attachApplication(IApplicationThread, long startSeq)` (code 29, sync). With only the catch-all stub the app dies with
`UnsupportedOperationException: activity: transaction 29 is not implemented` and then tries `handleApplicationCrash` (code 16).

## Stage 5: Application.onCreate (throwaway test doubles, NOT the real cores)

`amdouble.rs`: `IActivityManager` (attachApplication -> `IApplicationThread.bindApplication` built with rbabi-app/rbabi-intent, finishAttachApplication,
checkPermissionForDevice) and small `display`, `package`, `connectivity`, `network_management` doubles registered over rbserver's stubs by `rbinit sysserver`.
Evidence: `RbHello: Application.onCreate pkg=com.rubisco.test.hello uid=10000 pid=86 process=com.rubisco.test.hello`,
`RbHello: wrote /data/user/0/com.rubisco.test.hello/files/hello.txt`, the file content on disk, and `finishAttachApplication(startSeq=1, ...)` arriving.

### Timeline: what the real framework asks (the list the real service cores must answer first)

Names verified against the `IActivityManager.aidl`/`IPackageManager.aidl`/... declaration order (code = index from 1) and the app's own stack traces.

| # | service lookup (`checkService2`) | transaction (code = method) | needed for / reply the app required |
|---|---|---|---|
| 1 | `activity` | `IActivityManager` 29 `attachApplication(IApplicationThread, long)` | sync; reply = void; then send **bindApplication** (oneway, code 5 of IApplicationThread) |
| - | (bindApplication arg checks in the app, no service) | | `applicationSharedMemoryFd` features cache must have exactly **188** entries (`SystemFeaturesCache`: "expected 188"); `compatInfo.cameraCompatibilityInfo` must be non-null (all -1/false); `coreSettings` must be `{"0": {}}` (device-aware: `mCoreSettings.getBundle("0")`) incl. the Android 16 `mHasIntent` word |
| 2 | `display` | `IDisplayManager` 43 `getPreferredWideGamutColorSpaceId`, 58 `getOverlaySupport` (null ok), 1 `getDisplayInfo(0)` (x3, needs a real DisplayInfo), registerCallback(WithEventMask) 4/5 | `DisplayManagerGlobal`, `ResourcesManager.getDisplayMetrics` |
| 3 | `network_management` | `INetworkManagementService` 21 `setUidCleartextNetworkPolicy` | `StrictMode.setVmPolicy` |
| 4 | `package` | 111 `notifyDexLoad` (oneway), 20 `getPackagesForUid`, 9 `getApplicationInfo` (x2), 3 `getPackageInfo` (needs PackageInfo + ApplicationInfo) | `setupGraphicsSupport`, `LoadedApk.initializeJavaContextClassLoader` |
| 5 | (`activity`) | 273 `reportOptimizationInfo` (oneway), 263 `checkPermissionForDevice("android.permission.STATUS_BAR_SERVICE")` x2 -> int | `ContextImpl.createAppContext/isSystemOrSystemUI` |
| 6 | `connectivity` | `IConnectivityManager` 32 `getProxyForNetwork` (null = no proxy) | `ConnectivityManager.getDefaultProxy` in handleBindApplication |
| 7 | `netstats` | (lookup only; no transaction seen yet) | `TrafficStats`/`NetworkStats` init |
| 8 | (app) | **Application class instantiated, `Application.onCreate` runs** | |
| 9 | `activity` | 31 `finishAttachApplication(startSeq, onCreateNs)` | the point at which the server may launch the pending component |
| 10 | `content_capture` | `IContentCaptureManager` 12 `registerContentCaptureOptionsCallback` (oneway) | after onCreate |

Not needed yet for a plain Application: `window`, `input_method`, `notification`, `appops`, `permissionmgr`, `connectivity` beyond the proxy call, content providers
(the test app has none). Activities will add `activity_task`, `window` (`IWindowSession` via `openSession`), `input`, `display` callbacks, `IApplicationThread.scheduleTransaction`.

## What the Android runtime needs from its environment (evidence of each)

| # | requirement | revealed by |
|---|---|---|
| R1 | `/dev/__properties__` in the **serialized** layout (`property_info` + area files), root-owned, built by rbprops; props from the partitions' `build.prop`s; **`ro.zygote`**, `ro.hardware`, `ro.product.cpu.abilist64` | zygote/app_process exit silently or `ro.product.cpu.abilist64 is not expected to be empty` without; real `getprop` reads our area (334/334) |
| R2 | `/dev/binder` (symlink to a binderfs node, mode 0666) | `Binder driver '/dev/binder' could not be opened. Terminating.` |
| R3 | `/dev/socket/logdw` listener (datagram, passcred) | without it all liblog output is lost; `derive_classpath` aborted blind; the whole debugging loop |
| R4 | `/apex/apex-info-list.xml` (present in the image; rbinit regenerates it from `apex_manifest.pb` if missing) | linkerconfig emits no per-apex namespaces, `libnativehelper.so not found` |
| R5 | property **`servicemanager.ready=true`** after the service manager serves | real libbinder `BackendUnifiedServiceManager`: `Waited for servicemanager.ready for a second, waiting another...` forever (every `service`/`cmd`/app lookup hangs) |
| R6 | the zygote's sockets bound at their **in-namespace path** (`/dev/socket/zygote`) and passed as `ANDROID_SOCKET_zygote/usap_pool_primary` | libcutils `android_get_control_socket` compares `getsockname` with `/dev/socket/<name>`: bound as `/aroot/dev/socket/zygote` it fails: `Zygote: Unable to fetch Zygote socket file descriptor` (rbinit creates them after entering the namespace in `pre_exec`) |
| R7 | Android processes must see the Android root as their real root (a long-lived mount namespace with the rootfs moved over `/`, joined with `setns` + `fchdir`/`chroot`); a plain chroot or a per-process pivot_root is NOT enough | zygote abort at first fork: `JNI FatalError: Not allowlisted (4): /aroot/sys/kernel/tracing/trace_marker` (`/proc/self/fd` paths), then `/trace_marker` with a per-process namespace (the zygote itself `unshare`s) |
| R8 | the zygote's stdin/stdout/stderr = `/dev/null` (as init) | `Unsupported st_mode for FD 62: FIFO` (fds 62/63 are dups of stdout/err pipes) at the first fork |
| R9 | `/sys/fs/cgroup` cgroup2 with directories **`apps`** and **`system`** (owner system) | app fork abort: `libprocessgroup: Failed to make and chown /sys/fs/cgroup/apps/uid_10000` / `createProcessGroup(10000, 0) failed: No such file or directory` |
| R10 | `/data/data/<pkg>` (0700 app uid), `/data/user_de/0/<pkg>`, `/data/app/<pkg>/base.apk` (world readable), `/data/user/0 -> /data/data` (what installd/vold do) | `ContextImpl: Failed to ensure /data/user_de/0/<pkg>/code_cache`, app cannot write its files dir |
| R11 | `derive_classpath` output exported (BOOTCLASSPATH etc.) to every Android process | not tested without (the ART boot classpath comes from it; derive_classpath is the real source) |
| R12 | `/data/dalvik-cache` NOT required (boot image ships); `dex2oat64`/`odrefresh` never ran | zygote log `Using default boot image`, 397 ms preload |
| R13 | `/proc/sys/vm/...` writes etc. are optional | 85 failing rc commands, none matter |

Observed and harmless (documented, not fixed): `userfaultfd: MOVE ioctl seems unsupported` (ART CMC GC falls back; kernel 7.3 lacks UFFDIO_MOVE here),
`Unexpected CPU variant for x86: x86_64`, `Activation of cgroup controller +memory failed in path /sys/fs/cgroup/apps/uid_10000: ENOENT`,
`PlatformAconfigPackage ... Fail to mmap storage` / `FeatureFlagsImplExport ... package not found` (no aconfig storage files: flags read as defaults),
`idmap2: failed to find resource` (zygote preload, overlays), `crash_dump64: failed to connect to tombstoned` (no tombstoned), `failed to raise ambient capability`
(crash_dump as non-root). **cpuset v1 cannot be mounted**: host kernel has `# CONFIG_CPUSETS_V1 is not set`, so `/dev/cpuset` is a plain tmpfs directory tree
(`cgroups.json` asks for a v1 cpuset hierarchy); libprocessgroup continues without error in these runs. `/proc` is mounted without `hidepid`.

## Bugs/findings for other workers (found by running real Android)

* **B1 rbsm (`crates/rbsm/src/lib.rs`, `GET_SERVICE2`/`CHECK_SERVICE2`)**: a parcelable *return value* is written with a leading non-null marker
  (`[exception 0][1][union tag 0][1][size]...`; Java `writeTypedObject`, C++ `writeParcelable`). rbsm omits the first `1`, so real libbinder/Java read the tag `0` as
  "null" and **every lookup silently fails** (`service check activity: not found`, `Service.get` returns null). Fix: `reply.write_i32(1)` right after `write_no_exception()`.
  Proven on a patched copy; `smtrace.rs` carries the same workaround, so the stages pass either way.
* **B2 rbserver roster**: descriptors of some entries are wrong (`display` is registered with `android.content.pm.IPackageManager`; `network_management` has `""`;
  `service list` shows `[]` for many). `INTERFACE_TRANSACTION` answers come from the roster.
* **B3 rbabi-app `CompatibilityInfo::default_info`**: `camera_compatibility_info` is `None`; the real default is `Some{-1,false,false,-1,false}`: with `None` the app NPEs in
  `CameraCompatibilityInfo.isCameraCompatModeActive` inside `bindApplication`.
* **B4 rbabi-app/bindapp**: `RawBundle::empty()` is not a valid `coreSettings` for Android 16: it must be `{"0": Bundle}` (device-aware core settings); a hand-built bundle
  without the `mHasIntent` word after the body desynchronises the parcel (the app skips 16 bytes: `Attempt to read or write from protected data ... NPE FileDescriptor.getInt$`).
  `SDK_FEATURE_COUNT` is **188** in this image.
* **B5 docs/ANDROID_ROOTFS.md**: "No boot image is shipped" is wrong (see stage 2); "`derive_classpath` aborts" is only due to no logd.
* **B6 rbsm/rbserver have no per-lookup log**; `smtrace.rs` is a drop-in wrapper (`rbsmtrace`) that logs every call with uid/pid.

## Blockers / limits

None blocking stages 1-5. Not done: real `system_server`-independent services beyond the doubles; `finishAttachApplication` is accepted but no component is
launched afterwards (that is the real rbproc/rbtask work); no Activity was started (the declared `HelloActivity`/`HelloService` are unused); `hidepid`, SELinux,
`/mnt/user/0` storage emulation, USAP pool (disabled by prop), 32-bit zygote and arm64 native bridge are untested.

## Next steps for the lead

1. Apply B1 in rbsm (one line) and drop the workaround in `smtrace.rs`/`run-stage.sh` (`RB_SM_BIN` overrides the service manager binary).
2. Replace the doubles in `amdouble.rs` one by one by the real cores (`activity` first: attachApplication/bindApplication/finishAttachApplication;
   `package` getPackageInfo/getApplicationInfo/getPackagesForUid; `display`), re-running `run-stage.sh 5` as the regression test; extend the test APK's Service/Activity.
3. Record real conversations: rbtap can replace `rbsmtrace` as context manager (same binder device path).
