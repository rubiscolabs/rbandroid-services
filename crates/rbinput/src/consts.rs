//! Input constants from the NDK headers (`android/input.h`, `android/keycodes.h`), `Input.h`,
//! `IInputConstants.aidl`, `MotionEventFlag.aidl` and `InputConfig.aidl` (Android 16 QPR2).
//! Values are copied verbatim; the source file is cited per group.

// ---- android/input.h: key actions -------------------------------------------------------------
pub const AKEY_EVENT_ACTION_DOWN: i32 = 0;
pub const AKEY_EVENT_ACTION_UP: i32 = 1;
pub const AKEY_EVENT_ACTION_MULTIPLE: i32 = 2;

// ---- android/input.h: key event flags + Input.h private flags --------------------------------
pub const AKEY_EVENT_FLAG_WOKE_HERE: i32 = 0x1;
pub const AKEY_EVENT_FLAG_SOFT_KEYBOARD: i32 = 0x2;
pub const AKEY_EVENT_FLAG_KEEP_TOUCH_MODE: i32 = 0x4;
pub const AKEY_EVENT_FLAG_FROM_SYSTEM: i32 = 0x8;
pub const AKEY_EVENT_FLAG_EDITOR_ACTION: i32 = 0x10;
pub const AKEY_EVENT_FLAG_CANCELED: i32 = 0x20;
pub const AKEY_EVENT_FLAG_VIRTUAL_HARD_KEY: i32 = 0x40;
pub const AKEY_EVENT_FLAG_LONG_PRESS: i32 = 0x80;
pub const AKEY_EVENT_FLAG_CANCELED_LONG_PRESS: i32 = 0x100;
pub const AKEY_EVENT_FLAG_TRACKING: i32 = 0x200;
pub const AKEY_EVENT_FLAG_FALLBACK: i32 = 0x400;
/// IInputConstants.INPUT_EVENT_FLAG_IS_ACCESSIBILITY_EVENT
pub const AKEY_EVENT_FLAG_IS_ACCESSIBILITY_EVENT: i32 = 0x800;
pub const AKEY_EVENT_FLAG_PREDISPATCH: i32 = 0x2000_0000;
pub const AKEY_EVENT_FLAG_START_TRACKING: i32 = 0x4000_0000;
/// IInputConstants.INPUT_EVENT_FLAG_TAINTED (0x80000000 as i32)
pub const AKEY_EVENT_FLAG_TAINTED: i32 = i32::MIN;

// ---- android/input.h: motion actions ----------------------------------------------------------
pub const AMOTION_EVENT_ACTION_MASK: i32 = 0xff;
pub const AMOTION_EVENT_ACTION_POINTER_INDEX_MASK: i32 = 0xff00;
pub const AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT: i32 = 8;
pub const AMOTION_EVENT_ACTION_DOWN: i32 = 0;
pub const AMOTION_EVENT_ACTION_UP: i32 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: i32 = 2;
pub const AMOTION_EVENT_ACTION_CANCEL: i32 = 3;
pub const AMOTION_EVENT_ACTION_OUTSIDE: i32 = 4;
pub const AMOTION_EVENT_ACTION_POINTER_DOWN: i32 = 5;
pub const AMOTION_EVENT_ACTION_POINTER_UP: i32 = 6;
pub const AMOTION_EVENT_ACTION_HOVER_MOVE: i32 = 7;
pub const AMOTION_EVENT_ACTION_SCROLL: i32 = 8;
pub const AMOTION_EVENT_ACTION_HOVER_ENTER: i32 = 9;
pub const AMOTION_EVENT_ACTION_HOVER_EXIT: i32 = 10;
pub const AMOTION_EVENT_ACTION_BUTTON_PRESS: i32 = 11;
pub const AMOTION_EVENT_ACTION_BUTTON_RELEASE: i32 = 12;

// ---- motion flags (MotionEventFlag.aidl / IInputConstants.aidl) -------------------------------
pub const AMOTION_EVENT_FLAG_WINDOW_IS_OBSCURED: i32 = 0x1;
pub const AMOTION_EVENT_FLAG_IS_GENERATED_GESTURE: i32 = 0x8;
pub const AMOTION_EVENT_FLAG_WINDOW_IS_PARTIALLY_OBSCURED: i32 = 0x2;
pub const AMOTION_EVENT_FLAG_HOVER_EXIT_PENDING: i32 = 0x4;
pub const AMOTION_EVENT_FLAG_CANCELED: i32 = 0x20;
pub const AMOTION_EVENT_FLAG_NO_FOCUS_CHANGE: i32 = 0x40;
pub const AMOTION_EVENT_PRIVATE_FLAG_SUPPORTS_ORIENTATION: i32 = 0x80;
pub const AMOTION_EVENT_PRIVATE_FLAG_SUPPORTS_DIRECTIONAL_ORIENTATION: i32 = 0x100;
pub const AMOTION_EVENT_FLAG_IS_ACCESSIBILITY_EVENT: i32 = 0x800;
pub const AMOTION_EVENT_FLAG_INJECTED_FROM_ACCESSIBILITY_TOOL: i32 = 0x1000;
pub const AMOTION_EVENT_FLAG_TARGET_ACCESSIBILITY_FOCUS: i32 = 0x4000_0000;
pub const AMOTION_EVENT_FLAG_TAINTED: i32 = i32::MIN;
/// `VERIFIED_MOTION_EVENT_FLAGS` (Input.h)
pub const VERIFIED_KEY_EVENT_FLAGS: i32 =
    AKEY_EVENT_FLAG_CANCELED | AKEY_EVENT_FLAG_IS_ACCESSIBILITY_EVENT;

// ---- android/input.h: edge flags, tool types, classification, buttons -------------------------
pub const AMOTION_EVENT_EDGE_FLAG_NONE: i32 = 0;
pub const AMOTION_EVENT_TOOL_TYPE_UNKNOWN: i32 = 0;
pub const AMOTION_EVENT_TOOL_TYPE_FINGER: i32 = 1;
pub const AMOTION_EVENT_TOOL_TYPE_STYLUS: i32 = 2;
pub const AMOTION_EVENT_TOOL_TYPE_MOUSE: i32 = 3;
pub const AMOTION_EVENT_TOOL_TYPE_ERASER: i32 = 4;
pub const AMOTION_EVENT_TOOL_TYPE_PALM: i32 = 5;
pub const AMOTION_EVENT_CLASSIFICATION_NONE: u8 = 0;
pub const AMOTION_EVENT_CLASSIFICATION_AMBIGUOUS_GESTURE: u8 = 1;
pub const AMOTION_EVENT_CLASSIFICATION_DEEP_PRESS: u8 = 2;
pub const AMOTION_EVENT_CLASSIFICATION_TWO_FINGER_SWIPE: u8 = 3;
pub const AMOTION_EVENT_CLASSIFICATION_MULTI_FINGER_SWIPE: u8 = 4;
pub const AMOTION_EVENT_CLASSIFICATION_PINCH: u8 = 5;
pub const AMOTION_EVENT_BUTTON_PRIMARY: i32 = 1 << 0;
pub const AMOTION_EVENT_BUTTON_SECONDARY: i32 = 1 << 1;
pub const AMOTION_EVENT_BUTTON_TERTIARY: i32 = 1 << 2;
pub const AMOTION_EVENT_BUTTON_BACK: i32 = 1 << 3;
pub const AMOTION_EVENT_BUTTON_FORWARD: i32 = 1 << 4;
pub const AMOTION_EVENT_BUTTON_STYLUS_PRIMARY: i32 = 1 << 5;
pub const AMOTION_EVENT_BUTTON_STYLUS_SECONDARY: i32 = 1 << 6;

// ---- android/input.h: axes -------------------------------------------------------------------
pub const AMOTION_EVENT_AXIS_X: i32 = 0;
pub const AMOTION_EVENT_AXIS_Y: i32 = 1;
pub const AMOTION_EVENT_AXIS_PRESSURE: i32 = 2;
pub const AMOTION_EVENT_AXIS_SIZE: i32 = 3;
pub const AMOTION_EVENT_AXIS_TOUCH_MAJOR: i32 = 4;
pub const AMOTION_EVENT_AXIS_TOUCH_MINOR: i32 = 5;
pub const AMOTION_EVENT_AXIS_TOOL_MAJOR: i32 = 6;
pub const AMOTION_EVENT_AXIS_TOOL_MINOR: i32 = 7;
pub const AMOTION_EVENT_AXIS_ORIENTATION: i32 = 8;
pub const AMOTION_EVENT_AXIS_VSCROLL: i32 = 9;
pub const AMOTION_EVENT_AXIS_HSCROLL: i32 = 10;
pub const AMOTION_EVENT_AXIS_Z: i32 = 11;
pub const AMOTION_EVENT_AXIS_RELATIVE_X: i32 = 27;
pub const AMOTION_EVENT_AXIS_RELATIVE_Y: i32 = 28;
pub const AMOTION_EVENT_AXIS_SCROLL: i32 = 26;
pub const AMOTION_EVENT_AXIS_DISTANCE: i32 = 24;
pub const AMOTION_EVENT_AXIS_TILT: i32 = 25;
pub const AMOTION_EVENT_AXIS_GENERIC_1: i32 = 32;

// ---- android/input.h: sources ----------------------------------------------------------------
pub const AINPUT_SOURCE_CLASS_MASK: u32 = 0x0000_00ff;
pub const AINPUT_SOURCE_CLASS_NONE: u32 = 0;
pub const AINPUT_SOURCE_CLASS_BUTTON: u32 = 0x1;
pub const AINPUT_SOURCE_CLASS_POINTER: u32 = 0x2;
pub const AINPUT_SOURCE_CLASS_NAVIGATION: u32 = 0x4;
pub const AINPUT_SOURCE_CLASS_POSITION: u32 = 0x8;
pub const AINPUT_SOURCE_CLASS_JOYSTICK: u32 = 0x10;
pub const AINPUT_SOURCE_UNKNOWN: u32 = 0;
pub const AINPUT_SOURCE_KEYBOARD: u32 = 0x0000_0100 | AINPUT_SOURCE_CLASS_BUTTON;
pub const AINPUT_SOURCE_DPAD: u32 = 0x0000_0200 | AINPUT_SOURCE_CLASS_BUTTON;
pub const AINPUT_SOURCE_GAMEPAD: u32 = 0x0000_0400 | AINPUT_SOURCE_CLASS_BUTTON;
pub const AINPUT_SOURCE_TOUCHSCREEN: u32 = 0x0000_1000 | AINPUT_SOURCE_CLASS_POINTER;
pub const AINPUT_SOURCE_MOUSE: u32 = 0x0000_2000 | AINPUT_SOURCE_CLASS_POINTER;
pub const AINPUT_SOURCE_STYLUS: u32 = 0x0000_4000 | AINPUT_SOURCE_CLASS_POINTER;
pub const AINPUT_SOURCE_BLUETOOTH_STYLUS: u32 = 0x0000_8000 | AINPUT_SOURCE_STYLUS;
pub const AINPUT_SOURCE_TRACKBALL: u32 = 0x0001_0000 | AINPUT_SOURCE_CLASS_NAVIGATION;
pub const AINPUT_SOURCE_MOUSE_RELATIVE: u32 = 0x0002_0000 | AINPUT_SOURCE_CLASS_NAVIGATION;
pub const AINPUT_SOURCE_TOUCHPAD: u32 = 0x0010_0000 | AINPUT_SOURCE_CLASS_POSITION;
pub const AINPUT_SOURCE_TOUCH_NAVIGATION: u32 = 0x0020_0000;
pub const AINPUT_SOURCE_ROTARY_ENCODER: u32 = 0x0040_0000;
pub const AINPUT_SOURCE_JOYSTICK: u32 = 0x0100_0000 | AINPUT_SOURCE_CLASS_JOYSTICK;
pub const AINPUT_SOURCE_HDMI: u32 = 0x0200_0000 | AINPUT_SOURCE_CLASS_BUTTON;
pub const AINPUT_SOURCE_SENSOR: u32 = 0x0400_0000;
pub const AINPUT_SOURCE_ANY: u32 = 0xffff_ff00;

// ---- android/input.h: meta state -------------------------------------------------------------
pub const AMETA_NONE: i32 = 0;
pub const AMETA_ALT_ON: i32 = 0x02;
pub const AMETA_ALT_LEFT_ON: i32 = 0x10;
pub const AMETA_ALT_RIGHT_ON: i32 = 0x20;
pub const AMETA_SHIFT_ON: i32 = 0x01;
pub const AMETA_SHIFT_LEFT_ON: i32 = 0x40;
pub const AMETA_SHIFT_RIGHT_ON: i32 = 0x80;
pub const AMETA_SYM_ON: i32 = 0x04;
pub const AMETA_FUNCTION_ON: i32 = 0x08;
pub const AMETA_CTRL_ON: i32 = 0x1000;
pub const AMETA_CTRL_LEFT_ON: i32 = 0x2000;
pub const AMETA_CTRL_RIGHT_ON: i32 = 0x4000;
pub const AMETA_META_ON: i32 = 0x10000;
pub const AMETA_META_LEFT_ON: i32 = 0x20000;
pub const AMETA_META_RIGHT_ON: i32 = 0x40000;
pub const AMETA_CAPS_LOCK_ON: i32 = 0x100000;
pub const AMETA_NUM_LOCK_ON: i32 = 0x200000;
pub const AMETA_SCROLL_LOCK_ON: i32 = 0x400000;

// ---- android/keycodes.h (the few the core needs) ---------------------------------------------
pub const AKEYCODE_UNKNOWN: i32 = 0;
pub const AKEYCODE_HOME: i32 = 3;
pub const AKEYCODE_BACK: i32 = 4;
pub const AKEYCODE_DPAD_UP: i32 = 19;
pub const AKEYCODE_DPAD_CENTER: i32 = 23;
pub const AKEYCODE_VOLUME_UP: i32 = 24;
pub const AKEYCODE_POWER: i32 = 26;
pub const AKEYCODE_A: i32 = 29;
pub const AKEYCODE_ALT_LEFT: i32 = 57;
pub const AKEYCODE_ALT_RIGHT: i32 = 58;
pub const AKEYCODE_SHIFT_LEFT: i32 = 59;
pub const AKEYCODE_SHIFT_RIGHT: i32 = 60;
pub const AKEYCODE_TAB: i32 = 61;
pub const AKEYCODE_SPACE: i32 = 62;
pub const AKEYCODE_SYM: i32 = 63;
pub const AKEYCODE_ENTER: i32 = 66;
pub const AKEYCODE_MENU: i32 = 82;
pub const AKEYCODE_ESCAPE: i32 = 111;
pub const AKEYCODE_CTRL_LEFT: i32 = 113;
pub const AKEYCODE_CTRL_RIGHT: i32 = 114;
pub const AKEYCODE_CAPS_LOCK: i32 = 115;
pub const AKEYCODE_SCROLL_LOCK: i32 = 116;
pub const AKEYCODE_META_LEFT: i32 = 117;
pub const AKEYCODE_META_RIGHT: i32 = 118;
pub const AKEYCODE_FUNCTION: i32 = 119;
pub const AKEYCODE_NUM_LOCK: i32 = 143;
pub const AKEYCODE_APP_SWITCH: i32 = 187;

// ---- Input.h: policy flags (WindowManagerPolicy.FLAG_*) --------------------------------------
pub const POLICY_FLAG_WAKE: u32 = 0x0000_0001;
pub const POLICY_FLAG_VIRTUAL: u32 = 0x0000_0002;
pub const POLICY_FLAG_FUNCTION: u32 = 0x0000_0004;
pub const POLICY_FLAG_GESTURE: u32 = 0x0000_0008;
pub const POLICY_FLAG_RAW_MASK: u32 = 0x0000_ffff;
pub const POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY: u32 = 0x0002_0000;
pub const POLICY_FLAG_INJECTED_FROM_ACCESSIBILITY_TOOL: u32 = 0x0008_0000;
pub const POLICY_FLAG_INJECTED: u32 = 0x0100_0000;
pub const POLICY_FLAG_TRUSTED: u32 = 0x0200_0000;
pub const POLICY_FLAG_FILTERED: u32 = 0x0400_0000;
pub const POLICY_FLAG_DISABLE_KEY_REPEAT: u32 = 0x0800_0000;
pub const POLICY_FLAG_INTERACTIVE: u32 = 0x2000_0000;
pub const POLICY_FLAG_PASS_TO_USER: u32 = 0x4000_0000;

// ---- limits ----------------------------------------------------------------------------------
/// Input.h `MAX_POINTERS`
pub const MAX_POINTERS: usize = 16;
/// Input.h `MAX_POINTER_ID`
pub const MAX_POINTER_ID: i32 = 31;
/// `PointerCoords::MAX_AXES`
pub const MAX_AXES: usize = 30;
/// `InputEvent::INVALID_CURSOR_POSITION` (NaN in the C++; stored as a quiet NaN on the wire)
pub const AMOTION_EVENT_INVALID_CURSOR_POSITION: f32 = f32::NAN;

// ---- IInputConstants / InputDispatcher.cpp ---------------------------------------------------
/// `IInputConstants.UNMULTIPLIED_DEFAULT_DISPATCHING_TIMEOUT_MILLIS` (5 s)
pub const DEFAULT_INPUT_DISPATCHING_TIMEOUT_NS: i64 = 5_000 * 1_000_000;
/// `InputEvent::STALE_EVENT_TIMEOUT` (InputDispatcher.cpp)
pub const STALE_EVENT_TIMEOUT_NS: i64 = 10_000 * 1_000_000;
/// `KEY_WAITING_FOR_EVENTS_TIMEOUT` (InputDispatcherPolicyInterface.h)
pub const KEY_WAITING_FOR_EVENTS_TIMEOUT_NS: i64 = 500 * 1_000_000;
/// `InputDispatcherConfiguration` defaults: keyRepeatTimeout 500 ms, keyRepeatDelay 50 ms.
pub const DEFAULT_KEY_REPEAT_TIMEOUT_NS: i64 = 500 * 1_000_000;
pub const DEFAULT_KEY_REPEAT_DELAY_NS: i64 = 50 * 1_000_000;
/// `InputManagerService.INJECTION_TIMEOUT_MILLIS` (30 s)
pub const INJECTION_TIMEOUT_NS: i64 = 30_000 * 1_000_000;
/// `VIRTUAL_KEYBOARD_ID` (InputDevice.h) used for injected events.
pub const VIRTUAL_KEYBOARD_ID: i32 = -1;
/// `LogicalDisplayId::INVALID` / `DEFAULT`
pub const INVALID_DISPLAY_ID: i32 = -1;
pub const DEFAULT_DISPLAY_ID: i32 = 0;

/// `IdGenerator::Source` (Input.h): ids are `source | sequence`, source in bits 30-31.
pub const ID_SOURCE_MASK: i32 = 0x3 << 30;
pub const ID_SOURCE_INPUT_READER: i32 = 0;
pub const ID_SOURCE_INPUT_DISPATCHER: i32 = 0x1 << 30;
pub const ID_SOURCE_OTHER: i32 = 0x3 << 30;
