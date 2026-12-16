#!/bin/bash
# OPT-IN: run Android apps on THIS desktop. The native sandbox (tools/host/run-native.sh, docs/NATIVE.md) boots the real Android 16 userland
# and every app window appears as a normal Wayland toplevel on YOUR compositor (the one named by $WAYLAND_DISPLAY / --sock): pointer, touch,
# keyboard, scroll wheel and the compositor's text input are forwarded to the app, closing a window force-stops the app. It connects to
# nothing else of your session (no D-Bus, no X11); the sandbox is a rootless user namespace, nothing on the host is configured.
#
#   tools/host/rbandroid-show.sh [options] APK|PACKAGE...
#     APK            installed on the first run (once: the persistent /data keeps it), then launched
#     PACKAGE[/CLASS] launched (must be installed already: an earlier run, or a system app: com.android.settings, com.android.deskclock ...)
#   options
#     --sock PATH      Wayland socket (default $XDG_RUNTIME_DIR/$WAYLAND_DISPLAY)
#     --gfx MODE       software (default: CPU drawing, always works) | vulkan (host GPU through our Mesa radv, see docs/NATIVE.md)
#     --no-net         no network (default: pasta tap in the sandbox: DNS + TCP/UDP of your user, nothing on the host is configured)
#     --size WxH       first size of a window in LOGICAL pixels (default 420x760); any size you resize it to is the app's window (Android gets a
#                      configuration change: screenWidthDp, orientation, ...)
#     --dpi N          Android density per LOGICAL pixel at output scale 1 (default 160: 1 dp = 1 logical pixel, so an app looks like it does on a
#                      phone of the same dp width and buttons are as big as your desktop's). Your output's scale multiplies it (scale 2 = 320 dpi:
#                      the same dp size, twice the pixels, sharp). The Android emulator instead emulates a physical phone (fixed, e.g. 420 dpi)
#     --display WxH@D  same as --size WxH --dpi D
#     --confirm MODE   accept (default): installs, updates and uninstalls an app asks the user to confirm are taken as confirmed (this
#                      desktop has no system install dialog; you are the one clicking Install in F-Droid) | prompt (the shell's dialog; none here yet)
#     --name N         run name = android/work/native-N is the sandbox's run dir (default show-PID); one run at a time (.work/native.lock: a second run waits)
#     --fresh          wipe the persistent /data first (apps installed by earlier runs are gone)
#     --timeout S      stop after S seconds (default: never; Ctrl-C stops it)
#     --send "CMD"     (while a run is up) launch PKG / stop PKG / install /rbs/ext/X.apk in the running sandbox; then exit
#     -v               verbose rbserver log (window, input, SurfaceFlinger)
#   Stop with Ctrl-C (or kill the script): the sandbox, all its processes and its run directory are removed. The first run takes ~3 minutes
#   (package scan of a fresh /data), later runs ~30 s. Logs: android/work/show/show.log
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
# nothing in /tmp (RAM): temp files live under .work/tmp
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
# optimised binaries by default: the debug ones (the stage scripts default) are several times slower (RB_PROFILE=debug to get them)
export RB_PROFILE=${RB_PROFILE:-release}
work=${RB_SHOW_WORK:-$proj/android/work/show}   # RB_SHOW_WORK: a private work dir (own /data, logs, command file) for a second, separate setup
mkdir -p "$work/out"
sock=${XDG_RUNTIME_DIR:-}/${WAYLAND_DISPLAY:-}
gfx=software; net=1; size=420x760; dpi=160; confirm=accept; name=show-$$; fresh=0; timeout=0; verbose=0
apks=(); apps=(); send=
while [ $# -gt 0 ]; do
	case $1 in
	--sock) sock=$2; shift ;;
	--gfx) gfx=$2; shift ;;
	--no-net) net=0 ;;
	--display) size=${2%@*}; dpi=${2#*@}; shift ;;
	--size) size=$2; shift ;;
	--dpi) dpi=$2; shift ;;
	--confirm) confirm=$2; shift ;;
	--name) name=$2; shift ;;
	--fresh) fresh=1 ;;
	--timeout) timeout=$2; shift ;;
	--send) send=$2; shift ;;
	-v) verbose=1 ;;
	-h|--help) sed -n '2,40p' "$0"; exit 0 ;;
	-*) echo "rbandroid-show: unknown option $1" >&2; exit 2 ;;
	*.apk) apks+=("$(realpath "$1")") ;;
	*) apps+=("$1") ;;
	esac
	shift
done
if [ -n "$send" ]; then
	echo "$send" >> "$work/out/cmd"; echo "sent: $send"; exit 0
fi
[ -S "$sock" ] || { echo "rbandroid-show: no Wayland socket at '$sock' (start a Wayland session, or pass --sock PATH)" >&2; exit 2; }
[ ${#apks[@]} -gt 0 ] || [ ${#apps[@]} -gt 0 ] || { echo "rbandroid-show: nothing to show: give an APK or a package (try: com.android.settings)" >&2; exit 2; }

# package name of an APK (aapt2 of the Android SDK)
aapt2=$(ls -d "$HOME"/Android/Sdk/build-tools/*/aapt2 2>/dev/null | sort -V | tail -1)
for a in "${apks[@]}"; do
	pkg=
	[ -n "$aapt2" ] && pkg=$("$aapt2" dump packagename "$a" 2>/dev/null)
	[ -n "$pkg" ] || { echo "rbandroid-show: cannot read the package name of $a (aapt2 of the Android SDK build-tools is needed)" >&2; exit 2; }
	apps+=("$pkg")
done
# --app order must follow the APK order (stage 9 matches the i-th --app to the i-th APK); packages without an APK come after
case $gfx in software|vulkan) ;; *) echo "rbandroid-show: --gfx software|vulkan" >&2; exit 2 ;; esac

gpu=0; gfxargs=(--gfx software); add=()
if [ "$gfx" = vulkan ]; then
	gpu=1; gfxargs=(--gfx vulkan --vendor-overlay /rbs/vendor-mesa)
	[ -f "$proj/android/mesa/out/x86_64/vendor/lib64/hw/vulkan.radv.so" ] || { echo "rbandroid-show: the Mesa build is missing: android/mesa/build.sh x86_64" >&2; exit 2; }
	add=("$proj/android/mesa/out/x86_64/vendor:/rbs/vendor-mesa")
fi
[ "$fresh" = 1 ] && fresharg=(--fresh-data) || fresharg=()
case $size in [0-9]*x[0-9]*) ;; *) echo "rbandroid-show: --size WxH (logical pixels)" >&2; exit 2 ;; esac
case $dpi in ''|*[!0-9]*) echo "rbandroid-show: --dpi N" >&2; exit 2 ;; esac
case $confirm in accept|prompt) ;; *) echo "rbandroid-show: --confirm accept|prompt" >&2; exit 2 ;; esac
rbargs=(--rbserver-arg --wayland --rbserver-arg --display --rbserver-arg "$size@$dpi" --rbserver-arg --confirm --rbserver-arg "$confirm")
[ "$verbose" = 1 ] || rbargs+=(--rbserver-arg --quiet)
# RB_SHOW_EXTRA="--sf-debug ..." : extra rbserver arguments (debugging)
[ -n "${RB_SHOW_EXTRA:-}" ] && for x in $RB_SHOW_EXTRA; do rbargs+=(--rbserver-arg "$x"); done
for a in "${apps[@]}"; do rbargs+=(--app "$a"); done

echo "rbandroid-show: Android on $sock  (gfx $gfx, net $([ $net = 1 ] && echo pasta || echo none), apps ${apps[*]}); Ctrl-C stops everything"
rm -f "$work/out/cmd"; : > "$work/out/cmd"

# run-stage.sh builds what is missing, then runs rbnative; it is a child so that Ctrl-C reaches rbnative (which kills the whole sandbox)
RB_RUNNER=native RB_NATIVE_GPU=$gpu RB_NET=$net RB_NATIVE_DATA=1 RB_STAGE_WORK=$work RB_OUT_DIR=$work/out RB_NATIVE_NAME=$name \
	RB_NATIVE_WAYLAND=$sock RB_NATIVE_ADD="${add[*]:-}" RBVM_TIMEOUT=$timeout RB_EXT_APKS="${apks[*]:-}" \
	"$proj/tools/android/boot/run-stage.sh" 9 "${fresharg[@]}" -- "${gfxargs[@]}" "${rbargs[@]}" >"$work/show-$name.log" 2>&1 &
ln -sf "show-$name.log" "$work/show.log"
pid=$!
down() {
	trap '' INT TERM
	echo; echo "rbandroid-show: stopping ..."
	kill -TERM "$pid" 2>/dev/null
	for _ in $(seq 1 100); do kill -0 "$pid" 2>/dev/null || break; sleep 0.2; done
	kill -KILL "$pid" 2>/dev/null
	# a SIGKILLed supervisor leaves its run dir behind: the janitor (re-enters the user namespace) removes it
	"$here/run-native.sh" --clean "$name" >/dev/null 2>&1
	echo "rbandroid-show: done (log: $work/show-$name.log)"
}
trap 'down; exit 130' INT TERM
trap down EXIT
# progress: tell the user when the apps are up
( while kill -0 "$pid" 2>/dev/null; do
	if grep -q "SHOW READY" "$work/show-$name.log" 2>/dev/null; then echo "rbandroid-show: ready: $(grep -o 'SHOW READY.*' "$work/show-$name.log" | head -1)"; break; fi
	sleep 2
done ) &
wait "$pid"
rc=$?
trap - EXIT
down
exit $rc
