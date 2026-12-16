//! Shared helpers: an app talking to the service in process with hand built transactions (what the Java proxy writes)
//! and the generated proxies, plus fake listener / toast / pending intent binders that record what they receive.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use rbabi_intent::{ComponentName, ParceledListSlice, PendingIntent};
use rbabi_notif::channel::NotificationChannel;
use rbabi_notif::extras::ExtrasBuilder;
use rbabi_notif::icon::Icon;
use rbabi_notif::keys::*;
use rbabi_notif::notification::Notification;
use rbabi_notif::region::Region;
use rbbinder::{FnService, Parcel, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_notification_manager::{DESCRIPTOR, NotificationManagerProxy, transactions as tx};
use rbnotify::Config;
use rbnotify::consts::*;
use rbsvc_notify::{NotifyServer, RecordingShell, StaticEnv};

pub const APP_UID: i32 = 10123;
pub const APP_PKG: &str = "com.example.app";
pub const OTHER_UID: i32 = 10200;
pub const OTHER_PKG: &str = "com.example.other";
pub const LISTENER_UID: i32 = 10300;
pub const LISTENER_PKG: &str = "com.example.nls";

pub struct Rig {
    pub env: Arc<StaticEnv>,
    pub server: NotifyServer,
    pub shell: Arc<RecordingShell>,
    pub mgr: SpIBinder,
}

pub fn rig() -> Rig {
    let env = StaticEnv::new();
    env.add_package(APP_PKG, APP_UID, 35, false);
    env.add_package(OTHER_PKG, OTHER_UID, 35, false);
    env.add_package(LISTENER_PKG, LISTENER_UID, 35, false);
    env.add_package("android", 1000, 36, true);
    env.add_package("com.rubisco.shell", 1000, 36, true);
    for uid in [APP_UID, OTHER_UID, LISTENER_UID] {
        env.grant(PERM_POST_NOTIFICATIONS, uid);
    }
    let server = NotifyServer::new(env.into_env(), Config::default());
    let shell = RecordingShell::new();
    server.set_shell(shell.clone()).unwrap();
    shell.take();
    let mgr = server.manager_binder();
    Rig { env, server, shell, mgr }
}

pub fn app(r: &Rig) {
    r.env.set_caller(APP_UID, 4000);
}
pub fn system(r: &Rig) {
    r.env.set_caller(1000, 500);
}

/// A transaction as the AIDL Java proxy writes it; returns the reply positioned after the exception header.
pub fn call(b: &SpIBinder, code: u32, fill: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    fill(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

pub fn proxy(b: &SpIBinder) -> NotificationManagerProxy {
    NotificationManagerProxy::new(b.clone())
}

pub fn fake_binder() -> SpIBinder {
    fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        0
    }
    SpIBinder::new_local(FnService { descriptor: "test.I".to_string(), f: noop })
}

/// What a fake binder received: (code, the whole data parcel as a region).
pub type Calls = Arc<Mutex<Vec<(u32, Region)>>>;

pub fn recording_binder(descriptor: &str) -> (SpIBinder, Calls) {
    let calls: Calls = Arc::new(Mutex::new(vec![]));
    let c2 = calls.clone();
    let d = descriptor.to_string();
    let f = move |code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32| -> i32 {
        let n = data.data_size();
        if let Ok(r) = Region::capture(data, 0, n) {
            c2.lock().unwrap().push((code, r));
        }
        0
    };
    (SpIBinder::new_local(FnService { descriptor: d, f }), calls)
}

pub fn channel(id: &str, importance: i32) -> NotificationChannel {
    NotificationChannel::new(id, &format!("Channel {id}"), importance)
}

pub fn create_channels(r: &Rig, pkg: &str, chans: Vec<NotificationChannel>) -> Result<Parcel, Status> {
    call(&r.mgr, tx::CREATE_NOTIFICATION_CHANNELS, |d| {
        d.write_string16(Some(pkg));
        d.write_i32(1);
        ParceledListSlice::new("android.app.NotificationChannel", chans).write_inline(d);
    })
}

pub fn simple_notification(channel: &str, title: &str, pi: &SpIBinder) -> Notification {
    let mut n = Notification::default();
    n.when = 1_700_000_000_000;
    n.creation_time = n.when;
    n.small_icon = Some(Icon::with_resource(APP_PKG, 0x7f080001));
    n.channel_id = Some(channel.to_string());
    n.content_intent = Some(PendingIntent::new(pi.clone()));
    n.extras = Some(
        ExtrasBuilder::new()
            .char_sequence(EXTRA_TITLE, &title.into())
            .char_sequence(EXTRA_TEXT, &"body".into())
            .boolean(EXTRA_SHOW_WHEN, true)
            .build(),
    );
    n.all_pending_intents = Some(vec![PendingIntent::new(pi.clone())]);
    n
}

pub fn post(r: &Rig, pkg: &str, tag: Option<&str>, id: i32, n: &Notification) -> Result<Parcel, Status> {
    call(&r.mgr, tx::ENQUEUE_NOTIFICATION_WITH_TAG, |d| {
        d.write_string16(Some(pkg));
        d.write_string16(Some(pkg));
        d.write_string16(tag);
        d.write_i32(id);
        d.write_i32(1);
        n.write(d).unwrap();
        d.write_i32(0);
    })
}

pub fn cancel(r: &Rig, pkg: &str, tag: Option<&str>, id: i32) -> Result<Parcel, Status> {
    call(&r.mgr, tx::CANCEL_NOTIFICATION_WITH_TAG, |d| {
        d.write_string16(Some(pkg));
        d.write_string16(Some(pkg));
        d.write_string16(tag);
        d.write_i32(id);
        d.write_i32(0);
    })
}

pub fn app_active(r: &Rig, pkg: &str) -> Result<Vec<rbabi_notif::sbn::StatusBarNotification>, Status> {
    let mut rep = call(&r.mgr, tx::GET_APP_ACTIVE_NOTIFICATIONS, |d| {
        d.write_string16(Some(pkg));
        d.write_i32(0);
    })?;
    assert_eq!(rep.read_i32().unwrap(), 1, "typed object marker");
    let s = ParceledListSlice::<rbabi_notif::sbn::StatusBarNotification>::read_checked(&mut rep).unwrap();
    Ok(s.items)
}

pub fn comp(pkg: &str, cls: &str) -> ComponentName {
    ComponentName::new(pkg, cls)
}
