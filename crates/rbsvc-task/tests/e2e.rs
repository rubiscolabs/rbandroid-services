//! The whole conversation over a real binder device (run in the VM rig): servicemanager, the task service,
//! and an "app" with its own driver connection that receives `scheduleTransaction` and answers through the
//! activity-client controller it was handed in the launch item.

mod common;
use common::*;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rbabi_intent::ComponentName;
use rbabi_lifecycle::*;
use rbbinder::{binderfs, status::{OK, UNKNOWN_TRANSACTION}, Parcel, ProcessState, Remotable, SpIBinder, Status, StatusT};
use rbifaces::r#gen::android::app::i_activity_client_controller::{ActivityClientControllerProxy, IActivityClientController};
use rbifaces::r#gen::android::app::i_activity_task_manager::{ActivityTaskManagerProxy, IActivityTaskManager};
use rbsm::ServiceManager;
use rbsvc_task::fakes::*;
use rbsvc_task::*;

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

fn sm_call(cm: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    build(&mut d);
    let mut r = cm.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    sm_call(cm, 1, |d| d.write_str16(name)).unwrap().read_strong_binder().unwrap()
}

fn add_service(cm: &SpIBinder, name: &str, b: &SpIBinder) {
    sm_call(cm, 5, |d| {
        d.write_str16(name);
        d.write_strong_binder(Some(b));
        d.write_bool(false);
        d.write_i32(8);
    })
    .unwrap();
}

struct Thread {
    log: Arc<Mutex<Vec<ClientTransaction>>>,
}
impl Remotable for Thread {
    fn descriptor(&self) -> String {
        APPLICATION_THREAD_DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _r: &mut Parcel, _f: u32) -> StatusT {
        if code == SCHEDULE_TRANSACTION {
            match read_schedule_transaction(data) {
                Ok(t) => {
                    self.log.lock().unwrap().push(t);
                    OK
                }
                Err(e) => e,
            }
        } else {
            UNKNOWN_TRANSACTION
        }
    }
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn service(clock: Arc<dyn Clock>, resolver: FakePackageResolver) -> (TaskService, RecordingProcessStarter) {
    let starter = RecordingProcessStarter::new();
    let hosts = Hosts {
        resolver: Arc::new(resolver),
        starter: Arc::new(starter.clone()),
        wm: Arc::new(NoopWm),
        shell: Arc::new(NoopShell),
        clock,
        permissions: Arc::new(AllowAllPermissions),
    };
    (TaskService::new(TaskServiceConfig::default(), hosts), starter)
}

#[test]
fn the_activity_lifecycle_over_a_real_binder_device() {
    let dev = device("task-e2e");
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    // the server process
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let resolver = FakePackageResolver::new();
    resolver.add_activity(info("com.example", "com.example.A", 10100));
    resolver.add_activity(info("com.example", "com.example.B", 10100));
    let (svc, starter) = service(Arc::new(SystemClock::new()), resolver);
    let _timer = svc.spawn_timer();
    install(&srv_ps.context_manager(), &svc).unwrap();

    // the app process: its IApplicationThread is published so that "the activity manager" (this test, in the
    // server process) can fetch a proxy for `process_attached`
    let app_ps = ProcessState::open(&dev, 4).unwrap();
    app_ps.start_thread_pool();
    let log = Arc::new(Mutex::new(Vec::new()));
    let thread = SpIBinder::Local(Arc::new(Thread { log: log.clone() }));
    add_service(&app_ps.context_manager(), "fake_app_thread", &thread);

    // the app finds the service and starts activity A (a Java-style call, null resultTo/options)
    let atm = get_service(&app_ps.context_manager(), "activity_task").expect("activity_task is registered");
    assert_eq!(atm.interface_descriptor().unwrap(), "android.app.IActivityTaskManager");
    let mut d = Parcel::new();
    d.write_interface_token(ATM);
    d.write_strong_binder(Some(&thread));
    d.write_string16(Some("com.example"));
    d.write_string16(None);
    rbbinder::parcelable::write_typed_object(&mut d, Some(&launcher("com.example", "com.example.A")));
    d.write_string16(None);
    d.write_strong_binder(None);
    d.write_string16(None);
    d.write_i32(-1);
    d.write_i32(0);
    d.write_i32(0);
    d.write_i32(0);
    let mut r = atm.transact(1, &d, 0).unwrap();
    // the calling thread is not attached yet: START_PERMISSION_DENIED (the real server checks the caller app)
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), rbtask::start::START_PERMISSION_DENIED);

    // the shell starts A (no caller thread)
    let mut i = launcher("com.example", "com.example.A");
    i.add_flags(0);
    assert_eq!(svc.start_activity_as_shell(&i, 0).unwrap(), 0);
    wait_for("the process start", || (starter.requests().len() == 1).then_some(()));

    // the AM adapter attaches the process with the app's thread (a remote proxy in the server process)
    let proxy = get_service(&srv_ps.context_manager(), "fake_app_thread").unwrap();
    assert!(matches!(proxy, SpIBinder::Remote(_)));
    svc.process_attached(app_ps_pid(), 10100, "com.example", proxy);

    let txs = wait_for("Launch+Resume", || {
        let l = log.lock().unwrap();
        (l.len() >= 1).then(|| l.clone())
    });
    let launch = launch_of(&txs[0]).expect("Launch");
    assert_eq!(launch.info.component.item.name.as_deref(), Some("com.example.A"));
    assert_eq!(launch.intent.action.as_deref(), Some("android.intent.action.MAIN"));
    assert!(matches!(txs[0].items[1], ClientTransactionItem::ResumeActivity(_)));
    // the token and the controller are remote proxies in the app process: they work over the driver
    let token_a = launch.activity_token.0.clone();
    assert!(matches!(token_a, SpIBinder::Remote(_)));
    let acc = ActivityClientControllerProxy::new(launch.activity_client_controller.clone().expect("controller").0);
    acc.activity_resumed(&token_a, false).unwrap();
    assert_eq!(acc.get_task_for_activity(&token_a, false).unwrap(), 1);
    assert!(acc.is_top_of_task(&token_a).unwrap());
    assert_eq!(acc.get_launched_from_uid(&token_a).unwrap(), 1000);
    wait_for("resumed", || (svc.with_core(|c| c.activity_state(rbtask::ActivityToken(1))) == Some(rbtask::ActivityState::Resumed)).then_some(()));

    // the app starts B for a result through the *service it looked up*, naming its own thread and token
    let mut d = Parcel::new();
    d.write_interface_token(ATM);
    d.write_strong_binder(Some(&thread));
    d.write_string16(Some("com.example"));
    d.write_string16(None);
    rbbinder::parcelable::write_typed_object(&mut d, Some(&explicit("com.example", "com.example.B")));
    d.write_string16(None);
    d.write_strong_binder(Some(&token_a));
    d.write_string16(Some("who"));
    d.write_i32(5);
    d.write_i32(0);
    d.write_i32(0);
    d.write_i32(0);
    let mut r = atm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    assert_eq!(r.read_i32().unwrap(), 0);
    // A is paused first
    let txs = wait_for("pause", || {
        let l = log.lock().unwrap();
        l.iter().any(|t| t.items.iter().any(|i| matches!(i, ClientTransactionItem::PauseActivity(_)))).then(|| l.clone())
    });
    let pause = txs.iter().flat_map(|t| t.items.iter()).find_map(|i| match i {
        ClientTransactionItem::PauseActivity(p) => Some(p.clone()),
        _ => None,
    });
    let pause = pause.expect("Pause(A)");
    assert!(pause.activity_token.0.ptr_eq(&token_a) || matches!(pause.activity_token.0, SpIBinder::Remote(_)));
    acc.activity_paused(&token_a).unwrap();
    // then B is launched
    let txs = wait_for("launch of B", || {
        let l = log.lock().unwrap();
        l.iter().find_map(|t| launch_of(t).filter(|l| l.info.component.item.name.as_deref() == Some("com.example.B")).map(|_| l.clone()))
    });
    let lb = txs.iter().find_map(|t| launch_of(t).filter(|l| l.info.component.item.name.as_deref() == Some("com.example.B"))).unwrap();
    assert!(lb.activity_client_controller.is_none(), "the controller is only in the first launch of a process");
    // the intent the app passed arrives intact
    assert_eq!(lb.intent.component.as_ref().unwrap().class_name(), "com.example.B");
    assert!(svc.with_core(|c| c.check_invariants()).is_ok());

    // getTasks over the driver (a hand-built reply, decoded here)
    let mut d = Parcel::new();
    d.write_interface_token(ATM);
    d.write_i32(10);
    d.write_bool(false);
    d.write_bool(false);
    d.write_i32(0);
    let mut r = atm.transact(25, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    let tasks = rbbinder::parcelable::read_typed_list::<RunningTaskInfo>(&mut r).unwrap().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].task.top_activity.as_ref().unwrap().class_name(), "com.example.B");
    assert!(matches!(tasks[0].task.token.0 .0, SpIBinder::Remote(_)), "the WindowContainerToken crossed the driver as a binder");

    // the generated proxy against the real service: a plain method
    let proxy = ActivityTaskManagerProxy::new(atm.clone());
    assert!(!proxy.is_top_activity_immersive().unwrap());
    assert_eq!(proxy.get_device_configuration_info().unwrap().req_gl_es_version, 0x30002);
    svc.shutdown();
}

fn app_ps_pid() -> i32 {
    std::process::id() as i32
}

#[test]
fn the_death_of_an_app_process_reaches_the_core_through_the_death_notification() {
    // A child process publishes its IApplicationThread and exits: binder tells the service.
    if let Ok(dev) = std::env::var("RB_E2E_TASK_CHILD") {
        let ps = ProcessState::open(&dev, 2).unwrap();
        ps.start_thread_pool();
        let log = Arc::new(Mutex::new(Vec::new()));
        let thread = SpIBinder::Local(Arc::new(Thread { log: log.clone() }));
        add_service(&ps.context_manager(), "child_thread", &thread);
        // live until the parent has seen a Launch, then die abruptly
        let t0 = Instant::now();
        while log.lock().unwrap().is_empty() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::process::exit(0);
    }
    let dev = device("task-death");
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();
    let srv_ps = ProcessState::open(&dev, 4).unwrap();
    srv_ps.start_thread_pool();
    let resolver = FakePackageResolver::new();
    resolver.add_activity(info("com.example", "com.example.A", 10100));
    let (svc, starter) = service(Arc::new(SystemClock::new()), resolver);
    install(&srv_ps.context_manager(), &svc).unwrap();

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_death_of_an_app_process_reaches_the_core_through_the_death_notification", "--nocapture", "--test-threads=1"])
        .env("RB_E2E_TASK_CHILD", &dev)
        .spawn()
        .unwrap();
    let cm = srv_ps.context_manager();
    let thread = wait_for("the child's thread", || get_service(&cm, "child_thread"));
    assert_eq!(svc.start_activity_as_shell(&launcher("com.example", "com.example.A"), 0).unwrap(), 0);
    svc.process_attached(child.id() as i32, 10100, "com.example", thread);
    assert_eq!(svc.directory().len(), 1);
    // the child saw the Launch transaction and exits
    child.wait().unwrap();
    wait_for("the death to be noticed", || svc.directory().is_empty().then_some(()));
    // an activity that had not reported resumed still has its saved-state marker: it is kept and its process is
    // restarted (`ActivityRecord.handleAppDied`)
    wait_for("the restart", || (starter.requests().len() == 2).then_some(()));
    assert!(svc.with_core(|c| c.check_invariants()).is_ok());
    let _ = ComponentName::new("a", "b");
}
