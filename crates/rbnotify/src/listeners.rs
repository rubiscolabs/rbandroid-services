//! Notification listeners (`NotificationListeners` / `ManagedServices`) and the ranking updates sent to
//! them. The Rubisco shell is the privileged listener; real `NotificationListenerService` apps can
//! register too when their component is listed in `enabled_notification_listeners`.

use std::sync::Arc;

use crate::channel::{NotificationChannel, NotificationChannelGroup};
use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::host::{Caller, Effect, Host, ListenerEvent, ListenerId};
use crate::ranking::{make_ranking, RankingUpdate};
use crate::record::Record;
use crate::service::NotificationService;
use crate::types::ShellNotification;

/// Setting key holding the colon separated list of enabled listener components.
pub const SETTING_ENABLED_NOTIFICATION_LISTENERS: &str = "enabled_notification_listeners";

/// `ManagedServiceInfo` of a connected listener.
#[derive(Debug, Clone)]
pub struct ListenerInfo {
    pub id: ListenerId,
    /// Flattened component (`pkg/cls`).
    pub component: String,
    /// The user it listens for (`USER_ALL` for the shell).
    pub user_id: i32,
    /// Uid of the registering process.
    pub uid: i32,
    /// System UI class listener: sees everything of its users.
    pub privileged: bool,
    /// `requestHintsFromListener`.
    pub requested_hints: i32,
    /// `setOnNotificationPostedTrimFromListener` (`TRIM_FULL` 0 / `TRIM_LIGHT` 1): adapter detail.
    pub trim: i32,
    /// Keys this listener marked as seen.
    pub seen_keys: Vec<String>,
    pub(crate) last_ranking: RankingUpdate,
}

/// Package of a flattened component (`pkg/cls`).
pub fn component_package(component: &str) -> &str {
    component.split('/').next().unwrap_or(component)
}

/// `ComponentName.unflattenFromString` + `flattenToString`: expand a leading-dot class.
pub fn normalize_component(c: &str) -> String {
    match c.split_once('/') {
        Some((pkg, cls)) if cls.starts_with('.') => format!("{pkg}/{pkg}{cls}"),
        _ => c.to_string(),
    }
}

impl NotificationService {
    /// Components listed in `enabled_notification_listeners`.
    pub fn enabled_listener_components(&self, host: &dyn Host) -> Vec<String> {
        host.setting(SETTING_ENABLED_NOTIFICATION_LISTENERS)
            .unwrap_or_default()
            .split(':')
            .filter(|s| !s.is_empty())
            .map(normalize_component)
            .collect()
    }

    fn is_component_enabled(&self, host: &dyn Host, component: &str) -> bool {
        let c = normalize_component(component);
        self.enabled_listener_components(host).iter().any(|e| *e == c)
    }

    /// `isListenerPackage`: some connected listener belongs to `pkg`.
    pub(crate) fn is_listener_package(&self, pkg: &str) -> bool {
        self.listeners.iter().any(|l| component_package(&l.component) == pkg)
    }

    pub(crate) fn listener_index(&self, id: ListenerId) -> NResult<usize> {
        self.listeners.iter().position(|l| l.id == id).ok_or_else(|| {
            NotifyError::security(format!("Disallowed call from unknown notification listener: ListenerId({})", id.0))
        })
    }

    /// `isVisibleToListener` (reduced: user match + must have been posted with a small icon).
    pub(crate) fn listener_sees(info: &ListenerInfo, r: &Record) -> bool {
        r.visible_to_listeners() && Self::listener_sees_user(info, r.user_id)
    }

    pub(crate) fn listener_sees_user(info: &ListenerInfo, user_id: i32) -> bool {
        info.user_id == USER_ALL || user_id == USER_ALL || info.user_id == user_id
    }

    /// `makeRankingUpdateLocked(listener)`.
    pub(crate) fn make_ranking_update(&self, info: &ListenerInfo) -> RankingUpdate {
        let mut rankings = Vec::new();
        for r in &self.posted {
            if !Self::listener_sees(info, r) {
                continue;
            }
            rankings.push(make_ranking(r, rankings.len() as i32));
        }
        RankingUpdate { rankings }
    }

    /// Registration data of a connected listener (hints, trim, component, user).
    pub fn listener_info(&self, listener: ListenerId) -> Option<&ListenerInfo> {
        self.listeners.iter().find(|l| l.id == listener)
    }

    /// The current ranking as one listener sees it.
    pub fn ranking_for(&self, listener: ListenerId) -> NResult<RankingUpdate> {
        let i = self.listener_index(listener)?;
        Ok(self.make_ranking_update(&self.listeners[i]))
    }

    fn send(&mut self, host: &mut dyn Host, idx: usize, ranking: RankingUpdate, make: impl FnOnce(RankingUpdate) -> ListenerEvent) {
        let id = self.listeners[idx].id;
        self.listeners[idx].last_ranking = ranking.clone();
        host.emit(Effect::Listener { listener: id, event: make(ranking) });
    }

    /// `notifyPostedLocked(r, old)`.
    pub(crate) fn notify_posted(&mut self, host: &mut dyn Host, r: &Record, old: Option<&Record>) {
        let shell = r.to_shell();
        for i in 0..self.listeners.len() {
            let info = self.listeners[i].clone();
            if self.notify_privileged_only && !info.privileged {
                continue;
            }
            let old_visible = old.is_some_and(|o| Self::listener_sees(&info, o));
            let visible = Self::listener_sees(&info, r);
            if !old_visible && !visible {
                continue;
            }
            let ranking = self.make_ranking_update(&info);
            if old_visible && !visible {
                let old_shell = old.expect("old visible").to_shell();
                self.send(host, i, ranking, |ranking| ListenerEvent::Removed {
                    notification: old_shell,
                    ranking,
                    reason: REASON_USER_STOPPED,
                });
                continue;
            }
            let n = Arc::clone(&shell);
            self.send(host, i, ranking, |ranking| ListenerEvent::Posted { notification: n, ranking });
        }
    }

    /// `notifyRemovedLocked(r, reason)`. `r` must already be out of the posted list.
    pub(crate) fn notify_removed(&mut self, host: &mut dyn Host, r: &Record, reason: i32) {
        let shell = r.to_shell();
        for i in 0..self.listeners.len() {
            let info = self.listeners[i].clone();
            if !Self::listener_sees(&info, r) {
                continue;
            }
            let ranking = self.make_ranking_update(&info);
            let n = Arc::clone(&shell);
            self.send(host, i, ranking, |ranking| ListenerEvent::Removed { notification: n, ranking, reason });
        }
    }

    /// `notifyRankingUpdateLocked`: send a fresh ranking to every listener whose view changed.
    pub(crate) fn notify_ranking_changed(&mut self, host: &mut dyn Host) {
        for i in 0..self.listeners.len() {
            let info = self.listeners[i].clone();
            let update = self.make_ranking_update(&info);
            if update.same_for_update(&info.last_ranking) {
                continue;
            }
            self.send(host, i, update, |ranking| ListenerEvent::RankingUpdate { ranking });
        }
    }

    pub(crate) fn notify_channel_changed(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        user_id: i32,
        channel: NotificationChannel,
        modification_type: i32,
    ) {
        for l in self.listeners.clone() {
            if !Self::listener_sees_user(&l, user_id) {
                continue;
            }
            host.emit(Effect::Listener {
                listener: l.id,
                event: ListenerEvent::ChannelModification {
                    package: pkg.to_string(),
                    user_id,
                    channel: channel.clone(),
                    modification_type,
                },
            });
        }
    }

    pub(crate) fn notify_channel_group_changed(
        &mut self,
        host: &mut dyn Host,
        pkg: &str,
        user_id: i32,
        group: NotificationChannelGroup,
        modification_type: i32,
    ) {
        for l in self.listeners.clone() {
            if !Self::listener_sees_user(&l, user_id) {
                continue;
            }
            host.emit(Effect::Listener {
                listener: l.id,
                event: ListenerEvent::ChannelGroupModification {
                    package: pkg.to_string(),
                    user_id,
                    group: group.clone(),
                    modification_type,
                },
            });
        }
    }

    // ---- registration ------------------------------------------------------------------------------------

    /// `INotificationManager.registerListener(listener, component, userid)`.
    ///
    /// The shell (system or `STATUS_BAR_SERVICE` holder) may register any component; any other caller
    /// must be a component listed in `enabled_notification_listeners`. Sends `onListenerConnected` with
    /// the current ranking; the listener then pulls `getActiveNotificationsFromListener`.
    pub fn register_listener(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        listener: ListenerId,
        component: &str,
        user_id: i32,
    ) -> NResult<()> {
        let privileged = self.is_caller_system_or_system_ui(host, caller);
        let component = normalize_component(component);
        if !privileged {
            if !self.is_component_enabled(host, &component) {
                return Err(NotifyError::security(format!(
                    "INotificationManager.registerListener: uid {} does not have {PERM_STATUS_BAR_SERVICE}.",
                    caller.uid
                )));
            }
            if !self.is_caller_same_app(host, component_package(&component), caller.uid) {
                return Err(NotifyError::security(format!(
                    "Package {} is not owned by uid {}",
                    component_package(&component),
                    caller.uid
                )));
            }
        }
        // a re-registration replaces the old connection
        self.listeners.retain(|l| l.id != listener);
        let mut info = ListenerInfo {
            id: listener,
            component,
            user_id,
            uid: caller.uid,
            privileged,
            requested_hints: 0,
            trim: 0,
            seen_keys: Vec::new(),
            last_ranking: RankingUpdate::default(),
        };
        let ranking = self.make_ranking_update(&info);
        info.last_ranking = ranking.clone();
        self.listeners.push(info);
        host.emit(Effect::Listener { listener, event: ListenerEvent::Connected { ranking } });
        Ok(())
    }

    /// `INotificationManager.unregisterListener(listener, userid)`: the listener asked to go away; no
    /// callback is made to it.
    pub fn unregister_listener(&mut self, host: &mut dyn Host, listener: ListenerId, _user_id: i32) {
        if self.listeners.iter().any(|l| l.id == listener) {
            self.listeners.retain(|l| l.id != listener);
            self.update_listener_hints(host);
        }
    }

    /// The listener's process died (binder death): same as unregistering.
    pub fn on_listener_died(&mut self, host: &mut dyn Host, listener: ListenerId) {
        self.unregister_listener(host, listener, USER_ALL);
    }

    // ---- listener side queries ----------------------------------------------------------------------------

    /// `getActiveNotificationsFromListener(token, keys, trim)`.
    pub fn get_active_notifications_from_listener(
        &self,
        listener: ListenerId,
        keys: Option<&[String]>,
    ) -> NResult<Vec<Arc<ShellNotification>>> {
        let i = self.listener_index(listener)?;
        let info = &self.listeners[i];
        let out = match keys {
            Some(keys) => keys
                .iter()
                .filter_map(|k| self.find_record(k))
                .filter(|r| Self::listener_sees(info, r))
                .map(|r| r.to_shell())
                .collect(),
            None => self.posted.iter().filter(|r| Self::listener_sees(info, r)).map(|r| r.to_shell()).collect(),
        };
        Ok(out)
    }

    /// `getSnoozedNotificationsFromListener(token, trim)`.
    pub fn get_snoozed_notifications_from_listener(&self, listener: ListenerId) -> NResult<Vec<Arc<ShellNotification>>> {
        let i = self.listener_index(listener)?;
        let info = &self.listeners[i];
        Ok(self.snoozes.snoozed.iter().filter(|s| Self::listener_sees(info, &s.record)).map(|s| s.record.to_shell()).collect())
    }

    /// `getHistoricalNotifications(count, includeSnoozed)`: most recently removed first.
    pub fn get_historical_notifications(&self, count: usize, include_snoozed: bool) -> Vec<Arc<ShellNotification>> {
        self.archive
            .iter()
            .rev()
            .filter(|a| include_snoozed || a.reason != REASON_SNOOZED)
            .take(count)
            .map(|a| Arc::clone(&a.notification))
            .collect()
    }

    /// `setNotificationsShownFromListener(token, keys)`.
    pub fn set_notifications_shown_from_listener(&mut self, listener: ListenerId, keys: &[String]) -> NResult<()> {
        let i = self.listener_index(listener)?;
        let info = self.listeners[i].clone();
        for k in keys {
            let Some(idx) = self.find_index(k) else { continue };
            if !Self::listener_sees_user(&info, self.posted[idx].user_id) {
                continue;
            }
            self.posted[idx].seen = true;
            if !self.listeners[i].seen_keys.contains(k) {
                self.listeners[i].seen_keys.push(k.clone());
            }
        }
        Ok(())
    }

    /// `setOnNotificationPostedTrimFromListener`.
    pub fn set_on_notification_posted_trim_from_listener(&mut self, listener: ListenerId, trim: i32) -> NResult<()> {
        let i = self.listener_index(listener)?;
        self.listeners[i].trim = trim;
        Ok(())
    }

    // ---- hints and interruption filter -----------------------------------------------------------------------

    pub(crate) fn update_listener_hints(&mut self, host: &mut dyn Host) {
        let hints = self.listeners.iter().fold(0, |h, l| h | l.requested_hints);
        if hints == self.listener_hints {
            return;
        }
        self.listener_hints = hints;
        for l in self.listeners.clone() {
            host.emit(Effect::Listener { listener: l.id, event: ListenerEvent::HintsChanged { hints } });
        }
        // hints disable effects only; nothing to re-sort
    }

    /// `requestHintsFromListener(token, hints)`.
    pub fn request_hints_from_listener(&mut self, host: &mut dyn Host, listener: ListenerId, hints: i32) -> NResult<()> {
        let i = self.listener_index(listener)?;
        let allowed = HINT_HOST_DISABLE_EFFECTS | HINT_HOST_DISABLE_NOTIFICATION_EFFECTS | HINT_HOST_DISABLE_CALL_EFFECTS;
        self.listeners[i].requested_hints = hints & allowed;
        self.update_listener_hints(host);
        Ok(())
    }

    /// `clearRequestedListenerHints(token)`.
    pub fn clear_requested_listener_hints(&mut self, host: &mut dyn Host, listener: ListenerId) -> NResult<()> {
        let i = self.listener_index(listener)?;
        self.listeners[i].requested_hints = 0;
        self.update_listener_hints(host);
        Ok(())
    }

    /// `getHintsFromListener(token)`: the combined hints currently in effect.
    pub fn get_hints_from_listener(&self, listener: ListenerId) -> NResult<i32> {
        self.listener_index(listener)?;
        Ok(self.listener_hints)
    }

    /// The combined listener hints (`mListenerHints`).
    pub fn listener_hints(&self) -> i32 {
        self.listener_hints
    }

    // ---- listener access (enabled_notification_listeners) ---------------------------------------------------------

    /// `isNotificationListenerAccessGranted(component)`.
    pub fn is_notification_listener_access_granted(&self, host: &dyn Host, component: &str) -> bool {
        self.is_component_enabled(host, component)
    }

    /// `getEnabledNotificationListeners(userId)`.
    pub fn get_enabled_notification_listeners(&self, host: &dyn Host) -> Vec<String> {
        self.enabled_listener_components(host)
    }

    /// `getEnabledNotificationListenerPackages()`.
    pub fn get_enabled_notification_listener_packages(&self, host: &dyn Host) -> Vec<String> {
        let mut v: Vec<String> =
            self.enabled_listener_components(host).iter().map(|c| component_package(c).to_string()).collect();
        v.dedup();
        v
    }

    /// `hasEnabledNotificationListener(pkg, userId)`.
    pub fn has_enabled_notification_listener(&self, host: &dyn Host, pkg: &str) -> bool {
        self.enabled_listener_components(host).iter().any(|c| component_package(c) == pkg)
    }

    /// `setNotificationListenerAccessGranted(component, enabled, userSet)`: system or shell only.
    /// Writes the setting, asks the adapter to bind/unbind the service, and disconnects a connected
    /// listener of a revoked component.
    pub fn set_notification_listener_access_granted(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        component: &str,
        enabled: bool,
        _user_set: bool,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setNotificationListenerAccessGranted")?;
        let component = normalize_component(component);
        let mut list = self.enabled_listener_components(host);
        let present = list.contains(&component);
        if enabled && !present {
            list.push(component.clone());
        } else if !enabled && present {
            list.retain(|c| *c != component);
        } else {
            return Ok(());
        }
        host.emit(Effect::WriteSetting { key: SETTING_ENABLED_NOTIFICATION_LISTENERS.to_string(), value: list.join(":") });
        let user_id = caller.user_id();
        if enabled {
            host.emit(Effect::BindListener { component, user_id });
        } else {
            let gone: Vec<ListenerId> =
                self.listeners.iter().filter(|l| l.component == component).map(|l| l.id).collect();
            for g in gone {
                self.listeners.retain(|l| l.id != g);
                host.emit(Effect::Listener { listener: g, event: ListenerEvent::Disconnected });
            }
            host.emit(Effect::UnbindListener { component, user_id });
            self.update_listener_hints(host);
        }
        Ok(())
    }
}
