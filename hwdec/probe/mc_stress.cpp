// mc_stress [-t SECS] [-p FPS] [-m MAXIMAGES] FRAMES...: one MediaCodec H.264 session per FRAMES file (repeat a file for more sessions), all at once, decoding to a SURFACE
// (an AImageReader: a BufferQueue consumer that acquires and releases every image, like the feed's players), each looping its clip at FPS for SECS seconds.
// Prints per session: codec name, frames, errors; and a summary. Runs inside the Android sandbox: needs LD_PRELOAD=/rbs/libashmem_memfd.so.
#include <android/binder_process.h>
#include <android/native_window.h>
#include <media/NdkImageReader.h>
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaFormat.h>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

struct Clip { std::vector<std::vector<uint8_t>> aus; int w = 0, h = 0; };

static Clip load(const char* path) {
    Clip c; FILE* f = fopen(path, "rb"); if (!f) return c;
    for (;;) { uint32_t h4[4]; if (fread(h4, 4, 4, f) != 4) break; std::vector<uint8_t> d(h4[0]); if (fread(d.data(), 1, h4[0], f) != h4[0]) break; c.aus.push_back(std::move(d)); }
    fclose(f);
    const char* m = strrchr(path, '-'); if (m) sscanf(m, "-%dx%d", &c.w, &c.h);
    return c;
}

static std::mutex gm;
int main(int argc, char** argv) {
    ABinderProcess_startThreadPool();
    int secs = 10, maxImages = 4, life = 0; bool hold = false; double fps = 30; std::vector<std::string> files;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "-t")) secs = atoi(argv[++i]); else if (!strcmp(argv[i], "-p")) fps = atof(argv[++i]);
        else if (!strcmp(argv[i], "-m")) maxImages = atoi(argv[++i]);
        else if (!strcmp(argv[i], "-L")) life = atoi(argv[++i]);   // churn: each session lives LIFE ms, then is destroyed and a new one starts (until SECS)
        else if (!strcmp(argv[i], "-H")) hold = true;              // the consumer never releases images (a preview that is not drawn)
        else files.push_back(argv[i]);
    }
    std::vector<Clip> clips; for (auto& f : files) clips.push_back(load(f.c_str()));
    std::atomic<int> started{0}, failed_start{0}, errors{0}; std::atomic<long> frames_total{0};
    std::vector<std::thread> th;
    for (size_t s = 0; s < files.size(); s++) th.emplace_back([&, s] {
      auto tstart = std::chrono::steady_clock::now();
      do {
        const Clip& c = clips[s];
        auto say = [&](const char* fmt, auto... a) { std::lock_guard<std::mutex> l(gm); printf("[%2zu %dx%d] ", s, c.w, c.h); printf(fmt, a...); printf("\n"); fflush(stdout); };
        AImageReader* rd = nullptr;
        if (AImageReader_newWithUsage(c.w, c.h, 0x22 /* PRIVATE */, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, maxImages, &rd) != AMEDIA_OK) { say("AImageReader failed"); failed_start++; continue; }
        ANativeWindow* win = nullptr; AImageReader_getWindow(rd, &win);
        AMediaFormat* fmt = AMediaFormat_new();
        AMediaFormat_setString(fmt, AMEDIAFORMAT_KEY_MIME, "video/avc"); AMediaFormat_setInt32(fmt, AMEDIAFORMAT_KEY_WIDTH, c.w); AMediaFormat_setInt32(fmt, AMEDIAFORMAT_KEY_HEIGHT, c.h);
        AMediaCodec* mc = AMediaCodec_createDecoderByType("video/avc");
        if (!mc) { say("createDecoderByType FAILED"); failed_start++; continue; }
        char* name = nullptr; AMediaCodec_getName(mc, &name);
        std::string nm = name ? name : "?"; if (name) AMediaCodec_releaseName(mc, name);
        media_status_t st = AMediaCodec_configure(mc, fmt, win, nullptr, 0);
        if (st == AMEDIA_OK) st = AMediaCodec_start(mc);
        if (st != AMEDIA_OK) { say("%s configure/start FAILED %d", nm.c_str(), st); failed_start++; AMediaCodec_delete(mc); continue; }
        started++;
        auto t0 = std::chrono::steady_clock::now(); size_t n = 0; long out = 0; bool bad = false;
        auto limit = life > 0 ? std::chrono::milliseconds(life) : std::chrono::milliseconds(secs * 1000);
        while (std::chrono::steady_clock::now() - t0 < limit && !bad) {
            ssize_t ib = AMediaCodec_dequeueInputBuffer(mc, 20000);
            if (ib >= 0) {
                size_t cap; uint8_t* b = AMediaCodec_getInputBuffer(mc, ib, &cap); const auto& au = c.aus[n % c.aus.size()];
                if (au.size() <= cap) { memcpy(b, au.data(), au.size()); AMediaCodec_queueInputBuffer(mc, ib, 0, au.size(), (int64_t)n * 33333, 0); n++; }
                std::this_thread::sleep_for(std::chrono::microseconds(int(1e6 / fps)));
            }
            AMediaCodecBufferInfo info;
            for (;;) {
                ssize_t ob = AMediaCodec_dequeueOutputBuffer(mc, &info, 0);
                if (ob >= 0) { if (info.size > 0) out++; AMediaCodec_releaseOutputBuffer(mc, ob, true); }
                else if (ob == AMEDIACODEC_INFO_TRY_AGAIN_LATER) break;
                else if (ob == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED || ob == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED) continue;
                else { say("%s output error %zd after %ld frames", nm.c_str(), ob, out); bad = true; errors++; break; }
            }
            // the consumer: acquire and release every image like a display would
            AImage* img = nullptr; while (AImageReader_acquireNextImage(rd, &img) == AMEDIA_OK) { if (!hold) AImage_delete(img); img = nullptr; }
        }
        if (bad || life == 0) say("%s in=%zu out=%ld %s", nm.c_str(), n, out, bad ? "ERROR" : "ok");
        frames_total += out;
        AMediaCodec_stop(mc); AMediaCodec_delete(mc); AImageReader_delete(rd);
      } while (life > 0 && std::chrono::steady_clock::now() - tstart < std::chrono::seconds(secs));
    });
    for (auto& t : th) t.join();
    printf("SUMMARY sessions=%zu started=%d failed_start=%d errors=%d frames=%ld\n", files.size(), started.load(), failed_start.load(), errors.load(), frames_total.load());
    return 0;
}
