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

    /// `ActivityRecord.showStartingWindow`: a splash screen until the activity's first window has drawn. Its look comes from the activity's theme
    /// (slow: it opens the APK), so a worker does it; rbwm then announces it (`StartingWindowAdded`) and the compositor window is created
    /// with it as its first picture. An activity that drew before the worker was done (a warm start) needs none (`add_starting_window` says so).
    fn starting_window(&self, token: &SpIBinder, _id: ActivityToken, task: TaskId, component: &ComponentName, new_task: bool, process_running: bool) {
        let (Some(wm), Some(wl)) = (self.window.get().cloned(), self.wayland.get().cloned()) else { return };
        let t = tid(token);
        let (pkg, class) = (component.package_name().to_string(), component.class_name().to_string());
        self.say(format!("starting window wanted: {component:?} task={task} new_task={new_task} process_running={process_running}"));
        std::thread::spawn(move || {
            if !wl.starting_wanted(task, &pkg, &class) {
                return;
            }
            let t0 = std::time::Instant::now();
            let added = wm.with_wm(|wm| wm.add_starting_window(t));
            wl.say(format!("task {task}: add_starting_window -> {added:?} in {} ms (the window manager's lock and effect queue included)", t0.elapsed().as_millis()));
            if !matches!(added, Ok(true)) {
                wl.starting_removed(task, false);
            }
        });
    }

    fn activity_removed(&self, token: &SpIBinder, _id: ActivityToken, task: TaskId) {
        let Some(wm) = self.wm() else { return };
        let t = tid(token);
        wm.with_wm(|wm| wm.remove_app_token(t));
        self.tokens.lock().unwrap().retain(|(x, _, _)| *x != t);
        self.say(format!("remove_app_token task={}", task));
    }

    fn activity_moved(&self, token: &SpIBinder, _id: ActivityToken, from: TaskId, to: TaskId) {
        // the activity that enters picture-in-picture leaves its task for the pinned one (`ActivityRecord.reparent`)
        let Some(wm) = self.wm() else { return };
        let t = tid(token);
        let r = wm.with_wm(|wm| wm.reparent_app_token(t, rbwm::TaskId(to)));
        for e in self.tokens.lock().unwrap().iter_mut().filter(|(x, _, _)| *x == t) {
            e.2 = to;
        }
        self.say(format!("activity_moved {from} -> {to}: reparent_app_token -> {r:?}"));
    }

    fn window_visibility(&self, token: &SpIBinder, id: ActivityToken, visible: bool) {
        let Some(wm) = self.wm() else { return };
        let t = tid(token);
        let task = self.tokens.lock().unwrap().iter().find(|(x, _, _)| *x == t).map(|(_, _, task)| *task);
        // the picture-in-picture activity is visible but never the focused app (it is not focusable)
        let pinned = self.task.get().is_some_and(|ts| ts.with_core(|c| c.activity_in_pip(id)));
        wm.with_wm(|wm| {
            wm.set_app_visibility(t, visible);
            if visible && !pinned {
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
        // held sideways (a phone): the task starts with the turned display, not the panel's natural size
        let (w, h) = wm.with_wm(|wm| wm.display_info(0)).filter(|i| i.rotation % 2 == 1).map(|i| (i.logical_width, i.logical_height)).unwrap_or((w, h));
        let r = wm.with_wm(|wm| wm.set_task(TaskInfo::fullscreen(task, DEFAULT_DISPLAY, Rect { left: 0, top: 0, right: w, bottom: h })));
        self.say(format!("set_task {} {:?} -> {r:?}", task, real_activity));
        if let (Some(wl), Some(c)) = (self.wayland.get(), real_activity) {
            wl.task_created(task, c.package_name());
        }
    }
    fn task_label_changed(&self, task: TaskId, _label: Option<&str>) {
        if let Some(wl) = self.wayland.get() {
            wl.task_label_changed(task);
        }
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
    fn pip_changed(&self, task: TaskId, pip: Option<&rbsvc_task::PipWindow>) {
        use rbwm::consts::wmode;
        if let Some(wm) = self.wm() {
            // leaving PiP a desktop task goes back to ITS window's size, not to the display's
            let (dw, dh) = self.wayland.get().and_then(|wl| wl.task_bounds(task)).unwrap_or(self.display);
            let info = match pip {
                // the pinned task: a floating, always-on-top window at the bounds the PiP policy chose (the real screen on the phone,
                // a parked rectangle for a desktop window), never focused
                Some(p) => {
                    let mut t = TaskInfo::freeform(task, DEFAULT_DISPLAY, Rect { left: p.bounds[0], top: p.bounds[1], right: p.bounds[2], bottom: p.bounds[3] });
                    t.windowing_mode = wmode::WINDOWING_MODE_PINNED;
                    t.always_on_top = true;
                    t
                }
                None => TaskInfo::fullscreen(task, DEFAULT_DISPLAY, Rect { left: 0, top: 0, right: dw, bottom: dh }),
            };
            let r = wm.with_wm(|wm| wm.set_task(info));
            self.say(format!("pip_changed {task} {} -> {r:?}", pip.is_some()));
        }
        if let Some(wl) = self.wayland.get() {
            wl.pip_changed(task, pip);
        }
    }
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
                Effect::StartingWindowAdded { task, .. } => wl.starting_added(task.0),
                Effect::StartingWindowRemoved { task, reason, .. } => wl.starting_removed(task.0, *reason == rbwm::StartingRemoval::Drawn),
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
        let held = |u: i32| self.perms.perm.read_rbperm(|rb| rb.perms.check_uid_permission(u, permission)) == 0;
        // an instrumented process also has what the instrumentation's source (the shell) has (WindowManagerService.hasTouchModePermission)
        uid == 0 || uid == 1000 || held(uid as i32) || rbperm::manager::shell_delegate::instrumentation_source(uid as i32).is_some_and(held)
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
