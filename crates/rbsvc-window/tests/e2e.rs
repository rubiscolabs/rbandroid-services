//! The services over a REAL binder device (run in the VM rig, see docs/VM.md): rbsm as the
//! context manager, `install()` registering `window` and `display`, a client process state
//! driving the startup sequence, callbacks coming back through the driver, the death of a client
//! process cleaning its session, and sessions from many threads.

mod common;
use common::*;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rbabi_window::session::{add_result, relayout_res, view_visibility};
use rbbinder::{binderfs, Parcel, ProcessState, SpIBinder, Status};
use rbifaces::r#gen::android::hardware::display::i_display_manager::{DisplayManagerProxy, IDisplayManager};
use rbifaces::r#gen::android::view::i_window_manager::IWindowManager;
use rbsm::ServiceManager;
use rbsvc_window::fakes::*;
use rbsvc_window::*;
use rbwm::consts::{devent, itype};
use rbwm::{AppTokenInfo, DisplaySpec, Effect, Rect, TaskInfo};

const SM: &str = "android.os.IServiceManager";

fn device(name: &str) -> PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS (run through tools/vm/run.sh)");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    let mut d = Parcel::new();
    d.write_interface_token(SM);
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).ok()?;
    Status::read_header(&mut r).ok()?;
    r.read_strong_binder().ok().flatten()
}

fn add_service(cm: &SpIBinder, name: &str, b: &SpIBinder) {
    let mut d = Parcel::new();
    d.write_interface_token(SM);
    d.write_str16(name);
    d.write_strong_binder(Some(b));
    d.write_bool(true);
    d.write_i32(8);
    let mut r = cm.transact(5, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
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

struct Server {
    _sm: Arc<ProcessState>,
    ps: Arc<ProcessState>,
    handles: Handles,
    surfaces: Arc<FakeSurfaceProvider>,
    shell: Arc<RecordingShell>,
    input: Arc<RecordingInput>,
    token: SpIBinder,
}

fn start_server(dev: &PathBuf) -> Server {
    let sm_ps = ProcessState::open(dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();
    let ps = ProcessState::open(dev, 8).unwrap();
    ps.start_thread_pool();
    let surfaces = FakeSurfaceProvider::new();
    let shell = RecordingShell::new();
    let input = RecordingInput::new();
    let callers = StaticCallers::new();
    let deps = Deps::new(callers, shell.clone(), input.clone(), surfaces.clone(), DisplaySpec::builtin(W, H, 420));
    let handles = install_with_process_state(&ps, deps).expect("install registers window and display");
    handles.service.with_wm(|wm| {
        wm.set_system_bar(0, rbwm::SystemBarKind::Status, Some(Rect::new(0, 0, W, 88)), true);
    });
    // an activity token (a server-side Binder) published so the client can put it in its attrs
    let token = dummy_binder("android.os.Binder");
    handles.service.with_wm(|wm| {
        wm.set_task(TaskInfo::fullscreen(10, 0, Rect::new(0, 0, W, H))).unwrap();
        wm.add_app_token(tid(&token), AppTokenInfo::new(10, "com.example.app", 10100)).unwrap();
        wm.set_app_visibility(tid(&token), true);
    });
    add_service(&ps.context_manager(), "e2e.token", &token);
    Server { _sm: sm_ps, ps, handles, surfaces, shell, input, token }
}

#[test]
fn services_register_and_a_client_runs_the_whole_window_conversation_over_binder() {
    let dev = device("wm-e2e");
    let srv = start_server(&dev);
    let client_ps = ProcessState::open(&dev, 4).unwrap();
    client_ps.start_thread_pool();
    let cm = client_ps.context_manager();

    // service discovery
    let wm_b = get_service(&cm, "window").expect("window registered");
    let dm_b = get_service(&cm, "display").expect("display registered");
    assert!(wm_b.ping() && dm_b.ping());
    assert_eq!(wm_b.interface_descriptor().unwrap(), "android.view.IWindowManager");
    assert_eq!(dm_b.interface_descriptor().unwrap(), "android.hardware.display.IDisplayManager");
    let token = get_service(&cm, "e2e.token").expect("token");

    // DisplayManagerGlobal + WindowManagerGlobal start
    let dm = DisplayManagerProxy::new(dm_b.clone());
    assert_eq!(dm.get_preferred_wide_gamut_color_space_id().unwrap(), 0);
    let info = dm.get_display_info(0).unwrap();
    assert_eq!((info.logical_width, info.logical_height, info.logical_density_dpi), (W, H, 420));
    let (dcb, drec) = display_callback();
    dm.register_callback_with_event_mask(&dcb, devent::LEGACY_REGISTER_MASK).unwrap();
    let wmp = rbifaces::r#gen::android::view::i_window_manager::WindowManagerProxy::new(wm_b.clone());
    assert_eq!(wmp.get_current_animator_scale().unwrap(), 1.0);
    let mut size = rbabi_base::Point::default();
    wmp.get_base_display_size(0, &mut size).unwrap();
    assert_eq!((size.x, size.y), (W, H));

    // setView: the same bytes as in-process, now through the driver
    let c = Client::connect_binder(&wm_b, 0, std::process::id() as i32);
    assert_eq!(srv.handles.service.session_ids().len(), 1);
    let (win, fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&token, "Main");
    let add = c.add(&win, &attrs, 0, 0x1f7).unwrap();
    assert!(add.code >= 0, "add: {}", add.code);
    assert_eq!(add.code & !3, add_result::OKAY);
    assert_eq!(add.result.frames.compat_scale, 1.0);
    let core = add.channel.inner.as_ref().expect("input channel");
    // the server end (in the "server") and the client end (received through the driver) talk
    let key = InputChannelKey::Window(srv.handles.service.read_wm(|_| wid_of_remote(&srv, &fw)));
    let _ = key;
    let n = srv.input.registered_count();
    assert_eq!(n, 1);
    let client_end = rbabi_window::input_message::InputSocket { fd: core.fd.try_clone().unwrap() };
    let key = srv.input.calls().into_iter().find_map(|c| match c { InputCall::Registered(k) => Some(k), _ => None }).unwrap();
    srv.input.with_channel(key, |r| r.server_end.publish_focus(1, 5, true).unwrap());
    wait_for("the focus message on the client end", || client_end.receive_message().is_ok());

    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
    assert_eq!(rl.code, relayout_res::FIRST_TIME | relayout_res::SURFACE_CHANGED);
    assert!(rl.surface.is_valid());
    assert_eq!(rl.result.as_ref().unwrap().frames.frame, rbabi_base::Rect::new(0, 0, W, H));
    // IWindow.resized (reportDraw) came back through the driver
    wait_for("the first resized", || fw.resized().iter().any(|c| matches!(c, WinCall::Resized { report_draw: true, .. })));
    c.finish_drawing(&win, None, 0);
    wait_for("the layer to be shown", || srv.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Visible { visible: true, .. })));

    // the shell resizes the task: the app hears it
    fw.take();
    srv.handles.service.with_wm(|wm| wm.set_task(TaskInfo::freeform(10, 0, Rect::new(100, 200, 900, 1400))).unwrap());
    wait_for("resized after the shell move", || fw.resized().iter().any(|c| matches!(c, WinCall::Resized { layout, .. } if layout.frames.frame == rbabi_base::Rect::new(100, 200, 900, 1400))));

    // the IME flow: request -> control with a leash (a SurfaceControl crossing the driver)
    c.as_me(|| {
        use rbifaces::r#gen::android::view::i_window_session::IWindowSession;
        c.session_proxy.update_requested_visible_types(&win, itype::ALL as i32, None)
    })
    .unwrap();
    srv.handles.service.set_ime_insets(0, 700, true);
    wait_for("the IME control", || fw.calls().iter().any(|c| matches!(c, WinCall::InsetsControlChanged { controls, .. } if controls.controls.as_ref().is_some_and(|v| v.iter().flatten().any(|x| x.leash.as_ref().is_some_and(|l| l.is_valid()))))));

    // display events and rotation watchers through the driver
    let (rw, rrec) = rotation_watcher();
    assert_eq!(wmp.watch_rotation(&rw, 0).unwrap(), 0);
    srv.handles.service.with_wm(|wm| wm.set_display_rotation(0, 1).unwrap());
    wait_for("the display event", || drec.calls().iter().any(|c| c.1 == vec![0, devent::EVENT_DISPLAY_BASIC_CHANGED as i64]));
    wait_for("the rotation watcher", || rrec.calls() == vec![(1, vec![1])]);

    // back gesture: the app's IOnBackInvokedCallback (a client-side binder) is called by the server
    let (back, brec) = back_callback();
    let mut p = Parcel::new();
    p.write_interface_token("android.view.IWindowSession");
    p.write_strong_binder(Some(&win));
    p.write_i32(1);
    p.write_strong_binder(Some(&back));
    p.write_i32(0);
    p.write_bool(false);
    p.write_i32(0);
    c.session.transact(36, &p, rbbinder::FLAG_ONEWAY).unwrap();
    let wid_server = srv.shell.effects().iter().find_map(|e| match e { Effect::WindowAdded { window, .. } => Some(*window), _ => None }).unwrap();
    wait_for("the back callback to be stored", || srv.handles.service.back_callback(wid_server).is_some());
    assert!(srv.handles.service.dispatch_back(wid_server));
    wait_for("onBackInvoked", || brec.calls() == vec![(4, vec![])]);

    // remove: layer destroyed, input channel closed (the client end sees the hang-up)
    c.remove(&win);
    assert_eq!(srv.handles.service.tracked_window_count(), 0);
    // the removed window's last frame waits for its activity's next window (a relaunch); none comes here
    srv.handles.service.with_wm(|wm| wm.drop_lingering());
    assert!(srv.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Destroy { .. })));
    wait_for("the client end to see EOF", || client_end.receive_message() == Err(rbbinder::status::DEAD_OBJECT));
    drop(srv.ps);
    let _ = srv.token;
}

fn wid_of_remote(srv: &Server, _fw: &Arc<FakeWindow>) -> rbwm::WindowId {
    srv.shell.effects().iter().find_map(|e| match e { Effect::WindowAdded { window, .. } => Some(*window), _ => None }).unwrap()
}

#[test]
fn a_killed_client_process_takes_its_session_and_windows_with_it() {
    // Child: a "client process" re-executing this test binary. It connects, adds a window as an
    // unprivileged uid and then waits to be killed.
    if let Ok(dev) = std::env::var("RB_WM_E2E_CHILD_DEVICE") {
        let ps = ProcessState::open(&dev, 2).unwrap();
        ps.start_thread_pool();
        let cm = ps.context_manager();
        // become a plain app (the binder device was opened as root)
        // SAFETY: setuid(2) on the current process.
        assert_eq!(unsafe { libc::setuid(10100) }, 0);
        let wm_b = get_service(&cm, "window").unwrap();
        let token = get_service(&cm, "e2e.token").unwrap();
        let c = Client::connect_binder(&wm_b, 10100, std::process::id() as i32);
        let (win, _fw) = FakeWindow::new();
        let attrs = c.activity_attrs(&token, "Doomed");
        let (add, rl) = c.show(&win, &attrs);
        assert!(add.code >= 0 && rl.surface.is_valid());
        // a display callback and a rotation watcher of the same (soon dead) process
        let (dcb, _d) = display_callback();
        let dm = DisplayManagerProxy::new(get_service(&cm, "display").unwrap());
        dm.register_callback_with_event_mask(&dcb, devent::LEGACY_REGISTER_MASK).unwrap();
        let (rw, _r) = rotation_watcher();
        rbifaces::r#gen::android::view::i_window_manager::WindowManagerProxy::new(wm_b.clone()).watch_rotation(&rw, 0).unwrap();
        println!("CHILD-READY");
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let dev = device("wm-e2e-death");
    let srv = start_server(&dev);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_killed_client_process_takes_its_session_and_windows_with_it", "--nocapture", "--test-threads=1"])
        .env("RB_WM_E2E_CHILD_DEVICE", &dev)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the child's window", || srv.handles.service.tracked_window_count() == 1 && srv.surfaces.calls().iter().any(|c| matches!(c, SurfaceCall::Visible { visible: true, .. })));
    wait_for("the child's display callback", || srv.handles.service.read_wm(|wm| wm.display_manager().callback_count()) == 1);
    srv.handles.service.with_wm(|wm| wm.set_display_rotation(0, 1).unwrap());
    wait_for("the rotation watcher to be told", || srv.shell.effects().iter().any(|e| matches!(e, Effect::RotationChanged { rotation: 1, .. })));
    srv.shell.take();
    assert_eq!(srv.handles.service.session_ids().len(), 1);
    assert_eq!(srv.input.registered_count(), 1);
    // the session carries the child's uid (the kernel's, not a claim in the parcel)
    let uid_seen = srv.surfaces.calls().into_iter().find_map(|c| match c { SurfaceCall::Create { owner_uid, .. } => Some(owner_uid), _ => None }).unwrap();
    assert_eq!(uid_seen, 10100);
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("the session to die", || srv.handles.service.session_ids().is_empty());
    wait_for("the window to be removed", || srv.handles.service.tracked_window_count() == 0);
    assert_eq!(srv.input.registered_count(), 0);
    assert!(srv.handles.service.read_wm(|wm| wm.live_layers().is_empty() && wm.window_count() == 0));
    assert!(srv.shell.effects().iter().any(|e| matches!(e, Effect::WindowRemoved { .. })));
    // the display callback and the rotation watcher died with the process
    wait_for("the display callback to be dropped", || srv.handles.service.read_wm(|wm| wm.display_manager().callback_count()) == 0);
    wait_for("the rotation watcher to be dropped", || {
        srv.shell.take();
        srv.handles.service.with_wm(|wm| {
            let r = wm.get_display_rotation(0);
            let _ = wm.set_display_rotation(0, (r + 1) % 4);
        });
        !srv.shell.effects().iter().any(|e| matches!(e, Effect::RotationChanged { .. }))
    });
    // the removed window's last frame waits for its activity's next window (a relaunch); none comes here
    srv.handles.service.with_wm(|wm| wm.drop_lingering());
    let calls = srv.surfaces.calls();
    assert_eq!(calls.iter().filter(|c| matches!(c, SurfaceCall::Create { .. })).count(), calls.iter().filter(|c| matches!(c, SurfaceCall::Destroy { .. })).count());
}

#[test]
fn many_client_threads_over_the_driver() {
    let dev = device("wm-e2e-threads");
    let srv = start_server(&dev);
    let client_ps = ProcessState::open(&dev, 8).unwrap();
    client_ps.start_thread_pool();
    let cm = client_ps.context_manager();
    let wm_b = get_service(&cm, "window").unwrap();
    let token = get_service(&cm, "e2e.token").unwrap();
    std::thread::scope(|s| {
        for n in 0..8 {
            let (wm_b, token) = (wm_b.clone(), token.clone());
            s.spawn(move || {
                let c = Client::connect_binder(&wm_b, 10100 + n, 4000 + n as i32);
                for r in 0..10 {
                    let (win, _fw) = FakeWindow::new();
                    let attrs = c.activity_attrs(&token, &format!("t{n}-{r}"));
                    // several windows on one activity token, like dialogs, are fine
                    let add = c.add(&win, &attrs, 0, 0).unwrap();
                    assert!(add.code >= 0, "{}", add.code);
                    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 1, 0).unwrap();
                    assert!(rl.surface.is_valid());
                    c.finish_drawing(&win, None, 0);
                    c.remove(&win);
                }
            });
        }
    });
    wait_for("all windows gone", || srv.handles.service.tracked_window_count() == 0);
    assert_eq!(srv.input.registered_count(), 0);
    srv.handles.service.with_wm(|wm| wm.drop_lingering());
    assert!(srv.handles.service.read_wm(|wm| wm.live_layers().is_empty()));
    // the removed window's last frame waits for its activity's next window (a relaunch); none comes here
    srv.handles.service.with_wm(|wm| wm.drop_lingering());
    let calls = srv.surfaces.calls();
    assert_eq!(calls.iter().filter(|c| matches!(c, SurfaceCall::Create { .. })).count(), 80);
    assert_eq!(calls.iter().filter(|c| matches!(c, SurfaceCall::Destroy { .. })).count(), 80);
}
