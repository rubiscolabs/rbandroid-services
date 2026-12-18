#!/bin/bash
# Puts our Android stack on the phone NEXT TO Waydroid (nothing of Waydroid's is touched, nothing system-wide is written): everything goes
# under ~/rbandroid-ng of the desktop user. Not run by the agent that wrote it: the USER runs it.
#
#   tools/phone/deploy.sh [--no-rootfs] [--rootfs-only] [--slim-list FILE] [--apk FILE]...
#
# needs on the laptop: tools/build-aarch64.sh done (out/aarch64), tools/android/extract-arm64.sh done (android/rootfs-arm64; the licence step is yours)
# on the phone: ssh as rubisco, zstd, ~1.6 GB free in $HOME (rootfs ~0.8 GB + binaries + Mesa + Android's /data later).
# Re-running only sends what changed (binaries by checksum; the rootfs tree through rsync when the phone has it, else tar over ssh, only if absent).
set -euo pipefail
. "$(dirname "$0")/_common.sh"
rootfs=1; only_rootfs=0; slim=; apks=()
while [ $# -gt 0 ]; do case $1 in
	--no-rootfs) rootfs=0 ;; --rootfs-only) only_rootfs=1 ;; --slim-list) slim=$2; shift ;; --apk) apks+=("$(realpath "$2")"); shift ;;
	*) die "usage: deploy.sh [--no-rootfs|--rootfs-only] [--slim-list FILE] [--apk FILE]" ;; esac; shift; done
need_out
phone_n true || die "cannot ssh $PUSER@$PHONE"
phone_n 'mkdir -p ~/rbandroid-ng/{bin,lib,mesa,tests,rootfs,meta,apks,data,logs}'
waydroid_guard

if [ $only_rootfs = 0 ]; then
	say "binaries -> ~/rbandroid-ng/bin, lib"
	stage=$(mktemp -d -p "$TMPDIR"); trap 'rm -rf "$stage"' EXIT
	mkdir -p "$stage/bin" "$stage/lib" "$stage/mesa/vendor/lib64/hw" "$stage/meta"
	for b in rbnative rbinit rbserver rbinstalld rbpm-install rbtest rbgralloc-hal rbam rblogd rbsmtrace rbnetcheck rbtrace; do
		[ -f "$OUT/bin/$b" ] && install -m 755 "$OUT/bin/$b" "$stage/bin/$b" || echo "   (no $b in out/aarch64/bin: skipped)"
	done
	# the service manager of the sandbox is rbsm + the gralloc VINTF declarations (the example `rbgralloc-sm`), run as /rbs/rbservicemanager
	install -m 755 "$OUT/bin/rbgralloc-sm" "$stage/bin/rbservicemanager"
	# the real `rbandroid` (Rust, the one the image ships as /usr/bin/rbandroid); the old stage-9-log stand-in stays as rbandroid-dev
	install -m 755 "$OUT/bin/rbandroid" "$stage/bin/rbandroid"
	install -m 755 "$proj/tools/phone/rbandroid-dev" "$stage/bin/rbandroid-dev"
	# the sandbox script is rubisco-os's (rbandroid-ng/bin/rbandroid-sandbox): the image ships it, this is the dev copy
	install -m 755 "${RUBISCO_OS:?}/rbandroid-ng/bin/rbandroid-sandbox" "$stage/bin/rbandroid-sandbox"
	install -m 755 "$OUT/lib/libashmem_memfd.so" "$OUT/lib/libnative_shim.so" "$stage/lib/"
	install -m 755 "$OUT/vendor/lib64/hw/mapper.rubisco.so" "$stage/lib/mapper.rubisco.so"
	install -m 755 "$OUT/mesa/vendor/lib64/hw/vulkan.freedreno.so" "$stage/mesa/vendor/lib64/hw/"
	install -m 644 "$proj/android/rootfs-meta-arm64/classpaths.env" "$stage/meta/classpaths.env" 2>/dev/null || echo "   (no android/rootfs-meta-arm64/classpaths.env yet: run tools/android/extract-arm64.sh)"
	(cd "$stage" && sha256sum $(find bin lib mesa meta -type f | sort)) > "$stage/SHA256SUMS"
	have=$(phone_n 'cd ~/rbandroid-ng && cat SHA256SUMS 2>/dev/null' || true)
	if [ "$have" = "$(cat "$stage/SHA256SUMS")" ]; then say "binaries unchanged"; else
		tar -C "$stage" -cf - . | phone 'tar -C ~/rbandroid-ng -xf - --no-same-owner && chmod 755 ~/rbandroid-ng/bin/*'
		say "binaries sent ($(wc -l < "$stage/SHA256SUMS") files)"; fi
	for a in "${apks[@]}" "$proj/android/apks/F-Droid.apk"; do
		[ -f "$a" ] && phone "cat > ~/rbandroid-ng/apks/$(basename "$a")" < "$a"
	done
	say "test binaries (binder driver tests) -> ~/rbandroid-ng/tests"
	tar -C "$OUT/tests" -cf - . | phone 'tar -C ~/rbandroid-ng/tests -xf - --no-same-owner'
	phone "cat > ~/rbandroid-ng/binderfs-run.sh && chmod 755 ~/rbandroid-ng/binderfs-run.sh" < "$proj/tools/binderfs-run.sh"
fi

if [ $rootfs = 1 ]; then
	rfs=$proj/android/rootfs-arm64
	[ -d "$rfs/rootdir" ] || die "no $rfs: run tools/android/extract-arm64.sh first (the SDK's arm64 licence is yours to accept; see its header)"
	list=${slim:-$proj/.work/slim-arm64.list}
	[ -n "$slim" ] || python3 -I "$proj/tools/android/slim-list.py" --rootfs "$rfs" --out "$list" | tail -3
	# device path -> path inside rootfs/ (extract.py's layout): /system /system_ext /product /vendor /apex /system_dlkm are directories of their own,
	# everything else (root skeleton, symlinks, init.environ.rc) lives in rootdir/
	rel=$(mktemp -p "$TMPDIR")
	python3 -I - "$list" "$rfs" >"$rel" <<'PY'
import os, sys
lst, rfs = sys.argv[1:3]
tops = ('system', 'system_ext', 'product', 'vendor', 'apex', 'system_dlkm')
for l in open(lst):
    p = l.split('\t')[0]
    t = p.lstrip('/').split('/')[0]
    r = p.lstrip('/') if t in tops else 'rootdir' + p
    if os.path.lexists(os.path.join(rfs, r)):
        print(r)
PY
	n=$(wc -l < "$rel")
	have=$(phone_n 'cat ~/rbandroid-ng/rootfs/.deployed 2>/dev/null' || true)
	want="$(stat -c %Y "$rfs/.manifest.tsv")-$n"
	if [ "$have" = "$want" ]; then say "rootfs unchanged ($n paths)"; else
		say "rootfs ($n paths, ~$(( $(awk -F'\t' '{s+=$3} END{print s}' "$list") / 1048576 )) MB) -> ~/rbandroid-ng/rootfs (zstd over ssh)"
		phone_n 'rm -rf ~/rbandroid-ng/rootfs.new && mkdir -p ~/rbandroid-ng/rootfs.new'
		tar -C "$rfs" --no-recursion -T "$rel" -cf - | zstd -3 -T4 -q | phone 'zstd -dq | tar -C ~/rbandroid-ng/rootfs.new -xf - --no-same-owner'
		phone_n "chmod -R u+rwX ~/rbandroid-ng/rootfs ~/rbandroid-ng/rootfs.new 2>/dev/null; rm -rf ~/rbandroid-ng/rootfs && mv ~/rbandroid-ng/rootfs.new ~/rbandroid-ng/rootfs && echo '$want' > ~/rbandroid-ng/rootfs/.deployed"
	fi
	rm -f "$rel"
fi
say "deployed. Next: tools/phone/preflight.sh, tools/phone/binder-selftest.sh, then tools/phone/start.sh"
