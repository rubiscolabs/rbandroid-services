#!/bin/bash
# The desktop bridges against a PRIVATE headless sway (never your own display): clipboard / selections with wl-copy and wl-paste.
#   tools/host/desk-test.sh [cargo test args]       e.g. tools/host/desk-test.sh -p rbdesk --test sway_clip
#   tools/host/desk-test.sh down                    stop the private sway
# Needs android/work/wltools (sway + wlroots unpacked from the Fedora rpms, docs/NATIVE.md) and wl-clipboard on the host.
# The sway of THIS script lives in android/work/wltools-cb (its own socket); the other workers' sways are not touched.
set -u
here=$(cd "$(dirname "$0")" && pwd); proj=$(cd "$here/../.." && pwd)
W=$proj/android/work/wltools-cb
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR" "$proj/.work"
mkdir -p "$W/xdg"; ln -sfn ../wltools/root "$W/root"
for f in run-sway.sh in-ns.sh sway.conf; do [ -e "$W/$f" ] || cp "$proj/android/work/wltools/$f" "$W/$f"; done
ln -sfn "$W/xdg" "$proj/.work/scb"          # a short socket path (sockaddr_un is limited to 107 bytes)
sock=$proj/.work/scb/wayland-1
if [ "${1:-}" = down ]; then
	pkill -f "$W/root/usr/bin/sway" 2>/dev/null; exit 0
fi
if ! [ -S "$W/xdg/wayland-1" ] || ! timeout 3 "$W/in-ns.sh" true 2>/dev/null; then
	rm -f "$W"/xdg/wayland-1* "$W"/xdg/sway-ipc.*
	(nohup "$W/run-sway.sh" > "$W/sway.log" 2>&1 &)
	for _ in $(seq 1 30); do [ -S "$W/xdg/wayland-1" ] && break; sleep 0.5; done
fi
[ -S "$W/xdg/wayland-1" ] || { echo "desk-test: the private sway did not start (see $W/sway.log)" >&2; exit 1; }
cd "$proj"
# the project's cargo runner is the rootless VM (no host sockets in it): run natively
RB_SWAY_SOCK=$sock CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4} exec cargo test --config 'target.x86_64-unknown-linux-gnu.runner="env"' "${@:--p rbdesk --test sway_clip}" -- --nocapture --test-threads=1
