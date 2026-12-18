// See rbv4l2_dec.h. The ioctl sequence is the one proven bit-exact on the 6T by hwdec/probe/v4l2dec_probe.c (H.264, 360p and 720p).
#include "rbv4l2_dec.h"

#include <errno.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <poll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include <algorithm>
#include <chrono>
#include <thread>
#include <cstdio>
#include <cstring>

#ifndef RBV4L2_LOG
#define RBV4L2_LOG(...) do { fprintf(stderr, "rbv4l2: " __VA_ARGS__); fputc('\n', stderr); } while (0)
#endif

namespace rbv4l2 {

namespace {

constexpr int OUT_T = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
constexpr int CAP_T = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;

int64_t nowNs() {
    timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return int64_t(t.tv_sec) * 1000000000 + t.tv_nsec;
}

// ---- H.264 SPS ----------------------------------------------------------------------------------------------------------------------------
struct Bits {
    const uint8_t* d;
    size_t n;     // bytes
    size_t pos = 0;  // bits
    bool bad = false;
    uint32_t u(int bits) {
        uint32_t v = 0;
        for (int i = 0; i < bits; i++) {
            if (pos >= n * 8) { bad = true; return 0; }
            v = (v << 1) | ((d[pos >> 3] >> (7 - (pos & 7))) & 1);
            pos++;
        }
        return v;
    }
    uint32_t ue() {
        int zeros = 0;
        while (!bad && u(1) == 0) {
            if (++zeros > 31) { bad = true; return 0; }
        }
        if (bad) return 0;
        return ((1u << zeros) - 1) + (zeros ? u(zeros) : 0);
    }
    int32_t se() {
        uint32_t k = ue();
        return (k & 1) ? int32_t((k + 1) / 2) : -int32_t(k / 2);
    }
    void skipScalingList(int size) {
        int last = 8, next = 8;
        for (int j = 0; j < size; j++) {
            if (next != 0) {
                int32_t delta = se();
                next = (last + delta + 256) % 256;
            }
            last = next == 0 ? last : next;
        }
    }
};

}  // namespace

NodeKind nodeKind(const std::string& node) {
    int fd = ::open(node.c_str(), O_RDWR | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) return NodeKind::Venus;
    v4l2_capability cap = {};
    NodeKind k = NodeKind::Venus;
    if (ioctl(fd, VIDIOC_QUERYCAP, &cap) == 0 && !strncmp((const char*)cap.driver, "s5p-mfc", 7)) k = NodeKind::Mfc;
    ::close(fd);
    return k;
}

bool parseH264Sps(const uint8_t* data, size_t size, uint32_t* width, uint32_t* height, uint32_t* profileIdc, uint32_t* levelIdc) {
    for (size_t i = 0; i + 4 < size; i++) {
        if (!(data[i] == 0 && data[i + 1] == 0 && (data[i + 2] == 1 || (data[i + 2] == 0 && data[i + 3] == 1)))) continue;
        size_t s = i + (data[i + 2] == 1 ? 3 : 4);
        if (s >= size || (data[s] & 0x1f) != 7) { i = s - 1; continue; }
        // payload up to the next start code, emulation prevention bytes removed
        std::vector<uint8_t> rbsp;
        for (size_t k = s + 1; k < size; k++) {
            if (k + 2 < size && data[k] == 0 && data[k + 1] == 0 && (data[k + 2] == 1 || data[k + 2] == 0)) break;
            if (rbsp.size() >= 2 && rbsp[rbsp.size() - 1] == 0 && rbsp[rbsp.size() - 2] == 0 && data[k] == 3) continue;
            rbsp.push_back(data[k]);
        }
        Bits b{rbsp.data(), rbsp.size()};
        uint32_t profile = b.u(8);
        b.u(8);
        uint32_t level = b.u(8);
        b.ue();  // sps id
        uint32_t chroma = 1;
        bool separate = false;
        switch (profile) {
            case 100: case 110: case 122: case 244: case 44: case 83: case 86: case 118: case 128: case 138: case 139: case 134: case 135: {
                chroma = b.ue();
                if (chroma == 3) separate = b.u(1);
                b.ue(); b.ue(); b.u(1);
                if (b.u(1)) {
                    for (int k = 0; k < (chroma != 3 ? 8 : 12) && !b.bad; k++) {
                        if (b.u(1)) b.skipScalingList(k < 6 ? 16 : 64);
                    }
                }
                break;
            }
            default: break;
        }
        b.ue();  // log2_max_frame_num_minus4
        uint32_t poc = b.ue();
        if (poc == 0) b.ue();
        else if (poc == 1) {
            b.u(1); b.se(); b.se();
            uint32_t n = b.ue();
            for (uint32_t k = 0; k < n && !b.bad; k++) b.se();
        }
        b.ue();  // max_num_ref_frames
        b.u(1);  // gaps
        uint32_t wMbs = b.ue() + 1;
        uint32_t hMap = b.ue() + 1;
        uint32_t frameMbsOnly = b.u(1);
        if (!frameMbsOnly) { b.u(1); }
        b.u(1);  // direct_8x8_inference
        uint32_t cl = 0, cr = 0, ct = 0, cb = 0;
        if (b.u(1)) { cl = b.ue(); cr = b.ue(); ct = b.ue(); cb = b.ue(); }
        if (b.bad || wMbs == 0 || hMap == 0 || wMbs > 1024 || hMap > 1024) return false;
        uint32_t chromaArrayType = separate ? 0 : chroma;
        uint32_t cux = chromaArrayType == 0 ? 1 : (chromaArrayType == 3 ? 1 : 2);
        uint32_t cuy = (chromaArrayType == 0 ? 1 : (chromaArrayType == 1 ? 2 : 1)) * (2 - frameMbsOnly);
        uint32_t w = wMbs * 16 - (cl + cr) * cux;
        uint32_t h = (2 - frameMbsOnly) * hMap * 16 - (ct + cb) * cuy;
        if (w == 0 || h == 0) return false;
        if (width) *width = w;
        if (height) *height = h;
        if (profileIdc) *profileIdc = profile;
        if (levelIdc) *levelIdc = level;
        return true;
    }
    return false;
}

// ---- Decoder ------------------------------------------------------------------------------------------------------------------------------
// Threads: the WORKER polls the node (events, input/output buffer returns, pictures) and feeds queued access units to the hardware; in import mode an
// ALLOCATOR thread fetches the next capture buffers from the caller (that may block for as long as the consumer holds the output pool's buffers: a paused or
// preloaded player is normal back-pressure, not a fault). Nothing the component's thread calls blocks: queueInput() only queues.
struct Decoder::AllocCtx {
    std::mutex m;
    std::condition_variable cv;
    std::deque<uint32_t> slots;   // capture slots waiting for a buffer
    bool dead = false;
    bool done = false;            // the thread has left its loop
    uint32_t queued = 0;          // capture buffers queued so far (the first STREAMON waits for the minimum)
};

Decoder::Decoder() = default;
Decoder::~Decoder() { close(); }

int Decoder::xioctl(unsigned long req, void* arg) {
    int e;
    do { e = ioctl(mFd, req, arg); } while (e < 0 && errno == EINTR);
    return e;
}

void Decoder::fail(const char* what) {
    char buf[160];
    snprintf(buf, sizeof buf, "%s: %s", what, strerror(errno));
    mLastError = buf;
    RBV4L2_LOG("FAIL %s", buf);
}

bool Decoder::allocBufs(int type, std::vector<Buf>& bufs, uint32_t count) {
    v4l2_requestbuffers rb = {};
    const bool dmabuf = type == CAP_T && mCapAlloc;
    rb.count = count; rb.type = type; rb.memory = dmabuf ? V4L2_MEMORY_DMABUF : V4L2_MEMORY_MMAP;
    if (xioctl(VIDIOC_REQBUFS, &rb) < 0) { fail("REQBUFS"); return false; }
    bufs.assign(rb.count, Buf{});
    if (dmabuf) { mCapCookie.assign(rb.count, nullptr); return true; }
    for (uint32_t i = 0; i < rb.count; i++) {
        v4l2_plane pl[VIDEO_MAX_PLANES] = {};
        v4l2_buffer q = {};
        q.type = type; q.memory = V4L2_MEMORY_MMAP; q.index = i; q.length = VIDEO_MAX_PLANES; q.m.planes = pl;
        if (xioctl(VIDIOC_QUERYBUF, &q) < 0) { fail("QUERYBUF"); return false; }
        for (uint32_t p = 0; p < q.length && p < 4; p++) {
            bufs[i].len[p] = pl[p].length;
            bufs[i].p[p] = mmap(nullptr, pl[p].length, PROT_READ | PROT_WRITE, MAP_SHARED, mFd, pl[p].m.mem_offset);
            if (bufs[i].p[p] == MAP_FAILED) { bufs[i].p[p] = nullptr; fail("mmap"); return false; }
        }
    }
    return true;
}

void Decoder::freeBufs(int type, std::vector<Buf>& bufs) {
    for (auto& b : bufs)
        for (int p = 0; p < 4; p++)
            if (b.p[p]) { munmap(b.p[p], b.len[p]); b.p[p] = nullptr; }
    bufs.clear();
    if (mFd >= 0) {
        v4l2_requestbuffers rb = {};
        rb.count = 0; rb.type = type; rb.memory = (type == CAP_T && mCapAlloc) ? V4L2_MEMORY_DMABUF : V4L2_MEMORY_MMAP;
        xioctl(VIDIOC_REQBUFS, &rb);
    }
}

// queues buffer `i` of the capture queue: the driver's own (mmap) one, or a fresh one from the caller (import mode)
bool Decoder::qCapBuffer(uint32_t i, const CaptureBuf* cb) {
    v4l2_plane pl[VIDEO_MAX_PLANES] = {};
    v4l2_buffer q = {};
    q.type = CAP_T; q.memory = cb ? V4L2_MEMORY_DMABUF : V4L2_MEMORY_MMAP; q.index = i; q.length = mCapNumPlanes; q.field = V4L2_FIELD_NONE; q.m.planes = pl;
    if (cb) { pl[0].m.fd = cb->fd; pl[0].length = mCapSize[0]; }
    if (xioctl(VIDIOC_QBUF, &q) < 0) { fail(cb ? "QBUF capture (dmabuf)" : "QBUF capture"); return false; }
    if (cb) mCapCookie[i] = cb->cookie;
    mCap[i].queued = true;
    return true;
}

bool Decoder::open(const std::string& node, uint32_t fourcc, uint32_t width, uint32_t height, FrameCb onFrame, EventCb onEvent) {
    close();
    mOnFrame = std::move(onFrame);
    mOnEvent = std::move(onEvent);
    mLimW = width; mLimH = height;
    mDead = false; mStop = false; mStopped = false; mFramesOut = 0; mInputs = 0; mOutInFlight = 0; mCapOn = false; mLastFrameNs = nowNs();
    mFd = ::open(node.c_str(), O_RDWR | O_NONBLOCK | O_CLOEXEC);
    if (mFd < 0) { fail("open node"); return false; }
    mWakeFd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    v4l2_capability cap = {};
    if (xioctl(VIDIOC_QUERYCAP, &cap) < 0 || !(cap.device_caps & V4L2_CAP_VIDEO_M2M_MPLANE)) { fail("not an m2m mplane node"); close(); return false; }
    mKind = !strncmp((const char*)cap.driver, "s5p-mfc", 7) ? NodeKind::Mfc : NodeKind::Venus;
    v4l2_format f = {};
    f.type = OUT_T;
    f.fmt.pix_mp.pixelformat = fourcc;
    f.fmt.pix_mp.width = width; f.fmt.pix_mp.height = height;
    f.fmt.pix_mp.num_planes = 1;
    // the MFC's default compressed buffer is 256 KiB (an I frame of a 1080p stream is bigger); it clamps to its own maximum (7 MiB on MFC v15+)
    if (mKind == NodeKind::Mfc) f.fmt.pix_mp.plane_fmt[0].sizeimage = 2u * 1024 * 1024;
    if (xioctl(VIDIOC_S_FMT, &f) < 0) { fail("S_FMT output"); close(); return false; }
    mOutSize = f.fmt.pix_mp.plane_fmt[0].sizeimage;
    v4l2_event_subscription es = {};
    es.type = V4L2_EVENT_SOURCE_CHANGE;
    if (xioctl(VIDIOC_SUBSCRIBE_EVENT, &es) < 0) { fail("SUBSCRIBE source change"); close(); return false; }
    es.type = V4L2_EVENT_EOS;
    xioctl(VIDIOC_SUBSCRIBE_EVENT, &es);
    if (!allocBufs(OUT_T, mOut, 6)) { close(); return false; }
    int t = OUT_T;
    if (xioctl(VIDIOC_STREAMON, &t) < 0) { fail("STREAMON output"); close(); return false; }
    RBV4L2_LOG("opened %s (%s) %ux%u, input buffers %zu x %u", node.c_str(), (const char*)cap.card, width, height, mOut.size(), mOutSize);
    mThread = std::thread([this] { loop(); });
    return true;
}

void Decoder::close() {
    mStop = true;
    mCv.notify_all();
    wake();
    if (mThread.joinable()) mThread.join();
    if (mFd >= 0) {
        int t = OUT_T;
        xioctl(VIDIOC_STREAMOFF, &t);
        teardownCapture();
        freeBufs(OUT_T, mOut);
        ::close(mFd);
        mFd = -1;
    }
    if (mWakeFd >= 0) { ::close(mWakeFd); mWakeFd = -1; }
    mOut.clear();
    mCap.clear();
    std::lock_guard<std::mutex> lk(mMu);
    mInQ.clear();
}

void Decoder::wake() {
    if (mWakeFd >= 0) {
        uint64_t one = 1;
        ssize_t r = ::write(mWakeFd, &one, sizeof one);
        (void)r;
    }
}

// the ALLOCATOR thread (import mode): fetches capture buffers for the free slots from the caller and queues them
void Decoder::startAllocator(uint32_t nslots) {
    auto ctx = std::make_shared<AllocCtx>();
    for (uint32_t i = 0; i < nslots; i++) ctx->slots.push_back(i);
    mAlloc = ctx;
    CapAlloc alloc = mCapAlloc;
    CapRelease release = mCapRelease;
    std::thread([this, ctx, alloc, release] {
        unsigned failures = 0;
        for (;;) {
            uint32_t slot;
            {
                std::unique_lock<std::mutex> lk(ctx->m);
                ctx->cv.wait(lk, [&] { return ctx->dead || !ctx->slots.empty(); });
                if (ctx->dead) break;
                slot = ctx->slots.front();
                ctx->slots.pop_front();
            }
            CaptureBuf cb;
            const int64_t t0 = nowNs();
            bool ok = alloc(mCapBpl[0], mCapScan, mCapSize[0], &cb);   // may block as long as the consumer holds the pool's buffers
            const int64_t ms = (nowNs() - t0) / 1000000;
            if (ms > 2000) RBV4L2_LOG("capture buffer for slot %u took %lld ms (the consumer holds the output buffers)", slot, (long long)ms);
            std::unique_lock<std::mutex> lk(ctx->m);
            if (ctx->dead) { if (ok && release) release(cb.cookie); break; }
            if (!ok) {
                lk.unlock();
                // a REAL error (not back-pressure): retry for a few seconds, then this session fails, loudly
                if (++failures > 50) {
                    std::lock_guard<std::mutex> g(ctx->m);
                    if (!ctx->dead) {
                        RBV4L2_LOG("FAIL: no capture buffer after %u attempts: the output pool keeps failing (see the C2 error above); this session fails", failures);
                        mLastError = "no capture buffer from the output pool";
                        mDead = true;
                        if (mOnEvent) mOnEvent("error", 0, 0);
                        mCv.notify_all();
                    }
                    return;
                }
                std::this_thread::sleep_for(std::chrono::milliseconds(100));
                lk.lock();
                if (ctx->dead) break;
                ctx->slots.push_front(slot);
                continue;
            }
            failures = 0;
            if (!qCapBuffer(slot, &cb)) {
                if (release) release(cb.cookie);
                mDead = true;
                if (mOnEvent) mOnEvent("error", 0, 0);
                mCv.notify_all();
                return;
            }
            ctx->queued++;
            ctx->cv.notify_all();
        }
        std::lock_guard<std::mutex> lk(ctx->m);
        ctx->done = true;
        ctx->cv.notify_all();
    }).detach();
}

void Decoder::stopAllocator() {
    std::shared_ptr<AllocCtx> ctx = std::move(mAlloc);
    if (!ctx) return;
    std::unique_lock<std::mutex> lk(ctx->m);
    ctx->dead = true;
    ctx->cv.notify_all();
    // the thread may be inside the caller's (blocking) alloc: it releases its buffer and leaves when that returns, so do not wait for it for long
    ctx->cv.wait_for(lk, std::chrono::milliseconds(1500), [&] { return ctx->done; });
}

bool Decoder::setupCapture() {
    v4l2_format f = {};
    f.type = CAP_T;
    if (xioctl(VIDIOC_G_FMT, &f) < 0) { fail("G_FMT capture"); return false; }
    v4l2_selection s = {};
    s.type = CAP_T; s.target = V4L2_SEL_TGT_COMPOSE;  // before S_FMT: S_FMT resets the crop
    bool haveSel = xioctl(VIDIOC_G_SELECTION, &s) == 0;
    if (!haveSel) {
        // the MFC answers only the single-planar capture type for the selection
        s = {};
        s.type = V4L2_BUF_TYPE_VIDEO_CAPTURE; s.target = V4L2_SEL_TGT_COMPOSE;
        haveSel = xioctl(VIDIOC_G_SELECTION, &s) == 0;
    }
    if (haveSel) { mCropX = s.r.left; mCropY = s.r.top; mCropW = s.r.width; mCropH = s.r.height; }
    else { mCropX = mCropY = 0; mCropW = f.fmt.pix_mp.width; mCropH = f.fmt.pix_mp.height; }
    f.fmt.pix_mp.pixelformat = V4L2_PIX_FMT_NV12;
    if (mKind == NodeKind::Mfc) f.fmt.pix_mp.num_planes = 1;
    if (xioctl(VIDIOC_S_FMT, &f) < 0) { fail("S_FMT capture"); return false; }
    if (mKind == NodeKind::Mfc) {
        // the MFC's S_FMT answers nothing: ask again for the layout it worked out for single-buffer NV12 (bytesperline 64-aligned, height 16-aligned, chroma right after the luma)
        f = {};
        f.type = CAP_T;
        if (xioctl(VIDIOC_G_FMT, &f) < 0) { fail("G_FMT capture after S_FMT"); return false; }
        if (f.fmt.pix_mp.pixelformat != V4L2_PIX_FMT_NV12 || f.fmt.pix_mp.num_planes != 1) { errno = EPROTO; fail("the MFC did not take single-buffer NV12"); return false; }
    }
    mCapNumPlanes = f.fmt.pix_mp.num_planes;
    for (uint32_t p = 0; p < mCapNumPlanes && p < 2; p++) { mCapBpl[p] = f.fmt.pix_mp.plane_fmt[p].bytesperline; mCapSize[p] = f.fmt.pix_mp.plane_fmt[p].sizeimage; }
    mCapScan = mKind == NodeKind::Mfc ? f.fmt.pix_mp.height : (f.fmt.pix_mp.height + 31) & ~31u;
    v4l2_control c = {};
    c.id = V4L2_CID_MIN_BUFFERS_FOR_CAPTURE;
    int minb = xioctl(VIDIOC_G_CTRL, &c) == 0 ? c.value : 4;
    mMinCapBufs = minb > 0 ? minb : 4;
    RBV4L2_LOG("capture NV12 %ux%u planes=%u bpl=%u size=%u crop=%ux%u+%u+%u min_bufs=%d", f.fmt.pix_mp.width, f.fmt.pix_mp.height, mCapNumPlanes,
               mCapBpl[0], mCapSize[0], mCropW, mCropH, mCropX, mCropY, minb);
    if (!allocBufs(CAP_T, mCap, mMinCapBufs + (mCapAlloc ? 2 : 4))) return false;
    if (mCapAlloc) {
        startAllocator(uint32_t(mCap.size()));
        // the minimum must be queued before the hardware starts: wait for the allocator (the consumer may hold buffers: this can take a while, never forever)
        const int64_t t0 = nowNs();
        for (;;) {
            std::shared_ptr<AllocCtx> ctx = mAlloc;
            std::unique_lock<std::mutex> lk(ctx->m);
            if (ctx->queued >= mMinCapBufs) break;
            if (mStop) return false;
            if (mDead) return false;
            ctx->cv.wait_for(lk, std::chrono::milliseconds(200));
            if ((nowNs() - t0) / 1000000 > 30000) { errno = ETIMEDOUT; fail("no capture buffers from the output pool within 30 s"); return false; }
        }
    } else {
        for (uint32_t i = 0; i < mCap.size(); i++)
            if (!qCapBuffer(i, nullptr)) return false;
    }
    int t = CAP_T;
    if (xioctl(VIDIOC_STREAMON, &t) < 0) { fail("STREAMON capture"); return false; }
    mCapOn = true;
    if (mOnEvent) mOnEvent("size", mLimW ? std::min(mCropW, mLimW) : mCropW, mLimH ? std::min(mCropH, mLimH) : mCropH);
    return true;
}

void Decoder::teardownCapture() {
    if (mFd < 0) return;
    stopAllocator();
    int t = CAP_T;
    xioctl(VIDIOC_STREAMOFF, &t);
    if (mCapRelease) {
        for (void*& c : mCapCookie) { if (c) { mCapRelease(c); c = nullptr; } }
    }
    freeBufs(CAP_T, mCap);
    mCapOn = false;
}

// Queues an access unit: it is copied and fed to the hardware by the worker as input buffers come free. Never blocks.
bool Decoder::queueInput(const uint8_t* data, size_t size, uint64_t tag, int) {
    if (mFd < 0 || mDead || mStop) return false;
    if (size > mOutSize) { RBV4L2_LOG("access unit of %zu bytes does not fit the %u byte input buffer", size, mOutSize); mLastError = "access unit larger than the input buffer"; return false; }
    {
        std::lock_guard<std::mutex> lk(mMu);
        if (mInQ.size() > 512) { mLastError = "input queue overflow (the hardware consumes nothing)"; RBV4L2_LOG("FAIL: %s", mLastError.c_str()); return false; }
        mInQ.push_back({std::vector<uint8_t>(data, data + size), tag});
        mInputs++;
    }
    wake();
    return true;
}

// worker: moves queued access units into free OUTPUT buffers
void Decoder::feedInputs() {
    std::lock_guard<std::mutex> lk(mMu);
    while (!mInQ.empty()) {
        int idx = -1;
        for (size_t i = 0; i < mOut.size(); i++) if (!mOut[i].queued) { idx = int(i); break; }
        if (idx < 0) return;
        InItem& it = mInQ.front();
        memcpy(mOut[idx].p[0], it.d.data(), it.d.size());
        v4l2_plane pl[1] = {};
        pl[0].bytesused = uint32_t(it.d.size());
        v4l2_buffer b = {};
        b.type = OUT_T; b.memory = V4L2_MEMORY_MMAP; b.index = idx; b.length = 1; b.m.planes = pl;
        b.timestamp.tv_sec = it.tag / 1000000; b.timestamp.tv_usec = it.tag % 1000000;
        if (xioctl(VIDIOC_QBUF, &b) < 0) {
            fail("QBUF output");
            mDead = true;
            if (mOnEvent) mOnEvent("error", 0, 0);
            return;
        }
        mOut[idx].queued = true;
        mOutInFlight++;
        mInQ.pop_front();
    }
}

void Decoder::drain(int quietMs, int maxMs) {
    if (mKind == NodeKind::Mfc && !mStopped && mFd >= 0 && !mDead) {
        // the stop command applies to what the hardware has been given: every queued access unit must be in the OUTPUT queue first
        const int64_t t0 = nowNs();
        for (;;) {
            bool fed;
            { std::lock_guard<std::mutex> lk(mMu); fed = mInQ.empty(); }
            if (fed || mStop || mDead || (nowNs() - t0) / 1000000 > maxMs) break;
            usleep(2000);
        }
        // the MFC implements the stateful decoder's stop command: it outputs every picture it still holds (the reorder depth: 2-3 frames the quiet wait lost)
        v4l2_decoder_cmd c = {};
        c.cmd = V4L2_DEC_CMD_STOP;
        if (xioctl(VIDIOC_DECODER_CMD, &c) == 0) { mStopped = true; quietMs = std::min(quietMs, 150); }
        else RBV4L2_LOG("DECODER_CMD STOP failed (%s): draining by quiet time", strerror(errno));
    }
    int64_t start = nowNs();
    mLastFrameNs = nowNs();
    while (!mStop && !mDead) {
        int64_t now = nowNs();
        bool inputDone;
        { std::lock_guard<std::mutex> lk(mMu); inputDone = mOutInFlight == 0 && mInQ.empty(); }
        if (inputDone && (now - mLastFrameNs.load()) / 1000000 >= quietMs) break;
        if ((now - start) / 1000000 >= maxMs) break;
        usleep(5000);
    }
}

void Decoder::loop() {
    while (!mStop) {
        feedInputs();
        pollfd pfd[2] = {};
        pfd[0].fd = mFd; pfd[0].events = POLLIN | POLLOUT | POLLPRI;
        pfd[1].fd = mWakeFd; pfd[1].events = POLLIN;
        int pr = poll(pfd, 2, 50);
        if (pr < 0 && errno != EINTR) { fail("poll"); break; }
        if (pr <= 0) continue;
        if (pfd[1].revents & POLLIN) { uint64_t v; ssize_t r = ::read(mWakeFd, &v, sizeof v); (void)r; }
        const short rev = pfd[0].revents;
        if (rev & POLLPRI) {
            v4l2_event ev = {};
            while (xioctl(VIDIOC_DQEVENT, &ev) == 0) {
                if (ev.type == V4L2_EVENT_SOURCE_CHANGE) {
                    RBV4L2_LOG("source change (changes %x)", ev.u.src_change.changes);
                    if (mCapOn) teardownCapture();
                    if (!setupCapture()) { mDead = true; if (mOnEvent) mOnEvent("error", 0, 0); mCv.notify_all(); return; }
                }
            }
        }
        if (rev & POLLOUT) {
            for (;;) {
                v4l2_plane pl[VIDEO_MAX_PLANES] = {};
                v4l2_buffer b = {};
                b.type = OUT_T; b.memory = V4L2_MEMORY_MMAP; b.length = 1; b.m.planes = pl;
                if (xioctl(VIDIOC_DQBUF, &b) < 0) break;
                std::lock_guard<std::mutex> lk(mMu);
                mOut[b.index].queued = false;
                mOutInFlight--;
                mCv.notify_all();
            }
            feedInputs();
        }
        if ((rev & POLLIN) && mCapOn) {
            for (;;) {
                v4l2_plane pl[VIDEO_MAX_PLANES] = {};
                v4l2_buffer b = {};
                b.type = CAP_T; b.memory = mCapAlloc ? V4L2_MEMORY_DMABUF : V4L2_MEMORY_MMAP; b.length = VIDEO_MAX_PLANES; b.m.planes = pl;
                if (xioctl(VIDIOC_DQBUF, &b) < 0) {
                    if (errno == EPIPE && mStopped) break;   // the stop command's end: nothing more will come out
                    if (errno != EAGAIN && errno != EINTR) { fail("DQBUF capture"); mDead = true; if (mOnEvent) mOnEvent("error", 0, 0); mCv.notify_all(); return; }
                    break;
                }
                mCap[b.index].queued = false;
                if (mCapAlloc) {
                    void* ck = mCapCookie[b.index];
                    mCapCookie[b.index] = nullptr;
                    if (pl[0].bytesused != 0 && mOnFrame && ck) {
                        Frame fr;
                        fr.cookie = ck;
                        fr.tag = uint64_t(b.timestamp.tv_sec) * 1000000 + uint64_t(b.timestamp.tv_usec);
                        fr.width = mLimW ? std::min(mCropW, mLimW) : mCropW; fr.height = mLimH ? std::min(mCropH, mLimH) : mCropH;
                        fr.error = (b.flags & V4L2_BUF_FLAG_ERROR) != 0;
                        fr.yStride = mCapBpl[0];
                        mOnFrame(fr);      // takes ownership of the cookie
                        mFramesOut++;
                        mLastFrameNs = nowNs();
                    } else if (ck && mCapRelease) {
                        mCapRelease(ck);   // an empty buffer: nothing to show
                    }
                    // the slot needs a fresh buffer: the allocator thread fetches it (the consumer may take its time)
                    if (std::shared_ptr<AllocCtx> ctx = mAlloc) {
                        std::lock_guard<std::mutex> lk(ctx->m);
                        ctx->slots.push_back(b.index);
                        ctx->cv.notify_all();
                    }
                    continue;
                }
                if (pl[0].bytesused != 0 && mOnFrame) {
                    Frame fr;
                    fr.tag = uint64_t(b.timestamp.tv_sec) * 1000000 + uint64_t(b.timestamp.tv_usec);
                    fr.width = mLimW ? std::min(mCropW, mLimW) : mCropW; fr.height = mLimH ? std::min(mCropH, mLimH) : mCropH;
                    fr.error = (b.flags & V4L2_BUF_FLAG_ERROR) != 0;
                    const uint8_t* base = (const uint8_t*)mCap[b.index].p[0];
                    fr.yStride = mCapBpl[0];
                    fr.y = base + size_t(mCropY) * fr.yStride + mCropX;
                    if (mCapNumPlanes >= 2) {
                        fr.uvStride = mCapBpl[1];
                        fr.uv = (const uint8_t*)mCap[b.index].p[1] + size_t(mCropY / 2) * fr.uvStride + mCropX;
                    } else {
                        uint32_t scan = mCapScan;
                        fr.uvStride = mCapBpl[0];
                        fr.uv = base + size_t(mCapBpl[0]) * scan + size_t(mCropY / 2) * fr.uvStride + mCropX;
                    }
                    mOnFrame(fr);
                    mFramesOut++;
                    mLastFrameNs = nowNs();
                }
                if (!mStop && mCapOn) qCapBuffer(b.index, nullptr);
            }
        }
        if (rev & (POLLERR | POLLHUP)) {
            if (mCapOn && (rev & POLLHUP)) { mDead = true; if (mOnEvent) mOnEvent("error", 0, 0); mCv.notify_all(); return; }
            usleep(2000);
        }
    }
}

}  // namespace rbv4l2
