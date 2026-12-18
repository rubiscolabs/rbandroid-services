#!/usr/bin/env python3 -I
"""Pointer lock against the REAL rbcomposite (headless: tools/host/rbcomposite-headless.sh): a game-like rbwayland client (`rbwl-demo --capture`)
presses on its window (asks for the pointer capture = zwp_pointer_constraints_v1.lock_pointer), then the mouse moves through the compositor's dev
channel (`pointer` verb: the same path as a real mouse's motion event): the client must get RAW RELATIVE motion (zwp_relative_pointer_v1) and
the shell's pointer must not move. Prints PASS/FAIL lines; exit 1 on failure.

   python3 -I tools/host/rbcomposite-pointer-lock.py [--demo PATH] [--log COMPOSITOR_LOG]
"""
import os, re, socket, subprocess, sys, time

rt = os.environ["XDG_RUNTIME_DIR"]
demo = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../target/debug/rbwl-demo")
log = os.environ.get("RBCT_LOG", "")
a = sys.argv[1:]
while a:
    k = a.pop(0)
    if k == "--demo": demo = a.pop(0)
    elif k == "--log": log = a.pop(0)
failed = False

def result(ok, what):
    global failed
    failed |= not ok
    print(("PASS " if ok else "FAIL ") + what)

def dev(line):
    s = socket.socket(socket.AF_UNIX); s.connect(os.path.join(rt, "rubisco-dev.sock"))
    s.sendall(b"hello proto=1\n"); time.sleep(0.05)
    s.recv(4096)
    s.sendall((line + "\n").encode()); time.sleep(0.15)
    out = s.recv(65536).decode(errors="replace"); s.close()
    return out

def logtext():
    return open(log, errors="replace").read() if log else ""

outf = open(os.path.join(os.path.dirname(log) if log else ".", "pointer-lock-demo.txt"), "w")
before = len(logtext())
p = subprocess.Popen([demo, "--socket", os.path.join(rt, "wayland-1"), "--capture", "--live"], stdout=outf, stderr=subprocess.STDOUT)
try:
    view = None
    for _ in range(100):
        t = logtext()[before:]
        m = re.findall(r"view mapped, texture_id=(\d+)", t)
        if m: view = int(m[-1]); break
        time.sleep(0.1)
    result(view is not None, f"the game's window mapped (view {view})")
    time.sleep(1.5)
    r = dev(f"pointer view={view} phase=enter x=100 y=100 logical=1")
    result("ok" in r, f"pointer entered the window: {r.strip()!r}")
    time.sleep(0.3)
    dev(f"pointer view={view} phase=button code=272 state=down"); dev(f"pointer view={view} phase=button code=272 state=up")
    time.sleep(0.8)
    t = logtext()[before:]
    result("pointer constraint: a client asked to lock the pointer" in t, "the client asked to lock the pointer (zwp_pointer_constraints_v1.lock_pointer)")
    result("pointer constraint: lock in force" in t, "the compositor put the lock in force when the pointer was over it")
    for dx, dy in [(10, 5), (-4, 0), (0, 7)]:
        dev(f"pointer view={view} phase=rel dx={dx} dy={dy}")
        time.sleep(0.1)
    time.sleep(0.5)
    d = open(outf.name).read()
    rels = re.findall(r"^rel (-?[\d.]+) (-?[\d.]+) \(sum", d, re.M)
    print("INFO the client printed:", rels)
    sx = sum(float(x) for x, _ in rels); sy = sum(float(y) for _, y in rels)
    # window pixels = raw device deltas x the window's scale (2.5 headless default): (6, 12) * 2.5
    result(len(rels) == 3, f"three raw relative motions arrived ({len(rels)})")
    result(abs(sx - 15.0) < 0.6 and abs(sy - 30.0) < 0.6, f"their sum is the injected deltas x the scale ({sx}, {sy}) ~ (15, 30)")
    # leaving the window ends the lock
    dev(f"pointer view={view} phase=leave")
    time.sleep(0.4)
    dev(f"pointer view={view} phase=rel dx=3 dy=3"); time.sleep(0.3)
    d2 = open(outf.name).read()
    result(len(re.findall(r"^rel ", d2, re.M)) == 3, "after the pointer left, motion no longer goes to the client")
finally:
    p.terminate()
    try: p.wait(5)
    except Exception: p.kill()
sys.exit(1 if failed else 0)
