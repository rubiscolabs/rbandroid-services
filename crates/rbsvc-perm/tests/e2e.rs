//! The services over a real binder device (run in the VM rig): servicemanager + `PermService` + clients in other
//! `ProcessState`s, and in child processes for what only a real process death can show.
//!
//! The server's `my_pid` is set to 1 so that calls from this test process are *not* "from the system process itself":
//! they are root (uid 0) callers, which hold every permission, and the uid / pid the service sees are the kernel's.

mod common;
use common::*;

use std::sync::Arc;
use std::time::{Duration, Instant};

use rbabi_perm::AttributionSourceState;
use rbbinder::{Parcel, ProcessState, SpIBinder, binderfs};
use rbifaces::r#gen::android::os::i_service_manager::{IServiceManager, ServiceManagerProxy};
use rbifaces::r#gen::android::permission::i_permission_manager::{IPermissionManager, PermissionManagerProxy};
use rbifaces::r#gen::com::android::internal::app::i_app_ops_service::{AppOpsServiceProxy, IAppOpsService};
use rbperm::appops::{MODE_ALLOWED, MODE_IGNORED};
use rbperm::{PermissionConfig, AppOpsConfig};
use rbsm::ServiceManager;
use rbsvc_perm::callbacks::sink::{CallbackEvent as Ev, Recorder};
use rbsvc_perm::client::{AppOpsClient, PermissionCheckerClient, PermissionManagerClient};
use rbsvc_perm::{Deps, PackageEvents, PermService};

fn device(name: &str) -> std::path::PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

struct World {
    _sm_ps: Arc<ProcessState>,
    _srv_ps: Arc<ProcessState>,
    svc: Arc<PermService>,
    dev: std::path::PathBuf,
}

fn world(name: &str) -> World {
    let dev = device(name);
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();

    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();
    let clock = TestClock::new();
    let mut deps = Deps::new(Box::new(SharedStore::default()));
    deps.clock = clock;
    deps.my_pid = Some(1);
    let svc = PermService::new(system_config(), PermissionConfig::default(), AppOpsConfig::default(), deps);
    svc.package_added(platform_package());
    for (n, uid) in [("com.app1", 10_001), ("com.app2", 10_002)] {
        svc.package_added(app(n, uid, 34, &[CAMERA, MIC, INTERNET]));
        svc.package_installed(n, 0, &rbperm::InstalledParams::default());
    }
    rbsvc_perm::install(&srv_ps.context_manager(), &svc).unwrap();
    World { _sm_ps: sm_ps, _srv_ps: srv_ps, svc, dev }
}

fn client_ps(dev: &std::path::Path) -> (Arc<ProcessState>, SpIBinder) {
    let ps = ProcessState::open(dev, 4).unwrap();
    ps.start_thread_pool();
    let cm = ps.context_manager();
    (ps, cm)
}

fn service(cm: &SpIBinder, name: &str) -> SpIBinder {
    ServiceManagerProxy::new(cm.clone()).get_service(name).unwrap().unwrap_or_else(|| panic!("{name} not registered"))
}

#[test]
fn the_five_services_answer_over_the_driver_with_the_exact_wire() {
    let w = world("e2e-wire");
    let (_ps, cm) = client_ps(&w.dev);
    let pm_b = service(&cm, "permissionmgr");
    let pm = PermissionManagerProxy::new(pm_b.clone());
    let pmc = PermissionManagerClient(pm_b.clone());
    // generated-stub methods
    assert_eq!(pm.check_permission("com.app1", INTERNET, "default:0", 0).unwrap(), 0);
    assert_eq!(pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), -1);
    pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0).unwrap();
    assert_eq!(pm.check_permission("com.app1", CAMERA, "default:0", 0).unwrap(), 0);
    // hand-written methods: typed objects, ParceledListSlice, Map
    let info = pmc.get_permission_info(CAMERA, "com.app1", 0).unwrap().unwrap();
    assert_eq!(info.group.as_deref(), Some("android.permission-group.CAMERA"));
    assert_eq!(pmc.get_all_permission_groups(0).unwrap().len(), 8);
    let states: std::collections::BTreeMap<_, _> = pmc.get_all_permission_states("com.app1", "default:0", 0).unwrap().into_iter().collect();
    assert!(states[CAMERA].granted);
    assert!(pmc.get_split_permissions().unwrap().len() >= 7);

    // attribution sources: the token comes back from the kernel as a proxy and goes back in as the server's own object
    let st = AttributionSourceState { uid: 0, package_name: None, next: Some(vec![]), ..Default::default() };
    // (uid 0 / no package: root may only register a source whose package belongs to uid 0; app1 is not) -> SecurityException
    assert!(pmc.register_attribution_source(&st).is_err());
    let mut st = AttributionSourceState::new(10_001, "com.app1", None);
    st.next = Some(vec![]);
    // root is not the app's uid: needs UPDATE_APP_OPS_STATS, which root holds
    let token = pmc.register_attribution_source(&st).unwrap().expect("token");
    assert!(matches!(token, SpIBinder::Remote(_)), "the token is the server's object, a proxy for us");
    let mut with = st.clone();
    with.token = Some(token.clone());
    assert!(pmc.is_registered_attribution_source(&with).unwrap());
    assert_eq!(pm.get_registered_attribution_source_count(10_001).unwrap(), 1);
    drop(with);
    drop(token);
    wait_for("the token to be released and pruned", || pm.get_registered_attribution_source_count(10_001).unwrap() == 0);

    // appops
    let ao_b = service(&cm, "appops");
    let ao = AppOpsServiceProxy::new(ao_b.clone());
    let aoc = AppOpsClient(ao_b.clone());
    let camera = ao.permission_to_op_code(CAMERA).unwrap();
    let r = aoc.note_operation(camera, 10_001, "com.app1", Some("tag"), false, "", false).unwrap();
    assert_eq!((r.op_mode, r.op_code, r.package_name.as_deref()), (MODE_ALLOWED, camera, Some("com.app1")));
    let ops = aoc.get_ops_for_package(10_001, "com.app1", Some(&[camera])).unwrap().unwrap();
    assert_eq!(ops[0].ops[0].op, camera);
    let pkgs = aoc.get_packages_for_ops(Some(&[camera])).unwrap().unwrap();
    assert!(pkgs.iter().any(|p| p.package_name == "com.app1"));
    let big = aoc.get_packages_for_ops_for_device(None, "default:0").unwrap().unwrap();
    assert!(!big.is_empty());

    // permission checker over the driver
    let chk = PermissionCheckerClient(service(&cm, "permission_checker"));
    let mut s = AttributionSourceState::new(10_001, "com.app1", None);
    s.next = Some(vec![]);
    assert_eq!(chk.check_permission(CAMERA, &s, Some("m"), false, false, false, -1).unwrap(), 0);
    assert_eq!(chk.check_permission(MIC, &s, Some("m"), false, false, false, -1).unwrap(), 2);

    // native-facing IPermissionController
    use rbifaces::r#gen::android::os::i_permission_controller::{IPermissionController, PermissionControllerProxy};
    let pc = PermissionControllerProxy::new(service(&cm, "permission"));
    assert!(pc.check_permission(CAMERA, 1, 10_001).unwrap());
    assert!(pc.is_runtime_permission(CAMERA).unwrap());
}

#[test]
fn callbacks_cross_the_driver_to_a_process_state_of_their_own() {
    let w = world("e2e-callbacks");
    let (_ps, cm) = client_ps(&w.dev);
    let ao_b = service(&cm, "appops");
    let ao = AppOpsServiceProxy::new(ao_b.clone());
    let aoc = AppOpsClient(ao_b);
    let pm = PermissionManagerProxy::new(service(&cm, "permissionmgr"));
    let vib = ao.permission_to_op_code("android.permission.VIBRATE").unwrap_or(3);
    let vib = if vib < 0 { 3 } else { vib };

    let rec = Recorder::new();
    aoc.start_watching_mode(vib, Some("com.app1"), None, &rec.binder()).unwrap();
    ao.set_mode(vib, 10_001, "com.app1", MODE_IGNORED).unwrap();
    wait_for("opChanged", || !rec.is_empty());
    assert_eq!(rec.take(), vec![Ev::OpChanged { op: vib, uid: 10_001, package: Some("com.app1".into()), device: "default:0".into() }]);

    // permission listener + the grant
    pm.add_on_permissions_change_listener(&rec.binder()).unwrap();
    pm.grant_runtime_permission("com.app2", CAMERA, "default:0", 0).unwrap();
    wait_for("onPermissionsChanged", || rec.take().iter().any(|e| matches!(e, Ev::PermissionsChanged { uid: 10_002, .. })));

    // noted / started / active watchers and the async note
    let camera = ao.permission_to_op_code(CAMERA).unwrap();
    ao.start_watching_noted(&[camera], &rec.binder()).unwrap();
    ao.start_watching_started(&[camera], &rec.binder()).unwrap();
    ao.start_watching_active(&[camera], &rec.binder()).unwrap();
    // (async notes are delivered to the watcher of the *same uid* only: covered in process, root is not app2)
    let client = Recorder::new().binder();
    aoc.note_operation(camera, 10_002, "com.app2", None, false, "", false).unwrap();
    aoc.start_operation(&client, camera, 10_002, "com.app2", None, false, false, "", false, 0, -1).unwrap();
    wait_for("noted+started+active", || {
        let evs = rec.events.lock().unwrap();
        let has = |f: &dyn Fn(&Ev) -> bool| evs.iter().any(f);
        has(&|e| matches!(e, Ev::OpNoted { uid: 10_002, .. }))
            && has(&|e| matches!(e, Ev::OpStarted { uid: 10_002, .. }))
            && has(&|e| matches!(e, Ev::OpActiveChanged { active: true, .. }))
    });
    ao.finish_operation(&client, camera, 10_002, "com.app2", None).unwrap();
    wait_for("active=false", || rec.events.lock().unwrap().iter().any(|e| matches!(e, Ev::OpActiveChanged { active: false, .. })));
    // stopping really stops: the binder is forgotten once it has no registration
    ao.stop_watching_noted(&rec.binder()).unwrap();
    ao.stop_watching_started(&rec.binder()).unwrap();
    ao.stop_watching_active(&rec.binder()).unwrap();
    aoc.stop_watching_mode(&rec.binder()).unwrap();
    pm.remove_on_permissions_change_listener(&rec.binder()).unwrap();
    assert_eq!(w.svc.watcher_count(), 0);
}

// ---- child processes ---------------------------------------------------------------------------------------------------

fn child_main(kind: &str, dev: &str) -> ! {
    let ps = ProcessState::open(dev, 2).unwrap();
    ps.start_thread_pool();
    let cm = ps.context_manager();
    let ao_b = service(&cm, "appops");
    let aoc = AppOpsClient(ao_b.clone());
    let ao = AppOpsServiceProxy::new(ao_b);
    let camera = ao.permission_to_op_code(CAMERA).unwrap();
    match kind {
        "watcher" => {
            // a watcher of every kind, then wait to be killed
            let rec = Recorder::new();
            aoc.start_watching_mode(3, None, None, &rec.binder()).unwrap();
            ao.start_watching_active(&[camera], &rec.binder()).unwrap();
            ao.start_watching_started(&[camera], &rec.binder()).unwrap();
            let pm = PermissionManagerProxy::new(service(&cm, "permissionmgr"));
            pm.add_on_permissions_change_listener(&rec.binder()).unwrap();
        }
        "starter" => {
            // starts the op with a token of its own, then the data delivery of the permission checker with another
            let token = Recorder::new().binder();
            aoc.start_operation(&token, camera, 10_001, "com.app1", None, false, false, "", false, 0, -1).unwrap();
            let chk = PermissionCheckerClient(service(&cm, "permission_checker"));
            let mic = ao.permission_to_op_code(MIC).unwrap();
            let mut s = AttributionSourceState::new(10_001, "com.app1", None);
            s.next = Some(vec![]);
            s.token = Some(Recorder::new().binder());
            assert_eq!(chk.check_permission(MIC, &s, Some("m"), true, true, false, -1).unwrap(), 0);
            assert!(ao.is_operation_active(mic, 10_001, "com.app1").unwrap());
        }
        other => panic!("unknown child kind {other}"),
    }
    std::thread::sleep(Duration::from_secs(60));
    std::process::exit(0)
}

fn spawn_child(test: &str, kind: &str, dev: &std::path::Path) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env("RB_E2E_CHILD", kind)
        .env("RB_E2E_DEVICE", dev)
        .spawn()
        .unwrap()
}

#[test]
fn a_dead_watcher_process_is_forgotten_and_nothing_breaks() {
    if let Ok(kind) = std::env::var("RB_E2E_CHILD") {
        child_main(&kind, &std::env::var("RB_E2E_DEVICE").unwrap());
    }
    let w = world("e2e-watcher-death");
    let mut child = spawn_child("a_dead_watcher_process_is_forgotten_and_nothing_breaks", "watcher", &w.dev);
    wait_for("the child's watcher registrations", || w.svc.watcher_count() == 1);
    // events reach it while it lives (it is a Recorder in the child; we can only see that the calls succeed)
    let (_ps, cm) = client_ps(&w.dev);
    let ao = AppOpsServiceProxy::new(service(&cm, "appops"));
    ao.set_mode(3, 10_001, "com.app1", MODE_IGNORED).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("the dead watcher to be dropped", || w.svc.watcher_count() == 0);
    // the service keeps working and delivers to nobody
    ao.set_mode(3, 10_001, "com.app1", MODE_ALLOWED).unwrap();
    let pm = PermissionManagerProxy::new(service(&cm, "permissionmgr"));
    pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0).unwrap();
    pm.revoke_runtime_permission("com.app1", CAMERA, "default:0", 0, "").unwrap();
    assert_eq!(w.svc.watcher_count(), 0);
}

#[test]
fn a_dead_client_finishes_what_it_started() {
    if let Ok(kind) = std::env::var("RB_E2E_CHILD") {
        child_main(&kind, &std::env::var("RB_E2E_DEVICE").unwrap());
    }
    let w = world("e2e-client-death");
    let (_ps, cm) = client_ps(&w.dev);
    let ao = AppOpsServiceProxy::new(service(&cm, "appops"));
    let aoc = AppOpsClient(service(&cm, "appops"));
    let pm = PermissionManagerProxy::new(service(&cm, "permissionmgr"));
    pm.grant_runtime_permission("com.app1", CAMERA, "default:0", 0).unwrap();
    pm.grant_runtime_permission("com.app1", MIC, "default:0", 0).unwrap();
    let camera = ao.permission_to_op_code(CAMERA).unwrap();
    let mic = ao.permission_to_op_code(MIC).unwrap();
    // a watcher of ours hears the op become inactive
    let rec = Recorder::new();
    ao.start_watching_active(&[camera, mic], &rec.binder()).unwrap();

    let mut child = spawn_child("a_dead_client_finishes_what_it_started", "starter", &w.dev);
    wait_for("both ops running", || {
        ao.is_operation_active(camera, 10_001, "com.app1").unwrap() && ao.is_operation_active(mic, 10_001, "com.app1").unwrap()
    });
    assert!(rec.events.lock().unwrap().iter().any(|e| matches!(e, Ev::OpActiveChanged { active: true, .. })));
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("the ops to be finished by the death of their clients", || {
        !ao.is_operation_active(camera, 10_001, "com.app1").unwrap() && !ao.is_operation_active(mic, 10_001, "com.app1").unwrap()
    });
    wait_for("the active=false callbacks", || {
        rec.events.lock().unwrap().iter().filter(|e| matches!(e, Ev::OpActiveChanged { active: false, .. })).count() >= 2
    });
    let _ = aoc;
}

#[test]
fn many_clients_in_parallel_over_the_driver() {
    let w = world("e2e-parallel");
    let dev = w.dev.clone();
    let mut hs = vec![];
    for t in 0..6 {
        let dev = dev.clone();
        hs.push(std::thread::spawn(move || {
            let (_ps, cm) = client_ps(&dev);
            let ao_b = service(&cm, "appops");
            let ao = AppOpsServiceProxy::new(ao_b.clone());
            let aoc = AppOpsClient(ao_b);
            let pm = PermissionManagerProxy::new(service(&cm, "permissionmgr"));
            let camera = ao.permission_to_op_code(CAMERA).unwrap();
            let rec = Recorder::new();
            aoc.start_watching_mode(3, None, None, &rec.binder()).unwrap();
            for i in 0..30 {
                let uid = 10_001 + (t % 2);
                let pkg = if t % 2 == 0 { "com.app1" } else { "com.app2" };
                aoc.note_operation(camera, uid, pkg, None, false, "", false).unwrap();
                ao.set_mode(3, uid, pkg, if i % 2 == 0 { MODE_IGNORED } else { MODE_ALLOWED }).unwrap();
                assert!(pm.check_permission(pkg, INTERNET, "default:0", 0).unwrap() == 0);
            }
            wait_for("some callbacks", || !rec.is_empty());
            aoc.stop_watching_mode(&rec.binder()).unwrap();
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    wait_for("all watchers gone", || w.svc.watcher_count() == 0);
    let _ = Parcel::new();
}
