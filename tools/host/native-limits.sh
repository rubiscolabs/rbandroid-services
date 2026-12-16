#!/bin/bash
# OPTIONAL, one-time, reversible host step for tools/host/run-native.sh (docs/NATIVE.md "What still needs root"). Nothing here is needed to run
# the Android stages; it only removes two harmless-but-noisy differences between the VM (root) and the rootless sandbox:
#
#   Android's app_process boosts its main thread with setpriority(-8) and audio/UI code asks for SCHED_FIFO/RR: on the host that needs
#   RLIMIT_NICE / RLIMIT_RTPRIO (a user namespace does not help: the kernel checks them against the real user). Without them the apps log
#   "Failed to setpriority to :-8: Permission denied" and run at normal priority.
#
#   sudo tools/host/native-limits.sh install     # writes /etc/security/limits.d/90-rubisco-native.conf (nice -20, rtprio 20 for YOUR user)
#   sudo tools/host/native-limits.sh uninstall
#        tools/host/native-limits.sh status      # what the running session has (a new login is needed after install)
set -euo pipefail
F=/etc/security/limits.d/90-rubisco-native.conf
U="${RB_USER:-${SUDO_USER:-$(id -un)}}"
case "${1:-}" in
install)
	[ "$(id -u)" = 0 ] || { echo "run this one with sudo" >&2; exit 1; }
	printf '# Rubisco rootless Android sandbox (tools/host/native-limits.sh)\n%s - nice -20\n%s - rtprio 20\n' "$U" "$U" > "$F"
	echo "wrote $F; log out and in again (or reboot) for the new limits"
	;;
uninstall)
	[ "$(id -u)" = 0 ] || { echo "run this one with sudo" >&2; exit 1; }
	rm -f "$F" && echo "removed $F"
	;;
status)
	echo "RLIMIT_NICE (ulimit -e): $(ulimit -e)   RLIMIT_RTPRIO (ulimit -r): $(ulimit -r)   (nice -20 shows as 40, rtprio 20 as 20)"
	[ -f "$F" ] && echo "$F is installed" || echo "$F not installed"
	;;
*)
	sed -n '2,13p' "$0"; exit 2
	;;
esac
