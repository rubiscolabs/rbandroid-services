# Core design rules for the system-service crates (read after CONTEXT.md)

Each replacement for a piece of Android's `system_server` is a Rust crate with the same shape:
a **functional core** (the state and the rules, plain Rust, no binder, no threads, no clock of its own,
no filesystem except through a trait) and, later, a thin **binder adapter** (written by the integrator
once `rbifaces` has the generated stubs). You write the core.

1. **Deterministic and testable.** Time comes from a `Clock` trait / explicit `now: Instant`-like
   argument (a `u64` of milliseconds is fine). No `std::thread`, no sleeps, no global state. Everything
   that needs the outside world goes through a **`Host` trait** you define: "schedule a launch of this
   activity in that process", "start a process", "write this file", "call this callback binder with this
   event". The tests provide a recording fake Host and assert on the recorded effects and the resulting
   state. This makes the system testable without Android, and the same cores run unchanged in the
   server.
2. **Android's semantics are the spec.** The reference implementation is in
   `android/src/frameworks_base/services/core/java/com/android/server/...` (Android 16 QPR2). Read the
   real code; reproduce observable behaviour (state transitions, ordering, which callbacks fire, error
   cases and what exception they map to, defaults, flags), not the class structure. Where behaviour is
   gated by an aconfig flag, implement the release (flag off or on per the checked-in default, say which)
   and note it. Cite `file:method` in comments for every non-obvious rule. List every simplification in
   the crate README under "Deliberately different" and every thing you couldn't settle under UNVERIFIED.
3. **Our product differences are deliberate**: single device user (user 0, plus the `UserHandle`
   plumbing so `userId` parameters are accepted), no lockscreen/keyguard, no SystemUI/launcher/status
   bar/nav bar (the Rubisco shell does those), each app window is a Rubisco window (one task = one
   shell window), the shell owns notifications UI / IME UI / app switching. Where Android calls a
   system component we don't have, the Host trait is the seam. Don't implement telephony, wifi, camera,
   biometrics, backup, print, etc.
4. **Types are yours** (plain structs/enums); conversion to/from the wire parcelables (`rbabi-*`) is the
   adapter's job. Keep field names recognisable from the Android class they model. Derive Debug, Clone,
   PartialEq where cheap. Public API documented, small, and synchronous: `fn handle_x(&mut self, ...) ->
   Result<Outcome, ErrorKind>` style, effects emitted through `&mut dyn Host` or returned as a
   `Vec<Effect>` (your choice, justify in the README; returning effects is usually easier to test).
5. **Persistence** (if the service has any) is a serde-free, dependency-light format (plain text/JSON written
   by hand or `serde_json` if you must, say which) behind a `Store` trait.
6. **Tests are the deliverable's backbone**: scenario tests that mirror Android behaviour you read in the
   source or in CTS-style expectations (the CTS sources are in android/src only if present; otherwise
   derive from the implementation): list the scenarios in the README. Aim for dozens, not a handful.
   Property/fuzz style tests for parsers and for invariants (e.g. "no activity is in two tasks").
7. **Report format** (under 50 lines): what exists, API summary, scenario/test counts, Host trait summary
   (the list of effects), deliberately-different list, UNVERIFIED list, what the binder adapter will need
   from `rbifaces`/`rbabi-*` (the exact AIDL methods the service must answer).
