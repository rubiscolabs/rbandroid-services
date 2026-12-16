//! `android.app.INotificationManager` for apps and system callers: the generated trait implemented over the core
//! ([`ManagerImpl`], every method the AIDL generator could marshal) and the hand-marshalled transactions
//! ([`NotificationManagerBinder`] intercepts the codes whose parameter or return types are unmapped Java parcelables:
//! `Notification`, `NotificationChannel(Group)`, `ParceledListSlice`, `StatusBarNotification[]`, `Policy`,
//! `AutomaticZenRule`... and answers them with `rbabi-notif`; everything else is delegated to the generated stub).

use std::sync::Arc;

use rbabi_intent::{Bundle, ComponentName, ParceledListSlice, Uri, UserHandle};
use rbabi_notif::channel::{self as wc, NotificationChannel, NotificationChannelGroup};
use rbabi_notif::convert::{self, ExtraPermissions};
use rbabi_notif::notification::Notification;
use rbabi_notif::sbn::StatusBarNotification;
use rbabi_notif::zen as wz;
use rbbinder::status::*;
use rbbinder::{Parcel, Parcelable, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::app::i_notification_manager::{
    DESCRIPTOR, INotificationManager, NotificationManagerStub, transactions as tx,
};
use rbnotify::consts::*;
use rbnotify::{Caller, EnqueueOutcome, ExceptionKind, Host, NResult, ShellNotification};

use crate::conv::*;
use crate::state::Shared;

type R<T> = rbbinder::Result<T>;

/// `NotifyError` -> the exception the Java service throws.
pub fn ex<T>(r: NResult<T>) -> R<T> {
    r.map_err(|e| match e.kind {
        ExceptionKind::IllegalArgument => Status::illegal_argument(e.message),
        ExceptionKind::Security => Status::security(e.message),
        ExceptionKind::IllegalState => Status::illegal_state(e.message),
        ExceptionKind::NullPointer => Status::null_pointer(e.message),
    })
}

const SBN_CLASS: &str = "android.service.notification.StatusBarNotification";

/// The generated-trait implementation: all methods whose parameters and results the generator can marshal.
#[derive(Clone)]
pub struct ManagerImpl {
    pub(crate) s: Arc<Shared>,
}

fn pkg_opt(s: &str) -> Option<&str> {
    Some(s)
}

impl ManagerImpl {
    pub(crate) fn new(s: Arc<Shared>) -> Self {
        ManagerImpl { s }
    }
    fn caller(&self) -> Caller {
        self.s.caller()
    }
    fn lid(&self, token: &SpIBinder) -> R<rbnotify::ListenerId> {
        self.s
            .listener_id_for(token, false)
            .ok_or_else(|| Status::security("Disallowed call from unknown listener: the token is not a registered listener"))
    }
    fn perms_of(&self, uid: i32) -> ExtraPermissions {
        let p = &self.s.env.permissions;
        ExtraPermissions {
            media_content_control: p.has_permission(PERM_MEDIA_CONTENT_CONTROL, uid),
            substitute_app_name: p.has_permission("android.permission.SUBSTITUTE_NOTIFICATION_APP_NAME", uid),
            hide_status_bar_notification: p.has_permission("android.permission.HIDE_STATUS_BAR_NOTIFICATION", uid),
        }
    }

    // ---- hand marshalled calls (also used by the typed ones) -----------------------------------------------------

    pub fn enqueue_notification_with_tag(
        &self,
        pkg: Option<&str>,
        op_pkg: Option<&str>,
        tag: Option<&str>,
        id: i32,
        notification: Option<Notification>,
        user_id: i32,
    ) -> R<()> {
        let caller = self.caller();
        let mut notification = notification;
        if let Some(n) = &mut notification {
            // permission gated extras are stripped before anything sees them (NotificationManagerService.fixNotification)
            convert::strip_gated_extras(n, self.perms_of(caller.uid));
        }
        let out = self.s.with_core(|svc, handles, host| {
            let data = notification.as_ref().map(|n| convert::notification_to_data(n, handles));
            svc.enqueue_notification_with_tag(host, caller, pkg, op_pkg, tag, id, data, user_id)
        });
        match ex(out)? {
            EnqueueOutcome::Posted { .. } | EnqueueOutcome::Dropped(_) => Ok(()),
        }
    }

    fn user_of(&self, uid: i32) -> i32 {
        uid / PER_USER_RANGE
    }

    /// Records for an app / system caller as `StatusBarNotification`s.
    fn sbns(&self, list: &[Arc<ShellNotification>], trim: i32) -> Vec<StatusBarNotification> {
        let g = self.s.lock();
        list.iter().map(|n| Shared::sbn_of(&g.handles, n, trim)).collect()
    }

    pub fn get_app_active_notifications(&self, calling_pkg: &str, user_id: i32) -> R<Vec<StatusBarNotification>> {
        let caller = self.caller();
        let list = self.s.query(|svc, _, host| svc.get_app_active_notifications(host, caller, calling_pkg, user_id));
        Ok(self.sbns(&ex(list)?, 0))
    }

    pub fn get_active_notifications(&self, calling_pkg: &str) -> R<Vec<StatusBarNotification>> {
        let caller = self.caller();
        let allowed = self.s.query(|svc, _, host| {
            caller.is_system_or_phone() || host.has_permission(PERM_ACCESS_NOTIFICATIONS, caller.uid) || {
                let _ = svc;
                host.has_permission(PERM_STATUS_BAR_SERVICE, caller.uid)
            }
        });
        if !allowed {
            return Err(Status::security(format!("{calling_pkg}: uid {} does not have {PERM_ACCESS_NOTIFICATIONS}.", caller.uid)));
        }
        let list = self.s.query(|svc, _, _| svc.active_notifications());
        Ok(self.sbns(&list, 0))
    }

    pub fn get_historical_notifications(&self, calling_pkg: &str, count: i32, include_snoozed: bool) -> R<Vec<StatusBarNotification>> {
        let caller = self.caller();
        let allowed = self.s.query(|_, _, host| {
            caller.is_system_or_phone() || host.has_permission(PERM_ACCESS_NOTIFICATIONS, caller.uid) || host.has_permission(PERM_STATUS_BAR_SERVICE, caller.uid)
        });
        if !allowed {
            return Err(Status::security(format!("{calling_pkg}: uid {} does not have {PERM_ACCESS_NOTIFICATIONS}.", caller.uid)));
        }
        let list = self.s.query(|svc, _, _| svc.get_historical_notifications(count.max(0) as usize, include_snoozed));
        Ok(self.sbns(&list, 0))
    }

    pub fn get_active_notifications_from_listener(&self, token: &SpIBinder, keys: Option<&[String]>, trim: i32) -> R<Vec<StatusBarNotification>> {
        let id = self.lid(token)?;
        let list = self.s.query(|svc, _, _| svc.get_active_notifications_from_listener(id, keys));
        Ok(self.sbns(&ex(list)?, trim))
    }

    pub fn get_snoozed_notifications_from_listener(&self, token: &SpIBinder, trim: i32) -> R<Vec<StatusBarNotification>> {
        let id = self.lid(token)?;
        let list = self.s.query(|svc, _, _| svc.get_snoozed_notifications_from_listener(id));
        Ok(self.sbns(&ex(list)?, trim))
    }

    pub fn create_notification_channels(&self, pkg: &str, channels: Vec<NotificationChannel>) -> R<()> {
        let caller = self.caller();
        let ch = channels.iter().map(channel_to_core).collect();
        ex(self.s.with_core(|svc, _, host| svc.create_notification_channels(host, caller, pkg, ch)))
    }
    pub fn create_notification_channels_for_package(&self, pkg: &str, uid: i32, channels: Vec<NotificationChannel>) -> R<()> {
        let caller = self.caller();
        let ch = channels.iter().map(channel_to_core).collect();
        ex(self.s.with_core(|svc, _, host| svc.create_notification_channels_for_package(host, caller, pkg, uid, ch)))
    }
    pub fn create_notification_channel_groups(&self, pkg: &str, groups: Vec<NotificationChannelGroup>) -> R<()> {
        let caller = self.caller();
        let g = groups.iter().map(group_to_core).collect();
        ex(self.s.with_core(|svc, _, host| svc.create_notification_channel_groups(host, caller, pkg, g)))
    }
    pub fn update_notification_channel_group_for_package(&self, pkg: &str, uid: i32, group: &NotificationChannelGroup) -> R<()> {
        let caller = self.caller();
        let g = group_to_core(group);
        ex(self.s.with_core(|svc, _, host| svc.update_notification_channel_group_for_package(host, caller, pkg, uid, g)))
    }
    pub fn update_notification_channel_for_package(&self, pkg: &str, uid: i32, channel: &NotificationChannel) -> R<()> {
        let caller = self.caller();
        let c = channel_to_core(channel);
        ex(self.s.with_core(|svc, _, host| svc.update_notification_channel_for_package(host, caller, pkg, uid, c)))
    }
    pub fn get_notification_channel(&self, calling_pkg: &str, user_id: i32, pkg: &str, channel_id: &str) -> R<Option<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel(host, caller, calling_pkg, user_id, pkg, channel_id));
        Ok(ex(r)?.as_ref().map(channel_to_wire))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn get_conversation_notification_channel(
        &self,
        calling_pkg: &str,
        user_id: i32,
        pkg: &str,
        channel_id: &str,
        return_parent: bool,
        conversation_id: Option<&str>,
    ) -> R<Option<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| {
            svc.get_conversation_notification_channel(host, caller, calling_pkg, user_id, pkg, channel_id, return_parent, conversation_id)
        });
        Ok(ex(r)?.as_ref().map(channel_to_wire))
    }
    pub fn get_notification_channel_for_package(&self, pkg: &str, uid: i32, channel_id: &str, conversation_id: Option<&str>, include_deleted: bool) -> R<Option<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel_for_package(host, caller, pkg, uid, channel_id, conversation_id, include_deleted));
        Ok(ex(r)?.as_ref().map(channel_to_wire))
    }
    pub fn get_notification_channels(&self, calling_pkg: &str, target_pkg: &str, user_id: i32) -> R<Vec<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channels(host, caller, calling_pkg, target_pkg, user_id));
        Ok(ex(r)?.iter().map(channel_to_wire).collect())
    }
    pub fn get_notification_channels_for_package(&self, pkg: &str, uid: i32, include_deleted: bool) -> R<Vec<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channels_for_package(host, caller, pkg, uid, include_deleted));
        Ok(ex(r)?.iter().map(channel_to_wire).collect())
    }
    pub fn get_notification_channel_groups(&self, pkg: &str) -> R<Vec<NotificationChannelGroup>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel_groups(host, caller, pkg));
        Ok(ex(r)?.iter().map(group_to_wire).collect())
    }
    pub fn get_notification_channel_group(&self, pkg: &str, group_id: &str) -> R<Option<NotificationChannelGroup>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel_group(host, caller, pkg, group_id));
        Ok(ex(r)?.as_ref().map(group_to_wire))
    }
    pub fn get_notification_channel_groups_without_channels(&self, pkg: &str) -> R<Vec<NotificationChannelGroup>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel_groups_without_channels(host, caller, pkg));
        Ok(ex(r)?.iter().map(group_to_wire).collect())
    }
    pub fn get_notification_channel_groups_for_package(&self, pkg: &str, uid: i32, include_deleted: bool) -> R<Vec<NotificationChannelGroup>> {
        let caller = self.caller();
        let r = self.s.with_core(|svc, _, host| svc.get_notification_channel_groups_for_package(host, caller, pkg, uid, include_deleted));
        Ok(ex(r)?.iter().map(group_to_wire).collect())
    }
    pub fn get_notification_channels_bypassing_dnd(&self, pkg: &str, uid: i32) -> R<Vec<NotificationChannel>> {
        let caller = self.caller();
        let r = self.s.query(|svc, _, host| svc.get_notification_channels_bypassing_dnd(host, caller, pkg, uid));
        Ok(ex(r)?.iter().map(channel_to_wire).collect())
    }
    pub fn get_packages_bypassing_dnd(&self, user_id: i32) -> R<Vec<(String, i32)>> {
        let caller = self.caller();
        ex(self.s.query(|svc, _, _| svc.get_packages_bypassing_dnd(caller, user_id)))
    }
    pub fn create_conversation_notification_channel_for_package(&self, pkg: &str, uid: i32, parent: &NotificationChannel, conversation_id: &str) -> R<()> {
        let caller = self.caller();
        let p = channel_to_core(parent);
        ex(self.s.with_core(|svc, _, host| svc.create_conversation_notification_channel_for_package(host, caller, pkg, uid, p, conversation_id)))
    }

    // zen
    pub fn get_notification_policy(&self, _pkg: &str) -> R<wz::Policy> {
        Ok(policy_to_wire(&self.s.query(|svc, _, _| svc.get_notification_policy())))
    }
    pub fn get_consolidated_notification_policy(&self) -> R<wz::Policy> {
        Ok(policy_to_wire(&self.s.query(|svc, _, _| svc.get_consolidated_notification_policy())))
    }
    pub fn set_notification_policy(&self, pkg: &str, policy: &wz::Policy, from_user: bool) -> R<()> {
        let caller = self.caller();
        let p = policy_to_core(policy);
        ex(self.s.with_core(|svc, _, host| svc.set_notification_policy(host, caller, pkg, p, from_user)))
    }
    pub fn add_automatic_zen_rule(&self, rule: &wz::AutomaticZenRule, pkg: &str, from_user: bool) -> R<String> {
        let caller = self.caller();
        let r = zen_rule_to_core(rule);
        ex(self.s.with_core(|svc, _, host| svc.add_automatic_zen_rule(host, caller, r, pkg, from_user)))
    }
    pub fn update_automatic_zen_rule(&self, id: &str, rule: &wz::AutomaticZenRule, from_user: bool) -> R<bool> {
        let caller = self.caller();
        let r = zen_rule_to_core(rule);
        ex(self.s.with_core(|svc, _, host| svc.update_automatic_zen_rule(host, caller, id, r, from_user)))
    }
    pub fn get_automatic_zen_rule(&self, id: &str) -> R<Option<wz::AutomaticZenRule>> {
        Ok(self.s.query(|svc, _, _| svc.get_automatic_zen_rule(id)).as_ref().map(zen_rule_to_wire))
    }
    pub fn get_automatic_zen_rules(&self) -> R<Vec<wz::AutomaticZenRule>> {
        Ok(self.s.query(|svc, _, _| svc.get_automatic_zen_rules()).iter().map(|(_, r)| zen_rule_to_wire(r)).collect())
    }
    pub fn get_automatic_zen_rules_with_ids(&self) -> R<Vec<wz::AzrWithId>> {
        Ok(self
            .s
            .query(|svc, _, _| svc.get_automatic_zen_rules())
            .iter()
            .map(|(id, r)| wz::AzrWithId { id: Some(id.clone()), rule: Some(zen_rule_to_wire(r)) })
            .collect())
    }
    /// `NotificationManagerService.getZenModeConfig` (system or `STATUS_BAR_SERVICE` only; Settings uses it).
    pub fn get_zen_mode_config(&self) -> R<wz::ZenModeConfig> {
        let c = self.caller();
        let ok = c.is_system_or_phone() || self.s.env.permissions.has_permission(PERM_STATUS_BAR_SERVICE, c.uid);
        if !ok {
            return Err(Status::security(format!("INotificationManager.getZenModeConfig: uid {} does not have {PERM_STATUS_BAR_SERVICE}.", c.uid)));
        }
        let now = self.s.env.clock.now_ms();
        let (mode, rules, policy) = self.s.query(|svc, _, _| (svc.get_zen_mode(), svc.get_automatic_zen_rules(), svc.get_consolidated_notification_policy()));
        // With android.app.modes_api (ON in this image) the manual rule ALWAYS exists (ZenModeConfig.ensureManualZenRule: TYPE_OTHER,
        // enabled, conditionId = Uri.EMPTY, allowManualInvocation, the default ZenPolicy, pkg "android"); it is active while its
        // condition is STATE_TRUE. Settings (ZenModesBackend.getManualDndMode) dereferences manualRule.conditionId: null crashed its resume.
        let manual_rule = Some({
            let mut r = wz::ZenRule::new();
            r.enabled = true;
            r.zen_mode = if mode == ZEN_MODE_OFF { ZEN_MODE_IMPORTANT_INTERRUPTIONS } else { mode };
            r.id = Some("MANUAL_RULE".into());
            r.creation_time = now;
            r.rule_type = 0; // AutomaticZenRule.TYPE_OTHER
            r.condition_id = Some(Uri::empty());
            r.allow_manual_invocation = true;
            r.zen_policy = Some(default_zen_policy());
            r.pkg = Some("android".into());
            if mode != ZEN_MODE_OFF {
                r.enabler = Some("android".into());
                r.last_activation = Some(now);
                r.condition = Some(wz::Condition {
                    id: Some(Uri::empty()),
                    summary: Some(String::new()),
                    line1: None,
                    line2: None,
                    icon: -1,
                    state: 1, // STATE_TRUE
                    source: 0,
                    flags: 0,
                });
            }
            r
        });
        let automatic_rules = rules
            .iter()
            .map(|(id, r)| {
                let mut z = wz::ZenRule::new();
                z.enabled = r.enabled;
                z.name = Some(r.name.clone());
                z.zen_mode = rbnotify::zen::zen_mode_from_interruption_filter(r.interruption_filter, ZEN_MODE_IMPORTANT_INTERRUPTIONS);
                z.condition_id = r.condition_id.as_deref().map(Uri::parse);
                z.id = Some(id.clone());
                z.creation_time = r.creation_time_ms;
                z.pkg = Some(r.owner.clone());
                (id.clone(), z)
            })
            .collect();
        Ok(wz::ZenModeConfig {
            user: self.user_of(c.uid),
            manual_rule,
            automatic_rules,
            deleted_rules: vec![],
            has_priority_channels: policy.state != -1 && policy.state & 1 != 0,
        })
    }
    pub fn set_automatic_zen_rule_state(&self, id: &str, condition: &wz::Condition) -> R<()> {
        self.s.with_core(|svc, _, host| svc.set_automatic_zen_rule_state(host, id, condition.state));
        Ok(())
    }
}

fn people_of(extras: &Bundle) -> Vec<String> {
    let mut people = vec![];
    if let Some(l) = extras.get_string_list("android.people") {
        people.extend(l);
    }
    if let Some(list) = extras.get_list("android.people.list") {
        for v in list {
            if let Some(pv) = v.as_parcelable() {
                if let Ok(p) = pv.decode::<rbabi_notif::person::Person>() {
                    if let Some(u) = p.uri {
                        people.push(u);
                    }
                }
            }
        }
    }
    people
}

impl INotificationManager for ManagerImpl {
    fn cancel_all_notifications(&self, pkg: &str, user_id: i32) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.cancel_all_notifications(host, c, pkg, user_id)))
    }
    fn clear_data(&self, pkg: &str, uid: i32, _from_app: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.clear_data(host, c, pkg, uid)))
    }
    fn enqueue_text_toast(&self, pkg: &str, token: &SpIBinder, text: &str, duration: i32, _ui: bool, display_id: i32, callback: Option<&SpIBinder>) -> R<bool> {
        let c = self.caller();
        let t = self.s.toast_token(token);
        let cb = callback.map(|b| self.s.toast_callback(b, t, false));
        ex(self.s.with_core(|svc, _, host| svc.enqueue_text_toast(host, c, pkg_opt(pkg), Some(t), Some(text), duration, display_id, cb)))
    }
    fn enqueue_toast(&self, pkg: &str, token: &SpIBinder, callback: &SpIBinder, duration: i32, _ui: bool, display_id: i32) -> R<bool> {
        let c = self.caller();
        let t = self.s.toast_token(token);
        let cb = self.s.toast_callback(callback, t, true);
        ex(self.s.with_core(|svc, _, host| svc.enqueue_toast(host, c, pkg_opt(pkg), Some(t), Some(cb), duration, display_id)))
    }
    fn cancel_toast(&self, pkg: &str, token: &SpIBinder) -> R<()> {
        let t = self.s.toast_token(token);
        self.s.with_core(|svc, _, host| svc.cancel_toast(host, pkg, t));
        Ok(())
    }
    fn finish_token(&self, pkg: &str, token: &SpIBinder) -> R<()> {
        let t = self.s.toast_token(token);
        self.s.with_core(|svc, _, host| svc.finish_token(host, pkg, t));
        Ok(())
    }
    fn cancel_notification_with_tag(&self, pkg: &str, op_pkg: &str, tag: &str, id: i32, user_id: i32) -> R<()> {
        let c = self.caller();
        let tag = if tag.is_empty() { None } else { Some(tag) };
        ex(self.s.with_core(|svc, _, host| svc.cancel_notification_with_tag(host, c, pkg, op_pkg, tag, id, user_id)))
    }
    fn is_in_call(&self, _pkg: &str, _uid: i32) -> R<bool> {
        Ok(self.s.env.telecom.is_in_call())
    }
    fn set_show_badge(&self, pkg: &str, uid: i32, show: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_show_badge(host, c, pkg, uid, show)))
    }
    fn can_show_badge(&self, pkg: &str, uid: i32) -> R<bool> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.can_show_badge(host, c, pkg, uid)))
    }
    fn has_sent_valid_msg(&self, _pkg: &str, _uid: i32) -> R<bool> {
        Ok(false)
    }
    fn is_in_invalid_msg_state(&self, _pkg: &str, _uid: i32) -> R<bool> {
        Ok(false)
    }
    fn has_user_demoted_invalid_msg_app(&self, _pkg: &str, _uid: i32) -> R<bool> {
        Ok(false)
    }
    fn set_invalid_msg_app_demoted(&self, _pkg: &str, _uid: i32, _demoted: bool) -> R<()> {
        Ok(())
    }
    fn has_sent_valid_bubble(&self, _pkg: &str, _uid: i32) -> R<bool> {
        Ok(false)
    }
    fn set_notifications_enabled_for_package(&self, pkg: &str, uid: i32, enabled: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_notifications_enabled_for_package(host, c, pkg, uid, enabled)))
    }
    fn set_notifications_enabled_with_importance_lock_for_package(&self, pkg: &str, uid: i32, enabled: bool) -> R<()> {
        self.set_notifications_enabled_for_package(pkg, uid, enabled)
    }
    fn are_notifications_enabled_for_package(&self, pkg: &str, uid: i32) -> R<bool> {
        let c = self.caller();
        ex(self.s.query(|svc, _, host| svc.are_notifications_enabled_for_package(host, c, pkg, uid)))
    }
    fn are_notifications_enabled(&self, pkg: &str) -> R<bool> {
        let c = self.caller();
        ex(self.s.query(|svc, _, host| svc.are_notifications_enabled(host, c, pkg)))
    }
    fn get_package_importance(&self, pkg: &str) -> R<i32> {
        // NotificationManager.IMPORTANCE_NONE (0) when blocked else IMPORTANCE_DEFAULT (3)
        let c = self.caller();
        let on = ex(self.s.query(|svc, _, host| svc.are_notifications_enabled(host, c, pkg)))?;
        Ok(if on { IMPORTANCE_DEFAULT } else { IMPORTANCE_NONE })
    }
    fn is_importance_locked(&self, pkg: &str, uid: i32) -> R<bool> {
        Ok(self.s.query(|svc, _, host| svc.is_importance_locked(host, pkg, uid)))
    }
    fn get_allowed_assistant_adjustments(&self, _pkg: &str) -> R<Vec<String>> {
        Ok(vec![])
    }
    fn get_allowed_assistant_adjustments_for_user(&self, _user_id: i32) -> R<Vec<String>> {
        Ok(vec![])
    }
    fn allow_assistant_adjustment(&self, _u: i32, _t: &str) -> R<()> {
        Ok(())
    }
    fn disallow_assistant_adjustment(&self, _u: i32, _t: &str) -> R<()> {
        Ok(())
    }
    fn should_hide_silent_status_icons(&self, _calling_pkg: &str) -> R<bool> {
        Ok(self.s.query(|svc, _, _| svc.should_hide_silent_status_icons()))
    }
    fn set_hide_silent_status_icons(&self, hide: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_hide_silent_status_icons(host, c, hide)))
    }
    fn set_bubbles_allowed(&self, pkg: &str, uid: i32, pref: i32) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_bubbles_allowed(host, c, pkg, uid, pref)))
    }
    fn are_bubbles_allowed(&self, pkg: &str) -> R<bool> {
        let uid = self.caller().uid;
        let pref = self.s.with_core(|svc, _, host| svc.get_bubble_preference_for_package(host, pkg, uid));
        // BUBBLE_PREFERENCE_NONE = 0
        Ok(pref != 0)
    }
    fn are_bubbles_enabled(&self, _user: &UserHandle) -> R<bool> {
        Ok(true)
    }
    fn get_bubble_preference_for_package(&self, pkg: &str, uid: i32) -> R<i32> {
        Ok(self.s.with_core(|svc, _, host| svc.get_bubble_preference_for_package(host, pkg, uid)))
    }
    fn unlock_notification_channel(&self, pkg: &str, uid: i32, channel_id: &str) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.unlock_notification_channel(host, c, pkg, uid, channel_id)))
    }
    fn unlock_all_notification_channels(&self) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.unlock_all_notification_channels(host, c)))
    }
    fn delete_notification_channel(&self, pkg: &str, channel_id: &str) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.delete_notification_channel(host, c, pkg, channel_id)))
    }
    fn get_num_notification_channels_for_package(&self, pkg: &str, uid: i32, include_deleted: bool) -> R<i32> {
        let c = self.caller();
        Ok(ex(self.s.with_core(|svc, _, host| svc.get_num_notification_channels_for_package(host, c, pkg, uid, include_deleted)))? as i32)
    }
    fn get_deleted_channel_count(&self, pkg: &str, uid: i32) -> R<i32> {
        let c = self.caller();
        Ok(ex(self.s.query(|svc, _, host| svc.get_deleted_channel_count(host, c, pkg, uid)))? as i32)
    }
    fn get_blocked_channel_count(&self, pkg: &str, uid: i32) -> R<i32> {
        let c = self.caller();
        Ok(ex(self.s.query(|svc, _, host| svc.get_blocked_channel_count(host, c, pkg, uid)))? as i32)
    }
    fn delete_notification_channel_group(&self, pkg: &str, group_id: &str) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.delete_notification_channel_group(host, c, pkg, group_id)))
    }
    fn only_has_default_channel(&self, pkg: &str, uid: i32) -> R<bool> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.only_has_default_channel(host, c, pkg, uid)))
    }
    fn are_channels_bypassing_dnd(&self) -> R<bool> {
        Ok(self.s.query(|svc, _, _| svc.are_channels_bypassing_dnd()))
    }
    fn get_packages_with_any_channels(&self, _user_id: i32) -> R<Vec<String>> {
        let c = self.caller();
        ex(self.s.query(|svc, _, _| svc.get_packages_with_any_channels(c)))
    }
    fn is_package_paused(&self, pkg: &str) -> R<bool> {
        let user = self.user_of(self.caller().uid);
        Ok(self.s.env.packages.is_package_suspended(pkg, user))
    }
    fn delete_notification_history_item(&self, _pkg: &str, _uid: i32, _posted_time: i64) -> R<()> {
        Ok(())
    }
    fn is_permission_fixed(&self, pkg: &str, user_id: i32) -> R<bool> {
        Ok(self.s.env.permissions.is_post_notifications_fixed(pkg, user_id))
    }
    fn silence_notification_sound(&self) -> R<()> {
        // `Effect::ClearAlert` is emitted per key when notifications go away; the global silence stops the
        // shell's own player: tell it for every active key.
        let keys = self.s.query(|svc, _, _| svc.posted_keys());
        if let Some(sh) = self.s.shell_sink() {
            for k in keys {
                sh.clear_alert(&k);
            }
        }
        Ok(())
    }
    fn register_listener(&self, listener: &SpIBinder, component: &ComponentName, user_id: i32) -> R<()> {
        let c = self.caller();
        let id = self.s.listener_id_for(listener, true).ok_or_else(|| Status::illegal_state("cannot track the listener"))?;
        let comp = component.flatten_to_string();
        let r = self.s.with_core(|svc, _, host| svc.register_listener(host, c, id, &comp, user_id));
        if r.is_err() {
            self.s.forget_listener_binder(listener);
        }
        ex(r)
    }
    fn unregister_listener(&self, listener: &SpIBinder, user_id: i32) -> R<()> {
        if let Some(id) = self.s.listener_id_for(listener, false) {
            self.s.with_core(|svc, _, host| svc.unregister_listener(host, id, user_id));
            self.s.forget_listener_binder(listener);
        }
        Ok(())
    }
    fn cancel_notification_from_listener(&self, token: &SpIBinder, pkg: &str, tag: &str, id: i32) -> R<()> {
        let l = self.lid(token)?;
        let tag = if tag.is_empty() { None } else { Some(tag) };
        ex(self.s.with_core(|svc, _, host| svc.cancel_notification_from_listener(host, l, pkg, tag, id)))
    }
    fn cancel_notifications_from_listener(&self, token: &SpIBinder, keys: &[String]) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.cancel_notifications_from_listener(host, l, if keys.is_empty() { None } else { Some(keys) })))
    }
    fn snooze_notification_until_context_from_listener(&self, token: &SpIBinder, key: &str, criterion: &str) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.snooze_notification_until_context_from_listener(host, l, key, criterion)))
    }
    fn snooze_notification_until_from_listener(&self, token: &SpIBinder, key: &str, duration_ms: i64) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.snooze_notification_until_from_listener(host, l, key, duration_ms)))
    }
    fn request_bind_listener(&self, _c: &ComponentName) -> R<()> {
        Ok(())
    }
    fn request_unbind_listener(&self, token: &SpIBinder) -> R<()> {
        self.unregister_listener(token, USER_ALL)
    }
    fn request_unbind_listener_component(&self, _c: &ComponentName) -> R<()> {
        Ok(())
    }
    fn request_bind_provider(&self, _c: &ComponentName) -> R<()> {
        Ok(())
    }
    fn request_unbind_provider(&self, _t: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_notifications_shown_from_listener(&self, token: &SpIBinder, keys: &[String]) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, _| svc.set_notifications_shown_from_listener(l, keys)))
    }
    fn clear_requested_listener_hints(&self, token: &SpIBinder) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.clear_requested_listener_hints(host, l)))
    }
    fn request_hints_from_listener(&self, token: &SpIBinder, hints: i32) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.request_hints_from_listener(host, l, hints)))
    }
    fn get_hints_from_listener(&self, token: &SpIBinder) -> R<i32> {
        let l = self.lid(token)?;
        ex(self.s.query(|svc, _, _| svc.get_hints_from_listener(l)))
    }
    fn get_hints_from_listener_no_token(&self) -> R<i32> {
        Ok(self.s.query(|svc, _, _| svc.listener_hints()))
    }
    fn request_interruption_filter_from_listener(&self, token: &SpIBinder, filter: i32) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.request_interruption_filter_from_listener(host, l, filter)))
    }
    fn get_interruption_filter_from_listener(&self, token: &SpIBinder) -> R<i32> {
        let l = self.lid(token)?;
        ex(self.s.query(|svc, _, _| svc.get_interruption_filter_from_listener(l)))
    }
    fn set_on_notification_posted_trim_from_listener(&self, token: &SpIBinder, trim: i32) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, _| svc.set_on_notification_posted_trim_from_listener(l, trim)))
    }
    fn set_interruption_filter(&self, pkg: &str, filter: i32, from_user: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_interruption_filter(host, c, pkg, filter, from_user)))
    }
    fn unsnooze_notification_from_assistant(&self, token: &SpIBinder, key: &str) -> R<()> {
        let l = self.lid(token)?;
        ex(self.s.with_core(|svc, _, host| svc.unsnooze_notification_from_listener(host, l, key)))
    }
    fn unsnooze_notification_from_system_listener(&self, token: &SpIBinder, key: &str) -> R<()> {
        self.unsnooze_notification_from_assistant(token, key)
    }
    fn get_effects_suppressor(&self) -> R<ComponentName> {
        Err(Status::unsupported("INotificationManager.getEffectsSuppressor (null reply is hand marshalled)"))
    }
    fn matches_call_filter(&self, extras: &Bundle) -> R<bool> {
        let people = people_of(extras);
        let now = self.s.env.clock.now_ms();
        Ok(self.s.query(|svc, _, host| svc.matches_call_filter(host, &people, now)))
    }
    fn clean_up_callers_after(&self, _t: i64) -> R<()> {
        Ok(())
    }
    fn is_system_condition_provider_enabled(&self, _path: &str) -> R<bool> {
        Ok(false)
    }
    fn is_notification_listener_access_granted(&self, listener: &ComponentName) -> R<bool> {
        let comp = listener.flatten_to_string();
        Ok(self.s.query(|svc, _, host| svc.is_notification_listener_access_granted(host, &comp)))
    }
    fn is_notification_listener_access_granted_for_user(&self, listener: &ComponentName, _user: i32) -> R<bool> {
        self.is_notification_listener_access_granted(listener)
    }
    fn is_notification_assistant_access_granted(&self, _a: &ComponentName) -> R<bool> {
        Ok(false)
    }
    fn set_notification_listener_access_granted(&self, listener: &ComponentName, enabled: bool, user_set: bool) -> R<()> {
        let c = self.caller();
        let comp = listener.flatten_to_string();
        ex(self.s.with_core(|svc, _, host| svc.set_notification_listener_access_granted(host, c, &comp, enabled, user_set)))
    }
    fn set_notification_assistant_access_granted(&self, _a: &ComponentName, _e: bool) -> R<()> {
        Ok(())
    }
    fn set_notification_listener_access_granted_for_user(&self, listener: &ComponentName, _user: i32, enabled: bool, user_set: bool) -> R<()> {
        self.set_notification_listener_access_granted(listener, enabled, user_set)
    }
    fn set_notification_assistant_access_granted_for_user(&self, _a: &ComponentName, _u: i32, _e: bool) -> R<()> {
        Ok(())
    }
    fn get_enabled_notification_listener_packages(&self) -> R<Vec<String>> {
        Ok(self.s.query(|svc, _, host| svc.get_enabled_notification_listener_packages(host)))
    }
    fn get_enabled_notification_listeners(&self, _user_id: i32) -> R<Vec<ComponentName>> {
        let l = self.s.query(|svc, _, host| svc.get_enabled_notification_listeners(host));
        Ok(l.iter().filter_map(|c| ComponentName::unflatten_from_string(c)).collect())
    }
    fn get_allowed_notification_assistant_for_user(&self, _u: i32) -> R<ComponentName> {
        Err(Status::unsupported("getAllowedNotificationAssistantForUser (null reply is hand marshalled)"))
    }
    fn get_allowed_notification_assistant(&self) -> R<ComponentName> {
        Err(Status::unsupported("getAllowedNotificationAssistant (null reply is hand marshalled)"))
    }
    fn get_default_notification_assistant(&self) -> R<ComponentName> {
        Err(Status::unsupported("getDefaultNotificationAssistant (null reply is hand marshalled)"))
    }
    fn set_nas_migration_done_and_reset_default(&self, _u: i32, _l: bool) -> R<()> {
        Ok(())
    }
    fn has_enabled_notification_listener(&self, pkg: &str, _user: i32) -> R<bool> {
        Ok(self.s.query(|svc, _, host| svc.has_enabled_notification_listener(host, pkg)))
    }
    fn get_zen_mode(&self) -> R<i32> {
        Ok(self.s.query(|svc, _, _| svc.get_zen_mode()))
    }
    fn set_zen_mode(&self, mode: i32, _condition_id: &Uri, reason: &str, from_user: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_zen_mode(host, c, mode, reason, from_user)))
    }
    fn is_notification_policy_access_granted(&self, pkg: &str) -> R<bool> {
        Ok(self.s.query(|svc, _, host| svc.is_notification_policy_access_granted(host, pkg)))
    }
    fn is_notification_policy_access_granted_for_package(&self, pkg: &str) -> R<bool> {
        self.is_notification_policy_access_granted(pkg)
    }
    fn set_notification_policy_access_granted(&self, pkg: &str, granted: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_notification_policy_access_granted(host, c, pkg, granted)))
    }
    fn set_notification_policy_access_granted_for_user(&self, pkg: &str, _user: i32, granted: bool) -> R<()> {
        self.set_notification_policy_access_granted(pkg, granted)
    }
    fn remove_automatic_zen_rule(&self, id: &str, from_user: bool) -> R<bool> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.remove_automatic_zen_rule(host, c, id, from_user)))
    }
    fn remove_automatic_zen_rules(&self, pkg: &str, from_user: bool) -> R<bool> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.remove_automatic_zen_rules(host, c, pkg, from_user)))
    }
    fn get_rule_instance_count(&self, owner: &ComponentName) -> R<i32> {
        Ok(self.s.query(|svc, _, _| svc.get_rule_instance_count(owner.package_name())) as i32)
    }
    fn get_automatic_zen_rule_state(&self, id: &str) -> R<i32> {
        Ok(self.s.query(|svc, _, _| svc.get_automatic_zen_rule(id)).map(|r| r.condition_state).unwrap_or(0))
    }
    fn get_backup_payload(&self, _user: i32) -> R<Vec<u8>> {
        Ok(self.s.query(|svc, _, _| svc.to_text()).into_bytes())
    }
    fn apply_restore(&self, payload: &[u8], _user: i32) -> R<()> {
        let text = String::from_utf8_lossy(payload).into_owned();
        let r = self.s.with_core(|svc, _, _| svc.restore_from_text(&text));
        r.map_err(Status::illegal_argument)
    }
    fn set_notification_delegate(&self, calling_pkg: &str, delegate: &str) -> R<()> {
        let c = self.caller();
        let d = if delegate.is_empty() { None } else { Some(delegate) };
        ex(self.s.with_core(|svc, _, host| svc.set_notification_delegate(host, c, calling_pkg, d)))
    }
    fn get_notification_delegate(&self, calling_pkg: &str) -> R<String> {
        let c = self.caller();
        Ok(ex(self.s.query(|svc, _, host| svc.get_notification_delegate(host, c, calling_pkg)))?.unwrap_or_default())
    }
    fn can_notify_as_package(&self, calling_pkg: &str, target_pkg: &str, user_id: i32) -> R<bool> {
        let c = self.caller();
        ex(self.s.query(|svc, _, host| svc.can_notify_as_package(host, c, calling_pkg, target_pkg, user_id)))
    }
    fn set_private_notifications_allowed(&self, _allow: bool) -> R<()> {
        Ok(())
    }
    fn get_private_notifications_allowed(&self) -> R<bool> {
        Ok(true)
    }
    fn migrate_notification_filter(&self, _t: &SpIBinder, _d: i32, _p: &[String]) -> R<()> {
        Ok(())
    }
    fn set_toast_rate_limiting_enabled(&self, enable: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_toast_rate_limiting_enabled(host, c, enable)))
    }
    fn register_call_notification_event_listener(&self, _p: &str, _u: &UserHandle, _l: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn unregister_call_notification_event_listener(&self, _p: &str, _u: &UserHandle, _l: &SpIBinder) -> R<()> {
        Ok(())
    }
    fn set_can_be_promoted(&self, pkg: &str, uid: i32, promote: bool, from_user: bool) -> R<()> {
        let c = self.caller();
        ex(self.s.with_core(|svc, _, host| svc.set_can_be_promoted(host, c, pkg, uid, promote, from_user)))
    }
    fn app_can_be_promoted(&self, pkg: &str, uid: i32) -> R<bool> {
        Ok(self.s.query(|svc, _, host| svc.can_be_promoted(host, pkg, uid)))
    }
    fn can_be_promoted(&self, pkg: &str) -> R<bool> {
        let uid = self.caller().uid;
        Ok(self.s.query(|svc, _, host| svc.can_be_promoted(host, pkg, uid)))
    }
    fn set_adjustment_type_supported_state(&self, _t: &SpIBinder, _k: &str, _s: bool) -> R<()> {
        Ok(())
    }
    fn get_unsupported_adjustment_types(&self) -> R<Vec<String>> {
        Ok(vec![])
    }
    fn get_allowed_classification_types(&self) -> R<Vec<i32>> {
        Ok(vec![])
    }
    fn set_assistant_classification_type_state(&self, _t: i32, _e: bool) -> R<()> {
        Ok(())
    }
    fn get_adjustment_denied_packages(&self, _u: i32, _k: &str) -> R<Vec<String>> {
        Ok(vec![])
    }
    fn is_adjustment_supported_for_package(&self, _u: i32, _k: &str, _p: &str) -> R<bool> {
        Ok(false)
    }
    fn set_adjustment_supported_for_package(&self, _u: i32, _k: &str, _p: &str, _e: bool) -> R<()> {
        Ok(())
    }
}

// ---- the binder object -------------------------------------------------------------------------------------

/// `notification`: the generated stub for everything it can marshal, hand-marshalled transactions for the rest.
pub struct NotificationManagerBinder {
    pub(crate) imp: ManagerImpl,
    stub: NotificationManagerStub<ManagerImpl>,
}

impl NotificationManagerBinder {
    pub(crate) fn new(s: Arc<Shared>) -> Self {
        let imp = ManagerImpl::new(s);
        NotificationManagerBinder { stub: NotificationManagerStub::new(imp.clone()), imp }
    }
    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::new_local(self)
    }
}

fn read_slice<T: Parcelable>(data: &mut Parcel) -> R<Vec<T>> {
    match rbbinder::parcelable::read_typed_object::<ParceledListSlice<T>>(data) {
        Ok(Some(s)) => Ok(s.items),
        Ok(None) => Err(Status::null_pointer("null ParceledListSlice")),
        Err(st) => Err(Status::Exception { code: EX_BAD_PARCELABLE, message: rbabi_notif::last_error().map(|e| e.message).unwrap_or_else(|| format!("bad ParceledListSlice ({})", status_name(st))) }),
    }
}

fn write_slice_reply<T: Parcelable>(reply: &mut Parcel, class: &str, items: Vec<T>) {
    reply.write_i32(1);
    wc::write_slice(reply, class, items);
}

fn write_typed_opt<T: Parcelable>(reply: &mut Parcel, v: Option<&T>) {
    rbbinder::parcelable::write_typed_object(reply, v);
}

fn typed<T: Parcelable>(data: &mut Parcel) -> R<Option<T>> {
    rbbinder::parcelable::read_typed_object::<T>(data)
        .map_err(|st| Status::Exception { code: EX_BAD_PARCELABLE, message: rbabi_notif::last_error().map(|e| e.message).unwrap_or_else(|| format!("bad parcelable ({})", status_name(st))) })
}

fn s16(data: &mut Parcel) -> R<Option<String>> {
    data.read_string16().map_err(|_| Status::Exception { code: EX_BAD_PARCELABLE, message: "bad string".into() })
}
fn i32_(data: &mut Parcel) -> R<i32> {
    data.read_i32().map_err(|_| Status::Exception { code: EX_BAD_PARCELABLE, message: "short parcel".into() })
}
fn bool_(data: &mut Parcel) -> R<bool> {
    Ok(i32_(data)? != 0)
}
fn binder_(data: &mut Parcel) -> R<SpIBinder> {
    data.read_strong_binder()
        .ok()
        .flatten()
        .ok_or_else(|| Status::null_pointer("null binder"))
}
fn str_(data: &mut Parcel) -> R<String> {
    s16(data)?.ok_or_else(|| Status::null_pointer("null String"))
}

impl Remotable for NotificationManagerBinder {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & rbbinder::FLAG_ONEWAY != 0;
        if !HAND.contains(&code) {
            return self.stub.on_transact(code, data, reply, flags);
        }
        if !data.enforce_interface(DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let r = self.hand(code, data, reply);
        match r {
            Ok(()) => OK,
            Err(e) => {
                if !oneway {
                    e.write_header(reply);
                }
                OK
            }
        }
    }
}

/// The transaction codes handled by [`NotificationManagerBinder::hand`].
pub const HAND: &[u32] = &[
    tx::ENQUEUE_NOTIFICATION_WITH_TAG,
    tx::CREATE_NOTIFICATION_CHANNEL_GROUPS,
    tx::CREATE_NOTIFICATION_CHANNELS,
    tx::CREATE_NOTIFICATION_CHANNELS_FOR_PACKAGE,
    tx::GET_CONVERSATIONS,
    tx::GET_CONVERSATIONS_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNEL_GROUPS_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE,
    tx::GET_POPULATED_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE,
    tx::GET_RECENT_BLOCKED_NOTIFICATION_CHANNEL_GROUPS_FOR_PACKAGE,
    tx::UPDATE_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE,
    tx::UPDATE_NOTIFICATION_CHANNEL_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNEL,
    tx::GET_CONVERSATION_NOTIFICATION_CHANNEL,
    tx::CREATE_CONVERSATION_NOTIFICATION_CHANNEL_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNEL_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNELS,
    tx::GET_NOTIFICATION_CHANNELS_FOR_PACKAGE,
    tx::GET_NOTIFICATION_CHANNEL_GROUP,
    tx::GET_NOTIFICATION_CHANNEL_GROUPS,
    tx::GET_NOTIFICATION_CHANNEL_GROUPS_WITHOUT_CHANNELS,
    tx::GET_NOTIFICATION_CHANNELS_BYPASSING_DND,
    tx::GET_PACKAGES_BYPASSING_DND,
    tx::GET_ACTIVE_NOTIFICATIONS,
    tx::GET_ACTIVE_NOTIFICATIONS_WITH_ATTRIBUTION,
    tx::GET_HISTORICAL_NOTIFICATIONS,
    tx::GET_HISTORICAL_NOTIFICATIONS_WITH_ATTRIBUTION,
    tx::GET_NOTIFICATION_HISTORY,
    tx::GET_ACTIVE_NOTIFICATIONS_FROM_LISTENER,
    tx::GET_SNOOZED_NOTIFICATIONS_FROM_LISTENER,
    tx::CREATE_CONVERSATION_NOTIFICATION_CHANNEL_FOR_PACKAGE_FROM_PRIVILEGED_LISTENER,
    tx::UPDATE_NOTIFICATION_CHANNEL_FROM_PRIVILEGED_LISTENER,
    tx::GET_NOTIFICATION_CHANNELS_FROM_PRIVILEGED_LISTENER,
    tx::GET_NOTIFICATION_CHANNEL_GROUPS_FROM_PRIVILEGED_LISTENER,
    tx::APPLY_ENQUEUED_ADJUSTMENT_FROM_ASSISTANT,
    tx::APPLY_ADJUSTMENT_FROM_ASSISTANT,
    tx::APPLY_ADJUSTMENTS_FROM_ASSISTANT,
    tx::GET_EFFECTS_SUPPRESSOR,
    tx::GET_ALLOWED_NOTIFICATION_ASSISTANT_FOR_USER,
    tx::GET_ALLOWED_NOTIFICATION_ASSISTANT,
    tx::GET_DEFAULT_NOTIFICATION_ASSISTANT,
    tx::GET_ZEN_MODE_CONFIG,
    tx::GET_CONSOLIDATED_NOTIFICATION_POLICY,
    tx::NOTIFY_CONDITIONS,
    tx::GET_NOTIFICATION_POLICY,
    tx::SET_NOTIFICATION_POLICY,
    tx::GET_DEFAULT_ZEN_POLICY,
    tx::GET_AUTOMATIC_ZEN_RULE,
    tx::GET_AUTOMATIC_ZEN_RULES,
    tx::ADD_AUTOMATIC_ZEN_RULE,
    tx::UPDATE_AUTOMATIC_ZEN_RULE,
    tx::SET_AUTOMATIC_ZEN_RULE_STATE,
    tx::SET_MANUAL_ZEN_RULE_DEVICE_EFFECTS,
    tx::GET_APP_ACTIVE_NOTIFICATIONS,
    tx::CAN_USE_FULL_SCREEN_INTENT,
    tx::PULL_STATS,
    tx::GET_LISTENER_FILTER,
    tx::SET_LISTENER_FILTER,
];

impl NotificationManagerBinder {
    fn hand(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> R<()> {
        let m = &self.imp;
        let class_ch = wc::CHANNEL_CLASS;
        let class_gr = wc::GROUP_CLASS;
        match code {
            tx::ENQUEUE_NOTIFICATION_WITH_TAG => {
                let pkg = s16(d)?;
                let op_pkg = s16(d)?;
                let tag = s16(d)?;
                let id = i32_(d)?;
                let n = typed::<Notification>(d)?;
                let user = i32_(d)?;
                m.enqueue_notification_with_tag(pkg.as_deref(), op_pkg.as_deref(), tag.as_deref(), id, n, user)?;
                reply.write_no_exception();
            }
            tx::CREATE_NOTIFICATION_CHANNEL_GROUPS => {
                let pkg = str_(d)?;
                let groups = read_slice::<NotificationChannelGroup>(d)?;
                m.create_notification_channel_groups(&pkg, groups)?;
                reply.write_no_exception();
            }
            tx::CREATE_NOTIFICATION_CHANNELS => {
                let pkg = str_(d)?;
                let ch = read_slice::<NotificationChannel>(d)?;
                m.create_notification_channels(&pkg, ch)?;
                reply.write_no_exception();
            }
            tx::CREATE_NOTIFICATION_CHANNELS_FOR_PACKAGE => {
                let pkg = str_(d)?;
                let uid = i32_(d)?;
                let ch = read_slice::<NotificationChannel>(d)?;
                m.create_notification_channels_for_package(&pkg, uid, ch)?;
                reply.write_no_exception();
            }
            tx::GET_CONVERSATIONS | tx::GET_CONVERSATIONS_FOR_PACKAGE | tx::GET_RECENT_BLOCKED_NOTIFICATION_CHANNEL_GROUPS_FOR_PACKAGE => {
                // ConversationChannelWrapper / NotificationChannelGroup lists: conversations are not modelled
                reply.write_no_exception();
                write_slice_reply::<NotificationChannel>(reply, class_ch, vec![]);
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUPS_FOR_PACKAGE => {
                let (pkg, uid, del) = (str_(d)?, i32_(d)?, bool_(d)?);
                let v = m.get_notification_channel_groups_for_package(&pkg, uid, del)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_gr, v);
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE => {
                let (gid, pkg, uid) = (str_(d)?, str_(d)?, i32_(d)?);
                let caller = m.caller();
                let r = m.s.with_core(|svc, _, host| svc.get_notification_channel_groups_for_package(host, caller, &pkg, uid, false));
                let g = ex(r)?.into_iter().find(|g| g.id == gid).map(|g| group_to_wire(&g));
                reply.write_no_exception();
                write_typed_opt(reply, g.as_ref());
            }
            tx::GET_POPULATED_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE => {
                let (pkg, uid, gid, del) = (str_(d)?, i32_(d)?, str_(d)?, bool_(d)?);
                let g = m.get_notification_channel_groups_for_package(&pkg, uid, del)?.into_iter().find(|g| g.id.as_deref() == Some(&gid));
                reply.write_no_exception();
                write_typed_opt(reply, g.as_ref());
            }
            tx::UPDATE_NOTIFICATION_CHANNEL_GROUP_FOR_PACKAGE => {
                let (pkg, uid) = (str_(d)?, i32_(d)?);
                let g = typed::<NotificationChannelGroup>(d)?.ok_or_else(|| Status::null_pointer("group"))?;
                m.update_notification_channel_group_for_package(&pkg, uid, &g)?;
                reply.write_no_exception();
            }
            tx::UPDATE_NOTIFICATION_CHANNEL_FOR_PACKAGE => {
                let (pkg, uid) = (str_(d)?, i32_(d)?);
                let c = typed::<NotificationChannel>(d)?.ok_or_else(|| Status::null_pointer("channel"))?;
                m.update_notification_channel_for_package(&pkg, uid, &c)?;
                reply.write_no_exception();
            }
            tx::GET_NOTIFICATION_CHANNEL => {
                let (calling, user, pkg, cid) = (str_(d)?, i32_(d)?, str_(d)?, str_(d)?);
                let c = m.get_notification_channel(&calling, user, &pkg, &cid)?;
                reply.write_no_exception();
                write_typed_opt(reply, c.as_ref());
            }
            tx::GET_CONVERSATION_NOTIFICATION_CHANNEL => {
                let (calling, user, pkg, cid, parent, conv) = (str_(d)?, i32_(d)?, str_(d)?, str_(d)?, bool_(d)?, s16(d)?);
                let c = m.get_conversation_notification_channel(&calling, user, &pkg, &cid, parent, conv.as_deref())?;
                reply.write_no_exception();
                write_typed_opt(reply, c.as_ref());
            }
            tx::CREATE_CONVERSATION_NOTIFICATION_CHANNEL_FOR_PACKAGE => {
                let (pkg, uid) = (str_(d)?, i32_(d)?);
                let parent = typed::<NotificationChannel>(d)?.ok_or_else(|| Status::null_pointer("parent channel"))?;
                let conv = str_(d)?;
                m.create_conversation_notification_channel_for_package(&pkg, uid, &parent, &conv)?;
                reply.write_no_exception();
            }
            tx::GET_NOTIFICATION_CHANNEL_FOR_PACKAGE => {
                let (pkg, uid, cid, conv, del) = (str_(d)?, i32_(d)?, str_(d)?, s16(d)?, bool_(d)?);
                let c = m.get_notification_channel_for_package(&pkg, uid, &cid, conv.as_deref(), del)?;
                reply.write_no_exception();
                write_typed_opt(reply, c.as_ref());
            }
            tx::GET_NOTIFICATION_CHANNELS => {
                let (calling, target, user) = (str_(d)?, str_(d)?, i32_(d)?);
                let v = m.get_notification_channels(&calling, &target, user)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_ch, v);
            }
            tx::GET_NOTIFICATION_CHANNELS_FOR_PACKAGE => {
                let (pkg, uid, del) = (str_(d)?, i32_(d)?, bool_(d)?);
                let v = m.get_notification_channels_for_package(&pkg, uid, del)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_ch, v);
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUP => {
                let (pkg, gid) = (str_(d)?, str_(d)?);
                let g = m.get_notification_channel_group(&pkg, &gid)?;
                reply.write_no_exception();
                write_typed_opt(reply, g.as_ref());
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUPS => {
                let pkg = str_(d)?;
                let v = m.get_notification_channel_groups(&pkg)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_gr, v);
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUPS_WITHOUT_CHANNELS => {
                let pkg = str_(d)?;
                let v = m.get_notification_channel_groups_without_channels(&pkg)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_gr, v);
            }
            tx::GET_NOTIFICATION_CHANNELS_BYPASSING_DND => {
                let (pkg, uid) = (str_(d)?, i32_(d)?);
                let v = m.get_notification_channels_bypassing_dnd(&pkg, uid)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_ch, v);
            }
            tx::GET_PACKAGES_BYPASSING_DND => {
                let user = i32_(d)?;
                let v = m.get_packages_bypassing_dnd(user)?;
                reply.write_no_exception();
                // ParceledListSlice<NotifyingApp>: (int userId, String package, long lastNotified) x N
                let apps: Vec<NotifyingApp> = v.into_iter().map(|(p, uid)| NotifyingApp { user_id: uid / PER_USER_RANGE, package: p, last_notified: 0 }).collect();
                write_slice_reply(reply, "android.service.notification.NotifyingApp", apps);
            }
            tx::GET_ACTIVE_NOTIFICATIONS | tx::GET_ACTIVE_NOTIFICATIONS_WITH_ATTRIBUTION => {
                let calling = str_(d)?;
                let v = m.get_active_notifications(&calling)?;
                reply.write_no_exception();
                write_sbn_array(reply, v);
            }
            tx::GET_HISTORICAL_NOTIFICATIONS | tx::GET_HISTORICAL_NOTIFICATIONS_WITH_ATTRIBUTION => {
                let calling = str_(d)?;
                if code == tx::GET_HISTORICAL_NOTIFICATIONS_WITH_ATTRIBUTION {
                    s16(d)?;
                }
                let (count, snoozed) = (i32_(d)?, bool_(d)?);
                let v = m.get_historical_notifications(&calling, count, snoozed)?;
                reply.write_no_exception();
                write_sbn_array(reply, v);
            }
            tx::GET_NOTIFICATION_HISTORY => {
                reply.write_no_exception();
                reply.write_i32(0); // null NotificationHistory
            }
            tx::GET_ACTIVE_NOTIFICATIONS_FROM_LISTENER => {
                let token = binder_(d)?;
                let keys = d.read_string_array().ok().flatten().map(|v| v.into_iter().flatten().collect::<Vec<_>>());
                let trim = i32_(d)?;
                let v = m.get_active_notifications_from_listener(&token, keys.as_deref().filter(|k| !k.is_empty()), trim)?;
                reply.write_no_exception();
                write_slice_reply(reply, SBN_CLASS, v);
            }
            tx::GET_SNOOZED_NOTIFICATIONS_FROM_LISTENER => {
                let token = binder_(d)?;
                let trim = i32_(d)?;
                let v = m.get_snoozed_notifications_from_listener(&token, trim)?;
                reply.write_no_exception();
                write_slice_reply(reply, SBN_CLASS, v);
            }
            tx::CREATE_CONVERSATION_NOTIFICATION_CHANNEL_FOR_PACKAGE_FROM_PRIVILEGED_LISTENER => {
                let token = binder_(d)?;
                let (pkg, _user, parent_id, conv) = (str_(d)?, typed::<UserHandle>(d)?, str_(d)?, str_(d)?);
                m.lid(&token)?;
                let c = m.get_notification_channel_for_package(&pkg, m.caller().uid, &parent_id, None, false)?;
                if let Some(parent) = c {
                    m.create_conversation_notification_channel_for_package(&pkg, m.caller().uid, &parent, &conv)?;
                }
                reply.write_no_exception();
                write_typed_opt::<NotificationChannel>(reply, None);
            }
            tx::UPDATE_NOTIFICATION_CHANNEL_FROM_PRIVILEGED_LISTENER => {
                let token = binder_(d)?;
                let (pkg, _user) = (str_(d)?, typed::<UserHandle>(d)?);
                let c = typed::<NotificationChannel>(d)?.ok_or_else(|| Status::null_pointer("channel"))?;
                m.lid(&token)?;
                m.update_notification_channel_for_package(&pkg, m.caller().uid, &c)?;
                reply.write_no_exception();
            }
            tx::GET_NOTIFICATION_CHANNELS_FROM_PRIVILEGED_LISTENER => {
                let token = binder_(d)?;
                let (pkg, _user) = (str_(d)?, typed::<UserHandle>(d)?);
                m.lid(&token)?;
                let v = m.get_notification_channels_for_package(&pkg, m.caller().uid, false)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_ch, v);
            }
            tx::GET_NOTIFICATION_CHANNEL_GROUPS_FROM_PRIVILEGED_LISTENER => {
                let token = binder_(d)?;
                let (pkg, _user) = (str_(d)?, typed::<UserHandle>(d)?);
                m.lid(&token)?;
                let v = m.get_notification_channel_groups_for_package(&pkg, m.caller().uid, false)?;
                reply.write_no_exception();
                write_slice_reply(reply, class_gr, v);
            }
            tx::APPLY_ENQUEUED_ADJUSTMENT_FROM_ASSISTANT | tx::APPLY_ADJUSTMENT_FROM_ASSISTANT | tx::APPLY_ADJUSTMENTS_FROM_ASSISTANT => {
                // notification assistants are not implemented: accepted and ignored
                reply.write_no_exception();
            }
            tx::GET_EFFECTS_SUPPRESSOR
            | tx::GET_ALLOWED_NOTIFICATION_ASSISTANT_FOR_USER
            | tx::GET_ALLOWED_NOTIFICATION_ASSISTANT
            | tx::GET_DEFAULT_NOTIFICATION_ASSISTANT => {
                reply.write_no_exception();
                reply.write_i32(0); // null ComponentName
            }
            tx::GET_ZEN_MODE_CONFIG => {
                let cfg = m.get_zen_mode_config()?;
                reply.write_no_exception();
                write_typed_opt(reply, Some(&cfg));
            }
            tx::GET_CONSOLIDATED_NOTIFICATION_POLICY => {
                let p = m.get_consolidated_notification_policy()?;
                reply.write_no_exception();
                write_typed_opt(reply, Some(&p));
            }
            tx::NOTIFY_CONDITIONS => {} // oneway, condition providers are not implemented
            tx::GET_NOTIFICATION_POLICY => {
                let pkg = str_(d)?;
                let p = m.get_notification_policy(&pkg)?;
                reply.write_no_exception();
                write_typed_opt(reply, Some(&p));
            }
            tx::SET_NOTIFICATION_POLICY => {
                let pkg = str_(d)?;
                let p = typed::<wz::Policy>(d)?.ok_or_else(|| Status::null_pointer("policy"))?;
                let from_user = bool_(d)?;
                m.set_notification_policy(&pkg, &p, from_user)?;
                reply.write_no_exception();
            }
            tx::GET_DEFAULT_ZEN_POLICY => {
                reply.write_no_exception();
                // ZenModeConfig.getDefaultZenPolicy(): alarms, media, calls+messages starred, repeat callers, important conversations
                let z = default_zen_policy();
                write_typed_opt(reply, Some(&z));
            }
            tx::GET_AUTOMATIC_ZEN_RULE => {
                let id = str_(d)?;
                let r = m.get_automatic_zen_rule(&id)?;
                reply.write_no_exception();
                write_typed_opt(reply, r.as_ref());
            }
            tx::GET_AUTOMATIC_ZEN_RULES => {
                // Android 16: ParceledListSlice<AutomaticZenRule.AzrWithId> (NotificationManager.getAutomaticZenRules)
                let v = m.get_automatic_zen_rules_with_ids()?;
                reply.write_no_exception();
                write_slice_reply(reply, wz::AZR_WITH_ID_CLASS, v);
            }
            tx::ADD_AUTOMATIC_ZEN_RULE => {
                let rule = typed::<wz::AutomaticZenRule>(d)?.ok_or_else(|| Status::null_pointer("rule"))?;
                let (pkg, from_user) = (str_(d)?, bool_(d)?);
                let id = m.add_automatic_zen_rule(&rule, &pkg, from_user)?;
                reply.write_no_exception();
                reply.write_string16(Some(&id));
            }
            tx::UPDATE_AUTOMATIC_ZEN_RULE => {
                let id = str_(d)?;
                let rule = typed::<wz::AutomaticZenRule>(d)?.ok_or_else(|| Status::null_pointer("rule"))?;
                let from_user = bool_(d)?;
                let ok = m.update_automatic_zen_rule(&id, &rule, from_user)?;
                reply.write_no_exception();
                reply.write_bool(ok);
            }
            tx::SET_AUTOMATIC_ZEN_RULE_STATE => {
                let id = str_(d)?;
                let c = typed::<wz::Condition>(d)?.ok_or_else(|| Status::null_pointer("condition"))?;
                m.set_automatic_zen_rule_state(&id, &c)?;
                reply.write_no_exception();
            }
            tx::SET_MANUAL_ZEN_RULE_DEVICE_EFFECTS => {
                typed::<wz::ZenDeviceEffects>(d)?;
                reply.write_no_exception();
            }
            tx::GET_APP_ACTIVE_NOTIFICATIONS => {
                let (calling, user) = (str_(d)?, i32_(d)?);
                let v = m.get_app_active_notifications(&calling, user)?;
                reply.write_no_exception();
                write_slice_reply(reply, SBN_CLASS, v);
            }
            tx::CAN_USE_FULL_SCREEN_INTENT => {
                // `in AttributionSource`: not parsed; the caller's own uid decides (USE_FULL_SCREEN_INTENT or a pre-Q app)
                let uid = m.caller().uid;
                let ok = m.s.env.permissions.has_permission(PERM_USE_FULL_SCREEN_INTENT, uid)
                    || m.s.env.packages.packages_for_uid(uid).iter().any(|p| {
                        m.s.env.packages.package_info(p, uid / PER_USER_RANGE).is_some_and(|i| i.target_sdk < 29)
                    });
                reply.write_no_exception();
                reply.write_bool(ok);
            }
            tx::PULL_STATS => {
                reply.write_no_exception();
                reply.write_i64(0);
                reply.write_i32(0); // out List<ParcelFileDescriptor>: empty
            }
            tx::GET_LISTENER_FILTER => {
                reply.write_no_exception();
                // NotificationListenerFilter(): FLAG_FILTER_TYPE_CONVERSATIONS|ALERTING|SILENT|ONGOING = 15, no disallowed packages
                reply.write_i32(1);
                reply.write_i32(15);
                reply.write_i32(0);
            }
            tx::SET_LISTENER_FILTER => {
                reply.write_no_exception();
            }
            _ => unreachable!("HAND contains only the codes above"),
        }
        Ok(())
    }
}

fn write_sbn_array(reply: &mut Parcel, v: Vec<StatusBarNotification>) {
    reply.write_i32(v.len() as i32);
    for s in v {
        reply.write_i32(1);
        s.write_to_parcel(reply);
    }
}

fn default_zen_policy() -> wz::ZenPolicy {
    // ZenModeConfig.getDefaultZenPolicy (ZenModeConfig.java:364) in ZenPolicy order (1 allow, 2 disallow):
    // categories reminders, events, messages, calls, repeat callers, alarms, media, system, conversations;
    // effects fullScreenIntent, lights, peek, statusBar, badge, ambient, notificationList
    wz::ZenPolicy {
        priority_categories: Some(vec![2, 2, 1, 1, 1, 1, 1, 2, 1]),
        visual_effects: Some(vec![2, 2, 2, 1, 1, 2, 1]),
        priority_messages: 3,
        priority_calls: 3,
        conversation_senders: 2,
        allow_channels: 1,
    }
}

/// `android.service.notification.NotifyingApp` (NotifyingApp.java `writeToParcel`): int userId, String package, long lastNotified.
#[derive(Clone)]
pub struct NotifyingApp {
    pub user_id: i32,
    pub package: String,
    pub last_notified: i64,
}
impl Parcelable for NotifyingApp {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.user_id);
        p.write_string16(Some(&self.package));
        p.write_i64(self.last_notified);
    }
    fn read_from_parcel(p: &mut Parcel) -> rbbinder::PResult<Self> {
        Ok(NotifyingApp { user_id: p.read_i32()?, package: p.read_str16()?, last_notified: p.read_i64()? })
    }
}
