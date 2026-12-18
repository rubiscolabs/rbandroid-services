# Sourced by hwdec/build.sh: toolchain + include paths for the Codec2 hardware decoder (NDK clang, arm64, bionic) built against the AOSP headers of
# android/src and the image's own libs (android/rootfs-arm64). The image's C++ libs use the platform libc++ (std::__1); the NDK's headers say std::__ndk1,
# so a copy of them with the namespace set to __1 is used (hwdec/out/libcxx) and the image's libc++.so is linked.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); proj=$(cd "$here/.." && pwd)
NDK=${ANDROID_NDK_HOME:-$(ls -d ~/Android/Sdk/ndk/* | sort -V | tail -1)}
TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64; SR=$TC/sysroot
CXX=$TC/bin/clang++; CC=$TC/bin/clang
TARGET=aarch64-linux-android35
S=$proj/android/src; RFS=$proj/android/rootfs-arm64
LIBCXX=$here/out/libcxx
if [[ ! -f $LIBCXX/v1/__config_site ]]; then
	rm -rf "$LIBCXX"; mkdir -p "$LIBCXX"; cp -r "$SR/usr/include/c++/v1" "$LIBCXX/v1"
	sed -i 's/#define _LIBCPP_ABI_NAMESPACE __ndk1/#define _LIBCPP_ABI_NAMESPACE __1/' "$LIBCXX/v1/__config_site"
fi
A=$S/frameworks_av/media
INC=(
	-nostdinc++ -isystem "$LIBCXX/v1"
	-I"$here/out/aidl/include"
	-I"$A/codec2/core/include" -I"$A/codec2/vndk/include" -I"$A/codec2/hal/aidl/include" -I"$A/codec2/hal/common/include" -I"$A/codec2/components/base/include"
	-I"$A/module/foundation/include" -I"$A/module/bufferpool/2.0/include" -I"$S/frameworks_av/include" -I"$A/module/codecserviceregistrant/include"
	-I"$S/system_libhidl/base/include" -I"$S/system_libhidl/transport/include" -I"$S/system_libhidl/transport/base/1.0/include" -I"$S/system_libhwbinder/include" -I"$S/system_libbase/include" -I"$S/system_logging/liblog/include"
	-I"$S/system_core_inc/libutils/include" -I"$S/system_core_inc/libcutils/include" -I"$S/system_core_inc/libsystem/include" -I"$S/system_core_inc/libprocessgroup/include"
	-I"$S/frameworks_native_ui/libs/ui/include" -I"$S/frameworks_native_ui/libs/nativewindow/include" -I"$S/frameworks_native_ui/libs/arect/include"
	-I"$S/frameworks_native_ui/libs/nativebase/include" -I"$S/frameworks_native_ui/libs/binder/ndk/include_platform" -I"$S/frameworks_native_ui/libs/binder/ndk/include_cpp" -I"$S/frameworks_native_ui/libs/binder/ndk/include_ndk"
	-I"$S/frameworks_native_ui/libs/binder/include" -I"$S/frameworks_native_ui/libs/gui/include" -I"$S/hardware_libhardware/include"
	-I"$S/hardware_interfaces/media/c2/aidl/aidl_api/android.hardware.media.c2/1"
)
CXXFLAGS=(--target=$TARGET -std=c++20 -O2 -fPIC -fno-rtti -fexceptions -Wall -Wno-unused-parameter -Wno-deprecated-declarations -Wno-c99-designator -Wno-invalid-specialization
	-D__ANDROID_VNDK__ -DANDROID_STRICT -D_LIBCPP_HAS_NO_VENDOR_AVAILABILITY_ANNOTATIONS)
