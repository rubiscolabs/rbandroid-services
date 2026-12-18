#!/usr/bin/env bash
# Stages what the OS image needs of our Android stack into rbandroid-ng/out/rootfs (the Containerfile COPYs it to /), from the build products of
# rbandroid-services (a sibling checkout, RBANDROID_SERVICES=...). Rootless, no network. build-oneplus6t.sh / publish.sh run it (patch 0004).
#
#   rbandroid-ng/build.sh [--restage]
#
# needs in rbandroid-services:  tools/build-aarch64.sh (out/aarch64)  and  tools/android/extract-arm64.sh (android/rootfs-arm64)
# /usr/lib/rbandroid-ng/{bin,lib,mesa,meta,rootfs}   +  /usr/bin/rbandroid-ng (rbam)   (the Python `rbandroid` stays until the switch, see below)
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
svc="${RBANDROID_SERVICES:-$(cd "$here/../../rbandroid-services" 2>/dev/null && pwd)}"
[[ -d "$svc/out/aarch64/bin" ]] || { echo "rbandroid-ng: no $svc/out/aarch64 (run rbandroid-services/tools/build-aarch64.sh)" >&2; exit 1; }
[[ -d "$svc/android/rootfs-arm64/rootdir" ]] || { echo "rbandroid-ng: no $svc/android/rootfs-arm64 (run rbandroid-services/tools/android/extract-arm64.sh)" >&2; exit 1; }
out="$here/out/rootfs"
stamp="$(stat -c %Y "$svc/out/aarch64/MANIFEST.txt" "$svc/android/rootfs-arm64/.manifest.tsv" | tr '\n' -)"
if [[ "${1:-}" != --restage && "$(cat "$here/out/.stamp" 2>/dev/null)" == "$stamp" ]]; then echo "rbandroid-ng: up to date"; exit 0; fi
rm -rf "$here/out"; mkdir -p "$out/usr/lib/rbandroid-ng"/{bin,lib,mesa,meta} "$out/usr/bin"
L="$out/usr/lib/rbandroid-ng"
for b in rbnative rbinit rbserver rbinstalld rbpm-install rbtest rbgralloc-hal rblogd; do install -m 755 "$svc/out/aarch64/bin/$b" "$L/bin/$b"; done
install -m 755 "$svc/out/aarch64/bin/rbgralloc-sm" "$L/bin/rbservicemanager"        # rbsm + the gralloc VINTF declarations
install -m 755 "$here/bin/rbandroid-sandbox" "$L/bin/rbandroid-sandbox"
install -m 755 "$svc/out/aarch64/bin/rbam" "$out/usr/bin/rbandroid-ng"
install -m 755 "$svc/out/aarch64/lib/libashmem_memfd.so" "$svc/out/aarch64/lib/libnative_shim.so" "$L/lib/"
install -m 755 "$svc/out/aarch64/vendor/lib64/hw/mapper.rubisco.so" "$L/lib/mapper.rubisco.so"
mkdir -p "$L/mesa/vendor/lib64/hw"; install -m 755 "$svc/out/aarch64/mesa/vendor/lib64/hw/vulkan.freedreno.so" "$L/mesa/vendor/lib64/hw/"
install -m 644 "$svc/android/rootfs-meta-arm64/classpaths.env" "$L/meta/classpaths.env"
# the allowlisted Android tree (rbandroid-services/tools/android/slim-list.py): ~0.75 GB
python3 -I "$svc/tools/android/slim-list.py" --rootfs "$svc/android/rootfs-arm64" --out "$here/out/slim.list" | tail -2
python3 -I - "$here/out/slim.list" "$svc/android/rootfs-arm64" >"$here/out/slim.rel" <<'PY'
import os, sys
lst, rfs = sys.argv[1:3]
tops = ('system', 'system_ext', 'product', 'vendor', 'apex', 'system_dlkm')
for l in open(lst):
    p = l.split('\t')[0]
    r = p.lstrip('/') if p.lstrip('/').split('/')[0] in tops else 'rootdir' + p
    if os.path.lexists(os.path.join(rfs, r)):
        print(r)
PY
mkdir -p "$L/rootfs"
tar -C "$svc/android/rootfs-arm64" --no-recursion -T "$here/out/slim.rel" -cf - | tar -C "$L/rootfs" -xf - --no-same-owner
chmod -R u+rwX,go+rX "$L/rootfs"
echo "$stamp" >"$here/out/.stamp"
du -sh "$L" | sed 's/^/rbandroid-ng staged: /'
