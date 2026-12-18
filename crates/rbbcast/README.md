# rbbcast

Functional core of Android 16 QPR2 broadcast delivery (`BroadcastController` + the per-process
`BroadcastQueueImpl`), for Rubisco's `system_server` replacement. Design, adapter contract (exact
binder methods and `IApplicationThread` arguments) and behaviour map: the old design note `docs/core/rbbcast.md` (removed from the tree, in git history).

Layout: `intent` (Intent/Uri/Bundle view types), `filter` (IntentFilter + PatternMatcher matching,
swappable for rbabi-intent's), `host` (Host/PackageInfoSource traits, Effect enum), `types`
(args/config/errors), `engine` (state, per-process queues, scheduler), `register`, `send`, `query`,
`skip` (policy), `helpers` (boot/user/package broadcast builders), `consts`.

Effects are returned as `Vec<Effect>` from every input (easier to assert on than a callback host);
read-only queries go through `&dyn Env` passed to each call, so a test can change permissions,
package state or user state between two calls.

## Tests (150)

`cargo test -p rbbcast`: 24 unit (filter matching: actions, categories, schemes, authorities, ports,
wildcard hosts, paths, ssp, MIME types incl. partial `image/*`, simple and advanced glob; Uri parsing;
`filterEquals`; blocked-until-beyond tranches; delivery-state high-water mark) and 126 scenarios:

* `tests/ordered.rs` (18): parallel registered delivery, ordered priority order and ties, abort,
  `NO_ABORT`, result chaining to the final receiver, final receiver with no receivers, unordered
  `resultTo`, registered/manifest merge, per-process FIFO, one manifest receiver at a time,
  `finishReceiver` from unknown/idle processes, async (`goAsync`) finish, urgent overtaking.
* `tests/policy.rs` (55): sender->receiver and receiver->sender permissions, appops, excluded
  permission/package, exported rules (registered and manifest, implicit vs explicit), A14 export-flag
  requirement, registration errors (wrong package, uid/pid mismatch, per-app cap, isolated),
  protected broadcasts, alarm/interactive/allowlist options, component and package targeting,
  implicit-broadcast limits with exempt actions / flags / signature permissions / pre-O apps /
  instant apps, `REGISTERED_ONLY`, stopped packages (+`INCLUDE_STOPPED`, explicit component), user
  filtering (`ALL`, `CURRENT`, cross-user permission, stopped user, shutdown), before-boot rules,
  direct-boot filtering, boot/user/package helper broadcasts (extras, flags, skip-own-package),
  system receiver priority bump.
* `tests/process.rs` (35): cold start then delivery, single cold-start slot, start failure retry,
  abandoned start, process death mid-delivery (ordered chain continues, pending registered skipped,
  pending manifest survives), pid reuse, foreground 10 s / background 60 s ANRs, timer cancellation,
  debugging processes, no timers before boot, `PRE_BOOT_COMPLETED` exemption, 4+1 running queues,
  retirement, scheduling delays (core/normal/foreground/cached/persistent/instrumented/max-pending),
  deferral of cached-app deliveries with `resultTo`, replace-pending, delivery group `MOST_RECENT`,
  unregister with queued deliveries, disabled-package cleanup, index invalidation, `next_wakeup`,
  prioritized tranches for apps with `LIMIT_PRIORITY_SCOPE` disabled.
* `tests/sticky.rs` (12): permission, replay + returned intent, live receivers, read-only register,
  filter-matching replay, replacement, removal, permission/component refusals, `USER_ALL` conflict,
  user removal, exported semantics of sticky sends/replays.
* `tests/stress.rs` (6): 2.5k vs 10k mixed broadcasts to 16 processes (time ratio ~4.2, linear; 10k
  broadcasts, ~190k deliveries in ~1.6 s debug), 8k ordered broadcasts to one process, one ordered
  broadcast with 2000 receivers, 5000 replace-pending broadcasts (one pending left), `Send` check,
  and a randomized simulation (40 seeds x 1500 steps by default, `RBBCAST_SEEDS=N` for more; 400
  seeds pass) that checks: every `(broadcast, receiver)` is delivered at most once, ordered
  broadcasts deliver one receiver at a time in non-increasing priority, a process never has two
  blocking deliveries outstanding, every broadcast completes exactly once, and the core goes fully
  idle after quiescence.

## Deliberately different

* Effects are returned, not pushed through a callback; the scheduler runs to a fixpoint at the end
  of every input instead of posting `MSG_UPDATE_RUNNING_LIST` to a Handler.
* ANR timer `extend(true)` (soft timeout up to doubled when the process starves for CPU) is not
  modelled: fixed 10 s (foreground flag) / 60 s. The core has no CPU information.
* Not implemented: `broadcastAllowList` (package visibility filtering of receivers and
  `filterExtrasForReceiver`), SDK sandbox rules, Wear remote intent, clone-profile redirection,
  `FLAG_SYSTEM_USER_ONLY` / singleton re-targeting, component aliases, `checkBroadcastFromSystem`
  (log only), frozen-outgoing-broadcast queue (`deferOutgoingBroadcasts`), `forceDelayBroadcastDelivery`,
  `waitForBarrier`/`prioritizeEarliest` test hooks, history, `BroadcastStats`, statsd, tracing,
  `DELIVERY_GROUP_POLICY_MERGED` and delivery-group matching filters (`MOST_RECENT` by key or
  `filterEquals` works), `dontSendToRestrictedApps`, `idForResponseEvent`.
* Background-execution limit: O+ apps are restricted, pre-O apps by `OP_RUN_IN_BACKGROUND`; the
  battery-saver "force background check" and "restricted standby bucket on battery" rules are omitted
  (`Host::is_uid_exempt_from_background_check` covers pending-top and allowlists).
* Registered receivers are resolved by action bucket in registration order, then stable-sorted by
  priority; Java concatenates the type/scheme cuts first, so ties between filters reached through
  different cuts can order differently. A component with several matching manifest filters is
  represented once, by its first matching filter in declaration order (Java dedupes in iteration order).
* `requiredPermissions` is a `Vec`: empty is treated like null (Java treats a non-null empty array
  as "all signature permissions" in `disallowBackgroundStart`).
* `isFilterStopped` (system apps stopped only if scanned stopped) is the host's job:
  `PackageState.stopped` is the effective value. "User and its parent running" is `UserState.running`.
* The core never reads intent extras to match filters (`IntentFilter.matchExtras`), MIME groups or
  relative-reference filters.
* `unregisterReceiver` does not recall queued deliveries (same as the modern Java queue; the app
  acknowledges them: "Finishing broadcast to unregistered receiver").
* Only user 0 is exercised; `userId` handling (`ALL`, `CURRENT`, `CURRENT_OR_SELF`, cross-user
  permission rule, per-user manifest rosters with single-user de-dup) is present.

## UNVERIFIED

* aconfig defaults of `Flags.deferOutgoingBroadcasts`, `blockNullActionIntents`,
  `enableIntentMatchingFlags` (only the `broadcasts_flags.aconfig` file was available, which does not
  define them); the compat changes `ENFORCE_INTENTS_TO_MATCH_INTENT_FILTERS` and
  `BLOCK_NULL_ACTION_INTENTS` are `@Disabled` by default and so not enforced here;
  `LIMIT_PRIORITY_SCOPE` has no `@Disabled`/`@EnabledSince` and is taken as enabled for everybody
  (`ReceiverInfo::limit_priority_scope`).
* `BroadcastConstants` values are the non-low-RAM defaults; Android 16 reads them from device config
  properties at runtime.
* `PackageManagerService` direct-boot filtering is taken as "locked user: only direct-boot-aware
  receivers" (`UserState.unlocked` should be true for the unlocking state too).
* `ProcessState::default().reported_proc_state` (18) is a placeholder: the adapter must supply
  `ProcessRecord.getReportedProcState()`.
* A sticky *send* never reaches `RECEIVER_NOT_EXPORTED` receivers (original sticky calling uid is -1 in
  the record); copied literally from `BroadcastSkipPolicy`/`BroadcastController`, not exercised on a
  device.
* An escaped dot in simple globs matches any character (`PatternMatcher.matchGlobPattern` compares
  `c != '.'` after unescaping); reproduced on purpose.
* Persistence: none needed (stickies and registrations die with the system server, like Android).
