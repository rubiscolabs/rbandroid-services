#!/usr/bin/env python3
"""Frame statistics from the sandbox log's `rbsf: SFSTAT commit|present` lines (start the sandbox with RBNG_SF_STATS=1).
   ssh phone cat sandbox.log | tools/phone/sfstat.py [--last SECONDS] [--vsync-ms 16.67]
`commit` = a new frame composed by rbsf (t = CLOCK_MONOTONIC ns); intervals between commits are the frame times the user sees; `present` follows
when the Wayland compositor got it. Prints frames, fps, interval p50/p95/p99/max, the share of intervals over 1.5 and 2.5 vsyncs (jank)."""
import re, sys, argparse
ap = argparse.ArgumentParser(); ap.add_argument('--last', type=float, default=0); ap.add_argument('--vsync-ms', type=float, default=16.667); ap.add_argument('--idle-ms', type=float, default=100, help='intervals longer than this are idle gaps (nothing changed), not frames')
a = ap.parse_args()
ts = [int(m.group(1)) for l in sys.stdin for m in [re.search(r'SFSTAT commit id=\d+ t=(\d+)', l)] if m]
if len(ts) < 3: sys.exit('no SFSTAT commit lines (RBNG_SF_STATS=1?)')
if a.last:
    lim = ts[-1] - a.last * 1e9; ts = [t for t in ts if t >= lim]
allv = [(b - c) / 1e6 for c, b in zip(ts, ts[1:])]
idle = [x for x in allv if x > a.idle_ms]
iv = sorted(x for x in allv if x <= a.idle_ms)
if not iv: sys.exit('only idle gaps')
span = (ts[-1] - ts[0]) / 1e9
def p(q): return iv[min(len(iv) - 1, int(q * len(iv)))]
v = a.vsync_ms
print('frames %d (%d idle gaps >%g ms, ignored) over %.1f s | interval ms p50 %.1f p95 %.1f p99 %.1f max %.1f | >1.5 vsync %.1f%%  >2.5 vsync %.1f%%  (vsync %.2f ms)' % (
    len(iv), len(idle), a.idle_ms, span, p(.5), p(.95), p(.99), iv[-1],
    100 * sum(1 for x in iv if x > 1.5 * v) / len(iv), 100 * sum(1 for x in iv if x > 2.5 * v) / len(iv), v))
