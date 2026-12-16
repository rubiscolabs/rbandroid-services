# rbwm: window manager + display manager core

Crate `crates/rbwm` (std only, no dependencies, 112 tests). Functional core of Android 16 QPR2's
`WindowManagerService` / `DisplayManagerService` *as apps see them*, for Rubisco: no SystemUI, no status/nav
bar windows (the shell draws them and reports their frames, apps see them as insets), every app window is a
child of a task, each task is one shell window, the shell owns IME UI. Apps run the real `ViewRootImpl`
against our answers. Design rules: `docs/CORE_DESIGN.md`.

## 1. Shape

`WindowManager` (single-threaded; wrap it in a mutex) owns a `DisplayManager`, sessions, tokens, tasks,
displays and windows. Every public mutating call runs the *placement pass* (`place()`, the port of
`WindowSurfacePlacer.performSurfacePlacement`) and appends `Effect`s. Effects are **returned**, not
called back: `wm.take_effects() -> Vec<Effect>` or `wm.flush(&mut dyn Host)`. Justification: the server
holds the WM lock while calling in, and the adapter must emit effects (binder oneways, SurfaceControl
transactions) after releasing it; tests assert on the vector. Identities (`SessionId`, `WindowId` = the
`IWindow` binder, `TokenId` = any `IBinder` token, `LayerId`, `TaskId`, `CallbackId`) are plain integers
the adapter maps from binder objects. **`WindowId` and `TokenId` share the IBinder identity space**: for a
sub-window `attrs.token.0 == parent window id.0` (as in stock, where the parent window's `IWindow` binder is
the token).

Modules: `geom` (Rect/Insets/Gravity), `consts`, `insets` (InsetsSource/State, cutout, rounded corners,
controls), `layout` (`WindowLayout.computeFrames`), `config`, `display` (DisplayInfo + DisplayManager),
`host` (effects), `wm/*` (windows, place, focus, insets_ctl, config_ctl, ime_bridge, api).

## 2. API summary (Rust)

Sessions/windows (`IWindowSession`): `open_session`, `session_died`, `add_window(session, AddWindowRequest)
-> AddWindowResult{code, data}`, `remove_window`, `relayout(...) -> RelayoutResult{code, data, surface}`,
`relayout_async`, `finish_drawing(session, window, seq, has_transaction)`, `cancel_draw`, `out_of_memory`,
`set_insets`, `update_requested_visible_types`, `set_on_back_invoked_callback_info`, `grant_input_channel`,
`update_input_channel`, `start_moving_task`/`finish_moving_task`, `request_sync` (BLAST-style sync request).

Task manager side: `add_app_token`, `remove_app_token`, `set_app_visibility`, `set_app_requested_orientation`,
`set_focused_app`, `add_window_token`/`remove_window_token`/`is_window_token`.

Shell side: `set_task`, `set_task_bounds`, `set_task_insets_policy`, `remove_task`, `focus_task`,
`set_task_order`, `set_window_visible`, `set_system_bar(display, Status|Navigation, frame, visible)`,
`set_nav_mode`, `set_insets_source`/`remove_insets_source`, `set_task_insets_source` (e.g. caption bar),
`show_transient`/`hide_transient`, `set_display_rotation`, `set_display_size`, `set_display_cutout`,
`set_display_corner_radii`, `set_display_state`, `set_display_refresh_rate`, `set_night_mode`,
`set_font_scale`, `set_locales`, `create_virtual_display`/`release_virtual_display`, `toast_timeout`,
`set_ime_input_target`, `set_ime_insets`.

Pure functions: `compute_insets_for_window(&wm, window) -> Option<InsetsStateOut>`,
`compute_insets_for_input(raw, WindowInsetsInput)` (what the hand-computed tests use),
`layout::compute_frames` (`WindowLayout.computeFrames`), `DisplayCutout::rotated`, `RoundedCorners::rotate`.

Display snapshots: `display_info(display) -> DisplayInfo` (every field of the `DisplayInfo` parcel, same
names), `get_display_info(uid, id)` with the access check, `get_display_ids`, `get_stable_display_size`,
`get_wifi_display_status`, brightness stubs, callbacks with the real `DisplayManagerGlobal` flag masks.

## 3. Effects (the Host seam)

Surfaces: `CreateLayer{layer, window, name, parent: Task|Window|Display, window_type}`, `DestroyLayer`
(exactly once per create), `SetLayerGeometry{layer, position (relative to parent), size (buffer incl. surface
insets), frame}`, `SetLayerVisible`, `SetLayerAlpha`, `SetLayerOrder{parent, order bottom->top}`,
`ImeLayerAnchor{display, layer, above_task}`, `ApplyPostDrawTransaction{window, layer, seq}`,
`CreateInsetsLeash{leash, source_id, display, window?, layer?}` / `DestroyInsetsLeash`.

Shell: `WindowAdded/WindowRemoved/WindowTitled`, `FocusChanged{lost, gained, gained_task}`,
`SetInputFocus{window}`, `RequestOrientation{task, window, orientation}`, `SystemBarsRequest{display,
window, task, requested_visible_types, behavior, appearance}` (the shell is the display's *remote insets
controller*: it decides bar visibility and answers with `set_system_bar`), `ShowTransient/AbortTransient`,
`ImeTargetChanged`, `ActivityDrawn{token, task}`, `SyncFinished`, `ScheduleToastTimeout`, `StartMovingTask`,
`FinishMovingTask`, `EmbeddedInput`, `RotationChanged`, `DisplayConfigChanged`.

Client callbacks (`IWindow`): `ResizedCallback{window, frames, config, insets, report_draw, force_layout,
display_id, sync_with_buffers, drag_resizing, sync_seq_id}` (on A16 stock delivers it as
`WindowStateResizeItem` in a ClientTransaction; the AIDL `IWindow.resized` is the same data and
`ViewRootImpl.W.resized` accepts it), `InsetsControlChanged{window, insets, controls}`
(`WindowStateInsetsControlChangeItem`), `ShowInsets/HideInsets`, `DispatchAppVisibility{window, visible,
seq_id}`, `WindowMoved`. Insets changes reach the app inside `ResizedCallback` (as in stock: the insets
state is part of `reportResized`), controls inside `InsetsControlChanged`.

Display manager: `DisplayEvent(DisplayEventDelivery{callback, display_id, event})` =
`IDisplayManagerCallback.onDisplayEvent`.

## 4. rbime seam (`wm/ime_bridge.rs`)

Android 16 has no server-side `showSoftInput`: apps only change `requestedVisibleTypes`. rbwm therefore
queues `ImeCall`s and hands them to a small trait the adapter implements on top of `rbime`:

```rust
trait ImeBridge {
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool;
    fn window_focus_lost(&mut self, window: WindowId);
    fn window_removed(&mut self, window: WindowId);
}
wm.dispatch_ime_calls(&mut bridge)      // after releasing the WM lock; or wm.take_ime_calls()
```
* `ime_requested_changed` is queued whenever `(IME control target, its requested IME visibility)` differs
  from the last reported pair, including when the target moves to a window that does not request the IME
  (`RequestedChanged{window: Some(new), visible: false}`).
* `window_focus_lost(w)` is queued when focus leaves `w` and nothing that can be an IME target takes over;
  `window_removed(w)` when a window is destroyed.
* rbime's `Effect::SetImeInsets{display, height, visible}` -> `wm.set_ime_insets(display, height, visible)`:
  the display's IME `InsetsSource` becomes the bottom `height` px (visible = shell-visible && target requested
  it), the IME control target gets an `InsetsControl` with a leash (`CreateInsetsLeash` with no window/layer:
  the shell parents its keyboard layer under it) and the app receives the new state through `ResizedCallback`.
  Without a leash the client forces the IME hidden, so the leash exists exactly while `visible && height>0`.
  `clear_ime_insets` returns to window-driven IME (a `TYPE_INPUT_METHOD` window, also fully supported).
* rbime `ImeEnv` answers: `has_input_method_client_focus(window, uid, pid, display) -> ImeClientFocusResult`,
  `should_restore_ime_visibility(window)`, `get_display_ime_policy(display)`, `top_focused_display()`;
  IMMS's `updateInputMethodTargetWindow` is `set_ime_input_target`; `AddImeWindowToken` is
  `add_window_token(.., TYPE_INPUT_METHOD, ..)`.
Test: `tests/ime_bridge.rs::focus_request_ime_insets_flow_end_to_end` (focus -> app requests IME ->
`ime_requested_changed` -> `set_ime_insets` -> the window's insets include a visible IME source).

## 5. What the binder adapter must answer

Signatures are from `android/src/frameworks_base/core/java/android/view/*.aidl`. "core" = the rbwm call.

**`IWindowManager`** (app-side callers): `openSession(IWindowSessionCallback)` -> `open_session` (adapter
builds `CallerInfo` from uid/pid, permission service, package target SDK; returns the session binder);
`getInitialDisplaySize/getBaseDisplaySize(int, out Point)` -> `get_base_display_size`;
`getInitialDisplayDensity/getBaseDisplayDensity(int)` -> `get_base_display_density`;
`getDisplayIdByUniqueId(String)`; `isWindowToken(IBinder)`; `addWindowToken(IBinder,int,int,Bundle)` /
`removeWindowToken(IBinder,int)` (MANAGE_APP_TOKENS); `getWindowInsets(int displayId, IBinder token, out
InsetsState)` -> `get_insets_for_window_metrics`; `getStableInsets(int, out Rect)` -> `get_stable_insets`
(empty on A16 QPR2); `getDefaultDisplayRotation()`, `getDisplayUserRotation(int)` -> `get_display_rotation`;
`watchRotation(IRotationWatcher,int)`/`removeRotationWatcher`/`registerProposedRotationListener` ->
`watch_rotation`/`remove_rotation_watcher`; `isInTouchMode(int)`, `setInTouchMode(boolean,int)`;
`hasNavigationBar(int)`; `getPossibleDisplayInfo(int)`; `getDisplayImePolicy(int)`; `getImeDisplayId()` (0);
`isRotationFrozen/freezeRotation/thawRotation/*DisplayRotation` (shell policy: adapter forwards, rbwm has
no rotation lock); `getAnimationScale(s)/getCurrentAnimatorScale()` (adapter constant 1.0);
`getPreferredOptionsPanelGravity(int)` (adapter: BOTTOM|CENTER_HORIZONTAL); `attachWindowContextToDisplayArea/
WindowToken/DisplayContent`, `detachWindowContext` (adapter: return `WindowContextInfo{config of
display_configuration, displayId}`); `registerDisplayWindowListener(IDisplayWindowListener)` (adapter:
return `[0, ...display ids]`); `getWindowingMode/setWindowingMode`, `getRemoveContentMode`,
`shouldShowSystemDecors`, `isEligibleForDesktopMode` (constants: fullscreen, 0, false, false);
`registerSystemGestureExclusionListener`, `registerDecorViewGestureListener`, `registerPinnedTaskListener`,
`registerDisplayFoldListener`, `registerCrossWindowBlurEnabledListener`, `registerWallpaperVisibilityListener`,
`setStrictModeVisualIndicatorPreference`, `showStrictModeViolation`, `isSafeModeEnabled` (false),
`isKeyguardLocked/isKeyguardSecure` (false), `disableKeyguard/reenableKeyguard/dismissKeyguard`
(ack / dismiss callback success), `closeSystemDialogs` (ack), `isTaskSnapshotSupported` (false),
`getSupportedDisplayHashAlgorithms` (empty), `isLayerTracing`/`isWindowTraceEnabled` (false): adapter-local,
no rbwm state. Everything else in `IWindowManager` needs a system/shell permission and is refused or acked.

**`IWindowSession`** (all take the session's caller): `addToDisplay(IWindow, LayoutParams, int viewVisibility,
int layerStackId, int requestedVisibleTypes, out InputChannel, out WindowRelayoutResult)`,
`addToDisplayAsUser(.., int userId, ..)`, `addToDisplayWithoutInputChannel(..)` -> `add_window` (`display_id` =
layerStackId resolved to a display; reply int = `code`; fill `result` from `data`: frames, merged
configuration, insets state, active controls, syncSeqId=-1; the config is empty on add);
`remove(IBinder clientToken)`; `relayout(IWindow, LayoutParams, int requestedWidth, int requestedHeight, int
viewVisibility, int flags, int seq, int lastSyncSeqId, out WindowRelayoutResult, out SurfaceControl)` ->
`relayout(.., want_result, want_surface)`: reply int = `code` (`RELAYOUT_RES_*`), fill `WindowRelayoutResult`
from `data` and `outSurface` from `SurfaceAction` (`Use(layer)` = build a `SurfaceControl` from the layer the
Host created, `Release` = `outSurface.release()`); `relayoutAsync` -> `relayout_async`; `finishDrawing(IWindow,
Transaction, int seqId)` -> `finish_drawing(.., has_transaction)` (apply the transaction when
`ApplyPostDrawTransaction` arrives); `setInsets(IWindow, int, Rect contentInsets, Rect visibleInsets, Region)`;
`updateRequestedVisibleTypes(IWindow, int, ImeTracker.Token)` (+ `set_pending_ime_tracker`);
`setOnBackInvokedCallbackInfo`; `cancelDraw(IWindow,int)`; `outOfMemory(IWindow)`;
`grantInputChannel(...)`/`updateInputChannel(...)` (`grant_input_channel`, `update_input_channel`);
`startMovingTask`/`finishMovingTask`; `pokeDrawLock(IBinder)`, `getWindowId(IBinder)`,
`updateAnimatingTypes`, `updateTapExcludeRegion`, `reportSystemGestureExclusionChanged`,
`reportDecorViewGestureInterceptionChanged`, `reportKeepClearAreasChanged`, `onRectangleOnScreenRequested`,
`setWallpaper*`/`sendWallpaperCommand`, `performDrag`/`reportDropResult`/`cancelDragAndDrop`/
`dragRecipient*`, `dropForAccessibility`, `generateDisplayHash`, `grantEmbeddedWindowFocus`,
`moveFocusToAdjacentWindow` (-> false), `notifyImeWindowVisibilityChangedFromClient`,
`clearTouchableRegion`: adapter acks (no rbwm state; drag and wallpaper are out of scope).

**`IWindow`** (calls the adapter makes to the app, driven by effects): `resized(WindowRelayoutResult,
boolean reportDraw, boolean forceLayout, int displayId, boolean syncWithBuffers, boolean dragResizing)`
(<- `ResizedCallback`; `WindowRelayoutResult.syncSeqId` = `sync_seq_id`), `insetsControlChanged(InsetsState,
InsetsSourceControl.Array)`, `showInsets(int, ImeTracker.Token)`, `hideInsets(..)`, `moved(int,int)`,
`dispatchAppVisibility(boolean visible, int seqId)`. Never sent: wallpaper, drag, `closeSystemDialogs`.

**`IDisplayManager`**: `getDisplayInfo(int)` -> `get_display_info(uid, id)` (write the `DisplayInfo`
parcel in the field order of `DisplayInfo.writeToParcel`; `display_cutout: None` = null);
`getDisplayIds(boolean)`; `isUidPresentOnDisplay(int,int)`; `registerCallback(IDisplayManagerCallback)` and
`registerCallbackWithEventMask(cb, long mask)` (keyed by caller pid; `CONNECTION` events need MANAGE_DISPLAYS)
-> `register_display_callback*`, callback death -> `unregister_display_callback`; deliver
`DisplayEvent` effects with `onDisplayEvent(displayId, event)`; `getStableDisplaySize()`;
`getWifiDisplayStatus()` (stub); `get/setBrightness`, `getBrightnessInfo`, `setTemporaryBrightness`
(stubs; the shell owns the backlight); `createVirtualDisplay(config, callback, projection, pkg)`,
`resizeVirtualDisplay`, `releaseVirtualDisplay` (model only; `setVirtualDisplaySurface` ignored);
`getPreferredWideGamutColorSpaceId`, `getUserPreferredDisplayMode`, `getSystemPreferredDisplayMode`,
`getHdrConversionMode*`, `getSupportedHdrOutputTypes`, `areUserDisabledHdrTypesAllowed` etc. (adapter
constants); `startWifiDisplayScan` & friends (permission refused).

## 6. Scenarios covered by tests (112)

`tests/lifecycle.rs` (9): add -> relayout -> finishDrawing -> visible -> resize -> remove with effect order;
GONE destroys the surface and Release is reported; stale/foreign-session relayouts ignored; type and
provided-insets changes rejected; title/alpha; session death destroys every layer once; ActivityDrawn;
hidden activity gets no surface. `tests/add_errors.rs` (18): unknown session, invalid types, bad/unknown/non-app
tokens, sub-window rules, duplicate add, invalid/private display, overlay permission, legacy alert windows,
unprivileged system types, IME token rules, toast rules and timeout, starting windows, security exceptions,
singleton bars, other-user, activity token replaced for system types, token on another display, add reply
contents. `tests/insets.rs` (18, hand-computed for 1080x2340, status 88, handle 56, notch 80): portrait
sources per type, hidden bar keeps frame, legacy fit-insets layout, DEFAULT cutout mode, landscape rotation
(notch to the left, rounded corners, dp), cutout modes in landscape, IME frame/insets/leash/control
revocation, freeform stock policy and EdgeToEdgeInWindow, IME in floating windows, caption source, transient
bars, SystemBarsRequest follows focus, window-metrics insets, nav-mode sources, custom sources, pure policy
function. `tests/focus.rs` (15): task focus, dialogs, NOT_FOCUSABLE, INVISIBLE/GONE, hidden activity,
focused-app gating, overlays, IME ordering/targets/explicit target/ALT_FOCUSABLE_IM, IME requests, per-display
focus, task removal, sub-window z-order. `tests/display.rs` (10): DisplayInfo snapshot, rotation (all four,
cutout on every side), callback masks, pid re-registration, connection permission, virtual display lifecycle
and access, rotation watchers, size changes, config events. `tests/resize_config.rs` (20): display/window
configurations (freeform, legacy decor insets, non-activity), config change -> DRAW_PENDING + reportDraw
without hiding the layer, no spurious resizes, hidden activities, relayout config rule, monotonic seqs, insets
changes, BLAST sync flow, given insets, hooks, orientation requests, tokens, task order. `tests/ime_bridge.rs`
(5). `tests/invariants.rs` (3): 60 random sequences + one long one checking: at most one focused window per
display and it is visible, layers created/destroyed exactly once and only live layers are touched, frames and
insets seqs monotonic, focus events chain (`lost` == previous `gained`), no leaked layers after teardown,
determinism. `src/unit_tests.rs` (14): Rect/Gravity/InsetsSource/InsetsState/cutout/rounded corners/seq/
`compute_frames`.

## 7. Deliberately different

* No animations: surfaces are destroyed/hidden synchronously (no exit animation, no `mAnimatingExit`/
  `mDestroying` deferral); no wallpaper, keyguard, dim/blur, drag-and-drop, screen capture, accessibility.
* The shell, not Android, draws bars: system bars are display-level sources set by `set_system_bar` (no bar
  windows, no `InsetsFrameProvider` from windows except the validation). Apps never get *controls* for status/
  navigation bars (stock does the same when a remote `IDisplayWindowInsetsController` owns them): hide/show
  requests arrive through `updateRequestedVisibleTypes` and become `SystemBarsRequest`; transient bars are
  bookkeeping + `ShowTransient/AbortTransient`, they never change layout. Gesture/tappable sources are derived
  from the bar frames (`NavMode`), not from windows.
* Rotation: the shell rotates the picture; `set_display_rotation` rotates what apps see (logical size, cutout,
  rounded corners, config) and follows with fullscreen task bounds. The shell must resend bar frames.
  No fixed-rotation transforms, no `mWaitingForConfig`.
* The legacy sync path (`always_seq_id_layout` off, see UNVERIFIED) is implemented; BLAST sync groups are
  reduced to `request_sync` per window.
* Z-order: tasks by the shell's order, windows by type layer (own approximation of
  `getWindowLayerFromTypeLw`), the IME directly above its layering target's task.
* Single user: `userId` is accepted; any other user needs privilege (`ADD_INVALID_USER`).
* `ADD_STARTING_NOT_NEEDED` is returned for a starting window when none is expected (stock returns
  `ADD_DUPLICATE_ADD` in that case); nobody adds starting windows here (no shell splash window).
* Window frames are never scaled (compatScale = 1); no size-compat/letterbox.
* Ime: `getStableInsets` is empty (as the A16 QPR2 source), legacy (<35) activities get config dp excluding
  decor insets via `AppTokenInfo.legacy_config_insets`.
* `Display` state/brightness/refresh-rate are model-only and only produce events.

## 8. UNVERIFIED

* `always_seq_id_layout` is not present in the image's `aconfig_flags.pb` (nor are `set_server_visibility_
  onprelayout`); we assume the flag is off (legacy `mPrepareSyncSeqId` behaviour, `syncSeqId = -1` on add).
  `relative_insets` (on, read-only in the image) is honoured: caption bars are not stripped from fullscreen
  state. Verify the app-side `framework.jar` expectations on first boot.
* Exact `getWindowLayerFromTypeLw` order for system windows and IME vs `TYPE_APPLICATION_OVERLAY`.
* `DisplayManagerService` event derivation is simplified (`basic_equals`, refresh-rate/state/committed
  state diffs); `registerCallback` by pid replaces masks like the real service.
* Whether apps ever need controls for status/navigation bars when the shell is the remote controller
  (read from `InsetsController.controlAnimationUncheckedInner`: requests are reported even with no control).
* Config of freeform tasks on A16 desktop mode (`exclude_caption_from_app_bounds` is enabled in the image):
  we do not subtract a caption from `appBounds`.
* `mergedConfiguration` for windows of one process: we report per-window global+override; the task manager
  still has to push `DisplayConfigChanged` to the app process (`ActivityThread.handleConfigurationChanged`).
