//! The small traits the binder adapter needs from the rest of the system (all of them have a permissive default in
//! [`StaticEnv`] for bring-up and tests). `rbserver` implements them over its package manager, permission service,
//! activity manager and the shell.

use std::sync::Arc;

use rbabi_intent::PendingIntent;
use rbnotify::{Broadcast, FgsPolicy, PackageInfo, PermissionState};

/// `System.currentTimeMillis()` / `SystemClock.elapsedRealtime()`.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn elapsed_ms(&self) -> i64 {
        self.now_ms()
    }
}

/// Package manager queries.
pub trait PackageSource: Send + Sync {
    fn package_info(&self, pkg: &str, user_id: i32) -> Option<PackageInfo>;
    fn packages_for_uid(&self, uid: i32) -> Vec<String>;
    fn is_package_suspended(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }
    fn has_requested_permission(&self, _pkg: &str, _user_id: i32, _permission: &str) -> bool {
        false
    }
}

/// Permission checks (`Context.checkPermission(permission, -1, uid)`) and the `POST_NOTIFICATIONS` state.
pub trait PermissionSource: Send + Sync {
    fn has_permission(&self, permission: &str, uid: i32) -> bool;
    fn post_notifications_permission(&self, _pkg: &str, uid: i32) -> PermissionState {
        if self.has_permission(rbnotify::consts::PERM_POST_NOTIFICATIONS, uid) {
            PermissionState::Granted
        } else {
            PermissionState::DeniedDefault
        }
    }
    fn is_post_notifications_user_set(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }
    fn is_post_notifications_fixed(&self, _pkg: &str, _user_id: i32) -> bool {
        false
    }
    /// `PermissionHelper.setNotificationPermission` (the shell toggled an app's notifications).
    fn set_post_notifications_permission(&self, _pkg: &str, _user_id: i32, _granted: bool, _user_set: bool) {}
    /// `POST_PROMOTED_NOTIFICATIONS` granted / revoked (`setCanBePromoted`).
    fn set_post_promoted_notifications_permission(&self, _pkg: &str, _user_id: i32, _granted: bool) {}
}

/// Activity manager / job scheduler state.
pub trait ForegroundSource: Send + Sync {
    fn is_uid_foreground(&self, _uid: i32) -> bool {
        false
    }
    fn is_package_in_foreground_for_toast(&self, _uid: i32) -> bool {
        false
    }
    fn foreground_service_policy(&self, _pkg: &str, _tag: Option<&str>, _id: i32, _user_id: i32, has_fgs_flag: bool) -> FgsPolicy {
        if has_fgs_flag { FgsPolicy::ShowImmediately } else { FgsPolicy::NotForegroundService }
    }
    fn has_foreground_service_notification(&self, _pkg: &str, _user_id: i32, _channel_id: &str) -> bool {
        false
    }
    fn is_foreground_service_notification(&self, _pkg: &str, _user_id: i32, _tag: Option<&str>, _id: i32) -> bool {
        false
    }
    fn is_user_initiated_job_notification(&self, _pkg: &str, _user_id: i32, _id: i32) -> bool {
        false
    }
}

/// `Settings.Secure/Global` reads and writes.
pub trait SettingsSource: Send + Sync {
    fn setting(&self, key: &str) -> Option<String>;
    fn write_setting(&self, _key: &str, _value: &str) {}
}

/// Telecom / contacts.
pub trait TelecomSource: Send + Sync {
    fn contact_affinity(&self, _user_id: i32, _people: &[String]) -> f32 {
        0.0
    }
    fn is_in_call(&self) -> bool {
        false
    }
    fn is_default_phone_app(&self, _pkg: &str) -> bool {
        false
    }
}

/// `Binder.getCallingUid()/getCallingPid()`; replaceable so in-process tests can impersonate apps.
pub trait CallerInfoSource: Send + Sync {
    fn calling_uid(&self) -> i32;
    fn calling_pid(&self) -> i32;
}

/// The real thing: `rbbinder::calling_uid()/calling_pid()`.
pub struct BinderCaller;
impl CallerInfoSource for BinderCaller {
    fn calling_uid(&self) -> i32 {
        rbbinder::calling_uid() as i32
    }
    fn calling_pid(&self) -> i32 {
        rbbinder::calling_pid() as i32
    }
}

/// Why a `PendingIntent` is being sent (for logging / allowlisting by the activity manager).
#[derive(Debug, Clone, PartialEq)]
pub struct SendRequest {
    /// The package on whose behalf the system sends it (the notification's).
    pub package: String,
    /// `Notification.deleteIntent` fired by dismissal, a click, an action...
    pub reason: SendReason,
    /// Result text of a `RemoteInput` reply, as `(resultKey, text)` pairs the activity manager puts in the fill-in
    /// intent (`RemoteInput.addResultsToIntent`), when this is an inline reply.
    pub reply: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendReason {
    Delete,
    ContentClick,
    ActionClick,
    InlineReply,
    FullScreen,
}

/// `PendingIntent.send` (`IIntentSender.send`) and the flags of a `PendingIntent` (`getFlagsForIntentSender`).
pub trait PendingIntentSender: Send + Sync {
    /// Sends it as the system; `Err` carries the failure text (`CanceledException`).
    fn send(&self, pi: &PendingIntent, req: &SendRequest) -> Result<(), String>;
    /// `PendingIntent.FLAG_IMMUTABLE` set? (`Notification.checkMutable`-style checks).
    fn is_immutable(&self, _pi: &PendingIntent) -> bool {
        true
    }
}

/// `sendBroadcast` of the notification manager's broadcasts.
pub trait BroadcastSink: Send + Sync {
    fn send_broadcast(&self, b: &Broadcast);
}

/// Binding of `NotificationListenerService` components (`ManagedServices.rebindServices`).
pub trait ListenerBinder: Send + Sync {
    fn bind_listener(&self, component: &str, user_id: i32);
    fn unbind_listener(&self, component: &str, user_id: i32);
}

/// `WindowManagerInternal.addWindowToken(TYPE_TOAST)` / `removeWindowToken`.
pub trait ToastWindows: Send + Sync {
    fn add_toast_window_token(&self, _token: &rbbinder::SpIBinder, _display_id: i32) {}
    fn remove_toast_window_token(&self, _token: &rbbinder::SpIBinder, _display_id: i32) {}
}

/// Crash an app that posted an invalid foreground service notification (`onNotificationError`).
pub trait AppCrasher: Send + Sync {
    fn crash_app(&self, _uid: i32, _pid: i32, _package: &str, _message: &str, _foreground_service: bool) {}
}

/// Everything the adapter needs, bundled. Cloning is cheap.
#[derive(Clone)]
pub struct Env {
    pub clock: Arc<dyn Clock>,
    pub packages: Arc<dyn PackageSource>,
    pub permissions: Arc<dyn PermissionSource>,
    pub foreground: Arc<dyn ForegroundSource>,
    pub settings: Arc<dyn SettingsSource>,
    pub telecom: Arc<dyn TelecomSource>,
    pub caller: Arc<dyn CallerInfoSource>,
    pub intents: Arc<dyn PendingIntentSender>,
    pub broadcasts: Arc<dyn BroadcastSink>,
    pub listener_binder: Arc<dyn ListenerBinder>,
    pub toast_windows: Arc<dyn ToastWindows>,
    pub crasher: Arc<dyn AppCrasher>,
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
    }
    fn elapsed_ms(&self) -> i64 {
        // CLOCK_BOOTTIME like SystemClock.elapsedRealtime()
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime writes the timespec we pass.
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000
    }
}

// ---- a configurable in-memory environment (tests, bring-up) -----------------------------------------------------

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// A mutable, recording [`Env`] implementation: a package table, granted permissions, settings, a manual clock, a
/// scripted caller, and a log of everything sent out (intents, broadcasts, binds...).
#[derive(Default)]
pub struct StaticEnv {
    pub state: Mutex<StaticState>,
}

#[derive(Default)]
pub struct StaticState {
    pub now_ms: i64,
    pub elapsed_ms: i64,
    pub packages: Vec<PackageInfo>,
    /// (permission, uid) pairs, or (permission, -1) for everybody
    pub granted: HashSet<(String, i32)>,
    pub settings: HashMap<String, String>,
    pub caller: (i32, i32),
    pub foreground_uids: HashSet<i32>,
    pub fgs_notifications: Vec<(String, i32)>,
    pub sent_intents: Vec<(u64, SendRequest)>,
    pub send_fails: bool,
    pub broadcasts: Vec<Broadcast>,
    pub binds: Vec<(String, bool)>,
    pub toast_windows: Vec<(i32, bool)>,
    pub permission_writes: Vec<(String, bool)>,
    pub immutable_intents: bool,
    pub in_call: bool,
}

impl StaticEnv {
    pub fn new() -> Arc<StaticEnv> {
        let e = StaticEnv::default();
        {
            let mut s = e.state.lock().unwrap();
            s.now_ms = 1_700_000_000_000;
            s.elapsed_ms = 1_000_000;
            s.caller = (1000, 100);
            s.immutable_intents = true;
        }
        Arc::new(e)
    }
    pub fn add_package(&self, name: &str, uid: i32, target_sdk: i32, is_system: bool) {
        self.state.lock().unwrap().packages.push(PackageInfo {
            name: name.into(),
            uid,
            target_sdk,
            is_system,
            is_instant_app: false,
        });
    }
    pub fn grant(&self, permission: &str, uid: i32) {
        self.state.lock().unwrap().granted.insert((permission.into(), uid));
    }
    pub fn set_caller(&self, uid: i32, pid: i32) {
        self.state.lock().unwrap().caller = (uid, pid);
    }
    pub fn advance(&self, ms: i64) {
        let mut s = self.state.lock().unwrap();
        s.now_ms += ms;
        s.elapsed_ms += ms;
    }
    pub fn set_setting(&self, k: &str, v: &str) {
        self.state.lock().unwrap().settings.insert(k.into(), v.into());
    }
    pub fn into_env(self: &Arc<Self>) -> Env {
        Env {
            clock: self.clone(),
            packages: self.clone(),
            permissions: self.clone(),
            foreground: self.clone(),
            settings: self.clone(),
            telecom: self.clone(),
            caller: self.clone(),
            intents: self.clone(),
            broadcasts: self.clone(),
            listener_binder: self.clone(),
            toast_windows: self.clone(),
            crasher: self.clone(),
        }
    }
}

impl Clock for StaticEnv {
    fn now_ms(&self) -> i64 {
        self.state.lock().unwrap().now_ms
    }
    fn elapsed_ms(&self) -> i64 {
        self.state.lock().unwrap().elapsed_ms
    }
}
impl PackageSource for StaticEnv {
    fn package_info(&self, pkg: &str, _user_id: i32) -> Option<PackageInfo> {
        self.state.lock().unwrap().packages.iter().find(|p| p.name == pkg).cloned()
    }
    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        self.state.lock().unwrap().packages.iter().filter(|p| p.uid == uid).map(|p| p.name.clone()).collect()
    }
}
impl PermissionSource for StaticEnv {
    fn has_permission(&self, permission: &str, uid: i32) -> bool {
        let s = self.state.lock().unwrap();
        s.granted.contains(&(permission.to_string(), uid)) || s.granted.contains(&(permission.to_string(), -1))
    }
    fn set_post_notifications_permission(&self, pkg: &str, _user_id: i32, granted: bool, _user_set: bool) {
        self.state.lock().unwrap().permission_writes.push((pkg.to_string(), granted));
    }
}
impl ForegroundSource for StaticEnv {
    fn is_uid_foreground(&self, uid: i32) -> bool {
        self.state.lock().unwrap().foreground_uids.contains(&uid)
    }
    fn is_package_in_foreground_for_toast(&self, uid: i32) -> bool {
        self.is_uid_foreground(uid)
    }
    fn is_foreground_service_notification(&self, pkg: &str, _user_id: i32, _tag: Option<&str>, id: i32) -> bool {
        self.state.lock().unwrap().fgs_notifications.iter().any(|(p, i)| p == pkg && *i == id)
    }
}
impl SettingsSource for StaticEnv {
    fn setting(&self, key: &str) -> Option<String> {
        self.state.lock().unwrap().settings.get(key).cloned()
    }
    fn write_setting(&self, key: &str, value: &str) {
        self.state.lock().unwrap().settings.insert(key.into(), value.into());
    }
}
impl TelecomSource for StaticEnv {
    fn is_in_call(&self) -> bool {
        self.state.lock().unwrap().in_call
    }
}
impl CallerInfoSource for StaticEnv {
    fn calling_uid(&self) -> i32 {
        self.state.lock().unwrap().caller.0
    }
    fn calling_pid(&self) -> i32 {
        self.state.lock().unwrap().caller.1
    }
}
impl PendingIntentSender for StaticEnv {
    fn send(&self, pi: &PendingIntent, req: &SendRequest) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        let id = pi.binder.as_ref().map(crate::handles::binder_key).unwrap_or(0);
        s.sent_intents.push((id, req.clone()));
        if s.send_fails { Err("canceled".into()) } else { Ok(()) }
    }
    fn is_immutable(&self, _pi: &PendingIntent) -> bool {
        self.state.lock().unwrap().immutable_intents
    }
}
impl BroadcastSink for StaticEnv {
    fn send_broadcast(&self, b: &Broadcast) {
        self.state.lock().unwrap().broadcasts.push(b.clone());
    }
}
impl ListenerBinder for StaticEnv {
    fn bind_listener(&self, component: &str, _user_id: i32) {
        self.state.lock().unwrap().binds.push((component.into(), true));
    }
    fn unbind_listener(&self, component: &str, _user_id: i32) {
        self.state.lock().unwrap().binds.push((component.into(), false));
    }
}
impl ToastWindows for StaticEnv {
    fn add_toast_window_token(&self, _t: &rbbinder::SpIBinder, d: i32) {
        self.state.lock().unwrap().toast_windows.push((d, true));
    }
    fn remove_toast_window_token(&self, _t: &rbbinder::SpIBinder, d: i32) {
        self.state.lock().unwrap().toast_windows.push((d, false));
    }
}
impl AppCrasher for StaticEnv {}
