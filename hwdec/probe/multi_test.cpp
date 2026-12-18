// multi_test NODE FRAMES [-S N] [-t SECS] [-p FPS] [-z] [-b IN_BUFS]: N concurrent decoder sessions on the Venus node, each feeding FRAMES in a loop at FPS for SECS seconds,
// while /proc/meminfo's CMA numbers are sampled every second. -z = dmabuf capture (what the Codec2 component does), else the driver's own capture buffers.
// Reports per-session open/stream errors and the CMA used by the sessions. Static build: zig c++ -target aarch64-linux-musl -static (see dec_test.cpp).
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <string>
#include <thread>
#include <vector>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <linux/dma-heap.h>
#include <linux/videodev2.h>
#include "rbv4l2_dec.h"
#include "rbv4l2_parse.h"

static long cma_free_kb() {
    std::ifstream f("/proc/meminfo"); std::string k; long v; std::string u;
    while (f >> k >> v >> u) if (k == "CmaFree:") return v;
    return -1;
}
static long meminfo(const char* key) {
    std::ifstream f("/proc/meminfo"); std::string k; long v; std::string u;
    while (f >> k >> v >> u) if (k == key) return v;
    return -1;
}

int main(int argc, char** argv) {
    if (argc < 3) return 2;
    int N = 4, secs = 8; double fps = 30; bool zc = false;
    for (int i = 3; i < argc; i++) {
        if (!strcmp(argv[i], "-S")) N = atoi(argv[++i]); else if (!strcmp(argv[i], "-t")) secs = atoi(argv[++i]);
        else if (!strcmp(argv[i], "-p")) fps = atof(argv[++i]); else if (!strcmp(argv[i], "-z")) zc = true;
    }
    FILE* in = fopen(argv[2], "rb"); if (!in) return 2;
    struct Au { std::vector<uint8_t> d; };
    std::vector<Au> aus;
    for (;;) { uint32_t h[4]; if (fread(h, 4, 4, in) != 4) break; Au a; a.d.resize(h[0]); if (fread(a.d.data(), 1, h[0], in) != h[0]) break; aus.push_back(std::move(a)); }
    uint32_t w = 0, hh = 0;
    for (auto& a : aus) { auto si = rbv4l2::probeStream(rbv4l2::Codec::H264, a.d.data(), a.d.size()); if (si.hasSize) { w = si.width; hh = si.height; break; } }
    long base = cma_free_kb(), base_avail = meminfo("MemAvailable:");
    printf("CMA free before: %ld kB; %d sessions of %ux%u, %s capture\n", base, N, w, hh, zc ? "dmabuf" : "mmap");
    std::atomic<int> open_ok{0}, open_fail{0}, stream_err{0}; std::atomic<long> frames{0};
    std::atomic<bool> stop{false};
    int heap = open("/dev/dma_heap/system", O_RDWR | O_CLOEXEC);
    std::vector<std::thread> th;
    for (int s = 0; s < N; s++) th.emplace_back([&, s] {
        rbv4l2::Decoder d;
        if (zc) d.setImportMode([&](uint32_t, uint32_t, uint32_t size, rbv4l2::Decoder::CaptureBuf* o) {
            dma_heap_allocation_data a = {}; a.len = (size + 4095) & ~4095u; a.fd_flags = O_RDWR | O_CLOEXEC;
            if (ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &a) < 0) return false; o->fd = a.fd; o->cookie = (void*)(intptr_t)(a.fd + 1); return true; },
            [&](void* ck) { close((int)(intptr_t)ck - 1); });
        bool ok = d.open(argv[1], V4L2_PIX_FMT_H264, w, hh, [&](const rbv4l2::Frame& f) { frames++; if (f.cookie) close((int)(intptr_t)f.cookie - 1); },
            [&](const char* what, uint32_t, uint32_t) { if (!strcmp(what, "error")) stream_err++; });
        if (!ok) { open_fail++; fprintf(stderr, "session %d: open FAILED: %s\n", s, d.lastError().c_str()); return; }
        open_ok++;
        auto t0 = std::chrono::steady_clock::now(); long n = 0;
        while (!stop && std::chrono::steady_clock::now() - t0 < std::chrono::seconds(secs)) {
            for (auto& a : aus) {
                if (stop || std::chrono::steady_clock::now() - t0 >= std::chrono::seconds(secs)) break;
                if (!d.queueInput(a.d.data(), a.d.size(), uint64_t(n++), 3000)) { fprintf(stderr, "session %d: queueInput failed at %ld: %s\n", s, n, d.lastError().c_str()); stream_err++; return; }
                std::this_thread::sleep_for(std::chrono::microseconds(int(1e6 / fps)));
            }
        }
        d.close();
    });
    long min_cma = base;
    for (int t = 0; t < secs + 1; t++) {
        std::this_thread::sleep_for(std::chrono::seconds(1));
        long c = cma_free_kb(); if (c < min_cma) min_cma = c;
        printf("t=%2ds CMA free %ld kB (used %ld kB) sessions open %d fail %d err %d frames %ld\n", t + 1, c, base - c, open_ok.load(), open_fail.load(), stream_err.load(), frames.load());
        fflush(stdout);
    }
    stop = true;
    for (auto& t : th) t.join();
    printf("RESULT sessions=%d ok=%d open_fail=%d stream_err=%d frames=%ld peak CMA used %ld kB (%.1f MB per session); after close CMA free %ld kB\n", N, open_ok.load(), open_fail.load(), stream_err.load(), frames.load(), base - min_cma, (base - min_cma) / 1024.0 / (open_ok.load() ? open_ok.load() : 1), cma_free_kb());
    (void)base_avail;
    return 0;
}
