# Sourced by tools/phone/*.sh. Nothing here runs anything on the phone by itself.
#
# These scripts are for the USER to run (docs/INTEGRATION.md 4): they ssh to the phone as the desktop user, work under ~/rbandroid-ng (the user's own
# home: no usr-overlay, no system file, no reboot, no root), never touch Waydroid or the user's Android apps, and look at app UI only through
# rbdev test windows (rubisco-os/AGENTS.md), never the real screen.
PHONE="${PHONE:-10.10.20.43}"                 # PHONE=172.16.42.1 over the USB cable
PUSER="${PUSER:-rubisco}"
here_phone=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
proj=$(cd "$here_phone/../.." && pwd)
export TMPDIR="${TMPDIR_RB:-$proj/.work/tmp}"; mkdir -p "$TMPDIR"
OUT="$proj/out/aarch64"
# rubisco-os is READ-ONLY for us; we only call its rbdev wrapper (which keeps the phone's rbdev current)
RUBISCO_OS="${RUBISCO_OS:-$(cd "$proj/../rubisco-os" 2>/dev/null && pwd)}"
RBDEV="${RBDEV:-$RUBISCO_OS/rbimage/oneplus6t/rbdev.sh}"
BASE='~/rbandroid-ng'                          # on the phone: bin/ lib/ mesa/ tests/ rootfs/ data/ run/ logs/
CTL="${XDG_RUNTIME_DIR:-$TMPDIR}/rbandroid-ng-ssh-%C"
SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=10 -o ControlMaster=auto -o "ControlPath=$CTL" -o ControlPersist=300)

phone() { ssh "${SSH_OPTS[@]}" "$PUSER@$PHONE" "$@"; }            # phone CMD...   (CMD is a remote shell command line)
phone_n() { ssh -n "${SSH_OPTS[@]}" "$PUSER@$PHONE" "$@"; }       # same, stdin closed
die() { echo "phone: $*" >&2; exit 1; }
say() { echo "==> $*"; }
need_out() { [ -x "$OUT/bin/rbserver" ] || die "no $OUT/bin/rbserver: run tools/build-aarch64.sh first"; }

# Android must not be disturbed: refuse to run while the user's Waydroid has a running Android session, unless FORCE=1 (a second Android needs ~700 MB
# more RAM on a 5.5 GB phone and shares the GPU; and `rbdev android` refuses while the user has an Android app open anyway).
waydroid_guard() {
	local st
	st=$(phone_n 'waydroid status 2>/dev/null | sed -n "s/^Session:[[:space:]]*//p"' 2>/dev/null || true)
	if [ "$st" = RUNNING ] && [ "${FORCE:-0}" != 1 ]; then
		die "Waydroid's Android session is RUNNING (the user may have apps open there). Stop it yourself (rbandroid stop) or re-run with FORCE=1 to go on next to it (memory!)."
	fi
}
