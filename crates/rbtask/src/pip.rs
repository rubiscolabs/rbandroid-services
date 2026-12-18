//! Picture-in-picture: the parameters an activity gives (`android.app.PictureInPictureParams`), the policy numbers
//! the WM Shell uses to size and place the window (`PhoneSizeSpecSource`, `PipBoundsAlgorithm`) and the rules that
//! decide whether an activity may enter PiP.
//!
//! In Android the PiP *window* policy lives in SystemUI (WM Shell's `PipController` / `PipTaskOrganizer`); Rubisco has
//! no SystemUI, so this module is that policy. The task side (`ActivityTaskManagerService.enterPictureInPictureMode`,
//! `RootWindowContainer.moveActivityToPinnedRootTask`, `Task.dismissPip`, `TaskFragment.startPausing` auto-enter) is in
//! [`crate::TaskManager`] (`lifecycle.rs`, `pipmode.rs`).
//!
//! Everything here is pure: no clock, no I/O.

use crate::types::*;

/// A `RemoteAction` as the core keeps it. The icon and the `PendingIntent` are the adapter's objects: the core only
/// carries opaque handles (like [`StateHandle`]).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RemoteAction {
    pub title: String,
    pub content_description: String,
    pub enabled: bool,
    pub should_show_icon: bool,
    /// Adapter handle of the `android.graphics.drawable.Icon`.
    pub icon: u64,
    /// Adapter handle of the action's `PendingIntent`.
    pub action: u64,
}

/// `android.util.Rational` (`PictureInPictureParams` aspect ratios).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Rational {
    pub num: i32,
    pub den: i32,
}

impl Rational {
    pub fn new(num: i32, den: i32) -> Rational {
        Rational { num, den }
    }
    /// `Rational.floatValue()` (`NaN` for 0/0, +-inf for x/0 as in Java).
    pub fn float_value(&self) -> f32 {
        self.num as f32 / self.den as f32
    }
}

/// `android.app.PictureInPictureParams`: every field is optional, an unset one is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PictureInPictureParams {
    pub aspect_ratio: Option<Rational>,
    pub expanded_aspect_ratio: Option<Rational>,
    /// `setActions` (`None` = never set; `Some(vec![])` = explicitly no actions).
    pub actions: Option<Vec<RemoteAction>>,
    pub close_action: Option<RemoteAction>,
    /// `[left, top, right, bottom]`.
    pub source_rect_hint: Option<[i32; 4]>,
    pub auto_enter_enabled: Option<bool>,
    pub seamless_resize_enabled: Option<bool>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub is_launch_into_pip: Option<bool>,
}

impl PictureInPictureParams {
    pub fn has_set_aspect_ratio(&self) -> bool {
        self.aspect_ratio.is_some()
    }
    /// `getAspectRatioFloat`: 0 when unset.
    pub fn aspect_ratio_float(&self) -> f32 {
        self.aspect_ratio.map(|r| r.float_value()).unwrap_or(0.0)
    }
    pub fn has_set_expanded_aspect_ratio(&self) -> bool {
        self.expanded_aspect_ratio.is_some()
    }
    pub fn expanded_aspect_ratio_float(&self) -> f32 {
        self.expanded_aspect_ratio.map(|r| r.float_value()).unwrap_or(0.0)
    }
    pub fn has_set_actions(&self) -> bool {
        self.actions.is_some()
    }
    pub fn has_set_close_action(&self) -> bool {
        self.close_action.is_some()
    }
    /// `hasSourceBoundsHint`: set and not empty.
    pub fn has_source_bounds_hint(&self) -> bool {
        self.source_rect_hint.is_some_and(|r| r[2] > r[0] && r[3] > r[1])
    }
    pub fn is_auto_enter_enabled(&self) -> bool {
        self.auto_enter_enabled.unwrap_or(false)
    }
    pub fn is_seamless_resize_enabled(&self) -> bool {
        self.seamless_resize_enabled.unwrap_or(false)
    }
    pub fn is_launch_into_pip(&self) -> bool {
        self.is_launch_into_pip.unwrap_or(false)
    }
    /// `PictureInPictureParams.empty()`.
    pub fn empty(&self) -> bool {
        !self.has_source_bounds_hint()
            && !self.has_set_actions()
            && !self.has_set_close_action()
            && !self.has_set_aspect_ratio()
            && !self.has_set_expanded_aspect_ratio()
            && self.auto_enter_enabled.is_none()
            && self.seamless_resize_enabled.is_none()
            && self.title.is_none()
            && self.subtitle.is_none()
            && self.is_launch_into_pip.is_none()
    }
    /// `truncateActions(size)`: keep at most `size` actions (only when actions were set).
    pub fn truncate_actions(&mut self, size: usize) {
        if let Some(a) = &mut self.actions {
            a.truncate(size);
        }
    }
    /// `copyOnlySet(other)`: take what `other` set. The expanded aspect ratio is copied either way (null unsets it).
    pub fn copy_only_set(&mut self, o: &PictureInPictureParams) {
        if o.has_set_aspect_ratio() {
            self.aspect_ratio = o.aspect_ratio;
        }
        self.expanded_aspect_ratio = o.expanded_aspect_ratio;
        if o.has_set_actions() {
            self.actions = o.actions.clone();
        }
        if o.has_set_close_action() {
            self.close_action = o.close_action.clone();
        }
        if o.has_source_bounds_hint() {
            self.source_rect_hint = o.source_rect_hint;
        }
        if o.auto_enter_enabled.is_some() {
            self.auto_enter_enabled = o.auto_enter_enabled;
        }
        if o.seamless_resize_enabled.is_some() {
            self.seamless_resize_enabled = o.seamless_resize_enabled;
        }
        if o.title.is_some() {
            self.title = o.title.clone();
        }
        if o.subtitle.is_some() {
            self.subtitle = o.subtitle.clone();
        }
        if o.is_launch_into_pip.is_some() {
            self.is_launch_into_pip = o.is_launch_into_pip;
        }
    }
    /// The actions a PiP window shows (none when never set).
    pub fn action_list(&self) -> &[RemoteAction] {
        self.actions.as_deref().unwrap_or(&[])
    }
}

/// Where the PiP window lives in display space.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PipPlacement {
    /// The Android display is the real screen (the phone): the PiP rectangle is in screen pixels, in the corner, and the
    /// compositor puts the PiP toplevel exactly there; touches arrive in display pixels and the input dispatcher finds
    /// the PiP window by them.
    OnDisplay,
    /// The Android display is a desktop window (`rbandroid-show`): the PiP window is its own toplevel and its rectangle is
    /// *parked* beyond the display (x >= [`PARK_X`]) so that no click of another window can ever land on it; the
    /// glue shifts the input of the PiP toplevel by that origin.
    Detached,
}

/// Where a [`PipPlacement::Detached`] window sits in display space (x of its left edge). Larger than any display.
pub const PARK_X: i32 = 16_384;

/// Policy numbers of the PiP window and the device capabilities (`ActivityTaskManagerService.mSupportsPictureInPicture`).
#[derive(Clone, Debug, PartialEq)]
pub struct PipConfig {
    /// `android.software.picture_in_picture` (and multi-window support).
    pub supported: bool,
    /// `android.software.expanded_picture_in_picture` (`mSupportsExpandedPictureInPicture`).
    pub expanded_supported: bool,
    /// `config_pictureInPictureMinAspectRatio` / `MaxAspectRatio` (core/res config.xml).
    pub min_aspect_ratio: f32,
    pub max_aspect_ratio: f32,
    /// `config_pictureInPictureMaxNumberOfActions`.
    pub max_actions: usize,
    /// `ActivityClientController.SET_PIP_ASPECT_RATIO_LIMIT` per `..._TIME_WINDOW_MS`.
    pub aspect_ratio_quota: usize,
    pub aspect_ratio_quota_window_ms: u64,
    /// `config_pictureInPictureDefaultAspectRatio` (WM Shell).
    pub default_aspect_ratio: f32,
    /// `config_defaultPictureInPictureScreenEdgeInsets` (dp).
    pub screen_edge_inset_dp: i32,
    /// `default_minimal_size_pip_resizable_task` (dp) and `overridable_minimal_size_pip_resizable_task`.
    pub default_min_size_dp: i32,
    /// `config_pipSystemPreferredDefaultSizePercent` / `MinimumSizePercent` and the square-display variants.
    pub default_size_percent: f32,
    pub min_size_percent: f32,
    pub square_threshold: f32,
    pub default_size_percent_square: f32,
    pub min_size_percent_square: f32,
    /// `config_pipLargeScreenOptimizedAspectRatio`.
    pub optimized_aspect_ratio: f32,
    pub placement: PipPlacement,
}

impl Default for PipConfig {
    fn default() -> Self {
        PipConfig {
            supported: true,
            expanded_supported: false,
            min_aspect_ratio: 0.418_410_04,
            max_aspect_ratio: 2.39,
            max_actions: 3,
            aspect_ratio_quota: 60,
            aspect_ratio_quota_window_ms: 60_000,
            default_aspect_ratio: 1.777_778,
            screen_edge_inset_dp: 16,
            default_min_size_dp: 108,
            default_size_percent: 0.6,
            min_size_percent: 0.5,
            square_threshold: 0.95,
            default_size_percent_square: 0.5,
            min_size_percent_square: 0.4,
            optimized_aspect_ratio: 0.5625,
            placement: PipPlacement::OnDisplay,
        }
    }
}

impl PipConfig {
    /// `PinnedTaskController.isValidPictureInPictureAspectRatio`: min <= ratio <= max.
    pub fn is_valid_aspect_ratio(&self, r: f32) -> bool {
        self.min_aspect_ratio.total_cmp(&r).is_le() && r.total_cmp(&self.max_aspect_ratio).is_le()
    }
    /// `isValidExpandedPictureInPictureAspectRatio`: ratio < min or ratio > max.
    pub fn is_valid_expanded_aspect_ratio(&self, r: f32) -> bool {
        self.min_aspect_ratio.total_cmp(&r).is_gt() || r.total_cmp(&self.max_aspect_ratio).is_gt()
    }
}

fn round(v: f32) -> i32 {
    // java.lang.Math.round: floor(x + 0.5)
    (v + 0.5).floor() as i32
}

/// What the size policy needs to know about the display.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PipDisplay {
    /// `[left, top, right, bottom]` of the display.
    pub bounds: [i32; 4],
    /// Stable insets (status bar, gesture handle, cutout): `[left, top, right, bottom]`.
    pub insets: [i32; 4],
    pub density_dpi: i32,
}

impl PipDisplay {
    fn width(&self) -> i32 {
        self.bounds[2] - self.bounds[0]
    }
    fn height(&self) -> i32 {
        self.bounds[3] - self.bounds[1]
    }
    /// `PipDisplayLayoutState.insetBounds`.
    fn inset_bounds(&self) -> [i32; 4] {
        [self.bounds[0] + self.insets[0], self.bounds[1] + self.insets[1], self.bounds[2] - self.insets[2], self.bounds[3] - self.insets[3]]
    }
    fn dp(&self, dp: i32) -> i32 {
        round(dp as f32 * self.density_dpi.max(1) as f32 / 160.0)
    }
}

/// `PhoneSizeSpecSource`: the max / default / min size of the window for an aspect ratio.
pub struct PipSizeSpec<'a> {
    pub cfg: &'a PipConfig,
    pub display: PipDisplay,
}

impl PipSizeSpec<'_> {
    fn square_display(&self) -> bool {
        let (w, h) = (self.display.width() as f32, self.display.height() as f32);
        w.min(h) / w.max(h) > self.cfg.square_threshold
    }
    fn default_percent(&self) -> f32 {
        if self.square_display() { self.cfg.default_size_percent_square } else { self.cfg.default_size_percent }
    }
    fn min_percent(&self) -> f32 {
        if self.square_display() { self.cfg.min_size_percent_square } else { self.cfg.min_size_percent }
    }
    /// `getMaxSize`: 16:9 takes the whole shorter edge; near 1:1 less (linear function, b/198643358).
    pub fn max_size(&self, aspect: f32) -> (i32, i32) {
        let d = &self.display;
        let ib = d.inset_bounds();
        let total_h_pad = ib[0] - d.bounds[0] + (d.bounds[2] - ib[2]);
        let total_v_pad = ib[1] - d.bounds[1] + (d.bounds[3] - ib[3]);
        let shorter = (d.width() - total_h_pad).min(d.height() - total_v_pad);
        let opt = self.cfg.optimized_aspect_ratio;
        if aspect >= opt && aspect <= 1.0 / opt {
            let mut max_w = round(opt * shorter as f32 + shorter as f32 * (aspect - opt) / (1.0 + aspect));
            max_w = max_w.min(shorter);
            (max_w, round(max_w as f32 / aspect))
        } else if aspect > 1.0 {
            (shorter, round(shorter as f32 / aspect))
        } else {
            (round(shorter as f32 * aspect), shorter)
        }
    }
    /// `getMinSize`.
    pub fn min_size(&self, aspect: f32) -> (i32, i32) {
        let max = self.max_size(aspect);
        let mut min_w = round(max.0 as f32 * self.min_percent());
        let mut min_h = round(max.1 as f32 * self.min_percent());
        let floor = self.display.dp(self.cfg.default_min_size_dp);
        if aspect > 1.0 {
            min_h = min_h.max(floor);
            min_w = round(min_h as f32 * aspect);
        } else {
            min_w = min_w.max(floor);
            min_h = round(min_w as f32 / aspect);
        }
        (min_w, min_h)
    }
    /// `getDefaultSize`.
    pub fn default_size(&self, aspect: f32) -> (i32, i32) {
        let min = self.min_size(aspect);
        let max = self.max_size(aspect);
        let w = round(max.0 as f32 * self.default_percent()).max(min.0);
        (w, round(w as f32 / aspect))
    }
}

/// `PipBoundsAlgorithm.getEntryDestinationBounds` for a window with no saved position: the default size for the aspect
/// ratio in the bottom right corner of the inset display, `screen_edge_inset_dp` from its edges
/// (`config_defaultPictureInPictureGravity` = BOTTOM | RIGHT).
pub fn entry_bounds(cfg: &PipConfig, display: PipDisplay, aspect: f32) -> [i32; 4] {
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { cfg.default_aspect_ratio };
    let (w, h) = PipSizeSpec { cfg, display }.default_size(aspect);
    let edge = display.dp(cfg.screen_edge_inset_dp);
    let ib = display.inset_bounds();
    let right = ib[2] - edge;
    let bottom = ib[3] - edge;
    [right - w, bottom - h, right, bottom]
}

/// Moves `bounds` (display space of the real screen) to where the window lives in `placement`: parked right of every
/// display for [`PipPlacement::Detached`], unchanged for [`PipPlacement::OnDisplay`].
pub fn place(cfg: &PipConfig, bounds: [i32; 4]) -> [i32; 4] {
    match cfg.placement {
        PipPlacement::OnDisplay => bounds,
        PipPlacement::Detached => {
            let (w, h) = (bounds[2] - bounds[0], bounds[3] - bounds[1]);
            [PARK_X, 0, PARK_X + w, h]
        }
    }
}

/// `ActivityRecord.supportsPictureInPicture` (the manifest flag; the system feature is `PipConfig::supported`).
pub fn info_supports_pip(info: &ActivityInfo) -> bool {
    info.has_flag(info_flags::SUPPORTS_PICTURE_IN_PICTURE)
}

/// `AppOpsManager.OP_PICTURE_IN_PICTURE` (the op number in Android 16 QPR2, `AppOpsManager.java`).
pub const OP_PICTURE_IN_PICTURE: i32 = 67;

/// `WindowConfiguration.WINDOWING_MODE_PINNED`.
pub const WINDOWING_MODE_PINNED: i32 = 2;
