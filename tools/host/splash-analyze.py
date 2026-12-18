#!/usr/bin/env python3
"""Reads a tools/host/splash-burst.sh run: for every frame, how much of the Android window is magenta (the desktop showing through = a transparent
window) and what its dominant colour is. Prints a timeline from the launch, the first frame with a window, the first frame whose window is not
the splash colour, and any frame with a transparent area.   splash-analyze.py OUTDIR [--splash 0xRRGGBB] [--app-id PREFIX]"""
import json, os, sys, collections
from PIL import Image

def find_windows(tree):
    out = []
    def walk(n):
        if n.get("app_id", "") and n["app_id"].startswith("android."):
            out.append((n["app_id"], n["rect"]))
        for c in n.get("nodes", []) + n.get("floating_nodes", []):
            walk(c)
    walk(tree)
    return out

def main():
    d = sys.argv[1]
    splash = None
    if "--splash" in sys.argv:
        splash = int(sys.argv[sys.argv.index("--splash") + 1], 16)
    prefix = sys.argv[sys.argv.index("--app-id") + 1] if "--app-id" in sys.argv else "android."
    t0 = float(open(os.path.join(d, "launch.txt")).read()) if os.path.exists(os.path.join(d, "launch.txt")) else None
    times = [l.split() for l in open(os.path.join(d, "times.txt"))]
    tree = json.load(open(os.path.join(d, "tree.json")))
    wins = [w for w in find_windows(tree) if w[0].startswith(prefix)]
    if not wins:
        print("no android window in the final tree"); wins = [("?", {"x": 0, "y": 0, "width": 1280, "height": 800})]
    app, r = wins[-1]
    box = (r["x"], r["y"], r["x"] + r["width"], r["y"] + r["height"])
    print(f"window {app} at {box}")
    first_win = first_other = None
    transparent = []
    rows = []
    for i, ts in times:
        p = os.path.join(d, "f%04d.ppm" % int(i))
        if not os.path.exists(p) or os.path.getsize(p) == 0:
            continue
        # the window's pixels, 1 in 5 each way (a see-through area is big: a sample sees it)
        im = Image.open(p).convert("RGB").crop(box).resize((max(1, (box[2] - box[0]) // 5), max(1, (box[3] - box[1]) // 5)), Image.NEAREST)
        n = im.width * im.height
        cols = collections.Counter()
        for c, px in im.getcolors(maxcolors=n) or []:
            cols[px] = c
        magenta = cols.get((255, 0, 255), 0)
        dom, domn = cols.most_common(1)[0]
        t = float(ts) - (t0 or 0.0)
        rows.append((int(i), t, magenta / n, dom, domn / n))
    wf = os.path.join(d, "windows.txt")
    if os.path.exists(wf):
        ws = [(float(a) - (t0 or 0.0), int(b)) for a, b in (l.split() for l in open(wf) if len(l.split()) == 2)]
        up = next((t for t, n in ws if n > 0 and t >= 0), None)
        print("an Android toplevel exists in the compositor from %s after the launch command" % ("%.2fs" % up if up is not None else "never"))
    prev = None
    for i, t, m, dom, frac in rows:
        key = (round(m, 2), dom)
        if key != prev:
            print("frame %4d  t=%7.3fs  window magenta %6.2f%%  dominant #%02x%02x%02x %5.1f%%" % (i, t, m * 100, dom[0], dom[1], dom[2], frac * 100))
            prev = key
        if m < 0.999 and first_win is None:
            first_win = (i, t)
        if m > 0.001 and first_win is not None:
            transparent.append((i, t, m))
    if first_win:
        print(f"first frame with window content: #{first_win[0]} at {first_win[1]:.3f}s after the launch command")
    if transparent:
        print(f"TRANSPARENT frames after the window appeared: {len(transparent)} (first #{transparent[0][0]} at {transparent[0][1]:.3f}s, {transparent[0][2]*100:.1f}% see-through)")
    else:
        print("no frame with a see-through window area after the window appeared")

main()
