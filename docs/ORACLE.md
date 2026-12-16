# The oracle: validating our stack against REAL Android

Everything here lives under `tools/oracle/`; all state under `android/work/oracle/` (never `/tmp`, never `~/.android`, never the default adb server).
The idea: Android 16 (36.1) itself is the specification. We boot the official emulator image headless as a **reference device**, run the same
tests on it and on our stack (VM or native rig, stage 8), and diff the answers. A difference is, by default, OUR bug.

| # | workflow | reference | ours | compare |
|---|---|---|---|---|
| 1 | reference device | `ref-up.sh`, `ref-down.sh`, `ref-adb` | | |
| 2 | differential app probes (suite app, `steps=oracle`, ~900 probes) | `ref-suite.sh` | `ours-suite.sh` (stage 8 `--oracle`) | `diff.py`, `report.py` |
| 3 | service list + per-transaction coverage | `ref-svc.sh` | same run as 2 | `svc-diff.py` (via `report.py`) |
| 4 | CTS subset (`am instrument -w -r`) | `cts-run.sh MODULE CLASS... --target ref` | `cts-run.sh ... --target ours` | `report.py` |
| 5 | binder-level recording on a rooted reference | `ref-root.sh` (`google_apis` image) | rbtrace | see section 5 |

## 1. Reference device

```
tools/oracle/ref-up.sh [--gpu angle_indirect|swiftshader_indirect] [--cold] [--wipe] [--ram MB]   # boot (idempotent), waits for sys.boot_completed
tools/oracle/ref-adb shell getprop ro.build.fingerprint                                           # adb against the reference ONLY
tools/oracle/ref-down.sh
```

* Official `system-images;android-36.1;google_apis_playstore;x86_64` from `~/Android/Sdk` (read only), `emulator -no-window -no-audio -no-boot-anim
  -gpu angle_indirect -no-snapshot-save -no-snapshot-load -read-only -no-metrics`. `swiftshader_indirect` crashes (SIGSEGV in the emulator) on this host, ANGLE works.
* **Private everything**: `ANDROID_AVD_HOME`/`ANDROID_USER_HOME` = `android/work/oracle/{avd,home}` (the AVD `oracle36` is our own, the user's
  `Medium_Phone` is never read for writing), a **private adb server on port 5538** (`ANDROID_ADB_SERVER_PORT`; `ref-down.sh` only ever kills that one),
  emulator console/adb ports **5680/5681** (outside the 5554..5585 range the default adb server scans, so the user's `adb devices` never shows it), bound to loopback by
  the emulator.
* The emulator's copy-on-write userdata overlay is GBs: `TMPDIR` is pointed at `android/work/oracle/tmp` (the host `/tmp` is a quota-limited tmpfs shared with everyone).
* Heavy-run etiquette is built in: the emulator is started by a holder that queues on `.work/emu.lock` **and** `.work/vm.lock` (the VM/native stages of other workers
  take `vm.lock`), then waits for >= 9 GB available memory, and keeps both locks while the emulator lives. `ref-down.sh` releases them. `ours-suite.sh` and
  `cts-run.sh --target ours` refuse to start while the emulator is up.

## 2. Differential app probes

`tools/android/boot/suite-apk` has a new step `steps=oracle` (`Oracle*.java`): ~900 probes of observable framework behaviour, each printing
`RbSuite: RESULT oracle.NAME PASS|FAIL <canonical value>`:

* `p(name, body)` value probe: the canonical value (or `!ExceptionClass ## message` when the call throws: the semantics are the answer) is what is compared;
* `a(name, body)` assertion probe: FAIL when it throws.

Values are normalised in-app (uid, pid, install paths, lists sorted). Groups: `build.*` `sysprop.*` `env.*` `getprop.*` `proc.*` `os.*` `fs.*` `ctx.*` (Context, directories, file modes),
`pm.*` (PackageInfo/ApplicationInfo/components/resolution/visibility/features/permissions/signatures/installer sessions), `am.*` + `appops.*` + `user.*`,
`notif.*` (channels, groups, policy, posting, autogroup), `cr.*` + `settings.*` + `sys.*` + `sqlite.*` (ContentResolver null/exception semantics against a scripted
`OracleProvider`, Settings values, system providers), `cfg.*` `dm.*` `wm.*` `display.*` `vc.*` `res.*` `locale.*` (Configuration/DisplayMetrics/WindowMetrics/insets/Resources/ICU),
`time.*` `alarm.*` `power.*`, `svc.*` (every `Context.*_SERVICE` name: which class `getSystemService` gives), `audio.* net.* input.* loc.* tel.* sensor.* bt.* wifi.* gl.* ime.* a11y.* ui.* dpm.* ...`,
`job.*`, `life.*` (activity/service/broadcast lifecycle ORDER, recorded as event sequences), `parcel.*` `binder.*` (exception encoding, descriptors, death), `perm.*`.

```
tools/oracle/ref-up.sh                      # once
tools/oracle/ref-suite.sh                   # builds the apk, installs it on the reference like stage 8 does, runs steps=oracle -> android/work/oracle/out/ref-oracle.txt
tools/oracle/ref-down.sh
tools/oracle/ours-suite.sh [--runner vm|native] [--warm]   # stage 8 --oracle on a COLD data disk -> out/ours-oracle.txt, out/ours-out/{service-list,svc-calls}.txt
python3 tools/oracle/diff.py android/work/oracle/out/ref-oracle.txt android/work/oracle/out/ours-oracle.txt
python3 tools/oracle/report.py [--status]   # markdown + JSON under android/work/oracle/reports/, --status appends a summary to STATUS.md
```

Classes: `SAME`, `BUG` (real passes, ours fails), `VALUE` (both pass, different answer), `MSG` (same exception class, different message), `MISSING` (ours never reported
the probe), `EXPECTED` (listed in `tools/oracle/expected-diffs.txt`: build identity etc.), `BADTEST` (fails on real Android: fix the probe). A bug cluster is the
ranked grouping of differences by shape (`ours throws X, real answers`, `ours null, real has a value`, ...).

Stage 8 side: `crates/rbinit/src/stage8.rs::drive_oracle` (`rbinit boot --stage 8 ... --oracle [--oracle-secs N] [--oracle-no-probes]`), output to the console as
`ORACLE RESULT ...` and to `/out/oracle.txt` (`RB_OUT_DIR`).

## 3. Services

`ref-svc.sh` stores `adb shell service list`; the oracle run stores ours (`/system/bin/service list`, the image's own binary talking to our service manager). Then, for every
roster service whose AIDL interface is in the image's `framework.jar`, the oracle run issues `service call NAME CODE` for **every real transaction code**
(`tools/oracle/aidl-codes.py` extracts `IXxx$Stub.TRANSACTION_*` from framework.jar: 1301 interfaces, 11563 transactions; `svc-codes.py` writes the guest file, dangerous names such
as reboot/shutdown are skipped). The first word of the reply parcel tells which codes our service handles (anything but `fffffff7` = UnsupportedOperationException, which is
what both the catch-all stub (`crates/rbserver/src/stub.rs`) and an unimplemented generated trait method answer). `svc-diff.py` (called by `report.py`) writes
`android/work/oracle/out/svc-diff.{json,md}`: per service descriptor (real vs ours), missing/extra services, real transactions, handled, unsupported + the method names.
`dumpsys`/`IBinder.dump` are not used: our services do not implement `dump`.

## 4. CTS

The Android 16.1 CTS zip is 23 GB; `tools/oracle/cts-fetch.py` reads single files out of it with HTTP range requests (`cts-fetch.py list 'android-cts/testcases/CtsAppTestCases/*'`, `get GLOB`).
URL: `https://dl.google.com/dl/android/cts/android-cts-16.1_r5-linux_x86-x86.zip` (16_r7 also exists; 16.1 matches API 36.1). Fetched: CtsAppTestCases, CtsContentTestCases, CtsOsTestCases,
CtsPermissionTestCases, CtsNotificationTestCases, CtsDisplayTestCases, CtsViewTestCases (about 360 MB, `android/work/oracle/cts/files`).

```
python3 tools/oracle/cts-plan.py plan CtsAppTestCases             # helper APKs to install, package, runner, run-commands (from the module's .config)
python3 tools/oracle/cts-plan.py classes CtsAppTestCases 'ActivityManager'   # test classes found in the APK
tools/oracle/cts-run.sh CtsAppTestCases android.app.cts.ActivityManagerTest ... --target ref     # adb install + am instrument -w -r -e class C, per class
tools/oracle/cts-run.sh CtsAppTestCases android.app.cts.ActivityManagerTest ... --target ours    # ONE stage-8 boot: install + rbtest am instrument for each class
python3 tools/oracle/report.py
```

Results: `android/work/oracle/cts/results/{ref,ours}/MODULE.json` (+ raw output per class); `cts-parse.py` turns `INSTRUMENTATION_STATUS` streams into
`{test: {status: pass|fail|error|ignored|assumption|incomplete, msg}}`. The report lists `ref-pass & ours-not`, ranked by class and by failure message.

**`am instrument` on our stack** (new): `IActivityManager.startInstrumentation` / `finishInstrumentation` / `addInstrumentationResults` (`rbsvc-am` `ops.rs`, glue
`PackageQuery::instrumentation` in `rbserver/pmglue.rs`): resolves the `<instrumentation>` through rbpm, force-stops the target package, starts its process with the
instrumentation attached (`INSTR_FLAG_DISABLE_HIDDEN_API_CHECKS` -> API enforcement DISABLED in the zygote fork flags), `bindApplication` carries `testName`, `testArguments`, `testWatcher`
(`IInstrumentationWatcher`), `finishInstrumentation` notifies the watcher (`instrumentationFinished`) and force-stops the target, a process death while instrumented
reports `Process crashed.` with `RESULT_CANCELED`. `rbtest am instrument [-w] [-r] [--no-hidden-api-checks] [-e K V]... pkg/runner` serves the watcher binder and prints the
raw `INSTRUMENTATION_STATUS*` / `INSTRUMENTATION_RESULT` / `INSTRUMENTATION_CODE` stream. Tests: `rbsvc-am` `tests/more.rs` (2). Not provided: a `UiAutomation` connection (`IUiAutomationConnection`: null,
so tests that adopt shell permissions or call `executeShellCommand` fail on our side: that is a ranked item).

## 5. Binder-level oracle

See the end of this file (filled in after the check on the `google_apis` image).
