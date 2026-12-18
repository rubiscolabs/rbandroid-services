//! The names of everything on the bus: what the shell already offers (`SHELL_*`, `FDO_*`), what this crate
//! asks the shell to add (`NEW`), and what this crate itself serves (`OWN_*`). The tables in
//! `docs/core/rbshell.md` are the authoritative description; this is the code's copy.

// ---- the shell, today (rbmobile) -------------------------------------------------------------------------
pub const SHELL_NAME: &str = "com.rubisco.Shell";

pub const KEYBOARD_PATH: &str = "/com/rubisco/Shell/Keyboard";
pub const KEYBOARD_IFACE: &str = "com.rubisco.Shell.Keyboard";
/// `ShowForApp(s app_id_prefix, s purpose)`, `HideForApp(s app_id_prefix)`; signals `Hidden(s app_id)`,
/// `Inset(s app_id, u height_px)`.
pub const KB_SHOW: &str = "ShowForApp";
pub const KB_HIDE: &str = "HideForApp";
pub const KB_SIG_HIDDEN: &str = "Hidden";
pub const KB_SIG_INSET: &str = "Inset";

pub const PRIVACY_PATH: &str = "/com/rubisco/Shell/Privacy";
pub const PRIVACY_IFACE: &str = "com.rubisco.Shell.Privacy";
/// `SetUses(s source, a(sss) uses)`: the shell drops a source's uses after 25 s without a renewal.
pub const PRIVACY_SET_USES: &str = "SetUses";
pub const PRIVACY_SOURCE: &str = "android";
pub const PRIVACY_LEASE_SECS: u64 = 25;

pub const DISPLAY_PATH: &str = "/com/rubisco/Shell/Display";
pub const DISPLAY_IFACE: &str = "com.rubisco.Shell.Display";
/// `SetWindowHints(s app_id, a{sv} hints)` (`orientation` s, `immersive` b, `notch` s), `ClearWindowHints(s app_id)`.
pub const DISPLAY_SET_HINTS: &str = "SetWindowHints";
pub const DISPLAY_CLEAR_HINTS: &str = "ClearWindowHints";

pub const FDO_NOTIFICATIONS_NAME: &str = "org.freedesktop.Notifications";
pub const FDO_NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
pub const FDO_NOTIFICATIONS_IFACE: &str = "org.freedesktop.Notifications";
/// The shell's additions on the same object: `SetAndroidBridge(b)`, signals `Replied(u id, s action, s text)`,
/// `Seek(u id, x position_ms)`.
pub const SHELL_NOTIFICATIONS_IFACE: &str = "com.rubisco.Shell.Notifications";
pub const ANDROID_HINT: &str = "x-rubisco-android";

/// `NotificationClosed` reasons (freedesktop spec).
pub const CLOSED_EXPIRED: u32 = 1;
pub const CLOSED_DISMISSED: u32 = 2;
pub const CLOSED_BY_CALL: u32 = 3;

// ---- NEW: what the shell must add ---------------------------------------------------------------------------
pub const PROMPT_PATH: &str = "/com/rubisco/Shell/Prompt";
pub const PROMPT_IFACE: &str = "com.rubisco.Shell.Prompt";
pub const PROMPT_REQUEST_PERMISSIONS: &str = "RequestPermissions";
pub const PROMPT_REQUEST_INSTALL: &str = "RequestInstall";
pub const PROMPT_REQUEST_UNINSTALL: &str = "RequestUninstall";
pub const PROMPT_REQUEST_VPN: &str = "RequestVpn";
/// `RequestVpnScope(t id, s package, s label, a{sv} options)`: "`label` wants to route your whole device" (NEW, section 3.8).
pub const PROMPT_REQUEST_VPN_SCOPE: &str = "RequestVpnScope";
pub const PROMPT_CANCEL: &str = "Cancel";
/// `RequestBiometric(t id, s package, s label, a{sv} options)`: a `BiometricPrompt` (title, subtitle, description, negative text, ...).
pub const PROMPT_REQUEST_BIOMETRIC: &str = "RequestBiometric";
/// `BiometricState(t id, s state, s message)`: what the sensor says while the prompt is up.
pub const PROMPT_BIOMETRIC_STATE: &str = "BiometricState";

// ---- NEW: status bar and screen (the shell has no D-Bus for them today: docs/core/rbshell.md section 5.7) ------------
pub const STATUSBAR_PATH: &str = "/com/rubisco/Shell/StatusBar";
pub const STATUSBAR_IFACE: &str = "com.rubisco.Shell.StatusBar";
/// `Expand(s panel, s sub_panel)`: `panel` is `notifications` or `settings`, `sub_panel` is `""` when none.
pub const SB_EXPAND: &str = "Expand";
/// `Collapse()`.
pub const SB_COLLAPSE: &str = "Collapse";
/// `Toggle()`.
pub const SB_TOGGLE: &str = "Toggle";
/// `SetDisableFlags(u disable1, u disable2)` (state: re-sent when the shell appears, `0 0` is the default and is not re-sent).
pub const SB_DISABLE: &str = "SetDisableFlags";
/// `SetIconVisibility(s slot, b visible)` (state per slot).
pub const SB_ICON: &str = "SetIconVisibility";
/// `SetImeWindowStatus(i display, i vis, i back_disposition, b show_switcher)` (state per display).
pub const SB_IME: &str = "SetImeWindowStatus";
/// `SetNavBarMode(i mode)` (state; 0 = `NAV_BAR_MODE_DEFAULT`, 1 = `NAV_BAR_MODE_KIDS`).
pub const SB_NAV: &str = "SetNavBarMode";
/// `ShowPinningToast(s kind)`: `enter`, `exit` or `escape`.
pub const SB_PIN_TOAST: &str = "ShowPinningToast";

// ---- NEW: the device's safe area (docs/core/rbshell.md section 5.8) ----------------------------------------------
pub const INSETS_PATH: &str = "/com/rubisco/Shell/Insets";
pub const INSETS_IFACE: &str = "com.rubisco.Shell.Insets";
/// `GetSafeArea() -> a{sv}`: the whole description (keys in `insets.rs`).
pub const INSETS_GET: &str = "GetSafeArea";
/// Signals: `SafeAreaChanged(a{sv})` (the whole description again), `Rotation(i degrees)`, `TransientBars(b show, u types)`.
pub const INSETS_SIG_CHANGED: &str = "SafeAreaChanged";
pub const INSETS_SIG_ROTATION: &str = "Rotation";
pub const INSETS_SIG_TRANSIENT: &str = "TransientBars";

pub const SCREEN_PATH: &str = "/com/rubisco/Shell/Screen";
pub const SCREEN_IFACE: &str = "com.rubisco.Shell.Screen";
/// `RequestState(s state)`: `on`, `dim` or `off`. A request: the shell owns the screen and may decline.
pub const SCREEN_REQUEST: &str = "RequestState";
/// `SuppressAmbientDisplay(b suppress)` (state).
pub const SCREEN_SUPPRESS_AOD: &str = "SuppressAmbientDisplay";

// ---- the system bus (logind, timedated), see `device` ----------------------------------------------------------
pub const LOGIND_NAME: &str = "org.freedesktop.login1";
pub const LOGIND_PATH: &str = "/org/freedesktop/login1";
pub const LOGIND_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
pub const TIMEDATE_NAME: &str = "org.freedesktop.timedate1";
pub const TIMEDATE_PATH: &str = "/org/freedesktop/timedate1";
pub const TIMEDATE_IFACE: &str = "org.freedesktop.timedate1";

// ---- what this crate serves -------------------------------------------------------------------------------
pub const OWN_NAME: &str = "com.rubisco.Android";
pub const OWN_IME_PATH: &str = "/com/rubisco/Android/Ime";
pub const OWN_IME_IFACE: &str = "com.rubisco.Android.Ime";
pub const OWN_PROMPT_PATH: &str = "/com/rubisco/Android/Prompt";
pub const OWN_PROMPT_IFACE: &str = "com.rubisco.Android.Prompt";
/// The Android VPNs: list, scope (Android only / whole system), disconnect, kill switch (docs/core/rbshell.md section 3.8).
pub const OWN_VPN_PATH: &str = "/com/rubisco/Android/Vpn";
pub const OWN_VPN_IFACE: &str = "com.rubisco.Android.Vpn";

// ---- systemd-resolved (system bus): the tunnel's DNS for a `system`-scope VPN ------------------------------------------
pub const RESOLVE1_NAME: &str = "org.freedesktop.resolve1";
pub const RESOLVE1_PATH: &str = "/org/freedesktop/resolve1";
pub const RESOLVE1_IFACE: &str = "org.freedesktop.resolve1.Manager";

/// The `TextInputPurpose` names of the shell's keyboard.
pub const PURPOSES: [&str; 6] = ["normal", "number", "phone", "url", "email", "password"];

// ---- NEW: autofill (docs/core/autofill.md section 7 and 8) ---------------------------------------------------------
/// `Keyboard.SetSuggestions(s app_id, s field, t set_id, a(sssu) items) -> b shown`; signals `SuggestionChosen(s app_id, t set_id, u index)`,
/// `SuggestionsDismissed(s app_id, t set_id)`; `ClearSuggestions(s app_id, t set_id)`.
pub const KB_SET_SUGGESTIONS: &str = "SetSuggestions";
pub const KB_CLEAR_SUGGESTIONS: &str = "ClearSuggestions";
pub const KB_SIG_SUGGESTION_CHOSEN: &str = "SuggestionChosen";
pub const KB_SIG_SUGGESTIONS_DISMISSED: &str = "SuggestionsDismissed";
/// The dialog fallback on `com.rubisco.Shell.Prompt`: `RequestAutofill(t id, s package, s label, a(sssu) items, a{sv} options)`,
/// `RequestAutofillSave(t id, s package, s label, s provider, u save_type, a(ss) fields, a{sv} options)`,
/// `RequestAutofillService(t id, s component, s label, a{sv} options)`, `Cancel(t id)`.
pub const PROMPT_REQUEST_AUTOFILL: &str = "RequestAutofill";
pub const PROMPT_REQUEST_AUTOFILL_SAVE: &str = "RequestAutofillSave";
pub const PROMPT_REQUEST_AUTOFILL_SERVICE: &str = "RequestAutofillService";
pub const PROMPT_REQUEST_CREDENTIAL: &str = "RequestCredential";
/// What this crate serves for the shell and the settings app: `com.rubisco.Android.Autofill` (`AnswerSuggestion`, `DismissSuggestions`,
/// `AnswerSave`, `AnswerService`, `GetService`, `SetService`, `ListServices`, `ListProviders`, `AnswerCredential`).
pub const OWN_AUTOFILL_PATH: &str = "/com/rubisco/Android/Autofill";
pub const OWN_AUTOFILL_IFACE: &str = "com.rubisco.Android.Autofill";
/// The Rubisco credential provider registry (`com.rubisco.Autofill`): third-party password managers call `Register`, the registry calls
/// their `Provider1` object (`Query`, `Fill`, `Save`).
pub const AUTOFILL_NAME: &str = "com.rubisco.Autofill";
pub const AUTOFILL_PATH: &str = "/com/rubisco/Autofill";
pub const AUTOFILL_REGISTRY_IFACE: &str = "com.rubisco.Autofill.Registry1";
pub const AUTOFILL_PROVIDER_PATH: &str = "/com/rubisco/Autofill/Provider";
pub const AUTOFILL_PROVIDER_IFACE: &str = "com.rubisco.Autofill.Provider1";
