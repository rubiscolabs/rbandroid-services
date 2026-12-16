//! The seam of `IStatusBarService` (`com.android.internal.statusbar`): what the Rubisco shell does when an app or a system
//! component asks the status bar for something. The service itself (permissions, per-token disable records, the AIDL
//! replies) is `rbserver::statusbarface`; this trait is only the effect side. Every method has a no-op default so a shell
//! implements just what it draws; [`LogStatusBarHost`] logs.

/// `IStatusBarService.shutdown / reboot / restart` (SystemUI's global actions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Shutdown,
    Reboot { safe_mode: bool },
    Restart,
}

pub trait StatusBarHost: Send + Sync {
    /// `animateCollapsePanels`.
    fn collapse_panels(&self) {}
    /// `animateExpandNotificationsPanel`.
    fn expand_notifications_panel(&self) {}
    /// `animateExpandSettingsPanel(subPanel)`.
    fn expand_settings_panel(&self, _sub_panel: Option<&str>) {}
    /// `togglePanel` (the notification shade).
    fn toggle_panel(&self) {}
    /// The effective `disable` / `disable2` flag sets (`StatusBarManager.DISABLE_*` / `DISABLE2_*`) changed (every token or-ed).
    fn disable_flags(&self, _disable1: i32, _disable2: i32) {}
    /// `setIcon` / `setIconVisibility` / `removeIcon` of a status-bar slot (system components only).
    fn set_icon(&self, _slot: &str, _visible: bool) {}
    /// `setImeWindowStatus(displayId, vis, backDisposition, showImeSwitcher)`: the keyboard's visibility for the nav-bar IME switcher.
    fn ime_window_status(&self, _display_id: i32, _vis: i32, _back_disposition: i32, _show_ime_switcher: bool) {}
    /// `onPanelRevealed(clearNotificationEffects, numItems)`.
    fn panel_revealed(&self, _clear_notification_effects: bool, _num_items: i32) {}
    /// `onPanelHidden`.
    fn panel_hidden(&self) {}
    /// `clearNotificationEffects` (oneway).
    fn clear_notification_effects(&self) {}
    /// `shutdown` / `reboot` / `restart`.
    fn power_action(&self, _action: PowerAction) {}
    /// `showPinningEnterExitToast(entering)` (`Some`) / `showPinningEscapeToast` (`None`).
    fn pinning_toast(&self, _entering: Option<bool>) {}
    /// `suppressAmbientDisplay`.
    fn suppress_ambient_display(&self, _suppress: bool) {}
    /// `setNavBarMode(mode)` (`StatusBarManager.NAV_BAR_MODE_*`).
    fn nav_bar_mode(&self, _mode: i32) {}
}

/// Logs every call (`rbserver: statusbar: ...`).
pub struct LogStatusBarHost;

impl StatusBarHost for LogStatusBarHost {
    fn collapse_panels(&self) {
        eprintln!("rbserver: statusbar: collapse panels");
    }
    fn expand_notifications_panel(&self) {
        eprintln!("rbserver: statusbar: expand notifications panel");
    }
    fn expand_settings_panel(&self, sub: Option<&str>) {
        eprintln!("rbserver: statusbar: expand settings panel {sub:?}");
    }
    fn toggle_panel(&self) {
        eprintln!("rbserver: statusbar: toggle panel");
    }
    fn disable_flags(&self, d1: i32, d2: i32) {
        eprintln!("rbserver: statusbar: disable flags {d1:#x} {d2:#x}");
    }
    fn set_icon(&self, slot: &str, visible: bool) {
        eprintln!("rbserver: statusbar: icon {slot} visible={visible}");
    }
    fn ime_window_status(&self, display: i32, vis: i32, back: i32, switcher: bool) {
        eprintln!("rbserver: statusbar: ime window status display={display} vis={vis} back={back} switcher={switcher}");
    }
    fn power_action(&self, a: PowerAction) {
        eprintln!("rbserver: statusbar: power action {a:?} (not performed)");
    }
}
