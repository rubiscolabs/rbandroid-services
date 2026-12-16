//! The six seams between rbserver's services and the Rubisco shell, as traits only. Each is defined here and re-exported
//! from the crate that always had it (`rbsvc_window::deps::ShellHost`, `rbsvc_task::ShellTasks`, `rbsvc_notify::ShellSink`,
//! `rbsvc_ime::ShellKeyboard`, `rbsvc_pm::traits::ShellPrompt`, `rbsvc_perm::traits::PermissionPrompt`): the types are the same.
//! `rbshell` (the D-Bus bridge that implements all six) depends on this crate for them, not on the window adapter.
//!
//! | trait | called by | what |
//! |---|---|---|
//! | [`ShellHost`] | rbsvc-window | every shell-visible window-manager effect, rotation policy |
//! | [`ShellTasks`] | rbsvc-task | one task = one window |
//! | [`ShellSink`] | rbsvc-notify | notifications, alerts, toasts |
//! | [`ShellKeyboard`] | rbsvc-ime | the on-screen keyboard |
//! | [`ShellPrompt`] | rbsvc-pm | install / uninstall confirmation |
//! | [`PermissionPrompt`] | rbsvc-perm | runtime permission dialogs |

pub mod keyboard;
pub mod statusbar;

pub use keyboard::{ShellKeyboard, StartInput};
pub use statusbar::{LogStatusBarHost, PowerAction, StatusBarHost};

use rbabi_intent::ComponentName;
use rbnotify::{Alert, ShellNotification, ToastShow};
use rbpm::host::ConfirmationRequest;
use rbwm::{DisplayId, Effect};
use std::sync::Arc;

/// `rbtask::TaskId`.
pub type TaskId = i32;

/// The Rubisco shell: every shell-visible [`Effect`] in order (window added/removed/titled,
/// focus, orientation requests, system-bar requests, transient bars, IME target, activity
/// drawn, sync finished, toast timeouts, task moves, display configuration, rotation), plus
/// the rotation policy `IWindowManager` forwards (rbwm has no rotation lock).
pub trait ShellHost: Send + Sync {
    fn on_effect(&self, effect: &Effect);

    /// `freezeRotation`/`freezeDisplayRotation` (`rotation` -1 = keep the current one).
    fn freeze_rotation(&self, display: DisplayId, rotation: i32) {
        let _ = (display, rotation);
    }
    fn thaw_rotation(&self, display: DisplayId) {
        let _ = display;
    }
    fn is_rotation_frozen(&self, display: DisplayId) -> bool {
        let _ = display;
        false
    }
}

/// The Rubisco shell's view of tasks (one task = one window).
pub trait ShellTasks: Send + Sync {
    fn task_created(&self, task: TaskId, real_activity: Option<&ComponentName>, affinity: Option<&str>, resizeable: bool, user_id: i32);
    /// Close the window.
    fn task_removed(&self, task: TaskId);
    /// Raise + focus + show.
    fn task_to_front(&self, task: TaskId);
    /// Lower + hide.
    fn task_to_back(&self, task: TaskId);
    /// Base intent / top activity / activity count changed.
    fn task_changed(&self, task: TaskId);
    /// The recents list changed.
    fn recents_changed(&self);
}

pub trait ShellSink: Send + Sync {
    /// The shell registered: the first ranking (`onListenerConnected`).
    fn connected(&self, _ranking: &rbnotify::RankingUpdate) {}
    /// A notification was posted or updated. `notification` is the core's view (flags adjusted); the parcelable
    /// (RemoteViews, bitmaps...) is `notification_parcel(key)` on the service.
    fn posted(&self, _notification: &Arc<ShellNotification>, _ranking: &rbnotify::RankingUpdate) {}
    /// A notification was removed (`reason` = `NotificationListenerService.REASON_*`).
    fn removed(&self, _notification: &Arc<ShellNotification>, _ranking: &rbnotify::RankingUpdate, _reason: i32) {}
    fn ranking_update(&self, _ranking: &rbnotify::RankingUpdate) {}
    fn hints_changed(&self, _hints: i32) {}
    fn interruption_filter_changed(&self, _filter: i32) {}
    fn status_bar_icons_behavior_changed(&self, _hide_silent: bool) {}
    fn channel_modification(&self, _package: &str, _user_id: i32, _channel: &rbnotify::NotificationChannel, _modification: i32) {}
    fn channel_group_modification(&self, _package: &str, _user_id: i32, _group: &rbnotify::NotificationChannelGroup, _modification: i32) {}
    /// Play the sound / vibration / light the core decided on.
    fn alert(&self, _alert: &Alert) {}
    /// Stop the effects of that notification.
    fn clear_alert(&self, _key: &str) {}
    /// A text toast to draw (the shell calls back `toast_shown` / `toast_hidden` on the service).
    fn toast_show(&self, _toast: &ToastShow) {}
    fn toast_hide(&self, _package: &str, _token: u64) {}
    /// "Failed to post notification on channel ..." developer toast.
    fn developer_warning(&self, _uid: i32, _text: &str) {}
}

/// The Rubisco shell asked to confirm an install or an uninstall; its answer is
/// [`crate::PmService::set_permissions_result`] / [`crate::PmService::confirm_uninstall`].
pub trait ShellPrompt: Send + Sync {
    fn request_user_confirmation(&self, req: &ConfirmationRequest);

    /// The install session `session_id` ended (abandoned, expired, failed, or finished after the answer): a dialog
    /// still open for it must close. Called for EVERY finished session, so an implementation must ignore ids it
    /// has no open dialog for (a dialog the user already answered included). Uninstall confirmations have no
    /// expiry in the core and are not cancelled here. Default: nothing to close.
    fn cancel_user_confirmation(&self, _session_id: i32) {}
}


/// `Effect::RequestPermissions`: show Rubisco's permission prompt. The shell answers with
/// [`crate::PermService::permission_request_result`] (or `cancel_permission_request`).
pub trait PermissionPrompt: Send + Sync {
    fn request_permissions(&self, request_id: u64, package: &str, user_id: i32, permissions: &[String]);
}
