#!/bin/bash
# Builds out/aarch64/rbhwcodec: the Codec2 hardware decoder service (NDK clang, bionic, arm64) against the AOSP headers of android/src and the libs of the
# image's media.swcodec APEX (android/rootfs-arm64). The binary runs from /apex/com.android.media.swcodec/bin in the sandbox (the APEX's linker namespace
# gives it libcodec2, libcodec2_aidl, libcodec2_soft_common...). docs/HWDEC.md.
#   hwdec/build.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); proj=$(cd "$here/.." && pwd)
export TMPDIR=${TMPDIR:-$proj/.work/tmp}; mkdir -p "$TMPDIR"
[[ -f $here/out/aidl/include/aidl/android/hardware/media/c2/IComponentStore.h ]] || "$here/gen-aidl.sh"
source "$here/env.sh"
out=${RBHWCODEC_OUT:-$here/out/aarch64}; obj=${RBHWCODEC_OBJ:-$here/out/obj}; mkdir -p "$out" "$obj"
L=$RFS/apex/com.android.media.swcodec/lib64
objs=()
for f in rbv4l2_dec rbv4l2_parse C2RbV4l2Dec RbHwStore main; do
	$CXX "${CXXFLAGS[@]}" "${INC[@]}" -I"$here/src" -c "$here/src/$f.cpp" -o "$obj/$f.o"
	objs+=("$obj/$f.o")
done
# the image's libs (APEX first: the same ones mediaswcodec links), the platform libc++ (std::__1)
$CXX --target=$TARGET -nostdlib++ -fuse-ld=lld -o "$out/rbhwcodec" "${objs[@]}" \
	-L"$L" -L"$RFS/system/lib64" -Wl,--allow-shlib-undefined -Wl,--no-undefined-version -Wl,-rpath,/apex/com.android.media.swcodec/lib64 \
	-lcodec2_aidl "$L/android.hardware.media.c2-V1-ndk.so" "$L/android.hardware.media.bufferpool2-V2-ndk.so" "$L/android.hardware.common-V2-ndk.so" "$L/android.hardware.common.fmq-V1-ndk.so" -lcodec2_soft_common -lcodec2 -lcodec2_vndk -lcodec2_hal_common -lstagefright_foundation -lbinder_ndk -lbase -lutils -lcutils -llog "$L/../../../system/lib64/libc++.so" -Wl,--strip-all
file "$out/rbhwcodec" | cut -c1-120
echo "built $out/rbhwcodec ($(stat -c %s "$out/rbhwcodec") bytes)"
