// A V4L2 stateful (m2m, multi-planar) video decoder session: the Qualcomm Venus block of the OnePlus 6T (/dev/video13, qcom-venus-decoder).
// Pure C++17 + Linux headers (no Android): the Codec2 component (C2RbV4l2AvcDec) and the standalone host test (hwdec/probe/dec_test.cpp) use it.
//
// What the hardware taught us (docs/HWDEC.md): OUTPUT is set with the REAL stream size (a bigger hint makes the CAPTURE QBUF fail), the
// CAPTURE side (NV12, linear) appears after V4L2_EVENT_SOURCE_CHANGE, its visible rectangle is read from G_SELECTION *before* S_FMT, stride is the
// width aligned to 128 and scanlines to 32, at least min_buffers_for_capture buffers; V4L2_DEC_CMD_STOP ends the session with error 1001 on kernels
// without venus_dec.eos_null_addr, so draining is "wait until the output is quiet" unless that parameter is on.
#pragma once
#include <atomic>
#include <condition_variable>
#include <deque>
#include <memory>
#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace rbv4l2 {

// Which stateful decoder is behind a node: Qualcomm Venus (OnePlus 6T: bytesperline = width aligned to 128, scanlines aligned to 32) or the Samsung/Google
// MFC (s5p-mfc, Tensor G4 Pixel 9a: single-buffer NV12 with bytesperline = width aligned to 64 and buf_height = height aligned to 16, the chroma right after
// the luma; see docs/HWDEC.md section 7). Decided by VIDIOC_QUERYCAP's driver name.
enum class NodeKind { Venus, Mfc };
NodeKind nodeKind(const std::string& node);
// The capture layout the zero-copy output blocks must have for this kind of node: stride = width aligned to hAlign, scanlines = height aligned to vAlign.
struct CaptureAlign { uint32_t h, v; };
inline CaptureAlign captureAlign(NodeKind k) { return k == NodeKind::Mfc ? CaptureAlign{64, 16} : CaptureAlign{128, 32}; }

struct Frame {
    void* cookie = nullptr;    // import mode (setImportMode): the buffer the picture is in; the callback OWNS it from here on (y/uv are null then)
    uint64_t tag = 0;          // what was given to queueInput() for the access unit this picture belongs to
    uint32_t width = 0, height = 0;          // visible size
    const uint8_t* y = nullptr;              // visible top-left of the luma plane
    const uint8_t* uv = nullptr;             // visible top-left of the interleaved CbCr plane (NV12)
    uint32_t yStride = 0, uvStride = 0;
    bool error = false;                      // V4L2_BUF_FLAG_ERROR
};

// Parses the first SPS of an Annex-B H.264 buffer: the coded picture size after cropping. false when there is none.
bool parseH264Sps(const uint8_t* data, size_t size, uint32_t* width, uint32_t* height, uint32_t* profileIdc = nullptr, uint32_t* levelIdc = nullptr);

class Decoder {
public:
    using FrameCb = std::function<void(const Frame&)>;   // on the worker thread; the picture's memory is valid until it returns
    using EventCb = std::function<void(const char* what, uint32_t a, uint32_t b)>;  // "size" w h, "error" 0 0 (session died)

    Decoder();
    ~Decoder();

    // Zero-copy: the CAPTURE buffers are dmabufs the caller allocates (V4L2_MEMORY_DMABUF) instead of the driver's mmap ones. `alloc` is asked for a
    // buffer of at least `sizeimage` bytes whose NV12 layout is stride `bpl`, `scanlines` rows of Y then the CbCr plane right after (what Venus writes);
    // it may block. The picture comes back in Frame::cookie. `release` frees a cookie the decoder still holds (teardown). Call before open().
    struct CaptureBuf { int fd = -1; void* cookie = nullptr; };
    using CapAlloc = std::function<bool(uint32_t bpl, uint32_t scanlines, uint32_t sizeimage, CaptureBuf* out)>;
    using CapRelease = std::function<void(void* cookie)>;
    void setImportMode(CapAlloc alloc, CapRelease release) { mCapAlloc = std::move(alloc); mCapRelease = std::move(release); }

    // Opens `node`, sets the OUTPUT format (fourcc of the codec) for a stream of width x height, starts the worker thread.
    bool open(const std::string& node, uint32_t fourcc, uint32_t width, uint32_t height, FrameCb onFrame, EventCb onEvent = nullptr);
    void close();
    bool isOpen() const { return mFd >= 0; }

    // Queues an access unit (copied) for the hardware with `tag` as its timestamp. NEVER blocks: the worker feeds it when an input buffer is free. False only when the
    // session is dead or the queue is absurdly long.
    bool queueInput(const uint8_t* data, size_t size, uint64_t tag, int timeoutMs = 2000);

    // Waits until no picture came out for quietMs (or maxMs passed, or `idle()` says nothing is in flight): the end-of-stream drain.
    void drain(int quietMs, int maxMs);

    // events: "size" w h, "error" (the session died: poll error, hang up, dequeue error)
    // true after drain() ended the session with V4L2_DEC_CMD_STOP (the MFC): close() and open() again for more input
    bool finishedByDrain() const { return mStopped; }
    uint64_t framesOut() const { return mFramesOut.load(); }
    uint64_t inputsQueued() const { return mInputs.load(); }
    uint32_t inputBufferSize() const { return mOutSize; }
    std::string lastError() const { return mLastError; }

private:
    struct Buf {
        void* p[4] = {nullptr, nullptr, nullptr, nullptr};
        size_t len[4] = {0, 0, 0, 0};
        bool queued = false;
    };
    int xioctl(unsigned long req, void* arg);
    bool allocBufs(int type, std::vector<Buf>& bufs, uint32_t count);
    void freeBufs(int type, std::vector<Buf>& bufs);
    bool qCapBuffer(uint32_t i, const CaptureBuf* cb);
    void wake();
    void feedInputs();
    void startAllocator(uint32_t nslots);
    void stopAllocator();
    bool setupCapture();
    void teardownCapture();
    void loop();
    void fail(const char* what);
    struct AllocCtx;
    struct InItem { std::vector<uint8_t> d; uint64_t tag; };
    std::shared_ptr<AllocCtx> mAlloc;
    std::deque<InItem> mInQ;      // access units waiting for a free input buffer (guarded by mMu)
    int mWakeFd = -1;
    uint32_t mMinCapBufs = 4;

    int mFd = -1;
    NodeKind mKind = NodeKind::Venus;
    bool mStopped = false;
    FrameCb mOnFrame;
    EventCb mOnEvent;
    std::thread mThread;
    std::atomic<bool> mStop{false};
    std::atomic<bool> mDead{false};
    std::string mLastError;

    CapAlloc mCapAlloc;
    CapRelease mCapRelease;
    std::vector<void*> mCapCookie;   // import mode: the cookie of the buffer queued in each slot (null when the caller owns it)
    std::vector<Buf> mOut, mCap;
    uint32_t mOutSize = 0;
    uint32_t mCapNumPlanes = 1;
    uint32_t mCapBpl[2] = {0, 0}, mCapSize[2] = {0, 0};
    uint32_t mCapScan = 0;   // Venus Y scanlines = the picture height aligned to 32: the CbCr plane starts right after (NOT sizeimage/bpl*2/3: sizeimage has padding, 854x480 gave 481)
    uint32_t mCropX = 0, mCropY = 0, mCropW = 0, mCropH = 0;
    uint32_t mLimW = 0, mLimH = 0;   // the stream's own size: the hardware's crop is never allowed to be bigger (VP8 reports a 16-aligned height)
    bool mCapOn = false;

    std::mutex mMu;                 // guards mOut[].queued, the free-buffer wait, mLastFrameNs
    std::condition_variable mCv;
    std::atomic<uint64_t> mFramesOut{0}, mInputs{0};
    std::atomic<int64_t> mLastFrameNs{0};
    int mOutInFlight = 0;
};

}  // namespace rbv4l2
