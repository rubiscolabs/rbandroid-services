#!/bin/bash
# Boot the official Android 16 (36.1 google_apis_playstore x86_64) emulator headless as the REFERENCE device.
#   tools/oracle/ref-up.sh [--gpu angle_indirect|swiftshader_indirect (segfaults on this host)] [--cold] [--wipe] [--timeout SECS] [--ram MB] [--no-lock]
# Private AVD home + private adb server + console/adb ports 5680/5681 on 127.0.0.1 only. Idempotent: returns at once if it is up.
# The emulator is a heavy process: it takes flock .work/emu.lock for its whole life (via a holder process), so two agents never run two.
set -eu
. "$(dirname "$0")/common.sh"
gpu=angle_indirect; cold=1; wipe=0; timeout=420; ram=2048; lock=1
while [ $# -gt 0 ]; do case $1 in
	--gpu) gpu=$2; shift 2;; --cold) cold=1; shift;; --snapshot) cold=0; shift;; --wipe) wipe=1; shift;;
	--timeout) timeout=$2; shift 2;; --ram) ram=$2; shift 2;; --no-lock) lock=0; shift;;
	*) echo "unknown $1" >&2; exit 2;; esac; done
IMAGE=${ORACLE_IMAGE:-google_apis_playstore}          # google_apis = userdebug image: `adb root` works (tools/oracle/ref-root.sh)
EMU_SDK=${ORACLE_EMU_SDK:-$SDK}                          # the SDK root whose emulator + system-images are used (ref-root.sh: android/work/oracle/sdk)
avd=$ANDROID_AVD_HOME/$ORACLE_AVD.avd
if [ ! -d "$avd" ]; then
	echo no | ANDROID_SDK_ROOT=$EMU_SDK "$SDK/cmdline-tools/latest/bin/avdmanager" create avd -n "$ORACLE_AVD" -k "system-images;android-36.1;$IMAGE;x86_64" -d medium_phone >/dev/null 2>&1 || true
	mkdir -p "$avd"    # avdmanager only knows the default SDK; everything it would write is (re)written below
fi
# a clean, explicit config (derived from the stock Medium Phone profile, but ours): small RAM, no sdcard image, no camera
cat > "$avd/config.ini" <<CFG
AvdId=$ORACLE_AVD
PlayStore.enabled=$([ "$IMAGE" = google_apis_playstore ] && echo true || echo false)
abi.type=x86_64
avd.ini.displayname=Rubisco oracle
avd.ini.encoding=UTF-8
disk.dataPartition.size=4G
fastboot.forceColdBoot=yes
hw.accelerometer=yes
hw.arc=false
hw.audioInput=no
hw.audioOutput=no
hw.battery=yes
hw.camera.back=none
hw.camera.front=none
hw.cpu.arch=x86_64
hw.cpu.ncore=4
hw.dPad=no
hw.device.manufacturer=Generic
hw.device.name=medium_phone
hw.gps=no
hw.gpu.enabled=yes
hw.gpu.mode=$gpu
hw.initialOrientation=portrait
hw.keyboard=yes
hw.lcd.density=400
hw.lcd.height=2340
hw.lcd.width=1080
hw.mainKeys=no
hw.ramSize=$ram
hw.sdCard=no
hw.sensors.orientation=yes
hw.trackBall=no
image.sysdir.1=system-images/android-36.1/$IMAGE/x86_64/
runtime.network.latency=none
runtime.network.speed=full
tag.display=Google APIs
tag.id=$IMAGE
CFG
cat > "$ANDROID_AVD_HOME/$ORACLE_AVD.ini" <<INI
avd.ini.encoding=UTF-8
path=$avd
target=android-36.1
INI
"$ADB" start-server >/dev/null 2>&1   # private port (ANDROID_ADB_SERVER_PORT); the default server on 5037 is never contacted
if "$ADB" devices 2>/dev/null | grep -q "^$ORACLE_SERIAL"; then
	if [ "$(radb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then echo "reference up: $ORACLE_SERIAL"; exit 0; fi
fi
[ "$wipe" = 1 ] && rm -rf "$avd"/*.img "$avd"/*.qcow2 "$avd"/snapshots 2>/dev/null || true
log=$ORACLE_WORK/run/emulator.log
# the emulator keeps its copy-on-write userdata overlay (GBs) in $ANDROID_TMP (exported by common.sh = .work/tmp; the default /tmp/android-USER is RAM)
args=(-avd "$ORACLE_AVD" -no-window -no-audio -no-boot-anim -no-snapshot-save -read-only -no-metrics -no-passive-gps
	-gpu "$gpu" -port "$ORACLE_EMU_PORT" -no-sim -netfast -memory "$ram" -cores 4 -accel on)
[ "$cold" = 1 ] && args+=(-no-snapshot-load)
# the emulator's own listeners (console 5680, adb 5681, grpc) bind to loopback by default; assert it afterwards
cmd=(env "ANDROID_SDK_ROOT=$EMU_SDK" "ANDROID_HOME=$EMU_SDK" "$EMU_SDK/emulator/emulator" "${args[@]}")
if [ "$lock" = 1 ]; then
	# holder: queues on .work/emu.lock AND .work/vm.lock (the VM / native stages of the other workers take vm.lock: one heavy thing at a time), then waits for
	# >= 9 GB of available memory, then becomes the emulator and keeps both locks for its whole life (they are released when it exits or ref-down kills it)
	setsid bash -c 'exec 9>"$0"; exec 8>"$1"; flock 9; flock 8; while [ "$(awk "/MemAvailable/{print int(\$2/1048576)}" /proc/meminfo)" -lt 9 ]; do sleep 20; done; shift 1; exec "$@"' \
		"$ORACLE_LOCK_DIR/emu.lock" "$ORACLE_LOCK_DIR/vm.lock" "${cmd[@]}" >"$log" 2>&1 </dev/null &
else
	setsid "${cmd[@]}" >"$log" 2>&1 </dev/null &
fi
echo $! > "$ORACLE_WORK/run/emulator.pid"
echo "ref-up: emulator queued (pid $!, log $log); waiting for locks + boot (up to ${timeout}s + lock wait)"
t0=$(date +%s)
until radb shell getprop sys.boot_completed 2>/dev/null | grep -q 1; do
	if ! kill -0 "$(cat "$ORACLE_WORK/run/emulator.pid")" 2>/dev/null; then echo "ref-up: emulator exited; tail of $log:" >&2; tail -20 "$log" >&2; exit 1; fi
	[ $(( $(date +%s) - t0 )) -gt $(( timeout + ${ORACLE_WAIT:-1800} )) ] && { echo "ref-up: timeout" >&2; exit 1; }
	sleep 3
done
# settle: package manager + launcher idle, no animations, stay awake, no lock screen
radb shell "wm size 1080x2340; wm density 400" >/dev/null 2>&1 || true   # the display of our stack (rbserver system.rs)
radb shell 'settings put global window_animation_scale 0; settings put global transition_animation_scale 0; settings put global animator_duration_scale 0; settings put global stay_on_while_plugged_in 7; settings put global device_provisioned 1; input keyevent 82' >/dev/null 2>&1 || true
radb shell 'pm path android >/dev/null' || true
echo "reference up: $ORACLE_SERIAL boot $(( $(date +%s) - t0 ))s  $(radb shell getprop ro.build.fingerprint | tr -d '\r')"
ss -ltnH 2>/dev/null | awk -v p1=$ORACLE_EMU_PORT -v p2=$((ORACLE_EMU_PORT+1)) '$4 ~ ":"p1"$" || $4 ~ ":"p2"$" {print "listener " $4}'
