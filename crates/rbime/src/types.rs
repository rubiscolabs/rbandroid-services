//! Plain data types of the input method service: ids, constants, `EditorInfo`, `InputMethodInfo`,
//! `InputMethodSubtype`, `InputBindResult`. Field names follow the Android classes they model; the
//! binder adapter converts to/from the wire parcelables.

use std::collections::BTreeMap;

pub type UserId = i32;
pub type DisplayId = i32;

/// `UserHandle.USER_SYSTEM`.
pub const USER_SYSTEM: UserId = 0;
/// `UserHandle.USER_CURRENT`.
pub const USER_CURRENT: UserId = -2;
/// `UserHandle.USER_NULL`.
pub const USER_NULL: UserId = -10000;
/// `Display.DEFAULT_DISPLAY`; also `InputMethodManagerService.FALLBACK_DISPLAY_ID`.
pub const DEFAULT_DISPLAY: DisplayId = 0;
/// `Display.INVALID_DISPLAY`.
pub const INVALID_DISPLAY: DisplayId = -1;
/// `InputMethodUtils.NOT_A_SUBTYPE_INDEX`.
pub const NOT_A_SUBTYPE_INDEX: i32 = -1;
/// `Build.VERSION_CODES.P` (InputMethodUtils.isSoftInputModeStateVisibleAllowed).
pub const TARGET_SDK_P: i32 = 28;
/// `InputMethodBindingController.TIME_TO_RECONNECT`.
pub const TIME_TO_RECONNECT_MS: u64 = 3000;
/// `android.inputmethodservice.RemoteInputConnection.MAX_WAIT_TIME_MILLIS`.
pub const IC_REQUEST_TIMEOUT_MS: u64 = 2000;

macro_rules! id_type {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u64);
    };
}

id_type!(
    /// Identity of an app's `IInputMethodClient` binder (adapter-assigned, stable for its lifetime).
    ClientId
);
id_type!(
    /// Identity of a window token (`IWindow` / `IBinder` of the app window); assigned by rbwm.
    WindowToken
);
id_type!(
    /// Identity of an app's `IRemoteInputConnection` binder (adapter-assigned).
    ConnectionId
);
id_type!(
    /// Identity of an `IInputMethodSession` the core "created" for a client. The adapter backs each one
    /// with a stub binder and routes `IInputMethodSession` calls back with this id.
    SessionId
);
id_type!(
    /// `startInputToken` of one `IInputMethod.startInput`; identifies one input (editor) session.
    InputToken
);
id_type!(
    /// The window token Android gives the bound IME service (`mCurToken`): identifies one binding of the
    /// shell keyboard to the service. Privileged IME operations must present it.
    ImeToken
);
id_type!(
    /// Correlation id of an asynchronous `IRemoteInputConnection` request (the `AndroidFuture`).
    RequestId
);
id_type!(
    /// `ImeTracker.Token` (opaque; 0 never used).
    TrackerToken
);
id_type!(
    /// Opaque id of an adapter-held callback binder (`IBooleanListener`, `IConnectionlessHandwritingCallback`).
    CallbackId
);

/// `WindowManager.LayoutParams.softInputMode` bits.
pub mod soft_input {
    pub const MASK_STATE: i32 = 0x0f;
    pub const STATE_UNSPECIFIED: i32 = 0;
    pub const STATE_UNCHANGED: i32 = 1;
    pub const STATE_HIDDEN: i32 = 2;
    pub const STATE_ALWAYS_HIDDEN: i32 = 3;
    pub const STATE_VISIBLE: i32 = 4;
    pub const STATE_ALWAYS_VISIBLE: i32 = 5;
    pub const MASK_ADJUST: i32 = 0xf0;
    pub const ADJUST_UNSPECIFIED: i32 = 0x00;
    pub const ADJUST_RESIZE: i32 = 0x10;
    pub const ADJUST_PAN: i32 = 0x20;
    pub const ADJUST_NOTHING: i32 = 0x30;
    pub const IS_FORWARD_NAVIGATION: i32 = 0x100;
}

/// `com.android.internal.inputmethod.StartInputFlags`.
pub mod start_input_flags {
    pub const VIEW_HAS_FOCUS: i32 = 1;
    pub const IS_TEXT_EDITOR: i32 = 1 << 1;
    pub const INITIAL_CONNECTION: i32 = 1 << 2;
    pub const WINDOW_GAINED_FOCUS: i32 = 1 << 3;
}

/// `WindowManager.LayoutParams` window flags the service looks at.
pub mod window_flags {
    pub const FLAG_NOT_FOCUSABLE: i32 = 0x0000_0008;
    pub const FLAG_ALT_FOCUSABLE_IM: i32 = 0x0002_0000;
    /// `WindowManager.LayoutParams.mayUseInputMethod`.
    pub fn may_use_input_method(flags: i32) -> bool {
        (flags & FLAG_NOT_FOCUSABLE) != FLAG_NOT_FOCUSABLE
            && (flags & FLAG_ALT_FOCUSABLE_IM) != FLAG_ALT_FOCUSABLE_IM
    }
}

/// `InputMethodService.IME_ACTIVE` / `IME_VISIBLE`.
pub mod ime_vis {
    pub const ACTIVE: i32 = 1;
    pub const VISIBLE: i32 = 2;
}

/// `InputMethodService.BACK_DISPOSITION_*`.
pub mod back_disposition {
    pub const DEFAULT: i32 = 0;
    pub const WILL_NOT_DISMISS: i32 = 1;
    pub const WILL_DISMISS: i32 = 2;
    pub const ADJUST_NOTHING: i32 = 3;
}

/// `InputMethodManager.SHOW_IM_PICKER_MODE_*`.
pub mod picker_mode {
    pub const AUTO: i32 = 0;
    pub const INCLUDE_AUXILIARY_SUBTYPES: i32 = 1;
    pub const EXCLUDE_AUXILIARY_SUBTYPES: i32 = 2;
}

/// `com.android.internal.inputmethod.StartInputReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum StartInputReason {
    Unspecified = 0,
    WindowFocusGain = 1,
    WindowFocusGainReportOnly = 2,
    ScheduledCheckFocus = 3,
    AppCalledRestartInputApi = 4,
    CheckFocus = 5,
    BoundToImms = 6,
    UnboundFromImms = 7,
    ActivatedByImms = 8,
    DeactivatedByImms = 9,
    SessionCreatedByIme = 10,
    SessionCreatedByAccessibility = 11,
    BoundAccessibilitySessionToImms = 12,
}

impl StartInputReason {
    pub fn from_i32(v: i32) -> StartInputReason {
        use StartInputReason::*;
        match v {
            1 => WindowFocusGain,
            2 => WindowFocusGainReportOnly,
            3 => ScheduledCheckFocus,
            4 => AppCalledRestartInputApi,
            5 => CheckFocus,
            6 => BoundToImms,
            7 => UnboundFromImms,
            8 => ActivatedByImms,
            9 => DeactivatedByImms,
            10 => SessionCreatedByIme,
            11 => SessionCreatedByAccessibility,
            12 => BoundAccessibilitySessionToImms,
            _ => Unspecified,
        }
    }
}

/// `com.android.internal.inputmethod.UnbindReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum UnbindReason {
    Unspecified = 0,
    SwitchClient = 1,
    SwitchIme = 2,
    DisconnectIme = 3,
    NoIme = 4,
    SwitchImeFailed = 5,
    SwitchUser = 6,
}

/// `com.android.internal.inputmethod.SoftInputShowHideReason` (the subset the service produces).
///
/// UNVERIFIED: the numeric values are `ImeProtoEnums.REASON_*` from `frameworks/proto_logging`, which is
/// not in the checkout. The discriminants below follow the declaration order of
/// `SoftInputShowHideReason.java`; the adapter must map through a table before it uses them on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ShowHideReason {
    NotSet = 0,
    ShowSoftInput = 1,
    AttachNewInput = 2,
    ShowSoftInputFromIme = 3,
    HideSoftInput = 4,
    HideSoftInputFromIme = 5,
    ShowAutoEditorForwardNav = 6,
    ShowStateVisibleForwardNav = 7,
    ShowStateAlwaysVisible = 8,
    ShowSettingsOnChange = 9,
    HideSwitchUser = 10,
    HideInvalidUser = 11,
    HideUnspecifiedWindow = 12,
    HideStateHiddenForwardNav = 13,
    HideAlwaysHiddenState = 14,
    HideSettingsOnChange = 16,
    HideSameWindowFocusedWithoutEditor = 21,
    HideRemoveClient = 22,
    ShowRestoreImeVisibility = 23,
    HideDisplayImePolicyHide = 27,
    HideWindowGainedFocusWithoutEditor = 33,
    HideWhenInputTargetInvisible = 36,
    HideWindowLostFocus = 55,
    /// `IME_REQUESTED_CHANGED_LISTENER` (WM -> IMMS requested-visibility listener).
    ImeRequestedChangedListener = 56,
    /// Rubisco: `InputMethodManagerInternal.hideInputMethod` callers other than the above.
    HideByPolicy = 100,
}

/// `InputBindResult.ResultCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ResultCode {
    SuccessWithImeSession = 0,
    SuccessWaitingImeSession = 1,
    SuccessWaitingImeBinding = 2,
    SuccessWaitingUserSwitching = 3,
    SuccessReportWindowFocusOnly = 4,
    ErrorNull = 5,
    ErrorNoIme = 6,
    ErrorInvalidPackageName = 7,
    ErrorSystemNotReady = 8,
    ErrorImeNotConnected = 9,
    ErrorInvalidUser = 10,
    ErrorNullEditorInfo = 11,
    ErrorNotImeTargetWindow = 12,
    ErrorNoEditor = 13,
    ErrorDisplayIdMismatch = 14,
    ErrorInvalidDisplayId = 15,
    SuccessWithAccessibilitySession = 16,
}

impl ResultCode {
    pub fn is_success(self) -> bool {
        (self as i32) <= 4 || self == ResultCode::SuccessWithAccessibilitySession
    }
}

/// `com.android.internal.inputmethod.InputBindResult`.
///
/// `channel` (the `InputChannel` for IME key events) is never produced: the shell keyboard commits text
/// through `IRemoteInputConnection`, not through key events on a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBindResult {
    pub result: ResultCode,
    /// `IInputMethodSession method`.
    pub session: Option<SessionId>,
    /// `InputChannel channel` (always `None`).
    pub channel: Option<u64>,
    /// IME id (`InputBindResult.id`).
    pub id: Option<String>,
    pub sequence: i32,
    pub is_input_method_suppressing_spell_checker: bool,
}

impl InputBindResult {
    /// `InputBindResult.error(code)`: no session, id null, sequence -1.
    pub fn error(result: ResultCode) -> Self {
        InputBindResult {
            result,
            session: None,
            channel: None,
            id: None,
            sequence: -1,
            is_input_method_suppressing_spell_checker: false,
        }
    }
    pub fn null() -> Self {
        Self::error(ResultCode::ErrorNull)
    }
    pub fn no_ime() -> Self {
        Self::error(ResultCode::ErrorNoIme)
    }
    pub fn no_editor() -> Self {
        Self::error(ResultCode::ErrorNoEditor)
    }
    pub fn invalid_user() -> Self {
        Self::error(ResultCode::ErrorInvalidUser)
    }
    pub fn not_ime_target_window() -> Self {
        Self::error(ResultCode::ErrorNotImeTargetWindow)
    }
    pub fn report_window_focus_only() -> Self {
        Self::error(ResultCode::SuccessReportWindowFocusOnly)
    }
    pub fn waiting(result: ResultCode, id: Option<String>, sequence: i32) -> Self {
        InputBindResult {
            result,
            session: None,
            channel: None,
            id,
            sequence,
            is_input_method_suppressing_spell_checker: false,
        }
    }
}

/// `android.view.inputmethod.EditorInfo` (the fields the service and the shell keyboard use; the adapter
/// keeps the original parcel for anything else it needs to hand to the keyboard).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditorInfo {
    pub input_type: i32,
    pub ime_options: i32,
    pub private_ime_options: Option<String>,
    pub action_label: Option<String>,
    pub action_id: i32,
    pub initial_sel_start: i32,
    pub initial_sel_end: i32,
    pub initial_caps_mode: i32,
    pub hint_text: Option<String>,
    pub label: Option<String>,
    pub package_name: String,
    pub field_id: i32,
    pub field_name: Option<String>,
    pub hint_locales: Option<Vec<String>>,
    pub content_mime_types: Vec<String>,
    /// `EditorInfo.targetInputMethodUser` (cross-user typing; accepted, not acted on).
    pub target_input_method_user: Option<UserId>,
    /// `EditorInfo.getInitialToolType()` (`MotionEvent.TOOL_TYPE_*`, 0 = unknown).
    pub initial_tool_type: i32,
}

impl EditorInfo {
    pub fn for_package(package: &str) -> EditorInfo {
        EditorInfo { package_name: package.to_string(), ..Default::default() }
    }
}

/// `android.view.inputmethod.InputMethodSubtype`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputMethodSubtype {
    pub name_res_id: i32,
    pub name_override: String,
    pub icon_res_id: i32,
    pub locale: String,
    pub language_tag: String,
    /// "keyboard" or "voice".
    pub mode: String,
    pub extra_value: String,
    pub is_auxiliary: bool,
    pub overrides_implicitly_enabled_subtype: bool,
    pub is_ascii_capable: bool,
    /// `subtypeId`; 0 = `SUBTYPE_ID_NONE` (hash computed from the attributes).
    pub subtype_id: i32,
}

fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u as i32);
    }
    h
}

impl InputMethodSubtype {
    pub fn keyboard(locale: &str) -> InputMethodSubtype {
        InputMethodSubtype {
            locale: locale.to_string(),
            language_tag: locale.replace('_', "-"),
            mode: "keyboard".to_string(),
            is_ascii_capable: true,
            ..Default::default()
        }
    }

    /// `InputMethodSubtype.hashCode()` / `hashCodeInternal`, bit-compatible with the Java computation
    /// (`Arrays.hashCode(Object[])`), because IMEs persist and send these values.
    pub fn hash_code(&self) -> i32 {
        if self.subtype_id != 0 {
            return self.subtype_id;
        }
        let b = |v: bool| if v { 1231i32 } else { 1237i32 };
        let mut elems = vec![
            java_string_hash(&self.locale),
            java_string_hash(&self.mode),
            java_string_hash(&self.extra_value),
            b(self.is_auxiliary),
            b(self.overrides_implicitly_enabled_subtype),
        ];
        // needsToCalculateCompatibleHashCode = !isAsciiCapable
        if self.is_ascii_capable {
            elems.push(b(self.is_ascii_capable));
        }
        let mut result: i32 = 1;
        for e in elems {
            result = result.wrapping_mul(31).wrapping_add(e);
        }
        result
    }

    /// `InputMethodSubtype.containsExtraValueKey` (comma separated `key` or `key=value`).
    pub fn contains_extra_value_key(&self, key: &str) -> bool {
        self.extra_value
            .split(',')
            .any(|kv| kv.split('=').next().map(|k| k == key).unwrap_or(false))
    }
}

/// `android.view.inputmethod.InputMethodInfo`, without the `ServiceInfo` (the integrator supplies one
/// per IME; the adapter attaches the real `ServiceInfo`/`ResolveInfo` when it builds the parcelable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputMethodInfo {
    /// `ComponentName.flattenToShortString()`, e.g. `com.rubisco.keyboard/.Ime`.
    pub id: String,
    pub package_name: String,
    /// Service class (`.Ime` is stored fully qualified as `com.rubisco.keyboard.Ime`).
    pub service_name: String,
    pub settings_activity: Option<String>,
    pub subtypes: Vec<InputMethodSubtype>,
    pub is_default_resource_id: i32,
    pub is_aux_ime: bool,
    pub is_system: bool,
    pub supports_switching_to_next_input_method: bool,
    pub inline_suggestions_enabled: bool,
    pub suppresses_spell_checker: bool,
    pub supports_stylus_handwriting: bool,
    pub supports_connectionless_stylus_handwriting: bool,
    pub should_show_in_input_method_picker: bool,
    pub is_vr_only: bool,
    pub is_virtual_device_only: bool,
    pub config_changes: i32,
}

impl InputMethodInfo {
    pub fn new(package: &str, class: &str) -> InputMethodInfo {
        let full = if class.starts_with('.') { format!("{package}{class}") } else { class.to_string() };
        let short = if let Some(rest) = full.strip_prefix(package) {
            if rest.starts_with('.') { rest.to_string() } else { full.clone() }
        } else {
            full.clone()
        };
        InputMethodInfo {
            id: format!("{package}/{short}"),
            package_name: package.to_string(),
            service_name: full,
            settings_activity: None,
            subtypes: Vec::new(),
            is_default_resource_id: 0,
            is_aux_ime: false,
            is_system: true,
            supports_switching_to_next_input_method: true,
            inline_suggestions_enabled: false,
            suppresses_spell_checker: false,
            supports_stylus_handwriting: false,
            supports_connectionless_stylus_handwriting: false,
            should_show_in_input_method_picker: true,
            is_vr_only: false,
            is_virtual_device_only: false,
            config_changes: 0,
        }
    }

    /// The single built-in IME of Rubisco: the shell's own keyboard.
    pub fn rubisco_keyboard() -> InputMethodInfo {
        let mut i = InputMethodInfo::new("com.rubisco.keyboard", ".Ime");
        i.subtypes = vec![InputMethodSubtype::keyboard("en_US")];
        i.is_default_resource_id = 1;
        i
    }

    pub fn subtype_index_from_hash(&self, hash: i32) -> i32 {
        for (i, s) in self.subtypes.iter().enumerate() {
            if s.hash_code() == hash {
                return i as i32;
            }
        }
        NOT_A_SUBTYPE_INDEX
    }
}

/// Rectangle (`android.graphics.Rect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// `ImeTracker.TYPE_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerType {
    Show,
    Hide,
}

/// Subset of `ImeTracker.PHASE_*` the server side reports (names kept; numeric values are
/// `ImeProtoEnums` -- UNVERIFIED, map in the adapter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackerPhase {
    ServerClientKnown,
    ServerClientFocused,
    ServerAccessibility,
    ServerSystemReady,
    ServerAlreadyVisible,
    ServerHasIme,
    ServerWaitIme,
    ServerShouldHide,
    ServerCurrentActiveIme,
    ServerSetVisibilityOnFocusedWindow,
}

/// One `ImeTracker` call, forwarded to whoever implements `IImeTracker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerEvent {
    Start { kind: TrackerType, reason: ShowHideReason, from_user: bool, package: String, uid: i32 },
    Progress(TrackerPhase),
    Failed(TrackerPhase),
    Cancelled(TrackerPhase),
    Shown,
    Hidden,
    Dispatched,
}

/// `WindowManagerInternal.ImeClientFocusResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeClientFocus {
    HasImeFocus,
    NotImeTargetWindow,
    DisplayIdMismatch,
    InvalidDisplayId,
}

/// `WindowManager.DISPLAY_IME_POLICY_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayImePolicy {
    Local,
    FallbackDisplay,
    Hide,
}

/// Item of the IME/subtype picker (`ImeSubtypeListItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    pub ime_id: String,
    /// `NOT_A_SUBTYPE_INDEX` when the IME has no subtypes.
    pub subtype_index: i32,
    pub subtype: Option<InputMethodSubtype>,
}

/// Misc: ordered per-IME map used by settings.
pub type ImeMap = BTreeMap<String, InputMethodInfo>;
