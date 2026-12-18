// v4l2_caps NODE: prints what a V4L2 m2m decoder node reports: formats on both queues, frame size ranges per coded format, controls of interest.
// Static build: zig cc -target aarch64-linux-musl -static -O2 v4l2_caps.c -o v4l2_caps
#include <errno.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
static const char* fcc(unsigned f) { static char s[4][5]; static int i; char* o = s[i++ & 3]; memcpy(o, &f, 4); o[4] = 0; return o; }
int main(int argc, char** argv) {
    int fd = open(argc > 1 ? argv[1] : "/dev/video13", O_RDWR | O_CLOEXEC);
    if (fd < 0) { perror("open"); return 1; }
    struct v4l2_capability c; ioctl(fd, VIDIOC_QUERYCAP, &c);
    printf("card=%s driver=%s\n", c.card, c.driver);
    for (int q = 0; q < 2; q++) {
        unsigned type = q ? V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE : V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        printf("%s formats:\n", q ? "CAPTURE" : "OUTPUT(coded)");
        for (unsigned i = 0;; i++) {
            struct v4l2_fmtdesc f = {.index = i, .type = type};
            if (ioctl(fd, VIDIOC_ENUM_FMT, &f) < 0) break;
            printf("  %s \"%s\" flags=%x", fcc(f.pixelformat), f.description, f.flags);
            struct v4l2_frmsizeenum s = {.index = 0, .pixel_format = f.pixelformat};
            if (ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &s) == 0) {
                if (s.type == V4L2_FRMSIZE_TYPE_STEPWISE || s.type == V4L2_FRMSIZE_TYPE_CONTINUOUS)
                    printf("  size %ux%u .. %ux%u step %ux%u", s.stepwise.min_width, s.stepwise.min_height, s.stepwise.max_width, s.stepwise.max_height, s.stepwise.step_width, s.stepwise.step_height);
                else printf("  discrete %ux%u ...", s.discrete.width, s.discrete.height);
            }
            printf("\n");
        }
    }
    unsigned ids[] = {V4L2_CID_MIN_BUFFERS_FOR_CAPTURE, V4L2_CID_MPEG_VIDEO_H264_PROFILE, V4L2_CID_MPEG_VIDEO_H264_LEVEL, V4L2_CID_MPEG_VIDEO_HEVC_PROFILE, V4L2_CID_MPEG_VIDEO_HEVC_LEVEL,
                      V4L2_CID_MPEG_VIDEO_VP9_PROFILE, V4L2_CID_MPEG_VIDEO_VP9_LEVEL, V4L2_CID_MPEG_VIDEO_DEC_DISPLAY_DELAY};
    const char* names[] = {"MIN_BUFFERS_FOR_CAPTURE", "H264_PROFILE", "H264_LEVEL", "HEVC_PROFILE", "HEVC_LEVEL", "VP9_PROFILE", "VP9_LEVEL", "DEC_DISPLAY_DELAY"};
    for (unsigned i = 0; i < sizeof ids / sizeof *ids; i++) {
        struct v4l2_query_ext_ctrl q = {.id = ids[i]};
        if (ioctl(fd, VIDIOC_QUERY_EXT_CTRL, &q) == 0) printf("ctrl %-24s min=%lld max=%lld default=%lld\n", names[i], (long long)q.minimum, (long long)q.maximum, (long long)q.default_value);
        else printf("ctrl %-24s (not present)\n", names[i]);
    }
    return 0;
}
