#!/bin/bash
# Runs the "real dex2oat" test of rbsvc-pm in the rootless VM rig: a real fixture APK (crates/rbapk/tests/fixtures/notifytest.apk)
# is installed through the `package` service (session, copy, verify, dexopt through the real installd service) and the real
# Android 16 dex2oat64 compiles it; the .odex/.vdex are checked (ELF, vdex magic, the real oatdump).
#
#   crates/rbsvc-pm/tests/real-dex2oat.sh             # RB_INSTALLD_TRACE=1 prints the dex2oat command lines and its log
#
# Needs: tools/vm (KVM), the extracted rootfs (tools/android/extract.sh) and its disk image (`tools/android/smoke.sh` builds
# android/work/android-root.ext4 and android/work/properties.area). Without them the plain `cargo test -p rbsvc-pm --test vm` skips
# this test with a message.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../../.." && pwd)
work=$proj/android/work
for f in "$work/android-root.ext4" "$work/properties.area" "$proj/android/rootfs-meta/classpaths.env"; do
	[ -e "$f" ] || { echo "real-dex2oat: $f missing: run tools/android/extract.sh and tools/android/smoke.sh first (the test is skipped otherwise)" >&2; exit 2; }
done
exe=$(cd "$proj" && cargo test -p rbsvc-pm --test vm --no-run --message-format=json 2>/dev/null |
	python3 -I -c 'import sys,json
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="vm": print(m["executable"])' | tail -1)
[ -n "$exe" ] || { echo "real-dex2oat: cannot build the test" >&2; exit 2; }
exec env RB_REAL_DEX2OAT=1 ${RB_INSTALLD_TRACE:+RB_INSTALLD_TRACE=$RB_INSTALLD_TRACE} "$proj/tools/vm/run.sh" --mem 4096 --smp 4 --timeout 300 \
	--disk "$work/android-root.ext4,snapshot" \
	--add "$work/properties.area:/rbs/properties" \
	--add "$proj/android/rootfs-meta/classpaths.env:/rbs/classpaths.env" \
	"$exe" a_real_apk
