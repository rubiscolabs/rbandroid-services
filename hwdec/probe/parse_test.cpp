// parse_test CODEC FRAMES [-n N]: runs rbv4l2::probeStream over the access units of a mkframes.py file and prints the first sizes, counts and any invalid buffer.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>
#include "rbv4l2_parse.h"
int main(int argc, char** argv) {
    if (argc < 3) return 2;
    rbv4l2::Codec c = !strcmp(argv[1], "h264") ? rbv4l2::Codec::H264 : !strcmp(argv[1], "hevc") ? rbv4l2::Codec::HEVC : !strcmp(argv[1], "vp9") ? rbv4l2::Codec::VP9 : !strcmp(argv[1], "vp8") ? rbv4l2::Codec::VP8 : rbv4l2::Codec::MPEG2;
    FILE* f = fopen(argv[2], "rb"); if (!f) return 2;
    int n = 0, bad = 0, keys = 0, hidden = 0; bool printed = false;
    for (;;) {
        uint32_t h[4]; if (fread(h, 4, 4, f) != 4) break;
        std::vector<uint8_t> d(h[0]); if (fread(d.data(), 1, h[0], f) != h[0]) break;
        auto si = rbv4l2::probeStream(c, d.data(), d.size());
        n++; keys += si.key; hidden += si.hidden;
        if (!si.valid) { bad++; if (bad < 4) printf("  au %d INVALID: %s\n", n, si.why); }
        if (si.hasSize && !printed) { printf("  first size %ux%u profile %u (au %d)\n", si.width, si.height, si.profile, n); printed = true; }
    }
    printf("%s: %d access units, %d invalid, %d key, %d hidden\n", argv[1], n, bad, keys, hidden);
    return bad ? 1 : 0;
}
