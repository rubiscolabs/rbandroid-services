// Probe for a V4L2 stateful (m2m, multi-planar) video decoder: Qualcomm Venus (/dev/video12) on the OnePlus 6T.
//
//   v4l2dec_probe NODE CODEC FRAMES [-n MAXFRAMES] [-o OUT.nv12] [-p FPS] [-x] [-N] [-q INFLIGHT] [-s WxH]
//
// CODEC: h264 | hevc | vp9 | vp8.  FRAMES: file made by mkframes.py (u32 size, u32 flags, i64 pts_us, data...).
// Prints the negotiated formats, decode throughput, CPU time, whether the CAPTURE buffers can be exported as
// dmabufs (-x), and writes the cropped linear NV12 frames to OUT (compare with ffmpeg's output with cmp).
// Handles a mid-stream resolution change (concatenated streams), drains with V4L2_DEC_CMD_STOP at the end.
// Run it under `flock /tmp/rubisco-venus.lock timeout 100 ...` (the Venus block is shared with the remote-desktop encoder).
// NOTE: on the 6T (7.3.7, SDM845) a session error 1001 (HFI_ERR_SESSION_FATAL, data 0xdeadb000, the address
// vdec_decoder_cmd gives the EOS buffer) followed the V4L2_DEC_CMD_STOP of the first runs: see README.md.
// Static build: zig cc -target aarch64-linux-musl -static -O2 v4l2dec_probe.c -o v4l2dec_probe
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>

#define OUT_T V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE
#define CAP_T V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE
#define MAXB 32

struct buf { void *p[VIDEO_MAX_PLANES]; size_t len[VIDEO_MAX_PLANES]; int queued; };

static int fd;
static struct buf ob[MAXB], cb[MAXB];
static int n_ob, n_cb;
static struct v4l2_pix_format_mplane cfmt;
static unsigned c_w, c_h, crop_x, crop_y, crop_w, crop_h; // capture format and visible rectangle
static FILE *dump;
static int do_expbuf;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }
static void die(const char *m) { fprintf(stderr, "FAIL %s: %s\n", m, strerror(errno)); exit(1); }
static int xioctl(unsigned long r, void *a) { int e; do e = ioctl(fd, r, a); while (e < 0 && errno == EINTR); return e; }
#define IO(r, a) do { if (xioctl(r, a) < 0) { fprintf(stderr, "at line %d\n", __LINE__); die(#r); } } while (0)
static const char *fcc(unsigned f) { static char s[4][5]; static int i; char *o = s[i++ & 3]; memcpy(o, &f, 4); o[4] = 0; return o; }

static void alloc_bufs(int type, struct buf *b, int *n, int count) {
  struct v4l2_requestbuffers rb = {.count = count, .type = type, .memory = V4L2_MEMORY_MMAP};
  IO(VIDIOC_REQBUFS, &rb);
  *n = rb.count;
  for (int i = 0; i < *n; i++) {
    struct v4l2_plane pl[VIDEO_MAX_PLANES] = {0};
    struct v4l2_buffer q = {.type = type, .memory = V4L2_MEMORY_MMAP, .index = i, .length = VIDEO_MAX_PLANES, .m.planes = pl};
    IO(VIDIOC_QUERYBUF, &q);
    for (unsigned p = 0; p < q.length; p++) {
      b[i].len[p] = pl[p].length;
      b[i].p[p] = mmap(NULL, pl[p].length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, pl[p].m.mem_offset);
      if (b[i].p[p] == MAP_FAILED) die("mmap");
    }
    b[i].queued = 0;
    if (i == 0) fprintf(stderr, "buffer0 type %d: %u planes, len[0]=%zu\n", type, q.length, b[i].len[0]);
  }
}
static void free_bufs(int type, struct buf *b, int *n) {
  for (int i = 0; i < *n; i++)
    for (int p = 0; p < VIDEO_MAX_PLANES; p++) if (b[i].p[p]) { munmap(b[i].p[p], b[i].len[p]); b[i].p[p] = 0; }
  struct v4l2_requestbuffers rb = {.count = 0, .type = type, .memory = V4L2_MEMORY_MMAP};
  xioctl(VIDIOC_REQBUFS, &rb);
  *n = 0;
}
static void qcap(int i) {
  struct v4l2_plane pl[VIDEO_MAX_PLANES] = {0};
  struct v4l2_buffer q = {.type = CAP_T, .memory = V4L2_MEMORY_MMAP, .index = i, .length = cfmt.num_planes, .field = V4L2_FIELD_NONE, .m.planes = pl};
  IO(VIDIOC_QBUF, &q);
  cb[i].queued = 1;
}

static void setup_capture(void) {
  struct v4l2_format f = {.type = CAP_T};
  IO(VIDIOC_G_FMT, &f);
  // prefer linear NV12
  struct v4l2_selection s = {.type = CAP_T, .target = V4L2_SEL_TGT_COMPOSE};   // before S_FMT: it resets the crop
  if (xioctl(VIDIOC_G_SELECTION, &s) == 0) { crop_x = s.r.left; crop_y = s.r.top; crop_w = s.r.width; crop_h = s.r.height; }
  else { crop_x = crop_y = 0; crop_w = f.fmt.pix_mp.width; crop_h = f.fmt.pix_mp.height; }
  f.fmt.pix_mp.pixelformat = getenv("QC08C") ? v4l2_fourcc('Q','0','8','C') : V4L2_PIX_FMT_NV12;
  if (getenv("CAPH")) f.fmt.pix_mp.height = atoi(getenv("CAPH"));
  if (getenv("CAPSIZE")) f.fmt.pix_mp.plane_fmt[0].sizeimage = atoi(getenv("CAPSIZE"));
  IO(VIDIOC_S_FMT, &f);
  fprintf(stderr, "S_FMT capture -> %ux%u size=%u\n", f.fmt.pix_mp.width, f.fmt.pix_mp.height, f.fmt.pix_mp.plane_fmt[0].sizeimage);
  cfmt = f.fmt.pix_mp;
  c_w = cfmt.width; c_h = cfmt.height;
  struct v4l2_control c = {.id = V4L2_CID_MIN_BUFFERS_FOR_CAPTURE};
  int minb = xioctl(VIDIOC_G_CTRL, &c) == 0 ? c.value : -1;
  fprintf(stderr, "CAPTURE %s %ux%u planes=%u", fcc(cfmt.pixelformat), c_w, c_h, cfmt.num_planes);
  for (int p = 0; p < cfmt.num_planes; p++) fprintf(stderr, " [bpl=%u size=%u]", cfmt.plane_fmt[p].bytesperline, cfmt.plane_fmt[p].sizeimage);
  fprintf(stderr, " crop=%ux%u+%u+%u min_bufs=%d\n", crop_w, crop_h, crop_x, crop_y, minb);
  alloc_bufs(CAP_T, cb, &n_cb, (minb > 0 ? minb : 4) + 4);
  fprintf(stderr, "CAPTURE buffers: %d\n", n_cb);
  enum v4l2_buf_type t = CAP_T;
  if (getenv("STREAMFIRST")) { if (xioctl(VIDIOC_STREAMON, &t) < 0) fprintf(stderr, "early STREAMON: %s\n", strerror(errno)); }
  for (int i = 0; i < n_cb; i++) qcap(i);
  if (!getenv("STREAMFIRST")) IO(VIDIOC_STREAMON, &t);
  if (do_expbuf) {
    struct v4l2_exportbuffer e = {.type = CAP_T, .index = 0, .plane = 0, .flags = O_RDWR | O_CLOEXEC};
    if (xioctl(VIDIOC_EXPBUF, &e) == 0) {
      void *m = mmap(NULL, cb[0].len[0], PROT_READ, MAP_SHARED, e.fd, 0);
      fprintf(stderr, "EXPBUF ok: dmabuf fd=%d mmap=%s\n", e.fd, m == MAP_FAILED ? "failed" : "ok");
      if (m != MAP_FAILED) munmap(m, cb[0].len[0]);
      close(e.fd);
    } else fprintf(stderr, "EXPBUF failed: %s\n", strerror(errno));
    do_expbuf = 0;
  }
}

static void teardown_capture(void) {
  enum v4l2_buf_type t = CAP_T;
  xioctl(VIDIOC_STREAMOFF, &t);
  free_bufs(CAP_T, cb, &n_cb);
}

static unsigned long frames_out, bytes_out;
static int64_t last_pts = -1;
static int pts_regress, lastflag, gone_empty;

static void write_frame(int i, unsigned used) {
  frames_out++;
  if (!dump) return;
  const uint8_t *y = cb[i].p[0];
  unsigned ybpl = cfmt.plane_fmt[0].bytesperline, scan = cfmt.num_planes == 1 ? cfmt.plane_fmt[0].sizeimage / ybpl * 2 / 3 : c_h;
  const uint8_t *uv = cfmt.num_planes == 1 ? y + ybpl * scan : cb[i].p[1];
  unsigned uvbpl = cfmt.num_planes == 1 ? ybpl : cfmt.plane_fmt[1].bytesperline;
  (void)used;
  for (unsigned r = 0; r < crop_h; r++) fwrite(y + (size_t)(crop_y + r) * ybpl + crop_x, 1, crop_w, dump);
  for (unsigned r = 0; r < crop_h / 2; r++) fwrite(uv + (size_t)(crop_y / 2 + r) * uvbpl + crop_x, 1, crop_w, dump);
}

int main(int argc, char **argv) {
  if (argc < 4) { fprintf(stderr, "usage: %s NODE h264|hevc|vp9|vp8 FRAMES [-n N] [-o OUT] [-p FPS] [-x] [-N] [-q INFLIGHT] [-s WxH]\n", argv[0]); return 2; }
  unsigned codec = !strcmp(argv[2], "h264") ? V4L2_PIX_FMT_H264 : !strcmp(argv[2], "hevc") ? V4L2_PIX_FMT_HEVC
                  : !strcmp(argv[2], "vp9") ? V4L2_PIX_FMT_VP9 : V4L2_PIX_FMT_VP8;
  unsigned hint_w = 1280, hint_h = 720;
  int nostop = 0; long maxframes = 1 << 30; double pace = 0; int inflight = 4;
  for (int i = 4; i < argc; i++) {
    if (!strcmp(argv[i], "-n")) maxframes = atol(argv[++i]);
    else if (!strcmp(argv[i], "-o")) dump = fopen(argv[++i], "wb");
    else if (!strcmp(argv[i], "-p")) pace = atof(argv[++i]);
    else if (!strcmp(argv[i], "-x")) do_expbuf = 1;
    else if (!strcmp(argv[i], "-N")) nostop = 1;   // never send DEC_CMD_STOP: stop after the output has been quiet for 0.5 s
    else if (!strcmp(argv[i], "-s")) sscanf(argv[++i], "%ux%u", &hint_w, &hint_h);
    else if (!strcmp(argv[i], "-q")) inflight = atoi(argv[++i]);
  }
  FILE *in = fopen(argv[3], "rb");
  if (!in) die("open frames");
  fd = open(argv[1], O_RDWR | O_NONBLOCK | O_CLOEXEC);
  if (fd < 0) die("open node");

  struct v4l2_capability cap;
  IO(VIDIOC_QUERYCAP, &cap);
  fprintf(stderr, "node: %s (%s)\n", cap.card, cap.driver);

  struct v4l2_format f = {.type = OUT_T};
  f.fmt.pix_mp.pixelformat = codec;
  f.fmt.pix_mp.width = hint_w; f.fmt.pix_mp.height = hint_h;   // the first stream's size (-s WxH): see README
  f.fmt.pix_mp.num_planes = 1;
  IO(VIDIOC_S_FMT, &f);
  unsigned osize = f.fmt.pix_mp.plane_fmt[0].sizeimage;
  fprintf(stderr, "OUTPUT %s sizeimage=%u\n", fcc(f.fmt.pix_mp.pixelformat), osize);
  struct v4l2_event_subscription es = {.type = V4L2_EVENT_SOURCE_CHANGE};
  IO(VIDIOC_SUBSCRIBE_EVENT, &es);
  es.type = V4L2_EVENT_EOS;
  xioctl(VIDIOC_SUBSCRIBE_EVENT, &es);
  alloc_bufs(OUT_T, ob, &n_ob, 4 > inflight ? 4 : inflight);
  enum v4l2_buf_type t = OUT_T;
  IO(VIDIOC_STREAMON, &t);

  int cap_on = 0, eof = 0, drained = 0, stop_sent = 0, in_flight = 0;
  long fed = 0;
  double t0 = now(), tstart = t0, next_feed = t0, first_frame_t = 0;
  struct rusage ru0; getrusage(RUSAGE_SELF, &ru0);
  uint8_t *tmp = malloc(1 << 24);
  int resolution_changes = 0;
  unsigned long ew = 0;
  while (!drained) {
    // feed
    while (!eof && in_flight < inflight && fed < maxframes && now() >= next_feed) {
      int fb = -1;
      for (int i = 0; i < n_ob; i++) if (!ob[i].queued) { fb = i; break; }
      if (fb < 0) break;
      uint32_t hdr[4];
      if (fread(hdr, 4, 4, in) != 4) { eof = 1; break; }
      uint32_t size = hdr[0]; int64_t pts = (int64_t)hdr[2] | ((int64_t)hdr[3] << 32);
      if (size > osize || size > (1 << 24)) { fprintf(stderr, "frame %u bytes > sizeimage %u\n", size, osize); return 5; }
      if (fread(tmp, 1, size, in) != size) { eof = 1; break; }
      memcpy(ob[fb].p[0], tmp, size);
      struct v4l2_plane pl[1] = {{.bytesused = size}};
      struct v4l2_buffer b = {.type = OUT_T, .memory = V4L2_MEMORY_MMAP, .index = fb, .length = 1, .m.planes = pl};
      b.timestamp.tv_sec = pts / 1000000; b.timestamp.tv_usec = pts % 1000000;
      IO(VIDIOC_QBUF, &b);
      ob[fb].queued = 1; in_flight++; fed++; bytes_out += size;
      if (pace > 0) next_feed += 1.0 / pace;
    }
    struct pollfd pfd = {.fd = fd, .events = POLLIN | POLLOUT | POLLPRI};
    int pr = poll(&pfd, 1, (pace > 0 || nostop) ? 10 : 5000);
    if (pr == 0 && pace <= 0 && !nostop) { fprintf(stderr, "FAIL timeout (fed=%ld out=%lu inflight=%d)\n", fed, frames_out, in_flight); return 3; }
    if (pr > 0 && (pfd.revents & POLLERR) && nostop && !cap_on) { struct timespec ts = {0, 5000000}; nanosleep(&ts, NULL); }
    if (pfd.revents & POLLPRI) {
      struct v4l2_event ev;
      while (xioctl(VIDIOC_DQEVENT, &ev) == 0) {
        if (ev.type == V4L2_EVENT_SOURCE_CHANGE) {
          fprintf(stderr, "event SOURCE_CHANGE changes=%x at t=%.3f\n", ev.u.src_change.changes, now() - t0);
          if (cap_on) { teardown_capture(); cap_on = 0; resolution_changes++; }
          setup_capture(); cap_on = 1;
        } else if (ev.type == V4L2_EVENT_EOS) fprintf(stderr, "event EOS\n");
      }
    }
    if (pfd.revents & (POLLIN | POLLERR)) {
      for (;;) {
        struct v4l2_plane pl[VIDEO_MAX_PLANES] = {0};
        struct v4l2_buffer b = {.type = CAP_T, .memory = V4L2_MEMORY_MMAP, .length = VIDEO_MAX_PLANES, .m.planes = pl};
        if (!cap_on || xioctl(VIDIOC_DQBUF, &b) < 0) break;
        cb[b.index].queued = 0;
        int64_t pts = (int64_t)b.timestamp.tv_sec * 1000000 + b.timestamp.tv_usec;
        if (pl[0].bytesused == 0) { gone_empty++; }  /* multi-planar: the plane says, not the buffer */
        else {
          if (!first_frame_t) { first_frame_t = now(); fprintf(stderr, "first frame after %.3f s\n", first_frame_t - t0); }
          if (b.flags & V4L2_BUF_FLAG_ERROR) fprintf(stderr, "frame flagged ERROR\n");
          write_frame(b.index, pl[0].bytesused);
          if (pts < last_pts && !resolution_changes) pts_regress++;
          if (pts > last_pts) last_pts = pts;
        }
        lastflag = !!(b.flags & V4L2_BUF_FLAG_LAST);
        if (lastflag) { drained = 1; break; }
        qcap(b.index);
      }
    }
    if (pfd.revents & (POLLOUT | POLLERR)) {
      for (;;) {
        struct v4l2_plane pl[VIDEO_MAX_PLANES] = {0};
        struct v4l2_buffer b = {.type = OUT_T, .memory = V4L2_MEMORY_MMAP, .length = 1, .m.planes = pl};
        if (xioctl(VIDIOC_DQBUF, &b) < 0) break;
        ob[b.index].queued = 0; in_flight--;
      }
    }
    if ((pfd.revents & (POLLERR | POLLHUP)) && cap_on && !stop_sent) { fprintf(stderr, "FAIL POLLERR/HUP\n"); return 4; }
    if (nostop && (eof || fed >= maxframes) && in_flight == 0 && cap_on) {
      static double quiet_since; static unsigned long seen;
      if (frames_out != seen || !quiet_since) { seen = frames_out; quiet_since = now(); }
      else if (now() - quiet_since > 0.5) { fprintf(stderr, "no STOP: quiet, done\n"); break; }
    } else if ((eof || fed >= maxframes) && !stop_sent && in_flight == 0 && cap_on) {
      struct v4l2_decoder_cmd cmd = {.cmd = V4L2_DEC_CMD_STOP};
      if (xioctl(VIDIOC_DECODER_CMD, &cmd) < 0) die("DECODER_CMD STOP");
      stop_sent = 1;
      fprintf(stderr, "fed %ld frames, STOP sent\n", fed);
    }
    (void)ew;
  }
  double t1 = now();
  struct rusage ru; getrusage(RUSAGE_SELF, &ru);
  double cpu = (ru.ru_utime.tv_sec - ru0.ru_utime.tv_sec) + (ru.ru_utime.tv_usec - ru0.ru_utime.tv_usec) * 1e-6 +
               (ru.ru_stime.tv_sec - ru0.ru_stime.tv_sec) + (ru.ru_stime.tv_usec - ru0.ru_stime.tv_usec) * 1e-6;
  fprintf(stderr, "RESULT frames_in=%ld frames_out=%lu empty=%d resolution_changes=%d pts_regress=%d wall=%.3fs (%.1f fps) client_cpu=%.3fs (%.0f%% of one core) in=%.1f MB\n",
          fed, frames_out, gone_empty, resolution_changes, pts_regress, t1 - tstart, frames_out / (t1 - tstart), cpu, 100 * cpu / (t1 - tstart), bytes_out / 1e6);
  if (dump) fclose(dump);
  return 0;
}
