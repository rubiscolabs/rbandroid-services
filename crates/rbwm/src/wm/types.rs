//! Public data types of the window manager API.

use crate::attrs::LayoutParams;
use crate::config::MergedConfig;
use crate::geom::{Insets, Rect};
use crate::ids::{DisplayId, LayerId, TaskId, TokenId, WindowId};
use crate::insets::{InsetsControl, InsetsState};
use crate::layout::ClientWindowFrames;

/// `WindowStateAnimator.NO_SURFACE .. HAS_DRAWN`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum DrawState {
    NoSurface,
    DrawPending,
    CommitDrawPending,
    ReadyToShow,
    HasDrawn,
}

/// How a task window treats system-bar insets (Rubisco policy on top of the stock one).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TaskInsetsPolicy {
    /// Stock `InsetsPolicy.enforceInsetsPolicyForTarget`: floating (freeform/pinned) windows only
    /// get caption and (if they host the IME target) IME sources, but the display cutout is
    /// still reported relative to the window.
    #[default]
    Stock,
    /// The shell says this window is "edge-to-edge in its window": keep every source (system
    /// bars, gestures) even when it is not full screen, so a window that overlaps a bar pads by it.
    EdgeToEdgeInWindow,
}

/// What the shell tells us about one task (= one shell window).
#[derive(Clone, Debug, PartialEq)]
pub struct TaskInfo {
    pub id: TaskId,
    pub display: DisplayId,
    /// Bounds in display coordinates (fullscreen tasks: the whole display).
    pub bounds: Rect,
    pub windowing_mode: i32,
    pub activity_type: i32,
    pub always_on_top: bool,
    pub insets_policy: TaskInsetsPolicy,
}

impl TaskInfo {
    /// A fullscreen standard task covering `bounds`.
    pub fn fullscreen(id: i32, display: DisplayId, bounds: Rect) -> TaskInfo {
        TaskInfo {
            id: TaskId(id),
            display,
            bounds,
            windowing_mode: crate::consts::wmode::WINDOWING_MODE_FULLSCREEN,
            activity_type: crate::consts::wmode::ACTIVITY_TYPE_STANDARD,
            always_on_top: false,
            insets_policy: TaskInsetsPolicy::Stock,
        }
    }
    /// A freeform standard task.
    pub fn freeform(id: i32, display: DisplayId, bounds: Rect) -> TaskInfo {
        TaskInfo { windowing_mode: crate::consts::wmode::WINDOWING_MODE_FREEFORM, ..TaskInfo::fullscreen(id, display, bounds) }
    }
}

/// An activity token as `rbtask` registers it (`ActivityRecord` as far as the WM cares).
#[derive(Clone, Debug, PartialEq)]
pub struct AppTokenInfo {
    pub task: TaskId,
    pub package: String,
    pub uid: i32,
    /// Target SDK < 35: the activity's configuration excludes decor insets
    /// (`INSETS_DECOUPLED_CONFIGURATION_ENFORCED` not applied).
    pub legacy_config_insets: bool,
    /// A starting window is expected (`mStartingData != null`); otherwise adding one returns
    /// `ADD_STARTING_NOT_NEEDED`.
    pub starting_window_expected: bool,
}

impl AppTokenInfo {
    pub fn new(task: i32, package: &str, uid: i32) -> AppTokenInfo {
        AppTokenInfo { task: TaskId(task), package: package.into(), uid, legacy_config_insets: false, starting_window_expected: false }
    }
}

/// Why a starting window (splash screen) went away.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartingRemoval {
    /// The activity's first window drew (`ActivityRecord.onFirstWindowDrawn` -> `removeStartingWindow`): the real picture has replaced
    /// the splash. The adapter must show it before the splash goes (no empty frame in between).
    Drawn,
    /// The activity was destroyed / finished, or its task went away (a process that died on its way up takes its activity with it).
    Destroyed,
    /// Nothing drew for [`STARTING_WINDOW_TIMEOUT_MS`]: a safety net for a launch that is stuck for good (the real system ANRs it).
    TimedOut,
}

/// How long a starting window may wait for the first real frame before it is dropped anyway. The real rule has no timer: the splash
/// stays until the activity draws or dies (a cold start of several seconds, Luanti, is normal), so this is long.
pub const STARTING_WINDOW_TIMEOUT_MS: i64 = 60_000;

/// Arguments of `IWindowSession.addToDisplayAsUser`.
#[derive(Clone, Debug)]
pub struct AddWindowRequest {
    /// The `IWindow` identity.
    pub client: WindowId,
    pub attrs: LayoutParams,
    pub view_visibility: i32,
    pub display_id: DisplayId,
    pub user_id: i32,
    pub requested_visible_types: u32,
}

impl AddWindowRequest {
    pub fn new(client: u64, attrs: LayoutParams) -> AddWindowRequest {
        AddWindowRequest { client: WindowId(client), attrs, view_visibility: crate::consts::VIEW_VISIBLE, display_id: 0, user_id: 0, requested_visible_types: crate::consts::itype::DEFAULT_VISIBLE }
    }
}

/// `WindowRelayoutResult` (without the surface).
#[derive(Clone, Debug, PartialEq)]
pub struct RelayoutData {
    pub frames: ClientWindowFrames,
    pub config: MergedConfig,
    pub insets: InsetsState,
    pub controls: Vec<InsetsControl>,
    /// `syncSeqId` (-1 for none).
    pub sync_seq_id: i32,
}

/// Result of `addToDisplay*`.
#[derive(Clone, Debug, PartialEq)]
pub struct AddWindowResult {
    /// `ADD_OKAY` (0) | `ADD_FLAG_*` bits, or a negative `ADD_*` error.
    pub code: i32,
    /// Filled when `code >= 0`.
    pub data: Option<RelayoutData>,
}

/// What the adapter must do with `outSurface` of a relayout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SurfaceAction {
    /// Leave `outSurface` empty/unchanged.
    None,
    /// Fill `outSurface` from this layer (new or existing).
    Use(LayerId),
    /// `outSurface.release()`: the client must drop its surface.
    Release,
}

/// Result of `IWindowSession.relayout`.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayoutResult {
    /// `RELAYOUT_RES_*` bits.
    pub code: i32,
    /// `None` when the window is unknown or the call is stale (stock returns 0 with no data).
    pub data: Option<RelayoutData>,
    pub surface: SurfaceAction,
}

/// Snapshot of a window for the shell/tests.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: WindowId,
    pub token: TokenId,
    pub task: Option<TaskId>,
    pub display: DisplayId,
    pub window_type: i32,
    pub title: String,
    pub frame: Rect,
    pub display_frame: Rect,
    pub parent_frame: Rect,
    pub view_visibility: i32,
    pub draw_state: DrawState,
    pub layer: Option<LayerId>,
    /// Layer currently made visible to SurfaceFlinger.
    pub layer_shown: bool,
    pub has_focus: bool,
    pub requested_visible_types: u32,
    pub policy_visible: bool,
    pub parent: Option<WindowId>,
}

/// Which system bar a call refers to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SystemBarKind {
    Status,
    Navigation,
}

/// Navigation mode (`config_navBarInteractionMode`): decides tappable/gesture sources.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavMode {
    ThreeButton,
    TwoButton,
    Gestural,
}

/// Shell description of a custom insets source (e.g. a window caption bar for a task).
#[derive(Clone, Debug, PartialEq)]
pub struct SourceSpec {
    pub id: i32,
    pub type_: u32,
    pub frame: Rect,
    pub visible: bool,
    pub flags: u32,
}

/// The insets an app would compute for a window, pre-digested (used by tests and docs).
#[derive(Clone, Debug, PartialEq)]
pub struct InsetsStateOut {
    pub state: InsetsState,
}

impl InsetsStateOut {
    /// Insets of the given types for `frame` (visible sources only), like
    /// `WindowInsets.getInsets(types)` would return before consumption.
    pub fn insets(&self, frame: &Rect, types: u32) -> Insets {
        self.state.insets_for(frame, types)
    }
}
