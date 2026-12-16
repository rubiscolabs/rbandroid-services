# rbandroid-services: shared context (read this first)

## Goal

Rubisco OS runs real Android apps today through Waydroid (a full LineageOS in an
LXC container, stock `system_server`, patched by hand). We are replacing the
**`system_server` half of Android** with Rubisco-owned services written in
**Rust**, and keeping everything else: ART, zygote, `framework.jar` (the app-side
framework), the native daemons (servicemanager, SurfaceFlinger, installd, audio...).

```
 app process (ART + framework.jar + HWUI)        <- unchanged, real Android code
        | binder
 rbserver (this project, Rust)                   <- replaces system_server / services.jar
   activity+task manager, window manager, input, package manager,
   notifications, input method, permissions, ...
        | binder / sockets
 SurfaceFlinger, installd, zygote (/dev/socket/zygote), servicemanager   <- unchanged
```

Why: we want to own app lifecycle/state, windows, input, notifications and
packages (a window per app in the Rubisco shell, no Android SystemUI, no
patch-the-framework hacks, per-app freeze, direct notification/IME/insets).

Target: **Android 16 QPR2 (API 36.1)**. Test image (official, from Google's
emulator SDK, already on this machine, READ-ONLY, never modify it):
`~/Android/Sdk/system-images/android-36.1/google_apis_playstore/x86_64/`
(`system.img`, `vendor.img`, `ramdisk.img`, ~2.4 GB). Its userland (ART APEX,
zygote, `framework.jar`, native daemons, system apps) runs on the x86_64 dev
laptop in the rootless VM rig on the host kernel. The production device is the
OnePlus 6T (arm64) on the same Android version. Keep everything
version-specific in modules named after the Android version (`android16`) so a
later port is a diff of those. (An Android 13 Waydroid image was downloaded
first and then dropped; ignore anything that says Android 13.)

## Layout

```
Cargo.toml               workspace (members = crates/*)
crates/rbbinder          pure-Rust binder client/server: Parcel, SpIBinder, looper, death, binderfs
crates/rbaidl            AIDL parser + Rust codegen                  (agent: aidl)
crates/rbapk             ZIP/APK, binary XML (AXML), resources.arsc, signatures (agent: apk)
crates/rbabi             hand-written Parcelable layouts of framework classes (agents: abi-*)
crates/rbsm              servicemanager in Rust                       (lead)
crates/rbserver          the system_server replacement                (lead)
tools/                   scripts; tools/vm = rootless KVM microVM rig (agent: vm)
android/                 downloaded Android image, extracted rootfs   (git-ignored)
docs/                    notes and specs; docs/abi/android13/*.md = wire-format specs
```

## Conventions

- Rust edition 2024, nightly toolchain (`cargo 1.101-nightly`). Workspace deps:
  `libc`; add other crates from crates.io only when really worth it (`zip`,
  `flate2`, `sha2`, `rsa`/`x509-parser`... fine for rbapk).
- `unsafe` only at the kernel/FFI boundary, with a `// SAFETY:` comment.
- Everything has tests. Wire formats are tested with golden byte vectors, written
  from the AOSP source (cite file + line in a comment).
- Don't touch files outside your own crate/dir (list in your brief) except to
  read. If the shared API needs a change, say so in your report instead.
- Never run `git` commands (the folder is not a repo, and the user commits for
  themself). Never touch the OnePlus phone, the network configuration, or
  anything under `/home/ericapostal/Documents/development/projects/rubisco/rubisco-os`
  (read-only for you, if you need it at all). No sudo.
- Build only your own crate (`cargo build -p NAME`, `cargo test -p NAME`) so
  other people's half-written crates don't block you.

## The host's SELinux blocks binder tests on the laptop

Fedora is SELinux-enforcing; `unconfined_t` is not allowed to become binder's
context manager (`ioctl BINDER_SET_CONTEXT_MGR_EXT` -> EACCES), so tests that
use a real binder context cannot run directly on the laptop. `tools/vm` is the
answer: a rootless KVM microVM (host kernel `/boot/vmlinuz-$(uname -r)`, which
has the Rust binder driver built in, no SELinux policy loaded in the guest) that
runs a binary and reports its output and exit code. Tests that don't open a
binder device run anywhere (`cargo test` in the sandbox works for them).
`tools/binderfs-run.sh` is the (now superseded for binder tests) user-namespace
sandbox with a private binderfs.

## AOSP source (the spec)

The wire formats are defined by Android's Java/AIDL/C++ source. A read-only
sparse checkout of branch `android16-qpr2-release` (Android 16 QPR2, the same
version as the test image) is at:

    android/src/frameworks_base     (core/ services/ cmds/ libs/androidfw libs/hwui libs/WindowManager packages/SettingsProvider apex/)
    android/src/frameworks_native   (libs/binder libs/gui libs/input libs/ui services/inputflinger services/surfaceflinger cmds/servicemanager include)
    android/src/system_core         (libcutils libutils init rootdir)

(The checkout may still be running when you start: look for `ALLDONE` is not
available to you, so just check `ls android/src/*/`; a file you need that is
missing can be fetched singly:
`curl -s 'https://android.googlesource.com/platform/frameworks/base/+/refs/heads/android16-qpr2-release/<path>?format=TEXT' | base64 -d`.)
Don't modify it, don't run git in the project. It is reference material: never
copy large source into the project (quote the few lines needed in comments, with
the path and what they establish).

The real Android 16 binaries (framework.jar, ART, zygote, system apps) are in
the SDK image named above; the worker that owns the Android rootfs extracts or
mounts it (to `android/rootfs`, git-ignored).

## Existing API you can rely on (crate rbbinder)

- `Parcel`: `write_i32/u32/i64/f32/f64/bool`, `write_str16(&str)`,
  `write_string16(Option<&str>)` (null = -1), `write_byte_array`,
  `write_i32_array`, `write_string_array`, `write_strong_binder`,
  `write_file_descriptor`, `begin_parcelable()/end_parcelable(start)` (AIDL
  length-prefixed parcelables), `write_interface_token`, and the `read_*`
  counterparts (`PResult<T> = Result<T, StatusT>`), `read_parcelable_end()`,
  `enforce_interface`.
- `Status` (exception/transport) with `write_header(reply)`, `Status::write_ok`,
  `Status::read_header(reply)`.
- `Remotable` (a local service: `descriptor()`, `on_transact(code, data, reply,
  flags) -> StatusT`), `SpIBinder::{Local,Remote}`, `FnService`.
- `ProcessState::open(path, max_threads)`, `.context_manager()`,
  `.become_context_manager(obj)`, `.start_thread_pool()`, `.join_thread_pool()`.
- `calling_uid()/calling_pid()`.
