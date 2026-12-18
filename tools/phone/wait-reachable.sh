#!/bin/bash
# How long is the phone unreachable after a reboot / a restart? Run it right after asking for the reboot; it prints one line per state change with the
# seconds since it started, and the reason (ARP / ping / ssh), until ssh answers.
#   tools/phone/wait-reachable.sh [HOST]      (default: PHONE of _common.sh)
. "$(dirname "$0")/_common.sh"
host=${1:-$PHONE}
t0=$(date +%s); last=""
while :; do
	s=$(( $(date +%s) - t0 ))
	arp=$(ip neigh show "$host" 2>/dev/null | awk '{print $NF}' | head -1)
	if ping -c1 -W1 "$host" >/dev/null 2>&1; then p=ping-ok; else p=ping-fail; fi
	if timeout 6 ssh -o BatchMode=yes -o ConnectTimeout=4 "$PUSER@$host" true 2>/dev/null; then x=ssh-ok; else x=ssh-fail; fi
	cur="arp=$arp $p $x"
	[ "$cur" != "$last" ] && { printf '%4ss  %s\n' "$s" "$cur"; last=$cur; }
	[ "$x" = ssh-ok ] && break
	sleep 3
done
