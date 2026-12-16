#!/bin/bash
# Run the suite app's oracle probes on the REFERENCE emulator and write RESULT lines to a file.
#   tools/oracle/ref-suite.sh [--steps oracle|core|storage] [--out FILE] [--timeout SECS] [--no-build]
# Same APK, same start state as stage 8 (fresh install, POST_NOTIFICATIONS granted by the shell, nothing else).
set -eu
. "$(dirname "$0")/common.sh"
steps=oracle; out=$ORACLE_WORK/out/ref-$steps.txt; timeout=900; build=1
while [ $# -gt 0 ]; do case $1 in
	--steps) steps=$2; out=$ORACLE_WORK/out/ref-$2.txt; shift 2;; --out) out=$2; shift 2;; --timeout) timeout=$2; shift 2;; --no-build) build=0; shift;;
	*) echo "unknown $1" >&2; exit 2;; esac; done
apk=$ORACLE_WORK/apk
if [ "$build" = 1 ]; then "$ORACLE_ROOT/tools/android/boot/build-apk.sh" "$apk" suite >/dev/null; "$ORACLE_ROOT/tools/android/boot/build-apk.sh" "$apk" peer >/dev/null; fi
radb get-state >/dev/null 2>&1 || { echo "reference not up: tools/oracle/ref-up.sh" >&2; exit 1; }
for p in com.rubisco.test.suite com.rubisco.test.peer; do radb uninstall $p >/dev/null 2>&1 || true; done
# suite first (it declares the permission the peer uses), like stage 8 installs them
radb install -r "$apk/suite.apk" >/dev/null; radb install -r "$apk/peer.apk" >/dev/null
radb shell pm grant com.rubisco.test.suite android.permission.POST_NOTIFICATIONS
radb logcat -b all -c
start() { radb shell am start -W -n com.rubisco.test.suite/.MainActivity --es steps "$steps" >/dev/null; }
start
t0=$(date +%s); idle=0; last=0; tries=1; gone=0
# the app resumes where it died (files/oracle-state.txt): relaunch when the process is gone or has been silent for 120 s, at most 8 times
until radb logcat -d -s RbSuite:I 2>/dev/null | grep -q "DONE $steps"; do
	[ $(( $(date +%s) - t0 )) -gt "$timeout" ] && { echo "timeout waiting for DONE $steps" >&2; break; }
	sleep 5
	n=$(radb logcat -d -s RbSuite:I 2>/dev/null | grep -c "RESULT")
	if [ "$n" = "$last" ]; then idle=$((idle+5)); else idle=0; last=$n; fi
	if [ -z "$(radb shell pidof com.rubisco.test.suite | tr -d '\r')" ]; then gone=$((gone+1)); else gone=0; fi
	if [ $gone -ge 3 ] || [ $idle -ge 120 ]; then
		[ $tries -ge 8 ] && { echo "too many restarts" >&2; break; }
		echo "relaunching ($tries): app gone or idle ($n results)"; radb shell am force-stop com.rubisco.test.suite; sleep 2; start; tries=$((tries+1)); idle=0; gone=0
	fi
done
mkdir -p "$(dirname "$out")"
radb logcat -d -s RbSuite:I 2>/dev/null | tr -d '\r' > "${out%.txt}.log"
sed -n 's/^.*RbSuite *: *\(RESULT oracle\..*\)$/\1/p' "${out%.txt}.log" > "$out"
echo "ref $steps: $(grep -c ' PASS ' "$out") PASS, $(grep -c ' FAIL ' "$out") FAIL -> $out ($(( $(date +%s) - t0 )) s)"
