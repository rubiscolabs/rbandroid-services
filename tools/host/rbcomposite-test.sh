#!/usr/bin/env bash
# rbcomposite-test.sh: the compositor-side tests of the Android windows, against the REAL Rubisco compositor (rubisco-os/rbcomposite + the
# phone shell) running headless on this host (tools/host/rbcomposite-headless.sh), with the real rbwayland presenter and real dmabufs:
#
#   tools/host/rbcomposite-test.sh [--no-build] [--phone]
#
#   1. zig build test                         (rbcomposite's logic tests: app ids, pip policy, zero-copy occlusion rule, ...)
#   2. rbwl-conformance globals state pace pip dialog   protocols offered, frame callbacks / wp_presentation / buffer release timing, pip window rules
#   3. idle inhibit                           screen timeout 4 s: stays on while an inhibitor is held, sleeps without (control)
#   4. alpha (a picture is taken and its pixels checked), solid (the zero-copy rule: log line "shown from one buffer")
#   5. pointer lock                           rbwl-demo --capture + the dev channel's `pointer` verb: raw relative motion reaches the client
#   6. clipboard + primary selection          wl-copy / wl-paste through ext/wlr data control and the primary selection manager
#
# --phone also runs 2. and the alpha picture on the phone (rubisco@10.10.20.43; the compositor there is the one deployed by try-bundle.sh)
# Exit status 0 if everything passed. Nothing is written to /tmp; the host run uses a private runtime dir and session bus.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
os=${RBOS:-$(cd "$root/../rubisco-os" && pwd)}
export TMPDIR=$root/.work/tmp; mkdir -p "$TMPDIR"
build=1; phone=0
for a in "$@"; do case $a in --no-build) build=0 ;; --phone) phone=1 ;; *) echo "usage: $0 [--no-build] [--phone]" >&2; exit 2 ;; esac; done
H=$here/rbcomposite-headless.sh
fail=0
step() { echo; echo "=== $*"; }
ck() { if "$@"; then :; else fail=1; fi; }

if [ $build = 1 ]; then
	step "zig build test (rbcomposite)"
	(cd "$os/rbcomposite" && zig build test --summary all 2>&1 | grep -E "Build Summary|tests passed|error" | head -5) || fail=1
	step "build the host binaries"
	(cd "$root" && cargo build -p rbwayland --bin rbwl-conformance --bin rbwl-demo 2>&1 | grep -E "^error|Finished") || fail=1
	"$H" refresh || fail=1
fi
C=$root/target/debug/rbwl-conformance

run_conf() { # extra env for the compositor in $1 ("" none)
	"$H" stop >/dev/null; RBCT_EXTRA_ENV="$1" "$H" start >/dev/null || { echo "FAIL the compositor did not start"; fail=1; return 1; }
	eval "$("$H" env)"
}

step "protocols, pacing, picture-in-picture (RBC_DEBUG_FRAMES=1 for the frame log)"
run_conf "RBC_DEBUG_FRAMES=1" || exit 1
ck "$C" --socket "$XDG_RUNTIME_DIR/wayland-1" --log "$RBCT_LOG" globals state pace pip dialog

step "zero-copy occlusion rule (solid colour layer under an opaque app layer)"
python3 -I "$RBDEV" closeall >/dev/null 2>&1
n0=$(grep -ac "shown from one buffer from now" "$RBCT_LOG")
id=$(python3 -I "$RBDEV" run --name solid -- "$C" --socket "$XDG_RUNTIME_DIR/wayland-1" --hold 6 solid 2>/dev/null | tail -1)
sleep 3; python3 -I "$RBDEV" shot "$id" "$root/.work/comp/shots/solid.png" >/dev/null 2>&1
n1=$(grep -ac "shown from one buffer from now" "$RBCT_LOG")
if [ "$n1" -gt "$n0" ]; then echo "PASS solid: the window is shown from the app's one buffer (no flattened copy)"; else echo "FAIL solid: flattened"; fail=1; fi
python3 -I "$RBDEV" close "$id" >/dev/null 2>&1

step "alpha (wp_alpha_modifier): half-transparent red over blue"
id=$(python3 -I "$RBDEV" run --name alpha -- "$C" --socket "$XDG_RUNTIME_DIR/wayland-1" --hold 8 alpha 2>/dev/null | tail -1)
sleep 3; python3 -I "$RBDEV" shot "$id" "$root/.work/comp/shots/alpha.png" >/dev/null 2>&1
python3 -I - "$root/.work/comp/shots/alpha.png" <<'E' || fail=1
import sys, zlib, struct
d = open(sys.argv[1], 'rb').read()
# minimal PNG reader: 8-bit RGBA / RGB, no interlace
pos = 8; idat = b''; w = h = ct = 0
while pos < len(d):
    n, t = struct.unpack('>I4s', d[pos:pos+8]); body = d[pos+8:pos+8+n]; pos += 12 + n
    if t == b'IHDR': w, h, bd, ct = struct.unpack('>IIBB', body[:10])
    elif t == b'IDAT': idat += body
raw = zlib.decompress(idat); bpp = 4 if ct == 6 else 3; stride = w * bpp
rows = []; prev = bytearray(stride); p = 0
for y in range(h):
    f = raw[p]; line = bytearray(raw[p+1:p+1+stride]); p += 1 + stride
    for i in range(stride):
        a = line[i-bpp] if i >= bpp else 0; b = prev[i]; c = prev[i-bpp] if i >= bpp else 0
        if f == 1: line[i] = (line[i] + a) & 255
        elif f == 2: line[i] = (line[i] + b) & 255
        elif f == 3: line[i] = (line[i] + (a + b) // 2) & 255
        elif f == 4:
            pa = abs(b - c); pb = abs(a - c); pc = abs(a + b - 2 * c)
            line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
    rows.append(line); prev = line
px = lambda x, y: tuple(rows[y][x*bpp:x*bpp+3])
inside, outside = px(w // 8, h // 8), px(w * 3 // 4, h * 3 // 4)
print("top-left quarter", inside, " rest", outside)
# blue (20,40,220) alone outside; 50 % of red (230,20,20) over it inside: ~ (125, 30, 120)
ok = abs(inside[0] - 125) < 12 and abs(inside[2] - 120) < 12 and abs(outside[2] - 220) < 8 and outside[0] < 40
print(("PASS" if ok else "FAIL") + " alpha: the half-transparent layer is blended at 50 %")
sys.exit(0 if ok else 1)
E
python3 -I "$RBDEV" close "$id" >/dev/null 2>&1

step "pointer lock (zwp_pointer_constraints_v1 + zwp_relative_pointer_v1)"
ck python3 -I "$here/rbcomposite-pointer-lock.py" --demo "$root/target/debug/rbwl-demo" --log "$RBCT_LOG"

step "clipboard and primary selection (ext/wlr data control, primary selection)"
if command -v wl-copy >/dev/null; then
	printf 'clip-%s' $$ | setsid -f wl-copy --foreground >/dev/null 2>&1; sleep 1
	got=$(timeout 5 wl-paste -n 2>/dev/null)
	if [ "$got" = "clip-$$" ]; then echo "PASS clipboard round trip"; else echo "FAIL clipboard: got '$got'"; fail=1; fi
	printf 'prim-%s' $$ | setsid -f wl-copy --primary --foreground >/dev/null 2>&1; sleep 1
	got=$(timeout 5 wl-paste --primary -n 2>/dev/null)
	if [ "$got" = "prim-$$" ]; then echo "PASS primary selection round trip"; else echo "FAIL primary selection: got '$got'"; fail=1; fi
	# the wl-copy servers end when their selection is replaced
	printf x | timeout 3 wl-copy >/dev/null 2>&1; printf x | timeout 3 wl-copy --primary >/dev/null 2>&1
else echo "SKIP wl-copy / wl-paste are not installed"; fi

step "keep the screen on (zwp_idle_inhibit): screen timeout 4 s"
run_conf "RBC_SCREEN_TIMEOUT=4" || exit 1
( timeout 40 "$C" --socket "$XDG_RUNTIME_DIR/wayland-1" --hold 10 idle >/dev/null 2>&1 & )
sleep 1; ok=1
for i in 3 5 7 9; do sleep 2; s=$(python3 -I "$RBDEV" status 2>&1 | grep -o 'screen [a-z]*'); [ "$s" = "screen on" ] || ok=0; done
if [ $ok = 1 ]; then echo "PASS idle inhibit: the screen stayed on past the 4 s timeout while held"; else echo "FAIL idle inhibit: the screen went off while held"; fail=1; fi
sleep 8
"$H" stop >/dev/null; RBCT_EXTRA_ENV="RBC_SCREEN_TIMEOUT=4" "$H" start >/dev/null; eval "$("$H" env)"; sleep 9
s=$(python3 -I "$RBDEV" status 2>&1 | grep -o 'screen [a-z]*')
if [ "$s" != "screen on" ]; then echo "PASS idle (control): with no inhibitor the screen is $s after the timeout"; else echo "FAIL idle (control): the screen did not sleep"; fail=1; fi

"$H" stop >/dev/null

if [ $phone = 1 ]; then
	step "on the phone: rbwl-conformance globals state pace pip"
	B=$root/.work/target-aarch64/aarch64-unknown-linux-musl/release
	scp -q "$B/rbwl-conformance" rubisco@10.10.20.43:/var/lib/rubisco-dev/bin/ && ssh -o BatchMode=yes rubisco@10.10.20.43 'XDG_RUNTIME_DIR=/run/user/1000 /var/lib/rubisco-dev/bin/rbwl-conformance --socket /run/user/1000/wayland-1 --size 1080x2340 globals state pace pip' || fail=1
fi
echo; [ $fail = 0 ] && echo "ALL PASSED" || echo "SOME FAILED"
exit $fail
