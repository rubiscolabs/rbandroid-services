#!/bin/bash
# `service list` of the reference device (name + AIDL interface descriptor of every registered service) -> android/work/oracle/out/ref-service-list.txt
set -eu
. "$(dirname "$0")/common.sh"
radb get-state >/dev/null 2>&1 || { echo "reference not up: tools/oracle/ref-up.sh" >&2; exit 1; }
radb shell service list | tr -d '\r' > "$ORACLE_WORK/out/ref-service-list.txt"
radb shell 'cmd -l' | tr -d '\r' | sort > "$ORACLE_WORK/out/ref-cmd-list.txt" || true
echo "reference: $(grep -c '\[' "$ORACLE_WORK/out/ref-service-list.txt") services -> $ORACLE_WORK/out/ref-service-list.txt"
