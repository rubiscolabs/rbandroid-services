//! Windows and tasks: what the shell is told about them.
//!
//! The Rubisco shell does not learn of windows over D-Bus: it sees **Wayland toplevels** (`xdg_toplevel`, app id
//! `<prefix><package>`, title = the app's label), which `rbwayland` creates for what `rbwm` / `rbtask` call a task.
//! This module is the table behind that: [`WindowBridge`] implements `rbshell_api::ShellHost` and
//! `rbsvc_task::ShellTasks`, keeps the task -> toplevel facts ([`Toplevel`]) and publishes changes
//! ([`ToplevelEvent`]) for `rbwayland` to follow. What does go over D-Bus is the per-app *display policy* the shell
//! already understands (`com.rubisco.Shell.Display.SetWindowHints`): the orientation an activity asked for and
//! whether it hid the system bars (immersive).

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use rbabi_intent::ComponentName;
use rbsvc_task::ShellTasks;
use rbshell_api::{PipWindow, ShellHost};
use rbwm::consts::itype;
use rbwm::{DisplayId, Effect, WindowId};

use crate::config::ShellConfig;
use crate::dbus::{Message, Value, WeakBus};
use crate::labels::AppLabels;
use crate::proto::*;

/// One Android task as the shell sees it: a toplevel window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toplevel {
    pub task: i32,
    pub package: String,
    /// `<prefix><package>`.
    pub app_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToplevelEvent {
    Created(Toplevel),
    Titled(Toplevel),
    /// The task moved to the front (raise, focus, show).
    Raised(i32),
    /// The task moved to the back (lower, hide).
    Lowered(i32),
    /// Input focus moved to this task's window.
    Focused(i32),
    Removed(i32),
}

#[derive(Default)]
struct Hints {
    orientation: Option<&'static str>,
    immersive: bool,
}

#[derive(Default)]
struct State {
    tasks: BTreeMap<i32, Toplevel>,
    /// window -> (task, title)
    windows: HashMap<WindowId, (Option<i32>, String)>,
    /// task -> orientation / immersive as last forwarded
    hints: HashMap<i32, Hints>,
    /// hints currently set at the shell, by app id
    sent: HashMap<String, (Option<&'static str>, bool)>,
    frozen: HashMap<DisplayId, i32>,
    /// task -> (PiP app id, what the shell was last told): the picture-in-picture windows (`pip_changed`)
    pip: HashMap<i32, (String, PipWindow)>,
    subscribers: Vec<Sender<ToplevelEvent>>,
}

pub struct WindowBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    labels: Arc<dyn AppLabels>,
    st: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `ActivityInfo.SCREEN_ORIENTATION_*` as the shell's `X-Rubisco-Orientation` value (`None` = no preference).
pub fn orientation_hint(android: i32) -> Option<&'static str> {
    match android {
        0 => Some("landscape"),            // LANDSCAPE
        1 | 7 | 9 | 12 => Some("portrait"), // PORTRAIT, SENSOR_PORTRAIT, REVERSE_PORTRAIT, USER_PORTRAIT
        6 | 11 => Some("landscape-sensor"), // SENSOR_LANDSCAPE, USER_LANDSCAPE
        8 => Some("landscape-270"),         // REVERSE_LANDSCAPE
        _ => None, // UNSPECIFIED -1, USER 2, BEHIND 3, SENSOR 4, NOSENSOR 5, FULL_SENSOR 10, FULL_USER 13, LOCKED 14
    }
}

impl WindowBridge {
    pub fn new(cfg: Arc<ShellConfig>, bus: WeakBus, labels: Arc<dyn AppLabels>) -> WindowBridge {
        WindowBridge { cfg, bus, labels, st: Mutex::new(State::default()) }
    }

    pub fn toplevels(&self) -> Vec<Toplevel> {
        lock(&self.st).tasks.values().cloned().collect()
    }

    pub fn toplevel(&self, task: i32) -> Option<Toplevel> {
        lock(&self.st).tasks.get(&task).cloned()
    }

    pub fn subscribe(&self) -> Receiver<ToplevelEvent> {
        let (tx, rx) = channel();
        lock(&self.st).subscribers.push(tx);
        rx
    }

    fn publish(st: &mut State, e: ToplevelEvent) {
        st.subscribers.retain(|s| s.send(e.clone()).is_ok());
    }

    // ---- display hints ---------------------------------------------------------------------------

    /// Sends the app's current hints if they differ from what the shell holds.
    fn push_hints(&self, task: i32) {
        let (app_id, want, send) = {
            let mut st = lock(&self.st);
            let Some(t) = st.tasks.get(&task) else { return };
            let app_id = t.app_id.clone();
            let h = st.hints.get(&task);
            let want = (h.and_then(|h| h.orientation), h.map(|h| h.immersive).unwrap_or(false));
            let have = st.sent.get(&app_id).copied().unwrap_or((None, false));
            if have == want {
                return;
            }
            if want == (None, false) {
                st.sent.remove(&app_id);
            } else {
                st.sent.insert(app_id.clone(), want);
            }
            (app_id, want, true)
        };
        if !send {
            return;
        }
        let Some(bus) = self.bus.upgrade() else { return };
        let msg = if want == (None, false) {
            Message::method_call(&self.cfg.shell_name, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_CLEAR_HINTS).with_body(vec![Value::s(app_id)])
        } else {
            let mut d = vec![("immersive", Value::Bool(want.1))];
            if let Some(o) = want.0 {
                d.push(("orientation", Value::s(o)));
            }
            Message::method_call(&self.cfg.shell_name, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_SET_HINTS).with_body(vec![Value::s(app_id), Value::dict_sv(d)])
        };
        // fire and forget: the shell may be down, and this runs on a binder thread
        let _ = bus.send_noreply(msg);
    }

    /// The task whose picture-in-picture window has this app id (`<prefix><package>.pip`, or the plain one of an app that has a PiP).
    pub fn pip_task_of(&self, app_id: &str) -> Option<i32> {
        let st = lock(&self.st);
        st.pip.iter().find(|(_, (id, _))| id == app_id).map(|(t, _)| *t).or_else(|| st.pip.iter().find(|(_, (id, _))| id.strip_suffix(PIP_SUFFIX) == Some(app_id)).map(|(t, _)| *t))
    }

    /// `SetWindowHints(<app id>.pip, {pip, aspect, always_on_top, x, y, w, h, ...})`: the contract of docs/core/rbshell.md "Picture-in-picture".
    pub fn pip_hints(app_id: &str, w: &PipWindow, shell: &str) -> Message {
        let action = |a: &rbshell_api::PipAction| {
            let png = a.icon.as_ref().and_then(|i| crate::util::png_rgba(i.width as u32, i.height as u32, &i.rgba)).unwrap_or_default();
            Value::Struct(vec![Value::u(a.index), Value::s(a.title.clone()), Value::s(a.description.clone()), Value::b(a.enabled), Value::b(a.show_icon), Value::bytes(&png)])
        };
        let actions = Value::Array(crate::dbus::Type::Struct(vec![crate::dbus::Type::U32, crate::dbus::Type::Str, crate::dbus::Type::Str, crate::dbus::Type::Bool, crate::dbus::Type::Bool, crate::dbus::Type::Array(Box::new(crate::dbus::Type::Byte))]), w.actions.iter().map(action).collect());
        let [x0, y0, x1, y1] = w.bounds;
        let mut d = vec![
            ("pip", Value::Bool(true)),
            ("always_on_top", Value::Bool(true)),
            ("aspect", Value::F64(w.aspect as f64)),
            ("x", Value::i(x0)),
            ("y", Value::i(y0)),
            ("w", Value::i(x1 - x0)),
            ("h", Value::i(y1 - y0)),
            ("stashed", Value::Bool(w.stashed)),
            ("detached", Value::Bool(w.detached)),
            ("actions", actions),
            ("custom_close", Value::Bool(w.close_action.is_some())),
        ];
        if let Some(t) = &w.title {
            d.push(("title", Value::s(t.clone())));
        }
        if let Some(t) = &w.subtitle {
            d.push(("subtitle", Value::s(t.clone())));
        }
        Message::method_call(shell, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_SET_HINTS).with_body(vec![Value::s(app_id), Value::dict_sv(d)])
    }

    /// The shell (re)appeared or we reconnected: say again what it should hold.
    pub fn resync(&self) {
        let pips: Vec<(String, PipWindow)> = lock(&self.st).pip.values().cloned().collect();
        if let Some(bus) = self.bus.upgrade() {
            for (id, w) in pips {
                let _ = bus.send_noreply(Self::pip_hints(&id, &w, &self.cfg.shell_name));
            }
        }
        let sent: Vec<(String, (Option<&'static str>, bool))> = lock(&self.st).sent.iter().map(|(k, v)| (k.clone(), *v)).collect();
        let Some(bus) = self.bus.upgrade() else { return };
        for (app_id, (o, imm)) in sent {
            let mut d = vec![("immersive", Value::Bool(imm))];
            if let Some(o) = o {
                d.push(("orientation", Value::s(o)));
            }
            let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_SET_HINTS).with_body(vec![Value::s(app_id), Value::dict_sv(d)]));
        }
    }

    fn task_of(&self, task: Option<rbwm::TaskId>, window: Option<WindowId>) -> Option<i32> {
        task.map(|t| t.0).or_else(|| window.and_then(|w| lock(&self.st).windows.get(&w).and_then(|x| x.0)))
    }
}

impl ShellTasks for WindowBridge {
    fn task_created(&self, task: i32, real_activity: Option<&ComponentName>, _affinity: Option<&str>, _resizeable: bool, _user_id: i32) {
        let package = real_activity.map(|c| c.package_name().to_string()).unwrap_or_default();
        let title = self.labels.label(&package).unwrap_or_else(|| package.clone());
        let t = Toplevel { task, app_id: self.cfg.app_id_of(&package), package, title };
        let mut st = lock(&self.st);
        st.tasks.insert(task, t.clone());
        Self::publish(&mut st, ToplevelEvent::Created(t));
    }

    fn task_removed(&self, task: i32) {
        self.pip_changed(task, None);
        let gone = {
            let mut st = lock(&self.st);
            let t = st.tasks.remove(&task);
            if t.is_some() {
                st.hints.remove(&task);
                Self::publish(&mut st, ToplevelEvent::Removed(task));
            }
            t
        };
        if let Some(t) = gone {
            // another task of the same app keeps the hints; otherwise let them go
            let still = lock(&self.st).tasks.values().any(|x| x.app_id == t.app_id);
            if !still {
                let had = lock(&self.st).sent.remove(&t.app_id).is_some();
                if had {
                    if let Some(bus) = self.bus.upgrade() {
                        let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_CLEAR_HINTS).with_body(vec![Value::s(t.app_id)]));
                    }
                }
            }
        }
    }

    fn task_to_front(&self, task: i32) {
        let mut st = lock(&self.st);
        if st.tasks.contains_key(&task) {
            Self::publish(&mut st, ToplevelEvent::Raised(task));
        }
    }

    fn task_to_back(&self, task: i32) {
        let mut st = lock(&self.st);
        if st.tasks.contains_key(&task) {
            Self::publish(&mut st, ToplevelEvent::Lowered(task));
        }
    }

    fn task_changed(&self, _task: i32) {}
    fn recents_changed(&self) {}

    /// The task's window is the picture-in-picture window (or stopped being): the shell is told by `SetWindowHints` on the
    /// window's own app id (`<prefix><package>.pip`, what `rbwayland` names its toplevel) so that it makes it small, always on top, and
    /// draws its controls; `ClearWindowHints` when it ends.
    fn pip_changed(&self, task: i32, pip: Option<&PipWindow>) {
        let Some(bus) = self.bus.upgrade() else {
            let mut st = lock(&self.st);
            match pip {
                Some(w) => {
                    let id = format!("{}{}", self.cfg.app_id_of(&w.package), PIP_SUFFIX);
                    st.pip.insert(task, (id, w.clone()));
                }
                None => {
                    st.pip.remove(&task);
                }
            }
            return;
        };
        match pip {
            Some(w) => {
                let id = format!("{}{}", self.cfg.app_id_of(&w.package), PIP_SUFFIX);
                lock(&self.st).pip.insert(task, (id.clone(), w.clone()));
                let _ = bus.send_noreply(Self::pip_hints(&id, w, &self.cfg.shell_name));
            }
            None => {
                let gone = lock(&self.st).pip.remove(&task);
                if let Some((id, _)) = gone {
                    let _ = bus.send_noreply(Message::method_call(&self.cfg.shell_name, DISPLAY_PATH, DISPLAY_IFACE, DISPLAY_CLEAR_HINTS).with_body(vec![Value::s(id)]));
                }
            }
        }
    }
}

/// Appended to the app id of the window of a picture-in-picture task (`rbwayland::PIP_APP_ID_SUFFIX`).
pub const PIP_SUFFIX: &str = ".pip";

impl ShellHost for WindowBridge {
    fn on_effect(&self, effect: &Effect) {
        match effect {
            Effect::WindowAdded { window, task, title, window_type, .. } => {
                let mut st = lock(&self.st);
                st.windows.insert(*window, (task.map(|t| t.0), title.clone()));
                // the main window's title is the toplevel's title once it has one; until then the app's label stays
                if let Some(t) = task.and_then(|t| st.tasks.get_mut(&t.0)) {
                    if !title.is_empty() && *window_type < rbwm::consts::wtype::FIRST_SUB_WINDOW && t.title != *title {
                        t.title = title.clone();
                        let t = t.clone();
                        Self::publish(&mut st, ToplevelEvent::Titled(t));
                    }
                }
            }
            Effect::WindowTitled { window, task, title } => {
                let mut st = lock(&self.st);
                st.windows.entry(*window).or_insert((task.map(|t| t.0), String::new())).1 = title.clone();
                if let Some(t) = task.and_then(|t| st.tasks.get_mut(&t.0)) {
                    if !title.is_empty() && t.title != *title {
                        t.title = title.clone();
                        let t = t.clone();
                        Self::publish(&mut st, ToplevelEvent::Titled(t));
                    }
                }
            }
            Effect::WindowRemoved { window, .. } => {
                lock(&self.st).windows.remove(window);
            }
            Effect::FocusChanged { gained_task: Some(t), .. } => {
                let mut st = lock(&self.st);
                if st.tasks.contains_key(&t.0) {
                    Self::publish(&mut st, ToplevelEvent::Focused(t.0));
                }
            }
            Effect::RequestOrientation { task, window, orientation } if self.cfg.forward_orientation => {
                if let Some(t) = self.task_of(*task, *window) {
                    lock(&self.st).hints.entry(t).or_default().orientation = orientation_hint(*orientation);
                    self.push_hints(t);
                }
            }
            Effect::SystemBarsRequest { window, task, requested_visible_types, .. } if self.cfg.forward_immersive => {
                if let Some(t) = self.task_of(*task, *window) {
                    let hidden = *requested_visible_types & (itype::STATUS_BARS | itype::NAVIGATION_BARS) == 0;
                    lock(&self.st).hints.entry(t).or_default().immersive = hidden;
                    self.push_hints(t);
                }
            }
            _ => {}
        }
    }

    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        lock(&self.st).frozen.insert(display, rotation);
    }
    fn thaw_rotation(&self, display: DisplayId) {
        lock(&self.st).frozen.remove(&display);
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        lock(&self.st).frozen.contains_key(&display)
    }
}
