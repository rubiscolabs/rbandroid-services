# rbandroid-services

Rubisco OS runs real Android apps. To do that it keeps the parts of Android that run apps (the ART runtime, the zygote,
`framework.jar`, the native daemons) and replaces the other half, `system_server`, with Rust services written for Rubisco.

This repository is that Rust half. It is the Android-compatibility layer used by `rbandroid-ng` (in the `rubisco-os`
repository), which runs Android 16 (QPR2, API 36.1) apps as ordinary windows on the Rubisco desktop and phones.

```
 app process (real ART + framework.jar)        unchanged Android code
        | binder
 rbserver  (this repo)                          replaces system_server: activities, windows, input, packages,
        |                                       notifications, permissions, keyboard, network, ...
 servicemanager, installd, zygote, audioserver  Rust or unchanged Android binaries, started by rbinit
```

Why: Rubisco owns app state, windows, input, notifications and packages itself (one Rubisco window per app, no Android
SystemUI, no patched framework).

## What is in the repo

Everything lives in `crates/` (one Cargo workspace, Rust edition 2024, nightly toolchain).

**Binder and tooling**
- `rbbinder`: the Linux binder protocol in pure Rust (parcels, binder objects, thread pool, death notices).
- `rbsm`: the service manager. `rbtap` records real binder conversations for comparison.
- `rbaidl`, `rbifaces`: an AIDL parser and Rust code generator, and the generated interfaces.
- `rbapk`: reads APKs (zip, binary XML, resources, signatures) without any Android code.
- `rbprops`: Android system properties.

**Wire formats (`rbabi-*`)**: hand-written Rust versions of the Android 16 parcelables (Intent, Bundle, window and
package types and so on), checked byte for byte against the Android sources.

**Service cores**: the logic of each Android service as plain Rust with no binder, threads or clock, so it can be tested
anywhere: `rbpm` (packages), `rbperm` (permissions, AppOps), `rbproc` and `rbbcast` (processes, broadcasts), `rbtask`
(activities and tasks), `rbwm` (windows and displays), `rbime` (keyboard), `rbnotify`, `rbpi` (pending intents, URI
grants), `rbinput`, `rbsf` (a SurfaceFlinger replacement), `rbnet`, `rbmisc` (many small services), and the hardware-facing
`rbaudio`, `rbgralloc`, `rbsensor`, `rbhaptics`, `rbautofill`, `rbwebview`.

**Binder faces (`rbsvc-*`)**: thin adapters that expose a core as the real Android binder service.

**The running system**
- `rbserver`: `system_server` as one process; wires every core and face together.
- `rbinit`: PID 1 of the Android environment; mounts, properties, starts the zygote and the daemons. Also `rbnative`, the rootless sandbox.
- `rbinstalld`: Android's `installd`.
- `rbwayland`: puts Android windows on a Wayland compositor. `rbshell` / `rbshell-api`: the bridge to the Rubisco shell.
- `rbdesk`, `rbfiles`, `rbvpn`, `rbbio-bridge`: desktop integration (clipboard, files, open-with, VPN, fingerprint).

## Build and test

Needs a nightly Rust toolchain.

```bash
cargo build
cargo test -p rbpm          # a service core: runs anywhere
```

Tests that open a real binder device cannot run directly on a Fedora laptop (SELinux). Cargo is configured to run test
binaries inside a throw-away, rootless KVM VM (`tools/vm/run.sh`), so `cargo test` works for them too if `/dev/kvm` is available.
To run crates that do not need binder without the VM, replace the runner:

```bash
cargo test --config 'target.x86_64-unknown-linux-gnu.runner="env"' -p rbwayland
```

Android's own files are not in this repository. They come from the official emulator image in `~/Android/Sdk` and from an
AOSP source checkout in `android/src`, both read-only references. See [docs/RUNNING.md](docs/RUNNING.md) to extract the
image and boot Android with these services.

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the pieces fit, the core/face pattern, startup order.
- [docs/RUNNING.md](docs/RUNNING.md): tests, the VM, the native sandbox, apps on your desktop, the "oracle" comparison against real Android.
- [docs/DEVICES.md](docs/DEVICES.md): phones (OnePlus 6T, Pixel 9a), cross-compiling, hardware features.
- [docs/GOOGLE.md](docs/GOOGLE.md): how Google Play services are supported.
- [docs/EXTENDING.md](docs/EXTENDING.md): adding a service, an interface or an Android version.
- [STATUS.md](STATUS.md): what works and what does not.
- `crates/*/README.md`: notes for individual crates.

The full development history (long design notes, per-feature logs) was removed from the tree; it is in git history and
in the owner's archive.
