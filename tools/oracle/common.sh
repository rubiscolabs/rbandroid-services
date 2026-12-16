# Shared by tools/oracle/*.sh (sourced). Everything lives under android/work/oracle; the user's adb server (5037), AVDs and
# ~/.android are never touched: private AVD home, private adb server port, emulator console ports outside adb's default scan range.
ORACLE_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
ORACLE_WORK=${ORACLE_WORK:-$ORACLE_ROOT/android/work/oracle}
export TMPDIR="${TMPDIR_RB:-$ORACLE_ROOT/.work/tmp}"; mkdir -p "$TMPDIR"   # never /tmp (RAM)
SDK=${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}
export ANDROID_SDK_ROOT=$SDK ANDROID_HOME=$SDK
export ANDROID_AVD_HOME=$ORACLE_WORK/avd
export ANDROID_USER_HOME=$ORACLE_WORK/home
export ANDROID_EMULATOR_HOME=$ORACLE_WORK/home
# a private adb server: NEVER the default one on 5037
export ANDROID_ADB_SERVER_PORT=${ORACLE_ADB_PORT:-5538}
unset ANDROID_ADB_SERVER_ADDRESS ANDROID_SERIAL
ORACLE_AVD=${ORACLE_AVD:-oracle36}
ORACLE_EMU_PORT=${ORACLE_EMU_PORT:-5680}          # console port (even); adb port = +1; outside adb's 5554..5585 emulator scan range
ORACLE_SERIAL=emulator-$ORACLE_EMU_PORT
ADB=$SDK/platform-tools/adb
mkdir -p "$ORACLE_WORK"/{avd,home,reports,out,run}
ORACLE_LOCK_DIR=$ORACLE_ROOT/.work
mkdir -p "$ORACLE_LOCK_DIR"
radb() { "$ADB" -s "$ORACLE_SERIAL" "$@"; }

# nothing goes into /tmp (RAM, shared quota): the emulator's copy-on-write overlays honour ANDROID_TMP, everything else TMPDIR
export TMPDIR=$ORACLE_ROOT/.work/tmp ANDROID_TMP=$ORACLE_ROOT/.work/tmp
mkdir -p "$TMPDIR"
