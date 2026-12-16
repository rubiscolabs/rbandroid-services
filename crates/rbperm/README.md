# rbperm

Android 16 QPR2 permission system (registry, per-uid permission state, runtime permissions, flags, restricted
permissions, split permissions), AppOps, `PermissionChecker` and `SystemConfig` as pure Rust state machines.

Everything (API, Host trait and effects, the binder methods the adapter must answer, test scenarios, "Deliberately
different" and "UNVERIFIED") is documented in `docs/core/rbperm.md`. The op table (`src/ops_table.rs`) and the AID name
table (`src/aid_table.rs`) are generated: `python3 -I tools/gen-appops.py`.
