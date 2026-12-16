//! The adapter's shared state: the core service behind one mutex, the handle stores, the listener table and the toast
//! binder maps, plus [`NotifyHost`] (the `rbnotify::Host` over [`Env`]) and the effect executor.
//!
//! One rule: **effects are executed after the lock is released** (`with_core` collects them in `NotifyHost::emit`,
//! unlocks, then runs them), so a slow or re-entrant listener can never deadlock the service.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rbabi_intent::UserHandle;
use rbabi_notif::convert::{HandleStore, apply_adjusted};
use rbabi_notif::notification::Notification;
use rbabi_notif::sbn::StatusBarNotification;
use rbbinder::{DeathRecipient, SpIBinder};
use rbnotify::{
    CallbackRef, Caller, Effect, FgsPolicy, Host, ListenerEvent, ListenerId, NotificationService, PackageInfo, PermissionState,
    ShellNotification, ToastContent, ToastToken,
};

use crate::env::{Env, SendReason, SendRequest};
use crate::handles::{Handles, binder_key};
use crate::listener::ListenerProxy;
use crate::shell_api::ShellSink;

pub(crate) enum ListenerKind {
    Binder(SpIBinder),
    Shell,
}

pub(crate) struct ListenerEntry {
    pub id: ListenerId,
    pub kind: ListenerKind,
    pub death_cookie: Option<u64>,
}

pub(crate) struct Inner {
    pub svc: NotificationService,
    pub handles: Handles,
    pub listeners: Vec<ListenerEntry>,
    pub next_listener: u64,
    pub toast_tokens: Vec<(SpIBinder, ToastToken)>,
    pub next_toast: u64,
    pub toast_callbacks: HashMap<u64, SpIBinder>,
    pub next_callback: u64,
    pub window_tokens: HashMap<u64, SpIBinder>,
    /// text toast token -> the app's `ITransientNotificationCallback` (told by the shell when it shows/hides it)
    pub text_toast_callbacks: HashMap<u64, SpIBinder>,
}

/// Shared by the binder services of this crate.
pub struct Shared {
    pub(crate) env: Env,
    pub(crate) inner: Mutex<Inner>,
    pub(crate) shell: Mutex<Option<Arc<dyn ShellSink>>>,
    pub(crate) store: Mutex<Option<Box<dyn rbnotify::Store + Send>>>,
    pub(crate) next_dispatch: AtomicI64,
    pub(crate) completion: SpIBinder,
    pub(crate) me: Mutex<Weak<Shared>>,
}

impl Shared {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn caller(&self) -> Caller {
        Caller::new(self.env.caller.calling_uid(), self.env.caller.calling_pid())
    }

    pub(crate) fn shell_sink(&self) -> Option<Arc<dyn ShellSink>> {
        self.shell.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Runs `f` against the core with a [`NotifyHost`], then executes the effects it emitted (lock released).
    pub(crate) fn with_core<R>(&self, f: impl FnOnce(&mut NotificationService, &mut Handles, &mut NotifyHost<'_>) -> R) -> R {
        let (r, effects) = {
            let mut g = self.lock();
            let Inner { svc, handles, .. } = &mut *g;
            let mut host = NotifyHost { env: &self.env, effects: Vec::new() };
            let r = f(svc, handles, &mut host);
            (r, host.effects)
        };
        self.execute(effects);
        self.gc_if_needed();
        r
    }

    /// Like `with_core` for read-only queries (no effects expected, but they are executed if emitted).
    pub(crate) fn query<R>(&self, f: impl FnOnce(&NotificationService, &Handles, &NotifyHost<'_>) -> R) -> R {
        let g = self.lock();
        let host = NotifyHost { env: &self.env, effects: Vec::new() };
        f(&g.svc, &g.handles, &host)
    }

    fn gc_if_needed(&self) {
        let mut g = self.lock();
        let Inner { svc, handles, .. } = &mut *g;
        let live_estimate = svc.active_notifications().len() + svc.config().archive_size + 64;
        if handles.live_notifications() <= live_estimate * 2 || !svc.snoozed_keys().is_empty() {
            return;
        }
        let mut keep = std::collections::HashSet::new();
        let mut add = |n: &ShellNotification| {
            if let Some(b) = n.data.parcel {
                keep.insert(b.0);
            }
            if let Some(b) = n.data.extras {
                keep.insert(b.0);
            }
            if let Some(m) = &n.data.media {
                if let Some(t) = m.session_token {
                    keep.insert(t.0);
                }
            }
        };
        for n in svc.active_notifications() {
            add(&n);
        }
        for n in svc.get_historical_notifications(svc.config().archive_size + 16, true) {
            add(&n);
        }
        handles.gc(&keep);
    }

    // ---- persistence --------------------------------------------------------------------------------------

    /// Saves the policy now (what `Effect::PolicyDirty` triggers). Returns true if something was written.
    pub fn save_policy(&self) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let Some(store) = store.as_mut() else { return false };
        let mut g = self.lock();
        g.svc.save(store.as_mut()).unwrap_or(false)
    }

    // ---- sbn building ---------------------------------------------------------------------------------------

    /// The `Notification` parcelable of a core record with the core's adjustments applied; synthesised for records
    /// the core created itself (autogroup summaries have no parcelable).
    pub(crate) fn notification_of(handles: &Handles, n: &ShellNotification) -> Notification {
        let mut notif = match n.data.parcel.and_then(|b| handles.notification(b)) {
            Some(a) => (*a).clone(),
            None => synth_notification(n),
        };
        apply_adjusted(&mut notif, &n.data, handles);
        notif
    }

    /// `StatusBarNotification` of a record for a listener with the given `trim` (0 full, 1 light).
    pub(crate) fn sbn_of(handles: &Handles, n: &ShellNotification, trim: i32) -> StatusBarNotification {
        let mut notif = Self::notification_of(handles, n);
        if trim == 1 {
            // `StatusBarNotification.cloneLight()`: no RemoteViews and no big bitmaps
            notif.ticker_view = None;
            notif.content_view = None;
            notif.big_content_view = None;
            notif.heads_up_content_view = None;
            notif.large_icon = None;
        }
        StatusBarNotification {
            pkg: Some(n.package.clone()),
            op_pkg: Some(n.op_package.clone()),
            id: n.id,
            tag: n.tag.clone(),
            uid: n.uid,
            initial_pid: n.initial_pid,
            notification: notif,
            user: UserHandle(n.user_id),
            post_time: n.post_time_ms,
            override_group_key: n.override_group_key.clone(),
            instance_id: None,
        }
    }
}

/// A `Notification` for a record whose parcelable the core made up (`GroupHelper` autogroup summaries).
pub(crate) fn synth_notification(n: &ShellNotification) -> Notification {
    let mut notif = Notification::default();
    notif.when = n.when_ms;
    notif.creation_time = n.when_ms;
    notif.flags = n.flags;
    notif.channel_id = Some(n.channel_id.clone());
    notif.group_key = n.data.group.clone();
    notif.sort_key = n.sort_key.clone();
    notif.color = n.color;
    notif.category = n.category.clone();
    notif.visibility = n.visibility;
    notif.timeout = n.data.timeout_after_ms;
    let mut b = rbabi_notif::extras::ExtrasBuilder::new();
    if let Some(t) = &n.data.title {
        b = b.char_sequence(rbabi_notif::keys::EXTRA_TITLE, &t.as_str().into());
    }
    if let Some(t) = &n.data.text {
        b = b.char_sequence(rbabi_notif::keys::EXTRA_TEXT, &t.as_str().into());
    }
    notif.extras = Some(b.build());
    notif
}

/// The `rbnotify::Host` seen by the core: queries go to [`Env`], effects are collected.
pub(crate) struct NotifyHost<'a> {
    pub env: &'a Env,
    pub effects: Vec<Effect>,
}

impl Host for NotifyHost<'_> {
    fn now_ms(&self) -> i64 {
        self.env.clock.now_ms()
    }
    fn elapsed_ms(&self) -> i64 {
        self.env.clock.elapsed_ms()
    }
    fn package_info(&self, pkg: &str, user_id: i32) -> Option<PackageInfo> {
        self.env.packages.package_info(pkg, user_id)
    }
    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.env.packages.packages_for_uid(uid)
    }
    fn is_package_suspended(&self, pkg: &str, user_id: i32) -> bool {
        self.env.packages.is_package_suspended(pkg, user_id)
    }
    fn has_permission(&self, permission: &str, uid: i32) -> bool {
        self.env.permissions.has_permission(permission, uid)
    }
    fn post_notifications_permission(&self, pkg: &str, uid: i32) -> PermissionState {
        self.env.permissions.post_notifications_permission(pkg, uid)
    }
    fn is_post_notifications_user_set(&self, pkg: &str, user_id: i32) -> bool {
        self.env.permissions.is_post_notifications_user_set(pkg, user_id)
    }
    fn is_post_notifications_fixed(&self, pkg: &str, user_id: i32) -> bool {
        self.env.permissions.is_post_notifications_fixed(pkg, user_id)
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.env.foreground.is_uid_foreground(uid)
    }
    fn is_package_in_foreground_for_toast(&self, uid: i32) -> bool {
        self.env.foreground.is_package_in_foreground_for_toast(uid)
    }
    fn foreground_service_policy(&self, pkg: &str, tag: Option<&str>, id: i32, user_id: i32, has_fgs_flag: bool) -> FgsPolicy {
        self.env.foreground.foreground_service_policy(pkg, tag, id, user_id, has_fgs_flag)
    }
    fn has_foreground_service_notification(&self, pkg: &str, user_id: i32, channel_id: &str) -> bool {
        self.env.foreground.has_foreground_service_notification(pkg, user_id, channel_id)
    }
    fn is_foreground_service_notification(&self, pkg: &str, user_id: i32, tag: Option<&str>, id: i32) -> bool {
        self.env.foreground.is_foreground_service_notification(pkg, user_id, tag, id)
    }
    fn is_user_initiated_job_notification(&self, pkg: &str, user_id: i32, id: i32) -> bool {
        self.env.foreground.is_user_initiated_job_notification(pkg, user_id, id)
    }
    fn has_requested_permission(&self, pkg: &str, user_id: i32, permission: &str) -> bool {
        self.env.packages.has_requested_permission(pkg, user_id, permission)
    }
    fn setting(&self, key: &str) -> Option<String> {
        self.env.settings.setting(key)
    }
    fn contact_affinity(&self, user_id: i32, people: &[String]) -> f32 {
        self.env.telecom.contact_affinity(user_id, people)
    }
    fn is_in_call(&self) -> bool {
        self.env.telecom.is_in_call()
    }
    fn is_default_phone_app(&self, pkg: &str) -> bool {
        self.env.telecom.is_default_phone_app(pkg)
    }
    fn emit(&mut self, effect: Effect) {
        self.effects.push(effect);
    }
}

// ---- listener death ----------------------------------------------------------------------------------------

struct ListenerDeath {
    shared: Weak<Shared>,
    id: ListenerId,
}
impl DeathRecipient for ListenerDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.shared.upgrade() {
            s.listener_died(self.id);
        }
    }
}

struct ToastDeath {
    shared: Weak<Shared>,
    token: ToastToken,
}
impl DeathRecipient for ToastDeath {
    fn binder_died(&self, _who: &SpIBinder) {
        if let Some(s) = self.shared.upgrade() {
            s.with_core(|svc, _, host| svc.on_toast_callback_dead(host, self.token));
        }
    }
}

impl Shared {
    pub(crate) fn listener_died(&self, id: ListenerId) {
        {
            let mut g = self.lock();
            g.listeners.retain(|l| l.id != id);
        }
        self.with_core(|svc, _, host| svc.on_listener_died(host, id));
    }

    /// The `ListenerId` of a listener binder, creating (and death-linking) an entry when `create`.
    pub(crate) fn listener_id_for(&self, b: &SpIBinder, create: bool) -> Option<ListenerId> {
        let mut g = self.lock();
        if let Some(e) = g.listeners.iter().find(|e| matches!(&e.kind, ListenerKind::Binder(x) if x.ptr_eq(b))) {
            return Some(e.id);
        }
        if !create {
            return None;
        }
        g.next_listener += 1;
        let id = ListenerId(g.next_listener);
        let cookie = b.link_to_death(Arc::new(ListenerDeath { shared: self.me.lock().unwrap().clone(), id })).ok();
        g.listeners.push(ListenerEntry { id, kind: ListenerKind::Binder(b.clone()), death_cookie: cookie });
        Some(id)
    }

    pub(crate) fn forget_listener_binder(&self, b: &SpIBinder) {
        let mut g = self.lock();
        if let Some(i) = g.listeners.iter().position(|e| matches!(&e.kind, ListenerKind::Binder(x) if x.ptr_eq(b))) {
            let e = g.listeners.remove(i);
            if let Some(c) = e.death_cookie {
                let _ = b.unlink_to_death(c);
            }
        }
    }

    pub(crate) fn shell_listener_id(&self) -> ListenerId {
        let mut g = self.lock();
        if let Some(e) = g.listeners.iter().find(|e| matches!(e.kind, ListenerKind::Shell)) {
            return e.id;
        }
        g.next_listener += 1;
        let id = ListenerId(g.next_listener);
        g.listeners.push(ListenerEntry { id, kind: ListenerKind::Shell, death_cookie: None });
        id
    }

    /// A stable `ToastToken` for a toast `IBinder token`.
    pub(crate) fn toast_token(&self, b: &SpIBinder) -> ToastToken {
        let mut g = self.lock();
        if let Some((_, t)) = g.toast_tokens.iter().find(|(x, _)| x.ptr_eq(b)) {
            return *t;
        }
        g.next_toast += 1;
        let t = ToastToken(g.next_toast);
        g.toast_tokens.push((b.clone(), t));
        t
    }

    /// A `CallbackRef` for a toast callback binder (`ITransientNotification` / `ITransientNotificationCallback`),
    /// death-linked to the token.
    pub(crate) fn toast_callback(&self, b: &SpIBinder, token: ToastToken, link: bool) -> CallbackRef {
        let mut g = self.lock();
        if let Some((k, _)) = g.toast_callbacks.iter().find(|(_, x)| x.ptr_eq(b)) {
            return CallbackRef(*k);
        }
        g.next_callback += 1;
        let id = g.next_callback;
        g.toast_callbacks.insert(id, b.clone());
        drop(g);
        if link {
            let _ = b.link_to_death(Arc::new(ToastDeath { shared: self.me.lock().unwrap().clone(), token }));
        }
        CallbackRef(id)
    }

    fn next_dispatch_token(&self) -> i64 {
        self.next_dispatch.fetch_add(1, Ordering::Relaxed)
    }

    // ---- the executor ----------------------------------------------------------------------------------------------

    pub(crate) fn execute(&self, effects: Vec<Effect>) {
        for e in effects {
            self.execute_one(e);
        }
    }

    fn execute_one(&self, effect: Effect) {
        match effect {
            Effect::Listener { listener, event } => self.deliver_listener_event(listener, event),
            Effect::Alert(a) => {
                if let Some(s) = self.shell_sink() {
                    s.alert(&a);
                }
            }
            Effect::ClearAlert { key } => {
                if let Some(s) = self.shell_sink() {
                    s.clear_alert(&key);
                }
            }
            Effect::SendPendingIntent { intent, package, kind } => {
                let pi = self.lock().handles.pending_intent(intent);
                if let Some(pi) = pi {
                    let reason = match kind {
                        rbnotify::IntentKind::Delete => SendReason::Delete,
                    };
                    let _ = self.env.intents.send(&pi, &SendRequest { package, reason, reply: vec![] });
                }
            }
            Effect::ToastShow(t) => self.toast_show(t),
            Effect::ToastHide(h) => {
                if let Some(cb) = h.custom_callback {
                    let b = self.lock().toast_callbacks.get(&cb.0).cloned();
                    if let Some(b) = b {
                        use rbifaces::r#gen::android::app::i_transient_notification::{ITransientNotification, TransientNotificationProxy};
                        let _ = TransientNotificationProxy::new(b).hide();
                    }
                } else if let Some(s) = self.shell_sink() {
                    s.toast_hide(&h.package, h.token.0);
                }
            }
            Effect::AddToastWindowToken { window_token, display_id } => {
                let b = {
                    let mut g = self.lock();
                    g.window_tokens.entry(window_token).or_insert_with(new_window_token).clone()
                };
                self.env.toast_windows.add_toast_window_token(&b, display_id);
            }
            Effect::RemoveToastWindowToken { window_token, display_id } => {
                let b = self.lock().window_tokens.remove(&window_token);
                if let Some(b) = b {
                    self.env.toast_windows.remove_toast_window_token(&b, display_id);
                }
            }
            Effect::DeveloperWarning { uid, text } => {
                if let Some(s) = self.shell_sink() {
                    s.developer_warning(uid, &text);
                }
            }
            Effect::PolicyDirty => {
                self.save_policy();
            }
            Effect::Broadcast(b) => self.env.broadcasts.send_broadcast(&b),
            Effect::BindListener { component, user_id } => self.env.listener_binder.bind_listener(&component, user_id),
            Effect::UnbindListener { component, user_id } => self.env.listener_binder.unbind_listener(&component, user_id),
            Effect::SetNotificationPermission { package, user_id, granted, user_set } => {
                self.env.permissions.set_post_notifications_permission(&package, user_id, granted, user_set);
                self.with_core(|svc, _, host| svc.on_notification_permission_changed(host, &package, user_id));
            }
            Effect::SetPostPromotedNotificationsPermission { package, user_id, granted } => {
                self.env.permissions.set_post_promoted_notifications_permission(&package, user_id, granted)
            }
            Effect::WriteSetting { key, value } => self.env.settings.write_setting(&key, &value),
            Effect::CrashApp { uid, pid, package, message, foreground_service } => {
                self.env.crasher.crash_app(uid, pid, &package, &message, foreground_service)
            }
        }
    }

    fn toast_show(&self, t: rbnotify::ToastShow) {
        match &t.content {
            ToastContent::Text { callback, .. } => {
                if let Some(cb) = callback {
                    let mut g = self.lock();
                    if let Some(b) = g.toast_callbacks.get(&cb.0).cloned() {
                        g.text_toast_callbacks.insert(t.token.0, b);
                    }
                }
                if let Some(s) = self.shell_sink() {
                    s.toast_show(&t);
                }
            }
            ToastContent::Custom { callback } => {
                let (cb, window) = {
                    let g = self.lock();
                    (g.toast_callbacks.get(&callback.0).cloned(), g.window_tokens.get(&t.window_token).cloned())
                };
                let Some(cb) = cb else { return };
                let window = window.unwrap_or_else(new_window_token);
                use rbifaces::r#gen::android::app::i_transient_notification::{ITransientNotification, TransientNotificationProxy};
                if TransientNotificationProxy::new(cb).show(&window).is_err() {
                    self.with_core(|svc, _, host| svc.on_toast_callback_dead(host, t.token));
                }
            }
        }
    }

    fn deliver_listener_event(&self, listener: ListenerId, event: ListenerEvent) {
        let kind = {
            let g = self.lock();
            g.listeners.iter().find(|e| e.id == listener).map(|e| match &e.kind {
                ListenerKind::Binder(b) => Some(b.clone()),
                ListenerKind::Shell => None,
            })
        };
        let Some(kind) = kind else { return };
        match kind {
            None => self.deliver_to_shell(event),
            Some(b) => self.deliver_to_binder(listener, &b, event),
        }
    }

    fn deliver_to_shell(&self, event: ListenerEvent) {
        let Some(s) = self.shell_sink() else { return };
        match event {
            ListenerEvent::Connected { ranking } => s.connected(&ranking),
            ListenerEvent::Disconnected => {}
            ListenerEvent::Posted { notification, ranking } => s.posted(&notification, &ranking),
            ListenerEvent::Removed { notification, ranking, reason } => s.removed(&notification, &ranking, reason),
            ListenerEvent::RankingUpdate { ranking } => s.ranking_update(&ranking),
            ListenerEvent::HintsChanged { hints } => s.hints_changed(hints),
            ListenerEvent::InterruptionFilterChanged { filter } => s.interruption_filter_changed(filter),
            ListenerEvent::StatusBarIconsBehaviorChanged { hide_silent_status_icons } => {
                s.status_bar_icons_behavior_changed(hide_silent_status_icons)
            }
            ListenerEvent::ChannelModification { package, user_id, channel, modification_type } => {
                s.channel_modification(&package, user_id, &channel, modification_type)
            }
            ListenerEvent::ChannelGroupModification { package, user_id, group, modification_type } => {
                s.channel_group_modification(&package, user_id, &group, modification_type)
            }
        }
    }

    fn deliver_to_binder(&self, id: ListenerId, b: &SpIBinder, event: ListenerEvent) {
        let proxy = ListenerProxy::new(b.clone());
        let token = self.next_dispatch_token();
        let trim = self.lock().svc.listener_info(id).map(|l| l.trim).unwrap_or(0);
        let res = match event {
            ListenerEvent::Connected { ranking } => {
                proxy.on_listener_connected(&crate::conv::ranking_update_to_wire(&ranking), &self.completion, token)
            }
            ListenerEvent::Disconnected => Ok(()),
            ListenerEvent::Posted { notification, ranking } => {
                let sbn = Shared::sbn_of(&self.lock().handles, &notification, trim);
                proxy.on_notification_posted_full(&sbn, &crate::conv::ranking_update_to_wire(&ranking), token)
            }
            ListenerEvent::Removed { notification, ranking, reason } => {
                let sbn = Shared::sbn_of(&self.lock().handles, &notification, 1);
                proxy.on_notification_removed_full(
                    &sbn,
                    &crate::conv::ranking_update_to_wire(&ranking),
                    &rbabi_notif::zen::NotificationStats::default(),
                    reason,
                    token,
                )
            }
            ListenerEvent::RankingUpdate { ranking } => {
                proxy.on_notification_ranking_update(&crate::conv::ranking_update_to_wire(&ranking), token)
            }
            ListenerEvent::HintsChanged { hints } => proxy.on_listener_hints_changed(hints, token),
            ListenerEvent::InterruptionFilterChanged { filter } => proxy.on_interruption_filter_changed(filter, token),
            ListenerEvent::StatusBarIconsBehaviorChanged { hide_silent_status_icons } => {
                proxy.on_status_bar_icons_behavior_changed(hide_silent_status_icons, token)
            }
            ListenerEvent::ChannelModification { package, user_id, channel, modification_type } => proxy
                .on_notification_channel_modification(
                    &package,
                    user_id,
                    &crate::conv::channel_to_wire(&channel),
                    modification_type,
                    token,
                ),
            ListenerEvent::ChannelGroupModification { package, user_id, group, modification_type } => proxy
                .on_notification_channel_group_modification(
                    &package,
                    user_id,
                    &crate::conv::group_to_wire(&group),
                    modification_type,
                    token,
                ),
        };
        if let Err(st) = res {
            if st == rbbinder::status::DEAD_OBJECT {
                self.listener_died(id);
            }
        }
    }
}

/// A fresh local binder to hand out as a toast window token.
fn new_window_token() -> SpIBinder {
    fn noop(_: u32, _: &mut rbbinder::Parcel, _: &mut rbbinder::Parcel, _: u32) -> i32 {
        0
    }
    SpIBinder::new_local(rbbinder::FnService { descriptor: "android.os.Binder".to_string(), f: noop })
}

#[allow(dead_code)]
fn _key(b: &SpIBinder) -> u64 {
    binder_key(b)
}
