//! Binder transaction codes (`FIRST_CALL_TRANSACTION + index in the .aidl`, 1-based) of the
//! interfaces the window manager / display manager / SurfaceFlinger conversations use, generated
//! by reading the method order of the Android 16 QPR2 AIDL files:
//!
//! * `android.view.IWindowSession`, `IWindow`, `IWindowManager`, `IWindowSessionCallback`:
//!   frameworks/base/core/java/android/view/*.aidl
//! * `android.hardware.display.IDisplayManager`, `IDisplayManagerCallback`:
//!   frameworks/base/core/java/android/hardware/display/*.aidl
//! * `android.gui.ISurfaceComposer` (the AIDL half, service name `SurfaceFlingerAIDL`) and
//!   `android.gui.ISurfaceComposerClient`: frameworks/native/libs/gui/aidl/android/gui/*.aidl
//!
//! A `// oneway` marker is a method declared `oneway`. `IWindow`, `IWindowSessionCallback` and
//! `IDisplayManagerCallback` are declared `oneway interface`: every method of them is oneway.
//! The handwritten `android.ui.ISurfaceComposer` (service name `SurfaceFlinger`, only
//! `setTransactionState` plus debug codes) is in [`sf_legacy`].

#![allow(dead_code)]

pub mod iwindow_session {
    pub const DESCRIPTOR: &str = "android.view.IWindowSession";
    pub const ADD_TO_DISPLAY: u32 = 1;
    pub const ADD_TO_DISPLAY_AS_USER: u32 = 2;
    pub const ADD_TO_DISPLAY_WITHOUT_INPUT_CHANNEL: u32 = 3;
    pub const REMOVE: u32 = 4;
    pub const RELAYOUT: u32 = 5;
    pub const RELAYOUT_ASYNC: u32 = 6;  // oneway
    pub const OUT_OF_MEMORY: u32 = 7;
    pub const SET_INSETS: u32 = 8;  // oneway
    pub const FINISH_DRAWING: u32 = 9;  // oneway
    pub const PERFORM_DRAG: u32 = 10;
    pub const DROP_FOR_ACCESSIBILITY: u32 = 11;
    pub const REPORT_DROP_RESULT: u32 = 12;  // oneway
    pub const CANCEL_DRAG_AND_DROP: u32 = 13;  // oneway
    pub const DRAG_RECIPIENT_ENTERED: u32 = 14;  // oneway
    pub const DRAG_RECIPIENT_EXITED: u32 = 15;  // oneway
    pub const SET_WALLPAPER_POSITION: u32 = 16;  // oneway
    pub const SET_WALLPAPER_ZOOM_OUT: u32 = 17;  // oneway
    pub const SET_SHOULD_ZOOM_OUT_WALLPAPER: u32 = 18;  // oneway
    pub const SET_WALLPAPER_DISPLAY_OFFSET: u32 = 19;  // oneway
    pub const SEND_WALLPAPER_COMMAND: u32 = 20;  // oneway
    pub const ON_RECTANGLE_ON_SCREEN_REQUESTED: u32 = 21;  // oneway
    pub const GET_WINDOW_ID: u32 = 22;
    pub const POKE_DRAW_LOCK: u32 = 23;
    pub const START_MOVING_TASK: u32 = 24;
    pub const FINISH_MOVING_TASK: u32 = 25;  // oneway
    pub const UPDATE_TAP_EXCLUDE_REGION: u32 = 26;  // oneway
    pub const UPDATE_REQUESTED_VISIBLE_TYPES: u32 = 27;  // oneway
    pub const UPDATE_ANIMATING_TYPES: u32 = 28;  // oneway
    pub const REPORT_SYSTEM_GESTURE_EXCLUSION_CHANGED: u32 = 29;  // oneway
    pub const REPORT_DECOR_VIEW_GESTURE_INTERCEPTION_CHANGED: u32 = 30;  // oneway
    pub const REPORT_KEEP_CLEAR_AREAS_CHANGED: u32 = 31;  // oneway
    pub const GRANT_INPUT_CHANNEL: u32 = 32;
    pub const UPDATE_INPUT_CHANNEL: u32 = 33;  // oneway
    pub const GRANT_EMBEDDED_WINDOW_FOCUS: u32 = 34;
    pub const GENERATE_DISPLAY_HASH: u32 = 35;  // oneway
    pub const SET_ON_BACK_INVOKED_CALLBACK_INFO: u32 = 36;  // oneway
    pub const CLEAR_TOUCHABLE_REGION: u32 = 37;
    pub const CANCEL_DRAW: u32 = 38;
    pub const MOVE_FOCUS_TO_ADJACENT_WINDOW: u32 = 39;
    pub const NOTIFY_IME_WINDOW_VISIBILITY_CHANGED_FROM_CLIENT: u32 = 40;  // oneway
    pub const COUNT: u32 = 40;
}
/// Every method is oneway.
pub mod iwindow {
    pub const DESCRIPTOR: &str = "android.view.IWindow";
    pub const EXECUTE_COMMAND: u32 = 1;
    pub const RESIZED: u32 = 2;
    pub const INSETS_CONTROL_CHANGED: u32 = 3;
    pub const SHOW_INSETS: u32 = 4;
    pub const HIDE_INSETS: u32 = 5;
    pub const MOVED: u32 = 6;
    pub const DISPATCH_APP_VISIBILITY: u32 = 7;
    pub const DISPATCH_GET_NEW_SURFACE: u32 = 8;
    pub const CLOSE_SYSTEM_DIALOGS: u32 = 9;
    pub const DISPATCH_WALLPAPER_OFFSETS: u32 = 10;
    pub const DISPATCH_WALLPAPER_COMMAND: u32 = 11;
    pub const DISPATCH_DRAG_EVENT: u32 = 12;
    pub const DISPATCH_WINDOW_SHOWN: u32 = 13;
    pub const REQUEST_APP_KEYBOARD_SHORTCUTS: u32 = 14;
    pub const REQUEST_SCROLL_CAPTURE: u32 = 15;
    pub const DUMP_WINDOW: u32 = 16;
    pub const COUNT: u32 = 16;
}
pub mod iwindow_manager {
    pub const DESCRIPTOR: &str = "android.view.IWindowManager";
    pub const START_VIEW_SERVER: u32 = 1;
    pub const STOP_VIEW_SERVER: u32 = 2;
    pub const IS_VIEW_SERVER_RUNNING: u32 = 3;
    pub const OPEN_SESSION: u32 = 4;
    pub const GET_INITIAL_DISPLAY_SIZE: u32 = 5;
    pub const GET_BASE_DISPLAY_SIZE: u32 = 6;
    pub const SET_FORCED_DISPLAY_SIZE: u32 = 7;
    pub const CLEAR_FORCED_DISPLAY_SIZE: u32 = 8;
    pub const GET_INITIAL_DISPLAY_DENSITY: u32 = 9;
    pub const GET_BASE_DISPLAY_DENSITY: u32 = 10;
    pub const GET_DISPLAY_ID_BY_UNIQUE_ID: u32 = 11;
    pub const SET_FORCED_DISPLAY_DENSITY_FOR_USER: u32 = 12;
    pub const CLEAR_FORCED_DISPLAY_DENSITY_FOR_USER: u32 = 13;
    pub const SET_FORCED_DISPLAY_DENSITY_RATIO: u32 = 14;
    pub const SET_CONFIGURATION_CHANGE_SETTINGS_FOR_USER: u32 = 15;
    pub const SET_FORCED_DISPLAY_SCALING_MODE: u32 = 16;
    pub const SET_EVENT_DISPATCHING: u32 = 17;
    pub const IS_WINDOW_TOKEN: u32 = 18;
    pub const ADD_WINDOW_TOKEN: u32 = 19;
    pub const REMOVE_WINDOW_TOKEN: u32 = 20;
    pub const SET_DISPLAY_CHANGE_WINDOW_CONTROLLER: u32 = 21;
    pub const ADD_SHELL_ROOT: u32 = 22;
    pub const SET_SHELL_ROOT_ACCESSIBILITY_WINDOW: u32 = 23;
    pub const OVERRIDE_PENDING_APP_TRANSITION_MULTI_THUMB_FUTURE: u32 = 24;
    pub const OVERRIDE_PENDING_APP_TRANSITION_REMOTE: u32 = 25;
    pub const END_PROLONGED_ANIMATIONS: u32 = 26;
    pub const DISABLE_KEYGUARD: u32 = 27;
    pub const REENABLE_KEYGUARD: u32 = 28;
    pub const EXIT_KEYGUARD_SECURELY: u32 = 29;
    pub const IS_KEYGUARD_LOCKED: u32 = 30;
    pub const IS_KEYGUARD_SECURE: u32 = 31;
    pub const DISMISS_KEYGUARD: u32 = 32;
    pub const ADD_KEYGUARD_LOCKED_STATE_LISTENER: u32 = 33;
    pub const REMOVE_KEYGUARD_LOCKED_STATE_LISTENER: u32 = 34;
    pub const SET_SWITCHING_USER: u32 = 35;
    pub const CLOSE_SYSTEM_DIALOGS: u32 = 36;
    pub const GET_ANIMATION_SCALE: u32 = 37;
    pub const GET_ANIMATION_SCALES: u32 = 38;
    pub const SET_ANIMATION_SCALE: u32 = 39;
    pub const SET_ANIMATION_SCALES: u32 = 40;
    pub const GET_CURRENT_ANIMATOR_SCALE: u32 = 41;
    pub const SET_IN_TOUCH_MODE: u32 = 42;
    pub const SET_IN_TOUCH_MODE_ON_ALL_DISPLAYS: u32 = 43;
    pub const IS_IN_TOUCH_MODE: u32 = 44;
    pub const SHOW_STRICT_MODE_VIOLATION: u32 = 45;
    pub const SET_STRICT_MODE_VISUAL_INDICATOR_PREFERENCE: u32 = 46;
    pub const REFRESH_SCREEN_CAPTURE_DISABLED: u32 = 47;
    pub const GET_DEFAULT_DISPLAY_ROTATION: u32 = 48;
    pub const GET_DISPLAY_USER_ROTATION: u32 = 49;
    pub const WATCH_ROTATION: u32 = 50;
    pub const REMOVE_ROTATION_WATCHER: u32 = 51;
    pub const REGISTER_PROPOSED_ROTATION_LISTENER: u32 = 52;
    pub const GET_PREFERRED_OPTIONS_PANEL_GRAVITY: u32 = 53;
    pub const SET_DEVICE_STATE_AUTO_ROTATE_SETTING: u32 = 54;  // oneway
    pub const FREEZE_ROTATION: u32 = 55;
    pub const THAW_ROTATION: u32 = 56;
    pub const IS_ROTATION_FROZEN: u32 = 57;
    pub const SET_ROTATION_AT_ANGLE_IF_ALLOWED: u32 = 58;
    pub const FREEZE_DISPLAY_ROTATION: u32 = 59;
    pub const THAW_DISPLAY_ROTATION: u32 = 60;
    pub const IS_DISPLAY_ROTATION_FROZEN: u32 = 61;
    pub const SET_FIXED_TO_USER_ROTATION: u32 = 62;
    pub const SET_IGNORE_ORIENTATION_REQUEST: u32 = 63;
    pub const SCREENSHOT_WALLPAPER: u32 = 64;
    pub const MIRROR_WALLPAPER_SURFACE: u32 = 65;
    pub const REGISTER_WALLPAPER_VISIBILITY_LISTENER: u32 = 66;
    pub const UNREGISTER_WALLPAPER_VISIBILITY_LISTENER: u32 = 67;
    pub const REGISTER_SYSTEM_GESTURE_EXCLUSION_LISTENER: u32 = 68;
    pub const UNREGISTER_SYSTEM_GESTURE_EXCLUSION_LISTENER: u32 = 69;
    pub const REQUEST_ASSIST_SCREENSHOT: u32 = 70;
    pub const HIDE_TRANSIENT_BARS: u32 = 71;  // oneway
    pub const SET_RECENTS_VISIBILITY: u32 = 72;  // oneway
    pub const UPDATE_STATIC_PRIVACY_INDICATOR_BOUNDS: u32 = 73;  // oneway
    pub const SET_NAV_BAR_VIRTUAL_KEY_HAPTIC_FEEDBACK_ENABLED: u32 = 74;
    pub const HAS_NAVIGATION_BAR: u32 = 75;
    pub const LOCK_NOW: u32 = 76;
    pub const IS_SAFE_MODE_ENABLED: u32 = 77;
    pub const CLEAR_WINDOW_CONTENT_FRAME_STATS: u32 = 78;
    pub const GET_WINDOW_CONTENT_FRAME_STATS: u32 = 79;
    pub const GET_DOCKED_STACK_SIDE: u32 = 80;
    pub const REGISTER_PINNED_TASK_LISTENER: u32 = 81;
    pub const REQUEST_APP_KEYBOARD_SHORTCUTS: u32 = 82;
    pub const REQUEST_IME_KEYBOARD_SHORTCUTS: u32 = 83;
    pub const GET_STABLE_INSETS: u32 = 84;
    pub const REGISTER_SHORTCUT_KEY: u32 = 85;
    pub const CREATE_INPUT_CONSUMER: u32 = 86;
    pub const DESTROY_INPUT_CONSUMER: u32 = 87;
    pub const GET_CURRENT_IME_TOUCH_REGION: u32 = 88;
    pub const REGISTER_DISPLAY_FOLD_LISTENER: u32 = 89;
    pub const UNREGISTER_DISPLAY_FOLD_LISTENER: u32 = 90;
    pub const REGISTER_DISPLAY_WINDOW_LISTENER: u32 = 91;
    pub const UNREGISTER_DISPLAY_WINDOW_LISTENER: u32 = 92;
    pub const START_WINDOW_TRACE: u32 = 93;
    pub const STOP_WINDOW_TRACE: u32 = 94;
    pub const SAVE_WINDOW_TRACE_TO_FILE: u32 = 95;
    pub const IS_WINDOW_TRACE_ENABLED: u32 = 96;
    pub const START_TRANSITION_TRACE: u32 = 97;
    pub const STOP_TRANSITION_TRACE: u32 = 98;
    pub const IS_TRANSITION_TRACE_ENABLED: u32 = 99;
    pub const GET_WINDOWING_MODE: u32 = 100;
    pub const SET_WINDOWING_MODE: u32 = 101;
    pub const GET_REMOVE_CONTENT_MODE: u32 = 102;
    pub const SET_REMOVE_CONTENT_MODE: u32 = 103;
    pub const SHOULD_SHOW_WITH_INSECURE_KEYGUARD: u32 = 104;
    pub const SET_SHOULD_SHOW_WITH_INSECURE_KEYGUARD: u32 = 105;
    pub const SHOULD_SHOW_SYSTEM_DECORS: u32 = 106;
    pub const IS_ELIGIBLE_FOR_DESKTOP_MODE: u32 = 107;
    pub const GET_DISPLAY_IME_POLICY: u32 = 108;
    pub const SET_DISPLAY_IME_POLICY: u32 = 109;
    pub const ON_NOTIFICATION_SHADE_EXPANDED: u32 = 110;
    pub const SYNC_INPUT_TRANSACTIONS: u32 = 111;
    pub const IS_LAYER_TRACING: u32 = 112;
    pub const SET_LAYER_TRACING: u32 = 113;
    pub const MIRROR_DISPLAY: u32 = 114;
    pub const SET_DISPLAY_WINDOW_INSETS_CONTROLLER: u32 = 115;
    pub const UPDATE_DISPLAY_WINDOW_REQUESTED_VISIBLE_TYPES: u32 = 116;
    pub const UPDATE_DISPLAY_WINDOW_ANIMATING_TYPES: u32 = 117;
    pub const GET_WINDOW_INSETS: u32 = 118;
    pub const GET_POSSIBLE_DISPLAY_INFO: u32 = 119;
    pub const SHOW_GLOBAL_ACTIONS: u32 = 120;
    pub const SET_LAYER_TRACING_FLAGS: u32 = 121;
    pub const SET_ACTIVE_TRANSACTION_TRACING: u32 = 122;
    pub const REQUEST_SCROLL_CAPTURE: u32 = 123;
    pub const HOLD_LOCK: u32 = 124;
    pub const GET_SUPPORTED_DISPLAY_HASH_ALGORITHMS: u32 = 125;
    pub const VERIFY_DISPLAY_HASH: u32 = 126;
    pub const SET_DISPLAY_HASH_THROTTLING_ENABLED: u32 = 127;
    pub const ATTACH_WINDOW_CONTEXT_TO_DISPLAY_AREA: u32 = 128;
    pub const ATTACH_WINDOW_CONTEXT_TO_WINDOW_TOKEN: u32 = 129;
    pub const ATTACH_WINDOW_CONTEXT_TO_DISPLAY_CONTENT: u32 = 130;
    pub const DETACH_WINDOW_CONTEXT: u32 = 131;  // oneway
    pub const REPARENT_WINDOW_CONTEXT_TO_DISPLAY_AREA: u32 = 132;
    pub const REGISTER_CROSS_WINDOW_BLUR_ENABLED_LISTENER: u32 = 133;
    pub const UNREGISTER_CROSS_WINDOW_BLUR_ENABLED_LISTENER: u32 = 134;
    pub const IS_TASK_SNAPSHOT_SUPPORTED: u32 = 135;
    pub const GET_IME_DISPLAY_ID: u32 = 136;
    pub const SET_TASK_SNAPSHOT_ENABLED: u32 = 137;
    pub const REGISTER_TASK_FPS_CALLBACK: u32 = 138;
    pub const UNREGISTER_TASK_FPS_CALLBACK: u32 = 139;
    pub const SNAPSHOT_TASK_FOR_RECENTS: u32 = 140;
    pub const SET_RECENTS_APP_BEHIND_SYSTEM_BARS: u32 = 141;
    pub const GET_LETTERBOX_BACKGROUND_COLOR_IN_ARGB: u32 = 142;
    pub const IS_LETTERBOX_BACKGROUND_MULTI_COLORED: u32 = 143;
    pub const CAPTURE_DISPLAY: u32 = 144;  // oneway
    pub const SCREEN_CAPTURE: u32 = 145;  // oneway
    pub const IS_GLOBAL_KEY: u32 = 146;
    pub const ADD_TO_SURFACE_SYNC_GROUP: u32 = 147;
    pub const MARK_SURFACE_SYNC_GROUP_READY: u32 = 148;  // oneway
    pub const NOTIFY_SCREENSHOT_LISTENERS: u32 = 149;
    pub const REPLACE_CONTENT_ON_DISPLAY: u32 = 150;
    pub const REGISTER_DECOR_VIEW_GESTURE_LISTENER: u32 = 151;
    pub const UNREGISTER_DECOR_VIEW_GESTURE_LISTENER: u32 = 152;
    pub const REGISTER_TRUSTED_PRESENTATION_LISTENER: u32 = 153;
    pub const UNREGISTER_TRUSTED_PRESENTATION_LISTENER: u32 = 154;
    pub const REGISTER_SCREEN_RECORDING_CALLBACK: u32 = 155;
    pub const UNREGISTER_SCREEN_RECORDING_CALLBACK: u32 = 156;
    pub const SET_GLOBAL_DRAG_LISTENER: u32 = 157;
    pub const TRANSFER_TOUCH_GESTURE: u32 = 158;
    pub const GET_APPLICATION_LAUNCH_KEYBOARD_SHORTCUTS: u32 = 159;
    pub const GET_IGNORE_ORIENTATION_REQUEST: u32 = 160;
    pub const COUNT: u32 = 160;
}
/// Every method is oneway.
pub mod iwindow_session_callback {
    pub const DESCRIPTOR: &str = "android.view.IWindowSessionCallback";
    pub const ON_ANIMATOR_SCALE_CHANGED: u32 = 1;
    pub const COUNT: u32 = 1;
}
pub mod idisplay_manager {
    pub const DESCRIPTOR: &str = "android.hardware.display.IDisplayManager";
    pub const GET_DISPLAY_INFO: u32 = 1;
    pub const GET_DISPLAY_IDS: u32 = 2;
    pub const IS_UID_PRESENT_ON_DISPLAY: u32 = 3;
    pub const REGISTER_CALLBACK: u32 = 4;
    pub const REGISTER_CALLBACK_WITH_EVENT_MASK: u32 = 5;
    pub const START_WIFI_DISPLAY_SCAN: u32 = 6;
    pub const STOP_WIFI_DISPLAY_SCAN: u32 = 7;
    pub const CONNECT_WIFI_DISPLAY: u32 = 8;
    pub const DISCONNECT_WIFI_DISPLAY: u32 = 9;
    pub const RENAME_WIFI_DISPLAY: u32 = 10;
    pub const FORGET_WIFI_DISPLAY: u32 = 11;
    pub const PAUSE_WIFI_DISPLAY: u32 = 12;
    pub const RESUME_WIFI_DISPLAY: u32 = 13;
    pub const GET_WIFI_DISPLAY_STATUS: u32 = 14;
    pub const SET_USER_DISABLED_HDR_TYPES: u32 = 15;
    pub const SET_ARE_USER_DISABLED_HDR_TYPES_ALLOWED: u32 = 16;
    pub const ARE_USER_DISABLED_HDR_TYPES_ALLOWED: u32 = 17;
    pub const GET_USER_DISABLED_HDR_TYPES: u32 = 18;
    pub const OVERRIDE_HDR_TYPES: u32 = 19;
    pub const REQUEST_COLOR_MODE: u32 = 20;
    pub const CREATE_VIRTUAL_DISPLAY: u32 = 21;
    pub const RESIZE_VIRTUAL_DISPLAY: u32 = 22;
    pub const SET_VIRTUAL_DISPLAY_SURFACE: u32 = 23;
    pub const RELEASE_VIRTUAL_DISPLAY: u32 = 24;
    pub const SET_VIRTUAL_DISPLAY_ROTATION: u32 = 25;
    pub const GET_STABLE_DISPLAY_SIZE: u32 = 26;
    pub const GET_BRIGHTNESS_EVENTS: u32 = 27;
    pub const GET_AMBIENT_BRIGHTNESS_STATS: u32 = 28;
    pub const SET_BRIGHTNESS_CONFIGURATION_FOR_USER: u32 = 29;
    pub const SET_BRIGHTNESS_CONFIGURATION_FOR_DISPLAY: u32 = 30;
    pub const GET_BRIGHTNESS_CONFIGURATION_FOR_DISPLAY: u32 = 31;
    pub const GET_BRIGHTNESS_CONFIGURATION_FOR_USER: u32 = 32;
    pub const GET_DEFAULT_BRIGHTNESS_CONFIGURATION: u32 = 33;
    pub const IS_MINIMAL_POST_PROCESSING_REQUESTED: u32 = 34;
    pub const SET_TEMPORARY_BRIGHTNESS: u32 = 35;
    pub const SET_BRIGHTNESS: u32 = 36;
    pub const SET_BRIGHTNESS_BY_UNIT: u32 = 37;
    pub const GET_BRIGHTNESS: u32 = 38;
    pub const GET_BRIGHTNESS_BY_UNIT: u32 = 39;
    pub const SET_TEMPORARY_AUTO_BRIGHTNESS_ADJUSTMENT: u32 = 40;
    pub const GET_MINIMUM_BRIGHTNESS_CURVE: u32 = 41;
    pub const GET_BRIGHTNESS_INFO: u32 = 42;
    pub const GET_PREFERRED_WIDE_GAMUT_COLOR_SPACE_ID: u32 = 43;
    pub const SET_USER_PREFERRED_DISPLAY_MODE: u32 = 44;
    pub const RESET_USER_PREFERRED_DISPLAY_MODE: u32 = 45;
    pub const GET_USER_PREFERRED_DISPLAY_MODE: u32 = 46;
    pub const GET_SYSTEM_PREFERRED_DISPLAY_MODE: u32 = 47;
    pub const SET_HDR_CONVERSION_MODE: u32 = 48;
    pub const GET_HDR_CONVERSION_MODE_SETTING: u32 = 49;
    pub const GET_HDR_CONVERSION_MODE: u32 = 50;
    pub const GET_SUPPORTED_HDR_OUTPUT_TYPES: u32 = 51;
    pub const SET_SHOULD_ALWAYS_RESPECT_APP_REQUESTED_MODE: u32 = 52;
    pub const SHOULD_ALWAYS_RESPECT_APP_REQUESTED_MODE: u32 = 53;
    pub const SET_REFRESH_RATE_SWITCHING_TYPE: u32 = 54;
    pub const GET_REFRESH_RATE_SWITCHING_TYPE: u32 = 55;
    pub const GET_DISPLAY_DECORATION_SUPPORT: u32 = 56;
    pub const SET_DISPLAY_ID_TO_MIRROR: u32 = 57;
    pub const GET_OVERLAY_SUPPORT: u32 = 58;
    pub const ENABLE_CONNECTED_DISPLAY: u32 = 59;
    pub const DISABLE_CONNECTED_DISPLAY: u32 = 60;
    pub const REQUEST_DISPLAY_POWER: u32 = 61;
    pub const SET_CONNECTION_PREFERENCE: u32 = 62;
    pub const GET_CONNECTION_PREFERENCE: u32 = 63;
    pub const REQUEST_DISPLAY_MODES: u32 = 64;
    pub const GET_HIGHEST_HDR_SDR_RATIO: u32 = 65;
    pub const GET_DOZE_BRIGHTNESS_SENSOR_VALUE_TO_BRIGHTNESS: u32 = 66;
    pub const GET_DEFAULT_DOZE_BRIGHTNESS: u32 = 67;
    pub const GET_DISPLAY_TOPOLOGY: u32 = 68;
    pub const SET_DISPLAY_TOPOLOGY: u32 = 69;
    pub const COUNT: u32 = 69;
}
/// Every method is oneway.
pub mod idisplay_manager_callback {
    pub const DESCRIPTOR: &str = "android.hardware.display.IDisplayManagerCallback";
    pub const ON_DISPLAY_EVENT: u32 = 1;  // oneway
    pub const ON_TOPOLOGY_CHANGED: u32 = 2;  // oneway
    pub const COUNT: u32 = 2;
}
pub mod isurface_composer {
    pub const DESCRIPTOR: &str = "android.gui.ISurfaceComposer";
    pub const BOOT_FINISHED: u32 = 1;
    pub const CREATE_DISPLAY_EVENT_CONNECTION: u32 = 2;
    pub const CREATE_CONNECTION: u32 = 3;
    pub const CREATE_VIRTUAL_DISPLAY: u32 = 4;
    pub const DESTROY_VIRTUAL_DISPLAY: u32 = 5;
    pub const GET_PHYSICAL_DISPLAY_IDS: u32 = 6;
    pub const GET_PHYSICAL_DISPLAY_TOKEN: u32 = 7;
    pub const GET_SUPPORTED_FRAME_TIMESTAMPS: u32 = 8;
    pub const SET_POWER_MODE: u32 = 9;
    pub const GET_DISPLAY_STATS: u32 = 10;
    pub const GET_DISPLAY_STATE: u32 = 11;
    pub const GET_STATIC_DISPLAY_INFO: u32 = 12;
    pub const GET_DYNAMIC_DISPLAY_INFO_FROM_ID: u32 = 13;
    pub const GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN: u32 = 14;
    pub const GET_DISPLAY_NATIVE_PRIMARIES: u32 = 15;
    pub const SET_ACTIVE_COLOR_MODE: u32 = 16;
    pub const SET_BOOT_DISPLAY_MODE: u32 = 17;
    pub const CLEAR_BOOT_DISPLAY_MODE: u32 = 18;
    pub const GET_BOOT_DISPLAY_MODE_SUPPORT: u32 = 19;
    pub const GET_HDR_CONVERSION_CAPABILITIES: u32 = 20;
    pub const SET_HDR_CONVERSION_STRATEGY: u32 = 21;
    pub const GET_HDR_OUTPUT_CONVERSION_SUPPORT: u32 = 22;
    pub const SET_AUTO_LOW_LATENCY_MODE: u32 = 23;
    pub const SET_GAME_CONTENT_TYPE: u32 = 24;
    pub const GET_MAX_LAYER_PICTURE_PROFILES: u32 = 25;
    pub const CAPTURE_DISPLAY: u32 = 26;  // oneway
    pub const CAPTURE_DISPLAY_BY_ID: u32 = 27;  // oneway
    pub const CAPTURE_LAYERS_SYNC: u32 = 28;
    pub const CAPTURE_LAYERS: u32 = 29;  // oneway
    pub const CLEAR_ANIMATION_FRAME_STATS: u32 = 30;
    pub const GET_ANIMATION_FRAME_STATS: u32 = 31;
    pub const OVERRIDE_HDR_TYPES: u32 = 32;
    pub const ON_PULL_ATOM: u32 = 33;
    pub const GET_COMPOSITION_PREFERENCE: u32 = 34;
    pub const GET_DISPLAYED_CONTENT_SAMPLING_ATTRIBUTES: u32 = 35;
    pub const SET_DISPLAY_CONTENT_SAMPLING_ENABLED: u32 = 36;
    pub const GET_DISPLAYED_CONTENT_SAMPLE: u32 = 37;
    pub const GET_PROTECTED_CONTENT_SUPPORT: u32 = 38;
    pub const IS_WIDE_COLOR_DISPLAY: u32 = 39;
    pub const ADD_REGION_SAMPLING_LISTENER: u32 = 40;
    pub const ADD_REGION_SAMPLING_LISTENER_WITH_STOP_LAYER_ID: u32 = 41;
    pub const REMOVE_REGION_SAMPLING_LISTENER: u32 = 42;
    pub const GET_REGION_SAMPLING_LISTENERS: u32 = 43;
    pub const ADD_FPS_LISTENER: u32 = 44;
    pub const REMOVE_FPS_LISTENER: u32 = 45;
    pub const ADD_TUNNEL_MODE_ENABLED_LISTENER: u32 = 46;
    pub const REMOVE_TUNNEL_MODE_ENABLED_LISTENER: u32 = 47;
    pub const SET_DESIRED_DISPLAY_MODE_SPECS: u32 = 48;
    pub const GET_DESIRED_DISPLAY_MODE_SPECS: u32 = 49;
    pub const GET_DISPLAY_BRIGHTNESS_SUPPORT: u32 = 50;
    pub const SET_DISPLAY_BRIGHTNESS: u32 = 51;
    pub const ADD_HDR_LAYER_INFO_LISTENER: u32 = 52;
    pub const REMOVE_HDR_LAYER_INFO_LISTENER: u32 = 53;
    pub const NOTIFY_POWER_BOOST: u32 = 54;  // oneway
    pub const SET_GLOBAL_SHADOW_SETTINGS: u32 = 55;
    pub const GET_DISPLAY_DECORATION_SUPPORT: u32 = 56;
    pub const SET_GAME_MODE_FRAME_RATE_OVERRIDE: u32 = 57;
    pub const SET_GAME_DEFAULT_FRAME_RATE_OVERRIDE: u32 = 58;
    pub const UPDATE_SMALL_AREA_DETECTION: u32 = 59;  // oneway
    pub const SET_SMALL_AREA_DETECTION_THRESHOLD: u32 = 60;  // oneway
    pub const ENABLE_REFRESH_RATE_OVERLAY: u32 = 61;
    pub const SET_DEBUG_FLASH: u32 = 62;
    pub const SCHEDULE_COMPOSITE: u32 = 63;
    pub const SCHEDULE_COMMIT: u32 = 64;
    pub const FORCE_CLIENT_COMPOSITION: u32 = 65;
    pub const GET_GPU_CONTEXT_PRIORITY: u32 = 66;
    pub const GET_MAX_ACQUIRED_BUFFER_COUNT: u32 = 67;
    pub const ADD_WINDOW_INFOS_LISTENER: u32 = 68;
    pub const REMOVE_WINDOW_INFOS_LISTENER: u32 = 69;
    pub const GET_OVERLAY_SUPPORT: u32 = 70;
    pub const GET_STALLED_TRANSACTION_INFO: u32 = 71;
    pub const GET_SCHEDULING_POLICY: u32 = 72;
    pub const NOTIFY_SHUTDOWN: u32 = 73;  // oneway
    pub const ADD_JANK_LISTENER: u32 = 74;
    pub const FLUSH_JANK_DATA: u32 = 75;  // oneway
    pub const REMOVE_JANK_LISTENER: u32 = 76;  // oneway
    pub const ADD_ACTIVE_PICTURE_LISTENER: u32 = 77;  // oneway
    pub const REMOVE_ACTIVE_PICTURE_LISTENER: u32 = 78;  // oneway
    pub const FORCE_PACESETTER: u32 = 79;
    pub const RESET_FORCED_PACESETTER: u32 = 80;
    pub const COUNT: u32 = 80;
}
pub mod isurface_composer_client {
    pub const DESCRIPTOR: &str = "android.gui.ISurfaceComposerClient";
    pub const CREATE_SURFACE: u32 = 1;
    pub const CLEAR_LAYER_FRAME_STATS: u32 = 2;
    pub const GET_LAYER_FRAME_STATS: u32 = 3;
    pub const MIRROR_SURFACE: u32 = 4;
    pub const MIRROR_DISPLAY: u32 = 5;
    pub const GET_SCHEDULING_POLICY: u32 = 6;
    pub const COUNT: u32 = 6;
}

/// The handwritten C++ interface `android.ui.ISurfaceComposer` served by the "SurfaceFlinger"
/// service (frameworks/native/libs/gui/include/gui/ISurfaceComposer.h:118): the enum starts at
/// `FIRST_CALL_TRANSACTION` and only `SET_TRANSACTION_STATE` (= 8: BOOT_FINISHED, CREATE_CONNECTION,
/// GET_STATIC_DISPLAY_INFO, CREATE_DISPLAY_EVENT_CONNECTION, CREATE_VIRTUAL_DISPLAY,
/// DESTROY_VIRTUAL_DISPLAY, GET_PHYSICAL_DISPLAY_TOKEN, SET_TRANSACTION_STATE) is live; the others
/// are deprecated placeholders now served by the AIDL interface on the other service.
pub mod sf_legacy {
    pub const DESCRIPTOR: &str = "android.ui.ISurfaceComposer";
    pub const SERVICE_NAME: &str = "SurfaceFlinger";
    pub const AIDL_SERVICE_NAME: &str = "SurfaceFlingerAIDL";
    pub const SET_TRANSACTION_STATE: u32 = 8;
}

/// `ITransactionCompletedListener` (frameworks/native/libs/gui/ITransactionCompletedListener.cpp:36
/// `enum class Tag`, descriptor from `IMPLEMENT_META_INTERFACE` at line 320: the historical
/// "ITransactionComposerListener" spelling): the callback binder SurfaceFlinger calls back on.
pub mod itransaction_completed_listener {
    pub const DESCRIPTOR: &str = "android.gui.ITransactionComposerListener";
    pub const ON_TRANSACTION_COMPLETED: u32 = 1;
    pub const ON_RELEASE_BUFFER: u32 = 2;
    pub const ON_TRANSACTION_QUEUE_STALLED: u32 = 3;
    pub const ON_TRUSTED_PRESENTATION_CHANGED: u32 = 4;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_match_the_aidl_files() {
        assert_eq!(iwindow_session::COUNT, 40);
        assert_eq!(iwindow::COUNT, 16);
        assert_eq!(iwindow_manager::COUNT, 160);
        assert_eq!(idisplay_manager::COUNT, 69);
        assert_eq!(isurface_composer::COUNT, 80);
        assert_eq!(isurface_composer_client::COUNT, 6);
    }

    #[test]
    fn well_known_codes() {
        assert_eq!(iwindow_session::ADD_TO_DISPLAY_AS_USER, 2);
        assert_eq!(iwindow_session::RELAYOUT, 5);
        assert_eq!(iwindow_session::FINISH_DRAWING, 9);
        assert_eq!(iwindow::RESIZED, 2);
        assert_eq!(iwindow::INSETS_CONTROL_CHANGED, 3);
        assert_eq!(iwindow_manager::OPEN_SESSION, 4);
        assert_eq!(idisplay_manager::GET_DISPLAY_INFO, 1);
        assert_eq!(isurface_composer::CREATE_CONNECTION, 3);
        assert_eq!(isurface_composer_client::CREATE_SURFACE, 1);
    }
}
