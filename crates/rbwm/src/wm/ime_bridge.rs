//! The seam between the window manager and the input-method service (`rbime`).
//!
//! On Android 16 there is no server-side `showSoftInput`: apps only change their window's
//! `requestedVisibleTypes`, and the window manager tells the IME manager service
//! (`InputMethodManagerInternal.onImeRequestedChanged`). This module queues those calls
//! ([`ImeCall`]) and hands them to an [`ImeBridge`]; it also answers the synchronous queries
//! rbime's `ImeEnv` needs and applies the keyboard height the shell reports
//! (`Effect::SetImeInsets` of rbime -> [`WindowManager::set_ime_insets`]).

use super::*;
use crate::consts::*;

/// `WindowManagerInternal.ImeClientFocusResult`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImeClientFocusResult {
    HasImeFocus,
    NotImeTargetWindow,
    DisplayIdMismatch,
    InvalidDisplayId,
}

/// A call the window manager makes into the IME manager service.
#[derive(Clone, Debug, PartialEq)]
pub enum ImeCall {
    /// The IME control target's requested IME visibility changed (including when the control
    /// target moved to a window that does not request it). `tracker` is the app's
    /// `ImeTracker.Token` id when `updateRequestedVisibleTypes` carried one.
    RequestedChanged { window: Option<WindowId>, visible: bool, tracker: Option<u64> },
    /// The focused window left the IME's client windows with nothing taking over.
    WindowFocusLost(WindowId),
    /// A window was destroyed.
    WindowRemoved(WindowId),
}

/// Implemented by the adapter on top of `rbime::ImeService`.
pub trait ImeBridge {
    /// `ime_requested_changed(window, visible, tracker)`; returns what rbime returns.
    fn ime_requested_changed(&mut self, window: Option<WindowId>, visible: bool, tracker: Option<u64>) -> bool;
    fn window_focus_lost(&mut self, window: WindowId);
    fn window_removed(&mut self, window: WindowId);
}

impl WindowManager {
    /// Delivers the queued IME calls, in order, to `bridge`. Call it after releasing the WM
    /// lock, then flush effects again (rbime may answer with `SetImeInsets`, applied through
    /// [`WindowManager::set_ime_insets`]).
    pub fn dispatch_ime_calls(&mut self, bridge: &mut dyn ImeBridge) {
        for c in std::mem::take(&mut self.ime_calls) {
            match c {
                ImeCall::RequestedChanged { window, visible, tracker } => {
                    bridge.ime_requested_changed(window, visible, tracker);
                }
                ImeCall::WindowFocusLost(w) => bridge.window_focus_lost(w),
                ImeCall::WindowRemoved(w) => bridge.window_removed(w),
            }
        }
    }

    /// Takes the queued IME calls (for adapters that prefer to loop themselves).
    pub fn take_ime_calls(&mut self) -> Vec<ImeCall> {
        std::mem::take(&mut self.ime_calls)
    }

    /// `ImeTracker.Token` of the next `updateRequestedVisibleTypes` (stats only).
    pub fn set_pending_ime_tracker(&mut self, tracker: Option<u64>) {
        self.pending_ime_tracker = tracker;
    }

    /// rbime `Effect::SetImeInsets { display, height, visible }`: the shell keyboard's real
    /// height becomes the display's IME inset source (frame = the bottom `height` px), and
    /// the control target gets its IME control (with a leash while visible).
    pub fn set_ime_insets(&mut self, display: DisplayId, height: i32, visible: bool) {
        let Some(dc) = self.displays.get_mut(&display) else { return };
        dc.ime.shell = Some((height.max(0), visible));
        self.place();
    }

    /// Back to window-driven IME insets (the keyboard is an ordinary `TYPE_INPUT_METHOD` window).
    pub fn clear_ime_insets(&mut self, display: DisplayId) {
        if let Some(dc) = self.displays.get_mut(&display) {
            dc.ime.shell = None;
        }
        self.place();
    }

    /// Queues the "requested visibility changed" call if the IME control target or its
    /// request differ from what was last reported.
    pub(crate) fn queue_ime_requested(&mut self, d: DisplayId) {
        let dc = &self.displays[&d];
        let cur = (dc.ime.control_target, dc.ime.client_visible);
        if cur == dc.ime.last_bridge {
            return;
        }
        let tracker = self.pending_ime_tracker.take();
        let old = dc.ime.last_bridge;
        // Remember windows that left with the IME requested, for `shouldRestoreImeVisibility`.
        if let (Some(w), true) = old {
            if cur.0 != Some(w) {
                self.ime_restore.insert(w);
            }
        }
        if let (Some(w), true) = cur {
            self.ime_restore.remove(&w);
        }
        self.displays.get_mut(&d).unwrap().ime.last_bridge = cur;
        self.ime_calls.push(ImeCall::RequestedChanged { window: cur.0, visible: cur.1, tracker });
    }

    // ----- ImeEnv queries -----

    /// `WindowManagerInternal.hasInputMethodClientFocus(windowToken, uid, pid, displayId)`.
    pub fn has_input_method_client_focus(&self, window: WindowId, uid: i32, _pid: i32, display: DisplayId) -> ImeClientFocusResult {
        if !self.displays.contains_key(&display) {
            return ImeClientFocusResult::InvalidDisplayId;
        }
        let Some(w) = self.windows.get(&window).filter(|w| w.owner_uid == uid || uid == 1000) else {
            return ImeClientFocusResult::NotImeTargetWindow;
        };
        if w.display != display {
            return ImeClientFocusResult::DisplayIdMismatch;
        }
        if self.effective_ime_target(display) == Some(window) && self.can_receive_keys(w) {
            ImeClientFocusResult::HasImeFocus
        } else {
            ImeClientFocusResult::NotImeTargetWindow
        }
    }

    /// `WindowManagerInternal.shouldRestoreImeVisibility(windowToken)`: the window lost the IME
    /// target role while it had requested the IME (task switch), and has not regained it.
    pub fn should_restore_ime_visibility(&self, window: WindowId) -> bool {
        self.ime_restore.contains(&window)
    }

    /// `WindowManagerInternal.getTopFocusedDisplayId()`.
    pub fn top_focused_display(&self) -> DisplayId {
        self.top_focused_display
    }

    /// `WindowManagerInternal.updateInputMethodTargetWindow` is [`WindowManager::set_ime_input_target`].
    /// Whether a window is currently the IME input target.
    pub fn is_ime_input_target(&self, window: WindowId) -> bool {
        self.windows.get(&window).is_some_and(|w| self.effective_ime_target(w.display) == Some(window))
    }

    pub(crate) fn queue_focus_lost(&mut self, old: Option<WindowId>, new: Option<WindowId>) {
        let Some(o) = old else { return };
        let taken_over = new.and_then(|n| self.windows.get(&n)).is_some_and(|w| self.can_be_ime_target(w));
        if !taken_over {
            self.ime_calls.push(ImeCall::WindowFocusLost(o));
        }
    }

    #[allow(dead_code)]
    pub(crate) fn ime_type_requested(&self, w: &Window) -> bool {
        w.requested_visible_types & itype::IME != 0
    }
}
