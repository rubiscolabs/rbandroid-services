# rbsvc-ime: the binder face of the input method manager

Crate `crates/rbsvc-ime`. Takes the functional core `rbime` (`ImeService`: calls in, effects out; see
`docs/core/rbime.md`) and serves it as the real Android 16 QPR2 service **`input_method`**
(`com.android.internal.view.IInputMethodManager`), plus the per-client `IInputMethodClient` callbacks, the per-session
`IInputMethodSession` stubs, the calls into the app's editor (`IRemoteInputConnection`, with the `AndroidFuture` /
`ResultReceiver` answer protocol) and a small binder protocol for the Rubisco shell's own on-screen keyboard
(`com.rubisco.ImeShellBridge`).

```
 app (InputMethodManager)  --IInputMethodManager-->  ManagerBinder --\
 app (IInputMethodSession) -------------------------> SessionBinder ---+--> ImeSvc --> rbime::ImeService
 shell keyboard (Dart) --com.rubisco.IImeShell------> ShellBridge ----/      |  effects, drained AFTER the lock
                                                                             v
 app <-IInputMethodClient / IRemoteInputConnection(+AndroidFuture)-  exec.rs -> ShellKeyboard (shell)
                                                                             -> WmBridge (rbwm) / app binders
```

| module | what |
|---|---|
| `svc` | `ImeSvc` (the core behind a lock, the ordered effect outbox, the 2 s tick), `Hooks` (what it is wired to) |
| `manager` | `ManagerBinder` (`IInputMethodManager`): generated stub + hand-marshalled transactions; client death; permissions |
| `session` | `SessionBinder` (`IInputMethodSession`) |
| `exec` | the effects executor (`Effect` -> binder calls / trait calls); `IInputMethodClient.onBindMethod/onStartInputResult` |
| `ic_wire` | `IRemoteInputConnection`: encode (service -> app) and decode (app side) of every `IcCall` |
| `future` | `AndroidFuture` / `IAndroidFuture` / `ResultReceiver` over binder, both directions |
| `parcelables` | `EditorInfo`, `InputBindResult`, `InputMethodInfo` (+ `ResolveInfo`, `InputMethodSubtypeArray` gzip, `InputMethodInfoSafeList` blob), `InputMethodSubtype`, `ExtractedText`, `SurroundingText`, `TextAttribute`, `CompletionInfo`, `CorrectionInfo`, `KeyEvent`, `CursorAnchorInfo`, `InputContentInfo`, `AutofillId`, `InputConnectionCommandHeader` |
| `wire` | `TextUtils` CharSequence (spans skipped on read), typed objects/lists, blobs |
| `shell_bridge` | `com.rubisco.IImeShell` / `IImeShellCallback`: the shell protocol (`ShellMsg`), `ShellBridge`, `ShellCallbackProxy`/`Stub` |
| `traits` | `ShellKeyboard`, `WmBridge`, `WmEnv`, `Scheduler` (+ `ThreadScheduler`, `ManualScheduler`), `WindowTokens`, `PermissionChecker` |
| `rbwm_glue` | `RbwmImeBridge` (`rbwm::ImeBridge` over `ImeSvc`), `FnWmBridge`, `focus_from_rbwm` |
| `install` | `install(cm, &svc)`: registers `input_method` and `com.rubisco.ImeShellBridge` |

## Wiring (for the integrator)

```rust
let mut hooks = Hooks::new(ThreadScheduler::new());
hooks.env    = Arc::new(MyWmEnv);          // rbwm::has_input_method_client_focus, rbpm::isSameApp, ... (WmEnv)
hooks.tokens = Arc::new(MyWindowTokens);   // IWindow binder -> rbwm WindowId.0 (WindowTokens)
hooks.perms  = Arc::new(MyPerms);          // rbperm (PermissionChecker); default SystemOnly = uid 0/1000/2000
hooks.wm     = Some(Arc::new(FnWmBridge(|d, h, v| { wm.lock().set_ime_insets(d, h, v); /* flush WM effects */ })));
let svc = ImeSvc::new(ImeConfig::default(), hooks);
install(&service_manager_binder, &svc)?;   // replaces rbserver's catch-all stub for "input_method"
svc.system_ready();
// rbwm -> IME: after releasing the WM lock:  wm.dispatch_ime_calls(&mut RbwmImeBridge(svc.clone()));
```

* The default `Hooks::new` env is `PermissiveEnv` (every window has IME focus, every package belongs to every uid):
  **the integrator must replace it**; same for `WindowTokens` if rbwm numbers windows itself (`WindowId.0` must be what
  `window_token(binder)` returns, else `has_input_method_client_focus` asks about the wrong window).
* Lock order: IME core lock -> (WmEnv / WmBridge calls) -> WM lock. rbwm must call into `ImeSvc` only after releasing its
  own lock (`dispatch_ime_calls` does that by design).
* `ImeSvc::{ime_requested_changed, window_focus_lost, window_removed, hide_input_method, set_interactive, switch_user,
  ...}` are the `InputMethodManagerInternal` side; `ime_*` are the keyboard's `IInputMethodPrivilegedOperations`.

## Effects executor

`ImeSvc::with_core(f)`: lock the core, call it, move the effects to the outbox **under the same lock** (outbox order =
state-change order), unlock, drain. One thread drains at a time and performs effects in order with no lock held; another
thread's call waits until its own effects were performed (so a binder call returns after what it caused was sent); a call
made re-entrantly from an effect (a local binder answering at once) only enqueues and the draining loop performs it next.
No effect runs under a lock, so a shell or app callback can call straight back in.

| `Effect` | performed as |
|---|---|
| `ClientOnStartInputResult / ClientOnBindMethod` | `IInputMethodClient.onStartInputResult(res, seq)` / `onBindMethod(res)`, hand-written (`InputBindResult` unmapped); the session becomes a real `IInputMethodSession` binder |
| `ClientOnUnbindMethod, SetActive, SetInteractive, SetImeVisibility, ScheduleStartInputIfNecessary, ReportFullscreenMode, SetImeTraceEnabled, ThrowException` | generated `InputMethodClientProxy` (oneway) |
| `CallInputConnection` | `IRemoteInputConnection.<method>(InputConnectionCommandHeader(session_id), ...)` oneway; calls that answer carry a not-done `AndroidFuture` whose `IAndroidFuture` binder is a `FutureStub` (or a `ResultReceiver` binder for `requestTextBoundsInfo`); the completion calls `ImeService::input_connection_reply` |
| `Ime(..)`, `ImeWindowStatus`, `ShowInputMethodPicker`, `HideInputMethodPicker`, `InputMethodChanged`, `InputMethodListUpdated` | `ShellKeyboard` methods (`on_ime_effect` + per-effect defaults) |
| `SetImeInsets, UpdateImeTargetWindow, ImeToggleRequested, AddImeWindowToken, RemoveImeWindowToken, SetDismissImeOnBackKeyPressed` | `WmBridge` |
| `Tracker` | bounded event log (`ImeSvc::tracker_events`), tags remembered for `setImeVisibility(statsToken)` |
| `BooleanListenerResult, ConnectionlessHandwritingError` | `IBooleanListener.onResult` / `IConnectionlessHandwritingCallback.onError` on the callback binder the app gave |

**Timeouts**: whenever a request is outstanding the service arms `Scheduler::schedule(2 s)`; the task runs `tick()`
(`rbime` fails requests older than 2 s with `TimedOut`) and re-arms at 100 ms while requests remain. Nothing is armed when
nothing is pending. `ManualScheduler` (fake clock) drives it in tests.

## `IInputMethodManager`: 34 methods (A16 QPR2)

"hand" = intercepted by transaction code and marshalled with `parcelables` (the generated stub answers
`UnsupportedOperationException` for these). Caller uid/pid come from `rbbinder::calling_uid()/calling_pid()`.

| # | method | answer |
|---|---|---|
| 1 | `addClient` | answered; uid/pid/display into the core (`SecurityException` on duplicates); `linkToDeath` -> `remove_client` |
| 2 | `getCurrentInputMethodInfoAsUser` | hand; typed `InputMethodInfo` or null |
| 3 | `getInputMethodList` | hand; `InputMethodInfoSafeList` (blob of `writeTypedArray`) |
| 4 | `getEnabledInputMethodList` | hand; SafeList |
| 5 | `getInputMethodListLegacy` | hand; `writeTypedList` |
| 6 | `getEnabledInputMethodListLegacy` | hand; typed list |
| 7 | `getEnabledInputMethodSubtypeList` | hand; typed list of `InputMethodSubtype` |
| 8 | `getLastInputMethodSubtype` | hand; nullable |
| 9 | `hideSoftInputFromServerForTest` | answered; `TEST_INPUT_METHOD` (oneway: a refusal does nothing) |
| 10 | `startInputOrWindowGainedFocus` | hand (15 args, `EditorInfo`); void; the `InputBindResult` goes to `IInputMethodClient.onStartInputResult` (+ `onBindMethod`) |
| 11 | `showInputMethodPickerFromClient` | answered (core's focus rule) |
| 12 | `showInputMethodPickerFromSystem` | answered; `WRITE_SECURE_SETTINGS` + `INTERACT_ACROSS_USERS_FULL` |
| 13 | `isInputMethodPickerShownForTest` | answered; `TEST_INPUT_METHOD` |
| 14 | `onImeSwitchButtonClickFromSystem` | answered; same permissions as 12 |
| 15 | `shouldShowImeSwitcherButtonForTest` | answered; `TEST_INPUT_METHOD` |
| 16 | `getCurrentInputMethodSubtype` | hand; nullable |
| 17 | `setAdditionalInputMethodSubtypes` | hand; owner-only via `WmEnv::package_belongs_to_uid`; foreign caller ignored; `InputMethodListUpdated` effect |
| 18 | `setExplicitlyEnabledInputMethodSubtypes` | answered; `SecurityException` for a non-owner |
| 19 | `getInputMethodWindowVisibleHeight` | answered (real IME inset height; 0 when hidden) |
| 20 | `reportPerceptible` | answered (oneway) |
| 21 | `removeImeSurfaceFromWindow` | answered (oneway) |
| 22 | `isImeTraceEnabled` | answered, no permission |
| 23 | `startImeTrace` | answered; `CONTROL_UI_TRACING`; every client gets `setImeTraceEnabled(true)` |
| 24 | `stopImeTrace` | answered; same |
| 25 | `startStylusHandwriting` | stub: nothing starts |
| 26 | `startConnectionlessStylusHandwriting` | hand + stub: `callback.onError(ERROR_UNSUPPORTED)` |
| 27 | `prepareStylusHandwritingDelegation` | stub: no-op |
| 28 | `acceptStylusHandwritingDelegation` | stub: `false` |
| 29 | `acceptStylusHandwritingDelegationAsync` | stub: `callback.onResult(false)` |
| 30 | `isStylusHandwritingAvailableAsUser` | stub: `false` |
| 31 | `addVirtualStylusIdForTestSession` | stub: no-op after the `TEST_INPUT_METHOD` check |
| 32 | `setStylusWindowIdleTimeoutForTest` | stub: no-op after the check |
| 33 | `getImeTrackerService` | answered: an `IImeTracker` sink (7 calls accepted and dropped; `waitUntilNoPendingRequests` / `finishTrackingPendingRequests` complete their future at once) |
| 34 | `setAllowedImesByPolicyForTest` | stub: no-op after the check |

A cross-user `userId` (not `USER_CURRENT` and not the caller's user) needs `INTERACT_ACROSS_USERS_FULL`
(`SecurityException`). A wrong interface token on a hand transaction is the same `SecurityException` the generated stub
gives; an unknown code is `UNKNOWN_TRANSACTION`.

### Other interfaces

* `IInputMethodClient` (service -> app, oneway): all 10 callbacks that the core can produce; never
  `onBindAccessibilityService` / `onUnbindAccessibilityService`.
* `IInputMethodSession` (app -> service, oneway, 11): all handled; `finishSession` is accepted and ignored (the app never
  calls it). A call from a session that is not the enabled one is dropped by the core.
* `IRemoteInputConnection` (service -> app, oneway): 32 of the 36 AIDL methods (the 28 `IcCall` variants, with the `...WithTextAttribute` / `...WithFilter` forms; not modelled:
  `performHandwritingGesture`, `previewHandwritingGesture`, `cancelCancellationSignal`, `forgetCancellationSignal`).
* `IAndroidFuture`, `IResultReceiver`: stubs (`FutureStub`, `ResultReceiverStub`) for the answers; `IImeTracker` as above.
* `IInputMethodPrivilegedOperations` is not a binder here: its methods are `ImeSvc::ime_*`, reached through the shell protocol.

## The shell protocol (`com.rubisco.ImeShellBridge`)

Hand-written, AIDL-less. Parcel primitives only (`long` = int64, `String` = String16, `boolean` = int32); transaction
numbers are the constants in `shell_bridge::{tx, cb}` (the contract with the Dart side; `golden.rs` pins a few).

**`com.rubisco.IImeShell`** (shell -> service; sync; reply = AIDL header `int 0`, then the result):
`connect(IBinder callback)` (1, replaces a previous shell; the service links to its death and tells the core the binding
died), `disconnect()` (2); lifecycle `boolean ime_connected(long token)` (10) / `ime_disconnected` (11) /
`ime_binding_died` (12); window `int ime_window_visible(long token, int heightPx)` (13) / `ime_window_hidden` (14) /
`ime_set_window_status(token, vis, backDisposition)` (15); `ime_report_start_input` (16), `ime_report_fullscreen_mode`
(17), `ime_show_my_soft_input` (18), `ime_hide_my_soft_input` (19), `ime_set_input_method(token, id, subtypeHash|0)` (20),
`boolean ime_switch_to_next_input_method` (21) / `..._previous` (22) / `ime_should_offer_switching...` (23),
`ime_switch_button_click` (24), `ime_notify_user_action` (25), `ime_send_ime_back_result(callbackId, code)` (26);
editor operations (30-47) take the **`inputToken`** of the `start_input` callback first: `commit_text`,
`set_composing_text`, `finish_composing_text`, `delete_surrounding_text[_in_code_points]`, `send_key_event`,
`perform_editor_action`, `set_selection`, `begin/end_batch_edit`, `set_composing_region`, `set_ime_consumes_input`, and the
requests `get_text_before_cursor`, `get_text_after_cursor`, `get_selected_text`, `get_surrounding_text`,
`request_cursor_updates`, `get_cursor_caps_mode` which take a shell-chosen `long tag` last.
`int` results: 0 OK, 1 stale/invalid IME token, 2 stale input, 3 no active input, 4 refused. The caller needs the
`com.rubisco.permission.IME_SHELL` permission (default `SystemOnly`).

**`com.rubisco.IImeShellCallback`** (service -> shell; all oneway, in effect order): 1 `bind(token, methodId, display)`,
2 `unbind`, 3 `initialize`, 4 `bind_input`, 5 `unbind_input`, 6 `start_input(inputToken, connection, restarting, ...,
editor summary)`, 7 `finish_input`, 8 `show(reason, tracker)`, 9 `hide`, 10 `update_selection`, 11 `view_clicked`,
12 `update_cursor`, 13 `update_cursor_anchor_info`, 14 `update_extracted_text`, 15 `display_completions`,
16 `app_private_command`, 17 `invalidate_input`, 18 `remove_ime_surface`, 19 `set_session_enabled`, 20 `finish_session`,
21 `change_subtype`, 22 `nav_button_flags_changed`, 23 `input_connection_result(tag, kind, ...)` (`tag` = the shell's tag),
24 `ime_window_status`, 25 `show_picker`, 26 `hide_picker`, 27 `input_method_changed`, 28 `input_method_list_updated`.
A request's answer can arrive before the call that made it returns; the tag exists for that reason. The same messages
(`ShellMsg::write/read`, one parcel each) can be framed over a unix socket later.

A Rust shell can use `ShellCallbackStub::new(Arc<dyn ShellKeyboard>)` as its callback binder.

## Tests (`cargo test -p rbsvc-ime`, 78, all in the VM rig)

* `golden` (31): exact bytes of every hand-written parcelable (field by field from the Java `writeToParcel`, line
  references in the comments), `InputBindResult`, `EditorInfo` (default and every field), `AutofillId`, subtypes (+ the
  Java hash, gzip array), `InputMethodInfo` (+ `ResolveInfo`, SafeList blob), the small input-connection types,
  `KeyEvent`, `CursorAnchorInfo` (+ its hash), every `IRemoteInputConnection` call encode -> AIDL method name -> decode
  (32 calls), future completions of every value kind (`writeValue` bytes, length-prefixed parcelables), `ResultReceiver`,
  styled `CharSequence` skipping, every shell message round trip.
* `flow` (37): the real startup/typing flow in one process with a fake app using the generated
  `InputMethodManagerProxy` (and raw parcels where the generator cannot): cold start (`InputBindResult` bytes delivered
  through `onStartInputResult` / `onBindMethod`), shell bind/initialize/start_input order, requested-visible -> show ->
  `ime_window_visible` -> inset, hide, `commitText` reaching the editor with session 0 and the right args, typing
  sequence order, async round trips of every answering call (text, int, bool, `ExtractedText`, `SurroundingText`,
  text bounds), 2 s time-out through the scheduler, failing future, dead editor binder, `finishInput` cancellation,
  session calls (generated and raw), `invalidateInput` session id, a non-enabled session dropped, client death cleanup,
  duplicate client, unknown client, two clients, every query method read back like the Java client, owner-only subtypes,
  stylus stubs, permissions, `IImeTracker`, wrong token / unknown code / malformed parcel, rbwm glue, concurrent calls
  (800 effects, per-thread order), thread scheduler.
* `shell` (6): the bridge driven through its binder protocol by a Rust shell: connect, bind, inset, every editor
  operation, tagged answers and time-out, switching calls, shell replacement / disconnect, permission, back callback.
* `e2e` (4): over a **real binder device** (servicemanager + service + app + shell as separate driver connections):
  both services found through the servicemanager, cold start -> typing -> async round trip -> time-out -> hide, the shell
  as a separate driver client, and **client process death** (a child process of the test binary is killed; the service
  removes the client and releases its binder).

## Deliberately different

1. `startInputOrWindowGainedFocus` returns `void`, as in A16; the result is delivered to the client callbacks.
2. `InputMethodInfo` uses a default `ServiceInfo` (system service of the IME's package, `BIND_INPUT_METHOD`); no label/icon
   resources. The integrator may pass the real one through `parcelables::write_input_method_info(.., Some(service))`.
3. Only string entries of `Bundle`s cross the core (`appPrivateCommand`, `performPrivateCommand`, `commitContent` opts);
   `EditorInfo.extras`, `initialSurroundingText`, handwriting fields, `CursorAnchorInfo` character bounds / editor bounds /
   text appearance are parsed and dropped (the keyboard reads text through `getSurroundingText`).
4. `CharSequence` answers are plain `String`s (styled text from the app is accepted and its spans skipped).
5. Client-origin `ImeTracker.Token`s reach the core as the bare id (rbwm passes `u64`); the tag is echoed only if
   `ImeSvc::register_tracker(id, tag)` was called. Server-origin tokens get the tag `rbime:<reason>:<package>`.
6. Window, client and connection identities are interned per binder (`ids::IdTable`); connections are capped (256, oldest
   dropped), a client's fallback connection is released with the client.

## UNVERIFIED

* **Nothing here ran against a real Android 16 peer.** Every layout is read from the AOSP source (cited), pinned by golden
  tests and round trips, and exercised over the real kernel driver, but no Java `InputMethodManager` was on the other end.
* `EditorInfo`: the aconfig flag `editorinfo_handwriting_enabled` adds `mIsStylusHandwritingEnabled` to the parcel;
  assumed **on** in release (`parcelables::EDITORINFO_HANDWRITING_ENABLED`). If wrong, every `EditorInfo` read desyncs.
* `InputMethodInfoSafeList` / `InputMethodSubtypeArray`: the blob is written in place (`BLOB_INPLACE`); more than 16 KiB
  would need ashmem and is refused (`BAD_VALUE`). The subtype array is real gzip (flate2); Java's `GZIPInputStream` should
  read it.
* Span skipping covers the common `ParcelableSpan` kinds (alignment, colours, sizes, style, quote, bullet, URL, suggestion,
  spell check, locale, ...); other kinds fail that one request with a remote error instead of desynchronising.
* `AndroidFuture` failure with a framework-parcelable throwable is reported without its message.
* `SoftInputShowHideReason` crosses the shell protocol as the discriminant of `rbime::ShowHideReason` (not
  `ImeProtoEnums`), see the note in rbime.
* The Dart side of the shell protocol is not written; the transaction layouts above are the specification.
* Death recipients only exist for remote binders (a local test binder cannot die); the death path is covered by the e2e
  child-process test.

## Needed changes elsewhere (exact diffs, none applied)

1. `crates/rbime/src/service.rs`: the core is `!Send` only because of its boxed env; `ImeSvc` wraps it in an `unsafe impl
   Send` newtype (`svc.rs`, `SendCore`). With
   ```diff
   -    pub(crate) env: Box<dyn ImeEnv>,
   +    pub(crate) env: Box<dyn ImeEnv + Send>,
   ...
   -    pub fn new(cfg: ImeConfig, env: Box<dyn ImeEnv>) -> ImeService {
   +    pub fn new(cfg: ImeConfig, env: Box<dyn ImeEnv + Send>) -> ImeService {
   ```
   (rbime's test envs must be `Send`) the wrapper can be deleted.
2. `crates/rbserver/src/roster.rs`: the roster registers a catch-all stub for `input_method`; the integrator must register
   `rbsvc_ime::install(..)` instead (a second `addService` for the same name replaces it only if the servicemanager allows).
3. rbsvc-window / the integrator: implement `WmEnv` over `WindowManager::{has_input_method_client_focus,
   should_restore_ime_visibility, top_focused_display}` (`rbwm_glue::focus_from_rbwm` converts the result), `WindowTokens`
   over rbsvc-window's `IWindow` -> `WindowId` table, and call `dispatch_ime_calls(&mut RbwmImeBridge(svc))` after every WM
   mutation, outside the WM lock.
