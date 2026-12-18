#!/usr/bin/env python3
"""Make a FRAMES file for v4l2dec_probe from any video: mkframes.py IN.ext h264|hevc|vp9|vp8 OUT.frames [ffmpeg args...]

Runs ffmpeg (-c copy, or the extra args to re-encode) into an elementary stream (Annex B for h264/hevc, IVF for vp8/vp9),
asks ffprobe for the packets and writes u32 size, u32 flags (1 = key), i64 pts_us, data for each packet."""
import json, struct, subprocess, sys, tempfile, os

src, codec, out = sys.argv[1:4]
extra = sys.argv[4:] or ["-c:v", "copy"]
fmt = {"h264": ("h264", ["-bsf:v", "h264_mp4toannexb"]), "hevc": ("hevc", ["-bsf:v", "hevc_mp4toannexb"]),
       "vp9": ("ivf", []), "vp8": ("ivf", []), "mpeg2": ("mpeg2video", [])}[codec]
with tempfile.TemporaryDirectory() as d:
    es = os.path.join(d, "es." + fmt[0])
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", src, "-an", "-sn", *extra, *fmt[1], "-f", fmt[0], es], check=True)
    pk = json.loads(subprocess.run(["ffprobe", "-v", "error", "-show_packets", "-of", "json", es],
                                   check=True, capture_output=True).stdout)["packets"]
    data = open(es, "rb").read()
    n = 0
    with open(out, "wb") as o:
        for i, p in enumerate(pk):
            size, pos = int(p["size"]), int(p["pos"])
            if fmt[0] == "ivf" and data[pos + 12:pos + 14] != b"": pos += 12   # ffprobe's pos is the IVF frame header (12 bytes), not the frame
            t = p.get("pts_time", p.get("dts_time", "N/A"))
            pts = int(float(t) * 1e6) if t != "N/A" else int(i * 1e6 / 30)
            o.write(struct.pack("<IIq", size, 1 if "K" in p["flags"] else 0, pts))
            o.write(data[pos:pos + size])
            n += 1
    print(out, n, "packets", os.path.getsize(out), "bytes")
