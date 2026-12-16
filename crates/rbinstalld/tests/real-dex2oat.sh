#!/bin/bash
# Runs the "real dex2oat" test of rbinstalld in the rootless VM rig: the real Android 16 dex2oat64
# compiles a hello-world dex through the installd stack (binder call -> oat dirs -> fds -> dropped
# privileges -> fork/exec -> commit) and the result is checked (ELF oat, vdex, oatdump --header-only).
#
#   crates/rbinstalld/tests/real-dex2oat.sh             # RB_INSTALLD_TRACE=1 prints the dex2oat command lines and its log
#
# Needs: tools/vm (KVM), the extracted rootfs (tools/android/extract.sh) and its disk image
# (`tools/android/smoke.sh` builds android/work/android-root.ext4 and android/work/properties.area).
# This script only builds the hello jar if it is missing, then starts the VM with the image attached
# (snapshot mode: nothing is written to it) and the three small files the test reads from /rbs.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../../.." && pwd)
work=$proj/android/work
for f in "$work/android-root.ext4" "$work/properties.area" "$proj/android/rootfs-meta/classpaths.env"; do
	[ -e "$f" ] || { echo "real-dex2oat: $f missing: run tools/android/extract.sh and tools/android/smoke.sh first" >&2; exit 2; }
done
[ -f "$work/hello-build/hello.jar" ] || "$proj/tools/android/smoke/build-hello.sh" "$work/hello-build" >/dev/null
exe=$(cd "$proj" && cargo test -p rbinstalld --test vm --no-run --message-format=json 2>/dev/null |
	python3 -I -c 'import sys,json
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="vm": print(m["executable"])' | tail -1)
[ -n "$exe" ] || { echo "real-dex2oat: cannot build the test" >&2; exit 2; }
exec env RB_REAL_DEX2OAT=1 ${RB_INSTALLD_TRACE:+RB_INSTALLD_TRACE=$RB_INSTALLD_TRACE} "$proj/tools/vm/run.sh" --mem 4096 --smp 4 --timeout 300 \
	--disk "$work/android-root.ext4,snapshot" \
	--add "$work/hello-build/hello.jar:/rbs/hello.jar" \
	--add "$work/properties.area:/rbs/properties" \
	--add "$proj/android/rootfs-meta/classpaths.env:/rbs/classpaths.env" \
	"$exe" a_real_dex2oat
