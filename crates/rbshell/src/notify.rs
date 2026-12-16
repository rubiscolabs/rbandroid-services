//! Notifications: the notification service's `ShellSink` over the shell's `org.freedesktop.Notifications` server.
//!
//! This is `rbandroid-notifyd`'s job (rbandroid/bin/rbandroid-notifyd), in-process:
//!
//! | core (`ShellSink`) | D-Bus |
//! |---|---|
//! | `posted(n)` | `Notify(app, replaces_id, "", summary, body, actions, hints, -1)`; hints `desktop-entry`=`<prefix><pkg>`, `resident`, `urgency`, `category`, and **`x-rubisco-android`** = the JSON below. A repeat of a key `replaces_id` the id the shell gave |
//! | `removed(n, reason)` | `CloseNotification(id)` |
//! | `toast_show` (text toast) | `Notify` with `transient`, `urgency`=1, `expire_timeout` 2000 / 3500; then `toastShown(token)` back into the core |
//! | `toast_hide` | `CloseNotification` + `toastHidden(token)` |
//! | connect / shell restart | `com.rubisco.Shell.Notifications.SetAndroidBridge(true)` and every live notification posted again |
//!
//! and back, as signals of the shell's server:
//!
//! | signal | into `com.rubisco.INotificationShell` |
//! |---|---|
//! | `ActionInvoked(id, "default")` | `notificationClicked(key)` |
//! | `ActionInvoked(id, "a<N>")` | `sendAction(key, N)` |
//! | `Replied(id, "r<N>", text)` (`com.rubisco.Shell.Notifications`) | `sendReply(key, N, <the action's remote input result key>, text)` |
//! | `NotificationClosed(id, 2)` (dismissed by the user) | `notificationCleared(key)` |
//! | `Seek(id, ms)` | not supported (no media session in the core): logged |
//!
//! All D-Bus traffic runs on one worker thread, so a slow shell never blocks a binder thread and the order of
//! posts / updates / removals of a key is kept.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rbabi_notif::icon::{Blob, IconData};
use rbnotify::consts::FLAG_AUTO_CANCEL;
use rbnotify::{Alert, IconRef, RankingUpdate, ShellNotification, StyleKind, ToastContent, ToastShow};
use rbnotify::CallType;
use rbsvc_notify::ShellSink;

use crate::config::ShellConfig;
use crate::core::NotifyShellClient;
use crate::dbus::{Bus, MatchRule, Message, Type, Value, WeakBus};
use crate::labels::AppLabels;
use crate::proto::*;
use crate::util::*;

enum Op {
    Post(Arc<ShellNotification>),
    Remove(String),
    ToastShow { token: u64, app: String, text: String, duration: i32 },
    ToastHide(u64),
    Resync,
    Stop,
}

#[derive(Default)]
struct State {
    /// notification key -> the shell's id
    ids: HashMap<String, u32>,
    keys: HashMap<u32, String>,
    /// every live notification, as last posted (what a restarted shell is sent again)
    live: HashMap<String, Arc<ShellNotification>>,
    ever: HashSet<String>,
    toast_ids: HashMap<u32, u64>,
    toasts: HashMap<u64, u32>,
    icons: HashMap<u64, Option<String>>,
    warned: bool,
}

pub struct NotifyBridge {
    cfg: Arc<ShellConfig>,
    bus: WeakBus,
    labels: Arc<dyn AppLabels>,
    core: Mutex<Option<NotifyShellClient>>,
    st: Mutex<State>,
    tx: Mutex<Sender<Op>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl NotifyBridge {
    /// Builds the bridge, starts its worker and subscribes to the shell's signals.
    pub fn start(cfg: Arc<ShellConfig>, bus: &Bus, labels: Arc<dyn AppLabels>) -> Arc<NotifyBridge> {
        let (tx, rx) = channel();
        let me = Arc::new(NotifyBridge { cfg, bus: bus.downgrade(), labels, core: Mutex::new(None), st: Mutex::new(State::default()), tx: Mutex::new(tx) });
        {
            let w = Arc::downgrade(&me);
            std::thread::Builder::new().name("rbshell-notify".into()).spawn(move || worker(w, rx)).expect("notify worker");
        }
        let sig = |member: &str, iface: &str| MatchRule::signal(iface, member).path(FDO_NOTIFICATIONS_PATH);
        {
            let m = Arc::downgrade(&me);
            bus.subscribe(sig("ActionInvoked", FDO_NOTIFICATIONS_IFACE), move |msg| {
                if let Some(m) = m.upgrade() {
                    m.on_action_invoked(msg);
                }
            });
            let m = Arc::downgrade(&me);
            bus.subscribe(sig("NotificationClosed", FDO_NOTIFICATIONS_IFACE), move |msg| {
                if let Some(m) = m.upgrade() {
                    m.on_closed(msg);
                }
            });
            let m = Arc::downgrade(&me);
            bus.subscribe(sig("Replied", SHELL_NOTIFICATIONS_IFACE), move |msg| {
                if let Some(m) = m.upgrade() {
                    m.on_replied(msg);
                }
            });
            let m = Arc::downgrade(&me);
            bus.subscribe(sig("Seek", SHELL_NOTIFICATIONS_IFACE), move |msg| {
                if let Some(m) = m.upgrade() {
                    if m.trusted(msg) {
                        eprintln!("rbshell: notification Seek({:?}) is not supported (no media session in the core)", msg.body);
                    }
                }
            });
            // the shell's server (re)appeared: it knows nothing of ours
            let m = Arc::downgrade(&me);
            bus.watch_name(&me.cfg.notifications_name, move |owner| {
                if let (Some(m), Some(_)) = (m.upgrade(), owner) {
                    m.send(Op::Resync);
                }
            });
            let m = Arc::downgrade(&me);
            bus.on_connect(move || {
                if let Some(m) = m.upgrade() {
                    m.send(Op::Resync);
                }
            });
        }
        me
    }

    pub fn set_core(&self, c: NotifyShellClient) {
        *lock(&self.core) = Some(c);
    }

    pub fn stop(&self) {
        self.send(Op::Stop);
    }

    fn send(&self, op: Op) {
        let _ = lock(&self.tx).send(op);
    }

    fn core(&self) -> Option<NotifyShellClient> {
        lock(&self.core).clone()
    }

    fn trusted(&self, m: &Message) -> bool {
        if !self.cfg.verify_sender {
            return true;
        }
        match (&m.sender, self.bus.upgrade().and_then(|b| b.owner_of(&self.cfg.notifications_name))) {
            (Some(s), Some(o)) => *s == o,
            _ => false,
        }
    }

    /// Ids of the shell's notifications that are ours (test hook).
    pub fn shell_id_of(&self, key: &str) -> Option<u32> {
        lock(&self.st).ids.get(key).copied()
    }

    // ---- shell -> core -----------------------------------------------------------------------------

    fn key_of(&self, id: u32) -> Option<String> {
        lock(&self.st).keys.get(&id).cloned()
    }

    fn on_action_invoked(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let (Some(id), Some(action)) = (m.body.first().and_then(Value::as_u32), m.body.get(1).and_then(Value::as_str)) else { return };
        let Some(key) = self.key_of(id) else { return };
        let Some(core) = self.core() else { return };
        let r = match parse_action(action) {
            Some((ActionKind::Click, _)) => core.clicked(&key),
            Some((ActionKind::Action, n)) => core.send_action(&key, n),
            // a reply arrives with its text as `Replied`
            Some((ActionKind::Reply, _)) | None => return,
        };
        if let Err(e) = r {
            eprintln!("rbshell: notification action {action} of {key}: {e}");
        }
    }

    fn on_replied(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let (Some(id), Some(action), Some(text)) = (m.body.first().and_then(Value::as_u32), m.body.get(1).and_then(Value::as_str), m.body.get(2).and_then(Value::as_str)) else { return };
        let Some(key) = self.key_of(id) else { return };
        let Some((ActionKind::Reply, n)) = parse_action(action) else { return };
        let result_key = {
            let st = lock(&self.st);
            st.live.get(&key).and_then(|n_| reply_input_key(n_, n))
        };
        let (Some(core), Some(rk)) = (self.core(), result_key) else {
            eprintln!("rbshell: reply for {key} action {n}: no such remote input");
            return;
        };
        if let Err(e) = core.send_reply(&key, n, &rk, text) {
            eprintln!("rbshell: reply to {key}: {e}");
        }
    }

    fn on_closed(&self, m: &Message) {
        if !self.trusted(m) {
            return;
        }
        let (Some(id), Some(reason)) = (m.body.first().and_then(Value::as_u32), m.body.get(1).and_then(Value::as_u32)) else { return };
        // a toast of ours
        let toast = {
            let mut st = lock(&self.st);
            let t = st.toast_ids.remove(&id);
            if let Some(t) = t {
                st.toasts.remove(&t);
            }
            t
        };
        if let Some(token) = toast {
            if let Some(c) = self.core() {
                let _ = c.toast(token, false);
            }
            return;
        }
        let key = {
            let mut st = lock(&self.st);
            let Some(key) = st.keys.get(&id).cloned() else { return };
            if reason == CLOSED_BY_CALL {
                return; // we closed it ourselves (the core removed it)
            }
            st.keys.remove(&id);
            st.ids.remove(&key);
            if reason == CLOSED_DISMISSED {
                // gone for the user: a restarted shell must not get it back, whatever the core does with the clear
                st.live.remove(&key);
            }
            key
        };
        if reason == CLOSED_DISMISSED {
            if let Some(core) = self.core() {
                if let Err(e) = core.cleared(&key) {
                    eprintln!("rbshell: dismiss of {key}: {e}");
                }
            }
        }
    }

    // ---- the worker's side ---------------------------------------------------------------------------

    fn call(&self, msg: Message) -> Result<Message, crate::dbus::DbusError> {
        let bus = self.bus.upgrade().ok_or(crate::dbus::DbusError::Closed)?;
        let r = bus.call(msg, Some(self.cfg.call_timeout));
        if let Err(e) = &r {
            let mut st = lock(&self.st);
            if !st.warned && !matches!(e, crate::dbus::DbusError::NotConnected) {
                st.warned = true;
                eprintln!("rbshell: shell notifications: {e}");
            }
        } else {
            lock(&self.st).warned = false;
        }
        r
    }

    fn fdo(&self, member: &str, body: Vec<Value>) -> Message {
        Message::method_call(&self.cfg.notifications_name, FDO_NOTIFICATIONS_PATH, FDO_NOTIFICATIONS_IFACE, member).with_body(body)
    }

    /// `quiet`: a re-post after a shell restart, which must not call attention again.
    fn post(&self, n: &Arc<ShellNotification>, quiet: bool) {
        let (replaces, alert) = {
            let mut st = lock(&self.st);
            st.live.insert(n.key.clone(), n.clone());
            let first = st.ever.insert(n.key.clone());
            (st.ids.get(&n.key).copied().unwrap_or(0), !quiet && (first || n.data.flags & rbnotify::consts::FLAG_ONLY_ALERT_ONCE == 0))
        };
        let args = self.notify_args(n, alert, replaces);
        if let Ok(r) = self.call(self.fdo("Notify", args)) {
            if let Some(id) = r.body.first().and_then(Value::as_u32).filter(|i| *i != 0) {
                let mut st = lock(&self.st);
                // a notification closed while the call was in flight must not come back to life in the maps
                if st.live.contains_key(&n.key) {
                    st.ids.insert(n.key.clone(), id);
                    st.keys.insert(id, n.key.clone());
                }
            }
        }
    }

    fn remove(&self, key: &str) {
        let id = {
            let mut st = lock(&self.st);
            st.live.remove(key);
            st.ever.remove(key);
            let id = st.ids.remove(key);
            if let Some(i) = id {
                st.keys.remove(&i);
            }
            id
        };
        if let Some(id) = id {
            let _ = self.call(self.fdo("CloseNotification", vec![Value::u(id)]));
        }
    }

    fn resync(&self) {
        let live: Vec<Arc<ShellNotification>> = {
            let mut st = lock(&self.st);
            st.ids.clear();
            st.keys.clear();
            st.toast_ids.clear();
            st.toasts.clear();
            st.live.values().cloned().collect()
        };
        let _ = self.call(Message::method_call(&self.cfg.notifications_name, FDO_NOTIFICATIONS_PATH, SHELL_NOTIFICATIONS_IFACE, "SetAndroidBridge").with_body(vec![Value::b(true)]));
        for n in live {
            self.post(&n, true);
        }
    }

    fn toast_show(&self, token: u64, app: &str, text: &str, duration: i32) {
        let hints = Value::dict_sv([("transient", Value::b(true)), ("urgency", Value::Byte(1)), ("x-rubisco-toast", Value::b(true))]);
        let body = vec![
            Value::s(app),
            Value::u(0),
            Value::s(""),
            Value::s(text),
            Value::s(""),
            Value::Array(Type::Str, vec![]),
            hints,
            Value::i(if duration == 0 { 2000 } else { 3500 }),
        ];
        if let Ok(r) = self.call(self.fdo("Notify", body)) {
            if let Some(id) = r.body.first().and_then(Value::as_u32).filter(|i| *i != 0) {
                let mut st = lock(&self.st);
                st.toast_ids.insert(id, token);
                st.toasts.insert(token, id);
            }
            // the shell drew it: the app's `Toast.Callback.onToastShown`
            if let Some(c) = self.core() {
                let _ = c.toast(token, true);
            }
        }
    }

    fn toast_hide(&self, token: u64) {
        let id = {
            let mut st = lock(&self.st);
            let id = st.toasts.remove(&token);
            if let Some(i) = id {
                st.toast_ids.remove(&i);
            }
            id
        };
        if let Some(id) = id {
            let _ = self.call(self.fdo("CloseNotification", vec![Value::u(id)]));
        }
        if let Some(c) = self.core() {
            let _ = c.toast(token, false);
        }
    }

    // ---- building Notify -------------------------------------------------------------------------------

    pub(crate) fn notify_args(&self, n: &ShellNotification, alert: bool, replaces: u32) -> Vec<Value> {
        let app = self.labels.label(&n.package).unwrap_or_else(|| n.package.clone());
        let json = self.android_json(n, alert, &app);
        let (summary, body) = summary_and_body(n, &app);
        let mut hints = vec![
            ("desktop-entry", Value::s(self.cfg.app_id_of(&n.package))),
            ("resident", Value::b(true)),
            ("urgency", Value::Byte(urgency(n))),
            (ANDROID_HINT, Value::s(json)),
        ];
        if let Some(c) = n.category.as_deref().filter(|c| !c.is_empty()) {
            hints.push(("category", Value::s(c)));
        }
        vec![
            Value::s(app),
            Value::u(replaces),
            Value::s(""),
            Value::s(summary),
            Value::s(body),
            Value::strings(action_list(n)),
            Value::dict_sv(hints),
            Value::i(-1),
        ]
    }

    /// The `x-rubisco-android` JSON (the field names of rbandroid's `BridgeListener`, which the shell's
    /// `AndroidNotification.fromJson` reads).
    pub(crate) fn android_json(&self, n: &ShellNotification, alert: bool, app: &str) -> String {
        let d = &n.data;
        let mut o = JsonObject::new();
        o.str("key", &n.key).str("pkg", &n.package).str("app", app);
        o.str("style", &style_name(&d.style));
        o.str_nonempty("title", d.title.as_deref());
        o.str_nonempty("text", d.text.as_deref());
        o.str_nonempty("subText", d.sub_text.as_deref());
        o.str_nonempty("summaryText", d.summary_text.as_deref());
        o.str_nonempty("infoText", d.info_text.as_deref());
        o.str_nonempty("bigText", d.big_text.as_deref());
        o.str_nonempty("bigTitle", d.big_content_title.as_deref());
        o.str_nonempty("ticker", d.ticker_text.as_deref());
        if !d.text_lines.is_empty() {
            o.str_array("lines", &d.text_lines);
        }
        if let Some(m) = &d.messaging {
            let imgs = self.images(n);
            let msgs: Vec<String> = m
                .messages
                .iter()
                .map(|x| {
                    let mut j = JsonObject::new();
                    j.str("text", &x.text).str("sender", x.sender_name.as_deref().unwrap_or("")).int("time", x.timestamp_ms);
                    if let Some(png) = x.sender_icon.and_then(|r| imgs.get(&r.0)) {
                        j.str("icon", png);
                    }
                    j.finish()
                })
                .collect();
            if !msgs.is_empty() {
                o.raw("messages", &json_array(&msgs));
            }
            o.str_nonempty("conversationTitle", m.conversation_title.as_deref());
            o.bool("groupConversation", m.is_group_conversation);
        }
        if let Some(c) = &d.call {
            o.str_nonempty("callPerson", c.person_name.as_deref());
            o.int("callType", match c.call_type {
                CallType::Incoming => 1,
                CallType::Ongoing => 2,
                CallType::Screening => 3,
                CallType::Unknown => 0,
            });
            o.str_nonempty("verification", c.verification_text.as_deref());
        }
        if let Some(p) = d.progress {
            let mut j = JsonObject::new();
            j.int("max", p.max as i64).int("value", p.value as i64).bool("indeterminate", p.indeterminate);
            o.raw("progress", &j.finish());
        }
        if let Some(m) = &d.media {
            let mut j = JsonObject::new();
            j.raw("compact", &format!("[{}]", m.compact_view_actions.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")));
            o.raw("media", &j.finish());
        }
        let imgs = self.images(n);
        let actions: Vec<String> = d
            .actions
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let mut j = JsonObject::new();
                j.int("index", i as i64).str("title", &a.title);
                let reply = a.remote_inputs.iter().find(|r| !r.is_data_only());
                j.bool("reply", reply.is_some());
                if let Some(l) = reply.and_then(|r| r.label.as_deref()) {
                    j.str("replyLabel", l);
                }
                if a.semantic_action != 0 {
                    j.int("semantic", a.semantic_action as i64);
                }
                if let Some(png) = a.icon.and_then(|r| imgs.get(&r.0)) {
                    j.str("icon", png);
                }
                j.finish()
            })
            .collect();
        o.raw("actions", &json_array(&actions));
        o.str("channel", &n.channel_name).str("channelId", &n.channel_id);
        o.str_nonempty("category", n.category.as_deref());
        o.str_nonempty("group", d.group.as_deref());
        o.bool("groupSummary", n.is_group_summary)
            .bool("ongoing", n.ongoing)
            .bool("foreground", n.is_foreground_service)
            .bool("clearable", n.clearable)
            .bool("autoCancel", d.flags & FLAG_AUTO_CANCEL != 0)
            .bool("hasContent", d.content_intent.is_some())
            .int("importance", n.importance as i64)
            .bool("alert", alert)
            .int("when", n.when_ms)
            .int("posted", n.post_time_ms)
            .bool("showWhen", d.show_when)
            .bool("chronometer", d.uses_chronometer)
            .bool("countDown", d.chronometer_count_down);
        if n.color != 0 {
            o.int("color", n.color as u32 as i64);
        }
        if d.number != 0 {
            o.int("number", d.number as i64);
        }
        if let Some(png) = d.small_icon.and_then(|r| imgs.get(&r.0)) {
            o.str("smallIcon", png);
        }
        if let Some(png) = d.large_icon.and_then(|r| imgs.get(&r.0)) {
            o.str("largeIcon", png);
        }
        o.finish()
    }

    /// PNG (base64) of every icon the notification refers to, by `IconRef`: from the cache, or fetched once with
    /// `getNotification` and converted. Icons that are resources of the app's package, or in shared memory, are left out
    /// (the shell shows the app's own icon).
    fn images(&self, n: &ShellNotification) -> HashMap<u64, String> {
        let d = &n.data;
        let mut want: Vec<IconRef> = vec![];
        want.extend(d.small_icon);
        want.extend(d.large_icon);
        want.extend(d.actions.iter().filter_map(|a| a.icon));
        if let Some(m) = &d.messaging {
            want.extend(m.messages.iter().filter_map(|x| x.sender_icon));
        }
        if want.is_empty() {
            return HashMap::new();
        }
        let missing = {
            let st = lock(&self.st);
            want.iter().any(|r| !st.icons.contains_key(&r.0))
        };
        if missing {
            self.fetch_icons(n);
        }
        let st = lock(&self.st);
        want.iter().filter_map(|r| st.icons.get(&r.0).and_then(|v| v.clone()).map(|p| (r.0, p))).collect()
    }

    fn fetch_icons(&self, n: &ShellNotification) {
        let d = &n.data;
        let full = self.core().and_then(|c| c.get_notification(&n.key).ok().flatten());
        let mut st = lock(&self.st);
        if st.icons.len() > 256 {
            st.icons.clear();
        }
        let mut put = |r: Option<IconRef>, icon: Option<&rbabi_notif::icon::Icon>| {
            if let Some(r) = r {
                st.icons.insert(r.0, icon.and_then(icon_png).map(|p| base64(&p)));
            }
        };
        match &full {
            Some(f) => {
                put(d.small_icon, f.small_icon.as_ref());
                put(d.large_icon, f.large_icon.as_ref());
                for (i, a) in d.actions.iter().enumerate() {
                    let ficon = f.actions.as_ref().and_then(|v| v.get(i)).and_then(|x| x.as_ref()).and_then(|x| x.icon.as_ref());
                    put(a.icon, ficon);
                }
            }
            None => {
                // not fetchable now: remember nothing, so the next update tries again
            }
        }
    }
}

fn worker(me: Weak<NotifyBridge>, rx: Receiver<Op>) {
    while let Ok(op) = rx.recv() {
        let Some(m) = me.upgrade() else { return };
        match op {
            Op::Post(n) => m.post(&n, false),
            Op::Remove(k) => m.remove(&k),
            Op::ToastShow { token, app, text, duration } => m.toast_show(token, &app, &text, duration),
            Op::ToastHide(t) => m.toast_hide(t),
            Op::Resync => m.resync(),
            Op::Stop => return,
        }
    }
}

impl ShellSink for NotifyBridge {
    fn posted(&self, n: &Arc<ShellNotification>, _ranking: &RankingUpdate) {
        // remember it at once (a resync that races this still sends it), post from the worker
        lock(&self.st).live.insert(n.key.clone(), n.clone());
        self.send(Op::Post(n.clone()));
    }
    fn removed(&self, n: &Arc<ShellNotification>, _ranking: &RankingUpdate, _reason: i32) {
        self.send(Op::Remove(n.key.clone()));
    }
    fn alert(&self, _a: &Alert) {
        // sound / vibration / light: the shell plays its own for a notification it shows (urgency hint); the core's
        // decision is not forwarded (UNVERIFIED which the user would prefer)
    }
    fn toast_show(&self, t: &ToastShow) {
        if let ToastContent::Text { text, .. } = &t.content {
            let app = self.labels.label(&t.package).unwrap_or_else(|| t.package.clone());
            self.send(Op::ToastShow { token: t.token.0, app, text: text.clone(), duration: t.duration });
        }
    }
    fn toast_hide(&self, _package: &str, token: u64) {
        self.send(Op::ToastHide(token));
    }
    fn developer_warning(&self, uid: i32, text: &str) {
        eprintln!("rbshell: developer warning for uid {uid}: {text}");
    }
}

// =============================================================================================
// Pure helpers
// =============================================================================================

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Click,
    Action,
    Reply,
}

/// `default` -> click, `a2` -> action 2, `r1` -> reply 1 (rbandroid-notifyd's `parse_action`).
pub(crate) fn parse_action(a: &str) -> Option<(ActionKind, i32)> {
    if a == "default" {
        return Some((ActionKind::Click, 0));
    }
    let (k, rest) = a.split_at(a.char_indices().nth(1).map(|(i, _)| i)?);
    let n: i32 = rest.parse().ok().filter(|n| *n >= 0)?;
    match k {
        "a" => Some((ActionKind::Action, n)),
        "r" => Some((ActionKind::Reply, n)),
        _ => None,
    }
}

/// The result key of the first free-form remote input of action `n`.
fn reply_input_key(n: &ShellNotification, action: i32) -> Option<String> {
    let a = n.data.actions.get(action.max(0) as usize)?;
    a.remote_inputs.iter().find(|r| !r.is_data_only()).or_else(|| a.remote_inputs.first()).map(|r| r.result_key.clone())
}

fn first<'a>(vs: &[Option<&'a str>]) -> &'a str {
    vs.iter().flatten().find(|s| !s.trim().is_empty()).copied().unwrap_or("")
}

/// What a plain notification server shows (rbandroid-notifyd's `summary_and_body`).
pub(crate) fn summary_and_body(n: &ShellNotification, app: &str) -> (String, String) {
    let d = &n.data;
    let msg_title = d.messaging.as_ref().and_then(|m| m.conversation_title.as_deref());
    let title = first(&[d.title.as_deref(), d.big_content_title.as_deref(), msg_title, d.ticker_text.as_deref(), Some(n.channel_name.as_str()), Some(app)]);
    let last_msg = d.messaging.as_ref().and_then(|m| m.messages.last()).map(|m| m.text.as_str());
    let body = first(&[d.big_text.as_deref(), d.text.as_deref(), last_msg, d.sub_text.as_deref(), d.summary_text.as_deref()]);
    let body = if body == title { "" } else { body };
    (title.to_string(), body.to_string())
}

/// `urgency` byte: calls and alarms 2; low importance 0; else 1.
pub(crate) fn urgency(n: &ShellNotification) -> u8 {
    if matches!(n.category.as_deref(), Some("call" | "alarm")) || n.data.call.is_some() {
        2
    } else if n.importance <= 2 {
        0
    } else {
        1
    }
}

/// Notify's flat key / label list.
pub(crate) fn action_list(n: &ShellNotification) -> Vec<String> {
    let mut out = vec![];
    if n.data.content_intent.is_some() {
        out.push("default".to_string());
        out.push(String::new());
    }
    for (i, a) in n.data.actions.iter().enumerate() {
        let reply = a.remote_inputs.iter().any(|r| !r.is_data_only());
        out.push(format!("{}{}", if reply { "r" } else { "a" }, i));
        out.push(a.title.clone());
    }
    out
}

pub(crate) fn style_name(s: &StyleKind) -> String {
    match s {
        StyleKind::None => String::new(),
        StyleKind::BigText => "BigTextStyle".into(),
        StyleKind::BigPicture => "BigPictureStyle".into(),
        StyleKind::Inbox => "InboxStyle".into(),
        StyleKind::Messaging => "MessagingStyle".into(),
        StyleKind::Media => "MediaStyle".into(),
        StyleKind::DecoratedMediaCustomView => "DecoratedMediaCustomViewStyle".into(),
        StyleKind::DecoratedCustomView => "DecoratedCustomViewStyle".into(),
        StyleKind::Call => "CallStyle".into(),
        StyleKind::Metric => "MetricStyle".into(),
        StyleKind::Progress => "ProgressStyle".into(),
        StyleKind::Other(t) => t.rsplit(['$', '.']).next().unwrap_or(t).to_string(),
    }
}

/// A PNG (or the compressed image as the app gave it) for an `Icon`, when its pixels are in the parcel.
pub(crate) fn icon_png(icon: &rbabi_notif::icon::Icon) -> Option<Vec<u8>> {
    use rbabi_notif::bitmap::BitmapBlob;
    match &icon.data {
        IconData::Bitmap(b) | IconData::AdaptiveBitmap(b) => {
            let BitmapBlob::InPlace(px) = &b.blob else { return None };
            let rgba = bitmap_to_rgba(b.color_type, b.alpha_type, b.width, b.height, b.row_bytes, px)?;
            png_rgba(b.width as u32, b.height as u32, &rgba)
        }
        IconData::Data { blob: Some(Blob::InPlace(bytes)), .. } if bytes.starts_with(&[0x89, b'P', b'N', b'G']) || bytes.starts_with(&[0xFF, 0xD8]) => Some(bytes.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_keys_parse() {
        assert_eq!(parse_action("default"), Some((ActionKind::Click, 0)));
        assert_eq!(parse_action("a2"), Some((ActionKind::Action, 2)));
        assert_eq!(parse_action("r10"), Some((ActionKind::Reply, 10)));
        for bad in ["", "a", "ax", "b1", "a-1", "r1.5"] {
            assert_eq!(parse_action(bad), None, "{bad:?}");
        }
    }
}
