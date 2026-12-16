#!/bin/sh
# rbvm: run an x86_64 Linux ELF as root in a throw-away rootless KVM VM.
# Usage and options: `run.sh --help`, docs/VM.md.  Usable as a cargo target runner.
set -e
here=$(dirname "$(readlink -f "$0")")
# nothing in /tmp (RAM): temp files of this rig live under .work/tmp of the project
export TMPDIR="${TMPDIR_RB:-$here/../../.work/tmp}"; mkdir -p "$TMPDIR"; TMPDIR=$(cd "$TMPDIR" && pwd); export TMPDIR
init="$here/guest-init/target/release/rbvm-init"

stale() {
	[ ! -x "$init" ] || [ "$here/guest-init/src/main.rs" -nt "$init" ] || [ "$here/guest-init/Cargo.toml" -nt "$init" ]
}

if stale; then
	mkdir -p "$here/.cache"
	(
		flock 9
		if stale; then
			echo "rbvm: building guest init (first use)..." >&2
			log=$(env -u CARGO_BUILD_TARGET -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS -u CARGO_TARGET_DIR \
				cargo build --release --offline --manifest-path "$here/guest-init/Cargo.toml" 2>&1) || {
				printf '%s\n' "$log" >&2
				echo "rbvm: building guest-init failed" >&2
				exit 125
			}
		fi
	) 9>"$here/.cache/build.lock" || exit 125
fi

exec python3 "$here/run.py" --init "$init" "$@"
