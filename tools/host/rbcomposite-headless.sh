#!/usr/bin/env bash
# rbcomposite-headless.sh: runs the REAL Rubisco compositor (rubisco-os/rbcomposite, wlroots + the Flutter phone shell) headless on this
# host, in a private runtime dir and a private session bus, so that rbwayland clients (rbwayland-probe, rbwl-demo, the protocol tests)
# can be tried against it without touching the user's desktop session or the phone.
#
#   tools/host/rbcomposite-headless.sh start      builds nothing: uses .work/comp/bundle (a copy of rbcomposite's release bundle; `refresh` makes it)
#   tools/host/rbcomposite-headless.sh stop       stops THE instance this script started (pid file, never by name)
#   tools/host/rbcomposite-headless.sh status
#   tools/host/rbcomposite-headless.sh env        prints the variables a client needs (eval "$(... env)")
#   tools/host/rbcomposite-headless.sh refresh    (re)builds rbcomposite with `zig build -Doptimize=ReleaseSmall` (the release engine matches the
#                                                 AOT shell of the bundle) and installs it into .work/comp/bundle
#
# Environment: RBCT_RT (runtime dir; keep it SHORT: a socket path is limited to 108 bytes; default /run/user/UID/rbct),
#              RBCT_SCALE (default 2.5), RBCT_MODE (headless output size WxH, default 1080x2340: set through RBC_OUTPUT_MODE), RBCT_FORM (mobile|desktop)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
os=${RBOS:-$(cd "$root/../rubisco-os" && pwd)}
work=$root/.work/comp
bundle=$work/bundle
rt=${RBCT_RT:-/run/user/$(id -u)/rbct}
pidf=$rt/compositor.pid
log=$work/headless.log
export TMPDIR=$root/.work/tmp
mkdir -p "$TMPDIR" "$work"

cmd=${1:-status}
case "$cmd" in
refresh)
	free_g=$(free -g | awk '/Mem:/{print $7}')
	[ "$free_g" -ge 3 ] || { echo "rbcomposite-headless: only ${free_g} GB available (need 3: this zig build peaks at ~0.2 GB; the 9 GB rule is for the heavy builds)" >&2; exit 1; }
	(cd "$os/rbcomposite" && zig build -Doptimize=ReleaseSmall)
	if [ ! -d "$bundle" ]; then
		cp -r "$os/rbcomposite/build/rbcomposite/release/bundle" "$bundle"
	fi
	cp "$os/rbcomposite/zig-out/bin/rbcomposite" "$bundle/rbcomposite"
	echo "rbcomposite-headless: $bundle/rbcomposite is the build of $(date +%T)"
	;;
start)
	[ -x "$bundle/rbcomposite" ] || { echo "rbcomposite-headless: no bundle (run: $0 refresh)" >&2; exit 2; }
	mkdir -p -m 700 "$rt"
	if [ -f "$pidf" ] && kill -0 "$(cat "$pidf")" 2>/dev/null; then echo "rbcomposite-headless: already running (pid $(cat "$pidf"))"; exit 0; fi
	rm -f "$rt"/wayland-* "$rt/rubisco-dev.sock"
	(
		cd "$bundle"
		export XDG_RUNTIME_DIR=$rt WLR_BACKENDS=headless WLR_RENDERER=gles2 RUBISCO_FORM_FACTOR=${RBCT_FORM:-mobile}
		export RBC_DISPLAY_SCALE=${RBCT_SCALE:-2.5} RBC_SAFE_AREA=88,0,56,0 RBC_DEV_CONTROL=1 RBC_SCREEN_TIMEOUT=0
		export RBC_OUTPUT_MODE=${RBCT_MODE:-1080x2340}
		[ -n "${RBCT_EXTRA_ENV:-}" ] && export $RBCT_EXTRA_ENV
		# a private session bus: the shell serves com.rubisco.Shell.* on it and must not touch the user's
		setsid dbus-run-session -- ./rbcomposite >"$log" 2>&1 &
		echo $! >"$pidf"
	)
	for _ in $(seq 1 100); do
		[ -S "$rt/wayland-1" ] && [ -S "$rt/rubisco-dev.sock" ] && { echo "rbcomposite-headless: up, socket $rt/wayland-1 (log $log)"; exit 0; }
		sleep 0.2
	done
	echo "rbcomposite-headless: did not come up; tail of $log:" >&2
	grep -v "egl.c\|GLES2 ext" "$log" | tail -15 >&2
	exit 1
	;;
stop)
	if [ -f "$pidf" ]; then
		pid=$(cat "$pidf")
		# the pid is the session leader of dbus-run-session: its group is ours alone (setsid)
		kill -- -"$pid" 2>/dev/null || kill "$pid" 2>/dev/null || true
		for _ in $(seq 1 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
		rm -f "$pidf"
		echo "rbcomposite-headless: stopped"
	else echo "rbcomposite-headless: not running"; fi
	;;
status)
	if [ -f "$pidf" ] && kill -0 "$(cat "$pidf")" 2>/dev/null; then echo "running pid $(cat "$pidf") rt=$rt"; else echo "stopped"; fi
	;;
env)
	echo "export XDG_RUNTIME_DIR=$rt WAYLAND_DISPLAY=wayland-1 RBDEV=$os/rbimage/oneplus6t/files/usr/bin/rbdev RBCT_LOG=$log"
	;;
*) sed -n '2,16p' "$0"; exit 2 ;;
esac
