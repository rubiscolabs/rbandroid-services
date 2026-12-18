#!/bin/bash
# The RbProbe app (tools/android/boot/probe-apk) on the REFERENCE emulator: what real Android 16 reports for system insets, display cutout, rounded
# corners, display shape, WindowMetrics, layoutInDisplayCutoutMode, IME and rotation, to compare against ours (docs/core/rbwm.md 9, docs/SYSTEM.md 16).
#   tools/oracle/ref-insets.sh [--cutout narrow|tall|wide|hole|corner|double|none]       (needs `ref-up.sh` first; writes android/work/oracle/insets/)
# The emulator has no notch of its own: the framework's cutout emulation overlay `com.android.internal.display.cutout.emulation.X` gives one (`tall` default:
# a centred notch at the top), and the display is the one of our stack (1080x2340, 400 dpi, gesture navigation). Scenarios, each one RBPROBE log + a PNG:
#   rot0 / rot90 / rot270  edge-to-edge target 36 app, the phone held 3 ways;  t34  a target 34 app (not enforced);  cutout0..3  layoutInDisplayCutoutMode
#   default / shortEdges / never / always;  immersive  hide(systemBars);  ime  EditText focused + IME shown (the emulator's real keyboard)
set -eu
. "$(dirname "$0")/common.sh"
cutout=tall
while [ $# -gt 0 ]; do case $1 in --cutout) cutout=$2; shift 2;; *) echo "unknown $1" >&2; exit 2;; esac; done
out=$ORACLE_WORK/insets; mkdir -p "$out"
apk=$ORACLE_ROOT/android/work/probe
[ -f "$apk/probe.apk" ] && [ -f "$apk/probe34.apk" ] || { echo "ref-insets: build the probes first: tools/android/boot/build-apk.sh android/work/probe probe (and TARGET_SDK=34 RENAME_PKG=com.rubisco.test.probe34 OUT_NAME=probe34 ...)" >&2; exit 2; }
radb get-state >/dev/null || { echo "ref-insets: the reference is not up (tools/oracle/ref-up.sh)" >&2; exit 1; }
radb install -r "$apk/probe.apk" >/dev/null; radb install -r "$apk/probe34.apk" >/dev/null
radb shell "wm size 1080x2340; wm density 400" >/dev/null
radb shell "cmd overlay disable-all --category com.android.internal.display.cutout.emulation >/dev/null 2>&1; true"
if [ "$cutout" != none ]; then radb shell "cmd overlay enable --user 0 com.android.internal.display.cutout.emulation.$cutout" >/dev/null; fi
sleep 3
radb shell "settings put system accelerometer_rotation 0"
P=com.rubisco.test.probe
run() { # NAME ROTATION PACKAGE EXTRAS...
	local name=$1 rot=$2 pkg=$3; shift 3
	radb shell "settings put system user_rotation $rot" >/dev/null; sleep 1.5
	radb shell am force-stop "$pkg" >/dev/null; radb logcat -c
	radb shell am start -W -n "$pkg/com.rubisco.test.probe.ProbeActivity" "$@" >/dev/null; sleep 4
	radb logcat -d -s RBPROBE:I | sed 's/^[0-9-]* [0-9:.]* *[0-9]* *[0-9]* I //' > "$out/$name.log"
	radb exec-out screencap -p > "$out/$name.png"
	echo "$name: $(grep -c insets "$out/$name.log") insets line(s)"
}
run rot0 0 $P --ez edge true
run rot90 1 $P --ez edge true
run rot270 3 $P --ez edge true
run t34 0 ${P}34
run t34-edge 0 ${P}34 --ez edge true
for m in 0 1 2 3; do run cutout$m 0 $P --ei cutout $m --ez edge true; run cutout$m-rot90 1 $P --ei cutout $m --ez edge true; done
run immersive 0 $P --ez edge true --ez immersive true
run ime 0 $P --ez edge true --ez edit true
run ime-resize 0 $P --es adjust resize --ez edit true
radb shell "settings put system user_rotation 0"
echo "reference: $(radb shell getprop ro.build.fingerprint | tr -d '\r'); display $(radb shell wm size | tr -d '\r' | tr '\n' ' ') $(radb shell wm density | tr -d '\r' | tr '\n' ' ')cutout $cutout"
