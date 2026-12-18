// Host-side test of hwdec/src/rbv4l2_dec.cpp on the phone: dec_test NODE FRAMES [-o OUT.nv12] [-p FPS] [-n MAX]
// FRAMES: hwdec/probe/mkframes.py output (u32 size, u32 flags, i64 pts_us, data...), H.264 Annex B. Prints fps and the client's CPU.
// Static build: zig c++ -target aarch64-linux-musl -static -O2 -std=c++17 -I../src dec_test.cpp ../src/rbv4l2_dec.cpp -o dec_test
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <linux/videodev2.h>
#include <linux/dma-heap.h>
#include <linux/dma-buf.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <vector>
#include "rbv4l2_dec.h"
#include "rbv4l2_parse.h"

static double now() { timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }

int main(int argc, char** argv) {
    if (argc < 3) { fprintf(stderr, "usage: %s NODE FRAMES [-o OUT] [-p FPS] [-n MAX]\n", argv[0]); return 2; }
    const char* nodePath = argv[1];
    FILE* dump = nullptr; double fps = 0; long maxn = 1 << 30; rbv4l2::Codec codec = rbv4l2::Codec::H264; bool zerocopy = false;
    for (int i = 3; i < argc; i++) {
        if (!strcmp(argv[i], "-o")) dump = fopen(argv[++i], "wb");
        else if (!strcmp(argv[i], "-p")) fps = atof(argv[++i]);
        else if (!strcmp(argv[i], "-n")) maxn = atol(argv[++i]);
        else if (!strcmp(argv[i], "-z")) zerocopy = true;   // CAPTURE buffers are dma-heap dmabufs imported by V4L2 (what the Codec2 component does)
        else if (!strcmp(argv[i], "-c")) { const char* c = argv[++i]; codec = !strcmp(c, "hevc") ? rbv4l2::Codec::HEVC : !strcmp(c, "vp9") ? rbv4l2::Codec::VP9 : !strcmp(c, "vp8") ? rbv4l2::Codec::VP8 : !strcmp(c, "mpeg2") ? rbv4l2::Codec::MPEG2 : rbv4l2::Codec::H264; }
    }
    FILE* in = fopen(argv[2], "rb");
    if (!in) { perror("frames"); return 2; }
    struct Au { std::vector<uint8_t> d; int64_t pts; };
    std::vector<Au> aus;
    for (;;) {
        uint32_t h[4];
        if (fread(h, 4, 4, in) != 4) break;
        Au a; a.d.resize(h[0]); a.pts = int64_t(h[2]) | (int64_t(h[3]) << 32);
        if (fread(a.d.data(), 1, h[0], in) != h[0]) break;
        aus.push_back(std::move(a));
    }
    uint32_t w = 0, hh = 0;
    for (auto& a : aus) {
        auto si = rbv4l2::probeStream(codec, a.d.data(), a.d.size());
        if (!si.valid) { fprintf(stderr, "INVALID stream (%s): not given to the hardware\n", si.why); return 5; }
        if (si.hasSize && !w) { w = si.width; hh = si.height; break; }
    }
    if (!w) { fprintf(stderr, "no sequence header / key frame\n"); return 3; }
    fprintf(stderr, "stream says %ux%u, %zu access units\n", w, hh, aus.size());
    unsigned long out = 0, errs = 0; double first = 0, t0 = now();
    rbv4l2::Decoder d;
    int heap = -1;
    if (zerocopy) {
        heap = open("/dev/dma_heap/system", O_RDWR | O_CLOEXEC);
        if (heap < 0) { perror("dma_heap"); return 6; }
        d.setImportMode([&](uint32_t bpl, uint32_t scan, uint32_t size, rbv4l2::Decoder::CaptureBuf* out) {
            dma_heap_allocation_data a = {}; a.len = (size + 4095) & ~4095u; a.fd_flags = O_RDWR | O_CLOEXEC;
            if (ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &a) < 0) return false;
            out->fd = a.fd; out->cookie = (void*)(intptr_t)(a.fd + 1); (void)bpl; (void)scan;
            return true;
        }, [&](void* ck) { close((int)(intptr_t)ck - 1); });
    }
    bool ok = d.open(argv[1], rbv4l2::fourccOf(codec), w, hh, [&](const rbv4l2::Frame& f) {
        if (!first) { first = now(); fprintf(stderr, "first frame after %.3f s\n", first - t0); }
        out++; if (f.error) errs++;
        if (zerocopy) {
            int fd = (int)(intptr_t)f.cookie - 1;
            if (dump) {
                off_t len = lseek(fd, 0, SEEK_END);
                dma_buf_sync sy = {DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ}; ioctl(fd, DMA_BUF_IOCTL_SYNC, &sy);
                const uint8_t* m = (const uint8_t*)mmap(nullptr, len, PROT_READ, MAP_SHARED, fd, 0);
                if (m != MAP_FAILED) {
                    // single-plane NV12: Y (stride x scanlines) then CbCr; scanlines = height aligned to 32 (Venus) / 16 (MFC)
                    const uint32_t va = rbv4l2::captureAlign(rbv4l2::nodeKind(nodePath)).v;
                    uint32_t scan = (f.height + va - 1) / va * va;
                    for (uint32_t r = 0; r < f.height; r++) fwrite(m + size_t(r) * f.yStride, 1, f.width, dump);
                    for (uint32_t r = 0; r < f.height / 2; r++) fwrite(m + size_t(f.yStride) * scan + size_t(r) * f.yStride, 1, f.width, dump);
                    munmap((void*)m, len);
                }
                sy.flags = DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ; ioctl(fd, DMA_BUF_IOCTL_SYNC, &sy);
            }
            close(fd);   // the consumer is done with the picture (the decoder allocates a fresh buffer for the slot)
            return;
        }
        if (dump) {
            for (uint32_t r = 0; r < f.height; r++) fwrite(f.y + size_t(r) * f.yStride, 1, f.width, dump);
            for (uint32_t r = 0; r < f.height / 2; r++) fwrite(f.uv + size_t(r) * f.uvStride, 1, f.width, dump);
        }
    }, [&](const char* what, uint32_t a, uint32_t b) { fprintf(stderr, "event %s %u %u\n", what, a, b); });
    if (!ok) { fprintf(stderr, "open failed: %s\n", d.lastError().c_str()); return 4; }
    rusage r0; getrusage(RUSAGE_SELF, &r0);
    double ts = now(), next = ts;
    long n = 0;
    for (auto& a : aus) {
        if (n >= maxn) break;
        if (fps > 0) { while (now() < next) usleep(500); next += 1.0 / fps; }
        if (!d.queueInput(a.d.data(), a.d.size(), uint64_t(n))) { fprintf(stderr, "queue failed at %ld: %s\n", n, d.lastError().c_str()); break; }
        n++;
    }
    d.drain(600, 5000);
    double te = now();
    rusage r1; getrusage(RUSAGE_SELF, &r1);
    double cpu = (r1.ru_utime.tv_sec - r0.ru_utime.tv_sec) + (r1.ru_utime.tv_usec - r0.ru_utime.tv_usec) * 1e-6 + (r1.ru_stime.tv_sec - r0.ru_stime.tv_sec) + (r1.ru_stime.tv_usec - r0.ru_stime.tv_usec) * 1e-6;
    fprintf(stderr, "RESULT in=%ld out=%lu errors=%lu wall=%.3fs (%.1f fps) client_cpu=%.3fs (%.0f%% of a core)\n", n, out, errs, te - ts, out / (te - ts), cpu, 100 * cpu / (te - ts));
    d.close();
    return 0;
}
