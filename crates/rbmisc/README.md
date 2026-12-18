# rbmisc

Functional cores of the small Android 16 QPR2 system services: `user`, `power` (+thermal), `battery`, `alarm`,
`job` (JobScheduler), `clipboard`, `uimode` (+locales), `role`, `idle` (device-idle allowlists + status bar panels),
and `binder` (per-AIDL-interface method tables, including canned answers for the "feature absent" services:
accessibility, autofill, content capture, app widgets, search, launcher apps, wallpaper, backup, print, shortcuts,
text services, batterystats).

Full description, Host traits, effects, the exact binder methods the adapter must answer, the
**Deliberately different** list and the **UNVERIFIED** list: the old design note `docs/core/rbmisc.md` (removed from the tree, in git history; `gen/gen_binder_tables.py` only updates that file if it exists).

* `cargo test -p rbmisc` (345 tests, std only).
* `gen/gen_binder_tables.py` regenerates `src/binder_data.rs` and the method tables in the doc from the AIDL in `android/src`.
