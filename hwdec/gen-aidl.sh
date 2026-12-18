#!/bin/bash
# Generates the NDK-backend C++ headers/sources of the AIDL interfaces the Codec2 HAL service uses, from the FROZEN snapshots of the
# Android 16 QPR2 checkout (android/src/hardware_interfaces .../aidl_api/<name>/<version>), at the versions the image's libs were built from
# (android.hardware.media.c2-V1-ndk, bufferpool2-V2, common-V2, common.fmq-V1). Output: hwdec/out/aidl/{include,src}.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); proj=$(cd "$here/.." && pwd)
hi=$proj/android/src/hardware_interfaces
aidl=$(ls ~/Android/Sdk/build-tools/*/aidl | sort -V | tail -1)
out=$here/out/aidl; rm -rf "$out"; mkdir -p "$out/include" "$out/src"
gen() { # name root version file-dir
	local name=$1 root=$2 ver=$3
	local files; files=$(find "$root" -name '*.aidl' | sort)
	local hash; hash=$(cat "$root/../.hash" 2>/dev/null || true)
	$aidl --lang=ndk --structured --stability vintf --version "$ver" ${hash:+--hash "$hash"} -I "$root" \
		-I "$hi/media/c2/aidl/aidl_api/android.hardware.media.c2/1" -I "$hi/media/bufferpool/aidl/aidl_api/android.hardware.media.bufferpool2/2" \
		-I "$hi/common/aidl/aidl_api/android.hardware.common/2" -I "$hi/common/fmq/aidl/aidl_api/android.hardware.common.fmq/1" \
		-I "$proj/android/src/frameworks_native_ui/aidl/gui" -I "$proj/android/src/frameworks_base/core/java" \
		-o "$out/src" -h "$out/include" $files
}
gen c2 "$hi/media/c2/aidl/aidl_api/android.hardware.media.c2/1" 1
gen bp "$hi/media/bufferpool/aidl/aidl_api/android.hardware.media.bufferpool2/2" 2
gen common "$hi/common/aidl/aidl_api/android.hardware.common/2" 2
gen fmq "$hi/common/fmq/aidl/aidl_api/android.hardware.common.fmq/1" 1
echo "ok: $(find "$out/include" -name '*.h' | wc -l) headers, $(find "$out/src" -name '*.cpp' | wc -l) sources"
