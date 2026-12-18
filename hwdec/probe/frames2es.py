#!/usr/bin/env python3
"""frames2es.py CODEC IN.frames OUT: rebuilds an elementary stream ffmpeg can decode (Annex B for h264/hevc/mpeg2, IVF for vp8/vp9) from a mkframes.py file."""
import struct, sys
codec, src, out = sys.argv[1:4]
aus = []
f = open(src, "rb")
while True:
    h = f.read(16)
    if len(h) < 16: break
    size, flags, pts = struct.unpack("<IIq", h)
    aus.append((f.read(size), pts))
w = h_ = 0
with open(out, "wb") as o:
    if codec in ("vp8", "vp9"):
        import re
        m = re.search(r"(\d+)x(\d+)", src); w, h_ = int(m.group(1)), int(m.group(2))
        o.write(b"DKIF" + struct.pack("<HH4sHHIIII", 0, 32, b"VP80" if codec == "vp8" else b"VP90", w, h_, 30, 1, len(aus), 0))
        for i, (d, pts) in enumerate(aus): o.write(struct.pack("<IQ", len(d), i) + d)
    else:
        for d, pts in aus: o.write(d)
