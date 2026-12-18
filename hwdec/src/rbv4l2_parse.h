// Cheap stream parsing for the V4L2 decoders: the coded picture size (the hardware's OUTPUT format needs the real one) and a sanity check of the bytes
// BEFORE they reach the Venus firmware (a malformed VP9 stream killed the firmware core once: hwdec docs). Pure C++17.
#pragma once
#include <cstddef>
#include <cstdint>

namespace rbv4l2 {

enum class Codec { H264, HEVC, VP9, VP8, MPEG2 };

struct StreamInfo {
    bool valid = false;        // the buffer is well-formed enough to give to the hardware (checked on every buffer)
    bool hasSize = false;      // a sequence header / key frame with the picture size is in this buffer
    uint32_t width = 0, height = 0;
    bool key = false;          // a key frame / IDR is in this buffer
    bool hidden = false;       // VP9/VP8: the frame is not shown (no output picture)
    uint32_t profile = 0;
    const char* why = "";      // why it is not valid
};

// Parses and validates one access unit / frame of `codec`. Limits: 96..4096 (what the node reports).
StreamInfo probeStream(Codec codec, const uint8_t* data, size_t size);

// The V4L2 coded pixel format of a codec (V4L2_PIX_FMT_*) and its name.
uint32_t fourccOf(Codec codec);
const char* nameOf(Codec codec);

}  // namespace rbv4l2
