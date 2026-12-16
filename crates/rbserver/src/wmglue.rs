//! Glue between the activity-task service, the window manager and the (here: automatic) shell.
//!
//! * [`WmGlue`] is `rbsvc-task`'s `WmHooks` (activity tokens, visibility) and `ShellTasks` (one task = one window) over
//!   `rbsvc-window`'s `WindowService`; it plays the part of the Rubisco shell for tasks: a task is a full-screen window
//!   on the default display.
//! * [`AutoShell`] is `rbsvc-window`'s `ShellHost`: it records and logs what the window manager tells the shell and
//!   answers the requests the shell must answer (system bar requests, rotation).
//! * [`Callers`] is the window manager's `CallerInfoSource` over the package and permission services.
//! * [`ImeEnv`] / [`ImeTokens`] connect the IME service to the window manager.

use std::sync::{Arc, Mutex, OnceLock};

use rbabi_intent::ComponentName;
use rbbinder::SpIBinder;
use rbsvc_window::deps::{CallerInfoSource, ShellHost};
use rbsvc_window::WindowService;
use rbtask::{ActivityToken, TaskId};
use rbwm::{AppTokenInfo, CallerInfo, DisplayId, Effect, Rect, TaskInfo, TokenId, WindowId};


use crate::permglue::PermGlue;
use crate::pmglue::Pkgs;

pub const DEFAULT_DISPLAY: DisplayId = 0;

pub struct WmGlue {
    pub window: OnceLock<WindowService>,
    pub pkgs: Arc<Pkgs>,
    /// The display's size in pixels (natural orientation), for the task bounds.
    pub display: (i32, i32),
    pub log: bool,
    /// (token id -> activity) for the focus bookkeeping.
    tokens: Mutex<Vec<(TokenId, ActivityToken, TaskId)>>,
    /// the Rubisco compositor's window directory (`--wayland`)
    pub wayland: OnceLock<Arc<crate::waylandglue::WaylandLink>>,
    /// the activity-task service (set once it exists): window events that concern an activity go back to it
    pub task: OnceLock<rbsvc_task::TaskService>,
}

impl WmGlue {
    pub fn new(pkgs: Arc<Pkgs>, display: (i32, i32), log: bool) -> Arc<WmGlue> {
        Arc::new(WmGlue { window: OnceLock::new(), pkgs, display, log, tokens: Mutex::new(vec![]), wayland: OnceLock::new(), task: OnceLock::new() })
    }

    fn wm(&self) -> Option<&WindowService> {
        self.window.get()
    }

    fn say(&self, m: String) {
        if self.log {
            eprintln!("rbserver: wm: {m}");
        }
    }
}

fn tid(b: &SpIBinder) -> TokenId {
    TokenId(rbsvc_window::binder_id::binder_id(b))
}

impl rbsvc_window::deps::ActivityHost for WmGlue {
    /// The activity's window drew: there are no app transitions, so its enter animation is over (`Activity.onEnterAnimationComplete`;
    /// the permission controller's dialog ignores touches before it).
    fn activity_drawn(&self, token: TokenId) {
        let Some(task) = self.task.get() else { return };
        let activity = self.tokens.lock().unwrap().iter().find(|(t, _, _)| *t == token).map(|(_, a, _)| *a);
        if let Some(a) = activity {
            self.say(format!("enter animation complete for {a:?}"));
            task.enter_animation_complete(a);
        }
    }
}

impl rbsvc_task::WmHooks for WmGlue {
    fn activity_added(&self, token: &SpIBinder, id: ActivityToken, task: TaskId, component: &ComponentName) {
        let Some(wm) = self.wm() else { return };
        let pkg = component.package_name().to_string();
        let uid = self.pkgs.pm.with_pm(|pm| pm.get_package_uid(rbpm::Caller::system(), &pkg, 0, 0));
        let t = tid(token);
        let r = wm.with_wm(|wm| wm.add_app_token(t, AppTokenInfo::new(task, &pkg, uid)));
        self.tokens.lock().unwrap().push((t, id, task));
        self.say(format!("add_app_token {component:?} task={} token={:#x} -> {r:?}", task, t.0));
    }

    fn activity_removed(&self, token: &SpIBinder, _id: ActivityToken, task: TaskId) {
        let Some(wm) = self.wm() else { return };
        let t = tid(token);
        wm.with_wm(|wm| wm.remove_app_token(t));
        self.tokens.lock().unwrap().retain(|(x, _, _)| *x != t);
        self.say(format!("remove_app_token task={}", task));
    }

    fn activity_moved(&self, _token: &SpIBinder, _id: ActivityToken, from: TaskId, to: TaskId) {
        // rbwm has no reparenting call (UNVERIFIED: tasks never merge in the one-window-per-task model of this bring-up)
        self.say(format!("activity_moved {from} -> {to} ignored"));
    }

    fn window_visibility(&self, token: &SpIBinder, id: ActivityToken, visible: bool) {
        let Some(wm) = self.wm() else { return };
        let t = tid(token);
        let task = self.tokens.lock().unwrap().iter().find(|(x, _, _)| *x == t).map(|(_, _, task)| *task);
        wm.with_wm(|wm| {
            wm.set_app_visibility(t, visible);
            if visible {
                wm.set_focused_app(DEFAULT_DISPLAY, Some(t));
            }
        });
        self.say(format!("set_app_visibility token={:#x} activity={} visible={visible} focused_app={}", t.0, id.0, visible));
        let _ = task;
    }
}

impl rbsvc_task::ShellTasks for WmGlue {
    fn task_created(&self, task: TaskId, real_activity: Option<&ComponentName>, _affinity: Option<&str>, _resizeable: bool, _user: i32) {
        let Some(wm) = self.wm() else { return };
        let (w, h) = self.display;
        let r = wm.with_wm(|wm| wm.set_task(TaskInfo::fullscreen(task, DEFAULT_DISPLAY, Rect { left: 0, top: 0, right: w, bottom: h })));
        self.say(format!("set_task {} {:?} -> {r:?}", task, real_activity));
    }
    fn task_removed(&self, task: TaskId) {
        if let Some(wm) = self.wm() {
            wm.with_wm(|wm| wm.remove_task(rbwm::TaskId(task)));
        }
        if let Some(wl) = self.wayland.get() {
            wl.task_removed(task);
        }
        self.say(format!("remove_task {}", task));
    }
    fn task_to_front(&self, task: TaskId) {
        if let Some(wm) = self.wm() {
            let r = wm.with_wm(|wm| wm.focus_task(rbwm::TaskId(task)));
            self.say(format!("focus_task {} -> {r:?}", task));
        }
    }
    fn task_to_back(&self, task: TaskId) {
        self.say(format!("task_to_back {}", task));
    }
    fn task_changed(&self, _task: TaskId) {}
    fn recents_changed(&self) {}
}

/// `ShellHost`: logs what the window manager tells the shell; the system-bar and rotation requests are answered with the
/// "no bars, portrait" policy of a full-screen task window.
pub struct AutoShell {
    pub log: bool,
    /// the Rubisco compositor's window directory (`--wayland`)
    pub wayland: OnceLock<Arc<crate::waylandglue::WaylandLink>>,
    pub frozen: Mutex<std::collections::HashMap<DisplayId, i32>>,
    pub events: Mutex<Vec<String>>,
}

impl AutoShell {
    pub fn new(log: bool) -> Arc<AutoShell> {
        Arc::new(AutoShell { log, wayland: OnceLock::new(), frozen: Mutex::new(Default::default()), events: Mutex::new(vec![]) })
    }
}

impl ShellHost for AutoShell {
    fn on_effect(&self, effect: &Effect) {
        let s = format!("{effect:?}");
        let s = if s.len() > 200 { format!("{}...", &s[..200]) } else { s };
        if self.log {
            eprintln!("rbserver: shell: {s}");
        }
        self.events.lock().unwrap().push(s);
        if let Some(wl) = self.wayland.get() {
            match effect {
                Effect::WindowAdded { task: Some(t), title, package, .. } => wl.window_added(t.0, package, title),
                Effect::WindowTitled { task: Some(t), title, .. } => wl.window_titled(t.0, title),
                _ => {}
            }
        }
    }
    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        self.frozen.lock().unwrap().insert(display, rotation);
    }
    fn thaw_rotation(&self, display: DisplayId) {
        self.frozen.lock().unwrap().remove(&display);
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        self.frozen.lock().unwrap().contains_key(&display)
    }
}

/// The window manager's view of who is calling (`Session.mCanAddInternalSystemWindow` & co).
pub struct Callers {
    pub perms: Arc<PermGlue>,
    pub pkgs: Arc<Pkgs>,
}

impl CallerInfoSource for Callers {
    fn caller_info(&self, uid: u32, pid: i32) -> CallerInfo {
        let pkg = self
            .pkgs
            .pm
            .with_pm(|pm| pm.get_packages_for_uid(rbpm::Caller::system(), uid as i32))
            .and_then(|v| v.into_iter().next())
            .unwrap_or_else(|| if uid == 1000 { "android".into() } else if uid == 2000 { "com.android.shell".into() } else { format!("uid:{uid}") });
        if uid == 0 || uid == 1000 {
            return CallerInfo::privileged(uid as i32, pid, &pkg);
        }
        let mut c = CallerInfo::app(uid as i32, pid, &pkg);
        let has = |p: &str| self.perms.perm.read_rbperm(|rb| rb.perms.check_uid_permission(uid as i32, p)) == 0;
        c.can_add_internal_system_window = has("android.permission.INTERNAL_SYSTEM_WINDOW");
        c.has_status_bar_permission = has("android.permission.STATUS_BAR_SERVICE");
        c.can_draw_overlays = has("android.permission.SYSTEM_APPLICATION_OVERLAY");
        c
    }

    fn has_permission(&self, permission: &str, uid: u32, _pid: i32) -> bool {
        uid == 0 || uid == 1000 || self.perms.perm.read_rbperm(|rb| rb.perms.check_uid_permission(uid as i32, permission)) == 0
    }
}

/// rbwm's answers to the IME service's questions.
pub struct ImeEnv {
    pub window: Arc<OnceLock<WindowService>>,
    pub pkgs: Arc<Pkgs>,
}

impl rbsvc_ime::WmEnv for ImeEnv {
    fn has_input_method_client_focus(&self, window: rbime::WindowToken, uid: i32, pid: i32, display: DisplayId) -> rbime::ImeClientFocus {
        match self.window.get() {
            Some(w) => rbsvc_ime::rbwm_glue::focus_from_rbwm(w.read_wm(|wm| wm.has_input_method_client_focus(WindowId(window.0), uid, pid, display))),
            None => rbime::ImeClientFocus::HasImeFocus,
        }
    }
    fn should_restore_ime_visibility(&self, window: rbime::WindowToken) -> bool {
        self.window.get().is_some_and(|w| w.read_wm(|wm| wm.should_restore_ime_visibility(WindowId(window.0))))
    }
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool {
        self.pkgs.pm.with_pm(|pm| pm.get_packages_for_uid(rbpm::Caller::system(), uid)).is_some_and(|v| v.iter().any(|p| p == package))
    }
    fn top_focused_display(&self) -> DisplayId {
        self.window.get().map(|w| w.read_wm(|wm| wm.top_focused_display())).unwrap_or(0)
    }
}

/// `IWindow` binder -> the id rbwm uses (`WindowId.0`), as `rbsvc-window` computes it.
pub struct ImeTokens;

impl rbsvc_ime::WindowTokens for ImeTokens {
    fn window_token(&self, binder: &SpIBinder) -> rbime::WindowToken {
        rbime::WindowToken(rbsvc_window::binder_id::binder_id(binder))
    }
    fn forget(&self, _window: rbime::WindowToken) {}
}
