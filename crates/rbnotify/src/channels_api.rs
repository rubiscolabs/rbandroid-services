//! Channel, group and per package setting calls of `INotificationManager`.

use std::sync::Arc;

use crate::channel::{is_system_reserved_channel, NotificationChannel, NotificationChannelGroup};
use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::host::{Broadcast, Caller, Effect, Host};
use crate::prefs::Delegate;
use crate::service::NotificationService;
use crate::types::ShellNotification;

impl NotificationService {
    /// uid of a package for the *calling user* (`getPackageUidAsUser`), `None` if not installed.
    fn uid_for(&self, host: &dyn Host, pkg: &str, user_id: i32) -> Option<i32> {
        host.package_info(pkg, user_id.max(0)).map(|p| p.uid)
    }

    /// The uid whose preferences a same-app/system call acts on: the caller itself for apps, the
    /// package's uid when the system calls on its behalf.
    fn effective_uid(&self, host: &dyn Host, caller: Caller, pkg: &str) -> NResult<i32> {
        if caller.is_system_or_phone() {
            return self
                .uid_for(host, pkg, caller.user_id())
                .ok_or_else(|| NotifyError::illegal_argument(format!("Unknown package {pkg}")));
        }
        Ok(caller.uid)
    }

    fn has_dnd_access(&self, host: &dyn Host, pkg: &str, uid: i32) -> bool {
        self.zen.policy_access.iter().any(|p| p == pkg) || Caller::new(uid, 0).is_system_or_phone() || host.has_permission(PERM_MANAGE_NOTIFICATIONS, uid)
    }

    fn require_system_or_ui_or_shell(&self, host: &dyn Host, caller: Caller, message: &str) -> NResult<()> {
        if caller.uid == SHELL_UID || caller.uid == ROOT_UID {
            return Ok(());
        }
        self.enforce_system_or_system_ui(host, caller, message)
    }

    // ================= creating =================

    /// `createNotificationChannels(pkg, channelsList)`: apps create their channels.
    pub fn create_notification_channels(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        channels: Vec<NotificationChannel>,
    ) -> NResult<()> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        let from_system = self.is_caller_system_or_system_ui(host, caller);
        self.create_channels_impl(host, pkg, uid, channels, from_system)
    }

    /// `createNotificationChannelsForPackage(pkg, uid, list)`: system / system UI only.
    pub fn create_notification_channels_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        channels: Vec<NotificationChannel>,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "only system can call this")?;
        self.create_channels_impl(host, pkg, uid, channels, true)
    }

    fn create_channels_impl(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        uid: i32,
        channels: Vec<NotificationChannel>,
        from_system_or_ui: bool,
    ) -> NResult<()> {
        let target_sdk = self.target_sdk_of(host, pkg, uid);
        let access = self.has_dnd_access(host, pkg, uid);
        let user_id = user_id_of_uid(uid);
        let mut changed_any = false;
        let mut dnd = false;
        let mut first_err = None;
        for ch in channels {
            let id = ch.id.clone();
            let has_pc = self.prefs.has_priority_channels();
            match self.prefs.create_channel(pkg, uid, target_sdk, ch, true, access, from_system_or_ui, has_pc) {
                Ok(o) => {
                    if o.changed {
                        changed_any = true;
                        if let Some(c) = self.prefs.get_channel(pkg, uid, target_sdk, Some(&id), None, true, false) {
                            self.notify_channel_changed(host, pkg, user_id, c, NOTIFICATION_CHANNEL_OR_GROUP_ADDED);
                        }
                    }
                    dnd |= o.needs_dnd_change;
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                    break;
                }
            }
        }
        if changed_any {
            self.mark_dirty(host);
            self.handle_ranking_sort(host);
        }
        let _ = dnd;
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// `createNotificationChannelGroups(pkg, list)`.
    pub fn create_notification_channel_groups(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        groups: Vec<NotificationChannelGroup>,
    ) -> NResult<()> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        for g in groups {
            self.create_group_impl(host, pkg, uid, g, true)?;
        }
        self.mark_dirty(host);
        Ok(())
    }

    /// `updateNotificationChannelGroupForPackage(pkg, uid, group)`: system / system UI.
    pub fn update_notification_channel_group_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        group: NotificationChannelGroup,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "Caller not system or systemui")?;
        self.create_group_impl(host, pkg, uid, group, false)?;
        self.mark_dirty(host);
        self.handle_ranking_sort(host);
        Ok(())
    }

    fn create_group_impl(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        uid: i32,
        group: NotificationChannelGroup,
        from_app: bool,
    ) -> NResult<()> {
        let target_sdk = self.target_sdk_of(host, pkg, uid);
        let pre = self.prefs.get_group(pkg, uid, &group.id);
        let id = group.id.clone();
        self.prefs.create_group(pkg, uid, target_sdk, group, from_app)?;
        let stored = self.prefs.get_group(pkg, uid, &id).expect("just stored");
        if !from_app {
            // maybeNotifyChannelGroupOwner
            if let Some(p) = &pre {
                if p.blocked != stored.blocked {
                    host.emit(Effect::Broadcast(Broadcast::ChannelGroupBlockStateChanged {
                        package: pkg.to_string(),
                        user_id: user_id_of_uid(uid),
                        group_id: id.clone(),
                        blocked: stored.blocked,
                    }));
                }
            }
        }
        self.notify_channel_group_changed(host, pkg, user_id_of_uid(uid), stored, NOTIFICATION_CHANNEL_OR_GROUP_ADDED);
        Ok(())
    }

    // ================= updating =================

    /// `updateNotificationChannelForPackage(pkg, uid, channel)`: the user changed channel settings.
    pub fn update_notification_channel_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        channel: NotificationChannel,
    ) -> NResult<()> {
        self.require_system_or_ui_or_shell(host, caller, "Caller not system or sysui or shell")?;
        self.update_notification_channel_int(host, pkg, uid, channel)
    }

    /// `updateNotificationChannelInt(pkg, uid, channel, fromListener=false)`.
    pub(crate) fn update_notification_channel_int(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        uid: i32,
        channel: NotificationChannel,
    ) -> NResult<()> {
        let user_id = user_id_of_uid(uid);
        let target_sdk = self.target_sdk_of(host, pkg, uid);
        if channel.importance == IMPORTANCE_NONE {
            // cancel what the channel posted
            self.cancel_all_notifications_int(host, pkg, Some(&channel.id), 0, 0, user_id, REASON_CHANNEL_BANNED);
        }
        let pre = self.prefs.get_channel(pkg, uid, target_sdk, Some(&channel.id), None, true, true);
        let has_pc = self.prefs.has_priority_channels();
        self.prefs.update_channel(pkg, uid, target_sdk, channel.clone(), true, has_pc)?;
        if self.prefs.only_has_default_channel(pkg, uid, target_sdk) {
            host.emit(Effect::SetNotificationPermission {
                package: pkg.to_string(),
                user_id,
                granted: channel.importance != IMPORTANCE_NONE,
                user_set: true,
            });
        }
        // maybeNotifyChannelOwner: blocked <-> unblocked
        if let Some(pre) = pre {
            if (pre.importance == IMPORTANCE_NONE) != (channel.importance == IMPORTANCE_NONE) {
                host.emit(Effect::Broadcast(Broadcast::ChannelBlockStateChanged {
                    package: pkg.to_string(),
                    user_id,
                    channel_id: channel.id.clone(),
                    blocked: channel.importance == IMPORTANCE_NONE,
                }));
            }
        }
        if let Some(modified) = self.prefs.get_channel(pkg, uid, target_sdk, Some(&channel.id), None, true, false) {
            self.notify_channel_changed(host, pkg, user_id, modified, NOTIFICATION_CHANNEL_OR_GROUP_UPDATED);
        }
        self.mark_dirty(host);
        self.handle_ranking_sort(host);
        // sections may have changed with the importance: regroup in 3 s
        self.schedule_group_op(host, crate::group::PendingGroupOp::ChannelUpdated {
            user_id,
            pkg: pkg.to_string(),
            channel_id: channel.id.clone(),
        });
        Ok(())
    }

    /// `unlockNotificationChannel(pkg, uid, channelId)`: let the app change the importance again.
    pub fn unlock_notification_channel(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        channel_id: &str,
    ) -> NResult<()> {
        self.require_system_or_ui_or_shell(host, caller, "Caller not system or sysui or shell")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        self.prefs.unlock_channel_importance(pkg, uid, sdk, channel_id)?;
        self.mark_dirty(host);
        Ok(())
    }

    /// `unlockAllNotificationChannels()`.
    pub fn unlock_all_notification_channels(&mut self, host: &mut dyn Host, caller: Caller) -> NResult<()> {
        self.check_caller_is_system(caller)?;
        self.prefs.unlock_all_channels();
        self.mark_dirty(host);
        Ok(())
    }

    // ================= deleting =================

    /// `deleteNotificationChannel(pkg, channelId)`.
    pub fn delete_notification_channel(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, channel_id: &str) -> NResult<()> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        if channel_id == DEFAULT_CHANNEL_ID {
            return Err(NotifyError::illegal_argument("Cannot delete default channel"));
        }
        if is_system_reserved_channel(channel_id) {
            return Ok(()); // a common pattern of apps: silently ignore
        }
        let uid = self.effective_uid(host, caller, pkg)?;
        let user_id = user_id_of_uid(uid);
        if host.has_foreground_service_notification(pkg, user_id, channel_id) {
            return Err(NotifyError::security(format!(
                "Not allowed to delete channel {channel_id} with a foreground service"
            )));
        }
        let target_sdk = self.target_sdk_of(host, pkg, uid);
        self.cancel_all_notifications_int(host, pkg, Some(channel_id), 0, 0, user_id, REASON_CHANNEL_REMOVED);
        let existed = self.prefs.delete_channel(pkg, uid, channel_id, host.now_ms());
        if existed {
            // remove from the recent notification archive
            self.archive.retain(|a| {
                !(a.notification.package == pkg && a.notification.user_id == user_id && a.notification.channel_id == channel_id)
            });
            if let Some(c) = self.prefs.get_channel(pkg, uid, target_sdk, Some(channel_id), None, true, true) {
                self.notify_channel_changed(host, pkg, user_id, c, NOTIFICATION_CHANNEL_OR_GROUP_DELETED);
            }
            self.mark_dirty(host);
            self.handle_ranking_sort(host);
        }
        Ok(())
    }

    /// `deleteNotificationChannelGroup(pkg, groupId)`: deletes the group and its channels.
    pub fn delete_notification_channel_group(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, group_id: &str) -> NResult<()> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        let user_id = user_id_of_uid(uid);
        let Some(group) = self.prefs.get_group_with_channels(pkg, uid, group_id, false) else { return Ok(()) };
        // preflight for allowability
        for c in &group.channels {
            if host.has_foreground_service_notification(pkg, user_id, &c.id) {
                return Err(NotifyError::security(format!(
                    "Not allowed to delete channel {} with a foreground service",
                    c.id
                )));
            }
        }
        let (deleted, removed) = self.prefs.delete_group(pkg, uid, group_id, host.now_ms());
        for c in &deleted {
            self.cancel_all_notifications_int(host, pkg, Some(&c.id), 0, 0, user_id, REASON_CHANNEL_REMOVED);
            self.notify_channel_changed(host, pkg, user_id, c.clone(), NOTIFICATION_CHANNEL_OR_GROUP_DELETED);
        }
        self.notify_channel_group_changed(host, pkg, user_id, removed.unwrap_or(group), NOTIFICATION_CHANNEL_OR_GROUP_DELETED);
        self.mark_dirty(host);
        self.handle_ranking_sort(host);
        Ok(())
    }

    // ================= reading =================

    /// `canNotifyAsPackage(callingPkg, targetPkg, userId)`.
    pub fn can_notify_as_package(&self, host: &dyn Host, caller: Caller, calling_pkg: &str, target_pkg: &str, user_id: i32) -> NResult<bool> {
        self.check_caller_is_same_app(host, caller, calling_pkg)?;
        if calling_pkg == target_pkg {
            return Ok(true);
        }
        let uid = self.uid_for(host, target_pkg, user_id);
        Ok(uid.is_some_and(|u| self.prefs.is_delegate_allowed(target_pkg, u, calling_pkg, caller.uid)))
    }

    /// `getNotificationChannel(callingPkg, userId, targetPkg, channelId)`.
    pub fn get_notification_channel(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        calling_pkg: &str,
        user_id: i32,
        target_pkg: &str,
        channel_id: &str,
    ) -> NResult<Option<NotificationChannel>> {
        self.get_conversation_notification_channel(host, caller, calling_pkg, user_id, target_pkg, channel_id, true, None)
    }

    /// `getConversationNotificationChannel(...)`.
    #[allow(clippy::too_many_arguments)]
    pub fn get_conversation_notification_channel(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        calling_pkg: &str,
        user_id: i32,
        target_pkg: &str,
        channel_id: &str,
        return_parent_if_no_conversation_channel: bool,
        conversation_id: Option<&str>,
    ) -> NResult<Option<NotificationChannel>> {
        let allowed = self.is_caller_system_or_system_ui(host, caller)
            || caller.uid == SHELL_UID
            || self.can_notify_as_package(host, caller, calling_pkg, target_pkg, user_id).unwrap_or(false);
        if !allowed {
            return Err(NotifyError::security(format!(
                "Pkg {calling_pkg} cannot read channels for {target_pkg} in {user_id}"
            )));
        }
        let Some(uid) = self.uid_for(host, target_pkg, user_id) else { return Ok(None) };
        let sdk = self.target_sdk_of(host, target_pkg, uid);
        Ok(self.prefs.get_channel(target_pkg, uid, sdk, Some(channel_id), conversation_id, return_parent_if_no_conversation_channel, false))
    }

    /// `getNotificationChannelForPackage(pkg, uid, channelId, conversationId, includeDeleted)`: system.
    pub fn get_notification_channel_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        channel_id: &str,
        conversation_id: Option<&str>,
        include_deleted: bool,
    ) -> NResult<Option<NotificationChannel>> {
        self.check_caller_is_system(caller)?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        Ok(self.prefs.get_channel(pkg, uid, sdk, Some(channel_id), conversation_id, true, include_deleted))
    }

    /// `getNotificationChannels(callingPkg, targetPkg, userId)`: live, non-bundle channels.
    pub fn get_notification_channels(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        calling_pkg: &str,
        target_pkg: &str,
        user_id: i32,
    ) -> NResult<Vec<NotificationChannel>> {
        let allowed = self.is_caller_system_or_system_ui(host, caller)
            || caller.uid == SHELL_UID
            || self.can_notify_as_package(host, caller, calling_pkg, target_pkg, user_id).unwrap_or(false);
        if !allowed {
            return Err(NotifyError::security(format!(
                "Pkg {calling_pkg} cannot read channels for {target_pkg} in {user_id}"
            )));
        }
        let Some(uid) = self.uid_for(host, target_pkg, user_id) else { return Ok(Vec::new()) };
        let sdk = self.target_sdk_of(host, target_pkg, uid);
        Ok(self.prefs.get_channels(target_pkg, uid, sdk, false, false))
    }

    /// `getNotificationChannelsForPackage(pkg, uid, includeDeleted)`: system / system UI.
    pub fn get_notification_channels_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        include_deleted: bool,
    ) -> NResult<Vec<NotificationChannel>> {
        self.enforce_system_or_system_ui(host, caller, "getNotificationChannelsForPackage")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        Ok(self.prefs.get_channels(pkg, uid, sdk, include_deleted, true))
    }

    /// `getNumNotificationChannelsForPackage`.
    pub fn get_num_notification_channels_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        include_deleted: bool,
    ) -> NResult<usize> {
        self.enforce_system_or_system_ui(host, caller, "getNumNotificationChannelsForPackage")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        Ok(self.prefs.get_channels(pkg, uid, sdk, include_deleted, true).len())
    }

    /// `getNotificationChannelGroups(pkg)`: the app's groups with their live channels.
    pub fn get_notification_channel_groups(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str) -> NResult<Vec<NotificationChannelGroup>> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        Ok(self.prefs.get_groups(pkg, uid, false))
    }

    /// `getNotificationChannelGroup(pkg, groupId)`.
    pub fn get_notification_channel_group(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        group_id: &str,
    ) -> NResult<Option<NotificationChannelGroup>> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        Ok(self.prefs.get_group_with_channels(pkg, uid, group_id, false))
    }

    /// `getNotificationChannelGroupsWithoutChannels(pkg)`.
    pub fn get_notification_channel_groups_without_channels(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
    ) -> NResult<Vec<NotificationChannelGroup>> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let uid = self.effective_uid(host, caller, pkg)?;
        Ok(self.prefs.get_groups_without_channels(pkg, uid))
    }

    /// `getNotificationChannelGroupsForPackage(pkg, uid, includeDeleted)`: system / system UI.
    pub fn get_notification_channel_groups_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        include_deleted: bool,
    ) -> NResult<Vec<NotificationChannelGroup>> {
        self.enforce_system_or_system_ui(host, caller, "getNotificationChannelGroupsForPackage")?;
        Ok(self.prefs.get_groups(pkg, uid, include_deleted))
    }

    /// `getDeletedChannelCount(pkg, uid)`.
    pub fn get_deleted_channel_count(&self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<usize> {
        self.enforce_system_or_system_ui(host, caller, "getDeletedChannelCount")?;
        Ok(self.prefs.deleted_channel_count(pkg, uid))
    }

    /// `getBlockedChannelCount(pkg, uid)`.
    pub fn get_blocked_channel_count(&self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<usize> {
        self.enforce_system_or_system_ui(host, caller, "getBlockedChannelCount")?;
        Ok(self.prefs.blocked_channel_count(pkg, uid))
    }

    /// `onlyHasDefaultChannel(pkg, uid)`.
    pub fn only_has_default_channel(&mut self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<bool> {
        self.enforce_system_or_system_ui(host, caller, "onlyHasDefaultChannel")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        Ok(self.prefs.only_has_default_channel(pkg, uid, sdk))
    }

    /// `areChannelsBypassingDnd()`.
    pub fn are_channels_bypassing_dnd(&self) -> bool {
        self.prefs.has_priority_channels()
    }

    /// `getNotificationChannelsBypassingDnd(pkg, uid)`.
    pub fn get_notification_channels_bypassing_dnd(&self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<Vec<NotificationChannel>> {
        self.check_caller_is_system(caller)?;
        let _ = host;
        Ok(self.prefs.channels_bypassing_dnd(pkg, uid))
    }

    /// `getPackagesBypassingDnd(userId)`.
    pub fn get_packages_bypassing_dnd(&self, caller: Caller, user_id: i32) -> NResult<Vec<(String, i32)>> {
        self.check_caller_is_system(caller)?;
        Ok(self.prefs.packages_bypassing_dnd().into_iter().filter(|(_, uid)| user_id_of_uid(*uid) == user_id).collect())
    }

    /// `getPackagesWithAnyChannels(userId)`.
    pub fn get_packages_with_any_channels(&self, caller: Caller) -> NResult<Vec<String>> {
        self.check_caller_is_system(caller)?;
        Ok(self.prefs.packages_with_any_channels())
    }

    /// `createConversationNotificationChannelForPackage(pkg, uid, parent, conversationId)`.
    pub fn create_conversation_notification_channel_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        parent: NotificationChannel,
        conversation_id: &str,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "only system can call this")?;
        if is_system_reserved_channel(&parent.id) {
            return Ok(());
        }
        let mut conv = parent.clone();
        // random_conversation_ids ON: the id is a random UUID, not "parent : conversation"
        self.conversation_seq += 1;
        conv.id = format!("{:016x}-{:016x}", host.now_ms() as u64, self.conversation_seq);
        conv.parent_channel_id = Some(parent.id.clone());
        conv.conversation_id = Some(conversation_id.to_string());
        self.create_channels_impl(host, pkg, uid, vec![conv], true)?;
        self.handle_ranking_sort(host);
        self.mark_dirty(host);
        Ok(())
    }

    // ================= package level =================

    /// `areNotificationsEnabled(pkg)` / `areNotificationsEnabledForPackage(pkg, uid)`.
    pub fn are_notifications_enabled_for_package(&self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<bool> {
        self.enforce_system_or_system_ui_or_same_package(host, caller, pkg)?;
        if user_id_of_uid(caller.uid) != user_id_of_uid(uid)
            && !host.has_permission(PERM_INTERACT_ACROSS_USERS, caller.uid)
            && !caller.is_system_or_phone()
        {
            return Err(NotifyError::security(format!(
                "canNotifyAsPackage for uid {uid}: uid {} does not have {PERM_INTERACT_ACROSS_USERS}.",
                caller.uid
            )));
        }
        Ok(self.notifications_enabled_for(host, pkg, uid))
    }

    /// `areNotificationsEnabled(pkg)`: for the caller's own uid.
    pub fn are_notifications_enabled(&self, host: &dyn Host, caller: Caller, pkg: &str) -> NResult<bool> {
        self.are_notifications_enabled_for_package(host, caller, pkg, caller.uid)
    }

    fn enforce_system_or_system_ui_or_same_package(&self, host: &dyn Host, caller: Caller, pkg: &str) -> NResult<()> {
        match self.check_caller_is_system_or_same_app(host, caller, pkg) {
            Ok(()) => Ok(()),
            Err(_) => self.enforce_system_or_system_ui(host, caller, "Caller not system or systemui or same package"),
        }
    }

    /// `setNotificationsEnabledForPackage(pkg, uid, enabled)`: the user toggles app notifications in
    /// the shell's settings. Revokes/grants `POST_NOTIFICATIONS` through the host; when the new state
    /// reaches the service the adapter calls [`Self::on_notification_permission_changed`], which
    /// cancels the app's notifications if it is now blocked.
    pub fn set_notifications_enabled_for_package(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        uid: i32,
        enabled: bool,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setNotificationsEnabledForPackage")?;
        let was_enabled = self.notifications_enabled_for(host, pkg, uid);
        if was_enabled == enabled {
            return Ok(());
        }
        let user_id = user_id_of_uid(uid);
        host.emit(Effect::SetNotificationPermission { package: pkg.to_string(), user_id, granted: enabled, user_set: true });
        host.emit(Effect::Broadcast(Broadcast::AppBlockStateChanged { package: pkg.to_string(), user_id, blocked: !enabled }));
        Ok(())
    }

    /// `isImportanceLocked(pkg, uid)`: the user set an explicit importance for the app.
    pub fn is_importance_locked(&self, host: &dyn Host, pkg: &str, uid: i32) -> bool {
        host.is_post_notifications_user_set(pkg, user_id_of_uid(uid)) || host.is_post_notifications_fixed(pkg, user_id_of_uid(uid))
    }

    /// `canShowBadge(pkg, uid)`.
    pub fn can_show_badge(&mut self, host: &dyn Host, caller: Caller, pkg: &str, uid: i32) -> NResult<bool> {
        self.enforce_system_or_system_ui(host, caller, "canShowBadge")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        Ok(self.prefs.can_show_badge(pkg, uid, sdk))
    }

    /// `setShowBadge(pkg, uid, showBadge)`.
    pub fn set_show_badge(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, uid: i32, show: bool) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setShowBadge")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        self.prefs.set_show_badge(pkg, uid, sdk, show);
        self.mark_dirty(host);
        self.handle_ranking_sort(host);
        Ok(())
    }

    /// `shouldHideSilentStatusIcons(callingPkg)`.
    pub fn should_hide_silent_status_icons(&self) -> bool {
        self.prefs.hide_silent_status_icons
    }

    /// `setHideSilentStatusIcons(hide)`: system / system UI; tells listeners.
    pub fn set_hide_silent_status_icons(&mut self, host: &mut dyn Host, caller: Caller, hide: bool) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setHideSilentStatusIcons")?;
        if self.prefs.hide_silent_status_icons == hide {
            return Ok(());
        }
        self.prefs.hide_silent_status_icons = hide;
        self.mark_dirty(host);
        for l in self.listeners.clone() {
            host.emit(Effect::Listener {
                listener: l.id,
                event: crate::host::ListenerEvent::StatusBarIconsBehaviorChanged { hide_silent_status_icons: hide },
            });
        }
        Ok(())
    }

    /// `setBubblesAllowed(pkg, uid, bubblePreference)` / `getBubblePreferenceForPackage`.
    pub fn set_bubbles_allowed(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, uid: i32, pref: i32) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setBubblesAllowed")?;
        let sdk = self.target_sdk_of(host, pkg, uid);
        self.prefs.set_bubbles_allowed(pkg, uid, sdk, pref);
        self.mark_dirty(host);
        Ok(())
    }

    pub fn get_bubble_preference_for_package(&mut self, host: &dyn Host, pkg: &str, uid: i32) -> i32 {
        let sdk = self.target_sdk_of(host, pkg, uid);
        self.prefs.bubble_preference(pkg, uid, sdk)
    }

    /// `setNotificationDelegate(callingPkg, delegate)` (`None` revokes).
    pub fn set_notification_delegate(&mut self, host: &mut dyn Host, caller: Caller, calling_pkg: &str, delegate: Option<&str>) -> NResult<()> {
        self.check_caller_is_same_app(host, caller, calling_pkg)?;
        let sdk = self.target_sdk_of(host, calling_pkg, caller.uid);
        match delegate {
            None => self.prefs.set_delegate(calling_pkg, caller.uid, sdk, None),
            Some(d) => {
                let Some(duid) = self.uid_for(host, d, caller.user_id()) else {
                    return Err(NotifyError::illegal_argument(format!("Unknown delegate package {d}")));
                };
                self.prefs.set_delegate(calling_pkg, caller.uid, sdk, Some(Delegate { pkg: d.to_string(), uid: duid, enabled: true }));
            }
        }
        self.mark_dirty(host);
        Ok(())
    }

    /// `getNotificationDelegate(callingPkg)`.
    pub fn get_notification_delegate(&self, host: &dyn Host, caller: Caller, calling_pkg: &str) -> NResult<Option<String>> {
        self.check_caller_is_same_app(host, caller, calling_pkg)?;
        Ok(self.prefs.delegate(calling_pkg, caller.uid).filter(|d| d.enabled).map(|d| d.pkg))
    }

    // ================= app queries =================

    /// `getAppActiveNotifications(pkg, userId)`: what `NotificationManager.getActiveNotifications()`
    /// returns (posted and snoozed notifications of the app).
    pub fn get_app_active_notifications(
        &self,
        host: &dyn Host,
        caller: Caller,
        pkg: &str,
        user_id: i32,
    ) -> NResult<Vec<Arc<ShellNotification>>> {
        self.check_caller_is_system_or_same_app(host, caller, pkg)?;
        let user_id = self.handle_incoming_user(host, caller, user_id, "getAppActiveNotifications", pkg)?;
        let mut out: Vec<Arc<ShellNotification>> = Vec::new();
        for r in &self.posted {
            if r.user_id == user_id && (r.pkg == pkg || r.op_pkg == pkg) {
                out.push(r.to_shell());
            }
        }
        for s in &self.snoozes.snoozed {
            let r = &s.record;
            if r.user_id == user_id && (r.pkg == pkg || r.op_pkg == pkg) && !out.iter().any(|o| o.key == r.key) {
                out.push(r.to_shell());
            }
        }
        Ok(out)
    }

    // ================= promoted ongoing ("live") notifications =================

    /// `canBePromoted(callingPkg)` / `appCanBePromoted(pkg, uid)` (`ui_rich_ongoing`: permission based).
    pub fn can_be_promoted(&self, host: &dyn Host, pkg: &str, uid: i32) -> bool {
        let _ = pkg;
        host.has_permission(PERM_POST_PROMOTED_NOTIFICATIONS, uid)
    }

    /// `setCanBePromoted(pkg, uid, promote, fromUser)`: the user (shell settings) allows or forbids
    /// promoted ongoing notifications for an app. Posted notifications are updated and sent again.
    /// The host applies `Effect::SetPostPromotedNotificationsPermission`.
    pub fn set_can_be_promoted(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, uid: i32, promote: bool, from_user: bool) -> NResult<()> {
        self.require_system_or_ui_or_shell(host, caller, "Caller not system or sysui or shell")?;
        if !from_user {
            return Ok(()); // changes without direct user input go through the permission service
        }
        if host.has_permission(PERM_POST_PROMOTED_NOTIFICATIONS, uid) == promote {
            return Ok(());
        }
        host.emit(Effect::SetPostPromotedNotificationsPermission { package: pkg.to_string(), user_id: user_id_of_uid(uid), granted: promote });
        let keys: Vec<String> = self.posted.iter().filter(|r| r.pkg == pkg && r.user_id == user_id_of_uid(uid)).map(|r| r.key.clone()).collect();
        for k in keys {
            let Some(i) = self.find_index(&k) else { continue };
            let promotable = {
                let r = &self.posted[i];
                r.data.has_promotable_characteristics() && r.channel.importance > IMPORTANCE_MIN
            };
            if promote && promotable {
                self.posted[i].data.flags |= FLAG_PROMOTED_ONGOING;
            } else if !promote {
                self.posted[i].data.flags &= !FLAG_PROMOTED_ONGOING;
            } else {
                continue;
            }
            self.sort_posted();
            let r = self.posted[self.find_index(&k).expect("posted")].clone();
            self.notify_posted(host, &r, Some(&r));
        }
        Ok(())
    }
}
