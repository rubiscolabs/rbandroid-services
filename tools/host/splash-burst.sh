#!/bin/bash
# A screenshot burst of the PRIVATE headless sway (never your display) from the moment an app is launched until its first frame, to look for
# frames in which the window is transparent (the starting window / splash screen must cover the whole time). Docs: docs/NATIVE.md "Starting windows".
#
#   tools/host/splash-burst.sh OUTDIR SECS [launch CMD...]
#
# Needs the private sway of tools/host/sway-test.sh (RB_WLTOOLS / RB_WLLINK as there) and `swaybg` (the rpm unpacked into $RB_WLTOOLS/swaybg-root, like
# the other tools, see docs/NATIVE.md): it paints the output magenta (#ff00ff) as a client of that sway (pid in $RB_WLTOOLS/swaybg.pid; stop it with
# `kill $(cat $RB_WLTOOLS/swaybg.pid)`), so a window pixel that lets the desktop show through is magenta (sway alone has no background: black). Takes `grim` ppm frames as fast as it can for SECS seconds and writes
# OUTDIR/fNNNN.ppm, OUTDIR/times.txt (`index epoch-seconds`) and OUTDIR/windows.txt (`epoch-seconds number-of-android-toplevels`); `launch CMD...` runs CMD (e.g. `tools/host/rbandroid-show.sh --send "launch PKG"`)
# right after the first frame and writes its start time to OUTDIR/launch.txt. Analyse with tools/host/splash-analyze.py OUTDIR.
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
W=${RB_WLTOOLS:-$proj/android/work/wltools}
out=$1; secs=$2; shift 2
mkdir -p "$out"; rm -f "$out"/f*.ppm "$out"/times.txt "$out"/launch.txt "$out"/windows.txt
if [ -x "$W/swaybg-root/usr/bin/swaybg" ] && ! { [ -s "$W/swaybg.pid" ] && kill -0 "$(cat "$W/swaybg.pid")" 2>/dev/null; }; then
	(setsid nohup "$W/in-ns.sh" "$W/swaybg-root/usr/bin/swaybg" -c '#ff00ff' > "$W/swaybg.log" 2>&1 & echo $! > "$W/swaybg.pid"); sleep 1
fi
if [ "${1:-}" = launch ]; then
	shift
	( sleep 1; date +%s.%N > "$out/launch.txt"; "$@" > "$out/launch.out" 2>&1 ) &
fi
# in parallel, every ~150 ms: is there an Android toplevel in the sway tree (so a see-through window can be told from no window at all)?
"$W/in-ns.sh" bash -c 'd=$1; end=$((SECONDS+$2)); while [ $SECONDS -lt $end ]; do echo "$(date +%s.%N) $(swaymsg -t get_tree 2>/dev/null | grep -c "\"app_id\": \"android\.")" >> "$d/windows.txt"; sleep 0.1; done' x "$out" "$secs" &
"$W/in-ns.sh" bash -c 'd=$1; end=$((SECONDS+$2)); i=0
while [ $SECONDS -lt $end ]; do t=$(date +%s.%N); grim -t ppm "$d/f$(printf %04d $i).ppm" 2>/dev/null; echo "$i $t" >> "$d/times.txt"; i=$((i+1)); done
swaymsg -t get_tree > "$d/tree.json"' x "$out" "$secs"
wait
echo "splash-burst: $(wc -l < "$out/times.txt") frames in $out"
