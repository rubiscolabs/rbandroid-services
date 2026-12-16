# tools/host/run-native.sh: the Android stages on THIS host, no VM

`tools/android/boot/run-stage.sh N` runs `rbinit` as pid 1 of the real Android 16 userland (rbservicemanager, rbserver, zygote, apps).
By default that happens in the rootless KVM rig (`docs/VM.md`). With `RB_RUNNER=native` the **same rbinit command line** runs in a private,
unprivileged sandbox on the bare-metal host instead, so the apps can use the host GPU and are much faster to start:

```
RB_RUNNER=native tools/android/boot/run-stage.sh 6                       # any stage 1..8, same arguments as the VM runner
RB_RUNNER=native RB_NATIVE_GPU=1 RB_NATIVE_DATA=1 tools/android/boot/run-stage.sh 7 -- --stage7-secs 30
tools/host/run-native.sh --check                                          # are the host prerequisites there?
tools/host/run-native.sh --selftest                                       # 1 s sandbox: id map, setuid(10098), binderfs, Android root, cleanup
tools/host/run-native.sh --gpu --net pasta --timeout 60 /usr/bin/bash -c 'ls /dev/dri; id'   # any program, like tools/vm/run.sh
```

No root, no sudo, no host change: user + mount + pid + ipc + uts + net + cgroup namespaces, `newuidmap`/`newgidmap`, overlayfs, a private
binderfs. Everything the sandbox writes is under `android/work/native-<name>/` and is deleted when the run ends.
The VM runner stays the default (deterministic, same kernel/feature set for CI); nothing in `tools/vm` changed.

## Prerequisites (all present on this machine; `run-native.sh --check` verifies them)

| need | here |
|---|---|
| `newuidmap`/`newgidmap` with file caps (or setuid) | `/usr/bin/newuidmap cap_setuid=ep`, `newgidmap cap_setgid=ep` |
| `/etc/subuid` and `/etc/subgid` with at least 41000 ids (the `android` map; 65535 for `--idmap compact`) | `ericapostal:524288:65536` |
| `user.max_user_namespaces` > 0, overlayfs, binderfs in the kernel | 125122; both built in/module |
| the extracted `android/rootfs` (`tools/android/extract.sh`) | yes (`android/rootfs/rootdir` + partitions) |
| the SELinux module of `tools/host/selinux-binder.sh` (binder `set_context_mgr` for `unconfined_t`) | installed (the VM-less `verify` passes) |
| a delegated cgroup (systemd gives the user's scope to the user) | yes: `mkdir` in our own cgroup works; `cgroup.kill` is used |
| for `--gpu`: access to `/dev/dri/renderD128` (0666) and `/dev/dma_heap/system` (0660 `video`) | user is in `video`/`render` |
| for `--net pasta`: `pasta` (passt) | `/usr/bin/pasta` |

## What the sandbox is (crates/rbinit/src/bin/rbnative.rs)

`run-native.sh` takes the flock `.work/native.lock` (one run at a time), removes a stale run dir of the same name and runs `rbnative`:

1. **User namespace with a multi-id map**, made by `newuidmap`/`newgidmap` from outside: inside `0` = you; inside `1..29999`, `50000..59999`,
   `99000..99999` = consecutive ids of your subuid/subgid range (everything Android uses: system 1000, shell 2000, apps 10000+, cache gids 20000+,
   shared gids 50000+, isolated 99000+; 41000 of the 65536 ids). So `setuid(10098)`, `setgroups(...)`, `chown system` are real; ids Android never
   uses (e.g. 65534) are unmapped. Host files owned by others show as `nobody`.
2. **Namespaces** mount, pid (the program is pid 1; rbinit's own `unshare(NEWPID)` is skipped when `RBNATIVE=1`), ipc, uts, **net (loopback only,
   `lo` brought up)**, cgroup. **Containment**: the sandbox's cgroup is a child of the supervisor's cgroup (`rbnative-<name>`), the supervisor
   enforces `--timeout` with `cgroup.kill`, handles SIGINT/SIGTERM the same way, every process arms `PDEATHSIG`, so `kill -9` of the supervisor
   also ends the whole sandbox (tested: stubborn children that ignore signals, a `setsid` child, a subuid-owned mode-000 directory).
3. **The "VM-like" root** (the same layout `run.sh` gives the guest, so run-stage's arguments are unchanged): `/usr` of the host read-only (+ merged-usr
   symlinks), `/dev` (tmpfs + the host nodes bound in: null zero full random urandom tty fuse; + `dri/renderD128` `dma_heap/system` with `--gpu`),
   devpts, fresh `/proc` and `/sys` mounts, `/tmp`, `/run`, `/out`, the program and each `--add HOST[:GUEST][:rw]` at their guest path (regular files are
   *reflink-copied* first: cargo replaces `target/debug/*` while a run is going and a bind mount of a replaced file reads `(deleted)`), then
   `mount --move` over `/` + chroot (not `pivot_root`: rbinit's Android namespace holder `setns`es to the namespace's root mount).
4. **The Android root** `/mnt/data` (what the VM's `android-root.ext4` was): overlayfs over `android/rootfs/rootdir` (writable upper = the run dir), with
   `system system_ext product vendor` as overlays over the shared extracted tree (they are written to: ashmem/native shim, `mapper.rubisco.so`, the VINTF
   fragment, the Mesa vendor overlay: the shared tree is never modified) and `apex system_dlkm` as read-only binds. `/mnt/data2` = `/data`.
5. Closes every fd above 2 before `exec` (the zygote aborts at its first fork on an unknown fd: `Not allowlisted (3): .../native.lock`), then execs rbinit.

On exit the supervisor kills the cgroup, waits until it is empty, and a **janitor re-enters the user namespace** (`setns` as its owner) to delete the run
directory and the cgroup: files created by apps are owned by subuids and cannot be removed from outside. `run-native.sh --clean NAME` does the same
for a run whose supervisor was SIGKILLed. Exit code = the program's; 124 timeout, 125 rig failure, 143 interrupted.

## rbinit changes (gated on `RBNATIVE=1` / `RB_GPU` / `--native-shim`, i.e. inert in the VM; the one ungated change: `rbgralloc-sm` starts the HAL with `--uid/--gid`)

* `enter_namespaces`: no `unshare(NEWPID)`+fork (the sandbox is already the pid namespace).
* `/dev` nodes: `mknod` is impossible in a user namespace; the host nodes are bind-mounted (`kmsg console hwrng tun` -> `/dev/null`), `ptmx` is a symlink to
  `pts/ptmx`, `--gpu` binds `dri/renderD128` and `dma_heap/system` into the Android `/dev` (env `RB_GPU=1`).
* `/sys/kernel/tracing/trace_marker`: tracefs cannot be mounted in a user namespace; a tmpfs over `/sys/kernel/tracing` with `/dev/null` bound as `trace_marker`
  (so libcutils' atrace has a sink; the fd then reads as `/dev/null`, which the zygote's fd allowlist accepts).
* `libnative_shim.so` (`tools/android/native-shim`, `rbinit boot --native-shim`, LD_PRELOADed into the zygote after the ashmem shim): see below.
* `Spec::keep_groups` (`RB_GPU` only): the service manager is spawned without `setgroups`, see "GPU".
* `RB_RC_DEBUG=1` prints every failed init.rc command (new diagnostics, any runner).

## Kernel features/restrictions hit, and what was done

| # | restriction in the unprivileged sandbox | effect | handling |
|---|---|---|---|
| 1 | `mknod` forbidden | no `/dev` nodes | bind the host's nodes (above) |
| 2 | **`setpriority(-N)`, `sched_setscheduler(FIFO/RR)` need CAP_SYS_NICE / RLIMIT_NICE/RTPRIO checked in the INITIAL namespace** (hard limits are 0 here; `setrlimit nice 40 40` of init.rc cannot raise them) | `android.os.Process.setThreadPriority` throws `SecurityException: Cannot set priority to -2` in `HandlerThread.run`: **every app with a prioritised HandlerThread (SharedPreferences' queued-work-looper, GMS...) crashed at start** | `libnative_shim.so` (preloaded): the three calls report success when the kernel says EACCES/EPERM (priority simply stays). Optional real fix with root: `tools/host/native-limits.sh install` (see below) |
| 3 | cgroup **v1** (`cpu`, `cpuset`, `blkio`) cannot be mounted | `/dev/cpuctl /dev/cpuset /dev/blkio` stay plain tmpfs dirs (`cpuset` v1 is also missing in the VM kernel); 100+ more init.rc chown/chmod/copy of their `tasks` files fail (harmless, listed with `RB_RC_DEBUG=1`) | none needed: libprocessgroup logs and goes on |
| 4 | cgroup **v2** | works: needs the cgroup namespace (`unshare(NEWCGROUP)` after moving into the delegated child cgroup) | `/sys/fs/cgroup` = our `rbnative-<name>` cgroup, rbinit creates `apps` and `system`, libprocessgroup creates `apps/uid_N/pid_M`; no controllers are enabled in a delegated leaf (`Activation of cgroup controller +memory failed`, same line as in the VM) |
| 5 | tracefs, configfs, bpf, pstore, fusectl mounts denied | init.rc `mount` lines fail | ignored (VM: configfs/bpf worked, nothing uses them) |
| 6 | `/proc/sys/*` writes (`kernel.*`, `vm.mmap_min_addr`, `net.core.*`) denied | init.rc `write` lines fail | ignored; reads are fine |
| 7 | `proc`/`sysfs` can be mounted only with an owned pid/net namespace and a fully visible proc/sys in the current mount ns | `mount proc` EPERM if the order is wrong | the sandbox mounts `/proc` and `/sys` once in the VM-like root before anything is covered; rbinit's later mounts under `/aroot` then pass |
| 8 | host `video` group (owner of `/dev/dma_heap/system`, mode 0660) cannot be mapped (not in subgid) | any process that calls `setgroups` (incl. `Command::uid` as root, `svc::spawn`) loses access: EACCES | see GPU |
| 9 | files owned by subuids cannot be deleted/chmod'ed by you from outside | run dirs, `/data` | janitor in the user namespace (`rbnative --clean`) |
| 10 | `userfaultfd` `UFFDIO_MOVE` probe answers `Permission denied` (VM: `Invalid argument`) | ART logs `MOVE ioctl seems unsupported` (it already did in the VM) and keeps its fallback | none |
| 11 | no ashmem driver, no SELinux, no tracefs | same as the VM | the ashmem shim (other worker) is installed through the overlay; `/sys/fs/selinux` is empty in the new sysfs, libselinux sees "no SELinux" |
| 12 | hidepid/`/proc/sys/vm` knobs, `sysctl` | not needed | - |

seccomp (the zygote's app filter), `capset`, `prctl`, `setresuid`, the per-app `unshare(NEWNS)` + mounts (storage namespaces), `setns`, memfd/ashmem,
binder (private binderfs mounted by rbinit), `unshare` by the zygote, `dex2oat64` and `chown` of app data all work unchanged inside the user namespace.

## GPU (`--gpu` / `RB_NATIVE_GPU=1`)

`/dev/dri/renderD128` and `/dev/dma_heap/system` are bound into the sandbox and again into the Android `/dev`. `/sys` is a real sysfs mount (libdrm/Mesa read
`/sys/dev/char/226:128/device/{vendor,device,...}`; verified: the AMD render node `0x1002` opens, `DMA_HEAP_IOCTL_ALLOC` returns a dma-buf).
Access rules (verified with `tools/host/gpu-probe.py` (`run-native.sh --gpu --add tools/host/gpu-probe.py:/p.py /usr/bin/python3 -I -u /p.py`): root, uid 1000 keeping groups, uid 1000 after `setgroups([])`):

* the render node is 0666: every Android uid can open it;
* `/dev/dma_heap/system` is `root:video 0660`: usable by any process of the sandbox **that never called `setgroups`** (the kernel keeps the host's supplementary
  group; `id` shows it as 65534). After `setgroups` (what `Command::uid`, `svc::spawn` and the zygote's app forks do) it is EACCES. Hence: rbinit spawns the
  service manager with `keep_groups` under `--gpu`, and `rbgralloc-sm` now starts the allocator HAL with its own `--uid 1000 --gid 1000` (plain `setuid`, groups
  kept) instead of `Command::uid(1000)`. The stage-5 log then says `rbgralloc-hal: ... backing auto(dma-heap, memfd fallback)` (VM: `auto(memfd)`).
  Android *apps* cannot open the heap (and should not: they receive dma-bufs from the allocator).

## Networking (`--net none|pasta`, `RB_NET=1`)

Default `none`: loopback only. `--net pasta` (what `RB_NET=1` selects under `RB_RUNNER=native`) starts `pasta` attached to the sandbox's own net namespace
(`pasta -f --no-netns-quit -I eth0 -a 10.0.2.15 -n 24 -g 10.0.2.2 --dns-forward 10.0.2.3 ... PID`): a tap `eth0` appears *inside* the namespace with the
**slirp layout** `rbinit boot --net` already configures (10.0.2.15/24, gw 10.0.2.2, dns 10.0.2.3 forwarded to the host's first nameserver, systemd-resolved
included). pasta only opens sockets as your user: no host link, route, address, iptables or namespace is created or changed. Verified with
`tools/host/run-native.sh --net pasta target/debug/rbnetcheck`: DNS for `connectivitycheck.gstatic.com`/`f-droid.org` and `generate_204 -> Valid`.
Coordinate with the networking worker through `STATUS.md`; `RB_PASTA_DEBUG=1` runs pasta with `-d`.

## Data (`/data`)

* default: `android/work/native-<name>/data`, deleted on exit => every run is a **first boot** (the 126-package scan of rbserver's debug build takes ~158 s in the
  VM and natively: it is CPU bound, not I/O or kernel bound);
* `RB_NATIVE_DATA=1`: `tools/android/boot/work/native-data<stage>` (like the VM's `data5.ext4`), persists and is updated in place; `--fresh-data` wipes it
  (through the janitor);
* `RB_NATIVE_DATA=copy`: a private **reflink copy** of that warm directory per run (`--data-template`, made inside the user namespace, deleted on exit): warm and
  deterministic.

## What still needs root (optional, nothing is required)

* **Real priorities** (instead of the shim's no-ops): `sudo tools/host/native-limits.sh install` writes `/etc/security/limits.d/90-rubisco-native.conf`
  (`nice -20`, `rtprio 20` for your user; log in again). The shim then steps aside. Not run. (This machine has `@gamemode nice -10`: joining the group would also
  allow `setpriority(-8)`.)
* **Memory ceiling**: the sandbox is unlimited by default. To cap it without root: `systemd-run --user --scope -p MemoryMax=8G -p Delegate=yes tools/host/run-native.sh ...`
  (the supervisor only needs the cgroup it runs in to be delegated; **untested here** because it talks to the user manager over D-Bus).
* nothing else: binder (SELinux module) was already installed by `tools/host/selinux-binder.sh`.

## Numbers (this machine, 16 cores; other agents' VMs and builds ran at the same time, so read them as "within noise")

| | native (`RB_RUNNER=native`, warm `/data`) | VM (same tree, warm disk) |
|---|---|---|
| stage 1 `rbinit done` (environment) | 0.5 s (0.21 s) | 0.6 s (0.26-0.30 s) |
| stage 2 `rbinit done` (zygote handshake) | 1.0 s (own wall 1.8 s) | 1.5 s |
| stage 5R: `SYSTEM READY` / `rbinit done` | 1.9 s / 3.8 s (own wall 4.8-7.9 s) | 2.4 s / 4.7 s |
| stage 6: `rbinit done`; process fork -> `onWindowFocusChanged` | 11.6 s; 0.49 s | 12.5 s; 0.46 s |
| stage 7 (`--stage7-secs 30`, all 11 apps) | 7/11 Activity resumed (6/11 with the first shim) in 185 s | 8/11 in 120 s |
| stage 8 warm | 15 failed checks: 14 = permission controller (known open issue), 1 = launch counter of a persistent `/data` | (not completed: its run aborted on `Failed to mount /mnt/user/0 to /storage` in the VM) |
| cold first boot (126-package scan, debug rbserver) | 155-160 s | 160 s |

Reading: the boot/launch path is CPU bound (unoptimised rbserver, ART), not virtualisation bound, so wall times are close; native removes the ~1 s VM boot,
the copy of ~700 MB of binaries into the initramfs and 4 GB of guest RAM, and allows the host GPU. Frame times were not measured (the test apps draw once and
the GPU path is the Mesa worker's: `run-stage.sh ... -- --gfx vulkan --vendor-overlay ...` with `RB_NATIVE_ADD` boots in the sandbox, but see "Open").

## Show: Android apps as windows on YOUR desktop (opt-in, `tools/host/rbandroid-show.sh`, 2026-12-15)

```
tools/host/rbandroid-show.sh android/apks/F-Droid.apk            # install once (persistent /data), launch, one Wayland window per Android task
tools/host/rbandroid-show.sh com.android.settings                # an installed package
tools/host/rbandroid-show.sh --gfx vulkan android/apks/F-Droid.apk   # host GPU through our Mesa radv + ANGLE (see "GPU"); optimised (release) binaries by default
tools/host/rbandroid-show.sh --dpi 192 --size 480x800 --confirm prompt com.android.settings   # density per logical pixel, first window size, install confirmation (see below)
tools/host/rbandroid-show.sh --send "launch com.android.deskclock"   # in another terminal: start one more app in the running sandbox
```

Run it from a terminal of the Wayland session you want the windows on (`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`, or `--sock PATH`). **Ctrl-C ends everything**: the script
SIGTERMs the sandbox (rbnative kills its cgroup: every Android process, pasta, the HAL), waits, runs the janitor (`run-native.sh --clean`) and removes the run dir.
Not started by anything else: nothing runs unless you start it; it never touches D-Bus, X11 or your session beyond one Wayland connection.

* How: `run-stage.sh 9` (new stage: real services, `RB_EXT_APKS` installed when their package is not there yet, `--app PKG` launched, then it runs until killed and
  executes lines appended to `/out/cmd`: `launch PKG[/Class]`, `stop PKG`, `install /rbs/ext/X.apk`) with `rbserver --wayland`. `rbnative --wayland SOCK` connects to your
  compositor AS YOU (the sandbox's uid 1000 could not connect to a 0755 socket, and its path does not exist inside) and hands the **connected fd** to rbinit (`RB_WAYLAND_FD`,
  close-on-exec for everything except the rbserver spawn: the zygote aborts on unknown fds), which gives it to rbserver as `WAYLAND_SOCKET`. A lost compositor connection ends the
  windows (an inherited fd cannot reconnect); restart the script.
* Windows: one `xdg_toplevel` per Android task (app id `android.<package>`, title = the activity), first size `--size` (default 420x760 logical), any size you resize it to
  becomes the task bounds and the Android display (dialogs are laid out against the display); density and size model: "Size, scale and density" below. If the compositor offers `xdg-decoration` it is asked for server-side title bars (KDE, wlroots; GNOME/mutter
  always answers client-side, so there is NO title bar there: move with Super+drag, close with Alt+F4 / Super+Q). **Closing a window force-stops its app.**
* Input (crates/rbwayland `input.rs`, rbserver `waylandglue.rs`; only when rbserver gets a compositor, never on the phone, whose shell sends input through rbinput's socket):
  `wl_pointer` (motion, buttons -> primary/secondary/tertiary/back/forward, wheel `axis_value120` and continuous `axis` -> `AXIS_VSCROLL/HSCROLL` per `frame`), `wl_touch` (multi-touch,
  slots -> pointer ids, `frame`/`cancel`), `wl_keyboard` (evdev codes -> `AKEYCODE_*` by `rbinput::keymap`, Esc = Back, modifier state tracked from the key events, focus loss releases
  keys; the window that gets the keyboard focus is moved to the front, because all windows share the display origin and the dispatcher routes to the top one) and `zwp_text_input_v3`
  (the compositor's input method: committed text is typed as key events on a US layout; non-ASCII text is dropped: needs an Android input method). All layers of a window are
  subsurfaces with an EMPTY input region so every pointer / touch coordinate arrives on the toplevel in window coordinates.
* Network: `--net pasta` by default (`--no-net` to turn it off): the repo update of F-Droid works.
* Data: `android/work/show/native-data5` persists (first run ~3 min package scan, later ~30-60 s); `--fresh` wipes it; `RB_SHOW_WORK=DIR` gives a second, separate setup.

### Tested against a PRIVATE headless compositor only

`android/work/wltools/` (not in git): `sway` 1.11 + `grim` + `wlroots0.19` + `wtype` + `wlrctl` unpacked from the Fedora rpms (`dnf download`, `rpm2cpio`, no root), `run-sway.sh` runs it in its own
user+mount namespace with `WLR_BACKENDS=headless` (the long project path is bound to `/mnt` so the socket path fits `sockaddr_un`), `in-ns.sh CMD` runs grim/swaymsg in the same
namespace. `rbwl-inject` (crates/rbwayland, test tool) keeps a virtual pointer + keyboard on that seat (a headless sway has no input device, so no `wl_seat` capabilities
without it) and takes `move X Y`, `click`, `scroll`, `key CODE`, `type TEXT` from a fifo. Evidence (software gfx): F-Droid and Settings windows, a click on "Network & internet"
opened that page (`android/work/show/evidence-settings-click.png`), Esc went back, typed keys arrived (`input: notify_key` lines), two apps = two toplevels.

## Size, scale and density of the desktop windows (2026-12-15)

The first version laid the display out at 1080x1920 @280 dpi and made the window 540x960 logical: 1 dp = 1.75 logical pixels, so every app looked 1.75x
too large ("insanely large"), and the activity-task service kept telling apps the phone default (1080x2340 @420, 411 dp) at launch, whatever the window was.

**Model** (`rbandroid-show.sh --size WxH --dpi N`, `--display WxH@N` = both):
* the **Android display is the focused window** (dialogs, menus and popups are laid out against the display, rbwm's task bounds are the window);
* its size in Android pixels is `logical size x output scale`, its density is `--dpi x output scale` with **`--dpi` = Android dpi per LOGICAL pixel, default 160**: 1 dp = 1 logical pixel, so
  an app looks like it does on a phone of the same dp width and controls are as large as the rest of your desktop (48 dp button = 48 logical pixels). Output scale 2 (or 1.25 / 1.5 with
  `wp_fractional_scale`) multiplies the density: the SAME dp size with more pixels, sharp. Default first window `--size 420x760` logical = 420 x 760 dp. (The Android emulator emulates a
  physical phone: fixed 420 dpi and a skin; Waydroid has a fixed `lcd_density` property and the compositor scales the picture: neither follows the output scale like this.)
* scale announcements: `wp_fractional_scale_v1.preferred_scale` and `wl_surface.preferred_buffer_scale`; the fractional value is used while `ceil(frac) == integer` (mutter, KWin), else the
  integer one (wlroots/sway announce a change ONLY as `preferred_buffer_scale`, the fractional object keeps the old value; `presenter::effective_scale`, unit-tested). The output's integer scale is
  already used for the apps' first configuration (`output_changed`), before any window exists.
* a configure becomes (`waylandglue::apply_size`): rbwm task bounds + display size (window frames, insets, relayout configuration) **and** `TaskService::set_display_layout(display px, dpi, [(task,
  bounds)])`: ONE consistent configuration change per task (bounds, `screenWidthDp`, `smallestScreenWidthDp`, `densityDpi`, orientation all new). An activity that declares the changes gets
  `onConfigurationChanged`, one that does not is relaunched (Android's own rule: `rbtask::config_action`). While you drag an edge (`xdg_toplevel` state `resizing`) nothing is applied, the configure
  that ends the drag is (one relaunch, not one per pixel). Fixed on the way: `TaskServiceConfig`'s default configuration (the phone's) is replaced by the display's at start (`system.rs`) and `resize_task`
  takes the display's density (a task's own stale 160 made dp = px after a scale change).
* Verified with the RbProbe app (`tools/android/boot/probe-apk`, logs `RBPROBE ...`) on the private sway: start `420x760dp @160, window 0 0 420 760`; resize to 640x420 logical -> `configChanged
  screenWidthDp=640 screenHeightDp=420 ... orientation=landscape`; output scale 2 -> `840x1520 px @320 dpi = 420x760 dp` (`android/work/show/evidence/hidpi-scale2-sharp.png`); F-Droid at 420 dp is its phone
  layout (`fdroid-details-parked-420dp.png`; `before-wide-layout-at-wrong-config.png` is what the wrong launch configuration did: Compose took a tablet size class).

## Windows, popups and where a click lands (2026-12-15)

Every Android window (an app window, a dialog, a `PopupWindow`, a menu, the IME) is a rbwm window with a **frame in display space**; the Wayland toplevel is the TASK, each buffer layer of the task is a
subsurface at its offset in the window (`rbwayland::presenter::update_sub`, parent origin 0,0 = the task); the pointer position is window-local logical pixels x scale = display pixels
(`WaylandLink::input`), and the dispatcher maps display -> window space per window with the window's own frame (`inputglue::window_info`: `x - frame.left, y - frame.top`, the same space the views use;
a shadow margin ("surface inset") is NOT part of it, as in SurfaceFlinger's `fillInputInfo`). Windows that are not the top one: the pointer entering / pressing a toplevel raises its task first.

**The bug** ("clicks at the wrong spot on popups"): rbsvc-window gave the app ONE layer per window and set the window position on it; the app's BLASTBufferQueue sets a destination frame (0, 0, w, h) on
that same layer and SurfaceFlinger ignores `setPosition` of a layer with a destination frame (`RequestedLayerState::getTransform`), so every popup / dialog / menu was DRAWN at the display origin
while its input region was where the window manager had put it. **Fix** (`sfglue.rs::create_layer`): like `WindowState` / `WindowStateAnimator.createSurfaceLocked`, a window is a CONTAINER layer
(position, crop, z, visibility) with the buffer layer the app draws into as its child. Evidence: `android/work/show/evidence/popup-menu-anchored.png` (menu above the MENU button, was at the top left),
`dialog-centered.png`, `spinner-dropdown.png`; **`tools/host/sway-test.sh popups NAME`** (RbProbe: menu item 3, dialog OK, popup button 1, spinner item 3 each clicked with `rbwl-inject` on the private sway; the app
logs which one it received): 4/4 hit. Two windows side by side: a click on the one that is NOT the top Android window reaches it (F-Droid's Search tab).

## Frame pacing and performance (2026-12-15)

Measured first (`RB_WLSTATS=1` prints frame-commit percentiles every 2 s, `RB_WL_TRACE=1` a line per pacing / commit / event; `tools/host/perf-show.py` samples the sandbox's cgroup; wheel scroll of F-Droid's
Discover list with `rbwl-inject scrolls 1 250 16` on the private sway, Vulkan, release binaries):

| | before | after |
|---|---|---|
| frame commits while scrolling | 14.5 - 20 /s | **60.5 /s** |
| gap between frame commits p50 / p95 / p99 / max | 50.4 / 51 / 52 / 468 ms (every gap in the ">33 ms" bin) | **16.7 / 16.8 / 17.1 / 17.4 ms** |
| sandbox CPU while scrolling (of one core) | 20.6 % (app UI thread 12.8 %) | 39.9 % (app UI 24 %, RenderThread 6.6 %, rbserver 2.3 %): 3-4x the frames |
| sandbox CPU, idle (10 processes) | 2.0 % | **0.5 %** |
| wakeups per second, idle | ~900 (rbinput 480, reaper 197, `socket_writer_q` 197 per Java process) | **90** |
| resident memory (F-Droid, 10 processes) | 686 MB | 686 - 694 MB (a Settings + GMS/vending sandbox: 2.1 - 2.4 GB, the image's own Google services) |
| Settings list scroll | - | 60.5 /s, p50 / p95 / p99 16.7 / 16.7 / 16.7 ms |

Causes found (the first four are the 20 fps):
1. **The compositor never answered the pacing frame callback** (wlroots / sway: undamaged commit; also no presentation feedback, it sends `discarded`), so rbsf's vsync ran on `Config::fallback_vsync` = **50 ms**.
   `presenter::tick_delay`: callbacks of our pacing chain arrive -> they pace (timer = 1.5 periods safety net); every window `suspended` (xdg-toplevel v6) -> the idle fallback; otherwise **the timer is the vsync**, on a
   fixed grid of one period (no drift), locked to the compositor's last presentation timestamp (`anchor + k x period`) when it gives one. The empty probe commit per frame (protocol traffic) is sent every 30th
   tick only when callbacks do not come. Only OUR pacing callbacks count as "the compositor paces" (mutter may answer those of real commits and sit on the rest).
2. The loop slept in `poll(2)` whole **milliseconds** (a 16.7 ms deadline became 17 ms): `ppoll` with a timespec.
3. The period was re-estimated from the tick spacing, so one stall made the app run slow for good (24 ms): the period comes only from `wl_output` refresh / presentation `refresh` (nominal 16.67 ms).
4. Release binaries: the stage scripts default to debug (rbserver 7.7 % vs 2.3 % CPU for the same 60 fps); `rbandroid-show.sh` now defaults to `RB_PROFILE=release` (`debug` to get the old ones; `run-native.sh`
   uses the matching `rbnative`).
5. Idle wakeups: `rbinput` polled its channels every 2 ms (`ppoll` on an eventfd, the channel fds and `Dispatcher::next_wakeup()` now), `rbinit`'s reaper every 5 ms (5 ms for 3 s around a spawn / exit, 100 ms otherwise),
   and libstatssocket's `socket_writer_q` thread in every app retried a missing `/dev/socket/statsdw` every 5 ms (rbinit now binds a dropping `statsdw` socket, `logd::serve_blackhole`).
Already right (checked, unchanged): acquire fences are waited with `poll` on the fence fd (a hung one times out after 1 s), buffers are imported as dmabufs without a CPU copy, the dispatch thread sleeps in
`ppoll`, input arrives as the compositor sends it (no resampling needed: the dispatcher batches per frame in Android's own `InputConsumer`).
Not measured here: your real GNOME (mutter answers frame callbacks and presents with feedback: the compositor-paced branch, covered by `rbwayland`'s `frame_callbacks_drive_rbsf_vsync` test; the timer branch by
`a_silent_compositor_gets_the_displays_rate_not_the_idle_fallback`); `RB_WLSTATS=1 tools/host/rbandroid-show.sh -v ...` prints the same percentiles there.

## Installing apps from F-Droid (2026-12-15)

F-Droid's `SessionInstallManager` calls `IPackageInstallerSession.requestUserPreapproval` before it downloads: it was an `UnsupportedOperationException` ("I can't install apps due to an error").
`rbpm::installer`: `request_user_preapproval` (AOSP `PackageInstallerSession.requestUserPreapproval` / `dispatchPreapprovalRequest`): the pre-approval receiver gets `STATUS_PENDING_USER_ACTION` (`ACTION_CONFIRM_PRE_APPROVAL`,
`EXTRA_PRE_APPROVAL` true) and the shell is asked (`ShellPrompt`, `ConfirmationKind::Install { pre_approval: true }`), then `STATUS_SUCCESS` (+ `EXTRA_PRE_APPROVAL`) once approved or `STATUS_FAILURE_ABORTED` when refused; no
confirmation needed (privileged installer, or `--confirm accept`) = `STATUS_SUCCESS` at once. The approved session commits without a second prompt (`mPermissionsManuallyAccepted`) and must be the approved package.
`PreapprovalDetails` has no generated mapping: `installer_binder.rs` reads it by hand (an icon `Bitmap` is skipped by finding the trailing `IntentSender` as the parcel's last binder object).
Also fixed: **every regular file of a session is an APK whatever it is called** (`sAddedFilter`; F-Droid writes "PackageInstaller": it was `INSTALL_FAILED_INVALID_APK: No packages staged`), renamed to `base.apk`.
`--confirm accept|prompt` (`rbserver --confirm`, `Config::auto_confirm_user_actions`): `accept` (default of `rbandroid-show.sh`) takes install / update / uninstall confirmations as given, with no `STATUS_PENDING_USER_ACTION`
(there is no system install dialog on this desktop and you are the one pressing Install); `prompt` keeps the shell's `ShellPrompt` flow (none exists here yet: it waits).
**Verified by driving F-Droid itself** on the private sway (`android/work/show/evidence/fdroid-*.png`, `parked-launched.png`): Search/Discover -> Parked (4.25 MB) -> Install -> pre-approval `Success`, download, `Committing
session...`, `INSTALL_SUCCEEDED`, the button turns to Open; Open launches `com.bartixxx.parked` (its window next to F-Droid's); F-Droid's menu -> Uninstall -> the real system uninstaller dialog (GooglePackageInstaller) ->
`PACKAGE_REMOVED` -> F-Droid shows Install again. Tests: `rbpm/tests/sessions.rs` (5 new: pre-approval ask/approve/commit, refusal, privileged, package mismatch, auto-confirm), `rbsvc-pm` sender extras.

## Testing on a private compositor: `tools/host/sway-test.sh`

`up` (private headless sway + injector), `show NAME [args]`, `popups NAME`, `scroll NAME [N MS]`, `resize NAME`, `scale NAME N`, `shot FILE`, `down`; see the script header. Never touches your display.

## GPU: Skia-Vulkan on radv in the sandbox (`--gfx vulkan`, 2026-12-15, docs/SYSTEM.md 11.6)

`tools/host/rbandroid-show.sh --gfx vulkan APK` (or `run-stage.sh N -- --gfx vulkan --vendor-overlay /rbs/vendor-mesa` with `RB_NATIVE_GPU=1 RB_NATIVE_ADD="$PWD/android/mesa/out/x86_64/vendor:/rbs/vendor-mesa"`).
The Mesa tree is layered over `/vendor` by a writable overlay (tmpfs upper), so it coexists with what rbgralloc-sm installs (`mapper.rubisco.so`, the VINTF fragment).
Verified: F-Droid's real UI, repo list and icons, drawn by HWUI Skia-Vulkan on the AMD Radeon 780M (3 driver/allocator fixes, table in SYSTEM.md 11.6).
Needs `android/mesa/build.sh x86_64` (the patched radv: 2 general queues on ring 0) and the rbgralloc 256-byte row alignment (both already in the tree).

## Open

* ~~`--gfx vulkan --vendor-overlay` read-only overlay / `INSTALL FAILED`~~ fixed (2026-12-15): the overlay has a tmpfs upper layer, see "GPU: Skia-Vulkan on radv" below.
* A cold `/data` (first boot) leaves several stage-8 broadcast checks failing on this tree (33 failed checks vs 15 warm); the VM's cold runs of earlier trees showed the same
  receiver/job failures (stage 5 on `vm5.log`), a VM cold stage 8 on the final tree was not obtained (the VM lock was busy for an hour).
* Real priorities need the optional root step above; until then the shim turns refused priority changes into no-ops.

## Files

`tools/host/run-native.sh` (wrapper), `crates/rbinit/src/bin/rbnative.rs` (sandbox + supervisor + janitor), `tools/android/native-shim/` (priority shim),
`tools/host/native-limits.sh` (optional root step, never run), `tools/android/boot/run-stage.sh` (`RB_RUNNER=native`, `RB_NATIVE_{GPU,DATA,NAME}`).
