//! The seams of the service: everything the binder face needs from, or hands to, the rest of Rubisco.
//!
//! * [`ShellKeyboard`]: the Rubisco shell's on-screen keyboard (a different process; see `shell_bridge` for the
//!   binder protocol that carries it).
//! * [`WmBridge`] (calls into the window manager, rbwm's side) and [`WmEnv`] (the synchronous questions the
//!   core asks it). The other direction (rbwm calling the IME) is [`crate::ImeSvc`]'s `ime_requested_changed` /
//!   `window_focus_lost` / `window_removed`, wired to `rbwm::ImeBridge` by [`crate::rbwm_glue`].
//! * [`Scheduler`]: a clock and a way to run something later (request time-outs).
//! * [`WindowTokens`]: how an app window's `IBinder` becomes the id rbwm uses.
//! * [`PermissionChecker`]: rbperm's `checkPermission`.

use std::collections::BinaryHeap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbbinder::SpIBinder;
use rbime::*;

// ===========================================================================================
// ShellKeyboard
// ===========================================================================================

pub use rbshell_api::keyboard::{ShellKeyboard, StartInput};

// ===========================================================================================
// Window manager
// ===========================================================================================

/// What the IME service asks of the window manager (`Effect::SetImeInsets`, `UpdateImeTargetWindow`, ...).
/// rbwm's `WindowManager::set_ime_insets(display, height, visible)` is the implementation of the first.
#[allow(unused_variables)]
pub trait WmBridge: Send + Sync {
    /// The keyboard window changed: the display's IME inset is `height` px (`visible` = on screen).
    fn set_ime_insets(&self, display: DisplayId, height: i32, visible: bool);
    /// `WindowManagerInternal.updateImeTargetWindow`.
    fn update_ime_target_window(&self, window: WindowToken) {}
    /// `WindowManagerInternal.onToggleImeRequested`.
    fn ime_toggle_requested(&self, show: bool, focused_window: Option<WindowToken>, request_window: Option<WindowToken>, display: DisplayId) {}
    /// The `TYPE_INPUT_METHOD` window token of the binding.
    fn add_ime_window_token(&self, token: ImeToken, display: DisplayId) {}
    fn remove_ime_window_token(&self, token: ImeToken, display: DisplayId) {}
    /// `WindowManagerInternal.setDismissImeOnBackKeyPressed`.
    fn set_dismiss_ime_on_back_key_pressed(&self, dismiss: bool) {}
}

/// The synchronous questions the core asks (`rbime::ImeEnv` minus the clock, which is the [`Scheduler`]).
pub trait WmEnv: Send + Sync {
    /// `WindowManagerInternal.hasInputMethodClientFocus`.
    fn has_input_method_client_focus(&self, window: WindowToken, uid: i32, pid: i32, display: DisplayId) -> ImeClientFocus;
    /// `WindowManagerInternal.shouldRestoreImeVisibility`.
    fn should_restore_ime_visibility(&self, _window: WindowToken) -> bool {
        false
    }
    /// `PackageManagerInternal.isSameApp`: does `uid` own `package`? (rbpm)
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool;
    fn display_ime_policy(&self, _display: DisplayId) -> DisplayImePolicy {
        DisplayImePolicy::Local
    }
    fn top_focused_display(&self) -> DisplayId {
        DEFAULT_DISPLAY
    }
    fn is_user_running(&self, user: UserId) -> bool {
        user == USER_SYSTEM
    }
    fn user_exists(&self, user: UserId) -> bool {
        user == USER_SYSTEM
    }
}

/// A `WmEnv` for a system without window manager (tests, headless): every window has IME focus, a package belongs
/// to the uid given by `package_uid(package)` (default: always true).
#[derive(Default)]
pub struct PermissiveEnv;

impl WmEnv for PermissiveEnv {
    fn has_input_method_client_focus(&self, _w: WindowToken, _uid: i32, _pid: i32, _d: DisplayId) -> ImeClientFocus {
        ImeClientFocus::HasImeFocus
    }
    fn package_belongs_to_uid(&self, _package: &str, _uid: i32) -> bool {
        true
    }
}

// ===========================================================================================
// Scheduler
// ===========================================================================================

/// A clock and a one-shot timer. The service calls `schedule` when an editor request is outstanding and runs
/// `tick()` (fail requests older than 2 s) from the task.
pub trait Scheduler: Send + Sync {
    /// `SystemClock.uptimeMillis()`.
    fn now_ms(&self) -> u64;
    /// Runs `task` once, `delay_ms` from now, on any thread.
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send>);
}

/// Real time: a monotonic clock and one short-lived timer thread per scheduled task.
pub struct ThreadScheduler {
    start: Instant,
}

impl ThreadScheduler {
    pub fn new() -> Arc<Self> {
        Arc::new(ThreadScheduler { start: Instant::now() })
    }
}

impl Scheduler for ThreadScheduler {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send>) {
        std::thread::Builder::new()
            .name("rbime-timer".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(delay_ms));
                task();
            })
            .expect("spawn timer thread");
    }
}

/// A scheduler whose time only moves when told to (tests).
#[derive(Default)]
pub struct ManualScheduler {
    inner: Mutex<ManualInner>,
}

#[derive(Default)]
struct ManualInner {
    now: u64,
    seq: u64,
    tasks: BinaryHeap<std::cmp::Reverse<(u64, u64, usize)>>,
    slots: Vec<Option<Box<dyn FnOnce() + Send>>>,
}

impl ManualScheduler {
    pub fn new() -> Arc<Self> {
        Arc::new(ManualScheduler::default())
    }
    pub fn set_now(&self, ms: u64) {
        self.inner.lock().unwrap().now = ms;
    }
    /// Moves time forward and runs every task that became due, in order (a task may schedule more).
    pub fn advance(&self, ms: u64) {
        use std::cmp::Reverse;
        let target = self.inner.lock().unwrap().now + ms;
        loop {
            let task = {
                let mut g = self.inner.lock().unwrap();
                let due = matches!(g.tasks.peek(), Some(Reverse((at, _, _))) if *at <= target);
                if !due {
                    g.now = target;
                    break;
                }
                let Reverse((at, _, slot)) = g.tasks.pop().unwrap();
                g.now = g.now.max(at);
                g.slots[slot].take()
            };
            if let Some(t) = task {
                t();
            }
        }
    }
    /// Number of tasks waiting.
    pub fn pending(&self) -> usize {
        self.inner.lock().unwrap().slots.iter().filter(|s| s.is_some()).count()
    }
}

impl Scheduler for ManualScheduler {
    fn now_ms(&self) -> u64 {
        self.inner.lock().unwrap().now
    }
    fn schedule(&self, delay_ms: u64, task: Box<dyn FnOnce() + Send>) {
        let mut g = self.inner.lock().unwrap();
        let at = g.now + delay_ms;
        g.seq += 1;
        let seq = g.seq;
        g.slots.push(Some(task));
        let slot = g.slots.len() - 1;
        g.tasks.push(std::cmp::Reverse((at, seq, slot)));
    }
}

// ===========================================================================================
// Window ids and permissions
// ===========================================================================================

/// Maps the `IBinder windowToken` an app passes (its `IWindow`) to the id rbwm uses (`WindowId.0`). The
/// integrator implements it with rbsvc-window's own table; [`crate::ids::DefaultWindowTokens`] numbers binders.
pub trait WindowTokens: Send + Sync {
    fn window_token(&self, binder: &SpIBinder) -> WindowToken;
    /// A window is gone (its id can be forgotten).
    fn forget(&self, _window: WindowToken) {}
}

/// `Context.checkPermission(permission, pid, uid)` (rbperm).
pub trait PermissionChecker: Send + Sync {
    fn check(&self, permission: &str, pid: i32, uid: i32) -> bool;
}

/// root, system and shell hold every permission, apps none.
pub struct SystemOnly;

impl PermissionChecker for SystemOnly {
    fn check(&self, _permission: &str, _pid: i32, uid: i32) -> bool {
        matches!(uid, 0 | 1000 | 2000)
    }
}

/// Everything is granted (tests).
pub struct AllowAll;

impl PermissionChecker for AllowAll {
    fn check(&self, _permission: &str, _pid: i32, _uid: i32) -> bool {
        true
    }
}
