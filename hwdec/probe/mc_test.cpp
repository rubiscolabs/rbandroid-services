// mc_test: decode an MP4's H.264 video with the platform's MediaCodec (NDK AMediaCodec, ByteBuffer output) and report which component it used, frames,
// fps and the process CPU. Runs inside the Android sandbox (bionic): mc_test clip-WxH.frames [--software] [--surface] [-n MAXFRAMES]
//   --software: names c2.android.avc.decoder explicitly (the reference for CPU/fps); default: the platform's choice (the highest-ranked decoder)
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaExtractor.h>
#include <media/NdkMediaFormat.h>
#include <android/native_window.h>
#include <android/binder_process.h>
#include <sys/resource.h>
#include <fcntl.h>
#include <time.h>
#include <unistd.h>
#include <vector>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cinttypes>

static double now() { timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }

int main(int argc, char** argv) {
    ABinderProcess_startThreadPool();   // AIDL Codec2 listener callbacks are binder transactions into this process (apps have a pool already)
    if (argc < 2) { fprintf(stderr, "usage: %s FILE.mp4 [--software] [-n N] [-l]\n", argv[0]); return 2; }
    bool sw = false, list = false; long maxn = 1 << 30;
    for (int i = 2; i < argc; i++) {
        if (!strcmp(argv[i], "--software")) sw = true;
        else if (!strcmp(argv[i], "-l")) list = true;
        else if (!strcmp(argv[i], "-n")) maxn = atol(argv[++i]);
    }
    FILE* fin = fopen(argv[1], "rb");
    if (!fin) { perror("open"); return 2; }
    struct Au { std::vector<uint8_t> d; int64_t pts; uint32_t flags; };
    std::vector<Au> aus;
    for (;;) {
        uint32_t h4[4];
        if (fread(h4, 4, 4, fin) != 4) break;
        Au a; a.d.resize(h4[0]); a.flags = h4[1]; a.pts = int64_t(h4[2]) | (int64_t(h4[3]) << 32);
        if (fread(a.d.data(), 1, h4[0], fin) != h4[0]) break;
        aus.push_back(std::move(a));
    }
    // the picture size from the file name (clip-WxH.frames), the SPS is in the first access unit
    int32_t w = 1280, h = 720; const char* m = strrchr(argv[1], '-'); if (m) sscanf(m, "-%dx%d", &w, &h);
    const char* mime = "video/avc"; const char* swname = "c2.android.avc.decoder";
    if (strstr(argv[1], "clip-hevc")) { mime = "video/hevc"; swname = "c2.android.hevc.decoder"; }
    else if (strstr(argv[1], "clip-vp9")) { mime = "video/x-vnd.on2.vp9"; swname = "c2.android.vp9.decoder"; }
    else if (strstr(argv[1], "clip-vp8")) { mime = "video/x-vnd.on2.vp8"; swname = "c2.android.vp8.decoder"; }
    AMediaFormat* fmt = AMediaFormat_new();
    AMediaFormat_setString(fmt, AMEDIAFORMAT_KEY_MIME, mime);
    AMediaFormat_setInt32(fmt, AMEDIAFORMAT_KEY_WIDTH, w); AMediaFormat_setInt32(fmt, AMEDIAFORMAT_KEY_HEIGHT, h);
    fprintf(stderr, "%zu access units, %dx%d\n", aus.size(), w, h);
    size_t next = 0;
    AMediaCodec* codec = sw ? AMediaCodec_createCodecByName(swname) : AMediaCodec_createDecoderByType(mime);
    if (!codec) { fprintf(stderr, "cannot create the decoder\n"); return 4; }
    char* name = nullptr;
    if (AMediaCodec_getName(codec, &name) == AMEDIA_OK) { fprintf(stderr, "CODEC %s\n", name); AMediaCodec_releaseName(codec, name); }
    if (AMediaCodec_configure(codec, fmt, nullptr, nullptr, 0) != AMEDIA_OK) { fprintf(stderr, "configure failed\n"); return 5; }
    if (AMediaCodec_start(codec) != AMEDIA_OK) { fprintf(stderr, "start failed\n"); return 5; }
    rusage r0; getrusage(RUSAGE_SELF, &r0);
    double t0 = now(), first = 0;
    bool inEos = false, outEos = false; long in = 0, out = 0; int32_t ow = 0, oh = 0, ocf = 0;
    uint64_t sum = 0;
    while (!outEos) {
        if (!inEos && in < maxn) {
            ssize_t ib = AMediaCodec_dequeueInputBuffer(codec, 2000);
            if (ib >= 0) {
                size_t cap; uint8_t* buf = AMediaCodec_getInputBuffer(codec, ib, &cap);
                if (next >= aus.size()) { AMediaCodec_queueInputBuffer(codec, ib, 0, 0, 0, AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM); inEos = true; }
                else if (aus[next].d.size() > cap) { fprintf(stderr, "au %zu too big (%zu > %zu)\n", next, aus[next].d.size(), cap); return 6; }
                else { memcpy(buf, aus[next].d.data(), aus[next].d.size()); AMediaCodec_queueInputBuffer(codec, ib, 0, aus[next].d.size(), aus[next].pts, 0); next++; in++; }
            }
        } else if (!inEos) { AMediaCodec_queueInputBuffer(codec, AMediaCodec_dequeueInputBuffer(codec, 100000), 0, 0, 0, AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM); inEos = true; }
        AMediaCodecBufferInfo info;
        ssize_t ob = AMediaCodec_dequeueOutputBuffer(codec, &info, 2000);
        if (ob >= 0) {
            if (info.size > 0) {
                if (!first) { first = now(); fprintf(stderr, "first frame after %.3f s\n", first - t0); }
                out++;
                size_t cap; uint8_t* p = AMediaCodec_getOutputBuffer(codec, ob, &cap);
                if (p && out % 30 == 1) { for (int i = 0; i < 64 && i < info.size; i++) sum += p[info.offset + i]; }
            }
            if (info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) outEos = true;
            AMediaCodec_releaseOutputBuffer(codec, ob, false);
        } else if (ob == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED) {
            AMediaFormat* of = AMediaCodec_getOutputFormat(codec);
            AMediaFormat_getInt32(of, AMEDIAFORMAT_KEY_WIDTH, &ow); AMediaFormat_getInt32(of, AMEDIAFORMAT_KEY_HEIGHT, &oh); AMediaFormat_getInt32(of, AMEDIAFORMAT_KEY_COLOR_FORMAT, &ocf);
            fprintf(stderr, "output format %dx%d color %d\n", ow, oh, ocf);
        }
        if (now() - t0 > 60) { fprintf(stderr, "TIMEOUT\n"); break; }
    }
    double t1 = now();
    rusage r1; getrusage(RUSAGE_SELF, &r1);
    double cpu = (r1.ru_utime.tv_sec - r0.ru_utime.tv_sec) + (r1.ru_utime.tv_usec - r0.ru_utime.tv_usec) * 1e-6 + (r1.ru_stime.tv_sec - r0.ru_stime.tv_sec) + (r1.ru_stime.tv_usec - r0.ru_stime.tv_usec) * 1e-6;
    fprintf(stderr, "RESULT in=%ld out=%ld wall=%.3fs (%.1f fps) app_cpu=%.3fs sum=%" PRIu64 "\n", in, out, t1 - t0, out / (t1 - t0), cpu, sum);
    AMediaCodec_stop(codec); AMediaCodec_delete(codec);
    return 0;
}
