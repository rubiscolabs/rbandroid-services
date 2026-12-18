#!/bin/bash
# First contact with the phone's kernel binder driver (C binder, 7.3.7-rubisco; our rbbinder/rbsm were verified against the RUST driver of the laptop):
# runs the rbbinder + rbsm test executables (cross-built by tools/build-aarch64.sh --only tests, sent by deploy.sh) inside a PRIVATE binderfs of an
# unprivileged user+mount namespace (tools/binderfs-run.sh): nothing on the phone is changed, Waydroid's binder devices are not touched, no root.
#   tools/phone/binder-selftest.sh            -> .work/phone/binder-selftest-<time>.log
set -uo pipefail
. "$(dirname "$0")/_common.sh"
mkdir -p "$proj/.work/phone"; log="$proj/.work/phone/binder-selftest-$(date +%Y%m%d-%H%M%S).log"
phone_n true || die "cannot ssh $PUSER@$PHONE"
say "running on $PUSER@$PHONE (log: $log)"
phone 'bash -s' <<'REMOTE' 2>&1 | tee "$log"
cd ~/rbandroid-ng 2>/dev/null || { echo "not deployed: tools/phone/deploy.sh --no-rootfs"; exit 2; }
echo "kernel $(uname -r); binder in /proc/filesystems: $(grep -w binder /proc/filesystems || echo NO)"
fail=0
for t in rbbinder-unit rbsm-unit rbservicemanager-unit binder node_release; do
	[ -x tests/$t ] || { echo "SKIP $t (not deployed)"; continue; }
	echo "=== $t"
	timeout 300 ./binderfs-run.sh ./tests/$t --test-threads=1 >$HOME/rbandroid-ng/.selftest.$$ 2>&1; rc=$?
	tail -25 $HOME/rbandroid-ng/.selftest.$$; rm -f $HOME/rbandroid-ng/.selftest.$$
	echo "=== $t exit $rc"
	[ "$rc" = 0 ] || fail=1
done
echo "BINDER SELFTEST: $([ $fail = 0 ] && echo PASS || echo FAIL)"
exit $fail
REMOTE
exit "${PIPESTATUS[0]}"
