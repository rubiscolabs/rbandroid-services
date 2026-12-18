// See C2RbV4l2Dec.h. The IntfImpl parameter set is AOSP's C2SoftAvcDec's (Apache-2.0, frameworks/av/media/codec2/components/avc).
//#define LOG_NDEBUG 0
#define LOG_TAG "C2RbV4l2Dec"
#include <log/log.h>

#include <C2Debug.h>
#include <C2PlatformSupport.h>
#include <SimpleC2Interface.h>
#include <linux/videodev2.h>
#include <media/stagefright/foundation/MediaDefs.h>
#include <sys/system_properties.h>
#include <system/graphics.h>
#include <unistd.h>

#include <chrono>
#include <cstring>

#include "C2RbV4l2Dec.h"

namespace android {

namespace {
constexpr size_t kMinInputBufferSize = 2 * 1024 * 1024;
constexpr uint32_t kMaxOutputDelay = 16;
// Pictures the hardware may hold = the capture buffers it keeps queued (min_buffers_for_capture + 2: H.264 5-6, HEVC 7, VP9 11, VP8 6) because they are blocks of the
// OUTPUT POOL (zero-copy): the pool must have more slots than that or a fetch can never be served. Per codec, the smallest that holds (docs/HWDEC.md).
uint32_t outputDelayFor(rbv4l2::Codec c) {
    if (rbv4l2::nodeKind(getenv("RB_V4L2_DEC_NODE") && *getenv("RB_V4L2_DEC_NODE") ? getenv("RB_V4L2_DEC_NODE") : "/dev/video13") == rbv4l2::NodeKind::Mfc) {
        // MFC: min_buffers_for_capture is the stream's DPB (H.264/HEVC up to 16 at level limits, typically 4-8), the zero-copy queue holds that + 2
        switch (c) {
            case rbv4l2::Codec::H264: return 14;
            case rbv4l2::Codec::HEVC: return 14;
            case rbv4l2::Codec::VP9: return 14;
            default: return 10;
        }
    }
    switch (c) {
        case rbv4l2::Codec::H264: return 9;
        case rbv4l2::Codec::HEVC: return 10;
        case rbv4l2::Codec::VP9: return 14;
        default: return 9;
    }
}
constexpr uint32_t kMaxDim = 4096;
constexpr char kNode[] = "/dev/video13";   // overridden by RB_V4L2_DEC_NODE
constexpr uint64_t kNoTag = ~0ull - 1;     // the tag of buffers whose picture nobody waits for (configuration, hidden frames)
inline uint32_t align128(uint32_t v) { return (v + 127) & ~127u; }
int64_t nowNs() {
    return std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
}
std::atomic<int64_t> gTrippedUntilNs{0};
}  // namespace

// ---- the breaker (opt-in) -----------------------------------------------------------------------------------------------------------------
bool RbHwBreaker::enabled() {
    if (getenv("RB_HWCODEC_BREAKER")) return true;
    char v[PROP_VALUE_MAX] = {};
    return __system_property_get("vendor.rubisco.hwdec.breaker", v) > 0 && !strcmp(v, "1");
}
bool RbHwBreaker::tripped() { return enabled() && nowNs() < gTrippedUntilNs.load(); }
void RbHwBreaker::trip(const char* why) {
    if (enabled()) gTrippedUntilNs = nowNs() + kHoldNs;
    ALOGE("RBHWCODEC HARDWARE DECODE FAILURE: %s%s", why, enabled() ? " (circuit breaker OPEN for 10 minutes)" : " (this session fails; hardware decode stays on)");
    fprintf(stderr, "rbhwcodec: HARDWARE DECODE FAILURE: %s\n", why);
}

const std::vector<C2RbV4l2Dec::Spec>& C2RbV4l2Dec::specs() {
    static const std::vector<Spec> s = {
        {rbv4l2::Codec::H264, "c2.rubisco.v4l2.avc.decoder", MEDIA_MIMETYPE_VIDEO_AVC},
        {rbv4l2::Codec::HEVC, "c2.rubisco.v4l2.hevc.decoder", MEDIA_MIMETYPE_VIDEO_HEVC},
        {rbv4l2::Codec::VP9, "c2.rubisco.v4l2.vp9.decoder", MEDIA_MIMETYPE_VIDEO_VP9},
        {rbv4l2::Codec::VP8, "c2.rubisco.v4l2.vp8.decoder", MEDIA_MIMETYPE_VIDEO_VP8},
    };
    return s;
}

class C2RbV4l2Dec::IntfImpl : public SimpleInterface<void>::BaseParams {
public:
    IntfImpl(const std::shared_ptr<C2ReflectorHelper>& helper, const Spec& spec)
        : SimpleInterface<void>::BaseParams(helper, spec.name, C2Component::KIND_DECODER, C2Component::DOMAIN_VIDEO, spec.mime) {
        noPrivateBuffers();
        noInputReferences();
        noOutputReferences();
        noInputLatency();
        noTimeStretch();

        addParameter(DefineParam(mActualOutputDelay, C2_PARAMKEY_OUTPUT_DELAY)
                         .withDefault(new C2PortActualDelayTuning::output(outputDelayFor(spec.codec)))
                         .withFields({C2F(mActualOutputDelay, value).inRange(0, kMaxOutputDelay)})
                         .withSetter(Setter<decltype(*mActualOutputDelay)>::StrictValueWithNoDeps)
                         .build());

        addParameter(DefineParam(mAttrib, C2_PARAMKEY_COMPONENT_ATTRIBUTES)
                         .withConstValue(new C2ComponentAttributesSetting(C2Component::ATTRIB_IS_TEMPORAL))
                         .build());

        addParameter(DefineParam(mSize, C2_PARAMKEY_PICTURE_SIZE)
                         .withDefault(new C2StreamPictureSizeInfo::output(0u, 320, 240))
                         .withFields({C2F(mSize, width).inRange(2, kMaxDim, 2), C2F(mSize, height).inRange(2, kMaxDim, 2)})
                         .withSetter(SizeSetter)
                         .build());

        addParameter(DefineParam(mMaxSize, C2_PARAMKEY_MAX_PICTURE_SIZE)
                         .withDefault(new C2StreamMaxPictureSizeTuning::output(0u, 320, 240))
                         .withFields({C2F(mSize, width).inRange(2, kMaxDim, 2), C2F(mSize, height).inRange(2, kMaxDim, 2)})
                         .withSetter(MaxPictureSizeSetter, mSize)
                         .build());

        switch (spec.codec) {
            case rbv4l2::Codec::H264:
                addParameter(
                    DefineParam(mProfileLevel, C2_PARAMKEY_PROFILE_LEVEL)
                        .withDefault(new C2StreamProfileLevelInfo::input(0u, C2Config::PROFILE_AVC_CONSTRAINED_BASELINE, C2Config::LEVEL_AVC_5_1))
                        .withFields({C2F(mProfileLevel, profile)
                                         .oneOf({C2Config::PROFILE_AVC_CONSTRAINED_BASELINE, C2Config::PROFILE_AVC_BASELINE, C2Config::PROFILE_AVC_MAIN,
                                                 C2Config::PROFILE_AVC_CONSTRAINED_HIGH, C2Config::PROFILE_AVC_PROGRESSIVE_HIGH, C2Config::PROFILE_AVC_HIGH}),
                                     C2F(mProfileLevel, level)
                                         .oneOf({C2Config::LEVEL_AVC_1, C2Config::LEVEL_AVC_1B, C2Config::LEVEL_AVC_1_1, C2Config::LEVEL_AVC_1_2,
                                                 C2Config::LEVEL_AVC_1_3, C2Config::LEVEL_AVC_2, C2Config::LEVEL_AVC_2_1, C2Config::LEVEL_AVC_2_2,
                                                 C2Config::LEVEL_AVC_3, C2Config::LEVEL_AVC_3_1, C2Config::LEVEL_AVC_3_2, C2Config::LEVEL_AVC_4,
                                                 C2Config::LEVEL_AVC_4_1, C2Config::LEVEL_AVC_4_2, C2Config::LEVEL_AVC_5, C2Config::LEVEL_AVC_5_1,
                                                 C2Config::LEVEL_AVC_5_2})})
                        .withSetter(ProfileLevelSetter, mSize)
                        .build());
                break;
            case rbv4l2::Codec::HEVC:
                addParameter(
                    DefineParam(mProfileLevel, C2_PARAMKEY_PROFILE_LEVEL)
                        .withDefault(new C2StreamProfileLevelInfo::input(0u, C2Config::PROFILE_HEVC_MAIN, C2Config::LEVEL_HEVC_MAIN_5_1))
                        .withFields({C2F(mProfileLevel, profile).oneOf({C2Config::PROFILE_HEVC_MAIN, C2Config::PROFILE_HEVC_MAIN_STILL}),
                                     C2F(mProfileLevel, level)
                                         .oneOf({C2Config::LEVEL_HEVC_MAIN_1, C2Config::LEVEL_HEVC_MAIN_2, C2Config::LEVEL_HEVC_MAIN_2_1,
                                                 C2Config::LEVEL_HEVC_MAIN_3, C2Config::LEVEL_HEVC_MAIN_3_1, C2Config::LEVEL_HEVC_MAIN_4,
                                                 C2Config::LEVEL_HEVC_MAIN_4_1, C2Config::LEVEL_HEVC_MAIN_5, C2Config::LEVEL_HEVC_MAIN_5_1,
                                                 C2Config::LEVEL_HEVC_MAIN_5_2, C2Config::LEVEL_HEVC_HIGH_4, C2Config::LEVEL_HEVC_HIGH_4_1,
                                                 C2Config::LEVEL_HEVC_HIGH_5, C2Config::LEVEL_HEVC_HIGH_5_1, C2Config::LEVEL_HEVC_HIGH_5_2})})
                        .withSetter(ProfileLevelSetter, mSize)
                        .build());
                break;
            case rbv4l2::Codec::VP9:
                addParameter(
                    DefineParam(mProfileLevel, C2_PARAMKEY_PROFILE_LEVEL)
                        .withDefault(new C2StreamProfileLevelInfo::input(0u, C2Config::PROFILE_VP9_0, C2Config::LEVEL_VP9_5))
                        .withFields({C2F(mProfileLevel, profile).oneOf({C2Config::PROFILE_VP9_0}),
                                     C2F(mProfileLevel, level)
                                         .oneOf({C2Config::LEVEL_VP9_1, C2Config::LEVEL_VP9_1_1, C2Config::LEVEL_VP9_2, C2Config::LEVEL_VP9_2_1,
                                                 C2Config::LEVEL_VP9_3, C2Config::LEVEL_VP9_3_1, C2Config::LEVEL_VP9_4, C2Config::LEVEL_VP9_4_1,
                                                 C2Config::LEVEL_VP9_5})})
                        .withSetter(ProfileLevelSetter, mSize)
                        .build());
                break;
            default:   // VP8
                addParameter(
                    DefineParam(mProfileLevel, C2_PARAMKEY_PROFILE_LEVEL)
                        .withDefault(new C2StreamProfileLevelInfo::input(0u, C2Config::PROFILE_VP8_0, C2Config::LEVEL_UNUSED))
                        .withFields({C2F(mProfileLevel, profile).equalTo(PROFILE_VP8_0), C2F(mProfileLevel, level).equalTo(LEVEL_UNUSED)})
                        .withSetter(ProfileLevelSetter, mSize)
                        .build());
                break;
        }

        addParameter(DefineParam(mMaxInputSize, C2_PARAMKEY_INPUT_MAX_BUFFER_SIZE)
                         .withDefault(new C2StreamMaxBufferSizeInfo::input(0u, kMinInputBufferSize))
                         .withFields({C2F(mMaxInputSize, value).any()})
                         .calculatedAs(MaxInputSizeSetter, mMaxSize)
                         .build());

        std::shared_ptr<C2StreamColorInfo::output> defaultColorInfo =
            C2StreamColorInfo::output::AllocShared({C2ChromaOffsetStruct::ITU_YUV_420_0()}, 0u, 8u /* bitDepth */, C2Color::YUV_420);
        helper->addStructDescriptors<C2ChromaOffsetStruct>();
        addParameter(DefineParam(mColorInfo, C2_PARAMKEY_CODED_COLOR_INFO).withConstValue(defaultColorInfo).build());

        addParameter(
            DefineParam(mDefaultColorAspects, C2_PARAMKEY_DEFAULT_COLOR_ASPECTS)
                .withDefault(new C2StreamColorAspectsTuning::output(0u, C2Color::RANGE_UNSPECIFIED, C2Color::PRIMARIES_UNSPECIFIED,
                                                                    C2Color::TRANSFER_UNSPECIFIED, C2Color::MATRIX_UNSPECIFIED))
                .withFields({C2F(mDefaultColorAspects, range).inRange(C2Color::RANGE_UNSPECIFIED, C2Color::RANGE_OTHER),
                             C2F(mDefaultColorAspects, primaries).inRange(C2Color::PRIMARIES_UNSPECIFIED, C2Color::PRIMARIES_OTHER),
                             C2F(mDefaultColorAspects, transfer).inRange(C2Color::TRANSFER_UNSPECIFIED, C2Color::TRANSFER_OTHER),
                             C2F(mDefaultColorAspects, matrix).inRange(C2Color::MATRIX_UNSPECIFIED, C2Color::MATRIX_OTHER)})
                .withSetter(DefaultColorAspectsSetter)
                .build());

        addParameter(
            DefineParam(mCodedColorAspects, C2_PARAMKEY_VUI_COLOR_ASPECTS)
                .withDefault(new C2StreamColorAspectsInfo::input(0u, C2Color::RANGE_LIMITED, C2Color::PRIMARIES_UNSPECIFIED,
                                                                 C2Color::TRANSFER_UNSPECIFIED, C2Color::MATRIX_UNSPECIFIED))
                .withFields({C2F(mCodedColorAspects, range).inRange(C2Color::RANGE_UNSPECIFIED, C2Color::RANGE_OTHER),
                             C2F(mCodedColorAspects, primaries).inRange(C2Color::PRIMARIES_UNSPECIFIED, C2Color::PRIMARIES_OTHER),
                             C2F(mCodedColorAspects, transfer).inRange(C2Color::TRANSFER_UNSPECIFIED, C2Color::TRANSFER_OTHER),
                             C2F(mCodedColorAspects, matrix).inRange(C2Color::MATRIX_UNSPECIFIED, C2Color::MATRIX_OTHER)})
                .withSetter(CodedColorAspectsSetter)
                .build());

        addParameter(
            DefineParam(mColorAspects, C2_PARAMKEY_COLOR_ASPECTS)
                .withDefault(new C2StreamColorAspectsInfo::output(0u, C2Color::RANGE_UNSPECIFIED, C2Color::PRIMARIES_UNSPECIFIED,
                                                                  C2Color::TRANSFER_UNSPECIFIED, C2Color::MATRIX_UNSPECIFIED))
                .withFields({C2F(mColorAspects, range).inRange(C2Color::RANGE_UNSPECIFIED, C2Color::RANGE_OTHER),
                             C2F(mColorAspects, primaries).inRange(C2Color::PRIMARIES_UNSPECIFIED, C2Color::PRIMARIES_OTHER),
                             C2F(mColorAspects, transfer).inRange(C2Color::TRANSFER_UNSPECIFIED, C2Color::TRANSFER_OTHER),
                             C2F(mColorAspects, matrix).inRange(C2Color::MATRIX_UNSPECIFIED, C2Color::MATRIX_OTHER)})
                .withSetter(ColorAspectsSetter, mDefaultColorAspects, mCodedColorAspects)
                .build());

        addParameter(DefineParam(mPixelFormat, C2_PARAMKEY_PIXEL_FORMAT)
                         .withConstValue(new C2StreamPixelFormatInfo::output(0u, HAL_PIXEL_FORMAT_YCBCR_420_888))
                         .build());
    }

    static C2R SizeSetter(bool mayBlock, const C2P<C2StreamPictureSizeInfo::output>& oldMe, C2P<C2StreamPictureSizeInfo::output>& me) {
        (void)mayBlock;
        C2R res = C2R::Ok();
        if (!me.F(me.v.width).supportsAtAll(me.v.width)) {
            res = res.plus(C2SettingResultBuilder::BadValue(me.F(me.v.width)));
            me.set().width = oldMe.v.width;
        }
        if (!me.F(me.v.height).supportsAtAll(me.v.height)) {
            res = res.plus(C2SettingResultBuilder::BadValue(me.F(me.v.height)));
            me.set().height = oldMe.v.height;
        }
        return res;
    }

    static C2R MaxPictureSizeSetter(bool mayBlock, C2P<C2StreamMaxPictureSizeTuning::output>& me, const C2P<C2StreamPictureSizeInfo::output>& size) {
        (void)mayBlock;
        me.set().width = c2_min(c2_max(me.v.width, size.v.width), kMaxDim);
        me.set().height = c2_min(c2_max(me.v.height, size.v.height), kMaxDim);
        return C2R::Ok();
    }

    static C2R MaxInputSizeSetter(bool mayBlock, C2P<C2StreamMaxBufferSizeInfo::input>& me, const C2P<C2StreamMaxPictureSizeTuning::output>& maxSize) {
        (void)mayBlock;
        me.set().value = c2_max((((maxSize.v.width + 15) / 16) * ((maxSize.v.height + 15) / 16) * 192), kMinInputBufferSize);
        return C2R::Ok();
    }

    static C2R ProfileLevelSetter(bool mayBlock, C2P<C2StreamProfileLevelInfo::input>& me, const C2P<C2StreamPictureSizeInfo::output>& size) {
        (void)mayBlock; (void)size; (void)me;
        return C2R::Ok();
    }

    template <typename T>
    static void clampAspects(T& me) {
        if (me.v.range > C2Color::RANGE_OTHER) me.set().range = C2Color::RANGE_OTHER;
        if (me.v.primaries > C2Color::PRIMARIES_OTHER) me.set().primaries = C2Color::PRIMARIES_OTHER;
        if (me.v.transfer > C2Color::TRANSFER_OTHER) me.set().transfer = C2Color::TRANSFER_OTHER;
        if (me.v.matrix > C2Color::MATRIX_OTHER) me.set().matrix = C2Color::MATRIX_OTHER;
    }
    static C2R DefaultColorAspectsSetter(bool mayBlock, C2P<C2StreamColorAspectsTuning::output>& me) { (void)mayBlock; clampAspects(me); return C2R::Ok(); }
    static C2R CodedColorAspectsSetter(bool mayBlock, C2P<C2StreamColorAspectsInfo::input>& me) { (void)mayBlock; clampAspects(me); return C2R::Ok(); }

    static C2R ColorAspectsSetter(bool mayBlock, C2P<C2StreamColorAspectsInfo::output>& me, const C2P<C2StreamColorAspectsTuning::output>& def,
                                  const C2P<C2StreamColorAspectsInfo::input>& coded) {
        (void)mayBlock;
        me.set().range = coded.v.range == RANGE_UNSPECIFIED ? def.v.range : coded.v.range;
        me.set().primaries = coded.v.primaries == PRIMARIES_UNSPECIFIED ? def.v.primaries : coded.v.primaries;
        me.set().transfer = coded.v.transfer == TRANSFER_UNSPECIFIED ? def.v.transfer : coded.v.transfer;
        me.set().matrix = coded.v.matrix == MATRIX_UNSPECIFIED ? def.v.matrix : coded.v.matrix;
        return C2R::Ok();
    }

    std::shared_ptr<C2StreamColorAspectsInfo::output> getColorAspects_l() { return mColorAspects; }

private:
    std::shared_ptr<C2StreamProfileLevelInfo::input> mProfileLevel;
    std::shared_ptr<C2StreamPictureSizeInfo::output> mSize;
    std::shared_ptr<C2StreamMaxPictureSizeTuning::output> mMaxSize;
    std::shared_ptr<C2StreamMaxBufferSizeInfo::input> mMaxInputSize;
    std::shared_ptr<C2StreamColorInfo::output> mColorInfo;
    std::shared_ptr<C2StreamColorAspectsInfo::input> mCodedColorAspects;
    std::shared_ptr<C2StreamColorAspectsTuning::output> mDefaultColorAspects;
    std::shared_ptr<C2StreamColorAspectsInfo::output> mColorAspects;
    std::shared_ptr<C2StreamPixelFormatInfo::output> mPixelFormat;
};

// the component's interface for the store (createInterface) and the traits it lists
std::shared_ptr<C2ComponentInterface> CreateRbV4l2DecInterface(const C2RbV4l2Dec::Spec& spec, const std::shared_ptr<C2ReflectorHelper>& helper, c2_node_id_t id) {
    return std::make_shared<SimpleInterface<C2RbV4l2Dec::IntfImpl>>(spec.name, id, std::make_shared<C2RbV4l2Dec::IntfImpl>(helper, spec));
}
std::shared_ptr<C2Component> CreateRbV4l2Dec(const C2RbV4l2Dec::Spec& spec, const std::shared_ptr<C2ReflectorHelper>& helper, c2_node_id_t id) {
    return std::make_shared<C2RbV4l2Dec>(spec, id, std::make_shared<C2RbV4l2Dec::IntfImpl>(helper, spec));
}

// ---------------------------------------------------------------------------------------------------------------------------------------------
C2RbV4l2Dec::C2RbV4l2Dec(const Spec& spec, c2_node_id_t id, const std::shared_ptr<IntfImpl>& intfImpl)
    : SimpleC2Component(std::make_shared<SimpleInterface<IntfImpl>>(spec.name, id, intfImpl)), mSpec(spec), mIntf(intfImpl) {
    const char* n = getenv("RB_V4L2_DEC_NODE");
    mNode = n && *n ? n : kNode;
}

C2RbV4l2Dec::~C2RbV4l2Dec() { onRelease(); }

c2_status_t C2RbV4l2Dec::onInit() {
    mStopDelivery = false;
    if (!mDelivery.joinable()) mDelivery = std::thread([this] { deliveryLoop(); });
    return C2_OK;
}

void C2RbV4l2Dec::closeSession() {
    mDec.close();
    std::lock_guard<std::mutex> lk(mMu);
    mSessionOpen = false;
    mTags.clear();
    mReady.clear();
}

c2_status_t C2RbV4l2Dec::onStop() {
    closeSession();
    std::lock_guard<std::mutex> lk(mMu);
    mCsd.clear();
    mSignalledError = false;
    mWidth = mHeight = 0;
    return C2_OK;
}

void C2RbV4l2Dec::onReset() { (void)onStop(); }

void C2RbV4l2Dec::onRelease() {
    closeSession();
    mStopDelivery = true;
    mCv.notify_all();
    if (mDelivery.joinable()) mDelivery.join();
    std::lock_guard<std::mutex> lk(mMu);
    mPool.reset();
}

c2_status_t C2RbV4l2Dec::onFlush_sm() {
    // the session is rebuilt lazily from the next access unit (the stored parameter sets go first): the hardware has no cheap flush
    closeSession();
    return C2_OK;
}

static void fillEmpty(const std::unique_ptr<C2Work>& work, uint32_t flags, c2_status_t result = C2_OK) {
    work->worklets.front()->output.flags = (C2FrameData::flags_t)flags;
    work->worklets.front()->output.buffers.clear();
    work->worklets.front()->output.ordinal = work->input.ordinal;
    work->workletsProcessed = 1u;
    work->result = result;
}

void C2RbV4l2Dec::completeEmpty(uint64_t tag, uint32_t flags) {
    finish(tag, [flags](const std::unique_ptr<C2Work>& work) { fillEmpty(work, flags); });
}

// A hardware-class failure: every work still waiting for a picture completes with an error (MediaCodec reports it, the app retries with the software
// decoder), and the breaker keeps new requests away from the hardware for a while.
void C2RbV4l2Dec::failAll(const char* why, bool tripBreaker) {
    std::vector<uint64_t> left;
    {
        std::lock_guard<std::mutex> lk(mMu);
        mSignalledError = true;
        for (uint64_t t : mTags) left.push_back(t);
        mTags.clear();
        mReady.clear();
    }
    ALOGE("rbhwcodec %s: %s: failing %zu pending works", mSpec.name, why, left.size());
    if (tripBreaker) RbHwBreaker::trip(why);
    for (uint64_t t : left) finish(t, [](const std::unique_ptr<C2Work>& work) { fillEmpty(work, 0, C2_CORRUPTED); });
}

// Zero-copy needs the output pool's YCBCR_420_888 block to have the decoder's own NV12 layout: stride = the decoder's bytesperline (Venus: width aligned to 128,
// MFC: 64), the CbCr plane right after `scanlines` (Venus: height aligned to 32, MFC: 16) rows, interleaved. Checked on one real block of the pool.
bool C2RbV4l2Dec::zeroCopyLayoutOk(uint32_t w, uint32_t h) {
    std::shared_ptr<C2BlockPool> pool;
    {
        std::lock_guard<std::mutex> lk(mMu);
        pool = mPool;
    }
    if (!pool) return false;
    const rbv4l2::CaptureAlign al = rbv4l2::captureAlign(rbv4l2::nodeKind(mNode));   // Venus 128 x 32, MFC 64 x 16
    const uint32_t bpl = (w + al.h - 1) / al.h * al.h, scan = (h + al.v - 1) / al.v * al.v;
    std::shared_ptr<C2GraphicBlock> blk;
    C2MemoryUsage usage = {C2MemoryUsage::CPU_READ, C2MemoryUsage::CPU_WRITE};
    if (pool->fetchGraphicBlock(bpl, scan, HAL_PIXEL_FORMAT_YCBCR_420_888, usage, &blk) != C2_OK || !blk) return false;
    const C2Handle* hd = blk->handle();
    if (!hd || hd->numFds < 1) return false;
    C2GraphicView v = blk->map().get();
    if (v.error() != C2_OK) return false;
    const C2PlanarLayout& l = v.layout();
    uint8_t* const* d = v.data();
    const bool ok = l.type == C2PlanarLayout::TYPE_YUV && l.numPlanes == 3 && l.planes[C2PlanarLayout::PLANE_Y].rowInc == int32_t(bpl) &&
                    l.planes[C2PlanarLayout::PLANE_Y].colInc == 1 && l.planes[C2PlanarLayout::PLANE_U].colInc == 2 && l.planes[C2PlanarLayout::PLANE_V].colInc == 2 &&
                    l.planes[C2PlanarLayout::PLANE_U].rowInc == int32_t(bpl) && d[C2PlanarLayout::PLANE_U] - d[C2PlanarLayout::PLANE_Y] == ptrdiff_t(bpl) * scan &&
                    d[C2PlanarLayout::PLANE_V] == d[C2PlanarLayout::PLANE_U] + 1;
    ALOGI("rbv4l2: zero-copy layout check %ux%u (bpl %u, %u rows): %s (rowInc %d, U-Y %td)", w, h, bpl, scan, ok ? "OK" : "MISMATCH",
          l.planes[C2PlanarLayout::PLANE_Y].rowInc, d[C2PlanarLayout::PLANE_U] - d[C2PlanarLayout::PLANE_Y]);
    return ok;
}

bool C2RbV4l2Dec::openSession(uint32_t w, uint32_t h) {
    mDec.close();
    {
        // test hook (docs/HWDEC.md): `setprop debug.rubisco.hwdec.failopen 1` makes the session open fail like a dead decoder would: opens the breaker
        char v[PROP_VALUE_MAX] = {};
        if (__system_property_get("debug.rubisco.hwdec.failopen", v) > 0 && !strcmp(v, "1")) {
            RbHwBreaker::trip("test hook debug.rubisco.hwdec.failopen=1: cannot open the decoder");
            return false;
        }
    }
    mMfc = rbv4l2::nodeKind(mNode) == rbv4l2::NodeKind::Mfc;
    // the MFC's DMA is not behind an IOMMU (docs/HWDEC.md section 7): imported buffers (any page of RAM) are not reachable, so the MFC always decodes into its own
    // pool buffers and the picture is copied (a plain NV12 -> NV12 memcpy, hardware decoding all the same)
    mZeroCopy = !mMfc && getenv("RB_V4L2_COPY") == nullptr && zeroCopyLayoutOk(w, h);
    if (mZeroCopy) {
        mDec.setImportMode(
            [this](uint32_t bpl, uint32_t scan, uint32_t, rbv4l2::Decoder::CaptureBuf* out) {
                std::shared_ptr<C2BlockPool> pool;
                {
                    std::lock_guard<std::mutex> lk(mMu);
                    pool = mPool;
                }
                if (!pool) return false;
                std::shared_ptr<C2GraphicBlock> blk;
                C2MemoryUsage usage = {C2MemoryUsage::CPU_READ, C2MemoryUsage::CPU_WRITE};
                c2_status_t e = pool->fetchGraphicBlock(bpl, scan, HAL_PIXEL_FORMAT_YCBCR_420_888, usage, &blk);
                if (e != C2_OK || !blk) { ALOGE("rbhwcodec: output pool fetchGraphicBlock(%ux%u) failed: c2_status %d", bpl, scan, e); return false; }
                const C2Handle* hd = blk->handle();
                if (!hd || hd->numFds < 1) return false;
                out->fd = hd->data[0];                       // the dma-buf (the kernel holds its own reference while it is queued)
                out->cookie = new std::shared_ptr<C2GraphicBlock>(std::move(blk));
                return true;
            },
            [](void* ck) { delete static_cast<std::shared_ptr<C2GraphicBlock>*>(ck); });
    } else {
        mDec.setImportMode(nullptr, nullptr);
    }
    bool ok = mDec.open(
        mNode, rbv4l2::fourccOf(mSpec.codec), w, h, [this](const rbv4l2::Frame& f) { onFrame(f); },
        [this](const char* what, uint32_t, uint32_t) {
            if (!strcmp(what, "error")) {
                // from the worker thread: the session died (firmware / driver)
                std::thread([this] { failAll("the V4L2 decoder session died", false); }).detach();
            }
        });
    if (!ok) {
        ALOGE("rbv4l2: cannot open %s: %s", mNode.c_str(), mDec.lastError().c_str());
        ALOGE("RBHWCODEC: this session cannot be opened: %s (the Venus node allows at most 16 concurrent sessions; EAGAIN = limit reached)", mDec.lastError().c_str());
        return false;
    }
    std::lock_guard<std::mutex> lk(mMu);
    mSessionOpen = true;
    mWidth = w; mHeight = h;
    mLastOutputNs = nowNs();
    return true;
}

// NV12 (the Venus capture) -> the YV12 block of the output pool
void C2RbV4l2Dec::onFrame(const rbv4l2::Frame& f) {
    std::shared_ptr<C2GraphicBlock> own;   // zero-copy: the block the hardware wrote into
    if (f.cookie) {
        auto* sp = static_cast<std::shared_ptr<C2GraphicBlock>*>(f.cookie);
        own = std::move(*sp);
        delete sp;
    }
    std::shared_ptr<C2BlockPool> pool;
    {
        std::lock_guard<std::mutex> lk(mMu);
        mLastOutputNs = nowNs();
        if (mTags.find(f.tag) == mTags.end()) return;   // flushed away
        pool = mPool;
    }
    if (!pool) return;
    if (own) {
        if (f.error) {
            std::thread([this] { failAll("the hardware flagged a picture as corrupt", false); }).detach();
            return;
        }
        std::shared_ptr<C2Buffer> buffer = createGraphicBuffer(std::move(own), C2Rect(f.width, f.height));
        {
            IntfImpl::Lock lock = mIntf->lock();
            buffer->setInfo(mIntf->getColorAspects_l());
        }
        std::lock_guard<std::mutex> lk(mMu);
        mReady.push_back({f.tag, std::move(buffer)});
        mFrames++;
        mCv.notify_all();
        return;
    }
    if (f.error) {
        std::thread([this] { failAll("the hardware flagged a picture as corrupt", false); }).detach();
        return;
    }
    std::shared_ptr<C2GraphicBlock> block;
    C2MemoryUsage usage = {C2MemoryUsage::CPU_READ, C2MemoryUsage::CPU_WRITE};
    c2_status_t err = mMfc ? pool->fetchGraphicBlock(f.width, f.height, HAL_PIXEL_FORMAT_YCBCR_420_888, usage, &block)
                           : pool->fetchGraphicBlock(align128(f.width), f.height, HAL_PIXEL_FORMAT_YV12, usage, &block);
    if (err != C2_OK || !block) {
        ALOGE("rbv4l2: fetchGraphicBlock failed %d", err);
        std::thread([this] { failAll("no output buffer", false); }).detach();
        return;
    }
    {
        C2GraphicView view = block->map().get();
        if (view.error() != C2_OK) {
            ALOGE("rbv4l2: map failed %d", view.error());
            std::thread([this] { failAll("cannot map the output buffer", false); }).detach();
            return;
        }
        const C2PlanarLayout& layout = view.layout();
        uint8_t* const* data = view.data();
        const C2PlaneInfo& py = layout.planes[C2PlanarLayout::PLANE_Y];
        const C2PlaneInfo& pu = layout.planes[C2PlanarLayout::PLANE_U];
        const C2PlaneInfo& pv = layout.planes[C2PlanarLayout::PLANE_V];
        uint8_t* dy = data[C2PlanarLayout::PLANE_Y];
        uint8_t* du = data[C2PlanarLayout::PLANE_U];
        uint8_t* dv = data[C2PlanarLayout::PLANE_V];
        if (mMfc && py.colInc == 1 && pu.colInc == 2 && pv.colInc == 2 && dv == du + 1) {
            // the block is NV12 (rbgralloc's YCBCR_420_888) like the MFC's picture: rows of luma, rows of interleaved CbCr
            for (uint32_t r = 0; r < f.height; r++) memcpy(dy + size_t(r) * py.rowInc, f.y + size_t(r) * f.yStride, f.width);
            for (uint32_t r = 0; r < f.height / 2; r++) memcpy(du + size_t(r) * pu.rowInc, f.uv + size_t(r) * f.uvStride, f.width & ~1u);
        } else {
        for (uint32_t r = 0; r < f.height; r++) {
            if (py.colInc == 1) {
                memcpy(dy + size_t(r) * py.rowInc, f.y + size_t(r) * f.yStride, f.width);
            } else {
                for (uint32_t x = 0; x < f.width; x++) dy[size_t(r) * py.rowInc + size_t(x) * py.colInc] = f.y[size_t(r) * f.yStride + x];
            }
        }
        const uint32_t cw = f.width / 2, ch = f.height / 2;
        for (uint32_t r = 0; r < ch; r++) {
            const uint8_t* src = f.uv + size_t(r) * f.uvStride;
            uint8_t* rowU = du + size_t(r) * pu.rowInc;
            uint8_t* rowV = dv + size_t(r) * pv.rowInc;
            if (pu.colInc == 1 && pv.colInc == 1) {
                for (uint32_t x = 0; x < cw; x++) { rowU[x] = src[2 * x]; rowV[x] = src[2 * x + 1]; }
            } else {
                for (uint32_t x = 0; x < cw; x++) { rowU[size_t(x) * pu.colInc] = src[2 * x]; rowV[size_t(x) * pv.colInc] = src[2 * x + 1]; }
            }
        }
        }
    }
    std::shared_ptr<C2Buffer> buffer = createGraphicBuffer(std::move(block), C2Rect(f.width, f.height));
    {
        IntfImpl::Lock lock = mIntf->lock();
        buffer->setInfo(mIntf->getColorAspects_l());
    }
    std::lock_guard<std::mutex> lk(mMu);
    mReady.push_back({f.tag, std::move(buffer)});
    mFrames++;
    mCv.notify_all();
}

// Completes works with the pictures that came out, and watches the hardware. A picture whose work is the one process() is running, or the one
// process() returned a moment ago (SimpleC2Component moves a returned work to its pending map just after), waits until that entry exists.
void C2RbV4l2Dec::deliveryLoop() {
    constexpr int64_t kSettleNs = 5 * 1000 * 1000;
    constexpr int64_t kStallNs = 3ll * 1000 * 1000 * 1000;
    std::unique_lock<std::mutex> lk(mMu);
    while (!mStopDelivery) {
        bool delivered = false;
        for (auto it = mReady.begin(); it != mReady.end(); ++it) {
            const int64_t now = nowNs();
            if (mProcessing && it->tag == mProcessingTag) continue;
            if (it->tag == mLastTag && now < mProcessedAtNs + kSettleNs) continue;
            Ready r = std::move(*it);
            mReady.erase(it);
            mTags.erase(r.tag);
            lk.unlock();
            std::shared_ptr<C2Buffer> buf = r.buffer;
            finish(r.tag, [buf](const std::unique_ptr<C2Work>& work) {
                work->worklets.front()->output.flags = (C2FrameData::flags_t)0;
                work->worklets.front()->output.buffers.clear();
                work->worklets.front()->output.buffers.push_back(buf);
                work->worklets.front()->output.ordinal = work->input.ordinal;
                work->workletsProcessed = 1u;
                work->result = C2_OK;
            });
            lk.lock();
            delivered = true;
            mCv.notify_all();
            break;
        }
        if (!delivered) {
            // stall watchdog: far more access units in flight than any reorder depth, and no picture for seconds
            if (mSessionOpen && !mSignalledError && mTags.size() > 24 && nowNs() - mLastOutputNs > kStallNs && nowNs() - mLastStallLogNs > 10 * kStallNs) {
                // not a failure: a consumer that holds the output buffers (a paused / preloaded player) stalls the pipeline by design; make it visible
                mLastStallLogNs = nowNs();
                ALOGW("rbhwcodec %s: %zu access units in flight, no picture for %lld s (the consumer holds the output buffers, or the hardware is stuck)", mSpec.name, mTags.size(), (long long)((nowNs() - mLastOutputNs) / 1000000000));
            }
            mCv.wait_for(lk, std::chrono::milliseconds(mReady.empty() ? 50 : 2));
        }
    }
}

void C2RbV4l2Dec::process(const std::unique_ptr<C2Work>& work, const std::shared_ptr<C2BlockPool>& pool) {
    work->result = C2_OK;
    work->workletsProcessed = 0u;
    work->worklets.front()->output.flags = work->input.flags;
    const uint64_t idx = work->input.ordinal.frameIndex.peeku();
    {
        std::lock_guard<std::mutex> lk(mMu);
        if (mSignalledError) {
            fillEmpty(work, 0, C2_CORRUPTED);
            return;
        }
        mPool = pool;
        mProcessing = true;
        mProcessingTag = idx;
    }
    struct Done {
        C2RbV4l2Dec* d;
        ~Done() {
            std::lock_guard<std::mutex> lk(d->mMu);
            d->mProcessing = false;
            d->mLastTag = d->mProcessingTag;
            d->mProcessedAtNs = nowNs();
            d->mCv.notify_all();
        }
    } done{this};

    const bool eos = (work->input.flags & C2FrameData::FLAG_END_OF_STREAM) != 0;
    const bool csd = (work->input.flags & C2FrameData::FLAG_CODEC_CONFIG) != 0;
    const bool hasCsdCodec = mSpec.codec == rbv4l2::Codec::H264 || mSpec.codec == rbv4l2::Codec::HEVC;
    const uint8_t* data = nullptr;
    size_t size = 0;
    C2ReadView rView = mDummyReadView;
    if (!work->input.buffers.empty()) {
        rView = work->input.buffers[0]->data().linearBlocks().front().map().get();
        size = rView.capacity();
        if (size && rView.error()) {
            ALOGE("read view map failed %d", rView.error());
            work->result = rView.error();
            return;
        }
        data = rView.data();
    }

    bool sizeChanged = false;
    uint32_t w = 0, h = 0;
    if (size > 0) {
        // pre-validation: bytes the hardware must never see are rejected here (a malformed VP9 stream once killed the Venus firmware core)
        rbv4l2::StreamInfo si = rbv4l2::probeStream(mSpec.codec, data, size);
        if (!si.valid) {
            ALOGE("%s: rejecting frame %llu before the hardware: %s", mSpec.name, (unsigned long long)idx, si.why);
            fillEmpty(work, 0, C2_CORRUPTED);
            return;
        }
        const bool hasSize = si.hasSize;
        if (hasSize) { w = si.width; h = si.height; }
        if (hasCsdCodec && (csd || hasSize)) {
            // keep the parameter sets: they go first after a flush and open the session
            std::lock_guard<std::mutex> lk(mMu);
            if (csd) mCsd.insert(mCsd.end(), data, data + size);
            else if (mCsd.empty() || (mSessionOpen && (w != mWidth || h != mHeight))) mCsd.assign(data, data + size);
        }
        bool open;
        {
            std::lock_guard<std::mutex> lk(mMu);
            open = mSessionOpen;
        }
        if (!hasSize && !open) {
            // not decodable yet: the sequence header is in the stored configuration (H.264 / HEVC), or this is a frame before the first key frame
            std::lock_guard<std::mutex> lk(mMu);
            rbv4l2::StreamInfo c = mCsd.empty() ? rbv4l2::StreamInfo{} : rbv4l2::probeStream(mSpec.codec, mCsd.data(), mCsd.size());
            if (c.valid && c.hasSize) {
                w = c.width; h = c.height;
            } else {
                fillEmpty(work, eos ? C2FrameData::FLAG_END_OF_STREAM : 0);
                return;
            }
        }
        if (open && hasSize && (w != mWidth || h != mHeight)) {
            // a new sequence of another size: finish the old one, rebuild the session
            drainInternal();
            closeSession();
            open = false;
            sizeChanged = true;
        }
        if (!open) {
            if (!openSession(w, h)) {
                std::lock_guard<std::mutex> lk(mMu);
                mSignalledError = true;
                fillEmpty(work, 0, C2_CORRUPTED);
                return;
            }
            sizeChanged = true;
            // the configuration first (unless this very buffer is it or carries it)
            std::vector<uint8_t> csdCopy;
            {
                std::lock_guard<std::mutex> lk(mMu);
                if (hasCsdCodec && !csd && !mCsd.empty() && !hasSize) csdCopy = mCsd;
            }
            if (!csdCopy.empty()) mDec.queueInput(csdCopy.data(), csdCopy.size(), kNoTag);
        }
        if (sizeChanged) {
            C2StreamPictureSizeInfo::output sz(0u, w, h);
            std::vector<std::unique_ptr<C2SettingResult>> failures;
            if (mIntf->config({&sz}, C2_MAY_BLOCK, &failures) == C2_OK) {
                work->worklets.front()->output.configUpdate.push_back(C2Param::Copy(sz));
            } else {
                ALOGE("cannot set the picture size %ux%u", w, h);
            }
        }
        if (csd) {
            // configuration only: the hardware gets it now, there is no picture for it
            if (mDec.isOpen()) mDec.queueInput(data, size, kNoTag);
            fillEmpty(work, eos ? C2FrameData::FLAG_END_OF_STREAM : 0);
            return;
        }
        if (si.hidden) {
            // a VP8/VP9 frame that is not shown: the hardware needs it (references), nobody waits for a picture
            if (!mDec.queueInput(data, size, kNoTag)) {
                failAll("queueInput failed (hardware stuck)", true);
                fillEmpty(work, 0, C2_CORRUPTED);
                return;
            }
            fillEmpty(work, eos ? C2FrameData::FLAG_END_OF_STREAM : 0);
            if (!work->worklets.front()->output.configUpdate.empty()) { /* sent with this work */ }
            return;
        }
        {
            std::lock_guard<std::mutex> lk(mMu);
            mTags.insert(idx);
        }
        if (!mDec.queueInput(data, size, idx)) {
            ALOGE("queueInput failed for frame %llu: %s", (unsigned long long)idx, mDec.lastError().c_str());
            {
                std::lock_guard<std::mutex> lk(mMu);
                mTags.erase(idx);
            }
            failAll("queueInput failed (session dead or input queue overflow)", false);
            fillEmpty(work, 0, C2_CORRUPTED);
            return;
        }
    }

    if (eos) {
        drainInternal();
        // the picture of this very work (an end-of-stream access unit that carries data) is not pending yet: send it on its own
        std::shared_ptr<C2Buffer> mine;
        {
            std::lock_guard<std::mutex> lk(mMu);
            for (auto it = mReady.begin(); it != mReady.end(); ++it)
                if (it->tag == idx) { mine = it->buffer; mReady.erase(it); break; }
            mTags.erase(idx);
        }
        if (mine) {
            cloneAndSend(idx, work, [mine](const std::unique_ptr<C2Work>& w2) {
                w2->worklets.front()->output.flags = C2FrameData::FLAG_INCOMPLETE;
                w2->worklets.front()->output.buffers.clear();
                w2->worklets.front()->output.buffers.push_back(mine);
                w2->worklets.front()->output.ordinal = w2->input.ordinal;
                w2->workletsProcessed = 1u;
                w2->result = C2_OK;
            });
        }
        fillEmpty(work, C2FrameData::FLAG_END_OF_STREAM);
        return;
    }
    if (sizeChanged && !work->worklets.front()->output.configUpdate.empty()) {
        // the size goes out now, on its own: the picture of this work comes later
        auto cu = std::move(work->worklets.front()->output.configUpdate);
        cloneAndSend(idx, work, [&cu](const std::unique_ptr<C2Work>& w2) {
            w2->worklets.front()->output.flags = C2FrameData::FLAG_INCOMPLETE;
            w2->worklets.front()->output.buffers.clear();
            w2->worklets.front()->output.configUpdate = std::move(cu);
            w2->worklets.front()->output.ordinal = w2->input.ordinal;
            w2->workletsProcessed = 1u;
            w2->result = C2_OK;
        });
    }
    // the work stays pending until its picture comes out of the hardware (workletsProcessed == 0)
}

// Waits for the pictures in flight. The hardware cannot be told "end of stream" (V4L2_DEC_CMD_STOP kills the Venus session on this kernel), so
// the end is "the output went quiet"; works whose picture never came (the last reorder-depth frames) complete empty.
c2_status_t C2RbV4l2Dec::drainInternal() {
    if (mDec.isOpen()) mDec.drain(400, 3000);   // the MFC is told V4L2_DEC_CMD_STOP first (rbv4l2::Decoder::drain): the last reordered pictures come out
    for (int i = 0; i < 400; i++) {
        bool pending = false;
        {
            std::lock_guard<std::mutex> lk(mMu);
            for (auto& r : mReady) if (!(mProcessing && r.tag == mProcessingTag)) pending = true;
        }
        if (!pending) break;
        usleep(5000);
    }
    std::vector<uint64_t> left;
    {
        std::lock_guard<std::mutex> lk(mMu);
        for (uint64_t t : mTags)
            if (!(mProcessing && t == mProcessingTag)) left.push_back(t);
        for (uint64_t t : left) mTags.erase(t);
    }
    for (uint64_t t : left) completeEmpty(t, 0);
    if (mDec.isOpen() && mDec.finishedByDrain()) {
        // the MFC's session ended with the stop command (the driver has no start command): the next input reopens one, parameter sets first, as after a flush
        mDec.close();
        std::lock_guard<std::mutex> lk(mMu);
        mSessionOpen = false;
    }
    return C2_OK;
}

c2_status_t C2RbV4l2Dec::drain(uint32_t drainMode, const std::shared_ptr<C2BlockPool>& pool) {
    (void)pool;
    if (drainMode == NO_DRAIN) return C2_OK;
    if (drainMode == DRAIN_CHAIN) return C2_OMITTED;
    return drainInternal();
}

}  // namespace android
