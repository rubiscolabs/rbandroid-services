#!/usr/bin/env python3
"""Frame-level "see-through window" check on a PRIVATE headless sway (never your own display).

grim at its maximum rate on a window's rectangle while input is injected (rbwl-inject fifo); every captured frame is classified by the share of
its pixels that are the compositor's own background (sway: pure black = the desktop showing through the window). Prints one line per frame that
has more than --max-bg of it, saves those frames as PNG, and a per-frame timeline of the whole run to --out/timeline.txt.

  sway-seethrough.py --tools android/work/wltools-fl --rect 430,20,420,760 --out DIR --secs 8 --events '1.0:move 593 242,1.05:click,4.0:key 1'
  sway-seethrough.py --tools ... --app-id android.com.android.settings --out DIR --secs 12 --events '1:sway:[app_id="android.*"] resize set width 700 px height 760 px,...'   (resizing runs)
Exit status 1 when a frame is see-through (0 otherwise).
"""
import argparse, json, os, subprocess, sys, time, io
import numpy as np
from PIL import Image


def find_rect(n, app_id):
    if n.get("app_id") == app_id and n.get("rect"):
        r, wr = n["rect"], n.get("window_rect") or {"x": 0, "y": 0, "width": n["rect"]["width"], "height": n["rect"]["height"]}
        return r["x"] + wr["x"], r["y"] + wr["y"], wr["width"], wr["height"]
    for c in n.get("nodes", []) + n.get("floating_nodes", []):
        r = find_rect(c, app_id)
        if r:
            return r
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tools", required=True, help="the private tools dir (in-ns.sh, inject.fifo)")
    ap.add_argument("--rect", help="x,y,w,h of the window on the output (fixed)")
    ap.add_argument("--app-id", help="follow the window of this app id (its rectangle is read from sway before every frame: for resizing runs)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--secs", type=float, default=6)
    ap.add_argument("--events", default="", help="T:rbwl-inject command,T:command ... (T seconds after the start)")
    ap.add_argument("--max-bg", type=float, default=0.03, help="share of background pixels above which a frame is see-through")
    ap.add_argument("--bg", default="0,0,0", help="the compositor's background colour")
    ap.add_argument("--keep", type=int, default=0, help="also keep every Nth frame as PNG (0 = none)")
    a = ap.parse_args()
    if not a.rect and not a.app_id:
        ap.error("--rect or --app-id")
    x, y, w, h = [int(v) for v in a.rect.split(",")] if a.rect else (0, 0, 0, 0)
    bg = np.array([int(v) for v in a.bg.split(",")], dtype=np.uint8)
    os.makedirs(a.out, exist_ok=True)
    evs = []
    for e in [e for e in a.events.split(",") if e]:
        t, c = e.split(":", 1)
        evs.append((float(t), c))
    evs.sort()
    fifo = os.path.join(a.tools, "inject.fifo")
    inns = os.path.join(a.tools, "in-ns.sh")
    t0 = time.monotonic()
    lines, bad, n, prev = [], [], 0, None
    fired = 0
    while True:
        now = time.monotonic() - t0
        if now > a.secs:
            break
        while fired < len(evs) and evs[fired][0] <= now:
            if evs[fired][1].startswith("sway:"):
                subprocess.run([inns, "swaymsg", evs[fired][1][5:]], capture_output=True)
            else:
                with open(fifo, "w") as f:
                    f.write(evs[fired][1] + "\n")
            lines.append(f"{now:8.3f}s  EVENT {evs[fired][1]}")
            fired += 1
        if a.app_id:
            tr = subprocess.run([inns, "swaymsg", "-t", "get_tree"], capture_output=True)
            rect = find_rect(json.loads(tr.stdout), a.app_id) if tr.returncode == 0 else None
            if not rect:
                continue
            x, y, w, h = rect
        t = time.monotonic() - t0
        r = subprocess.run([inns, "grim", "-t", "ppm", "-g", f"{x},{y} {w}x{h}", "-"], capture_output=True)
        if r.returncode != 0 or not r.stdout:
            continue
        img = Image.open(io.BytesIO(r.stdout)).convert("RGB")
        arr = np.asarray(img)
        isbg = np.all(arr == bg, axis=2)
        share = float(isbg.mean())
        changed = None if prev is None or prev.shape != arr.shape else float((arr != prev).any(axis=2).mean())
        prev = arr
        flag = share > a.max_bg
        lines.append(f"{t:8.3f}s  frame {n:4d} {w}x{h} bg {share*100:6.2f}%  changed {('-' if changed is None else f'{changed*100:5.1f}%')}{'  SEE-THROUGH' if flag else ''}")
        if flag:
            p = os.path.join(a.out, f"seethrough-{n:04d}.png")
            img.save(p)
            bad.append((n, t, share, p))
        elif a.keep and n % a.keep == 0:
            img.save(os.path.join(a.out, f"frame-{n:04d}.png"))
        n += 1
    open(os.path.join(a.out, "timeline.txt"), "w").write("\n".join(lines) + "\n")
    print(f"{n} frames in {a.secs:.1f}s ({n/a.secs:.0f}/s), {len(bad)} see-through (> {a.max_bg*100:.0f}% background)")
    for n_, t_, s_, p_ in bad:
        print(f"  frame {n_} at {t_:.3f}s: {s_*100:.1f}% background -> {p_}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
