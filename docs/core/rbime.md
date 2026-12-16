# rbime: the input method manager service core

Crate `crates/rbime` (std only, no dependencies). Functional core of Android 16 QPR2's
`InputMethodManagerService` for Rubisco, where **the on-screen keyboard is the Rubisco shell's own
keyboard, not an Android IME APK**. Apps keep using the real `InputMethodManager` against us. Instead of
typing key presses with a US keymap and faking an IME inset with an empty window, the shell keyboard
commits text / composition / deletions straight into the focused editor through the app's
`IRemoteInputConnection`, and the IME inset is real.

This file is also the crate README (CORE_DESIGN.md rule 2): see "Deliberately different" and "UNVERIFIED".

Reference: `android/src/frameworks_base/services/core/java/com/android/server/inputmethod/*.java`
(`InputMethodManagerService`, `InputMethodBindingController`, `ClientController`,
`ImeVisibilityStateComputer`, `InputMethodSettings`, `InputMethodMenuController`, `SubtypeUtils`),
`core/java/com/android/internal/inputmethod/*.aidl`, `core/java/android/view/inputmethod/*`.

## 1. Shape

```
 app process (real InputMethodManager, InsetsController)
    | IInputMethodManager / IInputMethodSession / IRemoteInputConnection  (binder, oneway mostly)
 [ binder adapter (integrator) ] ---- ImeService (this crate) ---- ImeEnv (read-only queries)
    |             |                       |
    |             |                       +--> Vec<Effect> outbox  (ImeService::take_effects)
    |             +-- rbwm: requested-visible changes, window focus/removal, IME insets
    +-- shell keyboard (Host): ImeEffect::* in, ime_* calls out
```

* No binder, threads, sleeps or global state. Time comes from `ImeEnv::now_ms()`.
* Every mutating call appends `Effect`s to an outbox; the adapter drains it with `take_effects()` after
  each call and carries the effects out **in order**. (Effects as an outbox rather than a returned `Vec`
  because the Java call graph is deeply shared, e.g. `showCurrentInputLocked` is reached from five
  places; threading a `Vec` through all of them would obscure the port.)
* Synchronous questions (Android's calls into other services whose answer is used immediately) are the
  `ImeEnv` trait: `now_ms`, `is_user_running`, `user_exists`, `has_input_method_client_focus`,
  `should_restore_ime_visibility`, `package_belongs_to_uid`, `display_ime_policy`, `top_focused_display`.
* Ids are adapter-assigned binder identities (`ClientId`, `WindowToken`, `ConnectionId`) or core-minted
  (`SessionId`, `InputToken`, `ImeToken`, `RequestId`, `TrackerToken`).
* One IME per user, selected from `ImeConfig::methods` (Rubisco: only `InputMethodInfo::rubisco_keyboard()` =
  `com.rubisco.keyboard/.Ime`; the integrator attaches the real `ServiceInfo` when building the parcelable).

## 2. Android 16 QPR2 facts that shape the port

These differ from the older IMMS the brief had in mind; the code follows the checked-in A16 source.

1. **`showSoftInput` / `hideSoftInput` are not `IInputMethodManager` methods any more.** An app's
   `InputMethodManager.showSoftInput(view, flags, resultReceiver)` / `hideSoftInputFromWindow` only flip
   `requestedVisibleTypes` of the window through `InsetsController` -> `IWindowSession.updateRequestedVisibleTypes`.
   WindowManager's `ImeInsetsSourceProvider` then calls IMMS through
   `WindowManagerInternal.setOnImeRequestedChangedListener` (`registerImeRequestedChangedListener`) ->
   `showCurrentInputInternal` / `hideCurrentInputInternal`. The legacy `SHOW_IMPLICIT/SHOW_FORCED` and
   `HIDE_IMPLICIT_ONLY/HIDE_NOT_ALWAYS` flags and the `ResultReceiver` are handled **in the app process**
   and never reach the server (IMMS source comment: "we will lose the flags here"). So the entry point is
   `ImeService::ime_requested_changed(window, visible, tracker)` called by **rbwm**, and `ImeEffect::Show`
   carries only the reason (no flags).
2. **`startInputOrWindowGainedFocus` returns `void`.** The `InputBindResult` is delivered with
   `IInputMethodClient.onStartInputResult(res, startInputSeq)` (`Effect::ClientOnStartInputResult`), and a
   first-time bind completes with `onBindMethod(res)` (`Effect::ClientOnBindMethod`) *after* it. The Rust
   method also returns the result for convenience.
3. **IME visibility is requested back through the client.** When `computeState` decides to show/hide, IMMS
   calls `IInputMethodClient.setImeVisibility(visible, statsToken)` on the focused window's client
   (`Effect::ClientSetImeVisibility`); the app's `InsetsController` reacts and reports the new
   `requestedVisibleTypes`, which comes back as `ime_requested_changed`. `hideMySoftInput` / `showMySoftInput`
   (IME -> IMMS) use the same path.
4. **`IRemoteInputConnection` commands carry a session id** (`InputConnectionCommandHeader.mSessionId`).
   The app drops commands whose id is not its current one. A new `startInput` begins at 0;
   `IInputMethodSession.invalidateInput(editorInfo, ic, sessionId)` bumps it. The core stamps the current
   id on every `CallInputConnection`.
5. The IME-side futures are `AndroidFuture`s with a 2 s wait (`RemoteInputConnection.MAX_WAIT_TIME_MILLIS`).

## 3. Core API

`ImeService::new(ImeConfig, Box<dyn ImeEnv>)`, `system_ready()`, `take_effects()`, `check_invariants()`.
All `Result<_, ImeError>` where Android throws: `Security` (SecurityException), `IllegalArgument`,
`IllegalState`; plus `StaleInput`, `NoActiveInput`, `InvalidImeToken` for the IME side (Android logs and
ignores those; the adapter should do the same, the error is for diagnostics).

### 3.1 From the binder adapter (`IInputMethodManager` and friends)

| call | Android |
|---|---|
| `add_client(client, fallback_ic, display, uid, pid)` | `addClient` (`SecurityException` on duplicate uid/pid/display) |
| `remove_client(client)` | client binder death |
| `start_input_or_window_gained_focus(StartInputArgs)` | `startInputOrWindowGainedFocus` |
| `get_input_method_list / get_enabled_input_method_list / get_current_input_method_info_as_user` | list methods |
| `get_enabled_input_method_subtype_list / get_current_input_method_subtype / get_last_input_method_subtype` | subtype queries |
| `set_additional_input_method_subtypes / set_explicitly_enabled_input_method_subtypes` | owner-only (caller uid) |
| `show_input_method_picker_from_client / _from_system`, `on_ime_switch_button_click`, `is_input_method_picker_shown_for_test`, `should_show_ime_switcher_button_for_test` | picker |
| `get_input_method_window_visible_height(client)` | deprecated, kept for apps |
| `report_perceptible(window, bool)`, `remove_ime_surface_from_window(window)` | oneway |
| `hide_soft_input_from_server_for_test()`, `set_ime_trace_enabled(bool)`, `is_ime_trace_enabled()` | test / tracing |
| `start_stylus_handwriting`, `start_connectionless_stylus_handwriting(cb)`, `accept_stylus_handwriting_delegation[_async](cb)`, `prepare_stylus_handwriting_delegation`, `is_stylus_handwriting_available_as_user` | **not supported**: `false` / `UNSUPPORTED` error / `false` |
| `input_connection_reply(request, Ok(IcReply) / Err(msg))` | an `AndroidFuture` of a `CallInputConnection` completed |
| `session_update_selection / view_clicked / update_cursor / update_cursor_anchor_info / update_extracted_text / display_completions / app_private_command / remove_ime_surface / finish_input / invalidate_input` | calls the app makes on its `IInputMethodSession` stub (section 5.3) |
| `tick()` | timer: fail requests older than 2 s |

### 3.2 From rbwm (window manager)

| call | Android |
|---|---|
| `ime_requested_changed(window, visible, tracker)` | `ImeRequestedChangedListener`: **required**, see 6 |
| `window_focus_lost(window)` | Rubisco extension (no Android counterpart; see 6) |
| `window_removed(window)` | window destroyed (Android uses `WeakHashMap`s): **required**, otherwise per-window state leaks |
| `on_ime_input_target_visibility_changed(window, visible)`, `set_has_visible_ime_layering_overlay(bool)` | `InputMethodManagerInternal` |
| `hide_input_method(reason, display)` | `InputMethodManagerInternal.hideInputMethod` |
| `set_interactive(bool)`, `switch_user(user)`, `set_a11y_soft_keyboard_hidden(bool)` | screen state / user / accessibility |
| `switch_to_input_method`, `set_input_method_enabled`, `set_input_method` | `InputMethodManagerInternal` / settings |

### 3.3 From the shell keyboard (`ime_*`)

`ime_connected(token)`, `ime_disconnected(token)`, `ime_binding_died(token)` (lifecycle, answering
`ImeEffect::Bind`); `ime_window_visible(token, height_px)`, `ime_window_hidden(token)` (the keyboard window
state, drives the IME inset), `ime_set_window_status(token, vis, back_disposition)` (raw
`setImeWindowStatusAsync`), `ime_report_start_input(token, input_token)`, `ime_report_fullscreen_mode`,
`ime_show_my_soft_input`, `ime_hide_my_soft_input`, `ime_set_input_method`, `ime_switch_to_next/previous_input_method`,
`ime_should_offer_switching_to_next_input_method`, `ime_switch_button_click`, `ime_notify_user_action`; and the
editor operations below. Privileged calls need the `ImeToken` of the current binding (a stale keyboard
instance is refused with `InvalidImeToken`).

Editor operations take the **`InputToken` of the `ImeEffect::StartInput`** they were issued for; once that
input ended (new `startInput`, `finishInput`, client switch/death, keyboard crash) they fail with
`StaleInput` and nothing is sent. `ime_call_input_connection(token, IcCall)` is the general entry
(returns `Some(RequestId)` for calls that answer); wrappers exist for `commitText`, `setComposingText`,
`finishComposingText`, `deleteSurroundingText(+InCodePoints)`, `sendKeyEvent`, `performEditorAction`,
`setSelection`, `begin/endBatchEdit`, `getTextBeforeCursor/AfterCursor/SelectedText/SurroundingText`,
`requestCursorUpdates`, `setImeConsumesInput`.

Request/response correlation: a call with `IcCall::expects_reply()` gets a `RequestId` and an entry in the
pending table; the adapter completes it with `input_connection_reply`, and the keyboard receives exactly
one `ImeEffect::InputConnectionResult { request, result }` with `Ok(IcReply)`, or `Err(Cancelled)` (the input
ended), `Err(TimedOut)` (2 s, via `tick()`), `Err(Remote(msg))`. A late reply is dropped (returns `false`).

## 4. Effects (the Host seam)

`Effect` (outbox element). Everything is one-way; the adapter performs them in order.

**To the app (`IInputMethodClient`, all oneway)**: `ClientOnStartInputResult{client,result,start_input_seq}`,
`ClientOnBindMethod{client,result}`, `ClientOnUnbindMethod{client,sequence,reason}`,
`ClientSetActive{client,active,fullscreen}`, `ClientSetInteractive{...}`,
`ClientSetImeVisibility{client,visible,tracker}`, `ClientScheduleStartInputIfNecessary{client,fullscreen}`,
`ClientReportFullscreenMode{client,fullscreen}`, `ClientSetImeTraceEnabled{client,enabled}`,
`ClientThrowException{client,message}` (unused so far).

**To the app's editor**: `CallInputConnection{connection, session_id, call: IcCall, request: Option<RequestId>}`:
call `call.method_name()` on the `IRemoteInputConnection` binder `connection` with
`InputConnectionCommandHeader(session_id)`; when `request` is `Some`, create the `AndroidFuture` (or
`ResultReceiver` for `requestTextBoundsInfo`) and report its completion with `input_connection_reply`.

**To the shell keyboard** (`Effect::Ime(ImeEffect)`):

| `ImeEffect` | meaning (Android equivalent) |
|---|---|
| `Bind{token,method_id,display}` / `Unbind{token}` | start/stop the keyboard (`bindService`/`unbindService`); answer `Bind` with `ime_connected(token)` |
| `Initialize{token,display,nav_button_flags}` | `IInputMethod.initializeInternal` |
| `BindInput{client_uid,client_pid,fallback_connection}` / `UnbindInput` | `bindInput` / `unbindInput` |
| `StartInput{input_token,connection,editor_info,restarting,nav_button_flags,ime_back_callback,session,client_uid,client_pid,display}` | `IInputMethod.startInput`: **the keyboard keeps `input_token` and uses it for all editor calls**; `restarting` = same client new editor |
| `FinishInput{input_token}` | `IInputMethodSession.finishInput` |
| `Show{reason,tracker}` / `Hide{reason,tracker}` | `showSoftInput` / `hideSoftInput` (answer with `ime_window_visible/hidden` when the window moved) |
| `UpdateSelection`, `ViewClicked`, `UpdateCursor`, `UpdateCursorAnchorInfo`, `UpdateExtractedText`, `DisplayCompletions`, `AppPrivateCommand`, `InvalidateInput`, `RemoveImeSurface` | the app's `IInputMethodSession` calls |
| `SetSessionEnabled{session,enabled}`, `FinishSession{session}` | session life (the adapter drops the stub on `FinishSession`) |
| `ChangeInputMethodSubtype{subtype}`, `NavButtonFlagsChanged{flags}` | `IInputMethod` |
| `InputConnectionResult{request,result}` | answer of an async editor request |

**To rbwm**: `SetImeInsets{display,height,visible}` (the real IME inset; `visible=false` also when the
keyboard dies or unbinds), `UpdateImeTargetWindow{window}`, `ImeToggleRequested{show,focused_window,request_window,display}`
(`onToggleImeRequested`), `AddImeWindowToken{token,display}` / `RemoveImeWindowToken{token,display}`
(the `TYPE_INPUT_METHOD` token of the binding), `SetDismissImeOnBackKeyPressed{dismiss}` (only on change).

**To the shell UI**: `ImeWindowStatus{display,vis,back_disposition,show_switcher}`
(`StatusBarManagerInternal.setImeWindowStatus`), `ShowInputMethodPicker{display,user,items,selected_ime,selected_subtype_index}`,
`HideInputMethodPicker{display}`, `InputMethodChanged{id}` (`ACTION_INPUT_METHOD_CHANGED` broadcast),
`InputMethodListUpdated{user}`.

**Misc**: `Tracker{token,event}` (`ImeTracker` calls: `Start/Progress/Failed/Cancelled`, server-origin tokens
are minted by the core; client-origin ones are passed in; minimal phases),
`BooleanListenerResult{callback,value}`, `ConnectionlessHandwritingError{callback,error_code}`.

## 5. What the binder adapter must answer / call

### 5.1 `IInputMethodManager` (A16 QPR2, `com/android/internal/view/IInputMethodManager.aidl`)

Implemented by the adapter, delegating to the core; the calling uid/pid/user come from binder.

`addClient(IInputMethodClient, IRemoteInputConnection fallback, int displayId)` (also `linkToDeath` ->
`remove_client`; the client's `IInputMethodClient` identity is the `ClientId`),
`getCurrentInputMethodInfoAsUser`, `getInputMethodList` (returns `InputMethodInfoSafeList`),
`getEnabledInputMethodList`, `getInputMethodListLegacy`, `getEnabledInputMethodListLegacy`,
`getEnabledInputMethodSubtypeList`, `getLastInputMethodSubtype`, `hideSoftInputFromServerForTest`,
`startInputOrWindowGainedFocus(startInputReason, client, windowToken, startInputFlags, softInputMode,
windowFlags, editorInfo, inputConnection, remoteAccessibilityInputConnection, remoteComputerControlInputConnection,
unverifiedTargetSdkVersion, userId, imeBackCallbackReceiver, imeRequestedVisible, startInputSeq)` (the
accessibility and computer-control connections are ignored; send `ERROR_*` per the result),
`showInputMethodPickerFromClient`, `showInputMethodPickerFromSystem`, `isInputMethodPickerShownForTest`,
`onImeSwitchButtonClickFromSystem`, `shouldShowImeSwitcherButtonForTest`, `getCurrentInputMethodSubtype`,
`setAdditionalInputMethodSubtypes`, `setExplicitlyEnabledInputMethodSubtypes`,
`getInputMethodWindowVisibleHeight`, `reportPerceptible`, `removeImeSurfaceFromWindow`, `isImeTraceEnabled`,
`startImeTrace`, `stopImeTrace`, `startStylusHandwriting`, `startConnectionlessStylusHandwriting`,
`prepareStylusHandwritingDelegation`, `acceptStylusHandwritingDelegation`, `acceptStylusHandwritingDelegationAsync`,
`isStylusHandwritingAvailableAsUser` (always false), `addVirtualStylusIdForTestSession`,
`setStylusWindowIdleTimeoutForTest`, `setAllowedImesByPolicyForTest` (no-ops), `getImeTrackerService`
(return an `IImeTracker` stub that logs or ignores; the core only emits `Effect::Tracker`).

Permission checks (`INTERACT_ACROSS_USERS_FULL`, `TEST_INPUT_METHOD`, `WRITE_SECURE_SETTINGS`,
`CONTROL_UI_TRACING`) are the adapter's (rbperm).

### 5.2 `IInputMethodClient` (calls the adapter makes on the app, all oneway)

`onBindMethod(InputBindResult)`, `onStartInputResult(InputBindResult, int startInputSeq)`,
`onUnbindMethod(int sequence, int unbindReason)`, `setActive(active, fullscreen)`,
`setInteractive(active, fullscreen)`, `setImeVisibility(visible, ImeTracker.Token)`,
`scheduleStartInputIfNecessary(fullscreen)`, `reportFullscreenMode(fullscreen)`, `setImeTraceEnabled(enabled)`,
`throwExceptionFromSystem(message)`. (`onBindAccessibilityService`, `onUnbindAccessibilityService` are never produced.)

`InputBindResult` wire: `(result, IInputMethodSession method, accessibilitySessions = null, InputChannel channel = null,
String id, int sequence, boolean isInputMethodSuppressingSpellChecker)`; `session: Option<SessionId>` becomes a stub
binder.

### 5.3 `IInputMethodSession` (a stub binder per `SessionId` the adapter hosts)

The app calls these directly (oneway); route them to the core with the session id:
`updateExtractedText`, `updateSelection`, `viewClicked`, `updateCursor`, `displayCompletions`,
`appPrivateCommand`, `finishSession` (the app does not call it), `updateCursorAnchorInfo`, `removeImeSurface`,
`finishInput`, `invalidateInput(editorInfo, inputConnection, sessionId)`. Calls from a session that is not
the enabled one return `false` and are dropped (as the IME process does). Release the stub on
`ImeEffect::FinishSession`.

### 5.4 `IRemoteInputConnection` (calls the adapter makes on the app: `Effect::CallInputConnection`)

All oneway, first argument `InputConnectionCommandHeader(session_id)`. Method per `IcCall` variant (`IcCall::method_name()`):

| group | methods |
|---|---|
| reads (last arg `AndroidFuture`) | `getTextBeforeCursor(len,flags)`, `getTextAfterCursor`, `getCursorCapsMode(reqModes)`, `getExtractedText(request,flags)`, `getSelectedText(flags)`, `getSurroundingText(before,after,flags)`, `requestCursorUpdates(mode,imeDisplayId)` / `requestCursorUpdatesWithFilter(mode,filter,imeDisplayId)`, `commitContent(info,flags,opts)`; `requestTextBoundsInfo(bounds, ResultReceiver)` |
| edits | `commitText(text,newCursorPosition)` / `commitTextWithTextAttribute`, `setComposingText` / `...WithTextAttribute`, `finishComposingText`, `deleteSurroundingText`, `deleteSurroundingTextInCodePoints`, `setSelection`, `setComposingRegion` / `...WithTextAttribute`, `replaceText(start,end,text,newCursorPosition,attr)`, `commitCompletion`, `commitCorrection` |
| actions | `performEditorAction(code)`, `performContextMenuAction(id)`, `sendKeyEvent(KeyEvent)`, `clearMetaKeyStates`, `performSpellCheck`, `performPrivateCommand(action,data)` |
| state | `beginBatchEdit`, `endBatchEdit`, `setImeConsumesInput(bool)` |

Not modelled (shell keyboard has no use): `performHandwritingGesture`, `previewHandwritingGesture`,
`cancelCancellationSignal`, `forgetCancellationSignal`. `CharSequence` is a plain `String` (spans are
dropped; the keyboard does not send styled text).

### 5.5 `IInputMethodPrivilegedOperations` (called by the keyboard; here the `ime_*` methods)

`setImeWindowStatusAsync`, `reportStartInputAsync`, `reportFullscreenModeAsync`, `setInputMethod`,
`setInputMethodAndSubtype`, `hideMySoftInput`, `showMySoftInput`, `switchToPreviousInputMethod`,
`switchToNextInputMethod`, `shouldOfferSwitchingToNextInputMethod`, `onImeSwitchButtonClickFromClient`,
`notifyUserActionAsync`. Not implemented: `createInputContentUriToken` (image/GIF insertion needs a URI
grant from the permissions service, the keyboard cannot `commitContent` until that exists),
`updateStatusIconAsync`, stylus-handwriting ops, `switchKeyboardLayoutAsync`.

## 6. Contract with rbwm

1. **`ime_requested_changed`**: rbwm owns `IWindowSession.updateRequestedVisibleTypes`. Whenever the IME
   control target's requested IME visibility differs from what rbwm reported last (the
   `ImeInsetsSourceProvider.mClientVisible` change, including when the control target changes to a window
   that does not request the IME), call `ime_requested_changed(window, visible, tracker)`. Without it
   `setImeVisibility(false)` on a window that never asked for the IME would not hide a keyboard left up by
   another app.
2. **Focus**: `ImeEnv::has_input_method_client_focus` must reflect rbwm's input focus. Call
   `window_focus_lost(window)` when the focused window stops being an IME client window with nothing
   taking over (shell / launcher focus); a following `startInput` from another window makes it a no-op.
   Call `window_removed(window)` when a window is destroyed.
3. **Insets**: apply `Effect::SetImeInsets { display, height, visible }` as the display's IME inset source
   (frame = bottom `height` px) and send the resulting insets to the focused app window. `visible=false` is
   also emitted when the keyboard unbinds or dies. The shell must report its keyboard window with
   `ime_window_visible(token, height)` when the show animation lands (call again when the height changes) and
   `ime_window_hidden(token)` when it is gone; the core does not guess heights.
4. `ImeToggleRequested`, `AddImeWindowToken` / `RemoveImeWindowToken`, `UpdateImeTargetWindow`,
   `SetDismissImeOnBackKeyPressed` are the `WindowManagerInternal` calls IMMS makes; rbwm may ignore the ones
   it has no use for (`AddImeWindowToken` creates the `TYPE_INPUT_METHOD` window token the keyboard window
   attaches to, if Rubisco keeps IME windows in the WM at all).

## 7. Walkthroughs

**Cold start, keyboard requested by the window**: app `startInputOrWindowGainedFocus` -> core:
`ClientSetActive(true)`, `Ime::Bind{token}`, `AddImeWindowToken`, `ClientOnStartInputResult(SUCCESS_WAITING_IME_BINDING)`
(+ `ClientSetImeVisibility(true)` for a visible soft input mode) -> app InsetsController -> rbwm ->
`ime_requested_changed(w,true)` (not ready: remembered) -> shell keyboard up -> `ime_connected(token)` ->
`Ime::Initialize`, `Ime::BindInput`, `Ime::SetSessionEnabled`, `Ime::StartInput{input_token}`, `Ime::Show`
(replayed), `ClientOnBindMethod(SUCCESS_WITH_IME_SESSION)` -> shell animates -> `ime_window_visible(token, h)` ->
`SetImeInsets{h,true}` -> the user types -> `ime_commit_text(input_token, ..)` -> `CallInputConnection(commitText, session 0)`.

**Keyboard crash**: `ime_disconnected(token)` -> `SetImeInsets{hidden}`, `ImeWindowStatus(0)`,
`ClientSetActive(false)`, `ClientOnUnbindMethod(DISCONNECT_IME)`. The app restarts input: within 3 s the core
answers `SUCCESS_WAITING_IME_BINDING` without a new `Bind` (the shell restarts the keyboard and calls
`ime_connected` with the same token); after 3 s it issues `Unbind` + `Bind` with a new token. The window's
requested visibility survives, so the keyboard is shown again once the input restarts.

## 8. Tests (156)

`cargo test -p rbime`. Groups (`src/tests/`):

* `clients` (11): duplicate uid/pid/display, same process on another display, unknown/removed client, client
  death while current / not current / only focused / with pending requests, session release.
* `focus` (31): cold start effect order, immediate answer with a live session, sequence numbers,
  REPORT_WINDOW_FOCUS_ONLY, null editor info, null window, unknown client, system not ready, not the IME
  target window, display mismatch, foreign package, user not running / background user, two clients
  (switch, onStartInputResult before onBindMethod, session retained), at most one active client, two windows
  of one client, window focus loss (and ignored when stale), window removal, display IME policy
  (hide / fallback / local), prevent-startup config, old target SDK, spell checker suppression, connection and
  back-callback forwarding, input without connection, the optimize-target-update flag both ways.
* `visibility` (34): app show/hide, duplicate show suppression (flag on/off), hide without show, hide accepted
  by IME_ACTIVE, show replayed after the keyboard is ready, hide cancels pending show, requested visibility
  across restart, accessibility "no keyboard" cycle, system not ready, show/hide-my-soft-input, wrong
  tokens, `hide_input_method`, IME window status / back disposition / dismiss-on-back, IME inset publish /
  dedupe / hidden / height query, perceptibility mask, display filter for status, switcher button, input
  target visibility with overlay, screen off (setInteractive and legacy setActive), fullscreen, ImeTracker phases,
  `removeImeSurface`, trace flag.
* `matrix` (9): `computeState` table of 46 rows (all six `STATE_*` x forward navigation x adjust x editor x
  focus-change x window-gain x allow-visible x shown x requested x restore x large screen x DeviceConfig x
  window flags), expected values derived by hand from the Java; requested-visibility inheritance; end-to-end
  mode table through `startInputOrWindowGainedFocus`; `imeRequestedVisible`; restore.
* `lifecycle` (23): crash (client unbind, inset removal), quick restart (waiting binding, re-show), 3 s
  reconnect boundary (2999/3000 ms), forced reconnect on show, binding died, stale tokens, double connect,
  focus loss / client death / second client while the keyboard is starting, IME switching (unbind, rebind,
  re-show), subtype change, unknown id, disabled IME, disabling the selected/only IME, user switch, "every
  show is matched" for four endings.
* `ime_calls` (20): commit goes to the connection with session 0, typing sequence order, code-point and
  attribute variants, every `IcCall` variant (32 incl. the `...WithTextAttribute`/`...WithFilter` forms) -> AIDL name and reply expectation, request/response
  correlation with out-of-order replies, reply types, 2 s timeout boundary, partial expiry, remote failure,
  cancel on new input / finishInput / client death, `invalidateInput` session id, stale/unknown inputs,
  wrong client's input after switch, all `IInputMethodSession` forwards, disabled session drops, editor
  switch inside one window, focus -> show -> type -> finish end to end.
* `methods` (25): Java-compatible subtype hash (golden values), builtin IME info, lists, enabled subtypes
  explicit/implicit, owner-only subtype APIs, additional subtypes, current / last subtype history (aux not
  recorded), previous / next switching, picker (items, AUTO aux rule, unknown mode, item selection, client
  focus rule, IME's own request, closes on unbind), switch button, switcher visibility rules, stylus stubs.
* `props` (3): random operation sequences (251 seeds x 250 steps, plus one 5000-step run) over the whole API, checking
  `check_invariants` after every step (cur client registered, at most one active client, `input_shown` implies a
  connected IME and a current client, pending requests belong to the current input, sessions owned by exactly
  one client, ...) and an independent effect ledger: every `Show` matched by a hide / unbind / death, every
  request answered exactly once, every `ClientOnBindMethod` has a session, exactly one `onStartInputResult` per
  accepted start; plus a coverage floor so the walk really reaches binds, shows, cancels and timeouts.

## 9. Deliberately different

1. **One IME process-less keyboard**: no `PackageManager` IME discovery, direct-boot, additional-subtype
   persistence, `InputMethodSettings` string format, per-package visibility filtering
   (`canCallerAccessInputMethod`), device policy IME enforcement, virtual-device IMEs. `ImeConfig::methods` is
   the list; `Settings.Secure` values live in `UserSettings`. Persistence (selected IME/subtype, history,
   enabled subtypes) is in memory only; a `Store` can be added when the settings crate exists.
2. **Sessions are free**: `IInputMethod.createSession` + `IInputMethodSessionCallback` is a round trip to the
   IME process; the shell keyboard needs no per-client session, so the core mints the `SessionId` inline
   once the keyboard is connected (`requestClientSessionLocked` + `onSessionCreated` fused). `InputChannel` is
   always absent (`channel: None`).
3. **Single IME user**: one `mCurrentImeUserId`; the "profile switch" scheduling (`USER_SWITCHING`,
   `scheduleSwitchUserTaskLocked`) is replaced by `INVALID_USER` for any non-current user, and cross-user
   permission checks are the adapter's. Concurrent multi-user mode (automotive) is not implemented.
4. `showSoftInput`/`hideSoftInput` flags and `ResultReceiver`: not on the server in A16 (see 2.1); the
   `ShowFlags` table of the brief therefore reduces to the client-side behaviour of the app's
   `InputMethodManager`, which we do not touch.
5. **IME input state is stricter than Android**: the core refuses editor operations for an input that ended
   (`StaleInput`) and cancels outstanding requests on every input end; Android relies on the app-side session id
   and `CancellationGroup`. `unbindCurrentClient` also drops the current connection; `onClientRemoved`
   also clears a dead client from the focused-window state.
6. **`window_focus_lost` / `window_removed`** are Rubisco additions (Android leaves cleanup to the next client's
   `startInput` and to `WeakHashMap`s). `ime_disconnected` removes the IME inset at once (the keyboard window
   died with its process).
7. **Skipped**: IME screenshot (`showImeScreenshot`/`applyImeScreenshotVisibility`), accessibility input
   method sessions, autofill / inline suggestions, `InputMethodManagerInternal.transferTouchFocusToImeWindow`,
   `reportImeControl`, `onImeParentChanged`, nav-bar button flags beyond a constant, `maybeReportToolType`
   (`updateEditorToolType`), `ImeTracker` timing/latency (only server phases), the shell command, dumps,
   `StartInputHistory`/`SoftInputShowHideHistory`, keyguard conditions (`isKeyguardLocked`, secure
   keyguard rules in the switcher/picker).
8. **Subtype switching order is simplified**: `InputMethodSubtypeSwitchingController` orders by recent use
   and has hardware/"MODE_AUTO" variants; the port cycles through (IME id, declaration order) of enabled,
   picker-visible, non-auxiliary subtypes. Implicitly enabled subtypes: keyboard subtypes matching the system
   locale, else its language, else the first keyboard subtype (`getImplicitlyApplicableSubtypesImpl` also has
   the `overridesImplicitlyEnabledSubtype` mode map and a locale list).
9. `clearCurMethodAndSessions` always resets `inputShown` (Android only with `report_animating_insets_types`);
   this only matters with that flag off.

## 10. UNVERIFIED

* **Flag values**: `report_animating_insets_types` and `optimize_ime_input_target_update` have no checked-in
  default (release flag values are not in `android/src`); both default to `true` in `ImeConfig`, both paths are
  tested. `enforce_device_policy_ime` (device-policy IME enforcement) and the computer-control typing connection are not implemented.
* `SoftInputShowHideReason` numeric values are `ImeProtoEnums.REASON_*` (`frameworks/proto_logging`, not in
  the checkout; fetching it failed). The enum discriminants follow the declaration order of
  `SoftInputShowHideReason.java`; map through a table in the adapter before they leave the process.
  `TrackerPhase` is by name for the same reason.
* `hasInputMethodClientFocus` exact semantics (WMS) are assumed from the name and the call sites;
  `ImeEnv::has_input_method_client_focus` documents the contract.
* `InputMethodManagerService.startInputOrWindowGainedFocus` is annotated "TODO: convert to oneway": if the
  adapter must keep it synchronous for old clients, return the `InputBindResult` from the Rust call (it is).
* `getEnabledInputMethodSubtypeList(imiId = null, ..)` returns an empty list (literal reading of
  `settings.getMethodMap().get(null)`), although the javadoc says "if null, the current IME".
* `ImeWindowStatus.show_switcher` and the picker item set are simplified (see 9.8); the exact Android outputs
  were not derivable without running `InputMethodSubtypeSwitchingController`.
* Java `String.hashCode` / `Arrays.hashCode` compatibility of `InputMethodSubtype::hash_code` is
  implemented from `hashCodeInternal`; the golden values in the tests were computed with an independent
  re-implementation of the Java algorithm (no JVM available), `"hello".hashCode() == 99162322` was used as the anchor.
