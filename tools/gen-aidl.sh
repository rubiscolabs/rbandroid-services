#!/bin/sh
# Regenerates crates/rbifaces/src/gen from the AIDL sources of the Android 16 QPR2 checkout (android/src).
#
#   tools/gen-aidl.sh            regenerate ATOMICALLY: generate into crates/rbifaces/.gen-staging, check that the result
#                                compiles (an out-of-workspace copy of rbifaces, target/gen-check), then swap the directories
#                                with one renameat2(RENAME_EXCHANGE): concurrent builds see the old or the new tree, never half
#   tools/gen-aidl.sh --no-validate   the same without the compile check (faster; for experiments)
#   tools/gen-aidl.sh --check    fail if the generated tree is out of date (writes nothing)
#   tools/gen-aidl.sh --report   print which unmapped types block how many methods (most blocking first)
#
# Interfaces are listed in crates/rbifaces/targets.txt; types are mapped in crates/rbifaces/map.cfg.
# A target missing from the checkout is skipped with a note. See docs/AIDL.md.
set -e
root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/android/src"
mode=gen
validate=1
case "${1:-}" in
	--check) mode=check ;;
	--report) mode=report ;;
	--no-validate) validate=0 ;;
	"") ;;
	*) echo "usage: $0 [--check|--report|--no-validate]" >&2; exit 2 ;;
esac

# the source roots (directories the package paths start at), in priority order; absent ones are skipped
roots=""
for d in \
	frameworks_native/libs/binder/aidl \
	frameworks_native/libs/gui/aidl \
	frameworks_native/libs/gui \
	frameworks_native/libs/input \
	frameworks_native/libs/permission/aidl \
	frameworks_native/services/inputflinger/aidl \
	frameworks_base/core/java \
	frameworks_base/apex/jobscheduler/framework/java \
	frameworks_base/apex/blobstore/framework/java \
	frameworks_base/libs/WindowManager/Shell/src \
	frameworks_base/services/core/java \
	frameworks_base/services/usage/java \
	frameworks_base/services/autofill/java ; do
	if [ -d "$src/$d" ]; then
		roots="$roots $src/$d"
	else
		echo "gen-aidl: note: $d is not in the checkout, skipped" >&2
	fi
done
[ -n "$roots" ] || { echo "gen-aidl: no AIDL source roots under $src" >&2; exit 1; }

cd "$root"
# the compiler is built with the host toolchain; the repository's cargo runner (a VM) is not wanted for it
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER:-env}
cargo build -q -p rbaidl --bin rbaidlc
bin="${CARGO_TARGET_DIR:-$root/target}/debug/rbaidlc"

common="--root $roots --config crates/rbifaces/map.cfg --only-file crates/rbifaces/targets.txt"
gen=crates/rbifaces/src/gen
stage=crates/rbifaces/.gen-staging

case "$mode" in
	report) exec "$bin" $common --report ;;
	check)
		rm -rf "$stage"
		"$bin" $common --out "$stage" >/dev/null 2>&1
		if diff -r -q "$stage" "$gen" >/dev/null; then echo "gen-aidl: $gen is up to date"; rm -rf "$stage"; exit 0; fi
		diff -r -q "$stage" "$gen" | head -20 >&2
		rm -rf "$stage"
		echo "gen-aidl: $gen is out of date" >&2
		exit 1 ;;
esac

rm -rf "$stage"
"$bin" $common --out "$stage"

if [ "$validate" = 1 ]; then
	# an out-of-workspace copy of rbifaces whose gen/ is the staging directory
	chk="$root/target/gen-check"
	rm -rf "$chk/src"
	mkdir -p "$chk/src"
	for f in "$root"/crates/rbifaces/src/*; do
		[ "$(basename "$f")" = gen ] || cp -r "$f" "$chk/src/"
	done
	ln -s "$root/$stage" "$chk/src/gen"
	{
		echo '[package]'
		echo 'name = "rbifaces-check"'
		echo 'version = "0.0.0"'
		echo 'edition = "2024"'
		echo
		sed -n '/^\[dependencies\]/,$p' crates/rbifaces/Cargo.toml | sed "s|path = \"\\.\\./|path = \"$root/crates/|"
		printf '\n[workspace]\n'
	} > "$chk/Cargo.toml"
	echo "gen-aidl: checking that the generated code compiles..." >&2
	if ! (cd "$chk" && CARGO_TARGET_DIR="$root/target/gen-check-target" cargo check --offline -q 2>"$chk/errors.txt"); then
		grep -E "^error" -A8 "$chk/errors.txt" | head -80 >&2
		echo "gen-aidl: the generated code does NOT compile; $gen is untouched (staging kept in $stage)" >&2
		exit 1
	fi
fi

if [ -d "$gen" ]; then
	# atomic exchange of the two directories, then the old tree goes away
	python3 - "$gen" "$stage" <<'PY'
import ctypes, os, sys
libc = ctypes.CDLL(None, use_errno=True)
AT_FDCWD = -100
RENAME_EXCHANGE = 2
a, b = sys.argv[1].encode(), sys.argv[2].encode()
# renameat2 is a libc function since glibc 2.28
r = libc.renameat2(AT_FDCWD, a, AT_FDCWD, b, RENAME_EXCHANGE)
if r != 0:
    e = ctypes.get_errno()
    sys.exit("renameat2(RENAME_EXCHANGE) failed: " + os.strerror(e))
PY
	rm -rf "$stage"
else
	mv "$stage" "$gen"
fi
echo "gen-aidl: $gen regenerated" >&2
