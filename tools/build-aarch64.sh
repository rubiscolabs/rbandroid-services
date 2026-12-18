#!/bin/bash
# Cross-compile everything the OnePlus 6T needs, on the x86_64 laptop. No root, no sudo, no phone, nothing in /tmp.
#
#   tools/build-aarch64.sh [--debug] [--only rust|tests|android|shims|mesa] [--jobs N]
#
# Output: out/aarch64/{bin,vendor,lib,mesa}/ + out/aarch64/MANIFEST.txt (sizes, sha256, ELF type), see docs/INTEGRATION.md section 2.
#
#   rust     the host-side (Fedora userland of the phone) programs, STATIC aarch64-unknown-linux-musl: they have no
#            runtime dependency, so they run unchanged on the phone's Fedora (glibc 2.4x) AND inside the Android root,
#            where there is no glibc (crates/rbinit/src/android_fs.rs 1b: "the phone build links bionic/musl").
#            linker: host clang as driver + the toolchain's lld (no aarch64 gcc and no sysroot are needed).
#   android  the programs that live INSIDE Android (bionic, NDK clang as linker): rbgralloc-hal, rbaudio-hal, mapper.rubisco.so
#   tests    the rbbinder + rbsm TEST executables (static aarch64): run them on the phone's C binder driver with tools/phone/binder-selftest.sh
#   shims    libashmem_memfd.so, libnative_shim.so, librbcamera_shim.so + rbcamproxy (camera, tools/android/camera-shim), bionic, NDK clang
#   mesa     android/mesa/build.sh aarch64 (turnip, vulkan.freedreno.so) - slow (~15 min cold), skipped when out/ is current
set -u
here=$(cd "$(dirname "$0")" && pwd)
proj=$(cd "$here/.." && pwd)
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
prof=release; only=all
while [ $# -gt 0 ]; do case $1 in
	--debug) prof=debug ;; --only) only=$2; shift ;; --jobs) export CARGO_BUILD_JOBS=$2; shift ;;
	*) echo "usage: $0 [--debug] [--only rust|tests|android|shims|mesa] [--jobs N]" >&2; exit 2 ;; esac; shift; done
pf=(); [ $prof = release ] && pf=(--release)
out=$proj/out/aarch64; mkdir -p "$out/bin" "$out/vendor/lib64/hw" "$out/vendor/bin/hw" "$out/lib" "$out/mesa"
# a target dir of its own: the x86_64 builds/tests of the other workers hold the lock of target/
export CARGO_TARGET_DIR=${RB_AARCH64_TARGET_DIR:-$proj/.work/target-aarch64}
want() { [ $only = all ] || [ $only = "$1" ]; }
fail=0; report=$out/BUILD-REPORT.txt
# one report for all sections: lines of the sections run now replace the older ones of the same section
[ $only = all ] && : >"$report"; touch "$report"
note() { echo "$*" | tee -a "$report"; }
start=$(date +%s); : >"$TMPDIR/.bstart"
sect() { grep -v -E "^(OK  |FAIL) +$1 " "$report" >"$report.n" 2>/dev/null; mv "$report.n" "$report"; }

if want rust; then
	sect rust
	# stale binaries from an older (or partly failed) build must not count: remove the cargo outputs first
	rm -f "$CARGO_TARGET_DIR"/aarch64-unknown-linux-musl/$prof/{rbinit,rbsmtrace,rblogd,rbnetcheck,rbnative,rbtest,rbservicemanager,rbserver,rbinstalld,rbpm-install,rbtrace,rbtap-sm,rbgralloc-hal,rbaudio-hal,rbam,rbandroid,rbprops,rbwl-inject,rbwayland-probe} "$CARGO_TARGET_DIR"/aarch64-unknown-linux-musl/$prof/examples/rbgralloc-sm
	rm -f "$out"/bin/*
	T=aarch64-unknown-linux-musl
	# linker: the host's clang as the driver (it only needs --target; there is no aarch64 gcc here) + the toolchain's own lld
	# (rustc's default `cc` driver is the x86_64 GNU ld, which does not know --fix-cortex-a53-843419).
	gccld=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=clang
	export RUSTFLAGS="-C link-arg=--target=aarch64-unknown-linux-musl -C link-arg=-fuse-ld=lld -C link-arg=-B$gccld -C link-arg=-Wno-unused-command-line-argument"
	# panic=abort + lto thin come from the workspace [profile.release]. musl's malloc is slow under threads: see docs/INTEGRATION.md 2.
	pkgs=(rbprops rbinit rbsm rbserver rbinstalld rbsvc-pm rbtap rbshell rbaudio rbgralloc rbwayland)
	mkdir -p "$out/logs"
	for p in "${pkgs[@]}"; do
		echo "== cargo build $p ($T $prof)"
		# full log kept (a failure is judged by the binaries below, and the workers edit the tree while we build: re-run when a crate of someone else is mid-edit)
		(cd "$proj" && cargo build "${pf[@]}" --target $T -p $p --bins) >"$out/logs/$p.log" 2>&1 || { echo "   FAILED: $(grep -m3 -E '^error' -A3 "$out/logs/$p.log" | tr '\n' ' ' | cut -c1-300)"; }
	done
	echo "== example: rbgralloc-sm (rbsm + the gralloc VINTF declarations)"
	(cd "$proj" && cargo build "${pf[@]}" --target $T -p rbgralloc --example rbgralloc-sm) >"$out/logs/rbgralloc-sm.log" 2>&1 || echo "   FAILED: see $out/logs/rbgralloc-sm.log"
	d=$CARGO_TARGET_DIR/$T/$prof
	for b in rbinit rbsmtrace rblogd rbnetcheck rbnative rbtest rbservicemanager rbserver rbinstalld rbpm-install rbtrace rbtap-sm \
		rbgralloc-hal rbaudio-hal rbam rbandroid rbprops rbwl-inject rbwayland-probe; do
		if [ -f "$d/$b" ]; then install -m 755 "$d/$b" "$out/bin/$b"; note "OK   rust    $b"; else note "FAIL rust    $b (not produced)"; fail=1; fi
	done
	for e in rbgralloc-sm; do
		if [ -f "$d/examples/$e" ]; then install -m 755 "$d/examples/$e" "$out/bin/$e"; note "OK   rust    example $e"; else note "FAIL rust    example $e"; fail=1; fi
	done
fi

if want tests; then
	sect test
	T=aarch64-unknown-linux-musl
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=clang
	gccld=$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld
	export RUSTFLAGS="-C link-arg=--target=aarch64-unknown-linux-musl -C link-arg=-fuse-ld=lld -C link-arg=-B$gccld -C link-arg=-Wno-unused-command-line-argument"
	mkdir -p "$out/tests"; rm -f "$out/tests/"*
	exes=$(cd "$proj" && cargo test "${pf[@]}" --no-run --target $T -p rbbinder -p rbsm --message-format=json 2>"$TMPDIR/t.err" | python3 -I -c "
import sys,json
for l in sys.stdin:
    try: m=json.loads(l)
    except Exception: continue
    if m.get('reason')=='compiler-artifact' and m.get('profile',{}).get('test') and m.get('executable'): print(m['target']['name'], m['executable'])
")
	if [ -z "$exes" ]; then note "FAIL test    rbbinder/rbsm test executables: $(grep -m2 '^error' "$TMPDIR/t.err" | tr '\n' ' ')"; fail=1
	else echo "$exes" | while read -r n f; do case $n in rbbinder|rbsm|rbservicemanager) n=$n-unit ;; esac; install -m 755 "$f" "$out/tests/$n"; done
		for f in "$out/tests/"*; do note "OK   test    $(basename "$f")"; done; fi
fi

if want shims; then
	sect shim
	for s in ashmem native-shim camera-shim; do
		if "$here/android/$s/build.sh" aarch64 "$out/lib/.shimtmp" >/dev/null 2>"$TMPDIR/shim.err"; then :; else note "FAIL shim $s: $(tail -1 "$TMPDIR/shim.err")"; fail=1; fi
	done
	for f in "$out/lib/.shimtmp/aarch64/"*; do [ -f "$f" ] && install -m 755 "$f" "$out/lib/$(basename "$f")" && note "OK   shim    $(basename "$f")"; done
	rm -rf "$out/lib/.shimtmp"
fi

if want android; then
	sect bionic
	# bionic: the NDK clang links them; the rust-std of aarch64-linux-android is installed
	if "$here/android/gralloc/build-mapper.sh" aarch64 "$out/.mapper" >/dev/null 2>"$TMPDIR/m.err"; then
		install -m 644 "$out/.mapper/aarch64/mapper.rubisco.so" "$out/vendor/lib64/hw/mapper.rubisco.so"; note "OK   bionic  mapper.rubisco.so"; rm -rf "$out/.mapper"
	else note "FAIL bionic  mapper.rubisco.so: $(tail -2 "$TMPDIR/m.err")"; fail=1; fi
	if "$here/android/gralloc/build-hal.sh" "$out/.hal" >/dev/null 2>"$TMPDIR/h.err"; then
		install -m 755 "$out/.hal/aarch64/rbgralloc-hal" "$out/vendor/bin/hw/rbgralloc-hal"; note "OK   bionic  rbgralloc-hal (vendor/bin/hw)"; rm -rf "$out/.hal"
	else note "FAIL bionic  rbgralloc-hal: $(tail -2 "$TMPDIR/h.err")"; fail=1; fi
	ndk=${ANDROID_NDK_HOME:-$(ls -d "$HOME"/Android/Sdk/ndk/*/ | sort -V | tail -1)}; ndk=${ndk%/}
	if (cd "$proj" && CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android31-clang \
		cargo build "${pf[@]}" --target aarch64-linux-android -p rbaudio --bin rbaudio-hal >"$TMPDIR/a.err" 2>&1); then
		install -m 755 "$CARGO_TARGET_DIR/aarch64-linux-android/$prof/rbaudio-hal" "$out/vendor/bin/hw/rbaudio-hal"; note "OK   bionic  rbaudio-hal (vendor/bin/hw)"
	else note "FAIL bionic  rbaudio-hal: $(grep -E '^error' -A3 "$TMPDIR/a.err" | head -8 | tr '\n' ' ')"; fail=1; fi
fi

if want mesa; then
	sect mesa
	if [ -f "$proj/android/mesa/out/aarch64/vendor/lib64/hw/vulkan.freedreno.so" ] && [ "${RB_MESA_REBUILD:-0}" != 1 ]; then
		note "OK   mesa    vulkan.freedreno.so (existing android/mesa/out/aarch64; RB_MESA_REBUILD=1 to rebuild)"
	elif "$proj/android/mesa/build.sh" aarch64 >"$out/mesa/build.log" 2>&1; then note "OK   mesa    vulkan.freedreno.so (rebuilt)"
	else note "FAIL mesa    see $out/mesa/build.log"; fail=1; fi
	mkdir -p "$out/mesa/vendor/lib64/hw"; cp -f "$proj/android/mesa/out/aarch64/vendor/lib64/hw/vulkan.freedreno.so" "$out/mesa/vendor/lib64/hw/" 2>/dev/null
	cp -f "$proj/android/mesa/out/aarch64/vendor.props" "$out/mesa/" 2>/dev/null
fi

# manifest: what is in out/aarch64
(cd "$out" && find bin lib vendor mesa -type f ! -name '*.log' | sort | while read -r f; do
	printf '%10d  %s  %s  %s\n' "$(stat -c %s "$f")" "$(sha256sum "$f" | cut -c1-16)" "$f" "$(file -b "$f" | cut -d, -f1-2,5- | cut -c1-90)"; done) >"$out/MANIFEST.txt"
echo; cat "$report"; echo "manifest: $out/MANIFEST.txt"
exit $fail
