//! Window and display descriptions handed to the dispatcher by the window manager (`rbwm`).
//! Equivalent of `gui::WindowInfo` (libs/gui/include/gui/WindowInfo.h), `os::InputConfig`
//! (InputConfig.aidl), `gui::DisplayInfo` and `InputApplicationInfo`.
//!
//! In Android 16 SurfaceFlinger forwards these (`WindowInfosListener`); in Rubisco the WM calls
//! `Dispatcher::set_input_windows(display, windows)` directly. **The vector order is z-order,
//! front to back** (first element = topmost), as in the C++ `mWindowHandlesByDisplay`.

use crate::event::{DisplayId, Nsecs};
use crate::geom::{Rect, Region, Transform};
use crate::transport::Token;
use crate::consts::*;

/// `os::InputConfig` flags (InputConfig.aidl), a bitset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct InputConfig(pub u32);

impl InputConfig {
    pub const DEFAULT: InputConfig = InputConfig(0);
    pub const NO_INPUT_CHANNEL: u32 = 1 << 0;
    pub const NOT_VISIBLE: u32 = 1 << 1;
    pub const NOT_FOCUSABLE: u32 = 1 << 2;
    pub const NOT_TOUCHABLE: u32 = 1 << 3;
    pub const DEPRECATED_PREVENT_SPLITTING: u32 = 1 << 4;
    pub const DUPLICATE_TOUCH_TO_WALLPAPER: u32 = 1 << 5;
    pub const IS_WALLPAPER: u32 = 1 << 6;
    pub const PAUSE_DISPATCHING: u32 = 1 << 7;
    pub const TRUSTED_OVERLAY: u32 = 1 << 8;
    pub const WATCH_OUTSIDE_TOUCH: u32 = 1 << 9;
    pub const SLIPPERY: u32 = 1 << 10;
    pub const DISABLE_USER_ACTIVITY: u32 = 1 << 11;
    pub const DROP_INPUT: u32 = 1 << 12;
    pub const DROP_INPUT_IF_OBSCURED: u32 = 1 << 13;
    pub const SPY: u32 = 1 << 14;
    pub const INTERCEPTS_STYLUS: u32 = 1 << 15;
    pub const CLONE: u32 = 1 << 16;
    pub const GLOBAL_STYLUS_BLOCKS_TOUCH: u32 = 1 << 17;
    pub const SENSITIVE_FOR_PRIVACY: u32 = 1 << 18;
    pub const DISPLAY_TOPOLOGY_AWARE: u32 = 1 << 19;
    pub const DO_NOT_PILFER: u32 = 1 << 20;

    pub fn test(&self, flag: u32) -> bool {
        self.0 & flag == flag
    }
    pub fn set(&mut self, flag: u32, value: bool) {
        if value {
            self.0 |= flag;
        } else {
            self.0 &= !flag;
        }
    }
    pub fn with(mut self, flag: u32) -> InputConfig {
        self.0 |= flag;
        self
    }
}

/// `WindowManager.LayoutParams` flags (`WindowInfo::Flag`), the ones input cares about.
pub mod layout_flags {
    pub const NOT_FOCUSABLE: u32 = 0x0000_0008;
    pub const NOT_TOUCHABLE: u32 = 0x0000_0010;
    pub const NOT_TOUCH_MODAL: u32 = 0x0000_0020;
    pub const WATCH_OUTSIDE_TOUCH: u32 = 0x0004_0000;
    pub const SPLIT_TOUCH: u32 = 0x0080_0000;
    pub const SLIPPERY: u32 = 0x2000_0000;
}

/// `WindowManager.LayoutParams.INPUT_FEATURE_*`
pub mod input_features {
    pub const NO_INPUT_CHANNEL: u32 = 1 << 0;
    pub const DISABLE_USER_ACTIVITY: u32 = 1 << 1;
    pub const SPY: u32 = 1 << 2;
    pub const SENSITIVE_FOR_PRIVACY: u32 = 1 << 3;
    pub const DISPLAY_TOPOLOGY_AWARE: u32 = 1 << 4;
}

/// `WindowManager.LayoutParams.TYPE_*` values input code compares against.
pub mod window_type {
    pub const UNKNOWN: i32 = 0;
    pub const BASE_APPLICATION: i32 = 1;
    pub const APPLICATION: i32 = 2;
    pub const APPLICATION_STARTING: i32 = 3;
    pub const APPLICATION_PANEL: i32 = 1000;
    pub const STATUS_BAR: i32 = 2000;
    pub const INPUT_METHOD: i32 = 2011;
    pub const WALLPAPER: i32 = 2013;
    pub const NAVIGATION_BAR: i32 = 2019;
}

impl InputConfig {
    /// `InputConfigAdapter.getInputConfigFromWindowParams` (WM): the config bits derived from
    /// layout params type, flags and input features.
    pub fn from_window_params(window_type: i32, flags: u32, input_features: u32) -> InputConfig {
        let mut c = InputConfig::DEFAULT;
        if window_type == self::window_type::WALLPAPER {
            c.set(InputConfig::IS_WALLPAPER, true);
        }
        c.set(InputConfig::NOT_TOUCHABLE, flags & layout_flags::NOT_TOUCHABLE != 0);
        c.set(InputConfig::WATCH_OUTSIDE_TOUCH, flags & layout_flags::WATCH_OUTSIDE_TOUCH != 0);
        c.set(InputConfig::SLIPPERY, flags & layout_flags::SLIPPERY != 0);
        c.set(InputConfig::NO_INPUT_CHANNEL, input_features & input_features::NO_INPUT_CHANNEL != 0);
        c.set(InputConfig::DISABLE_USER_ACTIVITY, input_features & input_features::DISABLE_USER_ACTIVITY != 0);
        c.set(InputConfig::SPY, input_features & input_features::SPY != 0);
        c.set(InputConfig::SENSITIVE_FOR_PRIVACY, input_features & input_features::SENSITIVE_FOR_PRIVACY != 0);
        c.set(InputConfig::DISPLAY_TOPOLOGY_AWARE, input_features & input_features::DISPLAY_TOPOLOGY_AWARE != 0);
        c
    }
}

/// `TouchOcclusionMode` (WindowInfo.h)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchOcclusionMode {
    /// Obscuring touches from this window are always blocked.
    BlockUntrusted,
    /// Use the window's alpha; stacked alphas of one uid are combined.
    UseOpacity,
    /// Never obscures.
    Allow,
}

/// `InputApplicationInfo` / `InputApplicationHandle`: the application a window belongs to
/// (the Activity's `ActivityRecord` token), also what "focused application" means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationInfo {
    pub name: String,
    pub token: Option<Token>,
    pub dispatching_timeout: Nsecs,
}

impl ApplicationInfo {
    pub fn new(name: &str, token: Token) -> ApplicationInfo {
        ApplicationInfo {
            name: name.to_string(),
            token: Some(token),
            dispatching_timeout: DEFAULT_INPUT_DISPATCHING_TIMEOUT_NS,
        }
    }
}

/// One input window (`gui::WindowInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    /// Connection token of the window's input channel (`None` = `NO_INPUT_CHANNEL`). Several
    /// windows (clones) may share a token; a token identifies the *connection*.
    pub token: Option<Token>,
    /// Unique window id (unique across displays).
    pub id: i32,
    pub name: String,
    /// ANR timeout for this window (default 5 s; WM uses the ActivityRecord's).
    pub dispatching_timeout: Nsecs,
    /// Window frame in display coordinates (used for occlusion, `[left, right) x [top, bottom)`).
    pub frame: Rect,
    /// Global scale applied to TOUCH_*/TOOL_* axes of delivered events (`globalScaleFactor`).
    pub global_scale_factor: f32,
    /// 0.0..=1.0
    pub alpha: f32,
    /// Display space -> window input space. For a freeform window at `(left, top)` this is
    /// `Transform::for_window(left, top, scale)` (see `docs/core/rbinput.md`, "Coordinates").
    pub transform: Transform,
    /// Touchable region in display coordinates.
    pub touchable_region: Region,
    pub touch_occlusion_mode: TouchOcclusionMode,
    pub owner_pid: i32,
    pub owner_uid: i32,
    pub package_name: String,
    pub input_config: InputConfig,
    pub display_id: DisplayId,
    pub application: Option<ApplicationInfo>,
    /// Layout params type (`TYPE_*`) and flags (`FLAG_*`), informational and used by `is_modal`.
    pub layout_params_type: i32,
    pub layout_params_flags: u32,
    /// Window to hand focus to when this one becomes focusable (`focusTransferTarget`).
    pub focus_transfer_target: Option<Token>,
}

impl WindowInfo {
    /// A visible, focusable, touchable, opaque window with a touchable region equal to its frame
    /// and an identity transform. Everything else defaulted (`ownerUid` = `id` so that distinct
    /// test windows belong to distinct uids unless set otherwise).
    pub fn new(id: i32, name: &str, token: Option<Token>, display_id: DisplayId, frame: Rect) -> WindowInfo {
        WindowInfo {
            token,
            id,
            name: name.to_string(),
            dispatching_timeout: DEFAULT_INPUT_DISPATCHING_TIMEOUT_NS,
            frame,
            global_scale_factor: 1.0,
            alpha: 1.0,
            transform: Transform::IDENTITY,
            touchable_region: Region::from_rect(frame),
            touch_occlusion_mode: TouchOcclusionMode::BlockUntrusted,
            owner_pid: 1000 + id,
            owner_uid: 10000 + id,
            package_name: String::new(),
            input_config: InputConfig::DEFAULT,
            display_id,
            application: None,
            layout_params_type: window_type::APPLICATION,
            layout_params_flags: 0,
            focus_transfer_target: None,
        }
    }
    /// The spy window `IInputManager.monitorGestureInput` creates
    /// (`GestureMonitorSpyWindow.java`): a trusted, non-focusable spy covering `display_bounds`
    /// that sees every pointer gesture on the display and can `pilfer_pointers`.
    pub fn gesture_monitor(
        id: i32,
        name: &str,
        token: Token,
        display_id: DisplayId,
        display_bounds: Rect,
        pid: i32,
        uid: i32,
    ) -> WindowInfo {
        let mut w = WindowInfo::new(id, &format!("[Gesture Monitor] {name}"), Some(token), display_id, display_bounds);
        w.layout_params_type = 2015; // TYPE_SECURE_SYSTEM_OVERLAY
        w.owner_pid = pid;
        w.owner_uid = uid;
        w.input_config = InputConfig(InputConfig::NOT_FOCUSABLE | InputConfig::SPY | InputConfig::TRUSTED_OVERLAY);
        w
    }
    pub fn is_spy(&self) -> bool {
        self.input_config.test(InputConfig::SPY)
    }
    pub fn intercepts_stylus(&self) -> bool {
        self.input_config.test(InputConfig::INTERCEPTS_STYLUS)
    }
    /// `LayoutParams.isModal()`: `(flags & (NOT_TOUCH_MODAL | NOT_FOCUSABLE)) == 0`. WM then sets
    /// the touchable region to the whole display (`WindowState.getEffectiveTouchableRegion`).
    pub fn is_modal(&self) -> bool {
        self.layout_params_flags & (layout_flags::NOT_TOUCH_MODAL | layout_flags::NOT_FOCUSABLE) == 0
    }
    pub fn with_config(mut self, flag: u32) -> WindowInfo {
        self.input_config.set(flag, true);
        self
    }
    pub fn with_uid(mut self, uid: i32) -> WindowInfo {
        self.owner_uid = uid;
        self
    }
    pub fn with_transform(mut self, t: Transform) -> WindowInfo {
        self.transform = t;
        self
    }
    pub fn with_application(mut self, app: ApplicationInfo) -> WindowInfo {
        self.application = Some(app);
        self
    }
    pub fn application_token(&self) -> Option<Token> {
        self.application.as_ref().and_then(|a| a.token)
    }
}

/// `gui::DisplayInfo` as far as input needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub display_id: DisplayId,
    pub logical_width: i32,
    pub logical_height: i32,
    /// Display (physical, un-rotated) space -> logical display space (`DisplayInfo::transform`).
    /// Events arrive in display space; hit-tests use the logical space (rotation).
    pub transform: Transform,
}

impl DisplayInfo {
    pub fn new(display_id: DisplayId, w: i32, h: i32) -> DisplayInfo {
        DisplayInfo { display_id, logical_width: w, logical_height: h, transform: Transform::IDENTITY }
    }
}
