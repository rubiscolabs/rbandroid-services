#!/bin/bash
# Smoke test of the SurfaceFlinger replacement against the REAL libgui of the Android 16 image.
#
#   crates/rbsf/tests/smoke_libgui.sh [screencap|bootanimation|all]
#
# Needs the rootfs and its test disk (docs/ANDROID_ROOTFS.md): tools/android/extract.sh && tools/android/smoke.sh
# (the second builds android/work/{android-root.ext4,smoke,properties.area}).
# One VM boot per check. In the guest, `smoke_server` (our Rust SurfaceFlinger + rbsm servicemanager) is the
# program; it runs the Android tool in the chroot helper and prints what the real libgui client did.
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../../.." && pwd)
work=$proj/android/work
for f in android-root.ext4 smoke properties.area; do
	[ -e "$work/$f" ] || { echo "missing $work/$f: run tools/android/smoke.sh first"; exit 2; }
done
(cd "$proj" && cargo build -q -p rbsf --example smoke_server) || exit 1
srv=$proj/target/debug/examples/smoke_server
# the property area of smoke.sh plus servicemanager.ready (libbinder waits for it before it talks to handle 0)
python3 -I "$proj/tools/android/propfs.py" "$work/rbsf-properties.area" --from-props "$proj/android/rootfs-meta/props.tsv" \
	-p ro.hardware=ranchu -p ro.boot.hardware=ranchu -p servicemanager.ready=true -p hwservicemanager.ready=true >/dev/null || exit 1
envs=$(python3 -I - "$proj/android/rootfs-meta/classpaths.env" <<'PY'
import sys
for l in open(sys.argv[1]):
    if l.startswith('export'):
        _, k, v = l.split(None, 2)
        print("export %s=%s" % (k, v.strip()))
PY
)
[ -f "$work/sfprobe-build/sfprobe.jar" ] && [ "$work/sfprobe-build/sfprobe.jar" -nt "$here/java/SfProbe.java" ] || "$here/build-probe.sh" "$work/sfprobe-build" >/dev/null || exit 1
LC='mkdir -p /linkerconfig; /apex/com.android.runtime/bin/linkerconfig --target /linkerconfig >/dev/null 2>&1;'
pass=0; fail=0
run() { # NAME EXPECT_IN_OUTPUT TOOL_SCRIPT
	local name=$1 expect=$2 script=$3 out
	rm -rf "$work/vmout"/*
	out=$("$proj/tools/vm/run.sh" --mem 4096 --smp 4 --timeout 120 --env RBSF_DEBUG=1 --disk "$work/android-root.ext4,snapshot" --out-dir "$work/vmout" \
		--add "$work/smoke:/rbs/smoke" --add "$work/sfprobe-build/sfprobe.jar:/rbs/sfprobe.jar" --add "$work/rbsf-properties.area:/rbs/properties" \
		"$srv" --secs 40 -- /rbs/smoke /mnt/data --bind /rbs/properties:/dev/__properties__ --bind /out:/data/out --bind /rbs/sfprobe.jar:/data/sfprobe.jar \
		-- /system/bin/sh -c "$LC $script" 2>&1 | grep -v 'failed to find generated linker configuration')
	if printf '%s' "$out" | grep -qF -- "$expect"; then echo "PASS  $name"; pass=$((pass+1));
	else echo "FAIL  $name (expected: $expect)"; fail=$((fail+1)); fi
	printf '%s\n' "$out" | cut -c1-220 | sed 's/^/      | /' | tail -${SMOKE_LINES:-40}
}
which=${1:-all}
if [ "$which" = custom ]; then run "custom: $2" "" "$2"; exit 0; fi
if [ "$which" = screencap ] || [ "$which" = all ]; then
	# screencap: getPhysicalDisplayIds, getPhysicalDisplayToken, getStaticDisplayInfo, getDynamicDisplayInfo, captureDisplay
	# gets our display list, asks for a capture, we answer with an error status and screencap reports it (no crash)
	run "screencap gets the display list from us" "Failed to take take screenshot. Capturing failed." '/system/bin/screencap -p /data/out/s.png; echo screencap exit=$?'
fi
if [ "$which" = bootanimation ] || [ "$which" = all ]; then
	# createSurface("BootAnimation") + a BLASTBufferQueue child "[BBQ] ..." + setTransactionState; it then aborts
	# at "gralloc-mapper is missing" (no gralloc HAL in this guest): expected
	run "bootanimation creates its layers through us" "layer 2 '[BBQ] BootAnimation#1#2'" '/system/bin/bootanimation; echo bootanimation exit=$?'
fi
if [ "$which" = probe ] || [ "$which" = all ]; then
	# the framework's SurfaceControl (Java -> libandroid_runtime -> libgui): createConnection, createSurface x2 (one a child),
	# setTransactionState with position/layer/alpha/crop/scale/visibility, then reparent
	run "SurfaceControl.Builder/Transaction from app_process" "applied" \
		"$envs; export CLASSPATH=/data/sfprobe.jar; /system/bin/app_process64 -Ximage:/nonexistent.art -Xusejit:false /system/bin SfProbe; echo exit=\$?; /system/bin/toybox cat /data/out/sfprobe.txt"
fi
echo "smoke_libgui: $pass passed, $fail failed"
[ "$fail" = 0 ]
