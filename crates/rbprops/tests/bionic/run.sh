#!/bin/bash
# Run the real-bionic validation (tests/bionic_vm.rs) in the VM rig:
#   1. stage the needed part of android/rootfs into target/bionic-stage (7 MB),
#   2. cargo test, with the stage added to the guest at /stage (RBVM_ADD, see docs/VM.md).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../../.." && pwd)
"$HERE/stage.sh" "$ROOT/target/bionic-stage"
cd "$ROOT"
RBVM_ADD="$ROOT/target/bionic-stage:/stage" RBVM_MEM=${RBVM_MEM:-3072} \
  cargo test -p rbprops --test bionic_vm -- --ignored --nocapture "$@"
