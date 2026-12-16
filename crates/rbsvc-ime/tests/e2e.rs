//! The service, a fake app and a Rust shell over a real binder device (run in the VM rig, `docs/VM.md`): three driver
//! connections (`ProcessState`s) in this test process plus, for process death, child processes of the test binary.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{binderfs, Parcel, ProcessState, SpIBinder, Status};
use rbifaces::r#gen::com::android::internal::inputmethod::i_input_method_session::{IInputMethodSession, InputMethodSessionProxy};
use rbifaces::r#gen::com::android::internal::view::i_input_method_manager::{IInputMethodManager, InputMethodManagerProxy};
use rbime::*;
use rbsm::ServiceManager;
use rbsvc_ime::future::FutureValue;
use rbsvc_ime::shell_bridge::*;
use rbsvc_ime::*;

fn device(name: &str) -> PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS (run in the VM rig)");
    binderfs::create_device(&m, &format!("{name}-{}", std::process::id())).unwrap()
}

fn get_service(cm: &SpIBinder, name: &str) -> Option<SpIBinder> {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap();
    Status::read_header(&mut r).unwrap();
    r.read_strong_binder().unwrap()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for: {what}");
}

struct Rig {
    svc: Arc<ImeSvc>,
    shell: Arc<FakeShell>,
    wm: Arc<FakeWm>,
    tokens: Arc<DefaultWindowTokens>,
    sched: Arc<ManualScheduler>,
    dev: PathBuf,
    _keep: Vec<Arc<ProcessState>>,
}

/// servicemanager + the IME service in "system_server" (driver connection 2).
fn rig(name: &str) -> Rig {
    let dev = device(name);
    let sm_ps = ProcessState::open(&dev, 4).unwrap();
    sm_ps.become_context_manager(Arc::new(ServiceManager::new())).unwrap();
    sm_ps.start_thread_pool();
    let srv_ps = ProcessState::open(&dev, 8).unwrap();
    srv_ps.start_thread_pool();

    let sched = ManualScheduler::new();
    let tokens = Arc::new(DefaultWindowTokens::new());
    let shell = FakeShell::new(true);
    let wm = Arc::new(FakeWm::default());
    let mut hooks = Hooks::new(sched.clone());
    hooks.perms = Arc::new(AllowAll);
    hooks.tokens = tokens.clone();
    hooks.shell = Some(shell.clone());
    hooks.wm = Some(wm.clone());
    let svc = ImeSvc::new(ImeConfig::default(), hooks);
    shell.attach(&svc);
    svc.system_ready();
    install(&srv_ps.context_manager(), &svc).unwrap();
    Rig { svc, shell, wm, tokens, sched, dev, _keep: vec![sm_ps, srv_ps] }
}

/// A fake app process: its own driver connection.
fn app_process(dev: &PathBuf) -> (Arc<ProcessState>, SpIBinder) {
    let ps = ProcessState::open(dev, 4).unwrap();
    ps.start_thread_pool();
    let mgr = get_service(&ps.context_manager(), "input_method").expect("input_method is registered");
    (ps, mgr)
}

#[test]
fn both_services_are_found_through_the_servicemanager() {
    let r = rig("e2e-reg");
    let ps = ProcessState::open(&r.dev, 2).unwrap();
    let cm = ps.context_manager();
    let im = get_service(&cm, "input_method").unwrap();
    assert!(im.ping());
    assert_eq!(im.interface_descriptor().unwrap(), "com.android.internal.view.IInputMethodManager");
    let sh = get_service(&cm, "com.rubisco.ImeShellBridge").unwrap();
    assert_eq!(sh.interface_descriptor().unwrap(), "com.rubisco.IImeShell");
    assert!(get_service(&cm, "no-such").is_none());
    // a method the generator cannot do, answered over the driver: getInputMethodList
    let app = App::new(0, 1);
    let mut d = Parcel::new();
    d.write_interface_token("com.android.internal.view.IInputMethodManager");
    d.write_i32(USER_CURRENT);
    d.write_i32(0);
    let mut rp = im.transact(3, &d, 0).unwrap();
    Status::read_header(&mut rp).unwrap();
    assert_eq!(rp.read_i32().unwrap(), 1);
    let l = rbsvc_ime::parcelables::read_input_method_info_safe_list(&mut rp).unwrap();
    assert_eq!(l[0].id, "com.rubisco.keyboard/.Ime");
    let _ = app;
}

#[test]
fn startup_typing_and_async_round_trip_over_the_real_driver() {
    let r = rig("e2e-flow");
    let (_app_ps, mgr) = app_process(&r.dev);
    let app = App::new(0, 1);
    let proxy = InputMethodManagerProxy::new(mgr.clone());
    proxy.add_client(&app.client, &app.editor, 0).unwrap();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();

    // the app gets setActive, onStartInputResult(waiting) and, once the shell connected, onBindMethod with a session binder
    wait_for("bind result", || app.client_log.all().iter().any(|e| matches!(e, ClientEvent::BindMethod { has_session: true, .. })));
    let ev = app.client_log.all();
    assert!(matches!(ev[0], ClientEvent::SetActive { active: true, .. }), "{ev:?}");
    assert!(matches!(ev[1], ClientEvent::StartInputResult { result: 2, .. }), "{ev:?}");

    // the session binder is a remote object now: the app calls it
    let session = InputMethodSessionProxy::new(app.client_log.session.lock().unwrap().clone().unwrap());
    assert!(matches!(&session.binder().interface_descriptor().unwrap()[..], "com.android.internal.inputmethod.IInputMethodSession"));
    r.shell.take();
    session.update_selection(0, 0, 4, 4, -1, -1).unwrap();
    wait_for("updateSelection at the shell", || r.shell.ime_effects().iter().any(|e| matches!(e, ImeEffect::UpdateSelection { new_sel_start: 4, .. })));

    // the window manager reports requestedVisibleTypes -> keyboard shows -> inset published
    let win = w(&r.tokens, &app.window);
    r.svc.ime_requested_changed(Some(win), true, None);
    assert!(r.wm.take().contains(&WmEvent::Insets { display: 0, height: 800, visible: true }));

    // typing: the editor in the app process receives commitText with session id 0
    let input = r.shell.input_token();
    r.svc.ime_call_input_connection(input, IcCall::CommitText { text: "hé 😀".into(), new_cursor_position: 1, attribute: None }).unwrap();
    wait_for("commitText at the editor", || !app.editor_log.calls.lock().unwrap().is_empty());
    assert_eq!(app.editor_log.take(), vec![(0, IcCall::CommitText { text: "hé 😀".into(), new_cursor_position: 1, attribute: None })]);

    // async read: the answer travels back through the AndroidFuture binder
    app.editor_log.respond_with(|c| match c {
        IcCall::GetTextBeforeCursor { .. } => Some(Ok(FutureValue::Text("typed so far".into()))),
        IcCall::GetSurroundingText { .. } => Some(Ok(FutureValue::SurroundingText(SurroundingText { text: "ab".into(), selection_start: 1, selection_end: 1, offset: 5 }))),
        _ => None,
    });
    r.shell.take();
    let req = r.svc.ime_call_input_connection(input, IcCall::GetTextBeforeCursor { length: 12, flags: 0 }).unwrap().unwrap();
    wait_for("future completion", || r.shell.events.lock().unwrap().iter().any(|e| matches!(e, ShellEvent::Result(q, _) if *q == req)));
    assert!(r.shell.take().contains(&ShellEvent::Result(req, Ok(IcReply::Text(Some("typed so far".into()))))));
    let req = r.svc.ime_call_input_connection(input, IcCall::GetSurroundingText { before_length: 5, after_length: 5, flags: 0 }).unwrap().unwrap();
    wait_for("surrounding text", || r.shell.events.lock().unwrap().iter().any(|e| matches!(e, ShellEvent::Result(q, _) if *q == req)));
    assert!(r.shell.take().contains(&ShellEvent::Result(req, Ok(IcReply::SurroundingText(Some(SurroundingText { text: "ab".into(), selection_start: 1, selection_end: 1, offset: 5 }))))));

    // an editor that never answers: the scheduler's 2 s tick fails the request
    app.editor_log.respond_with(|_| None);
    let req = r.svc.ime_call_input_connection(input, IcCall::GetSelectedText { flags: 0 }).unwrap().unwrap();
    wait_for("request reached the app", || !app.editor_log.calls.lock().unwrap().is_empty());
    r.sched.advance(2500);
    assert!(r.shell.take().contains(&ShellEvent::Result(req, Err(IcFailure::TimedOut))));

    // hide
    r.svc.ime_requested_changed(Some(win), false, None);
    assert!(r.wm.take().iter().any(|e| matches!(e, WmEvent::Insets { visible: false, .. })));
}

#[test]
fn the_shell_is_a_separate_driver_client_of_the_bridge() {
    let r = rig("e2e-shell");
    // the shell process: connects its callback to the bridge
    let shell_ps = ProcessState::open(&r.dev, 4).unwrap();
    shell_ps.start_thread_pool();
    let bridge = get_service(&shell_ps.context_manager(), "com.rubisco.ImeShellBridge").unwrap();
    let got: Arc<std::sync::Mutex<Vec<ShellMsg>>> = Arc::default();
    struct Kb(Arc<std::sync::Mutex<Vec<ShellMsg>>>);
    impl ShellKeyboard for Kb {
        fn on_ime_effect(&self, e: &ImeEffect) {
            self.0.lock().unwrap().push(ShellMsg::Ime(e.clone()));
        }
        fn input_connection_result(&self, request: RequestId, result: &IcResult) {
            self.0.lock().unwrap().push(ShellMsg::InputResult { request, result: result.clone() });
        }
    }
    let cb = ShellCallbackStub::new(Arc::new(Kb(got.clone())));
    let call = |code: u32, f: &dyn Fn(&mut Parcel)| -> Parcel {
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        f(&mut d);
        let mut rp = bridge.transact(code, &d, 0).unwrap();
        Status::read_header(&mut rp).unwrap();
        rp
    };
    call(tx::CONNECT, &|d| d.write_strong_binder(Some(&cb)));
    // no auto keyboard on this rig's FakeShell: replace it by the bridge's shell
    // (connect() installed the callback proxy as the service's shell)
    let (_app_ps, mgr) = app_process(&r.dev);
    let app = App::new(0, 1);
    InputMethodManagerProxy::new(mgr.clone()).add_client(&app.client, &app.editor, 0).unwrap();
    start_input(&mgr, &app, &StartArgs::text_field("com.example")).unwrap();
    wait_for("Bind at the shell process", || got.lock().unwrap().iter().any(|m| matches!(m, ShellMsg::Ime(ImeEffect::Bind { .. }))));
    let token = got.lock().unwrap().iter().find_map(|m| if let ShellMsg::Ime(ImeEffect::Bind { token, .. }) = m { Some(*token) } else { None }).unwrap();
    assert!(call(tx::IME_CONNECTED, &|d| d.write_i64(token.0 as i64)).read_bool().unwrap());
    wait_for("StartInput at the shell process", || got.lock().unwrap().iter().any(|m| matches!(m, ShellMsg::Ime(ImeEffect::StartInput { .. }))));
    let input = got.lock().unwrap().iter().find_map(|m| if let ShellMsg::Ime(ImeEffect::StartInput { input_token, .. }) = m { Some(*input_token) } else { None }).unwrap();
    // typing from the shell process
    assert_eq!(call(tx::COMMIT_TEXT, &|d| { d.write_i64(input.0 as i64); d.write_str16("ok"); d.write_i32(1); }).read_i32().unwrap(), status::OK);
    wait_for("commit at the app", || !app.editor_log.calls.lock().unwrap().is_empty());
    assert_eq!(app.editor_log.take(), vec![(0, IcCall::CommitText { text: "ok".into(), new_cursor_position: 1, attribute: None })]);
    // a tagged request and its answer
    app.editor_log.respond_with(|_| Some(Ok(FutureValue::Text("zz".into()))));
    got.lock().unwrap().clear();
    assert_eq!(call(tx::GET_TEXT_BEFORE_CURSOR, &|d| { d.write_i64(input.0 as i64); d.write_i32(2); d.write_i32(0); d.write_i64(555); }).read_i32().unwrap(), status::OK);
    wait_for("tagged answer", || got.lock().unwrap().iter().any(|m| matches!(m, ShellMsg::InputResult { request, .. } if request.0 == 555)));
    assert!(got.lock().unwrap().iter().any(|m| matches!(m, ShellMsg::InputResult { result: Ok(IcReply::Text(Some(t))), .. } if t == "zz")));
}

// ---------------------------------------------------------------------------------------------
// process death (child processes of the test binary)
// ---------------------------------------------------------------------------------------------

/// Child of `client_process_death_removes_the_client`: registers a client and starts input, then dies.
fn run_client_child(dev: &str) -> ! {
    let ps = ProcessState::open(dev, 2).unwrap();
    ps.start_thread_pool();
    let mgr = get_service(&ps.context_manager(), "input_method").unwrap();
    let app = App::new(0, 1);
    InputMethodManagerProxy::new(mgr.clone()).add_client(&app.client, &app.editor, 3).unwrap();
    // wait until told by the parent (a file would do, the parent just kills us)
    std::thread::sleep(Duration::from_secs(30));
    std::process::exit(0);
}

#[test]
fn client_process_death_removes_the_client() {
    if let Ok(dev) = std::env::var("RB_IME_E2E_CHILD_DEVICE") {
        run_client_child(&dev);
    }
    let r = rig("e2e-death");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "client_process_death_removes_the_client", "--nocapture", "--test-threads=1"])
        .env("RB_IME_E2E_CHILD_DEVICE", &r.dev)
        .spawn()
        .unwrap();
    // the child registered a client (display 3): find it in the core
    wait_for("child client registered", || r.svc.registry_len_for_test() > 0);
    let id = r.svc.first_client_for_test().expect("a client");
    assert!(r.svc.read_core(|c| c.has_client(id)));
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("death notification", || !r.svc.read_core(|c| c.has_client(id)));
    // the core forgets the client first (its effects still need the binder), the binder table right after
    wait_for("binder table cleaned", || r.svc.registry_len_for_test() == 0);
    r.svc.read_core(|c| c.check_invariants().unwrap());
}
