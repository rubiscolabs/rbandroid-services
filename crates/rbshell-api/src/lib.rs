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

pub mod biometrics;
pub mod keyboard;
pub mod statusbar;
pub mod vpn;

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
    /// The label the task's root activity gave it (`ActivityManager.TaskDescription.getLabel`; `None` = it removed it). The real recents
    /// screen and a desktop window's title bar show this, falling back to the activity's own label.
    fn task_label_changed(&self, task: TaskId, label: Option<&str>) {
        let _ = (task, label);
    }
    /// The task's window became the picture-in-picture window (`Some`), its params / bounds changed (`Some` again) or it stopped
    /// being one (`None`: expanded, closed, replaced). The shell makes it a small always-on-top window (see `PipWindow` and
    /// `docs/core/rbshell.md` "Picture-in-picture"). Default: nothing.
    fn pip_changed(&self, task: TaskId, pip: Option<&PipWindow>) {
        let _ = (task, pip);
    }
}

/// An icon of a picture-in-picture control, straight RGBA bytes (R, G, B, A per pixel, rows top to bottom).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipIcon {
    pub width: i32,
    pub height: i32,
    pub rgba: Vec<u8>,
}

/// One `RemoteAction` of `PictureInPictureParams` (the user-actions list or the close action).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipAction {
    /// Position in the actions list; the shell calls `Pip.InvokeAction(app_id, index)` / `TaskService::pip_invoke_action`.
    pub index: u32,
    pub title: String,
    pub description: String,
    pub enabled: bool,
    /// `RemoteAction.shouldShowIcon`: false = the shell shows the title as text.
    pub show_icon: bool,
    /// The decoded icon bitmap; `None` for icons that are app resources, URIs or compressed data (the shell shows the title).
    pub icon: Option<std::sync::Arc<PipIcon>>,
}

/// What the shell needs to draw the picture-in-picture window of a task.
#[derive(Clone, Debug, PartialEq)]
pub struct PipWindow {
    pub task: TaskId,
    pub package: String,
    /// `[left, top, right, bottom]` in Android display pixels. With [`PipWindow::detached`] false this is where the window is on the
    /// screen (the phone: the display is the screen); with `detached` true it is a parked rectangle (x >= 16384) whose SIZE only counts.
    pub bounds: [i32; 4],
    /// Width / height (`PictureInPictureParams.aspectRatio`, or the default 16:9).
    pub aspect: f32,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub actions: Vec<PipAction>,
    pub close_action: Option<PipAction>,
    /// `PictureInPictureUiState.isStashed`.
    pub stashed: bool,
    pub detached: bool,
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
