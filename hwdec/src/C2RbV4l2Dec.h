// Codec2 video decoders on the V4L2 stateful decoder (Qualcomm Venus): H.264, HEVC, VP9, VP8. Structure and parameter set follow AOSP's C2SoftAvcDec
// (frameworks/av/media/codec2/components/avc, Apache-2.0); the decoding itself is hwdec/src/rbv4l2_dec.cpp. Safety design: docs/HWDEC.md.
#pragma once

#include <atomic>
#include <condition_variable>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <thread>

#include <SimpleC2Component.h>
#include <SimpleC2Interface.h>

#include "rbv4l2_dec.h"
#include "rbv4l2_parse.h"

namespace android {

// The process-wide circuit breaker: after a hardware-class failure (session died, stall, firmware error) hardware decode is off for a while, the store
// stops offering its components. Opt-in only (RB_HWCODEC_BREAKER=1 or vendor.rubisco.hwdec.breaker=1); by default failures are only logged loudly. No off switch.
// OPT-IN (env RB_HWCODEC_BREAKER=1 or property vendor.rubisco.hwdec.breaker=1; default OFF): by default a failure fails that one session, loudly, and nothing
// else changes - hardware decode is the only video decoder and must never turn itself off.
struct RbHwBreaker {
    static bool enabled();                             // opted in
    static bool tripped();                             // opted in AND open
    static void trip(const char* why);                 // always logs loudly; opens the breaker only when enabled
    static constexpr int64_t kHoldNs = 10ll * 60 * 1000 * 1000 * 1000;   // 10 minutes
};

class C2RbV4l2Dec : public SimpleC2Component {
public:
    struct Spec {
        rbv4l2::Codec codec;
        const char* name;
        const char* mime;
    };
    static const std::vector<Spec>& specs();
    class IntfImpl;

    C2RbV4l2Dec(const Spec& spec, c2_node_id_t id, const std::shared_ptr<IntfImpl>& intfImpl);
    ~C2RbV4l2Dec() override;

    // SimpleC2Component
    c2_status_t onInit() override;
    c2_status_t onStop() override;
    void onReset() override;
    void onRelease() override;
    c2_status_t onFlush_sm() override;
    void process(const std::unique_ptr<C2Work>& work, const std::shared_ptr<C2BlockPool>& pool) override;
    c2_status_t drain(uint32_t drainMode, const std::shared_ptr<C2BlockPool>& pool) override;

private:
    struct Ready {                        // a decoded picture waiting to complete its work
        uint64_t tag;
        std::shared_ptr<C2Buffer> buffer;
    };

    bool openSession(uint32_t w, uint32_t h);
    bool zeroCopyLayoutOk(uint32_t w, uint32_t h);
    void closeSession();
    void onFrame(const rbv4l2::Frame& f);
    void deliveryLoop();
    void completeEmpty(uint64_t tag, uint32_t flags);
    void failAll(const char* why, bool tripBreaker);
    c2_status_t drainInternal();

    Spec mSpec;
    std::shared_ptr<IntfImpl> mIntf;
    rbv4l2::Decoder mDec;
    std::string mNode;

    std::mutex mMu;                       // everything below
    std::condition_variable mCv;
    std::shared_ptr<C2BlockPool> mPool;
    std::set<uint64_t> mTags;             // access units queued whose picture has not been delivered yet
    std::deque<Ready> mReady;
    std::vector<uint8_t> mCsd;            // SPS/PPS/VPS seen (re-sent after a flush); H.264 / HEVC only
    uint64_t mProcessingTag = ~0ull;      // the work process() is running: its pending entry does not exist yet
    bool mProcessing = false;
    int64_t mProcessedAtNs = 0;           // when the last process() returned (its pending entry appears just after)
    int64_t mLastOutputNs = 0;
    int64_t mLastStallLogNs = 0;            // the last picture out of the hardware (stall watchdog)
    uint64_t mLastTag = ~0ull;
    uint32_t mWidth = 0, mHeight = 0;
    bool mSessionOpen = false;
    bool mSignalledError = false;
    std::thread mDelivery;
    std::atomic<bool> mStopDelivery{false};
    uint64_t mFrames = 0;
    bool mMfc = false;                    // the node is the Tensor G4's MFC: no SysMMU, so only its own (pool) buffers are reachable: pictures are copied (NV12 -> NV12) into the output blocks
    bool mZeroCopy = false;               // the CAPTURE buffers are the output pool's own blocks (dmabuf import), no CPU copy
};

}  // namespace android
