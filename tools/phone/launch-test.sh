#!/bin/bash
# Launch F-Droid (or --pkg) as an rbdev test window on OUR stack from a force-stopped state and report: launch->window time, HWUI Davey (>700 ms)
# frames and Choreographer skipped-frame lines in the first SECONDS (default 25), then the scroll numbers (scroll-test.sh). Leaves the window open
# (prints its id) unless --close. The sandbox must run with RBNG_SF_STATS=1 for the frame numbers.
#   tools/phone/launch-test.sh [--pkg PKG] [--seconds N] [--pairs N] [--close]
set -uo pipefail
. "$(dirname "$0")/_common.sh"
pkg=org.fdroid.fdroid; secs=25; pairs=6; close=0
while [ $# -gt 0 ]; do case $1 in --pkg) pkg=$2; shift ;; --seconds) secs=$2; shift ;; --pairs) pairs=$2; shift ;; --close) close=1 ;; *) die "usage" ;; esac; shift; done
export RBDEV_OWNER=${RBDEV_OWNER:-ng-$$}
L=/run/user/1000/rbandroid-ng/sandbox.log
phone_n "~/rbandroid-ng/bin/rbandroid close $pkg" >/dev/null; sleep 2
n0=$(phone_n "wc -l < $L"); s=$(date +%s.%N)
phone_n "export RBDEV_OWNER=$RBDEV_OWNER RBDEV_ANDROID_CLI=\$HOME/rbandroid-ng/bin/rbandroid; /var/lib/rubisco-dev/bin/rbdev android $pkg --name lt --timeout 240" >/dev/null 2>&1
id=$("$RBDEV" list | grep -E ' lt +' | grep -oE 't-[0-9a-f]{4}' | head -1)
e=$(date +%s.%N); echo "window $id, launch -> window $(python3 -c "print('%.1f' % ($e-$s))") s"
sleep "$secs"
phone_n "tail -n +$((n0 + 1)) $L" > "$TMPDIR/launch.log"
echo "first ${secs}s after launch: HWUI Davey $(grep -c 'HWUI: Davey' "$TMPDIR/launch.log"), Choreographer skipped lines $(grep -c 'Choreographer: Skipped' "$TMPDIR/launch.log")"
grep 'HWUI: Davey' "$TMPDIR/launch.log" | sed -E 's/.*duration=([0-9]+)ms.*/\1/' | sort -n | tr '\n' ' ' | sed 's/^/  Davey ms: /'; echo
grep 'Choreographer: Skipped' "$TMPDIR/launch.log" | sed -E 's/.*Skipped ([0-9]+) frames.*/\1/' | tr '\n' ' ' | sed 's/^/  skipped frames per event: /'; echo
"$RBDEV" shot "$id" "$proj/.work/phone/shots/launch-$id.png" >/dev/null
"$(dirname "$0")/scroll-test.sh" "$id" "$pairs"
[ $close = 1 ] && "$RBDEV" close "$id" >/dev/null || echo "window left open: RBDEV_OWNER=$RBDEV_OWNER $RBDEV close $id"
