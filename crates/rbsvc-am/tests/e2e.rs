//! The `activity` service over a real binder device (run in the VM rig): a servicemanager, the service registered with
//! it, a shell client, and a REAL separate app process (this test binary re-executed as uid 10001 under a binderfs
//! device) that attaches, receives `bindApplication`, a service lifecycle and a broadcast, with real pids/uids and the
//! real `calling_pid()/calling_uid()` of the kernel.

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use rbabi_am as am;
use rbabi_intent::{ComponentName, Intent, IntentFilter};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::{binderfs, Parcel, ProcessState, SpIBinder, Status};
use rbifaces::r#gen::android::app::i_activity_manager::IActivityManager;
use rbsm::ServiceManager;
use rbsvc_am::fakes::*;
use rbsvc_am::*;
use std::result::Result;

const TEST: &str = "activity_service_over_a_real_binder_device";
const APP_UID: i32 = 10001;

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    let p = binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap();
    // the app child runs as uid 10001 and must be able to open it
    let _ = std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o666));
    p
}

/// Spawns the app child as `uid` (real fork+exec of this test binary).
struct ChildStarter {
    dev: std::path::PathBuf,
    children: std::sync::Mutex<Vec<std::process::Child>>,
    lines: std::sync::mpsc::Sender<String>,
}

impl ProcessStarter for ChildStarter {
    fn start(&self, req: &rbproc::ProcessStartRequest) -> Result<i32, String> {
        let uid = req.uid as u32;
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env("RB_AM_E2E_ROLE", "app")
            .env("RB_AM_E2E_DEVICE", &self.dev)
            .env("RB_AM_E2E_SEQ", req.start_seq.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // SAFETY: setgid/setuid between fork and exec, async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgid(uid) != 0 || libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id() as i32;
        let out = child.stdout.take().unwrap();
        let tx = self.lines.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                // libtest prints "test <name> ... " without a newline before our line
                if let Some(i) = l.find("APP:") {
                    let _ = tx.send(l[i..].to_string());
                }
            }
        });
        self.children.lock().unwrap().push(child);
        Ok(pid)
    }
}

fn wait_for<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t0.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn app_main() {
    let dev = std::env::var("RB_AM_E2E_DEVICE").unwrap();
    let seq: i64 = std::env::var("RB_AM_E2E_SEQ").unwrap().parse().unwrap();
    let ps = ProcessState::open(&dev, 4).expect("open binder as the app");
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let activity = rbserver_get(&cm, "activity");
    let am = rbifaces::r#gen::android::app::i_activity_manager::ActivityManagerProxy::new(activity.clone());
    let app = FakeApp::new(std::process::id() as i32, unsafe { libc::getuid() } as i32);
    am.attach_application(&app.binder(), seq).expect("attachApplication");
    let say = |s: &str| {
        println!("APP:{s}");
    };
    let bind = wait_for("bindApplication", Duration::from_secs(10), || app.events().into_iter().find_map(|e| if let Ev::Bind(b) = e { Some(b) } else { None }));
    assert_eq!(bind.package_name.as_deref(), Some("com.e2e"));
    assert_eq!(bind.info.as_ref().unwrap().uid, unsafe { libc::getuid() } as i32);
    say("BOUND");
    am.finish_attach_application(seq, 0).expect("finishAttachApplication");
    wait_for("scheduleCreateService", Duration::from_secs(10), || app.events().iter().any(|e| matches!(e, Ev::CreateService { .. })).then_some(()));
    say("CREATED");
    let args = wait_for("scheduleServiceArgs", Duration::from_secs(10), || {
        app.events().into_iter().find_map(|e| if let Ev::ServiceArgs(a) = e { Some(a) } else { None })
    });
    assert_eq!(args[0].start_id, 1);
    say("STARTED");
    let tok = app.token("service");
    am.service_done_executing(&tok, 1, 1, 1).expect("serviceDoneExecuting");
    // register a receiver (what Context.registerReceiver sends)
    let (rcv, _) = fake_receiver();
    let f = IntentFilter::with_action("e2e.PING");
    let mut d = Parcel::new();
    d.write_interface_token(AM_DESC);
    write_register(&mut d, &app.binder(), "com.e2e", Some(&rcv), &f, 2);
    let mut r = activity.transact(am::calls::code::REGISTER_RECEIVER_WITH_FEATURE, &d, 0).expect("transact");
    Status::read_header(&mut r).expect("registerReceiverWithFeature");
    say("REGISTERED");
    let call = wait_for("scheduleRegisteredReceiver", Duration::from_secs(10), || {
        app.events().into_iter().find_map(|e| if let Ev::Registered { call } = e { Some(call) } else { None })
    });
    assert_eq!(call.intent.action.as_deref(), Some("e2e.PING"));
    assert_eq!(call.data, None);
    say("BROADCAST");
    wait_for("scheduleStopService", Duration::from_secs(10), || app.events().iter().any(|e| matches!(e, Ev::StopService)).then_some(()));
    say("STOPPED");
    std::process::exit(0);
}

fn rbserver_get(cm: &SpIBinder, name: &str) -> SpIBinder {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap().expect("service registered")
}

#[test]
fn activity_service_over_a_real_binder_device() {
    if std::env::var("RB_AM_E2E_ROLE").as_deref() == Ok("app") {
        app_main();
    }
    if binderfs::sandbox_mount().is_none() {
        eprintln!("skipped: no binderfs (run through tools/vm/run.sh, the cargo runner)");
        return;
    }
    let dev = device("am-e2e");

    // servicemanager
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    // the activity service (system_server's process state), real clock + timer thread
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let (tx, rx) = std::sync::mpsc::channel();
    let starter = Arc::new(ChildStarter { dev: dev.clone(), children: Default::default(), lines: tx });
    let mut fakes = Fakes::new();
    let clock = Arc::new(SystemClock);
    fakes.perms = Arc::new(FakePerms::allow_all());
    let mut host = fakes.host();
    host.clock = clock.clone();
    host.scheduler = rbsvc_am::timer::ThreadScheduler::new(clock);
    host.starter = starter.clone();
    host.kernel = Arc::new(rbsvc_am::kernel::LinuxKernelOps::new());
    let am_ = ActivityManager::new(host, AmOptions::default());
    let app = fakes.packages.add_app("com.e2e", APP_UID);
    fakes.packages.add_service(&app, "com.e2e.Svc");
    fakes.perms.background_exempt.lock().unwrap().push(APP_UID);
    let installed = am_.install(&srv_ps.context_manager()).expect("install");
    assert!(installed.names.contains(&"activity".to_string()));

    // the shell (this test process, uid 0)
    let client_ps = ProcessState::open(&dev, 2).unwrap();
    let activity = rbserver_get(&client_ps.context_manager(), "activity");
    assert_eq!(activity.interface_descriptor().unwrap(), "android.app.IActivityManager");

    // startService from the shell: the service manager hands out the real object; the app is forked by the starter
    let mut d = Parcel::new();
    d.write_interface_token(AM_DESC);
    d.write_strong_binder(None);
    write_typed_object(&mut d, Some(&intent_for("com.e2e", "com.e2e.Svc")));
    d.write_string16(None);
    d.write_bool(false);
    d.write_str16("com.shell");
    d.write_string16(None);
    d.write_i32(0);
    let mut r = activity.transact(am::calls::code::START_SERVICE, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    let c: ComponentName = read_typed_object(&mut r).unwrap().expect("service started");
    assert_eq!((c.package_name(), c.class_name()), ("com.e2e", "com.e2e.Svc"));

    let mut seen = Vec::new();
    let mut want = |tag: &str| {
        let t0 = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(l) => {
                    seen.push(l.clone());
                    if l == format!("APP:{tag}") {
                        return;
                    }
                }
                Err(_) => assert!(t0.elapsed() < Duration::from_secs(30), "waiting for {tag}, saw {seen:?}"),
            }
        }
    };
    want("BOUND");
    want("CREATED");
    want("STARTED");
    want("REGISTERED");

    // the process is a real one: its pid/uid are what the kernel reported on its attachApplication
    let dir = am_.process_directory();
    let child_pid = starter.children.lock().unwrap()[0].id() as i32;
    let snap = dir.process_by_pid(child_pid).expect("attached process");
    assert_eq!((snap.uid, snap.process_name.as_str(), snap.ready), (APP_UID, "com.e2e", true));

    // a broadcast from the shell reaches the receiver registered by the app, over the real driver
    let mut d = Parcel::new();
    d.write_interface_token(AM_DESC);
    write_plain_broadcast(&mut d, &dummy(), &Intent::with_action("e2e.PING"));
    // the caller is the shell: a null `caller` is what `am broadcast` sends
    let mut d2 = Parcel::new();
    d2.write_interface_token(AM_DESC);
    d2.write_strong_binder(None);
    d2.write_string16(None);
    write_typed_object(&mut d2, Some(&Intent::with_action("e2e.PING")));
    d2.write_string16(None);
    d2.write_strong_binder(None);
    d2.write_i32(-1);
    d2.write_string16(None);
    d2.write_i32(0);
    d2.write_string_array(None);
    d2.write_string_array(None);
    d2.write_string_array(None);
    d2.write_i32(-1);
    d2.write_i32(0);
    d2.write_bool(false);
    d2.write_bool(false);
    d2.write_i32(0);
    drop(d);
    let mut r = activity.transact(am::calls::code::BROADCAST_INTENT_WITH_FEATURE, &d2, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    // the app is a freshly attached cached process: its queue is deferred until it is active/the 500 ms delay + timer
    // (real clock + real timer thread drive the delivery)
    want("BROADCAST");

    // stopService
    let mut d = Parcel::new();
    d.write_interface_token(AM_DESC);
    d.write_strong_binder(None);
    write_typed_object(&mut d, Some(&intent_for("com.e2e", "com.e2e.Svc")));
    d.write_string16(None);
    d.write_i32(0);
    let mut r = activity.transact(am::calls::code::STOP_SERVICE, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 1);
    want("STOPPED");

    // the app exited: binder death of its IApplicationThread removes the process from the directory
    let mut child = starter.children.lock().unwrap().remove(0);
    let st = child.wait().unwrap();
    assert!(st.success(), "app child failed: {st:?}");
    wait_for("process removal", Duration::from_secs(10), || dir.process_by_pid(child_pid).is_none().then_some(()));
    let _ = (Intent::new(), client_ps);
}
