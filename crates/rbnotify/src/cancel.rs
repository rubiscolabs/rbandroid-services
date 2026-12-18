//! Cancelling, clearing, snoozing and time-driven removal.
//!
//! Mirrors `cancelNotificationLocked`, `CancelNotificationRunnable`, `cancelAllNotificationsInt`,
//! `cancelAllLocked`, `cancelGroupChildrenLocked`, `SnoozeNotificationRunnable`, the
//! `NotificationDelegate` callbacks the status bar uses (click / clear / clear all) and the
//! listener cancel calls. Every path that removes a posted notification goes through
//! [`NotificationService::cancel_record_locked`], which is what guarantees "removed exactly once,
//! with a reason".

use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::host::{Caller, Effect, Host, IntentKind, ListenerId};
use crate::record::Record;
use crate::service::{ArchiveEntry, NotificationService, Removal};

impl NotificationService {
    // ================= core removal =================

    /// `cancelNotificationLocked`: bookkeeping for a record that has *already been removed* from the
    /// posted list.
    pub(crate) fn cancel_record_locked(
        &mut self,
        host: &mut dyn Host,
        r: Record,
        send_delete: bool,
        reason: i32,
        was_posted: bool,
    ) {
        // tell the app
        if send_delete {
            if let Some(di) = r.data.delete_intent {
                host.emit(Effect::SendPendingIntent { intent: di, package: r.pkg.clone(), kind: IntentKind::Delete });
            }
        }
        // Only cancel these if this notification actually got to be posted.
        if was_posted {
            if r.data.small_icon.is_some() {
                self.notify_removed(host, &r, reason);
                // GroupHelper.onNotificationRemoved (async in Android)
                let mono = host.autogroup_summary_icon(&r.pkg);
                let actions = self.group_helper.on_removed(&r, reason != REASON_SNOOZED, send_delete, mono);
                self.deferred_group.extend(actions);
                // pending delayed evaluations of this notification are void
                self.pending_group_ops.retain(|(_, op)| match op {
                    crate::group::PendingGroupOp::Posted { key } => *key != r.key,
                    crate::group::PendingGroupOp::GroupedRemoved { summary_key } => *summary_key != r.key,
                    _ => true,
                });
                // the (app) summary of its group is re-evaluated in 3 s: it may have lost its children
                let gk = r.group_key();
                if let Some(sk) = self.summary_by_group.get(&gk).cloned() {
                    let aggregated = self.find_record(&sk).is_some_and(|s| s.original_flags & FLAG_AUTOGROUP_SUMMARY != 0);
                    if sk != r.key && !aggregated && self.find_record(&sk).is_some() {
                        self.schedule_group_op(host, crate::group::PendingGroupOp::GroupedRemoved { summary_key: sk });
                    }
                }
            }
            self.clear_effects_for(host, &r.key);
        }
        // the call ended: remember who called (repeat callers)
        if r.data.is_category(CATEGORY_CALL) && !r.data.people.is_empty() {
            self.zen.record_call(&r.data.people, host.now_ms());
        }
        // a lost autogroup summary must not leave orphaned children behind
        if r.is_autogroup_summary() && reason != REASON_UNAUTOBUNDLED {
            self.deferred_group.push(crate::group::GroupAction::SummaryLost {
                user_id: r.user_id,
                pkg: r.pkg.clone(),
                group: r.group_key(),
            });
        }
        // usage stats
        match reason {
            REASON_CANCEL | REASON_CANCEL_ALL | REASON_LISTENER_CANCEL | REASON_LISTENER_CANCEL_ALL | REASON_BUNDLE_DISMISSED => {
                self.usage.register_dismissed(&r.pkg)
            }
            REASON_APP_CANCEL | REASON_APP_CANCEL_ALL => self.usage.register_removed_by_app(&r.pkg),
            _ => {}
        }
        let group_key = r.group_key();
        if self.summary_by_group.get(&group_key).is_some_and(|k| *k == r.key) {
            self.summary_by_group.remove(&group_key);
        }
        if self.autobundled.get(&(r.user_id, group_key.clone())).is_some_and(|k| *k == r.key) {
            self.autobundled.remove(&(r.user_id, group_key.clone()));
        }
        // Save it for users of getHistoricalNotifications(), unless the whole channel was deleted
        if reason != REASON_CHANNEL_REMOVED {
            self.archive.push_back(ArchiveEntry { notification: r.to_shell(), reason });
            while self.archive.len() > self.cfg.archive_size {
                self.archive.pop_front();
            }
        }
        if was_posted {
            self.removals.push(Removal { key: r.key.clone(), reason });
        }
    }

    /// `CancelNotificationRunnable.run`: cancel one notification if it has all of `must_have` flags and
    /// none of `must_not_have`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cancel_notification(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        tag: Option<&str>,
        id: i32,
        must_have: i32,
        must_not_have: i32,
        send_delete: bool,
        user_id: i32,
        reason: i32,
    ) {
        match self.find_by_identity(pkg, tag, id, user_id) {
            Some(i) => {
                let r = self.posted[i].clone();
                if reason == REASON_CLICK {
                    self.usage.register_clicked(&r.pkg);
                }
                if r.data.flags & must_have != must_have {
                    return;
                }
                if r.data.flags & must_not_have != 0 {
                    // cancellation is prevented: a lifetime extended notification is shown to system UI again
                    self.maybe_notify_system_ui_lifetime_extended(host, &r.key);
                    return;
                }
                let children_ok = move |flags: i32| -> bool {
                    if matches!(reason, REASON_CANCEL | REASON_CLICK | REASON_CANCEL_ALL | REASON_BUNDLE_DISMISSED) {
                        // Bubbled children get to stick around if the summary was manually cancelled
                        if flags & FLAG_BUBBLE != 0 {
                            return false;
                        }
                    } else if reason == REASON_APP_CANCEL && flags & (FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB) != 0 {
                        return false;
                    }
                    flags & must_not_have == 0
                };
                self.posted.remove(i);
                self.cancel_record_locked(host, r.clone(), send_delete, reason, true);
                if r.data.is_group_summary() {
                    let gk = r.group_key();
                    self.cancel_group_children_locked(host, r.user_id, &r.pkg, send_delete, &children_ok, &gk, reason);
                }
            }
            None => {
                // No notification was found: maybe it was a summary removed by forced grouping
                // (notification_force_group_singletons)
                if let Some(orig) = self.group_helper.take_canceled_summary(pkg, tag, id, user_id) {
                    let children_ok = move |flags: i32| -> bool {
                        if matches!(reason, REASON_CANCEL | REASON_CLICK | REASON_CANCEL_ALL | REASON_BUNDLE_DISMISSED)
                            && flags & FLAG_BUBBLE != 0
                        {
                            return false;
                        }
                        flags & (FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY) == 0
                    };
                    for i in (0..self.posted.len()).rev() {
                        let c = &self.posted[i];
                        if c.user_id == user_id
                            && c.pkg == pkg
                            && c.is_group()
                            && !c.data.is_group_summary()
                            && c.data.group.as_deref() == Some(orig.as_str())
                            && children_ok(c.data.flags)
                        {
                            let c = self.posted.remove(i);
                            self.cancel_record_locked(host, c, false, REASON_GROUP_SUMMARY_CANCELED, true);
                        }
                    }
                }
                // No notification was found, assume that it is snoozed and cancel it.
                if reason != REASON_SNOOZED && self.snoozes.cancel(user_id, pkg, tag, id) {
                    self.mark_dirty(host);
                }
            }
        }
    }

    /// `maybeNotifySystemUiListenerLifetimeExtendedLocked`: the app tried to cancel a notification that
    /// the user replied to; the shell is told again (silently, to system UI only) so it can show the
    /// reply state, and the notification stays.
    pub(crate) fn maybe_notify_system_ui_lifetime_extended(&mut self, host: &mut dyn Host, key: &str) {
        let Some(i) = self.find_index(key) else { return };
        let r = &self.posted[i];
        if r.data.flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY == 0 || r.canceled_after_lifetime_extension {
            return;
        }
        let mut rec = r.clone();
        // marked so that it is not updated again if the app cancels multiple times
        rec.canceled_after_lifetime_extension = true;
        let saved_silently = rec.post_silently;
        let saved_once = rec.data.flags & FLAG_ONLY_ALERT_ONCE != 0;
        // lifetime extended notifications don't need to alert on new state change
        rec.post_silently = true;
        rec.data.flags |= FLAG_ONLY_ALERT_ONCE;
        self.notify_privileged_only = true;
        let _ = self.enqueue_and_post(host, rec);
        self.notify_privileged_only = false;
        if let Some(i) = self.find_index(key) {
            self.posted[i].post_silently = saved_silently;
            if !saved_once {
                self.posted[i].data.flags &= !FLAG_ONLY_ALERT_ONCE;
            }
        }
    }

    /// `cancelGroupChildrenLocked`: cancel the children of `group_key` (reason
    /// `REASON_GROUP_SUMMARY_CANCELED`) whose flags pass `flag_checker`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cancel_group_children_locked(
        &mut self,
        host: &mut dyn Host,
        user_id: i32,
        pkg: &str,
        send_delete: bool,
        flag_checker: &dyn Fn(i32) -> bool,
        group_key: &str,
        reason: i32,
    ) {
        for i in (0..self.posted.len()).rev() {
            let child = &self.posted[i];
            let is_child = child.user_id == user_id
                && child.pkg == pkg
                && child.is_group()
                && !child.data.is_group_summary()
                && child.group_key() == group_key;
            // certain notifications are promoted out of their group and are not cancelled with it
            let promoted_out = child.channel.is_important_conversation() || child.data.is_promoted_ongoing();
            if is_child && flag_checker(child.data.flags) && (!promoted_out || reason != REASON_CANCEL) {
                let c = self.posted.remove(i);
                self.cancel_record_locked(host, c, send_delete, REASON_GROUP_SUMMARY_CANCELED, true);
            }
        }
    }

    /// `cancelAllNotificationsByListLocked` on the posted list.
    #[allow(clippy::too_many_arguments)]
    fn cancel_all_by_list(
        &mut self,
        host: &mut dyn Host,
        pkg: Option<&str>,
        null_pkg_indicates_user_switch: bool,
        channel_id: Option<&str>,
        flag_checker: &dyn Fn(i32) -> bool,
        include_current_profiles: bool,
        user_id: i32,
        send_delete: bool,
        reason: i32,
    ) {
        let mut children: Vec<String> = Vec::new();
        for i in (0..self.posted.len()).rev() {
            let r = &self.posted[i];
            let user_ok = if include_current_profiles {
                Self::matches_user(r, user_id, false) || r.user_id == USER_SYSTEM
            } else {
                Self::matches_user(r, user_id, false)
            };
            if !user_ok {
                continue;
            }
            // Don't remove notifications to all, if there's no package name specified
            if null_pkg_indicates_user_switch && pkg.is_none() && r.user_id == USER_ALL {
                continue;
            }
            if !flag_checker(r.data.flags) {
                continue;
            }
            if pkg.is_some_and(|p| r.pkg != p) {
                continue;
            }
            if channel_id.is_some_and(|c| r.channel.id != c) {
                continue;
            }
            if r.is_group() && r.data.is_group_child() {
                children.push(r.key.clone());
                continue;
            }
            let r = self.posted.remove(i);
            self.cancel_record_locked(host, r, send_delete, reason, true);
        }
        for i in (0..self.posted.len()).rev() {
            if children.contains(&self.posted[i].key) {
                let r = self.posted.remove(i);
                self.cancel_record_locked(host, r, send_delete, reason, true);
            }
        }
    }

    /// `cancelAllNotificationsInt`: all notifications of a package (and optionally one channel) with
    /// the flag constraints.
    pub(crate) fn cancel_all_notifications_int(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        channel_id: Option<&str>,
        must_have: i32,
        must_not_have: i32,
        user_id: i32,
        reason: i32,
    ) {
        let checker = move |flags: i32| flags & must_have == must_have && flags & must_not_have == 0;
        self.cancel_all_by_list(host, Some(pkg), true, channel_id, &checker, false, user_id, false, reason);
        self.snoozes.cancel_package(user_id, pkg);
        self.run_deferred(host);
    }

    /// `cancelAllLocked`: everything of a user (the "clear all" of the shell or a listener).
    pub(crate) fn cancel_all_locked(
        &mut self,
        host: &mut dyn Host,
        user_id: i32,
        reason: i32,
        include_current_profiles: bool,
        must_not_have: i32,
    ) {
        let checker = move |flags: i32| {
            let mut check = must_not_have;
            if reason == REASON_LISTENER_CANCEL_ALL || reason == REASON_CANCEL_ALL {
                check |= FLAG_BUBBLE;
            }
            flags & check == 0
        };
        self.cancel_all_by_list(host, None, false, None, &checker, include_current_profiles, user_id, true, reason);
        self.snoozes.cancel_user(user_id);
        self.run_deferred(host);
    }

    // ================= binder: app side =================

    /// `INotificationManager.cancelNotificationWithTag(pkg, opPkg, tag, id, userId)`.
    ///
    /// Apps cannot cancel foreground-service, user-initiated-job or autogroup-summary notifications;
    /// the system can cancel anything.
    pub fn cancel_notification_with_tag(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        op_pkg: &str,
        tag: Option<&str>,
        id: i32,
        user_id: i32,
    ) -> NResult<()> {
        let must_not_have = if caller.is_system_or_phone() {
            0
        } else {
            FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB | FLAG_AUTOGROUP_SUMMARY | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY
        };
        let user_id = self.handle_incoming_user(host, caller, user_id, "cancelNotificationWithTag", pkg)?;
        let uid = {
            // ensure opPkg is a delegate if it does not match pkg
            let u = if user_id == USER_ALL { user_id_of_uid(caller.uid) } else { user_id };
            if self.is_caller_same_app(host, pkg, caller.uid) && (op_pkg == pkg || self.is_caller_same_app(host, op_pkg, caller.uid)) {
                Some(caller.uid)
            } else if let Some(info) = host.package_info(pkg, u) {
                if (caller.is_system_or_phone() && op_pkg == PLATFORM_PACKAGE_NAME)
                    || self.prefs.is_delegate_allowed(pkg, info.uid, op_pkg, caller.uid)
                {
                    Some(info.uid)
                } else {
                    return Err(NotifyError::security(format!(
                        "Caller {op_pkg}:{} cannot post for pkg {pkg} in user {u}",
                        caller.uid
                    )));
                }
            } else {
                None
            }
        };
        if uid.is_none() {
            return Ok(()); // nonexistent package: nothing posted
        }
        // The notification of a running foreground service cannot be cancelled by an app, even when
        // the flag bookkeeping lags behind the activity manager.
        if !caller.is_system_or_phone() && host.is_foreground_service_notification(pkg, user_id, tag, id) {
            return Ok(());
        }
        // if opPkg is not the same as pkg, make sure the notification was posted by opPkg
        if pkg != op_pkg {
            if let Some(i) = self.find_by_identity(pkg, tag, id, user_id) {
                if self.posted[i].op_pkg != op_pkg {
                    return Err(NotifyError::security(format!(
                        "{op_pkg} does not have permission to cancel a notification they did not post {} {id}",
                        tag.unwrap_or("null")
                    )));
                }
            }
        }
        self.cancel_notification(host, pkg, tag, id, 0, must_not_have, false, user_id, REASON_APP_CANCEL);
        self.run_deferred(host);
        Ok(())
    }

    /// `INotificationManager.cancelAllNotifications(pkg, userId)`: not foreground-service notifications.
    pub fn cancel_all_notifications(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, user_id: i32) -> NResult<()> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let user_id = self.handle_incoming_user(host, caller, user_id, "cancelAllNotifications", pkg)?;
        self.cancel_all_notifications_int(
            host,
            pkg,
            None,
            0,
            FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY,
            user_id,
            REASON_APP_CANCEL_ALL,
        );
        // cancellation that was prevented by lifetime extension is reported to system UI
        let keys: Vec<String> =
            self.posted.iter().filter(|r| r.pkg == pkg && r.data.flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY != 0).map(|r| r.key.clone()).collect();
        for k in keys {
            self.maybe_notify_system_ui_lifetime_extended(host, &k);
        }
        self.run_deferred(host);
        Ok(())
    }

    /// `NotificationManagerInternal.removeForegroundServiceFlagFromNotification`: the service stopped
    /// being foreground, the notification stays but becomes an ordinary one.
    pub fn remove_foreground_service_flag(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, id: i32, user_id: i32) -> NResult<()> {
        self.check_caller_is_system(caller)?;
        self.remove_flag_from_notification(host, pkg, id, user_id, FLAG_FOREGROUND_SERVICE);
        Ok(())
    }

    /// `removeUserInitiatedJobFlagFromNotification`.
    pub fn remove_user_initiated_job_flag(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, id: i32, user_id: i32) -> NResult<()> {
        self.check_caller_is_system(caller)?;
        self.remove_flag_from_notification(host, pkg, id, user_id, FLAG_USER_INITIATED_JOB);
        Ok(())
    }

    fn remove_flag_from_notification(&mut self, host: &mut dyn Host, pkg: &str, id: i32, user_id: i32, flag: i32) {
        let count = self.posted.iter().filter(|r| r.pkg == pkg && r.user_id == user_id).count();
        if count > self.cfg.max_package_notifications {
            self.usage.register_over_count(pkg);
            if let Some(i) = self.find_by_identity(pkg, None, id, user_id) {
                let r = self.posted.remove(i);
                self.cancel_record_locked(host, r, false, REASON_APP_CANCEL, true);
            }
        } else if let Some(i) = self.find_by_identity(pkg, None, id, user_id) {
            // if posted notification exists, strip its flag and tell listeners
            let orig = self.posted[i].original_flags;
            self.posted[i].data.flags = orig & !flag;
            let r = self.posted[i].clone();
            self.sort_posted();
            self.notify_posted(host, &r, Some(&r));
        }
        self.run_deferred(host);
    }

    // ================= NotificationDelegate (the shell's status bar) =================

    /// `NotificationDelegate.onNotificationClick`: the user tapped the notification (the shell sends the
    /// content intent itself). Auto-cancel notifications are cancelled (never FGS/UIJ/bubble ones).
    pub fn notification_clicked(&mut self, host: &mut dyn Host, caller: Caller, key: &str) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationClick")?;
        let Some(r) = self.find_record(key).cloned() else { return Ok(()) };
        // lifetime extended notifications are cancelled on click regardless of AUTO_CANCEL;
        // otherwise only FLAG_AUTO_CANCEL notifications
        let must_have = if r.data.flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY != 0 {
            FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY
        } else {
            FLAG_AUTO_CANCEL
        };
        self.cancel_notification(
            host,
            &r.pkg,
            r.tag.as_deref(),
            r.id,
            must_have,
            FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB | FLAG_BUBBLE,
            false,
            r.user_id,
            REASON_CLICK,
        );
        self.report_user_interaction(host, &r);
        self.run_deferred(host);
        Ok(())
    }

    /// `NotificationDelegate.onNotificationClear`: the user swiped one notification away. Only
    /// `FLAG_NO_DISMISS` notifications refuse; the delete intent is sent.
    pub fn notification_cleared(&mut self, host: &mut dyn Host, caller: Caller, key: &str, from_bundle: bool) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationClear")?;
        let Some(r) = self.find_record(key).cloned() else { return Ok(()) };
        self.cancel_notification(
            host,
            &r.pkg,
            r.tag.as_deref(),
            r.id,
            0,
            FLAG_NO_DISMISS,
            true,
            r.user_id,
            if from_bundle { REASON_BUNDLE_DISMISSED } else { REASON_CANCEL },
        );
        self.run_deferred(host);
        Ok(())
    }

    /// `NotificationDelegate.onClearAll`: clear every clearable notification of the user.
    pub fn clear_all(&mut self, host: &mut dyn Host, caller: Caller, user_id: i32) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onClearAll")?;
        self.cancel_all_locked(host, user_id, REASON_CANCEL_ALL, true, FLAG_ONGOING_EVENT | FLAG_NO_CLEAR);
        Ok(())
    }

    // ================= binder: listener side =================

    /// `cancelNotificationFromListener(token, pkg, tag, id)`: the user dismissed it in a listener UI;
    /// ongoing notifications are refused.
    pub fn cancel_notification_from_listener(
        &mut self,
        host: &mut dyn Host,
        listener: ListenerId,
        pkg: &str,
        tag: Option<&str>,
        id: i32,
    ) -> NResult<()> {
        let i = self.listener_index(listener)?;
        let info = self.listeners[i].clone();
        let Some(idx) = self.find_by_identity(pkg, tag, id, info.user_id) else { return Ok(()) };
        let user_id = self.posted[idx].user_id;
        if !Self::listener_sees_user(&info, user_id) {
            return Ok(());
        }
        self.cancel_notification(host, pkg, tag, id, 0, FLAG_ONGOING_EVENT | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY, true, user_id, REASON_LISTENER_CANCEL);
        self.run_deferred(host);
        Ok(())
    }

    /// `cancelNotificationsFromListener(token, keys)`; `keys = None` cancels everything the listener
    /// sees that is clearable.
    pub fn cancel_notifications_from_listener(
        &mut self,
        host: &mut dyn Host,
        listener: ListenerId,
        keys: Option<&[String]>,
    ) -> NResult<()> {
        let i = self.listener_index(listener)?;
        let info = self.listeners[i].clone();
        match keys {
            Some(keys) => {
                for k in keys {
                    let Some(r) = self.find_record(k).cloned() else { continue };
                    if !Self::listener_sees_user(&info, r.user_id) {
                        continue;
                    }
                    self.cancel_notification(host, &r.pkg, r.tag.as_deref(), r.id, 0, FLAG_ONGOING_EVENT | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY, true, r.user_id, REASON_LISTENER_CANCEL);
                }
                self.run_deferred(host);
            }
            None => {
                self.cancel_all_locked(
                    host,
                    info.user_id,
                    REASON_LISTENER_CANCEL_ALL,
                    true,
                    FLAG_ONGOING_EVENT | FLAG_NO_CLEAR | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY,
                );
                let keys: Vec<String> = self
                    .posted
                    .iter()
                    .filter(|r| r.data.flags & FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY != 0)
                    .map(|r| r.key.clone())
                    .collect();
                for k in keys {
                    self.maybe_notify_system_ui_lifetime_extended(host, &k);
                }
                self.run_deferred(host);
            }
        }
        Ok(())
    }

    // ================= snooze =================

    /// `snoozeNotificationUntilFromListener(token, key, duration)`.
    pub fn snooze_notification_until_from_listener(
        &mut self,
        host: &mut dyn Host,
        listener: ListenerId,
        key: &str,
        duration_ms: i64,
    ) -> NResult<()> {
        self.snooze_notification_int(host, listener, key, duration_ms, None)
    }

    /// `snoozeNotificationUntilContextFromListener(token, key, snoozeCriterionId)`.
    pub fn snooze_notification_until_context_from_listener(
        &mut self,
        host: &mut dyn Host,
        listener: ListenerId,
        key: &str,
        criterion_id: &str,
    ) -> NResult<()> {
        self.snooze_notification_int(host, listener, key, -1, Some(criterion_id.to_string()))
    }

    fn snooze_notification_int(
        &mut self,
        host: &mut dyn Host,
        listener: ListenerId,
        key: &str,
        duration_ms: i64,
        criterion: Option<String>,
    ) -> NResult<()> {
        let i = self.listener_index(listener)?;
        let info = self.listeners[i].clone();
        if (duration_ms <= 0 && criterion.is_none()) || key.is_empty() {
            return Ok(());
        }
        let r = self.find_record(key).cloned().or_else(|| self.snoozes.get(key).cloned());
        let Some(r) = r else { return Ok(()) };
        if !Self::listener_sees_user(&info, r.user_id) {
            return Ok(());
        }
        self.snooze_locked(host, r, duration_ms, criterion);
        self.run_deferred(host);
        Ok(())
    }

    /// `SnoozeNotificationRunnable.snoozeLocked`: a group summary snoozes its children, a lone child
    /// snoozes the summary with it.
    fn snooze_locked(&mut self, host: &mut dyn Host, r: Record, duration_ms: i64, criterion: Option<String>) {
        let mut to_snooze: Vec<Record> = Vec::new();
        if r.is_group() {
            let gk = r.group_key();
            let mut group: Vec<Record> =
                self.snoozes.group_members(&r.pkg, r.user_id, &gk).iter().filter_map(|k| self.snoozes.get(k).cloned()).collect();
            group.extend(
                self.posted.iter().filter(|x| x.pkg == r.pkg && x.user_id == r.user_id && x.is_group() && x.group_key() == gk).cloned(),
            );
            if r.data.is_group_summary() {
                to_snooze.extend(group.into_iter().filter(|x| x.key != r.key));
            } else if self.summary_by_group.contains_key(&gk) && group.len() == 2 {
                to_snooze.extend(group.into_iter().filter(|x| x.key != r.key));
            }
        }
        to_snooze.push(r);
        if !self.snoozes.can_snooze(to_snooze.len()) {
            return; // too many snoozed notifications
        }
        for rec in to_snooze {
            self.snooze_one(host, rec, duration_ms, criterion.clone());
        }
    }

    fn snooze_one(&mut self, host: &mut dyn Host, rec: Record, duration_ms: i64, criterion: Option<String>) {
        let was_posted = match self.find_index(&rec.key) {
            Some(i) => {
                self.posted.remove(i);
                true
            }
            None => false,
        };
        let stored = rec.clone();
        self.cancel_record_locked(host, rec, false, REASON_SNOOZED, was_posted);
        // Autogroup summaries are not snoozable: they are recreated as needed when children return.
        let is_autogroup_summary = stored.data.is_group_summary() && (stored.data.flags & FLAG_AUTOGROUP_SUMMARY != 0 || stored.original_flags & FLAG_AUTOGROUP_SUMMARY != 0);
        if !is_autogroup_summary {
            let mut s = stored;
            s.is_canceled = false;
            match criterion {
                Some(c) => self.snoozes.snooze_context(s, c),
                None => {
                    let until = host.now_ms() + duration_ms;
                    self.snoozes.snooze_until(s, until);
                }
            }
            self.mark_dirty(host);
        }
    }

    /// `unsnoozeNotificationFromAssistant/FromSystemListener(token, key)`: repost now, silently.
    pub fn unsnooze_notification_from_listener(&mut self, host: &mut dyn Host, listener: ListenerId, key: &str) -> NResult<()> {
        self.listener_index(listener)?;
        self.unsnooze(host, key, true);
        Ok(())
    }

    fn unsnooze(&mut self, host: &mut dyn Host, key: &str, mute_on_return: bool) {
        self.repost_snoozed(host, key, mute_on_return);
        self.mark_dirty(host);
        self.run_deferred(host);
    }

    /// `SnoozeHelper.repost`: re-enqueue the snoozed record as the system would.
    fn repost_snoozed(&mut self, host: &mut dyn Host, key: &str, mute_on_return: bool) {
        let Some(r) = self.snoozes.take(key) else { return };
        if r.is_canceled {
            return;
        }
        let args = crate::enqueue::EnqueueArgs {
            pkg: Some(r.pkg.clone()),
            op_pkg: Some(r.op_pkg.clone()),
            calling_uid: r.uid,
            calling_pid: r.initial_pid,
            tag: r.tag.clone(),
            id: r.id,
            notification: Some(r.data.clone()),
            incoming_user: r.user_id,
            post_silently: mute_on_return,
            by_foreground_service: false,
            is_app_provided: false,
        };
        let _ = self.enqueue_internal(host, args);
    }

    /// `SnoozeHelper.repostGroupSummary`: a child of a snoozed group's summary was posted.
    pub(crate) fn repost_group_summary(&mut self, host: &mut dyn Host, pkg: &str, user_id: i32, group_key: &str) {
        if let Some(k) = self.snoozes.find_group_summary(pkg, user_id, group_key) {
            self.repost_snoozed(host, &k, false);
        }
    }

    // ================= time =================

    /// Advance time: notifications whose timeout expired are cancelled (`TimeToLiveHelper`), snoozes
    /// whose time has come are reposted (`SnoozeHelper` alarm), toasts advance. Call whenever the clock
    /// moved (the adapter's timer fires it at the next deadline reported by [`Self::next_deadline_ms`]).
    pub fn tick(&mut self, host: &mut dyn Host) {
        // TimeToLiveHelper: REASON_TIMEOUT, never the foreground service's or a job's
        let now_e = host.elapsed_ms();
        let expired: Vec<(String, Option<String>, i32, i32)> = self
            .posted
            .iter()
            .filter(|r| r.timeout_at_ms.is_some_and(|t| t <= now_e))
            .map(|r| (r.pkg.clone(), r.tag.clone(), r.id, r.user_id))
            .collect();
        for (pkg, tag, id, user) in expired {
            self.cancel_notification(
                host,
                &pkg,
                tag.as_deref(),
                id,
                0,
                FLAG_FOREGROUND_SERVICE | FLAG_USER_INITIATED_JOB | FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY,
                false,
                user,
                REASON_TIMEOUT,
            );
        }
        // delayed cancels (a lifetime extended notification after an action click)
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_cancels).into_iter().partition(|c| c.due_elapsed_ms <= now_e);
        self.pending_cancels = rest;
        for c in due {
            if let Some(r) = self.find_record(&c.key).cloned() {
                self.cancel_notification(host, &r.pkg, r.tag.as_deref(), r.id, c.must_have, c.must_not_have, false, r.user_id, c.reason);
            }
        }
        // forced grouping: 3 s re-evaluations
        self.run_due_group_ops(host);
        // SnoozeHelper alarms
        let now_w = host.now_ms();
        for key in self.snoozes.due(now_w) {
            self.repost_snoozed(host, &key, false);
            self.mark_dirty(host);
        }
        self.run_deferred(host);
        self.toasts.tick(host);
    }

    /// The earliest time (in the `elapsed_ms` clock) at which [`Self::tick`] has something to do.
    /// Snooze deadlines are wall-clock; they are converted with `wall_to_elapsed_offset`
    /// (`elapsed = wall - offset`).
    pub fn next_deadline_ms(&self, wall_to_elapsed_offset: i64) -> Option<i64> {
        let mut best: Option<i64> = None;
        let mut consider = |t: i64| best = Some(best.map_or(t, |b| b.min(t)));
        for r in &self.posted {
            if let Some(t) = r.timeout_at_ms {
                consider(t);
            }
        }
        for s in &self.snoozes.snoozed {
            if let Some(t) = s.until_ms {
                consider(t - wall_to_elapsed_offset);
            }
        }
        if let Some(t) = self.toasts.next_deadline() {
            consider(t);
        }
        for (t, _) in &self.pending_group_ops {
            consider(*t);
        }
        for c in &self.pending_cancels {
            consider(c.due_elapsed_ms);
        }
        best
    }

    // ================= package / permission changes =================

    /// App notifications were blocked or unblocked (the adapter calls this when `POST_NOTIFICATIONS`
    /// changes, `handleNotificationPermissionChange`): a banned package loses its notifications.
    pub fn on_notification_permission_changed(&mut self, host: &mut dyn Host, pkg: &str, user_id: i32) {
        let Some(info) = host.package_info(pkg, user_id) else { return };
        if !self.notifications_enabled_for(host, pkg, info.uid) {
            self.cancel_all_notifications_int(host, pkg, None, 0, 0, user_id, REASON_PACKAGE_BANNED);
        }
    }

    /// Package removed (`ACTION_PACKAGE_REMOVED`): cancel everything and forget its settings.
    pub fn on_package_removed(&mut self, host: &mut dyn Host, pkg: &str, uid: i32, user_id: i32) {
        self.cancel_all_notifications_int(host, pkg, None, 0, 0, user_id, REASON_PACKAGE_CHANGED);
        self.prefs.on_package_removed(pkg, Some(uid));
        self.mark_dirty(host);
    }

    /// The package was force-stopped (`ACTION_PACKAGE_RESTARTED`, `NotificationManagerService.mPackageIntentReceiver`): every notification of it goes,
    /// foreground-service ones included (their service is gone), and the settings stay.
    pub fn on_package_restarted(&mut self, host: &mut dyn Host, pkg: &str, user_id: i32) {
        self.cancel_all_notifications_int(host, pkg, None, 0, 0, user_id, REASON_PACKAGE_CHANGED);
        self.run_deferred(host);
    }

    /// `clearData(pkg, uid, fromApp)`: app data cleared; notifications and settings are dropped.
    pub fn clear_data(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<()> {
        self.check_caller_is_system(caller)?;
        let user_id = user_id_of_uid(uid);
        self.cancel_all_notifications_int(host, pkg, None, 0, 0, user_id, REASON_CLEAR_DATA);
        self.prefs.on_package_removed(pkg, Some(uid));
        self.mark_dirty(host);
        Ok(())
    }

    /// Package suspended or unsuspended: its notifications are hidden/unhidden (`REASON_PACKAGE_SUSPENDED`
    /// handling reduced to the `hidden` bit in the ranking).
    pub fn on_package_suspension_changed(&mut self, host: &mut dyn Host, pkg: &str, user_id: i32, suspended: bool) {
        let mut changed = false;
        for r in self.posted.iter_mut() {
            if r.pkg == pkg && r.user_id == user_id && r.hidden != suspended {
                r.hidden = suspended;
                changed = true;
            }
        }
        if changed {
            self.notify_ranking_changed(host);
        }
    }

    /// A user stopped (`ACTION_USER_STOPPED`): cancel everything of that user.
    pub fn on_user_stopped(&mut self, host: &mut dyn Host, user_id: i32) {
        self.cancel_all_locked(host, user_id, REASON_USER_STOPPED, true, 0);
    }

    // ================= user interaction reported by the shell =================

    /// `reportUserInteraction`: the user touched a notification; its channel stops being "polite".
    pub(crate) fn report_user_interaction(&mut self, host: &dyn Host, r: &Record) {
        if self.polite.enabled_for(host, r) {
            let now = host.now_ms();
            self.polite.on_user_interaction(host, r, now);
        }
    }

    /// `NotificationDelegate.onNotificationDirectReplied(key)`: the user replied inline. With
    /// `lifetime_extension_refactor` the notification is marked lifetime extended: the app cannot
    /// cancel it from now on (system UI keeps showing the reply state) until the user clicks it.
    pub fn notification_direct_replied(&mut self, host: &mut dyn Host, caller: Caller, key: &str) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationDirectReplied")?;
        self.lifetime_extend(host, key, false);
        Ok(())
    }

    /// `onNotificationSmartReplySent(key, ..)`: same effect as a direct reply.
    pub fn notification_smart_reply_sent(&mut self, host: &mut dyn Host, caller: Caller, key: &str) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationSmartReplySent")?;
        self.lifetime_extend(host, key, true);
        Ok(())
    }

    fn lifetime_extend(&mut self, host: &mut dyn Host, key: &str, _smart: bool) {
        let Some(i) = self.find_index(key) else { return };
        // If the notification was already lifetime extended and the app cancelled it, update system UI now
        self.posted[i].canceled_after_lifetime_extension = false;
        self.maybe_notify_system_ui_lifetime_extended(host, key);
        if let Some(i) = self.find_index(key) {
            self.posted[i].data.flags |= FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY;
            let r = self.posted[i].clone();
            self.report_user_interaction(host, &r);
        }
        self.run_deferred(host);
    }

    /// `onNotificationActionClick(key, ..)`: the user pressed an action button. A lifetime extended
    /// notification is cancelled 200 ms later unless the app updates it meanwhile.
    pub fn notification_action_clicked(&mut self, host: &mut dyn Host, caller: Caller, key: &str) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationActionClick")?;
        let Some(r) = self.find_record(key).cloned() else { return Ok(()) };
        self.report_user_interaction(host, &r);
        self.pending_cancels.push(crate::service::PendingCancel {
            due_elapsed_ms: host.elapsed_ms() + 200,
            key: key.to_string(),
            must_have: FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY,
            must_not_have: FLAG_NO_DISMISS,
            reason: REASON_CLICK,
        });
        Ok(())
    }

    /// `onNotificationExpansionChanged(key, userAction, expanded)`: a user expansion is an interaction.
    pub fn notification_expansion_changed(&mut self, host: &mut dyn Host, caller: Caller, key: &str, user_action: bool, expanded: bool) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "onNotificationExpansionChanged")?;
        if user_action && expanded {
            if let Some(r) = self.find_record(key).cloned() {
                self.report_user_interaction(host, &r);
            }
        }
        Ok(())
    }

    /// An "avalanche" trigger (boot completed, airplane mode turned off, user switched, managed profile
    /// available): for two minutes all apps share one cooldown (`StrategyAvalanche`).
    pub fn on_avalanche_trigger(&mut self, host: &dyn Host) {
        let now = host.now_ms();
        self.polite.trigger_avalanche(now);
    }
}
