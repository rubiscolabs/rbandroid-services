//! `rbsvc-window`: the binder face of the window manager.
//!
//! Takes the functional core `rbwm` (`WindowManager` + `DisplayManager`, effects returned) and
//! serves it as the two services real Android apps talk to:
//!
//! * `window` = `android.view.IWindowManager` (+ the per-process `IWindowSession` it hands out,
//!   and the `IWindow` callbacks it sends),
//! * `display` = `android.hardware.display.IDisplayManager` (+ `IDisplayManagerCallback`).
//!
//! Entry point: [`install`] registers both with the service manager and returns [`Handles`];
//! the shell, the input stack, SurfaceFlinger and the IME plug in through the small traits of
//! [`deps`] ([`ShellHost`], [`InputHost`], [`SurfaceProvider`], [`CallerInfoSource`], rbwm's
//! `ImeBridge`), with recording fakes in [`fakes`]. The task manager and the shell drive rbwm
//! through [`WindowService::with_wm`] (state changes whose effects are executed like those of
//! any binder call).
//!
//! Design, threading and the table of answered methods: `docs/svc/window.md`.

pub mod binder_id;
pub mod convert;
mod core;
pub mod deps;
mod display_service;
pub mod fakes;
mod install;
pub mod intercept;
mod session;
mod wm_service;

use std::sync::Arc;

use rbbinder::{SpIBinder, Status};
use rbifaces::r#gen::android::window::i_on_back_invoked_callback::{IOnBackInvokedCallback, OnBackInvokedCallbackProxy};
use rbwm::{DisplayId, SessionId, WindowId, WindowManager};

pub use crate::core::BackCallbackInfo;
pub use crate::deps::{
    CallerInfoSource, Deps, EmbeddedInputEvent, InputChannelKey, InputChannelRegistration, InputHost, LayerSpec, LeashSpec,
    ShellHost, SharedImeBridge, SurfaceProvider,
};
pub use crate::display_service::WIDE_GAMUT_COLOR_SPACE_ID;
pub use crate::install::{install, install_with_process_state, Handles, SERVICE_DISPLAY, SERVICE_WINDOW};

use crate::core::{lock, Core};

/// Told when an app answers a `DragEvent.ACTION_DROP` (`IWindowSession.reportDropResult(window, consumed)`): the `IWindow` binder and the result.
pub static DROP_RESULT_HOOK: std::sync::OnceLock<std::sync::Arc<dyn Fn(&SpIBinder, bool) + Send + Sync>> = std::sync::OnceLock::new();

/// The running window services. Cheap to clone (a shared handle).
#[derive(Clone)]
pub struct WindowService {
    core: Arc<Core>,
    window: SpIBinder,
    display: SpIBinder,
}

impl WindowService {
    /// Builds the services (nothing is registered anywhere: see [`install`]).
    pub fn new(deps: Deps) -> WindowService {
        let core = Core::new(deps);
        let window = wm_service::new_window_manager_binder(core.clone());
        let display = display_service::new_display_manager_binder(core.clone());
        WindowService { core, window, display }
    }

    /// The `window` service object (`android.view.IWindowManager`).
    pub fn window_manager_binder(&self) -> SpIBinder {
        self.window.clone()
    }

    /// The `display` service object (`android.hardware.display.IDisplayManager`).
    pub fn display_manager_binder(&self) -> SpIBinder {
        self.display.clone()
    }

    /// Runs `f` on the window manager under its lock, then executes the effects it produced
    /// (surface changes, `IWindow` callbacks, shell notifications) after releasing it. This is
    /// how the task manager (`add_app_token`, `set_app_visibility`...) and the shell (`set_task`,
    /// `set_system_bar`, `set_display_rotation`...) drive rbwm.
    pub fn with_wm<R>(&self, f: impl FnOnce(&mut WindowManager) -> R) -> R {
        let r = self.core.mutate(f);
        self.core.flush();
        r
    }

    /// Reads rbwm state (no effects).
    pub fn read_wm<R>(&self, f: impl FnOnce(&WindowManager) -> R) -> R {
        self.core.read(f)
    }

    /// rbime's `Effect::SetImeInsets { display, height, visible }`.
    pub fn set_ime_insets(&self, display: DisplayId, height: i32, visible: bool) {
        self.with_wm(|wm| wm.set_ime_insets(display, height, visible));
    }

    /// `H.WINDOW_HIDE_TIMEOUT` of a toast (when [`Deps::auto_toast_timeout`] is off).
    pub fn toast_timeout(&self, window: WindowId) {
        self.with_wm(|wm| wm.toast_timeout(window));
    }

    /// `APP_TRANSITION_TIMEOUT` of a replaced activity's windows (when [`Deps::auto_toast_timeout`] is off).
    pub fn closing_timeout(&self, token: rbwm::TokenId) {
        self.with_wm(|wm| wm.closing_timeout(token));
    }

    /// The safety timeout of a starting window (when [`Deps::auto_toast_timeout`] is off).
    pub fn starting_window_timeout(&self, token: rbwm::TokenId) {
        self.with_wm(|wm| wm.starting_window_timeout(token));
    }

    /// The predictive-back callback a window registered (`setOnBackInvokedCallbackInfo`).
    pub fn back_callback(&self, window: WindowId) -> Option<BackCallbackInfo> {
        lock(&self.core.reg).windows.get(&window).and_then(|w| w.back.clone())
    }

    /// Delivers a Back gesture to the window's registered `IOnBackInvokedCallback`
    /// (`onBackInvoked`, oneway). Returns whether the app had one: when it did not, the shell
    /// sends `KEYCODE_BACK` through the input channel instead.
    pub fn dispatch_back(&self, window: WindowId) -> bool {
        let Some(info) = self.back_callback(window) else { return false };
        !matches!(OnBackInvokedCallbackProxy::new(info.callback).on_back_invoked(), Err(Status::Transport(rbbinder::status::DEAD_OBJECT)))
    }

    /// The `IWindow` binder of a live window.
    pub fn window_binder(&self, window: WindowId) -> Option<SpIBinder> {
        lock(&self.core.reg).windows.get(&window).map(|w| w.binder.clone())
    }

    /// What an input channel's connection token belongs to (`InputChannel.getToken()` on the
    /// server end is the same binder).
    pub fn owner_of_input_token(&self, token: &SpIBinder) -> Option<InputChannelKey> {
        lock(&self.core.reg).input_tokens.get(&binder_id::binder_id(token)).copied()
    }

    /// Sends `IWindow.closeSystemDialogs(reason)` to every window.
    pub fn close_system_dialogs(&self, reason: &str) {
        self.core.close_system_dialogs(reason);
    }

    /// The animator duration scale (`Settings.Global.ANIMATOR_DURATION_SCALE`): apps read it with
    /// `getCurrentAnimatorScale()` and are told of changes through their session callback.
    pub fn set_animator_scale(&self, scale: f32) {
        self.core.set_animation_scale(2, scale);
    }

    pub fn animator_scale(&self) -> f32 {
        lock(&self.core.reg).animation_scales[2]
    }

    /// Open sessions (one per client process).
    pub fn session_ids(&self) -> Vec<SessionId> {
        let mut v: Vec<SessionId> = lock(&self.core.reg).sessions.keys().copied().collect();
        v.sort();
        v
    }

    /// Windows the binder layer tracks (those with a live `IWindow`).
    pub fn tracked_window_count(&self) -> usize {
        lock(&self.core.reg).windows.len()
    }

    /// Tears a session down as if its process had died (`Session.binderDied`).
    pub fn kill_session(&self, session: SessionId) {
        self.core.session_died(session);
    }
}
