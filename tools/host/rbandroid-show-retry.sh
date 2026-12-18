#!/bin/bash
# Runs tools/host/rbandroid-show.sh and, while the workspace does not compile (other agents are editing the same tree), retries
# every 20 s until a build succeeds and the session actually starts. Same arguments as rbandroid-show.sh. Ctrl-C stops.
#   tools/host/rbandroid-show-retry.sh [rbandroid-show options] APK|PACKAGE...
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../.." && pwd)
export TMPDIR="${TMPDIR:-$proj/.work/tmp}"
n=0
while :; do
	n=$((n + 1))
	"$here/rbandroid-show.sh" "$@"
	rc=$?
	log=$(ls -t "$proj"/android/work/show/show-show-*.log 2>/dev/null | head -1)
	# only a failed BUILD is retried; a session that ran (or was closed by the user) ends here
	if [ -n "$log" ] && grep -q -E 'could not compile|^error(\[E[0-9]+\])?:' "$log" 2>/dev/null && ! grep -q "SHOW READY" "$log" 2>/dev/null; then
		echo "rbandroid-show-retry: attempt $n: the tree does not compile right now (other agents are editing it); retrying in 20 s" >&2
		sleep 20
		continue
	fi
	exit $rc
done
