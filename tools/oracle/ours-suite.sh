#!/bin/bash
# Run the suite app's oracle probes on OUR stack (stage 8 in oracle mode: install via the real package path, grant POST_NOTIFICATIONS, run steps=oracle).
#   tools/oracle/ours-suite.sh [--runner vm|native] [--out FILE] [--timeout SECS] [--warm]
# Takes .work/vm.lock (VM) or .work/native.lock (native, via run-stage.sh) and refuses to start while < 9 GB are available or the emulator is up
# (never two heavy things at once). Cold data disk by default (a fresh package db, like the reference's fresh install).
set -eu
. "$(dirname "$0")/common.sh"
runner=${RB_RUNNER:-vm}; out=$ORACLE_WORK/out/ours-oracle.txt; timeout=900; fresh=(--fresh-data)
while [ $# -gt 0 ]; do case $1 in
	--runner) runner=$2; shift 2;; --out) out=$2; shift 2;; --timeout) timeout=$2; shift 2;; --warm) fresh=(); shift;;
	*) echo "unknown $1" >&2; exit 2;; esac; done
cd "$ORACLE_ROOT"
w0=$(date +%s)
while :; do
	av=$(awk '/MemAvailable/{print int($2/1048576)}' /proc/meminfo)
	if [ "$av" -ge 9 ] && ! pgrep -f 'qemu-system-x86_64-headless' >/dev/null; then break; fi
	[ $(( $(date +%s) - w0 )) -gt "${ORACLE_WAIT:-1800}" ] && { echo "ours-suite: gave up waiting (avail ${av} GB / emulator running)" >&2; exit 1; }
	echo "ours-suite: waiting (avail ${av} GB)"; sleep 30
done
work=$ORACLE_WORK/ours; mkdir -p "$work" "$ORACLE_WORK/out/ours-out"
lock=.work/vm.lock; [ "$runner" = native ] && lock=.work/native.lock
log=$ORACLE_WORK/out/ours-oracle.log
[ -f "$ORACLE_WORK/aidl-codes.json" ] || python3 "$ORACLE_ROOT/tools/oracle/aidl-codes.py" >/dev/null
python3 "$ORACLE_ROOT/tools/oracle/svc-codes.py" >/dev/null
export RB_EXTRA_ADD="$ORACLE_WORK/svc-codes.txt:/rbs/svc-codes.txt"
export RBVM_TIMEOUT=$(( timeout + 2400 )) RB_STAGE_WORK=$work RB_OUT_DIR=$ORACLE_WORK/out/ours-out RB_RUNNER=$runner CARGO_BUILD_JOBS=4
rm -f "$RB_OUT_DIR/oracle.txt"
# the same signing key as the reference run (package signatures are part of the answers)
mkdir -p "$work/apk"; cmp -s "$ORACLE_WORK/apk/debug.keystore" "$work/apk/debug.keystore" || { cp -f "$ORACLE_WORK/apk/debug.keystore" "$work/apk/debug.keystore"; rm -f "$work/apk/"{suite,peer,hello}.apk; }
flock "$lock" tools/android/boot/run-stage.sh 8 "${fresh[@]}" -- --oracle --oracle-secs "$timeout" > "$log" 2>&1 || true
# the console shows every logcat line as `[log main] TIME PID TID I RbSuite: RESULT ...`; the driver's own `ORACLE RESULT` echo repeats them: take the log lines (also when the run died)
sed -n 's/^\[log [a-z]*\] .* RbSuite: \(RESULT oracle\..*\)$/\1/p' "$log" | tr -d '\r' | awk '!seen[$2]++' > "$out"

# service list + per-transaction replies: from /out when the runner shares it, else from the console (`ORACLE-SVC NN<TAB>name: [descriptor]` / `ORACLE-CALL name code method firstword`)
[ -s "$RB_OUT_DIR/service-list.txt" ] || sed -n 's/^ORACLE-SVC \([0-9][0-9]*[[:space:]].*\)$/\1/p' "$log" | tr -d '\r' > "$RB_OUT_DIR/service-list.txt"
[ -s "$RB_OUT_DIR/svc-calls.txt" ] || sed -n 's/^ORACLE-CALL \(.*\)$/\1/p' "$log" | tr -d '\r' > "$RB_OUT_DIR/svc-calls.txt"
echo "ours ($runner): $(grep -c ' PASS ' "$out" || true) PASS, $(grep -c ' FAIL ' "$out" || true) FAIL -> $out (log $log, $(( $(date +%s) - w0 )) s)"
