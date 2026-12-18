#include "rbv4l2_parse.h"

#include <linux/videodev2.h>

#include <cstring>
#include <vector>

#include "rbv4l2_dec.h"

namespace rbv4l2 {
namespace {

constexpr uint32_t kMin = 96, kMax = 4096;

struct Bits {
    const uint8_t* d; size_t n; size_t pos = 0; bool bad = false;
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
        int z = 0;
        while (!bad && u(1) == 0) { if (++z > 31) { bad = true; return 0; } }
        return bad ? 0 : ((1u << z) - 1) + (z ? u(z) : 0);
    }
    void skip(size_t bits) { pos += bits; if (pos > n * 8) bad = true; }
};

// Annex-B NAL iteration: calls f(nalStart, nalSize) with the NAL header at nalStart. false when there is no start code or a header is invalid.
template <typename F>
bool forEachNal(const uint8_t* d, size_t n, F f) {
    size_t i = 0;
    bool any = false;
    while (i + 3 < n) {
        if (d[i] == 0 && d[i + 1] == 0 && (d[i + 2] == 1 || (d[i + 2] == 0 && i + 3 < n && d[i + 3] == 1))) {
            size_t s = i + (d[i + 2] == 1 ? 3 : 4);
            size_t e = s;
            while (e + 2 < n && !(d[e] == 0 && d[e + 1] == 0 && (d[e + 2] == 1 || d[e + 2] == 0))) e++;
            if (e + 2 >= n) e = n;
            if (s < e) { any = true; if (!f(d + s, e - s)) return false; }
            i = e;
        } else {
            i++;
        }
    }
    return any;
}

std::vector<uint8_t> unescape(const uint8_t* d, size_t n) {
    std::vector<uint8_t> r;
    r.reserve(n);
    for (size_t k = 0; k < n; k++) {
        if (r.size() >= 2 && r[r.size() - 1] == 0 && r[r.size() - 2] == 0 && d[k] == 3) continue;
        r.push_back(d[k]);
    }
    return r;
}

bool sizeOk(uint32_t w, uint32_t h) { return w >= kMin && h >= kMin && w <= kMax && h <= kMax; }

StreamInfo h264(const uint8_t* d, size_t n) {
    StreamInfo si;
    uint32_t w = 0, h = 0, prof = 0, lvl = 0;
    bool bad = false;
    bool ok = forEachNal(d, n, [&](const uint8_t* p, size_t sz) {
        if (p[0] & 0x80) { bad = true; return false; }       // forbidden_zero_bit
        int t = p[0] & 0x1f;
        if (t == 5) si.key = true;
        if (t == 7 && !si.hasSize) {
            if (parseH264Sps(p - 3, sz + 3, &w, &h, &prof, &lvl)) { si.hasSize = true; si.width = w; si.height = h; si.profile = prof; }
            else { bad = true; return false; }
        }
        return true;
    });
    si.why = !ok ? (bad ? "bad H.264 NAL or SPS" : "no start code") : "";
    si.valid = ok && !bad && (!si.hasSize || sizeOk(si.width, si.height));
    if (ok && !bad && si.hasSize && !sizeOk(si.width, si.height)) si.why = "H.264 size outside 96..4096";
    return si;
}

void ptl(Bits& b, int maxSub) {
    b.skip(88);   // general profile space, tier, profile idc, compat flags, constraint flags (2+1+5+32+48)
    b.skip(8);    // general_level_idc
    bool pp[8] = {}, lp[8] = {};
    for (int i = 0; i < maxSub; i++) { pp[i] = b.u(1); lp[i] = b.u(1); }
    if (maxSub > 0) for (int i = maxSub; i < 8; i++) b.skip(2);
    for (int i = 0; i < maxSub; i++) { if (pp[i]) b.skip(88); if (lp[i]) b.skip(8); }
}

StreamInfo hevc(const uint8_t* d, size_t n) {
    StreamInfo si;
    bool bad = false;
    bool ok = forEachNal(d, n, [&](const uint8_t* p, size_t sz) {
        if (sz < 3 || (p[0] & 0x80)) { bad = true; return false; }
        int t = (p[0] >> 1) & 0x3f;
        if (t >= 16 && t <= 21) si.key = true;     // IRAP
        if (t == 33 && !si.hasSize) {
            std::vector<uint8_t> r = unescape(p + 2, sz - 2);
            Bits b{r.data(), r.size()};
            b.u(4);                      // vps id
            int maxSub = b.u(3);
            b.u(1);                      // temporal id nesting
            if (maxSub > 6) { bad = true; return false; }
            ptl(b, maxSub);
            b.ue();                      // sps id
            uint32_t chroma = b.ue();
            if (chroma == 3) b.u(1);
            uint32_t w = b.ue(), h = b.ue();
            uint32_t cl = 0, cr = 0, ct = 0, cb = 0;
            if (b.u(1)) { cl = b.ue(); cr = b.ue(); ct = b.ue(); cb = b.ue(); }
            if (b.bad || chroma > 3) { bad = true; return false; }
            uint32_t sw = (chroma == 1 || chroma == 2) ? 2 : 1, sh = chroma == 1 ? 2 : 1;
            si.width = w - (cl + cr) * sw; si.height = h - (ct + cb) * sh;
            si.hasSize = true;
            si.profile = 0;
        }
        return true;
    });
    si.why = !ok ? (bad ? "bad HEVC NAL or SPS" : "no start code") : "";
    si.valid = ok && !bad && (!si.hasSize || sizeOk(si.width, si.height));
    if (ok && !bad && si.hasSize && !sizeOk(si.width, si.height)) si.why = "HEVC size outside 96..4096";
    return si;
}

StreamInfo vp9(const uint8_t* d, size_t n) {
    StreamInfo si;
    if (n < 4) { si.why = "VP9 frame too short"; return si; }
    // a superframe index at the end: the first frame is what counts for the header
    Bits b{d, n};
    if (b.u(2) != 2) { si.why = "VP9 frame marker"; return si; }
    uint32_t lo = b.u(1), hi = b.u(1);
    uint32_t profile = (hi << 1) | lo;
    if (profile == 3 && b.u(1) != 0) { si.why = "VP9 reserved bit"; return si; }
    si.profile = profile;
    if (b.u(1)) { si.valid = true; si.hidden = false; return si; }        // show_existing_frame: nothing to check further
    uint32_t type = b.u(1), show = b.u(1), errRes = b.u(1);
    (void)errRes;
    si.hidden = show == 0;
    // a superframe (hidden frames + a shown one, index at the end) always ends in a picture
    const uint8_t last = d[n - 1];
    if ((last & 0xe0) == 0xc0) {
        size_t frames = (last & 7) + 1, mag = ((last >> 3) & 3) + 1, idx = 2 + mag * frames;
        if (n >= idx && d[n - idx] == last) si.hidden = false;
    }
    if (type == 0) {   // key frame
        if (b.u(8) != 0x49 || b.u(8) != 0x83 || b.u(8) != 0x42) { si.why = "VP9 sync code"; return si; }
        if (profile >= 2) b.u(1);      // bit depth flag
        uint32_t cs = b.u(3);
        if (cs != 7) { b.u(1); if (profile == 1 || profile == 3) { b.u(3); } }
        else if (profile == 1 || profile == 3) b.u(1);
        uint32_t w = b.u(16) + 1, h = b.u(16) + 1;
        if (b.bad) { si.why = "VP9 header truncated"; return si; }
        si.key = true; si.hasSize = true; si.width = w; si.height = h;
        if (!sizeOk(w, h)) { si.why = "VP9 size outside 96..4096"; return si; }
    }
    if (b.bad) { si.why = "VP9 header truncated"; return si; }
    if (profile != 0) { si.why = "VP9 profile > 0 (10-bit / 4:4:4) is not offered to the hardware"; return si; }
    si.valid = true;
    return si;
}

StreamInfo vp8(const uint8_t* d, size_t n) {
    StreamInfo si;
    if (n < 3) { si.why = "VP8 frame too short"; return si; }
    uint32_t tag = d[0] | (d[1] << 8) | (d[2] << 16);
    bool key = !(tag & 1);
    uint32_t ver = (tag >> 1) & 7, show = (tag >> 4) & 1;
    if (ver > 3) { si.why = "VP8 version"; return si; }
    si.hidden = !show;
    si.profile = ver;
    if (key) {
        if (n < 10 || d[3] != 0x9d || d[4] != 0x01 || d[5] != 0x2a) { si.why = "VP8 start code"; return si; }
        uint32_t w = (d[6] | (d[7] << 8)) & 0x3fff, h = (d[8] | (d[9] << 8)) & 0x3fff;
        si.key = true; si.hasSize = true; si.width = w; si.height = h;
        if (!sizeOk(w, h)) { si.why = "VP8 size outside 96..4096"; return si; }
    }
    si.valid = true;
    return si;
}

StreamInfo mpeg2(const uint8_t* d, size_t n) {
    StreamInfo si;
    bool any = false;
    for (size_t i = 0; i + 8 < n; i++) {
        if (d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1) {
            any = true;
            if (d[i + 3] == 0xb3) {       // sequence header
                uint32_t w = (d[i + 4] << 4) | (d[i + 5] >> 4), h = ((d[i + 5] & 0xf) << 8) | d[i + 6];
                si.hasSize = true; si.width = w; si.height = h;
                if (!sizeOk(w, h)) { si.why = "MPEG-2 size outside 96..4096"; return si; }
            } else if (d[i + 3] == 0x00) {       // picture start
                uint32_t type = (d[i + 5] >> 3) & 7;
                if (type == 1) si.key = true;
            }
        }
    }
    if (!any) { si.why = "no MPEG-2 start code"; return si; }
    si.valid = true;
    return si;
}

}  // namespace

StreamInfo probeStream(Codec c, const uint8_t* d, size_t n) {
    if (!d || n == 0) { StreamInfo s; s.why = "empty"; return s; }
    switch (c) {
        case Codec::H264: return h264(d, n);
        case Codec::HEVC: return hevc(d, n);
        case Codec::VP9: return vp9(d, n);
        case Codec::VP8: return vp8(d, n);
        case Codec::MPEG2: return mpeg2(d, n);
    }
    return StreamInfo{};
}

uint32_t fourccOf(Codec c) {
    switch (c) {
        case Codec::H264: return V4L2_PIX_FMT_H264;
        case Codec::HEVC: return V4L2_PIX_FMT_HEVC;
        case Codec::VP9: return V4L2_PIX_FMT_VP9;
        case Codec::VP8: return V4L2_PIX_FMT_VP8;
        case Codec::MPEG2: return V4L2_PIX_FMT_MPEG2;
    }
    return 0;
}
const char* nameOf(Codec c) {
    switch (c) {
        case Codec::H264: return "avc"; case Codec::HEVC: return "hevc"; case Codec::VP9: return "vp9"; case Codec::VP8: return "vp8"; case Codec::MPEG2: return "mpeg2";
    }
    return "?";
}

}  // namespace rbv4l2
