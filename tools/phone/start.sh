#!/bin/bash
# Starts OUR Android sandbox on the phone (a transient USER unit `rbandroid-ng-dev`, rootless), without touching Waydroid. No window opens: apps are
# only started by tools/phone/fdroid-test.sh (as an rbdev test window) or by hand through `~/rbandroid-ng/bin/rbandroid launch PKG` (NOT on the
# user's screen: see AGENTS.md; use rbdev). Refuses while Waydroid's Android is running (FORCE=1 overrides: memory).
#   tools/phone/start.sh [--gfx software|vulkan] [--verbose] [--wait SECONDS]       (first boot of a fresh /data: minutes)
set -euo pipefail
. "$(dirname "$0")/_common.sh"
gfx=vulkan; verbose=0; wait=420
while [ $# -gt 0 ]; do case $1 in --gfx) gfx=$2; shift ;; --verbose) verbose=1 ;; --wait) wait=$2; shift ;; *) die "usage: start.sh [--gfx software|vulkan] [--verbose] [--wait S]" ;; esac; shift; done
phone_n true || die "cannot ssh $PUSER@$PHONE"
waydroid_guard
phone "bash -s" <<REMOTE
set -eu
export XDG_RUNTIME_DIR=/run/user/\$(id -u)
run=\$XDG_RUNTIME_DIR/rbandroid-ng; mkdir -p \$run/out
if systemctl --user is-active --quiet rbandroid-ng-dev; then echo "already running (tools/phone/stop.sh first to restart)"; exit 0; fi
: > \$run/sandbox.log
systemd-run --user --unit=rbandroid-ng-dev --collect --description='rbandroid-ng (dev sandbox)' \
	-p Delegate=yes -p KillMode=control-group -p TimeoutStopSec=30 \
	-p StandardOutput=append:\$run/sandbox.log -p StandardError=append:\$run/sandbox.log \
	-p ExecStopPost="\$HOME/rbandroid-ng/bin/rbnative --clean --name phone --dir \$run/native" \
	-E RBNG_GFX=$gfx -E RBNG_VERBOSE=$verbose -E RBNG_SF_STATS=${RBNG_SF_STATS:-0} -E "RBNG_ANDROID_ENV=${RBNG_ANDROID_ENV:-}" \
	\$HOME/rbandroid-ng/bin/rbandroid-sandbox
REMOTE
say "booting (log: ssh $PUSER@$PHONE tail -f /run/user/1000/rbandroid-ng/sandbox.log); waiting up to ${wait}s for SHOW READY"
phone "t=0; while [ \$t -lt $wait ]; do grep -q 'SHOW READY' /run/user/\$(id -u)/rbandroid-ng/sandbox.log && { grep -o 'SHOW READY.*' /run/user/\$(id -u)/rbandroid-ng/sandbox.log | head -1; exit 0; }; systemctl --user is-active --quiet rbandroid-ng-dev || { echo 'the unit stopped:'; tail -25 /run/user/\$(id -u)/rbandroid-ng/sandbox.log; exit 1; }; sleep 3; t=\$((t+3)); done; echo 'not ready yet (still booting?)'; exit 1" || die "see tools/phone/logs.sh"
