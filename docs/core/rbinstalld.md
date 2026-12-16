# rbinstalld: installd in Rust

`crates/rbinstalld` is a Rust replacement of Android's `installd` (`frameworks/native/cmds/installd`, Android 16 QPR2,
`android16-qpr2-release`): the root daemon that creates and removes app data directories, compiles dex files with `dex2oat`,
manages ART profiles, measures and trims caches. It exposes the same binder interface, **`android.os.IInstalld`**, registered as
service **`installd`**, so the stock Java `com.android.server.pm.Installer` (and our own Rust package manager, through
`rbinstalld::client::InstalldClient` or in-process through `rbinstalld::Installd`) can use it unchanged.

```
rbinstalld --device /dev/binder --data /data [--root /system] [--prop K=V]... [--props-file F] [--init-layout] [--threads N]
```

Reference sources read for this crate (fetched single files, `android16-qpr2-release`): `binder/android/os/{IInstalld,
CreateAppDataArgs,CreateAppDataResult,ReconcileSdkDataArgs}.aidl`, `InstalldNativeService.{cpp,h}`, `dexopt.{cpp,h}`,
`run_dex2oat.cpp`, `execv_helper.cpp`, `restorable_file.cpp`, `utils.{cpp,h}`, `globals.cpp`, `installd_constants.h`,
`dexopt_return_codes.h`, `CacheTracker.cpp`, `CacheItem.cpp`, `matchgen.py`, `installd.cpp`, `installd.rc`,
`system/core/libcutils/{multiuser.cpp,fs.cpp,android_filesystem_config.h}`, `frameworks/base/.../pm/Installer.java`.
The AIDL was also compiled with the SDK's `aidl --lang=cpp` to get the transaction table and the exact wire code.

## 1. Structure (functional core first, same shape as the other `docs/core` crates)

| module | what |
|---|---|
| `ids` | uid/gid ranges and the multiuser math (`multiuser_get_uid`, cache gid = uid + 10000, shared gid, sdk sandbox uid ...), pure, golden tested |
| `layout` | every path installd builds (`/data/user/<u>`, `/data/user_de/<u>`, legacy `/data/data`, `/mnt/expand/<uuid>`, sdksandbox, rollback, `misc/profiles/{cur,ref}`, `dalvik-cache`, oat/odex/vdex/art names, secondary dex layout), the app dir modes/owners (`app_dir_spec`), path validation (`validate_apk_path`...), all as pure functions of a configurable data root |
| `validate` | `checkArgument*` / `ENFORCE_*` of `InstalldNativeService.cpp` and the exception each failure maps to |
| `fs`, `fsutil` | the `Fs` trait (libc `RealFs`; in-memory `MemFs` that records every chown/chmod/mkdir/rename/unlink and models `statvfs` as capacity minus blocks in use) and the algorithms built on it: `fs_prepare_dir[_strict]`, recursive delete, rename-then-delete (`<uuid>==deleted==`), `cp -R` with attrs, tree size, `prepare_app_cache_dir`, known users |
| `exec` | the process seam: `Spawner` (= the brief's `DexoptRunner`/`ProfmanRunner`): fork, `drop_capabilities`, priority, `flock`, `execv` with only the listed fds inherited, `pidfd`+`poll` wait with `SIGKILL` on timeout; `RealSpawner`, `FakeSpawner` |
| `props` | `Properties` (system properties: `dalvik.vm.*`, `ro.*`, `persist.device_config.*`), `MapProps` |
| `ops` | `Installd` + app data operations (users, app data, clear/destroy/fixup, move, SDK sandbox, snapshots, links, oat dirs, mounts) |
| `sizes`, `cache` | `getAppSize/getUserSize/getExternalSize` (tree walks), `freeCache` (the CacheTracker priority algorithm) |
| `dexopt`, `profiles`, `secondary`, `rfile` | dex2oat command line builder + the whole `dexopt()` flow, dexoptanalyzer, profman operations, reconcile/hash of secondary dex, `RestorableFile` |
| `service` | the binder adapter: `Remotable` for `IInstalld` against `rbbinder::Parcel`, parcelables, transaction table, `checkUid`, fs-verity tokens, `register()` |
| `client` | typed client, one method per IInstalld method |
| `daemon` | the command line / wiring (`src/bin/rbinstalld.rs` is a 3 line `main`) |
| `sha256`, `zipscan` | small dependency-free helpers (`hashSecondaryDexFile`, "does the .dm hold primary.prof") |

Dependencies: `rbbinder`, `libc`. Dev: `rbsm` (a real servicemanager for the VM tests).

### The seams ("Host trait summary")

| seam | what it hides | real | test double |
|---|---|---|---|
| `Fs` | every path operation (stat, mkdir, chown/lchown, chmod, rename, unlink, symlink, link, read_dir, read/write file, xattrs, utimes, statvfs, `access(R_OK)`, uuid for `==deleted==`) | `RealFs` | `MemFs` (+ recorded ops) |
| `Spawner` | fork + run a program or a closure as the app (uid drop, background priority, rlimit, flock, kept fds, stdout capture, timeout, kill) | `RealSpawner` | `FakeSpawner` (runs the closure inline; for `Exec` calls a handler that plays dex2oat/profman and can write to the descriptors on the command line) |
| `Mounter` | `mount(MS_BIND)`, `umount`, `/proc/mounts` | `RealMounter` | `FakeMounter` |
| `Properties` | system properties | any (`MapProps`; the daemon fills it from `--prop`/`--props-file`) | `MapProps` |

dexopt/profile files that become *descriptors* (oat, vdex, art, swap, reference profile, apk, dm) are real files by nature and do not go through `Fs`.

## 2. The IInstalld transaction table (verified)

`code = FIRST_CALL_TRANSACTION (1) + declaration index in IInstalld.aidl`. Checked against `BnInstalld::TRANSACTION_*` of the C++ that `aidl --lang=cpp`
(SDK build-tools 36.0.0) generates from the fetched file (test `transaction_table_matches_the_aidl_generated_cpp`); the nested interface and the constants do not consume codes.
Descriptor `android.os.IInstalld`; the fs-verity token binder is `android.os.IInstalld.IFsveritySetupAuthToken`.

```
 1 createUserData            14 getExternalSize          27 deleteReferenceProfile      40 isQuotaSupported
 2 destroyUserData           15 getAppCrates             28 createProfileSnapshot       41 prepareAppProfile
 3 setFirstBoot              16 getUserCrates            29 destroyProfileSnapshot      42 snapshotAppData
 4 createAppData             17 setAppQuota              30 rmPackageDir                43 restoreAppDataSnapshot
 5 createAppDataBatched      18 moveCompleteApp          31 freeCache                   44 destroyAppDataSnapshot
 6 reconcileSdkData          19 dexopt                   32 linkNativeLibraryDirectory  45 destroyCeSnapshotsNotSpecified
 7 restoreconAppData         20 controlDexOptBlocking    33 createOatDirs               46 tryMountDataMirror
 8 migrateAppData            21 rmdex                    34 linkFile                    47 onPrivateVolumeRemoved
 9 clearAppData              22 mergeProfiles            35 moveAb                      48 migrateLegacyObbData
10 destroyAppData            23 dumpProfiles             36 deleteOdex                  49 cleanupInvalidPackageDirs
11 fixupAppData              24 copySystemProfile        37 reconcileSecondaryDexFile   50 getOdexVisibility
12 getAppSize                25 clearAppProfiles         38 hashSecondaryDexFile        51 createFsveritySetupAuthToken
13 getUserSize              26 destroyAppProfiles       39 invalidateMounts            52 enableFsverity
```

Constants (`IInstalld.aidl`): `FLAG_STORAGE_DE=0x1 CE=0x2 EXTERNAL=0x4 SDK=0x8`, `FLAG_CLEAR_CACHE_ONLY=0x10`, `FLAG_CLEAR_CODE_CACHE_ONLY=0x20`,
`FLAG_FREE_CACHE_V2=0x100 V2_DEFY_QUOTA=0x200 NOOP=0x400 DEFY_TARGET_FREE_BYTES=0x800`, `FLAG_USE_QUOTA=0x1000`, `FLAG_FORCE=0x2000`,
`FLAG_CLEAR_APP_DATA_KEEP_ART_PROFILES=0x20000` (the `StorageManager.FLAG_STORAGE_*` are defined as the same values). Dexopt flags (`installd_constants.h`): `PUBLIC=1<<1 DEBUGGABLE BOOTCOMPLETE PROFILE_GUIDED SECONDARY_DEX FORCE STORAGE_CE STORAGE_DE IDLE_BACKGROUND_JOB ENABLE_HIDDEN_API_CHECKS GENERATE_COMPACT_DEX GENERATE_APP_IMAGE FOR_RESTORE=1<<13`.

### Wire conventions (from the generated C++, both directions tested)

* request: interface token, then the arguments in declaration order. `@utf8InCpp String` = String16 (null = length -1, only for `@nullable`; a null elsewhere = `EX_NULL_POINTER`). Arrays: int32 length (+ elements); `List<String>` same as `String[]`.
* a parcelable (argument or result): `int32 1`, then the length-prefixed parcelable body (size includes itself; trailing fields optional for forward compatibility). `ParcelFileDescriptor`: `1`, `hasComm`, the fd (and the comm fd).
* reply: `binder::Status`: `0`, or exception code + message String16 + `0` (remote trace) [+ the service specific code]; then the value.
* `createAppData(args)` always returns an OK status; creation errors are reported **inside** `CreateAppDataResult{ceDataInode, deDataInode, exceptionCode, exceptionMessage}` (`exceptionCode` 0, `-8 EX_SERVICE_SPECIFIC` for I/O errors, `-3` for bad arguments; inodes are -1 when not created). Only an invalid `userId` fails the call itself.
* errors: argument validation failures are `EX_ILLEGAL_ARGUMENT` (malformed uuid / package name / path / file name / app id); `checkUid` failures `EX_SECURITY "UID n is not expected UID 1000"`; everything else (`error(...)` of the C++) is **service specific** with a code (errno-like, `-1`, or the raw `wait(2)` status for a failed dex2oat) and a message.
* permissions: every method but `controlDexOptBlocking`, `isQuotaSupported`, `cleanupInvalidPackageDirs`, `createFsveritySetupAuthToken` requires the caller to be root or system (1000). Arguments are read first, then the uid is checked, as in the generated code.

## 3. Method status

| method | status |
|---|---|
| createUserData, destroyUserData, setFirstBoot | implemented (`createUserData`: `/data/misc/user/<id>` 0750 `system:everybody`; `setFirstBoot` does nothing: it only arms project quotas) |
| createAppData(+Batched) | implemented: CE/DE dirs, `cache`/`code_cache` (02771, cache gid), mode 0700 (targetSdk >= 24) or 0751, inode xattrs (`user.inode_cache`, `user.inode_code_cache`), profile dirs (`cur/<u>/<pkg>` 0700 app, `ref/<pkg>` 0770 system:shared gid), `previousAppId` re-owning, legacy `/data/data`, SDK sandbox package dir; `seInfo` ignored |
| reconcileSdkData | implemented (per-SDK dirs 02700, sandbox uid, with `cache`/`code_cache`) |
| restoreconAppData | accepted, validates, **no-op** (no SELinux) |
| migrateAppData | implemented (`user.default` xattr, rename between CE and DE) |
| clearAppData | implemented: CE (found by remembered inode), DE, `CLEAR_CACHE_ONLY`, `CLEAR_CODE_CACHE_ONLY`, external (`/mnt/runtime/default/...` or FUSE pass-through mounts), SDK sandbox |
| destroyAppData | implemented (rename + delete, profiles unless `KEEP_ART_PROFILES`, external incl. OBB, SDK) |
| fixupAppData | implemented (gid repair walk, `FLAG_FORCE`) |
| getAppSize, getUserSize, getExternalSize | implemented, tree-walk accounting (`st_blocks*512`); `FLAG_USE_QUOTA` dropped (quota unsupported); media classified by extension (`matchgen.py` lists) |
| getAppCrates, getUserCrates | answer null (what AOSP does: storage crates are compiled out) |
| setAppQuota | implemented (feeds `freeCache`) |
| moveCompleteApp | implemented (code + CE/DE + SDK data for all known users, rollback on failure; source kept) |
| dexopt | implemented in full (see 4) |
| controlDexOptBlocking | implemented (kills running children, new dexopts return `completed=false`) |
| rmdex | implemented |
| mergeProfiles, dumpProfiles, copySystemProfile, prepareAppProfile, createProfileSnapshot (app and boot image), destroyProfileSnapshot, clearAppProfiles, destroyAppProfiles, deleteReferenceProfile | implemented (profman via `Spawner`) |
| rmPackageDir, linkNativeLibraryDirectory, createOatDirs, linkFile | implemented |
| freeCache | implemented (V2 algorithm, DEFY_QUOTA, NOOP, DEFY_TARGET_FREE_BYTES, group/tombstone xattrs); the legacy strategy is an error, as in AOSP |
| moveAb | **unsupported**: returns service specific `EOPNOTSUPP` (AOSP's `move_ab` is `return false`) |
| deleteOdex, getOdexVisibility | implemented |
| reconcileSecondaryDexFile, hashSecondaryDexFile | implemented (child that is the app; SHA-256) |
| invalidateMounts, tryMountDataMirror, onPrivateVolumeRemoved | implemented (`Mounter`) |
| isQuotaSupported | always `false` |
| snapshotAppData, restoreAppDataSnapshot, destroyAppDataSnapshot, destroyCeSnapshotsNotSpecified | implemented (recursive copy with `cp -R --preserve` semantics) |
| migrateLegacyObbData | accepted, no-op (nothing legacy to migrate) |
| cleanupInvalidPackageDirs | implemented (`==deleted==` leftovers and invalid names) |
| createFsveritySetupAuthToken, enableFsverity | implemented: a real local binder token carrying the `stat` of the writable fd, `FS_IOC_ENABLE_VERITY` (SHA-256, 4 KiB); every refusal before the check is `EPERM`; round-trips through the kernel in the VM test |

Methods of older installd versions that the brief listed and that **do not exist in Android 16's `IInstalld`**: `markBootComplete`, `installApkVerity`, `assertFsverityRootHashMatches` (replaced by the two fs-verity token calls), `createOatDir` (it is `createOatDirs` in 16). Also there is no "`ro` dir" anywhere in installd's app data layout. In Android 16 `Installer.java` no longer calls `dexopt`, the profile methods or `moveAb` at all (ART Service does that); they stay in the interface and are implemented here for our own package manager and older callers. `Installer.java` hard-codes `previousAppId = 0` ("disable any data migration", b/221088088); the implementation honours a non-zero one regardless.

## 4. dexopt

`Installd::dexopt(&DexoptArgs) -> Result<bool>` follows `dexopt()` step by step:

1. validate (`uuid`, absolute `apkPath`, package name, `outputPath`, `dexMetadataPath`, flags within `DEXOPT_MASK`);
2. `createOatDirs(pkg, outputPath, [isa])` (on failure fall back to the dalvik cache), blocked? -> `completed=false`;
3. secondary dex: flatten the class loader context (`dexoptanalyzer --flatten-class-loader-context`, exit 50), then analyse in a forked child that **is the app** (validates the path, opens the dex and context dexes, prepares `oat/<isa>` as the app, `analyze_profiles`, execs `dexoptanalyzer`): exits 0/1/4/5 map to `dexopt_needed`, 205 = file gone, 200..204 = the named errors; `DEXOPT_FORCE` forces from-scratch;
4. open the input apk, class loader context dexes, output files as `<path>.tmp` work files with mode `0640` (`0644` public) and owner `system` (secondary: the app) group = app uid, the input vdex (`FROM_SCRATCH` none; negative `dexopt_needed` = the odex location; update in place when `FOR_BOOT_IMAGE`, same location, not profile guided), swap file (unlinked at once), reference profile (read only, **cleared again if dexopt fails**), app image only if requested, `dalvik.vm.appimageformat` set and the profile non-empty, dex metadata;
5. the command line, `build_dex2oat_args`, same order as `RunDex2Oat::Initialize` (see the golden tests): boot image (or `--force-jit-zygote`), `--zip-fd/--zip-location/--oat-fd/--oat-location/--input-vdex-fd/--output-vdex-fd/--app-image-fd/--image-format/--dm-fd/--profile-file-fd/--swap-fd/--classpath-dir/--class-loader-context[-fds]`, `--compact-dex-level=none`, `--instruction-set[-features|-variant]`, `--compiler-filter`, `--compilation-reason`, `--max-image-block-size`, `--very-large-app-threshold`, `--resolve-startup-const-strings`, `--debuggable`, `--generate-[mini-]debug-info`, `-Xdeny-art-apex-data-files`, `-Xtarget-sdk-version`, `-Xhidden-api-policy`, `--cpu-set`, `-j`, `-Xms/-Xmx`, `--compile-individually`, `dalvik.vm.dex2oat-flags` last. All flags were checked to exist in the Android 16 `dex2oat64`/`profman`/`dexoptanalyzer` binaries of the rootfs (`strings`), and the real tool accepts the generated line (see 6);
6. fork as the app (`setgid/setuid/capset` empty; `setpriority(10)` when `BOOTCOMPLETE`), `flock(oat)` (exit 67 on failure), `execv` with exactly the kept descriptors open; wait 570 s then `SIGKILL`;
7. result: 0 -> backup old files (`.backup`), rename work files over, delete backups (failures roll back / remove all); non-zero -> the error is service specific with code = raw wait status and message `Dex2oat invocation for <apk> failed: <name>` (for installd's own exit codes: setgid/setuid/capset/flock/exec...) or `failed with 0x%04x`; killed by `SIGKILL` while a cancellation was requested -> not an error, `completed=false`.

Which `dex2oat`: `dex2oat64` iff `ro.product.cpu.abilist64` is set and `dalvik.vm.dex2oat64.enabled`, else `dex2oat32`; the `d` (debug) variant for a debug runtime or a non-release debuggable background job when it exists. Nothing is passed that is not in the properties: configure the daemon with `--props-file` (a `build.prop`) or `--prop dalvik.vm.boot-image=...`.

## 5. Tests (191, all green; unit and scenario tests run anywhere, the rest in the VM rig)

`cargo test -p rbinstalld` (runner `tools/vm/run.sh`: root, host kernel, real binderfs):

| file | tests | what |
|---|---:|---|
| `src/*` unit | 72 | uid math, every layout path (golden), validation rules incl. AOSP quirks, `MemFs`/`RealFs`, tree algorithms, SHA-256 vectors, zip scan, wire parcelables + golden bytes, transaction table vs aidl-generated C++, permission table |
| `tests/ops.rs` | 45 | app data scenarios on `MemFs`: modes/owners/inodes, target SDK, secondary users, idempotence, previousAppId, legacy `/data/data`, SDK dirs, clear (cache/code_cache/inode/external), destroy, fixup (skip/force/shady gids), users, cleanup, migrate, move + rollback, snapshots, links, oat dirs, rmdex, odex, mounts, init layout, 8 threads concurrently |
| `tests/storage.rs` | 15 | `freeCache` (ordering, quota ratio, swap of active tracker, defy flags, noop, groups, tombstones, inode lookup, media attribution), sizes |
| `tests/dexopt.rs` | 35 | golden dex2oat/profman/dexoptanalyzer command lines (threads/cpu-set by boot state, jit zygote, flags order ...), full dexopt flows with a fake dex2oat writing to the given descriptors (files, owners, modes, backups, failure, cancel, blocking, in-place vdex, dm, profile cleanup, secondary dex analysis, class loader context), profile ops with a fake profman, reconcile/hash |
| `tests/wire.rs` | 5 | every method through the typed client and the service in-process; request bytes derived from the AIDL; permission table by caller uid |
| `tests/vm.rs` | 19 (custom harness) | real binder + real processes: registration, ownership/modes/xattrs on a real fs, batched calls, permission by real uid, dexopt through a **real fork/exec** of a fake dex2oat (checks it runs as the app with no capabilities and *only* the named fds open), crash/exit/cancel/`controlDexOptBlocking` with real children, secondary dex with real child processes, profman, freeCache on tmpfs, fs-verity token through the kernel, `RealSpawner` (exit codes, stdout, timeout, kill, fd passing, flock, uid drop, CPU limit, closures), the **daemon binary** (registers, serves, dies -> death notification -> restarts) |
| `real-dex2oat.sh` | 1 | the **real Android 16 `dex2oat64`** (see 6) |

The tests need root (`chown`): always run them through the VM runner (`cargo test` does it by itself via `.cargo/config.toml`).

## 6. Running the real dex2oat

`crates/rbinstalld/tests/real-dex2oat.sh` (needs `tools/android/extract.sh` and `tools/android/smoke.sh` to have produced `android/work/android-root.ext4` and `properties.area`) builds the test, boots the VM with the Android image attached as `/mnt/data` (snapshot, nothing written) plus `hello.jar` (javac + d8), the property area and `classpaths.env`, and runs `a_real_dex2oat`: it bind-mounts `/system /apex /system_ext /product /vendor` of the image into the guest root, generates `/linkerconfig` with the real `linkerconfig`, starts a logd stand-in (ART is silent otherwise), builds a boot image with the real dex2oat64 (2-3 s), then calls `dexopt` over binder with the product's dex2oat64 for the hello dex (`speed`, 100 ms), checks the `.odex` is an ELF with the oat magic, owned `system:app 0644`, the `.vdex` magic, runs the real `oatdump --header-only` on it, and re-dexopts with `verify` (backup/commit path). `RB_INSTALLD_TRACE=1` prints the command lines and ART's log. Passing: boot image 2.3-3 s, dexopt(speed) ~100 ms.

## 7. Deliberately different from AOSP installd

* **No SELinux**: `restorecon_*`, `seInfo` and contexts are ignored (no `lgetfilecon`/`lsetfilecon` in `linkNativeLibraryDirectory`).
* **Quota unsupported**: `isQuotaSupported=false`, `FLAG_USE_QUOTA` dropped, project ids not set (the original also hard-codes `internal_storage_has_project_id() = false`), `setFirstBoot` does nothing.
* **No process-wide `CHECK` aborts**: AOSP `CHECK`-aborts the daemon on an unknown dexopt flag / storage flag on a primary dex / invalid package or uuid reaching a path builder; here those are `EX_ILLEGAL_ARGUMENT` before anything runs.
* **errno of failures**: `error()` in AOSP reports whatever `errno` happens to be; failures of the prepare helpers report `EIO`, validation of paths `EINVAL`, I/O errors the real errno where the call returns one. Messages are the original's.
* `fs_prepare_dir*` and friends return `0/-1` like the C and do not propagate errno (see above).
* **`getCacheRatio`** saturates instead of overflowing an `int`.
* **Hardening**: `deleteReferenceProfile` and `destroyProfileSnapshot` reject a profile name that is not a plain file name (`..`); `findDataMediaPath` does not insert an empty entry into the storage mounts map (the C++ `operator[]` does, which later makes `clearAppData(EXTERNAL)` use an empty root).
* `copySystemProfile`: the child exits non-zero when it cannot take the `flock` (the C++ `return false`s *in the child*, which is a bug).
* **dalvik cache isa dir**: `dexopt` into the dalvik cache creates `<data>/dalvik-cache/<isa>` (`0771 root:root`) if missing; on Android something else (init/art) does.
* No `task profile` (`SetTaskProfiles("Dex2OatBootComplete")`) is applied, only `setpriority`; no `atrace`, no `dumpsys` (`dump()`).
* `migrateLegacyObbData` does nothing; `moveAb` unsupported; crates null.
* `Installd::init_layout()`, `initialize_directories()` and `--init-layout` create what `init.rc`/`vold` normally create (`/data/user/0`, `misc/profiles/...`, `/data_mirror/*`) because we have neither. `initialize_directories` does `installd_main`'s `/data/misc/user/0` + layout version 3, not the legacy upgrade paths.
* The Rust `Spawner` runs *closures* in the forked child for reconcile/hash/secondary analysis (allocation after fork, fine with glibc; the plain `Exec` path prepares its argv before the fork and only calls async-signal-safe functions).

Bug-compatible quirks (deliberate, so behaviour matches): `validate_path` counts a path component only if it is longer than one character; `is_valid_package_name` accepts a name without a dot; the `reconcile_secondary_dex_file` overwrite of `result` by the left-over `.prof` unlink; the `/proc/mounts` map is keyed by the *source* (several FUSE mounts with the same source collapse); `AID_ISOLATED_START` is 90000 in this source, not 99000 as the brief said.

## 8. UNVERIFIED

* Behaviour on the real device kernel: the VM tests ran on the host kernel (7.3, tmpfs): xattr `user.*` works on tmpfs there; ext4/f2fs/FBE behaviour (encrypted names) is only modelled (rename + inode lookup), not run.
* The exact property that `server_configurable_flags::GetServerConfigurableFlag(ns, name)` reads: assumed `persist.device_config.<ns>.<name>` (used for `enable_apex_image`, `profilebootclasspath`).
* `drop_capabilities` ordering with respect to cgroup migration (`SetTaskProfiles`) not reproduced.
* `getExternalSize`/`getUserSize` external accounting follows `collectManualExternalStatsForUser` by reading; no CTS (`InstallerTest`) was available to compare numbers.
* Whether `dexopt()` of the real `Installer.java` flows still reach installd in Android 16 (they go through ART Service); our callers (rbpm) decide.
* The Java `Installer` client against this daemon has not been run (no Java side available yet): the wire format was verified against the AOSP-generated C++ code and the Java `ParcelFileDescriptor` source, and against the Rust client. (`Installer.java` calls `invalidateMounts()` right after connecting: implemented, it just re-reads `/proc/mounts`.)
* `RLIMIT_*`: installd sets none; `ForkRequest::rlimit_cpu_secs` exists but is not used by default.

## 9. What integration needs

* **rbinit / the launcher**: start `rbinstalld --device <binder> --data /data --root /system --props-file <build.prop merged> --init-layout` as root after the servicemanager (it registers itself as `installd`; `Installer.java` re-connects by itself on death). Capabilities of AOSP's `installd.rc`: `CHOWN DAC_OVERRIDE DAC_READ_SEARCH FOWNER FSETID KILL SETGID SETUID SYS_ADMIN`.
* **rbpm** (Rust package manager): `InstalldClient::connect(&service_manager)` or, in the same process, `Installd::new(Layout::new("/data"), Arc::new(RealFs), props, Arc::new(RealSpawner), Arc::new(RealSpawner))`, then the same methods without binder.
* **rbserver**: nothing needed from `rbifaces`/`rbabi-*`: the adapter is hand written against `rbbinder::Parcel`; when `rbaidl` can generate `android.os.IInstalld`, `service.rs`/`client.rs` can be replaced by generated code, the transaction table and the golden bytes in `tests/` are the check.
* The ART binaries are expected at `/apex/com.android.art/bin/{dex2oat32,dex2oat64,dex2oatd*,profman,profmand,dexoptanalyzer}` (`ANDROID_ART_ROOT` layout of the rootfs) and need `ANDROID_ROOT/ANDROID_DATA/ANDROID_ART_ROOT/ANDROID_I18N_ROOT/ANDROID_TZDATA_ROOT` plus `BOOTCLASSPATH`/`DEX2OATBOOTCLASSPATH` in the daemon's environment (it passes its environment through), a property area for bionic, and a boot image for `dalvik.vm.boot-image`.
