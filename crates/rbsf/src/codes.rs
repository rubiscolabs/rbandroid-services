//! Transaction codes of the interfaces this crate serves, numbered in AIDL declaration order from
//! `FIRST_CALL_TRANSACTION` (1). Generated from `libs/gui/aidl/android/gui/*.aidl`
//! (Android 16 QPR2); `ISurfaceComposer` has 80 methods.
#![allow(missing_docs)]

pub mod sf {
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
    pub const CAPTURE_DISPLAY: u32 = 26;
    pub const CAPTURE_DISPLAY_BY_ID: u32 = 27;
    pub const CAPTURE_LAYERS_SYNC: u32 = 28;
    pub const CAPTURE_LAYERS: u32 = 29;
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
    pub const NOTIFY_POWER_BOOST: u32 = 54;
    pub const SET_GLOBAL_SHADOW_SETTINGS: u32 = 55;
    pub const GET_DISPLAY_DECORATION_SUPPORT: u32 = 56;
    pub const SET_GAME_MODE_FRAME_RATE_OVERRIDE: u32 = 57;
    pub const SET_GAME_DEFAULT_FRAME_RATE_OVERRIDE: u32 = 58;
    pub const UPDATE_SMALL_AREA_DETECTION: u32 = 59;
    pub const SET_SMALL_AREA_DETECTION_THRESHOLD: u32 = 60;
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
    pub const NOTIFY_SHUTDOWN: u32 = 73;
    pub const ADD_JANK_LISTENER: u32 = 74;
    pub const FLUSH_JANK_DATA: u32 = 75;
    pub const REMOVE_JANK_LISTENER: u32 = 76;
    pub const ADD_ACTIVE_PICTURE_LISTENER: u32 = 77;
    pub const REMOVE_ACTIVE_PICTURE_LISTENER: u32 = 78;
    pub const FORCE_PACESETTER: u32 = 79;
    pub const RESET_FORCED_PACESETTER: u32 = 80;
}
pub mod client {
    pub const CREATE_SURFACE: u32 = 1;
    pub const CLEAR_LAYER_FRAME_STATS: u32 = 2;
    pub const GET_LAYER_FRAME_STATS: u32 = 3;
    pub const MIRROR_SURFACE: u32 = 4;
    pub const MIRROR_DISPLAY: u32 = 5;
    pub const GET_SCHEDULING_POLICY: u32 = 6;
}
pub mod conn {
    pub const STEAL_RECEIVE_CHANNEL: u32 = 1;
    pub const SET_VSYNC_RATE: u32 = 2;
    pub const REQUEST_NEXT_VSYNC: u32 = 3;
    pub const GET_LATEST_VSYNC_EVENT_DATA: u32 = 4;
    pub const GET_SCHEDULING_POLICY: u32 = 5;
}
