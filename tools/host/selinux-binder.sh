#!/bin/bash
# One-time, reversible host step: let your normal (unconfined) user processes act as a binder
# context manager, so rbservicemanager and the rest of rbandroid-services can run on THIS
# machine (private binderfs in a user namespace) instead of inside the test VM.
#
# Why: SELinux denies `binder set_context_mgr` (EACCES) to unconfined_t on Fedora. Nothing else is
# changed. The module is only this one rule:
#
#     allow DOMAIN self:binder { set_context_mgr call transfer impersonate };
#
# DOMAIN defaults to unconfined_t (what `id -Z` shows for your login session). Binder only exists
# here through binderfs instances you mount yourself in a user namespace, so this does not expose
# anything on the host (there is no /dev/binder).
#
#   sudo tools/host/selinux-binder.sh install     # build + install the module
#   sudo tools/host/selinux-binder.sh uninstall   # remove it again
#        tools/host/selinux-binder.sh status      # is it installed? (no root needed)
#        tools/host/selinux-binder.sh verify      # try it with a private binderfs (no root needed)
#   DOMAIN=other_t sudo -E tools/host/selinux-binder.sh install   # if `id -Z` shows another domain
set -euo pipefail

MOD=rubisco_binder
DOMAIN="${DOMAIN:-unconfined_t}"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"

need_root() { [ "$(id -u)" = 0 ] || { echo "run this one with sudo" >&2; exit 1; }; }

case "${1:-}" in
install)
	need_root
	for t in checkmodule semodule_package semodule; do
		command -v "$t" >/dev/null || { echo "missing $t (dnf install policycoreutils checkpolicy)" >&2; exit 1; }
	done
	work="$(mktemp -d -p "${TMPDIR:-$root/.work/tmp}")"; trap 'rm -rf "$work"' EXIT
	cat >"$work/$MOD.te" <<TE
module $MOD 1.0;

require {
	type $DOMAIN;
	class binder { set_context_mgr call transfer impersonate };
}

allow $DOMAIN self:binder { set_context_mgr call transfer impersonate };
TE
	checkmodule -M -m -o "$work/$MOD.mod" "$work/$MOD.te"
	semodule_package -o "$work/$MOD.pp" -m "$work/$MOD.mod"
	semodule -i "$work/$MOD.pp"
	echo "installed SELinux module $MOD (domain $DOMAIN). Check: tools/host/selinux-binder.sh verify"
	;;
uninstall)
	need_root
	semodule -r "$MOD" && echo "removed $MOD"
	;;
status)
	if semodule -l 2>/dev/null | grep -qx "$MOD"; then echo "$MOD: installed"; else echo "$MOD: not installed (or semodule -l needs root)"; fi
	echo "your domain: $(id -Z)"
	;;
verify)
	sm="$root/target/debug/rbservicemanager"
	[ -x "$sm" ] || { echo "build it first: (cd $root && cargo build -p rbsm)" >&2; exit 1; }
	exec "$root/tools/binderfs-run.sh" sh -c '
		timeout 3 "$0" --device "$RB_BINDERFS/binder" >"$root/.work/tmp/rb-sm-verify.$$" 2>&1; rc=$?
		cat "$root/.work/tmp/rb-sm-verify.$$"; rm -f "$root/.work/tmp/rb-sm-verify.$$"
		# 124 = still running when the timeout hit = it became context manager
		if [ "$rc" = 124 ]; then echo "VERIFY OK: rbservicemanager became the context manager"; exit 0; fi
		echo "VERIFY FAILED (rc=$rc)"; exit 1
	' "$sm"
	;;
*)
	sed -n '2,20p' "$0"; exit 2
	;;
esac
