# rbprops: Android system properties in Rust

Crate `crates/rbprops` (library + CLI `rbprops`, depends on `libc` only). Our init does not run Android's `init`, so it must
provide system properties exactly as bionic's `libc` expects them: `/dev/__properties__` (read by every process through
`__system_property_*`) and the `property_service` socket (written by `setprop`/`__system_property_set`).
Target: Android 16 QPR2 (`android16-qpr2-release`). Reference sources: bionic `libc/system_properties/`, `system/core/property_service/`,
`system/core/init/{property_service,persistent_properties,property_type,util}.cpp`, `fs_mgr/libfstab/boot_config.cpp`.

## Which on-disk layout bionic accepts (verified)

bionic's `SystemProperties::Init` (system_properties.cpp) picks:

| layout | picked when | status |
|---|---|---|
| **serialized** (what Android's init creates): dir `/dev/__properties__` with `property_info` + `properties_serial` + one prop_area file per SELinux context | path is a directory and `access("/dev/__properties__/property_info")` works (**that path is hard coded** in bionic: the directory must really be `/dev/__properties__`) | **implemented and validated with the REAL Android 16 `getprop`/`setprop`** (see Validation) |
| split (pre-O, `property_contexts` text file + per-context files) | directory without `property_info` | not implemented |
| legacy single file (`ContextsPreSplit`) | path is a plain file | not implemented here; the rootfs worker reports it works (`tools/android/propfs.py`). rbprops writes only the serialized layout |

Files must be owned by root:root, mode 0444 (no group/other write): bionic's `map_fd_ro` rejects anything else. `SystemProperties::create` makes them
0444; ownership is whoever runs it (init is root). The directory gets mode 0711 like init's `mkdir`.

## Format (all little endian; checked byte-for-byte against the real AOSP code, see Validation)

`prop_area` file (128 KiB = `PA_SIZE`, sparse): header 128 bytes `{u32 bytes_used, u32 serial (atomic), u32 magic = 0x504f5250 ("PROP"), u32 version = 0xfc6ed0ab, u32 reserved[28]}`
(note: the magic is `PROP`, 0x504f5250; the brief said `PROT`), then `data[]` with offsets relative to it: root `prop_trie_node` at 0 (20 bytes: namelen, prop, left, right,
children; name follows), then the 92-byte **dirty backup area** at 20 (so `bytes_used` starts at 112), then 4-byte aligned allocations:
trie nodes (`20 + namelen + 1`) and `prop_info` (`96 + namelen + 1`: `u32 serial`, `char value[92]`, name). Names are split at `.`; siblings are an unbalanced binary tree ordered by (length, bytes).
`serial` = `valuelen << 24 | counter`, bit 0 = dirty, bit 16 (`kLongFlag`) = long value. A value of 92+ bytes (only `ro.*`) stores the
legacy error message "Must use __system_property_read_callback() to read" in `value[]` and the offset (relative to the prop_info) of the real NUL-terminated value at byte 60.

Update protocol (`area.rs::update_value`, mirrors `SystemProperties::Update`): copy old value to the area's backup slot, set dirty bit (release), fence, write new value, store
`len<<24 | ((serial+1) & 0xffffff)` (clears dirty, counter +2), `futex_wake(&serial, INT32_MAX)` (shared futex, other processes wait on the file page), bump the global serial in `properties_serial`
and wake it. Readers (`read_mutable`) copy the value (from the backup slot if dirty) and retry if the serial moved.

`property_info`: serialized trie mapping name -> (context, type): header `{1, 1, size, contexts_offset, types_offset, root_offset}`, sorted context and type string tables,
`TrieNodeInternal`/`PropertyEntry` records; prefix entries longest first, exact matches and children sorted. `info.rs` has the serializer (`build_trie`), the contexts-file parser
(`parse_property_info_file`, `plat_property_contexts` syntax) and the lookup (`PropertyInfoArea::get`). One area file per context named by the context string
(`u:object_r:build_prop:s0`); unmatched names go to `u:object_r:default_prop:s0`, type `string`. With the real image's contexts that is 369 files; with no contexts (`--minimal`) just one.

## API (crate `rbprops`)

* `SystemProperties::{create(dir, entries), create_from_serialized, open(dir)}`: **the writer**, single mutator (`&mut self`): `add` (ro long values OK), `update`, `set` (add or update; `ro.*` that exists -> `ReadOnly`), `get/find/foreach/list`, `area_serial`.
* `PropertyReader::open(dir)`: bionic-style reader on its own read-only mappings: `find/get/get_legacy/foreach/list`, `wait_any`, `wait` (futex).
* `PropertyService` (service.rs): wraps a store with init's rules.
  * `PropertyService::from_dirs(root, dev, &InitOptions) -> (Arc<PropertyService>, InitReport)`: `PropertyInit` equivalent: contexts from `root/system/etc/selinux/plat_property_contexts` (+ system_ext, vendor,
    product, odm) or the ramdisk layout, creates the dir, sets `ro.boot.*` from bootconfig then cmdline (`androidboot.*`; bootconfig wins, `ro.*` is write-once), `ExportKernelBootProps` (`ro.serialno ro.bootmode ro.baseband ro.bootloader ro.hardware ro.revision`),
    `PropertyLoadBootDefaults`, `ro.boot.hardware.cpu.pagesize`, `ro.property_service.version=2`. `InitOptions`: `cmdline`/`bootconfig` (None reads `/proc/cmdline`, `/proc/bootconfig`), `extra_files` (host files loaded last), `overrides` (`--set`), `contexts: Auto|Minimal|Entries`, `recovery`, `config: ServiceConfig`.
  * `init_set(name, value)`: `InitPropertySet` (pid 1, bypasses the policy, not persisted). `set(name, value, Cred)`: a client set (policy, types, `ctl.*`, persistence). `get`, `list`, `with_props`.
  * `serve(socket_path, mode, gid) -> ServerHandle`: the unix stream socket (`/dev/socket/property_service` mode 0666; `for_system` socket: mode 0660 + gid 1000). One accept thread, one thread per connection (max 64), 5 s total timeout per request (init's value; `ServiceConfig::socket_timeout`).
  * `on_property_change(|name, value|)`: called after every successful change (also `sys.powerctl`, which is not stored); events are queued and delivered in order, hooks may call back into the service. This is the hook for `on property:x=y`.
  * `set_ctl_handler(|&CtlRequest{msg,arg,pid}|)`: `ctl.start/stop/restart/interface_*` requests (after the policy check). Without a handler `ctl.*` is refused (`PROP_ERROR_HANDLE_CONTROL_MESSAGE`). `ctl.*` is never stored.
  * `load_persistent()`: init's "load persistent properties" step; afterwards socket sets of `persist.*`/`next_boot.*` are written to `ServiceConfig::persist_dir` (one file per property, init's legacy `/data/property` format; atomic tmp+rename) and `ro.persistent_properties.ready=true` is set. (init's protobuf `persistent_properties` file is not used.)
* `client::set_property(socket, name, value) -> reply code` (`PROP_MSG_SETPROP2` as bionic sends it) and `set_property_legacy`.
* `load.rs`: `Loader` = init's `LoadProperties`/`load_properties_from_file` (comments, `import path [filter]` with `${prop}` expansion and `ro.x.*`/exact filters, trailing whitespace rules, disallowed `ctl.*`/`sys.powerctl`/`selinux.restorecon_recursive`, type check, later file overrides earlier even for `ro.*`).
  Order (`PropertyLoadBootDefaults`): second-stage ramdisk prop, `/system/build.prop`, `/system_ext/etc/build.prop` (legacy `default.prop`/`build.prop` fallback for partitions with sdk <= 30), `/system_dlkm/etc/build.prop`, `/vendor/default.prop`, `/vendor/build.prop`, `/vendor_dlkm`, `/odm_dlkm`,
  `/odm/etc/build.prop` (legacy <= 28), `/product/etc/build.prop` (legacy <= 30), then `extra_files`, then `overrides`. Paths are resolved *inside* the rootfs (absolute symlinks like `/vendor -> /real` stay in the root).
  Derived afterwards, as init does: `ro.product.{brand,device,manufacturer,model,name}` from `ro.product.<partition>.*` (order `product,odm,vendor,system_ext,system` or `ro.product.property_source_order`), `ro.build.product`, `ro.build.fingerprint`, `ro.product.cpu.abilist*`, `ro.vendor.api_level`, `persist.sys.usb.config`.
* `Policy` (replaces SELinux `property_service set`): first matching rule `(uid range, name prefixes, allow)`. Default: root and system (1000) anything; shell (2000) `debug. log. persist.debug. persist.log. service.adb. sys.powerctl`; other uids below 10000 `debug. log. sys. vendor. net. bluetooth. ril.`; apps (>= 10000) nothing. `Policy::allow_all()`, `Policy::root_and_system()`.
  Checks done like `HandlePropertySet`: legal name (`IsLegalPropertyName`), policy -> `PROP_ERROR_PERMISSION_DENIED` (`ctl.*`: `PROP_ERROR_HANDLE_CONTROL_MESSAGE`), type from `property_info` (`CheckType`: bool/int/uint/double/size/enum; empty always OK; `ServiceConfig::enforce_types`) -> `INVALID_VALUE`,
  value < 92 bytes unless `ro.`, `sys.powerctl=reboot,userspace` refused, non-init `selinux.restorecon_recursive` accepted and ignored, `ro.*` existing -> `PROP_ERROR_READ_ONLY_PROPERTY`. Values with NUL or invalid UTF-8 are refused (`INVALID_VALUE`/`INVALID_NAME`).
* Socket protocol (`PROP_MSG_SETPROP2 = 0x20001`): `u32 cmd, u32 len + name, u32 len + value`; reply `u32` code then close. Strings > 0xffff bytes: `PROP_ERROR_READ_DATA`. Legacy `PROP_MSG_SETPROP = 1`: `u32 cmd, char name[32], char value[92]`, no reply (the client waits for the close). Unknown command: `PROP_ERROR_INVALID_CMD`.

## CLI

```
rbprops init  --root ROOTFS --dev DIR [--extra FILE]... [--set k=v]... [--minimal] [--cmdline STR] [--bootconfig FILE]   # create from build props, print counts
rbprops get NAME | list    --dev DIR            # reader (list prints `[name]: [value]` like getprop)
rbprops set --dev DIR NAME VALUE | --socket PATH NAME VALUE   # direct write (no service may be running) or through the socket
rbprops serve --dev DIR --socket PATH [--system-socket PATH] [--persist-dir DIR] [--root ROOTFS ...init options]
rbprops create --dev DIR [--contexts FILE] [--apply SCRIPT] | apply --dev DIR SCRIPT      # scripted add/update/set lines
rbprops info-build CONTEXTS OUT | info-lookup PROPERTY_INFO NAME...
```
`init` on `android/rootfs` (host, no root needed): 306 properties (211 `ro.`, 3 long), 369 context areas, from 5 build.prop files.

## For the lead's init (rbinit)

1. mount a tmpfs on `/dev`, then `PropertyService::from_dirs(Path::new("/"), Path::new("/dev/__properties__"), &opts)` (root = the device root, so `/system/build.prop`, `/vendor/build.prop`, ... are found); run as root so the files are root-owned.
2. `svc.set_ctl_handler(..)` to start/stop services, `svc.on_property_change(..)` for triggers, `svc.load_persistent()` once `/data` is up (set `config.persist_dir = /data/property`), `svc.serve("/dev/socket/property_service", 0o666, None)` (+ `for_system` socket at 0660/gid 1000 if wanted).
3. Everything an init does itself: `svc.init_set("sys.boot_completed", "1")` etc. (not persisted, not policy checked).

## Validation

* **Real bionic, Android 16 image (ran, passes)**: `crates/rbprops/tests/bionic/run.sh` stages ~8 MB of `android/rootfs` (toolbox, `linker64`, runtime APEX, libs, build.prop files, `*_property_contexts`) into `target/bionic-stage`, runs `tests/bionic_vm.rs` in the VM
  (`RBVM_ADD=stage:/stage`). The test creates `/stage/dev/__properties__` with `PropertyService::from_dirs` from the real image (369 areas, 306 props), serves `/stage/dev/socket/property_service`, and runs the real `/system/bin/getprop` and `setprop`
  chrooted: single values (sdk 36, derived `ro.hardware`/`ro.serialno`/`ro.bootmode`), a 400-byte `ro.*` value (long), 91/92-byte edges, unicode with double spaces, empty value, default argument, **the complete `getprop` listing equals the library's store exactly**, `setprop` add/update/ro refused/over-long refused,
  an app uid (10123) denied and shell (2000) allowed only for `debug.*`, `persist.*` file written, `ctl.start` reaching the handler, and 60 `getprop` runs against a writer doing ~5000 updates between 5/60/91-byte values (no torn values).
* **Real AOSP code on the host**: `crates/rbprops/tests/cref/crosscheck.sh` (clang++, downloads the AOSP sources into `target/cref/`; the VM runs the root-only parts) compiles the unmodified bionic `prop_area.cpp`/`system_properties.cpp`/`contexts_serialized.cpp` and the AOSP property_info serializer/parser with small shims and checks:
  rbprops' `property_info` bytes are identical to AOSP's `BuildTrie`; 35 name lookups equal the AOSP parser; the same script of 120+ adds, long values and updates produces **byte-identical** area files (21 files) from bionic's writer and rbprops'; and bionic's reader prints identical output for both directories.
  Golden vectors (`tests/info.rs`) and `tests/cref/lookups.expected` come from that AOSP code.
* Rust tests (`cargo test -p rbprops`, 44 tests under the VM runner, plus 2 ignored host/VM-script tests): see `tests/` (area format with an independent byte-level reader, update protocol, writer/reader concurrency incl. a mutation check that removing the dirty-bit store makes the torn-read test fail, service rules and socket protocol, hostile clients, loader/boot parsers, fuzz of corrupt area files, `property_info` and text parsers, model-based random add/update).

## Not done / unverified

* `appcompat_override` areas (`ro.appcompat_override.*`), the legacy single-file and split layouts, `ProcessKernelDt` (device-tree `ro.boot.*`), `/data/local.prop`, debug-ramdisk props, init's protobuf `persistent_properties` file, the `AsyncRestorecon` thread, `ro.property_service.async_persist_writes`, subcontext (`vendor_init`) permission contexts.
* SELinux: replaced by `Policy` (no per-context MAC); `for_system` socket is available but `sys.powerctl` routing to it is the client's business.
* `ro.vendor.api_level` mapping for SDK >= 37 and `ParseInt/ParseDouble` corner cases of `CheckType` are written from memory of android-base, not from source (the image already carries `ro.vendor.api_level=202504`).
* Android's `libbase`/`liblog` consumers beyond `getprop`/`setprop` (zygote, ART, app_process reading properties) are not yet exercised by this crate's tests; they use the same bionic reader that `getprop` uses.
