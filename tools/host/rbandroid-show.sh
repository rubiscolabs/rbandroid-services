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
#     --gfx MODE       vulkan (default: host GPU through our Mesa radv, see docs/NATIVE.md) | software (CPU drawing; apps that need GL abort)
#     --audio MODE     null (default: audioserver + our audio HAL, samples discarded: silence, nothing reaches your speakers) | off (no audioserver) | wav:DIR (record)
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
#     --install-bundle P  a split-APK bundle (a directory of base.apk + split_*.apk, or .apkm / .xapk / .apks) installed as ONE package-installer session on
#                      the first run (like an APK argument; the package is launched). Only the ABI split of this machine is installed (`--all-splits` for all)
#     --abi A,B        wanted ABIs of a bundle, best first (default: x86_64,x86 here)
#     --send "CMD"     (while a run is up) launch PKG / stop PKG / install FILE.apk / install-multiple BASE.apk SPLIT.apk... / install-bundle DIR|X.apkm in the
#                      running sandbox (paths on THIS machine are copied in; /rbs/ext/... paths are used as given); then exit
#     --insets PROFILE the system bars / notch / rounded corners / gesture edges the apps get as WindowInsets: desktop (default: none, a window has no system bars
#                      inside its content), phone (the OnePlus 6T profile: status bar over the notch, gesture handle, scaled to the window's dp), file:PATH
#                      (docs/core/rbwm.md "Shell insets"), shell (what the Rubisco shell says: RBC_SAFE_AREA...)
#     --insets-debug   tint the bars (red), gesture handle (blue), back-gesture edges (orange), keyboard (green) and cutout (black) on every window
#     --insets-send "C" (while a run is up) rotation DEG | keyboard PX | transient show|hide | profile NAME  (the insets control file); then exit
#     --bridges        the desktop bridges (docs/core/desktop-bridges.md), OPT-IN because they reach into your session: the clipboard (when the compositor
#                      offers data-control, or while an Android window has the focus), Linux apps as targets of Android's open-with / share (your session
#                      bus: org.freedesktop.portal OpenURI, systemd --user), Android media sessions as MPRIS players on your session bus, and your
#                      Documents / Downloads / Pictures / Music / Videos in Android's document picker (read-write; RB_FILES_ROOTS="id=/path:ro,..." narrows it)
#     --send-open PKG URI...  (while a run is up) open the URIs in that Android app (the Exec= of the entries `--desktop-entries` mirrors)
#     --desktop-entries  while it runs, mirror a `.desktop` entry (name + icon) of every Android app into ~/.local/share/applications as
#                      android.<package>.desktop = the window's app id, so GNOME's dash / alt-tab / overview show the app's name and icon;
#                      removed again when the script ends (default: nothing is written outside this project)
#     -v               verbose rbserver log (window, input, SurfaceFlinger)
#   Window chrome (docs/NATIVE.md "Window chrome"): GNOME draws no title bars for these windows, so they get their own (title = the app's
#   label, minimize / maximize / close, drag, edge and corner resize). RB_WL_DECORATION=client|server|none|auto picks who draws them
#   (default auto: the compositor's when it offers xdg-decoration, ours otherwise), RB_WL_THEME=dark|light the colours.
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
audio=null; gfx=vulkan; net=1; size=420x760; dpi=160; confirm=accept; name=show-$$; fresh=0; timeout=0; verbose=0; entries=0; bridges=0; sendopen=
insets=; insets_debug=0; insets_send=; apks=(); apps=(); send=; bundles=(); bundleapps=(); abi=; allsplits=0
while [ $# -gt 0 ]; do
	case $1 in
	--sock) sock=$2; shift ;;
	--gfx) gfx=$2; shift ;;
	--audio) audio=$2; shift ;;
	--no-net) net=0 ;;
	--display) size=${2%@*}; dpi=${2#*@}; shift ;;
	--size) size=$2; shift ;;
	--dpi) dpi=$2; shift ;;
	--confirm) confirm=$2; shift ;;
	--name) name=$2; shift ;;
	--fresh) fresh=1 ;;
	--timeout) timeout=$2; shift ;;
	--send) send=$2; shift ;;
	--insets) insets=$2; shift ;;
	--insets-debug) insets_debug=1 ;;
	--insets-send) insets_send=$2; shift ;;
	--desktop-entries) entries=1 ;;
	--bridges) bridges=1 ;;
	--send-open) pkg=$2; shift 2; for u in "$@"; do echo "open $pkg $u" >> "$work/out/cmd"; done; echo "sent: open $pkg $*"; exit 0 ;;
	--install-bundle) bundles+=("$(realpath "$2")"); shift ;;
	--abi) abi=$2; shift ;;
	--all-splits) allsplits=1 ;;
	-v) verbose=1 ;;
	-h|--help) sed -n '2,40p' "$0"; exit 0 ;;
	-*) echo "rbandroid-show: unknown option $1" >&2; exit 2 ;;
	*.apk) apks+=("$(realpath "$1")") ;;
	*) apps+=("$1") ;;
	esac
	shift
done
if [ -n "$insets_send" ]; then echo "$insets_send" >> "$work/out/insets-ctl"; echo "sent to the insets control: $insets_send"; exit 0; fi
if [ -n "$send" ]; then
	# host paths named by install / install-multiple / install-bundle are copied into the live /rbs/ext (= $work/ext) of the running sandbox
	read -ra w <<< "$send"
	case ${w[0]:-} in
	install|install-multiple|install-bundle)
		d=$work/ext/send/$$; mkdir -p "$d"; out=("${w[0]}")
		for x in "${w[@]:1}"; do
			if [ -e "$x" ] && [[ $x != /rbs/* ]]; then cp -r --reflink=auto "$x" "$d/"; out+=("/rbs/ext/send/$$/$(basename "$x")"); else out+=("$x"); fi
		done
		send="${out[*]}" ;;
	esac
	echo "$send" >> "$work/out/cmd"; echo "sent: $send"; exit 0
fi
[ -S "$sock" ] || { echo "rbandroid-show: no Wayland socket at '$sock' (start a Wayland session, or pass --sock PATH)" >&2; exit 2; }
[ ${#apks[@]} -gt 0 ] || [ ${#apps[@]} -gt 0 ] || [ ${#bundles[@]} -gt 0 ] || { echo "rbandroid-show: nothing to show: give an APK or a package (try: com.android.settings)" >&2; exit 2; }

# package name of an APK (aapt2 of the Android SDK)
aapt2=$(ls -d "$HOME"/Android/Sdk/build-tools/*/aapt2 2>/dev/null | sort -V | tail -1)
for a in "${apks[@]}"; do
	pkg=
	[ -n "$aapt2" ] && pkg=$("$aapt2" dump packagename "$a" 2>/dev/null)
	[ -n "$pkg" ] || { echo "rbandroid-show: cannot read the package name of $a (aapt2 of the Android SDK build-tools is needed)" >&2; exit 2; }
	apps+=("$pkg")
done
# package name of a bundle: the first APK inside (a directory) or `pname` / `package_name` of the bundle's own json, else the first APK entry
for b in "${bundles[@]}"; do
	pkg=$(python3 -I - "$b" "${aapt2:-}" <<'PYEOF'
import sys, os, json, zipfile, subprocess, tempfile, shutil
b, aapt2 = sys.argv[1], sys.argv[2]
def pkg_of(apk):
    return subprocess.run([aapt2, "dump", "packagename", apk], capture_output=True, text=True).stdout.strip() if aapt2 else ""
if os.path.isdir(b):
    j = os.path.join(b, "info.json")
    if os.path.exists(j):
        try: print(json.load(open(j))["pname"]); sys.exit(0)
        except Exception: pass
    for f in sorted(os.listdir(b)):
        if f.endswith(".apk"): print(pkg_of(os.path.join(b, f))); sys.exit(0)
else:
    z = zipfile.ZipFile(b)
    for jn, key in (("info.json", "pname"), ("manifest.json", "package_name")):
        if jn in z.namelist():
            try: print(json.loads(z.read(jn))[key]); sys.exit(0)
            except Exception: pass
    for n in z.namelist():
        if n.endswith(".apk"):
            d = tempfile.mkdtemp(); p = os.path.join(d, "x.apk"); open(p, "wb").write(z.read(n)); print(pkg_of(p)); shutil.rmtree(d); sys.exit(0)
PYEOF
)
	[ -n "$pkg" ] || { echo "rbandroid-show: cannot read the package name of the bundle $b (aapt2 of the Android SDK build-tools is needed)" >&2; exit 2; }
	bundleapps+=("$pkg")
done
apps+=("${bundleapps[@]}")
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
# the device says what it is (Rubisco Phone), not "sdk_gphone64_x86_64" / ranchu / qemu of the emulator image it is built from (crates/rbinit/src/identity.rs)
rbargs=(--identity rubisco --hwservicemanager --rbserver-arg --wayland --rbserver-arg --display --rbserver-arg "$size@$dpi" --rbserver-arg --confirm --rbserver-arg "$confirm")
[ "$verbose" = 1 ] || rbargs+=(--rbserver-arg --quiet)
# RB_SHOW_EXTRA="--sf-debug ..." : extra rbserver arguments (debugging)
[ -n "${RB_SHOW_EXTRA:-}" ] && for x in $RB_SHOW_EXTRA; do rbargs+=(--rbserver-arg "$x"); done
[ "$entries" = 1 ] && rbargs+=(--rbserver-arg --desktop-dir --rbserver-arg /out/desktop)
if [ "$bridges" = 1 ]; then
	# the session bus socket, the host's applications (open-with targets), and the XDG directories the picker shows
	bus=${DBUS_SESSION_BUS_ADDRESS:-unix:path=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/bus}; bus=${bus#unix:path=}; bus=${bus%%,*}
	if [ -S "$bus" ]; then
		add+=("$bus:/rbs/hostbus"); rbargs+=(--rbserver-env "RB_DESK_BUS=unix:path=/rbs/hostbus")
	else echo "rbandroid-show: --bridges: no session bus at $bus (open-with, MPRIS: off)" >&2; fi
	[ -d "${XDG_DATA_HOME:-$HOME/.local/share}/applications" ] && { add+=("${XDG_DATA_HOME:-$HOME/.local/share}:/rbs/hostdata:ro"); rbargs+=(--rbserver-env "XDG_DATA_HOME=/rbs/hostdata"); }
	rbargs+=(--rbserver-env "XDG_CURRENT_DESKTOP=${XDG_CURRENT_DESKTOP:-Rubisco}" --rbserver-env "HOME=/rbs/nohome")
	roots=${RB_FILES_ROOTS:-}
	if [ -z "$roots" ]; then
		ud=$HOME/.config/user-dirs.dirs
		for kv in documents:DOCUMENTS:Documents downloads:DOWNLOAD:Downloads pictures:PICTURES:Pictures music:MUSIC:Music videos:VIDEOS:Videos; do
			id=${kv%%:*}; r=${kv#*:}; key=XDG_${r%%:*}_DIR; def=${kv##*:}
			d=$(grep "^$key=" "$ud" 2>/dev/null | head -1 | cut -d= -f2- | tr -d '"'); d=${d//\$HOME/$HOME}; [ -n "$d" ] || d=$HOME/$def
			[ -d "$d" ] && [ "$d" != "$HOME" ] && { add+=("$d:/rbfiles/$id:rw"); roots+="${roots:+,}$id=/rbfiles/$id:rw"; }
		done
	fi
	[ -n "$roots" ] && rbargs+=(--rbserver-env "RB_FILES_ROOTS=$roots")
	echo "rbandroid-show: bridges on (files: ${roots:-none}; bus: $bus)"
fi
[ -n "$insets" ] || insets=desktop   # explicit: a desktop window never gets a notch, whatever its size (rbserver's default guesses a phone from a tall display)
if [ -n "$insets" ]; then
	case $insets in file:*) f=${insets#file:}; mkdir -p "$work/ext"; cp "$f" "$work/ext/insets-profile" && insets=file:/rbs/ext/insets-profile ;; esac
	rbargs+=(--rbserver-arg --insets-profile --rbserver-arg "$insets")
fi
[ "$insets_debug" = 1 ] && rbargs+=(--rbserver-arg --insets-debug)
: > "$work/out/insets-ctl"; rbargs+=(--rbserver-arg --insets-ctl --rbserver-arg /out/insets-ctl)
for a in "${apps[@]}"; do rbargs+=(--app "$a"); done
[ -n "$abi" ] && rbargs+=(--install-arg --abi --install-arg "$abi")
[ "$allsplits" = 1 ] && rbargs+=(--install-arg --all-splits)

echo "rbandroid-show: Android on $sock  (gfx $gfx, net $([ $net = 1 ] && echo pasta || echo none), apps ${apps[*]}); Ctrl-C stops everything"
rm -f "$work/out/cmd"; : > "$work/out/cmd"

# run-stage.sh builds what is missing, then runs rbnative; it is a child so that Ctrl-C reaches rbnative (which kills the whole sandbox)
RB_RUNNER=native RB_NATIVE_GPU=$gpu RB_NET=$net RB_NATIVE_DATA=1 RB_STAGE_WORK=$work RB_OUT_DIR=$work/out RB_NATIVE_NAME=$name \
	RB_NATIVE_WAYLAND=$sock RB_NATIVE_ADD="${add[*]:-}" RBVM_TIMEOUT=$timeout RB_EXT_APKS="${apks[*]:-}" RB_EXT_BUNDLES="${bundles[*]:-}" RB_AUDIO=$audio \
	"$proj/tools/android/boot/run-stage.sh" 9 "${fresharg[@]}" -- "${gfxargs[@]}" "${rbargs[@]}" >"$work/show-$name.log" 2>&1 &
ln -sf "show-$name.log" "$work/show.log"
pid=$!
# --desktop-entries: the run's .desktop entries (name + icon, app id android.<package>), mirrored with this side's paths while it runs
appsdir=${XDG_DATA_HOME:-$HOME/.local/share}/applications
mirror_list=$work/out/desktop-installed.list
mirror_entries() {
	local src=$work/out/desktop/applications f n pkg
	[ -d "$src" ] || return 0
	for f in "$src"/*.desktop; do
		[ -f "$f" ] || continue
		n=$(basename "$f"); pkg=${n#android.}; pkg=${pkg%.desktop}
		# Exec starts the app in the running sandbox; Icon names the file as this side sees it
		sed -e "s|^Exec=.*%U.*|Exec=$here/rbandroid-show.sh --send-open $pkg %U|" -e "s|^Exec=\(.*\)\$|Exec=\1|" -e "/^Exec=.*--send-open/!s|^Exec=.*|Exec=$here/rbandroid-show.sh --send \"launch $pkg\"|" \
			-e "s|^Icon=\(.*\)/\([^/]*\)$|Icon=$work/out/desktop/icons/\2|" "$f" > "$appsdir/.$n.tmp" 2>/dev/null || continue
		if ! cmp -s "$appsdir/.$n.tmp" "$appsdir/$n" 2>/dev/null; then mv -f "$appsdir/.$n.tmp" "$appsdir/$n"; else rm -f "$appsdir/.$n.tmp"; fi
		grep -qxF "$n" "$mirror_list" 2>/dev/null || echo "$n" >> "$mirror_list"
	done
}
remove_entries() {
	[ -f "$mirror_list" ] || return 0
	while read -r n; do [ -n "$n" ] && rm -f "$appsdir/$n"; done < "$mirror_list"
	rm -f "$mirror_list"
}
mirror_pid=
if [ "$entries" = 1 ]; then
	mkdir -p "$appsdir"; : > "$mirror_list"
	( while kill -0 "$pid" 2>/dev/null; do mirror_entries; sleep 4; done; ) &
	mirror_pid=$!
fi
down() {
	trap '' INT TERM
	[ -n "$mirror_pid" ] && kill "$mirror_pid" 2>/dev/null
	remove_entries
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
