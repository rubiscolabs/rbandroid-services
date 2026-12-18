// rbhwcodec: the Codec2 hardware decoder service of Rubisco's Android. Registers android.hardware.media.c2.IComponentStore/default (AIDL) with the
// servicemanager; the store lists the V4L2 (Venus) decoders. Shape: AOSP's frameworks/av/media/codec2/hal/services/vendor.cpp (Apache-2.0).
#define LOG_TAG "rbhwcodec"
#include <android-base/logging.h>
#include <android/binder_manager.h>
#include <android/binder_process.h>
#include <codec2/aidl/ComponentStore.h>
#include <codec2/common/HalSelection.h>
#include <log/log.h>

#include <signal.h>
#include <stdio.h>
#include <unistd.h>

#include "C2RbV4l2Dec.h"
#include "RbHwStore.h"

int main(int, char**) {
    signal(SIGPIPE, SIG_IGN);
    if (access(getenv("RB_V4L2_DEC_NODE") ? getenv("RB_V4L2_DEC_NODE") : "/dev/video13", R_OK | W_OK) != 0) {
        ALOGW("rbhwcodec: no V4L2 decoder node: not starting");
        fprintf(stderr, "rbhwcodec: no V4L2 decoder node: not starting\n");
        return 0;
    }
    ABinderProcess_setThreadPoolMaxThreadCount(8);
    ABinderProcess_startThreadPool();
    using namespace ::aidl::android::hardware::media::c2;
    std::shared_ptr<IComponentStore> store = ::ndk::SharedRefBase::make<utils::ComponentStore>(android::CreateRbHwComponentStore());
    const std::string name = std::string(IComponentStore::descriptor) + "/default";
    binder_exception_t ex = AServiceManager_addService(store->asBinder().get(), name.c_str());
    if (ex != EX_NONE) {
        ALOGE("rbhwcodec: cannot register %s (%d)", name.c_str(), ex);
        fprintf(stderr, "rbhwcodec: cannot register %s (%d)\n", name.c_str(), ex);
        return 1;
    }
    ALOGI("rbhwcodec: %s registered (aidl %s)", name.c_str(), android::IsCodec2AidlHalSelected() ? "enabled" : "disabled by flag");
    fprintf(stderr, "rbhwcodec: %s registered (aidl %s)\n", name.c_str(), android::IsCodec2AidlHalSelected() ? "enabled" : "disabled by flag");
    ABinderProcess_joinThreadPool();
    return 0;
}
