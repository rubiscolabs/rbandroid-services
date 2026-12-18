#!/bin/bash
# Run a program as pid 1 of a private ROOTLESS sandbox on this host (no VM): the native counterpart of tools/vm/run.sh for the
# Android boot stages (docs/NATIVE.md). User namespace with a multi-id map (newuidmap/newgidmap + /etc/subuid), mount/pid/ipc/uts/net/
# cgroup namespaces, the extracted android/rootfs as overlays. No root, no sudo, nothing outside android/work/native-NAME is written.
#
#   tools/host/run-native.sh [options] PROGRAM [args...]
#     --name N          run name; the private dir is android/work/native-N (default: pid)
#     --timeout S       kill the whole sandbox after S seconds (default 600, 0 = none)
#     --gpu             expose /dev/dri/renderD128 and /dev/dma_heap/system (the host GPU) in the sandbox
#     --net none|pasta  loopback only (default) | a pasta (passt) tap named eth0 in the sandbox's own net namespace
#     --data-dir D      use D as /data (persists, never deleted); default: android/work/native-N/data, deleted on exit
#     --data-template D copy D (a warm /data kept by an earlier --data-dir run) into the private /data first (reflink: fast)
#     --out-dir D       what the program writes under /out is written to D directly
#     --add HOST[:GUEST][:rw]   bind a file/directory into the sandbox (read-only unless :rw), like run.sh --add
#     --wayland SOCK    connect to the host Wayland compositor socket SOCK (as you) and hand the connected fd to the program (RB_WAYLAND_FD)
#     --env K=V         extra environment;  --keep-run keep the run directory;  -v  verbose
#     --check           verify the host prerequisites and exit;  --selftest   a 1 s sandbox that proves the id map, binderfs and the Android root;  --clean N   remove a run dir a killed run left behind
#   env: RB_* RUST_* CARGO_* are passed in, as with the VM rig. Exit code = the program's (124 timeout, 125 rig failure, 143 interrupted).
#   One run at a time per machine (flock .work/native.lock).
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
# nothing in /tmp (RAM): temp files live under .work/tmp
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
name=; clean=; args=(); check=0; selftest=0
while [ $# -gt 0 ]; do
	case $1 in
	--name) name=$2; args+=("$1" "$2"); shift ;;
	--clean) clean=$2; shift ;;
	--check) check=1 ;;
	--selftest) selftest=1 ;;
	-v|--gpu|--keep-run) args+=("$1") ;;
	--timeout|--net|--data-dir|--data-template|--out-dir|--add|--env|--idmap|--wayland) args+=("$1" "$2"); shift ;;
	-h|--help) sed -n '2,20p' "$0"; exit 0 ;;
	--) shift; break ;;
	-*) echo "run-native: unknown option $1" >&2; exit 2 ;;
	*) break ;;
	esac
	shift
done
mkdir -p "$proj/.work"
prof=${RB_PROFILE:-debug}; cprof=(); [ "$prof" = release ] && cprof=(--release)
bin=${RB_NATIVE_BIN:-$proj/target/$prof/rbnative}
if [ -z "${RB_NATIVE_BIN:-}" ] && [ "${RB_NO_BUILD:-0}" != 1 ]; then
	(cd "$proj" && CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4} cargo build -q "${cprof[@]}" -p rbinit --bin rbnative 2>&1 | grep -E '^error' -A8) && exit 125
fi
if [ "$selftest" = 1 ]; then
	# a 1 s sandbox: multi-id map, setuid to an app uid, overlay root, private binderfs, loopback, then everything is cleaned up
	out=$("$0" --name selftest --timeout 30 /usr/bin/bash -c '
		cat /proc/self/uid_map | tr -s " " | tr "\n" ";"; echo
		python3 -I -c "import os; os.setgroups([]); os.setgid(10098); os.setuid(10098); print(\"setuid(10098) ok uid\", os.getuid())"
		mkdir -p /tmp/b && mount -t binder binder /tmp/b && ls /tmp/b | tr "\n" " " && echo "binderfs ok"
		ls /mnt/data/system/bin/toybox /mnt/data/vendor >/dev/null && echo "android root ok"
		ip -br addr 2>/dev/null | head -2' 2>&1)
	echo "$out"
	echo "$out" | grep -q "setuid(10098) ok" && echo "$out" | grep -q "binderfs ok" && echo "$out" | grep -q "android root ok" && { echo "selftest: OK"; exit 0; }
	echo "selftest: FAILED"; exit 1
fi
if [ -n "$clean" ]; then exec "$bin" --clean --name "$clean" --dir "$proj/android/work/native-$clean"; fi
if [ "$check" = 1 ]; then exec "$bin" --check --rootfs "$proj/android/rootfs" --dir "$proj/android/work/native-check"; fi
if [ -z "$name" ]; then name=$$; args+=(--name "$name"); fi
[ $# -gt 0 ] || { echo "run-native: no program" >&2; exit 2; }
dir=$proj/android/work/native-$name
lockcmd=(flock "$proj/.work/native.lock"); [ -n "${RB_NATIVE_NOLOCK:-}" ] && lockcmd=()   # RB_NATIVE_NOLOCK=1: the user's own session never waits behind a worker's run
exec "${lockcmd[@]}" bash -c '
	bin=$1; dir=$2; name=$3; shift 3
	# a stale run dir of the same name (killed supervisor) is removed first
	if [ -d "$dir" ]; then "$bin" --clean --name "$name" --dir "$dir" || exit 125; fi
	exec "$@"' native "$bin" "$dir" "$name" "$bin" --rootfs "$proj/android/rootfs" --dir "$dir" "${args[@]}" -- "$@"
