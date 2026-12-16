//! The status bar and the screen: [`StatusBarBridge`] implements `rbshell_api::StatusBarHost` over the session bus.
//!
//! What the shell has today (read from `rbmobile/lib/src`): the notification shade is a Riverpod state (`state/shade.dart`,
//! `ShadeStage` / `ShadePage`), the screen is the compositor's (`lock/screen_power.dart`, FFI, no D-Bus), power off and reboot
//! are logind calls made by the shell itself (`power/power_actions.dart`), and there is **no** D-Bus object for any of them. So
//! every call here is either performed by this crate (power actions: logind on the system bus, see [`crate::device`]) or sent,
//! best effort and without waiting, to the NEW objects `com.rubisco.Shell.StatusBar` / `com.rubisco.Shell.Screen` that
//! `docs/core/rbshell.md` section 5.7 specifies for the Dart worker. A shell that does not serve them yet answers
//! `UnknownMethod` / `UnknownObject` to a call nobody waits for: nothing happens, nothing blocks, nothing is logged.
//!
//! Events (collapse, expand, toggle, toasts, a screen request) are dropped while the shell is away; **state** (disable flags,
//! icon visibility, IME window status, nav-bar mode, ambient-display suppression) is kept and sent again when the shell appears.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rbshell_api::{PowerAction, StatusBarHost};

use crate::config::ShellConfig;
use crate::dbus::{Message, Value, WeakBus};
use crate::proto::*;

/// What the shell is asked to do with the screen (`ScreenState` of the power core).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenRequest {
    On,
    Dim,
    Off,
}

impl ScreenRequest {
    pub fn as_str(self) -> &'static str {
        match self {
            ScreenRequest::On => "on",
            ScreenRequest::Dim => "dim",
            ScreenRequest::Off => "off",
        }
    }
}

/// Powers the machine off or restarts it (logind on the host). Methods return once the request is queued; a failure is
/// logged by the implementation.
pub trait PowerActions: Send + Sync {
    fn power_off(&self);
    fn reboot(&self);
}

#[derive(Default)]
struct State {
    disable: (u32, u32),
    icons: BTreeMap<String, bool>,
    ime: BTreeMap<i32, (i32, i32, bool)>,
    nav_bar_mode: i32,
    ambient_suppressed: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct StatusBarBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    st: Mutex<State>,
    power: Mutex<Option<Arc<dyn PowerActions>>>,
}

impl StatusBarBridge {
    pub(crate) fn new(cfg: Arc<ShellConfig>, bus: WeakBus) -> StatusBarBridge {
        StatusBarBridge { cfg, bus, st: Mutex::new(State::default()), power: Mutex::new(None) }
    }

    /// What `shutdown` / `reboot` / `restart` do (default: nothing, logged).
    pub fn set_power(&self, p: Arc<dyn PowerActions>) {
        *lock(&self.power) = Some(p);
    }

    fn send(&self, path: &str, iface: &str, member: &str, body: Vec<Value>) {
        if let Some(bus) = self.bus.upgrade() {
            // fire and forget: the shell may be down or not serve the object yet, and this runs on a binder thread
            let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, path, iface, member).with_body(body));
        }
    }

    fn sb(&self, member: &str, body: Vec<Value>) {
        self.send(STATUSBAR_PATH, STATUSBAR_IFACE, member, body);
    }

    /// Asks the shell to put the screen in `state` (a request: the shell owns the screen and may decline).
    pub fn request_screen(&self, state: ScreenRequest) {
        self.send(SCREEN_PATH, SCREEN_IFACE, SCREEN_REQUEST, vec![Value::s(state.as_str())]);
    }

    /// The shell (re)appeared or we reconnected: say again the state it should hold.
    pub fn resync(&self) {
        let st = {
            let s = lock(&self.st);
            (s.disable, s.icons.clone(), s.ime.clone(), s.nav_bar_mode, s.ambient_suppressed)
        };
        let (disable, icons, ime, nav, aod) = st;
        if disable != (0, 0) {
            self.sb(SB_DISABLE, vec![Value::u(disable.0), Value::u(disable.1)]);
        }
        for (slot, visible) in icons {
            self.sb(SB_ICON, vec![Value::s(slot), Value::b(visible)]);
        }
        for (display, (vis, back, switcher)) in ime {
            self.sb(SB_IME, vec![Value::i(display), Value::i(vis), Value::i(back), Value::b(switcher)]);
        }
        if nav != 0 {
            self.sb(SB_NAV, vec![Value::i(nav)]);
        }
        if aod {
            self.send(SCREEN_PATH, SCREEN_IFACE, SCREEN_SUPPRESS_AOD, vec![Value::b(true)]);
        }
    }
}

impl StatusBarHost for StatusBarBridge {
    fn collapse_panels(&self) {
        self.sb(SB_COLLAPSE, vec![]);
    }
    fn expand_notifications_panel(&self) {
        self.sb(SB_EXPAND, vec![Value::s("notifications"), Value::s("")]);
    }
    fn expand_settings_panel(&self, sub_panel: Option<&str>) {
        self.sb(SB_EXPAND, vec![Value::s("settings"), Value::s(sub_panel.unwrap_or(""))]);
    }
    fn toggle_panel(&self) {
        self.sb(SB_TOGGLE, vec![]);
    }
    fn disable_flags(&self, disable1: i32, disable2: i32) {
        let now = (disable1 as u32, disable2 as u32);
        {
            let mut s = lock(&self.st);
            if s.disable == now {
                return;
            }
            s.disable = now;
        }
        self.sb(SB_DISABLE, vec![Value::u(now.0), Value::u(now.1)]);
    }
    fn set_icon(&self, slot: &str, visible: bool) {
        {
            let mut s = lock(&self.st);
            if s.icons.insert(slot.to_string(), visible) == Some(visible) {
                return;
            }
        }
        self.sb(SB_ICON, vec![Value::s(slot), Value::b(visible)]);
    }
    fn ime_window_status(&self, display_id: i32, vis: i32, back_disposition: i32, show_ime_switcher: bool) {
        lock(&self.st).ime.insert(display_id, (vis, back_disposition, show_ime_switcher));
        self.sb(SB_IME, vec![Value::i(display_id), Value::i(vis), Value::i(back_disposition), Value::b(show_ime_switcher)]);
    }
    // `panel_revealed`, `panel_hidden`, `clear_notification_effects`: SystemUI telling the server what the user did to the shade;
    // here the shade is the shell's and the notification service has its own path from it (`INotificationShell`): nothing to send.
    fn power_action(&self, action: PowerAction) {
        let power = lock(&self.power).clone();
        let Some(power) = power else {
            eprintln!("rbserver: shell: statusbar: power action {action:?} (not performed: no power backend)");
            return;
        };
        match action {
            PowerAction::Shutdown => power.power_off(),
            PowerAction::Reboot { safe_mode: false } | PowerAction::Restart => power.reboot(),
            PowerAction::Reboot { safe_mode: true } => eprintln!("rbserver: shell: statusbar: reboot into safe mode is not supported (not performed)"),
        }
    }
    fn pinning_toast(&self, entering: Option<bool>) {
        let kind = match entering {
            Some(true) => "enter",
            Some(false) => "exit",
            None => "escape",
        };
        self.sb(SB_PIN_TOAST, vec![Value::s(kind)]);
    }
    fn suppress_ambient_display(&self, suppress: bool) {
        {
            let mut s = lock(&self.st);
            if s.ambient_suppressed == suppress {
                return;
            }
            s.ambient_suppressed = suppress;
        }
        self.send(SCREEN_PATH, SCREEN_IFACE, SCREEN_SUPPRESS_AOD, vec![Value::b(suppress)]);
    }
    fn nav_bar_mode(&self, mode: i32) {
        {
            let mut s = lock(&self.st);
            if s.nav_bar_mode == mode {
                return;
            }
            s.nav_bar_mode = mode;
        }
        self.sb(SB_NAV, vec![Value::i(mode)]);
    }
}
