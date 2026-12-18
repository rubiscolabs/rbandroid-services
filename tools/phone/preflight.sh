#!/bin/bash
# READ-ONLY look at the phone: is it ready for our Android stack? Changes nothing, starts nothing.
#   tools/phone/preflight.sh            (PHONE=ip PUSER=rubisco)
# Checks (docs/INTEGRATION.md 5.3): kernel + config options, user namespaces / subuid, newuidmap, pasta, render node + dma-heap permissions, cgroup2
# delegation, SELinux mode, memory/disk, Waydroid state, the compositor's socket and rbdev.
set -u
. "$(dirname "$0")/_common.sh"
say "ssh $PUSER@$PHONE"
phone_n 'true' || die "cannot ssh (is the phone up on $PHONE? USB: PHONE=172.16.42.1)"
phone 'bash -s' <<'REMOTE'
ok()   { printf '  ok       %s\n' "$*"; }
warn() { printf '  WARN     %s\n' "$*"; }
bad()  { printf '  MISSING  %s\n' "$*"; }
chk()  { if eval "$2" >/dev/null 2>&1; then ok "$1"; else bad "$1"; fi; }
wchk() { if eval "$2" >/dev/null 2>&1; then ok "$1"; else warn "$1"; fi; }
echo "kernel:   $(uname -r)  $(uname -m)   page size $(getconf PAGESIZE)"
echo "user:     $(id)"
echo "selinux:  $(getenforce 2>/dev/null || echo ?)   (shell context: $(id -Z 2>/dev/null))"
echo "memory:   $(awk '/MemTotal|MemAvailable|SwapTotal/{printf "%s %d MB  ", $1, $2/1024}' /proc/meminfo)"
echo "disk:     $(df -h --output=avail ~ | tail -1 | tr -d ' ') free in \$HOME ($(df -h --output=target ~ | tail -1))"
cfg=/usr/lib/modules/$(uname -r)/config
[ -r "$cfg" ] || cfg=/proc/config.gz
echo "-- kernel options ($cfg)"
getc() { if [ "$cfg" = /proc/config.gz ]; then zcat "$cfg"; else cat "$cfg"; fi; }
for o in ANDROID_BINDER_IPC ANDROID_BINDERFS MEMFD_CREATE PSI USER_NS NAMESPACES PID_NS NET_NS UTS_NS IPC_NS CGROUPS CGROUP_FREEZER MEMCG CPUSETS CGROUP_BPF \
	OVERLAY_FS DMABUF_HEAPS DMABUF_HEAPS_SYSTEM DRM_MSM SECCOMP_FILTER TUN SYNC_FILE EROFS_FS FUSE_FS IP_MULTIPLE_TABLES UCLAMP_TASK; do
	v=$(getc | sed -n "s/^CONFIG_$o=//p"); if [ -n "$v" ]; then ok "CONFIG_$o=$v"; else bad "CONFIG_$o"; fi
done
for o in USERFAULTFD ANON_VMA_NAME; do
	v=$(getc | sed -n "s/^CONFIG_$o=//p"); if [ -n "$v" ]; then ok "CONFIG_$o=$v"; else warn "CONFIG_$o not set (ART falls back to its CC collector / bionic cannot name anonymous mappings: works, but see docs/INTEGRATION.md 5.1)"; fi
done
getc | grep -q '^CONFIG_ANDROID_BINDER_IPC_RUST=y' && echo "  note     Rust binder" || echo "  note     C binder driver (our rbbinder was verified against the RUST one: run tools/phone/binder-selftest.sh)"
echo "-- rootless sandbox prerequisites"
chk "user namespaces allowed (unshare -Ur true)" 'unshare -Ur true'
chk "binderfs mountable in a user namespace" 'unshare -Urm sh -c "d=\$(mktemp -d); mount -t binder binder \$d && ls \$d/binder"'
chk "/etc/subuid has $(id -un) with >= 41000 ids" 'awk -F: -v u=$(id -un) "\$1==u && \$3>=41000{f=1} END{exit !f}" /etc/subuid'
chk "/etc/subgid has $(id -un) with >= 41000 ids" 'awk -F: -v u=$(id -un) "\$1==u && \$3>=41000{f=1} END{exit !f}" /etc/subgid'
chk "newuidmap has file caps or setuid" '[ -u /usr/bin/newuidmap ] || getcap /usr/bin/newuidmap | grep -q cap_setuid'
chk "newgidmap has file caps or setuid" '[ -u /usr/bin/newgidmap ] || getcap /usr/bin/newgidmap | grep -q cap_setgid'
chk "pasta (package passt) for the sandbox's network" 'command -v pasta'
chk "overlayfs in a user namespace" 'unshare -Urm sh -c "d=\$(mktemp -d); mkdir \$d/l \$d/u \$d/w \$d/m; mount -t overlay overlay -o lowerdir=\$d/l,upperdir=\$d/u,workdir=\$d/w \$d/m"'
echo "-- GPU / memory sharing"
chk "/dev/dri/renderD128 rw for us" '[ -r /dev/dri/renderD128 ] && [ -w /dev/dri/renderD128 ]'
chk "/dev/dma_heap/system rw for us (group video?)" '[ -r /dev/dma_heap/system ] && [ -w /dev/dma_heap/system ]'
ls -l /dev/dri/renderD128 /dev/dma_heap/system 2>&1 | sed 's/^/           /'
echo "-- cgroups"
echo "           cgroup2 mounted: $(stat -fc %T /sys/fs/cgroup)   our cgroup: $(cat /proc/self/cgroup)"
chk "a delegated cgroup we can mkdir in" 'p=/sys/fs/cgroup$(sed -n "s/^0:://p" /proc/self/cgroup); mkdir $p/rbandroid-ng-probe && rmdir $p/rbandroid-ng-probe'
echo "-- the desktop"
echo "           XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
ls /run/user/$(id -u)/ 2>/dev/null | grep -E '^(wayland-[0-9]+|bus|rubisco-dev.sock)$' | sed 's/^/           /'
chk "uid is 1000 (Android's system uid: needed by the rootful design, docs/INTEGRATION.md 3.2)" '[ $(id -u) = 1000 ]'
chk "the compositor's rbdev socket exists (/var/lib/rubisco-dev from dev-setup.sh)" '[ -S /run/user/$(id -u)/rubisco-dev.sock ]'
echo "-- Waydroid (must not be disturbed)"
echo "           $(waydroid status 2>/dev/null | tr '\n' ' ')"
echo "-- already deployed?"
ls -d ~/rbandroid-ng/* 2>/dev/null | sed 's/^/           /' || true
REMOTE
