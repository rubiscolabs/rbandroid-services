//! Port of `ImeVisibilityStateComputer` (android16-qpr2-release,
//! `services/core/java/com/android/server/inputmethod/ImeVisibilityStateComputer.java`): decides, from the
//! `softInputMode` of the window that just got IME focus and the state of its editor, whether the IME
//! should be shown or hidden, and remembers what each window last asked for.

use std::collections::HashMap;

use crate::env::ImeEnv;
use crate::types::*;

/// `ImeVisibilityStateComputer.ImeTargetWindowState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeTargetWindowState {
    pub soft_input_mode: i32,
    pub window_flags: i32,
    /// IME focus moved here from another window.
    pub ime_focus_changed: bool,
    /// The window has a focused view that is a text editor (`onCheckIsTextEditor`).
    pub has_focused_editor: bool,
    /// The startInput came from the window gaining focus (`StartInputFlags.WINDOW_GAINED_FOCUS`).
    pub is_start_input_by_window_gain_focus: bool,
    pub tool_type: i32,
    pub requested_ime_visible: bool,
    /// Placeholder token of the last show/hide requester (`mRequestImeToken`).
    pub request_ime_token: Option<u64>,
    pub ime_display_id: DisplayId,
}

impl ImeTargetWindowState {
    pub fn new(
        soft_input_mode: i32,
        window_flags: i32,
        ime_focus_changed: bool,
        has_focused_editor: bool,
        is_start_input_by_window_gain_focus: bool,
        tool_type: i32,
    ) -> Self {
        ImeTargetWindowState {
            soft_input_mode,
            window_flags,
            ime_focus_changed,
            has_focused_editor,
            is_start_input_by_window_gain_focus,
            tool_type,
            requested_ime_visible: false,
            request_ime_token: None,
            ime_display_id: DEFAULT_DISPLAY,
        }
    }

    /// The state `getOrCreateWindowState` makes for a window nobody has described yet.
    pub fn placeholder() -> Self {
        Self::new(soft_input::STATE_UNSPECIFIED, 0, false, false, false, 0)
    }
}

/// `ImeVisibilityStateComputer.ImeVisibilityResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImeVisibilityResult {
    pub visible: bool,
    pub reason: ShowHideReason,
}

/// `ImeVisibilityStateComputer.ImeVisibilityPolicy`.
#[derive(Debug, Clone, Default)]
pub struct ImeVisibilityPolicy {
    pub ime_hidden_by_display_policy: bool,
    pub a11y_requesting_no_soft_keyboard: bool,
    pub pending_a11y_requesting_hide_keyboard: bool,
}

/// What `computeState` needs from the environment.
pub struct ComputeContext<'a> {
    pub env: &'a dyn ImeEnv,
    /// `Configuration.isLayoutSizeAtLeast(SCREENLAYOUT_SIZE_LARGE)`.
    pub large_screen: bool,
    /// `InputMethodDeviceConfigs.shouldHideImeWhenNoEditorFocus()`.
    pub hide_ime_when_no_editor_focus: bool,
}

#[derive(Debug, Default)]
pub struct ImeVisibilityStateComputer {
    states: HashMap<Option<WindowToken>, ImeTargetWindowState>,
    /// "Set if we last told the input method to show itself" (`mInputShown`).
    pub input_shown: bool,
    pub has_visible_ime_layering_overlay: bool,
    pub cur_visible_ime_input_target: Option<WindowToken>,
    /// Last window the IME confirmed it talked to (`mLastImeTargetWindow`).
    pub last_ime_target_window: Option<WindowToken>,
    pub policy: ImeVisibilityPolicy,
    next_request_token: u64,
}

impl ImeVisibilityStateComputer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn window_state(&self, window: Option<WindowToken>) -> Option<&ImeTargetWindowState> {
        self.states.get(&window)
    }

    pub fn forget_window(&mut self, window: WindowToken) {
        self.states.remove(&Some(window));
        if self.last_ime_target_window == Some(window) {
            self.last_ime_target_window = None;
        }
        if self.cur_visible_ime_input_target == Some(window) {
            self.cur_visible_ime_input_target = None;
        }
    }

    pub fn window_count(&self) -> usize {
        self.states.len()
    }

    /// `isAllowedByAccessibilityAndDisplayPolicy`.
    pub fn is_allowed_by_accessibility_and_display_policy(&self) -> bool {
        !self.policy.a11y_requesting_no_soft_keyboard && !self.policy.ime_hidden_by_display_policy
    }

    /// `requestImeVisibility(windowToken, showIme)`.
    pub fn request_ime_visibility(&mut self, window: Option<WindowToken>, show: bool) {
        self.next_request_token += 1;
        let token = self.next_request_token;
        let pending_a11y = self.policy.pending_a11y_requesting_hide_keyboard;
        let st = self.states.entry(window).or_insert_with(ImeTargetWindowState::placeholder);
        if !pending_a11y {
            st.requested_ime_visible = show;
        } else {
            // A11y asked for "no keyboard" only temporarily: keep the last requested state.
            self.policy.pending_a11y_requesting_hide_keyboard = false;
        }
        st.request_ime_token = Some(token);
    }

    /// `setWindowState(windowToken, newState)`: inherit the last requested visibility when the window
    /// is still focused with an editor.
    pub fn set_window_state(&mut self, window: Option<WindowToken>, mut new_state: ImeTargetWindowState) {
        if let Some(old) = self.states.get(&window) {
            if new_state.has_focused_editor {
                new_state.requested_ime_visible = old.requested_ime_visible;
            }
        }
        self.states.insert(window, new_state);
    }

    pub fn is_requested_ime_visible(&self, window: Option<WindowToken>) -> bool {
        self.states.get(&window).map(|s| s.requested_ime_visible).unwrap_or(false)
    }

    fn set_requested(&mut self, window: Option<WindowToken>, v: bool) {
        if let Some(s) = self.states.get_mut(&window) {
            s.requested_ime_visible = v;
        }
    }

    pub fn set_ime_display_id(&mut self, window: Option<WindowToken>, display: DisplayId) {
        if let Some(s) = self.states.get_mut(&window) {
            s.ime_display_id = display;
        }
    }

    /// `getWindowTokenFrom(requestImeToken, userId)` (without the focused-window fallback, which the
    /// caller applies).
    pub fn window_for_request_token(&self, token: u64) -> Option<Option<WindowToken>> {
        self.states.iter().find(|(_, s)| s.request_ime_token == Some(token)).map(|(w, _)| *w)
    }

    pub fn request_token_of(&self, window: Option<WindowToken>) -> Option<u64> {
        self.states.get(&window).and_then(|s| s.request_ime_token)
    }

    /// `shouldRestoreImeVisibility(state)`.
    fn should_restore_ime_visibility(
        &self,
        window: Option<WindowToken>,
        state: &ImeTargetWindowState,
        ctx: &ComputeContext,
    ) -> bool {
        match state.soft_input_mode & soft_input::MASK_STATE {
            soft_input::STATE_ALWAYS_HIDDEN => return false,
            soft_input::STATE_HIDDEN => {
                if state.soft_input_mode & soft_input::IS_FORWARD_NAVIGATION != 0 {
                    return false;
                }
            }
            _ => {}
        }
        match window {
            Some(w) => ctx.env.should_restore_ime_visibility(w),
            None => false,
        }
    }

    /// `computeState(state, allowVisible, imeRequestedVisible)`: the decision made when a window gains
    /// IME focus. `None` = "no opinion" (leave the IME as it is). `window` must have been registered with
    /// [`Self::set_window_state`] first (the Java code mutates the registered instance).
    pub fn compute_state(
        &mut self,
        window: Option<WindowToken>,
        allow_visible: bool,
        ime_requested_visible: bool,
        ctx: &ComputeContext,
    ) -> Option<ImeVisibilityResult> {
        let state = self.states.get(&window)?.clone();
        let soft_input_mode = state.soft_input_mode;
        let vis = soft_input_mode & soft_input::MASK_STATE;
        // Auto-show only when the window can resize for the IME, or on a large screen.
        let do_auto_show =
            (soft_input_mode & soft_input::MASK_ADJUST) == soft_input::ADJUST_RESIZE || ctx.large_screen;
        let is_forward_navigation = (soft_input_mode & soft_input::IS_FORWARD_NAVIGATION) != 0;

        // Restore the IME visibility of a window that comes back with an editor focused.
        if state.has_focused_editor && self.should_restore_ime_visibility(window, &state, ctx) {
            self.set_requested(window, true);
            return Some(ImeVisibilityResult { visible: true, reason: ShowHideReason::ShowRestoreImeVisibility });
        }

        match vis {
            soft_input::STATE_UNSPECIFIED => {
                if state.ime_focus_changed && !state.has_focused_editor {
                    if window_flags::may_use_input_method(state.window_flags) {
                        // No focused editor and this window will be behind any soft input window.
                        return Some(ImeVisibilityResult {
                            visible: false,
                            reason: ShowHideReason::HideUnspecifiedWindow,
                        });
                    }
                } else if state.has_focused_editor && do_auto_show && is_forward_navigation {
                    return Some(ImeVisibilityResult {
                        visible: true,
                        reason: ShowHideReason::ShowAutoEditorForwardNav,
                    });
                }
            }
            soft_input::STATE_UNCHANGED => {
                // Preserve the last IME requested visibility.
                let last = self.states.get(&self.last_ime_target_window).map(|s| s.requested_ime_visible);
                if let Some(v) = last {
                    self.set_requested(window, v);
                }
            }
            soft_input::STATE_HIDDEN | soft_input::STATE_ALWAYS_HIDDEN => {
                // The requested visible types of the window are already in the right state.
            }
            soft_input::STATE_VISIBLE => {
                if is_forward_navigation && allow_visible {
                    return Some(ImeVisibilityResult {
                        visible: true,
                        reason: ShowHideReason::ShowStateVisibleForwardNav,
                    });
                }
                // else: "SOFT_INPUT_STATE_VISIBLE is ignored because there is no focused view that
                // also returns true from View#onCheckIsTextEditor()"
            }
            soft_input::STATE_ALWAYS_VISIBLE => {
                if allow_visible && state.ime_focus_changed {
                    return Some(ImeVisibilityResult {
                        visible: true,
                        reason: ShowHideReason::ShowStateAlwaysVisible,
                    });
                }
            }
            _ => {}
        }

        if !state.ime_focus_changed {
            // Dialogs re-gaining focus: apps rely on the IME being hidden when the refocused window
            // has no editor (ImeVisibilityStateComputer comment, R+ compat).
            if state.is_start_input_by_window_gain_focus {
                return Some(ImeVisibilityResult {
                    visible: false,
                    reason: ShowHideReason::HideSameWindowFocusedWithoutEditor,
                });
            }
        }
        if !state.has_focused_editor
            && (self.input_shown || ime_requested_visible)
            && state.is_start_input_by_window_gain_focus
            && ctx.hide_ime_when_no_editor_focus
        {
            self.set_requested(window, false);
            return Some(ImeVisibilityResult {
                visible: false,
                reason: ShowHideReason::HideWindowGainedFocusWithoutEditor,
            });
        }
        None
    }
}
