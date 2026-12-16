//! The seam to the outside world: the [`Host`] trait (queries + effect sink), the [`Effect`] enum and
//! the [`Store`] persistence trait.
//!
//! Design: the service never calls the outside world directly. *Reads* (who owns this uid, does it hold
//! a permission, is the app in the foreground, what is setting X, what time is it) are `Host` methods;
//! *writes* (call a listener binder, show a toast, play a sound, send a PendingIntent) are
//! [`Effect`]s pushed through [`Host::emit`]. The tests use a recording fake; the adapter maps each
//! effect to one binder call or system action (see docs/core/rbnotify.md).

use std::sync::Arc;

use crate::channel::{NotificationChannel, NotificationChannelGroup};
use crate::consts::*;
use crate::ranking::RankingUpdate;
use crate::types::{PendingIntentRef, ShellNotification};

/// Identity of a binder call, from `Binder.getCallingUid()/getCallingPid()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caller {
    pub uid: i32,
    pub pid: i32,
}

impl Caller {
    pub fn new(uid: i32, pid: i32) -> Self {
        Self { uid, pid }
    }
    /// `UserHandle.getCallingUserId()`.
    pub fn user_id(&self) -> i32 {
        user_id_of_uid(self.uid)
    }
    /// `NotificationManagerService.isUidSystemOrPhone`.
    pub fn is_system_or_phone(&self) -> bool {
        let app = app_id_of_uid(self.uid);
        app == SYSTEM_UID || app == PHONE_UID || self.uid == ROOT_UID
    }
}

/// What the service needs to know about an installed package (from `PackageManager`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    pub name: String,
    pub uid: i32,
    /// `ApplicationInfo.targetSdkVersion`.
    pub target_sdk: i32,
    /// Platform / privileged app.
    pub is_system: bool,
    /// Instant (ephemeral) app: may not create notifications.
    pub is_instant_app: bool,
}

/// State of `POST_NOTIFICATIONS` for an app (`PermissionHelper` semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// Granted (explicitly, or implicitly for pre-33 apps).
    Granted,
    /// Revoked/denied by the user; also blocks pre-33 apps.
    DeniedByUser,
    /// Not granted and the user never decided; pre-33 apps are treated as allowed.
    DeniedDefault,
}

/// `ActivityManagerInternal.applyForegroundServiceNotification` result (`ServiceNotificationPolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FgsPolicy {
    /// The notification is not (or no longer) the foreground service's: strip `FLAG_FOREGROUND_SERVICE`.
    NotForegroundService,
    /// Show it immediately (the FGS notification).
    ShowImmediately,
    /// Only update it if it is already showing; otherwise ignore (the service lifecycle posts it).
    UpdateOnly,
}

/// Identity of a listener binder (`INotificationListener`) as the adapter numbers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ListenerId(pub u64);

/// Identity of a toast token binder (`IBinder token` of `enqueueToast`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ToastToken(pub u64);

/// Opaque handle to a callback binder (`ITransientNotification`, `ITransientNotificationCallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallbackRef(pub u64);

/// Query surface and effect sink the service runs against.
///
/// Every method has a default (permissive / empty) implementation except the few that cannot
/// sensibly default, so a fake or an adapter only overrides what it knows.
pub trait Host {
    // ---- clock ----------------------------------------------------------------------------
    /// Wall clock, ms since epoch (`System.currentTimeMillis()`): post times, snooze deadlines, `when`.
    fn now_ms(&self) -> i64;
    /// Monotonic ms (`SystemClock.elapsedRealtime()`): rate estimators, toast timers.
    fn elapsed_ms(&self) -> i64 {
        self.now_ms()
    }

    // ---- package manager --------------------------------------------------------------------
    /// `PackageManager.getApplicationInfoAsUser(pkg, user)`; `None` = not installed for that user.
    fn package_info(&self, pkg: &str, user_id: i32) -> Option<PackageInfo>;
    /// `PackageManager.getPackagesForUid(uid)` (all packages sharing the uid).
    fn packages_for_uid(&self, uid: i32) -> Vec<String>;
    /// `uid` owns `pkg`: `UserHandle.isSameApp(uid, getPackageUid(pkg, user))`. Default derives it
    /// from [`Host::package_info`].
    fn package_for_uid(&self, uid: i32, pkg: &str) -> bool {
        let user = user_id_of_uid(uid);
        self.package_info(pkg, user).is_some_and(|p| is_same_app(p.uid, uid))
    }
    /// `PackageManagerInternal.isPackageSuspended` / distracting-package hide-notifications restriction.
    fn is_package_suspended(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }

    // ---- permissions ---------------------------------------------------------------------------
    /// `Context.checkPermission(permission, -1, uid) == PERMISSION_GRANTED`.
    fn has_permission(&self, permission: &str, uid: i32) -> bool;
    /// State of `POST_NOTIFICATIONS` for the app, with the platform's implicit grant for pre-33 apps
    /// folded in by the service. Default: derived from [`Host::has_permission`].
    fn post_notifications_permission(&self, _pkg: &str, uid: i32) -> PermissionState {
        if self.has_permission(PERM_POST_NOTIFICATIONS, uid) {
            PermissionState::Granted
        } else {
            PermissionState::DeniedDefault
        }
    }
    /// `PermissionHelper.isPermissionUserSet` (the user explicitly decided).
    fn is_post_notifications_user_set(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }
    /// `PermissionHelper.isPermissionFixed` (policy/system fixed: cannot be turned off).
    fn is_post_notifications_fixed(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }

    // ---- activity manager -----------------------------------------------------------------------
    /// `ActivityManager.getUidImportance(uid) == IMPORTANCE_FOREGROUND`.
    fn is_uid_foreground(&self, _uid: i32) -> bool {
        false
    }
    /// `mAtm.hasResumedActivity(uid)`: the app has a resumed activity (toast foreground rule).
    fn is_package_in_foreground_for_toast(&self, _uid: i32) -> bool {
        false
    }
    /// `ActivityManagerInternal.applyForegroundServiceNotification(notification, tag, id, pkg, user)`.
    /// `has_fgs_flag` tells whether the posted notification carries `FLAG_FOREGROUND_SERVICE`.
    fn foreground_service_policy(
        &self,
        _pkg: &str,
        _tag: Option<&str>,
        _id: i32,
        _user_id: i32,
        has_fgs_flag: bool,
    ) -> FgsPolicy {
        if has_fgs_flag { FgsPolicy::ShowImmediately } else { FgsPolicy::NotForegroundService }
    }
    /// `ActivityManagerInternal.hasForegroundServiceNotification(pkg, user, channelId)`: a running
    /// foreground service uses a notification on this channel, so the channel cannot be deleted.
    fn has_foreground_service_notification(&self, _pkg: &str, _user_id: i32, _channel_id: &str) -> bool {
        false
    }
    /// Is `(pkg, tag, id)` the notification of a *currently running* foreground service. Used to keep
    /// such a notification from being cancelled by the app (`cancelNotificationWithTag` strips
    /// `FLAG_FOREGROUND_SERVICE` only through the service lifecycle).
    fn is_foreground_service_notification(&self, _pkg: &str, _user_id: i32, _tag: Option<&str>, _id: i32) -> bool {
        false
    }
    /// `JobSchedulerInternal.isNotificationAssociatedWithAnyUserInitiatedJobs`.
    fn is_user_initiated_job_notification(&self, _pkg: &str, _user_id: i32, _id: i32) -> bool {
        false
    }

    /// `PermissionHelper.hasRequestedPermission`: the app's manifest requests `permission`.
    fn has_requested_permission(&self, _pkg: &str, _user_id: i32, _permission: &str) -> bool {
        false
    }

    // ---- misc system state -----------------------------------------------------------------------
    /// A Settings value (`Settings.Secure/Global/System`): `enabled_notification_listeners`,
    /// `show_notification_channel_warnings`, `max_notification_enqueue_rate`, ...
    fn setting(&self, _key: &str) -> Option<String> {
        None
    }
    /// `ValidateNotificationPeople` contact affinity of the people list: 0 unknown, 0.5 contact, 1 starred.
    fn contact_affinity(&self, _user_id: i32, _people: &[String]) -> f32 {
        0.0
    }
    /// The app's monochrome launcher icon, used as the icon of an aggregate summary whose children have
    /// different icons (`GroupHelper.getMonochromeAppIcon`). `None` = use `GENERIC_SUMMARY_ICON`.
    fn autogroup_summary_icon(&self, _pkg: &str) -> Option<crate::types::IconRef> {
        None
    }
    /// A call is in progress (`isInCall`): notification sounds are replaced by the in-call beep.
    fn is_in_call(&self) -> bool {
        false
    }
    /// The package is the user's default phone app (`ZenModeFiltering.isDefaultPhoneApp`).
    fn is_default_phone_app(&self, _pkg: &str) -> bool {
        false
    }

    // ---- effect sink ------------------------------------------------------------------------------
    /// Deliver one effect to the outside world. Effects are emitted in the order Android would perform
    /// the corresponding calls.
    fn emit(&mut self, effect: Effect);
}

/// Where a `PendingIntent` is being sent from, for the adapter's logging/allowlisting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentKind {
    /// `Notification.deleteIntent` fired because the notification was dismissed (`sendDeleteIntent`).
    Delete,
}

/// `Toast` window description for the shell (text toasts) or the app (custom toasts).
#[derive(Debug, Clone, PartialEq)]
pub enum ToastContent {
    /// System-rendered text toast (`TextToastRecord`): the shell draws it, then reports back through
    /// the `ITransientNotificationCallback` (`on_toast_shown` / `on_toast_hidden`).
    Text { text: String, callback: Option<CallbackRef> },
    /// App-rendered custom toast (`CustomToastRecord`): call `ITransientNotification.show(windowToken)`.
    Custom { callback: CallbackRef },
}

/// A toast becomes visible.
#[derive(Debug, Clone, PartialEq)]
pub struct ToastShow {
    pub uid: i32,
    pub pid: i32,
    pub package: String,
    pub token: ToastToken,
    pub window_token: u64,
    pub display_id: i32,
    pub duration: i32,
    pub is_system_toast: bool,
    pub content: ToastContent,
}

/// A visible toast must be hidden (cancelled or its duration elapsed).
#[derive(Debug, Clone, PartialEq)]
pub struct ToastHide {
    pub package: String,
    pub token: ToastToken,
    pub window_token: u64,
    /// For custom toasts the callback to call `ITransientNotification.hide()` on.
    pub custom_callback: Option<CallbackRef>,
}

/// A sound/vibration/light request for a freshly posted notification (`buzzBeepBlinkLocked`).
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub key: String,
    pub package: String,
    pub user_id: i32,
    /// Sound uri; `Some` means play it. `DEFAULT_NOTIFICATION_URI` for the default notification sound.
    pub sound: Option<String>,
    /// `AudioAttributes.USAGE_*` to play the sound with.
    pub audio_usage: i32,
    /// `Some(None)`: vibrate with the default effect; `Some(Some(p))`: vibrate with pattern `p`.
    pub vibrate: Option<Option<Vec<i64>>>,
    /// Politeness (cooldown) volume factor applied to the sound and the vibration: 1.0, 0.3 or 0.0.
    pub volume: f32,
    /// `FLAG_INSISTENT`: loop until cancelled or cleared.
    pub insistent: bool,
    /// LED request.
    pub light: Option<crate::types::LightData>,
    /// The device is in a call: play the short in-call beep instead of the sound.
    pub in_call: bool,
}

/// System broadcasts the service sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Broadcast {
    /// `ACTION_APP_BLOCK_STATE_CHANGED`
    AppBlockStateChanged { package: String, user_id: i32, blocked: bool },
    /// `ACTION_NOTIFICATION_CHANNEL_BLOCK_STATE_CHANGED`
    ChannelBlockStateChanged { package: String, user_id: i32, channel_id: String, blocked: bool },
    /// `ACTION_NOTIFICATION_CHANNEL_GROUP_BLOCK_STATE_CHANGED`
    ChannelGroupBlockStateChanged { package: String, user_id: i32, group_id: String, blocked: bool },
    /// `ACTION_INTERRUPTION_FILTER_CHANGED`
    InterruptionFilterChanged { filter: i32 },
    /// `ACTION_NOTIFICATION_POLICY_CHANGED`
    NotificationPolicyChanged,
    /// `ACTION_EFFECTS_SUPPRESSOR_CHANGED`
    EffectsSuppressorChanged,
}

/// One call/callback toward a listener (`INotificationListener`).
#[derive(Debug, Clone, PartialEq)]
pub enum ListenerEvent {
    /// `onListenerConnected(NotificationRankingUpdate)`; the listener then pulls
    /// `getActiveNotificationsFromListener`.
    Connected { ranking: RankingUpdate },
    /// `onListenerDisconnected()`.
    Disconnected,
    /// `onNotificationPosted(StatusBarNotification, NotificationRankingUpdate)`.
    Posted { notification: Arc<ShellNotification>, ranking: RankingUpdate },
    /// `onNotificationRemoved(StatusBarNotification, NotificationRankingUpdate, NotificationStats, reason)`.
    Removed { notification: Arc<ShellNotification>, ranking: RankingUpdate, reason: i32 },
    /// `onNotificationRankingUpdate(NotificationRankingUpdate)`.
    RankingUpdate { ranking: RankingUpdate },
    /// `onListenerHintsChanged(int)`.
    HintsChanged { hints: i32 },
    /// `onInterruptionFilterChanged(int)`.
    InterruptionFilterChanged { filter: i32 },
    /// `onStatusBarIconsBehaviorChanged(hideSilentStatusIcons)`.
    StatusBarIconsBehaviorChanged { hide_silent_status_icons: bool },
    /// `onNotificationChannelModification(pkg, user, channel, modificationType)`.
    ChannelModification {
        package: String,
        user_id: i32,
        channel: NotificationChannel,
        modification_type: i32,
    },
    /// `onNotificationChannelGroupModification(pkg, user, group, modificationType)`.
    ChannelGroupModification {
        package: String,
        user_id: i32,
        group: NotificationChannelGroup,
        modification_type: i32,
    },
}

/// Everything the service asks the outside world to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Call back a registered listener.
    Listener { listener: ListenerId, event: ListenerEvent },
    /// Sound / vibration / light for a notification (`NotificationAttentionHelper`).
    Alert(Alert),
    /// Stop the sound/vibration/light started for this key (it was cancelled or updated silent).
    ClearAlert { key: String },
    /// Send a `PendingIntent` as the system (`sendDeleteIntent`).
    SendPendingIntent { intent: PendingIntentRef, package: String, kind: IntentKind },
    /// Make a toast visible (`TextToastRecord.show` / `CustomToastRecord.show`).
    ToastShow(ToastShow),
    /// Hide a toast (`hide`).
    ToastHide(ToastHide),
    /// `WindowManagerInternal.addWindowToken(token, TYPE_TOAST, display)`.
    AddToastWindowToken { window_token: u64, display_id: i32 },
    /// `WindowManagerInternal.removeWindowToken(token, removeWindows=true, display)`.
    RemoveToastWindowToken { window_token: u64, display_id: i32 },
    /// "Failed to post notification on channel ..." developer toast (`doChannelWarningToast`).
    DeveloperWarning { uid: i32, text: String },
    /// Persistent state changed; the adapter should call `NotificationService::save` soon
    /// (`handleSavePolicyFile`). Emitted once per clean-to-dirty transition.
    PolicyDirty,
    /// A system broadcast.
    Broadcast(Broadcast),
    /// Bind a `NotificationListenerService` component (`ManagedServices.rebindServices`).
    BindListener { component: String, user_id: i32 },
    /// Unbind a `NotificationListenerService` component.
    UnbindListener { component: String, user_id: i32 },
    /// `PermissionHelper.setNotificationPermission`: grant or revoke `POST_NOTIFICATIONS`.
    SetNotificationPermission { package: String, user_id: i32, granted: bool, user_set: bool },
    /// `POST_PROMOTED_NOTIFICATIONS` granted or revoked for an app (`setCanBePromoted`).
    SetPostPromotedNotificationsPermission { package: String, user_id: i32, granted: bool },
    /// Write a Settings value (`enabled_notification_listeners`...).
    WriteSetting { key: String, value: String },
    /// `onNotificationError`: crash the app that posted an invalid foreground-service notification.
    CrashApp { uid: i32, pid: i32, package: String, message: String, foreground_service: bool },
}

/// Persistence backend (`NotificationManagerService.mPolicyFile`).
pub trait Store {
    /// Read the stored policy text, if any.
    fn load(&mut self) -> Option<String>;
    /// Replace the stored policy text.
    fn store(&mut self, data: &str) -> Result<(), String>;
}

/// A [`Store`] that keeps the data in memory (tests, or an adapter that persists elsewhere).
#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
    pub data: Option<String>,
}

impl Store for MemoryStore {
    fn load(&mut self) -> Option<String> {
        self.data.clone()
    }
    fn store(&mut self, data: &str) -> Result<(), String> {
        self.data = Some(data.to_string());
        Ok(())
    }
}
