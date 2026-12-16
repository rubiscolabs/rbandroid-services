# rbserver: the composition root (what runs, who calls whom, in which order)

`crates/rbserver` is `system_server` as ONE process: every Rust service of this repository is a library hosted by it,
wired to the others through the traits of the adapters (`crates/rbserver/src/system.rs` is the whole wiring, in startup order).
Inside the Android root it runs as **uid 1000 with system_server's capabilities** (`rbinit` spawns it, see `docs/BOOT.md`),
options `--device /dev/binder --data /data --root /` (`--stubs` = the catch-all roster only, what stages 1-4 use).

```
 app processes (real ART + framework.jar)                         shell (client of the bring-up: rbtest, uid 2000)
        |  binder                                                         |  binder
        v                                                                 v
 servicemanager (rbsm, outside the Android root) <------ addService ----- rbserver  ------ rbinstalld (root, own process)
                                                                          |
   +------------+-----------+------------+------------+--------------+----+--------------+------------+
   | permission | package   | activity   | window +   | activity_task| input_method      | notification|
   | (rbsvc-perm| (rbsvc-pm)| (rbsvc-am) | display    | (rbsvc-task) | (rbsvc-ime)       | (rbsvc-     |
   |  5 faces)  |           | + rbpi     | (rbsvc-    |              |                   |  notify)    |
   |            |           | (PI, URI)  |  window)   |              |                   |             |
   +------------+-----------+------------+-----+------+--------------+-------------------+-------------+
   rbmisc tables (24 ifaces) + networking faces (8) + system_config  = `facade::TableFace`     rbsf (SurfaceFlinger) + rbinput (dispatcher)
   every other roster name = the catch-all `UnimplementedService` (logs `UNIMPLEMENTED name (descriptor) code=N ...`)
```

## 1. Who implements which seam

| seam (defined by) | implemented by | where |
|---|---|---|
| `rbsvc_am::PackageQuery` (resolve service/provider, application info, manifest receivers, `isProtectedBroadcast`, package state) | package manager (`rbsvc-pm` `Shared::with_pm`) | `pmglue.rs` `Pkgs` |
| `rbsvc_task::PackageResolver` (resolve/query activities, packages for uid) | package manager | `pmglue.rs` `Pkgs` |
| `rbsvc_am::PermissionQuery` (`checkPermission`, gids, background-start exemption, mount external) | permission service (`rbperm` through `PermService`) | `permglue.rs` `AmPerms` |
| `rbsvc_pm::PermissionHost` (grants, gids, granted permissions, uid checks) | permission service | `permglue.rs` `PermGlue` (grants are queued, see 3) |
| `rbsvc_pm::BroadcastSink` (PACKAGE_* broadcasts, kill app) | activity manager (`Core::broadcast_from_system`, `force_stop_package`) | `amglue.rs` `PmBroadcasts` |
| `rbsvc_pm::InstalldApi` | `rbinstalld` over binder (`installd` service), decorated to tell rbpi's URI grants about `clearApplicationUserData` | `system.rs` `wait_installd`, `pienv.rs` |
| `rbsvc_pm::PendingIntentSender` | rbpi `PmSender` (installer status through real PendingIntents), late-bound | `pienv.rs` `LatePmSender` |
| `rbsvc_pm::ShellPrompt` | default: none, the request is logged and stays pending (`NoShellPrompt`); `--shell-bus`: the shell bridge (dialog over D-Bus) | `system.rs`, section 7 |
| `rbsvc_am::ProcessEventsSink` | `TaskBridge`: `process_ready` -> `TaskService::process_attached`, death, start failure; uid state -> rbperm | `amglue.rs` |
| `rbsvc_task::ProcessStarter` (rbtask's `StartProcess` effect) | activity manager `ProcessDirectory::start_process` (`Stores::put_app` + `HostingRecord`) | `amglue.rs` `TaskStarter` |
| `rbsvc_task::WmHooks` (activity tokens, visibility) | window manager (`WindowService::with_wm`: `add_app_token`, `set_app_visibility`, `set_focused_app`) | `wmglue.rs` `WmGlue` |
| `rbsvc_task::ShellTasks` (one task = one window) | window manager (`set_task`, `focus_task`, `remove_task`): the "shell" of tasks is automatic; with `--shell-bus` also the bridge (`TasksTee`: WmGlue first) | `wmglue.rs` `WmGlue`, section 7 |
| `rbsvc_task::PermissionChecker`, `rbsvc_ime::PermissionChecker` | permission service | `permglue.rs` `PermGlue` |
| `rbsvc_window::CallerInfoSource` | package + permission services | `wmglue.rs` `Callers` |
| `rbsvc_window::ShellHost` (= `rbshell_api::ShellHost`) | `AutoShell`: logs every rbwm shell effect (`rbserver: shell: ...`) and feeds the Wayland window directory; with `--shell-bus` `HostTee { AutoShell, bridge }` | `wmglue.rs`, `shellglue.rs` |
| `rbsvc_window::SurfaceProvider` | `rbsf` through its binder (`createConnection`, `ISurfaceComposerClient.createSurface`), one container layer per task | `sfglue.rs` `SfSurfaces` |
| `rbsvc_window::InputHost` | `rbinput::Dispatcher` on its own thread (channels, window list rebuilt from rbwm, focus) | `inputglue.rs` `InputGlue` |
| `rbsvc_ime::WmEnv`, `WindowTokens` | window manager (`has_input_method_client_focus`, `binder_id` as `WindowToken`) | `wmglue.rs` `ImeEnv`/`ImeTokens` |
| `rbsvc_ime::ShellKeyboard` | `LogKeyboard`: logs, connects on `bind`; with `--shell-bus` the bridge (the shell's keyboard) | `imeglue.rs`, section 7 |
| `rbsvc_notify::env::{PackageSource, PermissionSource, PendingIntentSender}` | package service, permission service, rbpi `NotifySender`; the rest `StaticEnv` defaults | `notifyglue.rs` |
| `rbpi UriSvcEnv` / `UriEnv` (provider lookup, package uid, permission checks, uid of an `IApplicationThread`) | package, permission and activity services | `pienv.rs` `UriEnvImpl` |
| `rbpi ActivityLauncher` | `rbpi::svc::TaskBridge` over `TaskService` | `system.rs` |
| `rbsvc_perm::ProcessKiller` | activity manager (`kill_pids` of the uid's pids) | `amglue.rs` `AmKiller` |
| `rbsvc_am::BootInfo` | `DefaultBootInfo` with `coreSettings` corrected | `amglue.rs` `BootInfo` |
| `rbsvc_am::{ProcessStarter,KernelOps,Scheduler,Clock}` | `ZygoteProcessStarter(/dev/socket/zygote)` (works because rbserver is uid 1000), `LinuxKernelOps`, `ThreadScheduler`, `SystemClock` | `system.rs` |

## 2. Startup order and threads

1. `main`: `ProcessState::open(device, 31)`, thread pool (31 binder threads). 2. permission service (129 sysconfig XMLs). 3. package manager
(waits up to 10 s for `installd`), boot scan, `PermGlue::sync_all`. 4. activity manager (`install` registers `activity`, `permission`,
`processinfo` + dump binders). 5. `rbsf` (+ its vsync thread), window/display. 6. `activity_task` (+ timer thread), rbpi (`uri_grants`, handlers
into the activity manager). 7. input method, `com.rubisco.InputShell`, notification. 8. rbmisc/rbnet faces. 9. the rest of the roster as stubs, `systemReady`,
`sys.boot_completed=1` through the property socket. `SYSTEM READY after ...` is printed last; `rbinit` waits for that line.

Threads: binder pool (31); `rbam-timer` (activity manager deadlines); `rbtask` timer; `rbsf-vsync` (60 Hz: `vsync`, presents, instant buffer release);
`rbinput` (owns the `Dispatcher`: commands over an mpsc channel, 2 ms poll of the channels); `rbpi-persist` (10 s debounce of URI grants);
rbsvc-perm / rbsvc-ime / rbsvc-window spawn short-lived timer threads. Process death: every adapter links to death on the binders it keeps.

## 3. Lock ordering (write new code against this)

`ActivityManager.State` -> `PackageManager` -> `PermService` -> (nothing). Nobody holds a lower lock while taking a higher one:

* The activity manager calls `PackageQuery`/`PermissionQuery` **under its state lock**: both only take the package-manager or permission lock and never
  call back into the activity manager. `BootInfo::common_services` does a servicemanager lookup under it (rbsm never calls back).
* The package manager calls `InstalldApi` and `PermissionHost` **under its lock** (installd is another process; the permission service never calls the package
  manager). Everything that calls *out* (broadcasts, kills, status receivers, the prompt) is queued and delivered after the lock is released
  (`Shared::flush`). `PermGlue::grant_permissions` therefore only queues; `PmBroadcasts::broadcast` (lock released) calls `PermGlue::sync`, which takes the
  package lock to read the manifest and then calls the permission service.
* The permission service delivers its effects (kill uid, callbacks) after releasing its lock; `AmKiller` then takes the activity manager's state lock. Never
  call the permission service from inside an activity-manager effect while holding a lock of yours.
* The task service pumps effects without its lock; `WmGlue` calls `WindowService::with_wm` (WM lock, then executor, which calls `SfSurfaces` and
  `InputGlue`; neither calls the window manager while holding its own lock: `InputGlue::refresh` reads rbwm with no lock of its own held).
* rbpi: `PendingIntentService` and `UriGrantsService` release their locks before executing plans; `UriEnvImpl::uid_of_thread` takes the activity manager lock
  (`with_pm`/`process_by_pid`) from the URI service's *binder thread*, not from inside the activity manager.

## 4. Evidence (all produced by `tools/android/boot/run-stage.sh N`)

* **Stage 5R (`run-stage.sh 5`, 8 s warm)**: `rbpm-install` (shell uid 2000) installs `com.rubisco.test.hello` through `IPackageInstaller` (session, commit, dexopt by the REAL
  `dex2oat64` through rbinstalld, app data by installd); `rbtest am startservice` -> `IActivityManager.startService` -> rbproc asks the zygote for the process (the app was NOT started by the
  test) -> `attachApplication`/`bindApplication`/`finishAttachApplication` through the real `rbsvc-am` -> `RbHello: Application.onCreate pkg=com.rubisco.test.hello uid=10096`,
  `HelloService.onCreate`, `onStartCommand`; `am broadcast` -> manifest receiver `HelloReceiver.onReceive` (rbbcast, `scheduleReceiver`); `am stopservice` -> `onDestroy`;
  `am provider` -> `HelloProvider.onCreate` (published). 11 hard checks, all `CHECK ok`.
* **Stage 6 (`run-stage.sh 6`)**: `rbtest am start` -> `IActivityTaskManager.startActivity` -> `LaunchActivityItem`+`ResumeActivityItem` through `scheduleTransaction`:
  `HelloActivity.onCreate/onStart/onResume` (log tags in the test APK). In rbserver's trace: `wm: set_task`, `add_app_token`, `shell: WindowAdded`, `sf: createSurface '...HelloActivity#2' -> layer 2`,
  `input: channel '...HelloActivity' registered`, `input: effect FocusChanged`, `shell: ImeTargetChanged`, `SystemBarsRequest`. The real conversation is in
  `tools/android/boot/recordings/stage6.jsonl` (1.1 MB, `RB_RECORD=stage6.jsonl tools/android/boot/run-stage.sh 6`: rbserver runs under `rbtrace record`); `cargo test -p rbserver --test replay`
  replays its window/display requests (4 + 27 calls, all match) and checks the recording has every interface of the story (`IActivityManager` 25 calls, `IPackageManager` 24, `IWindowSession` 5, ...).

### Where stage 6 stops (the input for the gralloc/allocator HAL worker)

The app's UI thread blocks in its first draw. Thread dump (SIGQUIT, printed by the stage): `Surface.lockCanvas -> nativeLockCanvas -> Surface::lock -> BufferQueueProducer::dequeueBuffer ->
GraphicBuffer::GraphicBuffer -> GraphicBufferMapper::getInstance` waiting on the singleton mutex, held by HWUI's `preInitBufferAllocator` thread, which logs
`Gralloc4: mapper 4.x is not supported / Gralloc3 ... / Gralloc2 ...` and then waits for `hwservicemanager.ready` forever (with `RB_HWSM_READY=1` the property is set and the app aborts at once:
`F GraphicBufferMapper: gralloc-mapper is missing`). `rbsm` answers `isDeclared("android.hardware.graphics.allocator.IAllocator/default")` with `false` (no VINTF manifest here), so libui falls back
to HIDL mapper 4/3/2. What is needed: an AIDL allocator service `android.hardware.graphics.allocator.IAllocator/default` (declared in rbsm's VINTF set; `getIMapperLibrarySuffix`) plus an
`AIMapper` library `mapper.<suffix>.so` in `/vendor/lib64/hw` that speaks `rubisco_gralloc_handle_v1` (docs/core/rbsf.md section 6). Consequences visible in the stage output as `LIMIT` lines: window
focus, the keyboard's `startInput`, the touch and the key events do not reach the app (it cannot read its input channel); the dispatcher has the window, focus and the queued events (`input: notify_motion`),
the window manager made the window the IME target. The service-side halves of those flows are covered by the crates' own tests and by `rbinput`/`rbsvc-ime` e2e tests.
Geometry of the layers (position/size/alpha/z) is not yet pushed into rbsf (a `setTransactionState` from the system is the missing piece; see `sfglue.rs`).

## 5. Findings (each is a failure of the first run against REAL Android, with the fix)

* **F1 permissions at scan time.** `rbpm` calls `PermissionHost::grant_permissions` under its lock and only for installs, not for the boot scan. Fix: requests are queued; the package database is
  read after the lock is released (`PermGlue::sync`, after every PM broadcast) and `sync_all` runs after the scan (125 packages -> rbperm `PackageState`, SHA-256 of the signing certificates).
* **F2 dexopt.** `exec(dex2oat)` failed (`INSTALL_FAILED_DEXOPT`): `rbinstalld` picks the binary from properties; it needs `ro.product.cpu.abilist64`, `dalvik.vm.dex2oat64.enabled`
  (`rbinit` passes them + `--props-file /system/build.prop`). The real `dex2oat64` then compiled the test APK in 60 ms.
* **F3 zygote storage mount.** `JNI FatalError: Failed to mount /mnt/user/0 to /storage` for apps with `MOUNT_EXTERNAL_DEFAULT`: there is no vold/emulated storage; `AmPerms::mount_external` returns NONE.
* **F4 `coreSettings`.** `DefaultBootInfo::core_settings()` returns an empty bundle; Android 16 needs `{"0": Bundle}` (BOOT.md B4): the app dies in `handleSetCoreSettings`. Wrapped in `amglue::BootInfo`.
  Wanted upstream: `rbsvc_am::traits::BootInfo::core_settings` default = `RawBundle::core_settings_default_device()`.
* **F5 `nativeLibraryDir`.** `PackageParser` always sets `<code dir>/lib/<isa>`; `rbpm`'s infos leave it null for apps without native code and the app dies in `DexPathList.addNativePath(null)`
  (also for the *other* packages of a `system` process, which the framework fetches through `IPackageManager.getApplicationInfo`). Fixed in `rbsvc-pm/src/convert.rs::app_info` (small additive fix in
  another crate, listed in the report) and, for the activity manager's own queries, in `pmglue::fix_app`.
* **F6 hidden API.** System apps may use hidden APIs (`isAllowedToUseHiddenApis`); the real `SettingsProvider` calls `Bundle.forPair`. `app_info` now sets `hiddenApiPolicy = DISABLED` for `FLAG_SYSTEM`.
* **F7 platform package providers.** `framework-res.apk` (package `android`) declares providers implemented in `services.jar` (`AppFunctionAccessHistoryProvider`...). They live in system_server, which we
  are not: `providers_for_process` skips package `android` (else the shared `system` process dies with `ClassNotFoundException`).
* **F8 first lookups of an app** (docs/BOOT.md timeline) now answered by the table faces: `network_management` 21 `setUidCleartextNetworkPolicy` (void), `connectivity` 32 `getProxyForNetwork`
  (null = no proxy), `content_capture` 12 (oneway). Everything else of the 8 networking interfaces is neutral (`FACE ... NEUTRAL (core not wired)` in the log; no `Network`/`NetworkCapabilities` writers yet).
* **F9 `system_config` (`ISystemConfig`)** is called by the real SettingsProvider at start (`getPreventUserDisablePackages` 7 of 9 methods); neutral lists (`miscface::extra_faces`).
* **F10 `IUserManager.getUsers/getUserInfo/getProfiles`** must return the real user (SettingsProvider NPEs on an empty list): `UserInfo::system_user()` from rbabi-am; plus `Bundle` returns are
  `[1][0]` (empty bundle), not null.
* **F11 autofill's `IResultReceiver`.** `IAutoFillManager.addClient` expects its `IResultReceiver` to be called: without it the UI thread blocked 5 s in `AutofillManager` (`SyncResultReceiver` timeout)
  and the window never got its focus. `facade::TableFace` implements `Reply::ResultCode` (the last binder argument gets `send(code, null)`).
* **F12 SurfaceFlinger must be registered.** Without `SurfaceFlinger`/`SurfaceFlingerAIDL` the first `DisplayEventReceiver` aborts the app
  (`ServiceManagerCppClient: ... App UIDs cannot register for notifications` then `bad_optional_access`). `rbsf` runs in-process and registers both names.
* **F13 app uid `registerForNotifications`** is refused by rbsm (correct, real servicemanager does the same); only `waitForService` of a *missing* service triggers it.
* **F14 ashmem.** `/dev/ashmem` is absent in the VM kernel: `MemoryIntArray` (SettingsProvider's `GenerationRegistry`) logs `ashmem creation failed` and the provider carries on (caches off).
* **F15 package scan time.** 125 APKs (`/system`, `/system_ext`, `/product`, `/vendor`, framework-res): **126 s the first time** (debug build, every APK parsed and its signature verified), **0.97-1.3 s afterwards**
  (`from_cache: 124`, the parsed-package cache in `/data/system/rbpm`, fingerprint `rubisco/rbserver/1`). `run-stage.sh` keeps `/data` for stage >= 5 on its own disk (`work/data5.ext4`);
  `--fresh-data` forgets it. A release build is expected to be several times faster.
* **F16 broadcasts to other apps' receivers.** `PACKAGE_ADDED` for the test app is skipped for GMS/Play/etc. with `Background execution not allowed` (implicit-broadcast limits of rbbcast): correct Android 16 behaviour.
* **F17 background start by the shell.** `startService` of an app that is not running is refused as `app is in background uid` unless the uid is exempt: `rbserver --bg-allow PKG` (Rubisco policy of the bring-up;
  the real decision belongs to the shell: allowlist or `set_pending_top_uid`).
* **F18 `/dev/binder` inside the root + glibc.** The daemons are glibc programs of the VM rig: `rbinit` bind-mounts `/rbs`, `/usr/lib64`, `/out` into the Android root (and `/lib64 -> usr/lib64`) so they can
  run inside it; on the phone they are bionic/musl builds. `rbtrace` needs `/out` rw to write recordings.

## 5b. Stage 7: real system apps from the image

`tools/android/boot/run-stage.sh 7 [-- --stage7-secs N --app PKG ...]` launches the apps of `STAGE7_APPS` (settings, contacts, calendar,
deskclock, camera2, documentsui, photos, nexuslauncher, chrome, webview, vending) one after the other with `rbtest am launch PKG` (MAIN+LAUNCHER,
HOME retry), after a provisioning preamble (`device_provisioned=1`, `user_setup_complete=1` through the real SettingsProvider). Per app it prints
starts/deaths, Application/activity lifecycle, crashes, the services looked up and the methods answered neutrally, sorted by frequency.

* New in rbserver: `count.rs` (`CountingCm` wraps the service manager the adapters see; every registered service is a `Counted` binder keeping
  (service, code, uid) counts; `com.rubisco.Debug` code 1 prints and clears them; `Counted` also gives `getWindowInsets` a stand-in token when the
  app sends null, see F23), `contentsvc.rs` (the `content` service: observers + `notifyChange` delivery, rest table), `appface.rs`/`appface_data.rs`
  (generated by `tools/android/boot/gen_appface.sh`: account, location, crossprofileapps, overlay, voiceinteraction, performance_hint, mount, input,
  telephony.registry, restrictions, usagestats, device_policy, platform_compat, vibrator_manager, dropbox), activity-state watcher (`rbserver: task: activity#N ...`).
* **F19** the `content` service is mandatory (SettingsProvider users, every ContentObserver). **F20** AudioAttributes bundles in notifications use the
  markers -1977 / 1980 (rbabi-notif fix). **F21** activity-aliases (Calendar, Play Store) must inherit theme/launchMode/... from the target (rbpm fix);
  without it `Theme.AppCompat` crashes. **F22** `getInstantAppAndroidId` must answer null (rbsvc-pm). **F23** Java stubs accept a null `IBinder` argument,
  the generated Rust stubs (`rbaidl::rt::nn`) answer NPE `token is null`: hit by `IWindowManager.getWindowInsets` (Launcher3); generator issue, worked
  around in `Counted`. **F24** `dropbox.isTagEnabled` must say false (GMS persistent).
* **F25 gralloc is the default** for stage >= 5 (`RB_GRALLOC=0` opts out): `run-stage.sh` swaps in `rbgralloc-sm` (see docs/core/rbgralloc.md). Stage 6 has no
  documented LIMIT left: window focus, `startInput`, touch and key events reach the activity.
* **F26 rbsf layers need the system's identity.** `SfSurfaces` creates layers while serving the app's binder call; rbsf then saw the app's uid, which has no
  ACCESS_SURFACE_FLINGER, so the Task layers were not roots and nothing was ever composed. Every provider call now runs under `clear_calling_identity` (`AsSystem`).
  `IWindowSession.finishDrawing`'s transaction is forwarded (`apply_post_draw_transaction`) and rbwm's `SetLayerGeometry/Visible/Alpha/Order` become
  `setTransactionState` (position + window crop, hidden flag, alpha, z): stage 6 CHECKs that rbsf's Host gets `ImportBuffer` (`--rbserver-arg --sf-debug` prints rbsf's decoding).
* **F27 the `input` face** (`inputface.rs`, `kcm.rs`): device ids -1 (virtual keyboard, `Virtual.kcm`), 1 (touchscreen of the display's size), 2 (keyboard,
  `Generic.kcm`), the real `.kcm` parsed like `KeyCharacterMap::Parser` and written like `KeyCharacterMap::writeToParcel`; `getVelocityTrackerStrategy` is "".
  `device_policy` answers "no admin, no owner" for every getter (no NEUTRAL noise).
* **F28 `setInTouchMode` raises nothing** (rbsvc-window): an app without MODIFY_TOUCH_MODE_STATE that does not own the focused window is ignored, like the real WMS
  (`ViewRootImpl.ensureTouchMode` calls it on every key press).
* **F29 service restart back-off overflow** (rbproc): `restart_delay *= factor` overflowed `u64` for a service that dies in a loop and panicked while the
  activity manager lock was held (poisoned: the whole server dies). Capped at one day with saturating arithmetic.
* **F30 `--wayland` / `$WAYLAND_DISPLAY`** (`waylandglue.rs`): rbsf's host is `rbwayland` (no 60 Hz thread); rbwm's `WindowAdded/WindowTitled` fill the window directory, the
  task going away (not a window) removes it, the sinks drive `set_task_bounds`, `set_display_size`, task removal. Tested only for the registry rules (no compositor in the VM).
* **F31 transport errors must never become `-129` headers (Java: `RuntimeException: Unknown exception code: -129`).** Root cause of the
  Settings/Play Store `IUserManager.getUsers` crash: the hand-written handler read `getUsers(excludePartial, excludeDying, excludePreCreated)` (3 bools,
  the old signature) but Android 16 QPR2's `IUserManager.getUsers(boolean excludeDying)` sends ONE; the 2nd `read_bool` failed with
  `Transport(NOT_ENOUGH_DATA)` and `Status::write_header` wrote `Transport` as `EX_TRANSACTION_FAILED` (-129) into the reply, which the Java client
  reports as that unhelpful RuntimeException. (The `List<UserInfo>` itself was fine: `writeTypedList`, no ParceledListSlice; UserInfo writer is
  unchanged.) Fixes: handler reads one bool; `Status::into_reply(reply, oneway)` (rbbinder) = what a stub does with a handler error: exceptions go in
  the reply, a transport error is the TRANSACTION status (a loud failure, logged), used by `TableFace` and the job callback; `Status::write_header(Transport)`
  now logs `rbbinder: BUG: transport error ... written as an EX_TRANSACTION_FAILED reply header` with a backtrace and panics when `RB_STRICT_TRANSPORT=1`;
  `TableFace` also logs (once per code) `handler left N argument bytes unread (AIDL signature mismatch?)` for hand-written handlers that stop early
  (a hint, not always a bug: several table handlers deliberately ignore their arguments).
* **F32 `getUserPropertiesCopy` was null for apps** (documentsui `UserManager.getUserProperties().getShowInSharingSurfaces()` NPE in
  `Application.onCreate`). The wire layout was already exact (19 properties, order of `UserProperties.writeToParcel`, `propertiesPresent = (1<<19)-1`; checked
  field by field against android16-qpr2 source; no aconfig flag gates any field of the Parcel), but the handler went through `get_user_info`, which
  demands QUERY/CREATE_USERS even for the caller's own user, and swallowed the denial as a null reply. Real `UserManagerService.getUserPropertiesCopy`:
  `checkQueryOrInteractPermissionIfCallerInOtherProfileGroup`, then the properties, and `IllegalArgumentException("Cannot access properties for user N")` for a
  missing/partial user, never null. Now the same (`UserManagerCore::user_exists`).
* **F33 the manual zen rule always exists** (`android.app.modes_api` = true in this image; `tools/android/aconfig.py get android/rootfs android.app.modes_api`):
  `INotificationManager.getZenModeConfig` answered `manualRule = null` while DND was off, and Settings (`ZenModesBackend.getManualDndMode`) NPE'd on
  `manualRule.conditionId` every time `Settings` resumed (crash loop; the Settings activity resumed, then died, 5 starts/4 deaths). It now returns
  `ZenModeConfig.ensureManualZenRule()`'s rule (TYPE_OTHER, enabled, `conditionId = Uri.EMPTY`, allowManualInvocation, the default ZenPolicy, pkg `android`),
  with a STATE_TRUE condition while DND is on.
* **F34 `ContentProviderConnection` tokens outlive their record** (rbsvc-am). `unstableProviderDied` / `removeContentProvider` / `refContentProvider` received a
  token that `prune_tokens` had already dropped (the connection record is gone when its counts reach 0 or the provider process died) and answered
  `IllegalArgumentException: ... not a ContentProviderConnection`, which the client rethrows out of `ContentProviderClient.call` (seen: Settings ->
  `PhenotypeProxy` -> GMS provider; the same path in Play Store/GMS). In the real AMS the Java object outlives the record and the calls are no-ops
  (`removeContentProvider(conn)`, `unstableProviderDied(conn)` find nothing to do; the cast succeeds). Pruned tokens are now kept in a bounded FIFO
  (`State::retired_pconn`, 2048) and those three calls are no-ops/`false` for them; a token that never existed still throws. What stays open: WHY the first call
  hit a `DeadObjectException` (the GMS provider process is not always alive/served yet in the VM: `sensorservice` waits, `GmsPipelineLogger` NPEs); that is GMS
  start-up, not the connection handling.
* **F35 two real lock bugs behind "am launch never returns" / apps stuck in `Initializing` (stage 7, found with the new thread dump).**
  (a) `TaskService::spawn_timer` (rbsvc-task): the timer thread called `tick()` -> `with_state` -> `wake_timer()`, which set the timer's own wake-up flag, so its next
  wait was skipped and it ticked again at once: a busy loop on the task state lock that starved every binder thread (a thread dump showed 30 threads in one futex and
  `rbtask-timer` RUNNING). Now `tick_from_timer` does not wake the timer. (b) `MiscSystem::job_call` (rbserver miscface): `self.job.lock()...or_else(|| self.job.lock()...)`
  locked the std `Mutex<JobSchedulerCore>` twice in one statement (the guard of the first temporary lives to the end of the statement): every job that was no longer
  pending (StopJob, started jobs) deadlocked the lock, and with it `pump_jobs` of every later power / job / binder-death call. One lock now.
  Tools: `kill -USR2 <rbserver>` prints a backtrace of every thread (`rbserver::threaddump`, installed in `main`; rbinit pid 1 lives in an inner pid namespace, so it
  signals with the `NSpid:` number, not the one `/proc` shows) and stage 7 runs it once before the first launch (baseline, `RB_NO_STUCK_DUMP=1` skips) and whenever a
  launch call does not return or the activity never resumes, together with `rbinit: PROC ...` lines (`/proc/PID/task/*/{comm,wchan,syscall}` of rbserver, zygote, rbinstalld:
  works when the process cannot print) and ART's SIGQUIT dump of the app (never of our own `rb*` servers: they run as uid 1000 too).
* **F36 `IContentService.getCache` answered an empty Bundle** (rbserver appface): the face's neutral value for `Bundle` is an EMPTY bundle, `getCache` is `@nullable` and null
  means "nothing cached". DocumentsUI (`ProvidersCache.loadRootsForAuthority`) takes a non-null bundle for a cache hit, `getParcelableArrayList` returns null ->
  `ArrayList.isEmpty()` NPE in a background task, process restart loop (8 starts / 8 deaths in 45 s). `getCache` is now null (never cached; `putCache` stays a no-op):
  DocumentsUI 1 start / 0 deaths, Resumed.
* **F37 app processes saw NO system feature at all** (`hasSystemFeature` false for every SDK-defined feature: wifi, touchscreen, camera...). `ApplicationPackageManager.hasSystemFeature`
  answers the SDK-defined features from `SystemFeaturesCache`, the int array of the `applicationSharedMemory` the AM maps into each app at `bindApplication`
  (`PackageManager.SDK_FEATURE_COUNT` = 188 entries, `i32::MIN` = unavailable), and only asks the package manager for the others. rbserver passed 188 x `i32::MIN`. That is why
  `WifiFrameworkInitializer` (every wifi service producer is gated on `hasSystemFeature("android.hardware.wifi")`) gave `getSystemService(WifiManager)` == null
  (Settings Intelligence `PruneDatabaseJobService` NPE, GMS "Wifi feature is not available", `NearbyMediums`), not a missing wifi face (the `wifi` face existed). Now:
  `rbabi_app::sdk_features` has the 188 names in index order (`SystemFeaturesMetadata.maybeGetSdkFeatureIndex` is `ArraySet.indexOf`: position by signed `String.hashCode()`;
  `tools/android/sdk_features.py` derives it from the image's framework.jar) and rbserver fills the array from the package manager's feature list.
  That list is `rbsvc_pm::host::system_features_for_image(image features, software_ui)`: the Rubisco defaults + the features of the image's `permissions/*.xml`
  (after `<unavailable-feature>`, plus the environment features) that something here backs: touchscreen family, faketouch, screen.portrait/landscape, wifi, location(.network),
  ram.normal; `android.software.{app_enumeration, autofill, backup, cant_save_state, credentials, ipsec_tunnels, live_wallpaper, webview, window_magnification}`; every
  `com.google.android.feature.*`. NOT advertised although the emulator image declares them (no service behind them): camera.*, sensors, bluetooth, telephony.*, nfc, fingerprint,
  uwb, usb, keystore/identity HALs, `android.software.{cts, telecom, virtualization_framework, secure_lock_screen, companion_device_setup, controls, midi, voice_recognizers, device_lock}`.
  Under the software UI policy (`RB_PM_SOFTWARE_UI=1`) additionally dropped: `android.hardware.vulkan.*`, `android.hardware.opengles.aep`, `android.software.{opengles,vulkan}.deqp.level`,
  and the `reqGlEsVersion` entry is 0 (like `ro.opengles.version=0`); `--gfx native` passes them through. Result: no WifiManager NPE any more (0 in stage 7).
* **F38 `usb` face** (`IUsbManager`, 51 methods, neutral): Settings' battery card (`BatteryInfo.onPostExecute`) crashed on `UNIMPLEMENTED usb code=42` once the battery source
  made it draw. `tools/android/boot/gen_appface.sh` has the table (USB).
* **F39 stage 7 runs one app at a time**: `rbinit` sets `RB_BOOT_BROADCASTS=0` for rbserver at stages <= 7 (the `LOCKED_BOOT_COMPLETED/BOOT_COMPLETED` broadcasts of `effectglue` start
  every receiver app at once, flood the zygote before the first launch and made the stage-2 handshake time out after 120 s; stage 8 wants them). Provisioning
  (`device_provisioned`, `user_setup_complete`) is put, READ BACK and retried (4x) through the real SettingsProvider before the first launch.
* **F40 AM <-> PM lock re-entry: the cold-data-disk stall** ("Calendar sits at Initializing", later apps `starts=0`, `am launch`/`force-stop`/`rbpm-install info` hanging, 13 min runs).
  Thread dump of the stalled cold run: 34 of 36 rbserver threads in ONE futex (the AM core mutex), nothing running, and the holder was a waiter itself:
  `AmBinder.bindService` -> `Core::run` (AM lock held) -> `ProcessManager::bind_service` -> `resolve_service` -> `Pkgs` -> `rbsvc_pm::Shared::flush` ->
  `PmBroadcasts::broadcast` -> `Core::broadcast_from_system` -> `Core::run` again. The package manager delivers its DEFERRED broadcasts from whichever thread makes the next
  `with_pm` call; after a first-boot scan (fresh data disk) the outbox is full, so the first PM query made under the AM lock re-entered the AM lock (std `Mutex`: self-deadlock);
  a warm disk has an empty outbox, hence "load" in the earlier reports. `PmBroadcasts::broadcast` / `kill_app` (rbserver amglue) now hand the AM call to ONE worker thread (`rbpm-am`, ordered)
  and never run it on the caller (lock order AM -> PM -> Perm is unchanged; nobody calls back into AM under a PM flush). Cold full run: 13 min with 9 apps never started -> 4m36s, 8 of 11 resumed.
  Run numbers (stage 7, `--stage7-secs 45`, `--gfx software`, one VM): see STATUS.md.
* **Remaining stage-7 limits (documented, not VM-fixable):** NexusLauncher: `BitmapRenderer.createHardwareBitmap` -> `HardwareRenderer.createHardwareBitmap` -> RenderThread -> `eglGetDisplay`
  -> `libEGL: couldn't find an OpenGL ES implementation` -> runtime abort (4-5 starts/deaths, Resumed each time). It is the app's own hardware-bitmap path, not a window flag: there is NO
  framework knob that avoids it (`BitmapRenderer.USE_HARDWARE_BITMAP` is a compile-time constant of the Launcher3 iconloaderlib, `HardwareRenderer.createHardwareBitmap` has no CPU
  fallback in A16), so it stays a VM-only limit (section 7.3); on the phone (`--gfx native`) EGL exists. Chrome/WebView stub APKs: `am launch` of a package without launcher activity returns slowly
  / not at all in the harness (20 s watchdog), not installed as apps. Cold data disk (first boot): rbserver needs ~155 s for the package scan, then the first app launches pay dex verification
  without oat files on a 4-vCPU VM; budget 45-60 s per app. First app on a cold disk can exit at once with `SettingsHomepageActivity: Device is not provisioned, exiting Settings` although
  `cmd settings get` reads 1 right after (seen in 3 of 5 cold runs for Settings as the FIRST app, never for later apps; cause open: the app-side read of `DEVICE_PROVISIONED`/`USER_SETUP_COMPLETE`
  through `Settings.call(GET_*)` returns 0 during the provider's first minute; the provider logs `GenerationRegistry: ashmem creation failed` on every read (no `/dev/ashmem` and no memfd path in the
  image's libcutils here), harmless by itself). Settings Intelligence's `PruneDatabaseJobService` then dies with `IllegalArgumentException: Given work is not active`
  (`IJobCallback.completeWork` returns false: `JobCallback` code 6 answers `more_work`, the real `JobServiceContext.completeWork` answers "was in progress"; rbmisc job service, not changed here).
  Play Store (Finsky) spins on `SCH: Job 1-1337 failed to start` (`NoClassDefFoundError org.apache.http.client.HttpClient`: ~200 MB of log in a 45 s run): the app asks for the legacy apache http classes.
* Limit: no EGL/GLES/Vulkan driver, so every HW-accelerated app aborts in RenderThread and rbtask restarts it (starts > deaths + 1 in the table is that
  restart loop, not an rbserver crash). **Fixed for ordinary apps by the software UI policy (section 7, `rbinit --gfx software`, the default).** Chrome/WebView in the image are stub APKs without components.

## 6. Not done / what the lead must do next

* Gralloc/allocator HAL + `AIMapper` library (section 4): the next blocker of stage 6; after it the rest of the checks marked `LIMIT` can be turned into `CHECK`s without changing the stage driver.
* Table faces answer neutral values for `Core` methods (power, alarm, clipboard, uimode, deviceidle, jobscheduler, batterystats...): the log lists them (`FACE ... NEUTRAL`); wiring each core (`rbmisc`)
  to its parcelables is mechanical work per interface. Same for the 8 networking interfaces (`rbnet` cores exist; `Network`, `NetworkCapabilities`, `LinkProperties`, `NetworkInfo` writers are missing).
* `rbpi` is wired (PendingIntents, URI grants, notification/installer senders). Stage 6 needs none of the open items for `rbsvc-task`/`rbsvc-am` (`start_activity_as`, `send_activity_result`,
  `activity_finished`, URI checks in `ActivityStarter`, FGS privileges): none was applied. User stop -> `PendingIntentService::user_stopped` has no caller (single user, no stop event).
* The shell: by default `NoShellPrompt` (install confirmations stay pending), `AutoShell` (logs), `LogKeyboard` (logs), `com.rubisco.InputShell` (the ingress the real shell replaces); `--shell-bus` swaps them for the D-Bus bridge (section 7), which has never run against the real Flutter shell / compositor.
* `SfSurfaces` does not push layer geometry/visibility/z-order into rbsf.

## 7. The shell bridge (`--shell-bus` / `RB_SHELL=1`, opt-in)

Default **off**: the stage scripts need no session bus and nothing above changes. On, `rbserver` composes `crates/rbshell` (D-Bus, spec in `docs/core/rbshell.md`) in:

```
rbserver --shell-bus            (or RB_SHELL=1; --no-shell-bus wins over the env)     usable together with --wayland
```

Wiring (`system.rs`; helpers and the late step in `shellglue.rs`), in startup order:

| step | what |
|---|---|
| 1b | `ShellBridge::connect(cfg)` FIRST: never fails, never waits for the shell (a missing bus is retried in the background; every call to the shell is then dropped, not blocked) |
| 2 | `rbsvc_perm::Deps.prompt = bridge` (`PermissionPrompt`: runtime permission dialogs) |
| 3 | `rbsvc_pm::Deps`: `BroadcastSink` = `bridge.desktop_sync(PmBroadcasts, apk_of)` (an install / replace / removal rewrites or deletes the app's `waydroid.<pkg>.desktop`), `ShellPrompt` = bridge (install / uninstall confirmation, cancelled when the session ends). After the boot scan a thread `rbshell-grid` runs `desktop().sync_all(installed apks)` (reads every launcher APK's icon: kept off the boot path) |
| 1c | `shellglue::wire_hosts(bridge)`: `statusbarface::set_host(bridge)` (`IStatusBarService`'s effects as calls to the shell's NEW `com.rubisco.Shell.StatusBar`, rbshell.md 3.7 / 5.7), `devicehost::set_screen(bridge)` (screen requests of the power core), and with `RB_DEVICE_HOST=logind` `bridge.attach_power(logind)` (the status bar's shutdown / reboot). Done right after `connect` because the statusbar face and `EffectGlue` capture their host when built (step 8); `wire_late` would be too late |
| 5 | `WindowDeps.shell` = `HostTee { first: AutoShell, second: bridge }`: AutoShell keeps logging and feeding the Wayland directory, the bridge gets every effect (toplevel table, orientation / immersive hints to `com.rubisco.Shell.Display`) |
| 6 | `Hosts.shell` = `TasksTee { first: WmGlue, second: bridge }`: WmGlue still drives rbwm (`set_task`, `focus_task`, `remove_task`) |
| 7 | `hooks.shell = bridge` (`ShellKeyboard`; replaces `LogKeyboard`, so a keyboard binds only when the shell's keyboard answers), `bridge.attach_ime(ime)`; `notify.set_shell(bridge)` (`ShellSink`, the shell becomes the privileged listener), `bridge.attach_notifications(notify.shell_binder())` |
| 10 | `shellglue::wire_late` (needs the network system built in step 8): `net.set_vpn_consent_prompt(bridge)`, `attach_answers(CoreAnswers { perm, pm, vpn: Some(net) })` (permission / install / uninstall / VPN answers go back into the cores), `set_privacy_source(PermPrivacySource)`, `perm.add_active_ops_observer(bridge)` (camera / mic / location start and finish push the indicator; `privacy_poll` stays as safety net and lease renewal), `export_apps(TaskAppControl)` (`rbam` over D-Bus: launch = `start_activity_as_shell`, close = `force_stop_package`; `SetRotation` is accepted and does nothing here, rotation reaches Android through the input stream's ROTATION frames), `serve_input(InputGlue)` when `input_socket` is set |

`InputGlue` has public `notify_motion` / `notify_key` and `impl rbshell::input::InputSink`: the compositor's input stream and the binder service `com.rubisco.InputShell` feed the same dispatcher thread.

**With `--wayland` too** (both together, tested to boot without any compositor or bus): `rbwayland` owns the SURFACES (one `xdg_toplevel` per task, subsurfaces, buffers) and
`WaylandLink` keeps its window directory from `AutoShell`; the bridge owns the METADATA the shell reads over D-Bus (grid entries, hints, notifications, keyboard, prompts, privacy, rbam, input).
One naming rule joins them: the compositor window's `app_id` is the bridge's `app_id_prefix` + package (`waydroid.<pkg>`, what the shell hard-codes and the desktop entries use), NOT rbwayland's default `android.<pkg>`;
set `RB_SHELL_APP_ID_PREFIX=android.` for both once the shell is renamed.

Configuration (`ShellConfig::default()` reads `DBUS_SESSION_BUS_ADDRESS`, `HOME`, `XDG_DATA_HOME`; `shellglue::config_from_env`): the input socket defaults to `$XDG_RUNTIME_DIR/rubisco/android-input.sock`;
`RB_SHELL_BUS` (D-Bus address), `RB_SHELL_INPUT_SOCKET` (`""` = do not serve input), `RB_SHELL_APPS_DIR` (`~/.local/share/applications`), `RB_SHELL_ICONS_DIR`, `RB_SHELL_HOST_ICONS_DIR` (the icons directory as the shell sees it when rbserver runs in the Android mount namespace), `RB_SHELL_APP_ID_PREFIX`.
Runtime needs inside the Android root: the session bus socket + `DBUS_SESSION_BUS_ADDRESS` (bind-mount `$XDG_RUNTIME_DIR/bus`), read-write applications and icons directories, the input socket's directory.
Programmatically: `Options { shell_bus: true, shell_config: Some(..) }`.

Tests (`cargo test -p rbserver`, all in the VM rig): `tests/shell_bus.rs` boots the whole composition against a PRIVATE `dbus-daemon` and rbshell's fake shell (permission prompt and answer, VPN consent through the real `NetSystem`, a toast from the real notification service, the app grid of a scanned APK, `rbam` Launch over D-Bus, the input socket) and needs
`RBVM_ADD="/usr/bin/dbus-daemon $PWD/crates/rbapk/tests/fixtures" RB_SHELL_BUS_IN_VM=1` (without them it returns early / skips the package phases with a note); `tests/shell_off.rs` (default: no bridge, no bus) and `tests/shell_bus_wayland.rs` (both flags, no compositor, no bus) need only binder.
Each test binary boots ONE system (`netface`'s network system is a process-wide singleton).

`rbshell-api` (crates/rbshell-api): the six seam traits (`ShellHost`, `ShellTasks`, `ShellSink`, `ShellKeyboard` + `StartInput`, `ShellPrompt`, `PermissionPrompt`) live there and are re-exported from their old paths
(`rbsvc_window::deps::ShellHost`, `rbsvc_task::ShellTasks`, `rbsvc_notify::ShellSink`, `rbsvc_ime::{ShellKeyboard, StartInput}`, `rbsvc_pm::traits::ShellPrompt`, `rbsvc_perm::traits::PermissionPrompt`): same types, no change for the adapters' users; `rbshell` no longer depends on `rbsvc-window`.

## 7. GL in the VM and on the phone (software UI policy, 2026-12-15)

**Problem.** Every hardware-accelerated window starts HWUI's `RenderThread`, which needs EGL (or Vulkan). The VM has no GPU and the Android 16 image has no
usable software GL, so the app aborts (`F libEGL: couldn't find an OpenGL ES implementation` -> `Runtime aborting` in `EglManager::initialize`), rbtask restarts it,
and it loops (DeskClock and Camera2 in stage 7: 5 starts, 4 deaths each).

### 7.1 What the image has (all measured, `tools/android/gl/probe.sh`)

| path | what is in the image | usable in the rootless VM? |
|---|---|---|
| EGL/GLES `ro.hardware.egl=emulation` | `/vendor/lib64/egl/lib{EGL,GLESv1_CM,GLESv2}_emulation.so` = gfxstream guest encoders | **no**: they speak to the emulator's HOST renderer through `/dev/goldfish_pipe` or vsock. Run with `ro.hardware.egl=emulation ro.hardware.vulkan=ranchu ro.opengles.version=196609 debug.hwui.renderer=skiagl`: `GFXSTREAM: Could not open '/dev/goldfish_pipe_dprctd'`, `Both vsock and goldfish_pipe paths failed`, `eglInitialize failed`, abort (same restart loop). |
| Vulkan `ro.hardware.vulkan=ranchu` | `/vendor/lib64/hw/vulkan.ranchu.so` (gfxstream, exports `HMI` + `vk_icdGetInstanceProcAddr`) | **no**: same host pipe |
| ANGLE `ro.hardware.egl=angle` | `/system/lib64/lib{EGL,GLESv1_CM,GLESv2}_angle.so` (GLESv2_angle 6.3 MB) | **no**: ANGLE here has only the Vulkan backend (it needs an ICD; there is no null/GL backend string besides the platform-type check). `libEGL_angle`/`libGLESv2_angle` load fine; the Android Vulkan loader `libvulkan.so` gives `vkCreateInstance = 0` and **`vkEnumeratePhysicalDevices count = 0`** (no `ro.hardware.vulkan`, and with ranchu no host behind it). |
| software GL | none: no `libvk_swiftshader`, `vulkan.pastel`, `libEGL_swiftshader`, lavapipe, Mesa/gallium, OSMesa anywhere in system/vendor/product/system_ext/apex (`grep -a swiftshader` only hits strings inside `libGLESv2_angle`) | - |
| framework fallback | none: A16 has no `ThreadedRenderer.isAvailable()` / `qemu.gles` check (android-36.1 sources: `sRendererEnabled` is false only for the system process on low-end devices); HWUI has no CPU pipeline (`debug.hwui.renderer` only selects skiagl/skiavk); `Loader::open` and `EglManager::initialize` are `LOG_ALWAYS_FATAL` | - |

The host's SwiftShader (Android SDK emulator `lib64/vulkan/libvk_swiftshader.so`, also bundled in Chrome/Electron) does not help either: it is a **glibc** build (bionic's
`dlopen`: `library "libdl.so.2" not found`, and with empty stub libs `cannot locate symbol "stderr"`), it has no `VK_ANDROID_native_buffer` (Android's `libvulkan` swapchain, which ANGLE's
window surfaces use, needs it) and no HAL wrapper. A usable ANGLE-on-SwiftShader needs a *bionic* build of SwiftShader (sources/network: not available offline). Serving the gfxstream guest
from the emulator's host libs (`libgfxstream_backend.so`) would need a vsock/goldfish-pipe device in QEMU (privileged `vhost-vsock`) and emulator-internal APIs: rejected.

**Conclusion: no GL in the rootless VM. The VM draws everything with Skia's CPU canvas; hardware GL exists only on the phone.**

### 7.2 The software UI policy (default of the VM rig; `--gfx software`)

A window is hardware accelerated only if `ApplicationInfo.flags & FLAG_HARDWARE_ACCELERATED` (per window of an app without parent: `WindowManagerGlobal`) or
`ActivityInfo.flags & FLAG_HARDWARE_ACCELERATED` (activity windows: `Activity.attach` -> `Window.setWindowManager`; also `ActivityThread.performLaunchActivity` ->
`HardwareRenderer.preload()`) is set. The package manager reports both WITHOUT that bit, so `ViewRootImpl.enableHardwareAcceleration` creates no `ThreadedRenderer`, the window
draws through `Surface.lockCanvas` (gralloc buffers from rbgralloc) and no RenderThread/EGL/Vulkan is ever started. Manifests and the parsed-package cache are untouched (the
policy is applied where infos are generated).

| piece | where |
|---|---|
| `RB_PM_SOFTWARE_UI=1` in the environment of the process hosting the package manager (rbserver) | `rbpm::consts::software_ui_forced()`, `component_flags_for_policy()`; applied in `rbpm/src/infogen.rs` (`FLAG_HARDWARE_ACCELERATED` of the app, `ACTIVITY_FLAG_HARDWARE_ACCELERATED` of every component's flags) |
| the policy switch + property overlay | `crates/rbinit/src/gfx.rs`: `rbinit boot --gfx software\|native` (default **software**); `software` pushes `RB_PM_SOFTWARE_UI=1` into rbserver's env and these properties (explicit `--set` wins) |
| (no change in rbserver, nor in the image) | `run-stage.sh` needs nothing: `--gfx` goes through its trailing `--` arguments |

Properties of `--gfx software`: `ro.rubisco.gfx=software` (marker for everything that wants to know), `ro.opengles.version=0` (no GL ES; nothing in our servers reads it yet, the
framework's `getDeviceConfigurationInfo` is answered by rbsvc-am), `debug.hwui.renderer=skiagl`, `ro.hwui.use_vulkan=false` (if some process starts HWUI anyway it fails at EGL, not
after probing Vulkan). `--gfx native` sets only `ro.rubisco.gfx=native` and passes the image's properties through. `ro.hardware.egl` / `ro.hardware.vulkan` / `ro.board.platform` are deliberately
NOT set in software mode: there is no driver to name (setting `emulation` just moves the abort to `eglInitialize`).

**Evidence** (`tools/android/gl/compare.sh PKG` runs the same app under both modes; stage 7, 40 s per app):

| app | `--gfx native` (before) starts/deaths | `--gfx software` starts/deaths | notes |
|---|---|---|---|
| com.google.android.deskclock | 5 / 4, `libEGL` fatal x4 | **1 / 0**, Resumed | `sf: import buffer ... 1080x2340 for layer 2 frame 1..8` plus the PopupWindow layer (551x114): the first frame and the following ones reach rbsf |
| com.android.camera2 | 5 / 4, `libEGL` fatal x5 | **1 / 0**, Resumed | viewfinder is a TextureView: draws nothing in a software window (no crash) |
| full stage 7 (11 apps) | 7 resumed, GL restart loops | 6 resumed + Photos (3 / 1, non-GL `ArrayIndexOutOfBounds`) + Play Store (2 / 1) | Settings loops on a NON-GL NPE (`ZenModeConfig$ZenRule.conditionId`, notification face), Contacts/Calendar/DeskClock/Camera2: 1 start 0 deaths; DocumentsUI dies on a NON-GL NPE (`ArrayList.isEmpty()` on null: 7 starts/6 deaths under `software`, 6/6 under `native`); Photos/NexusLauncher/Chrome/WebView printed "not installed" in that run (`rbpm-install info` failed under load, not a GL effect; Chrome/WebView are stub APKs); rerun alone: Photos and NexusLauncher install and reach Resumed |
| stage 6 (`run-stage.sh 6`) | - | 0 hard checks failed, `CHECK ok rbsf's Host got ImportBuffer: the app's first frame reached the compositor` | the test APK already forced `hardwareAccelerated=false` |

Not verified: the pixels of the imported frames (the rbsf host in the VM only logs the import; no readback was added), only that the sizes are right and frames keep coming.

### 7.3 Remaining gaps in the VM

* **Explicit GL users still abort**: `NexusLauncher` (Launcher3 `BitmapRenderer.createHardwareBitmap` -> `HardwareRenderer.createHardwareBitmap` -> RenderThread -> EGL fatal, still 5 starts/4 deaths), anything with
  `GLSurfaceView`, `HardwareRenderer`/`RenderNode` bitmaps, hardware `Bitmap.Config.HARDWARE` allocation (not seen in the 8 apps tried), games, Flutter (Impeller), Maps, WebView (stub APKs here anyway).
  `TextureView` apps (Camera2) do not crash but show nothing. Cure only on the phone.
* Compose/RenderNode-heavy apps run on the software canvas: slower, `RenderEffect`/blur missing.
* The image's `android.hardware.vulkan.*`, `android.software.{opengles,vulkan}.deqp.level` feature XMLs are filtered out of the package manager's feature list (and out of the apps' `SystemFeaturesCache`) under the software policy, `reqGlEsVersion` is 0 (F37).
* Pixel content of the frames is not inspected (see above).

### 7.4 The phone (OnePlus 6T, Adreno 630): real GPU, no policy

`--gfx native` (to be passed by the phone's rbinit launcher; nothing else changes in rbserver): no software policy, apps start HWUI and talk to the GPU through Mesa inside the Android
container, on the host's render node, as the Waydroid setup does today (`rubisco-os/rbandroid/PLAN.md` "Rendering path": HWUI Skia GL, Mesa freedreno GLES 3.2 / turnip Vulkan 1.1 on `renderD128`,
gralloc minigbm with the UBWC modifier, `debug.hwui.renderer=skiavk` works but is not cheaper). Properties of the phone image (aarch64 Android 16; in the image's `vendor` props or `--set`):

| property | value | why |
|---|---|---|
| `ro.hardware.egl` | `mesa` (libs `libEGL_mesa.so`, `libGLESv1_CM_mesa.so`, `libGLESv2_mesa.so` in `/vendor/lib64/egl`) | `libEGL` `Loader` picks `<name>_<ro.hardware.egl>` |
| `ro.hardware.vulkan` | `freedreno` (`vulkan.freedreno.so` = turnip, in `/vendor/lib64/hw`) | optional (`debug.hwui.renderer=skiavk`); ANGLE-on-turnip (`ro.hardware.egl=angle`) is the other way to get GLES from the image's own `libEGL_angle` |
| `ro.opengles.version` | `196610` (0x30002 = GLES 3.2) | `FEATURE_OPENGLES`, ConfigurationInfo |
| `debug.hwui.renderer` | `skiagl` | measured best on the 6T |
| `ro.hardware.gralloc` | `minigbm_gbm_mesa` while the Waydroid vendor allocator is kept; unset when rbgralloc replaces it | see below |

Gralloc, two stages: (A) first bring-up keeps Waydroid's vendor `allocator-service.minigbm` + `mapper.minigbm.so` (GBM bos on the render node, UBWC): GPU buffers just work, rbsf already
parses `cros_gralloc_handle` (`RubiscoGralloc`/`CrosGralloc` in `rbsf::gbuf`, layout UNVERIFIED) and rbwayland imports dmabufs with the modifier. rbgralloc is NOT started (libui takes one `IAllocator/default`).
(B) target: Rubisco's own rbgralloc (`DmaHeapBacking`, `mapper.rubisco.so`). Mesa's EGL Android platform then has to import our buffers: its `u_gralloc` reads the IMapper5 standard metadata
(BUFFER_ID, PLANE_LAYOUTS, FOURCC, MODIFIER: rbgralloc implements all 23 standard types, see docs/core/rbgralloc.md) plus the dmabuf in the handle; modifier is always LINEAR (no UBWC: more GPU
bandwidth), the GPU must accept `EGL_EXT_image_dma_buf_import` of a dma-heap buffer. Everything of (B) is UNVERIFIED (no phone access): the dma-heap path, the aarch64 `rbgralloc-hal`/`mapper.rubisco.so`,
Mesa accepting our metadata. What to check first on the phone: `rbandroid`'s Mesa libs load (`dlprobe`-style: `tools/android/gl/dlprobe.c` is aarch64-capable with the NDK), `vkEnumeratePhysicalDevices`
> 0 (`vkprobe.c`), a GL app (any stage-7 app under `--gfx native`) with `GFXSTREAM` absent and `sf: import buffer` lines in rbsf, then rbgralloc as the allocator.
Nothing in the VM depends on any of this: `--gfx software` stays the contract of the rootless rig.

## 9. Effect consumers, status bar, jobs, typed window mappings (2026-12-15)

The functional cores of the small services returned effects nobody consumed; this section is the effect side.

### 9.1 `effectglue.rs` + `battery_source.rs` (power / battery / uimode / thermal / deviceidle / alarm effects)

`MiscSystem::pump` used to drop the power, thermal, idle, battery, uimode, locale and (non-fire) alarm effects. It now hands them to one
`EffectSink` (`miscface::set_effect_sink`, 3 small edits in miscface: a field, the setter, the drain lines). `effectglue::EffectGlue` is the
sink; everything it touches is behind a trait so the unit tests run the REAL cores with recording fakes and no binder:

| effect | consumer |
|---|---|
| `BatteryEffect::Broadcast` (sticky `BATTERY_CHANGED`, `POWER_CONNECTED/DISCONNECTED`, `BATTERY_LOW/OKAY`) | `BroadcastSender` = `rbsvc_am::Core::broadcast_from_system` as uid 1000 (`BroadcastIntent` -> `rbbcast::BroadcastArgs`: flags, typed extras, sticky, permission; `ArrayList<Bundle>` extras (`BATTERY_LEVEL_CHANGED`) cannot ride in rbbcast's `Bundle` and are dropped) |
| `BatteryEffect::PlugTypeChanged` | `PowerManagerCore::set_plugged` + the jobs' charging constraint; the poll also feeds the jobs' battery-not-low constraint |
| `BatteryEffect::RequestShutdown` | `DeviceHost::request_shutdown` (default: log) |
| `PowerEffect::Broadcast` (`SCREEN_ON/OFF`, + `FLAG_RECEIVER_VISIBLE_TO_INSTANT_APPS` like `Notifier`) | broadcast |
| `SetScreenState`, `SetInteractive`, `CpuWakeLock`, `Reboot`, `RebootSafeMode`, `Shutdown` | `DeviceHost`: `RB_DEVICE_HOST=log` (default, `LogDeviceHost`: logs, performs nothing) or `logind` (`devicehost::SystemDeviceHost`: logind reboot / poweroff on the system bus, screen as a request to the shell, `RB_DEVICE_SCREEN=wake|full|none`; see rbshell.md 3.7); `SetInteractive` also tells the uimode core (auto night mode) |
| `UiModeEffect::ConfigurationChanged{ui_mode}` | `ConfigSink` = `TaskService::update_configuration` (the task service takes the night bit; running tasks get the usual configuration change) |
| `PersistNightMode/PersistCustomTime` | `KvStore` file `<data>/system/rbmisc/uimode`, restored at start with `UiModeCore::load_settings` |
| `NotifyContrast`, `NotifyForceInvertState` | `IUiModeManagerCallback` code 1 / 2 (oneway) |
| `ThermalEffect::NotifyStatus` | `IThermalStatusListener.onStatusChange` (oneway code 1) |
| `IdleEffect::{WhitelistChanged,TempWhitelistChanged}` | `PowerManagerCore::set_device_idle_whitelist / _temp_whitelist` |
| `IdleEffect::Broadcast` | `POWER_SAVE_WHITELIST_CHANGED` (registered only, foreground) |
| `IdleEffect::Persist` | `<data>/system/rbmisc/deviceidle` (user allowlist, one package per line), re-added at start |
| `AlarmEffect::Broadcast` (next alarm clock) | broadcast |
| `AlarmEffect::SetTime / SetTimeZone` | `DeviceHost::set_time / set_time_zone` (`logind` host: timedated `SetTime` / `SetTimezone`); `TIME_SET` / `TIMEZONE_CHANGED` (flags and `time-zone` extra from `AlarmManagerService`) only when the host applied the change (default host refuses: no clock write without privileges) |

Boot ordering (`EffectGlue::boot_completed`, called at the end of `System::finish_boot` after `am.system_ready()`; `RB_BOOT_BROADCASTS=0` turns it off):
`PowerManagerCore::set_boot_completed`, then `USER_STARTED`, `LOCKED_BOOT_COMPLETED`, `USER_UNLOCKED`, `BOOT_COMPLETED` for user 0 through
`rbbcast::helpers` (Android 16 `UserController.finishUserBoot / finishUserUnlocked / finishUserUnlockedCompleted` order; before this nothing sent them).
`TIME_TICK` is a thread (`rbfx-tick`) that wakes at every minute boundary of the wall clock (`ms_until_next_tick`) and sends the
`AlarmManagerService.mTimeTickIntent` broadcast (most-recent delivery group, deferral until active) once boot completed.

The real battery is `battery_source::BatterySource` (the health HAL's place): `SysfsBattery` reads `/sys/class/power_supply` (root is a parameter; the
tests build a fake tree and never read `/sys`), `FixedBattery` is the VM's/the tests' (100 %, full, AC, like the emulator). `RB_BATTERY=fixed|sysfs[:DIR]`, default:
sysfs when it has a `Battery`, else fixed. The poll thread (`rbfx-battery`, 5 s) feeds `BatteryCore::update` + `tick`. UPower is not used: it is a daemon over the same sysfs files.

Fixed in rbmisc: `BatteryCore` treated "no previous report" as unplugged, so the first report of a plugged device sent `POWER_CONNECTED`; `BatteryService.mLastBroadcastPlugType` starts at -1:
first report plugged = nothing, unplugged = `POWER_DISCONNECTED` (test added).

### 9.2 `statusbarface.rs` (`IStatusBarService`, service `statusbar`) + `rbshell_api::StatusBarHost`

All 74 methods answer like `StatusBarManagerService` (permission checks first, exception text of `enforceCallingOrSelfPermission`):
* apps: `expandNotificationsPanel` / `expandSettingsPanel` / `collapsePanels` / `togglePanel` (`EXPAND_STATUS_BAR`; the shade does nothing while `DISABLE2_NOTIFICATION_SHADE`, settings while `DISABLE2_QUICK_SETTINGS`), `disable*`/`disable*ForUser` (`STATUS_BAR`, per-token records, a dead token clears its flags), `getDisableFlags` = `int[2]` of the token's record (the table's empty array would have crashed `StatusBarManager.getDisableFlags`), `setIcon/setIconVisibility/removeIcon`, `setImeWindowStatus`, `get/setNavBarMode` (0/1, else IllegalArgument), `getLastSystemKey` / `handleSystemKey` (parses the `KeyEvent` parcel), `cancelRequestAddTile`;
* SystemUI-only methods (notifications, tiles, biometrics, global actions, sessions, media transfer, `registerStatusBar*`, `shutdown/reboot/restart`...) are gated by their real permission (`STATUS_BAR_SERVICE`, `MANAGE_BIOMETRIC_DIALOG`, `MEDIA_CONTENT_CONTROL`, `CONTROL_DEVICE_STATE`, shell uid for the tile calls) and then accepted and ignored (logged once) because there is no `IStatusBar` peer; before, any app got a silent success.
Effects go to `StatusBarHost` (default `LogStatusBarHost`; `statusbarface::set_host` before the faces are built): collapse/expand/toggle, effective disable flags, icon visibility, IME window status, panel revealed/hidden, power actions, pinning toasts, nav-bar mode. **`ShellBridge` implements it** (`rbshell::statusbar`, `--shell-bus`: calls on the shell's NEW `com.rubisco.Shell.StatusBar` / `.Screen`, rbshell.md 3.7 and the Dart contract 5.7; shutdown / reboot / restart go to logind with `RB_DEVICE_HOST=logind`).
Not relayed: notification clicks/clears from SysUI into `rbsvc-notify` (no SysUI; the shell bridge has its own path through `notify.shell_binder()`).

### 9.3 Jobs through the real framework path (stage 5)

`tools/android/boot/hello-apk` has `HelloJobService` (`BIND_JOB_SERVICE`) and the receiver's `SCHEDULE_JOB` action calls `JobScheduler.schedule`. Stage 5 now
checks: `IJobScheduler.schedule` -> `RESULT_SUCCESS`, `onStartJob` called by `IJobService.startJob` with the job's `PersistableBundle` extras, `jobFinished` (200 ms later, a separate
call from `acknowledgeStartMessage`) arriving in `IJobCallback`, all `CHECK ok` on the first run (the bind through `Core::bind_service_as_system`, `JobParameters` parcel, callback codes 3/7 were already right). androidx WorkManager runs
on the same path (`SystemJobService extends JobService`) but no app using WorkManager was run: UNVERIFIED.

### 9.4 `rbifaces` mappings (`map.cfg`)

`android.view.WindowRelayoutResult` and `android.window.WindowContextInfo` are now `...<rbabi_app::Configuration>` (the generated `addToDisplay*`/`relayout`/`attachWindowContext*` carry real `Configuration`s;
`ConfigBlob` stays in rbabi-window for its own wire tests). `android.graphics.Bitmap` = `rbabi_notif::bitmap::Bitmap` and `android.hardware.OverlayProperties` = `rbabi_window::display::OverlayProperties`; `screenshotWallpaper` and `snapshotTaskForRecents` (the AIDL returns `Bitmap`, not `TaskSnapshot`) are
generated + `nullable_return`; both check `READ_FRAME_BUFFER` ("Requires READ_FRAME_BUFFER permission") and answer null (no wallpaper window / no snapshots in rbwm; the real unknown-task IllegalArgument is not reproduced). `getOverlaySupport` is a typed method; its bytes are pinned against `OverlayProperties.aidl` + `OverlayProperties.java`.

## 8. Stage 8: real third-party-style APKs through the whole stack (2026-12-15)

`RB_EXT_APKS="/abs/a.apk ..." RB_STAGE_WORK=$PWD/android/work/apps8 tools/android/boot/run-stage.sh 8 [-- --app PKG[/Class] ... --stage7-secs N --launch-extra --ez --launch-extra K --launch-extra true]`
(about 45 s warm, 5 min on a fresh data disk). It builds two **pure-Java apps with the SDK tools only** (`tools/android/boot/suite-apk`, `peer-apk`; `build-apk.sh OUT suite|peer`;
aapt2 + javac + d8 + apksigner, no Gradle, same debug key) and drives them as the shell (uid 2000), like stages 5-7, from `crates/rbinit/src/stage8.rs`. APKs from the host (`RB_EXT_APKS`)
go through a read-only ext4 disk mounted at `/rbs/ext` (not the initramfs) and are installed with the same `rbpm-install` path (`IPackageInstaller` session, signature, dex2oat64 through rbinstalld),
after an `uninstall` of their package (a clean slate: F-Droid keeps a saved crash report and shows its CrashActivity at the next launch).

**The suite app** (`com.rubisco.test.suite`, targetSdk 36; every check logs `RbSuite: RESULT <name> PASS|FAIL <detail>` and appends to `files/results.txt`, which the stage also reads from the data disk):
SharedPreferences (commit/apply/persistence across a force-stop), SQLite (200 rows in a transaction, update/delete, constraint exception), own ContentProvider guarded by a custom `normal` permission
(insert/query/update/getType + ContentObserver through the `content` service), dynamic/ordered/manifest broadcasts, a Messenger service in a SECOND PROCESS (`:svc`) + `startForegroundService`
(specialUse) with a notification, a JobScheduler job, a ListView (no RecyclerView), an EditText with the IME flow, `startActivityForResult` into the same app and into the PEER app
(`com.rubisco.test.peer`: other uid, reads our provider with the custom permission), runtime permission request. Driven with `rbtest am start --es steps core|result|perm|ime|prefs`, `input tap/text/key`,
`am broadcast`, `am force-stop`, `pm grant` (all new or extended in `rbtest`).

| behaviour | result (run15) |
|---|---|
| install via the real package path, uid assignment, dexopt, second app installed after the first | PASS (0.1 s warm) |
| fork from the zygote, bindApplication, launch, resume, window focus | PASS |
| SharedPreferences write/apply/persistence across process death | PASS |
| SQLite create/insert/query/update/delete/constraint, db file on the data disk | PASS (`journal_mode=truncate`, the framework default) |
| ContentProvider insert/query/update/getType, ContentObserver notified through the `content` service | PASS |
| dynamic, ordered (priority + final receiver) and manifest (implicit action + package) broadcasts; manifest receiver started by a shell broadcast | PASS (after F36, F37) |
| bound Messenger service in a second process (`:svc`, other pid), `startForegroundService` + `startForeground`, notification visible in `getActiveNotifications`, removed after `stopService` | PASS (after F35, F39) |
| JobScheduler job: schedule, `onStartJob` with the extras | PASS |
| tap -> `AdapterView.OnItemClick`; `input text` -> EditText `TextWatcher` (capitals after F42); Enter -> editor action; IME `startInput` reaches the keyboard bridge | PASS |
| `startActivityForResult` local and to the other app; the other app reads our provider across uids through its `uses-permission` | PASS |
| runtime permission request (`READ_CONTACTS`, `CAMERA`, `POST_NOTIFICATIONS`) | PASS since section 11 (F60-F63): the controller's dialog is drawn (PNG in `RB_OUT_DIR/shots/perm-*`), answered by taps through rbtest input, the app gets `onRequestPermissionsResult`, `pm check` / `pm flags` change |
| Back key reaches the activity | PASS (`KEY down KEYCODE_BACK` in the focused EditText) |

**Failures found on our side, all fixed (each was a real app-visible bug):**

* **F35 no `audio` service** (the roster's catch-all answered `UnsupportedOperationException: audio: transaction 197`): `AdapterView.performItemClick` -> `View.playSoundEffect` ->
  `IAudioService.areNavigationRepeatSoundEffectsEnabled` crashed the app on its FIRST CLICK (any app). `crates/rbserver/src/appface.rs::audio_service` + `audioface_data.rs`: `IAudioService`'s
  AIDL is not in the sparse checkout, so the method table (285 methods, codes, return types, oneway) is generated from the image's own `framework.jar` by `tools/android/boot/gen_dexface.py`
  (`IXxx$Stub.TRANSACTION_*` constants + `Stub$Proxy` signatures from `dexdump -d`; reusable for any framework AIDL interface). Neutral replies except volumes (max 15), ringer mode (normal), `requestAudioFocus`/`abandonAudioFocus` (granted).
  Same file: `trust` (`ITrustManager`: GMS persistent crashed on `isDeviceSecure`), `virtualdevice` (`IVirtualDeviceManager`: `ContextImpl` device-id lookups crashed `system`), `ecm_enhanced_confirmation` (F40).
* **F36 rbtask never told rbproc about activities** (`ProcessManager::set_activity_state` / `set_top_app` had no caller): every app was "background" for the activity manager, so
  `startForegroundService()` from a RESUMED activity threw `ForegroundServiceStartNotAllowedException ... mAllowStartForeground false`, and unordered broadcasts to the app's own receivers were
  deferred as `Reason::Cached`. New `crates/rbserver/src/procstate.rs` (100 ms poll of the task core: visible/paused/stopping per process + the top resumed process -> rbproc), `rbtask::TaskManager::activity_process`.
* **F37 packages never left the stopped state**: nothing called `setPackageStoppedState(false)` when a process started (`ProcessList.startProcessLocked` does), so `FLAG_EXCLUDE_STOPPED_PACKAGES`
  (the default of an implicit broadcast) hid every manifest receiver of an installed app (`sendBroadcast(Intent(ACTION).setPackage(me))` reached no `<receiver>`; the shell's explicit broadcast worked because rbtest sets `FLAG_INCLUDE_STOPPED_PACKAGES`).
  `amglue::TaskBridge::process_attached` now unstops the uid's packages.
* **F38 `rbperm` PERMISSION_REQUEST_STATE_* constants were wrong** (REQUESTABLE 0 / UNREQUESTABLE 1 / GRANTED 2; `Context.java`: GRANTED 0 / REQUESTABLE 1 / UNREQUESTABLE 2): a requestable permission read
  as GRANTED, `Activity.requestPermissions` short-circuited with `granted=true` (while `checkSelfPermission` said denied) and nothing was ever asked. Fixed in `crates/rbperm/src/manager.rs`.
* **F39 foreground-service notifications were never posted** (`ProcessEventsSink::foreground_notification` had no implementation; `getActiveNotifications` was empty). `TaskBridge::foreground_notification`
  reads the `Notification` out of the `setServiceForeground` request and calls `NotifyServer::enqueue_notification_from_foreground_service` (cancel: `remove_foreground_service_flag` + `cancel_notification_with_tag`).
  The notification holds binders (allowlist token, PendingIntents) that live in the parcel's object table, not in its bytes, so `rbsvc-am` now also keeps the request parcel (`NotificationBlob.1: Option<ParcelRef>`).
* **F40 runtime permissions need the permission controller, and the image keeps it in an APEX** (`/apex/com.android.permission/priv-app/GooglePermissionController`): not scanned by rbpm, so
  `getPermissionControllerPackageName()` was null and `ACTION_REQUEST_PERMISSIONS` had no activity (`ActivityNotFoundException` in the app). `rbsvc_pm::install::partitions_under` scans that one APEX priv-app directory,
  `default_config` names the package (`permission_controller`), `permglue::package_state` sets `apex_module_name` so rbperm finds the module's own privapp allowlist
  (`READ_PRIVILEGED_PHONE_STATE` was refused: Application.onCreate crash), and the `ecm_enhanced_confirmation` service exists (`EnhancedConfirmationManager`, restricted settings: nothing restricted).
* **F41 `IConnectivityManager.requestNetwork` threw NPE for `registerDefaultNetworkCallback`** (TRACK_DEFAULT/TRACK_SYSTEM_DEFAULT carry NO NetworkCapabilities; the handler demanded them):
  F-Droid died in `NetworkMonitor.<init>` at startup. `rbsvc-net/src/handlers.rs`.
* **F42 `input text` lower-cased everything** (no shift state on the key events): capitals now carry `AMETA_SHIFT_ON|AMETA_SHIFT_LEFT_ON` (`inputglue.rs`).
* **F43 bring-up race in rbinit stage 2** (not the apps): once rbserver forks its boot-time receivers, the zygote serves rbserver's connection in its native `forkRepeatedly` loop for as long as it keeps sending,
  and rbinit's handshake client (a second connection) can be starved for minutes (stage 2 "timed out waiting for the zygote select loop" in 2 of 8 runs). For stage >= 5 the handshake is now declared passed once the zygote has forked an app for rbserver.
* Test aid, not a bug: `am launch PKG` with several LAUNCHER activities (F-Droid has three aliases) opens the chooser (`ResolverActivity`, process `android`, which crashes in `bindApplication`: `setProcessDataDirectory` NPE);
  `rbtest am launch PKG/Class` and stage 7's `--app PKG/Class` start the component like a launcher does. `rbpm` itself resolves correctly (the two disabled aliases are skipped: test `disabled_activity_aliases_do_not_resolve`).

**Third-party apps (this image, VM, `--gfx software`):**

| app | result |
|---|---|
| F-Droid 2.0.3 (`org.fdroid.fdroid`, official APK from f-droid.org, v2/v3 signature verified by apksigner, cert SHA-256 `43238d51...c9ccab`, targetSdk 37, Compose + Hilt + WorkManager + ACRA, x86_64 lib present) | installs (2.2 s), dexopt, launch: **IconActivity reaches Resumed**, `FDroidDatabase` set up, `InstalledAppsCache` loaded the 128 installed packages through our package manager, WorkManager scheduled its two periodic jobs through `IJobScheduler` (job ids 0 and 1), taps and Back at the bottom-bar and content positions do not crash it. Not reached: anything needing the network (no NIC in the VM: the repo update never runs), screenshots/pixels (the rbsf Host in the VM only logs the imports: ~4 frames committed for the app's layer). targetSdk 37 > the image's 36 is accepted by rbpm and the framework. |
| `com.rubisco.rbmaps` (Flutter, release AND debug APK, x86_64 libs present) | installs, forks, Dart VM starts (debug: "The Dart VM service is listening"), then SIGABRT in `1.raster`: `libEGL: couldn't find an OpenGL ES implementation` (`eglGetDisplay`). `--enable-software-rendering` is refused by `FlutterLoader` in release builds and, accepted in debug, does not avoid EGL initialisation (Impeller/GLES context is created regardless). Needs the phone's GPU path (docs/SYSTEM.md section 7). |
| microG `com.android.vending` / `gsf` / GMS (`rubisco-os/rbandroid/out/cache/microg`) | not run: `com.android.vending` and GMS would replace the image's own copies; `gsf` has no launcher activity. |

**Open (our side, not fixed here):** the four items of the first stage 8 report (runtime-permission dialog, ResolverActivity, 60 fps idle redraw, ashmem) are fixed in section 11 (F60-F67).
What is still open: no network in the default rig (`RB_NET=1`, section 8.2), no camera/Bluetooth/Wi-Fi (`WifiManager` is null: the image's features lack `android.hardware.wifi`), frame pixels are inspected only
through `RB_SF_DUMP` PNGs (`crates/rbserver/src/framedump.rs`: no blur/shadow/rounded-corner/rotation compositing), `GrantPermissionsActivity`'s dialog is answered by coordinates (no accessibility tree).

**What a real F-Droid client additionally needs to be usable** (beyond what is now in place): (1) a NIC with DNS + default network in the guest (user-mode networking in the rig, rbnet/fwmarkd already model the rest) so `NetworkMonitor`, the repo download and `NetworkCallback`s have a network;
(2) WorkManager's `RepoUpdateWorker`/`AppUpdateWorker` run on `SystemJobService` with `NETWORK_TYPE_CONNECTED` constraints: rbmisc's job core must evaluate connectivity before running them (jobs without constraints were proven, constrained ones were not);
(3) installing/updating apps: `PackageInstaller` sessions from an unprivileged installer (`REQUEST_INSTALL_PACKAGES` + `canRequestPackageInstalls` AppOps, the user-confirmation dialog of the shell, `UPDATE_PACKAGES_WITHOUT_USER_ACTION`/`ENFORCE_UPDATE_OWNERSHIP`
update-ownership rules in rbpm), `MANAGE_EXTERNAL_STORAGE`/`READ/WRITE_EXTERNAL_STORAGE` (the `mount` face is neutral, `/storage` emulation untested); (4) a data-sync foreground service with the notification channel/permission flow (works now) and a usable permission dialog (works since section 11);
(5) `android.hardware.camera.any` (QR scan in "swap"), Bluetooth and Wi-Fi/NSD for nearby swap: absent here; (6) real pixel output to look at.

## 10. Stage 7 stability fixes (2026-12-15): F50-F53

The four open items of the stage 7 stability report. (Numbers F40-F43 are used twice in this file by two workers; these start at F50.)

* **F50 "Device is not provisioned" as the first app after a fresh disk: TWO SettingsProvider instances in process `system`** (not ashmem, not a stale client cache).
  Evidence (cold disk, the harness now prints `rbinit: client probe ...` lines, `probe_settings_client` in stage5.rs): right after `cmd settings put global device_provisioned 1`, `cmd settings get` /
  `cmd settings list global` say 1 but `content call --method GET_global --arg device_provisioned` (the path of every client: AM-published provider, `Settings.Global.getInt`) says 0, tracked or not; a value
  written with `cmd settings put` is invisible to `content call GET` and the other way round. `cmd settings` talks to the `SettingsService` that the provider's `onCreate` registers with `ServiceManager`;
  clients talk to the provider the activity manager has published. Two instances, two in-memory states (the second loads the files the first wrote ~150 ms earlier; the warm disk hides it because both load the same
  XML). Cause: the `system` process is a normal app process here (rbserver is not system_server). In `handleBindApplication` the framework reads `Settings` (`GraphicsEnvironment`) *before*
  `installContentProviders`; the AM, like the real one (`ContentProviderRecord.canRunHere`: same uid, same process name), answered "run it here" (holder without provider), so `ActivityThread.acquireProvider` ->
  `installProvider(noisy=true)` built instance A (the only `Loading provider settings` log line); then `bindApplication`'s own `installContentProviders` built instance B, `installProvider` found A under
  `mLocalProvidersByName` ("lost the race") and kept A for the AM, but B's `onCreate` had already run and replaced the `settings` / `device_config` services. Real Android cannot hit this: its providers of
  `system` live in system_server and are installed (`installSystemProviders`) before any client code runs. Fix (rbproc `providers.rs`, `Config::system_standin_processes = ["system"]`): an acquire of one of
  its own providers by a stand-in process, while that provider is in its bind list and not yet published, is answered `NotFound` (null provider: `Settings` returns the caller's default for that early read) instead of
  "run here". Ordinary apps keep the real AMS answer. Test: `early_acquire_of_the_own_unpublished_provider_in_a_system_standin_is_not_run_here`. Result on a cold disk: both views agree (`value=1` for GET tracked/untracked,
  `cmd put` visible to `content get` and vice versa), Settings as the first app: 1 start / 0 deaths, Resumed (before: 4 of 6 cold runs exited).
  About ashmem: A16's `MemoryIntArray` JNI (`android_util_MemoryIntArray.cpp`) calls libcutils `ashmem_create_region`, which uses memfd only when `sys.use_memfd=true` AND the kernel answers the `ASHMEM_GET_SIZE`
  ioctl on a memfd (the Android kernels do, mainline does not) and otherwise `/dev/ashmem`; it is not `ASharedMemory`. When creation fails `GenerationRegistry` just returns the value without a tracker and the
  client (`NameValueCache`) does not cache: no stale value is possible, so the ashmem errors were noise for this bug. The stage 8 worker's `libashmem_memfd.so` shim (rbinit `--ashmem-shim`) now makes the arrays work.
* **F51 `IJobCallback.completeWork` returned "more work remains"** instead of "this item was executing" (`JobServiceContext.doCompleteWork`: `JobStatus.completeWorkLocked(workId)` = true only if `workId` was in the
  executing list; a callback that is not the running job's answers true so `JobParameters.completeWork` does not throw). The old answer was false for the last item, so every `JobIntentService` /
  `JobWorkItem` job threw `IllegalArgumentException: Given work is not active` (Settings Intelligence). rbmisc `job.rs`: `callback_complete_work`, `callback_dequeue_work` (null for a job that is not running or is
  stopping; the call that finds no pending and no executing work finishes the job like `doDequeueWork`: "last work dequeued", no reschedule), executing work goes back to the FRONT of the pending work when the job is
  rescheduled (`JobStatus.stopTrackingJobLocked`). miscface `JobCallback` codes 5/6 use them. Tests: `callback_work_semantics_follow_job_service_context`, `executing_work_is_requeued_when_the_job_is_rescheduled`.
* **F52 shared libraries (`<uses-library>`) were never resolved**: `rbpm::Config::builtin_libraries` was empty in rbserver, and A16's `LoadedApk` loads library jars only through
  `ApplicationInfo.sharedLibraryInfos` (one class loader per entry, `createSharedLibraryLoader`); its `sharedLibraryFiles` loop only adds `.apk` paths. Finsky's `<uses-library org.apache.http.legacy required=false>` therefore
  never saw `org.apache.http.client.HttpClient` (`NoClassDefFoundError`, 200 MB of log per run). Now: `permglue::builtin_libraries` takes the `<library name file>` entries of the image's `permissions/*.xml`
  (jar must exist; dependency order) into `Config.builtin_libraries` (+ `builtin_library_bcp` from `on-bootclasspath-before/since`); rbpm `libcompat.rs` is `PackageBackwardCompatibility` (wear-sdk / android.net.ipsec.ike /
  com.google.android.maps removed, `org.apache.http.legacy` added for targetSdk < 28, HIDL libraries for old system apps, `android.test.mock` after `android.test.runner`, `android.test.base` for targetSdk <= 29
  or after the runner, the apex-style bootclasspath rules; implicit libraries the image lacks are skipped); `infogen` builds `resolved_libraries` (required, static, optional order) into
  `ApplicationInfo.sharedLibraryFiles` AND `sharedLibraryInfos` (builtin entries: path = jar, declaring package `android`); `check_shared_libraries` uses the effective required list. Not done: dependencies of
  APK-declared libraries and split code paths. Tests: rbpm `libcompat` (6), `builtin_libraries_reach_application_info_shared_library_infos`; stage 5 hard CHECK: the hello app (optional `org.apache.http.legacy`) loads
  `org.apache.http.client.HttpClient` (`legacy http: loaded`). Stage 7 Play Store after the fix: no `NoClassDefFoundError`, 1.8 MB of log instead of 200 MB; it now runs far enough to hit the known VM EGL abort
  (`GL extensions crashed before` -> SIGABRT in Finsky's GL probe, restart) and GMS's `Unknown component ...RestoreSessionV0Service` / `IStatsManagerService` null (new open items).
* **F53 bounded process start queue** (rbsvc-am `startq.rs`, `Core::dispatch_starts` / `release_start`). The `Lane::Zygote` drainer already ran forks without the AM lock, one at a time, but `ProcessManager` had no limit on
  *started-but-not-attached* processes: a `BOOT_COMPLETED` that reaches 30 receiver apps forks them all at once, a 4-vCPU guest dex-loads 30 apps, nothing attaches inside `proc_start_timeout` (10 s from the fork), the AM kills and
  restarts them, and other zygote clients (rbinit's stage-2 handshake, F43) starve. The real AMS never does that: the modern broadcast queue cold-starts one receiver process at a time
  (`mRunningColdStart`) and runs at most 4 process queues. Now every `StartProcess` effect goes into `StartQueue`: at most `RB_AM_START_CONCURRENCY` (default 3, 0 = unbounded) processes are *starting*
  (forked or being forked, not yet `bindApplication`ed, dead or failed); activity / service / provider / instrumentation / restart starts go before broadcast-receiver starts and broadcast starts never take
  the last slot (`lazy_max = max - 1`); FIFO; nothing waits while holding a lock (the forks are zygote-lane actions, the queue has its own mutex, slots are released from the `BindApplication`, `ProcessDied` and
  `ProcessStartFailed` effects and a failed/invalid fork). Timeouts: a request that waits 120 s fails like a failed fork (`process_start_failed`, waiters are failed by rbproc), a slot that never attaches is given
  back after 30 s (the AM's own 10 s `proc_start_timeout` kills such a process earlier; this only guards a lost release); the tick re-arms on the queue's deadline. `rbinit --boot-broadcasts 0|1` sets
  `RB_BOOT_BROADCASTS` (see below). `rbserver --start-concurrency N` sets the limit. Tests: startq (4 unit), `bounded_start_queue_forks_a_few_at_a_time` (2 in flight, attach and failed-fork release).
  **Boot broadcasts ON (stage 7, `rbinit --boot-broadcasts 1`), measured**: (a) cold data disk, apps settings/contacts/deskclock/vending: SYSTEM READY after 155 s (the first-boot package scan), then LOCKED_BOOT_COMPLETED/USER_UNLOCKED/BOOT_COMPLETED,
  28 app processes attached over the run (wellbeing, dialer, GMS, quicksearchbox, permissioncontroller, gm...), no zygote handshake timeout, all four launch calls returned, settings 1/0, deskclock 1/0, vending 1/1 resumed, contacts 1/0 created but
  not resumed (the known RequestPermissionsActivity); (b) the same with the queue unbounded (`--start-concurrency 0`): same result, so the queue was not what made it work; (c) warm disk, all 11 apps: 8 resumed (same as without broadcasts;
  chrome/webview are stub APKs, contacts is the permission activity), starts/deaths settings 1/0, contacts 1/0, calendar 1/0, deskclock 1/0, camera2 1/0, documentsui 1/0, photos 2/1, nexuslauncher 5/4 (EGL limit), vending 1/1 (EGL limit in Finsky's GL probe). The queue
  never had to hold anything back there: at most 2 processes were ever starting and 1 waiting (stats line `rbsvc-am: start queue: forking ...` in the trace; ~275 of the queued entries are the boot-time receiver starts that fail at once
  because the zygote socket does not exist yet during the first-boot scan, they take and release a slot immediately). Reason: the broadcast engine (`rbbcast`, a port of `BroadcastQueueModernImpl`) already cold-starts ONE receiver process at a time
  (`running_cold_start`); the earlier flood/handshake timeouts were F43 (rbinit's own second zygote connection starved) and the F40 lock re-entry, both fixed. So the queue is a safety net for every other burst (service restarts, provider processes, a
  PendingIntent storm), not the active limiter of the boot broadcasts. Decision: `RB_BOOT_BROADCASTS` default is now ON for stage 7 and 8, OFF for stages 5 and 6 (their hard checks are timing-sensitive and look at one test app); `--boot-broadcasts 0` restores the quiet stage 7.


### 8.2 F-Droid with a network: the real repo update (2026-12-15; evidence `android/work/net8/`)

`RB_NET=1 RB_NET_CUT_AFTER_INDEX=1 RB_OUT_DIR=DIR RB_SESSION_APKS=apk RB_SHELL_CONFIRM=accept RB_EXT_APKS=android/apks/F-Droid.apk RB_STAGE_WORK=android/work/net8 flock .work/vm.lock tools/android/boot/run-stage.sh 8 -- --app org.fdroid.fdroid/org.fdroid.IconActivity --stage7-secs 80`
(wrapper `android/work/net8/run.sh`, logs `f1..f5.log`, PNGs in `out-fN/shots/NAME/`). The VM has a NIC on qemu's user-mode network (docs/VM.md "Network", docs/svc/net.md "Guest network").

**Result: the official F-Droid 2.0.3 APK does a real repo update through the guest network and lists the apps** (`android/work/net8/evidence/fdroid-repo-updated-apps-listed.png`: "New apps: Phone Sense,
Parked, Nightjar, ReciPath...", "Recently updated", "Most downloaded: Syncthing-Fork, Nextcloud, Termux:API, Element X", Categories). Chain observed in `f2/f4/f5.log` (the app's own log):

1. rbinit brings `eth0` up; rbserver registers it with ConnectivityService (default Network, `NET_CAPABILITY_INTERNET`), `rbnet::probe` GETs `connectivitycheck.gstatic.com/generate_204` through OUR resolver and gets 204
   -> `net: validation of eth0: ... -> Valid in 154 ms` -> `default network now DefaultNetwork { present, internet, validated: true, ethernet }`.
2. WorkManager's constrained `RepoUpdateWorker` (a `JobScheduler` job with a connectivity constraint) is started by OUR job core once the network is validated (`WM-SystemJobService: onStartJob`, `jobFinished reschedule=false` at the end).
3. `HttpManager: HEAD/GET https://f-droid.org/repo/entry.jar` (DNS through `dnsproxyd`/our stub resolver, TLS by the app's own conscrypt), `index-v2.json` 78 122 646 bytes in ~18 s through slirp, mirrors for `entry.jar` HEADs.
4. `RepoUpdateManager: Update repo result: IndexUpdateResult$Processed`, `UpdatesManager: Checking for updates (130 apps)`, `RepoUpdateWorker: finished doWork`, `WM-WorkerWrapper: Worker result SUCCESS`.

Bugs on our side found on the way (all fixed): default route installed before the on-link route (netd, `ENETUNREACH`: every connect failed until fixed); `getNetworkCapabilities`/`getDefaultNetworkCapabilitiesForUser` did not read `callingAttributionTag`;
`getNetworkInfoForUid(own uid)` demanded NETWORK_STACK (crashed GMS' `CronetInit`); the job scheduler ran every constrained job at once (hard-wired "unmetered"), now `JobNetwork` (docs/svc/misc.md).

**VM-only limit that decides the last screenshot**: after the index is processed F-Droid loads icons with Coil as HARDWARE bitmaps (`GrallocUploadThread` -> `libEGL: couldn't find an OpenGL ES implementation` -> SIGABRT; f4.log, 0.4 s after
"Processed"), the same no-GL limit as Launcher3 (section 7). The test therefore takes `eth0` down when the index download completes (`RB_NET_CUT_AFTER_INDEX=1`, `rbinit::net::set_link`): F-Droid then shows the list with placeholder icons and survives.
On the phone (hardware GL) there is no such limit.

**Screenshots (`rbserver::framedump`, `RB_SF_DUMP`)**: the VM compositor keeps each layer's latest gralloc buffer and, when the driver writes `DIR/request`, composes the visible layers (position, scale, clip, alpha) into `screen.png` and one PNG per layer
(`rbinit::stage8::shot`, copied to the rig's `--out-dir`). Used from the Read tool to verify the frames above. Layers hidden by their app (`visible=false`) are not drawn; `screen.txt` lists all layers (`lit_pixels`).

### 8.3 The unprivileged installer flow (stage 8.8; `f4.log`, `f5.log`)
The suite app (declares `REQUEST_INSTALL_PACKAGES`, an ordinary uid) installs `de.markusfisch.android.binaryeye` (a real F-Droid-repo APK) with `PackageInstaller` exactly like F-Droid does (`createSession`, `setRequestUpdateOwnership(true)`, `PACKAGE_SOURCE_STORE`,
`openWrite` + `fsync` + `close`, `commit(IntentSender)`), checked on the app's own log (`RbSuite: INSTALL ...`):
`canRequestPackageInstalls() = false` (AppOps `REQUEST_INSTALL_PACKAGES` default) -> the shell's toggle (`rbtest appops set-mode 66 UID PKG 0` = `IAppOpsService.setMode`) -> `true` -> commit -> `STATUS_PENDING_USER_ACTION` with the
`CONFIRM_INSTALL` intent -> the ShellPrompt seam gets `ConfirmationRequest::Install` (rbserver's `TestShellPrompt`, `RB_SHELL_CONFIRM=accept|deny`, `RB_SHELL_CONFIRM_MS`, answers with `setPermissionsResult` like the shell) -> `STATUS_SUCCESS` ->
the package is installed (`getPackageInfo` versionCode 184). Fixed for it: `PackageInstaller.Session.openWrite` returned the raw file fd but the framework client (`fw.revocable_fd` false) speaks the **FileBridge** protocol on it (`EBADF` at `fsync`):
`rbsvc-pm/src/bridge.rs` is the server (+ `BridgeWriter` client used by `rbpm-install`); `is_install_from_unknown_sources_allowed` was hard-wired `true`, now the AppOps mode (`permglue.rs`).
Not covered: the deny path in a run (`RB_SHELL_CONFIRM=deny` is wired, not exercised), update-ownership enforcement of a SECOND installer (`INSTALL_REQUEST_UPDATE_OWNERSHIP` is accepted by rbpm; no test with two installers), `UPDATE_PACKAGES_WITHOUT_USER_ACTION` silent updates,
`cmd appops` / `cmd package` shell commands (`Not a data message (74)`: the services do not answer `SHELL_COMMAND_TRANSACTION`; `rbtest appops` replaces them).

### 8.4 Breadth: nine more real APKs from the F-Droid repo (`android/apks/`, run `b1.log`, shots `out-b1/shots/`; installed with the VM NIC on, driven by stage 8.7)
All nine install through the real package path (0.6-8.3 s each, dexopt). Launch results (our-side causes read from the apps' own stack traces):

| app | result | cause on our side |
|---|---|---|
| Binary Eye 1.76.1 | **launches, no crash, "Welcome!" screen verified in the frame readback** | - |
| Aegis 3.4.3 | resumes, then crashes in its intro | `auth` service (`IAuthService`, biometrics): `UnsupportedOperationException: auth: transaction 7` (`canAuthenticate`); needs a face answering `BIOMETRIC_ERROR_NO_HARDWARE` (12) (method table via `gen_dexface.py`) |
| Markor 2026.10.0 | crashes at `Application`/`MainActivity` creation | `Environment.getExternalStorageDirectory()` -> `StorageVolume[]` is empty (`mount` service `getVolumeList` is neutral): needs the primary emulated volume |
| VLC 3.7.2 | `androidx.startup.InitializationProvider` crash | same empty `StorageVolume[]` |
| NewPipe 0.29.1 | `Unable to start activity`: `UnsupportedOperationException: IAppTask.getTaskInfo` | rbsvc-task's `IAppTask` (activity task handle) not implemented |
| KDE Connect 1.37.6 | activity resumes, `BackgroundService` crashes (2x) | `getSystemService(NSD_SERVICE)` is null (no `servicediscovery` service): `MdnsDiscovery.<init>` NPE |
| Fossify Notes / Gallery / Calendar | `am launch PKG` opens the chooser instead of the app (first activity never resumes) | more than one enabled MAIN/LAUNCHER alias resolved by rbpm (the aliases `android:enabled` handling) and the ResolverActivity path; launch with the alias class name once known |

## 11. Rendering: our own Mesa for bionic, Vulkan first (2026-12-15)

Decision (user): the render path is OUR Mesa build for bionic, Vulkan-first: **radv** on the laptop (AMD Radeon 780M, x86_64, no LLVM), **turnip** (Adreno 630, aarch64) on the phone; GLES apps go through the image's own
**ANGLE** (`/system/lib64/libEGL_angle.so`, `libGLESv2_angle.so`, Vulkan backend) on top of that Vulkan; HWUI draws with Skia-Vulkan (`ro.hwui.use_vulkan=true`, `debug.hwui.renderer=skiavk`); buffers come from **rbgralloc**
(not Waydroid/Lineage minigbm, not Lineage Mesa prebuilts). Replaces the "Mesa inside the container / minigbm" text of 7.4 for the phone; 7.1-7.3 (the VM has no GPU, `--gfx software`) stay true.

### 11.1 The Mesa build (`android/mesa/build.sh [x86_64|aarch64] [--reconfigure] [--clean]`, idempotent, ~60 s clean on 6 jobs)

* **Mesa 26.3.2** (tarball `archive.mesa3d.org/mesa-26.3.2.tar.xz`, sha256 `a517285d...b103d`, kept in `android/mesa/dl/`, extracted to `android/mesa/src/`). Newest stable at the time; `-Dplatform-sdk-version=36` is accepted and `src/util/u_gralloc` has the IMapper4/5 code.
* **NDK r29** (`29.0.14206865`, stable; r28c and r30-beta1 are the other installed ones; Mesa's docs name no NDK, their example cross file uses an API 34 clang). r29's newest sysroot is API 35, so clang targets `x86_64-linux-android35` /
  `aarch64-linux-android35` while Mesa is told `ANDROID_API_LEVEL=36` (the image's bionic is API 36: `/apex/com.android.runtime/lib64/bionic/libc.so`; nothing newer than 35 is linked). Cross files: `android/mesa/cross/<arch>-android.ini` (generated).
* Options: `-Dplatforms=android -Dandroid-stub=true -Dandroid-libbacktrace=disabled -Dplatform-sdk-version=36 -Dvulkan-drivers=amd -Dgallium-drivers= -Dllvm=disabled -Degl=disabled -Dgles1/2=disabled -Dopengl=false -Dglx=disabled -Dgbm=disabled
  -Dallow-fallback-for=libdrm -Dlibdrm:default_library=static -Dexpat:default_library=static -Dbuildtype=release --prefix=/vendor --libdir=lib64` (+ `-Dvulkan-drivers=freedreno -Dfreedreno-kmds=msm` for aarch64).
  `android-stub=true`: the NDK has no libcutils/libhardware/libsync/libnativewindow; Mesa's `src/android_stub` provides link-time stubs and the image's REAL libs are used at run time
  (`NEEDED`: libhardware, liblog, libnativewindow, libsync, libz, libm, libdl, libc: all in `/system/lib64`).
  **libdrm 2.4.133 (+ libdrm_amdgpu) comes from Mesa's wrap and is linked STATIC** (the image has its own, different `libdrm.so`; two would clash in one namespace).
* Host tools: Mesa's python deps in `android/mesa/venv` (meson 1.12.1, mako, pyyaml, packaging, ply); `bison`/`flex` are not installed on the laptop and there is no sudo: `dnf download` + `rpm2cpio | cpio` unpack them into `android/mesa/hosttools/`
  (wrapper scripts set `BISON_PKGDATADIR`/`M4`); `glslangValidator` (host) is used for radv's BVH shaders. Nothing outside `android/mesa/` is written, no /tmp.
* **The HAL**: there is no separate wrapper in 26.3. `src/vulkan/runtime/vk_android.c` exports `HMI` (a `hwvulkan_module_t`, id `vulkan`) from the driver library itself, so `libvulkan_radeon.so` IS the HAL. Install = copy to
  `out/<arch>/vendor/lib64/hw/vulkan.<name>.so`, `patchelf --set-soname vulkan.<name>.so --remove-rpath`, `llvm-strip --strip-unneeded` (21.3 MB -> 18.0 MB x86_64 radv, 14.2 MB aarch64 turnip). `<name>` = `ro.hardware.vulkan`: **`radv`** / **`freedreno`**.
  Also installed: `vendor/share/libdrm/amdgpu.ids` (libdrm's marketing names, else "AMD Radeon  780M" is missing from the device name). Unstripped copy in `out/<arch>/debug/`.
  Output (x86_64): `out/x86_64/vendor/lib64/hw/vulkan.radv.so`, `out/x86_64/vendor/share/libdrm/amdgpu.ids`. aarch64 builds too (`out/aarch64/vendor/lib64/hw/vulkan.freedreno.so`, 2126 dynsyms incl. `HMI`); **not run on the phone** (no device access).
* **Our one Mesa patch** (`android/mesa/patches/`, applied by build.sh): a new `u_gralloc` backend `u_gralloc_rubisco.c` (+ 4 hook lines). Why: with `android-stub=true` Mesa cannot build its IMapper4/5 backend (`u_gralloc_imapper5_api.cpp` needs libui's C++ headers:
  `ui/GraphicBufferMapper.h`, generated AIDL/HIDL graphics headers; no AOSP tree here), and the remaining backends (CrOS `perform()`, libdrm, qcom, fallback) do not know our handle. rbgralloc's handle is self describing
  (`rubisco_gralloc_handle_v1`: magic `RBGB`, fourcc, planes, strides, offsets, sizes, modifier in the 24 ints; fds = planes), so the backend reads it directly: no mapper call, no alloc, no fd opened; it is tried first and answers `-EINVAL` for any other handle.
  The IMapper5 route stays possible later (needs the AOSP `ui` headers on the include path and `dep_android_ui`).

### 11.2 How a driver tree reaches the Android root (`rbinit`)

`crates/rbinit/src/gfx.rs` (+ 3 additive lines in `android_fs.rs`, 4 in `main.rs`):

| piece | what |
|---|---|
| `rbinit boot ... --gfx vulkan [--vulkan-hal NAME] [--vendor-overlay DIR]...` | new `Gfx::Vulkan` next to `software` (default, VM) and `native`. `--vendor-overlay DIR` (repeatable, first wins) layers DIR (laid out like `/vendor`: `android/mesa/out/x86_64/vendor`) over the image's read-only `/vendor` with a read-only overlayfs (`gfx::mount_vendor_overlay`, plain `mount(2)`, retried with `userxattr` for user namespaces) right after the partition bind mounts, in rbinit's own mount namespace: the image is never modified, the HAL is in every Android process's `/vendor/lib64/hw` (the `sphal` namespace's search path). DIR is a path as rbinit sees it (rbnative: `tools/host/run-native.sh --gpu --add $PWD/android/mesa/out/x86_64/vendor:/rbs/mesa-vendor ... -- rbinit boot ... --gfx vulkan --vendor-overlay /rbs/mesa-vendor`) |
| properties of `--gfx vulkan` | `ro.rubisco.gfx=vulkan`, `ro.hardware.vulkan=radv` (`--vulkan-hal`; `freedreno` on the phone), `ro.hwui.use_vulkan=true`, `debug.hwui.renderer=skiavk`, `ro.hardware.egl=angle`, `ro.opengles.version=196610` (GLES 3.2: **unverified**, ANGLE-on-radv not run yet). `--set` on the command line still wins |
| software UI policy | OFF in this mode (`rbserver_env` empty): apps keep `FLAG_HARDWARE_ACCELERATED`, the image's `android.hardware.vulkan.*` feature XMLs are no longer filtered out |
| tests | `gfx::tests::parse_and_overlay` (props of every mode); `vendor_overlay_layers_over_the_image_vendor` is `#[ignore]`d (needs a mount namespace: `unshare -Urm <test binary> vendor_overlay --ignored` with `RB_OVL_TMP=dir`): passes (image files stay, first dir wins, read-only). `--gfx software|native` unchanged |

Not run end to end: `rbinit boot --gfx vulkan` inside the bare-metal runner (`tools/host/run-native.sh`, another worker's), and the VM has no GPU. What was verified is the same layering done by hand (11.3).

### 11.3 Host evidence WITHOUT the runner (`tools/android/gl/hostns.sh`)

`hostns.sh` runs a bionic program of `android/rootfs` on this host in a private user+mount+pid+net namespace (no root, nothing written outside `android/work/hostns`): tmpfs root, `/system /apex /product /system_ext` read-only binds, `/vendor` = overlay of
`--vendor DIR`s over the image's, `/dev` with null/zero/random/urandom/tty + `renderD128` + `dma_heap/system` bind mounts, the host's `/sys`, fresh `/proc`, `/data /tmp /linkerconfig` tmpfs, the property area from `propfs.py`, the REAL `linkerconfig`,
and a logd stand-in (`logd_standin.py`; liblog lines come out as `[logd D] MESA: ...`). `RB_STRACE=file` runs it under a host strace (unpacked into `hosttools/`). The probe binary must live under `/tmp/...` (`dir.system = /tmp` in the generated linker config) to get the `sphal` namespace.

```
$ tools/android/gl/gralloc-vk-test.sh probe          # = vkdev under hostns.sh --vendor android/mesa/out/x86_64/vendor --prop ro.hardware.vulkan=radv
[logd I] vndksupport: Loading vulkan.radv.so from current namespace instead of sphal namespace.   (before the /tmp trick; with it the sphal namespace is used)
instance version 1.4.0
vkCreateInstance = 0
vkEnumeratePhysicalDevices = 0 count=1
device 0: AMD Radeon 780M Graphics (RADV PHOENIX)  type=1 api=1.1.363 driver=0x6803002 vendor=0x1002 device=0x15bf
  VK_KHR_swapchain yes | VK_EXT_external_memory_dma_buf yes | VK_KHR_external_memory_fd yes | VK_EXT_image_drm_format_modifier yes
  VK_KHR_external_semaphore_fd yes | VK_ANDROID_external_memory_android_hardware_buffer yes | VK_ANDROID_native_buffer no (hidden by libvulkan; it enables it in the driver when VK_KHR_swapchain is requested)
```
The image's real `libvulkan.so` found `vulkan.radv.so` in `/vendor/lib64/hw` via `ro.hardware.vulkan`, `hw_get_module`-style open through the sphal namespace, and radv talked to `/dev/dri/renderD128` (`api=1.1` because the probe asked for 1.1; the driver is 1.4). Without the `amdgpu.ids` the name lost "780M".

### 11.4 rbgralloc <-> Mesa, end to end (`tools/android/gl/gralloc-vk-test.sh`)

`crates/rbgralloc/examples/gralloc_vk.rs` allocates a W x H RGBA_8888 buffer through `rbgralloc::Allocator` on `/dev/dma_heap/system` (usage GPU_TEXTURE | GPU_RENDER_TARGET | CPU_READ_OFTEN | CPU_WRITE_OFTEN; the binder service wraps the same `Allocator::allocate`),
hands the plane fd + the 24 handle ints to `tools/android/gl/vkgralloc.cpp` (bionic, NDK) inside `hostns.sh`, which (1) imports the raw handle with OUR mapper (`mapper.rubisco.so`, x86_64 build, loaded from the `sphal` namespace) and reads the standard metadata,
(2) creates a device through the image's loader, (3) imports the dma-buf TWICE into radv, (4) clears with `vkCmdClearColorImage`, (5) reads back with the GPU (copy to a host buffer) AND with the CPU through the mapper (`lock` -> `DMA_BUF_IOCTL_SYNC`).
Path 1 = `VK_EXT_external_memory_dma_buf` + `VK_EXT_image_drm_format_modifier` (explicit LINEAR layout from the handle); path 2 = `VkNativeBufferANDROID` in `vkCreateImage` (what libvulkan's swapchain gives the driver: Mesa `u_gralloc` -> `radv_image_from_gralloc`).

```
gralloc_vk: dma-heap 256x128 stride 256 px, 1 plane fd(s), ints [52424742, 00000001, 34324241, 00000001]
[logd D] MESA: Using the Rubisco gralloc handle (rbgralloc)
ok:   mapper.importBuffer(raw handle: 1 fds, 24 ints) = 0
mapper metadata: BUFFER_ID=0xbb5ad88200000001 WIDTH=256 HEIGHT=128 LAYER_COUNT=1 PIXEL_FORMAT_REQUESTED=1 FOURCC=AB24 MODIFIER=0x0 ALLOCATION_SIZE=135168 PLANE_LAYOUTS=505 bytes CHROMA_SITING=130 bytes
ok:   the fresh dma-heap buffer reads as zeros through the mapper
device: AMD Radeon 780M Graphics (RADV PHOENIX)
---- path 1: VK_EXT_external_memory_dma_buf + VK_EXT_image_drm_format_modifier
ok:   vkCreateImage(dma-buf, explicit LINEAR layout offset=0 pitch=1024) = 0
ok:   vkGetMemoryFdPropertiesKHR(dma-heap fd) = 0 memoryTypeBits=0x820 (image needs 0xaad)
ok:   vkAllocateMemory(import dma-buf, 131072 bytes, type 5) = 0     ok: vkBindImageMemory = 0
GPU readback pixel(1,1) = 4080bfff, want 4080bfff      ok: ... 0 of 32768 pixels differ
CPU (mapper.lock) pixel(1,1) = 4080bfff                ok: the CPU reads the GPU's clear through the dma-buf: 0 of 32768 pixels differ
---- path 2: VK_ANDROID_native_buffer
ok:   vkCreateImage(VkNativeBufferANDROID handle=1 fds/28 ints) = 0     (28 = the 24 contract ints + the mapper's 4 process-local ints)
GPU readback pixel(1,1) = bf7f40ff, want bf7f40ff      ok: 0 of 32768 pixels differ
CPU (mapper.lock) pixel(1,1) = bf7f40ff                ok: 0 of 32768 pixels differ
PASSED (0 failures)
```
Also PASSED with `SIZE=1080x2340` (2 527 200 pixels per path). Log: `android/mesa/gralloc-vk-test.log`.

**Interplay findings** (what Mesa asks rbgralloc for, and whether we answer):
* WSI usage (`vk_common_GetSwapchainGrallocUsage2ANDROID`): producer `GPU_RENDER_TARGET` (1<<9), consumer `GPU_TEXTURE` (1<<8), front buffer `FRONT_BUFFER` (1<<32): all inside rbgralloc's `VALID_BITS`; the buffer test uses exactly these.
* Mesa's own IMapper4/5 backend (not built, see 11.1) would read through libui: PIXEL_FORMAT_FOURCC, PIXEL_FORMAT_MODIFIER, ALLOCATION_SIZE, LAYER_COUNT, PLANE_LAYOUTS (strideInBytes, offsetInBytes), CHROMA_SITING, DATASPACE. rbgralloc answers all of them (the test decodes the first eight from the real mapper and sees the sizes of PLANE_LAYOUTS 505 B / CHROMA_SITING 130 B;
  `getStandardMetadata` output starts with gralloctypes' header: u64 length 53 + `android.hardware.graphics.common.StandardMetadataType` + i64 type, a decoder that skips it reads garbage = "53" for every integer). Its "offset == 0 for plane i>0 means another dma-buf" rule is harmless here (our planes share one object and offsets of planes > 0 are non-zero: NV12/YV12).
* The import uses `handle->data[0]` as the dma-buf and `getMemoryFdProperties` memory types 0x820 (GTT) of the system heap: amdgpu imports a `/dev/dma_heap/system` buffer (non-amdgpu exporter, pages) and the GPU and the CPU see each other's writes after a fence/`DMA_BUF_IOCTL_SYNC`. The object is bigger than the image (pixels + metadata page + reserved region: 135168 vs 131072 bytes): radv/`vk_android` use the image's own size, not `ALLOCATION_SIZE`, so the trailing page is harmless.
* Format map checked: RGBA_8888 -> `AB24` (DRM_FORMAT_ABGR8888) -> `VK_FORMAT_R8G8B8A8_UNORM`; stride in pixels (`GraphicBuffer.stride`) x 4 = the handle's byte stride; radv `ac_surface_override_offset_stride` accepts the 64-byte-aligned pitches of 256 and 1080 pixel widths.
* **No change to `crates/rbgralloc` was needed.** Open on its side: the modifier is always LINEAR, so radv renders and samples linear images (works, but not the GPU's optimal tiling/DCC: more bandwidth; a GPU-aware allocator would have to pick a modifier from what the render node supports and put it in the handle's modifier ints + `PIXEL_FORMAT_MODIFIER`; rbsf/the compositor then must import it).

### 11.5 What is blocked / next

1. **ANGLE (GLES)**: `libEGL` -> `libEGL_angle.so` with `ro.hardware.egl=angle` starts, then libbinder waits forever for `servicemanager.ready` (`tools/android/gl/eglprobe.c`, GLES3 pbuffer clear + `glReadPixels`): needs rbsm + rbgralloc-hal (binderfs), i.e. the full rig (rbnative/VM), not this namespace. First thing to run there.
2. `rbinit boot --gfx vulkan --vendor-overlay` in the bare-metal runner with `--gpu`; then HWUI Skia-Vulkan in a real app (the swapchain path: `vkGetSwapchainGrallocUsage2ANDROID`, `vkAcquireImageANDROID`, `vkQueueSignalReleaseImageANDROID` with real sync fds, compositing by rbsf) and Flutter/Impeller on top.
3. Turnip: `out/aarch64/vendor/lib64/hw/vulkan.freedreno.so` exists, needs the phone (`--vulkan-hal freedreno`, aarch64 `mapper.rubisco.so`/`rbgralloc-hal` from `tools/android/gralloc`, the msm render node, the dma-heap on the 6T kernel); the UBWC modifier question of 11.4 is the main performance topic there.
4. radv driver version/limits seen by apps: `api=1.1.363` is the app's requested version; extensions/features exposed to apps are the loader's whitelist (`VK_ANDROID_native_buffer` is not one).
5. Mesa: IMapper5 `u_gralloc` backend (instead of the Rubisco one) once AOSP `ui` headers are available; `-Dandroid-strict` is at its default (true).

## 11. Stage 8 open items fixed (2026-12-15): F60-F67

The four open items of section 8 (the numbers F54-F59 belong to other workers). Everything below is verified by `RB_STAGE_WORK=android/work/w16 tools/android/boot/run-stage.sh 8` (the suite app, see
`stage8.rs` 8.1 idle check, 8.3b chooser, 8.4 permission rounds) and has host unit tests.

* **F60 the permission controller never got its permissions: nobody told rbperm who the platform roles are.** `AppIdPermissionPolicy` grants `signature|installer|verifier` permissions
  (`GRANT_RUNTIME_PERMISSIONS`, `REVOKE_RUNTIME_PERMISSIONS`: the permission controller is counted as an installer) to the packages of `KnownPackages` (`PACKAGE_INSTALLER`, `PACKAGE_PERMISSION_CONTROLLER`, `PACKAGE_VERIFIER`,
  `PACKAGE_SETUP_WIZARD`, ...), and `rbperm::PermissionManager::set_known_packages` was never called by rbserver (the controller's `getPermissionFlags` then died with the SecurityException of section 8). It is
  module-signed (APEX `com.android.permission`), so no signature match could help; the role is the real path. `permglue::refresh_known_packages` (before every `PermGlue::sync` / `sync_all`) resolves each role through the
  package manager's well-known packages and keeps only SYSTEM packages (`Computer.filterOnlySystemPackages`). Tests: rbserver `known_roles_resolve_only_installed_system_packages`, rbperm
  `a_module_signed_apex_permission_controller_holds_the_runtime_permission_manager_permissions_only_by_role` (no role: not granted; role: granted; another module-signed package: not granted).
  The privapp allowlist half (priv-app in an APEX: `apex_module_name` + the module's own `privapp_allowlist_*.xml`) was already in place (F40).
* **F61 permission groups and permissions lost their resource ids.** The controller's dialog died in `GrantPermissionsViewHandlerImpl.updateDescription` (`Icon.createWithResource("android", 0)`: `Resources$NotFoundException`):
  `PermissionGroupInfo.icon/labelRes/descriptionRes/requestRes/requestDetailRes/backgroundRequestRes/backgroundRequestDetailRes/flags/logo/banner` were all 0, because `rbpm::model::PermissionGroup` kept only name and
  priority (and `Permission` only the label id) and rbperm's group info only two strings. Now `ItemRes` (rbpm), `ItemResources` (rbperm) carry them from `rbapk` (`permissionGroupFlags`, `requestDetail`, `backgroundRequest`,
  `backgroundRequestDetail`, `logo`, `banner` are parsed now) through `permglue::package_state` to `rbsvc-perm::conv` (`item_res`). The parsed-package cache entries carry the model version in their fingerprint
  (`rbpm::scan::PARSED_MODEL_VERSION` = 2) so older caches are parsed again. Tests: rbpm `permission_group_resources_survive_the_parsed_package_cache`, rbsvc-perm `group_and_permission_carry_their_resource_ids_to_the_wire`.
* **F62 a `Spanned` `CharSequence` in `WindowManager.LayoutParams` failed `relayout` with `BAD_TYPE`** (Java: `IllegalArgumentException` from `BinderProxy.transactNative`, the controller process died). The dialog sets its
  accessibility title from a styled string resource ("Allow <b>App</b> to ..."), which `TextUtils.writeToParcel` writes as kind 0 + one record per `ParcelableSpan` + 0. `rbabi-window::layout_params::CharSequence` now reads
  such texts (keeps the characters, skips the spans of every `TextUtils.*_SPAN` whose payload is plain data; `TextAppearanceSpan`, `TypefaceSpan`, `TtsSpan`, `EasyEditSpan`, `LineBreakConfigSpan`, `SuggestionSpan`
  are logged as `BUG:` and refused). A failing `relayout` argument parse is logged (`rbsvc-window: BUG: relayout: the arguments cannot be read`).
* **F63 touches never reached a dialog's views: stale window list and no window-space transform.** (a) A dialog window is added with an EMPTY frame (28,1170,1052,1170 for the permission dialog) and gets its size at the first
  layout, but the dispatcher's window list was rebuilt only on channel register / unregister / focus changes. `InputHost::windows_changed` (new, default no-op) is called on every `SetLayerGeometry` effect
  (`InputMonitor.updateInputWindowsLw` runs on every layout pass in the real server); rbserver's `InputGlue` rebuilds the list. (b) `WindowInfo.transform` stayed the identity, so a touch reached a window away from the display origin in
  DISPLAY coordinates (fine for full-screen windows, which is all the earlier taps hit): `inputglue::window_info` gives every window `Transform::for_window(frame.left, frame.top)`, the real dispatcher's display -> window space. Test:
  `a_window_away_from_the_origin_gets_window_space_coordinates` (display (540,1383) is (512,761) in the permission dialog).
* **F67 `Activity.onEnterAnimationComplete` was never called, and the permission dialog ignores every touch until it is** (`GrantPermissionsActivity.mEnterAnimationCompleted`, an anti-tapjacking guard). The real server sends
  `IApplicationThread.scheduleEnterAnimationComplete(token)` when the activity's app transition finishes; nothing here ever did (the call existed only as an `unsupported` stub). With no transitions, an activity's enter animation is
  over when its window first draws: rbwm's `ActivityDrawn` effect now reaches `rbsvc_window::deps::ActivityHost::activity_drawn` (new seam, default no-op), rbserver's `WmGlue` maps the token to its activity and
  `TaskService::enter_animation_complete` sends transaction 45 (`rbabi_lifecycle::schedule_enter_animation_complete`) to the activity's process. Test: `enter_animation_complete_is_transaction_45_with_the_activity_token`.
* **F64 ResolverActivity (chooser) could not start or list anything**, three separate faults:
  (a) the chooser's `ActivityInfo` was a bare `ApplicationInfo` (no source dir, **no data dir**): the process forked for it died in `handleBindApplication` (`VMRuntime.setProcessDataDirectory(null)`). rbpm
  `resolve.rs::resolver_activity_info` is `PackageManagerService.setPlatformPackage`'s `mResolveActivity`: the full `ApplicationInfo` of package `android` (`/data/system` data dir), process `system:ui`, flags
  `EXCLUDE_FROM_RECENTS|RELINQUISH_TASK_IDENTITY|CAN_DISPLAY_ON_REMOTE_DEVICES|HARDWARE_ACCELERATED`, theme `Theme.Material.Dialog.Alert` (0x01030226), `documentLaunchMode` never, resizeable, the config-change bits.
  (b) that process died again in `RenderThread` -> EGL (`FLAG_HARDWARE_ACCELERATED`): the software UI policy (section 7.2) must apply to the chooser's flags too (`component_flags_for_policy`).
  (c) `ResolverListController` drops every `ResolveInfo` whose `userHandle` is null ("Skipping ResolveInfo with no userHandle"): the sheet said "No apps can perform this action." `ComponentResolver.ActivityIntentResolver.newResult`
  sets `userHandle = UserHandle.of(userId)` and `iconResourceId = info.getIcon()` for activities and receivers; `rbsvc-pm::convert::resolve_info` wrote -2 / 0. Tests: rbpm `the_chooser_is_the_platform_packages_resolve_activity`,
  rbsvc-pm `activity_resolve_infos_carry_their_user_handle_and_icon_resource`. Stage 8.3b: an implicit `com.rubisco.test.PICK` intent with two handlers (suite + peer) opens the sheet, a tap on the first row and on "Just once" launches the
  peer app, the result comes back to the suite.
* **F65 ashmem: `libashmem_memfd.so`** (`tools/android/ashmem/`). A16 libcutils `ashmem_create_region` uses memfd only when `has_memfd_support()` (`sys.use_memfd` AND the kernel answers `ioctl(memfd, ASHMEM_GET_SIZE)`:
  an Android-common-kernel patch) and otherwise opens `/dev/ashmem<boot_id>`; mainline kernels (the rig's host kernel, the phone's 7.3.7) have neither, so `MemoryIntArray` (SettingsProvider `GenerationRegistry`),
  `SharedMemory`, `ASharedMemory_create`, CursorWindow/Bitmap blobs all failed. Every other libcutils ashmem function already has an ioctl-free memfd branch (`is_memfd_fd`: readlink `/memfd:`, fstat,
  `F_SEAL_FUTURE_WRITE`); only the creation is gated. The shim (C, 80 lines, NDK clang for x86_64/aarch64, `build.sh`) redefines `ashmem_create_region` (the memfd path of `ashmem-dev.cpp`, same sealing) and
  `has_memfd_support`, and steps aside (RTLD_NEXT) when a real ashmem device exists. rbinit `--ashmem-shim PATH` copies it to `/system/lib64/libashmem_memfd.so` (briefly remounting `/system` rw, like the gralloc mapper)
  and sets `LD_PRELOAD` in the zygote's environment only (every app forks from it; glibc daemons are untouched). `run-stage.sh` builds and passes it. Test: `tools/android/ashmem/test.sh` (host: memfd name, size,
  seals, owner-rw / reader-ro mappings, NULL name) and stage 8 (`shm.create_map`: `SharedMemory.create/mapReadWrite/setProtect/mapReadOnly` across a Parcel; `settings.read`; zero `ashmem creation failed` lines).
  Relation to the Settings "device not provisioned" cold-boot bug (F50): none; with a failing tracker `NameValueCache` never caches, so no stale value was possible (see F50).
* **F66 an idle app redrew at 60 fps forever: the relayout reply's `MergedConfiguration` did not equal what the client rebuilds.** Two separate defects looked like one:
  (a) `BLASTBufferQueue: Faking releaseBufferCallback from transactionCompleteCallback` on every frame: the headless host released the buffers a commit displaced AFTER it reported the present, so rbsf's
  `previousReleaseCallbackId` could not ride the stats of the transaction that replaced them (the client pops the release callback out of the stats BEFORE it runs the completed-transaction callback, and BBQ fakes
  whatever is still in `mSubmitted`). `sfglue.rs` now releases first, then presents (the order SurfaceFlinger has: the displaced buffer's release fence is known when the present completes); the rbsf core already
  handled both orders (tests `second_buffer_displaces_the_first_and_release_goes_through_the_stats_if_early`, `late_release_after_present_uses_on_release_buffer`). Fake releases per run: 478 -> 0.
  (b) the real loop (a bare static TextView window committed 57 frames/s): a Java stack sampler in the suite app (`--es steps probe`) showed `IWindowSession.relayout` + `performConfigurationChange` in every
  `Choreographer.doCallbacks`. `ViewRootImpl.performTraversals` re-applies the configuration whenever `mPendingMergedConfiguration` (the reply) differs from `mLastReportedMergedConfiguration` (rebuilt by the client:
  `MergedConfiguration.setConfiguration(global, override)` = `unset(); updateFrom(global); updateFrom(override)`), and `updateConfiguration` forces the next relayout and a layout request: relayout -> config
  change -> relayout, one frame at a time. rbsvc-window sent rbwm's own `merged` (override replaces whole fields: `window`, `screenLayout`, `uiMode`), which is not what `Configuration.updateFrom` produces (per-bit
  merges of screenLayout / uiMode / colorMode, `appBounds` replaced only when non-null, ...). Now `rbabi_app::Configuration::update_from` / `merged_with` port `Configuration.updateFrom` and
  `WindowConfiguration.updateFrom`, and `convert::merged_config` sends `merged_with(global, override)`. Tests: rbabi-app `update_from_tests` (5). Stage 8 check: an idle activity commits 0 frames in 5 s (before: 265-290), 0 BBQ fake releases.
  Not done: the rbwayland (phone) presenter releases a displaced buffer on `wl_buffer.release`, which may come after its `Presented` call (then BBQ logs the fake release again, harmlessly): the core would need a
  pollable release-fence (SurfaceFlinger hands out the release fence with the stats) to be exact there.
* **Open after this round (seen, not fixed):** (1) *stage 5 `HelloReceiver.onReceive` / job checks failed in 3 of 5 runs* (st5, st5b and a run with the start queue unbounded failed identically; stage 6, which repeats the same checks, and a later stage 5 passed). In
  every failing run `PACKAGE_FIRST_LAUNCH` for the test package had been sent just before (the `process_attached` sink un-stops the package, `amglue.rs`; present only when the package was `not_launched`) and the explicit-component
  `PING` broadcast returned `0 effects` and was never delivered; passing runs show `1 effects` (`DeliverToManifest`) and no FIRST_LAUNCH. `rbsvc-am` now prints `broadcast_intent produced no effect; bc state: ...` (the `rbbcast` dump) for such a
  broadcast, to be read on the next failing run. Not caused by the start queue (same failure with `--start-concurrency 0`). A FRESH data disk also makes stage 5 fail earlier (first launch needs more than the 10 s start timeout there). (2) Photos
  crash-loops on `IMediaRouterService` null (`media_router` has no face: `MediaRouter.<init>` NPE, 2-6 starts per run); Play Store/GMS: `IStatsManagerService` null in `StatsManager.setFetchReportsOperation`, GMS
  `Unknown component ...backup.component.RestoreSessionV0Service` (an AM/PM component lookup), Finsky's GL probe hits the VM's missing EGL (abort + restart). (3) Dependencies of APK-declared shared libraries and split code paths are not in `sharedLibraryFiles`.
  Last stage 6 run of this round (14:02) failed for an unrelated, in-flight reason of the storage worker: the zygote child dies in `Zygote.cpp:817: Failed to mount /mnt/user/0 to /storage: Invalid argument` (rbinit `android_fs.rs` / `svc.rs` were being edited), so the test app never attached ("start timeout");
  stage 6 passed at 12:34 (0 hard failures) and stage 5 at 13:30 with the queue/library/provider changes in place. Reproduction of everything above: `android/work/stab7/run.sh NAME STAGE [--fresh] -- RBINIT_ARGS` (waits for the shared VM lock; logs in android/work/stab7/).


## 12. Stage 5 broadcast flake and the zygote's storage mount (2026-12-15): F70, F71

Two real bugs, both found by looking at the failing runs of the rig (stress loop: `android/work/stress/loop.sh STAGE N PREFIX [native]`, logs `android/work/stress/*.log`), not worked around.

* **F70 stage 5 `HelloReceiver.onReceive` / job checks failed (the explicit `PING` "produced no effect"): the broadcast engine's index of manifest receivers was never refreshed.**
  `rbbcast::Broadcaster` keeps one index of every `<receiver>` per user (`manifest_index_for`), built at the user's FIRST broadcast and dropped only by `Broadcaster::package_changed`, which
  nothing in `rbsvc-am` / `rbserver` ever called (Android has no such cache: `BroadcastQueue` asks `PackageManagerInternal.queryIntentReceivers` for every broadcast). So the roster was the one of the
  first broadcast of the boot (`BATTERY_LEVEL_CHANGED`, before stage 5 installs anything):
  (a) a package installed since is not in it: an explicit-component broadcast resolves to NO receiver (0 effects, nothing queued, nothing ever delivered = the report of the first round);
  (b) a package that was uninstalled and installed again gets a NEW uid (stage 5 now starts with `uninstall`, which is what makes the flake deterministic, see below: uid 10098 -> 10103 in `nat-5.log`);
  the stale index still says 10098, the PING resolves to receiver (hello, 10098), its queue key (hello, 10098) has no process, so the engine asks for a cold start: `StartProcess{uid 10098}` -> the process manager
  starts/kills for the REAL uid (`known_to_be_dead` + an attached record = "An application record is attached to a previous process": it killed the live app, pid 161, and forked pid 175), the new process
  attaches as (hello, 10103) which is not the queue's key, so the queue stays "cold-starting" and holds the engine's ONE cold-start slot until `pending_cold_start_abandon_ms` (every later broadcast of the
  test then returns `0 effects`: `queue#0 com.rubisco.test.hello/10098 app=None pending=1 active=true`); (c) a component disabled/enabled since keeps its old state in the index.
  `PACKAGE_FIRST_LAUNCH` was a red herring that correlated with the failure only because it is sent exactly for a first install (the app starts "not launched"): the same fresh install is what leaves the
  package out of (or stale in) the index. The flake of the first round (3 of 5 runs) appeared on exactly the runs whose install was a first install (a data disk that had lost the package, an earlier run that uninstalled it); a replace keeps the uid and the receiver is already in the index, which is why the other runs passed.
  Fix: `rbbcast::PackageInfoSource::manifest_generation()` (default constant 0 = never rebuild, the old behaviour for adapters that call `package_changed`); `manifest_index_for` rebuilds the user's index whenever it
  differs from the generation the index was built at. `rbpm::PackageManager::generation()` is an atomic bumped by `invalidate()` (every package scanned / installed / replaced / removed / hidden / suspended,
  every component or application enabled-state change) and NOT by the visibility-only changes (implicit grants, installer name, stopped state: `invalidate_visibility()`), so a first launch does not make the next
  broadcast rebuild 300 receivers. Wired through `PackageQuery::package_generation` (rbsvc-am, default 0; fakes bump it in `add_app`/`add_receiver`) -> `BcastEnv::manifest_generation` -> `Pkgs::package_generation`
  (rbserver `pmglue.rs`: `with_pm(|pm| pm.generation())`).
  Second defect found on the way, same symptom class: `translate_bc(StartProcess)` always passed `known_to_be_dead = true`. The engine only learns of a process when it is READY (`finishAttachApplication`,
  `ProcessReady`) but the process manager's notion of "warm" (and AOSP's: `app.getThread() != null`) is "attached" (bindApplication sent, `Application.onCreate` running). A broadcast in that window asked for a cold
  start of a LIVE process and `start_process_inner` killed and restarted it. Now `known_to_be_dead` is false while the record is attached and `pending_finish_attach`; `ProcessReady` follows and the engine delivers to the
  running process.
  Tests: `rbbcast/tests/roster.rs` (5, including a seeded random sequence of installs / replaces / uninstalls / app starts / explicit broadcasts, 300 seeds, checking every PING reaches exactly the receiver of the current
  roster through a process of the current uid, with no start for a running process and nothing left pending; all 5 fail without the generation), `rbsvc-am/tests/flows.rs`
  `a_package_installed_after_the_first_broadcast_gets_its_explicit_broadcast` and `a_broadcast_while_the_receiver_process_is_attaching_does_not_kill_it` (both fail without their fix), rbpm
  `generation_changes_with_the_component_roster_only`. Stage 5 now begins with an `uninstall` of the test package (`RB_STAGE5_FRESH=0` skips it), so every run is a first install: uid changes, `not_launched`,
  `PACKAGE_FIRST_LAUNCH` after the first process start, i.e. the sequence of the flake, on every run instead of one in two. (Known remaining difference to Android: `cleanup_disabled_package_receivers`, the
  removal of PENDING manifest deliveries of an uninstalled package, is still not called by `rbsvc-am`; with the index fixed nothing waits on a stale uid any more, but a delivery queued for a package that is
  removed before its process starts is only discarded when its start fails.)
* **F71 `Failed to mount /mnt/user/0 to /storage: Invalid argument` in EVERY zygote child (VM): the Android mount namespace the apps joined was the VM's INITIAL namespace, not the holder's.**
  Symptom chain: stage 5's app never attached ("start timeout"), `Zygote.cpp:817`; the rig's own selftest (`stage8.rs::selftest_syscalls`, now run for stages >= 5 right after stage 1) showed what an Android process sees:
  `before unshare: 0 mountinfo lines, ns mnt:[4026531832]` and `mount(/system, /mnt/obb, MS_BIND)`, `umount2(/mnt/obb)`, `mount(/mnt/user/0, /storage, ...)` all `EINVAL`, even before any `unshare`. 0 mountinfo lines and EINVAL
  from every `mount`/`umount` is `check_mnt()` failing: the process's ROOT mount is not in its own mount namespace.
  Cause (`svc.rs::create_android_ns`): the holder (a child that `unshare(CLONE_NEWNS)`s, moves the Android root over `/` and sleeps) was found by the parent through `/proc/<holder pid>/ns/mnt`. rbinit is pid 1 of a
  fresh PID namespace but its `/proc` is still the procfs of the OUTER pid namespace (the rig's initramfs mount; the new one is only mounted inside the Android root), where pid 9 (the holder's pid here) is a kernel
  thread: `setns` joined the VM's initial mount namespace while `ANDROID_ROOT_FD` (the holder's root directory, received over the socketpair) belonged to the holder's: path walks worked (hence everything else ran), every
  mount-table operation failed, and the zygote's own `UnmountStorageOnInit` (`unshare` + `umount /storage`) left a root that was in neither namespace. It also hid the bug for months: nothing before the emulated
  storage views mounted anything inside the Android namespace. The old code even "waited until the holder's namespace differs from ours" by comparing the kernel thread's link, so it never waited for the holder's `unshare`.
  (The native runner has a real `/proc` of its own pid namespace, so `/proc/<pid>` was right there; its selftest passed, its apps start.)
  Fix: the holder sends BOTH fds itself over the socketpair, its root directory and `open("/proc/self/ns/mnt")` (`self` always resolves to the caller, in any procfs that can see it), after it has moved the root; the
  parent no longer opens anything by pid. Verified: `before unshare: 43 mountinfo lines, ns mnt:[4026532266]`, `mount(/system, /mnt/obb)` 0, `umount2(/storage)` 0, `mount(/mnt/user/0, /storage, MS_BIND|MS_REC)` 0, and in
  stage 5 the test app logs `storage view: /storage/emulated/0 dir=true entries=13 Download=true sdcard=/storage/emulated/0 primary=/storage/emulated/0` (new hard CHECK `the zygote's MountEmulatedStorage gave the app
  /storage/emulated/0`, `HelloApp.java`).
  The storage layout itself (`android_fs.rs::emulated_storage`, written by the storage worker) was checked against `init.rc` of the image and `Zygote.cpp` (`MountEmulatedStorage`) and needed no change: `/mnt/user/0` 0710
  shell:everybody(9997) (what `PrepareDir` demands), `/mnt/pass_through/0` 0710 root:media_rw, `/mnt/installer/0` and `/mnt/androidwritable/0` (the other two sources `MountEmulatedStorage` binds), each with
  `self`, `emulated/0` (here a bind of `/data/media/0`: the FUSE daemon's job in Android) and the `primary` / `self/primary` symlinks to `/storage/emulated/0`, `/storage` = bind of `/mnt/user/0` (init.rc `post-fs`),
  `/mnt/sdcard` and `/mnt/runtime/default/self/primary` links, `/data/media/0` with the standard directories (2777 setgid media_rw; `Android/{data,obb,media}` 2771: traversable, not listable).
* **Verification (F70/F71).** VM, tree with both fixes, stage 5 with the new clean-slate first install (uninstall, install, `PACKAGE_FIRST_LAUNCH` after the first process start in every run): 6 consecutive runs 0 failed checks (`android/work/stress/v5-N.log`);
  stage 6: 6 consecutive runs, `0 hard check(s) failed` (`v6-N.log`). Before the fix the same harness failed in 2 of 3 VM runs and the native run (`nat-5.log`, `base-4.log`). Native runner (`RB_NATIVE_DATA=1`): stage 5 and 6 pass
  (`nfinal-5/6.log`; stage 5 also passed 4 of 4 before the clean-slate step, and failed with it before the fix). Native stage 8 on a COLD data dir hit the 600 s watchdog with 21 failed checks (dynamic/ordered/manifest-implicit broadcasts,
  SuiteReceiver, chooser, permission dialogs, prefs counter): not a regression of these fixes and not yet analysed to the end. The suite app's own broadcasts answer `0 effects` at first (`running=4 runnable=23`: all four running
  slots of the engine are held by boot-broadcast receiver queues of Settings/Phone/GMS... while the host is saturated by the cold first boot) and are delivered tens of seconds after the checks' timeouts. Open: with
  `RB_BOOT_BROADCASTS=1` (stage 8 default) a flood of boot receivers can hold every running-queue slot for longer than an app-visible broadcast should wait (AOSP gives such queues no priority over a foreground-app sender either; the
  real fix is probably to start fewer boot receivers at once or to let a warm, already-running target jump the cold queues); next worker should run stage 8 warm (`RB_NATIVE_DATA=1` twice) to separate load from logic.


## 11.6 Skia-Vulkan on the host GPU in the native sandbox: first real frames (2026-12-15)

Command: `tools/host/rbandroid-show.sh --gfx vulkan android/apks/F-Droid.apk` (docs/NATIVE.md "Show"; the same thing without `--wayland` is `RB_NATIVE_GPU=1 RB_NATIVE_ADD="$PWD/android/mesa/out/x86_64/vendor:/rbs/vendor-mesa" run-stage.sh N -- --gfx vulkan --vendor-overlay /rbs/vendor-mesa`).
Result: **F-Droid 2.0.3 (official APK) renders its real UI, repo list and icons with HWUI Skia-Vulkan on the AMD Radeon 780M (radv)**, presented as dmabufs into a headless sway (screenshot `android/work/show-dev/gpu-fdroid-4.png`);
Settings/the permission dialog draw the same way. The chain was walked failure by failure (each line = one root cause, found with logcat lines from the driver, see the patches):

| # | symptom | cause | fix |
|---|---|---|---|
| 1 | `rbgralloc-sm: INSTALL FAILED: Read-only file system` | `--vendor-overlay` mounted a read-only overlay over `/vendor` | `gfx::mount_vendor_overlay`: overlay with a private tmpfs upper (`/run/rb-vendor-upper`), then bind-remounted read-only; rbgralloc-sm's remount-rw + copy works unchanged. Mapper + VINTF fragment live in the upper layer, the Mesa tree and the image stay untouched |
| 2 | `HWUI: Assertion failed: queueProps[i].queueCount < kRequestedQueueCount` in `VulkanManager::initialize` (every app, SIGABRT) | HWUI wants >= 2 queues in the graphics family (draw + AHardwareBuffer upload), radv advertises 1 | Mesa patch 0002: the general family advertises 2 queues |
| 3 | `CS has been rejected (-22)` on the upload queue, `VK_ERROR_DEVICE_LOST`, abort in `GrallocUploadThread` | radv passes `index_in_family` as the amdgpu ring: ring 1 of the one gfx ip does not exist | patch 0007: queues of the general family all submit to ring 0 of their own hw context |
| 4 | `SkSurfaces::WrapAndroidHardwareBuffer failed ... backend texture creation failing` for every window buffer | rbgralloc rows were 64-byte aligned (1192 px -> pitch 4800); radv's explicit LINEAR plane layout needs the pitch aligned to the GPU (AMD GFX9+: 256 bytes): `ac_surface_override_offset_stride` refused it, `radv_image_init_layout` returned `VK_ERROR_INVALID_DRM_FORMAT_MODIFIER_PLANE_LAYOUT_EXT`, Skia saw "no texture" without any log | rbgralloc `shared/format.rs`: packed formats align rows to 256 bytes (`ROW_ALIGN`; both the allocator and the mapper use this file; goldens/tests updated). Cost <= 252 B per row |
| (diagnostics, kept) | Mesa errors were invisible in logcat | `vk_error` never logs without a message; amdgpu winsys used `fprintf(stderr)` (app stderr is /dev/null) | patches 0003 (every `vk_error` as `E MESA: vk_error CODE at file:line`), 0004 (AHB property/import path logs and returns the format-property error it used to drop), 0005 (image layout refusals), 0006 (winsys errors to logcat) |

Mesa patches (`android/mesa/patches/000{2..7}-*.patch`, applied by `build.sh` on a fresh source tree; already applied to `src/` here, `build.sh x86_64` rebuilds in ~1 min).
rbsf's acquire/release fence handling needed no change for this: the window buffers go BLAST -> rbsf -> rbwayland `create_immed` dmabuf with the existing acquire-fence wait (`Config::fence_timeout`) and `wl_buffer.release` as the release.
Also `rbwayland` frame statistics (`Stats::gaps`, logged as `rbserver: wlstats:` every 2 s with `-v`) and `rbwl-inject scrolls V N MS` exist for the frame-time measurements of docs/NATIVE.md.

Still open on this path: ANGLE-on-radv for GLES users (the F-Droid case did not need it: its hardware bitmaps go through HWUI's Vulkan upload queue), the modifier is still LINEAR (rbgralloc), Settings' search crash and the GrantPermissions "Allow" button are not GPU related.

**Evidence (2026-12-15, `android/work/w16/a18.log`, `--boot-broadcasts 0`, warm data disk): `STAGE 8: 0 check(s) failed`, 105 `CHECK ok`.** Idle: 0 commits / 0 fake releases in 5 s; `shm.create_map`, `settings.read`;
chooser (tap row + "Just once" -> peer app resumes, result back); permission rounds READ_CONTACTS (Allow), CAMERA (Don't allow, then Allow), POST_NOTIFICATIONS (after `pm revoke`): `onRequestPermissionsResult`, `pm check` GRANTED/DENIED and
`pm flags` (USER_SET) agree; PNGs in `RB_OUT_DIR/shots/{chooser,chooser-selected,perm-*}`. Each permission round first revokes and clears USER_SET|USER_FIXED (`rbtest pm revoke|reset-flags|check|flags`): the data disk keeps the
suite's earlier decisions, and two denials make a request "fixed" (no dialog). With the default boot broadcasts a cold stage 8 is flooded (section 12) and the dialog can take longer than the harness waits: use `--boot-broadcasts 0` for this part.
Third-party apps (`RB_EXT_APKS`, same run style, `ext2.log`): Binary Eye (arm64-only APK, runs through the native bridge) reaches its welcome screen; NewPipe 0.29.1 shows the real "Allow NewPipe to send you notifications?" dialog, the tap on Allow
closes it and the app goes on (a "Network error" page: no NIC in that run). The runtime-permission dialog and chooser were not exercised with Aegis / Gallery / VLC (Gallery's launcher is one of 12 activity aliases).


## 13. The nine F-Droid APKs, round 2 (stage 8.9, 2026-12-15): F80-F88

Run: `RB_NET=1 RB_OUT_DIR=android/work/apps9/out-r7 RB_EXT_APKS="<the nine>" RB_STAGE_WORK=android/work/apps9 tools/android/boot/run-stage.sh 8 -- --app PKG ... --stage7-secs 8` (wrapper `android/work/apps9/run.sh`; the launcher aliases are
launched with plain `am launch PKG`, no class). Frames: `android/work/apps9/out-r7/shots/<pkg>-{launched,t002,final,after-taps}/screen.png` (the VM compositor readback), looked at one by one.

| app | result (run r7: first activity resumed, 0 crashes while driving 5 taps + Back, ~30 s) | what the frame shows |
|---|---|---|
| Aegis 3.4.3 | resumed, no crash | intro slide "Security" (None / Password selected / Biometrics greyed out: `canAuthenticate` answers NO_HARDWARE) |
| Markor | resumed, no crash (MainActivity -> IntroActivity) | intro "Main View" with the file-list screenshot |
| VLC 3.7.2 | resumed, no crash | "Streams" screen (the taps navigated); onboarding earlier. (r4, loaded host: one `ForegroundServiceDidNotStartInTime` after a 30 s main-thread stall while the VM was shared; not seen in r7) |
| NewPipe 0.29.1 | resumed, no crash; PlayerService starts | a real video page (title, channel, 18,484 views, related list) fetched over the guest network; the video surface is black (ExoPlayer + SurfaceView: GL/software limit, below) |
| KDE Connect 1.37.6 | resumed, `BackgroundService` runs | "KDE Connect Devices: No devices" |
| Fossify Notes | resumed via `SplashActivity.Green` | the note editor ("Insert text here") |
| Fossify Gallery | resumed via `SplashActivity.Green` (needed >60 s once on a loaded VM: first-resume wait is now 150 s) | "Search folders" + its "all files access" dialog |
| Fossify Calendar | resumed via `SplashActivity.Green` | day view "January 4 2027 (Mon)" |
| Binary Eye 1.76.1 | resumed, no crash | "Welcome! Advanced / Simple" |

**Our-side fixes (all with tests):**

* **F80 `IAppTask` (NewPipe `getTaskInfo`)**: `rbsvc-task/src/ops.rs::AppTaskImpl` is the whole of `com.android.server.wm.AppTaskImpl`: `checkCallerOrSystemOrRoot` (SecurityException "Caller U does not match caller of getAppTasks(): V"), `finishAndRemoveTask`
  (IllegalArgument "Unable to find task ID N"), `getTaskInfo` (`RecentTaskInfo` of an attached or recents task: new `TaskService::recent_task_info`), `moveToFront`, `moveTaskTo` (REPOSITION_SELF_WINDOWS, then the
  `TaskMoveRequestHandler` result through `IRemoteCallback`: no permission 6, bad state 1, nonexistent display 3, otherwise IMMOVABLE_TASK 5 as every task is fullscreen), `startActivity` (new `StartArgs.in_task` = `setInTask`, core already had it),
  `setExcludeFromRecents` (new `rbtask::TaskManager::set_task_exclude_from_recents`), `requestWindowingLayer` (BAD_STATE, which is what the source does). `getAppTasks` now also compares the base intent's package with the calling package (`RecentTasks.getAppTasksList`).
  Tests: `rbsvc-task/tests/api.rs` (3: owner / other uid / removed task / the flag), `rbtask/tests/tasks.rs` (1).
* **F81 `auth` (Aegis `canAuthenticate`, transaction 7)**: `rbserver/src/authface.rs`, wire-exact to `AuthService.AuthServiceImpl` + `BiometricService` + `PreAuthInfo.getInternalStatus` + `Utils` for a device with no sensor and no secure lock screen: BIOMETRIC_* alone -> 12 (NO_HARDWARE),
  DEVICE_CREDENTIAL (with or without a biometric) -> 11 (NONE_ENROLLED), credential set -> 0, nothing -> 12, IDENTITY_CHECK alone -> 20; `Utils.isValidAuthenticatorConfig` (SecurityException "Invalid authenticator configuration"), `userId != callingUserId` rules, USE_BIOMETRIC / USE_FINGERPRINT /
  USE_BIOMETRIC_INTERNAL / SET_BIOMETRIC_DIALOG_ADVANCED / TEST_BIOMETRIC checks, `authenticate` (parses `PromptInfo` up to `mAuthenticators`, returns a request id and calls `IBiometricServiceReceiver.onError(modality, error, 0)` asynchronously like `handleAuthenticate`),
  button label / prompt message / setting name from the framework strings. `fingerprint` and `face` are neutral table faces (no sensors). 6 tests.
* **F82 `servicediscovery` (KDE Connect `NsdManager == null`)**: `rbserver/src/nsdface.rs`. `INsdManager` lives in the connectivity module (not in the checkout): the descriptors (jarjar-renamed `android.net.connectivity.android.net.nsd.*`) and tables come from the image's
  `framework-connectivity-t.jar` (`tools/android/boot/gen_nsdface.sh`), the parcel layouts of `NsdServiceInfo` / `DiscoveryRequest` / `AdvertisingRequest` were read from its `writeToParcel`. `connect` (INTERNET) hands out an `INsdServiceConnector`; register succeeds (a second register under the key is
  `FAILURE_ALREADY_ACTIVE`), discovery starts and finds nothing, resolve fails, every stop/unregister is acknowledged on the client's `INsdManagerCallback`: an mDNS network with no peer. Bluetooth is absent as on a phone without the feature (`getDefaultAdapter()` null; KDE Connect copes). 5 tests.
* **F83 `media_session` (NewPipe `PlayerService`: `ISessionManager` null)**: `rbserver/src/mediaface.rs` (tables from `framework.jar`, `tools/android/boot/gen_mediaface.sh`): `createSession` with `MediaSessionService`'s argument checks returns an `ISession` whose `getController()` is an `ISessionController` and whose `getBinderForSetQueue()` is a sink. 3 tests.
  Also a `webviewupdate` face of a device with NO WebView provider (`STATUS_FAILED_LISTING_WEBVIEW_PACKAGES`, which `WebViewFactory` turns into its own exception instead of an NPE on a missing service; Markor's `Application.onCreate` constructs a `WebView`). The image's WebViewGoogle is a stub: no real WebView.
* **F84 external storage (Markor, VLC: empty `StorageVolume[]`)**. Root cause: `IStorageManager.aidl` numbers its methods EXPLICITLY (`getVolumeList = 29`, `mkdirs = 34`, ... code = FIRST_CALL_TRANSACTION + id) and `gen_netface.py` numbered them by declaration order, so the `mount` face never saw
  `getVolumeList` (code 30) and apps got the neutral answer. `gen_netface.py` now honours explicit ids (gaps padded). `rbserver/src/storageface.rs` is `StorageManagerService` for the internal volumes: volumes `private` (`/data`) and `emulated;0` (`/storage/emulated`, `/data/media`),
  `getVolumeList` (flags, unlocked-state rule, `callerIsMediaStore`), `getVolumes`, `mkdirs` / `fixupAppDir` (= vold `setupAppDir`: `KNOWN_APP_DIR_PATHS` checks, package and user must match the caller; `Android/{data,obb,media}/<pkg>` created owned by the app's uid, setgid 2770, group ext_data_rw / ext_obb_rw / media_rw),
  `getExternalStorageMountMode` (the real `getMountModeInternal`: isolated/sandbox none, MediaProvider's uid pass-through, downloads / external-storage providers android-writable, INSTALL_PACKAGES or the install-unknown-apps app-op installer, else default; `permglue.rs`, also what the zygote gets for every app,
  `RB_NO_EXTERNAL_MOUNT=1` switches it off for debugging), `hasExternalStorageAccess` (MANAGE_EXTERNAL_STORAGE app-op 92 -> the `external_storage` gid 1077 at the next start), allocatable / cache-quota bytes, OBB (`mountObb` answers ERROR_COULD_NOT_MOUNT on the listener), AppFuse (unavailable);
  `storagestats` (`IStorageStatsManager`: total/free bytes of `/data`, `queryStatsForPackage` by walking the app's directories, external stats). The APEX `com.android.mediaprovider/priv-app` is scanned (`rbsvc-pm::install::partitions_under`), so the REAL MediaProvider runs (pass-through mount mode).
  rbserver gets CHOWN+FOWNER (`svc::cap::SYSTEM_SERVER`) for `mkdirs`. The mount trees are `android_fs.rs::emulated_storage` (section 12, F71). 9 + 3 tests.
  **Verified (stage 8.9, `suite-storage` shots, `STORAGE_CHECKS`)**, suite app first as an ordinary app, then after `appops set-mode 92 UID PKG allow` and a restart: primary volume "Internal shared storage" mounted at `/storage/emulated/0`, `getExternalFilesDir` / cache / obb dirs created and writable,
  `Android/data/<other pkg>` cannot be created by the app, a file in `Download` written and read back, **a MediaStore image inserted through the real MediaProvider (`IS_PENDING`, `openOutputStream`, update, query size/path, `openInputStream`, delete: `content://media/external_primary/images/media/6`)**,
  `StorageStatsManager` / `getAllocatableBytes`, and the manager state: without the toggle `isExternalStorageManager()=false`, groups `[1079 3003 9997 ...]`; with it `true` and groups `[1077 1079 ...]`.
  **Limits (no FUSE daemon, no vold)**: the shared part of the volume is plain world-writable ext4 (`/data/media/0`, 2777), so there is NO scoped-storage filtering between apps outside `Android/{data,obb}` (an app without READ/WRITE_EXTERNAL_STORAGE can still write `Download`); MediaProvider logs `Missing FUSE daemon` and opens "with lower FS" (works), and `Failed to set project id`
  (quota type: no ext4 project quota here); files an app creates are 0600 by its umask, so MediaProvider cannot scan other apps' files, only its own inserts; `mountObb`, AppFuse (`openProxyFileDescriptor`) do not work.
* **F85 launcher resolution (Fossify Notes / Gallery / Calendar: chooser)**: the system's own component resolution (`pmglue.rs`) passed `MATCH_DISABLED_COMPONENTS` (it is in the shared `SYS_FLAGS`), so the 15 disabled `<activity-alias>` launchers of each Fossify app matched `MAIN + LAUNCHER` and the start opened the chooser. The real
  `ActivityTaskSupervisor.resolveIntent` / `ActiveServices` / broadcast resolution use `MATCH_DEFAULT_ONLY | STOCK_PM_FLAGS` (no disabled components): new `COMP_FLAGS` for activity / service / provider / receiver resolution, applications keep `SYS_FLAGS`. The enabled alias per `aapt2 dump xmltree`:
  `SplashActivity.Green` (enabled=true; the other 15 `enabled=false`). Test `rbpm/tests/real_apks.rs::third_party_launchers_resolve_to_the_one_enabled_component` (all nine APKs: exactly one enabled launcher each, a disabled alias does not resolve, with `MATCH_DISABLED_COMPONENTS` all 16 do).
* **F86 PM/AM lock-order deadlock (found by stage 8's uninstall of the nine apps)**: `PermGlue::remove_permissions` runs under the package manager's lock and `AmKiller::kill_uid` took the activity manager's lock, while the `rbpm-am` worker holds the AM lock inside `broadcast_from_system` and asks the package manager
  (`package_state`): PM -> AM against AM -> PM, the second uninstall of a run hung every binder thread (thread dump: `Binder:69_B` in `kill_uid`, `rbpm-am` in `Shared::with_pm`). `kill_uid` now goes through the same `pm_worker` as the broadcasts.
* **F87 harness**: first-resume wait 150 s (a loaded VM); `rbinit::stage8::drive_storage` (8.9) and the suite's `steps=storage`; `dump_stuck` when an uninstall does not return; the zygote-storage selftest (`selftest_syscalls`, section 12).

**Not fixable in the VM / recorded**: NewPipe's video surface (ExoPlayer, black frame), VLC video output, Binary Eye's camera preview (no camera; the permission dialog is shown), anything GL (software UI policy: section 7) - run those with the native GPU path (`RB_RUNNER=native RB_NATIVE_GPU=1 ... --gfx vulkan`);
WebView (no provider installed); biometrics (no sensor); Bluetooth / Wi-Fi P2P. Observed, not chased: after `force-stop` the previous app's window can stay composited under the next one in the readback (Markor's window under Binary Eye's permission dialog in `de.markusfisch...-after-taps`);
the stage-8 suite's runtime-permission rounds failed in r6/r7 on a loaded VM (timing, unrelated to storage).

## 14. Desktop windows: pre-approval, window layers, display configuration, frame pacing (2026-12-15, F90-F97; details and numbers in docs/NATIVE.md)

Found by running F-Droid in `tools/host/rbandroid-show.sh` on a real desktop and then on a private sway (`tools/host/sway-test.sh`, RbProbe app `tools/android/boot/probe-apk`):

| # | symptom | root cause | fix |
|---|---|---|---|
| F90 | F-Droid: "Error requesting pre-approval ... UnsupportedOperationException IPackageInstallerSession.requestUserPreapproval" | the generated stub marks the method unsupported (no mapping for `PackageInstaller.PreapprovalDetails`); the core had no pre-approval | `rbpm::installer::request_user_preapproval` + `set_permissions_result` for pre-approval sessions + `StatusIntent.pre_approval` / `ConfirmationKind::Install.pre_approval`; hand parser `read_preapproval_details` (Bitmap icon skipped via `Parcel::last_object_offset`); extras as `sendOnUserActionRequired` / `dispatchSessionPreapproved` |
| F91 | after pre-approval: `INSTALL_FAILED_INVALID_APK: No packages staged in /data/app/vmdl....tmp` | only `*.apk` files counted; Android treats every regular file except `.removed` / `.dm` / `.fsv_sig` / `.digests*` as an APK (F-Droid writes `PackageInstaller`) | `is_session_side_file` |
| F92 | there is no system install dialog on the desktop | confirmations only went to `NoShellPrompt` (log + wait for ever) | `Config::auto_confirm_user_actions` (`rbserver --confirm accept`, default in `rbandroid-show.sh`) |
| F93 | popups, dialogs and menus drawn at the display origin, input where the window manager put them ("clicks at the wrong spot") | one layer per window: the app's BBQ sets a destination frame on it and SurfaceFlinger then ignores `setPosition` | `sfglue::create_layer`: container layer (position / crop / z / visibility) + the app's buffer layer as its child, like `WindowState` |
| F94 | apps look 1.75x too large / start with the phone configuration / wrong dp after a scale change | display 1080x1920 @280 with a 540x960 logical window; `TaskServiceConfig` default (1080x2340 @420) never followed the display; a task's own stale density in `resize_task` | `--size`/`--dpi` (default 420x760 @160 per logical px, x output scale); `TaskService::set_display_layout` (one consistent change per task); sway's `preferred_buffer_scale`-only scale changes (`effective_scale`) |
| F95 | scroll at 14-20 fps (every frame gap 50 ms) | wlroots never answers the pacing frame callback (nor presents): rbsf's vsync ran on the 50 ms idle fallback; `poll(2)` ms granularity; period re-estimated from stalls; debug binaries by default | `presenter::tick_delay` (timer grid locked to presentation, `suspended` -> idle rate), `ppoll`, period only from the compositor, `RB_PROFILE=release` default |
| F96 | ~900 idle wakeups/s | `rbinput` 2 ms `recv_timeout`, rbinit reaper 5 ms poll, libstatssocket's `socket_writer_q` retrying a missing `/dev/socket/statsdw` in every app | `ppoll` on eventfd + channel fds + `next_wakeup`, adaptive reaper, dropping `statsdw` socket |
| F97 | a click on a window that is not the top Android window went to the top one | only the keyboard focus raised a task | pointer enter / press raises the task |

New seams / API: `rbpm::installer::Preapproval`, `Host::send_status` gets `pre_approval`, `Config::auto_confirm_user_actions`, `rbtask::TaskManager::set_new_task_configuration`, `rbsvc_task::TaskService::{set_display, set_display_layout}`,
`rbwayland::{WindowStates::suspended, presenter::effective_scale}`, env `RB_WLSTATS` / `RB_WL_TRACE` (frame percentiles / event trace of rbwayland, forwarded by rbinit).


## 11.7 GLES on the GPU path: ANGLE over radv, Flutter, and the fixes it needed (2026-12-15)

* **ANGLE works unchanged** with `--gfx vulkan` (`ro.hardware.egl=angle`): the image's `libEGL_angle.so` / `libGLESv2_angle.so` start the Vulkan backend on our radv (`I ANGLE: Version (2.1 ...), Renderer (Vulkan 1.1.363 (AMD Radeon 780M Graphics (RADV PHOENIX)))`).
  The Flutter **rbmaps debug APK** (Impeller on OpenGLES) draws its real map with network tiles, search bar and chips: `android/work/show-dev/evidence-rbmaps-flutter-angle-radv.png`.
* **rbsf callback bug found by Flutter** (SIGSEGV in the APP, `binder:N_x`, fault address 0x31, in `BnTransactionCompletedListener::onTransact` -> `TransactionCompletedListener::onTransactionCompleted`): one transaction whose
  callback ids sit on SEVERAL layers (Flutter's SurfaceView hierarchy) produced one `TransactionStats` per layer with the same callback ids; libgui consumes a callback on its first delivery and then dereferenced a null `sp<SurfaceControl>`
  for the repeated ids. SurfaceFlinger's `TransactionCallbackInvoker` keeps ONE `TransactionStats` per (listener, callback id set) and adds every layer's surface stats to it; `Core::add_callback` now merges entries the same way
  (test `one_callback_set_on_several_layers_is_one_transaction_stats_with_all_surfaces`). Also: surface stats whose layer handle is already gone are skipped instead of being sent with a null `surfaceControl`.
  `rbserver --sf-debug` (`RB_SHOW_EXTRA=--sf-debug`) now prints every `onTransactionCompleted` (ids, latch, fence, per-surface frame numbers).
* **NexusLauncher** (the only launcher in the image, Quickstep): the GL abort is no longer what stops it. Four missing system pieces came up one after another and are fixed: `IActivityTaskManager.getTaskSnapshotManager`
  (listener-only `ITaskSnapshotManager`), the `app_search` service (`IAppSearchManager` method table from framework-appsearch.jar; Launcher3's model factory NPE-d on `createGlobalSearchSession`), libsensor's `sensorservice`
  (`android.gui.ISensorServer`, an EMPTY sensor list; without it `SensorManager` waits for the service forever on the main thread: no first frame) and `IActivityTaskManager.getWindowOrganizerController` (neutral organizer controllers).
  **Still blocking**: `IInputManager.monitorGestureInput` returns nothing, so Quickstep's `InputMonitorCompat.getSurface()` NPEs on its `UiThreadHelper` (restart loop), and `registerTaskStackListener` is denied (`MANAGE_ACTIVITY_TASKS` for a priv-app). Needs a real gesture-monitor channel in rbinputglue.
* Third-party APKs on the GPU path (private sway, screenshots `android/work/show-dev/A-*.png`, all viewed): Aegis (welcome + logo), Binary Eye (welcome screen, `CameraActivity`), Markor (intro pager), Fossify Calendar (month grid), Fossify Notes (editor + cursor), F-Droid (list with icons),
  Flutter rbmaps (map). Gallery, KDE Connect, NewPipe and VLC were not run on the GPU yet (the native lock went to the real-display session first).
