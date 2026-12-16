#!/bin/bash
# Stop the reference emulator (only ours: by its private adb server + console port) and our private adb server.
. "$(dirname "$0")/common.sh"
if "$ADB" devices 2>/dev/null | grep -q "^$ORACLE_SERIAL"; then radb emu kill >/dev/null 2>&1 || true; fi
pidf=$ORACLE_WORK/run/emulator.pid
if [ -f "$pidf" ]; then
	p=$(cat "$pidf")
	for i in 1 2 3 4 5 6 7 8 9 10; do kill -0 "$p" 2>/dev/null || break; sleep 1; done
	kill -0 "$p" 2>/dev/null && { kill "$p" 2>/dev/null || true; sleep 2; }
	# the emulator re-execs into qemu-system-x86_64 under the same session: kill what is left of OUR avd only
	pkill -f "qemu-system-x86_64.*-avd $ORACLE_AVD" 2>/dev/null || true
	rm -f "$pidf"
fi
"$ADB" kill-server >/dev/null 2>&1 || true   # private port only (ANDROID_ADB_SERVER_PORT is set by common.sh)
echo "reference down"
