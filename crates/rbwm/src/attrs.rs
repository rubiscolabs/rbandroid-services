//! `WindowManager.LayoutParams` as the window manager sees it, and caller identity.

use crate::consts::*;
use crate::geom::Rect;
use crate::ids::TokenId;

/// `InsetsFrameProvider` (a window providing an insets source), reduced to what we use.
#[derive(Clone, Debug, PartialEq)]
pub struct InsetsFrameProvider {
    pub id: i32,
    pub type_: u32,
    pub index: i32,
}

/// `WindowManager.LayoutParams` fields the WM reads. Defaults match `new LayoutParams()`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutParams {
    pub type_: i32,
    pub flags: i32,
    pub private_flags: i32,
    pub soft_input_mode: i32,
    pub gravity: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub horizontal_margin: f32,
    pub vertical_margin: f32,
    pub alpha: f32,
    pub format: i32,
    pub token: Option<TokenId>,
    pub package_name: String,
    pub title: String,
    pub layout_in_display_cutout_mode: i32,
    pub fit_insets_types: u32,
    pub fit_insets_sides: u32,
    pub fit_insets_ignoring_visibility: bool,
    pub provided_insets: Option<Vec<InsetsFrameProvider>>,
    pub surface_insets: Rect,
    pub input_features: i32,
    /// `screenOrientation` (`ActivityInfo.SCREEN_ORIENTATION_*`).
    pub screen_orientation: i32,
    /// Legacy `systemUiVisibility | subtreeSystemUiVisibility` disable bits (unused policy).
    pub system_ui_visibility: i32,
    /// `insetsFlags.behavior` (`WindowInsetsController.BEHAVIOR_*`), default
    /// `BEHAVIOR_DEFAULT`.
    pub insets_behavior: i32,
    pub insets_appearance: i32,
    pub hide_timeout_ms: i64,
    /// `receiveInsetsIgnoringZOrder`.
    pub receive_insets_ignoring_z_order: bool,
}

impl Default for LayoutParams {
    fn default() -> Self {
        LayoutParams {
            type_: wtype::TYPE_APPLICATION,
            flags: 0,
            private_flags: 0,
            soft_input_mode: 0,
            gravity: 0,
            x: 0,
            y: 0,
            width: MATCH_PARENT,
            height: MATCH_PARENT,
            horizontal_margin: 0.0,
            vertical_margin: 0.0,
            alpha: 1.0,
            format: -1, // PixelFormat.OPAQUE
            token: None,
            package_name: String::new(),
            title: String::new(),
            layout_in_display_cutout_mode: cutout_mode::DEFAULT,
            fit_insets_types: itype::SYSTEM_BARS,
            fit_insets_sides: side::ALL,
            fit_insets_ignoring_visibility: false,
            provided_insets: None,
            surface_insets: Rect::EMPTY,
            input_features: 0,
            screen_orientation: orient::UNSPECIFIED,
            system_ui_visibility: 0,
            insets_behavior: 1, // BEHAVIOR_DEFAULT = BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            insets_appearance: 0,
            hide_timeout_ms: -1,
            receive_insets_ignoring_z_order: false,
        }
    }
}

impl LayoutParams {
    pub fn new(type_: i32) -> LayoutParams {
        LayoutParams { type_, ..Default::default() }
    }
    pub fn with_token(mut self, t: TokenId) -> Self {
        self.token = Some(t);
        self
    }
    pub fn with_flags(mut self, f: i32) -> Self {
        self.flags |= f;
        self
    }
    pub fn with_title(mut self, t: &str) -> Self {
        self.title = t.to_string();
        self
    }
    pub fn with_package(mut self, p: &str) -> Self {
        self.package_name = p.to_string();
        self
    }
    pub fn with_size(mut self, w: i32, h: i32) -> Self {
        self.width = w;
        self.height = h;
        self
    }
    pub fn with_gravity(mut self, g: i32) -> Self {
        self.gravity = g;
        self
    }
    /// `LayoutParams.isFullscreen()`: at (0,0) and MATCH_PARENT x MATCH_PARENT.
    pub fn is_fullscreen(&self) -> bool {
        self.x == 0 && self.y == 0 && self.width == MATCH_PARENT && self.height == MATCH_PARENT
    }
    pub fn is_sub_window(&self) -> bool {
        (wtype::FIRST_SUB_WINDOW..=wtype::LAST_SUB_WINDOW).contains(&self.type_)
    }
    pub fn is_app_window(&self) -> bool {
        (wtype::FIRST_APPLICATION_WINDOW..=wtype::LAST_APPLICATION_WINDOW).contains(&self.type_)
    }
    pub fn is_system_window(&self) -> bool {
        (wtype::FIRST_SYSTEM_WINDOW..=wtype::LAST_SYSTEM_WINDOW).contains(&self.type_)
    }
    pub fn soft_input_adjust(&self) -> i32 {
        self.soft_input_mode & softinput::MASK_ADJUST
    }
}

/// Identity and privileges of a window client, established by the adapter from the binder
/// caller and the permission service when it opens a session (`Session` fields).
#[derive(Clone, Debug, PartialEq)]
pub struct CallerInfo {
    pub uid: i32,
    pub pid: i32,
    pub package: String,
    /// `INTERNAL_SYSTEM_WINDOW` held (`Session.mCanAddInternalSystemWindow`).
    pub can_add_internal_system_window: bool,
    /// `SYSTEM_ALERT_WINDOW` app-op allowed (or `SYSTEM_APPLICATION_OVERLAY` held): the caller
    /// may add `TYPE_APPLICATION_OVERLAY` windows.
    pub can_draw_overlays: bool,
    /// `STATUS_BAR_SERVICE` held (needed for system bar panels and `providedInsets`).
    pub has_status_bar_permission: bool,
    /// `Session.mCanSetUnrestrictedGestureExclusion`.
    pub can_set_unrestricted_gesture_exclusion: bool,
    /// `MANAGE_APP_TOKENS` held (`addWindowToken`).
    pub can_manage_app_tokens: bool,
    /// `targetSdkVersion` of the caller's package.
    pub target_sdk: i32,
    /// UID is `Process.SYSTEM_UID`.
    pub is_system: bool,
}

impl CallerInfo {
    /// A plain, unprivileged third-party app.
    pub fn app(uid: i32, pid: i32, package: &str) -> CallerInfo {
        CallerInfo {
            uid,
            pid,
            package: package.to_string(),
            can_add_internal_system_window: false,
            can_draw_overlays: false,
            has_status_bar_permission: false,
            can_set_unrestricted_gesture_exclusion: false,
            can_manage_app_tokens: false,
            target_sdk: 36,
            is_system: false,
        }
    }
    /// The IME process or another privileged system client.
    pub fn privileged(uid: i32, pid: i32, package: &str) -> CallerInfo {
        CallerInfo {
            can_add_internal_system_window: true,
            can_draw_overlays: true,
            has_status_bar_permission: true,
            can_set_unrestricted_gesture_exclusion: true,
            can_manage_app_tokens: true,
            is_system: uid == 1000,
            ..CallerInfo::app(uid, pid, package)
        }
    }
}
