# tools/vm: the rootless KVM test rig

(The Android boot stages can also run natively on the host, without a VM: `docs/NATIVE.md`, `tools/host/run-native.sh`. This rig stays the default.)

Tests that open a real binder device must become binder's context manager, which the
host's SELinux (and our lack of root) forbids. `tools/vm/run.sh` boots a throw-away
KVM virtual machine with the **host's own kernel**, runs one program in it as root and
gives you its stdout, stderr and exit code, in about **1 s**. No root, no sudo, no
host change, no temp files.

```
tools/vm/run.sh [options] <x86_64 linux ELF> [args...]
tools/vm/run.sh [options] --shell [ELF [args...]]     # interactive bash (Ctrl-A X quits)
```

It is the cargo target runner (`.cargo/config.toml`: `runner = "tools/vm/run.sh"`), so
`cargo test -p rbbinder` just works. The previous runner (`tools/binderfs-run.sh`,
private binderfs in a user namespace) is kept as a comment in that file.

## What the program sees

- root (uid 0), no SELinux policy loaded, kernel = `/boot/vmlinuz-$(uname -r)`, 4 vCPUs, 2 GB.
- `/dev/binderfs` is mounted (binderfs: `binder`, `hwbinder`, `vndbinder`, `binder-control`)
  and `RB_BINDERFS=/dev/binderfs` is exported. Also /proc, /sys, devtmpfs /dev, devpts,
  tmpfs /tmp (unless the program lives there) and /run, cgroup2 at /sys/fs/cgroup,
  loopback `lo` up, hostname `rbvm`.
- The binary is at **its host path** (e.g. `/home/.../target/debug/deps/x-abc`), its
  shared libraries (resolved with the loader's `--list`) and the loader are copied in at
  their host paths (merged-usr symlinks `/lib64 -> usr/lib64` etc. reproduced).
- cwd = the host cwd (an empty directory unless you `--add` content). stdin = /dev/null.
- Env: `PATH HOME=/root USER TMPDIR=/tmp RB_BINDERFS RBVM=1` plus every host variable
  starting with `RB_`, `RUST_` or `CARGO_` (except `RB_BINDERFS`), plus `--env`.
- stdout and stderr arrive **separately** (two virtio-serial ports) on our stdout/stderr;
  their relative interleaving is not preserved. The exit code is the program's
  (128+N if killed by signal N).
- No network unless `--net` (below). Nothing from the host filesystem is visible except what you add.

## Exit codes of run.sh

program's own code, **124** timeout (default 300 s, `RBVM_TIMEOUT`/`--timeout`, 0 = none),
**125** the rig/VM failed (kernel panic, bad option, VM ended without an exit code; the
guest console and qemu output are printed then), 127/126 program missing/unreadable,
130/143 interrupted by SIGINT/SIGTERM (qemu is killed first).

## Options

| option | meaning |
|---|---|
| `--add PATH[:GUESTPATH]` | add a file or directory (recursive). ELF files get their libraries. Without `:GUESTPATH` it keeps its host path. env `RBVM_ADD="a b:/c"` (whitespace-separated) |
| `--disk IMG[,ro\|rw\|snapshot]` | attach a raw image as virtio-blk, `/dev/vda`, `vdb`, ... in order. `ro` read-only, `snapshot` writes discarded, default `rw`. An image that is a bare ext4/erofs/squashfs/f2fs filesystem is auto-mounted at `/mnt/data` (second: `/mnt/data2`) |
| `--mount diskN[/P][@OFF[+SIZE]]:TARGET[:FSTYPE[:OPTS]]` | mount disk N (from 1), its GPT partition P, optionally a byte range of it through a loop device (OFF/SIZE: decimal, `0x`, or K/M/G suffix). FSTYPE `auto` (default) is sniffed on the host. OPTS `ro`, `rw`, `noexec`, ... default follows `--disk` mode |
| `--out-dir DIR` | what the program writes under `/out` appears in DIR afterwards (tar over a virtio port, up to hundreds of MB; tested 50 MB random, hash-identical) |
| `--env NAME[=VALUE]` | extra environment |
| `--module NAME[,NAME]` | load kernel modules (dependencies resolved, xz decompressed and cached in `tools/vm/.cache`). `--mount` adds `loop`/`erofs`/`squashfs`/`f2fs` by itself |
| `--net` | one virtio-net NIC `eth0` on qemu's **user-mode (slirp) network**, see "Network" below (env `RBVM_NET=1`) |
| `--shell` | interactive bash (+ a few coreutils, ip, mount, dmesg, strace if installed) on the serial console. With an ELF, it is put in the guest and the line to run it is in the shell history (up-arrow) |
| `--timeout S`, `--mem MB`, `--smp N` | env `RBVM_TIMEOUT`, `RBVM_MEM` (2048), `RBVM_SMP` (4) |
| `--debug` | kernel log live on stderr (env `RBVM_DEBUG=1`); `RBVM_TIMING=1` prints just the timings |

Other env: `RBVM_KERNEL` (kernel image), `RBVM_QEMU`, `RBVM_MACHINE` (default `pc,accel=kvm`).
Options come before the program; everything after the program (or after `--`) is its argv.
Warnings from the guest (a failed module or mount) are printed as `rbvm: guest warning: ...`
and do not change the exit code.

## Using the Android 16 emulator images

`~/Android/Sdk/system-images/android-36.1/google_apis_playstore/x86_64`:

- `system.img` (2.4 GB) is **not a filesystem**: it is a raw GPT disk with two partitions,
  `vbmeta` and `super`. `super` is an Android *dynamic partitions* (LP) container holding the
  logical partitions `system` (709 MB), `vendor`, `system_ext`, `product` (1.4 GB) and
  `system_dlkm`, each one linear extent, each an **EROFS** filesystem (read-only by
  design; no ext4, no sparse image).
- `vendor.img` (58 MB) is a GPT disk with one partition `vendor`, also EROFS.
- Host kernel: ext4 and binderfs are built in; **EROFS, loop, overlayfs, squashfs, f2fs and
  dm-verity are modules** (`/usr/lib/modules/$(uname -r)/kernel/...ko.xz`). The rig loads
  them in the guest by itself, so loop-mounting works inside the VM. EROFS supports lz4,
  lzma, zstd and deflate here. The kernel parses GPT, so `disk2/1` becomes `/dev/vdb1`;
  `super` is nested, so an LP logical partition needs a loop device with an offset.
- `tools/vm/lp-info.py IMG...` prints the partitions and ready `--mount` specs:

```
$ tools/vm/lp-info.py .../system.img .../vendor.img
disk1/2  super  ...
    lp:system  offset=1048576 size=743575552 fs=erofs  --mount 'disk1/2@1048576+743575552:/mnt/system:erofs:ro'
    lp:vendor / system_ext / product / system_dlkm ... (one --mount spec each)
disk2/1  vendor ... fs=erofs
```

Verified: `run.sh --disk system.img,ro --mount 'disk1/2@1048576+743575552:/mnt/system:erofs:ro' ...`
lists `/mnt/system` (adb_keys apex bin ... init system vendor ...), and
`--disk vendor.img,ro --mount disk2/1:/mnt/vendor` mounts the vendor EROFS as `/dev/vdb1`.
A second image is simply a second `--disk` (`/dev/vdb`, `vdc`, ...; `disk2`, `disk3`).
The images are opened read-only (`,ro`); use `,snapshot` for a writable view whose changes
are thrown away (qemu keeps them in a deleted temp file under `$XDG_RUNTIME_DIR`).
The guest has no cgroup-v1/SELinux/AVB setup; the Android userland on top is the other
worker's job. Memory: raise `--mem` (the page cache of a 2 GB image, ART, system_server...).

## Network (`--net`)

`--net` adds `-netdev user,net=10.0.2.0/24,host=10.0.2.2,dns=10.0.2.3` + `virtio-net-pci` to qemu and loads `virtio_net` in the guest.
The stack is libslirp **inside the qemu process**: unprivileged, no host interface, route, iptables or namespace is created or changed
(passt/pasta also exist on this host and qemu has a `passt` netdev, but that needs a second process; slirp does not). The guest sees
`eth0`; the rig does not configure it (the program does: `rbinit boot --net` for the Android stages, `crates/rbinit/src/bin/rbnetcheck.rs`
for a smoke test). Slirp's fixed layout: guest 10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3 (a stub that forwards to the host's resolver,
systemd-resolved's 127.0.0.53 included), outbound TCP/UDP/ICMP-echo NAT'd by qemu. Nothing can connect in. DHCP is also answered by slirp.

```
flock .work/vm.lock tools/vm/run.sh --net target/debug/rbnetcheck     # DNS + the generate_204 probe through our own resolver, ~3 s
RB_NET=1 tools/android/boot/run-stage.sh 8 ...                         # the whole Android stack with a network (docs/svc/net.md "Guest network")
```

## How it works

`run.sh` builds `tools/vm/guest-init` (Rust, PID 1, libc crate, own `[workspace]`,
`cargo build --release --offline` on first use or when its source changed, serialised with
flock) and execs `run.py` (python3 stdlib). `run.py`:

1. writes an **uncompressed newc cpio** straight into a `memfd` (init + libs, the program +
   libs, `/rbvm/{cmd,env,cwd,flags,modules,mounts}` config files, extra `--add` files); no
   dracut, no host initramfs, ~10 ms;
2. starts `qemu-system-x86_64 -enable-kvm -machine pc -cpu host -nodefaults -display none
   -no-reboot -kernel /boot/vmlinuz-... -initrd /dev/fd/N` with `quiet loglevel=3
   panic=-1 rdinit=/init`. Every chardev is an inherited **socketpair** (`fd=`): the serial
   console (kernel log, only shown on failure/--debug) and virtio-serial ports
   `rb.stdout rb.stderr rb.ctl rb.out`. Disks are virtio-blk with serial `rbdN`. qemu gets
   `PR_SET_PDEATHSIG=SIGKILL`, so even `kill -9 run.py` leaves no qemu;
3. guest-init mounts the basics and binderfs, loads modules, does the mounts, runs the
   program with its stdout/stderr piped through counting pumps to the ports, kills what is
   left, tars `/out`, sends `EXIT code stdoutbytes stderrbytes outbytes` on `rb.ctl` and
   **waits for the host's `ACK`** before `reboot(RB_POWER_OFF)`. The handshake exists
   because qemu drops data still queued in a chardev when it quits (we saw 100 KB-3 MB
   cut off the end of `/out` without it); the host ACKs only when it has received every
   announced byte.

Nothing is left behind: no temp files (memfd + socketpairs), SIGINT/SIGTERM/timeout kill
qemu and reap it. Only `tools/vm/.cache` (decompressed modules) and
`tools/vm/guest-init/target` persist (both in `tools/vm/.gitignore`).

## Limits and notes

- Needs `/dev/kvm` (rw), `qemu-system-x86_64`, `python3`, a world-readable
  `/boot/vmlinuz-$(uname -r)`, `cargo` (only to build guest-init once). The host kernel's
  modules must exist in `/usr/lib/modules/$(uname -r)` for `--module`.
- x86_64 glibc dynamic or static ELFs. Libraries that the program `dlopen`s are not found by
  ldd: `--add` them. NSS/DNS/network are absent. The guest has no `tar`, `ls`, ... unless
  `--shell` or `--add /usr/bin/ls`; test programs that spawn tools must add them.
- stdin is not forwarded (use `--shell` for interactivity).
- Guest RAM holds the whole initramfs: do not `--add` multi-GB trees (use `--disk`).
  `/out` and `/tmp` are RAM too.
- Wall-clock cost: ~0.9-1.1 s per VM (kernel boot ~0.6 s with `-machine pc`; q35 would add
  0.3 s of AHCI probing). `cargo test -p rbbinder` (2 test binaries) takes ~2.8 s end to end.
- Port-name ordering: stdout/stderr are separate streams; a test that checks interleaving
  must write both to one stream itself.
- `/dev/binderfs` is a fresh binderfs per VM, so tests cannot interfere with each other
  or with the host's binder.
