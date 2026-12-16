//! The enqueue/post pipeline: `enqueueNotificationInternal` (validation, `fixNotification`, channel
//! lookup, `checkDisqualifyingFeatures`) followed by `EnqueueNotificationRunnable` and
//! `PostNotificationRunnable`.
//!
//! Android hands the record from the binder thread to a handler twice (enqueue, post) and, if a
//! notification assistant is enabled, waits 200 ms in between. There is no assistant here and the
//! handler is FIFO, so both steps run back to back inside the binder call; an update arriving "while
//! enqueued" therefore cannot be observed. Group side effects (summary creation, un-autogrouping) that
//! Android posts to the handler run in [`NotificationService::run_deferred`] at the end of the call.

use crate::channel::{is_system_reserved_channel, NotificationChannel};
use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::group::{Attrs, GroupAction, PendingGroupOp};
use crate::host::{Caller, Effect, FgsPolicy, Host};
use crate::record::Record;
use crate::service::{DropReason, EnqueueOutcome, NotificationService};
use crate::types::{NotificationData, StyleKind};
use crate::zen::Policy;

/// `USE_COLORIZED_NOTIFICATIONS`.
const PERM_USE_COLORIZED_NOTIFICATIONS: &str = "android.permission.USE_COLORIZED_NOTIFICATIONS";
/// `Build.VERSION_CODES.Q`: apps below this keep their full-screen intents.
const TARGET_SDK_Q: i32 = 29;
/// `Build.VERSION_CODES.VANILLA_ICE_CREAM`: `ENFORCE_NO_CLEAR_FLAG_ON_MEDIA_NOTIFICATION`.
const TARGET_SDK_V: i32 = 35;

pub(crate) struct EnqueueArgs {
    pub pkg: Option<String>,
    pub op_pkg: Option<String>,
    pub calling_uid: i32,
    pub calling_pid: i32,
    pub tag: Option<String>,
    pub id: i32,
    pub notification: Option<NotificationData>,
    pub incoming_user: i32,
    pub post_silently: bool,
    pub by_foreground_service: bool,
    pub is_app_provided: bool,
}

fn describe(n: &NotificationData) -> String {
    format!(
        "Notification(channel={} shortcut={} contentView={} vibrate={} sound={} defaults=0x{:x} flags=0x{:x} color=0x{:08x} vis={})",
        n.channel_id.as_deref().unwrap_or("null"),
        n.shortcut_id.as_deref().unwrap_or("null"),
        if n.custom_views.content { "yes" } else { "null" },
        if n.vibrate.is_some() { "[...]" } else { "null" },
        n.sound.as_deref().unwrap_or("null"),
        n.defaults,
        n.flags,
        n.color as u32,
        match n.visibility {
            VISIBILITY_PRIVATE => "PRIVATE".to_string(),
            VISIBILITY_PUBLIC => "PUBLIC".to_string(),
            VISIBILITY_SECRET => "SECRET".to_string(),
            o => format!("UNKNOWN({o})"),
        }
    )
}

impl NotificationService {
    // ================= public binder entry points =================

    /// `INotificationManager.enqueueNotificationWithTag(pkg, opPkg, tag, id, notification, userId)`.
    ///
    /// Errors map to exceptions: `IllegalArgumentException` (null args, invalid small icon, immutable
    /// PendingIntent with remote input/bubble, CallStyle misuse), `SecurityException` (not the owner of
    /// `pkg`, unauthorised delegate, instant app, invalid FGS notification). A request that is valid but
    /// not posted (blocked, no channel, rate limited...) returns `Ok(EnqueueOutcome::Dropped(..))`, like
    /// Android's silent drop.
    pub fn enqueue_notification_with_tag(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: Option<&str>,
        op_pkg: Option<&str>,
        tag: Option<&str>,
        id: i32,
        notification: Option<NotificationData>,
        user_id: i32,
    ) -> NResult<EnqueueOutcome> {
        let args = EnqueueArgs {
            pkg: pkg.map(str::to_string),
            op_pkg: op_pkg.map(str::to_string),
            calling_uid: caller.uid,
            calling_pid: caller.pid,
            tag: tag.map(str::to_string),
            id,
            notification,
            incoming_user: user_id,
            post_silently: false,
            by_foreground_service: false,
            is_app_provided: true,
        };
        let out = self.enqueue_internal(host, args);
        self.run_deferred(host);
        out
    }

    /// `NotificationManagerInternal.enqueueNotification`: the activity manager posts the notification
    /// of a foreground service on behalf of the app (`byForegroundService = true`).
    pub fn enqueue_notification_from_foreground_service(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        op_pkg: &str,
        calling_uid: i32,
        calling_pid: i32,
        tag: Option<&str>,
        id: i32,
        notification: NotificationData,
        user_id: i32,
    ) -> NResult<EnqueueOutcome> {
        let args = EnqueueArgs {
            pkg: Some(pkg.to_string()),
            op_pkg: Some(op_pkg.to_string()),
            calling_uid,
            calling_pid,
            tag: tag.map(str::to_string),
            id,
            notification: Some(notification),
            incoming_user: user_id,
            post_silently: false,
            by_foreground_service: true,
            is_app_provided: false,
        };
        let out = self.enqueue_internal(host, args);
        self.run_deferred(host);
        out
    }

    // ================= pipeline =================

    pub(crate) fn enqueue_internal(&mut self, host: &mut dyn Host, a: EnqueueArgs) -> NResult<EnqueueOutcome> {
        let (Some(pkg), Some(mut n)) = (a.pkg.clone(), a.notification) else {
            return Err(NotifyError::illegal_argument(format!(
                "null not allowed: pkg={} id={} notification={}",
                a.pkg.as_deref().unwrap_or("null"),
                a.id,
                "null"
            )));
        };
        let op_pkg = a.op_pkg.clone().unwrap_or_else(|| pkg.clone());
        let caller = Caller::new(a.calling_uid, a.calling_pid);
        let user_id = self.handle_incoming_user(host, caller, a.incoming_user, "enqueueNotification", &pkg)?;

        // Can throw a SecurityException if the calling uid doesn't have permission to post as "pkg"
        let notification_uid = match self.resolve_notification_uid(host, &op_pkg, &pkg, a.calling_uid, user_id)? {
            Some(u) => u,
            None => {
                return Err(NotifyError::security(format!(
                    "Caller {}:{} trying to post for invalid pkg {} in user {}",
                    op_pkg, a.calling_uid, pkg, a.incoming_user
                )));
            }
        };

        // ForegroundService / user initiated job policy, decided up front (ActivityManager).
        let policy = host.foreground_service_policy(
            &pkg,
            a.tag.as_deref(),
            a.id,
            user_id,
            n.flags & FLAG_FOREGROUND_SERVICE != 0,
        );
        let strip_uij = !host.is_user_initiated_job_notification(&pkg, user_id, a.id);

        // Fix the notification as best we can.
        let pm_user = if user_id == USER_ALL { USER_SYSTEM } else { user_id };
        let Some(ai) = host.package_info(&pkg, pm_user) else {
            if n.is_foreground_service() {
                return Err(NotifyError::security("Invalid FGS notification"));
            }
            return Ok(EnqueueOutcome::Dropped(DropReason::FixFailed));
        };
        // NotificationManager.fixNotification (client side): apps above Lollipop MR1 need a small icon.
        if a.is_app_provided && ai.target_sdk > TARGET_SDK_LOLLIPOP_MR1 && n.small_icon.is_none() {
            return Err(NotifyError::illegal_argument(format!(
                "Invalid notification (no valid small icon): {}",
                describe(&n)
            )));
        }
        self.fix_notification(host, &mut n, &pkg, notification_uid, ai.target_sdk, policy, strip_uij);

        if policy == FgsPolicy::UpdateOnly && self.find_by_identity(&pkg, a.tag.as_deref(), a.id, user_id).is_none() {
            // not showing yet: the service lifecycle retains responsibility for it
            return Ok(EnqueueOutcome::Dropped(DropReason::UpdateOnlyNotShown));
        }

        self.usage.register_enqueued(&pkg);
        let now_wall = host.now_ms();

        // setup local book-keeping
        let channel_id = n.channel_id.clone();
        let shortcut_id = n.shortcut_id.clone();
        let channel = self.get_channel_restore_deleted(
            host,
            &pkg,
            notification_uid,
            ai.target_sdk,
            channel_id.as_deref(),
            shortcut_id.as_deref(),
        );
        let Some(channel) = channel else {
            // appNotificationsOff = !hasPermission(uid)
            let app_off = !self.notifications_enabled_for(host, &pkg, notification_uid);
            let warnings = self.cfg.always_warn_missing_channel
                || host.setting("show_notification_channel_warnings").as_deref() == Some("1");
            if !app_off && warnings {
                host.emit(Effect::DeveloperWarning {
                    uid: notification_uid,
                    text: format!(
                        "Developer warning for package \"{}\"\nFailed to post notification on channel \"{}\"\nSee log for more details",
                        pkg,
                        channel_id.as_deref().unwrap_or("null")
                    ),
                });
            }
            return Ok(EnqueueOutcome::Dropped(DropReason::NoChannel));
        };

        // fixNotificationWithChannel (api_rich_ongoing + ui_rich_ongoing): promoted ongoing notifications
        if n.has_promotable_characteristics()
            && channel.importance > IMPORTANCE_MIN
            && !is_system_reserved_channel(&channel.id)
            && host.has_permission(PERM_POST_PROMOTED_NOTIFICATIONS, notification_uid)
        {
            n.flags |= FLAG_PROMOTED_ONGOING;
        }

        let mut r = Record::new(
            &pkg,
            &op_pkg,
            notification_uid,
            a.calling_pid,
            user_id,
            a.id,
            a.tag.as_deref(),
            n,
            ai.target_sdk,
            channel,
            now_wall,
        );
        r.post_silently = a.post_silently;

        if r.data.is_fgs_or_uij() {
            let mut ch = r.channel.clone();
            let imp = r.importance;
            if (ch.user_locked_fields & USER_LOCKED_IMPORTANCE == 0 || !ch.user_visible_task_shown)
                && (imp == IMPORTANCE_MIN || imp == IMPORTANCE_NONE)
            {
                // Increase the importance of fgs/uij notifications unless the user had an opinion
                // otherwise (and the channel hasn't yet shown a fgs/uij).
                ch.importance = IMPORTANCE_LOW;
                r.set_system_importance(IMPORTANCE_LOW);
                if !ch.user_visible_task_shown {
                    ch.unlock_fields(USER_LOCKED_IMPORTANCE);
                    ch.user_visible_task_shown = true;
                }
                let has_pc = self.prefs.has_priority_channels();
                let _ = self.prefs.update_channel(&pkg, notification_uid, ai.target_sdk, ch.clone(), false, has_pc);
                // updateNotificationChannel(.., fromUser=false) clears the lock bits of the stored copy
                let stored = self
                    .prefs
                    .get_channel(&pkg, notification_uid, ai.target_sdk, Some(&ch.id), None, true, true)
                    .unwrap_or(ch);
                r.update_channel(stored);
                self.mark_dirty(host);
            } else if !ch.user_visible_task_shown
                && channel_id.as_deref().is_some_and(|c| !c.is_empty() && c != DEFAULT_CHANNEL_ID)
            {
                ch.user_visible_task_shown = true;
                if let Some(c) = self.prefs.get_or_create(&pkg, notification_uid, ai.target_sdk).channel_mut(&ch.id) {
                    c.user_visible_task_shown = true;
                }
                r.update_channel(ch);
                self.mark_dirty(host);
            }
        }

        if let Some(reason) = self.check_disqualifying_features(host, caller, &mut r, false, a.by_foreground_service)? {
            return Ok(EnqueueOutcome::Dropped(reason));
        }
        self.usage.register_accepted(&pkg, host.elapsed_ms());

        Ok(self.enqueue_and_post(host, r))
    }

    /// `resolveNotificationUid`. `Ok(None)` = package not found.
    fn resolve_notification_uid(
        &self,
        host: &dyn Host,
        op_pkg: &str,
        target_pkg: &str,
        calling_uid: i32,
        user_id: i32,
    ) -> NResult<Option<i32>> {
        let user_id = if user_id == USER_ALL { user_id_of_uid(calling_uid) } else { user_id };
        // posted from app A on behalf of app A
        if self.is_caller_same_app(host, target_pkg, calling_uid)
            && (op_pkg == target_pkg || self.is_caller_same_app(host, op_pkg, calling_uid))
        {
            return Ok(Some(calling_uid));
        }
        let Some(info) = host.package_info(target_pkg, user_id) else { return Ok(None) };
        let target_uid = info.uid;
        // posted from app A on behalf of app B
        let is_android = Caller::new(calling_uid, 0).is_system_or_phone() && op_pkg == PLATFORM_PACKAGE_NAME;
        if is_android || self.prefs.is_delegate_allowed(target_pkg, target_uid, op_pkg, calling_uid) {
            return Ok(Some(target_uid));
        }
        Err(NotifyError::security(format!(
            "Caller {op_pkg}:{calling_uid} cannot post for pkg {target_pkg} in user {user_id}"
        )))
    }

    /// `getNotificationChannelRestoreDeleted`.
    fn get_channel_restore_deleted(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        channel_id: Option<&str>,
        conversation_id: Option<&str>,
    ) -> Option<NotificationChannel> {
        if channel_id.is_some_and(is_system_reserved_channel) {
            // apps cannot post to these channels directly
            return None;
        }
        let conv = conversation_id.filter(|c| !c.is_empty());
        let mut channel = self.prefs.get_channel(pkg, uid, target_sdk, channel_id, conv, true, conv.is_some())?;
        if channel.deleted {
            if conv.is_some() && channel.conversation_id.as_deref() == conv {
                // restore a deleted conversation channel
                let has_pc = self.prefs.has_priority_channels();
                let access = self.zen.policy_access.iter().any(|p| p == pkg);
                if let Ok(o) =
                    self.prefs.create_channel(pkg, uid, target_sdk, channel.clone(), true, access, false, has_pc)
                {
                    if o.changed {
                        self.mark_dirty(host);
                    }
                }
                channel = self.prefs.get_channel(pkg, uid, target_sdk, Some(&channel.id), None, true, false)?;
            } else {
                return None;
            }
        }
        Some(channel)
    }

    /// `fixNotification` + the channel-independent part of `fixNotificationWithChannel`.
    #[allow(clippy::too_many_arguments)]
    fn fix_notification(
        &self,
        host: &dyn Host,
        n: &mut NotificationData,
        _pkg: &str,
        notification_uid: i32,
        target_sdk: i32,
        policy: FgsPolicy,
        strip_uij: bool,
    ) {
        if n.is_foreground_service() && policy == FgsPolicy::NotForegroundService {
            n.flags &= !FLAG_FOREGROUND_SERVICE;
        }
        if n.is_user_initiated_job() && strip_uij {
            n.flags &= !FLAG_USER_INITIATED_JOB;
        }
        // Remove FLAG_AUTO_CANCEL from notifications that are associated with a FGS or UIJ.
        if n.is_fgs_or_uij() {
            n.flags &= !FLAG_AUTO_CANCEL;
        }
        // Only notifications that can be non-dismissible get FLAG_NO_DISMISS (ongoing + media/call).
        if n.flags & FLAG_ONGOING_EVENT != 0 && (n.is_media_notification() || matches!(n.style, StyleKind::Call)) {
            n.flags |= FLAG_NO_DISMISS;
        } else {
            n.flags &= !FLAG_NO_DISMISS;
        }
        if host.has_permission(PERM_USE_COLORIZED_NOTIFICATIONS, notification_uid) {
            n.flags |= FLAG_CAN_COLORIZE;
        } else {
            n.flags &= !FLAG_CAN_COLORIZE;
        }
        n.flags &= !FLAG_FSI_REQUESTED_BUT_DENIED;
        n.flags &= !FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY;
        if n.full_screen_intent.is_some() {
            let can_use = target_sdk < TARGET_SDK_Q || host.has_permission(PERM_USE_FULL_SCREEN_INTENT, notification_uid);
            if !can_use {
                // makeStickyHun: the full screen intent becomes the content intent
                if host.has_requested_permission(_pkg, user_id_of_uid(notification_uid), PERM_USE_FULL_SCREEN_INTENT) {
                    n.flags |= FLAG_FSI_REQUESTED_BUT_DENIED;
                }
                if n.content_intent.is_none() {
                    n.content_intent = n.full_screen_intent;
                }
                n.full_screen_intent = None;
            }
        }
        // apps cannot set this flag
        n.flags &= !FLAG_PROMOTED_ONGOING;
        // MediaStyle without MEDIA_CONTENT_CONTROL cannot use remote device extras: those live in the
        // opaque extras bundle and are stripped by the adapter (see README).
        if matches!(n.style, StyleKind::Media | StyleKind::DecoratedMediaCustomView) && target_sdk >= TARGET_SDK_V {
            // ENFORCE_NO_CLEAR_FLAG_ON_MEDIA_NOTIFICATION
            n.flags |= FLAG_NO_CLEAR;
        }
        if n.timeout_after_ms == 0 {
            n.timeout_after_ms = NOTIFICATION_TTL_MS;
        }
        // notification_force_grouping: `Notification.fixSilentGroup`: the legacy "silent" group key
        // becomes the silent flag
        if n.group.as_deref() == Some("silent") {
            n.group = None;
            n.flags |= FLAG_SILENT;
        }
    }

    /// `checkDisqualifyingFeatures`. `Ok(Some(reason))` = silently dropped.
    fn check_disqualifying_features(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        r: &mut Record,
        is_autogroup: bool,
        by_foreground_service: bool,
    ) -> NResult<Option<DropReason>> {
        let pkg = r.pkg.clone();
        let uid = r.uid;
        let is_system_notification = Caller::new(uid, 0).is_system_or_phone() || pkg == PLATFORM_PACKAGE_NAME;
        let from_listener = self.is_listener_package(&pkg);

        // Limit the number of notifications that any given package except the android package or a
        // registered listener can enqueue. Prevents DOS attacks and deals with leaks.
        if !is_system_notification && !from_listener {
            let previous = self.find_record(&r.key).cloned();
            if previous.is_none() && host.package_info(&pkg, r.user_id.max(0)).is_some_and(|p| p.is_instant_app) {
                // Ephemeral apps are not allowed to create new notifications
                return Err(NotifyError::security(format!("Instant app {pkg} cannot create notifications")));
            }
            // Rate limit updates. Because this triggers often for progress notifications, explicitly let
            // through "important" progress updates (e.g. progress completed).
            // (flag notification_update_shedding_allow_progress_completion: on)
            if let Some(prev) = &previous {
                if prev.data.progress_state() == r.data.progress_state() && !is_autogroup {
                    let rate = self.usage.enqueue_rate(&pkg, host.elapsed_ms());
                    let max = host
                        .setting("max_notification_enqueue_rate")
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(self.cfg.max_package_enqueue_rate);
                    if rate > max {
                        self.usage.register_over_rate(&pkg);
                        return Ok(Some(DropReason::RateLimited));
                    }
                }
            }
            // Limit the number of non-fgs/uij outstanding records an app can have; autogroup summaries
            // are not counted
            if !r.data.is_fgs_or_uij() && r.original_flags & FLAG_AUTOGROUP_SUMMARY == 0 {
                let count = self.notification_count(&pkg, r.user_id, r.id, r.tag.as_deref());
                if count >= self.cfg.max_package_notifications {
                    self.usage.register_over_count(&pkg);
                    return Ok(Some(DropReason::OverCountQuota));
                }
            }
        }

        // bubble or inline reply that's immutable?
        if let Some(b) = &r.data.bubble {
            if b.intent.is_some_and(|i| i.immutable) {
                return Err(NotifyError::illegal_argument(format!(
                    "{} Not posted. PendingIntents attached to bubbles must be mutable",
                    r.key
                )));
            }
        }
        for action in &r.data.actions {
            if action.has_remote_input() && action.intent.is_some_and(|i| i.immutable) {
                return Err(NotifyError::illegal_argument(format!(
                    "{} Not posted. PendingIntents attached to actions with remote inputs must be mutable",
                    r.key
                )));
            }
        }
        if matches!(r.data.style, StyleKind::Call) {
            let has_fsi = r.data.full_screen_intent.is_some();
            let requested_fsi = r.data.flags & FLAG_FSI_REQUESTED_BUT_DENIED != 0;
            if !r.data.is_fgs_or_uij() && !has_fsi && !requested_fsi && !by_foreground_service {
                return Err(NotifyError::illegal_argument(format!(
                    "{} Not posted. CallStyle notifications must be for a foreground service or user initated job or use a fullScreenIntent.",
                    r.key
                )));
            }
        }

        // snoozed apps
        if self.snoozes.is_snoozed(r.user_id, &pkg, &r.key) {
            self.snoozes.update(r.clone());
            self.mark_dirty(host);
            return Ok(Some(DropReason::Snoozed));
        }

        // blocked apps
        let mut blocked = !self.notifications_enabled_for(host, &pkg, uid);
        blocked |= self.is_record_blocked(r);
        let call_in_progress = matches!(r.data.style, StyleKind::Call) && host.is_in_call();
        if blocked && !(r.data.is_media_notification() || call_in_progress) {
            self.usage.register_blocked(&pkg);
            return Ok(Some(DropReason::Blocked));
        }

        let now = host.now_ms();
        if r.data.has_app_provided_when && r.data.when_ms > 0 && now - r.data.when_ms > NOTIFICATION_MAX_AGE_AT_POST_MS {
            self.usage.register_too_old(&pkg);
            return Ok(Some(DropReason::TooOld));
        }
        let _ = caller;
        Ok(None)
    }

    /// `isRecordBlockedLocked`: group blocked, or channel importance NONE.
    pub(crate) fn is_record_blocked(&self, r: &Record) -> bool {
        self.prefs.is_group_blocked(&r.pkg, r.uid, r.channel.group.as_deref()) || r.importance == IMPORTANCE_NONE
    }

    /// `getNotificationCount(pkg, userId, excludedId, excludedTag)`.
    pub(crate) fn notification_count(&self, pkg: &str, user_id: i32, excluded_id: i32, excluded_tag: Option<&str>) -> usize {
        self.posted
            .iter()
            .filter(|e| {
                e.pkg == pkg
                    && e.user_id == user_id
                    && !(e.id == excluded_id && e.tag.as_deref() == excluded_tag)
            })
            .count()
    }

    // ================= enqueue + post =================

    /// `EnqueueNotificationRunnable.run` followed by `PostNotificationRunnable.run`.
    pub(crate) fn enqueue_and_post(&mut self, host: &mut dyn Host, mut r: Record) -> EnqueueOutcome {
        let old: Option<Record> = self.find_record(&r.key).cloned();
        if let Some(o) = &old {
            // Retain ranking information from previous record
            r.copy_ranking_information(o);
        }
        // TimeToLiveHelper.scheduleTimeoutLocked
        r.timeout_at_ms =
            if r.data.timeout_after_ms > 0 { Some(host.elapsed_ms() + r.data.timeout_after_ms) } else { None };

        // an app summary that was forced into an aggregate group and is posted again stays a plain child
        if let Some(o) = &old {
            let was_summary = o.original_flags & FLAG_GROUP_SUMMARY != 0;
            let was_forced = o.data.flags & FLAG_GROUP_SUMMARY == 0 && o.override_group_key.is_some();
            let not_autogroup_summary = r.data.flags & FLAG_AUTOGROUP_SUMMARY == 0 && r.data.flags & FLAG_GROUP_SUMMARY != 0;
            if (was_summary && was_forced) || (was_forced && not_autogroup_summary) {
                r.data.flags &= !FLAG_GROUP_SUMMARY;
            }
        }
        // Handle grouped notifications and bail out early if we can to avoid extracting signals.
        self.handle_grouped_notification(host, &r, old.as_ref());

        // if this is a group child, unsnooze its parent summary
        if r.is_group() && r.data.is_group_child() {
            self.repost_group_summary(host, &r.pkg.clone(), r.user_id, &r.group_key());
        }

        // ---- PostNotificationRunnable ----
        let now_wall = host.now_ms();
        // the app re-posts a summary that was removed because its children were aggregated
        if self.group_helper.is_update_for_canceled_summary(&r) {
            let g = r.group_key();
            if self.summary_by_group.get(&g).is_some_and(|k| *k == r.key) {
                self.summary_by_group.remove(&g);
            }
            return EnqueueOutcome::Dropped(DropReason::CanceledSummary);
        }
        r.hidden = host.is_package_suspended(&r.pkg, r.user_id);
        let key = r.key.clone();
        // the posted list may have changed while handling the group (children cancelled)
        let old: Option<Record> = self.find_record(&key).cloned();
        let updated;
        match &old {
            None => {
                let interruptive = self.is_visually_interruptive(None, &r);
                r.interruptive = interruptive;
                r.text_changed = interruptive;
                r.is_update = false;
                self.usage.register_posted(&r.pkg);
                *self.lives_started.entry(key.clone()).or_insert(0) += 1;
                self.posted.push(r.clone());
                updated = false;
            }
            Some(o) => {
                // Make sure we don't lose the foreground service state.
                r.data.flags |= o.data.flags & FLAG_FOREGROUND_SERVICE;
                r.is_update = true;
                let interruptive = self.is_visually_interruptive(Some(o), &r);
                r.text_changed = interruptive;
                if interruptive {
                    r.reset_ranking_time(now_wall);
                }
                self.usage.register_updated(&r.pkg);
                let i = self.find_index(&key).expect("old exists");
                self.posted[i] = r.clone();
                updated = true;
            }
        }
        // Ensure if this is a foreground service that the proper additional flags are set.
        {
            let i = self.find_index(&key).expect("just posted");
            if self.posted[i].data.flags & FLAG_FOREGROUND_SERVICE != 0 {
                self.posted[i].data.flags |= FLAG_NO_CLEAR;
            }
        }

        // Posts the notification if it has a small icon, and potentially autogroups it.
        let has_icon = self.find_record(&key).is_some_and(|r| r.data.small_icon.is_some());
        if has_icon && self.find_record(&key).is_some_and(|r| r.criticality >= 2) {
            let cur = self.find_record(&key).cloned().expect("posted");
            let changed = match &old {
                None => true,
                Some(o) => {
                    o.sbn_group() != cur.sbn_group()
                        || o.data.group != cur.data.group
                        || o.data.flags != cur.data.flags
                        || o.channel.id != cur.channel.id
                }
            };
            if changed {
                let mono = host.autogroup_summary_icon(&cur.pkg);
                let autobundled = &self.autobundled;
                let uid = cur.user_id;
                let exists = |g: &str| autobundled.contains_key(&(uid, g.to_string()));
                let (join, clear, actions) = self.group_helper.on_posted(&cur, &exists, mono);
                if clear {
                    self.set_override_group_key(&key, None);
                }
                if let Some(g) = join {
                    // the new notification joins the aggregate group before it is sorted and sent out
                    self.set_override_group_key(&key, Some(g));
                }
                self.deferred_group.extend(actions);
            }
        }
        // 3 s later app groups are re-evaluated (summary-less children, sparse groups...)
        if self.find_record(&key).is_some_and(|r| r.is_app_group()) {
            self.schedule_group_op(host, PendingGroupOp::Posted { key: key.clone() });
        }

        // extractSignals + sort
        self.extract_signals_for(host, &key);
        self.sort_posted();

        // buzz / beep / blink
        let idx = self.find_index(&key).expect("posted");
        if !self.posted[idx].hidden {
            self.buzz_beep_blink(host, &key);
        }

        let cur = self.find_record(&key).cloned().expect("posted");
        let visible = cur.visible_to_listeners();
        if visible {
            self.notify_posted(host, &cur, old.as_ref());
        } else if let Some(o) = &old {
            // not posting without small icon: a visible old version is withdrawn
            if o.visible_to_listeners() {
                self.notify_removed(host, o, REASON_ERROR);
            }
        }
        EnqueueOutcome::Posted { key, updated, visible }
    }

    /// `handleGroupedNotificationLocked`.
    fn handle_grouped_notification(&mut self, host: &mut dyn Host, r: &Record, old: Option<&Record>) {
        let group = r.group_key();
        let is_summary = r.data.is_group_summary();
        let old_group = old.map(|o| o.group_key());
        let old_is_summary = old.is_some_and(|o| o.data.is_group_summary());
        if old_is_summary {
            if let Some(g) = &old_group {
                self.summary_by_group.remove(g);
            }
        }
        if is_summary {
            self.summary_by_group.insert(group.clone(), r.key.clone());
        }
        // Clear out group children of the old notification if the update causes the group summary to
        // go away: the old one was a summary and the new one isn't, or its group key changed.
        if old_is_summary && (!is_summary || old_group.as_deref() != Some(group.as_str())) {
            let o = old.expect("old summary");
            let og = old_group.clone().expect("old group");
            self.cancel_group_children_locked(
                host,
                o.user_id,
                &o.pkg,
                false,
                &|flags| flags & (FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB) == 0,
                &og,
                REASON_APP_CANCEL,
            );
        }
    }

    pub(crate) fn set_override_group_key(&mut self, key: &str, group: Option<String>) {
        if let Some(i) = self.find_index(key) {
            self.posted[i].override_group_key = group;
        }
    }

    /// `isVisuallyInterruptive(old, r)`.
    fn is_visually_interruptive(&self, old: Option<&Record>, r: &Record) -> bool {
        // Ignore summary updates because we don't display most of the information.
        if r.is_group() && r.data.is_group_summary() {
            return false;
        }
        let Some(old) = old else { return true };
        // Ignore visual interruptions from FGS/UIJs: users consider them one 'session'.
        if r.data.is_fgs_or_uij() {
            return false;
        }
        let (o, n) = (&old.data, &r.data);
        if o.title != n.title || o.text != n.text {
            return true;
        }
        if o.progress_state() != n.progress_state() {
            return true;
        }
        if o.small_icon != n.small_icon || o.large_icon != n.large_icon {
            return true;
        }
        // Fields below are invisible to bubbles.
        if r.can_bubble() {
            return false;
        }
        // actions visibly different
        if o.actions.len() != n.actions.len()
            || o.actions.iter().zip(&n.actions).any(|(a, b)| a.title != b.title || a.remote_inputs != b.remote_inputs)
        {
            return true;
        }
        // style based
        if o.style != n.style
            || o.big_text != n.big_text
            || o.big_content_title != n.big_content_title
            || o.summary_text != n.summary_text
            || o.text_lines != n.text_lines
            || o.big_picture != n.big_picture
            || o.messaging != n.messaging
            || o.call != n.call
        {
            return true;
        }
        // remote views
        o.custom_views != n.custom_views
    }

    // ================= signals, sorting =================

    /// `RankingHelper.extractSignals` for one record: channel refresh, importance, zen interception,
    /// package priority, contact affinity.
    pub(crate) fn extract_signals_for(&mut self, host: &dyn Host, key: &str) {
        let Some(i) = self.find_index(key) else { return };
        let policy = self.zen.consolidated_policy(self.prefs.has_priority_channels());
        let now = host.now_ms();
        let mut r = self.posted[i].clone();
        self.extract_into(host, &mut r, &policy, now);
        self.posted[i] = r;
    }

    fn extract_into(&mut self, host: &dyn Host, r: &mut Record, policy: &Policy, now: i64) {
        // NotificationChannelExtractor: re-read the channel so settings changes apply
        let target_sdk = r.target_sdk;
        if let Some(ch) = self.prefs.get_channel(&r.pkg, r.uid, target_sdk, Some(&r.channel.id), None, true, true) {
            if ch != r.channel {
                r.channel = ch;
            }
        }
        r.recalculate_importance();
        // PriorityExtractor
        r.package_priority = if r.channel.bypass_dnd { PRIORITY_MAX } else { PRIORITY_DEFAULT };
        r.criticality = 2;
        r.contact_affinity = host.contact_affinity(r.user_id, &r.data.people);
        // ZenModeExtractor
        r.intercepted = self.zen.should_intercept(policy, r, host, now);
        r.suppressed_visual_effects = if r.intercepted { policy.suppressed_visual_effects } else { 0 };
    }

    /// Re-extract the signals of every posted notification and sort. Returns nothing: callers use
    /// `notify_ranking_changed` for the diff.
    pub(crate) fn resort_all(&mut self, host: &dyn Host) {
        let policy = self.zen.consolidated_policy(self.prefs.has_priority_channels());
        let now = host.now_ms();
        let mut list = std::mem::take(&mut self.posted);
        for r in list.iter_mut() {
            self.extract_into(host, r, &policy, now);
        }
        self.posted = list;
        self.sort_posted();
    }

    pub(crate) fn sort_posted(&mut self) {
        crate::ranking::sort(&mut self.posted, self.cfg.ranking_mode);
    }

    /// `handleRankingSort`: re-extract, sort, and tell listeners whose view changed.
    pub(crate) fn handle_ranking_sort(&mut self, host: &mut dyn Host) {
        self.resort_all(host);
        self.notify_ranking_changed(host);
    }

    // ================= attention (sound / vibration / light) =================

    /// `NotificationAttentionHelper.buzzBeepBlinkLocked`, reduced to the decisions that matter for the
    /// shell: whether to alert and with what. Emits at most one [`Effect::Alert`].
    fn buzz_beep_blink(&mut self, host: &mut dyn Host, key: &str) {
        let Some(i) = self.find_index(key) else { return };
        let now = host.elapsed_ms();
        let above_threshold = self.posted[i].importance >= IMPORTANCE_DEFAULT;
        let for_current_user = self.posted[i].user_id == USER_SYSTEM || self.posted[i].user_id == USER_ALL;
        let mut sound = None;
        let mut vibrate = None;
        let mut light = None;
        let mut was_beep = self.sound_key.as_deref() == Some(key);
        let mut was_buzz = self.vibrate_key.as_deref() == Some(key);
        let mut has_valid_sound = false;
        let mut has_valid_vibrate = false;
        let in_call = host.is_in_call();

        if above_threshold && for_current_user {
            let r = &self.posted[i];
            sound = r.sound();
            vibrate = r.vibration();
            has_valid_sound = sound.is_some();
            has_valid_vibrate = vibrate.is_some();
            let audible = has_valid_sound || has_valid_vibrate;
            let muted = self.should_mute(host, i, audible, now);
            if muted {
                if self.posted[i].data.flags & FLAG_INSISTENT != 0 {
                    has_valid_sound = false;
                    has_valid_vibrate = false;
                }
                sound = None;
                vibrate = None;
            } else {
                if has_valid_sound {
                    self.sound_key = Some(key.to_string());
                    was_beep = false;
                }
                if has_valid_vibrate && !in_call {
                    self.vibrate_key = Some(key.to_string());
                    was_buzz = false;
                } else {
                    vibrate = None;
                }
            }
            // light
            let r = &self.posted[i];
            let lights_suppressed =
                r.intercepted && r.suppressed_visual_effects & SUPPRESSED_EFFECT_LIGHTS != 0;
            let silent_update = r.is_update && r.data.flags & FLAG_ONLY_ALERT_ONCE != 0;
            if r.light().is_some()
                && !lights_suppressed
                && !silent_update
                && self.listener_hints & (HINT_HOST_DISABLE_EFFECTS | HINT_HOST_DISABLE_NOTIFICATION_EFFECTS) == 0
                && !r.data.suppress_alerting_due_to_grouping()
            {
                light = r.light();
            }
        }
        // If a notification is updated to remove the actively playing sound or vibrate, cancel it
        if was_beep && !has_valid_sound {
            self.sound_key = None;
            host.emit(Effect::ClearAlert { key: key.to_string() });
        }
        if was_buzz && !has_valid_vibrate {
            self.vibrate_key = None;
            host.emit(Effect::ClearAlert { key: key.to_string() });
        }
        let blink = light.is_some();
        self.lights.retain(|k| k != key);
        if blink {
            self.lights.push(key.to_string());
        }
        if sound.is_some() || vibrate.is_some() || light.is_some() {
            let r = &self.posted[i];
            let mut alert = r.alert(in_call);
            alert.sound = sound.clone();
            alert.vibrate = vibrate.clone();
            alert.light = light;
            let buzz_or_beep = sound.is_some() || vibrate.is_some();
            let rc = self.posted[i].clone();
            let nowm = host.now_ms();
            let polite_on = self.polite.enabled_for(host, &rc);
            if polite_on {
                alert.volume = self.polite.volume(host, &rc, nowm);
            }
            host.emit(Effect::Alert(alert));
            if buzz_or_beep {
                if polite_on {
                    // update the last alert time of the channel
                    self.polite.set_last(host, &rc, nowm);
                }
                let r = &mut self.posted[i];
                r.last_audibly_alerted_ms = nowm;
                // a summary or a bubble is not interruptive
                if !(r.is_group() && r.data.is_group_summary()) {
                    r.interruptive = true;
                    r.reset_ranking_time(nowm);
                }
            }
        }
    }

    /// `shouldMuteNotificationLocked`: true if the audible alert must not play.
    fn should_mute(&mut self, host: &dyn Host, i: usize, audible: bool, now: i64) -> bool {
        if !audible {
            return true; // MUTE_REASON_NOT_AUDIBLE
        }
        let r = &self.posted[i];
        if r.is_update && r.data.flags & FLAG_ONLY_ALERT_ONCE != 0 {
            return true; // silent update
        }
        if r.post_silently {
            return true;
        }
        if self.listener_hints & (HINT_HOST_DISABLE_EFFECTS | HINT_HOST_DISABLE_NOTIFICATION_EFFECTS) != 0 {
            return true; // listener hint
        }
        if r.intercepted {
            return true; // DND
        }
        if r.is_group() && r.data.suppress_alerting_due_to_grouping() {
            return true;
        }
        if r.data.flags & FLAG_SILENT != 0 {
            return true;
        }
        let pkg = r.pkg.clone();
        if self.usage.is_alert_rate_limited(&pkg, now) {
            return true;
        }
        // polite notifications (cooldown): an alerting notification is about to play
        let r = self.posted[i].clone();
        let wall = host.now_ms();
        if self.polite.enabled_for(host, &r) {
            let insistent_update = self.sound_key.as_deref() == Some(r.key.as_str())
                && r.data.flags & FLAG_INSISTENT != 0
                && r.audio_usage() == USAGE_NOTIFICATION_RINGTONE;
            if !insistent_update {
                self.polite.on_posted(host, &r, wall);
            }
            if !insistent_update && self.polite.state(host, &r, wall) == crate::polite::POLITE_STATE_MUTED {
                return true; // MUTE_REASON_COOLDOWN
            }
        }
        false
    }

    pub(crate) fn clear_effects_for(&mut self, host: &mut dyn Host, key: &str) {
        let mut cleared = false;
        if self.sound_key.as_deref() == Some(key) {
            self.sound_key = None;
            cleared = true;
        }
        if self.vibrate_key.as_deref() == Some(key) {
            self.vibrate_key = None;
            cleared = true;
        }
        if let Some(p) = self.lights.iter().position(|k| k == key) {
            self.lights.remove(p);
            cleared = true;
        }
        if cleared {
            host.emit(Effect::ClearAlert { key: key.to_string() });
        }
    }

    // ================= autogroup =================

    /// Queue a delayed group evaluation (`postDelayed(.., key, DELAY_FORCE_REGROUP_TIME)`).
    pub(crate) fn schedule_group_op(&mut self, host: &dyn Host, op: PendingGroupOp) {
        let due = host.elapsed_ms() + crate::group::DELAY_FORCE_REGROUP_TIME_MS;
        self.pending_group_ops.retain(|(_, o)| *o != op);
        self.pending_group_ops.push((due, op));
    }

    /// Run the delayed group evaluations that are due (called by `tick`).
    pub(crate) fn run_due_group_ops(&mut self, host: &mut dyn Host) {
        let now = host.elapsed_ms();
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_group_ops).into_iter().partition(|(t, _)| *t <= now);
        self.pending_group_ops = rest;
        for (_, op) in due {
            match op {
                PendingGroupOp::Posted { key } => {
                    if let Some(r) = self.find_record(&key).cloned() {
                        let mono = host.autogroup_summary_icon(&r.pkg);
                        let actions = self.group_helper.on_posted_with_delay(&r, &self.posted, &self.summary_by_group, mono);
                        self.deferred_group.extend(actions);
                    }
                }
                PendingGroupOp::GroupedRemoved { summary_key } => {
                    if let Some(r) = self.find_record(&summary_key).cloned() {
                        let mono = host.autogroup_summary_icon(&r.pkg);
                        let actions = self.group_helper.on_grouped_removed_with_delay(&r, &self.posted, &self.summary_by_group, mono);
                        self.deferred_group.extend(actions);
                    }
                }
                PendingGroupOp::ChannelUpdated { user_id, pkg, channel_id } => {
                    let mono = host.autogroup_summary_icon(&pkg);
                    let autobundled = &self.autobundled;
                    let exists = |g: &str| autobundled.contains_key(&(user_id, g.to_string()));
                    let actions = self.group_helper.on_channel_updated(user_id, &pkg, &channel_id, &self.posted, &exists, mono);
                    self.deferred_group.extend(actions);
                }
            }
        }
        self.run_deferred(host);
    }

    /// Execute group decisions queued during the call (Android: `mHandler.post`).
    pub(crate) fn run_deferred(&mut self, host: &mut dyn Host) {
        let mut guard = 0;
        let mut need_sort = false;
        while !self.deferred_group.is_empty() {
            guard += 1;
            if guard > 10_000 {
                break; // defensive: never loop forever
            }
            let a = self.deferred_group.remove(0);
            match a {
                GroupAction::AddSummary { user_id, pkg, triggering_key, group, summary_id, attrs } => {
                    self.create_autogroup_summary(host, user_id, &pkg, &triggering_key, &group, summary_id, attrs);
                }
                GroupAction::UpdateSummary { user_id, pkg, group, attrs } => {
                    self.update_autogroup_summary(host, user_id, &pkg, &group, attrs);
                }
                GroupAction::RemoveSummary { user_id, pkg, group } => {
                    self.clear_autogroup_summary(host, user_id, &pkg, &group);
                }
                GroupAction::AddAutoGroup { key, group } => {
                    if self.group_helper.is_member(&key, &group) && self.add_autogroup_key(host, &key, &group) {
                        need_sort = true;
                    }
                }
                GroupAction::RemoveAutoGroup { key } => {
                    if let Some(i) = self.find_index(&key) {
                        if self.posted[i].override_group_key.is_some() {
                            self.posted[i].override_group_key = None;
                            need_sort = true;
                        }
                    }
                }
                GroupAction::RemoveAppSummary { key } => {
                    if self.convert_summary_to_notification(&key) {
                        if let Some(i) = self.find_index(&key) {
                            let r = self.posted.remove(i);
                            self.cancel_record_locked(host, r, false, REASON_GROUP_OPTIMIZATION, true);
                        }
                    }
                }
                GroupAction::SendSummaryDelete { pkg, intent } => {
                    host.emit(Effect::SendPendingIntent { intent, package: pkg, kind: crate::host::IntentKind::Delete });
                }
                GroupAction::CheckCanceledCache { user_id, pkg, group, send_delete } => {
                    let more = self.group_helper.check_canceled_cache(user_id, &pkg, &group, send_delete, &self.posted);
                    self.deferred_group.extend(more);
                }
                GroupAction::SummaryLost { user_id, pkg, group } => {
                    let mono = host.autogroup_summary_icon(&pkg);
                    // decide before anything else queued behind it
                    let more = self.group_helper.on_summary_lost(user_id, &pkg, &group, mono);
                    for (i, a) in more.into_iter().enumerate() {
                        self.deferred_group.insert(i, a);
                    }
                    need_sort = true;
                }
            }
        }
        if need_sort {
            self.handle_ranking_sort(host);
        }
    }

    /// `convertSummaryToNotificationLocked`: an app summary becomes a plain notification.
    fn convert_summary_to_notification(&mut self, key: &str) -> bool {
        let Some(i) = self.find_index(key) else { return false };
        let r = &self.posted[i];
        if !(r.is_app_group() && r.data.is_group_summary()) {
            return false;
        }
        let old_group = r.group_key();
        let orig = r.original_flags;
        if self.summary_by_group.get(&old_group).is_some_and(|k| k == key) {
            self.summary_by_group.remove(&old_group);
        }
        self.posted[i].data.flags = orig & !FLAG_GROUP_SUMMARY;
        true
    }

    /// `addAutogroupKeyLocked`: returns whether a re-sort is needed.
    fn add_autogroup_key(&mut self, host: &mut dyn Host, key: &str, group: &str) -> bool {
        // convertSummaryToNotificationLocked(key): an app summary joining an aggregate group is demoted
        self.convert_summary_to_notification(key);
        let Some(i) = self.find_index(key) else { return false };
        if self.posted[i].override_group_key.is_some() {
            return false;
        }
        let app_group = self.posted[i].is_app_group();
        self.posted[i].override_group_key = Some(group.to_string());
        if app_group {
            // forced-grouped app children are silent
            self.posted[i].data.flags |= FLAG_SILENT;
            let r = self.posted[i].clone();
            self.notify_posted(host, &r, Some(&r));
        }
        true
    }

    /// `createAutoGroupSummary` + enqueue.
    #[allow(clippy::too_many_arguments)]
    fn create_autogroup_summary(&mut self, host: &mut dyn Host, user_id: i32, pkg: &str, triggering_key: &str, group: &str, summary_id: i32, attrs: Attrs) {
        let Some(trigger) = self.find_record(triggering_key).cloned() else {
            // The notification could have been cancelled already; a successive post makes a summary if needed.
            return;
        };
        let _ = user_id;
        let user_id = trigger.user_id;
        if self.autobundled.contains_key(&(user_id, group.to_string())) {
            return;
        }
        let channel = self
            .prefs
            .get_channel(pkg, trigger.uid, trigger.target_sdk, Some(&attrs.channel_id), None, true, false)
            .unwrap_or_else(|| trigger.channel.clone());
        let data = NotificationData {
            flags: attrs.flags,
            small_icon: attrs.icon,
            color: attrs.color,
            visibility: attrs.visibility,
            group: Some(group.to_string()),
            group_alert_behavior: attrs.group_alert,
            channel_id: Some(attrs.channel_id.clone()),
            when_ms: host.now_ms(),
            ..Default::default()
        };
        let mut s = Record::new(
            pkg,
            &trigger.op_pkg,
            trigger.uid,
            trigger.initial_pid,
            user_id,
            summary_id,
            Some(group),
            data,
            trigger.target_sdk,
            channel,
            host.now_ms(),
        );
        s.override_group_key = Some(group.to_string());
        s.key = Record::autogroup_summary_key(user_id, pkg, summary_id, group, trigger.uid, group);
        match self.check_disqualifying_features(host, Caller::new(SYSTEM_UID, 0), &mut s, true, false) {
            Ok(None) => {}
            _ => return,
        }
        self.autobundled.insert((user_id, group.to_string()), s.key.clone());
        let _ = self.enqueue_and_post(host, s);
    }

    /// `updateAutobundledSummaryLocked`.
    fn update_autogroup_summary(&mut self, host: &mut dyn Host, user_id: i32, pkg: &str, group: &str, attrs: Attrs) {
        let Some(skey) = self.autobundled.get(&(user_id, group.to_string())).cloned() else {
            // the summary was removed after this update was decided (actions are deferred): members
            // that remain need a new one, or must be released
            self.deferred_group.insert(0, GroupAction::SummaryLost { user_id, pkg: pkg.to_string(), group: group.to_string() });
            return;
        };
        let Some(s) = self.find_record(&skey).cloned() else { return };
        let old_flags = s.data.flags;
        let mut new_flags = if attrs.flags != -1 { attrs.flags } else { old_flags };
        let mut attributes_updated = attrs.icon != s.data.small_icon
            || attrs.color != s.data.color
            || attrs.visibility != s.data.visibility
            || attrs.group_alert != s.data.group_alert_behavior;
        new_flags |= FLAG_SILENT;
        let mut s = s;
        if s.channel.id != attrs.channel_id {
            if let Some(ch) = self.prefs.get_channel(pkg, s.uid, s.target_sdk, Some(&attrs.channel_id), None, true, false) {
                s.update_channel(ch);
                attributes_updated = true;
            }
        }
        if old_flags != new_flags || attributes_updated {
            s.data.flags = new_flags;
            s.data.small_icon = attrs.icon;
            s.data.color = attrs.color;
            s.data.visibility = attrs.visibility;
            s.data.group_alert_behavior = attrs.group_alert;
            let _ = self.enqueue_and_post(host, s);
        }
    }

    /// `clearAutogroupSummaryLocked`: cancel the fake summary (reason `UNAUTOBUNDLED`).
    fn clear_autogroup_summary(&mut self, host: &mut dyn Host, user_id: i32, _pkg: &str, group: &str) {
        let Some(skey) = self.autobundled.remove(&(user_id, group.to_string())) else { return };
        if let Some(i) = self.find_index(&skey) {
            let r = self.posted.remove(i);
            self.cancel_record_locked(host, r, false, REASON_UNAUTOBUNDLED, true);
        }
    }
}
