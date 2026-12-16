//! The window manager core: sessions, tokens, tasks, displays and windows, with every
//! observable action returned as an [`Effect`](crate::host::Effect).
//!
//! Layout of this module (all `impl WindowManager`):
//! - `windows`: `add_window`, `remove_window`, `relayout`, `finish_drawing`, window hooks;
//! - `place`: the surface-placement pass (layout, resize reporting, draw state, layers);
//! - `focus`: z-order, focused window, IME target;
//! - `insets_ctl`: system-bar sources, per-window insets, controls, transient bars;
//! - `config_ctl`: display/window configuration;
//! - `api`: tokens, tasks, displays, shell-facing calls and queries.

use std::collections::{BTreeMap, BTreeSet};

use crate::attrs::{CallerInfo, LayoutParams};
use crate::config::{Config, MergedConfig};
use crate::display::{DisplayManager, DisplaySpec};
use crate::geom::Rect;
use crate::host::{Effect, Host, LayerParent};
use crate::ids::*;
use crate::insets::{InsetsControl, InsetsSource, InsetsState, LeashId};
use crate::layout::ClientWindowFrames;

mod api;
mod config_ctl;
mod ime_bridge;
mod focus;
mod insets_ctl;
mod place;
mod types;
mod windows;

pub use insets_ctl::{compute_insets_for_input, compute_insets_for_window, WindowInsetsInput};
pub use ime_bridge::{ImeBridge, ImeCall, ImeClientFocusResult};
pub use types::*;

/// Global (per device) settings that feed every configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct WmSettings {
    pub night_mode: bool,
    pub font_scale: f32,
    pub locales: Vec<String>,
    pub nav_mode: NavMode,
    /// Shell is in touch mode.
    pub in_touch_mode: bool,
}

impl Default for WmSettings {
    fn default() -> Self {
        WmSettings { night_mode: false, font_scale: 1.0, locales: vec!["en-US".into()], nav_mode: NavMode::Gestural, in_touch_mode: true }
    }
}

// ------------------------------------------------------------------------------------------
// internal state

#[derive(Debug)]
pub(crate) struct Session {
    pub caller: CallerInfo,
    pub windows: Vec<WindowId>,
}

#[derive(Debug)]
#[allow(dead_code)] // package/uid are kept for the adapter's dumps and future policy
pub(crate) struct ActivityData {
    pub task: TaskId,
    pub package: String,
    pub uid: i32,
    pub legacy_config_insets: bool,
    pub starting_expected: bool,
    pub has_starting: bool,
    /// `ActivityRecord.isVisibleRequested()` (what rbtask tells us).
    pub visible_requested: bool,
    pub requested_orientation: i32,
    pub drawn_reported: bool,
    pub order: u64,
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct Token {
    pub window_type: i32,
    pub display: DisplayId,
    pub activity: Option<ActivityData>,
    pub owner_can_manage_app_tokens: bool,
    pub windows: Vec<WindowId>,
    /// Added with `addWindowToken`/by the task manager: survives its last window.
    pub persist_on_empty: bool,
}

#[derive(Debug)]
pub(crate) struct Task {
    pub info: TaskInfo,
    pub local_sources: BTreeMap<i32, InsetsSource>,
    pub last_orientation: Option<i32>,
}

/// State last reported to the client of a window (`mLastReported*`).
#[derive(Debug, Default)]
pub(crate) struct LastReported {
    pub frames_seq: i32,
    pub config: Option<MergedConfig>,
    pub insets: Option<InsetsState>,
    pub insets_seq: i32,
    pub controls: Vec<InsetsControl>,
    pub controls_seq: i32,
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct Window {
    pub id: WindowId,
    pub session: SessionId,
    pub token: TokenId,
    pub parent: Option<WindowId>,
    pub children: Vec<WindowId>,
    pub attrs: LayoutParams,
    pub display: DisplayId,
    pub owner_uid: i32,
    pub add_seq: u64,

    pub view_visibility: i32,
    pub requested_w: i32,
    pub requested_h: i32,
    pub requested_visible_types: u32,
    pub relayout_called: bool,
    pub in_relayout: bool,
    pub relayout_seq: i32,
    pub removed: bool,
    pub policy_visible: bool,
    pub permanently_hidden: bool,

    // surface and draw state
    pub draw_state: DrawState,
    pub layer: Option<LayerId>,
    pub layer_shown: bool,
    /// The window reached `HAS_DRAWN` for the current surface (layer may be shown).
    pub shown_once: bool,
    pub last_geometry: Option<(crate::geom::Point, (i32, i32), Rect)>,
    pub last_alpha: f32,

    // frames
    pub frames: ClientWindowFrames,
    pub last_frame: Rect,
    pub have_frame: bool,
    pub force_reporting_resized: bool,
    pub last_force_reporting_resized: bool,
    pub frame_size_changed: bool,
    pub insets_changed: bool,
    pub last_requested: (i32, i32),

    // sync (legacy `mPrepareSyncSeqId` path)
    pub sync_seq_id: i32,
    pub prepare_sync_seq_id: i32,
    pub redraw_for_sync_reported: bool,

    pub last: LastReported,

    // client-provided hints
    pub given_content_insets: Rect,
    pub given_visible_insets: Rect,
    pub given_touchable_insets: i32,
    pub given_insets_pending: bool,
    pub back_callback: Option<(u64, i32)>,
    pub input_channel: bool,

    pub focused: bool,
    pub app_visibility_seq: i32,
    pub sent_app_visible: Option<bool>,
}

#[derive(Debug, Default)]
pub(crate) struct BarState {
    pub frame: Rect,
    pub visible: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ImeState {
    pub input_target: Option<WindowId>,
    pub control_target: Option<WindowId>,
    pub client_visible: bool,
    pub leash: Option<LeashId>,
    pub leash_window: Option<WindowId>,
    pub last_notified_target: Option<WindowId>,
    /// Shell-drawn keyboard (`set_ime_insets`): `(height, visible)`; wins over an IME window.
    pub shell: Option<(i32, bool)>,
    /// Last `(control target, requested visible)` reported to the IME service.
    pub last_bridge: (Option<WindowId>, bool),
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) struct DisplayContent {
    pub id: DisplayId,
    pub task_order: Vec<TaskId>,
    pub focused_window: Option<WindowId>,
    pub focused_app: Option<TokenId>,
    pub status: Option<BarState>,
    pub nav: Option<BarState>,
    pub extra_sources: BTreeMap<i32, InsetsSource>,
    pub raw: InsetsState,
    pub transient_types: u32,
    pub ime: ImeState,
    pub last_bars_request: Option<(Option<WindowId>, u32, i32, i32)>,
    pub last_config: Option<Config>,
    pub last_layer_orders: BTreeMap<String, Vec<(WindowId, LayerId)>>,
    pub last_ime_anchor: Option<(Option<LayerId>, Option<TaskId>)>,
}

impl DisplayContent {
    pub(crate) fn new(id: DisplayId) -> DisplayContent {
        DisplayContent {
            id,
            task_order: vec![],
            focused_window: None,
            focused_app: None,
            status: None,
            nav: None,
            extra_sources: BTreeMap::new(),
            raw: InsetsState::default(),
            transient_types: 0,
            ime: ImeState::default(),
            last_bars_request: None,
            last_config: None,
            last_layer_orders: BTreeMap::new(),
            last_ime_anchor: None,
        }
    }
}

/// The window manager. Single-threaded; wrap it in a mutex in the server and flush
/// [`WindowManager::take_effects`] after releasing the lock.
pub struct WindowManager {
    pub(crate) dm: DisplayManager,
    pub(crate) settings: WmSettings,
    pub(crate) sessions: BTreeMap<SessionId, Session>,
    pub(crate) tokens: BTreeMap<TokenId, Token>,
    pub(crate) windows: BTreeMap<WindowId, Window>,
    pub(crate) tasks: BTreeMap<TaskId, Task>,
    pub(crate) displays: BTreeMap<DisplayId, DisplayContent>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) next_layer: u64,
    pub(crate) next_leash: u64,
    pub(crate) next_seq: u64,
    pub(crate) next_sync: i32,
    pub(crate) rotation_watchers: BTreeMap<u64, DisplayId>,
    /// Windows whose resize must be reported in this pass (`mResizingWindows`).
    pub(crate) resizing: BTreeSet<WindowId>,
    /// Re-entrancy guard for `place`.
    pub(crate) placing: bool,
    pub(crate) ime_calls: Vec<ImeCall>,
    pub(crate) ime_restore: BTreeSet<WindowId>,
    pub(crate) top_focused_display: DisplayId,
    pub(crate) pending_ime_tracker: Option<u64>,
}

impl WindowManager {
    /// A window manager with the default display described by `default_display`.
    pub fn new(default_display: DisplaySpec) -> WindowManager {
        let dm = DisplayManager::new(default_display);
        let mut wm = WindowManager {
            dm,
            settings: WmSettings::default(),
            sessions: BTreeMap::new(),
            tokens: BTreeMap::new(),
            windows: BTreeMap::new(),
            tasks: BTreeMap::new(),
            displays: BTreeMap::new(),
            effects: Vec::new(),
            next_layer: 1,
            next_leash: 1,
            next_seq: 1,
            next_sync: 0,
            rotation_watchers: BTreeMap::new(),
            resizing: BTreeSet::new(),
            placing: false,
            ime_calls: Vec::new(),
            ime_restore: BTreeSet::new(),
            top_focused_display: 0,
            pending_ime_tracker: None,
        };
        wm.displays.insert(0, DisplayContent::new(0));
        wm.place();
        wm.effects.clear();
        wm
    }

    /// Moves the queued effects out (display-manager deliveries are folded in).
    pub fn take_effects(&mut self) -> Vec<Effect> {
        for d in self.dm.drain_events() {
            self.effects.push(Effect::DisplayEvent(d));
        }
        std::mem::take(&mut self.effects)
    }

    /// Applies all queued effects to `host`.
    pub fn flush(&mut self, host: &mut dyn Host) {
        for e in self.take_effects() {
            host.apply(e);
        }
    }

    pub(crate) fn emit(&mut self, e: Effect) {
        self.effects.push(e);
    }

    pub(crate) fn alloc_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }

    pub(crate) fn alloc_layer(&mut self) -> LayerId {
        let l = LayerId(self.next_layer);
        self.next_layer += 1;
        l
    }

    /// Layer parent of a window (activity windows hang off their task).
    pub(crate) fn layer_parent(&self, w: &Window) -> LayerParent {
        if let Some(p) = w.parent {
            return LayerParent::Window(p);
        }
        match self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()) {
            Some(a) => LayerParent::Task(a.task),
            None => LayerParent::Display(w.display),
        }
    }

    /// Task of a window (through its token), if it is an activity window.
    pub(crate) fn task_of(&self, w: &Window) -> Option<TaskId> {
        self.tokens.get(&w.token).and_then(|t| t.activity.as_ref()).map(|a| a.task)
    }

}
