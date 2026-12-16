# rbinput: Android's input pipeline in Rust

Replaces `InputManagerService` + `InputDispatcher` (+ the parts of `InputReader` that matter to a shell) for Rubisco. The peer is the
real app: `ViewRootImpl`'s native `InputConsumer` reading an `InputChannel` socket. Reference: Android 16 QPR2
(`frameworks/native/libs/input`, `services/inputflinger/dispatcher`, `frameworks/base/services/core/.../input`). Crate `crates/rbinput`,
deps: `libc` only. Tests: `cargo test -p rbinput` (158 + 1 soak, see the end).

```
 shell (Wayland / libinput)                 window manager (rbwm)             apps
   key / touch / mouse ──► ingress ──► Dispatcher<C: Connection> ◄── set_input_windows / set_focused_window ...
                                         │   │  effects (Vec<Effect>)  ──► adapter (ANR, focus, capture, activity ...)
                              publish    │   └─ Policy (sync hooks) ◄── shell shortcuts
                                         ▼
                    Connection::send(InputMessage)  ── SOCK_SEQPACKET ──►  InputConsumer (libinput in the app process)
                                         ▲  Finished / Timeline  ◄───────────────────────────────┘
```

| module | what |
|---|---|
| `transport` | bit-exact `InputMessage` (all 8 types), `InputChannel` (real socketpair), `InputPublisher`, a test `InputConsumer`. The only module that does I/O (fds, syscalls). |
| `dispatcher` | the functional core `Dispatcher<C: Connection>`: routing, focus, touch state, ANR, injection, key repeat, pointer capture. No clock, no threads. Submodules: `route` (inbound queue, target resolution), `cycle` (publish/finish/ANR/cancelation), `inject`, `entry`, `input_state`, `touch`, `focus`, `windows`, `anr`. |
| `conn` | `Connection` trait; `SocketConnection` (real channel) and `FakeConnection` (test fake, also the "Publish effect" form). |
| `window` | `WindowInfo` (= `gui::WindowInfo`), `InputConfig`, `DisplayInfo`, `ApplicationInfo`, layout-param helpers. |
| `devices` | `DeviceInfo` and `InputManagerModel`: what `IInputManager` answers (device list, pointer speed, listeners). |
| `ingress` | `KeyboardState` (meta state), `TouchAssembler` (wl_touch → DOWN/POINTER_DOWN/MOVE/...), `MouseAssembler` (hover, buttons, scroll). |
| `event`, `geom`, `consts` | event structs, `PointerCoords` axis packing, `Rect/Region/Transform`, the NDK/AIDL constants. |

## 1. Conventions (read these before writing the adapter)

**Time.** Every public mutating method takes `now` (ns, `CLOCK_MONOTONIC`) or is followed by `tick(now)`. Event times
(`event_time`, `down_time`) are in the same domain. The host loop is: feed ingress / window updates, `poll_connection(now, token)` when a
channel fd is readable (or `finished(..)` if you parse yourself), `tick(now)`, `take_effects()`, sleep until `next_wakeup()`
(`None` = until the next input). `notify_*` only enqueue; `tick` dispatches.

**Coordinates.** Events enter in **display space** (the un-rotated panel / layer-stack space, like SurfaceFlinger's) and are
**published in display space**: `PointerCoords` X/Y in a MOTION message are the raw display coordinates. What makes them window
coordinates is the `transform` (display → window) carried in the message (`dsdx, dtdx, dtdy, dsdy, tx, ty`; `x' = dsdx·x + dtdx·y + tx`,
`y' = dtdy·x + dsdy·y + ty`); the app applies it in `MotionEvent.getX()` (and rounds to 1/1024: `roundTransformedCoords`). So **the shell
passes touches to the dispatcher in display coordinates and tells the dispatcher where each window is via `WindowInfo.transform`**:

* a freeform window whose top-left is at display `(left, top)` and scale `s` (window pixels per display pixel): `Transform::for_window(left, top, s)`
  (`dsdx = dsdy = s`, `tx = -left·s`, `ty = -top·s`). Moving the window while a gesture is in flight just updates `WindowInfo.transform`;
  the next event uses the new transform (the C++ `updateFrom` semantics).
* `raw_transform` in the message = the display's `DisplayInfo.transform` (display → logical display; identity unless rotated): `getRawX()`.
* `frame` and `touchable_region` are in display space too; hit-testing and occlusion are evaluated after mapping region and point through the
  display transform, i.e. in the *logical* display, where `[left, right) × [top, bottom)` is half open (right/bottom edges excluded).
* `globalScaleFactor` only scales TOUCH_MAJOR/MINOR and TOOL_MAJOR/MINOR (`PointerCoords::scale(global, 1, 1)`); X/Y scale lives in the transform.
* For `MouseAssembler`/mouse-source events the cursor position (`x/y_cursor_position`, display space) decides the target window.

**Window list.** `set_input_windows(now, display, Vec<WindowInfo>)`: **index 0 is the topmost window** (z-order front to back, as in
`mWindowHandlesByDisplay`). Window `id` is unique across displays and is the identity of a window (the C++ compares handle pointers; handles are
kept across updates when id + token match, same here); `token` identifies the *connection* (several windows may share one). A window with a
token that has no registered connection is ignored until the connection exists (call again). `NO_INPUT_CHANNEL` windows have their token cleared.
Spies / stylus interceptors / `DO_NOT_PILFER` must be `TRUSTED_OVERLAY` (else the update is rejected: `InputError::InvalidWindow`).
WM-side conversion helpers: `InputConfig::from_window_params(type, flags, inputFeatures)` (= `InputConfigAdapter`), `WindowInfo::is_modal()`
(WM then sets the touchable region to the whole display), `WindowInfo::gesture_monitor(..)` (= `GestureMonitorSpyWindow`).

**Tokens.** `Token(u64)` is the opaque stand-in for the connection `sp<IBinder>`. `InputChannel::open_pair` mints a process-unique one; the adapter
should use `open_pair_with_token` / `Dispatcher::add_connection(token, conn)` with the binder node it hands out in the `InputChannel` parcel.

**Sequence numbers / ids.** `seq` is never 0 and unique among a channel's unfinished messages (global counter skipping 0; not monotonic per
channel: a synthesized cancel gets a later number than the event it precedes, as in C++). Event ids carry `IdGenerator` source bits
(dispatcher = bit 30, reader = 0, injected = both); `hmac` is 32 zero bytes (see "Deliberately different").

**aconfig flags** (`libs/input/input_flags.aconfig`, no defaults checked in; release assumed): `enable_multi_device_same_window_stream` OFF (one active
device per window; a new device cancels the old stream), `simultaneous_outside_and_hover_fix` ON, `keyboard_repeat_keys` OFF (but the
`key_repeat_enabled/timeout/delay` configuration is honored), `connected_displays_cursor` / `use_topology_aware_flag` OFF (no cross-display
cursor/topology), `use_cloned_screen_coordinates_as_raw` OFF.

## 2. Transport (`transport`)

Layout from `InputTransport.h` (64-bit), asserted at compile time against `StructLayout_test.cpp` (`layout` submodule, `#[repr(C)]` mirrors +
`offset_of!`), and written/read at those offsets:

| type (value) | body size | wire size (header 8 + body) | notes |
|---|---|---|---|
| KEY 0 | 96 | 104 | eventId@0, eventTime@8, deviceId@16, source@20, displayId@24, hmac@28, action@60, flags@64, keyCode@68, scanCode@72, metaState@76, repeatCount@80, downTime@88 |
| MOTION 1 | 160 + 144·n | 168 + 144·n, n = 1..=16 (max 2472 = `sizeof(InputMessage)`) | pointerCount@4, eventTime@8, ..., action@60, actionButton@64, flags@68, metaState@72, buttonState@76, classification@80, edgeFlags@84, downTime@88, transform@96..119, xPrecision@120, yPrecision@124, xCursor@128, yCursor@132, rawTransform@136..159, pointers@160 (each 144: `PointerProperties{id, toolType}` 8 + `PointerCoords{bits u64, values f32[30], isResampled u8, pad 7}` 136) |
| FINISHED 2 | 16 | 24 | handled@0, consumeTime@8 |
| FOCUS 3 / CAPTURE 4 / TOUCH_MODE 7 | 8 | 16 | eventId@0, bool@4 |
| DRAG 5 | 16 | 24 | eventId@0, x@4, y@8, isExiting@12 |
| TIMELINE 6 | 24 | 32 | eventId@0, graphicsTimeline[2]@8 (valid iff `present > gpuCompleted`) |

Rules reproduced: padding zero (`getSanitizedCopy`); only `popcount(bits)` axis values written, the rest zero; a MOTION is sent truncated to its
pointers and the receiver rejects any other length / pointerCount outside 1..=16 (`isValid`); `seq == 0` → `BAD_VALUE` on publish.
**`PointerCoords.bits` is MSB-first**: axis `n` is bit `63 - n` (`BitSet64::valueForBit(n) = 0x8000000000000000 >> n`), values packed in ascending
axis order. (X = `0x8000000000000000`, X|Y = `0xC000000000000000`.) Golden tests pin this (`axis_bits_msb_first`, `motion_golden_offsets`).

`InputChannel::open_pair(name)` = `openInputChannelPair`: `socketpair(AF_UNIX, SOCK_SEQPACKET|SOCK_NONBLOCK|SOCK_CLOEXEC)`,
`SO_SNDBUF = SO_RCVBUF = 32 KiB` on both ends, same token on both. `send_message` = `send(MSG_DONTWAIT|MSG_NOSIGNAL)` of exactly `size()` bytes
(`WouldBlock` when full: nothing was sent; `DeadObject` for EPIPE/ENOTCONN/ECONNREFUSED/ECONNRESET). `receive_message` = `recv` into a
2472-byte buffer, 0 bytes → `DeadObject`, malformed → `BadValue`. `InputConsumer` (for tests) implements the app side without resampling:
batches consecutive MOVE/HOVER_MOVE of one device+source with identical pointer set/action/display (history samples, `canAddSample`), flushes the batch
before any other message (the new message is deferred), drops a batch when a CANCEL arrives (finishing the samples unhandled), and finishes the whole
seq chain when the batched event is finished. A split window therefore sees changing pointer *sets* (e.g. `{0}` then `{0,1}`) and never merges across them.

## 3. Dispatcher

### 3.1 Inputs (API summary)

| call | C++ equivalent |
|---|---|
| `add_connection(token, conn)`, `add_focus_monitor(display, token, conn, pid)`, `remove_input_channel(token)`, `create_input_channel(name)` / `create_focus_input_monitor` (real sockets) | `createInputChannel`, `createFocusInputMonitor`, `removeInputChannel` |
| `poll_connection(now, token)` / `finished(now, token, seq, handled, consume_time)` / `connection_hangup(now, token)` | `handleReceiveCallback` / `finishDispatchCycleLocked` |
| `notify_key(now, &NotifyKeyArgs)`, `notify_motion(now, &NotifyMotionArgs)`, `notify_device_reset`, `notify_pointer_capture_changed`, `notify_input_devices_changed` | `InputListenerInterface` |
| `set_input_windows(now, display, windows)`, `set_all_input_windows(now, displays, windows)`, `set_display_info`, `display_removed` | `setInputWindows`, `onWindowInfosChanged`, `displayRemoved` |
| `set_focused_window(now, FocusRequest)`, `set_focused_application(display, Option<ApplicationInfo>)`, `set_focused_display` | same names |
| `request_pointer_capture`, `set_display_eligibility_for_pointer_capture`, `pilfer_pointers`, `cancel_current_touch`, `set_in_touch_mode`, `is_pointer_in_window` | same names |
| `set_input_dispatch_mode(enabled, frozen)`, `set_key_repeat_configuration`, `set_maximum_obscuring_opacity_for_touch` | same names |
| `inject(now, InjectEvent, target_uid, InjectionSync, timeout, policy_flags) -> InjectionTicket` | `injectInputEvent` |
| `tick(now)`, `next_wakeup()`, `take_effects()` | the dispatcher thread's loop |

`Policy` (synchronous decisions; all defaulted): `intercept_key_before_queueing` / `intercept_motion_before_queueing` (default sets
`POLICY_FLAG_PASS_TO_USER`: **an override that does not set it makes the event policy-consumed**), `intercept_key_before_dispatching(focused, key)
-> Skip | Continue | TryAgainLater(ns)`, `dispatch_unhandled_key(token, key) -> Option<fallback key>`, `is_stale_event` (10 s),
`key_waiting_for_events_timeout` (500 ms).

### 3.2 Effects (everything the dispatcher tells the outside; `Vec<Effect>` via `take_effects`)

| effect | meaning / C++ callback |
|---|---|
| `WindowUnresponsive{token, pid, reason}` | **the ANR** (`notifyWindowUnresponsive`): a connection's oldest unfinished event is older than its timeout. `reason` = `"<channel> is not responding. Waited <ms>ms for <event>"`. The connection's streams are canceled (CANCEL / KEY_UP\|CANCELED) but the channel stays; the policy decides whether to kill the app. |
| `WindowResponsive{token, pid}` | the stalled connection answered everything (`notifyWindowResponsive`) |
| `NoFocusedWindowAnr{application}` | a focused application never got a focused window while a key waited 5 s (`notifyNoFocusedWindowAnr`) |
| `InputChannelBroken{token}` | send/receive failed unrecoverably, or the consumer closed (`notifyInputChannelBroken`); not emitted for explicit removal or a closed monitor |
| `FocusChanged{old, new}`, `FocusedDisplayChanged{display}` | `notifyFocusChanged` (only for the focused display), `notifyFocusedDisplayChanged` |
| `PointerDownOutsideFocus{token}` | a DOWN reached a window that is not the focused one (the WM moves focus) |
| `SetPointerCapture{request}` | change capture at the source; ack with `notify_pointer_capture_changed(request)` |
| `PokeUserActivity{event_time, event_type, display}` | rate limited to 100 ms per type; suppressed by `DISABLE_USER_ACTIVITY` and for CANCELs |
| `DeviceInteraction{device_id, timestamp, uids}` | `notifyDeviceInteraction` |
| `InjectionResult{id, result}` | answer of a not-immediately-answered `inject` |

`Publish{connection, message}` is `Connection::send`: with `SocketConnection` the dispatcher does the `send(2)` itself; with `FakeConnection` the
messages are recorded in `FakeState::sent` (what a host that wants a pure effect list would drain).

### 3.3 Routing rules implemented (ports of the C++, cited in the sources)

* **Touch** (`find_touched_window_targets`): DOWN / first POINTER_DOWN / HOVER_* / SCROLL pick the topmost non-spy touchable window containing the point
  (`windowAcceptsTouchAt`) plus every spy window above it; later events of the gesture go to the same windows (touch state per display). Split touch is
  always on except for mouse sources: each window gets only its pointers; the DOWN of a window's first pointer carries *that pointer's* down time,
  POINTER_DOWN/UP are rewritten to DOWN/UP/MOVE/CANCEL per window (`resolveActionForSplitMotionEvent`). Windows that cannot receive (paused, no channel,
  unresponsive, `DROP_INPUT[_IF_OBSCURED]`, `alpha < 0.5` with `USE_OPACITY`, untrusted occlusion) are skipped.
* **Occlusion**: a visible window of another uid above the point blocks the touch (`BLOCK_UNTRUSTED`) unless trusted (`TRUSTED_OVERLAY`) or invisible/zero-alpha
  non-touchable; `USE_OPACITY` stacks alphas per uid against the max (0.8). Allowed touches get `WINDOW_IS_OBSCURED` / `WINDOW_IS_PARTIALLY_OBSCURED`.
  **rbwm must mark shell chrome (panels, drag handles) `TRUSTED_OVERLAY`**, otherwise a non-touchable overlay of the shell uid would block app touches.
* **Outside**: `WATCH_OUTSIDE_TOUCH` windows above the touched window get `ACTION_OUTSIDE` on DOWN; coordinates are zeroed unless same uid as the foreground window.
* **Hover**: HOVER_ENTER/EXIT are synthesized per window; a DOWN ends the hover first; a missing enter is filled in; a window whose region moves away from the
  pointer gets a HOVER_EXIT on the next window update.
* **Stream consistency** (`InputState` per connection): every published event is tracked; inconsistent ones are dropped; windows removed / focus lost / ANR /
  disabled dispatch / device reset / pilfer synthesize `CANCEL` (all pointers, `FLAG_CANCELED`), `POINTER_UP|CANCELED` for partial pilfers, `KEY_UP|CANCELED`,
  `HOVER_EXIT`. A second device starting in a window cancels the first device's stream there first.
* **Keys**: to the focused window of the target display (`display_id == -1` → focused display) plus that display's focus monitors. A key waits (≤ 500 ms) while
  earlier events are still unacknowledged (they may move focus). No focused window but a focused application: the key stays pending, `NoFocusedWindowAnr` after the
  app's timeout. Repeats: 500 ms then every 50 ms (`LONG_PRESS` on the first, repeat count 1, 2, ...); two identical DOWNs from one device are counted as device repeats
  and disable ours; UP / another key / device reset / dispatch disabled stops it.
* **Focus** (`FocusResolver`): the WM's request is remembered; focus is granted only while the token has visible, focusable windows; `focus_transfer_target` chains
  (cycles are broken). Focus change = `KEY_UP|CANCELED` for held keys, then FOCUS(false) to the old, FOCUS(true) to the new window, pointer capture released first.
* **Pointer capture**: only the focused window of the focused display, only on eligible displays; request → `SetPointerCapture` → ack → CAPTURE(true) message; forced off on focus loss
  (CAPTURE(false) is delivered before FOCUS(false)); stale acks (old `seq`) ignored.
* **Touch mode**: `set_in_touch_mode` enqueues TOUCH_MODE to every window of the display; without `has_permission` the caller must own the focused window or a recently touched one.
* **ANR**: each published entry gets `delivery + window timeout` (default 5 s, per `WindowInfo`; monitors 5 s). The first expired one marks the connection unresponsive; new pointer
  events do not go to unresponsive windows; answering everything marks it responsive again.
* **Channel full**: `WouldBlock` with unfinished events in flight → the entry waits in the outbound queue (no ANR clock until published); `WouldBlock` with nothing in flight, or any
  other error → connection `Broken`, queues dropped, `InputChannelBroken`.
* **Injection**: events enter the same queue (`POLICY_FLAG_INJECTED|TRUSTED`; device id forced to the virtual keyboard unless `FILTERED`; `event_time/down_time == 0` mean "now");
  `Succeeded` / `TargetMismatch` (targeted injection reached another uid's window) / `Failed` / `TimedOut`. `PermissionDenied` exists in the enum but is the adapter's job
  (`SecurityException`). `InjectionSync::None` answers immediately, `WaitForResult` when routing is decided, `WaitForFinished` after the app finished the foreground dispatches.
  `InputManagerService` passes `FLAG_DISABLE_KEY_REPEAT` for injected events: do the same.
* **Gesture monitors** (`monitorGestureInput`) are spy windows: register a channel and install `WindowInfo::gesture_monitor(..)`; `pilfer_pointers(token)` from it steals the gesture.
  **Focus monitors** (`add_focus_monitor`) receive focus-dispatched events (keys, non-pointer motions) of their display.

### 3.4 How the adapter wires channels

1. `IWindowSession.addToDisplayAsUser(.., out InputChannel)` (unless `inputFeatures & NO_INPUT_CHANNEL`): `let (token, client) = dispatcher.create_input_channel(&window_name)`
   (name = `"<hex identityHash> <window tag>"` as `WindowState.getName()`). Reply `InputChannel` parcel = `InputChannelCore{name, ParcelFileDescriptor(client.dup/into_fd), token binder}`;
   the token binder node must be the one you later put in `WindowInfo.token`. Keep `token → window` for `pilferPointers(token)`, `requestPointerCapture(token, mode)`, `grantInputChannel`.
2. Whenever geometry/visibility/z-order/focusability/flags change: build one `WindowInfo` per window (`token`, `id`, `name`, `frame`, `touchable_region` (display space; whole display if
   `is_modal()`), `transform = Transform::for_window(..)`, `alpha`, `input_config = InputConfig::from_window_params(type, flags, inputFeatures)` + `NOT_VISIBLE`/`NOT_FOCUSABLE`/`PAUSE_DISPATCHING`
   (paused activities) / `TRUSTED_OVERLAY` (system windows), `owner_pid/uid`, `dispatching_timeout` = the ActivityRecord's, `application = ApplicationInfo`, `display_id`, `touch_occlusion_mode`
   (`WindowState.getTouchOcclusionMode`), `global_scale_factor = 1/mGlobalScale`) and call `set_input_windows` (front to back).
3. Focus: WM focus changes → `set_focused_window(FocusRequest{token, name, display})`; focused activity → `set_focused_application`; top focused display → `set_focused_display`;
   on `Effect::PointerDownOutsideFocus` the WM moves focus.
4. `IWindowSession.remove`/channel close: `remove_input_channel(token)` (the app end then sees POLLHUP) and drop the window from the list. If the app dies, `poll_connection` reports
   `InputChannelBroken` and removes the connection.
5. Run a loop on the channels' fds (+ the shell's input fds): readable channel → `poll_connection`; POLLHUP/ERR → `connection_hangup`; always `tick(now)` and drain effects.

### 3.5 `IInputManager` answers (`devices::InputManagerModel`, plus the dispatcher)

| AIDL method | answered by |
|---|---|
| `getInputDevice(id)` / `getInputDeviceIds()` | `get_input_device` / `get_input_device_ids` (includes the virtual keyboard id -1, like the real service) |
| `registerInputDevicesChangedListener` | `register_input_devices_changed_listener(pid, listener)` (second registration from one pid → `SecurityException`), payload `device_ids_and_generation()` = `[id, generation, ...]` via `take_devices_changed_notifications()` |
| `enableInputDevice` / `disableInputDevice` | model (bumps generation) |
| `hasKeys`, `getKeyCodeForKeyLocation` | `has_keys`, `get_key_code_for_key_location` (identity layout) |
| `getMousePointerSpeed`, `tryPointerSpeed` | `get_mouse_pointer_speed`, `try_pointer_speed` (range -7..=7) |
| `isInTabletMode`, `isMicMuted`, `getVelocityTrackerStrategy` | model |
| `injectInputEvent[ToTarget]` | `Dispatcher::inject` (adapter checks `INJECT_EVENTS`, maps results; timeout 30 s, `WaitForResult`/`WaitForFinished` per mode) |
| `monitorGestureInput` | channel + `WindowInfo::gesture_monitor`; `InputMonitorHost.pilferPointers/dispose` → `pilfer_pointers` / remove |
| `pilferPointers(token)`, `requestPointerCapture(token, mode)`, `cancelCurrentTouch` | same-named dispatcher calls |
| `verifyInputEvent` | returns null (no HMAC, see below) |
| `getSensorList`, `getLights`, `getVibratorIds`, `getKeyboardLayouts*`, calibration, ... | empty / defaults (nothing to model on this hardware) |

`DeviceInfo` carries exactly the fields of `InputDevice.writeToParcel` (+ motion ranges). Still needed from the ABI crates: the `KeyCharacterMap` parcel (first field of the
`InputDevice` parcel) and the `InputEvent` (KeyEvent/MotionEvent) parcels for injection.

## 4. Deliberately different

* No threads / looper / locks. `postCommandLocked` commands run inline; the policy's *notifications* are `Effect`s, its *decisions* are `Policy` calls. `injectInputEvent`'s blocking wait became a ticket + `Effect::InjectionResult`.
* Not implemented: slippery windows (`SLIPPERY`), wallpaper touch duplication, drag-and-drop (the DRAG message exists in `transport` only), `transferTouchGesture`/`transferTouchOnDisplay`, stylus
  interceptors / `GLOBAL_STYLUS_BLOCKS_TOUCH`, touchpad navigation-gesture filtering, display topology and cross-display cursor, the input filter (`filterInputEvent`, i.e. accessibility
  filtering), sensors / vibrator state, latency tracking and tracing, `InputVerifier` stream verification, `KeyCharacterMap` fallback keys (`dispatch_unhandled_key` covers the policy fallback),
  `FocusRequest.focusedToken/timestamp`, `replaceTouchableRegionWithCrop` and `cloneLayerStackTransform` (rbwm supplies final regions), transform of the ORIENTATION axis.
* `hmac` is always 32 zero bytes (`INVALID_HMAC`); `verifyInputEvent` therefore always fails. Apps only use it in accessibility/test flows; add HMAC-SHA256 if needed.
* Event ids come from a deterministic counter (C++: random). `seq` starts at 1 per dispatcher.
* `WindowStore` compares windows by id (+ token), not by handle identity; the maximum obscuring opacity defaults to 0.8 (the Settings default InputManagerService pushes; native default is 1.0).
* Policy defaults assume a single user, no lockscreen, no power policy: everything is `PASS_TO_USER`; the shell supplies a `Policy` for global shortcuts.
* `InputConsumer` (tests) has no resampling and no latency timeline generation (it can send a Timeline on request).

## 5. UNVERIFIED

* All behavior was derived from reading the C++/Java sources; nothing was run against a real `ViewRootImpl` or the C++ `InputDispatcher_test` suite. Wire layout equals the C++ `StructLayout_test` on paper
  (and by compile-time asserts); a capture of a real stock-mode conversation (rbtap) should be diffed against the goldens.
* aconfig defaults (§1) are assumptions for the release build.
* `SO_SNDBUF` doubling and `SOCK_SEQPACKET` semantics were verified on the dev laptop's Linux only (not on the 6T's kernel).
* Window-update ordering corner cases (focus resolution while a window's token changes under the same id) follow the C++ reading, untested against it.
* The `NotifyMotionArgs` the assemblers produce follow `TouchInputMapper::dispatchTouches` as read (ups, then one move, then downs; pointers ordered by ascending id); not diffed against a real device trace.

## 6. Tests (158 normal + 1 soak)

* `transport` (20 unit) and `event`/`geom` (9 unit: axis packing, actions, transforms, rects): size table vs StructLayout, hand-derived golden bytes for KEY / MOTION (2 pointers, axis bits, offsets) / FINISHED / FOCUS / CAPTURE / DRAG / TIMELINE / TOUCH_MODE, `isValid` rejections,
  16-pointer round trip, socket flags (nonblocking, cloexec, SEQPACKET, 32 KiB buffers), real socketpair round trips, channel full → `WouldBlock`, peer closed → `DeadObject`, dup, consumer batching /
  partial pointer sets / cancel-drops-batch / finish chain.
* `tests/touch.rs` (48): single window, overlap, outside windows, half-open regions, not-touchable/invisible, split touch (2 windows, 16 pointers), same-window POINTER_DOWN/UP, cancel on removal,
  outside touch (same/different uid, below), hover enter/move/exit across windows, hover after region change, DOWN after hover, scroll, occlusion (block, trusted, opacity, partial/full obscured flags),
  spies, pilfering (whole and one-of-two pointers), gesture monitor, window transform / scale / global scale / raw transform / rotated display, two displays, display removed, second device cancels first,
  device reset, cancel_current_touch, stale events, pointer-down-outside-focus, user activity, interaction effect, disabled/frozen dispatch, invalid events, paused/dropping windows, NO_INPUT_CHANNEL, mouse not split.
* `tests/keys.rs` (35): focus grant/transfer/cycle/late window/visibility/removal, held-key cancel on focus change, key waiting (500 ms), no-focused-window ANR, pending key dropped, key repeat
  (timing, flags, counts, UP/other key stop, device repeats, disabled, custom timing), policy skip / try-again-later / unhandled fallback, pointer capture (request/ack/forced release/eligibility/stale),
  touch mode (+permissions), focused display, focus monitor, wire fields, window update validation.
* `tests/anr_inject.rs` (25): ANR timing/recovery/per-window timeout/per-connection/monitor pid, channel full queueing, WouldBlock-empty → broken, dead peer, other errors, hangup, silent unregistration, injection (async,
  WaitForResult, WaitForFinished, timeout, targeted match/mismatch, touch, transform, invalid, accessibility flags, disabled dispatch).
* `tests/sockets.rs` (8): dispatcher ↔ `InputConsumer` over real socketpairs: touch with transform, focus+keys, ANR, app death, 16 pointers, **3000 MOVEs through a full socket draining in order**, focus monitor.
* `tests/random.rs` (3 + 1 ignored soak): random windows/z-order/flags, two touch devices + mouse + keys + focus + pilfer + app replies + time jumps; per (window, device, source) the stream obeys the
  DOWN / POINTER_DOWN / MOVE / POINTER_UP / UP / CANCEL / HOVER invariants, sequence numbers unique, and after wind-down no stream or key is left open (verified in the dispatcher state too).
  `cargo test -p rbinput --test random -- --ignored` runs 3000 seeds × 600 steps.
* `ingress` (6) and `devices` (4) unit tests: meta state, touch frame ordering, pointer id reuse, mouse sequencing, device list model.
