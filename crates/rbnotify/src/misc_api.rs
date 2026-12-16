//! Do Not Disturb (`ZenModeHelper` surface of `INotificationManager`) and toast calls.

use crate::consts::*;
use crate::error::{NResult, NotifyError};
use crate::host::{Broadcast, CallbackRef, Caller, Effect, Host, ListenerEvent, ListenerId, ToastContent, ToastToken};
use crate::service::NotificationService;
use crate::zen::{zen_mode_from_interruption_filter, zen_mode_to_interruption_filter, AutomaticZenRule, Policy};

/// `ZenModeHelper.RULE_LIMIT_PER_PACKAGE`.
const RULE_LIMIT_PER_PACKAGE: usize = 100;
/// `android.permission.MANAGE_TOAST_RATE_LIMITING`.
const PERM_MANAGE_TOAST_RATE_LIMITING: &str = "android.permission.MANAGE_TOAST_RATE_LIMITING";

impl NotificationService {
    // ================= zen =================

    /// `getZenMode()` (Settings.Global.ZEN_MODE).
    pub fn get_zen_mode(&self) -> i32 {
        self.zen.mode
    }

    /// `NotificationManager.getCurrentInterruptionFilter()`.
    pub fn get_current_interruption_filter(&self) -> i32 {
        zen_mode_to_interruption_filter(self.zen.mode)
    }

    /// The configured policy (`ZenModeHelper.getNotificationPolicy`).
    pub fn get_notification_policy(&self) -> Policy {
        self.zen.policy
    }

    /// `getConsolidatedNotificationPolicy()`: with the priority-channels state.
    pub fn get_consolidated_notification_policy(&self) -> Policy {
        self.zen.consolidated_policy(self.prefs.has_priority_channels())
    }

    /// `isNotificationPolicyAccessGranted(pkg)`.
    pub fn is_notification_policy_access_granted(&self, host: &dyn Host, pkg: &str) -> bool {
        if self.zen.policy_access.iter().any(|p| p == pkg) {
            return true;
        }
        host.package_info(pkg, USER_SYSTEM).is_some_and(|p| host.has_permission(PERM_MANAGE_NOTIFICATIONS, p.uid))
    }

    /// `setNotificationPolicyAccessGranted(pkg, granted)`: system / shell.
    pub fn set_notification_policy_access_granted(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        granted: bool,
    ) -> NResult<()> {
        self.enforce_system_or_system_ui(host, caller, "setNotificationPolicyAccessGranted")?;
        let has = self.zen.policy_access.iter().any(|p| p == pkg);
        if granted && !has {
            self.zen.policy_access.push(pkg.to_string());
        } else if !granted && has {
            self.zen.policy_access.retain(|p| p != pkg);
        } else {
            return Ok(());
        }
        self.mark_dirty(host);
        host.emit(Effect::Broadcast(Broadcast::NotificationPolicyChanged));
        Ok(())
    }

    /// `enforcePolicyAccess(pkg, method)`.
    fn enforce_policy_access(&self, host: &dyn Host, caller: Caller, pkg: &str) -> NResult<()> {
        if host.has_permission(PERM_MANAGE_NOTIFICATIONS, caller.uid) || caller.is_system_or_phone() {
            return Ok(());
        }
        self.check_caller_is_same_app(host, caller, pkg)?;
        if !self.is_notification_policy_access_granted(host, pkg) {
            return Err(NotifyError::security("Notification policy access denied"));
        }
        Ok(())
    }

    /// `setZenMode(mode, conditionId, reason, fromUser)`: system only (`oneway` in AIDL).
    pub fn set_zen_mode(&mut self, host: &mut dyn Host, caller: Caller, mode: i32, _reason: &str, _from_user: bool) -> NResult<()> {
        self.check_caller_is_system(caller)?;
        self.set_zen_mode_internal(host, mode);
        Ok(())
    }

    /// `setInterruptionFilter(pkg, filter, fromUser)`: the DND toggle. Requires policy access.
    pub fn set_interruption_filter(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, filter: i32, _from_user: bool) -> NResult<()> {
        self.enforce_policy_access(host, caller, pkg)?;
        let zen = zen_mode_from_interruption_filter(filter, -1);
        if zen == -1 {
            return Err(NotifyError::illegal_argument(format!("Invalid filter: {filter}")));
        }
        self.set_zen_mode_internal(host, zen);
        Ok(())
    }

    /// `requestInterruptionFilterFromListener(token, filter)`.
    pub fn request_interruption_filter_from_listener(&mut self, host: &mut dyn Host, listener: ListenerId, filter: i32) -> NResult<()> {
        self.listener_index(listener)?;
        let zen = zen_mode_from_interruption_filter(filter, -1);
        if zen != -1 {
            self.set_zen_mode_internal(host, zen);
        }
        Ok(())
    }

    /// `getInterruptionFilterFromListener(token)`.
    pub fn get_interruption_filter_from_listener(&self, listener: ListenerId) -> NResult<i32> {
        self.listener_index(listener)?;
        Ok(self.get_current_interruption_filter())
    }

    fn set_zen_mode_internal(&mut self, host: &mut dyn Host, mode: i32) {
        if !(ZEN_MODE_OFF..=ZEN_MODE_ALARMS).contains(&mode) {
            return;
        }
        let old = self.zen.mode;
        if old == mode {
            return;
        }
        self.zen.mode = mode;
        self.mark_dirty(host);
        self.on_zen_changed(host, true);
    }

    /// `NotificationManagerService.onZenModeChanged` / `onPolicyChanged`: broadcasts, listener
    /// callback, re-evaluate interception and re-rank.
    fn on_zen_changed(&mut self, host: &mut dyn Host, mode_changed: bool) {
        let filter = zen_mode_to_interruption_filter(self.zen.mode);
        if mode_changed {
            host.emit(Effect::Broadcast(Broadcast::InterruptionFilterChanged { filter }));
            for l in self.listeners.clone() {
                host.emit(Effect::Listener { listener: l.id, event: ListenerEvent::InterruptionFilterChanged { filter } });
            }
        } else {
            host.emit(Effect::Broadcast(Broadcast::NotificationPolicyChanged));
        }
        self.handle_ranking_sort(host);
    }

    /// `setNotificationPolicy(pkg, policy, fromUser)`.
    pub fn set_notification_policy(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, policy: Policy, _from_user: bool) -> NResult<()> {
        self.enforce_policy_access(host, caller, pkg)?;
        if self.zen.policy == policy {
            return Ok(());
        }
        self.zen.policy = policy;
        self.mark_dirty(host);
        self.on_zen_changed(host, false);
        Ok(())
    }

    /// `matchesCallFilter(extras)` with the people list of a call: would a call from these people ring?
    pub fn matches_call_filter(&self, host: &dyn Host, people: &[String], now_ms: i64) -> bool {
        let zen = self.zen.mode;
        if zen == ZEN_MODE_NO_INTERRUPTIONS || zen == ZEN_MODE_ALARMS {
            return false;
        }
        if zen == ZEN_MODE_IMPORTANT_INTERRUPTIONS {
            let p = self.get_consolidated_notification_policy();
            if p.allow_repeat_callers() && people.iter().any(|x| self.zen.repeat_callers.get(x).is_some_and(|t| now_ms - *t <= REPEAT_CALLERS_THRESHOLD_MS)) {
                return true;
            }
            if !p.allow_calls() {
                return false;
            }
            let aff = host.contact_affinity(USER_SYSTEM, people);
            return match p.priority_call_senders {
                PRIORITY_SENDERS_ANY => true,
                PRIORITY_SENDERS_CONTACTS => aff >= VALID_CONTACT_AFFINITY,
                PRIORITY_SENDERS_STARRED => aff >= STARRED_CONTACT_AFFINITY,
                _ => true,
            };
        }
        true
    }

    // ----- AutomaticZenRule: accepted and stored, never evaluated -----

    /// `addAutomaticZenRule(rule, pkg, fromUser)`: returns the rule id.
    pub fn add_automatic_zen_rule(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        mut rule: AutomaticZenRule,
        pkg: &str,
        _from_user: bool,
    ) -> NResult<String> {
        self.enforce_policy_access(host, caller, pkg)?;
        if rule.name.is_empty() {
            return Err(NotifyError::illegal_argument("Rule must have a name"));
        }
        if self.zen.rules.iter().filter(|(_, r)| r.owner == pkg).count() >= RULE_LIMIT_PER_PACKAGE {
            return Err(NotifyError::illegal_argument("Rule instance limit exceeded"));
        }
        let id = format!("rbrule_{}", self.zen.next_rule_seq);
        self.zen.next_rule_seq += 1;
        rule.owner = pkg.to_string();
        rule.creation_time_ms = host.now_ms();
        self.zen.rules.push((id.clone(), rule));
        self.mark_dirty(host);
        Ok(id)
    }

    /// `updateAutomaticZenRule(id, rule, fromUser)`.
    pub fn update_automatic_zen_rule(&mut self, host: &mut dyn Host, caller: Caller, id: &str, rule: AutomaticZenRule, _from_user: bool) -> NResult<bool> {
        let Some(i) = self.zen.rules.iter().position(|(rid, _)| rid == id) else { return Ok(false) };
        let owner = self.zen.rules[i].1.owner.clone();
        self.enforce_policy_access(host, caller, &owner)?;
        let mut rule = rule;
        rule.owner = owner;
        rule.creation_time_ms = self.zen.rules[i].1.creation_time_ms;
        self.zen.rules[i].1 = rule;
        self.mark_dirty(host);
        Ok(true)
    }

    /// `removeAutomaticZenRule(id, fromUser)`.
    pub fn remove_automatic_zen_rule(&mut self, host: &mut dyn Host, caller: Caller, id: &str, _from_user: bool) -> NResult<bool> {
        let Some(i) = self.zen.rules.iter().position(|(rid, _)| rid == id) else { return Ok(false) };
        let owner = self.zen.rules[i].1.owner.clone();
        self.enforce_policy_access(host, caller, &owner)?;
        self.zen.rules.remove(i);
        self.mark_dirty(host);
        Ok(true)
    }

    /// `removeAutomaticZenRules(packageName, fromUser)`.
    pub fn remove_automatic_zen_rules(&mut self, host: &mut dyn Host, caller: Caller, pkg: &str, _from_user: bool) -> NResult<bool> {
        self.check_caller_is_system(caller)?;
        let before = self.zen.rules.len();
        self.zen.rules.retain(|(_, r)| r.owner != pkg);
        let changed = self.zen.rules.len() != before;
        if changed {
            self.mark_dirty(host);
        }
        Ok(changed)
    }

    /// `getAutomaticZenRule(id)`.
    pub fn get_automatic_zen_rule(&self, id: &str) -> Option<AutomaticZenRule> {
        self.zen.rules.iter().find(|(rid, _)| rid == id).map(|(_, r)| r.clone())
    }

    /// `getAutomaticZenRules()`.
    pub fn get_automatic_zen_rules(&self) -> Vec<(String, AutomaticZenRule)> {
        self.zen.rules.clone()
    }

    /// `getRuleInstanceCount(owner)`.
    pub fn get_rule_instance_count(&self, owner_pkg: &str) -> usize {
        self.zen.rules.iter().filter(|(_, r)| r.owner == owner_pkg).count()
    }

    /// `setAutomaticZenRuleState(id, condition)` (state only; conditions are not evaluated).
    pub fn set_automatic_zen_rule_state(&mut self, host: &mut dyn Host, id: &str, condition_state: i32) {
        if let Some((_, r)) = self.zen.rules.iter_mut().find(|(rid, _)| rid == id) {
            r.condition_state = condition_state;
            self.mark_dirty(host);
        }
    }

    // ================= toasts =================

    /// `enqueueTextToast(pkg, token, text, duration, isUiContext, displayId, callback)`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_text_toast(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: Option<&str>,
        token: Option<ToastToken>,
        text: Option<&str>,
        duration: i32,
        display_id: i32,
        text_callback: Option<CallbackRef>,
    ) -> NResult<bool> {
        let (Some(pkg), Some(token), Some(text)) = (pkg, token, text) else { return Ok(false) };
        self.enqueue_toast_impl(
            host,
            caller,
            pkg,
            token,
            ToastContent::Text { text: text.to_string(), callback: text_callback },
            duration,
            display_id,
        )
    }

    /// `enqueueToast(pkg, token, callback, duration, isUiContext, displayId)`: a custom (app rendered)
    /// toast.
    pub fn enqueue_toast(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: Option<&str>,
        token: Option<ToastToken>,
        callback: Option<CallbackRef>,
        duration: i32,
        display_id: i32,
    ) -> NResult<bool> {
        let (Some(pkg), Some(token), Some(callback)) = (pkg, token, callback) else { return Ok(false) };
        self.enqueue_toast_impl(host, caller, pkg, token, ToastContent::Custom { callback }, duration, display_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_toast_impl(
        &mut self,
        host: &mut dyn Host,
        caller: Caller,
        pkg: &str,
        token: ToastToken,
        content: ToastContent,
        duration: i32,
        display_id: i32,
    ) -> NResult<bool> {
        let is_system = self.is_caller_system_or_system_ui(host, caller);
        let enabled = self.notifications_enabled_for(host, pkg, caller.uid);
        self.toasts.enqueue(host, caller, pkg, token, content, duration, display_id, is_system, enabled)
    }

    /// `cancelToast(pkg, token)`.
    pub fn cancel_toast(&mut self, host: &mut dyn Host, pkg: &str, token: ToastToken) {
        self.toasts.cancel(host, pkg, token);
    }

    /// `finishToken(pkg, token)`.
    pub fn finish_token(&mut self, host: &mut dyn Host, pkg: &str, token: ToastToken) {
        self.toasts.finish_token(host, pkg, token);
    }

    /// A custom toast's callback binder died or threw `RemoteException`.
    pub fn on_toast_callback_dead(&mut self, host: &mut dyn Host, token: ToastToken) {
        self.toasts.on_callback_dead(host, token, None);
    }

    /// `setToastRateLimitingEnabled(enable)`: requires `MANAGE_TOAST_RATE_LIMITING`.
    pub fn set_toast_rate_limiting_enabled(&mut self, host: &dyn Host, caller: Caller, enable: bool) -> NResult<()> {
        if !host.has_permission(PERM_MANAGE_TOAST_RATE_LIMITING, caller.uid) {
            return Err(NotifyError::security(format!(
                "uid {} does not have {PERM_MANAGE_TOAST_RATE_LIMITING}.",
                caller.uid
            )));
        }
        let pkgs = host.packages_for_uid(caller.uid);
        self.toasts.set_rate_limiting_enabled(caller.uid, enable, caller.user_id(), &pkgs);
        Ok(())
    }
}
