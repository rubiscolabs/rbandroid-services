#!/bin/bash
# Collects what is needed to debug a run (read-only on the phone): the sandbox log, the user unit's journal, memory/cgroup numbers, rbdev's list,
# the kernel messages the user may read. -> .work/phone/logs-<time>.tar.gz on the laptop.
#   tools/phone/logs.sh [--tail N]
set -uo pipefail
. "$(dirname "$0")/_common.sh"
d="$proj/.work/phone/logs-$(date +%Y%m%d-%H%M%S)"; mkdir -p "$d"
n=${2:-2000}
phone_n true || die "cannot ssh $PUSER@$PHONE"
phone "bash -s" <<'REMOTE' >"$d/phone.txt" 2>&1
export XDG_RUNTIME_DIR=/run/user/$(id -u)
echo "## date $(date -Is)  kernel $(uname -r)"; free -m; echo; uptime
echo "## unit"; systemctl --user status rbandroid-ng rbandroid-ng-dev --no-pager -l 2>&1 | head -30
echo "## cgroup of the unit"; c=/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service/app.slice/rbandroid-ng.service
for f in memory.current memory.peak memory.max memory.stat pids.current cpu.stat; do [ -r $c/$f ] && { echo "-- $f"; head -12 $c/$f; }; done
echo "## processes"; ps -eo pid,ppid,user:12,rss,vsz,etime,cmd --sort=-rss | head -40
echo "## rbandroid"; rbandroid status 2>&1 | head -6
echo "## rbdev"; (rbdev list 2>&1 || /var/lib/rubisco-dev/bin/rbdev list 2>&1) | head -20
echo "## kernel messages (binder, msm, dma, avc)"; journalctl -k -b --no-pager 2>/dev/null | grep -iE "binder|msm|adreno|dma_heap|avc|denied|oom|userfault" | tail -60
echo "## selinux denials (if readable)"; journalctl -b --no-pager -g 'avc:.*denied' 2>/dev/null | tail -40
echo "## user journal"; journalctl --user -u rbandroid-ng -u rbandroid-ng-dev -b --no-pager 2>&1 | tail -80
REMOTE
phone_n "tail -n $n /run/user/\$(id -u)/rbandroid-ng/sandbox.log 2>/dev/null" >"$d/sandbox.log" || true
tar -C "$d/.." -czf "$d.tar.gz" "$(basename "$d")" && echo "$d.tar.gz"
echo "(also: $d/phone.txt, $d/sandbox.log)"
