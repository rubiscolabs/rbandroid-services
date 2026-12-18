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
#   tools/host/sway-test.sh capture NAME           pointer capture (docs/NATIVE.md "Pointer capture"): relative motion, buttons, Esc, Ctrl+Alt+G and re-lock, checked in the RbCapture app's
#                                                  log; exit 1 on a miss. Run `show NAME .../capture.apk` first (tools/android/boot/build-apk.sh android/work/capture capture), no other window on top of it.
#   tools/host/sway-test.sh ime NAME              soft keyboard rules (docs/core/rbime.md 11): taps on the RbProbe app's non-editable parts (board, buttons, menu, dialog, popup,
#                                                  spinner) must never show the keyboard, a tap on its EditText shows it once, a tap on the board afterwards keeps it, Back hides it;
#                                                  counts "SHOW keyboard" / "hide keyboard" of the run's log (needs `show NAME` with -v, the LogKeyboard); exit 1 on a miss.
#                                                  Run `show NAME .../probe.apk` first, no other window on top of it.
#   tools/host/sway-test.sh demo [rbwl-demo args]  window chrome WITHOUT Android: rbwl-demo (a stand-in app, same presenter) with forced client-side decorations
#                                                  (RB_WL_DECORATION=client): title bar, drag / resize / maximize / close; prints its sizes and input events
#   tools/host/sway-test.sh drag X0 Y0 X1 Y1 [STEPS MS]  left button down at X0 Y0, interpolated moves, up at X1 Y1 (a title bar drag, an edge or corner resize)
#   tools/host/sway-test.sh inject CMD...          raw rbwl-inject commands ("move 827 20" "click" "dblclick" "rclick" ...)
#   tools/host/sway-test.sh insets CMD...          send a line to the running show's insets control: rotation DEG | keyboard PX | transient show|hide | profile NAME
#   tools/host/sway-test.sh rotate NAME DEG        turn the phone: insets control `rotation DEG` + the window turned like the phone's (420x760 <-> 760x420 logical)
#   tools/host/sway-test.sh shot FILE              grim screenshot of the whole private output
#   tools/host/sway-test.sh down                   stop the show run(s), the injector and sway
# The probe app: tools/android/boot/build-apk.sh android/work/probe probe  ->  android/work/probe/probe.apk
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
W=${RB_WLTOOLS:-$proj/android/work/wltools}      # RB_WLTOOLS: a private copy of the tools dir (own sway + socket) when others test too
lnk=${RB_WLLINK:-s}
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
sock=$proj/.work/$lnk/wayland-1           # a short path to the socket of the private sway (sockaddr_un is limited to 107 bytes)
log() { echo "${RB_SHOW_WORK:-$proj/android/work/show}/show-$1.log"; }
inj() { printf '%s\n' "$@" > "$W/inject.fifo"; }
tree() { "$W/in-ns.sh" swaymsg -t get_tree 2>/dev/null; }

case ${1:-} in
up)
	mkdir -p "$proj/.work"; ln -sfn "$W/xdg" "$proj/.work/$lnk"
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
ime)
	L=$(log "$2"); fail=0; [ -f "$L" ] || { echo "sway-test: no log $L (RB_SHOW_WORK?)" >&2; exit 2; }
	# window at (430,20) 420x760 logical; the probe's EditText is bottom left (560,757), the buttons bottom right (MENU 800,612  DIALOG 800,660  POPUP 800,708  spinner 800,756)
	cnt() { tail -n +$((n0+1)) "$L" | grep -c "$1"; }
	step() { # description, x, y, expected SHOW count, expected hide count ("-" = any)
		n0=$(wc -l < "$L"); inj "move $2 $3" click; sleep 2.2
		local s h; s=$(cnt "ime: SHOW keyboard"); h=$(cnt "ime: hide keyboard")
		if [ "$s" = "$4" ] && { [ "$5" = "-" ] || [ "$h" = "$5" ]; }; then echo "ok   $1 (SHOW $s, hide $h)"; else echo "FAIL $1: SHOW $s (expected $4), hide $h (expected $5)"; fail=1; fi
	}
	key() { n0=$(wc -l < "$L"); inj "key $2"; sleep 2; local s h; s=$(cnt "ime: SHOW keyboard"); h=$(cnt "ime: hide keyboard")
		if [ "$s" = "$3" ] && [ "$h" -ge "$4" ]; then echo "ok   $1 (SHOW $s, hide $h)"; else echo "FAIL $1: SHOW $s (expected $3), hide $h (expected >= $4)"; fail=1; fi
	}
	step "tap the board"                       640 300 0 0
	step "tap the board again"                 520 450 0 0
	step "tap the board a third time"          700 180 0 0
	step "open the menu"                       800 612 0 -
	step "click menu item 3"                   700 516 0 -
	step "open the dialog"                     800 660 0 -
	step "click dialog OK"                     779 451 0 -
	step "open the popup"                      800 708 0 -
	step "click popup button 1"                750 756 0 -
	key  "Back closes the popup (it keeps the focus until then)" 1 0 0
	step "tap the board after the windows"     640 300 0 0
	step "tap the EditText: the keyboard"      560 757 1 -
	step "tap the board: it stays up"          640 300 0 0
	step "tap the board again: it stays up"    520 450 0 0
	key  "Back puts it away"                   1 0 1
	step "tap the board after that"            640 300 0 0
	exit $fail ;;
demo)
	shift; pkill -x rbwl-demo 2>/dev/null
	RB_WL_DECORATION=${RB_WL_DECORATION:-client} setsid nohup "$proj/target/release/rbwl-demo" --socket "$sock" "$@" > "$proj/android/work/agent/demo.out" 2>&1 &
	sleep 2; head -5 "$proj/android/work/agent/demo.out" ;;
capture)
	L=$(log "$2"); fail=0; [ -f "$L" ] || { echo "sway-test: no log $L (RB_SHOW_WORK?)" >&2; exit 2; }; n0=$(wc -l < "$L")
	new() { tail -n +$((n0+1)) "$L" | grep "RBCAPTURE" | cut -d: -f2- ; }
	chk() { # description, grep pattern (of the lines since the last mark)
		if new | grep -qE "$2"; then echo "ok   $1"; else echo "FAIL $1: expected /$2/"; fail=1; fi
	}
	not() { if new | grep -qE "$2"; then echo "FAIL $1: found /$2/"; fail=1; else echo "ok   $1"; fi; }
	mark() { n0=$(wc -l < "$L"); }
	sumof() { new | grep -E "event source=0x20004 action=ACTION_MOVE" | tail -1 | grep -o "sum=[-0-9.]*,[-0-9.]*" ; }
	inj "move 640 400"; sleep 1; inj "click"; sleep 2
	chk "click asks for the capture, the window is told" "capture has=true hasPointerCapture=true"
	chk "the mouse became SOURCE_MOUSE_RELATIVE (0x20004)" "device 3 changed .*sources=0x20004 relative=true"
	mark; inj "rels 5 -2 20 20"; sleep 1.5
	chk "relative motion arrives as SOURCE_MOUSE_RELATIVE moves" "event source=0x20004 action=ACTION_MOVE"
	[ "$(sumof)" = "sum=100.0,-40.0" ] && echo "ok   the deltas add up to the injected 20 x (5,-2) = (100,-40)" || { echo "FAIL deltas: $(sumof) (expected sum=100.0,-40.0)"; fail=1; }
	mark; inj "click"; sleep 1
	chk "a captured left click is DOWN / BUTTON_PRESS of the relative source" "event source=0x20004 action=ACTION_DOWN .*buttons=1"
	mark; inj "scroll 1"; sleep 0.8
	chk "the wheel is ACTION_SCROLL" "event source=0x20004 action=ACTION_SCROLL .*scroll=-1.0"
	mark; inj "keydown 29" "keydown 56" "key 34" "keyup 56" "keyup 29"; sleep 0.8; inj "rels 5 5 10 20"; sleep 1
	not "Ctrl+Alt+G frees the pointer: no motion reaches the app" "action=ACTION_MOVE"
	not "and the G is not the app's" "key down KEYCODE_G"
	mark; inj "click"; sleep 1; inj "rels 3 3 5 20"; sleep 1
	chk "the next click locks again and motion is back" "event source=0x20004 action=ACTION_MOVE"
	not "that click did not reach the app" "action=ACTION_DOWN"
	mark; inj "key 1"; sleep 1.2
	chk "Esc: the app releases the capture" "capture has=false"
	chk "the mouse is a plain mouse again (0x2002)" "device 3 changed .*sources=0x2002 relative=false"
	mark; inj "rel 20 20"; sleep 0.8
	chk "absolute hover events again, the cursor moved" "absolute source=0x2002 action=ACTION_HOVER"
	exit $fail ;;
drag) shift; inj "drag $*" ;;
inject) shift; inj "$@" ;;
insets) shift; "$here/rbandroid-show.sh" --insets-send "$*" ;;
rotate)
	L=$(log "$2"); n0=$(wc -l < "$L"); deg=$3
	case $deg in 90|270) wh="760 px height 420" ;; *) wh="420 px height 760" ;; esac
	"$here/rbandroid-show.sh" --insets-send "rotation $deg" >/dev/null; sleep 0.5
	"$W/in-ns.sh" swaymsg "[app_id=\"android.*\"] resize set width $wh px" >/dev/null; sleep 2.5
	tail -n +$n0 "$L" | grep -E "insets: rotation|RBPROBE: (configChanged|insets)" | cut -c1-400 ;;
shot) "$W/in-ns.sh" grim "$2" ;;
down)
	# only the test runs on THIS script's private sway socket: never a session on the user's real display
	mine() { for p in $(pgrep -x "rbandroid-show."); do tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -q -- "--sock $sock" && echo "$p"; done; }
	for p in $(mine); do kill -TERM "$p"; done
	for _ in $(seq 1 40); do [ -z "$(mine)" ] && break; sleep 0.5; done
	pkill -x rbwl-demo 2>/dev/null
	pkill -f "rbwl-inject --socket $sock" 2>/dev/null; pkill -f "tail -f $W/inject.fifo" 2>/dev/null
	"$W/in-ns.sh" swaymsg exit >/dev/null 2>&1 || true ;;
*) sed -n '2,20p' "$0"; exit 2 ;;
esac
