#!/usr/bin/env bash
# Applies the integration to a rubisco-os checkout. DRY RUN by default: prints what would be copied and runs `patch --dry-run`; nothing is written until
# you pass --apply. Review order: patches/*.patch, then rubisco-os/ (new files), then this script. This script never runs git and never commits.
#
#   integration/apply.sh [--apply] [--skip-patch N]... [RUBISCO_OS_DIR]      (default ../rubisco-os)
#
#   patches/0001  rbimage/Containerfile.oneplus6t   COPY rbandroid-ng/out/rootfs, passt + zstd, SELinux module (Waydroid stays untouched)
#   patches/0002  rbimage/kernel/config/common.config   CONFIG_USERFAULTFD=y, CONFIG_ANON_VMA_NAME=y   (needs a kernel rebuild + reboot to matter)
#   patches/0003  rbimage/oneplus6t/files/usr/bin/rbdev  RBDEV_ANDROID_CLI / RBDEV_ANDROID_SHELL (rbdev's `android` works with our stack)
#   patches/0004  rbimage/build-oneplus6t.sh, rbimage/oneplus6t/publish.sh   run rbandroid-ng/build.sh
#   rubisco-os/   NEW files only: rbandroid-ng/{build.sh,bin/rbandroid-sandbox}, the user unit, the D-Bus activation entry, the SELinux .cil, limits.d
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
apply=0; skip=(); dst=
while [ $# -gt 0 ]; do case $1 in --apply) apply=1 ;; --skip-patch) skip+=("$2"); shift ;; *) dst=$1 ;; esac; shift; done
dst=${dst:-$(cd "$here/../../rubisco-os" && pwd)}
[ -f "$dst/rbimage/Containerfile.oneplus6t" ] || { echo "apply: $dst is not a rubisco-os checkout" >&2; exit 1; }
echo "target: $dst   ($([ $apply = 1 ] && echo APPLYING || echo 'dry run: pass --apply to write'))"
rc=0
echo "== new files"
(cd "$here/rubisco-os" && find . -type f | sort) | while read -r f; do
	f=${f#./}
	if [ -e "$dst/$f" ] && ! cmp -s "$here/rubisco-os/$f" "$dst/$f"; then echo "  CONFLICT (exists, differs): $f"; rc=1
	elif [ -e "$dst/$f" ]; then echo "  same:   $f"
	else echo "  new:    $f"; if [ $apply = 1 ]; then mkdir -p "$dst/$(dirname "$f")"; cp -p "$here/rubisco-os/$f" "$dst/$f"; fi; fi
done
echo "== patches"
for p in "$here"/patches/*.patch; do
	n=$(basename "$p" | cut -c1-4)
	[[ " ${skip[*]:-} " == *" $n "* ]] && { echo "  skipped $n"; continue; }
	if (cd "$dst" && patch -p1 -N --dry-run -s <"$p" >/dev/null 2>&1); then
		echo "  applies: $(basename "$p")"; [ $apply = 1 ] && (cd "$dst" && patch -p1 -N -s <"$p")
	elif (cd "$dst" && patch -p1 -R --dry-run -s <"$p" >/dev/null 2>&1); then echo "  already applied: $(basename "$p")"
	else echo "  DOES NOT APPLY: $(basename "$p") (the file changed: re-diff by hand)"; rc=1; fi
done
[ $apply = 1 ] && chmod +x "$dst/rbandroid-ng/build.sh" "$dst/rbandroid-ng/bin/rbandroid-sandbox" 2>/dev/null || true
echo "done (status $rc). Commit it yourself."
exit $rc
