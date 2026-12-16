#!/bin/bash
# Stage the minimum of the Android 16 rootfs that the REAL bionic `getprop`/`setprop` need
# (toolbox, linker64, the runtime APEX, the DT_NEEDED closure) plus the property inputs init reads
# (build.prop files and *_property_contexts) into $1 (default <repo>/target/bionic-stage).
# Needs android/rootfs (docs/ANDROID_ROOTFS.md) and readelf. Does not modify android/rootfs.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../../.." && pwd)
RF=$ROOT/android/rootfs
OUT=${1:-$ROOT/target/bionic-stage}
[ -x "$RF/system/bin/toolbox" ] || { echo "android/rootfs is missing (tools/android/extract.sh)" >&2; exit 1; }
rm -rf "$OUT"; mkdir -p "$OUT"
cp_to() { # device path -> same path in stage, keeping symlinks (-P) and parents
  local p=$1
  [ -e "$RF/$p" ] || [ -L "$RF/$p" ] || return 0
  mkdir -p "$OUT/$(dirname "$p")"
  cp -a "$RF/$p" "$OUT/$p"
}
for p in system/bin/toolbox system/bin/getprop system/bin/setprop system/bin/linker64 system/bin/toybox; do cp_to "$p"; done
# the runtime APEX holds bionic (libc/libm/libdl), the linker and a libc++/libbase copy
mkdir -p "$OUT/apex"
cp -a "$RF/apex/com.android.runtime" "$OUT/apex/"
# /system/lib64 carries symlinks into the runtime APEX for the bionic libs (what the default namespace finds)
for l in libc libm libdl libdl_android; do cp_to system/lib64/$l.so; done
cp_to system/lib64/ld-android.so
# DT_NEEDED closure of toolbox, resolved like the default linker namespace would
declare -A seen
resolve() {
  local lib=$1 d
  for d in apex/com.android.runtime/lib64/bionic apex/com.android.runtime/lib64 system/lib64; do
    [ -e "$RF/$d/$lib" ] && { echo "$d/$lib"; return; }
  done
}
queue=("system/bin/toolbox")
while [ ${#queue[@]} -gt 0 ]; do
  f=${queue[0]}; queue=("${queue[@]:1}")
  for lib in $(readelf -d "$RF/$f" 2>/dev/null | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p'); do
    [ -n "${seen[$lib]:-}" ] && continue
    seen[$lib]=1
    r=$(resolve "$lib")
    if [ -z "$r" ]; then echo "warning: $lib (needed by $f) not found" >&2; continue; fi
    cp_to "$r"
    queue+=("$r")
  done
done
# property inputs
for p in system/build.prop system_ext/etc/build.prop system_dlkm/etc/build.prop vendor/build.prop vendor/default.prop \
         product/etc/build.prop system/etc/selinux/plat_property_contexts \
         system_ext/etc/selinux/system_ext_property_contexts vendor/etc/selinux/vendor_property_contexts \
         product/etc/selinux/product_property_contexts odm/etc/selinux/odm_property_contexts; do
  cp_to "$p"
done
# mount points the test uses
mkdir -p "$OUT/dev" "$OUT/proc" "$OUT/data/property" "$OUT/tmp"
chmod -R u+rwX "$OUT"
echo "staged $(du -sh "$OUT" | cut -f1) in $OUT"
