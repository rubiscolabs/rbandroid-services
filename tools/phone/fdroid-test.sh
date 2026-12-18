#!/bin/bash
# F-Droid on our Android as an rbdev TEST WINDOW (never the real screen: rubisco-os/AGENTS.md). Steps, each reported:
#   1. the sandbox must be up (tools/phone/start.sh); Waydroid's session must not be running (waydroid_guard);
#   2. F-Droid installed through our package installer (rbandroid install), waits for `pm list packages`;
#   3. `rbdev android org.fdroid.fdroid` with RBDEV_ANDROID_CLI = our rbandroid (the stack's window is `waydroid.<pkg>`, so the compositor tags it);
#   4. pictures with `rbdev shot` before and after a tap in the middle, written to .work/phone/shots/; closes the window.
# Only taps are sent (the compositor injects them into that window's own client); typing needs the patched rbdev (integration/patches/0003).
#   tools/phone/fdroid-test.sh [--pkg PKG] [--tap X,Y]...     (X Y in pixels of the shot, default: one tap at the middle of the window)
set -uo pipefail
. "$(dirname "$0")/_common.sh"
pkg=org.fdroid.fdroid; taps=()
while [ $# -gt 0 ]; do case $1 in --pkg) pkg=$2; shift ;; --tap) taps+=("$2"); shift ;; *) die "usage: fdroid-test.sh [--pkg PKG] [--tap X,Y]..." ;; esac; shift; done
[ -x "$RBDEV" ] || die "rbdev.sh not found at $RBDEV (RUBISCO_OS=...)"
shots="$proj/.work/phone/shots"; mkdir -p "$shots"
phone_n true || die "cannot ssh $PUSER@$PHONE"
waydroid_guard
say "1. the sandbox"
phone_n '~/rbandroid-ng/bin/rbandroid status' | grep -q running || die "the sandbox is not running: tools/phone/start.sh"
say "2. install $pkg (F-Droid's APK from ~/rbandroid-ng/apks)"
if ! phone_n "~/rbandroid-ng/bin/rbandroid installed $pkg" >/dev/null; then
	phone_n "~/rbandroid-ng/bin/rbandroid install ~/rbandroid-ng/apks/F-Droid.apk"
fi
phone_n "~/rbandroid-ng/bin/rbandroid installed $pkg" || die "$pkg did not install (tools/phone/logs.sh)"
say "3. rbdev android $pkg  (a TEST window; keeps the user's screen, focus and touches alone)"
"$RBDEV" --help >/dev/null 2>&1 || true            # keeps the phone's copy of rbdev current
owner="${RBDEV_OWNER:-fdroid-test-$$}"
id=$(phone_n "export PATH=\$HOME/rbandroid-ng/bin:\$PATH RBDEV_OWNER=$owner RBDEV_ANDROID_CLI=\$HOME/rbandroid-ng/bin/rbandroid; /var/lib/rubisco-dev/bin/rbdev android $pkg --name ng-$pkg --timeout 240") || die "rbdev android failed (see: $RBDEV log, tools/phone/logs.sh)"
id=$(echo "$id" | tail -1); echo "   session $id"
cleanup() { echo "closing $id"; RBDEV_OWNER=$owner "$RBDEV" close "$id" >/dev/null 2>&1 || true; }
trap cleanup EXIT
sleep 3
RBDEV_OWNER=$owner "$RBDEV" shot "$id" "$shots/fdroid-1-launch.png" || die "no picture"
say "4. taps"
[ ${#taps[@]} -gt 0 ] || taps=("540,1200")
n=2
for t in "${taps[@]}"; do
	RBDEV_OWNER=$owner "$RBDEV" tap "$id" "${t%,*}" "${t#*,}" --no-guard || echo "   tap $t refused"
	sleep 2; RBDEV_OWNER=$owner "$RBDEV" shot "$id" "$shots/fdroid-$n-after-tap.png"; n=$((n+1))
done
say "pictures in $shots (look at them): $(ls "$shots" | tr '\n' ' ')"
