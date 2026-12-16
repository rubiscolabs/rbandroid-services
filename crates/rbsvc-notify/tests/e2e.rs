//! servicemanager + rbsvc-notify + an app process + a listener process over a real binder device (run in the VM rig).
//! The notification carries a file descriptor (an ashmem-style bitmap in its extras) and binder objects (PendingIntents),
//! the listener gets oneway callbacks, and the app's uid is the real one the driver reports.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use rbabi_app::FdHandle;
use rbabi_intent::{ParceledListSlice, PendingIntent};
use rbabi_notif::bitmap::{Bitmap, BitmapBlob};
use rbabi_notif::extras::ExtrasBuilder;
use rbabi_notif::icon::Icon;
use rbabi_notif::keys::*;
use rbabi_notif::notification::Notification;
use rbabi_notif::ranking::RankingUpdate;
use rbabi_notif::sbn::StatusBarNotification;
use rbbinder::{binderfs, FnService, Parcel, Parcelable, ProcessState, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_notification_manager::{DESCRIPTOR, NotificationManagerProxy, INotificationManager, transactions as tx};
use rbifaces::r#gen::android::service::notification::i_notification_listener::{DESCRIPTOR as NLS, transactions as nls};
use rbnotify::Config;
use rbnotify::consts::*;
use rbsm::ServiceManager;
use rbsvc_notify::env::{BinderCaller, StaticEnv};
use rbsvc_notify::{install, NotifyServer, RecordingShell, ShellEvent, SERVICE_NAME};

const APP_UID: u32 = 10123;
const APP_PKG: &str = "com.example.app";

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

fn fake_binder() -> SpIBinder {
    fn noop(_: u32, _: &mut Parcel, _: &mut Parcel, _: u32) -> i32 {
        0
    }
    SpIBinder::new_local(FnService { descriptor: "test.I".into(), f: noop })
}

fn get_service(cm: &SpIBinder, name: &str) -> SpIBinder {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap().expect("service registered")
}

fn call(b: &SpIBinder, code: u32, fill: impl FnOnce(&mut Parcel)) -> rbbinder::Result<Parcel> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    fill(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

/// The app process: posts a notification carrying an fd and binders, reads it back, exits with its uid.
fn app_child(dev: &str) {
    let ps = ProcessState::open(dev, 2).unwrap();
    ps.start_thread_pool();
    // drop to the app uid *after* opening the device (binder records the opener's credentials; the driver reports the
    // sender uid of the transaction)
    // SAFETY: plain setuid on our own process, root in the VM.
    let rc = unsafe { libc::setuid(APP_UID) };
    eprintln!("child: setuid -> {rc}");
    let mgr = get_service(&ps.context_manager(), SERVICE_NAME);

    // channel, via the hand marshalled call
    let mut ch = rbabi_notif::channel::NotificationChannel::new("c", "Chan", 3);
    ch.sound = None;
    ch.audio_attributes = None;
    call(&mgr, tx::CREATE_NOTIFICATION_CHANNELS, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(1);
        ParceledListSlice::new("android.app.NotificationChannel", vec![ch]).write_inline(d);
    })
    .unwrap();

    // a notification with a file descriptor (large icon bitmap in an ashmem-style blob) and binder objects
    let raw = unsafe { libc::memfd_create(c"bm".as_ptr(), 0) };
    // SAFETY: fresh descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut bm = Bitmap::in_place(1, 1, 4, vec![1, 2, 3, 4]);
    bm.blob = BitmapBlob::Ashmem { size: 4, fd: FdHandle::new(fd) };
    let pi = fake_binder();
    let mut n = Notification::default();
    n.when = 1_700_000_000_000;
    n.creation_time = n.when;
    n.small_icon = Some(Icon::with_resource(APP_PKG, 7));
    n.large_icon = Some(Icon::with_bitmap(bm));
    n.channel_id = Some("c".into());
    n.content_intent = Some(PendingIntent::new(pi.clone()));
    n.all_pending_intents = Some(vec![PendingIntent::new(pi)]);
    n.extras = Some(ExtrasBuilder::new().char_sequence(EXTRA_TITLE, &"over the wire".into()).build());
    call(&mgr, tx::ENQUEUE_NOTIFICATION_WITH_TAG, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some(APP_PKG));
        d.write_string16(Some("tag"));
        d.write_i32(11);
        d.write_i32(1);
        n.write(d).unwrap();
        d.write_i32(0);
    })
    .unwrap();

    // read back what the service holds for us
    let mut rep = call(&mgr, tx::GET_APP_ACTIVE_NOTIFICATIONS, |d| {
        d.write_string16(Some(APP_PKG));
        d.write_i32(0);
    })
    .unwrap();
    assert_eq!(rep.read_i32().unwrap(), 1);
    let items = ParceledListSlice::<StatusBarNotification>::read_checked(&mut rep).unwrap().items;
    assert_eq!(items.len(), 1);
    let s = &items[0];
    assert_eq!(s.notification.title().as_deref(), Some("over the wire"));
    assert!(matches!(&s.notification.large_icon.as_ref().unwrap().data, rbabi_notif::icon::IconData::Bitmap(b) if matches!(b.blob, BitmapBlob::Ashmem { .. })), "the descriptor survived two driver hops");
    println!("CHILD_UID {}", s.uid);
    // and the generated proxy works over the driver too
    assert!(NotificationManagerProxy::new(mgr.clone()).are_notifications_enabled(APP_PKG).unwrap());
    std::process::exit(0);
}

#[test]
fn app_post_and_listener_callbacks_over_a_real_binder_device() {
    if let Ok(dev) = std::env::var("RB_NOTIFY_E2E_CHILD") {
        app_child(&dev);
    }
    let dev = device("notify-e2e");
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    // the service: real calling uid/pid from the driver, a static package table
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let env = StaticEnv::new();
    env.add_package(APP_PKG, APP_UID as i32, 35, false);
    env.add_package("android", 1000, 36, true);
    env.grant(PERM_POST_NOTIFICATIONS, APP_UID as i32);
    let mut e = env.into_env();
    e.caller = Arc::new(BinderCaller);
    let server = NotifyServer::new(e, Config::default());
    let shell = RecordingShell::new();
    server.set_shell(shell.clone()).unwrap();
    install(&srv_ps.context_manager(), &server).unwrap();

    // a listener in this process but on its own connection: root, so it is "system" and may register any component
    let lis_ps = ProcessState::open(&dev, 4).unwrap();
    lis_ps.start_thread_pool();
    let events: Arc<Mutex<Vec<(u32, Vec<u8>)>>> = Arc::new(Mutex::new(vec![]));
    let ev2 = events.clone();
    let listener = SpIBinder::new_local(FnService {
        descriptor: NLS.to_string(),
        f: move |code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32| -> i32 {
            // decode inside the callback: the parcel (with its fd) is only valid here
            if code == nls::ON_NOTIFICATION_POSTED_FULL {
                assert!(data.enforce_interface(NLS));
                assert_eq!(data.read_i32().unwrap(), 1);
                let sbn = StatusBarNotification::read_from_parcel(data).expect("SBN over the driver");
                assert_eq!(data.read_i32().unwrap(), 1);
                let upd = RankingUpdate::read_from_parcel(data).expect("ranking update with its shared memory");
                ev2.lock().unwrap().push((code, format!("{}|{}", sbn.key(), upd.rankings.len()).into_bytes()));
            } else {
                ev2.lock().unwrap().push((code, vec![]));
            }
            0
        },
    });
    let lis_mgr = get_service(&lis_ps.context_manager(), SERVICE_NAME);
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    d.write_strong_binder(Some(&listener));
    d.write_i32(1);
    rbabi_intent::ComponentName::new("com.example.nls", "com.example.nls.S").write_to_parcel(&mut d);
    d.write_i32(0);
    let mut rep = lis_mgr.transact(tx::REGISTER_LISTENER, &d, 0).unwrap();
    Status::read_header(&mut rep).unwrap();

    // the app as a child process
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "app_post_and_listener_callbacks_over_a_real_binder_device", "--nocapture", "--test-threads=1"])
        .env("RB_NOTIFY_E2E_CHILD", &dev)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&child.stdout).into_owned() + &String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success(), "app child failed:\n{out}");
    let at = out.find("CHILD_UID ").unwrap_or_else(|| panic!("no uid line in\n{out}"));
    let seen_uid: i32 = out[at + 10..].split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(seen_uid, APP_UID as i32, "the driver's sender uid reached the service");
    eprintln!("notification uid recorded by the service: {seen_uid}\n{out}");

    // the shell and the listener were told (oneway callbacks cross the driver asynchronously)
    for _ in 0..200 {
        if events.lock().unwrap().iter().any(|(c, _)| *c == nls::ON_NOTIFICATION_POSTED_FULL) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let ev = events.lock().unwrap().clone();
    let posted = ev.iter().find(|(c, _)| *c == nls::ON_NOTIFICATION_POSTED_FULL).unwrap_or_else(|| panic!("no posted callback: {ev:?}"));
    let text = String::from_utf8(posted.1.clone()).unwrap();
    assert!(text.starts_with(&format!("0|{APP_PKG}|11|tag|")) && text.ends_with("|1"), "{text}");
    assert!(shell.take().iter().any(|e| matches!(e, ShellEvent::Posted { key, .. } if key.starts_with(&format!("0|{APP_PKG}|11|tag|")))));
    let _ = (RankingUpdate::default(), tx::CANCEL_ALL_NOTIFICATIONS);
}
