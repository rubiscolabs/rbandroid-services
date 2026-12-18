# Running and testing

Everything here is rootless: no sudo, and nothing on the host is changed. Run commands from the repository root.
Work files go under `android/work/` and `.work/`, which are git-ignored.

## 1. What you need

- Linux with `/dev/kvm`, and a nightly Rust toolchain.
- The official Android 16 emulator image (`system-images;android-36.1;google_apis_playstore;x86_64`) installed in
  `~/Android/Sdk`. It is only read, never modified.
- An AOSP source checkout (branch `android16-qpr2-release`, sparse) in `android/src/`. It is the reference for wire formats
  and behavior and is not copied into the repository.

Extract the Android userland from the image once (about 40 seconds):

```bash
tools/android/extract.sh        # image -> android/rootfs (+ android/rootfs-meta)
tools/android/smoke.sh          # check that real bionic, ART and app_process run in the VM
```

`tools/android/extract.sh --keep-work` keeps the intermediate partition images. Deleting `android/work` and `android/rootfs*`
frees about 9 GB.

## 2. Unit tests and the test VM

Most crates are pure logic and test with plain `cargo test -p NAME`.

Tests that talk to a real binder driver must become binder's context manager, which SELinux on a stock Fedora laptop forbids.
So `.cargo/config.toml` sets `tools/vm/run.sh` as the test runner. It boots a throw-away KVM micro-VM with the host's own
kernel (about one second), runs the test binary as root with a private binderfs, and returns its output and exit code.

```bash
tools/vm/run.sh --shell                 # an interactive shell in the VM
tools/vm/run.sh PATH_TO_BINARY ARGS     # run any x86_64 program in it
tools/vm/run.sh --help                  # options: --add, --disk, --mount, --net, --timeout, ...
```

To skip the VM for crates that need no binder, override the runner:
`cargo test --config 'target.x86_64-unknown-linux-gnu.runner="env"' -p rbwayland`.

## 3. Booting Android with Rubisco services

`rbinit` brings up the real Android userland in numbered stages. Each stage adds one thing to the previous one:

```bash
tools/android/boot/run-stage.sh 1     # mounts, properties, linker config, logging
tools/android/boot/run-stage.sh 2     # + the real zygote
tools/android/boot/run-stage.sh 3     # + the service manager (rbsm) and rbserver
tools/android/boot/run-stage.sh 4     # + a test APK installed and its process forked by the zygote
tools/android/boot/run-stage.sh 5     # + the real services: Application.onCreate, services, broadcasts, providers
tools/android/boot/run-stage.sh 6     # + a real Activity: lifecycle, window, input, keyboard
tools/android/boot/run-stage.sh 7     # + real system apps from the image (Settings, ...)
tools/android/boot/run-stage.sh 8     # + a test suite app and third-party APKs through the whole stack
```

Useful options: `--fresh-data` (new `/data`), `--keep SECONDS` (leave it running), `--mem MB`. Set `RB_NET=1` to give the VM
network access. Stage 8 can also install your own APKs: `RB_EXT_APKS="/path/a.apk /path/b.apk"`, then
`-- --app PACKAGE` to launch one.

## 4. The native sandbox (no VM, uses your GPU)

The same stages can run directly on the host, in a rootless sandbox made of user, mount, PID, network and cgroup namespaces
and a private binderfs. Apps then use the host GPU and start much faster.

```bash
tools/host/run-native.sh --check                        # are the prerequisites there?
tools/host/run-native.sh --selftest                     # one-second sandbox test
RB_RUNNER=native tools/android/boot/run-stage.sh 6      # any stage, same arguments
RB_RUNNER=native RB_NATIVE_GPU=1 RB_NATIVE_DATA=1 tools/android/boot/run-stage.sh 7
```

Prerequisites: `newuidmap`/`newgidmap` with capabilities, at least 41,000 ids for your user in `/etc/subuid` and
`/etc/subgid`, overlayfs and binderfs in the kernel, a delegated cgroup (systemd gives one to your user session), access to
`/dev/dri/renderD128` and `/dev/dma_heap/system` for the GPU, and `pasta` for networking. On SELinux hosts,
`tools/host/selinux-binder.sh` installs the small policy module that lets the sandbox become binder's context manager.

The sandbox lives under `android/work/native-NAME/` and is removed when the run ends. Only one run at a time (a lock in
`.work/`). `tools/host/run-native.sh --clean NAME` cleans up after a run whose supervisor was killed.

The sandbox is the engine behind the phone runtime too: [DEVICES.md](DEVICES.md).

## 5. Android apps as windows on your desktop

```bash
tools/host/rbandroid-show.sh path/to/app.apk
tools/host/rbandroid-show.sh com.android.settings        # an app that is already installed
```

Every Android window appears as an ordinary Wayland window on your compositor, with pointer, touch, keyboard and scroll
forwarded to the app. Closing a window stops the app. Useful options: `--gfx vulkan|software`, `--audio null|off|wav:DIR`,
`--size WxH`, `--dpi N`, `--fresh` (wipe the persistent `/data`), `--no-net`, `--install-bundle DIR` (split-APK bundles). The header of
the script lists the rest. The sandbox sees nothing else of your session.

## 6. The oracle: comparing against real Android

The strongest check is to ask real Android the same question. `tools/oracle/` boots the official emulator image headless as a
reference device, runs the same probes on it and on this stack, and diffs the answers. A difference is, by default, our bug.

| Tool | Use |
|---|---|
| `ref-up.sh`, `ref-down.sh`, `ref-adb` | start and stop the reference emulator (private adb server on its own port) |
| `ref-suite.sh`, `ours-suite.sh`, `diff.py` | about 900 app probes on each side, and the diff |
| `ref-svc.sh`, `svc-diff.py` | service list and which binder calls we handle |
| `cts-run.sh MODULE CLASS... --target ref\|ours` | run Android CTS test classes on either side |
| `run-all.sh`, `report.py` | the whole pipeline, and a markdown/JSON report under `android/work/oracle/reports/` |

The emulator and the VM are heavy, so they take locks in `.work/` and never run at the same time. Expected differences are
listed in `tools/oracle/expected-diffs.txt`.

## 7. Generated data

- `tools/gen-aidl.sh` regenerates `crates/rbifaces/src/gen` from the AIDL sources ([EXTENDING.md](EXTENDING.md)).
- `tools/gen-roster.py` regenerates the list of service names rbserver registers.
- `tools/gen-appops.py` regenerates the AppOps table in `rbperm`.
- `crates/rbmisc/gen/gen_binder_tables.py` regenerates the method tables of `rbmisc`.
- `tools/android/aconfig.py` reads the image's release flags (`list`, `get FLAG`, `check`). In this image every flag is
  read-only, so the release value is the value.
