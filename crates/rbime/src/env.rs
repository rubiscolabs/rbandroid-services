//! Read-only questions the core asks the outside world (the "Host" queries). Effects are one way;
//! these are the few places where Android calls into another service and uses the answer
//! synchronously (`WindowManagerInternal.hasInputMethodClientFocus`, `PackageManagerInternal.isSameApp`,
//! `UserManagerInternal.isUserRunning`, `SystemClock.uptimeMillis`, ...).

use crate::types::*;

pub trait ImeEnv {
    /// `SystemClock.uptimeMillis()`.
    fn now_ms(&self) -> u64;

    /// `UserManagerInternal.isUserRunning(userId)`. Rubisco: user 0 only.
    fn is_user_running(&self, user: UserId) -> bool {
        user == USER_SYSTEM
    }

    /// `UserManagerInternal.exists(userId)`.
    fn user_exists(&self, user: UserId) -> bool {
        user == USER_SYSTEM
    }

    /// `WindowManagerInternal.hasInputMethodClientFocus(windowToken, uid, pid, displayId)`: does this
    /// client's window currently hold input focus on that display?
    fn has_input_method_client_focus(
        &self,
        window: WindowToken,
        uid: i32,
        pid: i32,
        display: DisplayId,
    ) -> ImeClientFocus;

    /// `WindowManagerInternal.shouldRestoreImeVisibility(windowToken)`: the window was the IME target
    /// when it last went away with the IME visible (task switch restore).
    fn should_restore_ime_visibility(&self, window: WindowToken) -> bool;

    /// `InputMethodUtils.checkIfPackageBelongsToUid` (`PackageManagerInternal.isSameApp`).
    fn package_belongs_to_uid(&self, package: &str, uid: i32) -> bool;

    /// `WindowManagerInternal.getDisplayImePolicy(displayId)`.
    fn display_ime_policy(&self, display: DisplayId) -> DisplayImePolicy {
        let _ = display;
        DisplayImePolicy::Local
    }

    /// `WindowManagerInternal.getTopFocusedDisplayId()`.
    fn top_focused_display(&self) -> DisplayId {
        DEFAULT_DISPLAY
    }
}
