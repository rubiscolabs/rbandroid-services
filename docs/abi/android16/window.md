# Android 16 QPR2: the window conversation (IWindowManager / IWindowSession / IWindow / input / display)

Scope: what a Rust service that replaces `system_server`'s window manager, input dispatcher and
display manager must say to the **real, unmodified app framework** (`ViewRootImpl`,
`WindowManagerGlobal`, `DisplayManagerGlobal`, libgui, libinput). Everything is read from
`android/src/frameworks_base` and `android/src/frameworks_native` (branch `android16-qpr2-release`);
`file:line` references are into those trees. Wire types are implemented and golden-tested in
`crates/rbabi-window` (`cargo test -p rbabi-window`, 69 tests). The SurfaceFlinger half
(creating/placing the layers) is in `surfaceflinger-client.md`.

Rust map: `layout_params` (WindowManager.LayoutParams), `insets` (InsetsState/Source/SourceControl/
FrameProvider, DisplayCutout, RoundedCorners, DisplayShape, PrivacyIndicatorBounds, ImeTracker.Token),
`relayout` (ClientWindowFrames, MergedConfiguration, ActivityWindowInfo, WindowRelayoutResult,
WindowContextInfo), `surface` (SurfaceControl, InputChannel), `input_message` (InputMessage + socket),
`display` (DisplayInfo and members, OverlayProperties), `geometry` (Insets, Region), `session`
(request readers / reply writers / IWindow request builders), `codes` (transaction codes), `util`
(`writeString8`, typed arrays with null elements, `writeValue` length prefix, AIDL struct framing).

## 0. Wire rules that bite

* **Every strong binder is 28 bytes**: a 24-byte `flat_binder_object` plus an int32 stability level
  (`Parcel::finishFlattenBinder`, libs/binder/Parcel.cpp:224; null = 0, local system binder = 12 =
  `Stability::Level::SYSTEM`). Java's `writeStrongBinder` goes through the same code. `rbbinder` now
  does this; all goldens in this crate are built from `util::binder_words()`. A binder written with
  stability 0 for a non-null object is rejected by the reader (`Stability::setRepr`: "Can only set
  known stability").
* Java `writeString`/`readString` = String16 (int32 UTF-16 length, -1 null, NUL, pad 4).
  `writeString8` = UTF-8 (int32 byte length, bytes, NUL, pad): used by DisplayInfo, DisplayShape,
  ImeTracker.Token, CharSequence titles. `writeBoolean`/`writeByte` = a whole int32.
* AIDL (Java backend) call: request = interface token + `in` params; parcelable params are
  `int32 1 + writeToParcel` (0 if null); **`out` params are absent from the request**. Reply =
  `int32 0` (no exception) + return value + each `out` param as `int32 1 + data` (`0` = null). Oneway
  calls have no reply. Interface descriptors equal the AIDL names (`android.view.IWindowSession`, ...).
* Transaction codes = 1 + index in the .aidl (`codes.rs`, generated from the files; `IWindowSession`
  40 methods, `IWindow` 16, `IWindowManager` 160, `IDisplayManager` 69).
* Java `Rect` = 4 ints (no marker); `writeTypedObject(rect)` adds the 0/1 marker;
  `android.graphics.Region` = NDK `writeVector<int32>` of its rectangles (libs/hwui/jni/Region.cpp:231,
  a *different* format from libui's `Region::flatten`); `Insets` = 4 ints.
* `Parcel.writeParcelable(p)` = class name String16 then data (null = String16 -1);
  `writeValue(parcelable)` = `4`, int32 payload length, class name, data (`DisplayInfo` uses both).
* `Configuration` is **not** in this crate: `MergedConfiguration<C>` / `WindowRelayoutResult<C>` /
  `WindowContextInfo<C>` are generic over it. `ConfigBlob` writes pre-serialised
  `Configuration.writeToParcel` bytes verbatim and refuses reads. Integrator: use
  `MergedConfiguration<rbabi_app::Configuration>`; `Configuration` must write/consume exactly
  `Configuration.writeToParcel` (incl. its `WindowConfiguration`, bounds, rotation, windowingMode...).
  `MergedConfiguration` = global, override, merged, three Configurations back to back, no markers.

## 1. The conversation, in order

Actors: app process (ART + framework.jar), rbserver (Rust), SurfaceFlinger. Service names looked up
by the app in servicemanager: `"window"` (IWindowManager), `"display"` (IDisplayManager).

### 1.1 Process / Context start (before any window)

1. `ActivityThread` (ActivityThread.java:4590, :4694) calls `DisplayManagerGlobal.getInstance()` and
   `WindowManagerGlobal.initialize()` (= `getWindowManagerService()`): `ServiceManager.getService("window")`.
2. `DisplayManagerGlobal` constructor (DisplayManagerGlobal.java:176): **`IDisplayManager.getPreferredWideGamutColorSpaceId()`**
   -> int = `ColorSpace.Named` ordinal (`SRGB` = 0, `DISPLAY_P3` = 7; the server's `mWideColorSpace.getId()`);
   **`getOverlaySupport()`** -> `OverlayProperties` (`display::OverlayProperties::default_device()` is what
   libgui's `createDefault` gives: RGBA_8888/BT709/sRGB/full-range, mixed colour spaces).
3. `WindowManagerGlobal.getWindowManagerService()` (WindowManagerGlobal.java:204): unless aconfig
   `com.android.window.flags.current_animator_scale_uses_shared_memory` is on (it is a READ_WRITE flag
   absent from the image's aconfig_flags.pb, i.e. default off: no `ApplicationSharedMemory` needed) it calls **`IWindowManager.getCurrentAnimatorScale()`** -> float (1.0).
4. First `Display`/`Resources` use: **`IDisplayManager.getDisplayInfo(int displayId)`** -> typed
   `DisplayInfo` (`1` + data; `0` = no such display, becomes null) -- `DisplayInfo::simple(...)` builds a valid one;
   its `PropertyInvalidatedCache` is bypassed when the `cache_key.display_info` system property is unset
   (nonce 0 is a "reserved nonce": PropertyInvalidatedCache.java:1653, so no stale-cache concern).
   First successful `getDisplayInfo` triggers **`registerCallbackWithEventMask(IDisplayManagerCallback, long mask)`**
   (DisplayManagerGlobal.java:595); keep that binder: `onDisplayEvent(displayId, event)` (oneway; events
   `display::display_event::{ADDED=1, CHANGED=2, REMOVED=3, BRIGHTNESS_CHANGED=4, REFRESH_RATE_CHANGED=5}`)
   must be sent when DisplayInfo changes (rotation, size, density, state). Also seen:
   `getDisplayIds(bool includeDisabled)` -> `int[]` (`writeIntArray`), `isUidPresentOnDisplay(uid, displayId)` -> bool,
   `getStableDisplaySize()` -> typed `Point`. Brightness / HDR / virtual-display / wifi-display calls are
   only made on demand: answer `UNKNOWN_TRANSACTION` or a benign default.
5. `WindowManagerImpl.getCurrentWindowMetrics` / `getMaximumWindowMetrics` (WindowMetricsController.java:117,138):
   **`getWindowInsets(int displayId, IBinder token, out InsetsState)`** (reply `0`, then typed `InsetsState`) and
   **`getPossibleDisplayInfo(int displayId)`** -> `List<DisplayInfo>` (`writeTypedList`: int n + (1 + data) each).
6. Window contexts (`WindowTokenClientController`, WindowTokenClientController.java:115..173):
   `attachWindowContextToDisplayArea/ToWindowToken/ToDisplayContent(IApplicationThread, IBinder clientToken, ...)` ->
   `@nullable WindowContextInfo` (`relayout::WindowContextInfo`: typed Configuration + displayId), and
   `detachWindowContext` (oneway); `isInTouchMode(displayId)` -> bool; `watchRotation(IRotationWatcher, displayId)` ->
   int rotation; `isRotationFrozen()`. Activities use their ATMS token and do not need these at launch.

### 1.2 `addView`: the window appears

`ActivityThread.handleResumeActivity` -> `WindowManagerImpl.addView(decor, LayoutParams)` ->
`WindowManagerGlobal.addView` -> `new ViewRootImpl` -> `ViewRootImpl.setView` (ViewRootImpl.java:1511).

1. `WindowManagerGlobal.getWindowSession()` (WindowManagerGlobal.java:233): **`IWindowManager.openSession(IWindowSessionCallback)`**
   (code 4). Reply: `0` + strong binder of the server's `IWindowSession` (`session::write_open_session_reply`). One
   session per app process; the callback (`onAnimatorScaleChanged(float)`, oneway) is kept for animator-scale changes.
   The session's identity (calling uid/pid) is what the server must use for permission/ownership decisions.
2. `setView` builds an empty `InputChannel` (unless `inputFeatures & INPUT_FEATURE_NO_INPUT_CHANNEL`), a
   `WindowRelayoutResult addResult` (default-constructed: compatScale 1, seq `MIN_VALUE`) and calls
   **`IWindowSession.addToDisplayAsUser(IWindow window, in LayoutParams attrs, int viewVisibility, int layerStackId /* = displayId */, int userId, int requestedVisibleTypes, out InputChannel, out WindowRelayoutResult)`**
   (code 2; `addToDisplay` = 1 has no userId, `addToDisplayWithoutInputChannel` = 3 has neither userId,
   requestedVisibleTypes nor InputChannel). Parse with `session::AddToDisplayArgs::read`.
   *The `IWindow` binder is the window's key* (`mWindowMap.containsKey(client.asBinder())` -> `ADD_DUPLICATE_ADD`);
   `attrs.token` is the activity token (or parent window's IWindow for sub-windows, or the window-context token).
3. Reply (`session::write_add_to_display_reply`): `0`, `int res`, typed `InputChannel`, typed `WindowRelayoutResult`.
   * `res` = `add_result::OKAY` OR-ed with `FLAG_IN_TOUCH_MODE (1)` | `FLAG_APP_VISIBLE (2)`; negative = error code
     (`ADD_BAD_APP_TOKEN` -1 ... `ADD_INVALID_USER` -11, mapped to `BadTokenException` etc., ViewRootImpl.java:1679).
     `-6 ADD_STARTING_NOT_NEEDED` silently returns. The app reads `FLAG_IN_TOUCH_MODE` into `mAddedTouchMode`
     (decides whether the first focus is touch-mode) and `FLAG_APP_VISIBLE` into `mAppVisible`.
   * InputChannel: the **client** end of a fresh socketpair + the shared connection token (section 3).
   * WindowRelayoutResult as `WindowManagerService.addWindowInner` fills it (WindowManagerService.java:2050..2075):
     `insetsState` (the full state for this window: display frame, cutout, rounded corners, sources),
     `activeControls` (empty `Array` is fine; null `controls` + seq `MIN_VALUE`), `frames.attachedFrame` (null unless
     sub-window), **`frames.compatScale` (must be non-zero: `ViewRootImpl` computes `1 / compatScale`)**, `syncSeqId`
     (the window's seq counter; the app does `mSeqId = max(syncSeqId, mSeqId)`). `frames.frame`, configuration stay
     default: the app computes provisional frames itself (`WindowLayout.computeFrames`) until its first relayout.
4. The app now builds `WindowInputEventReceiver(inputChannel)` (so the channel must be live), `registerListeners`
   (DisplayManager listener), accessibility setup, and `requestLayout()` -> first traversal.

### 1.3 First traversal: `relayout`

**`IWindowSession.relayout(IWindow, in LayoutParams attrs (nullable), int requestedWidth, int requestedHeight, int viewVisibility, int flags, int seq, int lastSyncSeqId, out @nullable WindowRelayoutResult, out SurfaceControl)`**
(code 5; `relayoutAsync` = 6 is the same without outs and oneway, used when only attributes change). Parse with
`RelayoutArgs::read`; reply `0`, `int result`, typed `WindowRelayoutResult`, typed `SurfaceControl`
(`write_relayout_reply`). `flags` = `RELAYOUT_INSETS_PENDING (1)`.

Server duties (WindowManagerService.relayoutWindow, :2444..2850):
* apply `attrs` if non-null (the app resends them when `ViewRootImpl.mWindowAttributesChanged`);
* if `viewVisibility == VISIBLE` and the window should show: create (first time) / return the window's
  `SurfaceControl` (`relayout_res::FIRST_TIME` on the first one, `SURFACE_CHANGED` when the leash is new,
  `SURFACE_RESIZED` when the size changed). Otherwise write `SurfaceControl::empty()` (the app treats an
  invalid control as "surface destroyed" and destroys its BLAST queue);
* `result.frames`: `frame` (window rect in display coordinates, the app uses it for layout and for the surface
  size via `WindowLayout.computeSurfaceSize`), `displayFrame`, `parentFrame`, `compatScale`, `seq`;
* `result.mergedConfiguration`: the window's merged `Configuration` (bounds, `windowConfiguration`, density, orientation...);
  the app applies it with `performConfigurationChange` when it differs from the last one;
* `result.insetsState`, `activeControls`, `activityWindowInfo` (null unless activity-embedding), `syncSeqId`
  (`-1` = no sync wanted; or a value larger than the app's `lastSyncSeqId` to request a sync draw, see 1.5);
* return bits: `FIRST_TIME (1)`, `SURFACE_CHANGED (2)`, `SURFACE_RESIZED (4)`, `CANCEL_AND_REDRAW (8)`
  (tells the app to discard this layout and wait for a `resized`: only with the seq protocol).

What the app then does with the SurfaceControl (ViewRootImpl.relayoutWindow, :9740 ff.): `setTransformHint`,
`updateBlastSurfaceIfNeeded` -> `new BLASTBufferQueue(name, sc, w, h, format)` which, through the SurfaceControl's embedded
`ISurfaceComposerClient` binder, creates a **child layer `[BBQ] <name>`** under the SurfaceControl's layer handle and
`Transaction.apply()`s buffers on it itself, straight to SurfaceFlinger. **The server never touches the app's buffers.**
Hence the layer in the SurfaceControl must have been created through a connection the server owns and must be
parented/placed by the server (`surfaceflinger-client.md` section 3).

### 1.4 Steady state

* Window moves/resizes/rotates/config changes: server computes new frames and sends **`IWindow.resized`** (below).
  The app also calls `relayout` itself whenever its own measure/visibility changes.
* IME and system-bar insets: app -> server `updateRequestedVisibleTypes(IWindow, int types, @nullable Token)` (oneway,
  code 27) records what the app wants visible; server -> app `insetsControlChanged` carrying `InsetsSourceControl`s
  (with leashes) lets the app animate the IME/bars; `showInsets`/`hideInsets` ask the app to show/hide.
* Touch region / content insets: `setInsets(IWindow, touchableInsets, contentInsets, visibleInsets, Region)` (oneway,
  code 8) is called only when the window installs an internal-insets listener (IME, popups). `SetInsetsArgs::read`.
* `updateAnimatingTypes`, `reportSystemGestureExclusionChanged`, `reportKeepClearAreasChanged`,
  `reportDecorViewGestureInterceptionChanged`, `updateTapExcludeRegion`, `setOnBackInvokedCallbackInfo`,
  `notifyImeWindowVisibilityChangedFromClient`, `onRectangleOnScreenRequested`: all oneway notifications: ignorable.
  (`setOnBackInvokedCallbackInfo` carries the app's predictive-back `IOnBackInvokedCallback` binder: if the shell
  wants a Back gesture to reach apps that registered one, call that binder instead of sending `KEYCODE_BACK`;
  UNVERIFIED which behaviour apps that registered a callback show when only a key event arrives.)
* Non-oneway calls that need a valid reply even when unimplemented: `remove(IBinder)` (void), `outOfMemory` (bool, false),
  `performDrag` (IBinder, null), `dropForAccessibility`/`startMovingTask`/`cancelDraw`/`moveFocusToAdjacentWindow` (bool,
  false), `getWindowId` (IBinder), `pokeDrawLock`/`clearTouchableRegion`/`grantEmbeddedWindowFocus` (void),
  `grantInputChannel` (nullable InputChannel). A void non-oneway reply is just `int32 0`.

### 1.5 `IWindow` callbacks (server -> app; `IWindow` is a `oneway interface`)

Build with `session::build_*`, transact on the `IWindow` binder with `FLAG_ONEWAY`.

| code | method | payload | needed? |
|---|---|---|---|
| 2 | `resized(WindowRelayoutResult, reportDraw, forceLayout, displayId, syncWithBuffers, dragResizing)` | `build_resized` | **yes** after any server-initiated frame/config/insets/display change; not needed for the first layout (relayout returns everything). `reportDraw` (legacy) or `seqId > mSeqId` (seq mode) makes the app draw and `finishDrawing`. Ignored by the app when nothing changed (ViewRootImpl.java:2365). In 16 the system_server delivers it wrapped in a `WindowStateResizeItem` through `IApplicationThread.scheduleTransaction`; the direct call works too (`W.resized` takes the `!isFromResizeItem` path and posts `MSG_RESIZED`). |
| 3 | `insetsControlChanged(InsetsState, InsetsSourceControl.Array)` | `build_insets_control_changed` | required for IME/system-bar control and animations; without it the app keeps its last state (apps still work, no IME show animation, `WindowInsetsController` no-ops). `Array.seq` must increase. |
| 4 / 5 | `showInsets / hideInsets(int types, @nullable ImeTracker.Token)` | `build_show_hide_insets` | required for IME show/hide requested from the system side (InputMethodManager -> server -> app). |
| 6 | `moved(x, y)` | `build_moved` | optional (cosmetic `onWindowMoved`). |
| 7 | `dispatchAppVisibility(bool, seqId)` | `build_dispatch_app_visibility` | recommended when a window becomes invisible/visible without a relayout (pauses traversals/rendering). |
| 8 | `dispatchGetNewSurface()` | `build_no_arg` | legacy: sets `mNewSurfaceNeeded`; optional. |
| 9 | `closeSystemDialogs(String)` | `build_close_system_dialogs` | optional ("homekey"/"recentapps" dismisses dialogs). |
| 10, 11 | `dispatchWallpaperOffsets/Command` | | **never**: the framework's `W` bodies are empty. |
| 12 | `dispatchDragEvent(DragEvent)` | | only for drag and drop (DragEvent parcel not implemented). |
| 13 | `dispatchWindowShown()` | `build_no_arg` | optional (`onWindowShown` hooks). |
| 1, 14, 15, 16 | `executeCommand`, `requestAppKeyboardShortcuts`, `requestScrollCapture`, `dumpWindow` | | debug/features: not needed. |

Note: there is **no** `windowFocusChanged` / `dispatchPointerCaptureChanged` in 16: focus, touch mode and pointer capture
travel in the input channel (section 3).

### 1.6 Drawing and `finishDrawing`

`IWindowSession.finishDrawing(IWindow, in SurfaceControl.Transaction postDrawTransaction, int seqId)` (oneway, code 9) is
sent only if the server asked for a synchronised draw: legacy mode, when `relayout` returned `syncSeqId > 0`/`reportDraw` was
true; seq mode (`com.android.window.flags.always_seq_id_layout`, READ_WRITE and absent from the image's aconfig_flags.pb: default off, so the app uses the legacy protocol; ViewRootImpl.java:792), whenever the seqId the
server sent is newer than the app's. A server that never requests a sync (`syncSeqId = -1`, `reportDraw = false`) never
receives `finishDrawing`: the app just commits buffers to its BLAST child, which SurfaceFlinger composes as soon as the
parent chain is visible. **Minimal viable policy**: show the window layer in the relayout that returned the surface; accept
the app's first frame whenever it lands. **Correct policy** (no flash of empty window, atomic resize): request a sync
(`syncSeqId > lastSyncSeqId` in relayout, or `resized(reportDraw=true)`), then on `finishDrawing` read the Transaction
(`sf::JavaTransaction::read`, `into_state_for_apply`) and apply it in the same SurfaceFlinger transaction in which you
show/move the window layer (`surfaceflinger-client.md` section 5). The `Transaction` parcel (`1` + TransactionState + ...) can
be null (`0`).

### 1.7 Removal

`IWindowSession.remove(IBinder clientToken)` (code 4, **not** oneway) with `clientToken = IWindow.asBinder()`
(ViewRootImpl.java:6709). Server: drop the window, hide+reparent/release its layer, close **its server end** of the input
socketpair (the client end then sees `EPOLLHUP`; the consumer just stops: InputConsumerNoResampling.cpp:232), unregister the
`IWindow` death recipient. The app disposes its end afterwards. If the app process dies, the session binder dies: tear down all its windows.

## 2. Parcel formats (all golden-tested)

| Java class | Rust | layout (fields in wire order) |
|---|---|---|
| `WindowManager.LayoutParams` WindowManager.java:5255 | `layout_params::LayoutParams` | width, height, x, y, type, flags, privateFlags, softInputMode, layoutInDisplayCutoutMode, gravity, horizontalMargin f, verticalMargin f, format, windowAnimations, alpha f, dimAmount f, screenBrightness f, buttonBrightness f, rotationAnimation, token (binder), mWindowContextToken (binder), packageName (String16), title (CharSequence: kind int 1 + String8), screenOrientation, preferredRefreshRate f, preferredDisplayModeId, preferredMinDisplayRefreshRate f, preferredMaxDisplayRefreshRate f, systemUiVisibility, subtreeSystemUiVisibility, hasSystemUiListeners, inputFeatures, userActivityTimeout L, surfaceInsets l t r b, hasManualSurfaceInsets, receiveInsetsIgnoringZOrder, preservePreviousSurfaceInsets, accessibilityIdOfAnchor L, accessibilityTitle (CharSequence), mColorMode, hideTimeoutMilliseconds L, insetsFlags.appearance, insetsFlags.behavior, mFitInsetsTypes, mFitInsetsSides, mFitInsetsIgnoringVisibility, preferMinimalPostProcessing, mBlurBehindRadius, mWallpaperTouchEventsEnabled, providedInsets (typed array of InsetsFrameProvider), forciblyShownTypes, paramsForRotation (typed array of LayoutParams, recursive), mDisplayFlags, mDesiredHdrHeadroom f, **[gate toolkit_set_frame_rate_read_only: mFrameRateBoostOnTouch, mIsFrameRatePowerSavingsBalanced]** |
| `InsetsState` InsetsState.java:859 | `insets::InsetsState` | displayFrame (Rect), DisplayCutout wrapper, roundedCorners (typed), roundedCornerFrame (Rect), privacyIndicatorBounds (typed), displayShape (typed), seq, int n + typed `InsetsSource` x n (ascending id) |
| `InsetsSource` :806 | `InsetsSource` | id, type, frame (Rect), 0/1 + visibleFrame, visible, flags, sideHint, typed array boundingRects, 0/1 + attachedInsets |
| `InsetsSourceControl` :196 / `.Array` :391 | `InsetsSourceControl(Array)` | id, type, typed SurfaceControl leash, initiallyVisible, typed Point surfacePosition, typed Insets insetsHint, skipAnimationOnce, typed ImeTracker.Token; Array = typed array + seq |
| `InsetsFrameProvider` | `InsetsFrameProvider` | id, source, flags, typed Insets, typed array InsetsSizeOverride (windowType, typed Insets), typed Rect arbitrary, typed Insets minimal, typed array Rect bounding |
| `DisplayCutout.ParcelableWrapper` DisplayCutout.java:1454 | `CutoutParcel` | -1 null / 0 `NO_CUTOUT` singleton / 1 + typed safeInsets, typed array 4 bounds, typed waterfall Insets, 4 ints (display w/h, physical w/h), density f, spec (String16), rotation, scale f, physicalPixelDisplaySizeRatio f, int[] sideOverrides |
| `RoundedCorners` / `RoundedCorner` | | 0 if equal to `NO_ROUNDED_CORNERS`, else 1 + typed array of 4 (position, radius, center x, y) |
| `DisplayShape`, `PrivacyIndicatorBounds` | | spec String8, w, h, ratio f, rotation, offsetX, offsetY, scale f; typed array of 4 (nullable Rect) + rotation |
| `ClientWindowFrames` ClientWindowFrames.java:97 | `relayout::ClientWindowFrames` | frame, displayFrame, parentFrame (Rects), typed attachedFrame, isParentFrameClippedByDisplayCutout, compatScale f, seq |
| `WindowRelayoutResult` | `WindowRelayoutResult<C>` | frames, mergedConfiguration, insetsState, typed activeControls, syncSeqId, typed ActivityWindowInfo |
| `ActivityWindowInfo` | | isEmbedded, taskBounds, taskFragmentBounds |
| `SurfaceControl` + libgui | `surface::SurfaceControl` | width, height, 0/1; then client binder, handle binder, layerId, name (String16), transformHint u, width u, height u, format u |
| `InputChannel` + `InputChannelCore` | `surface::InputChannel` | 0 (unset) or 1 + AIDL struct {name String16, 1, ParcelFileDescriptor{0, fd}, token binder} |
| `DisplayInfo` DisplayInfo.java:636 | `display::DisplayInfo` | see file (65 fields); `address`, `deviceProductInfo`, `frameRateCategoryRate`, `hdrCapabilities` via `writeParcelable` (class names in `display.rs`), `thermalRefreshRateThrottling` via SparseArray of `writeValue` parcelables |
| `Display.Mode`, `HdrCapabilities`, `DisplayAddress`, `DeviceProductInfo`, `FrameRateCategoryRate`, `RefreshRateRange` | `display::*` | per file |

Not implemented here (no known app<->WM traffic needed for a first pass): `DragEvent`, `ClipData`, `OnBackInvokedCallbackInfo`,
`WindowContainerToken`/`SurfacePackage`/`ISurfaceControlViewHost` (embedded windows), `WindowInfo`-style accessibility types,
`Configuration`, `Bundle`, `RemoteCallback`, `DisplayHash`.

## 3. Input

### 3.1 Channel creation

`addToDisplay*` must return an InputChannel built like `InputChannel::openInputChannelPair(name)`
(libs/input/InputTransport.cpp:358): `socketpair(AF_UNIX, SOCK_SEQPACKET)`, `SO_SNDBUF`/`SO_RCVBUF` = 32 KiB on both ends,
both non-blocking, **one shared token** (`new BBinder()`; any binder object that stays alive on the server) in both ends.
The server keeps the server end (`input_message::InputSocket::open_pair()` returns `(server, client)`) and sends the client
end (fd dup + token) in the reply (`InputChannel::new(name, fd, token)`; the parcel dups the fd, then drop the local copy of the
client end). The name is the window name (`"<title>"`; shown in logs/ANR traces only). The token is how the original
`InputManagerService` identifies windows (`mInputToWindowMap`): keep a `token -> window` map if you want to correlate.

### 3.2 `InputMessage` (what travels over the socket)

Header 8 bytes (`u32 type, u32 seq`), body 8-aligned; **sent length = header + body.size()** (a motion event is cut after its
`pointerCount` pointers; the receiver rejects any other length, `InputMessage::isValid`). Types `KEY 0, MOTION 1, FINISHED 2,
FOCUS 3, CAPTURE 4, DRAG 5, TIMELINE 6, TOUCH_MODE 7`. Full byte layout and golden tests: `input_message.rs` module doc. **`crates/rbinput/src/transport.rs` is the authoritative implementation** (InputMessage/InputChannel/InputPublisher, StructLayout-asserted); `rbabi-window::input_message` is a standalone mirror kept byte-identical by a test that compares both encoders over random motion/key/finished/timeline messages (rbinput is a dev-dependency only; no cycle). Prefer rbinput's types in the server. Sizes:
Key 104, Motion 168 + 144 n (n = 1..=16 pointers), Finished 24, Focus/Capture/TouchMode 16, Drag 24, Timeline 32;
`sizeof(InputMessage)` = 2472. Padding must be zero and **PointerCoords values beyond `popcount(bits)` zero**
(`getSanitizedCopy`, InputTransport.cpp:181). `PointerCoords.bits` is **MSB-first** (`BitSet64::valueForBit(n) = 0x8000000000000000 >> n`, utils/BitSet.h): axis n (X 0, Y 1, PRESSURE 2, SIZE 3, TOUCH_MAJOR 4 ...) is bit `0x8000000000000000 >> n`, so X|Y = `0xC000000000000000`; the float values are packed in ascending axis order. Always include X and Y. (An LSB-first encoding makes the app read every axis as 0.)

### 3.3 Publishing (server -> app), `InputPublisher` semantics

* `publishKeyEvent/publishMotionEvent`: `seq` must be **non-zero** (else `BAD_VALUE`) and **unique among the unfinished
  messages of that channel**: the app's consumer keeps `mConsumeTimes[seq]` and aborts on a duplicate
  (`LOG_ALWAYS_FATAL_IF(!inserted, "Already have a consume time for seq")`, InputConsumerNoResampling.cpp:417). A global
  counter skipping 0 works. Focus/capture/drag/touch-mode messages carry a seq too (use the same counter).
* `eventId` should be unique (`IdGenerator`: 2 source bits + 30 random bits); `hmac` may be 32 zero bytes unless the
  app calls `InputManager.verifyInputEvent` (then it must be HMAC-SHA256 under a key the server also uses to verify).
* Motion: `transform` maps display coordinates to the window's (for a window at (x0, y0), scale 1: `dsdx = dtdy... = 1`,
  `tx = -x0`, `ty = -y0`; fields `dsdx, dtdx, dtdy, dsdy, tx, ty`), `raw_transform` = display orientation transform (identity for
  rotation 0). `x/yPrecision` = 1.0 for touch, `x/yCursorPosition` = NaN when no cursor. `classification` 0, `edgeFlags` 0.
  `downTime` = time of the ACTION_DOWN; `eventTime` in ns, `CLOCK_MONOTONIC`. Pointer ids 0..31.
  Action encoding: `DOWN 0, UP 1, MOVE 2, CANCEL 3, POINTER_DOWN 5 | idx << 8, POINTER_UP 6 | idx << 8, HOVER_MOVE 7 ...`.
  `flags`: `AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED = 1` when another window covers part of the touched point, etc.
  `source`: `0x1002` touchscreen, `0x2002` mouse, `0x101` keyboard.
* A whole gesture goes to the window that got the DOWN (until UP/CANCEL); send `ACTION_CANCEL` if it is removed or loses the touch.
* Key: `action 0/1`, `keyCode` (AKEYCODE_*), `scanCode`, `metaState`, `repeatCount`, `flags` (`FLAG_FROM_SYSTEM 8` etc.),
  `deviceId` (-1 virtual keyboard).
* Focus: send `Focus{eventId, hasFocus}` to the **old** window with `false` and to the new one with `true` (ViewRootImpl turns it
  into `windowFocusChanged`, ViewRootImpl.java:10844 `onFocusEvent`), and `TouchMode{isInTouchMode}` when the mode changes
  (`onTouchModeChanged`); `Capture{pointerCaptureEnabled}` for pointer capture.
* Backpressure: `send` is `MSG_DONTWAIT`; a full socket returns `WOULD_BLOCK` and the message is **not** queued: retry after the
  app's next Finished (the ANR timer, 5 s default = `WindowInfo.dispatchingTimeout`, is the server's job, not the app's).
  A closed peer returns `DEAD_OBJECT` (`EPIPE/ECONNRESET`).

### 3.4 What the app answers

* `Finished{handled, consumeTime}` with the `seq` of the event (one per event; batched ACTION_MOVEs each get theirs). `handled = false`
  for a key means "do default handling" (e.g. fallback actions, system Back). Always `seq != 0`.
* `Timeline{eventId, gpuCompletedTime, presentTime}` (seq 0): after a frame containing an input event is presented; optional to
  consume (`presentTime > gpuCompletedTime` or the message is invalid). Used for input latency metrics only.
* Both are read with `InputSocket::receive_message` (poll the fd for `POLLIN`).

### 3.5 Does a Rust server need `WindowInfo` / `setInputWindowInfo`?

No, if it replaces `InputManagerService` entirely. `InputDispatcher` is not a separate process: it lives inside `system_server`
(`libinputflinger` loaded by `InputManagerService`), registered as SurfaceFlinger's `WindowInfosListener`. Window geometry reaches it
from `SurfaceControl.Transaction.setInputWindowInfo(sc, InputWindowHandle)` -> `layer_state_t::windowInfo` (`eInputInfoChanged`,
needs `ACCESS_SURFACE_FLINGER`: layer_state_t::sanitize strips it otherwise, LayerState.cpp:568). A Rust input stack that already knows
every window's frame, z-order, touchable region and flags can hit-test and `send` to the channels itself; SurfaceFlinger then needs
nothing (`sf::WindowInfo::default()` serialises to a lone `0`). Reasons to still call it: `SurfaceFlinger` computes occlusion/
`TRUSTED_OVERLAY` info, screenshots of secure layers, and other clients of the `WindowInfosListener` (accessibility,
`InputMonitor`s) read it. Fields are implemented in `sf::WindowInfo` should that be wanted.
The Rust server also owns evdev reading (InputReader), key layout/charmaps, key repeat, pointer acceleration and IME routing
(IME windows get key events from the focused app's channel via the IME's own channel): out of scope here.

## 4. Display: `IDisplayManager` for apps

The calls in 1.1. DisplayInfo for the OnePlus 6T panel (1080x2340, 420 dpi, 60 Hz) = `DisplayInfo::simple(0, 1080, 2340, 420, 60.0)`; set
`rotation` (0..3), swap `app/logical width/height`, and `install_orientation` to follow the physical rotation; `layer_stack`
must equal the SurfaceFlinger layer stack the WM puts the window layers in (default display = 0).
`DisplayInfo.state` 2 = `STATE_ON`; apps stop drawing for `STATE_OFF` (1) displays. Event masks: the callback registered with
`registerCallbackWithEventMask` is `IDisplayManagerCallback` (oneway `onDisplayEvent`, `onTopologyChanged`).
`DisplayAdjustments` / compat info are app-side only (not a wire type).

## 5. Flags (decoded from the image: `tools/android/aconfig.py get android/rootfs <flag>`) and UNVERIFIED items

| item | status |
|---|---|
| `android.view.flags.toolkit_set_frame_rate_read_only` (LayoutParams tail: 2 booleans) | ENABLED, READ_ONLY: implemented as `LayoutParamsFlags::RELEASE`. |
| `com.android.graphics.libgui.flags.apply_picture_profiles` (layer_state_t: int64 + int32 before `luts`) | ENABLED, READ_ONLY: `LayerStateFlags::RELEASE` has it on (see surfaceflinger-client.md). |
| `com.android.window.flags.always_seq_id_layout` / `_wear` (ViewRootImpl.java:792) | not in the image's pb (READ_WRITE flags are not listed): default off -> legacy `reportDraw`/`syncSeqId > 0` protocol of 1.3/1.6. The seq protocol is documented too in case a server-side override ever turns it on. |
| `com.android.window.flags.current_animator_scale_uses_shared_memory` | not in the pb: off -> apps call `getCurrentAnimatorScale()`. |
| No other aconfig gate exists on any parcel in this crate (DisplayInfo, InsetsState, InsetsSource, ... are unconditional in this version). | |
| InputChannelCore: the `1` marker before the ParcelFileDescriptor | UNVERIFIED (AIDL C++ generator output not in the checkout); all else read from source. Capture a real `addToDisplay` reply with rbtap to confirm. |
| `OverlayProperties`/AIDL nested parcelable element markers | UNVERIFIED for the C++ backend; consistent with libbinder `writeData`. |
| `Spanned` window titles | not modelled (`CharSequence::read` returns `BAD_TYPE`). |
| `Configuration` | placeholder (`ConfigBlob`/generic); real type from rbabi-app. |
| IWindowManager reply formats beyond the ones listed in 1.1 | only signatures read, not marshalled here. |
| Predictive back behaviour without a server-driven `IOnBackInvokedCallback` | UNVERIFIED (1.4). |
