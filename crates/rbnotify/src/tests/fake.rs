//! Recording fake [`Host`] and small builders shared by the scenario tests.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::consts::*;
use crate::host::*;
use crate::types::*;
use crate::{Config, NotificationChannel, NotificationService, EnqueueOutcome};

pub const SYSTEM: Caller = Caller { uid: SYSTEM_UID, pid: 1 };
/// The Rubisco shell: holds STATUS_BAR_SERVICE, not a system uid.
pub const SHELL: Caller = Caller { uid: 10100, pid: 2 };
pub const APP_A_UID: i32 = 10001;
pub const APP_B_UID: i32 = 10002;
pub const APP_A: Caller = Caller { uid: APP_A_UID, pid: 100 };
pub const APP_B: Caller = Caller { uid: APP_B_UID, pid: 101 };
pub const LISTENER: ListenerId = ListenerId(1);

#[derive(Default)]
pub struct FakeHost {
    pub wall: i64,
    pub elapsed: i64,
    pub packages: HashMap<(String, i32), PackageInfo>,
    pub perms: HashSet<(String, i32)>,
    pub post_perm: HashMap<i32, PermissionState>,
    pub suspended: HashSet<String>,
    pub foreground_uids: HashSet<i32>,
    pub toast_foreground_uids: HashSet<i32>,
    pub fgs_policy: HashMap<(String, i32), FgsPolicy>,
    pub fgs_channels: HashSet<(String, String)>,
    pub fgs_running: HashSet<(String, i32)>,
    pub settings: HashMap<String, String>,
    pub affinity: f32,
    pub in_call: bool,
    pub requested_perms: HashSet<(String, String)>,
    pub effects: Vec<Effect>,
}

impl Host for FakeHost {
    fn now_ms(&self) -> i64 {
        self.wall
    }
    fn elapsed_ms(&self) -> i64 {
        self.elapsed
    }
    fn package_info(&self, pkg: &str, user_id: i32) -> Option<PackageInfo> {
        self.packages.get(&(pkg.to_string(), user_id)).cloned()
    }
    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.packages.values().filter(|p| p.uid == uid).map(|p| p.name.clone()).collect()
    }
    fn is_package_suspended(&self, pkg: &str, _user: i32) -> bool {
        self.suspended.contains(pkg)
    }
    fn has_permission(&self, permission: &str, uid: i32) -> bool {
        self.perms.contains(&(permission.to_string(), uid))
    }
    fn post_notifications_permission(&self, _pkg: &str, uid: i32) -> PermissionState {
        if let Some(s) = self.post_perm.get(&uid) {
            return *s;
        }
        if self.has_permission(PERM_POST_NOTIFICATIONS, uid) {
            PermissionState::Granted
        } else {
            PermissionState::DeniedDefault
        }
    }
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.foreground_uids.contains(&uid)
    }
    fn is_package_in_foreground_for_toast(&self, uid: i32) -> bool {
        self.toast_foreground_uids.contains(&uid)
    }
    fn foreground_service_policy(&self, pkg: &str, _tag: Option<&str>, id: i32, _user: i32, has_flag: bool) -> FgsPolicy {
        if let Some(p) = self.fgs_policy.get(&(pkg.to_string(), id)) {
            return *p;
        }
        if has_flag { FgsPolicy::ShowImmediately } else { FgsPolicy::NotForegroundService }
    }
    fn has_foreground_service_notification(&self, pkg: &str, _user: i32, channel: &str) -> bool {
        self.fgs_channels.contains(&(pkg.to_string(), channel.to_string()))
    }
    fn is_foreground_service_notification(&self, pkg: &str, _user: i32, _tag: Option<&str>, id: i32) -> bool {
        self.fgs_running.contains(&(pkg.to_string(), id))
    }
    fn has_requested_permission(&self, pkg: &str, _user: i32, perm: &str) -> bool {
        self.requested_perms.contains(&(pkg.to_string(), perm.to_string()))
    }
    fn setting(&self, key: &str) -> Option<String> {
        self.settings.get(key).cloned()
    }
    fn contact_affinity(&self, _user: i32, people: &[String]) -> f32 {
        if people.is_empty() { 0.0 } else { self.affinity }
    }
    fn is_in_call(&self) -> bool {
        self.in_call
    }
    fn emit(&mut self, effect: Effect) {
        self.effects.push(effect);
    }
}

impl FakeHost {
    pub fn new() -> Self {
        let mut h = FakeHost { wall: 1_700_000_000_000, elapsed: 1_000_000, ..Default::default() };
        h.add_app("com.a", APP_A_UID, 34);
        h.add_app("com.b", APP_B_UID, 34);
        h.add_app("android", SYSTEM_UID, 36);
        // polite notifications are tested explicitly (tests/polite.rs); off elsewhere
        h.settings.insert("notification_cooldown_enabled".into(), "0".into());
        h.grant(SHELL.uid, PERM_STATUS_BAR_SERVICE);
        h.grant(SHELL.uid, PERM_MANAGE_NOTIFICATIONS);
        h
    }

    /// Install an app (user 0) that holds `POST_NOTIFICATIONS`.
    pub fn add_app(&mut self, pkg: &str, uid: i32, target_sdk: i32) {
        self.packages.insert(
            (pkg.to_string(), user_id_of_uid(uid)),
            PackageInfo { name: pkg.to_string(), uid, target_sdk, is_system: uid < 10000, is_instant_app: false },
        );
        self.grant(uid, PERM_POST_NOTIFICATIONS);
    }

    pub fn grant(&mut self, uid: i32, perm: &str) {
        self.perms.insert((perm.to_string(), uid));
    }

    pub fn revoke(&mut self, uid: i32, perm: &str) {
        self.perms.remove(&(perm.to_string(), uid));
    }

    pub fn advance(&mut self, ms: i64) {
        self.wall += ms;
        self.elapsed += ms;
    }

    /// Remove and return the recorded effects.
    pub fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn listener_events(&self, l: ListenerId) -> Vec<ListenerEvent> {
        self.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Listener { listener, event } if *listener == l => Some(event.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn alerts(&self) -> Vec<Alert> {
        self.effects.iter().filter_map(|e| if let Effect::Alert(a) = e { Some(a.clone()) } else { None }).collect()
    }

    pub fn toast_shows(&self) -> Vec<ToastShow> {
        self.effects.iter().filter_map(|e| if let Effect::ToastShow(t) = e { Some(t.clone()) } else { None }).collect()
    }
}

/// A basic notification for `channel`.
pub fn notif(channel: &str, title: &str) -> NotificationData {
    NotificationData {
        parcel: Some(BlobRef(7)),
        channel_id: Some(channel.to_string()),
        small_icon: Some(IconRef(1)),
        title: Some(title.to_string()),
        text: Some("text".to_string()),
        ..Default::default()
    }
}

/// Service + host with the shell registered as the privileged listener and app A's channels
/// `default` (IMPORTANCE_DEFAULT), `low`, `high`, `min` created. Effects are cleared.
pub fn setup() -> (NotificationService, FakeHost) {
    let mut h = FakeHost::new();
    // forced grouping is exercised by tests/groups.rs; everywhere else it is out of the way
    let mut s = NotificationService::new(Config { autogroup_at_count: usize::MAX, ..Config::default() });
    s.register_listener(&mut h, SHELL, LISTENER, "rubisco.shell/.Listener", USER_ALL).unwrap();
    create_channels(&mut s, &mut h, APP_A, "com.a");
    h.take();
    (s, h)
}

pub fn create_channels(s: &mut NotificationService, h: &mut FakeHost, caller: Caller, pkg: &str) {
    let mut chans = vec![
        NotificationChannel::new("default", "Default", IMPORTANCE_DEFAULT),
        NotificationChannel::new("low", "Low", IMPORTANCE_LOW),
        NotificationChannel::new("high", "High", IMPORTANCE_HIGH),
        NotificationChannel::new("min", "Min", IMPORTANCE_MIN),
        NotificationChannel::new("silent", "Silent", IMPORTANCE_DEFAULT),
    ];
    // a silent default-importance channel
    chans[4].set_sound(None, USAGE_NOTIFICATION);
    s.create_notification_channels(h, caller, pkg, chans).unwrap();
}

/// Post as app A (pkg com.a).
pub fn post(s: &mut NotificationService, h: &mut FakeHost, id: i32, n: NotificationData) -> EnqueueOutcome {
    s.enqueue_notification_with_tag(h, APP_A, Some("com.a"), Some("com.a"), None, id, Some(n), 0).unwrap()
}

pub fn post_tag(s: &mut NotificationService, h: &mut FakeHost, tag: &str, id: i32, n: NotificationData) -> EnqueueOutcome {
    s.enqueue_notification_with_tag(h, APP_A, Some("com.a"), Some("com.a"), Some(tag), id, Some(n), 0).unwrap()
}

pub fn key_of(id: i32) -> String {
    format!("0|com.a|{id}|null|{APP_A_UID}")
}

pub fn assert_posted(o: &EnqueueOutcome) -> String {
    match o {
        EnqueueOutcome::Posted { key, .. } => key.clone(),
        other => panic!("expected Posted, got {other:?}"),
    }
}

pub fn arc_keys(v: &[Arc<ShellNotification>]) -> Vec<String> {
    v.iter().map(|n| n.key.clone()).collect()
}
