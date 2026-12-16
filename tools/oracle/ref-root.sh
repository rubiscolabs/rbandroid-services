#!/bin/bash
# A ROOTABLE reference: the 36.1 `google_apis` (userdebug) image, from a PRIVATE SDK root (android/work/oracle/sdk: downloaded with sdkmanager, nothing is installed
# into ~/Android/Sdk), own AVD `oracle36root`, console/adb ports 5682/5683, same private adb server. `adb root` works on this image (not on google_apis_playstore).
#   tools/oracle/ref-root.sh up|down|adb ARGS...
set -eu
here=$(cd "$(dirname "$0")" && pwd)
export ORACLE_IMAGE=google_apis ORACLE_AVD=oracle36root ORACLE_EMU_PORT=5682 ORACLE_EMU_SDK=$here/../../android/work/oracle/sdk
case ${1:-up} in
	up) shift || true; exec "$here/ref-up.sh" "$@" ;;
	down) exec "$here/ref-down.sh" ;;
	adb) shift; exec "$here/ref-adb" "$@" ;;
esac
