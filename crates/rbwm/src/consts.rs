//! Android constants used by the window manager (values from Android 16 QPR2 `android16`).
//! Every group cites the AOSP class that defines it.

#![allow(missing_docs)]

/// `android.view.WindowManager.LayoutParams` window types.
pub mod wtype {
    pub const FIRST_APPLICATION_WINDOW: i32 = 1;
    pub const TYPE_BASE_APPLICATION: i32 = 1;
    pub const TYPE_APPLICATION: i32 = 2;
    pub const TYPE_APPLICATION_STARTING: i32 = 3;
    pub const TYPE_DRAWN_APPLICATION: i32 = 4;
    pub const LAST_APPLICATION_WINDOW: i32 = 99;
    pub const FIRST_SUB_WINDOW: i32 = 1000;
    pub const TYPE_APPLICATION_PANEL: i32 = FIRST_SUB_WINDOW;
    pub const TYPE_APPLICATION_MEDIA: i32 = FIRST_SUB_WINDOW + 1;
    pub const TYPE_APPLICATION_SUB_PANEL: i32 = FIRST_SUB_WINDOW + 2;
    pub const TYPE_APPLICATION_ATTACHED_DIALOG: i32 = FIRST_SUB_WINDOW + 3;
    pub const TYPE_APPLICATION_MEDIA_OVERLAY: i32 = FIRST_SUB_WINDOW + 4;
    pub const TYPE_APPLICATION_ABOVE_SUB_PANEL: i32 = FIRST_SUB_WINDOW + 5;
    pub const LAST_SUB_WINDOW: i32 = 1999;
    pub const FIRST_SYSTEM_WINDOW: i32 = 2000;
    pub const TYPE_STATUS_BAR: i32 = FIRST_SYSTEM_WINDOW;
    pub const TYPE_SEARCH_BAR: i32 = FIRST_SYSTEM_WINDOW + 1;
    pub const TYPE_PHONE: i32 = FIRST_SYSTEM_WINDOW + 2;
    pub const TYPE_SYSTEM_ALERT: i32 = FIRST_SYSTEM_WINDOW + 3;
    pub const TYPE_KEYGUARD: i32 = FIRST_SYSTEM_WINDOW + 4;
    pub const TYPE_TOAST: i32 = FIRST_SYSTEM_WINDOW + 5;
    pub const TYPE_SYSTEM_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 6;
    pub const TYPE_PRIORITY_PHONE: i32 = FIRST_SYSTEM_WINDOW + 7;
    pub const TYPE_SYSTEM_DIALOG: i32 = FIRST_SYSTEM_WINDOW + 8;
    pub const TYPE_KEYGUARD_DIALOG: i32 = FIRST_SYSTEM_WINDOW + 9;
    pub const TYPE_SYSTEM_ERROR: i32 = FIRST_SYSTEM_WINDOW + 10;
    pub const TYPE_INPUT_METHOD: i32 = FIRST_SYSTEM_WINDOW + 11;
    pub const TYPE_INPUT_METHOD_DIALOG: i32 = FIRST_SYSTEM_WINDOW + 12;
    pub const TYPE_WALLPAPER: i32 = FIRST_SYSTEM_WINDOW + 13;
    pub const TYPE_STATUS_BAR_PANEL: i32 = FIRST_SYSTEM_WINDOW + 14;
    pub const TYPE_SECURE_SYSTEM_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 15;
    pub const TYPE_DRAG: i32 = FIRST_SYSTEM_WINDOW + 16;
    pub const TYPE_STATUS_BAR_SUB_PANEL: i32 = FIRST_SYSTEM_WINDOW + 17;
    pub const TYPE_POINTER: i32 = FIRST_SYSTEM_WINDOW + 18;
    pub const TYPE_NAVIGATION_BAR: i32 = FIRST_SYSTEM_WINDOW + 19;
    pub const TYPE_VOLUME_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 20;
    pub const TYPE_BOOT_PROGRESS: i32 = FIRST_SYSTEM_WINDOW + 21;
    pub const TYPE_INPUT_CONSUMER: i32 = FIRST_SYSTEM_WINDOW + 22;
    pub const TYPE_NAVIGATION_BAR_PANEL: i32 = FIRST_SYSTEM_WINDOW + 24;
    pub const TYPE_DISPLAY_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 26;
    pub const TYPE_MAGNIFICATION_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 27;
    pub const TYPE_PRIVATE_PRESENTATION: i32 = FIRST_SYSTEM_WINDOW + 30;
    pub const TYPE_VOICE_INTERACTION: i32 = FIRST_SYSTEM_WINDOW + 31;
    pub const TYPE_ACCESSIBILITY_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 32;
    pub const TYPE_VOICE_INTERACTION_STARTING: i32 = FIRST_SYSTEM_WINDOW + 33;
    pub const TYPE_DOCK_DIVIDER: i32 = FIRST_SYSTEM_WINDOW + 34;
    pub const TYPE_QS_DIALOG: i32 = FIRST_SYSTEM_WINDOW + 35;
    pub const TYPE_SCREENSHOT: i32 = FIRST_SYSTEM_WINDOW + 36;
    pub const TYPE_PRESENTATION: i32 = FIRST_SYSTEM_WINDOW + 37;
    pub const TYPE_APPLICATION_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 38;
    pub const TYPE_ACCESSIBILITY_MAGNIFICATION_OVERLAY: i32 = FIRST_SYSTEM_WINDOW + 39;
    pub const TYPE_NOTIFICATION_SHADE: i32 = FIRST_SYSTEM_WINDOW + 40;
    pub const TYPE_STATUS_BAR_ADDITIONAL: i32 = FIRST_SYSTEM_WINDOW + 41;
    pub const LAST_SYSTEM_WINDOW: i32 = 2999;

    /// `LayoutParams.isSystemAlertWindowType`.
    pub fn is_system_alert_window_type(t: i32) -> bool {
        matches!(
            t,
            TYPE_PHONE | TYPE_PRIORITY_PHONE | TYPE_SYSTEM_ALERT | TYPE_SYSTEM_ERROR | TYPE_SYSTEM_OVERLAY | TYPE_APPLICATION_OVERLAY
        )
    }
}

/// `LayoutParams.FLAG_*`.
pub mod flag {
    pub const DIM_BEHIND: i32 = 0x2;
    pub const NOT_FOCUSABLE: i32 = 0x8;
    pub const NOT_TOUCHABLE: i32 = 0x10;
    pub const NOT_TOUCH_MODAL: i32 = 0x20;
    pub const KEEP_SCREEN_ON: i32 = 0x80;
    pub const LAYOUT_IN_SCREEN: i32 = 0x100;
    pub const LAYOUT_NO_LIMITS: i32 = 0x200;
    pub const FULLSCREEN: i32 = 0x400;
    pub const FORCE_NOT_FULLSCREEN: i32 = 0x800;
    pub const SECURE: i32 = 0x2000;
    pub const SCALED: i32 = 0x4000;
    pub const LAYOUT_INSET_DECOR: i32 = 0x10000;
    pub const ALT_FOCUSABLE_IM: i32 = 0x20000;
    pub const WATCH_OUTSIDE_TOUCH: i32 = 0x40000;
    pub const SHOW_WHEN_LOCKED: i32 = 0x80000;
    pub const SHOW_WALLPAPER: i32 = 0x100000;
    pub const HARDWARE_ACCELERATED: i32 = 0x0100_0000;
    pub const SLIPPERY: i32 = 0x2000_0000;
}

/// `LayoutParams.PRIVATE_FLAG_*`.
pub mod pflag {
    pub const SYSTEM_APPLICATION_OVERLAY: i32 = 1 << 3;
    pub const SYSTEM_ERROR: i32 = 1 << 8;
    pub const EDGE_TO_EDGE_ENFORCED: i32 = 1 << 11;
    pub const LAYOUT_SIZE_EXTENDED_BY_CUTOUT: i32 = 1 << 12;
    pub const LAYOUT_CHILD_WINDOW_IN_PARENT_FRAME: i32 = 1 << 14;
    pub const FORCE_DRAW_BAR_BACKGROUNDS: i32 = 1 << 15;
    pub const IS_ROUNDED_CORNERS_OVERLAY: i32 = 1 << 20;
    pub const CONSUME_IME_INSETS: i32 = 1 << 25;
    pub const OPT_OUT_EDGE_TO_EDGE: i32 = 1 << 26;
    pub const INPUT_METHOD_WINDOW: i32 = 1 << 27;
    pub const TRUSTED_OVERLAY: i32 = 1 << 29;
    pub const INSET_PARENT_FRAME_BY_IME: i32 = 1 << 30;
    pub const INTERCEPT_GLOBAL_DRAG_AND_DROP: i32 = i32::MIN; // 1 << 31
}

/// `LayoutParams.SOFT_INPUT_*`.
pub mod softinput {
    pub const MASK_STATE: i32 = 0x0f;
    pub const STATE_UNSPECIFIED: i32 = 0;
    pub const STATE_HIDDEN: i32 = 2;
    pub const STATE_VISIBLE: i32 = 4;
    pub const MASK_ADJUST: i32 = 0xf0;
    pub const ADJUST_UNSPECIFIED: i32 = 0x00;
    pub const ADJUST_RESIZE: i32 = 0x10;
    pub const ADJUST_PAN: i32 = 0x20;
    pub const ADJUST_NOTHING: i32 = 0x30;
}

/// `LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_*`.
pub mod cutout_mode {
    pub const DEFAULT: i32 = 0;
    pub const SHORT_EDGES: i32 = 1;
    pub const NEVER: i32 = 2;
    pub const ALWAYS: i32 = 3;
}

/// `ViewGroup.LayoutParams`.
pub const MATCH_PARENT: i32 = -1;
pub const WRAP_CONTENT: i32 = -2;

/// `View.VISIBLE/INVISIBLE/GONE`.
pub const VIEW_VISIBLE: i32 = 0;
pub const VIEW_INVISIBLE: i32 = 4;
pub const VIEW_GONE: i32 = 8;

/// `WindowManagerGlobal.ADD_*` and `RELAYOUT_*`.
pub mod add {
    pub const ADD_FLAG_IN_TOUCH_MODE: i32 = 0x1;
    pub const ADD_FLAG_APP_VISIBLE: i32 = 0x2;
    pub const ADD_OKAY: i32 = 0;
    pub const ADD_BAD_APP_TOKEN: i32 = -1;
    pub const ADD_BAD_SUBWINDOW_TOKEN: i32 = -2;
    pub const ADD_NOT_APP_TOKEN: i32 = -3;
    pub const ADD_APP_EXITING: i32 = -4;
    pub const ADD_DUPLICATE_ADD: i32 = -5;
    pub const ADD_STARTING_NOT_NEEDED: i32 = -6;
    pub const ADD_MULTIPLE_SINGLETON: i32 = -7;
    pub const ADD_PERMISSION_DENIED: i32 = -8;
    pub const ADD_INVALID_DISPLAY: i32 = -9;
    pub const ADD_INVALID_TYPE: i32 = -10;
    pub const ADD_INVALID_USER: i32 = -11;
}
pub mod relayout {
    pub const RELAYOUT_RES_FIRST_TIME: i32 = 1;
    pub const RELAYOUT_RES_SURFACE_CHANGED: i32 = 1 << 1;
    pub const RELAYOUT_RES_SURFACE_RESIZED: i32 = 1 << 2;
    pub const RELAYOUT_RES_CANCEL_AND_REDRAW: i32 = 1 << 3;
    pub const RELAYOUT_INSETS_PENDING: i32 = 0x1;
}

/// `WindowInsets.Type` bit values (`WindowInsets.Type.*`).
pub mod itype {
    pub const STATUS_BARS: u32 = 1 << 0;
    pub const NAVIGATION_BARS: u32 = 1 << 1;
    pub const CAPTION_BAR: u32 = 1 << 2;
    pub const IME: u32 = 1 << 3;
    pub const SYSTEM_GESTURES: u32 = 1 << 4;
    pub const MANDATORY_SYSTEM_GESTURES: u32 = 1 << 5;
    pub const TAPPABLE_ELEMENT: u32 = 1 << 6;
    pub const DISPLAY_CUTOUT: u32 = 1 << 7;
    pub const SYSTEM_OVERLAYS: u32 = 1 << 8;
    pub const ALL: u32 = STATUS_BARS
        | NAVIGATION_BARS
        | CAPTION_BAR
        | IME
        | SYSTEM_GESTURES
        | MANDATORY_SYSTEM_GESTURES
        | TAPPABLE_ELEMENT
        | DISPLAY_CUTOUT
        | SYSTEM_OVERLAYS;
    /// `Type.defaultVisible()`.
    pub const DEFAULT_VISIBLE: u32 = ALL & !IME;
    /// `Type.systemBars()`.
    pub const SYSTEM_BARS: u32 = STATUS_BARS | NAVIGATION_BARS | CAPTION_BAR | SYSTEM_OVERLAYS;
    /// Types a client may control with `WindowInsetsController` (`InsetsPolicy.CONTROLLABLE_TYPES`).
    pub const CONTROLLABLE: u32 = STATUS_BARS | NAVIGATION_BARS | IME;

    /// `Type.indexOf`: the bit position of a single type.
    pub fn index_of(t: u32) -> i32 {
        t.trailing_zeros() as i32
    }
}

/// `WindowInsets.Side`.
pub mod side {
    pub const LEFT: u32 = 1;
    pub const TOP: u32 = 2;
    pub const RIGHT: u32 = 4;
    pub const BOTTOM: u32 = 8;
    pub const ALL: u32 = LEFT | TOP | RIGHT | BOTTOM;
}

/// `WindowConfiguration`.
pub mod wmode {
    pub const WINDOWING_MODE_UNDEFINED: i32 = 0;
    pub const WINDOWING_MODE_FULLSCREEN: i32 = 1;
    pub const WINDOWING_MODE_PINNED: i32 = 2;
    pub const WINDOWING_MODE_FREEFORM: i32 = 5;
    pub const WINDOWING_MODE_MULTI_WINDOW: i32 = 6;
    pub const ACTIVITY_TYPE_UNDEFINED: i32 = 0;
    pub const ACTIVITY_TYPE_STANDARD: i32 = 1;
    pub const ACTIVITY_TYPE_HOME: i32 = 2;
    pub const ACTIVITY_TYPE_RECENTS: i32 = 3;
    pub const ROTATION_UNDEFINED: i32 = -1;

    /// `WindowConfiguration.isFloating`.
    pub fn is_floating(m: i32) -> bool {
        m == WINDOWING_MODE_FREEFORM || m == WINDOWING_MODE_PINNED
    }
    /// `WindowConfiguration.inMultiWindowMode`.
    pub fn in_multi_window_mode(m: i32) -> bool {
        m != WINDOWING_MODE_FULLSCREEN && m != WINDOWING_MODE_UNDEFINED
    }
}

/// `android.view.Surface.ROTATION_*`.
pub const ROTATION_0: i32 = 0;
pub const ROTATION_90: i32 = 1;
pub const ROTATION_180: i32 = 2;
pub const ROTATION_270: i32 = 3;

/// `ActivityInfo.SCREEN_ORIENTATION_*`.
pub mod orient {
    pub const UNSET: i32 = -2;
    pub const UNSPECIFIED: i32 = -1;
    pub const LANDSCAPE: i32 = 0;
    pub const PORTRAIT: i32 = 1;
    pub const USER: i32 = 2;
    pub const BEHIND: i32 = 3;
    pub const SENSOR: i32 = 4;
    pub const NOSENSOR: i32 = 5;
    pub const SENSOR_LANDSCAPE: i32 = 6;
    pub const SENSOR_PORTRAIT: i32 = 7;
    pub const REVERSE_LANDSCAPE: i32 = 8;
    pub const REVERSE_PORTRAIT: i32 = 9;
    pub const FULL_SENSOR: i32 = 10;
    pub const LOCKED: i32 = 14;
}

/// `DisplayManagerGlobal` display events and internal listener flags.
pub mod devent {
    pub const EVENT_DISPLAY_ADDED: i32 = 1;
    pub const EVENT_DISPLAY_BASIC_CHANGED: i32 = 2;
    pub const EVENT_DISPLAY_REMOVED: i32 = 3;
    pub const EVENT_DISPLAY_BRIGHTNESS_CHANGED: i32 = 4;
    pub const EVENT_DISPLAY_HDR_SDR_RATIO_CHANGED: i32 = 5;
    pub const EVENT_DISPLAY_CONNECTED: i32 = 6;
    pub const EVENT_DISPLAY_DISCONNECTED: i32 = 7;
    pub const EVENT_DISPLAY_REFRESH_RATE_CHANGED: i32 = 8;
    pub const EVENT_DISPLAY_STATE_CHANGED: i32 = 9;
    pub const EVENT_DISPLAY_COMMITTED_STATE_CHANGED: i32 = 10;

    pub const FLAG_DISPLAY_ADDED: i64 = 1 << 0;
    pub const FLAG_DISPLAY_BASIC_CHANGED: i64 = 1 << 1;
    pub const FLAG_DISPLAY_REMOVED: i64 = 1 << 2;
    pub const FLAG_DISPLAY_BRIGHTNESS_CHANGED: i64 = 1 << 3;
    pub const FLAG_DISPLAY_HDR_SDR_RATIO_CHANGED: i64 = 1 << 4;
    pub const FLAG_DISPLAY_CONNECTION_CHANGED: i64 = 1 << 5;
    pub const FLAG_DISPLAY_REFRESH_RATE: i64 = 1 << 6;
    pub const FLAG_DISPLAY_STATE: i64 = 1 << 7;
    pub const FLAG_TOPOLOGY_UPDATED: i64 = 1 << 8;
    pub const FLAG_DISPLAY_COMMITTED_STATE_CHANGED: i64 = 1 << 9;
    /// Mask `DisplayManagerService.BinderService.registerCallback` uses for the legacy call.
    pub const LEGACY_REGISTER_MASK: i64 = FLAG_DISPLAY_ADDED | FLAG_DISPLAY_BASIC_CHANGED | FLAG_DISPLAY_REFRESH_RATE | FLAG_DISPLAY_REMOVED;
}

/// `android.view.Display` constants.
pub mod disp {
    pub const DEFAULT_DISPLAY: i32 = 0;
    pub const INVALID_DISPLAY: i32 = -1;
    pub const TYPE_INTERNAL: i32 = 1;
    pub const TYPE_EXTERNAL: i32 = 2;
    pub const TYPE_VIRTUAL: i32 = 5;
    pub const FLAG_SUPPORTS_PROTECTED_BUFFERS: i32 = 1;
    pub const FLAG_SECURE: i32 = 2;
    pub const FLAG_PRIVATE: i32 = 4;
    pub const FLAG_PRESENTATION: i32 = 8;
    pub const FLAG_ROUND: i32 = 16;
    pub const FLAG_TRUSTED: i32 = 1 << 7;
    pub const FLAG_OWN_DISPLAY_GROUP: i32 = 1 << 8;
    pub const FLAG_OWN_FOCUS: i32 = 1 << 11;
    pub const STATE_UNKNOWN: i32 = 0;
    pub const STATE_OFF: i32 = 1;
    pub const STATE_ON: i32 = 2;
    pub const REMOVE_MODE_MOVE_CONTENT_TO_PRIMARY: i32 = 0;
    pub const REMOVE_MODE_DESTROY_CONTENT: i32 = 1;
    pub const INVALID_MODE_ID: i32 = -1;
}

/// `Configuration` constants.
pub mod cfg {
    pub const ORIENTATION_UNDEFINED: i32 = 0;
    pub const ORIENTATION_PORTRAIT: i32 = 1;
    pub const ORIENTATION_LANDSCAPE: i32 = 2;
    pub const SCREENLAYOUT_SIZE_MASK: i32 = 0x0f;
    pub const SCREENLAYOUT_SIZE_SMALL: i32 = 1;
    pub const SCREENLAYOUT_SIZE_NORMAL: i32 = 2;
    pub const SCREENLAYOUT_SIZE_LARGE: i32 = 3;
    pub const SCREENLAYOUT_SIZE_XLARGE: i32 = 4;
    pub const SCREENLAYOUT_LONG_MASK: i32 = 0x30;
    pub const SCREENLAYOUT_LONG_NO: i32 = 0x10;
    pub const SCREENLAYOUT_LONG_YES: i32 = 0x20;
    pub const SCREENLAYOUT_ROUND_MASK: i32 = 0x300;
    pub const SCREENLAYOUT_ROUND_NO: i32 = 0x100;
    pub const SCREENLAYOUT_ROUND_YES: i32 = 0x200;
    pub const SCREENLAYOUT_COMPAT_NEEDED: i32 = 0x1000_0000;
    pub const SCREENLAYOUT_LAYOUTDIR_LTR: i32 = 0x40;
    pub const UI_MODE_TYPE_NORMAL: i32 = 1;
    pub const UI_MODE_NIGHT_NO: i32 = 0x10;
    pub const UI_MODE_NIGHT_YES: i32 = 0x20;
    pub const UI_MODE_NIGHT_MASK: i32 = 0x30;
    pub const DENSITY_DPI_DEFAULT: i32 = 160;
}

/// Layout bounds used by `WindowLayout` (`MIN_X` etc).
pub const MIN_X: i32 = -100000;
pub const MIN_Y: i32 = -100000;
pub const MAX_X: i32 = 100000;
pub const MAX_Y: i32 = 100000;
