#!/bin/bash
# Runs the real Android 16 `audioserver` (AudioFlinger + AudioPolicyService, from android/rootfs) against the Rust audio HAL in
# the rootless VM rig, and checks how far it gets. See docs/core/rbaudio.md ("Real audioserver").
#
#   crates/rbaudio/tools/audioserver-smoke.sh [--secs N] [--keep-log FILE]
#
# Needs: android/rootfs (tools/android/extract.sh), android/work/android-root.ext4 and android/work/smoke (tools/android/smoke.sh
# builds both; they are only read here: the disk is attached as a throw-away snapshot). No root, no sudo, nothing on the host changes.
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/../../.." && pwd)
secs=15
keep=""
while [ $# -gt 0 ]; do
	case "$1" in
	--secs) secs=$2; shift 2 ;;
	--keep-log) keep=$2; shift 2 ;;
	*) echo "usage: $0 [--secs N] [--keep-log FILE]"; exit 2 ;;
	esac
done
for f in "$proj/android/rootfs/.manifest.tsv" "$proj/android/work/android-root.ext4" "$proj/android/work/smoke" "$proj/tools/vm/run.sh"; do
	[ -e "$f" ] || { echo "audioserver-smoke: missing $f (run tools/android/smoke.sh once)"; exit 2; }
done
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

(cd "$proj" && cargo build -p rbaudio --example audioserver_harness 2>&1 | grep -E "^error" -A6) && exit 1
# the bionic property area: the build.props of the image + what audioserver waits for
python3 -I "$proj/tools/android/propfs.py" "$tmp/properties" --from-props "$proj/android/rootfs-meta/props.tsv" \
	-p ro.hardware=ranchu -p ro.boot.hardware=ranchu -p hwservicemanager.ready=true -p servicemanager.ready=true -p sys.use_memfd=true >/dev/null || exit 1

log=$tmp/out.log
"$proj/tools/vm/run.sh" --mem 4096 --smp 4 --timeout 120 --disk "$proj/android/work/android-root.ext4,snapshot" \
	--add "$proj/android/work/smoke:/rbs/smoke" --add "$tmp/properties:/rbs/properties" --add "$here/../config:/rbs/config" \
	"$proj/target/debug/examples/audioserver_harness" --smoke /rbs/smoke --root /mnt/data --config /rbs/config --props /rbs/properties --secs "$secs" \
	>"$log" 2>&1
rc=$?
[ -n "$keep" ] && cp "$log" "$keep"

pass=0 fail=0
check() { # check DESCRIPTION REGEX
	if grep -qE -- "$2" "$log"; then echo "PASS  $1"; pass=$((pass + 1)); else echo "FAIL  $1   (/$2/)"; fail=$((fail + 1)); fi
}
check_not() { # check_not DESCRIPTION REGEX
	if grep -qE -- "$2" "$log"; then echo "FAIL  $1   (/$2/)"; grep -E -- "$2" "$log" | head -3 | cut -c1-200 | sed 's/^/        /'; fail=$((fail + 1)); else echo "PASS  $1"; pass=$((pass + 1)); fi
}
check "the VM ran to the end"                                   '^\[harness\] done'
check "the HAL services are registered in the servicemanager"   '^\[harness\] HAL registered:.*IModule/default'
check "audioserver picked the AIDL HAL (IModule/default declared)" 'FactoryHal: hasAidlHalService android.hardware.audio.core.IModule/default: true'
check "AudioFlinger loaded the primary module"                  'Loaded primary audio interface'
check "AudioFlinger read the ports through getAudioPorts"       'IModule.getAudioPorts -> status 0, exception 0'
check "the policy engine config came from IConfig"              'IConfig.getEngineConfig -> status 0, exception 0'
check "the output stream was opened (openOutputStream)"         'IModule.openOutputStream -> status 0, exception 0'
check "the input stream was opened (openInputStream)"           'IModule.openInputStream -> status 0, exception 0'
check "audio patches were created through setAudioPatch"        'IModule.setAudioPatch -> status 0, exception 0'
check "the real libfmq client talked to our stream worker"      'rbaudio: stream writer command getStatus -> status 0'
check "AudioPolicyService was created"                          'main: AudioPolicy created'
check "audioserver finished its initialization"                 'initialization done in'
check "media.audio_flinger is registered"                       'services at the end:.*"media.audio_flinger"'
check "media.audio_policy is registered"                        'services at the end:.*"media.audio_policy"'
check "dumpsys media.audio_flinger shows the HAL output thread" 'HAL format: 0x5 \(AUDIO_FORMAT_PCM_FLOAT\)'
check_not "no HAL call failed with an illegal argument/state"   'rbaudio: .* exception -[35] '
check_not "no UNKNOWN_TRANSACTION on a HAL interface"           'rbaudio: .*#[0-9]+ -> status -74'
echo "audioserver-smoke: $pass passed, $fail failed (vm exit code $rc)"
[ "$fail" = 0 ]
