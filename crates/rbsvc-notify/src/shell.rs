//! `com.rubisco.INotificationShell`: the shell-facing binder service (hand written, descriptor and codes below), and
//! the callback interface `com.rubisco.INotificationShellCallback` it calls on the shell. A client holding
//! `STATUS_BAR_SERVICE` (or the system) registers a callback and is the one privileged listener of the core.
//! Notifications travel as parcels: a fixed header (identity, flags, importance, group, sort key, ...) followed by the
//! real `android.app.Notification` (`Notification.writeToParcel`) so the shell can render RemoteViews, bitmaps and
//! actions with `rbabi-notif`. See `docs/svc/notify.md` for the full tables.
//!
//! `INotificationShell` (`FIRST_CALL_TRANSACTION + n`; all calls require system or `STATUS_BAR_SERVICE`):
//! 1 `registerCallback(IBinder cb)` 2 `unregisterCallback(IBinder cb)` 3 `getActiveNotifications() -> ShellNotification[]`
//! 4 `getNotification(String key) -> Notification (typed, null if gone)` 5 `notificationClicked(String key)`
//! 6 `notificationCleared(String key)` 7 `clearAll(int userId)` 8 `sendAction(String key, int actionIndex)`
//! 9 `sendReply(String key, int actionIndex, String resultKey, String text)` 10 `snooze(String key, long durationMs)`
//! 11 `toastShown(long token)` 12 `toastHidden(long token)` 13 `getRanking() -> ShellRanking`.
//!
//! `INotificationShellCallback` (oneway): 1 `onConnected(ShellRanking)` 2 `onPosted(ShellNotification, ShellRanking)`
//! 3 `onRemoved(ShellNotification, ShellRanking, int reason)` 4 `onRankingUpdate(ShellRanking)` 5 `onAlert(...)`
//! 6 `onClearAlert(String key)` 7 `onToastShow(...)` 8 `onToastHide(String pkg, long token)`
//! 9 `onDeveloperWarning(int uid, String text)` 10 `onHintsChanged(int)` 11 `onInterruptionFilterChanged(int)`.

use std::sync::{Arc, Mutex};

use rbabi_intent::PendingIntent;
use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, SpIBinder, Status, StatusT};
use rbnotify::consts::*;
use rbnotify::{Alert, Caller, ListenerId, ShellNotification, ToastShow};

use crate::env::{SendReason, SendRequest};
use crate::handles::Handles;
use crate::manager::ex;
use crate::shell_api::ShellSink;
use crate::state::Shared;

pub const SHELL_DESCRIPTOR: &str = "com.rubisco.INotificationShell";
pub const SHELL_CALLBACK_DESCRIPTOR: &str = "com.rubisco.INotificationShellCallback";

pub mod codes {
    pub const REGISTER_CALLBACK: u32 = 1;
    pub const UNREGISTER_CALLBACK: u32 = 2;
    pub const GET_ACTIVE_NOTIFICATIONS: u32 = 3;
    pub const GET_NOTIFICATION: u32 = 4;
    pub const NOTIFICATION_CLICKED: u32 = 5;
    pub const NOTIFICATION_CLEARED: u32 = 6;
    pub const CLEAR_ALL: u32 = 7;
    pub const SEND_ACTION: u32 = 8;
    pub const SEND_REPLY: u32 = 9;
    pub const SNOOZE: u32 = 10;
    pub const TOAST_SHOWN: u32 = 11;
    pub const TOAST_HIDDEN: u32 = 12;
    pub const GET_RANKING: u32 = 13;
}
pub mod cb {
    pub const ON_CONNECTED: u32 = 1;
    pub const ON_POSTED: u32 = 2;
    pub const ON_REMOVED: u32 = 3;
    pub const ON_RANKING_UPDATE: u32 = 4;
    pub const ON_ALERT: u32 = 5;
    pub const ON_CLEAR_ALERT: u32 = 6;
    pub const ON_TOAST_SHOW: u32 = 7;
    pub const ON_TOAST_HIDE: u32 = 8;
    pub const ON_DEVELOPER_WARNING: u32 = 9;
    pub const ON_HINTS_CHANGED: u32 = 10;
    pub const ON_INTERRUPTION_FILTER_CHANGED: u32 = 11;
}

/// `ShellNotification` parcel version.
pub const SHELL_PARCEL_VERSION: i32 = 1;

/// Writes the shell form of a notification: header fields then the typed `Notification`.
pub fn write_shell_notification(p: &mut Parcel, n: &ShellNotification, handles: &Handles) -> Result<(), rbabi_notif::AbiError> {
    p.write_i32(SHELL_PARCEL_VERSION);
    p.write_string16(Some(&n.key));
    p.write_string16(Some(&n.package));
    p.write_string16(Some(&n.op_package));
    p.write_i32(n.uid);
    p.write_i32(n.initial_pid);
    p.write_i32(n.user_id);
    p.write_i32(n.id);
    p.write_string16(n.tag.as_deref());
    p.write_i64(n.post_time_ms);
    p.write_string16(Some(&n.channel_id));
    p.write_string16(Some(&n.channel_name));
    p.write_i32(n.importance);
    p.write_i32(n.channel_importance);
    p.write_string16(n.channel_group.as_deref());
    p.write_string16(Some(&n.group_key));
    p.write_string16(n.override_group_key.as_deref());
    p.write_bool(n.is_group_summary);
    p.write_bool(n.is_autogroup_summary);
    p.write_string16(n.sort_key.as_deref());
    p.write_i64(n.when_ms);
    p.write_i32(n.flags);
    p.write_bool(n.clearable);
    p.write_bool(n.ongoing);
    p.write_bool(n.is_foreground_service);
    p.write_i32(n.foreground_service_type);
    p.write_i32(n.color);
    p.write_string16(n.category.as_deref());
    p.write_i32(n.visibility);
    let notif = Shared::notification_of(handles, n);
    p.write_i32(1);
    notif.write(p)
}

/// The decoded form of what [`write_shell_notification`] writes (the shell side of the protocol).
#[derive(Debug, Clone, PartialEq)]
pub struct ShellNotificationParcel {
    pub key: String,
    pub package: String,
    pub op_package: String,
    pub uid: i32,
    pub initial_pid: i32,
    pub user_id: i32,
    pub id: i32,
    pub tag: Option<String>,
    pub post_time_ms: i64,
    pub channel_id: String,
    pub channel_name: String,
    pub importance: i32,
    pub channel_importance: i32,
    pub channel_group: Option<String>,
    pub group_key: String,
    pub override_group_key: Option<String>,
    pub is_group_summary: bool,
    pub is_autogroup_summary: bool,
    pub sort_key: Option<String>,
    pub when_ms: i64,
    pub flags: i32,
    pub clearable: bool,
    pub ongoing: bool,
    pub is_foreground_service: bool,
    pub foreground_service_type: i32,
    pub color: i32,
    pub category: Option<String>,
    pub visibility: i32,
    pub notification: rbabi_notif::notification::Notification,
}

impl ShellNotificationParcel {
    pub fn read(p: &mut Parcel) -> Result<ShellNotificationParcel, rbabi_notif::AbiError> {
        let v = p.read_i32()?;
        if v != SHELL_PARCEL_VERSION {
            return Err(rbabi_notif::AbiError::bad(format!("ShellNotification version {v}")));
        }
        let s = |p: &mut Parcel| -> Result<String, rbabi_notif::AbiError> { Ok(p.read_string16()?.unwrap_or_default()) };
        let key = s(p)?;
        let package = s(p)?;
        let op_package = s(p)?;
        let (uid, initial_pid, user_id, id) = (p.read_i32()?, p.read_i32()?, p.read_i32()?, p.read_i32()?);
        let tag = p.read_string16()?;
        let post_time_ms = p.read_i64()?;
        let (channel_id, channel_name) = (s(p)?, s(p)?);
        let (importance, channel_importance) = (p.read_i32()?, p.read_i32()?);
        let channel_group = p.read_string16()?;
        let group_key = s(p)?;
        let override_group_key = p.read_string16()?;
        let (is_group_summary, is_autogroup_summary) = (p.read_i32()? != 0, p.read_i32()? != 0);
        let sort_key = p.read_string16()?;
        let when_ms = p.read_i64()?;
        let flags = p.read_i32()?;
        let (clearable, ongoing, is_foreground_service) = (p.read_i32()? != 0, p.read_i32()? != 0, p.read_i32()? != 0);
        let foreground_service_type = p.read_i32()?;
        let color = p.read_i32()?;
        let category = p.read_string16()?;
        let visibility = p.read_i32()?;
        if p.read_i32()? == 0 {
            return Err(rbabi_notif::AbiError::bad("ShellNotification without a Notification"));
        }
        let notification = rbabi_notif::notification::Notification::read(p)?;
        Ok(ShellNotificationParcel {
            key, package, op_package, uid, initial_pid, user_id, id, tag, post_time_ms, channel_id, channel_name, importance,
            channel_importance, channel_group, group_key, override_group_key, is_group_summary, is_autogroup_summary, sort_key,
            when_ms, flags, clearable, ongoing, is_foreground_service, foreground_service_type, color, category, visibility,
            notification,
        })
    }
}

/// `ShellRanking`: `int N` then per ranking (key, rank, importance, matchesInterruptionFilter, visibilityOverride,
/// suppressedVisualEffects, overrideGroupKey, canBubble, isConversation, isAmbient, lastAudiblyAlertedMs, isNoisy).
pub fn write_shell_ranking(p: &mut Parcel, r: &rbnotify::RankingUpdate) {
    p.write_i32(r.rankings.len() as i32);
    for x in &r.rankings {
        p.write_string16(Some(&x.key));
        p.write_i32(x.rank);
        p.write_i32(x.importance);
        p.write_bool(x.matches_interruption_filter);
        p.write_i32(x.visibility_override);
        p.write_i32(x.suppressed_visual_effects);
        p.write_string16(x.override_group_key.as_deref());
        p.write_bool(x.can_bubble);
        p.write_bool(x.is_conversation);
        p.write_bool(x.is_ambient());
        p.write_i64(x.last_audibly_alerted_ms);
        p.write_bool(x.is_noisy);
    }
}

/// Forwards core events to the registered shell callbacks over binder (oneway).
pub struct ShellForwarder {
    shared: std::sync::Weak<Shared>,
    callbacks: Mutex<Vec<SpIBinder>>,
}

impl ShellForwarder {
    fn each(&self, code: u32, fill: impl Fn(&mut Parcel, &Shared) -> Result<(), rbabi_notif::AbiError>) {
        let Some(sh) = self.shared.upgrade() else { return };
        let cbs: Vec<SpIBinder> = self.callbacks.lock().unwrap().clone();
        let mut dead = vec![];
        for c in cbs {
            let mut d = Parcel::new();
            d.write_interface_token(SHELL_CALLBACK_DESCRIPTOR);
            if fill(&mut d, &sh).is_err() {
                continue;
            }
            if matches!(c.transact(code, &d, FLAG_ONEWAY), Err(DEAD_OBJECT)) {
                dead.push(c);
            }
        }
        if !dead.is_empty() {
            self.callbacks.lock().unwrap().retain(|c| !dead.iter().any(|d| d.ptr_eq(c)));
        }
    }
}

impl ShellSink for ShellForwarder {
    fn connected(&self, r: &rbnotify::RankingUpdate) {
        self.each(cb::ON_CONNECTED, |d, _| {
            write_shell_ranking(d, r);
            Ok(())
        });
    }
    fn posted(&self, n: &Arc<ShellNotification>, r: &rbnotify::RankingUpdate) {
        self.each(cb::ON_POSTED, |d, sh| {
            write_shell_notification(d, n, &sh.lock().handles)?;
            write_shell_ranking(d, r);
            Ok(())
        });
    }
    fn removed(&self, n: &Arc<ShellNotification>, r: &rbnotify::RankingUpdate, reason: i32) {
        self.each(cb::ON_REMOVED, |d, sh| {
            write_shell_notification(d, n, &sh.lock().handles)?;
            write_shell_ranking(d, r);
            d.write_i32(reason);
            Ok(())
        });
    }
    fn ranking_update(&self, r: &rbnotify::RankingUpdate) {
        self.each(cb::ON_RANKING_UPDATE, |d, _| {
            write_shell_ranking(d, r);
            Ok(())
        });
    }
    fn hints_changed(&self, h: i32) {
        self.each(cb::ON_HINTS_CHANGED, |d, _| {
            d.write_i32(h);
            Ok(())
        });
    }
    fn interruption_filter_changed(&self, f: i32) {
        self.each(cb::ON_INTERRUPTION_FILTER_CHANGED, |d, _| {
            d.write_i32(f);
            Ok(())
        });
    }
    fn alert(&self, a: &Alert) {
        self.each(cb::ON_ALERT, |d, _| {
            d.write_string16(Some(&a.key));
            d.write_string16(Some(&a.package));
            d.write_i32(a.user_id);
            d.write_string16(a.sound.as_deref());
            d.write_i32(a.audio_usage);
            // vibrate: 0 none, 1 default effect, 2 pattern
            match &a.vibrate {
                None => d.write_i32(0),
                Some(None) => d.write_i32(1),
                Some(Some(p)) => {
                    d.write_i32(2);
                    d.write_i64_array(Some(p));
                }
            }
            d.write_bool(a.insistent);
            match &a.light {
                None => d.write_i32(0),
                Some(l) => {
                    d.write_i32(1);
                    d.write_i32(l.argb);
                    d.write_i32(l.on_ms);
                    d.write_i32(l.off_ms);
                }
            }
            d.write_bool(a.in_call);
            Ok(())
        });
    }
    fn clear_alert(&self, key: &str) {
        self.each(cb::ON_CLEAR_ALERT, |d, _| {
            d.write_string16(Some(key));
            Ok(())
        });
    }
    fn toast_show(&self, t: &ToastShow) {
        self.each(cb::ON_TOAST_SHOW, |d, _| {
            d.write_i32(t.uid);
            d.write_string16(Some(&t.package));
            d.write_i64(t.token.0 as i64);
            d.write_i32(t.display_id);
            d.write_i32(t.duration);
            d.write_bool(t.is_system_toast);
            if let rbnotify::ToastContent::Text { text, .. } = &t.content {
                d.write_string16(Some(text));
            } else {
                d.write_string16(None);
            }
            Ok(())
        });
    }
    fn toast_hide(&self, package: &str, token: u64) {
        self.each(cb::ON_TOAST_HIDE, |d, _| {
            d.write_string16(Some(package));
            d.write_i64(token as i64);
            Ok(())
        });
    }
    fn developer_warning(&self, uid: i32, text: &str) {
        self.each(cb::ON_DEVELOPER_WARNING, |d, _| {
            d.write_i32(uid);
            d.write_string16(Some(text));
            Ok(())
        });
    }
}

/// The `com.rubisco.INotificationShell` service object.
pub struct ShellService {
    shared: Arc<Shared>,
    fwd: Arc<ShellForwarder>,
}

impl ShellService {
    pub(crate) fn new(shared: Arc<Shared>) -> ShellService {
        let fwd = Arc::new(ShellForwarder { shared: Arc::downgrade(&shared), callbacks: Mutex::new(vec![]) });
        ShellService { shared, fwd }
    }
    pub fn into_binder(self) -> SpIBinder {
        SpIBinder::new_local(self)
    }

    fn check(&self, caller: Caller, what: &str) -> Result<(), Status> {
        let ok = caller.is_system_or_phone() || self.shared.env.permissions.has_permission(PERM_STATUS_BAR_SERVICE, caller.uid);
        if ok { Ok(()) } else { Err(Status::security(format!("{what}: uid {} does not have {PERM_STATUS_BAR_SERVICE}.", caller.uid))) }
    }

    fn notif(&self, key: &str) -> Option<Arc<ShellNotification>> {
        self.shared.query(|svc, _, _| svc.get_notification(key))
    }

    fn send_pi(&self, pi: Option<rbnotify::PendingIntentRef>, package: &str, reason: SendReason, reply: Vec<(String, String)>) -> Result<(), Status> {
        let Some(r) = pi else { return Ok(()) };
        let p: Option<PendingIntent> = self.shared.lock().handles.send_pending_intent(r);
        let Some(p) = p else { return Ok(()) };
        self.shared
            .env
            .intents
            .send(&p, &SendRequest { package: package.to_string(), reason, reply })
            .map_err(|e| Status::illegal_state(format!("PendingIntent canceled: {e}")))
    }

    fn call(&self, code: u32, d: &mut Parcel, reply: &mut Parcel) -> Result<(), Status> {
        let caller = self.shared.caller();
        let bad = |_| Status::Exception { code: EX_BAD_PARCELABLE, message: "short parcel".into() };
        match code {
            codes::REGISTER_CALLBACK => {
                self.check(caller, "registerCallback")?;
                let b = d.read_strong_binder().map_err(bad)?.ok_or_else(|| Status::null_pointer("callback"))?;
                {
                    let mut cbs = self.fwd.callbacks.lock().unwrap();
                    if !cbs.iter().any(|c| c.ptr_eq(&b)) {
                        cbs.push(b);
                    }
                }
                // the shell is the privileged listener of the core (component "com.rubisco.shell/.Notifications")
                self.shared.install_shell_sink(self.fwd.clone() as Arc<dyn ShellSink>);
                self.shared.register_shell(caller)?;
            }
            codes::UNREGISTER_CALLBACK => {
                self.check(caller, "unregisterCallback")?;
                let b = d.read_strong_binder().map_err(bad)?.ok_or_else(|| Status::null_pointer("callback"))?;
                self.fwd.callbacks.lock().unwrap().retain(|c| !c.ptr_eq(&b));
            }
            codes::GET_ACTIVE_NOTIFICATIONS => {
                self.check(caller, "getActiveNotifications")?;
                let list = self.shared.query(|svc, _, _| svc.active_notifications());
                let g = self.shared.lock();
                let mut p = Parcel::new();
                p.write_i32(list.len() as i32);
                for n in &list {
                    write_shell_notification(&mut p, n, &g.handles).map_err(|e| Status::illegal_state(e.message))?;
                }
                drop(g);
                reply.write_no_exception();
                let len = p.data_size();
                reply.append_from(&p, 0, len).map_err(|_| Status::illegal_state("append"))?;
            }
            codes::GET_NOTIFICATION => {
                self.check(caller, "getNotification")?;
                let key = d.read_str16().map_err(bad)?;
                let n = self.notif(&key);
                reply.write_no_exception();
                match n {
                    None => reply.write_i32(0),
                    Some(n) => {
                        let notif = Shared::notification_of(&self.shared.lock().handles, &n);
                        reply.write_i32(1);
                        notif.write(reply).map_err(|e| Status::illegal_state(e.message))?;
                    }
                }
            }
            codes::NOTIFICATION_CLICKED => {
                self.check(caller, "notificationClicked")?;
                let key = d.read_str16().map_err(bad)?;
                if let Some(n) = self.notif(&key) {
                    let ci = n.data.content_intent;
                    self.send_pi(ci, &n.package, SendReason::ContentClick, vec![])?;
                }
                ex(self.shared.with_core(|svc, _, host| svc.notification_clicked(host, caller, &key)))?;
                reply.write_no_exception();
            }
            codes::NOTIFICATION_CLEARED => {
                self.check(caller, "notificationCleared")?;
                let key = d.read_str16().map_err(bad)?;
                ex(self.shared.with_core(|svc, _, host| svc.notification_cleared(host, caller, &key, false)))?;
                reply.write_no_exception();
            }
            codes::CLEAR_ALL => {
                self.check(caller, "clearAll")?;
                let user = d.read_i32().map_err(bad)?;
                ex(self.shared.with_core(|svc, _, host| svc.clear_all(host, caller, user)))?;
                reply.write_no_exception();
            }
            codes::SEND_ACTION | codes::SEND_REPLY => {
                self.check(caller, "sendAction")?;
                let key = d.read_str16().map_err(bad)?;
                let idx = d.read_i32().map_err(bad)?;
                let (result_key, text) = if code == codes::SEND_REPLY {
                    (d.read_str16().map_err(bad)?, d.read_str16().map_err(bad)?)
                } else {
                    (String::new(), String::new())
                };
                let n = self.notif(&key).ok_or_else(|| Status::illegal_argument(format!("no such notification {key}")))?;
                let a = n
                    .data
                    .actions
                    .get(idx.max(0) as usize)
                    .ok_or_else(|| Status::illegal_argument(format!("no action {idx} in {key}")))?
                    .clone();
                if code == codes::SEND_REPLY {
                    if !a.remote_inputs.iter().any(|r| r.result_key == result_key) {
                        return Err(Status::illegal_argument(format!("action {idx} has no remote input {result_key}")));
                    }
                    self.send_pi(a.intent, &n.package, SendReason::InlineReply, vec![(result_key, text)])?;
                } else {
                    self.send_pi(a.intent, &n.package, SendReason::ActionClick, vec![])?;
                }
                reply.write_no_exception();
            }
            codes::SNOOZE => {
                self.check(caller, "snooze")?;
                let key = d.read_str16().map_err(bad)?;
                let ms = d.read_i64().map_err(bad)?;
                let id: ListenerId = self.shared.shell_listener_id();
                ex(self.shared.with_core(|svc, _, host| svc.snooze_notification_until_from_listener(host, id, &key, ms)))?;
                reply.write_no_exception();
            }
            codes::TOAST_SHOWN | codes::TOAST_HIDDEN => {
                self.check(caller, "toast callback")?;
                let tok = d.read_i64().map_err(bad)? as u64;
                self.shared.text_toast_callback(tok, code == codes::TOAST_SHOWN);
                reply.write_no_exception();
            }
            codes::GET_RANKING => {
                self.check(caller, "getRanking")?;
                let id = self.shared.shell_listener_id();
                let r = ex(self.shared.query(|svc, _, _| svc.ranking_for(id)))?;
                reply.write_no_exception();
                write_shell_ranking(reply, &r);
            }
            _ => return Err(Status::Transport(UNKNOWN_TRANSACTION)),
        }
        Ok(())
    }
}

impl Remotable for ShellService {
    fn descriptor(&self) -> String {
        SHELL_DESCRIPTOR.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !(codes::REGISTER_CALLBACK..=codes::GET_RANKING).contains(&code) {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(SHELL_DESCRIPTOR) {
            Status::security("Binder invocation to an incorrect interface").write_header(reply);
            return OK;
        }
        match self.call(code, data, reply) {
            Ok(()) => {
                if reply.data_size() == 0 {
                    reply.write_no_exception();
                }
                OK
            }
            Err(Status::Transport(st)) => st,
            Err(e) => {
                // discard a half written success reply
                *reply = Parcel::new();
                e.write_header(reply);
                OK
            }
        }
    }
}
