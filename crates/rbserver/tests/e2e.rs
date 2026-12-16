//! servicemanager + rbserver + a client, over a real binder device (run in the VM rig).

use std::sync::Arc;

use rbbinder::{binderfs, status::*, Parcel, ProcessState, SpIBinder, Status};
use rbserver::{sm, stub::TraceLog, Server};
use rbsm::ServiceManager;

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

#[test]
fn rbserver_registers_its_roster_with_a_real_servicemanager_and_a_client_finds_it() {
    let dev = device("e2e");

    // servicemanager: the context manager of the device
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    let svc_mgr = ServiceManager::new();
    sm_ps.become_context_manager(Arc::new(svc_mgr.clone())).unwrap();
    sm_ps.start_thread_pool();

    // rbserver: registers the roster
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
    let server = Server::build(log.clone());
    let n = server.register_all(&srv_ps.context_manager()).unwrap();
    assert!(n >= 100);

    // a client process
    let app_ps = ProcessState::open(&dev, 2).unwrap();
    let cm = app_ps.context_manager();
    let names = sm::list_services(&cm, 0b1111).unwrap();
    assert_eq!(names.len(), n);
    let activity = sm::get_service(&cm, "activity").unwrap().expect("activity registered");
    assert!(activity.ping());
    assert_eq!(activity.interface_descriptor().unwrap(), "android.app.IActivityManager");

    // an unimplemented call comes back as UnsupportedOperationException and is logged
    let mut d = Parcel::new();
    d.write_interface_token("android.app.IActivityManager");
    let mut r = activity.transact(42, &d, 0).unwrap();
    let e = Status::read_header(&mut r).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_UNSUPPORTED_OPERATION));
    assert_eq!(log.total(), 1);
    assert!(sm::get_service(&cm, "no-such-service").unwrap().is_none());
    let _: Option<SpIBinder> = None;
}

#[test]
fn services_die_with_their_process() {
    // A second process (re-exec) registers a service and exits: the servicemanager must drop it.
    if let Ok(dev) = std::env::var("RB_E2E_CHILD_DEVICE") {
        let ps = ProcessState::open(&dev, 2).unwrap();
        ps.start_thread_pool();
        let log = Arc::new(TraceLog::to(Box::new(std::io::sink())));
        let svc = Server::build(log);
        let (_, b) = &svc.services()[0];
        sm::add_service(&ps.context_manager(), "ephemeral", b, false, 8).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::process::exit(0);
    }
    let dev = device("e2e-death");
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();
    let client = ProcessState::open(&dev, 2).unwrap();
    let cm = client.context_manager();

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "services_die_with_their_process", "--nocapture", "--test-threads=1"])
        .env("RB_E2E_CHILD_DEVICE", &dev)
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if sm::get_service(&cm, "ephemeral").unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(sm::get_service(&cm, "ephemeral").unwrap().is_some());
    child.wait().unwrap();
    for _ in 0..200 {
        if sm::get_service(&cm, "ephemeral").unwrap().is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("servicemanager still lists the dead process's service");
}
