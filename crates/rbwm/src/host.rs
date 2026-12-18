//! Effects: everything the window manager needs the outside world to do. The core never
//! touches binder, SurfaceFlinger or the shell; it appends [`Effect`]s which the adapter
//! (or a recording fake in tests) applies through [`Host`], in order.

use crate::config::MergedConfig;
use crate::display::DisplayEventDelivery;
use crate::geom::{Point, Rect};
use crate::ids::{DisplayId, LayerId, TaskId, TokenId, WindowId};
use crate::insets::{InsetsControl, InsetsState, LeashId};
use crate::layout::ClientWindowFrames;

/// Where a window's layer hangs (the shell composes each task as one window).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayerParent {
    /// Child of the shell window of a task (activity windows).
    Task(TaskId),
    /// Child of another window's layer (sub-windows: popups, attached dialogs).
    Window(WindowId),
    /// Child of the display root (system windows: toasts, overlays, the IME).
    Display(DisplayId),
}

/// One side effect, in the order the core produced it.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    // ----- surfaces ---------------------------------------------------------------------------
    /// Create a hidden BLAST buffer layer for a window (`WindowStateAnimator.createSurfaceLocked`).
    /// The adapter hands the resulting `SurfaceControl` to the client in the relayout reply.
    CreateLayer { layer: LayerId, window: WindowId, name: String, parent: LayerParent, window_type: i32 },
    /// Destroy a layer; emitted exactly once per `CreateLayer`.
    DestroyLayer { layer: LayerId, window: WindowId },
    /// Position/size of a window's layer: `position` is relative to the layer's parent
    /// (task origin, parent window origin or display origin), `size` is the buffer size
    /// (`WindowLayout.computeSurfaceSize`, includes surface insets) and `frame` the window
    /// frame in display coordinates.
    SetLayerGeometry { layer: LayerId, window: WindowId, position: Point, size: (i32, i32), frame: Rect },
    /// Show/hide a layer (`WindowStateAnimator.showSurfaceRobustlyLocked` / `hide`).
    SetLayerVisible { layer: LayerId, window: WindowId, visible: bool },
    SetLayerAlpha { layer: LayerId, window: WindowId, alpha: f32 },
    /// The window's layer moved to another parent: its activity was reparented to another task
    /// (`ActivityRecord.reparent`, e.g. the picture-in-picture activity leaving its task for the pinned one).
    ReparentLayer { layer: LayerId, window: WindowId, parent: LayerParent },
    /// Stacking order of the layers under one parent, bottom to top.
    SetLayerOrder { parent: LayerParent, order: Vec<(WindowId, LayerId)> },
    /// The IME layer must be drawn directly above the shell window of this task
    /// (its layering target), or at the top of the display level when `None`.
    ImeLayerAnchor { display: DisplayId, layer: Option<LayerId>, above_task: Option<TaskId> },
    /// Apply the transaction the client attached to `finishDrawing` (buffers) now.
    ApplyPostDrawTransaction { window: WindowId, layer: LayerId, seq_id: i32 },
    /// Create a leash layer between an insets-controlled layer and its parent
    /// (`InsetsSourceProvider` leash); the control handed to the client refers to it. For the
    /// shell-drawn keyboard (`set_ime_insets`) `window`/`layer` are `None`: the shell parents
    /// its keyboard layer under the leash.
    CreateInsetsLeash { leash: LeashId, source_id: i32, display: DisplayId, window: Option<WindowId>, layer: Option<LayerId> },
    /// Destroy a leash created above; the controlled layer returns to its normal parent.
    DestroyInsetsLeash { leash: LeashId },

    // ----- shell notifications -----------------------------------------------------------------
    WindowAdded { window: WindowId, token: TokenId, task: Option<TaskId>, display: DisplayId, window_type: i32, title: String, package: String },
    WindowRemoved { window: WindowId, task: Option<TaskId>, display: DisplayId },
    WindowTitled { window: WindowId, task: Option<TaskId>, title: String },
    /// Window focus moved on a display (`DisplayContent.mCurrentFocus`).
    FocusChanged { display: DisplayId, lost: Option<WindowId>, gained: Option<WindowId>, gained_task: Option<TaskId> },
    /// Input focus for the input dispatcher (`InputMonitor.setInputFocusLw`).
    SetInputFocus { display: DisplayId, window: Option<WindowId> },
    /// A window/activity asked for this orientation (`setRequestedOrientation` /
    /// `LayoutParams.screenOrientation`); the shell decides whether to rotate.
    RequestOrientation { task: Option<TaskId>, window: Option<WindowId>, orientation: i32 },
    /// The focused window's requested system-bar visibility (the shell is the display's remote
    /// insets controller, `IDisplayWindowInsetsController.topFocusedWindowChanged`).
    SystemBarsRequest { display: DisplayId, window: Option<WindowId>, task: Option<TaskId>, requested_visible_types: u32, behavior: i32, appearance: i32 },
    /// Show system bars transiently over content (`StatusBarManagerInternal.showTransient`).
    ShowTransient { display: DisplayId, types: u32 },
    /// Hide transient bars (`abortTransient`).
    AbortTransient { display: DisplayId, types: u32 },
    /// The (single) window whose client currently drives the IME changed.
    ImeTargetChanged { display: DisplayId, window: Option<WindowId> },
    /// The first main window of an activity finished drawing (`ActivityRecord.onWindowsDrawn`);
    /// used for launch completion and `reportFullyDrawn`-style bookkeeping.
    ActivityDrawn { token: TokenId, task: Option<TaskId> },
    /// A starting window (splash screen) was added for an activity (`add_starting_window`): the shell shows it in the task's window,
    /// below the real windows, until [`Effect::StartingWindowRemoved`].
    StartingWindowAdded { token: TokenId, task: TaskId },
    /// The starting window went away. For `Drawn` this comes after the effects that show the activity's own window.
    StartingWindowRemoved { token: TokenId, task: TaskId, reason: crate::wm::StartingRemoval },
    /// The starting window moved to another activity of the same task (`ActivityRecord.transferStartingWindow`): its activity finished before it
    /// drew and the next one, in the same task, took over (a trampoline: Luanti's `MainActivity` hands over to `GameActivity`). Nothing changes on
    /// screen; the splash stays until `to` draws.
    StartingWindowTransferred { from: TokenId, to: TokenId, task: TaskId },
    /// Remove the starting window of `token` after this long if it is still there (`H.STARTING_WINDOW_TIMEOUT`); call `starting_window_timeout`.
    ScheduleStartingTimeout { token: TokenId, delay_ms: i64 },
    /// A sync requested with `request_sync` completed (`BLASTSyncEngine` equivalent).
    SyncFinished { window: WindowId, seq: i32 },
    /// An embedded (`SurfaceControlViewHost`) window was granted an input channel, updated or revoked.
    EmbeddedInput { client_token: u64, display: DisplayId, host_window: Option<WindowId>, window_type: i32, flags: i32, input_features: i32, revoked: bool },
    /// The app started moving its freeform task by dragging (`IWindowSession.startMovingTask`).
    StartMovingTask { window: WindowId, task: TaskId, start_x: f32, start_y: f32 },
    FinishMovingTask { window: WindowId, task: TaskId },
    /// `IRotationWatcher.onRotationChanged`.
    RotationChanged { watcher: u64, display: DisplayId, rotation: i32 },
    /// Hide a toast window after this long (`H.WINDOW_HIDE_TIMEOUT`); call `toast_timeout`.
    ScheduleToastTimeout { window: WindowId, delay_ms: i64 },
    /// An activity was hidden while its windows were on screen: they stay shown until the activity that replaces it drew; hide them
    /// after this long anyway (`APP_TRANSITION_TIMEOUT`); call `closing_timeout`.
    ScheduleClosingTimeout { token: TokenId, delay_ms: i64 },

    // ----- client callbacks (`IWindow`) --------------------------------------------------------
    /// `IWindow.resized` (delivered through `WindowStateResizeItem` on Android 16).
    ResizedCallback {
        window: WindowId,
        frames: ClientWindowFrames,
        config: MergedConfig,
        insets: InsetsState,
        report_draw: bool,
        force_layout: bool,
        display_id: DisplayId,
        sync_with_buffers: bool,
        drag_resizing: bool,
        /// `WindowRelayoutResult.syncSeqId` (-1 when none).
        sync_seq_id: i32,
    },
    /// `IWindow.insetsControlChanged` (`WindowStateInsetsControlChangeItem`).
    InsetsControlChanged { window: WindowId, insets: InsetsState, controls: Vec<InsetsControl> },
    /// `IWindow.showInsets` / `hideInsets`: ask the app to show/hide types.
    ShowInsets { window: WindowId, types: u32 },
    HideInsets { window: WindowId, types: u32 },
    /// `IWindow.dispatchAppVisibility`.
    DispatchAppVisibility { window: WindowId, visible: bool, seq_id: i32 },
    /// `IWindow.moved`.
    WindowMoved { window: WindowId, x: i32, y: i32 },

    // ----- display manager ---------------------------------------------------------------------
    /// `IDisplayManagerCallback.onDisplayEvent`.
    DisplayEvent(DisplayEventDelivery),
    /// The global (display) configuration changed; the task manager pushes it to processes.
    DisplayConfigChanged { display: DisplayId, config: crate::config::Config },
}

/// Receiver of effects. Implemented by the adapter (and by recording fakes in tests).
pub trait Host {
    fn apply(&mut self, effect: Effect);
}

/// A [`Host`] that stores everything it is given.
#[derive(Default, Debug)]
pub struct RecordingHost {
    pub effects: Vec<Effect>,
}

impl Host for RecordingHost {
    fn apply(&mut self, effect: Effect) {
        self.effects.push(effect);
    }
}
