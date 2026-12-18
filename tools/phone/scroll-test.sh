#!/bin/bash
# Frame numbers of a scroll on OUR stack: N swipe pairs on an rbdev test window of the running sandbox (start it with RBNG_SF_STATS=1), then the
# rbsf commit intervals during the run (tools/phone/sfstat.py), HWUI "Davey!" count and the sandbox's CPU. The window must exist: `rbdev android PKG`
# with RBDEV_ANDROID_CLI=~/rbandroid-ng/bin/rbandroid (tools/phone/fdroid-test.sh does that; --keep leaves it open).
#   tools/phone/scroll-test.sh ID [PAIRS=6]       (RBDEV_OWNER of the window's owner must be set)
set -uo pipefail
. "$(dirname "$0")/_common.sh"
id=${1:?usage: scroll-test.sh ID [PAIRS]}; pairs=${2:-6}
L=/run/user/1000/rbandroid-ng/sandbox.log
cg=/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/rbandroid-ng-dev.service
n0=$(phone_n "wc -l < $L"); c0=$(phone_n "awk '/usage_usec/{print \$2}' $cg/cpu.stat"); t0=$(date +%s.%N)
for i in $(seq 1 "$pairs"); do
	"$RBDEV" swipe "$id" 540 1800 540 600 --ms 250 --no-guard >/dev/null 2>&1; "$RBDEV" swipe "$id" 540 700 540 1800 --ms 250 --no-guard >/dev/null 2>&1
done
t1=$(date +%s.%N); c1=$(phone_n "awk '/usage_usec/{print \$2}' $cg/cpu.stat")
phone_n "tail -n +$((n0 + 1)) $L" > "$TMPDIR/scroll.log"
echo "scroll: $pairs swipe pairs in $(python3 -c "print('%.1f' % ($t1-$t0))") s, sandbox cpu $(python3 -c "print('%.0f%%' % (($c1-$c0)/(($t1-$t0)*1e6)*100))") of one core"
python3 -I "$(dirname "$0")/sfstat.py" < "$TMPDIR/scroll.log"
echo "HWUI Davey (>700 ms frames): $(grep -c 'HWUI: Davey' "$TMPDIR/scroll.log")  Choreographer skipped: $(grep -c 'Choreographer: Skipped' "$TMPDIR/scroll.log")"
grep 'HWUI: Davey' "$TMPDIR/scroll.log" | sed -E 's/.*duration=([0-9]+)ms.*/\1/' | sort -n | tr '\n' ' ' | sed 's/^/Davey durations ms: /'; echo
