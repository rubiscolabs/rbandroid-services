#!/bin/bash
# Tests of the desktop windows (tools/host/rbandroid-show.sh) on a PRIVATE headless sway: never your own display. Needs android/work/wltools
# (sway + grim + wlroots unpacked from the Fedora rpms, see docs/NATIVE.md) and `cargo build --release -p rbwayland` (rbwl-inject).
#
#   tools/host/sway-test.sh up                     start the private sway (headless 1280x800) and the pointer/keyboard injector
#   tools/host/sway-test.sh show NAME [show args]  start tools/host/rbandroid-show.sh on it (RB_WLSTATS=1: frame percentiles in the log), wait until ready
#   tools/host/sway-test.sh popups NAME            click through the RbProbe app's menu, dialog, PopupWindow and spinner; each must hit its item
#                                                  (the app logs "RBPROBE: click ..."); exit 1 on a miss. Run `show NAME .../probe.apk` first.
#   tools/host/sway-test.sh scroll NAME [N MS]     N mouse-wheel detents MS apart over the window: frame-commit percentiles + CPU of the sandbox
#   tools/host/sway-test.sh resize NAME            resize the window, expect `configChanged` with the new dp size in RbProbe's log
#   tools/host/sway-test.sh scale NAME N           set the output scale (1, 2, 1.5 ...) and show the density / size the app got
#   tools/host/sway-test.sh shot FILE              grim screenshot of the whole private output
#   tools/host/sway-test.sh down                   stop the show run(s), the injector and sway
# The probe app: tools/android/boot/build-apk.sh android/work/probe probe  ->  android/work/probe/probe.apk
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
W=$proj/android/work/wltools
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
sock=$proj/.work/s/wayland-1           # a short path to the socket of the private sway (sockaddr_un is limited to 107 bytes)
log() { echo "$proj/android/work/show/show-$1.log"; }
inj() { printf '%s\n' "$@" > "$W/inject.fifo"; }
tree() { "$W/in-ns.sh" swaymsg -t get_tree 2>/dev/null; }

case ${1:-} in
up)
	mkdir -p "$proj/.work"; ln -sfn "$W/xdg" "$proj/.work/s"
	if [ ! -S "$W/xdg/wayland-1" ]; then (nohup "$W/run-sway.sh" > "$W/sway.log" 2>&1 &); for _ in $(seq 1 20); do [ -S "$W/xdg/wayland-1" ] && break; sleep 0.5; done; fi
	[ -S "$W/xdg/wayland-1" ] || { echo "sway-test: the private sway did not start (see $W/sway.log)" >&2; exit 1; }
	pgrep -f "rbwl-inject --socket $sock" >/dev/null || {
		rm -f "$W/inject.fifo"; mkfifo "$W/inject.fifo"
		(nohup sh -c "tail -f $W/inject.fifo | $proj/target/release/rbwl-inject --socket $sock --size 1280x800" > "$W/inject.log" 2>&1 &)
		sleep 1
	}
	echo "sway-test: up (socket $sock)" ;;
show)
	n=$2; shift 2
	RB_WLSTATS=1 setsid nohup "$here/rbandroid-show.sh" --sock "$sock" --name "$n" --timeout 1800 --gfx vulkan -v "$@" > "$proj/android/work/agent/show-$n.out" 2>&1 &
	for _ in $(seq 1 120); do grep -q "SHOW READY" "$(log "$n")" 2>/dev/null && break; sleep 2; done
	sleep 4; grep -o "SHOW READY.*" "$(log "$n")" | head -1 ;;
popups)
	L=$(log "$2"); fail=0
	# window at (430,20) 420x760 logical on the 1280x800 output; the probe's buttons are bottom right (MENU 800,612  DIALOG 800,660  POPUP 800,708  spinner 800,756)
	step() { # description, expected log line ("" = just open it), unused, x, y
		local n0; n0=$(wc -l < "$L"); inj "move $4 $5" click; sleep 1.8
		[ -z "$2" ] && { echo "     $1"; return; }
		if tail -n +$n0 "$L" | grep -q "RBPROBE: $2"; then echo "ok   $1 -> $2"; else echo "FAIL $1: expected '$2'"; fail=1; fi
	}
	step "open the menu"       ""                      "" 800 612
	step "click menu item 3"   "click menu item 3"     "" 700 516
	step "open the dialog"     ""                      "" 800 660
	step "click dialog OK"     "click dialog OK"       "" 779 451
	step "open the popup"      ""                      "" 800 708
	step "click popup button 1" "click popup button 1" "" 750 756
	step "open the spinner"    ""                      "" 800 756
	step "click spinner item 3" "click spinner item 2" "" 775 660
	exit $fail ;;
scroll)
	n=$2; N=${3:-250}; MS=${4:-16}; L=$(log "$n")
	inj "move 640 400"; sleep 2; n0=$(wc -l < "$L")
	inj "scrolls 1 $N $MS"; sleep 0.5
	python3 "$here/perf-show.py" --secs "$(python3 -c "print($N*$MS/1000-0.5)")" --name "$n" --top 6
	sleep 2.5; tail -n +$n0 "$L" | grep "rbwayland: frames" | tail -3 | cut -c1-260 ;;
resize)
	L=$(log "$2"); n0=$(wc -l < "$L")
	"$W/in-ns.sh" swaymsg '[app_id="android.*"] resize set width 640 px height 420 px' >/dev/null; sleep 2
	tail -n +$n0 "$L" | grep -E "RBPROBE: configChanged|window_size: task" | cut -c1-300 ;;
scale)
	L=$(log "$2"); n0=$(wc -l < "$L")
	"$W/in-ns.sh" swaymsg "output HEADLESS-1 scale $3" >/dev/null; sleep 3
	tail -n +$n0 "$L" | grep -E "RBPROBE: configChanged|window_size: (task|display)" | cut -c1-300 ;;
shot) "$W/in-ns.sh" grim "$2" ;;
down)
	for p in $(pgrep -x "rbandroid-show."); do kill -TERM "$p"; done
	for _ in $(seq 1 40); do pgrep -x "rbandroid-show." >/dev/null || break; sleep 0.5; done
	pkill -f "rbwl-inject --socket $sock" 2>/dev/null; pkill -f "tail -f $W/inject.fifo" 2>/dev/null
	"$W/in-ns.sh" swaymsg exit >/dev/null 2>&1 || true ;;
*) sed -n '2,20p' "$0"; exit 2 ;;
esac
