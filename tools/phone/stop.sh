#!/bin/bash
# Stops our sandbox (the whole cgroup; the janitor removes the run directory). /data (~/rbandroid-ng/data) stays. Waydroid is not touched.
#   tools/phone/stop.sh [--wipe-data]
set -euo pipefail
. "$(dirname "$0")/_common.sh"
phone_n 'export XDG_RUNTIME_DIR=/run/user/$(id -u); systemctl --user stop rbandroid-ng-dev 2>&1 | head -3; systemctl --user is-active rbandroid-ng-dev || true'
if [ "${1:-}" = --wipe-data ]; then
	# files of Android's uids are owned by subuids: only the janitor inside the user namespace can delete them
	phone_n '~/rbandroid-ng/bin/rbnative --clean --name data --dir ~/rbandroid-ng/data 2>&1 | tail -3; ls ~/rbandroid-ng/data | head'
fi
say stopped
