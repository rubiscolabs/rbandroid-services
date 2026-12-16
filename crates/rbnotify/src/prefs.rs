//! `PreferencesHelper`: per package notification settings, channels and channel groups.
//!
//! Pure state + rules. The service wraps these calls with the effects Android performs around them
//! (cancelling the notifications of a deleted channel, listener callbacks, broadcasts).

use crate::channel::*;
use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::textfmt::{Line, LineWriter};

/// `PreferencesHelper.DEFAULT_*` for a package that never configured anything.
const DEFAULT_PRIORITY: i32 = PRIORITY_DEFAULT;
const DEFAULT_VISIBILITY: i32 = VISIBILITY_NO_OVERRIDE;
const DEFAULT_IMPORTANCE: i32 = IMPORTANCE_UNSPECIFIED;

/// A notification delegate (`NotificationManager.setNotificationDelegate`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegate {
    pub pkg: String,
    pub uid: i32,
    pub enabled: bool,
}

/// `PreferencesHelper.PackagePreferences`.
#[derive(Debug, Clone, PartialEq)]
pub struct PackagePrefs {
    pub pkg: String,
    pub uid: i32,
    pub importance: i32,
    pub priority: i32,
    pub visibility: i32,
    pub show_badge: bool,
    pub bubble_preference: i32,
    pub app_user_locked_fields: i32,
    pub groups: Vec<NotificationChannelGroup>,
    pub channels: Vec<NotificationChannel>,
    pub delegate: Option<Delegate>,
    pub default_app_locked_importance: bool,
    pub fixed_importance: bool,
}

impl PackagePrefs {
    fn new(pkg: &str, uid: i32) -> Self {
        PackagePrefs {
            pkg: pkg.to_string(),
            uid,
            importance: DEFAULT_IMPORTANCE,
            priority: DEFAULT_PRIORITY,
            visibility: DEFAULT_VISIBILITY,
            show_badge: true,
            bubble_preference: 0,
            app_user_locked_fields: 0,
            groups: Vec::new(),
            channels: Vec::new(),
            delegate: None,
            default_app_locked_importance: false,
            fixed_importance: false,
        }
    }
    pub fn channel(&self, id: &str) -> Option<&NotificationChannel> {
        self.channels.iter().find(|c| c.id == id)
    }
    pub fn channel_mut(&mut self, id: &str) -> Option<&mut NotificationChannel> {
        self.channels.iter_mut().find(|c| c.id == id)
    }
    fn put_channel(&mut self, ch: NotificationChannel) {
        if let Some(slot) = self.channels.iter_mut().find(|c| c.id == ch.id) {
            *slot = ch;
        } else {
            self.channels.push(ch);
        }
    }
    pub fn group(&self, id: &str) -> Option<&NotificationChannelGroup> {
        self.groups.iter().find(|g| g.id == id)
    }
}

/// Result of [`Preferences::create_channel`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreateChannelOutcome {
    /// Anything changed (the "needsPolicyFileChange" return value of Android).
    pub changed: bool,
    /// A DND-bypass related change: the zen policy's priority-channel state must be re-evaluated.
    pub needs_dnd_change: bool,
}

/// All notification preferences.
#[derive(Debug, Clone, Default)]
pub struct Preferences {
    pub packages: Vec<PackagePrefs>,
    /// `PreferencesHelper.mHideSilentStatusBarIcons`.
    pub hide_silent_status_icons: bool,
}

impl Preferences {
    pub fn new() -> Self {
        Preferences { packages: Vec::new(), hide_silent_status_icons: true }
    }

    fn find(&self, pkg: &str, uid: i32) -> Option<&PackagePrefs> {
        self.packages.iter().find(|p| p.pkg == pkg && p.uid == uid)
    }

    fn find_mut(&mut self, pkg: &str, uid: i32) -> Option<&mut PackagePrefs> {
        self.packages.iter_mut().find(|p| p.pkg == pkg && p.uid == uid)
    }

    /// `getOrCreatePackagePreferencesLocked`: a new entry gets the default channel when the app
    /// targets below O (`createDefaultChannelIfNeededLocked`).
    pub fn get_or_create(&mut self, pkg: &str, uid: i32, target_sdk: i32) -> &mut PackagePrefs {
        if self.find(pkg, uid).is_none() {
            let mut p = PackagePrefs::new(pkg, uid);
            if target_sdk < TARGET_SDK_O {
                Self::create_default_channel(&mut p);
            }
            self.packages.push(p);
        }
        self.find_mut(pkg, uid).expect("just inserted")
    }

    fn create_default_channel(r: &mut PackagePrefs) {
        if r.channel(DEFAULT_CHANNEL_ID).is_some() {
            return;
        }
        let mut c = NotificationChannel::new(DEFAULT_CHANNEL_ID, "Miscellaneous", r.importance);
        c.bypass_dnd = r.priority == PRIORITY_MAX;
        c.lockscreen_visibility = r.visibility;
        if r.importance != IMPORTANCE_UNSPECIFIED {
            c.lock_fields(USER_LOCKED_IMPORTANCE);
        }
        if r.priority != DEFAULT_PRIORITY {
            c.lock_fields(USER_LOCKED_PRIORITY);
        }
        if r.visibility != DEFAULT_VISIBILITY {
            c.lock_fields(USER_LOCKED_VISIBILITY);
        }
        r.channels.push(c);
    }

    /// `onPackagesChanged` for an updated package: delete the default channel once the app targets O+,
    /// create it when (re)installed below O.
    pub fn on_package_updated(&mut self, pkg: &str, uid: i32, target_sdk: i32) {
        let Some(p) = self.find_mut(pkg, uid) else { return };
        if target_sdk >= TARGET_SDK_O {
            p.channels.retain(|c| c.id != DEFAULT_CHANNEL_ID);
        } else {
            Self::create_default_channel(p);
        }
    }

    /// `onPackagesChanged` for a removed package / `clearData`: forget everything about it.
    pub fn on_package_removed(&mut self, pkg: &str, uid: Option<i32>) {
        self.packages.retain(|p| !(p.pkg == pkg && uid.is_none_or(|u| u == p.uid)));
    }

    // ---- package level -------------------------------------------------------------------------

    pub fn can_show_badge(&mut self, pkg: &str, uid: i32, target_sdk: i32) -> bool {
        self.get_or_create(pkg, uid, target_sdk).show_badge
    }

    pub fn set_show_badge(&mut self, pkg: &str, uid: i32, target_sdk: i32, show: bool) {
        let p = self.get_or_create(pkg, uid, target_sdk);
        if p.show_badge == show {
            return;
        }
        p.show_badge = show;
    }

    pub fn bubble_preference(&mut self, pkg: &str, uid: i32, target_sdk: i32) -> i32 {
        self.get_or_create(pkg, uid, target_sdk).bubble_preference
    }

    pub fn set_bubbles_allowed(&mut self, pkg: &str, uid: i32, target_sdk: i32, pref: i32) {
        let p = self.get_or_create(pkg, uid, target_sdk);
        p.bubble_preference = pref;
        p.app_user_locked_fields |= USER_LOCKED_ALLOW_BUBBLE;
    }

    pub fn app_locked_fields(&self, pkg: &str, uid: i32) -> i32 {
        self.find(pkg, uid).map_or(0, |p| p.app_user_locked_fields)
    }

    /// `isGroupBlocked`.
    pub fn is_group_blocked(&self, pkg: &str, uid: i32, group_id: Option<&str>) -> bool {
        let Some(g) = group_id else { return false };
        self.find(pkg, uid).and_then(|p| p.group(g)).is_some_and(|g| g.blocked)
    }

    /// `onlyHasDefaultChannel`.
    pub fn only_has_default_channel(&mut self, pkg: &str, uid: i32, target_sdk: i32) -> bool {
        let r = self.get_or_create(pkg, uid, target_sdk);
        r.channel(DEFAULT_CHANNEL_ID).is_some() && r.channels.len() == 1
    }

    // ---- groups ---------------------------------------------------------------------------------

    /// `createNotificationChannelGroup`. Returns whether the stored group changed.
    pub fn create_group(
        &mut self,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        mut group: NotificationChannelGroup,
        from_target_app: bool,
    ) -> NResult<bool> {
        if group.name.is_empty() {
            return Err(NotifyError::illegal_argument("group.getName() can't be empty"));
        }
        let r = self.get_or_create(pkg, uid, target_sdk);
        if r.groups.len() >= NOTIFICATION_CHANNEL_GROUP_COUNT_LIMIT {
            return Err(NotifyError::illegal_state("Limit exceed; cannot create more groups"));
        }
        if from_target_app {
            group.blocked = false;
        }
        let old = r.group(&group.id).cloned();
        if let Some(old) = &old {
            group.channels = old.channels.clone();
            if from_target_app {
                // apps can't update the blocked status
                group.blocked = old.blocked;
                group.unlock_fields(group.user_locked_fields);
                group.lock_fields(old.user_locked_fields);
            } else if group.blocked != old.blocked {
                group.lock_fields(GROUP_USER_LOCKED_BLOCKED_STATE);
            }
        }
        let changed = old.as_ref().is_none_or(|o| !o.same_settings(&group));
        if let Some(slot) = r.groups.iter_mut().find(|g| g.id == group.id) {
            *slot = group;
        } else {
            r.groups.push(group);
        }
        Ok(changed)
    }

    pub fn get_group(&self, pkg: &str, uid: i32, id: &str) -> Option<NotificationChannelGroup> {
        self.find(pkg, uid).and_then(|p| p.group(id)).cloned()
    }

    /// `getNotificationChannelGroupWithChannels`: the group populated with its live channels.
    pub fn get_group_with_channels(
        &self,
        pkg: &str,
        uid: i32,
        id: &str,
        include_deleted: bool,
    ) -> Option<NotificationChannelGroup> {
        let p = self.find(pkg, uid)?;
        let mut g = p.group(id)?.clone();
        g.channels = p
            .channels
            .iter()
            .filter(|c| c.group.as_deref() == Some(id) && (include_deleted || !c.deleted))
            .cloned()
            .collect();
        Some(g)
    }

    /// `getNotificationChannelGroups(pkg, uid, forAllGroups)`: every group populated with its channels,
    /// plus a synthetic group (empty id) holding the channels without a group, like Android returns
    /// for `NotificationManager.getNotificationChannelGroups`? No: Android returns only real groups;
    /// the ungrouped channels are exposed through `getNotificationChannels`. We keep that.
    pub fn get_groups(&self, pkg: &str, uid: i32, include_deleted: bool) -> Vec<NotificationChannelGroup> {
        let Some(p) = self.find(pkg, uid) else { return Vec::new() };
        p.groups
            .iter()
            .map(|g| {
                let mut g = g.clone();
                g.channels = p
                    .channels
                    .iter()
                    .filter(|c| c.group.as_deref() == Some(g.id.as_str()) && (include_deleted || !c.deleted))
                    .cloned()
                    .collect();
                g
            })
            .collect()
    }

    pub fn get_groups_without_channels(&self, pkg: &str, uid: i32) -> Vec<NotificationChannelGroup> {
        self.find(pkg, uid).map(|p| p.groups.clone()).unwrap_or_default()
    }

    /// `deleteNotificationChannelGroup`: removes the group and marks its channels deleted. Returns the
    /// deleted channels and the group that was removed.
    pub fn delete_group(
        &mut self,
        pkg: &str,
        uid: i32,
        group_id: &str,
        now_ms: i64,
    ) -> (Vec<NotificationChannel>, Option<NotificationChannelGroup>) {
        let mut deleted = Vec::new();
        let mut removed = None;
        let Some(r) = self.find_mut(pkg, uid) else { return (deleted, removed) };
        if group_id.is_empty() {
            return (deleted, removed);
        }
        if let Some(i) = r.groups.iter().position(|g| g.id == group_id) {
            removed = Some(r.groups.remove(i));
        }
        for c in r.channels.iter_mut() {
            if c.group.as_deref() == Some(group_id) {
                if !c.deleted {
                    c.deleted = true;
                    c.deleted_time_ms = now_ms;
                }
                deleted.push(c.clone());
            }
        }
        (deleted, removed)
    }

    // ---- channels ---------------------------------------------------------------------------------

    /// `createNotificationChannel` (apps: `from_target_app`; the system may replace a channel
    /// outright with `from_target_app = false`).
    #[allow(clippy::too_many_arguments)]
    pub fn create_channel(
        &mut self,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        mut channel: NotificationChannel,
        from_target_app: bool,
        has_dnd_access: bool,
        from_system_or_system_ui: bool,
        current_user_has_priority_channels: bool,
    ) -> NResult<CreateChannelOutcome> {
        if channel.name.is_empty() {
            return Err(NotifyError::illegal_argument(""));
        }
        if !(IMPORTANCE_NONE..=IMPORTANCE_MAX).contains(&channel.importance) {
            return Err(NotifyError::illegal_argument("Invalid importance level"));
        }
        let r = self.get_or_create(pkg, uid, target_sdk);
        if let Some(g) = &channel.group {
            if r.group(g).is_none() {
                return Err(NotifyError::illegal_argument("NotificationChannelGroup doesn't exist"));
            }
        }
        if channel.id == DEFAULT_CHANNEL_ID {
            return Err(NotifyError::illegal_argument("Reserved id"));
        }
        // Only the user can update bundle channel settings
        if !from_system_or_system_ui && is_system_reserved_channel(&channel.id) {
            return Ok(CreateChannelOutcome::default());
        }
        let existing = r.channel(&channel.id).cloned();
        let mut out = CreateChannelOutcome::default();
        if let (Some(existing), true) = (existing.as_ref(), from_target_app) {
            // Actually modifying an existing channel: keep most of the existing settings
            let ex = r.channel_mut(&channel.id).expect("exists");
            let mut was_undeleted = false;
            if ex.deleted {
                ex.deleted = false;
                ex.deleted_time_ms = -1;
                out.changed = true;
                was_undeleted = true;
            }
            if channel.name != ex.name {
                ex.name = channel.name.clone();
                out.changed = true;
            }
            if channel.description != ex.description {
                ex.description = channel.description.clone();
                out.changed = true;
            }
            if channel.blockable_system != ex.blockable_system {
                ex.blockable_system = channel.blockable_system;
                out.changed = true;
            }
            if channel.group.is_some() && ex.group.is_none() {
                ex.group = channel.group.clone();
                out.changed = true;
            }
            // Apps are allowed to downgrade channel importance if the user has not changed any
            // fields on this channel yet. (Never raise: only the user can.)
            let previous_importance = ex.importance;
            if ex.user_locked_fields == 0 && channel.importance < ex.importance {
                ex.importance = channel.importance;
                out.changed = true;
            }
            // system apps and dnd access apps can bypass dnd if the user hasn't changed any fields
            if ex.user_locked_fields == 0 && has_dnd_access {
                let bypass = channel.bypass_dnd;
                if bypass != ex.bypass_dnd || was_undeleted {
                    ex.bypass_dnd = bypass;
                    out.changed = true;
                    if bypass != current_user_has_priority_channels || previous_importance != ex.importance {
                        out.needs_dnd_change = true;
                    }
                }
            }
            if ex.original_importance == IMPORTANCE_UNSPECIFIED {
                ex.original_importance = channel.importance;
                out.changed = true;
            }
            let _ = existing;
            return Ok(out);
        }

        if r.channels.len() >= NOTIFICATION_CHANNEL_COUNT_LIMIT {
            return Err(NotifyError::illegal_state("Limit exceed; cannot create more channels"));
        }
        out.changed = true;
        // Reset fields that apps aren't allowed to set.
        if from_target_app && !has_dnd_access {
            channel.bypass_dnd = r.priority == PRIORITY_MAX;
        }
        if from_target_app {
            channel.lockscreen_visibility = r.visibility;
            channel.allow_bubbles = existing.as_ref().map_or(DEFAULT_ALLOW_BUBBLE, |e| e.allow_bubbles);
            channel.important_conversation = false;
        }
        let locked = channel.user_locked_fields;
        channel.unlock_fields(locked);
        channel.importance_locked_by_critical_device_function = r.default_app_locked_importance || r.fixed_importance;
        if channel.lockscreen_visibility == VISIBILITY_PUBLIC {
            channel.lockscreen_visibility = VISIBILITY_NO_OVERRIDE;
        }
        if !r.show_badge {
            channel.show_badge = false;
        }
        channel.original_importance = channel.importance;
        if let Some(parent) = &channel.parent_channel_id {
            if r.channel(parent).is_none() {
                return Err(NotifyError::illegal_argument(
                    "Tried to create a conversation channel without a preexisting parent",
                ));
            }
        }
        if channel.bypass_dnd != current_user_has_priority_channels {
            out.needs_dnd_change = true;
        }
        r.put_channel(channel);
        Ok(out)
    }

    /// `updateNotificationChannel`. Returns `(changed, needs_dnd_change)`.
    pub fn update_channel(
        &mut self,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        mut updated: NotificationChannel,
        from_user: bool,
        current_user_has_priority_channels: bool,
    ) -> NResult<(bool, bool)> {
        let r = self.get_or_create(pkg, uid, target_sdk);
        let Some(channel) = r.channel(&updated.id).filter(|c| !c.deleted).cloned() else {
            return Err(NotifyError::illegal_argument("Channel does not exist"));
        };
        if updated.lockscreen_visibility == VISIBILITY_PUBLIC {
            updated.lockscreen_visibility = VISIBILITY_NO_OVERRIDE;
        }
        if from_user {
            updated.lock_fields(channel.user_locked_fields);
            lock_fields_for_update(&channel, &mut updated);
        } else {
            let l = updated.user_locked_fields;
            updated.unlock_fields(l);
        }
        if channel.importance_locked_by_critical_device_function
            && !(channel.is_blockable() || channel.importance == IMPORTANCE_NONE)
        {
            updated.importance = channel.importance;
        }
        r.put_channel(updated.clone());
        let mut changed = false;
        let mut needs_dnd = false;
        if r.channel(DEFAULT_CHANNEL_ID).is_some() && r.channels.len() == 1 {
            r.priority = if updated.bypass_dnd { PRIORITY_MAX } else { PRIORITY_DEFAULT };
            r.visibility = updated.lockscreen_visibility;
            r.show_badge = updated.show_badge;
            changed = true;
        }
        if channel != updated {
            changed = true;
        }
        if updated.bypass_dnd != current_user_has_priority_channels || channel.importance != updated.importance {
            needs_dnd = true;
            changed = true;
        }
        Ok((changed, needs_dnd))
    }

    /// `unlockNotificationChannelImportance`.
    pub fn unlock_channel_importance(&mut self, pkg: &str, uid: i32, target_sdk: i32, id: &str) -> NResult<()> {
        let r = self.get_or_create(pkg, uid, target_sdk);
        match r.channel_mut(id) {
            Some(c) if !c.deleted => {
                c.unlock_fields(USER_LOCKED_IMPORTANCE);
                Ok(())
            }
            _ => Err(NotifyError::illegal_argument("Channel does not exist")),
        }
    }

    /// `unlockAllNotificationChannels`.
    pub fn unlock_all_channels(&mut self) {
        for p in &mut self.packages {
            for c in &mut p.channels {
                c.user_locked_fields = 0;
            }
        }
    }

    /// `getNotificationChannel` / `getConversationNotificationChannel`.
    pub fn get_channel(
        &mut self,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        channel_id: Option<&str>,
        conversation_id: Option<&str>,
        return_parent_if_none: bool,
        include_deleted: bool,
    ) -> Option<NotificationChannel> {
        if uid == INVALID_UID {
            return None;
        }
        let r = self.get_or_create(pkg, uid, target_sdk);
        let channel_id = channel_id.unwrap_or(DEFAULT_CHANNEL_ID);
        if let Some(conv) = conversation_id {
            let found = r.channels.iter().find(|nc| {
                nc.conversation_id.as_deref() == Some(conv)
                    && nc.parent_channel_id.as_deref() == Some(channel_id)
                    && (include_deleted || !nc.deleted)
            });
            if let Some(f) = found {
                return Some(f.clone());
            }
        }
        if return_parent_if_none {
            if let Some(nc) = r.channel(channel_id) {
                if include_deleted || !nc.deleted {
                    return Some(nc.clone());
                }
            }
        }
        None
    }

    /// `getNotificationChannels(pkg, uid, includeDeleted, includeBundles)`.
    pub fn get_channels(
        &mut self,
        pkg: &str,
        uid: i32,
        target_sdk: i32,
        include_deleted: bool,
        include_bundles: bool,
    ) -> Vec<NotificationChannel> {
        if uid == INVALID_UID {
            return Vec::new();
        }
        let r = self.get_or_create(pkg, uid, target_sdk);
        r.channels
            .iter()
            .filter(|c| (include_deleted || !c.deleted) && (include_bundles || !is_system_reserved_channel(&c.id)))
            .cloned()
            .collect()
    }

    /// `deleteNotificationChannel`: soft delete. Returns whether it newly deleted a channel.
    pub fn delete_channel(&mut self, pkg: &str, uid: i32, channel_id: &str, now_ms: i64) -> bool {
        let Some(r) = self.find_mut(pkg, uid) else { return false };
        match r.channel_mut(channel_id) {
            Some(c) if !c.deleted => {
                c.deleted = true;
                c.deleted_time_ms = now_ms;
                true
            }
            _ => false,
        }
    }

    /// `permanentlyDeleteNotificationChannel`.
    pub fn permanently_delete_channel(&mut self, pkg: &str, uid: i32, channel_id: &str) {
        if let Some(r) = self.find_mut(pkg, uid) {
            r.channels.retain(|c| c.id != channel_id);
        }
    }

    /// `getDeletedChannelCount`.
    pub fn deleted_channel_count(&self, pkg: &str, uid: i32) -> usize {
        self.find(pkg, uid).map_or(0, |r| r.channels.iter().filter(|c| c.deleted).count())
    }

    /// `getBlockedChannelCount`: live channels at importance NONE.
    pub fn blocked_channel_count(&self, pkg: &str, uid: i32) -> usize {
        self.find(pkg, uid)
            .map_or(0, |r| r.channels.iter().filter(|c| !c.deleted && c.importance == IMPORTANCE_NONE).count())
    }

    /// `getNotificationChannelsBypassingDnd`.
    pub fn channels_bypassing_dnd(&self, pkg: &str, uid: i32) -> Vec<NotificationChannel> {
        let Some(r) = self.find(pkg, uid) else { return Vec::new() };
        r.channels.iter().filter(|c| channel_is_live(r, c) && c.bypass_dnd).cloned().collect()
    }

    /// `PreferencesHelper.syncHasPriorityChannels`: does any live channel bypass DND?
    pub fn has_priority_channels(&self) -> bool {
        self.packages.iter().any(|r| r.channels.iter().any(|c| channel_is_live(r, c) && c.bypass_dnd))
    }

    /// `getPackagesBypassingDnd`.
    pub fn packages_bypassing_dnd(&self) -> Vec<(String, i32)> {
        self.packages
            .iter()
            .filter(|r| r.channels.iter().any(|c| channel_is_live(r, c) && c.bypass_dnd))
            .map(|r| (r.pkg.clone(), r.uid))
            .collect()
    }

    /// `getPackagesWithAnyChannels`.
    pub fn packages_with_any_channels(&self) -> Vec<String> {
        let mut v: Vec<String> =
            self.packages.iter().filter(|r| !r.channels.is_empty()).map(|r| r.pkg.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// `isDelegateAllowed(sourcePkg, sourceUid, potentialDelegatePkg, potentialDelegateUid)`.
    pub fn is_delegate_allowed(&self, source_pkg: &str, source_uid: i32, delegate_pkg: &str, delegate_uid: i32) -> bool {
        self.find(source_pkg, source_uid)
            .and_then(|p| p.delegate.as_ref())
            .is_some_and(|d| d.enabled && d.pkg == delegate_pkg && d.uid == delegate_uid)
    }

    pub fn set_delegate(&mut self, source_pkg: &str, source_uid: i32, target_sdk: i32, delegate: Option<Delegate>) {
        self.get_or_create(source_pkg, source_uid, target_sdk).delegate = delegate;
    }

    pub fn delegate(&self, source_pkg: &str, source_uid: i32) -> Option<Delegate> {
        self.find(source_pkg, source_uid).and_then(|p| p.delegate.clone())
    }

    // ---- persistence ----------------------------------------------------------------------------------

    /// Append this state in the text format.
    pub fn write_text(&self, out: &mut String) {
        LineWriter::new("prefs").b("hide_silent", self.hide_silent_status_icons).finish(out);
        for p in &self.packages {
            LineWriter::new("pkg")
                .s("name", &p.pkg)
                .i("uid", p.uid as i64)
                .i("importance", p.importance as i64)
                .i("priority", p.priority as i64)
                .i("visibility", p.visibility as i64)
                .b("showbadge", p.show_badge)
                .i("bubbles", p.bubble_preference as i64)
                .i("locked", p.app_user_locked_fields as i64)
                .b("deflocked", p.default_app_locked_importance)
                .b("fixed", p.fixed_importance)
                .finish(out);
            if let Some(d) = &p.delegate {
                LineWriter::new("delegate")
                    .s("pkg", &p.pkg)
                    .i("uid", p.uid as i64)
                    .s("dpkg", &d.pkg)
                    .i("duid", d.uid as i64)
                    .b("enabled", d.enabled)
                    .finish(out);
            }
            for g in &p.groups {
                LineWriter::new("group")
                    .s("pkg", &p.pkg)
                    .i("uid", p.uid as i64)
                    .s("id", &g.id)
                    .s("name", &g.name)
                    .opt("desc", &g.description)
                    .b("blocked", g.blocked)
                    .i("locked", g.user_locked_fields as i64)
                    .finish(out);
            }
            for c in &p.channels {
                let pattern = c
                    .vibration_pattern
                    .as_ref()
                    .map(|p| p.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","));
                LineWriter::new("channel")
                    .s("pkg", &p.pkg)
                    .i("uid", p.uid as i64)
                    .s("id", &c.id)
                    .s("name", &c.name)
                    .opt("desc", &c.description)
                    .i("importance", c.importance as i64)
                    .b("bypass", c.bypass_dnd)
                    .i("vis", c.lockscreen_visibility as i64)
                    .opt("sound", &c.sound)
                    .i("usage", c.audio_usage as i64)
                    .b("lights", c.lights)
                    .i("lightcolor", c.light_color as i64)
                    .b("vib", c.vibration_enabled)
                    .opt("vibpattern", &pattern)
                    .b("badge", c.show_badge)
                    .opt("group", &c.group)
                    .b("deleted", c.deleted)
                    .i("deletedat", c.deleted_time_ms)
                    .b("blockable", c.blockable_system)
                    .i("allowbubbles", c.allow_bubbles as i64)
                    .i("locked", c.user_locked_fields as i64)
                    .i("origimp", c.original_importance as i64)
                    .b("impconv", c.important_conversation)
                    .opt("parent", &c.parent_channel_id)
                    .opt("conv", &c.conversation_id)
                    .b("demoted", c.demoted)
                    .b("critlocked", c.importance_locked_by_critical_device_function)
                    .b("taskshown", c.user_visible_task_shown)
                    .finish(out);
            }
        }
    }

    /// Consume one line if it belongs to the preferences. Returns whether it was consumed.
    pub fn read_line(&mut self, l: &Line) -> bool {
        match l.tag.as_str() {
            "prefs" => {
                self.hide_silent_status_icons = l.b("hide_silent", true);
                true
            }
            "pkg" => {
                let pkg = l.s("name");
                let uid = l.i32("uid", INVALID_UID);
                let mut p = PackagePrefs::new(&pkg, uid);
                p.importance = l.i32("importance", DEFAULT_IMPORTANCE);
                p.priority = l.i32("priority", DEFAULT_PRIORITY);
                p.visibility = l.i32("visibility", DEFAULT_VISIBILITY);
                p.show_badge = l.b("showbadge", true);
                p.bubble_preference = l.i32("bubbles", 0);
                p.app_user_locked_fields = l.i32("locked", 0);
                p.default_app_locked_importance = l.b("deflocked", false);
                p.fixed_importance = l.b("fixed", false);
                self.packages.retain(|x| !(x.pkg == p.pkg && x.uid == p.uid));
                self.packages.push(p);
                true
            }
            "delegate" => {
                if let Some(p) = self.find_mut(&l.s("pkg"), l.i32("uid", INVALID_UID)) {
                    p.delegate = Some(Delegate { pkg: l.s("dpkg"), uid: l.i32("duid", INVALID_UID), enabled: l.b("enabled", true) });
                }
                true
            }
            "group" => {
                if let Some(p) = self.find_mut(&l.s("pkg"), l.i32("uid", INVALID_UID)) {
                    let mut g = NotificationChannelGroup::new(&l.s("id"), &l.s("name"));
                    g.description = l.opt("desc");
                    g.blocked = l.b("blocked", false);
                    g.user_locked_fields = l.i32("locked", 0);
                    p.groups.push(g);
                }
                true
            }
            "channel" => {
                if let Some(p) = self.find_mut(&l.s("pkg"), l.i32("uid", INVALID_UID)) {
                    let mut c = NotificationChannel::new(&l.s("id"), &l.s("name"), l.i32("importance", IMPORTANCE_UNSPECIFIED));
                    c.description = l.opt("desc");
                    c.bypass_dnd = l.b("bypass", false);
                    c.lockscreen_visibility = l.i32("vis", VISIBILITY_NO_OVERRIDE);
                    c.sound = l.opt("sound");
                    c.audio_usage = l.i32("usage", USAGE_NOTIFICATION);
                    c.lights = l.b("lights", false);
                    c.light_color = l.i32("lightcolor", 0);
                    c.vibration_enabled = l.b("vib", false);
                    c.vibration_pattern = l
                        .opt("vibpattern")
                        .map(|s| s.split(',').filter_map(|x| x.parse().ok()).collect::<Vec<i64>>());
                    c.show_badge = l.b("badge", true);
                    c.group = l.opt("group");
                    c.deleted = l.b("deleted", false);
                    c.deleted_time_ms = l.i("deletedat", -1);
                    c.blockable_system = l.b("blockable", false);
                    c.allow_bubbles = l.i32("allowbubbles", DEFAULT_ALLOW_BUBBLE);
                    c.user_locked_fields = l.i32("locked", 0);
                    c.original_importance = l.i32("origimp", IMPORTANCE_UNSPECIFIED);
                    c.important_conversation = l.b("impconv", false);
                    c.parent_channel_id = l.opt("parent");
                    c.conversation_id = l.opt("conv");
                    c.demoted = l.b("demoted", false);
                    c.importance_locked_by_critical_device_function = l.b("critlocked", false);
                    c.user_visible_task_shown = l.b("taskshown", false);
                    p.channels.push(c);
                }
                true
            }
            _ => false,
        }
    }
}

/// `channelIsLiveLocked`: not deleted, not blocked, group not blocked.
fn channel_is_live(r: &PackagePrefs, c: &NotificationChannel) -> bool {
    if c.deleted || c.importance == IMPORTANCE_NONE {
        return false;
    }
    match &c.group {
        Some(g) => !r.group(g).is_some_and(|g| g.blocked),
        None => true,
    }
}

/// `lockFieldsForUpdateLocked`: lock every field the user changed.
fn lock_fields_for_update(original: &NotificationChannel, update: &mut NotificationChannel) {
    if original.bypass_dnd != update.bypass_dnd {
        update.lock_fields(USER_LOCKED_PRIORITY);
    }
    if original.lockscreen_visibility != update.lockscreen_visibility {
        update.lock_fields(USER_LOCKED_VISIBILITY);
    }
    if original.importance != update.importance {
        update.lock_fields(USER_LOCKED_IMPORTANCE);
    }
    if original.lights != update.lights || original.light_color != update.light_color {
        update.lock_fields(USER_LOCKED_LIGHTS);
    }
    if original.sound != update.sound {
        update.lock_fields(USER_LOCKED_SOUND);
    }
    if original.vibration_pattern != update.vibration_pattern || original.vibration_enabled != update.vibration_enabled {
        update.lock_fields(USER_LOCKED_VIBRATION);
    }
    if original.show_badge != update.show_badge {
        update.lock_fields(USER_LOCKED_SHOW_BADGE);
    }
    if original.allow_bubbles != update.allow_bubbles {
        update.lock_fields(USER_LOCKED_ALLOW_BUBBLE);
    }
}
