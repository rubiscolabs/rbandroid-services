# rbsvc-window: the binder face of the window manager (`window`, `display`)

Crate `crates/rbsvc-window`. It takes the functional core `rbwm` (`WindowManager` + `DisplayManager`, effects
returned, see `docs/core/rbwm.md`) and serves it as the two services real Android 16 QPR2 apps talk to:

| service name | descriptor | what |
|---|---|---|
| `window` | `android.view.IWindowManager` | startup queries, `openSession`, window tokens, rotation, insets for window metrics... |
| (per client process) | `android.view.IWindowSession` | `addToDisplayAsUser`, `relayout`, `finishDrawing`, insets/IME, back callback, embedded input channels... |
| (per window, app side) | `android.view.IWindow` | `resized`, `insetsControlChanged`, `show/hideInsets`, `dispatchAppVisibility`, `moved`, `closeSystemDialogs`: **sent** by this crate |
| `display` | `android.hardware.display.IDisplayManager` | `getDisplayInfo`, ids, callbacks (`onDisplayEvent`), overlay support, brightness... |

Wire formats: `docs/abi/android16/window.md` (every reply is byte-checked against `rbabi-window`, `tests/golden.rs`);
generated stubs/proxies: `crates/rbifaces` (`docs/AIDL.md`).

## 1. Shape

```
install(cm, Deps) -> Handles{service: WindowService, window, display}      lib.rs, install.rs
  WindowService      shared handle: with_wm / read_wm (task manager, shell), dispatch_back, set_ime_insets, ...
  core::Core         Mutex<WindowManager> + binder registry + ordered effect queue + executor
  wm_service         IWindowManager     (generated WindowManagerStub + Intercept for 11 codes)
  session            IWindowSession     (generated WindowSessionStub + Intercept for 8 codes)
  display_service    IDisplayManager    (generated DisplayManagerStub + Intercept for 19 codes)
  intercept          Remotable that answers chosen codes itself and delegates the rest to the stub
  convert            rbwm types <-> rbabi-window / rbabi-app wire types (pure functions)
  binder_id          IBinder -> u64 identity (WindowId/TokenId/CallbackId)
  deps               the integration traits;   fakes: recording fakes of all of them (used by the tests)
```

* **Interceptor.** The generator refuses a method whose AIDL types are unmapped (`finishDrawing`, `grantInputChannel`,
  `setOnBackInvokedCallbackInfo`, `getOverlaySupport`...), and treats every `in` parcelable as non-null although the
  framework sends `null` `attrs` in `relayout`. For those codes `Intercept` enforces the interface token like the stub and
  runs a hand-written handler on the parcel (rbabi-window readers/writers); every other code goes to the generated stub.
  No change to `rbifaces/map.cfg` was needed.
* **Identity.** `WindowId` = identity of the app's `IWindow` binder, `TokenId` = identity of any token binder (a sub-window's
  token is its parent's `IWindow`, as in rbwm), `CallbackId` = identity of a display callback (`binder_id.rs`: local = allocation
  address, remote = `1<<63 | handle`). The registry keeps the `SpIBinder` of everything it keys by id so handles stay valid.
* **Caller.** `openSession` builds rbwm's `CallerInfo` from `rbbinder::calling_uid()/calling_pid()` through
  `CallerInfoSource` (package, permissions, target SDK). A session keeps the uid/pid of its opener; other methods
  (`addWindowToken`, `setAnimationScale`...) look the *current* caller up and refuse with `SecurityException` unless
  `CallerInfoSource::has_permission` says yes (default: system/privileged callers only).

## 2. Threading and effects

Every call is `core.mutate(|wm| ...)` then `core.flush()`:

1. `mutate` runs the rbwm call under the WM lock, takes its effects **and** queued IME calls out while still holding it and
   appends them as one batch to an ordered queue (queue order = mutation order).
2. `flush` takes the executor lock (blocking) and runs batches until the queue is empty, **outside** the WM lock. When it
   returns, every effect queued before it has run (by this thread or another), so `relayout` can read the `SurfaceControl`
   that a `CreateLayer` effect produced and `remove` returns after `DestroyLayer` ran.
3. A `flush` from inside the executor (a `ShellHost` callback calling `with_wm`, a death cleanup) returns at once: the running
   executor drains what was queued (no recursion, no deadlock). The registry lock is held only for short map operations, never
   across a binder call, a host call or the WM lock.
4. Effects: surfaces -> `SurfaceProvider` (+ registry of layer/leash `SurfaceControl`s); `IWindow` callbacks -> generated
   `WindowProxy` (all oneway; `DEAD_OBJECT` -> the window's session is cleaned); `DisplayEvent` -> `DisplayManagerCallbackProxy`;
   `RotationChanged` -> `RotationWatcherProxy`; `DisplayConfigChanged` -> `IDisplayWindowListener`; everything shell-visible
   -> `ShellHost::on_effect`; `SetInputFocus`/`EmbeddedInput` -> `InputHost`; IME calls -> the `ImeBridge`.
5. Deaths: the session callback (`IWindowSessionCallback`) is linked like stock `Session` -> `rbwm.session_died`; each `IWindow`
   -> `remove_window`; display callbacks and rotation watchers -> unregister. All idempotent (any order).
6. Rules for host implementations: not block on this service; may call back into `WindowService`.

## 3. Integration contract (`deps.rs`, fakes in `fakes.rs`)

| trait | who implements it | purpose |
|---|---|---|
| `CallerInfoSource` | rbpm/rbperm | `caller_info(uid, pid) -> rbwm::CallerInfo`, `has_permission(perm, uid, pid)` |
| `SurfaceProvider` | the Rust SurfaceFlinger client | `create_layer` (returns the wire `SurfaceControl` apps get), `destroy_layer`, geometry/visible/alpha/order/IME anchor, `apply_post_draw_transaction(layer, window, seq, Option<JavaTransaction>)`, insets leashes |
| `InputHost` | rbinput | `register_input_channel(reg)` (server end `InputSocket`, connection token, window key), `unregister_input_channel`, `set_input_focus`, `embedded_input`, `set_in_touch_mode` |
| `ShellHost` | the Rubisco shell | `on_effect(&Effect)` for WindowAdded/Removed/Titled, FocusChanged, RequestOrientation, SystemBarsRequest, Show/AbortTransient, ImeTargetChanged, ImeLayerAnchor, ActivityDrawn, SyncFinished, ScheduleToastTimeout, Start/FinishMovingTask, RotationChanged, DisplayConfigChanged; rotation policy `freeze/thaw/is_rotation_frozen` |
| `SharedImeBridge` | rbime | `Arc<Mutex<dyn rbwm::ImeBridge + Send>>` (rbwm's trait takes `&mut self`) |

Task manager and shell drive rbwm through `WindowService::with_wm(|wm| wm.add_app_token(..))` (effects are executed like any
binder call's); `set_ime_insets`, `toast_timeout`, `set_animator_scale`, `close_system_dialogs`, `dispatch_back(window)`
(calls the app's `IOnBackInvokedCallback.onBackInvoked`; false = no callback, send `KEYCODE_BACK`), `owner_of_input_token`,
`window_binder`, `kill_session` are direct methods.

## 4. Methods answered (every AIDL method of the four interfaces)

Legend: **rbwm** = reads/mutates the core; **adapter** = state of this crate or a fan-out; **shell** = forwarded to
`ShellHost`; **perm** = `SecurityException` unless `has_permission`, then accepted with no effect (or the documented action);
**const** = documented constant (value in the list); **ack** = accepted, no state (void); **stub** = `UnsupportedOperationException`.
`tests/inproc.rs::every_*_method_is_answered` checks that no method falls through to the generator's default.

### IWindowManager (160 methods)

* **rbwm** (25): `openSession`, `getInitialDisplaySize`, `getBaseDisplaySize`, `getInitialDisplayDensity`, `getBaseDisplayDensity`, `getDisplayIdByUniqueId`, `isWindowToken`, `addWindowToken`, `removeWindowToken`, `isInTouchMode`, `setInTouchMode`, `setInTouchModeOnAllDisplays`, `getDefaultDisplayRotation`, `getDisplayUserRotation`, `watchRotation`, `removeRotationWatcher`, `hasNavigationBar`, `hideTransientBars`, `getStableInsets`, `getWindowInsets`, `getPossibleDisplayInfo`, `getDisplayImePolicy`, `attachWindowContextToDisplayArea`, `attachWindowContextToWindowToken`, `attachWindowContextToDisplayContent`. `addWindowToken`/`removeWindowToken` need MANAGE_APP_TOKENS (rbwm checks `CallerInfo`);
  `setInTouchMode*` need MODIFY_TOUCH_MODE_STATE (also tells `InputHost`); `hideTransientBars` needs STATUS_BAR (ignored otherwise);
  `attachWindowContextTo*` return the display's `Configuration` (`WindowContextInfo`, null for an unknown display).
* **adapter** (11): `getAnimationScale`, `getAnimationScales`, `getCurrentAnimatorScale`, `setAnimationScale`, `setAnimationScales`, `closeSystemDialogs`, `requestAppKeyboardShortcuts`, `requestImeKeyboardShortcuts`, `registerDisplayWindowListener`, `unregisterDisplayWindowListener`, `dismissKeyguard`. Animation scales default 1.0 (`getCurrentAnimatorScale() == 1.0`; changes need
  SET_ANIMATION_SCALE and reach session callbacks `onAnimatorScaleChanged`); `closeSystemDialogs` fans `IWindow.closeSystemDialogs`
  out to every window (system callers only); `request*KeyboardShortcuts` asks the focused window; `registerDisplayWindowListener`
  returns the display ids and gets `onDisplayConfigurationChanged`; `dismissKeyguard` answers the callback `onDismissSucceeded`.
* **shell** (7): `freezeRotation`, `thawRotation`, `isRotationFrozen`, `setRotationAtAngleIfAllowed`, `freezeDisplayRotation`, `thawDisplayRotation`, `isDisplayRotationFrozen` (the setters need SET_ORIENTATION; `isRotationFrozen` is `ShellHost::is_rotation_frozen`).
* **perm** (14): `setForcedDisplaySize`, `clearForcedDisplaySize`, `setForcedDisplayDensityForUser`, `clearForcedDisplayDensityForUser`, `setForcedDisplayDensityRatio`, `setForcedDisplayScalingMode`, `setEventDispatching`, `setDisplayChangeWindowController`, `addShellRoot`, `registerShortcutKey`, `createInputConsumer`, `setFixedToUserRotation`, `setIgnoreOrientationRequest`, `screenshotWallpaper`. `screenshotWallpaper` is always denied (no wallpaper).
* **const** (40): `startViewServer`, `stopViewServer`, `isViewServerRunning`, `isKeyguardLocked`, `isKeyguardSecure`, `isSafeModeEnabled`, `getPreferredOptionsPanelGravity`, `registerWallpaperVisibilityListener`, `clearWindowContentFrameStats`, `getDockedStackSide`, `destroyInputConsumer`, `getCurrentImeTouchRegion`, `isWindowTraceEnabled`, `isTransitionTraceEnabled`, `isLayerTracing`, `getWindowingMode`, `getRemoveContentMode`, `shouldShowWithInsecureKeyguard`, `shouldShowSystemDecors`, `isEligibleForDesktopMode`, `getImeDisplayId`, `mirrorDisplay`, `mirrorWallpaperSurface`, `getSupportedDisplayHashAlgorithms`, `reparentWindowContextToDisplayArea`, `registerCrossWindowBlurEnabledListener`, `isTaskSnapshotSupported`, `getLetterboxBackgroundColorInArgb`, `isLetterboxBackgroundMultiColored`, `isGlobalKey`, `addToSurfaceSyncGroup`, `notifyScreenshotListeners`, `replaceContentOnDisplay`, `registerScreenRecordingCallback`, `getIgnoreOrientationRequest`, `getWindowContentFrameStats`, `verifyDisplayHash`, `snapshotTaskForRecents`, `transferTouchGesture`, `getApplicationLaunchKeyboardShortcuts`. Values: view server/keyguard/safe mode/trace/snapshot/blur/global key/sync group/
  screenshot listeners/recording: false or empty; `getPreferredOptionsPanelGravity` 0x51 (BOTTOM|CENTER_HORIZONTAL);
  `getDockedStackSide` -1; `getWindowingMode` 1 (fullscreen); `getRemoveContentMode` 0; `getImeDisplayId` 0;
  `getLetterboxBackgroundColorInArgb` opaque black; `reparentWindowContextToDisplayArea` true; nullable returns
  (`getWindowContentFrameStats`, `verifyDisplayHash`, `snapshotTaskForRecents`, `getApplicationLaunchKeyboardShortcuts`) null;
  `getCurrentImeTouchRegion` empty region; `mirrorWallpaperSurface` empty `SurfaceControl`.
* **ack** (63): `setConfigurationChangeSettingsForUser`, `setShellRootAccessibilityWindow`, `overridePendingAppTransitionMultiThumbFuture`, `overridePendingAppTransitionRemote`, `endProlongedAnimations`, `disableKeyguard`, `reenableKeyguard`, `exitKeyguardSecurely`, `addKeyguardLockedStateListener`, `removeKeyguardLockedStateListener`, `setSwitchingUser`, `showStrictModeViolation`, `setStrictModeVisualIndicatorPreference`, `refreshScreenCaptureDisabled`, `registerProposedRotationListener`, `setDeviceStateAutoRotateSetting`, `unregisterWallpaperVisibilityListener`, `registerSystemGestureExclusionListener`, `unregisterSystemGestureExclusionListener`, `requestAssistScreenshot`, `setRecentsVisibility`, `updateStaticPrivacyIndicatorBounds`, `setNavBarVirtualKeyHapticFeedbackEnabled`, `lockNow`, `registerPinnedTaskListener`, `registerDisplayFoldListener`, `unregisterDisplayFoldListener`, `startWindowTrace`, `stopWindowTrace`, `saveWindowTraceToFile`, `startTransitionTrace`, `stopTransitionTrace`, `setWindowingMode`, `setRemoveContentMode`, `setShouldShowWithInsecureKeyguard`, `setDisplayImePolicy`, `onNotificationShadeExpanded`, `syncInputTransactions`, `setLayerTracing`, `setDisplayWindowInsetsController`, `updateDisplayWindowRequestedVisibleTypes`, `updateDisplayWindowAnimatingTypes`, `showGlobalActions`, `setLayerTracingFlags`, `setActiveTransactionTracing`, `requestScrollCapture`, `holdLock`, `setDisplayHashThrottlingEnabled`, `detachWindowContext`, `unregisterCrossWindowBlurEnabledListener`, `setTaskSnapshotEnabled`, `registerTaskFpsCallback`, `unregisterTaskFpsCallback`, `setRecentsAppBehindSystemBars`, `captureDisplay`, `screenCapture`, `markSurfaceSyncGroupReady`, `registerDecorViewGestureListener`, `unregisterDecorViewGestureListener`, `registerTrustedPresentationListener`, `unregisterTrustedPresentationListener`, `unregisterScreenRecordingCallback`, `setGlobalDragListener`.
* Not marshallable by the generator, answered by the interceptor (11): `setConfigurationChangeSettingsForUser`, `overridePendingAppTransitionRemote`, `screenshotWallpaper`, `getWindowContentFrameStats`, `verifyDisplayHash`, `snapshotTaskForRecents`, `captureDisplay`, `screenCapture`, `registerTrustedPresentationListener`, `transferTouchGesture`, `getApplicationLaunchKeyboardShortcuts`.
* **stub**: none.

### IWindowSession (40 methods, one per client process)

* **rbwm** (16): `addToDisplay`, `addToDisplayAsUser`, `addToDisplayWithoutInputChannel`, `remove`, `relayout`, `relayoutAsync`, `outOfMemory`, `setInsets`, `finishDrawing`, `startMovingTask`, `finishMovingTask`, `updateRequestedVisibleTypes`, `setOnBackInvokedCallbackInfo`, `grantInputChannel`, `updateInputChannel`, `cancelDraw`.
  `addToDisplay*` -> reply int = rbwm code (`ADD_OKAY | FLAG_IN_TOUCH_MODE | FLAG_APP_VISIBLE`, or a negative `ADD_*`), the client end of a
  fresh `InputSocket` pair in a typed `InputChannel` (server end -> `InputHost::register_input_channel`; none with
  `INPUT_FEATURE_NO_INPUT_CHANNEL` or `addToDisplayWithoutInputChannel`), `WindowRelayoutResult` with `compatScale` non-zero,
  `syncSeqId` -1, `activeControls`, default merged configurations (three `new Configuration()`s: the framework reads three);
  error replies still carry a decodable default channel and result.
  `relayout` -> code, typed result (null when rbwm ignored a stale/foreign call), typed `SurfaceControl` of the provider's layer
  (empty for `Release`/none); `attrs` may be null. `finishDrawing` (oneway): marker + `JavaTransaction` + seq; the transaction is
  parked until rbwm's `ApplyPostDrawTransaction` effect hands it to `SurfaceProvider::apply_post_draw_transaction` (an unparsable
  transaction completes the draw without it; logged). `setOnBackInvokedCallbackInfo`: callback binder stored
  (`WindowService::back_callback/dispatch_back`) and recorded in rbwm. `grantInputChannel`/`updateInputChannel`/`remove(clientToken)`:
  embedded windows (`SurfaceControlViewHost`): channel pair per client token, rbwm `EmbeddedInput` effect -> `InputHost::embedded_input`.
* **adapter** (1): `getWindowId` (an `IWindowId` binder per window: `isFocused` from rbwm; focus observers are accepted, not notified).
* **const** (3): `dropForAccessibility` false, `moveFocusToAdjacentWindow` false, `performDrag` null token (drag and drop not served).
* **ack** (20): `reportDropResult`, `cancelDragAndDrop`, `dragRecipientEntered`, `dragRecipientExited`, `setWallpaperPosition`, `setWallpaperZoomOut`, `setShouldZoomOutWallpaper`, `setWallpaperDisplayOffset`, `sendWallpaperCommand`, `onRectangleOnScreenRequested`, `pokeDrawLock`, `updateTapExcludeRegion`, `updateAnimatingTypes`, `reportSystemGestureExclusionChanged`, `reportDecorViewGestureInterceptionChanged`, `reportKeepClearAreasChanged`, `grantEmbeddedWindowFocus`, `generateDisplayHash`, `clearTouchableRegion`, `notifyImeWindowVisibilityChangedFromClient`.
* Not marshallable by the generator or null-hostile, answered by the interceptor (8): `relayout`, `relayoutAsync`, `finishDrawing`,
  `performDrag`, `grantInputChannel`, `updateInputChannel`, `grantEmbeddedWindowFocus`, `setOnBackInvokedCallbackInfo`.
* **stub**: none.

### IWindow (16 methods; this crate is the caller, the app is the server)

Sent (all oneway, exactly `rbabi_window::session::build_*`): `resized` (from `ResizedCallback`; `reportDraw`, `syncSeqId`),
`insetsControlChanged` (controls with leashes; `Array.seq` strictly increasing per window), `showInsets`/`hideInsets`,
`moved`, `dispatchAppVisibility`, `closeSystemDialogs`, `requestAppKeyboardShortcuts`. Never sent: `executeCommand`,
`dispatchGetNewSurface`, `dispatchWallpaperOffsets/Command`, `dispatchDragEvent`, `dispatchWindowShown`, `requestScrollCapture`, `dumpWindow`.

### IDisplayManager (69 methods)

* **rbwm** (9): `getDisplayInfo`, `getDisplayIds`, `isUidPresentOnDisplay`, `registerCallback`, `registerCallbackWithEventMask`, `getStableDisplaySize`, `getWifiDisplayStatus`, `getBrightness`, `getBrightnessByUnit`. `getDisplayInfo` writes a null for an unknown/inaccessible display;
  `registerCallback*` keys by caller pid like the real service (CONNECTION events need MANAGE_DISPLAYS), callback death unregisters;
  `getWifiDisplayStatus` = unavailable/not scanning/not connected with an empty session info.
* **const** (17): `getPreferredWideGamutColorSpaceId`, `getOverlaySupport`, `areUserDisabledHdrTypesAllowed`, `getUserDisabledHdrTypes`, `getSupportedHdrOutputTypes`, `getHdrConversionMode`, `getHdrConversionModeSetting`, `getDisplayDecorationSupport`, `getMinimumBrightnessCurve`, `isMinimalPostProcessingRequested`, `getUserPreferredDisplayMode`, `getSystemPreferredDisplayMode`, `shouldAlwaysRespectAppRequestedMode`, `getRefreshRateSwitchingType`, `getHighestHdrSdrRatio`, `getDozeBrightnessSensorValueToBrightness`, `getDefaultDozeBrightness`, `getConnectionPreference`. `getPreferredWideGamutColorSpaceId` = 0 (sRGB); `getOverlaySupport` =
  `OverlayProperties::default_device()`; HDR: passthrough, no types; `getRefreshRateSwitchingType` 1; user/system preferred mode = the
  display's active mode; `getHighestHdrSdrRatio` 1.0; `getDisplayDecorationSupport` null.
* **perm** (37): `startWifiDisplayScan`, `stopWifiDisplayScan`, `connectWifiDisplay`, `disconnectWifiDisplay`, `renameWifiDisplay`, `forgetWifiDisplay`, `pauseWifiDisplay`, `resumeWifiDisplay`, `setUserDisabledHdrTypes`, `setAreUserDisabledHdrTypesAllowed`, `overrideHdrTypes`, `requestColorMode`, `setUserPreferredDisplayMode`, `resetUserPreferredDisplayMode`, `setShouldAlwaysRespectAppRequestedMode`, `setRefreshRateSwitchingType`, `setDisplayIdToMirror`, `enableConnectedDisplay`, `disableConnectedDisplay`, `requestDisplayPower`, `setConnectionPreference`, `requestDisplayModes`, `setTemporaryBrightness`, `setBrightness`, `setBrightnessByUnit`, `setTemporaryAutoBrightnessAdjustment`, `getBrightnessInfo`, `setHdrConversionMode`, `getBrightnessEvents`, `getAmbientBrightnessStats`, `setBrightnessConfigurationForUser`, `setBrightnessConfigurationForDisplay`, `getBrightnessConfigurationForDisplay`, `getBrightnessConfigurationForUser`, `getDefaultBrightnessConfiguration`, `getDisplayTopology`, `setDisplayTopology`. Brightness setters/`getBrightnessInfo` need CONTROL_DISPLAY_BRIGHTNESS and then use
  rbwm's model (the shell owns the backlight); wifi display, HDR/mode setters and connected-display calls need their
  signature permissions and are otherwise no-ops; `setHdrConversionMode`, `getBrightnessEvents`, `getAmbientBrightnessStats`, the
  brightness-configuration getters/setters and the display-topology calls are always denied (interceptor, `SecurityException`).
* **ack** (4): `resizeVirtualDisplay`, `releaseVirtualDisplay`, `setVirtualDisplayRotation`, `setVirtualDisplaySurface` (virtual displays are model-only: nothing renders into them).
* **stub** (1): `createVirtualDisplay` (`UnsupportedOperationException`: needs the `Surface`/`IGraphicBufferProducer` parcel and
  `VirtualDisplayConfig` marshalling, not modelled).

## 5. Tests (`cargo test -p rbsvc-window`, runs in the VM rig by default; they are self-contained)

* `src/*` unit tests (5): binder ids, interceptor, conversions.
* `tests/inproc.rs` (33): a fake app built from the generated proxies and rbabi-window readers calls the real `Remotable`s through
  `SpIBinder::Local` with `with_calling_identity`: process-start sequence (display + window manager), full window lifecycle
  (add / relayout / finishDrawing / resize / remove with replies decoded as the framework does), error codes, `GONE` relayout,
  finishDrawing with a transaction, foreign sessions, session kill, IME request/control/leash flow, back callback dispatch,
  `IWindowId`, task moves, embedded input channels, display callbacks with masks, rotation watchers and policy, permissions,
  animator scale, window contexts, display-window listener, add variants, requested sync, dead `IWindow`/callback peers, and the
  method-coverage sweeps (every supported method of the three interfaces is implemented, every generator-unsupported one is answered).
* `tests/golden.rs` (7): exact bytes of `openSession`, `addToDisplayAsUser`, `relayout`, `getDisplayInfo`, `getOverlaySupport`,
  `getWifiDisplayStatus`, ~45 small `IWindowManager`/`IDisplayManager` replies, the `IWindow` requests sent to apps, exception replies.
* `tests/concurrency.rs` (3): 12 sessions x 25 windows in threads with a shell thread resizing/rotating (layers created/destroyed once,
  focus events chained, per-window callback order), sessions killed while their apps are busy, ordering under contention.
* `tests/e2e.rs` (3, real binder device, rbsm as context manager): registration through `install`, the whole conversation across two
  `ProcessState`s (callbacks, `InputChannel` fd and `SurfaceControl` leash crossing the driver, back callback), a re-exec'd client at uid
  10100 SIGKILLed (session, windows, input channel, layers, display callback, rotation watcher cleaned), 8 client threads.

## 6. Deliberately different

* `addToDisplay*` returns three default `Configuration`s (as `new MergedConfiguration()`), not the window's: the app takes its
  first configuration from the first `relayout` (rbwm.md "the config is empty on add").
* `WindowRelayoutResult` crosses the generated code as `WindowRelayoutResult<ConfigBlob>`; this crate serialises the
  `rbabi_app::Configuration`s itself (`convert::merged_blob`). Global/merged are complete configurations (touchscreen finger, no
  keyboard, no navigation, sRGB, locale list from rbwm, compat sizes = real sizes), the override keeps undefined fields undefined
  (`fontScale` 0, density 0, ...).
* `WindowService::with_wm` is the only way rbwm is mutated from outside; rbwm's `Host` trait is not used (effects are executed
  by `Core`, shell-visible ones forwarded to `ShellHost::on_effect`).
* Forced display size/density, wallpaper, drag and drop, wifi/virtual displays, keyguard, screen capture, scroll capture, display
  hashes, task snapshots: acknowledged or refused (section 4), never modelled.
* `registerProposedRotationListener` returns the current rotation and drops the listener (the shell's sensor policy proposes rotations
  through `ShellHost`/rbwm, not through app-visible listeners).
* `hideTransientBars` (oneway) and `closeSystemDialogs`: silently ignored for callers without STATUS_BAR / INTERNAL_SYSTEM_WINDOW.
* A toast's timeout runs on a short-lived thread unless `Deps::auto_toast_timeout` is false.

## 7. UNVERIFIED

* Reply of a failed `addToDisplay*` (negative code): stock leaves the out parameters at their server-side defaults; we write an
  empty `InputChannel` and a default `WindowRelayoutResult` (compat scale 1). The Java client ignores them for negative codes.
* `finishDrawing` marshalling (AIDL non-null marker, then `Transaction.writeToParcel`'s own `1`): derived from the AIDL Java backend
  rules and `rbabi-window`'s `JavaTransaction`; not captured from a real app.
* `InputChannelCore` marker (inherited from rbabi-window), `OverlayProperties` element markers, `setOnBackInvokedCallbackInfo`
  layout (`OnBackInvokedCallbackInfo.writeToParcel`: callback binder, priority, isAnimationCallback, overrideBehavior, read from the Java
  source) and the `InputTransferToken` layout (one strong binder, from `gui/InputTransferToken.h`).
* Whether apps need `onDisplayAdded/Removed` on `IDisplayWindowListener` (only `onDisplayConfigurationChanged` is sent).
* Predictive back: only `onBackInvoked` is delivered (no `onBackStarted`/progress); animation callbacks (`isAnimationCallback`) may expect them.
* `getPreferredWideGamutColorSpaceId` = sRGB: the OnePlus 6T panel profile is not read.
* Death cookies of `IWindow`/callback binders under a real driver were exercised for the session callback and `IWindow` of a killed
  process (e2e) but not for individually dying objects (a process cannot kill a single binder object).
* The `tools/gen-aidl.sh` output was not regenerated: the proposed `map.cfg` line in the report is untested.
