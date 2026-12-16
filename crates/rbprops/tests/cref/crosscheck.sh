#!/bin/bash
# Cross-check rbprops against the REAL AOSP code (android16-qpr2-release) compiled on the host:
#  1. property_info: rbprops' serializer must produce the same bytes as AOSP's libpropertyinfoserializer,
#     and rbprops' lookups must equal AOSP's libpropertyinfoparser (run as root in the VM: it refuses
#     files not owned by root).
#  2. property areas: the same add/update script is run through bionic's SystemProperties (writer) and
#     through rbprops; every file of the two directories must be byte-identical.
#  3. bionic's reader (SystemProperties::Init/Foreach/Get, in the VM as root) reads the directory
#     written by rbprops and must print exactly what it prints for its own directory.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../../.." && pwd)
cd "$ROOT"
"$HERE/build.sh" >/dev/null
cargo build -q -p rbprops
RB=$ROOT/target/debug/rbprops
CP=$ROOT/target/cref/cref_props
CI=$ROOT/target/cref/cref_pi
W=$(mktemp -d "$ROOT/target/cref/work.XXXXXX")
trap 'rm -rf "$W"' EXIT

echo "== property_info: serializer bytes"
"$CI" build "$HERE/contexts.txt" "$W/c.bin" 2>/dev/null
"$RB" info-build "$HERE/contexts.txt" "$W/r.bin" >/dev/null 2>&1
cmp "$W/c.bin" "$W/r.bin"
echo "identical ($(stat -c %s "$W/c.bin") bytes)"

echo "== property_info: lookups through the real parser (VM)"
NAMES=$(grep -v '^#' "$HERE/names.txt" | tr '\n' ' ')
tools/vm/run.sh --add "$W/c.bin:/c.bin" "$CI" lookup /c.bin $NAMES > "$W/l_real.txt"
"$RB" info-lookup "$W/c.bin" $NAMES > "$W/l_rb.txt"
diff "$W/l_real.txt" "$W/l_rb.txt"
echo "identical ($(wc -l < "$W/l_rb.txt") lookups)"

echo "== property areas: byte identity of writers"
# script: many properties over all contexts, long ro values, updates (dirty protocol), unicode
{
  for i in $(seq 1 120); do echo "add ro.build.item$i value-$i"; done
  for i in $(seq 1 40); do echo "add persist.sys.k$i v$i"; done
  echo "add ro.build.fingerprint google/sdk_gphone64_x86_64/emu64xa:16/BP22/1:userdebug/dev-keys"
  echo "add ro.boot.serialno EMULATOR36X1"
  echo "add ro.vendor.long.1 $(head -c 150 /dev/zero | tr '\0' 'L')"
  echo "add ro.vendor.long.2 $(head -c 92 /dev/zero | tr '\0' 'M')"
  echo "add ro.vendor.edge.91 $(head -c 91 /dev/zero | tr '\0' 'E')"
  echo "add ro.config.low_ram false"
  echo "add sys.boot_completed 0"
  echo "add debug.empty "
  echo "add vendor.audio.x 42"
  echo "add net.hostname héllo wörld ☃ with spaces"
  echo "add init.svc.zygote stopped"
  echo "add a b"
  echo "add a.b c"
  echo "add a.b.c.d.e.f.g deep"
  echo "update sys.boot_completed 1"
  echo "update persist.sys.k7 changed-value"
  echo "update persist.sys.k7 x"
  echo "update persist.sys.k7 $(head -c 91 /dev/zero | tr '\0' 'U')"
  echo "update persist.sys.k7 "
  echo "update net.hostname short"
  for i in $(seq 1 30); do echo "update init.svc.zygote r$i"; done
} > "$W/script.txt"
# bionic's writer refuses files not owned by root: run it in the VM, collect with --out-dir
mkdir -p "$W/out"
tools/vm/run.sh --add "$W/c.bin:/out/dc/property_info" --add "$W/script.txt:/script.txt" --out-dir "$W/out" \
  "$CP" write /out/dc /script.txt 2>/dev/null
mv "$W/out/dc" "$W/dc"
# (rbprops creates 0444 files: opening them read-write needs root, so it runs in the VM too)
mkdir -p "$W/out2"
tools/vm/run.sh --add "$HERE/contexts.txt:/contexts.txt" --add "$W/script.txt:/script.txt" --out-dir "$W/out2" \
  "$RB" create --dev /out/dr --contexts /contexts.txt --apply /script.txt >/dev/null
mv "$W/out2/dr" "$W/dr"
n=0
for f in "$W/dc"/*; do
  b=$(basename "$f")
  cmp "$f" "$W/dr/$b" || { echo "DIFFERENT: $b"; exit 1; }
  n=$((n+1))
done
[ "$(ls "$W/dc" | wc -l)" = "$(ls "$W/dr" | wc -l)" ]
echo "identical ($n files)"

echo "== bionic reader on the rbprops directory (VM, root)"
# the guest gets both directories; bionic's own reader dumps them
NAMES2="ro.build.item7 persist.sys.k7 ro.vendor.long.1 net.hostname nonexistent.prop ro.vendor.edge.91"
printf '%s\n' $NAMES2 > "$W/names_in.txt"
tools/vm/run.sh --add "$W/dr:/p/dr" --add "$W/dc:/p/dc" "$CP" dump /p/dr < /dev/null > "$W/d_rb.txt"
tools/vm/run.sh --add "$W/dr:/p/dr" --add "$W/dc:/p/dc" "$CP" dump /p/dc < /dev/null > "$W/d_real.txt"
diff "$W/d_rb.txt" "$W/d_real.txt"
echo "identical ($(wc -l < "$W/d_rb.txt") lines; AREA_SERIAL $(head -1 "$W/d_rb.txt" | cut -f2))"
# and the values the real reader reports are what rbprops' own reader reports
"$RB" list --dev "$W/dr" > "$W/l_rb2.txt"
sed -n '2,$p' "$W/d_real.txt" | cut -f1,3 | sort > "$W/a.txt"
sed 's/^\[\(.*\)\]: \[\(.*\)\]$/\1\t\2/' "$W/l_rb2.txt" | sort > "$W/b.txt"
diff "$W/a.txt" "$W/b.txt"
echo "rbprops reader agrees with bionic's ($(wc -l < "$W/a.txt") properties)"
echo "CROSSCHECK OK"
