//! Wiring to rbwm (`crates/rbwm/src/wm/ime_bridge.rs`), both ways, without rbsvc-ime owning the window manager.
//!
//! * rbwm -> IME: [`RbwmImeBridge`] implements `rbwm::ImeBridge` over an [`ImeSvc`]
//!   (`WindowManager::dispatch_ime_calls(&mut RbwmImeBridge(svc))`, called after the WM lock is released).
//!   `WindowId.0` is the `WindowToken` (the integrator makes its [`WindowTokens`](crate::WindowTokens) return
//!   the same number for the app's `IWindow` binder).
//! * IME -> rbwm: [`FnWmBridge`] turns a closure into the `set_ime_insets` half of [`WmBridge`]
//!   (`|d, h, v| wm.lock().set_ime_insets(d, h, v)` followed by the WM's own effect flush);
//!   [`focus_from_rbwm`] converts the answer of `WindowManager::has_input_method_client_focus` for a [`WmEnv`].

use std::sync::{Arc, OnceLock, Weak};

use rbime::{DisplayId, ImeClientFocus, WindowToken};
use rbwm::{ImeBridge, ImeClientFocusResult, WindowId};

use crate::{ImeSvc, WmBridge};

/// `rbwm::ImeBridge` over the service.
pub struct RbwmImeBridge(pub Arc<ImeSvc>);

impl ImeBridge for RbwmImeBridge {
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool {
        self.0.ime_requested_changed(window.map(|w| WindowToken(w.0)), visible, tracker)
    }
    fn window_focus_lost(&mut self, window: WindowId) {
        self.0.window_focus_lost(WindowToken(window.0));
    }
    fn window_removed(&mut self, window: WindowId) {
        self.0.window_removed(WindowToken(window.0));
    }
}

/// `ImeClientFocusResult` (rbwm) -> `ImeClientFocus` (rbime).
pub fn focus_from_rbwm(r: ImeClientFocusResult) -> ImeClientFocus {
    match r {
        ImeClientFocusResult::HasImeFocus => ImeClientFocus::HasImeFocus,
        ImeClientFocusResult::NotImeTargetWindow => ImeClientFocus::NotImeTargetWindow,
        ImeClientFocusResult::DisplayIdMismatch => ImeClientFocus::DisplayIdMismatch,
        ImeClientFocusResult::InvalidDisplayId => ImeClientFocus::InvalidDisplayId,
    }
}

/// A [`WmBridge`] whose `set_ime_insets` is a closure (the other calls are ignored, as rbwm has no use for them).
pub struct FnWmBridge<F: Fn(DisplayId, i32, bool) + Send + Sync>(pub F);

impl<F: Fn(DisplayId, i32, bool) + Send + Sync> WmBridge for FnWmBridge<F> {
    fn set_ime_insets(&self, display: DisplayId, height: i32, visible: bool) {
        (self.0)(display, height, visible)
    }
}

/// The window service is installed before the input method service exists: this `ImeBridge` is handed to the window service
/// first (`SharedImeBridge`) and told which [`ImeSvc`] it forwards to once that exists ([`LateImeBridge::attach`]). Calls made
/// before that are dropped, as they were with no bridge.
#[derive(Default)]
pub struct LateImeBridge {
    svc: OnceLock<Weak<ImeSvc>>,
}

impl LateImeBridge {
    pub fn new() -> LateImeBridge {
        LateImeBridge::default()
    }

    pub fn attach(&self, svc: &Arc<ImeSvc>) {
        let _ = self.svc.set(Arc::downgrade(svc));
    }

    fn svc(&self) -> Option<Arc<ImeSvc>> {
        self.svc.get().and_then(Weak::upgrade)
    }
}

impl ImeBridge for LateImeBridge {
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool {
        self.svc().is_some_and(|s| s.ime_requested_changed(window.map(|w| WindowToken(w.0)), visible, tracker))
    }
    fn window_focus_lost(&mut self, window: WindowId) {
        if let Some(s) = self.svc() {
            s.window_focus_lost(WindowToken(window.0));
        }
    }
    fn window_removed(&mut self, window: WindowId) {
        if let Some(s) = self.svc() {
            s.window_removed(WindowToken(window.0));
        }
    }
}
