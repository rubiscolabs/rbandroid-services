#!/bin/sh
# Runs "$@" inside a private user+mount namespace with a fresh binderfs mounted
# on a temp directory, exported as RB_BINDERFS. Nothing outside the namespace is
# changed and no privileges are needed (binderfs may be mounted from a user
# namespace). The mount disappears when the command exits.
#
#   RB_NO_SANDBOX=1   run the command as is
set -e
export TMPDIR="${TMPDIR_RB:-$(dirname "$0")/../.work/tmp}"; mkdir -p "$TMPDIR"   # never /tmp (RAM)

if [ -n "$RB_NO_SANDBOX" ] || [ -n "$RB_BINDERFS" ]; then
	exec "$@"
fi

if ! grep -qw binder /proc/filesystems; then
	echo "binderfs-run: this kernel has no binderfs; running without a sandbox" >&2
	exec "$@"
fi

exec unshare --user --map-root-user --mount --pid --fork --mount-proc \
	sh -c '
		d="$(mktemp -d)"
		mount -t binder binder "$d" || { echo "binderfs-run: cannot mount binderfs" >&2; exit 1; }
		export RB_BINDERFS="$d"
		"$@"
		rc=$?
		umount "$d" 2>/dev/null || true
		rmdir "$d" 2>/dev/null || true
		exit $rc
	' sh "$@"
