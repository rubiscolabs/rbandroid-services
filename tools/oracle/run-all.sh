#!/bin/bash
# The whole oracle pipeline, in the order that respects the "one heavy thing at a time" rule (the emulator and the VM never run together):
#   tools/oracle/run-all.sh [--no-cts] [--status]
#   1. reference up (queues on .work/emu.lock + .work/vm.lock), probes x2 (determinism check), service list, reference down; then one emulator session
#      per CTS module (locks are held per batch, never for the whole pipeline; finished modules are skipped unless ORACLE_FORCE=1)
#   2. ours: probes + service coverage (stage 8 --oracle), then the CTS class sets in batches of 6 classes (one boot and one vm.lock hold each; cts-ours.py --batch N, resumes, --force)
#   3. report (markdown + JSON under android/work/oracle/reports/, --status appends the summary to STATUS.md)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
cts=1; status=()
for a in "$@"; do case $a in --no-cts) cts=0;; --status) status=(--status);; esac; done
mods="CtsOsTestCases CtsContentTestCases CtsAppTestCases CtsDisplayTestCases CtsViewTestCases CtsNotificationTestCases CtsPermissionTestCases"
"$here/ref-up.sh"
"$here/ref-suite.sh" --out "$(dirname "$here")/../android/work/oracle/out/ref-oracle-a.txt" || true
"$here/ref-suite.sh" --no-build --out "$(dirname "$here")/../android/work/oracle/out/ref-oracle-b.txt" || true
python3 "$here/diff.py" "$(dirname "$here")/../android/work/oracle/out/ref-oracle-a.txt" "$(dirname "$here")/../android/work/oracle/out/ref-oracle-b.txt" --show 5 | head -8
cp "$(dirname "$here")/../android/work/oracle/out/ref-oracle-a.txt" "$(dirname "$here")/../android/work/oracle/out/ref-oracle.txt"
"$here/ref-svc.sh"
"$here/ref-down.sh"
# the CTS class sets on the reference: ONE emulator session (and one hold of .work/emu.lock) PER MODULE, so other workers interleave between modules
[ $cts = 1 ] && for m in $mods; do
  if [ -s "$(dirname "$here")/../android/work/oracle/cts/results/ref/$m.json" ] && [ -z "${ORACLE_FORCE:-}" ]; then continue; fi   # resume
  "$here/ref-up.sh" && "$here/cts-run.sh" $m --set --target ref --timeout 150 || true
  "$here/ref-down.sh"
done
"$here/ours-suite.sh"
[ $cts = 1 ] && python3 "$here/cts-ours.py" "$(echo $mods | tr ' ' ',')" --timeout 150
python3 "$here/report.py" "${status[@]}"
