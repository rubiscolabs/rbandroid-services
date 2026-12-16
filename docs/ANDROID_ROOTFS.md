# Android 16 rootfs: extraction, inventory, smoke test

Source: `~/Android/Sdk/system-images/android-36.1/google_apis_playstore/x86_64/{system.img,vendor.img}` (read-only, never
touched). Everything below is produced rootless (no root, no mount, no network, no git) by `tools/android/`.

```
tools/android/extract.sh     # image -> android/rootfs + android/rootfs-meta (+ verify + inventory). ~40 s, idempotent
tools/android/smoke.sh       # runs real bionic/ART/app_process in the VM rig (needs tools/vm). ~15 s (first run +20 s for the disk image)
```

## 1. Format findings

* `system.img` is a **raw GPT disk** (2.42 GB): partitions `vbmeta` (1 MiB @1 MiB) and `super` (2.418 GB @2 MiB).
* `super` is an **Android dynamic-partitions (liblp) image**, metadata v10.0, 2 slots (only slot 0 used by the emulator), group
  `emulator_dynamic_partitions`, one LINEAR extent per partition:

  | logical partition | size | fs |
  |---|---:|---|
  | system | 709 MB | EROFS |
  | system_ext | 130 MB | EROFS |
  | product | 1.36 GB | EROFS |
  | vendor | 56 MB | EROFS (byte-identical to the first 56 MB of the `vendor` partition of `vendor.img`, a GPT disk with one 56 MiB partition, padded) |
  | system_dlkm | 7.7 MB | EROFS (kernel modules of the emulator kernel) |

* **Every filesystem is EROFS** (4 KiB blocks, compact+extended inodes, FLAT_PLAIN / FLAT_INLINE / COMPRESSED_COMPACT only,
  **LZ4** compression with 0padding and big pclusters; no LZMA, no chunk-based files, no fragments, no tail packing). No ext4 at the top
  level. **APEX payloads are ext4** (all 50, incl. the `.capex` wrapped ones).
* `system` is **system-as-root**: its root holds `init.environ.rc`, the usual root symlinks (`/bin`, `/etc`, `/init`, `/sdcard`...),
  mount-point dirs and the real `/system` directory. 
* 36 factory APEXes in `/system/apex` (30 of them `.apex` files that are really **capex**: a zip holding `original_apex`
  with the payload; names like `com.google.android.art.apex` contain module `com.android.art`), 1 in `/system_ext/apex`, 13 in `/vendor/apex`
  (12 emulator sample HALs + Widevine): 50 flattened. Versions: ART `361153460`, i18n/runtime `1`, most mainline modules `361153320`.
* x86_64-only userland (no `lib/`, no `app_process32`, no zygote32), plus `arm64` guest libs under `/system/lib64/arm64` and
  `/system/bin/arm64` for the native bridge (`libndk_translation`/berberis, `ro.dalvik.vm.native.bridge`). Google build:
  GMS, Play Store, Chrome, YouTube, etc. (`google/sdk_gphone64_x86_64/emu64xa:16/BE4B.251210.005`).
* **CORRECTION (from the real zygote bring-up, docs/BOOT.md):** the image DOES ship boot images: `/system/framework/x86_64/boot*.art/.oat` exist and ART uses the default boot image, so zygote needs no dex2oat/odrefresh/dalvik-cache. (Building one with `dex2oat64` in ~3 s still works, see 5.)

## 2. How it works (and what to know)

| step | tool | notes |
|---|---|---|
| GPT + liblp split | `tools/android/lpunpack.py` (Python, stdlib) | checks geometry/header/tables SHA-256, handles LINEAR/ZERO extents, sparse output. `lpunpack.py IMG --list` prints partitions. 3 s |
| EROFS / ext4 extraction | `tools/android/erofs-extract/` (Rust, **no dependencies**, own `[workspace]`, built by `extract.sh` with `cargo build --offline`) | one binary does EROFS (incl. own LZ4) **and** ext4 (extents, block maps, fast symlinks; no inline data) and writes the manifest. 4.1 GB in ~6 s. Usage: `erofs-extract IMG OUTDIR --manifest M.tsv --prefix /system [--offset N] [--list]` |
| APEX flatten | `extract.py` | zip -> (capex: `original_apex`) -> `apex_payload.img` -> ext4 extraction -> `rootfs/apex/<module name>/` (name from `apex_manifest.pb`, parsed with a 20-line protobuf reader), `lost+found` removed, `apex_pubkey`+`apex_build_info.pb` added, alias symlinks `<name>@<versionCode>`, and **`/apex/apex-info-list.xml`** (see 6) |
| metadata | `tools/android/meta.py` | props, rc files, selinux contexts, vintf, classpaths -> `android/rootfs-meta/` |
| verify | `tools/android/verify.py` | every manifest entry exists with the right type/size, 417 zip-like files CRC-tested, ELF headers |
| inventory | `tools/android/inventory.py` | `android/rootfs/INVENTORY.{md,tsv}`, `android/rootfs-meta/{daemons,apps}.tsv`, `libs_keep.txt` |

Timing (16 threads, warm cache): lpunpack 3 s, EROFS extraction of all 5 partitions 6 s, APEX flatten 0.5 s, meta 0.1 s, verify 6 s,
inventory 25 s: **41 s total**. Disk: `android/rootfs` 4.1 GB, `android/work` transient (logical partition images 2.4 GB sparse, deleted
at the end unless `--keep-work`; the smoke ext4 image is 4.8 GB sparse), `android/rootfs-meta` 2.8 MB.

### Layout produced (git-ignored)

```
android/rootfs/system/        the real /system (from the system-as-root image's /system)
android/rootfs/{system_ext,product,vendor,system_dlkm}/
android/rootfs/apex/<name>/   flattened APEXes (+ <name>@<version> symlinks, apex-info-list.xml)
android/rootfs/rootdir/       the rest of the system image's root: skeleton dirs, symlinks (/bin -> /system/bin ...), init.environ.rc
android/rootfs/.manifest.tsv  path<TAB>type<TAB>mode<TAB>uid<TAB>gid<TAB>size<TAB>link_target<TAB>caps_hex   (device paths: /system/bin/x, /apex/com.android.art/..., /init.environ.rc)
android/rootfs/INVENTORY.{md,tsv}, apex.tsv (name, versionCode, source file, apex|capex, payload fs)
android/rootfs-meta/          see 4
```

### Ownership, modes, links (rootless caveats)

* uid/gid cannot be applied: they are **only in `.manifest.tsv`** (types `f d l c b p s`; mode is the real octal mode incl. setuid/setgid;
  `caps_hex` = `security.capability` xattr value when present, only 2 files have one). The init must chown/chmod from it.
  In the tree on disk, dirs have `u+rwx` and files `u+rw` added so that cleanup works; exec bits and symlinks are exact.
  Owner statistics of the 6.2k entries: uid 0 for 5193, uid 1000 for 1027 (almost all inside APEX payloads, where the build stamps `1000:1000`
  on files; probably remapped by apexd's mount on a device), uid 1029 (2, clatd) and 1036 (1). Dirs under `/system/bin` are `0:2000`.
  `tools/android/mkdisk.py` applies the manifest to an ext4 image with `debugfs sif`.
* xattrs (SELinux labels, caps other than `security.capability`) are ignored. Hard links (nlink > 1) are hard-linked. No device nodes in the images.
* One setuid file: `/apex/com.android.tethering/bin/for-system/clatd` (6755, uid 1029).
* 9 symlinks point outside the image by design (`/sdcard`, `/d`, `/bugreports`, `/adb_keys` ...).

## 3. Inventory summary (full: `android/rootfs/INVENTORY.md`, per file: `INVENTORY.tsv`)

Total 4.1 GB of file data in 4758 files (+517 symlinks, 948 dirs).

| top dir | size | | category | size | meaning |
|---|---:|---|---|---:|---|
| /product | 2.3 G | | A1 apex: runtime, art, i18n, tzdata, conscrypt, sdkext | 80 M | **must keep** (bionic, linker64, libart, dex2oat, ICU, tz, cacerts, derive_classpath) |
| /system | 953 M | | A2 other apexes with boot-classpath jars (permission, tethering/connectivity, wifi, bt, media, mediaprovider, adservices, uwb, nfc, ...) | 204 M | **must keep their jars** (framework-*.jar are on BOOTCLASSPATH); native parts droppable |
| /apex | 499 M | | A3 /system/framework: framework.jar, ext.jar, telephony-common, framework-res.apk, boot*.vdex, am/pm/cmd jars | 156 M | **must keep** |
| /system_ext | 246 M | | A4 native libs in the DT_NEEDED closure of app_process + libandroid_runtime/hwui/gui/EGL/GLES/android/vulkan/*_jni + public.libraries | 123 M (394 files, list in `rootfs-meta/libs_keep.txt`) | **must keep** |
| /vendor | 123 M | | A5 app_process64, linker64 link, toybox, sh, getprop, am/pm/cmd/wm launchers | 3 M | **must keep** |
| /system_dlkm | 13 M | | S services.jar, service-*.jar (+ apex service-*.jar are in A2) | 22 M | **replaced by rbserver** (stock mode stage 1 only) |
| | | | B native daemons (51 M), HAL/daemon-side libs, vm/compos/media.swcodec/statsd/adbd apexes, hal sample apexes | 408 M | stock-mode only / replace |
| | | | C apps: product apps (GMS 190 M, Velvet 217 M, Photos, Gmail, YouTube, Maps, Chrome...), SystemUI, Launcher, Settings | 2.6 G | optional (see apps below) |
| | | | D data: fonts (83 M), hyphenation (2.1 M), keylayouts/idc, permissions/sysconfig XML, ld config, cgroups/task_profiles/seccomp, selinux, vintf, cacerts, ICU data (28 M), tzdata | 168 M | **keep** (apps need fonts/ICU/tz/permissions XML) |
| | | | T toybox applets, iptables..., V emulator vendor data, N arm64 native-bridge guests (22 M), X factory apex zips (307 M, redundant once flattened), Z cts shim | | droppable |

**(a) Boot classpath** (decoded from `etc/classpaths/*.pb`, ordered like derive_classpath: ART jars, `/system`, other apexes by name; see
`rootfs-meta/classpaths.{tsv,env}`):
* BOOTCLASSPATH (46): `core-oj core-libart okhttp bouncycastle apache-xml` (ART) + `framework framework-graphics framework-location ext
  telephony-common voip-common ims-common framework-ondeviceintelligence-platform core-icu4j` + 32 mainline `framework-*.jar`/`conscrypt.jar`/`updatable-media`...
* DEX2OATBOOTCLASSPATH (14): the same minus the mainline ones (what the boot image covers; we compile exactly these in the smoke test).
* SYSTEMSERVERCLASSPATH (15): `com.android.location.provider services` + `service-adservices/-sdksandbox/-appsearch/-art/-compos/...` (all replaced by rbserver),
  STANDALONE_SYSTEMSERVER_JARS (9): `service-bluetooth/-devicelock/-statsd/-profiling/-scheduling/-connectivity/-uwb/...`.
* `init.environ.rc` has **no** classpath (they are added at boot by `derive_classpath`); ANDROID_ROOT=/system ANDROID_ART_ROOT=/apex/com.android.art
  ANDROID_I18N_ROOT ANDROID_TZDATA_ROOT ANDROID_DATA=/data ANDROID_STORAGE=/storage EXTERNAL_STORAGE=/sdcard.

**(c) System apps** (123 APKs, `rootfs-meta/apps.tsv`, with package names): `com.android.systemui` (SystemUIGoogle, 43 M),
`com.google.android.apps.nexuslauncher`, `com.android.settings` (SettingsGoogle, 87 M), `com.google.android.gms` (190 M),
`com.android.vending` (Phonesky, 92 M), `com.android.phone`, `com.android.providers.*` (settings, contacts, calendar, media, telephony, downloads),
`com.google.android.inputmethod.latin`, Chrome + WebViewGoogle + TrichromeLibrary, KeyChain, Shell, DocumentsUI, PermissionController (in the permission apex)...

**(d) Data apps need**: `/system/fonts` (83 M) + `etc/fonts.xml`/`font_fallback.xml`, `/system/usr/{hyphen-data,keylayout,keychars,idc}`,
`/apex/com.android.i18n/etc/icu/icudt76l.dat`, `/apex/com.android.tzdata/etc/tz/versioned/9/icu`, `/apex/com.android.conscrypt/cacerts` (+ `/system/etc/security/cacerts*`),
`/system/etc/{permissions (18 xml), sysconfig, public.libraries.txt, preferred-apps, default-permissions}`, `/product/etc/{permissions,sysconfig,default-permissions,preferred-apps}`
(42 xml), `/system/etc/{ld.config.*.txt, linker.config.pb, cgroups.json, task_profiles.json, seccomp_policy, compatconfig, boot-image.prof, preloaded-classes, ...}`.

### (b) Native daemons

158 `service` stanzas in 111 `.rc` files (all in `android/rootfs-meta/rc/`, table in `rootfs-meta/daemons.tsv` and `INVENTORY.md`). Registered binder
names are those of `plat/system_ext/product/vendor_service_contexts` (copied under `rootfs-meta/selinux/`) plus init `interface aidl|hidl` lines; the
"strings" column of the table lists service-contexts names found as exact strings in the binary and the libs only it pulls in (registers **or looks up**; the names
below are the curated register list). The system_server itself is not a daemon: zygote (`app_process64 -Xzygote /system/bin --zygote --start-system-server`, `init.zygote64.rc`) forks it.

| service (rc name) | binary | user | registers (binder / socket) | note |
|---|---|---|---|---|
| servicemanager | /system/bin/servicemanager | system | context manager (handle 0), policy = service_contexts | rbsm replaces |
| hwservicemanager | /system_ext/bin/hwservicemanager | system | `android.hidl.manager@1.0::IServiceManager` | HIDL only; drop |
| zygote | /system/bin/app_process64 | root | socket `zygote`, `usap_pool_primary` | keep: it is ART/ZygoteInit |
| surfaceflinger | /system/bin/surfaceflinger | system | `SurfaceFlinger`, `SurfaceFlingerAIDL` | keep, own later |
| gpu | /system/bin/gpuservice | gpu_service | `gpu` | libgui clients use it |
| installd | /system/bin/installd | root | `installd` | rbinstalld replaces |
| audioserver | /system/bin/audioserver | audioserver | `media.audio_flinger`, `media.audio_policy`, `media.aaudio`... | keep stage 1 |
| media (mediaserver) | /system/bin/mediaserver | media | `media.player`, `media.resource_manager`, `media.resource_observer` | keep stage 1 |
| mediaextractor / media.swcodec / media.transcoding / mediametrics | /system/bin/mediaextractor, /apex/com.android.media.swcodec/bin/mediaswcodec ... | mediaex / mediacodec / media | `media.extractor` / `media.swcodec` / `media.transcoding` / `media.metrics` | |
| cameraserver | /system/bin/cameraserver | cameraserver | `media.camera`, `android.frameworks.cameraservice.service.ICameraService/default` | drop in VM |
| netd | /system/bin/netd | root | `netd`, sockets `netd dnsproxyd fwmarkd mdns` | keep or own later |
| vold | /system/bin/vold | root | `vold` (IVold), sockets `vold cryptd` | drop |
| keystore2 | /system/bin/keystore2 | keystore | `android.system.keystore2.IKeystoreService/default`, `...maintenance` | later |
| gatekeeperd / credstore | /system/bin/{gatekeeperd,credstore} | system / credstore | `android.service.gatekeeper.IGateKeeperService` / `android.security.identity` | |
| statsd | /apex/com.android.os.statsd/bin/statsd | statsd | `stats`, `statscompanion` | stub in rbserver |
| apexd | /system/bin/apexd | root | `apexservice` | rbinit replaces |
| artd, dexopt_chroot_setup | /apex/com.android.art/bin/{artd,dexopt_chroot_setup} | artd | `artd`, `dexopt_chroot_setup`, `artd_pre_reboot` | needed for dexopt |
| logd / lmkd / tombstoned | /system/bin/{logd,lmkd,tombstoned} | logd / lmkd / tombstoned | sockets `logd logdr logdw` / `lmkd` / `tombstoned_*` | own (no binder) |
| ueventd, adbd, storaged, wificond, update_engine, gsid, dumpstate, incidentd, idmap2d, drmserver, traced*, perfetto | | | storaged, wifinl80211, `android.os.UpdateEngineService`, `gsiservice`, `dumpstate`, `incident`, `idmap`, `drm.drmManager`, sockets traced_* | drop |
| vendor HALs (ranchu): hwcomposer-3, graphics.allocator.ranchu, audio-hal, health, sensors multihal, keymint, bluetooth, wifi, radio, gnss, camera, drm clearkey/widevine, lights, power, vibrator... | /vendor/bin/hw/android.hardware.*-service* (+ the 12 sample HAL apexes) | | AIDL `android.hardware.<x>.I<X>/default` (from `interface aidl` lines and `vintf/*.xml`) | emulator-specific; replace on the real device |
| derive_classpath, derive_sdk | /apex/com.android.sdkext/bin/ | system | none (writes the classpath env file) | |

## 4. Reference metadata copied verbatim to `android/rootfs-meta/`

* `props/<device path>`: all 8 `build.prop` files (system, system_ext, product, vendor, vendor/odm, odm_dlkm, vendor_dlkm, system_dlkm); `props.tsv`:
  key, value, source (360 entries). `ro.product.*` is derived by init from `ro.<partition>.product.*` (`propfs.py` does that).
  Notable: `ro.zygote=zygote64`, `ro.product.cpu.abilist=x86_64,arm64-v8a` (64 only), `ro.dalvik.vm.native.bridge=libndk_translation.so`,
  `dalvik.vm.heapsize=512m`, `ro.build.version.sdk=36` (`sdk_full=36.1`), `persist.sys.dalvik.vm.lib.2=libart.so`.
* `rc/<device path>`: **133** init scripts verbatim (`system/etc/init/hw/init.rc`, `init.zygote64.rc`, `init.usb*.rc`, `/init.environ.rc`, `ueventd.rc`, apex `etc/*.rc`, vendor `init.ranchu.rc`...).
* `selinux/`: `plat_property_contexts` (system), `*_service_contexts`, `plat_hwservice_contexts`, `seapp_contexts`, `file_contexts`, mapping files, for system/system_ext/product/vendor;
  `vintf/`: manifests and compatibility matrices; `classpaths/` + `classpaths.tsv` + `classpaths.env`; `root/init.environ.rc`.

## 5. Smoke test (`tools/android/smoke.sh`): status **7/7 pass**, all in the rootless rig

How: `mkdisk.py` builds `android/work/android-root.ext4` (device-root layout, uid/gid/mode applied from the manifest with `debugfs sif`; 20 s);
`tools/vm/run.sh --disk ...,snapshot` boots the host kernel; `smoke` (our rustc-built chroot helper, `tools/android/smoke/smoke.rs`) creates a
mount namespace, mounts devtmpfs/proc/sysfs, a tmpfs on `/data`, binds the guest's binderfs into `/dev` (`/dev/binder` symlinks), starts a **logd stand-in**
(datagram socket `/dev/socket/logdw`, prints every liblog message as `[logd I] tag: msg` on stderr: indispensable, ART and app_process are otherwise silent), binds files in
(`--bind GUESTSRC:/DST`) and chroots. No SELinux in the guest. Results:

| check | result |
|---|---|
| `/system/bin/toybox echo hello` | works (bionic `linker64` via `/apex/com.android.runtime`); without `/linkerconfig` the linker only warns `failed to find generated linker configuration` and uses its built-in default namespace |
| `getprop ro.build.version.sdk` | works once a **property area** exists (see 6); without one `getprop` prints nothing |
| `/apex/com.android.runtime/bin/linkerconfig --target /linkerconfig` | works and generates 58 KB `ld.config.txt` with `com_android_art`, `com_android_i18n`... namespaces **iff `/apex/apex-info-list.xml` exists** (otherwise only the system sections are emitted and `dalvikvm64` fails with `library "libnativehelper.so" not found`) |
| `dalvikvm64 -Xbootclasspath:<5 ART jars + core-icu4j + conscrypt> -Ximage:/nonexistent.art -Xusejit:false -cp hello.jar Hello` | **works** (javac `--release 8` + d8 36.1 dex; ART 2.1.0, ICU `toUpperCase`, timezone). ART logs `falling back to imageless running` (needs `core-icu4j.jar` in the bootclasspath or libjavacore aborts) |
| `app_process64 /system/bin AppProc` with the full BOOTCLASSPATH (46 jars, no boot image) | **works** in 1.8 s: `AndroidRuntime START`, framework jars loaded, `Build.VERSION.SDK_INT=36 RELEASE=16`, `System.exit(7)` -> rc 7. Needs: property area (else `ro.product.cpu.abilist64 is not expected to be empty` and silent exit 0), `/dev/binder` (else `Binder driver '/dev/binder' could not be opened. Terminating.` from `ProcessState`) |
| `dex2oat64` boot image of the 14 DEX2OATBOOTCLASSPATH jars (`--compiler-filter=verify -j4`, lz4 image, base 0x70000000) | **works in ~2.5 s** in the guest -> `/data/dalvik-cache/x86_64/boot*.{art,oat,vdex}` (1.5 MB `boot.art` + 14 extension images); then `app_process64 -Ximage:/data/dalvik-cache/boot.art` loads it without the imageless fallback (note: ART appends `<isa>/`, so pass `/dir/boot.art` for files in `/dir/x86_64/`) |

What did **not** work / not tried:
* `/apex/com.android.sdkext/bin/derive_classpath <file>` aborts (SIGABRT, message lost without a logd; probably needs properties or `/data/system/environ`). Our `classpaths.env` reproduces the real order by reading the same pb files, and the tests pass with it.
* `ls /apex/apex-info-list.xml` printed `Invalid argument` before we generated the file (harmless toybox quirk).
* Not tried: zygote with `--start-system-server` (stock system_server), servicemanager/surfaceflinger/hwservicemanager under the VM, `odrefresh`, WebView, cgroups/`/dev/socket`, `uid` != 0, SELinux.
* Missing `/data/dalvik-cache` makes ART warn `Failed to determine oat file name ... Dalvik cache directory does not exist` and `Can't mmap dex file ... please zipalign` for non-aligned jars (harmless).

## 6. Facts the init/property/apex work needs (all verified above)

1. **`/apex/apex-info-list.xml`** (apexd's output) is required by `linkerconfig`; format: one `<apex-info moduleName modulePath preinstalledModulePath versionCode versionName isFactory isActive lastUpdateMillis provideSharedApexLibs/>` per module
   (strings in `apexd`/`linkerconfig` confirm the attribute names). `extract.py` writes it as `rootfs/apex/apex-info-list.xml`; rbinit must generate the same.
   Flattened apex dirs work without any mount (`/apex/<name>` plain directories), including linkerconfig and the loader namespaces.
2. **Property area**: bionic reads `/dev/__properties__` as a **single file** (legacy pre-split layout works: no `property_info`, owner root, mode 0444); `tools/android/propfs.py` is a 100-line Python reference encoder of the format
   (header 128 B, trie of `prop_bt`, `prop_info` with 92-byte values and long-value offsets). `smoke.sh` feeds it the merged `props.tsv` (339 props incl. derived `ro.product.*`). rbinit's property service must produce the same layout (and keep adding via the socket `/dev/socket/property_service` for `setprop`).
3. **Linker config**: run `linkerconfig --target /linkerconfig` after the apex list exists; per-binary sections come from `dir.*` lines.
4. **Boot image**: `dex2oat64` in-guest is cheap (verify filter 2.5 s; `speed` takes much longer). The 14-jar DEX2OATBOOTCLASSPATH is the right set.
5. **Android env** (set by `init.environ.rc` + derive_classpath): `ANDROID_ROOT ANDROID_DATA ANDROID_ART_ROOT ANDROID_I18N_ROOT ANDROID_TZDATA_ROOT ANDROID_STORAGE EXTERNAL_STORAGE BOOTCLASSPATH DEX2OATBOOTCLASSPATH SYSTEMSERVERCLASSPATH`.
6. Binary format/logging: ART/liblog output is invisible without a logdw listener; keep the `smoke` logd stand-in idea in rbinit's logd.
7. Generated tools are reusable: `erofs-extract` can also list (`--list`) and extract a single image at an offset (`--offset`), e.g. straight from a super image.

## 7. Re-running / cleaning

`tools/android/extract.sh` rebuilds `android/rootfs`, `android/rootfs-meta` from scratch each time (atomic swap at the end). Flags: `--keep-work` (keep the
logical-partition images in `android/work/lp`, 2.4 GB, e.g. for `--disk`/loop mounts in the VM), `--skip-inventory` (saves 25 s), `--skip-verify`.
`tools/android/smoke.sh --rebuild-disk` forces the ext4 image rebuild (also automatic when the manifest is newer). Delete `android/work` and `android/rootfs*` to reclaim ~9 GB.
Files owned by this task: `tools/android/{extract.sh,extract.py,lpunpack.py,meta.py,inventory.py,verify.py,mkdisk.py,propfs.py,smoke.sh,erofs-extract/,smoke/}`, `docs/ANDROID_ROOTFS.md`.
